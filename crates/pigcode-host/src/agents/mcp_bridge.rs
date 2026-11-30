//! Local loopback-only Streamable HTTP MCP bridge built on `hyper` 1 (`127.0.0.1:0`,
//! random UUID path, strict `Host`/`Origin` DNS-rebinding defense) shared by Claude and ACP
//! adapters (RFC 02 §5.1).

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use pigcode_protocol::{HostId, ThreadId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::BoxFuture;
use crate::storage::{StorageHandle, ThreadEventsQuery};

/// Canonical MCP protocol version advertised by the local Streamable HTTP bridge.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Default server name reported during MCP `initialize`.
pub const MCP_SERVER_NAME: &str = "pigcode-mcp-bridge";

/// Built-in read-only MCP tool name automatically allowed by [`crate::agents::approval::ApprovalBridge`].
pub const BUILTIN_TOOL_THREAD_READ: &str = "thread_read";

/// Maximum accepted HTTP request body size (`4 MiB`) on the local MCP bridge.
pub const MAX_MCP_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Default maximum event count returned by [`ThreadReadTool`] when omitted.
const DEFAULT_THREAD_READ_LIMIT: u32 = 50;

/// Hard maximum event count returned by [`ThreadReadTool`].
const MAX_THREAD_READ_LIMIT: u32 = 200;

/// Errors returned while binding, running, or dispatching on [`McpBridge`].
#[derive(Debug, Error)]
pub enum McpBridgeError {
    #[error("failed to bind local MCP bridge on 127.0.0.1:0: {0}")]
    Bind(#[source] std::io::Error),
    #[error("failed to inspect bound local MCP bridge address: {0}")]
    LocalAddr(#[source] std::io::Error),
    #[error("MCP tool execution failed: {message}")]
    ToolExecution { message: String },
    #[error("invalid MCP tool parameters: {message}")]
    InvalidParams { message: String },
}

/// Public connection metadata for a running local Streamable HTTP MCP bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBridgeEndpoint {
    /// Bound loopback socket address (`127.0.0.1:<ephemeral_port>`).
    pub addr: SocketAddr,
    /// Random UUID endpoint path (`/mcp/<uuid>`).
    pub path: String,
    /// Full Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp/<uuid>`).
    pub url: String,
}

impl McpBridgeEndpoint {
    /// Formats a `--mcp-config` JSON payload suitable for Claude Code CLI (`M1-10`).
    #[must_use]
    pub fn claude_mcp_config_json(&self, server_name: &str) -> Value {
        json!({
            "mcpServers": {
                server_name: {
                    "type": "http",
                    "url": self.url,
                }
            }
        })
    }

    /// Formats an HTTP MCP server entry suitable for ACP `session/new` (`M1-11`).
    #[must_use]
    pub fn acp_mcp_server_json(&self, server_name: &str) -> Value {
        json!({
            "type": "http",
            "name": server_name,
            "url": self.url,
            "headers": [],
        })
    }
}

/// MCP tool schema advertised in `tools/list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolDescriptor {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// Result returned by an [`McpToolHandler`] invocation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolOutput {
    pub text: String,
    #[serde(default)]
    pub is_error: bool,
}

impl McpToolOutput {
    /// Constructs a successful text tool output.
    #[must_use]
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }

    /// Constructs an error tool output reported to the calling Agent.
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

/// Extensible async tool handler registered on [`McpBridge`].
pub trait McpToolHandler: Send + Sync {
    /// Tool metadata advertised by `tools/list`.
    fn descriptor(&self) -> McpToolDescriptor;

    /// Executes the tool call with the JSON `arguments` object from `tools/call`.
    fn call<'a>(&'a self, arguments: Value)
    -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>>;
}

/// Built-in read-only `thread_read` MCP tool backed by [`StorageHandle`].
pub struct ThreadReadTool {
    storage: StorageHandle,
    host_id: HostId,
}

