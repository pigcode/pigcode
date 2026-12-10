//! Streamable HTTP MCP 2025-03-26 subroute handler exposing the 5 Pigcode cross-agent
//! orchestration tools with `_meta: { "anthropic/alwaysLoad": true }`, dynamic nesting-depth
//! filtering, and Codex dual-server splitting (`pigcode-orchestrator` + `pigcode-direct`).

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{HeaderMap, Method, Response, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::agents::adapter::BoxFuture;
use crate::agents::delegation::{
    CODEX_DIRECT_MCP_SERVER_NAME, ChildQuestionRespondInput, DelegateTaskInput, DelegationService,
    ORCHESTRATOR_MCP_SERVER_NAME, TOOL_CHILD_QUESTION_RESPOND, TOOL_DELEGATE_TASK,
    TOOL_ORCHESTRATOR_CAPABILITIES, TOOL_TASK_CANCEL, TOOL_TASK_MESSAGE, TOOL_TASK_STATUS,
    TaskMessageInput, claude_orchestration_system_prompt_with_directory,
};
use crate::agents::mcp_bridge::{MCP_PROTOCOL_VERSION, McpSubrouteHandler, ToolCallContext};

/// Tool visibility mode for a mounted delegation MCP subroute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationMcpMode {
    /// Exposes all 5 tools (used by Claude Code & ACP).
    All,
    /// Exposes all tools EXCEPT `delegate_task` (used by Codex `pigcode-orchestrator`).
    CodexMain,
    /// Exposes ONLY `delegate_task` (used by Codex `pigcode-direct` with `omit_tools_from: ["code_mode", "deferred"]`).
    CodexDirect,
}

/// [`McpSubrouteHandler`] serving JSON-RPC 2.0 MCP calls for cross-agent delegation.
pub struct DelegationMcpHandler {
    service: Arc<DelegationService>,
    mode: DelegationMcpMode,
}

impl DelegationMcpHandler {
    #[must_use]
    pub fn new(service: Arc<DelegationService>, mode: DelegationMcpMode) -> Self {
        Self { service, mode }
    }

    fn server_name(&self) -> &'static str {
        match self.mode {
            DelegationMcpMode::CodexDirect => CODEX_DIRECT_MCP_SERVER_NAME,
            DelegationMcpMode::All | DelegationMcpMode::CodexMain => ORCHESTRATOR_MCP_SERVER_NAME,
        }
    }

    fn tool_list_json(&self, ctx: &ToolCallContext) -> Vec<Value> {
        let can_delegate = ctx.handoff_depth < self.service.max_depth();
        let all_tools = build_tool_definitions();
        all_tools
            .into_iter()
            .filter(|def| {
                let name = def.get("name").and_then(Value::as_str).unwrap_or_default();
                if name == TOOL_DELEGATE_TASK && !can_delegate {
                    return false;
                }
                match self.mode {
                    DelegationMcpMode::All => true,
                    DelegationMcpMode::CodexMain => name != TOOL_DELEGATE_TASK,
                    DelegationMcpMode::CodexDirect => name == TOOL_DELEGATE_TASK,
                }
            })
            .collect()
    }

    async fn dispatch_tool(
        &self,
        ctx: &ToolCallContext,
        name: &str,
        args: Value,
    ) -> (String, bool) {
        let allowed_in_mode = match self.mode {
            DelegationMcpMode::All => true,
            DelegationMcpMode::CodexMain => name != TOOL_DELEGATE_TASK,
            DelegationMcpMode::CodexDirect => name == TOOL_DELEGATE_TASK,
        };
        if !allowed_in_mode {
            return (
                format!(
                    "Tool `{name}` is not exposed on `{}`; call it via the appropriate Pigcode MCP server.",
                    self.server_name()
                ),
                true,
            );
        }

        dispatch_delegation_tool(&self.service, ctx, name, args).await
    }
}

