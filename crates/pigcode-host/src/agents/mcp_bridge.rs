//! Local loopback-only Streamable HTTP MCP bridge built on `hyper` 1 (`127.0.0.1:0`,
//! random UUID path, strict `Host`/`Origin` DNS-rebinding defense) shared by Claude and ACP
//! adapters (RFC 02 §5.1).

use std::collections::HashMap;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode, header};
use hyper_util::rt::TokioIo;
use pigcode_protocol::{HostId, PermissionMode, RunId, ThreadId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{BoxFuture, CancelSignal};
use crate::storage::{StorageHandle, ThreadEventsQuery};

/// Canonical MCP protocol version advertised by the local Streamable HTTP bridge.
pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";

/// Default server name reported during MCP `initialize`.
pub const MCP_SERVER_NAME: &str = "pigcode-mcp-bridge";

/// Built-in read-only MCP tool name automatically allowed by [`crate::agents::approval::ApprovalBridge`].
pub const BUILTIN_TOOL_THREAD_READ: &str = "thread_read";

/// Maximum accepted HTTP request body size (`4 MiB`) on the local MCP bridge.
pub const MAX_MCP_REQUEST_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Maximum serialized outbound HTTP response size (`4 MiB`) returned by MCP `tools/call`.
pub const MAX_MCP_RESPONSE_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Reserved URL sub-route prefix used for per-run session tokens (`/mcp/<uuid>/s/<session_token>`).
const SESSION_SUBROUTE_SEGMENT: &str = "s";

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

    /// Derives a run-scoped session endpoint (`/mcp/<uuid>/s/<session_token>`).
    #[must_use]
    pub fn for_session_token(&self, session_token: &str) -> Self {
        let suffix = format!("/{SESSION_SUBROUTE_SEGMENT}/{session_token}");
        Self {
            addr: self.addr,
            path: format!("{}{suffix}", self.path),
            url: format!("{}{suffix}", self.url),
        }
    }

    /// Derives a pluggable sub-route endpoint (`/mcp/<uuid>/<prefix>`).
    #[must_use]
    pub fn for_subroute(&self, prefix: &str) -> Self {
        let suffix = format!("/{prefix}");
        Self {
            addr: self.addr,
            path: format!("{}{suffix}", self.path),
            url: format!("{}{suffix}", self.url),
        }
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

/// Multimodal content block returned inside an MCP `tools/call` result (`2025-03-26`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum McpContentBlock {
    Text {
        text: String,
    },
    Image {
        #[serde(rename = "data")]
        data_base64: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

/// Result returned by an [`McpToolHandler`] invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpToolOutput {
    pub content: Vec<McpContentBlock>,
    #[serde(default)]
    pub is_error: bool,
}

impl McpToolOutput {
    /// Constructs a successful single-text tool output (backward-compatible constructor).
    #[must_use]
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            content: vec![McpContentBlock::Text { text: text.into() }],
            is_error: false,
        }
    }

    /// Constructs an error single-text tool output reported to the calling Agent.
    #[must_use]
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            content: vec![McpContentBlock::Text { text: text.into() }],
            is_error: true,
        }
    }

    /// Constructs a successful multimodal tool output (e.g. text + base64 screenshot image).
    #[must_use]
    pub fn ok_blocks(content: Vec<McpContentBlock>) -> Self {
        Self {
            content,
            is_error: false,
        }
    }

    /// Constructs an error multimodal tool output.
    #[must_use]
    pub fn error_blocks(content: Vec<McpContentBlock>) -> Self {
        Self {
            content,
            is_error: true,
        }
    }

    /// Joins all text blocks into a concise string (useful for diagnostics and tests).
    #[must_use]
    pub fn text_summary(&self) -> String {
        let mut out = String::new();
        for block in &self.content {
            if let McpContentBlock::Text { text } = block {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(text);
            }
        }
        out
    }
}

/// Per-run execution context bound to a session-scoped MCP endpoint (`/mcp/<uuid>/s/<session_token>`).
#[derive(Clone)]
pub struct ToolCallContext {
    pub host_id: HostId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub bot_id: Option<String>,
    pub initiator_kind: String,
    pub root_run_id: Option<RunId>,
    pub handoff_depth: u8,
    pub permission_mode: Option<PermissionMode>,
    pub plan_mode: bool,
    pub workspace_path: Option<PathBuf>,
    pub cancel: CancelSignal,
    pub activity_heartbeat: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl fmt::Debug for ToolCallContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolCallContext")
            .field("host_id", &self.host_id)
            .field("thread_id", &self.thread_id)
            .field("run_id", &self.run_id)
            .field("bot_id", &self.bot_id)
            .field("initiator_kind", &self.initiator_kind)
            .field("root_run_id", &self.root_run_id)
            .field("handoff_depth", &self.handoff_depth)
            .field("permission_mode", &self.permission_mode)
            .field("plan_mode", &self.plan_mode)
            .field("workspace_path", &self.workspace_path)
            .field("has_activity_heartbeat", &self.activity_heartbeat.is_some())
            .finish()
    }
}