impl ThreadReadTool {
    /// Creates a new read-only `thread_read` tool backed by `storage`.
    #[must_use]
    pub fn new(storage: StorageHandle, host_id: HostId) -> Self {
        Self { storage, host_id }
    }
}

impl McpToolHandler for ThreadReadTool {
    fn descriptor(&self) -> McpToolDescriptor {
        McpToolDescriptor {
            name: BUILTIN_TOOL_THREAD_READ.to_owned(),
            description: "Read-only inspection of a Pigcode thread summary, recent timeline events, and projected items.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "threadId": {
                        "type": "string",
                        "description": "Target Pigcode thread identifier."
                    },
                    "afterSeq": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional event sequence cursor to read events strictly after."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_THREAD_READ_LIMIT,
                        "description": "Maximum number of events to return (default 50)."
                    }
                },
                "required": ["threadId"]
            }),
        }
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move {
            let thread_id_str = arguments
                .get("threadId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| McpBridgeError::InvalidParams {
                    message: "threadId must be a non-empty string".to_owned(),
                })?;

            let after_seq = arguments.get("afterSeq").and_then(Value::as_u64);
            let limit = arguments
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .map(|v| v.clamp(1, MAX_THREAD_READ_LIMIT))
                .unwrap_or(DEFAULT_THREAD_READ_LIMIT);

            let thread_id = ThreadId(thread_id_str.to_owned());
            let Some(summary) = self
                .storage
                .get_thread_summary(thread_id.clone(), self.host_id.clone())
                .await
                .map_err(|err| McpBridgeError::ToolExecution {
                    message: err.to_string(),
                })?
            else {
                return Ok(McpToolOutput::error(format!(
                    "thread not found: {thread_id_str}"
                )));
            };

            let events_page = self
                .storage
                .query_events(ThreadEventsQuery {
                    thread_id: thread_id.clone(),
                    before_seq: None,
                    after_seq,
                    limit: Some(limit),
                })
                .await
                .map_err(|err| McpBridgeError::ToolExecution {
                    message: err.to_string(),
                })?;

            let items = self
                .storage
                .list_thread_items(thread_id)
                .await
                .map_err(|err| McpBridgeError::ToolExecution {
                    message: err.to_string(),
                })?;

            let payload = json!({
                "thread": summary,
                "latestSeq": events_page.latest_seq,
                "hasMore": events_page.has_more,
                "events": events_page.events,
                "items": items,
            });
            let serialized = serde_json::to_string_pretty(&payload).map_err(|err| {
                McpBridgeError::ToolExecution {
                    message: err.to_string(),
                }
            })?;
            Ok(McpToolOutput::ok(serialized))
        })
    }
}

struct BridgeSharedState {
    expected_host: String,
    expected_origin: String,
    expected_path: String,
    tools: RwLock<HashMap<String, Arc<dyn McpToolHandler>>>,
}

/// Running local Streamable HTTP MCP bridge bound exclusively to `127.0.0.1:0`.
pub struct McpBridge {
    endpoint: McpBridgeEndpoint,
    shared: Arc<BridgeSharedState>,
    shutdown_tx: watch::Sender<bool>,
    server_task: Option<JoinHandle<()>>,
}

impl fmt::Debug for McpBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpBridge")
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

impl McpBridge {
    /// Binds a new Streamable HTTP MCP bridge on `127.0.0.1:0` with a random UUID path
    /// (`/mcp/<uuid>`) and starts serving HTTP/1.1 requests.
    pub async fn start() -> Result<Self, McpBridgeError> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let listener = TcpListener::bind(bind_addr)
            .await
            .map_err(McpBridgeError::Bind)?;
        let addr = listener.local_addr().map_err(McpBridgeError::LocalAddr)?;
        let path = format!("/mcp/{}", Uuid::new_v4());
        let expected_host = format!("127.0.0.1:{}", addr.port());
        let expected_origin = format!("http://{expected_host}");
        let url = format!("{expected_origin}{path}");

