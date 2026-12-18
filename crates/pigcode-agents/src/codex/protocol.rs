//! `codex app-server` v2 JSON-RPC 2.0 protocol helpers: permission/sandbox mapping,
//! MCP `config.mcp_servers` injection, multimodal `UserInput` builders, launch-arg/env
//! sanitization, and inbound server-request approval/question adapters.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, PermissionMode, QuestionAnswer, QuestionItem,
    QuestionOption, SkillRef,
};
use serde_json::{Map, Value, json};

use crate::adapter::{
    AgentLaunchConfig, ApprovalRequest, ApprovalResolution, DEFAULT_IMAGE_ONLY_PROMPT,
    ExecutionPolicySnapshot, QuestionRequest, QuestionResolution, TurnImageAttachment,
};
use crate::mcp::{CompiledMcpServer, CompiledMcpTransport};
use crate::mcp::{MCP_SERVER_NAME, McpBridgeEndpoint};

/// Environment variable overriding the `codex` CLI binary location when `settings.binaryPath`
/// is not set.
pub const ENV_CODEX_PATH: &str = "PIGCODE_CODEX_PATH";

/// OpenAI API key environment variable injected ONLY when explicitly configured in Pigcode
/// so local `~/.codex/auth.json` ChatGPT credentials are never clobbered.
pub const ENV_OPENAI_API_KEY: &str = "OPENAI_API_KEY";

/// Maximum accepted JSON-RPC stdout line size (`16 MiB`, matching `claude/normalize.rs`).
pub const MAX_CODEX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Built-in MCP server ID for Codex's main delegation endpoint (`disabled_tools: ["delegate_task"]`).
pub const BUILTIN_DELEGATION_CODEX_MCP_ID: &str = "builtin:delegation-codex";

/// Built-in MCP server ID for Codex's direct `delegate_task` endpoint (`omit_tools_from: ["code_mode", "deferred"]`).
pub const BUILTIN_DELEGATION_DIRECT_MCP_ID: &str = "builtin:delegation-direct";

/// Codex MCP tool timeout ceiling (`3900s`) so long-running host orchestration tools never time out prematurely.
const CODEX_DELEGATION_MCP_TOOL_TIMEOUT_SEC: u64 = 3_900;

/// Prefix applied to Codex MCP wire keys when isolating Bot-proxied servers away from
/// identically named entries in the user's native Codex `config.toml`.
pub const BOT_CODEX_MCP_PROXY_PREFIX: &str = "pigcode_bot_";

/// Prefix applied to Codex MCP wire keys on non-Bot runs when a Pigcode compiled MCP server
/// collides with a native `config.toml` entry of a different transport (e.g., HTTP over stdio).
pub const PIGCODE_CODEX_MCP_ALIAS_PREFIX: &str = "pigcode_mcp_";

/// Output of [`build_thread_mcp_config_plan`]: the Codex `config.mcp_servers` JSON payload plus
/// the exact wire key under which Pigcode's Host-owned built-in MCP bridge was mounted for this
/// session (if `mcp_endpoint` was provided).
#[derive(Debug, Clone, PartialEq)]
pub struct CodexMcpConfigPlan {
    pub config: Option<Value>,
    pub builtin_bridge_server_name: Option<String>,
}

/// Transport category discovered in a native Codex `config.toml` `[mcp_servers.<key>]` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCodexMcpKind {
    Stdio,
    Http,
    Other,
}

/// Plan-mode developer instructions injected when `policy.plan_mode == true`.
const CODEX_PLAN_MODE_INSTRUCTIONS: &str = "You are in Plan Mode. Inspect the codebase, ask clarifying questions if needed, and propose a concrete, step-by-step implementation plan before making any file edits or running mutating commands.";

/// Parsed inbound JSON-RPC message emitted on stdout by `codex app-server --stdio`.
///
/// Note: `codex app-server` omits `"jsonrpc": "2.0"` on many responses and notifications,
/// so classification inspects the presence of `id`, `method`, `result`, and `error`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodexWireMessage {
    Response {
        id: Value,
        result: Value,
    },
    ErrorResponse {
        id: Value,
        code: Option<i64>,
        message: String,
        data: Option<Value>,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
}