impl ToolCallContext {
    /// Signals host run liveness so long-running MCP tool calls do not trigger false stall alarms.
    pub fn touch_activity(&self) {
        if let Some(ref hb) = self.activity_heartbeat {
            hb();
        }
    }
}

/// Extensible async tool handler registered on [`McpBridge`].
pub trait McpToolHandler: Send + Sync {
    /// Tool metadata advertised by `tools/list`.
    fn descriptor(&self) -> McpToolDescriptor;

    /// Trusted handler metadata used by Bot sessions deciding whether owner review is required.
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::External {
            destructive_hint: false,
        }
    }

    /// Executes the tool call with the JSON `arguments` object from `tools/call`.
    fn call<'a>(&'a self, arguments: Value)
    -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>>;

    /// Executes the tool call with per-run [`ToolCallContext`] when invoked via a run-scoped
    /// session route (`/mcp/<uuid>/s/<session_token>`). Defaults to [`Self::call`] so existing
    /// handlers remain 100% compatible without changes.
    fn call_with_context<'a>(
        &'a self,
        _ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        self.call(arguments)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpToolEffect {
    /// Implemented by Pigcode with its own Bot permissions.
    HostManaged,
    ReadOnly,
    /// External read-only / non-mutating tool (audited in Bot sessions, not blocked as irreversible).
    ExternalReadOnly,
    External {
        destructive_hint: bool,
    },
}

pub(crate) trait McpToolGate: Send + Sync {
    fn check<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        handler: &'a dyn McpToolHandler,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<(), McpToolOutput>>;
}

#[derive(Clone)]
struct McpSession {
    context: ToolCallContext,
    gate: Option<Arc<dyn McpToolGate>>,
}

/// Pluggable HTTP sub-route handler mounted beneath `/mcp/<uuid>/<prefix>` on [`McpBridge`].
///
/// Requests routed here have already passed strict loopback `Host`/`Origin` DNS-rebinding checks
/// and the `4 MiB` inbound body cap. `subpath` is the remaining path segment after
/// `/mcp/<uuid>/<prefix>` (for example `""` or `"/relay-token"`).
pub trait McpSubrouteHandler: Send + Sync {
    fn handle<'a>(
        &'a self,
        method: Method,
        subpath: &'a str,
        headers: &'a HeaderMap,
        body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>>;

    fn handle_in_session<'a>(
        &'a self,
        _ctx: &'a ToolCallContext,
        _method: Method,
        _body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async {
            json_error_response(StatusCode::NOT_FOUND, "unknown run-scoped MCP route")
        })
    }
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
    fn effect(&self) -> McpToolEffect {
        McpToolEffect::ReadOnly
    }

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

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move {
            if let Some(ref caller_bot_id) = ctx.bot_id {
                let thread_id_str = arguments
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| McpBridgeError::InvalidParams {
                        message: "threadId must be a non-empty string".to_owned(),
                    })?;
                let target_tid = ThreadId(thread_id_str.to_owned());
                let owner_bot =
                    self.storage
                        .get_bot_by_thread(&target_tid)
                        .await
                        .map_err(|err| McpBridgeError::ToolExecution {
                            message: err.to_string(),
                        })?;
                if owner_bot.as_ref().map(|b| b.id.0.as_str()) != Some(caller_bot_id.as_str()) {
                    return Ok(McpToolOutput::error(
                        "forbidden: Bot sessions may only inspect threads owned by the same Bot",
                    ));
                }
                if matches!(ctx.initiator_kind.as_str(), "channel" | "handoff")
                    && target_tid != ctx.thread_id
                {
                    return Ok(McpToolOutput::error(
                        "forbidden: external channel or handoff turns cannot inspect other Bot threads",
                    ));
                }
            }
            self.call(arguments).await
        })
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

struct RegisteredRun {
    activation_id: Uuid,
    context: ToolCallContext,
    subroute: Option<String>,
    gate: Option<Arc<dyn McpToolGate>>,
    revoked: watch::Sender<()>,
}

type ThreadSubrouteSlot = Arc<RwLock<Option<RegisteredRun>>>;

struct BridgeSharedState {
    expected_host: String,
    expected_origin: String,
    expected_path: String,
    require_session_tokens: std::sync::atomic::AtomicBool,
    tools: RwLock<HashMap<String, Arc<dyn McpToolHandler>>>,
    sessions: RwLock<HashMap<String, RegisteredRun>>,
    /// Stable per-`(thread_id, subroute_prefix)` token URL so persistent Agent subprocesses
    /// (Claude / Codex / ACP) can reuse their warm process across turns without invalidating
    /// `mcp_fingerprint`, while per-turn authorization still opens/closes strictly per run.
    thread_subroute_tokens: RwLock<HashMap<(String, String), String>>,
    thread_subroute_slots: RwLock<HashMap<String, ThreadSubrouteSlot>>,
    subroutes: RwLock<HashMap<String, Arc<dyn McpSubrouteHandler>>>,
}

/// Cloneable registration handle for a running [`McpBridge`], enabling independent subsystems
/// (`RunScheduler`, Computer Use, Bots) to register tools, issue per-run session tokens, and
/// mount pluggable sub-routes without owning the HTTP server lifecycle.
#[derive(Clone)]
pub struct McpBridgeHandle {
    endpoint: McpBridgeEndpoint,
    shared: Arc<BridgeSharedState>,
}

