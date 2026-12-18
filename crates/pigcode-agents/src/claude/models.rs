//! Claude Code model catalog discovery via `control_request(initialize)` with deterministic
//! fallback to `CLAUDE_FALLBACK_MODELS` (`default`/`opus`/`sonnet`/`haiku`) and slash-command
//! extraction (RFC 02 §5.2).

use std::collections::HashSet;
use std::process::Stdio;
use std::time::Duration;

use pigcode_protocol::{AgentModelOption, ModelEffortOption};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};
use tracing::debug;
use uuid::Uuid;

use crate::acp::turn::{effort_display_label, sort_model_efforts};
use crate::adapter::{AgentError, AgentLaunchConfig, AgentSlashCommand};
use crate::claude::detect::{BinaryResolution, resolve_claude_binary};
use crate::claude::launch::{build_initialize_probe_args, spawn_claude_process_with_stderr};
use crate::claude::normalize::{
    ClaudeWireMessage, InboundControlResponseBody, MAX_NDJSON_LINE_BYTES, parse_wire_message,
    read_bounded_line, serialize_ndjson_line,
};
use crate::process_tree::{ProcessTreeRegistry, terminate_process_tree};

/// Default timeout for the ephemeral `control_request(initialize)` probe subprocess.
pub const DEFAULT_INITIALIZE_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Grace period when terminating the ephemeral `initialize` probe subprocess.
const PROBE_CLEANUP_GRACE: Duration = Duration::from_millis(500);

/// Static fallback model entry used when `control_request(initialize)` fails or returns no models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub context_window: Option<u32>,
    pub efforts: &'static [&'static str],
}

/// Canonical fallback Claude model list (`default`, `opus`, `sonnet`, `haiku`) per RFC 02 §5.2.
pub const CLAUDE_FALLBACK_MODELS: &[FallbackModelSpec] = &[
    FallbackModelSpec {
        id: "default",
        display_name: "Default (Claude Code)",
        context_window: None,
        efforts: &[],
    },
    FallbackModelSpec {
        id: "opus",
        display_name: "Claude Opus",
        context_window: Some(200_000),
        efforts: &["low", "medium", "high"],
    },
    FallbackModelSpec {
        id: "sonnet",
        display_name: "Claude Sonnet",
        context_window: Some(200_000),
        efforts: &["low", "medium", "high"],
    },
    FallbackModelSpec {
        id: "haiku",
        display_name: "Claude Haiku",
        context_window: Some(200_000),
        efforts: &[],
    },
];

/// Returns owned [`AgentModelOption`] entries built from [`CLAUDE_FALLBACK_MODELS`].
#[must_use]
pub fn fallback_models() -> Vec<AgentModelOption> {
    CLAUDE_FALLBACK_MODELS
        .iter()
        .map(|spec| AgentModelOption {
            id: spec.id.to_owned(),
            display_name: spec.display_name.to_owned(),
            context_window: spec.context_window,
            efforts: spec
                .efforts
                .iter()
                .map(|&lvl| ModelEffortOption {
                    value: lvl.to_owned(),
                    label: effort_display_label(lvl),
                })
                .collect(),
            default_effort: None,
        })
        .collect()
}

/// Parsed server capabilities returned by Claude Code CLI's `control_request(initialize)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeInitializeInfo {
    pub models: Vec<AgentModelOption>,
    pub commands: Vec<AgentSlashCommand>,
    pub raw: Value,
}

/// Builds the outbound `control_request(subtype: "initialize")` payload.
#[must_use]
pub fn build_initialize_request_json(request_id: &str) -> Value {
    json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "initialize",
        }
    })
}

/// Parses `response.response` from a successful `initialize` `control_response`.
#[must_use]
pub fn parse_initialize_response(payload: &Value) -> ClaudeInitializeInfo {
    let models = extract_models_from_value(payload);
    let commands = extract_commands_from_value(payload);
    ClaudeInitializeInfo {
        models,
        commands,
        raw: payload.clone(),
    }
}

/// Parses slash commands from a `system:init` `slash_commands` array.
#[must_use]
pub fn parse_slash_command_array(items: &[Value]) -> Vec<AgentSlashCommand> {
    let mut commands = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        if let Some(cmd) = parse_single_command(item)
            && seen.insert(cmd.name.clone())
        {
            commands.push(cmd);
        }
    }
    commands
}

/// Discovers Claude Code CLI models via `control_request(initialize)`, transparently falling back
/// to [`CLAUDE_FALLBACK_MODELS`] if the probe fails, times out, or returns an empty model list.
pub async fn discover_models_with_fallback(
    config: &AgentLaunchConfig,
    timeout: Duration,
    process_tree: Option<&ProcessTreeRegistry>,
) -> Vec<AgentModelOption> {
    match probe_claude_initialize(config, timeout, process_tree).await {
        Ok(info) if !info.models.is_empty() => info.models,
        Ok(_) => {
            debug!("Claude initialize returned empty model list; using CLAUDE_FALLBACK_MODELS");
            fallback_models()
        }
        Err(err) => {
            debug!(
                error = %err,
                "Claude initialize probe failed; falling back to CLAUDE_FALLBACK_MODELS"
            );
            fallback_models()
        }
    }
}