/// Parses a single JSON line from `codex app-server` stdout into a [`CodexWireMessage`].
pub fn parse_wire_message(line: &str) -> Option<CodexWireMessage> {
    let trimmed = line.trim();
    if trimmed.is_empty() || !trimmed.starts_with('{') {
        return None;
    }
    let val: Value = serde_json::from_str(trimmed).ok()?;
    let obj = val.as_object()?;
    let id = obj.get("id").cloned().filter(|v| !v.is_null());
    let method = obj.get("method").and_then(Value::as_str).map(str::to_owned);

    match (id, method) {
        (Some(id), Some(method)) => Some(CodexWireMessage::ServerRequest {
            id,
            method,
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (None, Some(method)) => Some(CodexWireMessage::Notification {
            method,
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        }),
        (Some(id), None) => {
            if let Some(err) = obj.get("error") {
                let code = err.get("code").and_then(Value::as_i64);
                let message = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown codex app-server error")
                    .to_owned();
                let data = err.get("data").cloned();
                Some(CodexWireMessage::ErrorResponse {
                    id,
                    code,
                    message,
                    data,
                })
            } else {
                Some(CodexWireMessage::Response {
                    id,
                    result: obj.get("result").cloned().unwrap_or(Value::Null),
                })
            }
        }
        (None, None) => None,
    }
}

/// Converts a JSON-RPC `id` (`number` or `string`) to a stable lookup key.
#[must_use]
pub fn rpc_id_key(id: &Value) -> String {
    match id {
        Value::Number(n) => format!("n:{n}"),
        Value::String(s) => format!("s:{s}"),
        other => format!("o:{other}"),
    }
}

/// Serializes a JSON-RPC request (`id`, `method`, `params`) as a single newline-free JSON line.
#[must_use]
pub fn build_rpc_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Serializes a JSON-RPC notification (`method`, `params`).
#[must_use]
pub fn build_rpc_notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Serializes a JSON-RPC success response to a server-initiated request.
#[must_use]
pub fn build_rpc_response(id: &Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Serializes a JSON-RPC error response to a server-initiated request.
#[must_use]
pub fn build_rpc_error_response(id: &Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

/// Builds the `initialize` request enabling `experimentalApi` (unlocks `collaborationMode`,
/// `requestUserInput`, and extended v2 fields).
#[must_use]
pub fn build_initialize_request(id: u64) -> Value {
    build_rpc_request(
        id,
        "initialize",
        json!({
            "clientInfo": {
                "name": "pigcode",
                "title": "Pigcode",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": true,
            }
        }),
    )
}

/// Builds the `initialized` handshake notification sent after `initialize` succeeds.
#[must_use]
pub fn build_initialized_notification() -> Value {
    build_rpc_notification("initialized", json!({}))
}

/// Mapped Codex `approvalPolicy`, `sandbox`, `approvalsReviewer`, and per-turn `sandboxPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexPolicyMapping {
    pub approval_policy: &'static str,
    pub sandbox: &'static str,
    pub approvals_reviewer: &'static str,
    pub turn_sandbox_policy_type: &'static str,
}

/// Maps Pigcode's unified [`PermissionMode`] onto `codex app-server` v2 fields (aligned with T3 Code).
///
/// Always emits `approvalsReviewer` explicitly so switching away from `Auto` (`auto_review`)
/// never leaves `auto_review` sticky on a resumed thread.
#[must_use]
pub const fn map_permission_policy(mode: PermissionMode) -> CodexPolicyMapping {
    match mode {
        PermissionMode::ApprovalRequired => CodexPolicyMapping {
            approval_policy: "untrusted",
            sandbox: "read-only",
            approvals_reviewer: "user",
            turn_sandbox_policy_type: "readOnly",
        },
        PermissionMode::AutoAcceptEdits => CodexPolicyMapping {
            approval_policy: "on-request",
            sandbox: "workspace-write",
            approvals_reviewer: "user",
            turn_sandbox_policy_type: "workspaceWrite",
        },
        PermissionMode::Auto => CodexPolicyMapping {
            approval_policy: "on-request",
            sandbox: "workspace-write",
            approvals_reviewer: "auto_review",
            turn_sandbox_policy_type: "workspaceWrite",
        },
        PermissionMode::FullAccess => CodexPolicyMapping {
            approval_policy: "never",
            sandbox: "danger-full-access",
            approvals_reviewer: "user",
            turn_sandbox_policy_type: "dangerFullAccess",
        },
    }
}

/// Maps [`ExecutionPolicySnapshot`] onto `codex app-server` v2 fields, ensuring runs with
/// `enforce_host_approval_hooks` (e.g. Bots) always invoke Host approval callbacks rather than
/// auto-approving writes or commands inside the CLI process.
#[must_use]
pub const fn map_permission_policy_for_snapshot(
    policy: &ExecutionPolicySnapshot,
) -> CodexPolicyMapping {
    if policy.enforce_host_approval_hooks {
        let read_only =
            policy.plan_mode || matches!(policy.permission_mode, PermissionMode::ApprovalRequired);
        return CodexPolicyMapping {
            approval_policy: "untrusted",
            sandbox: if read_only {
                "read-only"
            } else {
                "workspace-write"
            },
            approvals_reviewer: "user",
            turn_sandbox_policy_type: if read_only {
                "readOnly"
            } else {
                "workspaceWrite"
            },
        };
    }
    if policy.plan_mode {
        return CodexPolicyMapping {
            approval_policy: "untrusted",
            sandbox: "read-only",
            approvals_reviewer: "user",
            turn_sandbox_policy_type: "readOnly",
        };
    }
    map_permission_policy(policy.permission_mode)
}

/// Reads native Codex `config.toml` files (`$CODEX_HOME/config.toml` / `~/.codex/config.toml`,
/// project-local `.codex/config.toml` ancestors, and `/etc/codex/config.toml` on Unix) without
/// mutating them, returning all declared `[mcp_servers.<key>]` entries and their transport kinds.
#[must_use]
pub fn discover_native_codex_mcp_servers(
    launch_config: &AgentLaunchConfig,
    cwd: &Path,
) -> BTreeMap<String, NativeCodexMcpKind> {
    let mut candidate_paths = Vec::new();
    let mut seen_paths = HashSet::new();

    if let Some(codex_home) = resolve_codex_home_dir(launch_config) {
        let p = codex_home.join("config.toml");
        if seen_paths.insert(p.clone()) {
            candidate_paths.push(p);
        }
    }

    for ancestor in cwd.ancestors().take(32) {
        let p = ancestor.join(".codex").join("config.toml");
        if seen_paths.insert(p.clone()) {
            candidate_paths.push(p);
        }
    }

    #[cfg(unix)]
    {
        let system_cfg = PathBuf::from("/etc/codex/config.toml");
        if seen_paths.insert(system_cfg.clone()) {
            candidate_paths.push(system_cfg);
        }
    }

    let mut discovered = BTreeMap::new();
    for path in candidate_paths {
        if !path.is_file() {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(parsed) = toml::from_str::<toml::Value>(&raw) else {
            continue;
        };
        let Some(table) = parsed.get("mcp_servers").and_then(toml::Value::as_table) else {
            continue;
        };
        for (key, val) in table {
            let kind = classify_native_codex_mcp_entry(val);
            discovered.insert(key.clone(), kind);
        }
    }

    discovered
}

fn resolve_codex_home_dir(launch_config: &AgentLaunchConfig) -> Option<PathBuf> {
    if let Some(dir) = launch_config
        .env
        .get("CODEX_HOME")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = launch_config
        .env
        .get("HOME")
        .or_else(|| launch_config.env.get("USERPROFILE"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })?;
    Some(home.join(".codex"))
}

fn classify_native_codex_mcp_entry(val: &toml::Value) -> NativeCodexMcpKind {
    let Some(tbl) = val.as_table() else {
        return NativeCodexMcpKind::Other;
    };
    let has_command = tbl
        .get("command")
        .and_then(toml::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if has_command {
        return NativeCodexMcpKind::Stdio;
    }
    let has_url = tbl
        .get("url")
        .and_then(toml::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    if has_url {
        return NativeCodexMcpKind::Http;
    }
    NativeCodexMcpKind::Other
}

/// Builds the `config` override object passed over stdio in `thread/start` and `thread/resume`
/// so Pigcode's compiled MCP servers (including secret env/headers) never appear in OS argv.
#[must_use]
pub fn build_thread_mcp_config(
    mcp_endpoint: Option<&McpBridgeEndpoint>,
    compiled_mcp: &[CompiledMcpServer],
) -> Option<Value> {
    build_thread_mcp_config_with_native(mcp_endpoint, compiled_mcp, &BTreeMap::new(), false)
}

/// Builds the `config` override object passed over stdio in `thread/start`, `thread/resume`, and
/// `thread/fork`, preventing transport-merge crashes (`url is not supported for stdio`) and
/// unmanaged native MCP leaks against native Codex `config.toml` entries.
///
/// - When `isolate_native_mcp` is `true` (Bot / host-governed runs), every native `[mcp_servers]`
///   key from Codex `config.toml` is explicitly set to `enabled: false`, and any compiled/proxied
///   server whose wire key collides with a native entry is mounted under a collision-free
///   `pigcode_bot_<key>` alias so Codex never merges native `command`/`http_headers`/`env` fields
///   with the Host proxy URL nor leaves unmanaged native servers active.
/// - When `isolate_native_mcp` is `false` (regular Home threads), native entries whose transport
///   conflicts with an identically named compiled server (stdio vs HTTP/SSE) are disabled and the
///   compiled server is mounted under a collision-free `pigcode_mcp_<key>` alias.
#[must_use]
pub fn build_thread_mcp_config_with_native(
    mcp_endpoint: Option<&McpBridgeEndpoint>,
    compiled_mcp: &[CompiledMcpServer],
    native_mcp_servers: &BTreeMap<String, NativeCodexMcpKind>,
    isolate_native_mcp: bool,
) -> Option<Value> {
    build_thread_mcp_config_plan(
        mcp_endpoint,
        compiled_mcp,
        native_mcp_servers,
        isolate_native_mcp,
    )
    .config
}

/// Builds the Codex `config.mcp_servers` override payload AND records the exact wire key under
/// which Pigcode's Host-owned built-in MCP bridge (`mcp_endpoint`) was mounted for this session.
#[must_use]
pub fn build_thread_mcp_config_plan(
    mcp_endpoint: Option<&McpBridgeEndpoint>,
    compiled_mcp: &[CompiledMcpServer],
    native_mcp_servers: &BTreeMap<String, NativeCodexMcpKind>,
    isolate_native_mcp: bool,
) -> CodexMcpConfigPlan {
    if mcp_endpoint.is_none()
        && compiled_mcp.is_empty()
        && (!isolate_native_mcp || native_mcp_servers.is_empty())
    {
        return CodexMcpConfigPlan {
            config: None,
            builtin_bridge_server_name: None,
        };
    }

    let mut servers = Map::new();
    let mut builtin_bridge_server_name = None;
    if isolate_native_mcp {
        for native_key in native_mcp_servers.keys() {
            servers.insert(native_key.clone(), json!({ "enabled": false }));
        }
    }

    if let Some(ep) = mcp_endpoint {
        let colliding_native_keys: Vec<String> = native_mcp_servers
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(MCP_SERVER_NAME))
            .cloned()
            .collect();
        if colliding_native_keys.is_empty() {
            builtin_bridge_server_name = Some(MCP_SERVER_NAME.to_owned());
            servers.insert(
                MCP_SERVER_NAME.to_owned(),
                json!({
                    "url": ep.url,
                }),
            );
        } else {
            for native_key in colliding_native_keys {
                servers.insert(native_key, json!({ "enabled": false }));
            }
            let bridge_prefix = if isolate_native_mcp {
                BOT_CODEX_MCP_PROXY_PREFIX
            } else {
                PIGCODE_CODEX_MCP_ALIAS_PREFIX
            };
            let bridge_key = allocate_non_colliding_mcp_key(
                MCP_SERVER_NAME,
                bridge_prefix,
                native_mcp_servers,
                &servers,
            );
            builtin_bridge_server_name = Some(bridge_key.clone());
            servers.insert(
                bridge_key,
                json!({
                    "enabled": true,
                    "url": ep.url,
                }),
            );
        }
    }

    for srv in compiled_mcp {
        let base_key = sanitize_mcp_key(srv.effective_wire_name());
        if base_key.is_empty() || base_key.eq_ignore_ascii_case(MCP_SERVER_NAME) {
            continue;
        }
        let native_match = native_mcp_servers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&base_key))
            .map(|(k, kind)| (k.clone(), *kind));
        let native_kind = native_match.as_ref().map(|(_, kind)| *kind);
        let is_compiled_http = matches!(
            &srv.transport,
            CompiledMcpTransport::Http { .. } | CompiledMcpTransport::Sse { .. }
        );
        let transport_mismatch = matches!(
            (native_kind, is_compiled_http),
            (Some(NativeCodexMcpKind::Stdio), true) | (Some(NativeCodexMcpKind::Http), false)
        );
        let has_case_insensitive_server = servers.keys().any(|k| k.eq_ignore_ascii_case(&base_key));
        let wire_key = if isolate_native_mcp {
            if native_kind.is_some() || has_case_insensitive_server {
                allocate_non_colliding_mcp_key(
                    &base_key,
                    BOT_CODEX_MCP_PROXY_PREFIX,
                    native_mcp_servers,
                    &servers,
                )
            } else {
                base_key
            }
        } else if transport_mismatch {
            if let Some((native_key, _)) = native_match {
                servers.insert(native_key, json!({ "enabled": false }));
            } else {
                servers.insert(base_key.clone(), json!({ "enabled": false }));
            }
            allocate_non_colliding_mcp_key(
                &base_key,
                PIGCODE_CODEX_MCP_ALIAS_PREFIX,
                native_mcp_servers,
                &servers,
            )
        } else {
            base_key
        };

        let entry = match &srv.transport {
            CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                let mut m = Map::new();
                m.insert("enabled".to_owned(), json!(true));
                m.insert("command".to_owned(), json!(command));
                if !args.is_empty() {
                    m.insert("args".to_owned(), json!(args));
                }
                if let Some(dir) = cwd.as_deref().filter(|s| !s.trim().is_empty()) {
                    m.insert("cwd".to_owned(), json!(dir));
                }
                if !env.is_empty() {
                    m.insert("env".to_owned(), json!(env));
                }
                Value::Object(m)
            }
            CompiledMcpTransport::Http { url, headers }
            | CompiledMcpTransport::Sse { url, headers } => {
                let mut m = Map::new();
                m.insert("enabled".to_owned(), json!(true));
                m.insert("url".to_owned(), json!(url));
                if !headers.is_empty() {
                    m.insert("http_headers".to_owned(), json!(headers));
                }
                if srv.id == BUILTIN_DELEGATION_CODEX_MCP_ID {
                    m.insert(
                        "disabled_tools".to_owned(),
                        json!([crate::mcp::TOOL_DELEGATE_TASK]),
                    );
                    m.insert(
                        "tool_timeout_sec".to_owned(),
                        json!(CODEX_DELEGATION_MCP_TOOL_TIMEOUT_SEC),
                    );
                } else if srv.id == BUILTIN_DELEGATION_DIRECT_MCP_ID {
                    m.insert(
                        "enabled_tools".to_owned(),
                        json!([crate::mcp::TOOL_DELEGATE_TASK]),
                    );
                    m.insert(
                        "omit_tools_from".to_owned(),
                        json!(["code_mode", "deferred"]),
                    );
                    m.insert(
                        "tool_timeout_sec".to_owned(),
                        json!(CODEX_DELEGATION_MCP_TOOL_TIMEOUT_SEC),
                    );
                }
                Value::Object(m)
            }
        };
        servers.entry(wire_key).or_insert(entry);
    }

    let config = if servers.is_empty() {
        None
    } else {
        Some(json!({ "mcp_servers": Value::Object(servers) }))
    };
    CodexMcpConfigPlan {
        config,
        builtin_bridge_server_name,
    }
}

fn allocate_non_colliding_mcp_key(
    base_key: &str,
    prefix: &str,
    native_mcp_servers: &BTreeMap<String, NativeCodexMcpKind>,
    servers: &Map<String, Value>,
) -> String {
    let collides = |candidate: &str| {
        native_mcp_servers
            .keys()
            .any(|k| k.eq_ignore_ascii_case(candidate))
            || servers.keys().any(|k| k.eq_ignore_ascii_case(candidate))
    };
    let primary = format!("{prefix}{base_key}");
    if !collides(&primary) {
        return primary;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{prefix}{base_key}_{suffix}");
        if !collides(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn sanitize_mcp_key(raw: &str) -> String {
    raw.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Builds common `thread/start`, `thread/resume`, or `thread/fork` params.
#[must_use]
pub fn build_thread_open_params(
    cwd: &Path,
    policy: &ExecutionPolicySnapshot,
    thread_id: Option<&str>,
    mcp_config: Option<Value>,
) -> Value {
    build_thread_open_params_with_dynamic_tools(cwd, policy, thread_id, mcp_config, &[])
}

/// Builds `thread/start`, `thread/resume`, or `thread/fork` params, attaching top-level
/// `dynamicTools` when starting a new thread (`thread_id.is_none()`).
#[must_use]
pub fn build_thread_open_params_with_dynamic_tools(
    cwd: &Path,
    policy: &ExecutionPolicySnapshot,
    thread_id: Option<&str>,
    mcp_config: Option<Value>,
    dynamic_tools: &[Value],
) -> Value {
    let mapped = map_permission_policy_for_snapshot(policy);
    let mut obj = Map::new();
    if let Some(tid) = thread_id {
        obj.insert("threadId".to_owned(), json!(tid));
    }
    obj.insert("cwd".to_owned(), json!(cwd.to_string_lossy()));
    let effective_sandbox = if policy.plan_mode {
        "read-only"
    } else {
        mapped.sandbox
    };
    obj.insert("approvalPolicy".to_owned(), json!(mapped.approval_policy));
    obj.insert("sandbox".to_owned(), json!(effective_sandbox));
    obj.insert(
        "approvalsReviewer".to_owned(),
        json!(mapped.approvals_reviewer),
    );
    if let Some(model) = policy
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        obj.insert("model".to_owned(), json!(model));
    }
    if let Some(cfg) = mcp_config {
        obj.insert("config".to_owned(), cfg);
    }
    if thread_id.is_none() && !dynamic_tools.is_empty() {
        obj.insert(
            "dynamicTools".to_owned(),
            Value::Array(dynamic_tools.to_vec()),
        );
    }
    Value::Object(obj)
}

/// Builds Codex v2 `UserInput[]` items from prompt text and staged local image attachments.
#[must_use]
pub fn build_turn_input_items(prompt: &str, attachments: &[TurnImageAttachment]) -> Vec<Value> {
    let mut inputs: Vec<Value> = Vec::new();
    let trimmed = prompt.trim();
    if !trimmed.is_empty() {
        inputs.push(json!({
            "type": "text",
            "text": prompt,
        }));
    } else if !attachments.is_empty() {
        inputs.push(json!({
            "type": "text",
            "text": DEFAULT_IMAGE_ONLY_PROMPT,
        }));
    }

    for att in attachments {
        inputs.push(json!({
            "type": "localImage",
            "path": att.path.to_string_lossy(),
        }));
    }

    if inputs.is_empty() {
        inputs.push(json!({
            "type": "text",
            "text": "",
        }));
    }
    inputs
}

/// Builds `turn/steer` JSON-RPC params injecting a mid-turn follow-up message into an active turn.
#[must_use]
pub fn build_turn_steer_params(
    thread_id: &str,
    expected_turn_id: &str,
    prompt: &str,
    attachments: &[TurnImageAttachment],
) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": expected_turn_id,
        "input": build_turn_input_items(prompt, attachments),
    })
}

/// Builds `turn/start` params including text, `localImage` attachments, `$skill` references,
/// per-turn permission/sandbox overrides, effort, and optional `collaborationMode` for `plan_mode`.
#[must_use]
pub fn build_turn_start_params(
    thread_id: &str,
    cwd: &Path,
    prompt: &str,
    attachments: &[TurnImageAttachment],
    skill_refs: &[SkillRef],
    policy: &ExecutionPolicySnapshot,
    effective_model: Option<&str>,
) -> Value {
    build_turn_start_params_with_context(
        thread_id,
        cwd,
        prompt,
        attachments,
        skill_refs,
        policy,
        effective_model,
        &BTreeMap::new(),
    )
}

/// Builds `turn/start` params with optional Codex experimental `additionalContext` entries
/// (`{ kind: "application", value }`, each strictly `< 4,000` UTF-8 bytes).
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_turn_start_params_with_context(
    thread_id: &str,
    cwd: &Path,
    prompt: &str,
    attachments: &[TurnImageAttachment],
    _skill_refs: &[SkillRef],
    policy: &ExecutionPolicySnapshot,
    effective_model: Option<&str>,
    additional_context: &BTreeMap<String, String>,
) -> Value {
    let inputs = build_turn_input_items(prompt, attachments);

    let mapped = map_permission_policy_for_snapshot(policy);
    let mut obj = Map::new();
    obj.insert("threadId".to_owned(), json!(thread_id));
    obj.insert("input".to_owned(), Value::Array(inputs));
    if !additional_context.is_empty() {
        let mut ctx_map = Map::new();
        for (k, v) in additional_context {
            if !k.trim().is_empty() && !v.trim().is_empty() {
                ctx_map.insert(
                    k.clone(),
                    json!({
                        "kind": "application",
                        "value": v,
                    }),
                );
            }
        }
        if !ctx_map.is_empty() {
            obj.insert("additionalContext".to_owned(), Value::Object(ctx_map));
        }
    }
    obj.insert("cwd".to_owned(), json!(cwd.to_string_lossy()));
    obj.insert("approvalPolicy".to_owned(), json!(mapped.approval_policy));
    obj.insert(
        "approvalsReviewer".to_owned(),
        json!(mapped.approvals_reviewer),
    );
    let effective_turn_sandbox = if policy.plan_mode {
        "readOnly"
    } else {
        mapped.turn_sandbox_policy_type
    };
    obj.insert(
        "sandboxPolicy".to_owned(),
        json!({ "type": effective_turn_sandbox }),
    );
    obj.insert("summary".to_owned(), json!("auto"));

    let chosen_model = policy
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| effective_model.map(str::trim).filter(|s| !s.is_empty()));

    if let Some(m) = chosen_model {
        obj.insert("model".to_owned(), json!(m));
    }

    let effort_val = policy
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(eff) = effort_val {
        obj.insert("effort".to_owned(), json!(eff));
    }

    if policy.plan_mode
        && let Some(m) = chosen_model
    {
        let mut settings = Map::new();
        settings.insert("model".to_owned(), json!(m));
        if let Some(eff) = effort_val {
            settings.insert("reasoning_effort".to_owned(), json!(eff));
        }
        settings.insert(
            "developer_instructions".to_owned(),
            json!(CODEX_PLAN_MODE_INSTRUCTIONS),
        );
        obj.insert(
            "collaborationMode".to_owned(),
            json!({
                "mode": "plan",
                "settings": Value::Object(settings),
            }),
        );
    }

    Value::Object(obj)
}

/// Builds `turn/interrupt` params.
#[must_use]
pub fn build_turn_interrupt_params(thread_id: &str, turn_id: &str) -> Value {
    json!({
        "threadId": thread_id,
        "turnId": turn_id,
    })
}

/// Sanitizes user-supplied launch args and builds the `codex app-server --stdio ...` argv list.
#[must_use]
pub fn build_codex_app_server_args(user_args: &[String]) -> Vec<String> {
    let mut args = vec!["app-server".to_owned(), "--stdio".to_owned()];
    let mut skip_next = false;
    for raw in user_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "app-server" || trimmed == "--stdio" {
            continue;
        }
        if trimmed == "--listen" {
            skip_next = true;
            continue;
        }
        if trimmed.starts_with("--listen=") {
            continue;
        }
        args.push(trimmed.to_owned());
    }
    args
}