impl fmt::Debug for McpBridgeHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpBridgeHandle")
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

/// RAII lease for a per-run session token route (`/mcp/<uuid>/s/<session_token>`).
/// Automatically revokes the token when dropped (or explicitly via [`Self::revoke`]).
pub struct McpSessionLease {
    token: String,
    endpoint: McpBridgeEndpoint,
    shared: Arc<BridgeSharedState>,
    revoked: bool,
}

impl fmt::Debug for McpSessionLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpSessionLease")
            .field("revoked", &self.revoked)
            .finish()
    }
}

impl McpSessionLease {
    /// Returns the opaque per-run session token string.
    #[must_use]
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Returns the derived session-scoped [`McpBridgeEndpoint`] (`/mcp/<uuid>/s/<session_token>`).
    #[must_use]
    pub fn endpoint(&self) -> &McpBridgeEndpoint {
        &self.endpoint
    }

    /// Updates the active `run_id` and `cancel` signal associated with a long-lived non-Bot
    /// thread session lease so multi-turn ACP sessions keep a stable `/s/<session_token>` URL
    /// without restarting the live subprocess on every turn.
    pub fn update_run_context(&self, run_id: RunId, cancel: CancelSignal) {
        self.modify_context(|ctx| {
            ctx.run_id = run_id;
            ctx.cancel = cancel;
        });
    }

    /// Keep the stable endpoint while publishing a turn's identity and policy together.
    pub(crate) fn modify_context(&self, update: impl FnOnce(&mut ToolCallContext)) {
        if self.revoked {
            return;
        }
        let mut guard = self
            .shared
            .sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(session) = guard.get_mut(&self.token) {
            update(&mut session.context);
        }
    }

    /// Immediately revokes this session token from the bridge.
    pub fn revoke(mut self) {
        self.revoke_inner();
    }

    fn revoke_inner(&mut self) {
        if !self.revoked {
            self.revoked = true;
            let mut guard = self
                .shared
                .sessions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(run) = guard.remove(&self.token) {
                let _notified = run.revoked.send(()).is_ok();
            }
        }
    }
}

impl Drop for McpSessionLease {
    fn drop(&mut self) {
        self.revoke_inner();
    }
}

/// Per-run RAII activation guard for a thread-stable subroute endpoint
/// (`/mcp/<uuid>/s/<thread_subroute_token>/<prefix>`).
///
/// The endpoint URL stays stable across turns of the same thread (preserving persistent CLI
/// subprocess reuse), while dropping this guard immediately clears the active `ToolCallContext`
/// and revokes any in-flight tool calls until the next run activates the slot.
pub struct McpSubrouteTurnGuard {
    endpoint: McpBridgeEndpoint,
    slot: ThreadSubrouteSlot,
    activation_id: Uuid,
    deactivated: bool,
}

impl fmt::Debug for McpSubrouteTurnGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpSubrouteTurnGuard")
            .field("deactivated", &self.deactivated)
            .finish()
    }
}

impl McpSubrouteTurnGuard {
    #[must_use]
    pub fn endpoint(&self) -> &McpBridgeEndpoint {
        &self.endpoint
    }

    fn deactivate_inner(&mut self) {
        if !self.deactivated {
            self.deactivated = true;
            let mut guard = self
                .slot
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard
                .as_ref()
                .is_some_and(|active| active.activation_id == self.activation_id)
            {
                let old = guard.take();
                if let Some(run) = old {
                    let _notified = run.revoked.send(()).is_ok();
                }
            }
        }
    }
}

impl Drop for McpSubrouteTurnGuard {
    fn drop(&mut self) {
        self.deactivate_inner();
    }
}

impl McpBridgeHandle {
    /// Returns the base bound endpoint (`/mcp/<uuid>`).
    #[must_use]
    pub fn endpoint(&self) -> McpBridgeEndpoint {
        self.endpoint.clone()
    }

