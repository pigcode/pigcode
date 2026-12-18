//! Pure MCP endpoint metadata, compiled MCP transport DTOs, wire config formatters, and
//! built-in tool name matching helpers shared across coding agent adapters.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Default server name reported during MCP `initialize`.
pub const MCP_SERVER_NAME: &str = "pigcode-mcp-bridge";

/// Built-in read-only MCP tool name automatically allowed by Host approval bridges.
pub const BUILTIN_TOOL_THREAD_READ: &str = "thread_read";

/// Reserved URL sub-route prefix used for per-run session tokens (`/mcp/<uuid>/s/<session_token>`).
const SESSION_SUBROUTE_SEGMENT: &str = "s";

/// Canonical built-in MCP server ID for Pigcode's cross-agent delegation endpoint.
pub const ORCHESTRATOR_MCP_SERVER_ID: &str = "builtin:delegation";

/// MCP server name exposed to Claude Code and ACP agents for cross-agent orchestration tools.
pub const ORCHESTRATOR_MCP_SERVER_NAME: &str = "pigcode-orchestrator";

/// Tool names exposed on the delegation MCP server / Codex dynamic tools.
pub const TOOL_ORCHESTRATOR_CAPABILITIES: &str = "orchestrator_capabilities";
pub const TOOL_DELEGATE_TASK: &str = "delegate_task";
pub const TOOL_TASK_MESSAGE: &str = "task_message";
pub const TOOL_TASK_STATUS: &str = "task_status";
pub const TOOL_TASK_CANCEL: &str = "task_cancel";
pub const TOOL_CHILD_QUESTION_RESPOND: &str = "child_question_respond";

/// All 6 built-in delegation tool names.
pub const ALL_DELEGATION_TOOLS: &[&str] = &[
    TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_DELEGATE_TASK,
    TOOL_TASK_MESSAGE,
    TOOL_TASK_STATUS,
    TOOL_TASK_CANCEL,
    TOOL_CHILD_QUESTION_RESPOND,
];

/// Built-in Host tools automatically approved without user interaction (RFC 02 §5.1).
///
/// Includes read-only `thread_read` and Pigcode's cross-agent orchestration control-plane tools
/// (which enforce strict permission monotonicity and human-only child tool approvals on the Host).
pub const BUILTIN_AUTO_APPROVE_TOOLS: &[&str] = &[
    BUILTIN_TOOL_THREAD_READ,
    TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_DELEGATE_TASK,
    TOOL_TASK_MESSAGE,
    TOOL_TASK_STATUS,
    TOOL_TASK_CANCEL,
    TOOL_CHILD_QUESTION_RESPOND,
];

/// Public connection metadata for a running local Streamable HTTP MCP bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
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

/// Unsealed, runtime-ready MCP transport compiled in memory for Agent launch.
/// Custom `Debug` redacts `env` and `headers` values so secrets never leak to tracing logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CompiledMcpTransport {
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
    },
}

impl fmt::Debug for CompiledMcpTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio {
                command,
                args,
                cwd,
                env,
            } => f
                .debug_struct("Stdio")
                .field("command", command)
                .field("args", args)
                .field("cwd", cwd)
                .field("env_keys", &env.keys().collect::<Vec<_>>())
                .finish(),
            Self::Http { url, headers } => f
                .debug_struct("Http")
                .field("url", url)
                .field("header_keys", &headers.keys().collect::<Vec<_>>())
                .finish(),
            Self::Sse { url, headers } => f
                .debug_struct("Sse")
                .field("url", url)
                .field("header_keys", &headers.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

/// One resolved, enabled MCP server compiled for an Agent session/turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompiledMcpServer {
    pub id: String,
    pub name: String,
    /// Optional wire-level server key sent to coding agents instead of `name` (e.g. when a CLI
    /// reserves the user-facing display name such as `computer-use` -> `desktop-control`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_name: Option<String>,
    pub transport: CompiledMcpTransport,
}

impl CompiledMcpServer {
    /// Returns the MCP server key sent over the wire to coding agents, keeping `name` unchanged.
    #[must_use]
    pub fn effective_wire_name(&self) -> &str {
        self.wire_name.as_deref().unwrap_or(self.name.as_str())
    }