/// Builds the child-only environment map for `codex` CLI / `codex app-server` processes.
#[must_use]
pub fn build_codex_env(config: &AgentLaunchConfig) -> BTreeMap<String, OsString> {
    let mut env = BTreeMap::new();
    if let Some(ref path) = config.effective_path {
        env.insert("PATH".to_owned(), path.clone());
    }
    for (k, v) in &config.env {
        env.insert(k.clone(), OsString::from(v));
    }
    if let Some(ref key) = config.api_key {
        let trimmed = key.trim();
        if !trimmed.is_empty() && !env.contains_key(ENV_OPENAI_API_KEY) {
            env.insert(ENV_OPENAI_API_KEY.to_owned(), OsString::from(trimmed));
        }
    }
    env
}

/// Classifies a server-initiated JSON-RPC request from `codex app-server`.
#[derive(Debug, Clone)]
pub enum InboundCodexServerRequest {
    CommandApproval {
        legacy_v1: bool,
        request: ApprovalRequest,
    },
    FileChangeApproval {
        legacy_v1: bool,
        request: ApprovalRequest,
    },
    FileReadApproval {
        request: ApprovalRequest,
    },
    PermissionsApproval {
        requested_permissions: Value,
        request: ApprovalRequest,
    },
    UserInput {
        request: QuestionRequest,
    },
    DynamicToolCall {
        call_id: String,
        tool: String,
        arguments: Value,
    },
    Unsupported {
        method: String,
    },
}

