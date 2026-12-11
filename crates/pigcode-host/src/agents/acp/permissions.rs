//! ACP `session/request_permission` handling, `interaction_` single-select question mapping,
//! session-scoped permission grants, strict `planMode`/`switch_mode` guards, and shared MCP
//! bridge server injection (RFC 02 §5.3).

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, PermissionMode, QuestionItem, QuestionOption,
};
use serde_json::{Value, json};
use tracing::{debug, warn};

use crate::agents::acp::catalog::AcpStdioMcpServerConfig;
use crate::agents::adapter::{
    AgentInteractionHandler, ApprovalRequest, ExecutionPolicySnapshot, QuestionRequest,
};
use crate::agents::approval::{
    is_qualified_delegation_tool_for_server, is_qualified_thread_read_for_bridge,
};
use crate::agents::mcp_bridge::{MCP_SERVER_NAME, McpBridgeEndpoint};
use crate::capabilities::{CompiledMcpServer, CompiledMcpTransport};

/// Prefix identifying an interactive user question encoded inside ACP `session/request_permission`.
pub const ACP_INTERACTION_PREFIX: &str = "interaction_";

/// One selectable option in an ACP `session/request_permission` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
    pub description: Option<String>,
}

/// Normalized tool-call metadata extracted from ACP `session/request_permission` `params.toolCall`.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpPermissionToolCall {
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<String>,
    pub tool_name: String,
    /// Tool identity supplied by the adapter, independent of the presentation title.
    pub reported_tool_name: Option<String>,
    pub command: Option<String>,
    pub raw_input: Option<Value>,
}

/// Parsed ACP `session/request_permission` request parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct AcpPermissionRequest {
    pub session_id: Option<String>,
    pub tool_call: AcpPermissionToolCall,
    pub options: Vec<AcpPermissionOption>,
}

/// Session-scoped memory of `allow-for-session` grants approved by the user during a live ACP
/// session. Mode switches and `planMode` requests are strictly excluded.
#[derive(Debug, Default)]
pub struct AcpSessionGrants {
    granted_keys: HashSet<String>,
}

impl AcpSessionGrants {
    /// Creates an empty grant store for a new ACP session.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Computes a canonical session grant key for `tool_call`.
    #[must_use]
    pub fn grant_key(tool_call: &AcpPermissionToolCall) -> String {
        let kind = tool_call
            .kind
            .as_deref()
            .map(|k| k.trim().to_ascii_lowercase())
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| "other".to_owned());
        let name = tool_call.tool_name.trim().to_ascii_lowercase();
        format!("{kind}:{name}")
    }

    /// Returns `true` if `tool_call` already has a session grant.
    #[must_use]
    pub fn is_granted(&self, tool_call: &AcpPermissionToolCall) -> bool {
        self.granted_keys.contains(&Self::grant_key(tool_call))
    }

    /// Records a session grant for `tool_call`.
    pub fn record_grant(&mut self, tool_call: &AcpPermissionToolCall) {
        self.granted_keys.insert(Self::grant_key(tool_call));
    }

    /// Returns the number of currently recorded session grants.
    #[must_use]
    pub fn len(&self) -> usize {
        self.granted_keys.len()
    }

    /// Returns `true` if no session grants have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.granted_keys.is_empty()
    }
}