        let endpoint = McpBridgeEndpoint {
            addr,
            path: path.clone(),
            url,
        };
        let shared = Arc::new(BridgeSharedState {
            expected_host,
            expected_origin,
            expected_path: path,
            tools: RwLock::new(HashMap::new()),
        });

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let task_shared = Arc::clone(&shared);
        let server_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer_addr)) => {
                                let conn_shared = Arc::clone(&task_shared);
                                let mut conn_shutdown = shutdown_rx.clone();
                                tokio::spawn(async move {
                                    let io = TokioIo::new(stream);
                                    let service = service_fn(move |req: Request<Incoming>| {
                                        let req_shared = Arc::clone(&conn_shared);
                                        async move {
                                            Ok::<_, std::convert::Infallible>(
                                                handle_http_request(req, req_shared).await,
                                            )
                                        }
                                    });
                                    let conn = http1::Builder::new()
                                        .keep_alive(true)
                                        .half_close(true)
                                        .serve_connection(io, service);
                                    tokio::pin!(conn);
                                    tokio::select! {
                                        res = conn.as_mut() => {
                                            if let Err(err) = res {
                                                debug!(error = %err, "MCP bridge HTTP connection closed with error");
                                            }
                                        }
                                        _ = conn_shutdown.changed() => {
                                            conn.as_mut().graceful_shutdown();
                                            if let Err(err) = conn.await {
                                                debug!(error = %err, "MCP bridge connection closed during shutdown");
                                            }
                                        }
                                    }
                                });
                            }
                            Err(err) => {
                                warn!(error = %err, "MCP bridge accept failed");
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            endpoint,
            shared,
            shutdown_tx,
            server_task: Some(server_task),
        })
    }

    /// Starts a local MCP bridge pre-registered with the built-in read-only `thread_read` tool.
    pub async fn start_with_storage(
        storage: StorageHandle,
        host_id: HostId,
    ) -> Result<Self, McpBridgeError> {
        let bridge = Self::start().await?;
        bridge.register_tool(Arc::new(ThreadReadTool::new(storage, host_id)));
        Ok(bridge)
    }

    /// Registers an MCP tool handler exposed via `tools/list` and `tools/call`.
    pub fn register_tool(&self, handler: Arc<dyn McpToolHandler>) {
        let name = handler.descriptor().name;
        let mut guard = self
            .shared
            .tools
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(name, handler);
    }

    /// Returns the bound endpoint metadata (`addr`, random `/mcp/<uuid>` path, and full URL).
    #[must_use]
    pub fn endpoint(&self) -> McpBridgeEndpoint {
        self.endpoint.clone()
    }

    /// Gracefully shuts down the local MCP HTTP listener and awaits its accept task.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.server_task.take()
            && let Err(err) = handle.await
        {
            debug!(error = %err, "MCP bridge server task ended with join error");
        }
    }
}

impl Drop for McpBridge {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.server_task.take() {
            handle.abort();
        }
    }
}