/// Discovers Claude Code CLI slash commands via `control_request(initialize)`, returning an
/// empty list if the probe is unavailable.
pub async fn discover_commands(
    config: &AgentLaunchConfig,
    timeout: Duration,
    process_tree: Option<&ProcessTreeRegistry>,
) -> Vec<AgentSlashCommand> {
    match probe_claude_initialize(config, timeout, process_tree).await {
        Ok(info) => info.commands,
        Err(err) => {
            debug!(
                error = %err,
                "Claude initialize probe failed while listing commands; returning empty list"
            );
            Vec::new()
        }
    }
}

/// Spawns an ephemeral bidirectional Claude CLI process, sends `control_request(initialize)`,
/// parses its `control_response`, and guarantees process-tree cleanup on exit or timeout.
pub async fn probe_claude_initialize(
    config: &AgentLaunchConfig,
    timeout: Duration,
    process_tree: Option<&ProcessTreeRegistry>,
) -> Result<ClaudeInitializeInfo, AgentError> {
    let binary_path = match resolve_claude_binary(config) {
        BinaryResolution::Found(path) => path,
        BinaryResolution::NotFound { reason } => {
            return Err(AgentError::Unavailable { message: reason });
        }
    };

    let args = build_initialize_probe_args(config);
    // Discard probe stderr (`Stdio::null()`) so verbose CLI startup diagnostics (>64 KiB)
    // can never fill an unread stderr pipe buffer and deadlock the probe.
    let mut spawned = spawn_claude_process_with_stderr(
        &binary_path,
        &args,
        None,
        config,
        process_tree,
        None,
        None,
        Stdio::null(),
    )?;

    let request_id = format!("init_{}", Uuid::new_v4().simple());
    let req_line = serialize_ndjson_line(&build_initialize_request_json(&request_id))?;

    let mut stdin = spawned.child.stdin.take();
    let stdout = spawned.child.stdout.take();

    let probe_result = async {
        let Some(ref mut stdin_pipe) = stdin else {
            return Err(AgentError::Process {
                message: "Claude initialize probe missing piped stdin".to_owned(),
            });
        };
        stdin_pipe
            .write_all(req_line.as_bytes())
            .await
            .map_err(|err| AgentError::Process {
                message: format!("failed writing initialize control_request: {err}"),
            })?;
        stdin_pipe
            .flush()
            .await
            .map_err(|err| AgentError::Process {
                message: format!("failed flushing initialize control_request: {err}"),
            })?;

        let Some(stdout_pipe) = stdout else {
            return Err(AgentError::Process {
                message: "Claude initialize probe missing piped stdout".to_owned(),
            });
        };
        let mut reader = BufReader::new(stdout_pipe);
        let mut fallback_commands: Vec<AgentSlashCommand> = Vec::new();

        loop {
            let line = read_bounded_line(&mut reader, MAX_NDJSON_LINE_BYTES)
                .await
                .map_err(|err| AgentError::Protocol {
                    code: None,
                    message: err.to_string(),
                })?;

            let Some(raw_line) = line else {
                if !fallback_commands.is_empty() {
                    return Ok(ClaudeInitializeInfo {
                        models: Vec::new(),
                        commands: fallback_commands,
                        raw: Value::Null,
                    });
                }
                return Err(AgentError::Protocol {
                    code: None,
                    message: "Claude initialize probe exited before replying to initialize"
                        .to_owned(),
                });
            };

            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(wire_msg) = parse_wire_message(trimmed) else {
                continue;
            };

            match wire_msg {
                ClaudeWireMessage::ControlResponse(ctrl) => match ctrl.response {
                    InboundControlResponseBody::Success {
                        request_id: resp_id,
                        response,
                    } if resp_id == request_id => {
                        let payload = response.unwrap_or(Value::Null);
                        let mut info = parse_initialize_response(&payload);
                        if info.commands.is_empty() && !fallback_commands.is_empty() {
                            info.commands = fallback_commands;
                        }
                        return Ok(info);
                    }
                    InboundControlResponseBody::Error {
                        request_id: resp_id,
                        error,
                    } if resp_id == request_id => {
                        return Err(AgentError::Protocol {
                            code: None,
                            message: error
                                .unwrap_or_else(|| "Claude initialize returned error".to_owned()),
                        });
                    }
                    _ => {}
                },
                ClaudeWireMessage::System(sys)
                    if sys.subtype.as_deref() == Some("init") && !sys.slash_commands.is_empty() =>
                {
                    fallback_commands = parse_slash_command_array(&sys.slash_commands);
                }
                _ => {}
            }
        }
    };

    let outcome = match tokio::time::timeout(timeout, probe_result).await {
        Ok(res) => res,
        Err(_) => Err(AgentError::Timeout {
            message: format!(
                "Claude control_request(initialize) timed out after {}ms",
                timeout.as_millis()
            ),
        }),
    };

    // Always close stdin and clean up the ephemeral probe process tree.
    drop(stdin);
    let exited_cleanly = tokio::time::timeout(Duration::from_millis(300), spawned.child.wait())
        .await
        .is_ok_and(|res| res.is_ok());

    if !exited_cleanly {
        if let Some(record) = &spawned.tracked
            && let Err(err) = terminate_process_tree(
                record.pid,
                record.start_time_secs,
                record.pgid,
                PROBE_CLEANUP_GRACE,
            )
            .await
        {
            debug!(
                pid = record.pid,
                error = %err,
                "failed terminating Claude initialize probe process tree"
            );
        }
        if let Err(err) = spawned.child.start_kill() {
            debug!(error = %err, "start_kill on Claude initialize probe returned error");
        }
        if tokio::time::timeout(Duration::from_millis(300), spawned.child.wait())
            .await
            .is_err()
        {
            debug!("timed out waiting for Claude initialize probe process to exit");
        }
    }

    if let (Some(reg), Some(record)) = (&spawned.registry, &spawned.tracked)
        && let Err(err) = reg.unregister_process(record.pid, record.start_time_secs)
    {
        debug!(
            pid = record.pid,
            error = %err,
            "failed unregistering Claude initialize probe from agent-processes.json"
        );
    }

    outcome
}