/// Parses raw ACP `session/request_permission` `params` JSON.
#[must_use]
pub fn parse_permission_request(params: &Value) -> AcpPermissionRequest {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);

    let tool_call_val = params.get("toolCall").unwrap_or(&Value::Null);
    let tool_call_id = tool_call_val
        .get("toolCallId")
        .or_else(|| tool_call_val.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("tool_call")
        .to_owned();
    let title = tool_call_val
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let kind = tool_call_val
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let mut raw_input = tool_call_val
        .get("rawInput")
        .cloned()
        .filter(|v| !v.is_null());
    if let Some(locations) = tool_call_val
        .get("locations")
        .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
    {
        match raw_input.as_mut() {
            Some(Value::Object(map)) => {
                map.entry("locations".to_owned())
                    .or_insert_with(|| locations.clone());
            }
            None => {
                raw_input = Some(json!({ "locations": locations.clone() }));
            }
            Some(_) => {}
        }
    }
    let reported_tool_name = reported_permission_tool_name(tool_call_val);
    let tool_name = reported_tool_name
        .or(kind.as_deref().filter(|k| !k.eq_ignore_ascii_case("other")))
        .or(title.as_deref())
        .unwrap_or("tool")
        .to_owned();
    let command = raw_input.as_ref().and_then(extract_command_from_input);

    let mut options = Vec::new();
    if let Some(raw_options) = params.get("options").and_then(Value::as_array) {
        for opt in raw_options {
            let Some(option_id) = opt
                .get("optionId")
                .or_else(|| opt.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = opt
                .get("name")
                .or_else(|| opt.get("label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(option_id)
                .to_owned();
            let opt_kind = opt
                .get("kind")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("allow_once")
                .to_owned();
            let description = opt
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            options.push(AcpPermissionOption {
                option_id: option_id.to_owned(),
                name,
                kind: opt_kind,
                description,
            });
        }
    }

    AcpPermissionRequest {
        session_id,
        tool_call: AcpPermissionToolCall {
            tool_call_id,
            title,
            kind,
            tool_name,
            reported_tool_name: reported_tool_name.map(ToOwned::to_owned),
            command,
            raw_input,
        },
        options,
    }
}

/// Returns `true` if this ACP permission request carries the `interaction_` prefix and must be
/// presented to the user as a single-select question card via [`ApprovalBridge`].
#[must_use]
pub fn is_interaction_question(req: &AcpPermissionRequest) -> bool {
    starts_with_interaction_prefix(&req.tool_call.tool_call_id)
        || req
            .tool_call
            .kind
            .as_deref()
            .is_some_and(starts_with_interaction_prefix)
        || req
            .tool_call
            .title
            .as_deref()
            .is_some_and(starts_with_interaction_prefix)
        || starts_with_interaction_prefix(&req.tool_call.tool_name)
        || req
            .options
            .iter()
            .any(|opt| starts_with_interaction_prefix(&opt.option_id))
}

/// Returns `true` if `tool_call` represents a permission/plan mode switch (`switch_mode` /
/// `ExitPlanMode`), which MUST NEVER be auto-approved (RFC 02 §5.3).
#[must_use]
pub fn is_mode_switch_tool_call(tool_call: &AcpPermissionToolCall) -> bool {
    if let Some(ref kind) = tool_call.kind
        && matches_mode_switch_token(kind)
    {
        return true;
    }
    if matches_mode_switch_token(&tool_call.tool_name) {
        return true;
    }
    if let Some(ref title) = tool_call.title
        && matches_mode_switch_token(title)
    {
        return true;
    }
    if let Some(ref input) = tool_call.raw_input
        && let Some(raw_name) = input.get("toolName").and_then(Value::as_str)
        && matches_mode_switch_token(raw_name)
    {
        return true;
    }
    false
}

fn is_tightening_only_mode_switch(
    tool_call: &AcpPermissionToolCall,
    policy: &ExecutionPolicySnapshot,
) -> bool {
    let mentions_enter_plan = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        lower.contains("enterplanmode") || lower.contains("enter_plan_mode")
    };
    if mentions_enter_plan(&tool_call.tool_name)
        || tool_call.kind.as_deref().is_some_and(mentions_enter_plan)
        || tool_call.title.as_deref().is_some_and(mentions_enter_plan)
    {
        return true;
    }
    if let Some(ref input) = tool_call.raw_input {
        if input
            .get("toolName")
            .and_then(Value::as_str)
            .is_some_and(mentions_enter_plan)
        {
            return true;
        }
        for key in ["mode", "modeId", "mode_id", "targetMode", "target_mode"] {
            if let Some(raw_mode) = input.get(key).and_then(Value::as_str) {
                let lower = raw_mode.trim().to_ascii_lowercase();
                if (lower == "plan" || lower.contains("plan_mode") || lower.contains("plan-mode"))
                    && !lower.contains("exit")
                {
                    return true;
                }
                if !policy.plan_mode
                    && matches!(
                        lower.as_str(),
                        "default" | "ask" | "approval-required" | "approval_required"
                    )
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Authorized privilege-escalation / Plan-Mode-exit scope granted by one user-approved ACP
/// `switch_mode` permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovedModeSwitchPermit {
    /// Maximum `PermissionMode` authorized by the approved `switch_mode` request (`None` only for
    /// opaque `switch_mode` calls that did not declare an explicit target mode).
    pub max_permission_mode: Option<PermissionMode>,
    /// Whether this permit authorizes exiting Plan Mode.
    pub allow_exit_plan: bool,
}

fn parse_requested_mode_switch_target(tool_call: &AcpPermissionToolCall) -> Option<PermissionMode> {
    let input = tool_call.raw_input.as_ref()?;
    for key in ["mode", "modeId", "mode_id", "targetMode", "target_mode"] {
        let Some(raw_mode) = input.get(key).and_then(Value::as_str) else {
            continue;
        };
        let lower = raw_mode.trim().to_ascii_lowercase();
        match lower.as_str() {
            "default" | "ask" | "approval-required" | "approval_required" => {
                return Some(PermissionMode::ApprovalRequired);
            }
            "acceptedits" | "accept_edits" | "auto-accept-edits" | "auto_accept_edits"
            | "autoedit" | "auto_edit" => {
                return Some(PermissionMode::AutoAcceptEdits);
            }
            "auto" => {
                return Some(PermissionMode::Auto);
            }
            "bypasspermissions"
            | "bypass_permissions"
            | "full-access"
            | "full_access"
            | "yolo"
            | "dangerously-skip-permissions"
            | "dontask"
            | "dont_ask" => {
                return Some(PermissionMode::FullAccess);
            }
            _ => {}
        }
    }
    None
}

fn compute_mode_switch_permit(
    tool_call: &AcpPermissionToolCall,
    policy: &ExecutionPolicySnapshot,
) -> Option<ApprovedModeSwitchPermit> {
    if is_tightening_only_mode_switch(tool_call, policy) {
        return None;
    }
    let explicit_target = parse_requested_mode_switch_target(tool_call);
    let mentions_exit_plan = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        lower.contains("exitplan") || lower.contains("exit_plan") || lower.contains("exit-plan")
    };
    let is_exit_plan = mentions_exit_plan(&tool_call.tool_name)
        || tool_call.kind.as_deref().is_some_and(mentions_exit_plan)
        || tool_call.title.as_deref().is_some_and(mentions_exit_plan);
    let max_permission_mode = if let Some(target) = explicit_target {
        Some(target)
    } else if is_exit_plan {
        // Generic `ExitPlanMode` without an explicit mode target exits Plan Mode to the active
        // mode without silently authorizing a jump to `FullAccess`.
        Some(policy.permission_mode)
    } else {
        None
    };
    Some(ApprovedModeSwitchPermit {
        max_permission_mode,
        allow_exit_plan: true,
    })
}

/// Handles an inbound ACP `session/request_permission` request and also reports the authorized
/// [`ApprovedModeSwitchPermit`] (if any) when the user explicitly approved a widening or
/// Plan-Mode-exiting `switch_mode` transition and a real allow option was selected (never on
/// `cancelled_outcome()` or tightening transitions).
pub async fn handle_permission_request_with_meta(
    agent_request_id: String,
    params: &Value,
    policy: &ExecutionPolicySnapshot,
    grants: &Arc<Mutex<AcpSessionGrants>>,
    interactions: &Arc<dyn AgentInteractionHandler>,
    builtin_bridge_server_name: Option<&str>,
) -> (Value, Option<ApprovedModeSwitchPermit>) {
    handle_permission_request_with_registered_mcp(
        agent_request_id,
        params,
        policy,
        grants,
        interactions,
        builtin_bridge_server_name,
        None,
    )
    .await
}

pub(crate) async fn handle_permission_request_with_registered_mcp(
    agent_request_id: String,
    params: &Value,
    policy: &ExecutionPolicySnapshot,
    grants: &Arc<Mutex<AcpSessionGrants>>,
    interactions: &Arc<dyn AgentInteractionHandler>,
    builtin_bridge_server_name: Option<&str>,
    builtin_delegation_server_name: Option<&str>,
) -> (Value, Option<ApprovedModeSwitchPermit>) {
    let parsed = parse_permission_request(params);

    // 1. `interaction_` prefix -> ALWAYS route to single-select question card, never auto-approve.
    if is_interaction_question(&parsed) {
        return (
            handle_interaction_question(agent_request_id, &parsed, interactions).await,
            None,
        );
    }

    let is_mode_switch = is_mode_switch_tool_call(&parsed.tool_call);

    // 2. Strict RFC 02 §5.3 invariant: `planMode` and `switch_mode` are NEVER auto-approved,
    //    even under `full-access`, `auto-accept-edits`, or prior session grants.
    //    P0-3: Runs with `enforce_host_approval_hooks` (Bots) MUST also skip local ACP
    //    auto-approval so every tool call is evaluated by Host `ApprovalBridge` -> `RunApprovalPolicy`.
    let forbid_auto_approve = policy.plan_mode || is_mode_switch;

    if !forbid_auto_approve && !policy.enforce_host_approval_hooks {
        if let Some(option_id) = try_auto_approve_option(
            &parsed.tool_call,
            &parsed.options,
            policy,
            grants,
            builtin_bridge_server_name,
            builtin_delegation_server_name,
        ) {
            debug!(
                tool_name = %parsed.tool_call.tool_name,
                option_id = %option_id,
                permission_mode = ?policy.permission_mode,
                "auto-approved ACP permission request"
            );
            return (selected_outcome(option_id), None);
        }
    } else {
        debug!(
            tool_name = %parsed.tool_call.tool_name,
            plan_mode = policy.plan_mode,
            is_mode_switch,
            enforce_host_approval_hooks = policy.enforce_host_approval_hooks,
            "routing ACP permission request through Host ApprovalBridge"
        );
    }

    // 3. Interactive approval via Host `ApprovalBridge`.
    let approval_req = ApprovalRequest {
        agent_request_id: Some(agent_request_id),
        payload: ApprovalPayload {
            tool_name: if policy.enforce_host_approval_hooks {
                parsed
                    .tool_call
                    .reported_tool_name
                    .as_deref()
                    .or(parsed
                        .tool_call
                        .kind
                        .as_deref()
                        .filter(|kind| kind.bytes().all(|byte| byte.is_ascii_alphabetic())))
                    .unwrap_or("tool")
                    .to_owned()
            } else {
                parsed.tool_call.tool_name.clone()
            },
            summary: parsed.tool_call.title.clone(),
            command: parsed.tool_call.command.clone(),
            input: parsed.tool_call.raw_input.clone(),
            risk_level: Some(classify_risk_level(&parsed.tool_call, is_mode_switch).to_owned()),
            allows_session_grant: !forbid_auto_approve
                && !policy.enforce_host_approval_hooks
                && has_allow_option(&parsed.options),
        },
        permission_suggestions: None,
        is_mode_switch,
        // Home ACP already evaluated its shortcuts above using the reported identity. The
        // generic ApprovalBridge must not grant another shortcut based on the display name.
        forbid_auto_approve: forbid_auto_approve || !policy.enforce_host_approval_hooks,
    };

    let resolution = match interactions.request_approval(approval_req).await {
        Ok(res) => res,
        Err(err) => {
            warn!(
                tool_name = %parsed.tool_call.tool_name,
                error = %err,
                "ACP approval callback failed; returning cancelled outcome"
            );
            return (cancelled_outcome(), None);
        }
    };

    let (outcome, selected_allow) = match resolution.decision {
        ApprovalDecision::AllowOnce => {
            let opt = if policy.enforce_host_approval_hooks || forbid_auto_approve {
                // P1-3 / Round 4: Never fall back to `allow_always` when Host approval hooks must
                // inspect every subsequent tool call OR during Plan Mode / mode switches.
                select_allow_once_strict(&parsed.options)
            } else {
                select_allow_once_option(&parsed.options)
            };
            match opt {
                Some(option_id) => (selected_outcome(option_id), true),
                None => (cancelled_outcome(), false),
            }
        }
        ApprovalDecision::AllowForSession => {
            if policy.enforce_host_approval_hooks || forbid_auto_approve {
                // P0-3/P1-3 / Round 4: Never issue `allow_always` or record a local ACP session
                // grant when Host approval hooks are active OR during Plan Mode / mode switches.
                match select_allow_once_strict(&parsed.options) {
                    Some(option_id) => (selected_outcome(option_id), true),
                    None => (cancelled_outcome(), false),
                }
            } else {
                {
                    let mut guard = grants
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.record_grant(&parsed.tool_call);
                }
                match select_allow_always_option(&parsed.options) {
                    Some(option_id) => (selected_outcome(option_id), true),
                    None => (cancelled_outcome(), false),
                }
            }
        }
        ApprovalDecision::Deny => (
            select_reject_option(&parsed.options)
                .map(selected_outcome)
                .unwrap_or_else(cancelled_outcome),
            false,
        ),
    };
    // R10-P2-2: Only mint a mode-switch permit when an actual allow option was selected (never
    // when `cancelled_outcome()` was sent due to missing `allow_once`).
    let mode_switch_permit = if is_mode_switch && selected_allow {
        compute_mode_switch_permit(&parsed.tool_call, policy)
    } else {
        None
    };
    (outcome, mode_switch_permit)
}

pub async fn handle_permission_request(
    agent_request_id: String,
    params: &Value,
    policy: &ExecutionPolicySnapshot,
    grants: &Arc<Mutex<AcpSessionGrants>>,
    interactions: &Arc<dyn AgentInteractionHandler>,
) -> Value {
    handle_permission_request_with_meta(
        agent_request_id,
        params,
        policy,
        grants,
        interactions,
        None,
    )
    .await
    .0
}

/// Result of compiling ACP `mcpServers` entries along with any servers skipped due to unsupported
/// remote transports (`http`/`sse`) on the target ACP Agent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AcpMcpBuildOutcome {
    pub servers: Vec<Value>,
    /// Pairs of `(server_name, transport_kind)` skipped because the ACP Agent did not advertise
    /// the corresponding `mcpCapabilities.{http,sse}` capability.
    pub skipped_servers: Vec<(String, &'static str)>,
    /// Exact wire server name under which Pigcode's Host-owned built-in MCP bridge was mounted for
    /// this ACP session, or `None` if neither HTTP nor stdio Host bridge was mounted.
    pub builtin_bridge_server_name: Option<String>,
    pub(crate) builtin_delegation_server_name: Option<String>,
}

/// Builds the ACP `mcpServers` array for `session/new`, `session/resume`, `session/load`, and
/// `session/fork` (RFC 05 §2.4), combining the built-in `pigcode` bridge, Host-compiled
/// [`CompiledMcpServer`] entries, and any custom `extra_servers`, while filtering out HTTP/SSE
/// servers unsupported by the Agent and recording them in [`AcpMcpBuildOutcome::skipped_servers`].
#[must_use]
pub fn build_acp_mcp_servers_with_diagnostics(
    mcp_endpoint: Option<&McpBridgeEndpoint>,
    compiled_mcp: &[CompiledMcpServer],
    supports_http_mcp: bool,
    supports_sse_mcp: bool,
    stdio_fallback: Option<&AcpStdioMcpServerConfig>,
    extra_servers: &[Value],
) -> AcpMcpBuildOutcome {
    let mut outcome = AcpMcpBuildOutcome::default();
    let mut seen_names: HashSet<String> = HashSet::new();

    if let Some(endpoint) = mcp_endpoint {
        if supports_http_mcp {
            outcome
                .servers
                .push(endpoint.acp_mcp_server_json(MCP_SERVER_NAME));
            seen_names.insert(MCP_SERVER_NAME.to_ascii_lowercase());
            outcome.builtin_bridge_server_name = Some(MCP_SERVER_NAME.to_owned());
        } else if let Some(stdio) = stdio_fallback {
            debug!(
                server_name = MCP_SERVER_NAME,
                "ACP agent does not advertise HTTP MCP support; falling back to stdio MCP server"
            );
            outcome.servers.push(stdio.to_acp_json(MCP_SERVER_NAME));
            seen_names.insert(MCP_SERVER_NAME.to_ascii_lowercase());
            outcome.builtin_bridge_server_name = Some(MCP_SERVER_NAME.to_owned());
        } else {
            debug!(
                "ACP agent does not advertise HTTP MCP support and no stdio MCP fallback is configured; omitting HTTP MCP bridge"
            );
        }
    } else if let Some(stdio) = stdio_fallback {
        outcome.servers.push(stdio.to_acp_json(MCP_SERVER_NAME));
        seen_names.insert(MCP_SERVER_NAME.to_ascii_lowercase());
        outcome.builtin_bridge_server_name = Some(MCP_SERVER_NAME.to_owned());
    }

    for server in compiled_mcp {
        let wire_name = crate::computer_use::compiled_mcp_wire_name(server).trim();
        let key = wire_name.to_ascii_lowercase();
        let display_key = server.name.trim().to_ascii_lowercase();
        if key.is_empty()
            || key == MCP_SERVER_NAME
            || display_key == MCP_SERVER_NAME
            || seen_names.contains(&key)
            || (!display_key.is_empty() && seen_names.contains(&display_key))
        {
            continue;
        }
        match &server.transport {
            CompiledMcpTransport::Stdio { .. } => {
                outcome
                    .servers
                    .push(server.to_acp_json_with_name(wire_name));
                seen_names.insert(key);
                if !display_key.is_empty() {
                    seen_names.insert(display_key);
                }
            }
            CompiledMcpTransport::Http { .. } => {
                if supports_http_mcp {
                    outcome
                        .servers
                        .push(server.to_acp_json_with_name(wire_name));
                    if server.id == crate::agents::delegation::ORCHESTRATOR_MCP_SERVER_ID {
                        outcome.builtin_delegation_server_name = Some(wire_name.to_owned());
                    }
                    seen_names.insert(key);
                    if !display_key.is_empty() {
                        seen_names.insert(display_key);
                    }
                } else {
                    warn!(
                        server = %server.name,
                        wire_name = %wire_name,
                        transport = "http",
                        "skipping compiled HTTP MCP server unsupported by target ACP agent"
                    );
                    outcome.skipped_servers.push((server.name.clone(), "http"));
                }
            }
            CompiledMcpTransport::Sse { .. } => {
                if supports_sse_mcp {
                    outcome
                        .servers
                        .push(server.to_acp_json_with_name(wire_name));
                    seen_names.insert(key);
                    if !display_key.is_empty() {
                        seen_names.insert(display_key);
                    }
                } else {
                    warn!(
                        server = %server.name,
                        wire_name = %wire_name,
                        transport = "sse",
                        "skipping compiled SSE MCP server unsupported by target ACP agent"
                    );
                    outcome.skipped_servers.push((server.name.clone(), "sse"));
                }
            }
        }
    }

    for extra in extra_servers {
        if let Some(name) = extra.get("name").and_then(Value::as_str) {
            let lower = name.trim().to_ascii_lowercase();
            if lower == MCP_SERVER_NAME || seen_names.contains(&lower) {
                continue;
            }
        }
        let server_type = extra
            .get("type")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase());
        match server_type.as_deref() {
            Some("http") if !supports_http_mcp => {
                debug!("omitting extra HTTP MCP server unsupported by ACP agent");
                if let Some(name) = extra.get("name").and_then(Value::as_str) {
                    outcome.skipped_servers.push((name.to_owned(), "http"));
                }
            }
            Some("sse") if !supports_sse_mcp => {
                debug!("omitting extra SSE MCP server unsupported by ACP agent");
                if let Some(name) = extra.get("name").and_then(Value::as_str) {
                    outcome.skipped_servers.push((name.to_owned(), "sse"));
                }
            }
            _ => {
                if let Some(name) = extra.get("name").and_then(Value::as_str) {
                    seen_names.insert(name.trim().to_ascii_lowercase());
                }
                outcome.servers.push(extra.clone());
            }
        }
    }

    outcome
}

/// Builds the ACP `mcpServers` array for `session/new`, `session/resume`, and `session/load`.
///
/// Prefers the shared local Streamable HTTP MCP bridge (`McpBridgeEndpoint::acp_mcp_server_json`)
/// when the ACP Agent advertises `mcpCapabilities.http: true`, and falls back to the configured
/// stdio MCP server (`AcpStdioMcpServerConfig`) otherwise.
#[must_use]
pub fn build_acp_mcp_servers(
    mcp_endpoint: Option<&McpBridgeEndpoint>,
    supports_http_mcp: bool,
    supports_sse_mcp: bool,
    stdio_fallback: Option<&AcpStdioMcpServerConfig>,
    extra_servers: &[Value],
) -> Vec<Value> {
    build_acp_mcp_servers_with_diagnostics(
        mcp_endpoint,
        &[],
        supports_http_mcp,
        supports_sse_mcp,
        stdio_fallback,
        extra_servers,
    )
    .servers
}

/// Constructs a canonical ACP `cancelled` permission outcome.
#[must_use]
pub fn cancelled_outcome() -> Value {
    json!({
        "outcome": {
            "outcome": "cancelled"
        }
    })
}

/// Constructs a canonical ACP `selected` permission outcome for `option_id`.
#[must_use]
pub fn selected_outcome(option_id: &str) -> Value {
    json!({
        "outcome": {
            "outcome": "selected",
            "optionId": option_id
        }
    })
}

async fn handle_interaction_question(
    agent_request_id: String,
    parsed: &AcpPermissionRequest,
    interactions: &Arc<dyn AgentInteractionHandler>,
) -> Value {
    let has_prefixed_options = parsed
        .options
        .iter()
        .any(|opt| starts_with_interaction_prefix(&opt.option_id));

    let candidate_options: Vec<&AcpPermissionOption> = if has_prefixed_options {
        parsed
            .options
            .iter()
            .filter(|opt| starts_with_interaction_prefix(&opt.option_id))
            .collect()
    } else {
        let non_reject: Vec<&AcpPermissionOption> = parsed
            .options
            .iter()
            .filter(|opt| !is_reject_kind(&opt.kind))
            .collect();
        if non_reject.is_empty() {
            parsed.options.iter().collect()
        } else {
            non_reject
        }
    };

    let question_text = parsed
        .tool_call
        .raw_input
        .as_ref()
        .and_then(|input| {
            input
                .get("question")
                .or_else(|| input.get("prompt"))
                .or_else(|| input.get("message"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            parsed
                .tool_call
                .title
                .as_deref()
                .map(strip_interaction_prefix)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "Select an option".to_owned());

    let header = parsed
        .tool_call
        .raw_input
        .as_ref()
        .and_then(|input| input.get("header").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let question_id = parsed.tool_call.tool_call_id.clone();
    let question_item = QuestionItem {
        id: question_id.clone(),
        header,
        question: question_text,
        // RFC 02 §5.3: `interaction_` maps to a single-select question card.
        multi_select: false,
        options: candidate_options
            .iter()
            .map(|opt| QuestionOption {
                label: opt.name.clone(),
                description: opt.description.clone(),
            })
            .collect(),
    };

    let request = QuestionRequest {
        agent_request_id: Some(agent_request_id),
        questions: vec![question_item],
    };

    let resolution = match interactions.request_question(request).await {
        Ok(res) => res,
        Err(err) => {
            warn!(
                question_id = %question_id,
                error = %err,
                "ACP interaction question callback failed; returning cancelled outcome"
            );
            return cancelled_outcome();
        }
    };

    if !resolution.answered {
        return cancelled_outcome();
    }

    let answer = resolution
        .answers
        .iter()
        .find(|ans| ans.question_id == question_id)
        .or_else(|| resolution.answers.first());

    let Some(answer) = answer else {
        return cancelled_outcome();
    };

    let mut choice_tokens: Vec<&str> = answer
        .selected
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if let Some(custom) = answer
        .custom_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        choice_tokens.push(custom);
    }

    for token in choice_tokens {
        if let Some(matched) = find_matching_option(&candidate_options, token)
            .or_else(|| find_matching_option_slice(&parsed.options, token))
        {
            return selected_outcome(&matched.option_id);
        }
    }

    cancelled_outcome()
}

fn find_matching_option<'a>(
    options: &[&'a AcpPermissionOption],
    token: &str,
) -> Option<&'a AcpPermissionOption> {
    options
        .iter()
        .copied()
        .find(|opt| opt.option_id == token)
        .or_else(|| options.iter().copied().find(|opt| opt.name == token))
        .or_else(|| {
            options.iter().copied().find(|opt| {
                opt.option_id.eq_ignore_ascii_case(token) || opt.name.eq_ignore_ascii_case(token)
            })
        })
}

fn find_matching_option_slice<'a>(
    options: &'a [AcpPermissionOption],
    token: &str,
) -> Option<&'a AcpPermissionOption> {
    options
        .iter()
        .find(|opt| opt.option_id == token)
        .or_else(|| options.iter().find(|opt| opt.name == token))
        .or_else(|| {
            options.iter().find(|opt| {
                opt.option_id.eq_ignore_ascii_case(token) || opt.name.eq_ignore_ascii_case(token)
            })
        })
}

fn try_auto_approve_option<'a>(
    tool_call: &AcpPermissionToolCall,
    options: &'a [AcpPermissionOption],
    policy: &ExecutionPolicySnapshot,
    grants: &Arc<Mutex<AcpSessionGrants>>,
    builtin_bridge_server_name: Option<&str>,
    builtin_delegation_server_name: Option<&str>,
) -> Option<&'a str> {
    // Built-in safe read-only tools bound strictly to this session's mounted Host MCP bridge.
    if tool_call.reported_tool_name.as_deref().is_some_and(|name| {
        is_qualified_thread_read_for_bridge(name, builtin_bridge_server_name)
            || is_qualified_delegation_tool_for_server(name, builtin_delegation_server_name)
    }) && let Some(option_id) = select_allow_once_strict(options)
    {
        return Some(option_id);
    }

    // Session-scoped `allow-for-session` grant previously approved by the user.
    let has_session_grant = {
        let guard = grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.is_granted(tool_call)
    };
    if has_session_grant {
        return select_allow_always_option(options);
    }

    match policy.permission_mode {
        PermissionMode::FullAccess => select_allow_always_option(options),
        PermissionMode::AutoAcceptEdits => {
            if is_auto_accept_edit_kind(tool_call.kind.as_deref()) {
                select_allow_once_option(options)
            } else {
                None
            }
        }
        PermissionMode::Auto => {
            if is_auto_mode_safe_kind(tool_call.kind.as_deref()) {
                select_allow_once_option(options)
            } else {
                None
            }
        }
        PermissionMode::ApprovalRequired => None,
    }
}

fn is_auto_accept_edit_kind(kind: Option<&str>) -> bool {
    let Some(k) = kind else {
        return false;
    };
    matches!(
        k.trim().to_ascii_lowercase().as_str(),
        "edit" | "read" | "search" | "think" | "move"
    )
}

fn is_auto_mode_safe_kind(kind: Option<&str>) -> bool {
    let Some(k) = kind else {
        return false;
    };
    matches!(
        k.trim().to_ascii_lowercase().as_str(),
        "edit" | "read" | "search" | "think" | "move" | "fetch"
    )
}

fn has_allow_option(options: &[AcpPermissionOption]) -> bool {
    select_allow_once_option(options).is_some()
}

fn select_allow_once_strict(options: &[AcpPermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|opt| opt.kind.eq_ignore_ascii_case("allow_once"))
        .map(|opt| opt.option_id.as_str())
}

fn select_allow_once_option(options: &[AcpPermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|opt| opt.kind.eq_ignore_ascii_case("allow_once"))
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt.kind.eq_ignore_ascii_case("allow_always"))
        })
        .map(|opt| opt.option_id.as_str())
}