    /// Serializes this server into Claude Code's `--mcp-config` server entry object.
    #[must_use]
    pub fn to_claude_entry_json(&self) -> Value {
        match &self.transport {
            CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("stdio"));
                obj.insert("command".to_owned(), json!(command));
                if !args.is_empty() {
                    obj.insert("args".to_owned(), json!(args));
                }
                if let Some(dir) = cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert("cwd".to_owned(), json!(dir));
                }
                if !env.is_empty() {
                    obj.insert("env".to_owned(), json!(env));
                }
                Value::Object(obj)
            }
            CompiledMcpTransport::Http { url, headers } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("http"));
                obj.insert("url".to_owned(), json!(url));
                if !headers.is_empty() {
                    obj.insert("headers".to_owned(), json!(headers));
                }
                Value::Object(obj)
            }
            CompiledMcpTransport::Sse { url, headers } => {
                let mut obj = Map::new();
                obj.insert("type".to_owned(), json!("sse"));
                obj.insert("url".to_owned(), json!(url));
                if !headers.is_empty() {
                    obj.insert("headers".to_owned(), json!(headers));
                }
                Value::Object(obj)
            }
        }
    }

    /// Serializes this server into ACP's `session/new` `mcpServers[]` wire object using `wire_name`
    /// as the ACP server `"name"`.
    #[must_use]
    pub fn to_acp_json_with_name(&self, wire_name: &str) -> Value {
        match &self.transport {
            CompiledMcpTransport::Stdio {
                command, args, env, ..
            } => {
                let env_list: Vec<Value> = env
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "name": wire_name,
                    "command": command,
                    "args": args,
                    "env": env_list,
                })
            }
            CompiledMcpTransport::Http { url, headers } => {
                let header_list: Vec<Value> = headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "http",
                    "name": wire_name,
                    "url": url,
                    "headers": header_list,
                })
            }
            CompiledMcpTransport::Sse { url, headers } => {
                let header_list: Vec<Value> = headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "type": "sse",
                    "name": wire_name,
                    "url": url,
                    "headers": header_list,
                })
            }
        }
    }

    /// Serializes this server into ACP's `session/new` `mcpServers[]` wire object using its
    /// canonical agent MCP wire name.
    #[must_use]
    pub fn to_acp_json(&self) -> Value {
        self.to_acp_json_with_name(self.effective_wire_name())
    }
}

/// Builds the merged Claude Code `--mcp-config` JSON document containing both the built-in
/// `pigcode` HTTP bridge (if present) and all compiled effective MCP servers.
#[must_use]
pub fn build_claude_mcp_config_json(
    bridge: Option<&McpBridgeEndpoint>,
    compiled: &[CompiledMcpServer],
) -> Value {
    let mut servers_map = Map::new();
    for server in compiled {
        let wire_name = server.effective_wire_name();
        if server.name.eq_ignore_ascii_case(MCP_SERVER_NAME)
            || wire_name.eq_ignore_ascii_case(MCP_SERVER_NAME)
        {
            continue;
        }
        servers_map
            .entry(wire_name.to_owned())
            .or_insert_with(|| server.to_claude_entry_json());
    }
    if let Some(endpoint) = bridge {
        let bridge_json = endpoint.claude_mcp_config_json(MCP_SERVER_NAME);
        if let Some(entry) = bridge_json
            .get("mcpServers")
            .and_then(|v| v.get(MCP_SERVER_NAME))
        {
            servers_map.insert(MCP_SERVER_NAME.to_owned(), entry.clone());
        }
    }
    json!({ "mcpServers": servers_map })
}

/// Computes a deterministic SHA-256 fingerprint across all compiled MCP servers (including unsealed
/// env/header values) so live Agent subprocesses transparently restart on any capability edit.
#[must_use]
pub fn compute_mcp_fingerprint(servers: &[CompiledMcpServer]) -> String {
    let mut hasher = Sha256::new();
    let mut sorted: Vec<&CompiledMcpServer> = servers.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    for s in sorted {
        hasher.update(s.name.as_bytes());
        hasher.update(b"\0");
        if let Some(wire_name) = &s.wire_name {
            hasher.update(b"wire=");
            hasher.update(wire_name.as_bytes());
            hasher.update(b"\0");
        }
        match &s.transport {
            CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                hasher.update(b"stdio\0");
                hasher.update(command.as_bytes());
                hasher.update(b"\0");
                for a in args {
                    hasher.update(a.as_bytes());
                    hasher.update(b"\x1f");
                }
                hasher.update(b"\0");
                if let Some(dir) = cwd {
                    hasher.update(dir.as_bytes());
                }
                hasher.update(b"\0");
                for (k, v) in env {
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                    hasher.update(b"\x1f");
                }
            }
            CompiledMcpTransport::Http { url, headers } => {
                hasher.update(b"http\0");
                hasher.update(url.as_bytes());
                hasher.update(b"\0");
                for (k, v) in headers {
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                    hasher.update(b"\x1f");
                }
            }
            CompiledMcpTransport::Sse { url, headers } => {
                hasher.update(b"sse\0");
                hasher.update(url.as_bytes());
                hasher.update(b"\0");
                for (k, v) in headers {
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                    hasher.update(b"\x1f");
                }
            }
        }
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

/// Returns `true` if `server` matches the exact trusted built-in MCP bridge wire server name
/// mounted by the Host for the current session (`None` always returns `false`, never falling back
/// to wildcard prefix or shape matching).
#[must_use]
pub fn matches_builtin_mcp_bridge_server(
    server: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    let Some(expected) = trusted_bridge_server
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    server.trim().eq_ignore_ascii_case(expected)
}

/// Returns `true` if `tool_name` refers specifically to Pigcode's built-in read-only `thread_read`
/// tool bound to the exact Host-mounted built-in MCP bridge identity registered for this session.
///
/// When `trusted_bridge_server` is `None` (no Host bridge mounted or unverified session), this
/// always returns `false` so third-party servers with colliding names can NEVER gain built-in
/// auto-approval.
#[must_use]
pub fn is_thread_read_auto_approved_tool_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    (trusted_bridge_server.is_some_and(|name| !name.trim().is_empty())
        && tool_name
            .trim()
            .eq_ignore_ascii_case(BUILTIN_TOOL_THREAD_READ))
        || is_qualified_thread_read_for_bridge(tool_name, trusted_bridge_server)
}

