//! Bidirectional `control_request`/`control_response` protocol handling for Claude Code CLI:
//! `can_use_tool` approvals (`allow-once`, `allow-for-session` with `updatedPermissions`, `deny`),
//! `AskUserQuestion` (`updatedInput.answers`), `ExitPlanMode` (`setMode` + `PolicyModeChanged`),
//! and graceful `interrupt` control frames (RFC 02 D5 & §5.2).
//!
//! Wire shapes follow the MIT-licensed `anthropics/claude-agent-sdk-python` control protocol.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, PermissionMode, QuestionAnswer, QuestionItem, QuestionOption,
};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::Mutex as AsyncMutex;
use tracing::debug;

use crate::agents::adapter::{
    AgentError, AgentEvent, AgentInteractionHandler, ApprovalRequest, ExecutionPolicySnapshot,
    QuestionRequest,
};
use crate::agents::claude::launch::{map_non_plan_permission_mode, parse_claude_permission_mode};
use crate::agents::claude::normalize::{
    InboundControlRequest, InboundControlRequestPayload, serialize_ndjson_line,
    summarize_tool_input,
};

/// Default graceful `control_request(interrupt)` timeout before escalating to process-tree
/// termination (RFC 02 D5 & §5.2).
pub const DEFAULT_INTERRUPT_GRACE: Duration = Duration::from_secs(3);

/// Claude Code built-in interactive question tool name.
pub const TOOL_ASK_USER_QUESTION: &str = "AskUserQuestion";

/// Claude Code built-in plan-exit mode transition tool name.
pub const TOOL_EXIT_PLAN_MODE: &str = "ExitPlanMode";

/// Claude Code built-in plan-enter mode transition tool name.
pub const TOOL_ENTER_PLAN_MODE: &str = "EnterPlanMode";

/// Cloneable async writer serializing NDJSON writes to Claude Code CLI's `stdin`.
#[derive(Clone)]
pub struct StdinWriter {
    inner: Arc<AsyncMutex<Option<ChildStdin>>>,
}

impl StdinWriter {
    /// Wraps a piped `ChildStdin` for concurrent line-atomic NDJSON writes.
    #[must_use]
    pub fn new(stdin: ChildStdin) -> Self {
        Self {
            inner: Arc::new(AsyncMutex::new(Some(stdin))),
        }
    }

    /// Serializes `value` as one NDJSON line and flushes it to `stdin`.
    pub async fn write_json(&self, value: &Value) -> Result<(), AgentError> {
        let line = serialize_ndjson_line(value)?;
        let mut guard = self.inner.lock().await;
        let Some(stdin) = guard.as_mut() else {
            return Err(AgentError::Process {
                message: "Claude Code CLI stdin is already closed".to_owned(),
            });
        };
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| AgentError::Process {
                message: format!("failed writing to Claude Code CLI stdin: {err}"),
            })?;
        stdin.flush().await.map_err(|err| AgentError::Process {
            message: format!("failed flushing Claude Code CLI stdin: {err}"),
        })?;
        Ok(())
    }

    /// Closes the underlying `stdin` pipe to signal EOF to the child process.
    pub async fn close(&self) {
        let mut guard = self.inner.lock().await;
        if let Some(mut stdin) = guard.take()
            && let Err(err) = stdin.shutdown().await
        {
            debug!(error = %err, "failed shutting down Claude Code CLI stdin pipe");
        }
    }
}

/// Result produced after handling an inbound CLI `control_request`.
#[derive(Debug, Clone, PartialEq)]
pub struct ControlDispatchOutcome {
    /// Serialized `control_response` envelope to write back to CLI `stdin`.
    pub response_json: Value,
    /// Optional normalized host events to emit (e.g. `PolicyModeChanged` on `ExitPlanMode`).
    pub post_events: Vec<AgentEvent>,
}

/// Builds an outbound `control_request(subtype: "interrupt")` message.
#[must_use]
pub fn build_interrupt_request_json(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "interrupt",
        }
    })
}

/// Builds an outbound `control_request(subtype: "set_permission_mode")` message.
#[must_use]
pub fn build_set_permission_mode_request_json(request_id: &str, mode: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "set_permission_mode",
            "mode": mode,
        }
    })
}