/// Validates HTTP `Host` and `Origin` headers to strictly block DNS rebinding and cross-origin
/// browser requests against the loopback MCP bridge.
///
/// Rules:
/// - `Host` MUST be present exactly once and MUST match `expected_host` (`127.0.0.1:<port>`).
/// - `Origin` may be absent (standard local CLI / non-browser HTTP clients); if present, there
///   MUST be at most one `Origin` header and it MUST strictly equal `expected_origin`
///   (`http://127.0.0.1:<port>`).
pub fn validate_dns_rebinding_headers(
    headers: &HeaderMap,
    expected_host: &str,
    expected_origin: &str,
) -> Result<(), &'static str> {
    let mut host_values = headers.get_all(header::HOST).iter();
    let Some(first_host) = host_values.next() else {
        return Err("missing Host header");
    };
    if host_values.next().is_some() {
        return Err("duplicate Host header");
    }
    let Ok(host_str) = first_host.to_str() else {
        return Err("non-ASCII Host header");
    };
    if !host_str.eq_ignore_ascii_case(expected_host) {
        return Err("Host header does not match bound loopback address");
    }

    let mut origin_values = headers.get_all(header::ORIGIN).iter();
    if let Some(first_origin) = origin_values.next() {
        if origin_values.next().is_some() {
            return Err("duplicate Origin header");
        }
        let Ok(origin_str) = first_origin.to_str() else {
            return Err("non-ASCII Origin header");
        };
        if !origin_str.eq_ignore_ascii_case(expected_origin) {
            return Err("Origin header rejected to prevent DNS rebinding / CSRF");
        }
    }

    Ok(())
}

async fn handle_http_request(
    req: Request<Incoming>,
    shared: Arc<BridgeSharedState>,
) -> Response<Full<Bytes>> {
    // 1. Strict DNS-rebinding defense BEFORE inspecting path or reading body.
    if let Err(reason) = validate_dns_rebinding_headers(
        req.headers(),
        &shared.expected_host,
        &shared.expected_origin,
    ) {
        return json_error_response(StatusCode::FORBIDDEN, reason);
    }

    // 2. Exact random UUID path match (reject any query string or alternate path).
    if req.uri().path() != shared.expected_path || req.uri().query().is_some() {
        return json_error_response(StatusCode::NOT_FOUND, "unknown MCP bridge endpoint path");
    }

    match *req.method() {
        Method::DELETE => empty_response(StatusCode::NO_CONTENT),
        Method::POST => handle_jsonrpc_post(req, shared).await,
        _ => json_error_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "MCP bridge only accepts POST and DELETE requests",
        ),
    }
}

async fn handle_jsonrpc_post(
    req: Request<Incoming>,
    shared: Arc<BridgeSharedState>,
) -> Response<Full<Bytes>> {
    let limited = Limited::new(req.into_body(), MAX_MCP_REQUEST_BODY_BYTES);
    let collected = match limited.collect().await {
        Ok(c) => c,
        Err(err) => {
            if err.is::<http_body_util::LengthLimitError>() {
                return json_error_response(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "MCP request body exceeds 4 MiB limit",
                );
            }
            return json_error_response(StatusCode::BAD_REQUEST, "failed to read request body");
        }
    };

    let body_bytes = collected.to_bytes();
    let message: JsonRpcInbound = match serde_json::from_slice(&body_bytes) {
        Ok(msg) => msg,
        Err(err) => {
            return jsonrpc_response(
                StatusCode::BAD_REQUEST,
                &json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": {
                        "code": -32700,
                        "message": format!("Parse error: {err}"),
                    }
                }),
            );
        }
    };

    if message.jsonrpc != "2.0" {
        return jsonrpc_response(
            StatusCode::BAD_REQUEST,
            &json!({
                "jsonrpc": "2.0",
                "id": message.id.unwrap_or(Value::Null),
                "error": {
                    "code": -32600,
                    "message": "Invalid Request: jsonrpc must be \"2.0\"",
                }
            }),
        );
    }

    // JSON-RPC notification (no `id`): acknowledge with HTTP 202 Accepted per MCP Streamable HTTP.
    let Some(req_id) = message.id else {
        return empty_response(StatusCode::ACCEPTED);
    };

    let response_value = dispatch_mcp_method(
        req_id,
        &message.method,
        message.params.unwrap_or(Value::Null),
        &shared,
    )
    .await;
    jsonrpc_response(StatusCode::OK, &response_value)
}