    /// Requires every `/mcp/<uuid>` client to authenticate via a per-run `/s/<session_token>`
    /// lease, rejecting unauthenticated downgrade calls to the base `/mcp/<uuid>` route with HTTP
    /// 401. Called automatically when `BotService` is mounted on the host.
    pub fn enforce_session_tokens(&self) {
        self.shared
            .require_session_tokens
            .store(true, std::sync::atomic::Ordering::Release);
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

    /// Unregisters a previously registered MCP tool handler by name.
    pub fn unregister_tool(&self, name: &str) -> bool {
        let mut guard = self
            .shared
            .tools
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(name).is_some()
    }

    /// Issues an opaque per-run session token route (`/mcp/<uuid>/s/<session_token>`) bound to
    /// `ctx`, returning an RAII [`McpSessionLease`] that revokes automatically on drop.
    #[must_use]
    pub fn issue_session_token(&self, ctx: ToolCallContext) -> McpSessionLease {
        self.register_run(ctx, None, None)
    }

    pub(crate) fn issue_session_token_with_gate(
        &self,
        context: ToolCallContext,
        gate: Option<Arc<dyn McpToolGate>>,
    ) -> McpSessionLease {
        self.register_run(context, None, gate)
    }

    /// Issues a credential exclusively for this mounted subroute and run.
    pub fn issue_subroute_session(
        &self,
        ctx: ToolCallContext,
        prefix: &str,
    ) -> Result<McpSessionLease, McpBridgeError> {
        if !self
            .shared
            .subroutes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(prefix)
        {
            return Err(McpBridgeError::InvalidParams {
                message: "unknown MCP subroute".into(),
            });
        }
        Ok(self.register_run(ctx, Some(prefix), None))
    }

    /// Activates a per-run [`ToolCallContext`] on a thread-stable subroute URL
    /// (`/mcp/<uuid>/s/<thread_subroute_token>/<prefix>`).
    ///
    /// Subsequent turns on the same `(thread_id, prefix)` receive the exact same URL (so
    /// persistent Claude/Codex/ACP subprocesses are reused instead of killed every turn), while
    /// dropping the returned [`McpSubrouteTurnGuard`] immediately disables the route between turns.
    pub fn activate_thread_subroute(
        &self,
        ctx: ToolCallContext,
        prefix: &str,
    ) -> Result<McpSubrouteTurnGuard, McpBridgeError> {
        if !self
            .shared
            .subroutes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(prefix)
        {
            return Err(McpBridgeError::InvalidParams {
                message: "unknown MCP subroute".into(),
            });
        }
        let key = (ctx.thread_id.0.clone(), prefix.to_owned());
        let token = {
            let mut tokens = self
                .shared
                .thread_subroute_tokens
                .write()
                .unwrap_or_else(|p| p.into_inner());
            tokens
                .entry(key)
                .or_insert_with(|| Uuid::new_v4().simple().to_string())
                .clone()
        };
        let slot = {
            let mut slots = self
                .shared
                .thread_subroute_slots
                .write()
                .unwrap_or_else(|p| p.into_inner());
            Arc::clone(
                slots
                    .entry(token.clone())
                    .or_insert_with(|| Arc::new(RwLock::new(None))),
            )
        };
        let activation_id = Uuid::new_v4();
        {
            let mut active = slot.write().unwrap_or_else(|p| p.into_inner());
            if let Some(prev) = active.replace(RegisteredRun {
                activation_id,
                context: ctx,
                subroute: Some(prefix.to_owned()),
                gate: None,
                revoked: watch::channel(()).0,
            }) {
                let _notified = prev.revoked.send(()).is_ok();
            }
        }
        let endpoint = self.endpoint.for_session_token(&token).for_subroute(prefix);
        Ok(McpSubrouteTurnGuard {
            endpoint,
            slot,
            activation_id,
            deactivated: false,
        })
    }

    /// Updates `permission_mode` / `plan_mode` on all active thread-stable subroute slots for
    /// `thread_id` so mid-turn policy transitions take effect immediately for subsequent MCP calls.
    pub fn update_thread_subroute_policy(
        &self,
        thread_id: &ThreadId,
        permission_mode: Option<PermissionMode>,
        plan_mode: Option<bool>,
    ) {
        let tokens: Vec<String> = {
            let guard = self
                .shared
                .thread_subroute_tokens
                .read()
                .unwrap_or_else(|p| p.into_inner());
            guard
                .iter()
                .filter(|((tid, _), _)| tid == &thread_id.0)
                .map(|(_, tok)| tok.clone())
                .collect()
        };
        if tokens.is_empty() {
            return;
        }
        let slots: Vec<ThreadSubrouteSlot> = {
            let guard = self
                .shared
                .thread_subroute_slots
                .read()
                .unwrap_or_else(|p| p.into_inner());
            tokens
                .iter()
                .filter_map(|tok| guard.get(tok).cloned())
                .collect()
        };
        for slot in slots {
            let mut active = slot.write().unwrap_or_else(|p| p.into_inner());
            if let Some(reg) = active.as_mut() {
                if let Some(mode) = permission_mode {
                    reg.context.permission_mode = Some(mode);
                }
                if let Some(plan) = plan_mode {
                    reg.context.plan_mode = plan;
                }
            }
        }
    }

    /// Removes all thread-stable subroute tokens and slots associated with `thread_id`, revoking
    /// any still-active turn contexts.
    pub fn remove_thread_subroutes(&self, thread_id: &ThreadId) {
        let removed_tokens: Vec<String> = {
            let mut tokens = self
                .shared
                .thread_subroute_tokens
                .write()
                .unwrap_or_else(|p| p.into_inner());
            let keys: Vec<(String, String)> = tokens
                .keys()
                .filter(|(tid, _)| tid == &thread_id.0)
                .cloned()
                .collect();
            keys.into_iter().filter_map(|k| tokens.remove(&k)).collect()
        };
        if removed_tokens.is_empty() {
            return;
        }
        let removed_slots: Vec<ThreadSubrouteSlot> = {
            let mut slots = self
                .shared
                .thread_subroute_slots
                .write()
                .unwrap_or_else(|p| p.into_inner());
            removed_tokens
                .iter()
                .filter_map(|tok| slots.remove(tok))
                .collect()
        };
        for slot in removed_slots {
            let mut active = slot.write().unwrap_or_else(|p| p.into_inner());
            if let Some(run) = active.take() {
                let _notified = run.revoked.send(()).is_ok();
            }
        }
    }

    fn register_run(
        &self,
        ctx: ToolCallContext,
        subroute: Option<&str>,
        gate: Option<Arc<dyn McpToolGate>>,
    ) -> McpSessionLease {
        let token = Uuid::new_v4().simple().to_string();
        let mut endpoint = self.endpoint.for_session_token(&token);
        if let Some(prefix) = subroute {
            endpoint = endpoint.for_subroute(prefix);
        }
        {
            let mut guard = self
                .shared
                .sessions
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(
                token.clone(),
                RegisteredRun {
                    activation_id: Uuid::new_v4(),
                    context: ctx,
                    subroute: subroute.map(str::to_owned),
                    gate,
                    revoked: watch::channel(()).0,
                },
            );
        }
        McpSessionLease {
            token,
            endpoint,
            shared: Arc::clone(&self.shared),
            revoked: false,
        }
    }

    /// Explicitly revokes a session token by value.
    pub fn revoke_session_token(&self, token: &str) -> bool {
        let mut guard = self
            .shared
            .sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(token).is_some()
    }

    /// Mounts a pluggable HTTP sub-route handler beneath `/mcp/<uuid>/<prefix>` (for example
    /// `BotToolRelay` or subsystem-scoped MCP endpoints). Rejects empty, malformed, or reserved
    /// (`"s"`) prefixes.
    pub fn mount_subroute(
        &self,
        prefix: impl Into<String>,
        handler: Arc<dyn McpSubrouteHandler>,
    ) -> Result<McpBridgeEndpoint, McpBridgeError> {
        let prefix = prefix.into();
        validate_subroute_prefix(&prefix)?;
        let derived = self.endpoint.for_subroute(&prefix);
        let mut guard = self
            .shared
            .subroutes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(prefix, handler);
        Ok(derived)
    }

    /// Unmounts a previously mounted pluggable sub-route prefix.
    pub fn unmount_subroute(&self, prefix: &str) -> bool {
        let mut guard = self
            .shared
            .subroutes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(prefix).is_some()
    }
}

fn validate_subroute_prefix(prefix: &str) -> Result<(), McpBridgeError> {
    if prefix.is_empty()
        || prefix == SESSION_SUBROUTE_SEGMENT
        || !prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(McpBridgeError::InvalidParams {
            message: format!(
                "invalid MCP subroute prefix `{prefix}`: must be non-empty ASCII [a-zA-Z0-9_-] and not reserved `s`"
            ),
        });
    }
    Ok(())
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
            require_session_tokens: std::sync::atomic::AtomicBool::new(false),
            tools: RwLock::new(HashMap::new()),
            sessions: RwLock::new(HashMap::new()),
            thread_subroute_tokens: RwLock::new(HashMap::new()),
            thread_subroute_slots: RwLock::new(HashMap::new()),
            subroutes: RwLock::new(HashMap::new()),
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