/// Wraps a successful `control_response` payload matching `anthropics/claude-agent-sdk-python`.
#[must_use]
pub fn build_control_response_success(request_id: &str, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        }
    })
}

/// Wraps an error `control_response` payload so unknown/failed requests never hang the CLI.
#[must_use]
pub fn build_control_response_error(request_id: &str, error: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "error",
            "request_id": request_id,
            "error": error,
        }
    })
}

/// Builds a `can_use_tool` allow `control_response`.
///
/// Always populates `updatedInput` with either the modified object or the original tool input
/// object (falling back to `{}` only if neither is an object), matching `claude-agent-sdk-python`'s
/// Zod-compatible contract so original arguments are never wiped out.
#[must_use]
pub fn build_can_use_tool_allow_response(
    request_id: &str,
    original_input: &Value,
    updated_input: Option<Value>,
    updated_permissions: Option<Value>,
) -> Value {
    let effective_input = match updated_input {
        Some(val) if val.is_object() => val,
        _ => ensure_object_value(original_input),
    };

    let mut body = Map::new();
    body.insert("behavior".to_owned(), Value::String("allow".to_owned()));
    body.insert("updatedInput".to_owned(), effective_input);

    if let Some(perms) = updated_permissions.filter(|val| !val.is_null()) {
        body.insert("updatedPermissions".to_owned(), perms);
    }

    build_control_response_success(request_id, Value::Object(body))
}

/// Builds a `can_use_tool` deny `control_response`.
#[must_use]
pub fn build_can_use_tool_deny_response(request_id: &str, reason: &str, interrupt: bool) -> Value {
    let mut body = Map::new();
    body.insert("behavior".to_owned(), Value::String("deny".to_owned()));
    body.insert("message".to_owned(), Value::String(reason.to_owned()));
    if interrupt {
        body.insert("interrupt".to_owned(), Value::Bool(true));
    }
    build_control_response_success(request_id, Value::Object(body))
}

/// Parses Claude Code's `AskUserQuestion` tool input into canonical Pigcode [`QuestionItem`]s.
#[must_use]
pub fn parse_ask_user_question_items(input: &Value) -> Vec<QuestionItem> {
    let Some(raw_questions) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut items = Vec::with_capacity(raw_questions.len());
    for (idx, raw) in raw_questions.iter().enumerate() {
        let Some(question) = raw
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let id = raw
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("q_{idx}"));

        let header = raw
            .get("header")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let multi_select = raw
            .get("multiSelect")
            .or_else(|| raw.get("multi_select"))
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let options = raw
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
                            .map(ToOwned::to_owned);
                        Some(QuestionOption { label, description })
                    })
                    .collect()
            })
            .unwrap_or_default();

        items.push(QuestionItem {
            id,
            header,
            question: question.to_owned(),
            multi_select,
            options,
        });
    }

    items
}

/// Builds the `updatedInput` object for `AskUserQuestion`, preserving the original `questions`
/// payload while populating `updatedInput.answers` as Claude Code's `Record<string, string>` map.
#[must_use]
pub fn build_ask_user_question_updated_input(
    original_input: &Value,
    items: &[QuestionItem],
    answers: &[QuestionAnswer],
) -> Value {
    let mut updated = match original_input.as_object() {
        Some(obj) => obj.clone(),
        None => Map::new(),
    };

    let mut answer_map = Map::new();
    let mut matched_answer_indices = HashSet::new();

    for item in items {
        if let Some((ans_idx, ans)) = answers
            .iter()
            .enumerate()
            .find(|(_, a)| a.question_id == item.id || a.question_id == item.question)
        {
            matched_answer_indices.insert(ans_idx);
            let formatted = format_question_answer(ans);
            answer_map.insert(item.question.clone(), Value::String(formatted));
        }
    }

    // Preserve any extra answers keyed directly by question text even if not matched above.
    for (idx, ans) in answers.iter().enumerate() {
        if matched_answer_indices.contains(&idx) {
            continue;
        }
        let key = ans.question_id.trim();
        if !key.is_empty() && !answer_map.contains_key(key) {
            answer_map.insert(key.to_owned(), Value::String(format_question_answer(ans)));
        }
    }

    updated.insert("answers".to_owned(), Value::Object(answer_map));
    Value::Object(updated)
}