/// Strips ephemeral Codex JSON-RPC envelope/correlation fields (`turnId`, `itemId`, `callId`,
/// `approvalId`, `threadId`, `conversationId`, `reason`) before storing `ApprovalPayload.input`
/// so resumed one-time approval fingerprints match across retries while non-Codex tools keep
/// functional `item_id`/`thread_id`/`conversation_id`/`reason` arguments intact.
fn strip_codex_envelope_fields(params: &Value) -> Value {
    let mut cloned = params.clone();
    if let Some(obj) = cloned.as_object_mut() {
        let keys_to_remove: Vec<String> = obj
            .keys()
            .filter(|k| {
                matches!(
                    k.to_ascii_lowercase().as_str(),
                    "turnid"
                        | "turn_id"
                        | "itemid"
                        | "item_id"
                        | "callid"
                        | "call_id"
                        | "approvalid"
                        | "approval_id"
                        | "threadid"
                        | "thread_id"
                        | "conversationid"
                        | "conversation_id"
                        | "reason"
                )
            })
            .cloned()
            .collect();
        for key in keys_to_remove {
            obj.remove(&key);
        }
    }
    cloned
}

/// Parses a `codex app-server` server-initiated request into a Pigcode approval or question.
#[must_use]
pub fn parse_server_request(id: &Value, method: &str, params: &Value) -> InboundCodexServerRequest {
    let agent_request_id = Some(rpc_id_key(id));
    let sanitized_input = || Some(strip_codex_envelope_fields(params));
    match method {
        "item/commandExecution/requestApproval" | "execCommandApproval" => {
            let legacy_v1 = method == "execCommandApproval";
            let cmd = params
                .get("command")
                .and_then(|v| {
                    v.as_str().map(str::to_owned).or_else(|| {
                        v.as_array().map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                    })
                })
                .filter(|s| !s.trim().is_empty());
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let summary = reason.or_else(|| cmd.as_deref().map(|c| format!("执行命令: {c}")));
            InboundCodexServerRequest::CommandApproval {
                legacy_v1,
                request: ApprovalRequest {
                    agent_request_id,
                    payload: ApprovalPayload {
                        tool_name: "Bash".to_owned(),
                        summary,
                        command: cmd,
                        input: sanitized_input(),
                        risk_level: Some("medium".to_owned()),
                        allows_session_grant: true,
                    },
                    permission_suggestions: params.get("proposedExecpolicyAmendment").cloned(),
                    is_mode_switch: false,
                    forbid_auto_approve: false,
                },
            }
        }
        "item/fileChange/requestApproval" | "applyPatchApproval" => {
            let legacy_v1 = method == "applyPatchApproval";
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let grant_root = params
                .get("grantRoot")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let summary = reason
                .or_else(|| grant_root.map(|r| format!("允许修改目录文件: {r}")))
                .or_else(|| Some("修改工作区文件".to_owned()));
            InboundCodexServerRequest::FileChangeApproval {
                legacy_v1,
                request: ApprovalRequest {
                    agent_request_id,
                    payload: ApprovalPayload {
                        tool_name: "Edit".to_owned(),
                        summary,
                        command: None,
                        input: sanitized_input(),
                        risk_level: Some("medium".to_owned()),
                        allows_session_grant: true,
                    },
                    permission_suggestions: None,
                    is_mode_switch: false,
                    forbid_auto_approve: false,
                },
            }
        }
        "item/fileRead/requestApproval" => {
            let path = params
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let summary = path
                .map(|p| format!("读取文件: {p}"))
                .or_else(|| Some("读取文件".to_owned()));
            InboundCodexServerRequest::FileReadApproval {
                request: ApprovalRequest {
                    agent_request_id,
                    payload: ApprovalPayload {
                        tool_name: "Read".to_owned(),
                        summary,
                        command: None,
                        input: sanitized_input(),
                        risk_level: Some("low".to_owned()),
                        allows_session_grant: true,
                    },
                    permission_suggestions: None,
                    is_mode_switch: false,
                    forbid_auto_approve: false,
                },
            }
        }
        "item/permissions/requestApproval" => {
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "请求额外沙箱权限".to_owned());
            let requested_permissions = params
                .get("permissions")
                .cloned()
                .unwrap_or_else(|| json!({}));
            InboundCodexServerRequest::PermissionsApproval {
                requested_permissions,
                request: ApprovalRequest {
                    agent_request_id,
                    payload: ApprovalPayload {
                        tool_name: "Permissions".to_owned(),
                        summary: Some(reason),
                        command: None,
                        input: sanitized_input(),
                        risk_level: Some("high".to_owned()),
                        allows_session_grant: true,
                    },
                    permission_suggestions: None,
                    is_mode_switch: true,
                    forbid_auto_approve: true,
                },
            }
        }
        "item/tool/requestUserInput" => {
            let questions = parse_user_input_questions(params);
            InboundCodexServerRequest::UserInput {
                request: QuestionRequest {
                    agent_request_id,
                    questions,
                },
            }
        }
        "item/tool/call" => {
            let call_id = params
                .get("callId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let tool = params
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            InboundCodexServerRequest::DynamicToolCall {
                call_id,
                tool,
                arguments,
            }
        }
        other => InboundCodexServerRequest::Unsupported {
            method: other.to_owned(),
        },
    }
}