    /// Returns a cloneable [`McpBridgeHandle`] for registering tools, issuing per-run session
    /// tokens, and mounting pluggable sub-routes without transferring server ownership.
    #[must_use]
    pub fn handle(&self) -> McpBridgeHandle {
        McpBridgeHandle {
            endpoint: self.endpoint.clone(),
            shared: Arc::clone(&self.shared),
        }
    }

    /// Registers an MCP tool handler exposed via `tools/list` and `tools/call`.
    pub fn register_tool(&self, handler: Arc<dyn McpToolHandler>) {
        self.handle().register_tool(handler);
    }

    /// Unregisters a previously registered MCP tool handler by name.
    pub fn unregister_tool(&self, name: &str) -> bool {
        self.handle().unregister_tool(name)
    }

    /// Issues a per-run session token sub-route (`/mcp/<uuid>/s/<session_token>`) bound to `ctx`.
    #[must_use]
    pub fn issue_session_token(&self, ctx: ToolCallContext) -> McpSessionLease {
        self.handle().issue_session_token(ctx)
    }

    /// Revokes a previously issued session token by value.
    pub fn revoke_session_token(&self, token: &str) -> bool {
        self.handle().revoke_session_token(token)
    }

    /// Mounts a pluggable HTTP sub-route handler beneath `/mcp/<uuid>/<prefix>`.
    pub fn mount_subroute(
        &self,
        prefix: impl Into<String>,
        handler: Arc<dyn McpSubrouteHandler>,
    ) -> Result<McpBridgeEndpoint, McpBridgeError> {
        self.handle().mount_subroute(prefix, handler)
    }

    /// Unmounts a previously mounted pluggable sub-route prefix.
    pub fn unmount_subroute(&self, prefix: &str) -> bool {
        self.handle().unmount_subroute(prefix)
    }

    /// Returns the bound endpoint metadata (`addr`, random `/mcp/<uuid>` path, and full URL).
    #[must_use]
    pub fn endpoint(&self) -> McpBridgeEndpoint {
        self.endpoint.clone()
    }