#[derive(Debug, Deserialize)]
struct JsonRpcInbound {
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

async fn dispatch_mcp_method(
    id: Value,
    method: &str,
    params: Value,
    shared: &Arc<BridgeSharedState>,
) -> Value {
    match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": MCP_SERVER_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        }),
        "ping" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {}
        }),
        "tools/list" => {
            let mut descriptors: Vec<McpToolDescriptor> = {
                let guard = shared
                    .tools
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.values().map(|h| h.descriptor()).collect()
            };
            descriptors.sort_by(|a, b| a.name.cmp(&b.name));
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": descriptors
                }
            })
        }
        "tools/call" => {
            let Some(tool_name) = params.get("name").and_then(Value::as_str) else {
                return jsonrpc_error_value(id, -32602, "tools/call requires string params.name");
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));

            let handler = {
                let guard = shared
                    .tools
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.get(tool_name).cloned()
            };

            let Some(handler) = handler else {
                return jsonrpc_error_value(id, -32602, &format!("unknown MCP tool: {tool_name}"));
            };

            match handler.call(arguments).await {
                Ok(output) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": output.text,
                        }],
                        "isError": output.is_error,
                    }
                }),
                Err(McpBridgeError::InvalidParams { message }) => {
                    jsonrpc_error_value(id, -32602, &message)
                }
                Err(err) => jsonrpc_error_value(id, -32603, &err.to_string()),
            }
        }
        _ => jsonrpc_error_value(id, -32601, &format!("Method not found: {method}")),
    }
}

fn jsonrpc_error_value(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn jsonrpc_response(status: StatusCode, payload: &Value) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    build_response(status, "application/json", body)
}

fn json_error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    let payload = json!({ "error": message });
    jsonrpc_response(status, &payload)
}

fn empty_response(status: StatusCode) -> Response<Full<Bytes>> {
    build_response(status, "application/json", Vec::new())
}

fn build_response(status: StatusCode, content_type: &str, body: Vec<u8>) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(body)));
    *response.status_mut() = status;
    if let Ok(ct) = header::HeaderValue::from_str(content_type) {
        response.headers_mut().insert(header::CONTENT_TYPE, ct);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderValue;

    #[test]
    fn dns_rebinding_header_validator_enforces_exact_loopback_host_and_origin() {
        let host = "127.0.0.1:45123";
        let origin = "http://127.0.0.1:45123";

        // Valid Host without Origin (typical local CLI client).
        let mut ok_cli = HeaderMap::new();
        ok_cli.insert(header::HOST, HeaderValue::from_static("127.0.0.1:45123"));
        assert!(validate_dns_rebinding_headers(&ok_cli, host, origin).is_ok());

        // Valid Host with matching loopback Origin.
        let mut ok_same_origin = ok_cli.clone();
        ok_same_origin.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://127.0.0.1:45123"),
        );
        assert!(validate_dns_rebinding_headers(&ok_same_origin, host, origin).is_ok());

        // Missing Host rejected.
        assert!(validate_dns_rebinding_headers(&HeaderMap::new(), host, origin).is_err());

        // Evil DNS-rebind Host rejected.
        let mut evil_host = HeaderMap::new();
        evil_host.insert(header::HOST, HeaderValue::from_static("evil.com:45123"));
        assert!(validate_dns_rebinding_headers(&evil_host, host, origin).is_err());

        // Wrong port on 127.0.0.1 rejected.
        let mut wrong_port = HeaderMap::new();
        wrong_port.insert(header::HOST, HeaderValue::from_static("127.0.0.1:9999"));
        assert!(validate_dns_rebinding_headers(&wrong_port, host, origin).is_err());

        // Cross-origin browser request rejected.
        let mut evil_origin = ok_cli.clone();
        evil_origin.insert(header::ORIGIN, HeaderValue::from_static("http://evil.com"));
        assert!(validate_dns_rebinding_headers(&evil_origin, host, origin).is_err());

        // Null origin rejected.
        let mut null_origin = ok_cli;
        null_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(validate_dns_rebinding_headers(&null_origin, host, origin).is_err());
    }
}