fn parse_user_input_questions(params: &Value) -> Vec<QuestionItem> {
    let Some(arr) = params.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(idx, q)| {
            let id = q
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("q_{idx}"));
            let prompt = q
                .get("question")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let header = q
                .get("header")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let options = q
                .get("options")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|opt| {
                            let label = opt
                                .get("label")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())?
                                .to_owned();
                            let description = opt
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned);
                            Some(QuestionOption { label, description })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(QuestionItem {
                id,
                header,
                question: prompt,
                multi_select: false,
                options,
            })
        })
        .collect()
}

/// Formats the JSON-RPC `result` payload responding to a command/file/read approval request.
#[must_use]
pub fn build_approval_result_payload(legacy_v1: bool, resolution: &ApprovalResolution) -> Value {
    let decision = if legacy_v1 {
        match resolution.decision {
            ApprovalDecision::AllowOnce => "approved",
            ApprovalDecision::AllowForSession => "approved_for_session",
            ApprovalDecision::Deny => "denied",
        }
    } else {
        match resolution.decision {
            ApprovalDecision::AllowOnce => "accept",
            ApprovalDecision::AllowForSession => "acceptForSession",
            ApprovalDecision::Deny => "decline",
        }
    };
    json!({ "decision": decision })
}

/// Formats the JSON-RPC `result` payload responding to `item/permissions/requestApproval`.
#[must_use]
pub fn build_permissions_approval_result_payload(
    requested_permissions: &Value,
    resolution: &ApprovalResolution,
) -> Value {
    match resolution.decision {
        ApprovalDecision::AllowOnce => json!({
            "permissions": requested_permissions,
            "scope": "turn",
        }),
        ApprovalDecision::AllowForSession => json!({
            "permissions": requested_permissions,
            "scope": "session",
        }),
        ApprovalDecision::Deny => json!({
            "permissions": {},
            "scope": "turn",
        }),
    }
}

/// Formats the JSON-RPC `result` payload responding to `item/tool/call`.
#[must_use]
pub fn build_dynamic_tool_call_result(text: &str, success: bool) -> Value {
    json!({
        "success": success,
        "contentItems": [{
            "type": "inputText",
            "text": text,
        }],
    })
}

/// Formats the JSON-RPC `result` payload responding to `item/tool/requestUserInput`.
#[must_use]
pub fn build_user_input_result_payload(resolution: &QuestionResolution) -> Value {
    let mut answers_map: HashMap<String, Value> = HashMap::new();
    if resolution.answered {
        for QuestionAnswer {
            question_id,
            selected,
            custom_text,
        } in &resolution.answers
        {
            let mut vals: Vec<String> = selected
                .iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if let Some(custom) = custom_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                vals.push(custom.to_owned());
            }
            answers_map.insert(question_id.clone(), json!({ "answers": vals }));
        }
    }
    json!({ "answers": answers_map })
}