/// Requires a server-qualified tool identity. Providers with ambiguous tool metadata must use
/// interactive approval for unqualified calls, even when the Host bridge is mounted.
#[must_use]
pub fn is_qualified_thread_read_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    is_qualified_tool_for_server(
        tool_name,
        trusted_bridge_server,
        &["__", ".", "/"],
        |tool| tool == BUILTIN_TOOL_THREAD_READ,
    )
}

/// Requires a server-qualified delegation tool identity bound to `registered_server`.
#[must_use]
pub fn is_qualified_delegation_tool_for_server(
    tool_name: &str,
    registered_server: Option<&str>,
) -> bool {
    is_qualified_tool_for_server(
        tool_name,
        registered_server,
        &["__", ".", "/", "_"],
        |tool| ALL_DELEGATION_TOOLS.contains(&tool),
    )
}

fn is_qualified_tool_for_server(
    tool_name: &str,
    registered_server: Option<&str>,
    separators: &[&str],
    allowed_tool: impl Fn(&str) -> bool,
) -> bool {
    let normalized = tool_name.trim().to_ascii_lowercase();
    let (name, separators) = normalized
        .strip_prefix("mcp__")
        .map_or((normalized.as_str(), separators), |name| {
            (name, &["__"][..])
        });
    separators.iter().copied().any(|separator| {
        name.split_once(separator).is_some_and(|(server, tool)| {
            allowed_tool(tool) && matches_builtin_mcp_bridge_server(server, registered_server)
        })
    })
}

/// Convenience wrapper checking `thread_read` strictly against canonical `MCP_SERVER_NAME`
/// (`"pigcode-mcp-bridge"`). Runtime approval gates MUST use
/// [`is_thread_read_auto_approved_tool_for_bridge`] with the current session's registered bridge.
#[must_use]
pub fn is_thread_read_auto_approved_tool(tool_name: &str) -> bool {
    is_thread_read_auto_approved_tool_for_bridge(tool_name, Some(MCP_SERVER_NAME))
}

/// Returns `true` if `tool_name` refers specifically to one of Pigcode's cross-agent delegation
/// control-plane tools (bare Codex `dynamicTools` name or Pigcode's `pigcode-orchestrator` MCP
/// prefixes; arbitrary external MCP server prefixes like `mcp__evil__delegate_task` are rejected).
#[must_use]
pub fn is_delegation_auto_approved_tool(tool_name: &str) -> bool {
    let normalized = tool_name.trim().to_ascii_lowercase();
    ALL_DELEGATION_TOOLS.iter().any(|builtin| {
        normalized == *builtin
            || normalized == format!("mcp__pigcode-orchestrator__{builtin}")
            || normalized == format!("pigcode-orchestrator__{builtin}")
            || normalized == format!("pigcode-orchestrator.{builtin}")
            || normalized == format!("pigcode-orchestrator/{builtin}")
            || normalized == format!("pigcode-orchestrator_{builtin}")
    })
}

/// Returns `true` if `tool_name` refers to a Host-owned built-in tool eligible for automatic
/// approval bound to the active session's registered built-in MCP bridge (`trusted_bridge_server`).
#[must_use]
pub fn is_auto_approved_tool_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    is_thread_read_auto_approved_tool_for_bridge(tool_name, trusted_bridge_server)
        || is_delegation_auto_approved_tool(tool_name)
}

/// Convenience wrapper checking built-in tools strictly against canonical `MCP_SERVER_NAME`.
/// Runtime approval paths MUST use [`is_auto_approved_tool_for_bridge`] with the session's
/// registered bridge identity.
#[must_use]
pub fn is_auto_approved_tool(tool_name: &str) -> bool {
    is_auto_approved_tool_for_bridge(tool_name, Some(MCP_SERVER_NAME))
}