fn select_allow_always_option(options: &[AcpPermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|opt| opt.kind.eq_ignore_ascii_case("allow_always"))
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt.kind.eq_ignore_ascii_case("allow_once"))
        })
        .map(|opt| opt.option_id.as_str())
}

fn select_reject_option(options: &[AcpPermissionOption]) -> Option<&str> {
    options
        .iter()
        .find(|opt| opt.kind.eq_ignore_ascii_case("reject_once"))
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt.kind.eq_ignore_ascii_case("reject_always"))
        })
        .map(|opt| opt.option_id.as_str())
}

fn is_reject_kind(kind: &str) -> bool {
    matches!(
        kind.trim().to_ascii_lowercase().as_str(),
        "reject_once" | "reject_always"
    )
}

fn starts_with_interaction_prefix(value: &str) -> bool {
    let trimmed = value.trim();
    trimmed
        .as_bytes()
        .get(..ACP_INTERACTION_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(ACP_INTERACTION_PREFIX.as_bytes()))
}

fn strip_interaction_prefix(value: &str) -> &str {
    let trimmed = value.trim();
    if starts_with_interaction_prefix(trimmed) {
        trimmed
            .get(ACP_INTERACTION_PREFIX.len()..)
            .map(str::trim)
            .unwrap_or(trimmed)
    } else {
        trimmed
    }
}