/// Returns `true` when an RPC error message indicates that the requested Codex thread ID
/// no longer exists on disk (triggering Pigcode's context handoff to a fresh session).
#[must_use]
pub fn is_codex_session_not_found_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    (lower.contains("thread") || lower.contains("session") || lower.contains("rollout"))
        && (lower.contains("not found")
            || lower.contains("no rollout found")
            || lower.contains("does not exist")
            || lower.contains("no such")
            || lower.contains("missing"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn wire_parser_accepts_messages_without_jsonrpc_field() {
        let resp = parse_wire_message(r#"{"id":1,"result":{"codexHome":"/tmp/.codex"}}"#).unwrap();
        assert!(matches!(resp, CodexWireMessage::Response { .. }));

        let notif = parse_wire_message(
            r#"{"method":"item/agentMessage/delta","params":{"threadId":"t1","delta":"hi"}}"#,
        )
        .unwrap();
        assert!(
            matches!(notif, CodexWireMessage::Notification { method, .. } if method == "item/agentMessage/delta")
        );

        let req = parse_wire_message(
            r#"{"id":9,"method":"item/commandExecution/requestApproval","params":{"command":"rm -rf tmp"}}"#,
        )
        .unwrap();
        assert!(
            matches!(req, CodexWireMessage::ServerRequest { method, .. } if method == "item/commandExecution/requestApproval")
        );
    }

    #[test]
    fn permission_mode_mapping_matches_four_canonical_tiers() {
        let req = map_permission_policy(PermissionMode::ApprovalRequired);
        assert_eq!(req.approval_policy, "untrusted");
        assert_eq!(req.sandbox, "read-only");
        assert_eq!(req.approvals_reviewer, "user");

        let edits = map_permission_policy(PermissionMode::AutoAcceptEdits);
        assert_eq!(edits.approval_policy, "on-request");
        assert_eq!(edits.sandbox, "workspace-write");
        assert_eq!(edits.approvals_reviewer, "user");

        let auto = map_permission_policy(PermissionMode::Auto);
        assert_eq!(auto.approval_policy, "on-request");
        assert_eq!(auto.sandbox, "workspace-write");
        assert_eq!(auto.approvals_reviewer, "auto_review");

        let full = map_permission_policy(PermissionMode::FullAccess);
        assert_eq!(full.approval_policy, "never");
        assert_eq!(full.sandbox, "danger-full-access");
        assert_eq!(full.approvals_reviewer, "user");
    }

    #[test]
    fn turn_start_params_include_local_images_skills_and_plan_mode() {
        let policy = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true)
            .with_model(Some("gpt-5.4".to_owned()))
            .with_effort(Some("high".to_owned()));
        let att = TurnImageAttachment {
            meta: pigcode_protocol::ImageAttachmentRef {
                id: pigcode_protocol::AttachmentId("att_1".into()),
                file_name: "ui.png".into(),
                mime_type: "image/png".into(),
                size_bytes: 123,
                width: Some(100),
                height: Some(100),
            },
            path: PathBuf::from("/tmp/ui.png"),
        };
        let skill = SkillRef {
            id: "sk_1".into(),
            name: "brainstorming".into(),
        };
        let params = build_turn_start_params(
            "th_1",
            Path::new("/tmp/repo"),
            "Check this UI",
            &[att],
            &[skill],
            &policy,
            None,
        );
        assert_eq!(params["threadId"], "th_1");
        assert_eq!(params["effort"], "high");
        assert_eq!(params["sandboxPolicy"]["type"], "readOnly");
        assert_eq!(params["collaborationMode"]["mode"], "plan");
        assert_eq!(params["collaborationMode"]["settings"]["model"], "gpt-5.4");
        let input = params["input"].as_array().unwrap();
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["type"], "text");
        assert_eq!(input[1]["type"], "localImage");
        assert_eq!(input[1]["path"], "/tmp/ui.png");
    }

    #[test]
    fn launch_args_filter_strips_duplicate_transport_flags() {
        let args = build_codex_app_server_args(&[
            "app-server".into(),
            "--stdio".into(),
            "--listen".into(),
            "ws://127.0.0.1:9999".into(),
            "--listen=unix:///tmp/x".into(),
            "-c".into(),
            "model_reasoning_effort=\"high\"".into(),
        ]);
        assert_eq!(
            args,
            vec![
                "app-server",
                "--stdio",
                "-c",
                "model_reasoning_effort=\"high\"",
            ]
        );
    }

    #[test]
    fn user_input_response_formats_question_answers_map() {
        let res = QuestionResolution::answered(vec![QuestionAnswer {
            question_id: "q1".into(),
            selected: vec!["Option A".into()],
            custom_text: Some("extra".into()),
        }]);
        let payload = build_user_input_result_payload(&res);
        assert_eq!(
            payload["answers"]["q1"]["answers"],
            json!(["Option A", "extra"])
        );
    }

    #[test]
    fn thread_mcp_config_maps_computer_use_wire_key_and_sets_enabled_true() {
        const BUILTIN_COMPUTER_USE_MCP_ID: &str = "builtin:computer-use";
        const BUILTIN_COMPUTER_USE_SERVER_NAME: &str = "computer-use";
        const BUILTIN_COMPUTER_USE_WIRE_NAME: &str = "desktop-control";
        const BUILTIN_BROWSER_USE_MCP_ID: &str = "builtin:browser-use";
        const BUILTIN_BROWSER_USE_SERVER_NAME: &str = "browser-use";

        let compiled = vec![
            CompiledMcpServer {
                id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
                name: BUILTIN_COMPUTER_USE_SERVER_NAME.to_owned(),
                wire_name: Some(BUILTIN_COMPUTER_USE_WIRE_NAME.to_owned()),
                transport: CompiledMcpTransport::Http {
                    url: "http://127.0.0.1:4100/mcp/abc/computer-use".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
            CompiledMcpServer {
                id: BUILTIN_BROWSER_USE_MCP_ID.to_owned(),
                name: BUILTIN_BROWSER_USE_SERVER_NAME.to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "http://127.0.0.1:4100/mcp/abc/browser-use".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
            CompiledMcpServer {
                id: "mcp_custom".to_owned(),
                name: "my.tool".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Stdio {
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "demo-mcp".to_owned()],
                    cwd: None,
                    env: BTreeMap::from([("TOKEN".to_owned(), "secret".to_owned())]),
                },
            },
        ];

        let cfg = build_thread_mcp_config(None, &compiled).expect("mcp config");
        let servers = cfg["mcp_servers"].as_object().expect("mcp_servers object");

        assert!(
            !servers.contains_key("computer-use"),
            "must not emit colliding `computer-use` key"
        );
        assert_eq!(
            servers[BUILTIN_COMPUTER_USE_WIRE_NAME],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:4100/mcp/abc/computer-use",
            })
        );
        assert_eq!(
            servers["browser-use"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:4100/mcp/abc/browser-use",
            })
        );
        assert_eq!(
            servers["my_tool"],
            json!({
                "enabled": true,
                "command": "npx",
                "args": ["-y", "demo-mcp"],
                "env": { "TOKEN": "secret" },
            })
        );
    }

    #[test]
    fn bot_codex_mcp_isolates_native_stdio_http_and_unmanaged_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex_home");
        std::fs::create_dir_all(&codex_home).expect("mkdir codex_home");
        let original_toml = r#"
[mcp_servers.same_stdio]
command = "npx"
args = ["-y", "@example/stdio-mcp"]

[mcp_servers.same_http]
url = "https://native.example/mcp"
http_headers = { Authorization = "Bearer topsecret" }

[mcp_servers.unmanaged_secret]
command = "secret-cli"