/// Computes `updatedPermissions` (containing `type: "setMode"`) and the resulting Pigcode
/// [`PermissionMode`] when the user approves `ExitPlanMode`.
#[must_use]
pub fn build_exit_plan_mode_permissions(
    policy: &ExecutionPolicySnapshot,
    decision: ApprovalDecision,
    resolved_updated_permissions: Option<Value>,
) -> (Value, Option<PermissionMode>) {
    if !policy.enforce_host_approval_hooks
        && let Some(existing) = resolved_updated_permissions.as_ref()
        && let Some(parsed_mode) = extract_set_mode_permission(existing)
    {
        return (existing.clone(), parsed_mode);
    }

    let target_mode = if !policy.enforce_host_approval_hooks
        && decision == ApprovalDecision::AllowForSession
        && policy.permission_mode == PermissionMode::ApprovalRequired
    {
        PermissionMode::AutoAcceptEdits
    } else {
        policy.permission_mode
    };
    let claude_mode = if policy.enforce_host_approval_hooks {
        // P0-3: Keep Claude CLI in `"default"` mode so subsequent tools still invoke `can_use_tool`.
        "default"
    } else {
        map_non_plan_permission_mode(target_mode)
    };
    let set_mode_entry = json!({
        "type": "setMode",
        "mode": claude_mode,
        "destination": "session",
    });

    let mut entries = vec![set_mode_entry];
    if !policy.enforce_host_approval_hooks
        && let Some(Value::Array(extra)) = resolved_updated_permissions
    {
        entries.extend(extra);
    }

    (Value::Array(entries), Some(target_mode))
}

/// Dispatches an inbound CLI `control_request` through Pigcode's [`AgentInteractionHandler`]
/// (`ApprovalBridge`) and builds the corresponding `control_response`.
pub async fn handle_inbound_control_request(
    request: InboundControlRequest,
    policy: &ExecutionPolicySnapshot,
    interactions: &dyn AgentInteractionHandler,
) -> ControlDispatchOutcome {
    let request_id = request.request_id;
    match request.request {
        InboundControlRequestPayload::CanUseTool {
            tool_name,
            input,
            permission_suggestions,
            blocked_path,
            decision_reason,
            ..
        } => {
            if tool_name == TOOL_ASK_USER_QUESTION {
                let items = parse_ask_user_question_items(&input);
                if !items.is_empty() {
                    return handle_ask_user_question(&request_id, &input, items, interactions)
                        .await;
                }
            }

            if tool_name == TOOL_EXIT_PLAN_MODE {
                return handle_exit_plan_mode(
                    &request_id,
                    &input,
                    permission_suggestions,
                    decision_reason,
                    policy,
                    interactions,
                )
                .await;
            }

            if tool_name == TOOL_ENTER_PLAN_MODE {
                return handle_enter_plan_mode(&request_id, &input, decision_reason, interactions)
                    .await;
            }

            handle_standard_tool_approval(
                &request_id,
                tool_name,
                input,
                permission_suggestions,
                blocked_path,
                decision_reason,
                policy.enforce_host_approval_hooks,
                policy.plan_mode,
                interactions,
            )
            .await
        }
        InboundControlRequestPayload::Unknown => {
            debug!(
                request_id = %request_id,
                "received unrecognized Claude control_request subtype; replying with error"
            );
            ControlDispatchOutcome {
                response_json: build_control_response_error(
                    &request_id,
                    "unsupported control_request subtype",
                ),
                post_events: Vec::new(),
            }
        }
    }
}