fn matches_mode_switch_token(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower == "switch_mode"
        || lower == "switch-mode"
        || lower == "mode_switch"
        || lower == "exit_plan_mode"
        || lower == "exit-plan-mode"
        || lower == "exitplanmode"
        || lower.contains("switch_mode")
        || lower.contains("exit_plan_mode")
        || lower.contains("exitplanmode")
}

fn reported_permission_tool_name(tool_call_val: &Value) -> Option<&str> {
    tool_call_val
        .get("toolName")
        .or_else(|| tool_call_val.get("_meta").and_then(|m| m.get("toolName")))
        .or_else(|| {
            tool_call_val
                .get("_meta")
                .and_then(|m| m.get("claudeCode"))
                .and_then(|c| c.get("toolName"))
        })
        .or_else(|| tool_call_val.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_command_from_input(input: &Value) -> Option<String> {
    input
        .get("command")
        .or_else(|| input.get("cmd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn classify_risk_level(tool_call: &AcpPermissionToolCall, is_mode_switch: bool) -> &'static str {
    if is_mode_switch {
        return "high";
    }
    match tool_call
        .kind
        .as_deref()
        .unwrap_or("other")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "read" | "search" | "think" => "low",
        "edit" | "move" | "fetch" => "medium",
        "execute" | "delete" => "high",
        _ => "medium",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::adapter::{
        AgentError, ApprovalResolution, BoxFuture, QuestionRequest, QuestionResolution,
    };
    use pigcode_protocol::PermissionMode;

    struct RecordingInteractions {
        decision: ApprovalDecision,
        captured: Mutex<Vec<ApprovalRequest>>,
    }

    impl AgentInteractionHandler for RecordingInteractions {
        fn request_approval<'a>(
            &'a self,
            request: ApprovalRequest,
        ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
            self.captured
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(request);
            let decision = self.decision;
            Box::pin(async move {
                Ok(ApprovalResolution {
                    decision,
                    reason: None,
                    updated_permissions: None,
                    updated_input: None,
                    auto_approved: false,
                })
            })
        }

        fn request_question<'a>(
            &'a self,
            _request: QuestionRequest,
        ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
            Box::pin(async { Ok(QuestionResolution::cancelled("unused")) })
        }
    }

    #[tokio::test]
    async fn round2_enforce_host_hooks_never_falls_back_to_allow_always_and_separates_plan_mode() {
        let grants = Arc::new(Mutex::new(AcpSessionGrants::default()));

        // 1. When ACP only advertises `allow_always` (no `allow_once`) and Host hooks are enforced,
        //    BOTH AllowOnce and AllowForSession must fail closed to `cancelled`!
        let only_always_params = json!({
            "toolCall": {
                "toolCallId": "tc-1",
                "title": "Run shell",
                "kind": "execute",
                "rawInput": { "command": "echo hi" }
            },
            "options": [
                { "optionId": "opt-always", "name": "Always Allow", "kind": "allow_always" },
                { "optionId": "opt-reject", "name": "Reject", "kind": "reject_once" }
            ]
        });
        let policy_hooks = ExecutionPolicySnapshot {
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: true,
        };
        for decision in [
            ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowForSession,
        ] {
            let interactions: Arc<dyn AgentInteractionHandler> = Arc::new(RecordingInteractions {
                decision,
                captured: Mutex::new(Vec::new()),
            });
            let out = handle_permission_request(
                "req-1".to_owned(),
                &only_always_params,
                &policy_hooks,
                &grants,
                &interactions,
            )
            .await;
            assert_eq!(
                out.pointer("/outcome/outcome").and_then(Value::as_str),
                Some("cancelled"),
                "enforce_host_approval_hooks must NEVER select allow_always when allow_once is absent"
            );
        }

        // 2. Under `plan_mode = true`, normal tool call sets `forbid_auto_approve = true` while
        //    keeping `is_mode_switch = false` (distinct from real `switch_mode`).
        let recorder = Arc::new(RecordingInteractions {
            decision: ApprovalDecision::Deny,
            captured: Mutex::new(Vec::new()),
        });
        let interactions: Arc<dyn AgentInteractionHandler> = recorder.clone();
        let plan_policy = ExecutionPolicySnapshot {
            permission_mode: PermissionMode::FullAccess,
            plan_mode: true,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: true,
        };
        let _ = handle_permission_request(
            "req-plan".to_owned(),
            &only_always_params,
            &plan_policy,
            &grants,
            &interactions,
        )
        .await;
        let captured = recorder.captured.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert!(captured[0].forbid_auto_approve);
        assert!(!captured[0].is_mode_switch);
    }

    #[test]
    fn parse_permission_request_uses_tool_name_and_preserves_locations() {
        let params = json!({
            "sessionId": "ses_1",
            "toolCall": {
                "toolCallId": "call_1",
                "name": "shell",
                "title": "cat secrets/api_key.txt",
                "kind": "execute",
                "locations": [{ "path": "/repo/secrets/api_key.txt" }],
                "rawInput": { "command": "cat secrets/api_key.txt" }
            },
            "options": [
                { "optionId": "once", "name": "Allow once", "kind": "allow_once" }
            ]
        });
        let parsed = parse_permission_request(&params);
        assert_eq!(parsed.tool_call.tool_name, "shell");
        assert_eq!(
            parsed.tool_call.command.as_deref(),
            Some("cat secrets/api_key.txt")
        );
        assert_eq!(
            parsed
                .tool_call
                .raw_input
                .as_ref()
                .and_then(|v| v.pointer("/locations/0/path"))
                .and_then(Value::as_str),
            Some("/repo/secrets/api_key.txt")
        );
    }

    #[tokio::test]
    async fn acp_builtin_mcp_auto_approval_requires_matching_session_bridge_identity() {
        let grants = Arc::new(Mutex::new(AcpSessionGrants::new()));
        let policy = ExecutionPolicySnapshot {
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: false,
        };
        let make_params = |tool_name: &str| {
            json!({
                "toolCall": {
                    "toolCallId": "tc-bridge",
                    "name": tool_name,
                    "kind": "read"
                },
                "options": [
                    { "optionId": "opt-once", "name": "Allow once", "kind": "allow_once" },
                    { "optionId": "opt-reject", "name": "Reject", "kind": "reject_once" }
                ]
            })
        };

        // 1. Without a mounted Host bridge (`None`), even canonical `pigcode-mcp-bridge` must go
        //    through interactive approval!
        let rec_unmounted = Arc::new(RecordingInteractions {
            decision: ApprovalDecision::Deny,
            captured: Mutex::new(Vec::new()),
        });
        let inter_unmounted: Arc<dyn AgentInteractionHandler> = rec_unmounted.clone();
        let _ = handle_permission_request_with_meta(
            "req-unmounted".into(),
            &make_params("mcp__pigcode-mcp-bridge__thread_read"),
            &policy,
            &grants,
            &inter_unmounted,
            None,
        )
        .await;
        assert_eq!(
            rec_unmounted.captured.lock().unwrap().len(),
            1,
            "P1-3: unmounted ACP session must NOT auto-approve canonical bridge tool"
        );

        // 2. With canonical `pigcode-mcp-bridge` mounted, ONLY canonical auto-approves; third-party
        //    servers colliding with Codex prefix shapes or legacy `pigcode` must prompt!
        for spoofed in [
            "mcp__pigcode_bot_pigcode-mcp-bridge__thread_read",
            "mcp__pigcode_mcp_pigcode-mcp-bridge__thread_read",
            "mcp__pigcode__thread_read",
        ] {
            let rec_spoof = Arc::new(RecordingInteractions {
                decision: ApprovalDecision::Deny,
                captured: Mutex::new(Vec::new()),
            });
            let inter_spoof: Arc<dyn AgentInteractionHandler> = rec_spoof.clone();
            let _ = handle_permission_request_with_meta(
                "req-spoof".into(),
                &make_params(spoofed),
                &policy,
                &grants,
                &inter_spoof,
                Some(MCP_SERVER_NAME),
            )
            .await;
            assert_eq!(
                rec_spoof.captured.lock().unwrap().len(),
                1,
                "P1-3: ACP session must route colliding third-party `{spoofed}` through normal approval"
            );
        }

        let rec_legit = Arc::new(RecordingInteractions {
            decision: ApprovalDecision::Deny,
            captured: Mutex::new(Vec::new()),
        });
        let inter_legit: Arc<dyn AgentInteractionHandler> = rec_legit.clone();
        let (out_legit, _) = handle_permission_request_with_meta(
            "req-legit".into(),
            &make_params("mcp__pigcode-mcp-bridge__thread_read"),
            &policy,
            &grants,
            &inter_legit,
            Some(MCP_SERVER_NAME),
        )
        .await;
        assert_eq!(
            rec_legit.captured.lock().unwrap().len(),
            0,
            "P1-3: exact mounted Host bridge tool must auto-approve cleanly"
        );
        assert_eq!(
            out_legit
                .pointer("/outcome/optionId")
                .and_then(Value::as_str),
            Some("opt-once")
        );
    }
}