/// Builds Codex `thread/start` `dynamicTools` specs (`FunctionDynamicToolSpec`) exposing the
/// Pigcode cross-agent orchestration tools as top-level `type: "function"` tools.
#[must_use]
pub fn build_codex_dynamic_tool_specs(can_delegate: bool) -> Vec<Value> {
    build_tool_definitions()
        .into_iter()
        .filter_map(|def| {
            let name = def.get("name")?.as_str()?;
            if name == TOOL_DELEGATE_TASK && !can_delegate {
                return None;
            }
            let description = def.get("description")?.as_str()?;
            let input_schema = def.get("inputSchema")?.clone();
            Some(json!({
                "type": "function",
                "name": name,
                "description": description,
                "inputSchema": input_schema,
            }))
        })
        .collect()
}

/// Dispatches one of the 6 Pigcode cross-agent orchestration tools, returning `(text, is_error)`.
pub async fn dispatch_delegation_tool(
    service: &Arc<DelegationService>,
    ctx: &ToolCallContext,
    name: &str,
    args: Value,
) -> (String, bool) {
    let result: Result<Value, String> = match name {
        TOOL_ORCHESTRATOR_CAPABILITIES => Ok(service.capabilities(ctx).await),
        TOOL_DELEGATE_TASK => match serde_json::from_value::<DelegateTaskInput>(args) {
            Ok(parsed) => service.delegate_task(ctx, parsed).await,
            Err(err) => Err(format!("invalid delegate_task arguments: {err}")),
        },
        TOOL_TASK_MESSAGE => match serde_json::from_value::<TaskMessageInput>(args) {
            Ok(parsed) => service.task_message(ctx, parsed).await,
            Err(err) => Err(format!("invalid task_message arguments: {err}")),
        },
        TOOL_TASK_STATUS => {
            let task_id = args
                .get("task_id")
                .or_else(|| args.get("taskId"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if task_id.trim().is_empty() {
                Err("missing required `task_id` string argument".to_owned())
            } else {
                service.task_status(ctx, task_id).await
            }
        }
        TOOL_TASK_CANCEL => {
            let task_id = args
                .get("task_id")
                .or_else(|| args.get("taskId"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let reason = args.get("reason").and_then(Value::as_str);
            if task_id.trim().is_empty() {
                Err("missing required `task_id` string argument".to_owned())
            } else {
                service.task_cancel(ctx, task_id, reason).await
            }
        }
        TOOL_CHILD_QUESTION_RESPOND => {
            match serde_json::from_value::<ChildQuestionRespondInput>(args) {
                Ok(parsed) => service.child_question_respond(ctx, parsed).await,
                Err(err) => Err(format!("invalid child_question_respond arguments: {err}")),
            }
        }
        other => Err(format!("unknown delegation tool `{other}`")),
    };

    match result {
        Ok(val) => (
            serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            false,
        ),
        Err(err_msg) => (err_msg, true),
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcReq {
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

impl McpSubrouteHandler for DelegationMcpHandler {
    fn handle<'a>(
        &'a self,
        _method: Method,
        _subpath: &'a str,
        _headers: &'a HeaderMap,
        _body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async {
            json_response(
                StatusCode::FORBIDDEN,
                &json!({ "error": "delegation MCP route requires an active run-scoped session token" }),
            )
        })
    }

    fn handle_in_session<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        method: Method,
        body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async move {
            match method {
                Method::DELETE => Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Full::new(Bytes::new()))
                    .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()))),
                Method::POST => {
                    let msg: JsonRpcReq = match serde_json::from_slice(&body) {
                        Ok(m) => m,
                        Err(err) => {
                            return json_response(
                                StatusCode::BAD_REQUEST,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "id": Value::Null,
                                    "error": { "code": -32700, "message": format!("Parse error: {err}") }
                                }),
                            );
                        }
                    };
                    if msg.jsonrpc != "2.0" {
                        return json_response(
                            StatusCode::BAD_REQUEST,
                            &json!({
                                "jsonrpc": "2.0",
                                "id": msg.id.unwrap_or(Value::Null),
                                "error": { "code": -32600, "message": "Invalid Request: jsonrpc must be \"2.0\"" }
                            }),
                        );
                    }
                    let Some(id) = msg.id else {
                        return Response::builder()
                            .status(StatusCode::ACCEPTED)
                            .body(Full::new(Bytes::new()))
                            .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
                    };

                    let params = msg.params.unwrap_or(Value::Null);
                    let resp = match msg.method.as_str() {
                        "initialize" => {
                            let can_delegate = ctx.handoff_depth < self.service.max_depth();
                            let live_dir = if can_delegate {
                                self.service.live_directory_prompt_section().await
                            } else {
                                None
                            };
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": MCP_PROTOCOL_VERSION,
                                    "capabilities": { "tools": {} },
                                    "serverInfo": {
                                        "name": self.server_name(),
                                        "version": env!("CARGO_PKG_VERSION"),
                                    },
                                    "instructions": claude_orchestration_system_prompt_with_directory(
                                        can_delegate,
                                        live_dir.as_deref(),
                                    ),
                                }
                            })
                        }
                        "ping" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {}
                        }),
                        "tools/list" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": self.tool_list_json(ctx),
                            }
                        }),
                        "tools/call" => {
                            let tool_name = params
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let arguments = params
                                .get("arguments")
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            if tool_name.is_empty() {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": -32602, "message": "tools/call requires non-empty `name`" }
                                })
                            } else {
                                let (text, is_error) =
                                    self.dispatch_tool(ctx, &tool_name, arguments).await;
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": text }],
                                        "isError": is_error,
                                    }
                                })
                            }
                        }
                        other => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": -32601, "message": format!("Method not found: {other}") }
                        }),
                    };
                    json_response(StatusCode::OK, &resp)
                }
                _ => json_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    &json!({ "error": "MCP subroute only accepts POST and DELETE requests" }),
                ),
            }
        })
    }
}