async fn handle_ask_user_question(
    request_id: &str,
    original_input: &Value,
    items: Vec<QuestionItem>,
    interactions: &dyn AgentInteractionHandler,
) -> ControlDispatchOutcome {
    let question_req = QuestionRequest {
        agent_request_id: Some(request_id.to_owned()),
        questions: items.clone(),
    };

    match interactions.request_question(question_req).await {
        Ok(resolution) if resolution.answered => {
            let updated_input =
                build_ask_user_question_updated_input(original_input, &items, &resolution.answers);
            ControlDispatchOutcome {
                response_json: build_can_use_tool_allow_response(
                    request_id,
                    original_input,
                    Some(updated_input),
                    None,
                ),
                post_events: Vec::new(),
            }
        }
        Ok(resolution) => {
            let reason = resolution
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("User cancelled interactive question");
            ControlDispatchOutcome {
                response_json: build_can_use_tool_deny_response(request_id, reason, false),
                post_events: Vec::new(),
            }
        }
        Err(err) => ControlDispatchOutcome {
            response_json: build_can_use_tool_deny_response(
                request_id,
                &format!("failed to collect user answer: {err}"),
                false,
            ),
            post_events: Vec::new(),
        },
    }
}

async fn handle_exit_plan_mode(
    request_id: &str,
    original_input: &Value,
    permission_suggestions: Option<Value>,
    decision_reason: Option<String>,
    policy: &ExecutionPolicySnapshot,
    interactions: &dyn AgentInteractionHandler,
) -> ControlDispatchOutcome {
    let summary = decision_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            original_input
                .get("plan")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|plan| truncate_summary(plan, 200))
        })
        .or_else(|| Some("Exit plan mode and begin execution".to_owned()));

    let approval_req = ApprovalRequest {
        agent_request_id: Some(request_id.to_owned()),
        payload: ApprovalPayload {
            tool_name: TOOL_EXIT_PLAN_MODE.to_owned(),
            summary,
            command: None,
            input: (!original_input.is_null()).then(|| original_input.clone()),
            risk_level: Some("medium".to_owned()),
            allows_session_grant: !policy.enforce_host_approval_hooks,
        },
        permission_suggestions: if policy.enforce_host_approval_hooks {
            None
        } else {
            permission_suggestions.clone()
        },
        // RFC 02 §5.1–§5.3: plan/mode transitions MUST NEVER be auto-approved.
        is_mode_switch: true,
        forbid_auto_approve: true,
    };

    match interactions.request_approval(approval_req).await {
        Ok(resolution) if resolution.is_allowed() => {
            let resolved_perms = if resolution.decision == ApprovalDecision::AllowForSession {
                resolution.updated_permissions.or(permission_suggestions)
            } else {
                resolution.updated_permissions
            };
            let (updated_permissions, new_permission_mode) =
                build_exit_plan_mode_permissions(policy, resolution.decision, resolved_perms);

            ControlDispatchOutcome {
                response_json: build_can_use_tool_allow_response(
                    request_id,
                    original_input,
                    resolution.updated_input,
                    Some(updated_permissions),
                ),
                post_events: vec![AgentEvent::PolicyModeChanged {
                    permission_mode: new_permission_mode,
                    plan_mode: Some(false),
                }],
            }
        }
        Ok(resolution) => {
            let reason = resolution
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("User denied exiting plan mode");
            ControlDispatchOutcome {
                response_json: build_can_use_tool_deny_response(request_id, reason, false),
                post_events: Vec::new(),
            }
        }
        Err(err) => ControlDispatchOutcome {
            response_json: build_can_use_tool_deny_response(
                request_id,
                &format!("failed to resolve ExitPlanMode approval: {err}"),
                false,
            ),
            post_events: Vec::new(),
        },
    }
}