    /// Gracefully shuts down the local MCP HTTP listener, awaits its accept task, and clears all
    /// registered tools, sessions, and sub-routes to break any `Arc` reference cycles.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.server_task.take()
            && let Err(err) = handle.await
        {
            debug!(error = %err, "MCP bridge server task ended with join error");
        }
        self.clear_registrations();
    }

    fn clear_registrations(&self) {
        self.shared
            .tools
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.shared
            .sessions
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.shared
            .subroutes
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

impl Drop for McpBridge {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.server_task.take() {
            handle.abort();
        }
        self.clear_registrations();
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

enum ResolvedBridgeRoute {
    BaseMcp,
    SessionMcp(McpSession),
    Pluggable {
        handler: Arc<dyn McpSubrouteHandler>,
        subpath: String,
        session: Option<(ToolCallContext, watch::Receiver<()>)>,
    },
}

fn resolve_bridge_route(path: &str, shared: &BridgeSharedState) -> Option<ResolvedBridgeRoute> {
    let suffix = path.strip_prefix(&shared.expected_path)?;
    if suffix.is_empty() {
        return Some(ResolvedBridgeRoute::BaseMcp);
    }
    let after_slash = suffix.strip_prefix('/')?;
    if after_slash.is_empty() {
        return None;
    }

    let (first_seg, rest) = match after_slash.find('/') {
        Some(idx) => (&after_slash[..idx], &after_slash[idx..]),
        None => (after_slash, ""),
    };

    if first_seg == SESSION_SUBROUTE_SEGMENT {
        let suffix = rest.strip_prefix('/')?;
        let (token, route) = suffix
            .split_once('/')
            .map_or((suffix, None), |(token, route)| (token, Some(route)));
        {
            let sessions = shared.sessions.read().unwrap_or_else(|p| p.into_inner());
            if let Some(registered) = sessions.get(token) {
                let ctx = &registered.context;
                if registered.subroute.as_deref() != route {
                    return None;
                }
                return match route {
                    None => Some(ResolvedBridgeRoute::SessionMcp(McpSession {
                        context: ctx.clone(),
                        gate: registered.gate.clone(),
                    })),
                    Some(prefix) => {
                        if ctx.cancel.is_cancelled() {
                            return None;
                        }
                        Some(ResolvedBridgeRoute::Pluggable {
                            handler: shared
                                .subroutes
                                .read()
                                .unwrap_or_else(|p| p.into_inner())
                                .get(prefix)?
                                .clone(),
                            subpath: String::new(),
                            session: Some((ctx.clone(), registered.revoked.subscribe())),
                        })
                    }
                };
            }
        }
        let slot = shared
            .thread_subroute_slots
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(token)
            .cloned()?;
        let active_guard = slot.read().unwrap_or_else(|p| p.into_inner());
        let registered = active_guard.as_ref()?;
        let ctx = &registered.context;
        if registered.subroute.as_deref() != route || ctx.cancel.is_cancelled() {
            return None;
        }
        let prefix = route?;
        return Some(ResolvedBridgeRoute::Pluggable {
            handler: shared
                .subroutes
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .get(prefix)?
                .clone(),
            subpath: String::new(),
            session: Some((ctx.clone(), registered.revoked.subscribe())),
        });
    }

    let handler = {
        let guard = shared
            .subroutes
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(first_seg).cloned()
    }?;
    Some(ResolvedBridgeRoute::Pluggable {
        handler,
        subpath: rest.to_owned(),
        session: None,
    })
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

    // 2. Reject any query string and match exact base path, session token route, or pluggable sub-route.
    let route = if req.uri().query().is_none() {
        resolve_bridge_route(req.uri().path(), &shared)
    } else {
        None
    };
    let Some(route) = route else {
        // On a closing HTTP/1 connection, unread POST bytes can turn the 404
        // into a TCP reset on Windows. Discard bounded input without dispatch.
        let mut body = Limited::new(req.into_body(), MAX_MCP_REQUEST_BODY_BYTES);
        let discard = async { while let Some(Ok(_)) = body.frame().await {} };
        if tokio::time::timeout(std::time::Duration::from_secs(1), discard)
            .await
            .is_err()
        {
            debug!("timed out discarding the body of an unknown MCP route");
        }
        return json_error_response(StatusCode::NOT_FOUND, "unknown MCP bridge endpoint path");
    };

    match route {
        ResolvedBridgeRoute::BaseMcp => {
            if shared
                .require_session_tokens
                .load(std::sync::atomic::Ordering::Acquire)
            {
                return json_error_response(
                    StatusCode::UNAUTHORIZED,
                    "MCP bridge requires an active per-run session token",
                );
            }
            match *req.method() {
                Method::DELETE => empty_response(StatusCode::NO_CONTENT),
                Method::POST => handle_jsonrpc_post(req, shared, None).await,
                _ => json_error_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "MCP bridge only accepts POST and DELETE requests",
                ),
            }
        }
        ResolvedBridgeRoute::SessionMcp(ctx) => match *req.method() {
            Method::DELETE => empty_response(StatusCode::NO_CONTENT),
            Method::POST => handle_jsonrpc_post(req, shared, Some(ctx)).await,
            _ => json_error_response(
                StatusCode::METHOD_NOT_ALLOWED,
                "MCP bridge only accepts POST and DELETE requests",
            ),
        },
        ResolvedBridgeRoute::Pluggable {
            handler,
            subpath,
            session,
        } => {
            let method = req.method().clone();
            let headers = req.headers().clone();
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
                    return json_error_response(
                        StatusCode::BAD_REQUEST,
                        "failed to read request body",
                    );
                }
            };
            if let Some((ctx, mut revocation)) = session {
                ctx.touch_activity();
                let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(30));
                heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                heartbeat.tick().await;
                let call = handler.handle_in_session(&ctx, method, collected.to_bytes());
                tokio::pin!(call);
                let resp = loop {
                    tokio::select! {
                        biased;
                        () = ctx.cancel.cancelled() => {
                            break json_error_response(StatusCode::FORBIDDEN, "运行已取消");
                        }
                        _ = revocation.changed() => {
                            break json_error_response(StatusCode::FORBIDDEN, "运行授权已结束");
                        }
                        _ = heartbeat.tick() => {
                            ctx.touch_activity();
                        }
                        response = &mut call => {
                            break response;
                        }
                    }
                };
                ctx.touch_activity();
                return resp;
            }
            handler
                .handle(method, &subpath, &headers, collected.to_bytes())
                .await
        }
    }
}