fn json_response(status: StatusCode, payload: &Value) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(payload).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

fn build_tool_definitions() -> Vec<Value> {
    let always_load_meta = json!({ "anthropic/alwaysLoad": true });
    vec![
        json!({
            "name": TOOL_ORCHESTRATOR_CAPABILITIES,
            "description": "List all available coding agents (e.g., Claude Code, Codex, ACP agents), their instance IDs, models, supported permission modes, and inherited permissions/depth limits for cross-agent delegation.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "_meta": always_load_meta,
        }),
        json!({
            "name": TOOL_DELEGATE_TASK,
            "description": "Delegate a focused subtask to another coding agent (such as Claude Code, Codex, or an ACP agent) in a child Pigcode thread. Defaults to mode=\"async\": return immediately and end your turn without polling; Pigcode automatically wakes you up when the child finishes.",
            "inputSchema": {
                "type": "object",
                "required": ["prompt"],
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Clear, self-contained instructions for the delegated subagent."
                    },
                    "title": {
                        "type": "string",
                        "description": "Short human-readable task title shown in Desktop Thread Details & Workbench."
                    },
                    "profile": {
                        "type": "string",
                        "description": "Optional configured Subagent preset ID or name (e.g. `Explore`, `Reviewer`, `General`, or custom preset from Settings -> Subagents). Applies preset instructions, read-only guardrails, and bound target agent/model/isolation."
                    },
                    "role": {
                        "type": "string",
                        "description": "Optional role label such as `reviewer`, `researcher`, or `implementer`."
                    },
                    "target_instance_id": {
                        "type": "string",
                        "description": "Preferred target instance ID from `orchestrator_capabilities` (e.g. `claude`, `codex`, `opencode-acp`)."
                    },
                    "target_agent_id": {
                        "type": "string",
                        "description": "Target adapter ID such as `claude`, `codex`, or `acp`."
                    },
                    "model_id": {
                        "type": "string",
                        "description": "Optional target model ID override."
                    },
                    "effort": {
                        "type": "string",
                        "description": "Optional reasoning effort override."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["async", "wait"],
                        "description": "Default `async` (recommended: finish turn immediately and wait for automatic wakeup). `wait` blocks up to 45s."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 500,
                        "maximum": 45000,
                        "description": "Optional wait timeout in milliseconds when mode=\"wait\" (capped at 45000)."
                    },
                    "isolation": {
                        "type": "string",
                        "enum": ["shared", "worktree"],
                        "description": "`shared` (default) shares current workspace; `worktree` creates an isolated Git worktree branch."
                    },
                    "permission_mode": {
                        "type": "string",
                        "enum": ["plan", "approval-required", "auto-accept-edits", "auto", "full-access"],
                        "description": "Optional permission ceiling (`plan` enforces read-only plan mode; monotonically clamped to never exceed the parent thread)."
                    },
                    "plan_mode": {
                        "type": "boolean",
                        "description": "Optional read-only plan mode flag (cannot disable if parent is in plan mode)."
                    },
                    "client_request_id": {
                        "type": "string",
                        "description": "Optional idempotency key preventing duplicate child tasks on retries."
                    }
                }
            },
            "_meta": always_load_meta,
        }),
        json!({
            "name": TOOL_TASK_MESSAGE,
            "description": "Send a follow-up prompt to an existing completed/settled delegated subagent (`task_id`), reusing its full child thread conversation context. Defaults to mode=\"async\".",
            "inputSchema": {
                "type": "object",
                "required": ["task_id", "prompt"],
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "The `task_id` of an existing delegated subagent returned by `delegate_task`."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Follow-up instruction or clarifying task for the existing subagent."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["async", "wait"],
                        "description": "Default `async` (end turn and wait for automatic wakeup). `wait` blocks up to 45s."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 500,
                        "maximum": 45000,
                        "description": "Optional wait timeout in milliseconds when mode=\"wait\" (capped at 45000)."
                    }
                }
            },
            "_meta": always_load_meta,
        }),
        json!({
            "name": TOOL_TASK_STATUS,
            "description": "Inspect the live state, pending questions/approvals, and final result summary of a delegated child task. Do not poll in a loop; call once when Pigcode wakes you on completion.",
            "inputSchema": {
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "The `task_id` returned by `delegate_task`."
                    }
                }
            },
            "_meta": always_load_meta,
        }),
        json!({
            "name": TOOL_TASK_CANCEL,
            "description": "Cancel a running or queued delegated child task (and recursively cancel any nested subagents it spawned).",
            "inputSchema": {
                "type": "object",
                "required": ["task_id"],
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "The `task_id` returned by `delegate_task`."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Optional human-readable cancellation reason."
                    }
                }
            },
            "_meta": always_load_meta,
        }),
        json!({
            "name": TOOL_CHILD_QUESTION_RESPOND,
            "description": "Answer an interactive clarifying Question asked by a delegated child subagent. Cannot be used to approve tool permission requests (humans approve those directly).",
            "inputSchema": {
                "type": "object",
                "required": ["task_id", "request_id", "answers"],
                "properties": {
                    "task_id": {
                        "type": "string",
                        "description": "The `task_id` of the child task asking the question."
                    },
                    "request_id": {
                        "type": "string",
                        "description": "The `request_id` of the pending question."
                    },
                    "answers": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "required": ["questionId"],
                            "properties": {
                                "questionId": { "type": "string" },
                                "selected": {
                                    "type": "array",
                                    "items": { "type": "string" }
                                },
                                "customText": { "type": "string" }
                            }
                        }
                    }
                }
            },
            "_meta": always_load_meta,
        }),
    ]
}