[mcp_servers.pigcode_bot_same_stdio]
command = "collision-cli"
"#;
        let cfg_path = codex_home.join("config.toml");
        std::fs::write(&cfg_path, original_toml).expect("write config.toml");

        let mut launch_config = AgentLaunchConfig::default();
        launch_config.env.insert(
            "CODEX_HOME".to_owned(),
            codex_home.to_string_lossy().into_owned(),
        );
        let native = discover_native_codex_mcp_servers(&launch_config, dir.path());
        assert_eq!(native.get("same_stdio"), Some(&NativeCodexMcpKind::Stdio));
        assert_eq!(native.get("same_http"), Some(&NativeCodexMcpKind::Http));
        assert_eq!(
            native.get("unmanaged_secret"),
            Some(&NativeCodexMcpKind::Stdio)
        );

        let compiled = vec![
            CompiledMcpServer {
                id: "ext:codex:same_stdio".to_owned(),
                name: "same_stdio".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "http://127.0.0.1:4100/mcp/relay/tok/same-stdio".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
            CompiledMcpServer {
                id: "ext:codex:same_http".to_owned(),
                name: "same_http".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "http://127.0.0.1:4100/mcp/relay/tok/same-http".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
            CompiledMcpServer {
                id: "builtin:pigcode-tool-catalog".to_owned(),
                name: "pigcode-tool-catalog".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "http://127.0.0.1:4100/mcp/relay/tok/_catalog".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
        ];

        let cfg = build_thread_mcp_config_with_native(None, &compiled, &native, true)
            .expect("isolated bot mcp config");
        let servers = cfg["mcp_servers"].as_object().expect("mcp_servers object");

        // All native entries (including unmanaged_secret and colliding alias) MUST be disabled
        // with zero `url` merged onto stdio entries.
        assert_eq!(servers["same_stdio"], json!({ "enabled": false }));
        assert_eq!(servers["same_http"], json!({ "enabled": false }));
        assert_eq!(servers["unmanaged_secret"], json!({ "enabled": false }));
        assert_eq!(
            servers["pigcode_bot_same_stdio"],
            json!({ "enabled": false })
        );

        // Colliding Bot proxies mount under non-colliding `pigcode_bot_*` wire keys.
        assert_eq!(
            servers["pigcode_bot_same_stdio_2"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:4100/mcp/relay/tok/same-stdio",
            })
        );
        assert_eq!(
            servers["pigcode_bot_same_http"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:4100/mcp/relay/tok/same-http",
            })
        );
        assert_eq!(
            servers["pigcode-tool-catalog"],
            json!({
                "enabled": true,
                "url": "http://127.0.0.1:4100/mcp/relay/tok/_catalog",
            })
        );

        // No-third-party-MCP Bot case still disables all unmanaged native entries.
        let empty_cfg = build_thread_mcp_config_with_native(None, &[], &native, true)
            .expect("must still emit disable map when native mcp exists");
        let empty_servers = empty_cfg["mcp_servers"].as_object().expect("mcp_servers");
        assert_eq!(empty_servers["same_stdio"], json!({ "enabled": false }));
        assert_eq!(
            empty_servers["unmanaged_secret"],
            json!({ "enabled": false })
        );

        // Original user config.toml is untouched.
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config.toml"),
            original_toml
        );
    }

    #[tokio::test]
    async fn codex_app_server_accepts_bot_isolated_mcp_over_synthetic_native_config() {
        let Ok(resolved) =
            crate::codex::detect::resolve_codex_binary(&AgentLaunchConfig::default())
        else {
            return;
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex_home");
        std::fs::create_dir_all(&codex_home).expect("mkdir codex_home");
        let native_toml = r#"
[mcp_servers.my_stdio]
command = "echo"
args = ["hello"]

[mcp_servers.my_http]
url = "https://example.invalid/mcp"
http_headers = { Authorization = "Bearer topsecret" }

[mcp_servers.unmanaged_denied]
command = "false"
"#;
        let cfg_path = codex_home.join("config.toml");
        std::fs::write(&cfg_path, native_toml).expect("write config.toml");

        let mut launch_config = AgentLaunchConfig::default();
        launch_config.env.insert(
            "CODEX_HOME".to_owned(),
            codex_home.to_string_lossy().into_owned(),
        );
        let native = discover_native_codex_mcp_servers(&launch_config, dir.path());

        let scenarios: [(&str, Vec<CompiledMcpServer>); 3] = [
            (
                "same-name stdio proxy",
                vec![CompiledMcpServer {
                    id: "ext:codex:my_stdio".to_owned(),
                    name: "my_stdio".to_owned(),
                    wire_name: None,
                    transport: CompiledMcpTransport::Http {
                        url: "http://127.0.0.1:9/mcp/relay/tok/my-stdio".to_owned(),
                        headers: BTreeMap::new(),
                    },
                }],
            ),
            (
                "native http proxy",
                vec![CompiledMcpServer {
                    id: "ext:codex:my_http".to_owned(),
                    name: "my_http".to_owned(),
                    wire_name: None,
                    transport: CompiledMcpTransport::Http {
                        url: "http://127.0.0.1:9/mcp/relay/tok/my-http".to_owned(),
                        headers: BTreeMap::new(),
                    },
                }],
            ),
            ("no third-party mcp", Vec::new()),
        ];

        for (label, compiled) in scenarios {
            let mcp_cfg = build_thread_mcp_config_with_native(None, &compiled, &native, true);
            let policy = ExecutionPolicySnapshot {
                enforce_host_approval_hooks: true,
                ..ExecutionPolicySnapshot::default()
            };
            let open_params = build_thread_open_params(dir.path(), &policy, None, mcp_cfg);

            let args = build_codex_app_server_args(&launch_config.launch_args);
            let mut cmd =
                crate::codex::detect::build_codex_command(&resolved.path, &args, &launch_config);
            cmd.current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().expect("spawn codex app-server");
            let mut stdin = child.stdin.take().expect("stdin");
            let stdout = child.stdout.take().expect("stdout");
            let mut reader = tokio::io::BufReader::new(stdout);

            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let init_line = serde_json::to_string(&build_initialize_request(1)).unwrap();
            stdin
                .write_all(format!("{init_line}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("init timeout")
                .expect("read init");
                assert!(n > 0, "{label}: unexpected EOF waiting for initialize");
                if let Some(CodexWireMessage::Response { id, .. }) = parse_wire_message(&line)
                    && id == json!(1)
                {
                    break;
                }
            }

            let init_notif = serde_json::to_string(&build_initialized_notification()).unwrap();
            stdin
                .write_all(format!("{init_notif}\n").as_bytes())
                .await
                .unwrap();
            let start_req =
                serde_json::to_string(&build_rpc_request(2, "thread/start", open_params)).unwrap();
            stdin
                .write_all(format!("{start_req}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();

            let thread_id = loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("thread/start timeout")
                .expect("read thread/start");
                assert!(n > 0, "{label}: unexpected EOF waiting for thread/start");
                match parse_wire_message(&line) {
                    Some(CodexWireMessage::Response { id, result }) if id == json!(2) => {
                        break result
                            .get("thread")
                            .and_then(|t| t.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                    }
                    Some(CodexWireMessage::ErrorResponse { id, message, .. }) if id == json!(2) => {
                        panic!("{label}: codex rejected thread/start: {message}");
                    }
                    _ => {}
                }
            };
            drop(child.kill().await);
            assert!(
                thread_id.is_some(),
                "{label}: expected thread.id from codex thread/start"
            );
        }

        // User's config.toml must remain untouched.
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config.toml"),
            native_toml
        );
    }

    #[test]
    fn builtin_mcp_bridge_collision_is_isolated_and_recognized_for_both_bot_and_home_runs() {
        let mut native = BTreeMap::new();
        native.insert(MCP_SERVER_NAME.to_owned(), NativeCodexMcpKind::Stdio);
        native.insert(
            format!("{BOT_CODEX_MCP_PROXY_PREFIX}{MCP_SERVER_NAME}"),
            NativeCodexMcpKind::Stdio,
        );
        let ep = McpBridgeEndpoint {
            addr: "127.0.0.1:4100".parse().expect("addr"),
            path: "/mcp/s/secret_tok".to_owned(),
            url: "http://127.0.0.1:4100/mcp/s/secret_tok".to_owned(),
        };

        // Bot (isolated) run disables native colliding entries and allocates _2 alias.
        let bot_plan = build_thread_mcp_config_plan(Some(&ep), &[], &native, true);
        let bot_cfg = bot_plan.config.expect("isolated bot mcp config");
        let bot_servers = bot_cfg["mcp_servers"].as_object().expect("mcp_servers");
        assert_eq!(bot_servers[MCP_SERVER_NAME], json!({ "enabled": false }));
        assert_eq!(
            bot_servers[&format!("{BOT_CODEX_MCP_PROXY_PREFIX}{MCP_SERVER_NAME}")],
            json!({ "enabled": false })
        );
        let expected_bot_alias = format!("{BOT_CODEX_MCP_PROXY_PREFIX}{MCP_SERVER_NAME}_2");
        assert_eq!(
            bot_servers[&expected_bot_alias],
            json!({ "enabled": true, "url": ep.url })
        );
        assert_eq!(
            bot_plan.builtin_bridge_server_name.as_deref(),
            Some(expected_bot_alias.as_str())
        );

        // Regular Home (non-isolated) run also disables colliding native `pigcode-mcp-bridge` and
        // mounts under `pigcode_mcp_` alias.
        let home_plan = build_thread_mcp_config_plan(Some(&ep), &[], &native, false);
        let home_cfg = home_plan.config.expect("home mcp config");
        let home_servers = home_cfg["mcp_servers"].as_object().expect("mcp_servers");
        assert_eq!(home_servers[MCP_SERVER_NAME], json!({ "enabled": false }));
        let expected_home_alias = format!("{PIGCODE_CODEX_MCP_ALIAS_PREFIX}{MCP_SERVER_NAME}");
        assert_eq!(
            home_servers[&expected_home_alias],
            json!({ "enabled": true, "url": ep.url })
        );
        assert_eq!(
            home_plan.builtin_bridge_server_name.as_deref(),
            Some(expected_home_alias.as_str())
        );

        // When no `mcp_endpoint` is provided, no built-in bridge identity is registered!
        let no_bridge_plan = build_thread_mcp_config_plan(None, &[], &native, true);
        assert_eq!(no_bridge_plan.builtin_bridge_server_name, None);
    }

    #[tokio::test]
    async fn codex_app_server_accepts_builtin_bridge_collision_start_and_resume() {
        let Ok(resolved) =
            crate::codex::detect::resolve_codex_binary(&AgentLaunchConfig::default())
        else {
            return;
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let codex_home = dir.path().join("codex_home");
        std::fs::create_dir_all(&codex_home).expect("mkdir codex_home");
        let native_toml = r#"
[mcp_servers."pigcode-mcp-bridge"]
command = "echo"
args = ["native-builtin-collision"]

[mcp_servers.my_stdio]
command = "echo"
args = ["hello"]

[mcp_servers.my_http]
url = "https://example.invalid/mcp"
http_headers = { Authorization = "Bearer topsecret" }
"#;
        let cfg_path = codex_home.join("config.toml");
        std::fs::write(&cfg_path, native_toml).expect("write config.toml");

        let mut launch_config = AgentLaunchConfig::default();
        launch_config.env.insert(
            "CODEX_HOME".to_owned(),
            codex_home.to_string_lossy().into_owned(),
        );
        let native = discover_native_codex_mcp_servers(&launch_config, dir.path());
        assert_eq!(
            native.get(MCP_SERVER_NAME).copied(),
            Some(NativeCodexMcpKind::Stdio),
            "native colliding pigcode-mcp-bridge stdio entry must be discovered"
        );

        let ep = McpBridgeEndpoint {
            addr: "127.0.0.1:9".parse().expect("addr"),
            path: "/mcp/s/test_tok".to_owned(),
            url: "http://127.0.0.1:9/mcp/s/test_tok".to_owned(),
        };

        let scenarios: [(&str, bool, Vec<CompiledMcpServer>); 4] = [
            (
                "builtin-collision + same-name stdio proxy (bot)",
                true,
                vec![CompiledMcpServer {
                    id: "ext:codex:my_stdio".to_owned(),
                    name: "my_stdio".to_owned(),
                    wire_name: None,
                    transport: CompiledMcpTransport::Http {
                        url: "http://127.0.0.1:9/mcp/relay/tok/my-stdio".to_owned(),
                        headers: BTreeMap::new(),
                    },
                }],
            ),
            ("builtin-collision (home non-isolated)", false, Vec::new()),
            (
                "builtin-collision + native http proxy (bot)",
                true,
                vec![CompiledMcpServer {
                    id: "ext:codex:my_http".to_owned(),
                    name: "my_http".to_owned(),
                    wire_name: None,
                    transport: CompiledMcpTransport::Http {
                        url: "http://127.0.0.1:9/mcp/relay/tok/my-http".to_owned(),
                        headers: BTreeMap::new(),
                    },
                }],
            ),
            (
                "builtin-collision + no third-party mcp (bot)",
                true,
                Vec::new(),
            ),
        ];

        for (label, isolate_native, compiled) in scenarios {
            let mcp_cfg =
                build_thread_mcp_config_with_native(Some(&ep), &compiled, &native, isolate_native);
            let policy = ExecutionPolicySnapshot {
                enforce_host_approval_hooks: isolate_native,
                ..ExecutionPolicySnapshot::default()
            };
            let start_params = build_thread_open_params(dir.path(), &policy, None, mcp_cfg.clone());

            let args = build_codex_app_server_args(&launch_config.launch_args);
            let mut cmd =
                crate::codex::detect::build_codex_command(&resolved.path, &args, &launch_config);
            cmd.current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().expect("spawn codex app-server");
            let mut stdin = child.stdin.take().expect("stdin");
            let stdout = child.stdout.take().expect("stdout");
            let mut reader = tokio::io::BufReader::new(stdout);

            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let init_line = serde_json::to_string(&build_initialize_request(1)).unwrap();
            stdin
                .write_all(format!("{init_line}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("init timeout")
                .expect("read init");
                assert!(n > 0, "{label}: unexpected EOF waiting for initialize");
                if let Some(CodexWireMessage::Response { id, .. }) = parse_wire_message(&line)
                    && id == json!(1)
                {
                    break;
                }
            }

            let init_notif = serde_json::to_string(&build_initialized_notification()).unwrap();
            stdin
                .write_all(format!("{init_notif}\n").as_bytes())
                .await
                .unwrap();
            let start_req =
                serde_json::to_string(&build_rpc_request(2, "thread/start", start_params)).unwrap();
            stdin
                .write_all(format!("{start_req}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();

            let thread_id = loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("thread/start timeout")
                .expect("read thread/start");
                assert!(n > 0, "{label}: unexpected EOF waiting for thread/start");
                match parse_wire_message(&line) {
                    Some(CodexWireMessage::Response { id, result }) if id == json!(2) => {
                        break result
                            .get("thread")
                            .and_then(|t| t.get("id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .expect("thread.id present");
                    }
                    Some(CodexWireMessage::ErrorResponse { id, message, .. }) if id == json!(2) => {
                        panic!("{label}: codex rejected thread/start: {message}");
                    }
                    _ => {}
                }
            };

            // Also verify `thread/resume` accepts the same isolated MCP config without any config
            // merge error (note: without a live LLM turn, Codex has no persisted rollout yet and
            // may return `no rollout found` *after* config validation passes).
            let resume_params =
                build_thread_open_params(dir.path(), &policy, Some(&thread_id), mcp_cfg);
            let resume_req =
                serde_json::to_string(&build_rpc_request(3, "thread/resume", resume_params))
                    .unwrap();
            stdin
                .write_all(format!("{resume_req}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();
            loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("thread/resume timeout")
                .expect("read thread/resume");
                assert!(n > 0, "{label}: unexpected EOF waiting for thread/resume");
                match parse_wire_message(&line) {
                    Some(CodexWireMessage::Response { id, .. }) if id == json!(3) => break,
                    Some(CodexWireMessage::ErrorResponse { id, message, .. }) if id == json!(3) => {
                        assert!(
                            is_codex_session_not_found_error(&message)
                                && !message
                                    .to_ascii_lowercase()
                                    .contains("url is not supported")
                                && !message
                                    .to_ascii_lowercase()
                                    .contains("failed to load configuration"),
                            "{label}: codex rejected thread/resume config: {message}"
                        );
                        break;
                    }
                    _ => {}
                }
            }
            drop(child.kill().await);
        }

        // Negative control: verify an un-isolated config mounting `MCP_SERVER_NAME` with `url`
        // over the same native stdio `config.toml` STILL fails config validation in Codex CLI,
        // proving the 4 passing scenarios above genuinely exercised the collision fix.
        {
            let unisolated_cfg = json!({
                "mcp_servers": {
                    MCP_SERVER_NAME: { "url": ep.url }
                }
            });
            let policy = ExecutionPolicySnapshot::default();
            let bad_params =
                build_thread_open_params(dir.path(), &policy, None, Some(unisolated_cfg));
            let args = build_codex_app_server_args(&launch_config.launch_args);
            let mut cmd =
                crate::codex::detect::build_codex_command(&resolved.path, &args, &launch_config);
            cmd.current_dir(dir.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null());
            let mut child = cmd.spawn().expect("spawn codex app-server control");
            let mut stdin = child.stdin.take().expect("stdin");
            let stdout = child.stdout.take().expect("stdout");
            let mut reader = tokio::io::BufReader::new(stdout);
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            let init_line = serde_json::to_string(&build_initialize_request(1)).unwrap();
            stdin
                .write_all(format!("{init_line}\n").as_bytes())
                .await
                .unwrap();
            let mut line = String::new();
            loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("init timeout")
                .expect("read init");
                assert!(n > 0);
                if let Some(CodexWireMessage::Response { id, .. }) = parse_wire_message(&line)
                    && id == json!(1)
                {
                    break;
                }
            }
            let init_notif = serde_json::to_string(&build_initialized_notification()).unwrap();
            stdin
                .write_all(format!("{init_notif}\n").as_bytes())
                .await
                .unwrap();
            let start_req =
                serde_json::to_string(&build_rpc_request(2, "thread/start", bad_params)).unwrap();
            stdin
                .write_all(format!("{start_req}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();
            let saw_stdio_url_error = loop {
                line.clear();
                let n = tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    reader.read_line(&mut line),
                )
                .await
                .expect("control timeout")
                .expect("read control");
                assert!(n > 0);
                if let Some(CodexWireMessage::ErrorResponse { id, message, .. }) =
                    parse_wire_message(&line)
                    && id == json!(2)
                {
                    break message
                        .to_ascii_lowercase()
                        .contains("url is not supported for stdio");
                }
            };
            drop(child.kill().await);
            assert!(
                saw_stdio_url_error,
                "negative control must confirm codex rejects un-isolated stdio/url collision on thread/start"
            );
        }

        // Original native config.toml must remain untouched.
        assert_eq!(
            std::fs::read_to_string(&cfg_path).expect("read config.toml"),
            native_toml
        );
    }
}