async fn handle_jsonrpc_post(
    req: Request<Incoming>,
    shared: Arc<BridgeSharedState>,
    session_ctx: Option<McpSession>,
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
        session_ctx.as_ref(),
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
    session_ctx: Option<&McpSession>,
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
            let allow_bot_tools = session_ctx.is_none_or(|s| s.context.bot_id.is_some());
            let mut descriptors: Vec<McpToolDescriptor> = {
                let guard = shared
                    .tools
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard
                    .values()
                    .map(|h| h.descriptor())
                    .filter(|desc| allow_bot_tools || !desc.name.starts_with("bot_"))
                    .collect()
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

            if session_ctx.is_none() && tool_name.starts_with("bot_") {
                return encode_tool_call_response(
                    id,
                    McpToolOutput::error("Bot MCP tools require a valid per-run session token"),
                );
            }

            if matches!(handler.effect(), McpToolEffect::External { .. })
                && session_ctx.is_some_and(|session| {
                    session.context.bot_id.is_some() && session.gate.is_none()
                })
            {
                return encode_tool_call_response(
                    id,
                    McpToolOutput::error("External MCP tools require a policy-checked session"),
                );
            }

            let call_res = match session_ctx {
                Some(session) => {
                    if let Some(gate) = &session.gate {
                        if let Err(output) = gate
                            .check(&session.context, handler.as_ref(), &arguments)
                            .await
                        {
                            return encode_tool_call_response(id, output);
                        }
                        if session.context.cancel.is_cancelled() {
                            return encode_tool_call_response(
                                id,
                                McpToolOutput::error("Bot run was canceled"),
                            );
                        }
                    }
                    handler.call_with_context(&session.context, arguments).await
                }
                None => handler.call(arguments).await,
            };

            match call_res {
                Ok(output) => encode_tool_call_response(id, output),
                Err(McpBridgeError::InvalidParams { message }) => {
                    jsonrpc_error_value(id, -32602, &message)
                }
                Err(err) => jsonrpc_error_value(id, -32603, &err.to_string()),
            }
        }
        _ => jsonrpc_error_value(id, -32601, &format!("Method not found: {method}")),
    }
}