fn extract_models_from_value(payload: &Value) -> Vec<AgentModelOption> {
    let Some(array) = payload
        .get("models")
        .or_else(|| payload.get("available_models"))
        .or_else(|| payload.get("availableModels"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut models = Vec::new();
    let mut seen = HashSet::new();
    for entry in array {
        if let Some(option) = parse_single_model(entry)
            && seen.insert(option.id.clone())
        {
            models.push(option);
        }
    }
    models
}

fn parse_single_model(entry: &Value) -> Option<AgentModelOption> {
    if let Some(id_str) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(AgentModelOption {
            id: id_str.to_owned(),
            display_name: id_str.to_owned(),
            context_window: None,
            efforts: Vec::new(),
            default_effort: None,
        });
    }

    let obj = entry.as_object()?;
    let id = obj
        .get("value")
        .or_else(|| obj.get("id"))
        .or_else(|| obj.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let display_name = obj
        .get("displayName")
        .or_else(|| obj.get("display_name"))
        .or_else(|| obj.get("label"))
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let context_window = obj
        .get("contextWindow")
        .or_else(|| obj.get("context_window"))
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .or_else(|| {
            crate::support::model_limits::resolve_catalog_model_context_window(
                id,
                Some("claude"),
                None,
            )
            .and_then(|v| u32::try_from(v).ok())
        });

    let (efforts, default_effort) = parse_claude_model_efforts(obj);

    Some(AgentModelOption {
        id: id.to_owned(),
        display_name: display_name.to_owned(),
        context_window,
        efforts,
        default_effort,
    })
}

fn parse_claude_model_efforts(
    obj: &serde_json::Map<String, Value>,
) -> (Vec<ModelEffortOption>, Option<String>) {
    let supports_effort = obj
        .get("supportsEffort")
        .or_else(|| obj.get("supports_effort"))
        .and_then(Value::as_bool);
    if supports_effort == Some(false) {
        return (Vec::new(), None);
    }

    let mut efforts = Vec::new();
    if let Some(levels) = obj
        .get("supportedEffortLevels")
        .or_else(|| obj.get("supported_effort_levels"))
        .and_then(Value::as_array)
    {
        for item in levels {
            if let Some(raw) = item.as_str() {
                let val = raw.trim();
                if val.is_empty() || val.eq_ignore_ascii_case("default") {
                    continue;
                }
                let canonical_val = val.to_ascii_lowercase();
                efforts.push(ModelEffortOption {
                    label: effort_display_label(&canonical_val),
                    value: canonical_val,
                });
            } else if let Some(level_obj) = item.as_object()
                && let Some(raw_val) = level_obj
                    .get("value")
                    .or_else(|| level_obj.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
            {
                let canonical_val = raw_val.to_ascii_lowercase();
                let label = level_obj
                    .get("label")
                    .or_else(|| level_obj.get("name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(&canonical_val))
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| effort_display_label(&canonical_val));
                efforts.push(ModelEffortOption {
                    value: canonical_val,
                    label,
                });
            }
        }
    }

    if efforts.is_empty() && supports_effort == Some(true) {
        for lvl in ["low", "medium", "high"] {
            efforts.push(ModelEffortOption {
                value: lvl.to_owned(),
                label: effort_display_label(lvl),
            });
        }
    }

    sort_model_efforts(&mut efforts);

    let default_effort = obj
        .get("defaultEffort")
        .or_else(|| obj.get("default_effort"))
        .or_else(|| obj.get("defaultEffortLevel"))
        .or_else(|| obj.get("default_effort_level"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        .map(|raw| {
            efforts
                .iter()
                .find(|e| e.value.eq_ignore_ascii_case(raw))
                .map(|e| e.value.clone())
                .unwrap_or_else(|| raw.to_ascii_lowercase())
        });

    (efforts, default_effort)
}

fn extract_commands_from_value(payload: &Value) -> Vec<AgentSlashCommand> {
    let Some(array) = payload
        .get("commands")
        .or_else(|| payload.get("slash_commands"))
        .or_else(|| payload.get("slashCommands"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    parse_slash_command_array(array)
}

fn parse_single_command(entry: &Value) -> Option<AgentSlashCommand> {
    if let Some(raw_name) = entry.as_str() {
        let name = raw_name.trim().trim_start_matches('/');
        if name.is_empty() {
            return None;
        }
        return Some(AgentSlashCommand {
            name: name.to_owned(),
            description: None,
            argument_hint: None,
        });
    }

    let obj = entry.as_object()?;
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_start_matches('/'))
        .filter(|s| !s.is_empty())?;
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let argument_hint = obj
        .get("argumentHint")
        .or_else(|| obj.get("argument_hint"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Some(AgentSlashCommand {
        name: name.to_owned(),
        description,
        argument_hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_models_contain_canonical_four_tiers_with_per_model_efforts() {
        let models = fallback_models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["default", "opus", "sonnet", "haiku"]);

        assert!(models[0].efforts.is_empty());
        let expected: Vec<&str> = vec!["low", "medium", "high"];
        assert_eq!(
            models[1]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            models[2]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        assert!(models[3].efforts.is_empty());
    }

    #[test]
    fn parses_initialize_models_efforts_and_commands() {
        let payload = json!({
            "models": [
                {
                    "value": "default",
                    "displayName": "Default (recommended)",
                    "supportsEffort": true,
                    "supportedEffortLevels": ["max", "low", "high", "medium", "xhigh"],
                    "defaultEffort": "high"
                },
                {
                    "value": "claude-sonnet-4-5",
                    "displayName": "Sonnet 4.5",
                    "contextWindow": 200000,
                    "supportsEffort": true,
                    "supportedEffortLevels": ["low", "medium", "high"]
                },
                {
                    "id": "claude-haiku-4-5",
                    "display_name": "Haiku 4.5",
                    "context_window": 200000,
                    "supportsEffort": false,
                    "supportedEffortLevels": ["low", "high"]
                },
                {
                    "id": "claude-opus-4-1",
                    "display_name": "Opus 4.1",
                    "context_window": 200000,
                    "supportsEffort": true
                },
                { "value": "claude-sonnet-4-5", "displayName": "Duplicate" }
            ],
            "commands": [
                { "name": "/compact", "description": "Compact context", "argumentHint": "[focus]" },
                "clear"
            ]
        });

        let parsed = parse_initialize_response(&payload);
        assert_eq!(parsed.models.len(), 4);

        assert_eq!(parsed.models[0].id, "default");
        assert_eq!(
            parsed.models[0]
                .efforts
                .iter()
                .map(|e| (e.value.as_str(), e.label.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("low", "Low"),
                ("medium", "Medium"),
                ("high", "High"),
                ("xhigh", "Extra High"),
                ("max", "Max"),
            ]
        );
        assert_eq!(parsed.models[0].default_effort.as_deref(), Some("high"));

        assert_eq!(parsed.models[1].id, "claude-sonnet-4-5");
        assert_eq!(parsed.models[1].context_window, Some(200_000));
        assert_eq!(
            parsed.models[1]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high"]
        );

        assert_eq!(parsed.models[2].id, "claude-haiku-4-5");
        assert!(
            parsed.models[2].efforts.is_empty(),
            "supportsEffort=false must always yield empty efforts"
        );

        assert_eq!(parsed.models[3].id, "claude-opus-4-1");
        assert_eq!(
            parsed.models[3]
                .efforts
                .iter()
                .map(|e| e.value.as_str())
                .collect::<Vec<_>>(),
            vec!["low", "medium", "high"]
        );

        assert_eq!(parsed.commands.len(), 2);
        assert_eq!(parsed.commands[0].name, "compact");
        assert_eq!(parsed.commands[0].argument_hint.as_deref(), Some("[focus]"));
        assert_eq!(parsed.commands[1].name, "clear");
    }
}