async fn handle_enter_plan_mode(
    request_id: &str,
    original_input: &Value,
    decision_reason: Option<String>,
    interactions: &dyn AgentInteractionHandler,
) -> ControlDispatchOutcome {
    let summary = decision_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| Some("Enter plan mode".to_owned()));

    let approval_req = ApprovalRequest {
        agent_request_id: Some(request_id.to_owned()),
        payload: ApprovalPayload {
            tool_name: TOOL_ENTER_PLAN_MODE.to_owned(),
            summary,
            command: None,
            input: (!original_input.is_null()).then(|| original_input.clone()),
            risk_level: Some("low".to_owned()),
            allows_session_grant: false,
        },
        permission_suggestions: None,
        // R8-P2-2: Entering Plan Mode is a mode switch — never auto-approved on unattended runs,
        // and when approved updates live `active_policy.plan_mode`, `BotMcpGate`/`BotToolRelay`,
        // and SQLite `threads.plan_mode` via `PolicyModeChanged`.
        is_mode_switch: true,
        forbid_auto_approve: true,
    };

    match interactions.request_approval(approval_req).await {
        Ok(resolution) if resolution.is_allowed() => {
            let set_mode = Value::Array(vec![json!({
                "type": "setMode",
                "mode": "plan",
                "destination": "session",
            })]);
            ControlDispatchOutcome {
                response_json: build_can_use_tool_allow_response(
                    request_id,
                    original_input,
                    resolution.updated_input,
                    Some(set_mode),
                ),
                post_events: vec![AgentEvent::PolicyModeChanged {
                    permission_mode: None,
                    plan_mode: Some(true),
                }],
            }
        }
        Ok(resolution) => {
            let reason = resolution
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("User denied entering plan mode");
            ControlDispatchOutcome {
                response_json: build_can_use_tool_deny_response(request_id, reason, false),
                post_events: Vec::new(),
            }
        }
        Err(err) => ControlDispatchOutcome {
            response_json: build_can_use_tool_deny_response(
                request_id,
                &format!("failed to resolve EnterPlanMode approval: {err}"),
                false,
            ),
            post_events: Vec::new(),
        },
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_standard_tool_approval(
    request_id: &str,
    tool_name: String,
    original_input: Value,
    permission_suggestions: Option<Value>,
    blocked_path: Option<String>,
    decision_reason: Option<String>,
    enforce_host_approval_hooks: bool,
    plan_mode: bool,
    interactions: &dyn AgentInteractionHandler,
) -> ControlDispatchOutcome {
    let summary = decision_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| summarize_tool_input(&tool_name, &original_input))
        .or_else(|| {
            blocked_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

    let command = if tool_name.eq_ignore_ascii_case("bash") {
        original_input
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    } else {
        None
    };

    let allows_session_grant = !enforce_host_approval_hooks
        && !plan_mode
        && has_non_empty_permission_suggestions(permission_suggestions.as_ref());
    let risk_level = classify_tool_risk(&tool_name).map(ToOwned::to_owned);

    let approval_req = ApprovalRequest {
        agent_request_id: Some(request_id.to_owned()),
        payload: ApprovalPayload {
            tool_name,
            summary,
            command,
            input: (!original_input.is_null()).then(|| original_input.clone()),
            risk_level,
            allows_session_grant,
        },
        permission_suggestions: if enforce_host_approval_hooks || plan_mode {
            None
        } else {
            permission_suggestions.clone()
        },
        is_mode_switch: false,
        forbid_auto_approve: plan_mode,
    };

    match interactions.request_approval(approval_req).await {
        Ok(resolution) if resolution.is_allowed() => {
            let updated_permissions = if enforce_host_approval_hooks || plan_mode {
                // P0-3 / Round 4: Never grant CLI-side session allowlists when Host approval hooks
                // must inspect every tool call OR while the thread is in Plan Mode.
                None
            } else if resolution.decision == ApprovalDecision::AllowForSession {
                resolution.updated_permissions.or(permission_suggestions)
            } else {
                resolution.updated_permissions
            };

            ControlDispatchOutcome {
                response_json: build_can_use_tool_allow_response(
                    request_id,
                    &original_input,
                    resolution.updated_input,
                    updated_permissions,
                ),
                post_events: Vec::new(),
            }
        }
        Ok(resolution) => {
            let reason = resolution
                .reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("User denied tool execution");
            ControlDispatchOutcome {
                response_json: build_can_use_tool_deny_response(request_id, reason, false),
                post_events: Vec::new(),
            }
        }
        Err(err) => ControlDispatchOutcome {
            response_json: build_can_use_tool_deny_response(
                request_id,
                &format!("failed to resolve tool approval: {err}"),
                false,
            ),
            post_events: Vec::new(),
        },
    }
}

fn format_question_answer(answer: &QuestionAnswer) -> String {
    let mut parts: Vec<String> = Vec::new();
    for sel in &answer.selected {
        let trimmed = sel.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    if let Some(custom) = answer
        .custom_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !parts.iter().any(|existing| existing == custom)
    {
        parts.push(custom.to_owned());
    }
    parts.join(", ")
}

fn extract_set_mode_permission(perms: &Value) -> Option<Option<PermissionMode>> {
    let entries = perms.as_array()?;
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) == Some("setMode") {
            let mode_str = entry
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Some(parse_claude_permission_mode(mode_str));
        }
    }
    None
}

fn has_non_empty_permission_suggestions(suggestions: Option<&Value>) -> bool {
    match suggestions {
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        _ => false,
    }
}

fn classify_tool_risk(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "Bash" => Some("high"),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => Some("medium"),
        "Read" | "Glob" | "Grep" => Some("low"),
        _ => None,
    }
}