/// Encodes a `tools/call` [`McpToolOutput`] into a JSON-RPC 2.0 response envelope while enforcing
/// the outbound `<= 4 MiB` ([`MAX_MCP_RESPONSE_BODY_BYTES`]) guardrail.
fn encode_tool_call_response(id: Value, output: McpToolOutput) -> Value {
    let envelope = json!({
        "jsonrpc": "2.0",
        "id": id.clone(),
        "result": {
            "content": output.content,
            "isError": output.is_error,
        }
    });
    let encoded_len = serde_json::to_vec(&envelope).map_or(usize::MAX, |v| v.len());
    if encoded_len > MAX_MCP_RESPONSE_BODY_BYTES {
        let message = format!(
            "MCP tool output exceeds 4 MiB outbound limit ({encoded_len} bytes > {MAX_MCP_RESPONSE_BODY_BYTES} bytes)"
        );
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [McpContentBlock::Text { text: message }],
                "isError": true,
            }
        });
    }
    envelope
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

    struct ContextEchoTool;

    impl McpToolHandler for ContextEchoTool {
        fn effect(&self) -> McpToolEffect {
            McpToolEffect::ReadOnly
        }

        fn descriptor(&self) -> McpToolDescriptor {
            McpToolDescriptor {
                name: "ctx_echo".to_owned(),
                description: "Echoes multimodal content and ToolCallContext metadata".to_owned(),
                input_schema: json!({ "type": "object" }),
            }
        }

        fn call<'a>(
            &'a self,
            arguments: Value,
        ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
            Box::pin(async move {
                if arguments
                    .get("oversized")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    return Ok(McpToolOutput::ok(
                        "x".repeat(MAX_MCP_RESPONSE_BODY_BYTES + 64),
                    ));
                }
                Ok(McpToolOutput::ok("no-context"))
            })
        }

        fn call_with_context<'a>(
            &'a self,
            ctx: &'a ToolCallContext,
            _arguments: Value,
        ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
            Box::pin(async move {
                Ok(McpToolOutput::ok_blocks(vec![
                    McpContentBlock::Text {
                        text: format!(
                            "host={} thread={} run={} bot={:?} init={} depth={}",
                            ctx.host_id.0,
                            ctx.thread_id.0,
                            ctx.run_id.0,
                            ctx.bot_id,
                            ctx.initiator_kind,
                            ctx.handoff_depth
                        ),
                    },
                    McpContentBlock::Image {
                        data_base64: "iVBORw0KGgo=".to_owned(),
                        mime_type: "image/png".to_owned(),
                    },
                ]))
            })
        }
    }

    struct EchoSubroute;

    impl McpSubrouteHandler for EchoSubroute {
        fn handle<'a>(
            &'a self,
            method: Method,
            subpath: &'a str,
            _headers: &'a HeaderMap,
            body: Bytes,
        ) -> BoxFuture<'a, Response<Full<Bytes>>> {
            let method_str = method.to_string();
            let subpath_owned = subpath.to_owned();
            let body_str = String::from_utf8_lossy(&body).into_owned();
            Box::pin(async move {
                jsonrpc_response(
                    StatusCode::OK,
                    &json!({
                        "method": method_str,
                        "subpath": subpath_owned,
                        "body": body_str,
                    }),
                )
            })
        }
    }

    async fn send_raw_http_post(addr: SocketAddr, path: &str, body: &str) -> (u16, Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect bridge");
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            addr.port(),
            body.len()
        );
        stream.write_all(req.as_bytes()).await.expect("write req");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read resp");
        let text = String::from_utf8_lossy(&raw);
        let (head, payload) = text.split_once("\r\n\r\n").expect("http split");
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .expect("http status");
        let parsed: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
        (status, parsed)
    }

    #[tokio::test]
    async fn mcp_bridge_supports_multimodal_output_session_tokens_subroutes_and_4mib_guardrail() {
        let bridge = McpBridge::start().await.expect("start bridge");
        bridge.register_tool(Arc::new(ContextEchoTool));

        let ep = bridge.endpoint();

        // 1. Base route falls back to `call` (no session context).
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ctx_echo", "arguments": {} }
        })
        .to_string();
        let (status, resp) = send_raw_http_post(ep.addr, &ep.path, &call_body).await;
        assert_eq!(status, 200);
        assert_eq!(resp["result"]["content"][0]["type"], "text");
        assert_eq!(resp["result"]["content"][0]["text"], "no-context");
        assert_eq!(resp["result"]["isError"], false);

        // 2. Outbound > 4 MiB payload is capped cleanly as an error result.
        let big_body = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "ctx_echo", "arguments": { "oversized": true } }
        })
        .to_string();
        let (status, resp) = send_raw_http_post(ep.addr, &ep.path, &big_body).await;
        assert_eq!(status, 200);
        assert_eq!(resp["result"]["isError"], true);
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("4 MiB")
        );

        // 3. Per-run session token sub-route passes full `ToolCallContext` & returns multimodal blocks.
        let (_ctrl, cancel) = crate::agents::adapter::CancelSignal::channel();
        let lease = bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-1".to_owned()),
            thread_id: ThreadId("th-1".to_owned()),
            run_id: RunId("run-1".to_owned()),
            bot_id: Some("bot-alpha".to_owned()),
            initiator_kind: "bot".to_owned(),
            root_run_id: Some(RunId("run-root".to_owned())),
            handoff_depth: 2,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });
        let session_path = lease.endpoint().path.clone();
        let (status, resp) = send_raw_http_post(ep.addr, &session_path, &call_body).await;
        assert_eq!(status, 200);
        assert_eq!(resp["result"]["isError"], false);
        assert_eq!(resp["result"]["content"][0]["type"], "text");
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("bot=Some(\"bot-alpha\")")
        );
        assert_eq!(resp["result"]["content"][1]["type"], "image");
        assert_eq!(resp["result"]["content"][1]["data"], "iVBORw0KGgo=");
        assert_eq!(resp["result"]["content"][1]["mimeType"], "image/png");

        // Dropping the lease revokes the session token immediately -> 404.
        drop(lease);
        let (status, _) = send_raw_http_post(ep.addr, &session_path, &call_body).await;
        assert_eq!(status, 404);

        // 4. Pluggable sub-route rejects reserved `s` and dispatches mounted prefixes.
        assert!(bridge.mount_subroute("s", Arc::new(EchoSubroute)).is_err());
        let sub_ep = bridge
            .mount_subroute("bots", Arc::new(EchoSubroute))
            .expect("mount bots subroute");
        let (status, resp) =
            send_raw_http_post(ep.addr, &format!("{}/relay/tok1", sub_ep.path), "ping").await;
        assert_eq!(status, 200);
        assert_eq!(resp["subpath"], "/relay/tok1");
        assert_eq!(resp["body"], "ping");

        assert!(bridge.unmount_subroute("bots"));
        let (status, _) =
            send_raw_http_post(ep.addr, &format!("{}/relay/tok1", sub_ep.path), "ping").await;
        assert_eq!(status, 404);

        bridge.shutdown().await;
    }
}