fn ensure_object_value(value: &Value) -> Value {
    if value.is_object() {
        value.clone()
    } else {
        Value::Object(Map::new())
    }
}

fn truncate_summary(text: &str, max_chars: usize) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(text);
    let mut out = String::new();
    for (idx, ch) in first_line.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_response_preserves_original_input_and_conditional_permissions() {
        let orig = json!({ "command": "cargo test" });
        let once = build_can_use_tool_allow_response("r1", &orig, None, None);
        assert_eq!(once["type"], "control_response");
        assert_eq!(once["response"]["subtype"], "success");
        assert_eq!(once["response"]["request_id"], "r1");
        assert_eq!(once["response"]["response"]["behavior"], "allow");
        assert_eq!(once["response"]["response"]["updatedInput"], orig);
        assert!(
            once["response"]["response"]
                .get("updatedPermissions")
                .is_none()
        );

        let perms = json!([{"type": "addRules", "behavior": "allow", "destination": "session"}]);
        let session = build_can_use_tool_allow_response("r2", &orig, None, Some(perms.clone()));
        assert_eq!(session["response"]["response"]["updatedPermissions"], perms);
    }

    #[test]
    fn ask_user_question_formats_single_multi_and_custom_answers() {
        let input = json!({
            "questions": [
                {
                    "header": "Framework",
                    "question": "Which framework?",
                    "multiSelect": false,
                    "options": [{ "label": "Tokio" }, { "label": "Smol" }]
                },
                {
                    "header": "Features",
                    "question": "Which features?",
                    "multiSelect": true,
                    "options": [{ "label": "Metrics" }, { "label": "Tracing" }]
                }
            ]
        });

        let items = parse_ask_user_question_items(&input);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "q_0");
        assert!(!items[0].multi_select);
        assert!(items[1].multi_select);

        let answers = vec![
            QuestionAnswer {
                question_id: "q_0".to_owned(),
                selected: vec!["Tokio".to_owned()],
                custom_text: None,
            },
            QuestionAnswer {
                question_id: "q_1".to_owned(),
                selected: vec!["Metrics".to_owned(), "Tracing".to_owned()],
                custom_text: Some("Custom".to_owned()),
            },
        ];

        let updated = build_ask_user_question_updated_input(&input, &items, &answers);
        assert_eq!(updated["questions"], input["questions"]);
        assert_eq!(updated["answers"]["Which framework?"], "Tokio");
        assert_eq!(
            updated["answers"]["Which features?"],
            "Metrics, Tracing, Custom"
        );
    }

    #[test]
    fn exit_plan_mode_builds_set_mode_permission_update() {
        let policy = ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, true);
        let (perms, mode) =
            build_exit_plan_mode_permissions(&policy, ApprovalDecision::AllowOnce, None);
        assert_eq!(mode, Some(PermissionMode::AutoAcceptEdits));
        assert_eq!(perms[0]["type"], "setMode");
        assert_eq!(perms[0]["mode"], "acceptEdits");
        assert_eq!(perms[0]["destination"], "session");

        let policy_default = ExecutionPolicySnapshot::new(PermissionMode::ApprovalRequired, true);
        let (perms_session, mode_session) = build_exit_plan_mode_permissions(
            &policy_default,
            ApprovalDecision::AllowForSession,
            None,
        );
        assert_eq!(mode_session, Some(PermissionMode::AutoAcceptEdits));
        assert_eq!(perms_session[0]["mode"], "acceptEdits");
    }
}
