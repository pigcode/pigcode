//! ACP `session/update` event normalization, streaming delta accumulation, and session metadata
//! extraction (RFC 02 §5.3).
//!
//! Normalizes streaming text (`agent_message_chunk`), reasoning (`agent_thought_chunk`), tool call
//! lifecycles (`tool_call` / `tool_call_update`), structured plans (`plan`), slash commands
//! (`available_commands_update`), mode transitions (`current_mode_update`), and config options
//! (`config_option_update`), while gracefully ignoring any unknown update variants.

use std::collections::HashMap;

use pigcode_protocol::{AgentModelOption, DeltaKind, PermissionMode, PlanStep, PlanStepStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::agents::adapter::{AgentEvent, AgentSlashCommand};
use crate::agents::approval::is_auto_approved_tool;

/// Single selectable option within an ACP [`AcpConfigOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfigOptionChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// ACP session configuration option returned by `session/new`, `session/set_config_option`, or
/// `config_option_update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpConfigOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(default)]
    pub options: Vec<AcpConfigOptionChoice>,
}

/// ACP session mode descriptor advertised in `session/new` `modes.availableModes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpModeDescriptor {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result of normalizing a single ACP `session/update` notification.
#[derive(Debug, Default)]
pub struct NormalizedUpdate {
    pub events: Vec<AgentEvent>,
    pub commands: Option<Vec<AgentSlashCommand>>,
    pub models: Option<Vec<AgentModelOption>>,
    pub config_options: Option<Vec<AcpConfigOption>>,
    pub current_mode_id: Option<String>,
}

#[derive(Debug, Default)]
struct TrackedTool {
    tool_name: String,
    summary: Option<String>,
    parent_tool_use_id: Option<String>,
    started: bool,
    completed: bool,
    output_buf: String,
}

/// Stateful per-turn normalizer that merges streaming text/reasoning chunks into persisted
/// messages while emitting real-time [`AgentEvent::Delta`] increments and tracking tool state.
#[derive(Debug, Default)]
pub struct TurnNormalizer {
    assistant_buf: String,
    assistant_parent_tool_use_id: Option<String>,
    full_assistant_text: String,
    reasoning_buf: String,
    reasoning_parent_tool_use_id: Option<String>,
    tools: HashMap<String, TrackedTool>,
    generated_tool_seq: u64,
}

impl TurnNormalizer {
    /// Creates a fresh normalizer for one `session/prompt` turn.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Processes a single ACP `session/update` notification `params` payload.
    pub fn handle_session_update(&mut self, params: &Value) -> NormalizedUpdate {
        let mut out = NormalizedUpdate::default();
        let update = params.get("update").unwrap_or(params);
        let Some(kind) = update
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .or_else(|| update.get("type").and_then(Value::as_str))
        else {
            debug!("ignoring ACP session/update without sessionUpdate discriminator");
            out.events.push(AgentEvent::Activity);
            return out;
        };

        let parent_tool_use_id = extract_parent_tool_use_id(update);

        match kind {
            "agent_message_chunk" => {
                self.handle_agent_message_chunk(update, parent_tool_use_id, &mut out);
            }
            "agent_thought_chunk" => {
                self.handle_agent_thought_chunk(update, parent_tool_use_id, &mut out);
            }
            "tool_call" => {
                self.handle_tool_call(update, parent_tool_use_id, &mut out);
            }
            "tool_call_update" => {
                self.handle_tool_call_update(update, parent_tool_use_id, &mut out);
            }
            "plan" => {
                let steps = parse_plan_steps(update);
                out.events.push(AgentEvent::PlanUpdated { steps });
            }
            "available_commands_update" => {
                let commands = extract_commands_from_update(update);
                out.commands = Some(commands);
                out.events.push(AgentEvent::Activity);
            }
            "current_mode_update" => {
                if let Some(mode_id) = update
                    .get("currentModeId")
                    .or_else(|| update.get("modeId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    out.current_mode_id = Some(mode_id.to_owned());
                    let (permission_mode, plan_mode) = map_acp_mode_to_policy(mode_id);
                    if permission_mode.is_some() || plan_mode.is_some() {
                        out.events.push(AgentEvent::PolicyModeChanged {
                            permission_mode,
                            plan_mode,
                        });
                    } else {
                        out.events.push(AgentEvent::Activity);
                    }
                } else {
                    out.events.push(AgentEvent::Activity);
                }
            }
            "config_option_update" => {
                if let Some(raw_opts) = update.get("configOptions") {
                    let parsed = parse_config_options(raw_opts);
                    let models = extract_models_from_config_options(&parsed);
                    if !models.is_empty() {
                        out.models = Some(models);
                    }
                    out.config_options = Some(parsed);
                }
                out.events.push(AgentEvent::Activity);
            }
            "user_message_chunk" | "session_info_update" | "usage_update" => {
                out.events.push(AgentEvent::Activity);
            }
            other => {
                debug!(
                    session_update = other,
                    "gracefully ignoring unknown ACP session/update variant"
                );
                out.events.push(AgentEvent::Activity);
            }
        }

        out
    }

    /// Flushes any buffered reasoning or assistant message segments at the end of a turn and
    /// returns `(final_events, aggregated_assistant_text)`.
    pub fn finish(&mut self) -> (Vec<AgentEvent>, Option<String>) {
        let mut events = Vec::new();
        self.flush_reasoning(&mut events);
        self.flush_assistant(&mut events);
        let final_text = if self.full_assistant_text.is_empty() {
            None
        } else {
            Some(self.full_assistant_text.clone())
        };
        (events, final_text)
    }

    fn handle_agent_message_chunk(
        &mut self,
        update: &Value,
        parent_tool_use_id: Option<String>,
        out: &mut NormalizedUpdate,
    ) {
        let Some(text) = extract_chunk_text(update) else {
            out.events.push(AgentEvent::Activity);
            return;
        };
        if text.is_empty() {
            out.events.push(AgentEvent::Activity);
            return;
        }

        self.flush_reasoning(&mut out.events);
        if !self.assistant_buf.is_empty() && self.assistant_parent_tool_use_id != parent_tool_use_id
        {
            self.flush_assistant(&mut out.events);
        }

        self.assistant_parent_tool_use_id = parent_tool_use_id.clone();
        self.assistant_buf.push_str(&text);
        self.full_assistant_text.push_str(&text);
        out.events.push(AgentEvent::Delta {
            kind: DeltaKind::Text,
            delta: text,
            tool_id: None,
            parent_tool_use_id,
        });
    }

    fn handle_agent_thought_chunk(
        &mut self,
        update: &Value,
        parent_tool_use_id: Option<String>,
        out: &mut NormalizedUpdate,
    ) {
        let Some(text) = extract_chunk_text(update) else {
            out.events.push(AgentEvent::Activity);
            return;
        };
        if text.is_empty() {
            out.events.push(AgentEvent::Activity);
            return;
        }

        self.flush_assistant(&mut out.events);
        if !self.reasoning_buf.is_empty() && self.reasoning_parent_tool_use_id != parent_tool_use_id
        {
            self.flush_reasoning(&mut out.events);
        }

        self.reasoning_parent_tool_use_id = parent_tool_use_id.clone();
        self.reasoning_buf.push_str(&text);
        out.events.push(AgentEvent::Delta {
            kind: DeltaKind::Reasoning,
            delta: text,
            tool_id: None,
            parent_tool_use_id,
        });
    }

    fn handle_tool_call(
        &mut self,
        update: &Value,
        parent_tool_use_id: Option<String>,
        out: &mut NormalizedUpdate,
    ) {
        self.flush_reasoning(&mut out.events);
        self.flush_assistant(&mut out.events);

        let tool_id = extract_tool_call_id(update).unwrap_or_else(|| {
            self.generated_tool_seq = self.generated_tool_seq.saturating_add(1);
            format!("acp_tool_{}", self.generated_tool_seq)
        });
        let tool_name = extract_tool_name(update);
        let summary = update
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let input = update.get("rawInput").cloned().filter(|v| !v.is_null());
        let status = update.get("status").and_then(Value::as_str);

        let entry = self.tools.entry(tool_id.clone()).or_default();
        if entry.tool_name.is_empty() {
            entry.tool_name = tool_name.clone();
        }
        if entry.summary.is_none() {
            entry.summary = summary.clone();
        }
        if entry.parent_tool_use_id.is_none() {
            entry.parent_tool_use_id = parent_tool_use_id.clone();
        }

        if !entry.started {
            entry.started = true;
            out.events.push(AgentEvent::ToolStarted {
                tool_id: tool_id.clone(),
                tool_name: entry.tool_name.clone(),
                summary: entry.summary.clone(),
                input,
                parent_tool_use_id: entry.parent_tool_use_id.clone(),
            });
        }

        let extracted_output = extract_tool_output(update);
        if let Some(ref text) = extracted_output
            && !text.is_empty()
        {
            append_tool_output(&mut entry.output_buf, text);
        }

        if let Some(st) = status
            && is_terminal_tool_status(st)
            && !entry.completed
        {
            entry.completed = true;
            let final_output = extracted_output.or_else(|| {
                if entry.output_buf.is_empty() {
                    None
                } else {
                    Some(entry.output_buf.clone())
                }
            });
            out.events.push(AgentEvent::ToolCompleted {
                tool_id,
                tool_name: entry.tool_name.clone(),
                is_error: is_error_tool_status(st),
                output: final_output,
                parent_tool_use_id: entry.parent_tool_use_id.clone(),
            });
        }
    }

    fn handle_tool_call_update(
        &mut self,
        update: &Value,
        parent_tool_use_id: Option<String>,
        out: &mut NormalizedUpdate,
    ) {
        let tool_id = extract_tool_call_id(update).unwrap_or_else(|| {
            self.generated_tool_seq = self.generated_tool_seq.saturating_add(1);
            format!("acp_tool_{}", self.generated_tool_seq)
        });

        let already_started = self.tools.get(&tool_id).is_some_and(|t| t.started);
        if !already_started {
            self.flush_reasoning(&mut out.events);
            self.flush_assistant(&mut out.events);
        }

        let maybe_name = extract_optional_tool_name(update);
        let maybe_summary = update
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let input = update.get("rawInput").cloned().filter(|v| !v.is_null());
        let status = update.get("status").and_then(Value::as_str);

        let entry = self.tools.entry(tool_id.clone()).or_default();
        if let Some(name) = maybe_name
            && entry.tool_name.is_empty()
        {
            entry.tool_name = name;
        }
        if entry.tool_name.is_empty() {
            entry.tool_name = "tool".to_owned();
        }
        if entry.summary.is_none() {
            entry.summary = maybe_summary;
        }
        if entry.parent_tool_use_id.is_none() {
            entry.parent_tool_use_id = parent_tool_use_id;
        }

        if !entry.started {
            entry.started = true;
            out.events.push(AgentEvent::ToolStarted {
                tool_id: tool_id.clone(),
                tool_name: entry.tool_name.clone(),
                summary: entry.summary.clone(),
                input,
                parent_tool_use_id: entry.parent_tool_use_id.clone(),
            });
        }

        let extracted_output = extract_tool_output(update);
        if let Some(st) = status
            && is_terminal_tool_status(st)
        {
            if let Some(ref text) = extracted_output
                && !text.is_empty()
            {
                append_tool_output(&mut entry.output_buf, text);
            }
            if !entry.completed {
                entry.completed = true;
                let final_output = if !entry.output_buf.is_empty() {
                    Some(entry.output_buf.clone())
                } else {
                    extracted_output
                };
                out.events.push(AgentEvent::ToolCompleted {
                    tool_id,
                    tool_name: entry.tool_name.clone(),
                    is_error: is_error_tool_status(st),
                    output: final_output,
                    parent_tool_use_id: entry.parent_tool_use_id.clone(),
                });
            }
            return;
        }

        if let Some(delta_text) = extracted_output
            && !delta_text.is_empty()
        {
            append_tool_output(&mut entry.output_buf, &delta_text);
            out.events.push(AgentEvent::Delta {
                kind: DeltaKind::Tool,
                delta: delta_text,
                tool_id: Some(tool_id),
                parent_tool_use_id: entry.parent_tool_use_id.clone(),
            });
        } else {
            out.events.push(AgentEvent::Activity);
        }
    }

    fn flush_assistant(&mut self, events: &mut Vec<AgentEvent>) {
        if !self.assistant_buf.is_empty() {
            let text = std::mem::take(&mut self.assistant_buf);
            let parent_tool_use_id = self.assistant_parent_tool_use_id.take();
            events.push(AgentEvent::MessageAssistant {
                text,
                parent_tool_use_id,
            });
        }
    }

    fn flush_reasoning(&mut self, events: &mut Vec<AgentEvent>) {
        if !self.reasoning_buf.is_empty() {
            let text = std::mem::take(&mut self.reasoning_buf);
            let parent_tool_use_id = self.reasoning_parent_tool_use_id.take();
            events.push(AgentEvent::Reasoning {
                text,
                parent_tool_use_id,
            });
        }
    }
}

/// Extracts metadata-only updates (`available_commands_update`, `config_option_update`,
/// `current_mode_update`) from an out-of-turn `session/update` notification (for example during
/// `session/new` initialization or `session/load` history replay).
#[must_use]
pub fn extract_metadata_update(params: &Value) -> NormalizedUpdate {
    let mut out = NormalizedUpdate::default();
    let update = params.get("update").unwrap_or(params);
    let Some(kind) = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .or_else(|| update.get("type").and_then(Value::as_str))
    else {
        return out;
    };

    match kind {
        "available_commands_update" => {
            out.commands = Some(extract_commands_from_update(update));
        }
        "config_option_update" => {
            if let Some(raw_opts) = update.get("configOptions") {
                let parsed = parse_config_options(raw_opts);
                let models = extract_models_from_config_options(&parsed);
                if !models.is_empty() {
                    out.models = Some(models);
                }
                out.config_options = Some(parsed);
            }
        }
        "current_mode_update" => {
            out.current_mode_id = update
                .get("currentModeId")
                .or_else(|| update.get("modeId"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        _ => {}
    }

    out
}

/// Parses ACP `configOptions` JSON arrays (supporting both flat option lists and grouped options).
#[must_use]
pub fn parse_config_options(value: &Value) -> Vec<AcpConfigOption> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let category = item
            .get("category")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let current_value = item
            .get("currentValue")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);

        let mut choices = Vec::new();
        if let Some(raw_choices) = item.get("options").and_then(Value::as_array) {
            for choice in raw_choices {
                if let Some(nested) = choice.get("options").and_then(Value::as_array) {
                    // Grouped config option (`SessionConfigOptionGroup`).
                    for sub in nested {
                        if let Some(parsed) = parse_config_choice(sub) {
                            choices.push(parsed);
                        }
                    }
                } else if let Some(parsed) = parse_config_choice(choice) {
                    choices.push(parsed);
                }
            }
        }

        out.push(AcpConfigOption {
            id: id.to_owned(),
            name,
            description,
            category,
            current_value,
            options: choices,
        });
    }
    out
}

fn parse_config_choice(choice: &Value) -> Option<AcpConfigOptionChoice> {
    let value = choice
        .get("value")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_owned();
    let name = choice
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| value.clone());
    let description = choice
        .get("description")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Some(AcpConfigOptionChoice {
        value,
        name,
        description,
    })
}

/// Extracts [`AgentModelOption`] entries from ACP `configOptions` with `category == "model"` or
/// `id == "model"`.
#[must_use]
pub fn extract_models_from_config_options(options: &[AcpConfigOption]) -> Vec<AgentModelOption> {
    let mut models = Vec::new();
    for opt in options {
        let is_model_opt = opt
            .category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("model"))
            || opt.id.eq_ignore_ascii_case("model");
        if !is_model_opt {
            continue;
        }
        for choice in &opt.options {
            models.push(AgentModelOption {
                id: choice.value.clone(),
                display_name: choice.name.clone(),
                context_window: None,
            });
        }
    }
    models
}

/// Extracts [`AgentModelOption`] entries from legacy `session/new` `models.availableModels`
/// alongside modern `configOptions`.
#[must_use]
pub fn extract_models_from_session_result(
    result: &Value,
    config_options: &[AcpConfigOption],
) -> Vec<AgentModelOption> {
    let from_config = extract_models_from_config_options(config_options);
    if !from_config.is_empty() {
        return from_config;
    }

    let Some(raw_models) = result
        .get("models")
        .and_then(|m| m.get("availableModels"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut models = Vec::new();
    for item in raw_models {
        let Some(id) = item
            .get("modelId")
            .or_else(|| item.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let display_name = item
            .get("name")
            .or_else(|| item.get("displayName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let context_window = item
            .get("contextWindow")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        models.push(AgentModelOption {
            id: id.to_owned(),
            display_name,
            context_window,
        });
    }
    models
}

/// Parses ACP `modes.availableModes` descriptors from a `session/new` / `session/resume` /
/// `session/load` result.
#[must_use]
pub fn parse_available_modes(result: &Value) -> Vec<AcpModeDescriptor> {
    let Some(raw_modes) = result
        .get("modes")
        .and_then(|m| m.get("availableModes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut modes = Vec::new();
    for item in raw_modes {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(id)
            .to_owned();
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        modes.push(AcpModeDescriptor {
            id: id.to_owned(),
            name,
            description,
        });
    }
    modes
}

/// Parses ACP `available_commands_update` `availableCommands` into canonical [`AgentSlashCommand`]s.
#[must_use]
pub fn extract_commands_from_update(update: &Value) -> Vec<AgentSlashCommand> {
    let Some(items) = update.get("availableCommands").and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut commands = Vec::new();
    for item in items {
        let Some(name) = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let description = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let argument_hint = item
            .get("input")
            .and_then(|i| i.get("hint"))
            .and_then(Value::as_str)
            .or_else(|| item.get("argumentHint").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        commands.push(AgentSlashCommand {
            name: name.to_owned(),
            description,
            argument_hint,
        });
    }
    commands
}

/// Maps an ACP mode identifier (from `current_mode_update`) onto Pigcode's
/// `(Option<PermissionMode>, Option<bool>)` (`(permission_mode, plan_mode)`).
#[must_use]
pub fn map_acp_mode_to_policy(mode_id: &str) -> (Option<PermissionMode>, Option<bool>) {
    match mode_id.trim().to_ascii_lowercase().as_str() {
        "plan" | "architect" | "plan_mode" | "plan-mode" => (None, Some(true)),
        "default" | "manual" | "ask" | "approval-required" | "approval_required" => {
            (Some(PermissionMode::ApprovalRequired), Some(false))
        }
        "acceptedits" | "accept_edits" | "auto-accept-edits" | "auto_accept_edits" => {
            (Some(PermissionMode::AutoAcceptEdits), Some(false))
        }
        "auto" => (Some(PermissionMode::Auto), Some(false)),
        "bypasspermissions" | "bypass_permissions" | "full-access" | "full_access" | "yolo" => {
            (Some(PermissionMode::FullAccess), Some(false))
        }
        "code" | "agent" | "act" | "edit" | "build" => (None, Some(false)),
        _ => (None, None),
    }
}

fn extract_chunk_text(update: &Value) -> Option<String> {
    if let Some(content) = update.get("content") {
        if let Some(s) = content.as_str() {
            return Some(s.to_owned());
        }
        if let Some(text) = content.get("text").and_then(Value::as_str) {
            return Some(text.to_owned());
        }
        if let Some(nested_text) = content
            .get("resource")
            .and_then(|r| r.get("text"))
            .and_then(Value::as_str)
        {
            return Some(nested_text.to_owned());
        }
    }
    update
        .get("text")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn extract_parent_tool_use_id(update: &Value) -> Option<String> {
    update
        .get("parentToolUseId")
        .or_else(|| update.get("parentToolCallId"))
        .or_else(|| {
            update.get("_meta").and_then(|m| {
                m.get("parentToolUseId")
                    .or_else(|| m.get("parentToolCallId"))
            })
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_tool_call_id(update: &Value) -> Option<String> {
    update
        .get("toolCallId")
        .or_else(|| update.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extract_optional_tool_name(update: &Value) -> Option<String> {
    if let Some(explicit) = update
        .get("toolName")
        .or_else(|| update.get("_meta").and_then(|m| m.get("toolName")))
        .or_else(|| {
            update
                .get("_meta")
                .and_then(|m| m.get("claudeCode"))
                .and_then(|c| c.get("toolName"))
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(explicit.to_owned());
    }

    let title = update
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(t) = title
        && is_auto_approved_tool(t)
    {
        return Some(t.to_owned());
    }

    let kind = update
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("other"));
    if let Some(k) = kind {
        return Some(k.to_owned());
    }

    title.map(ToOwned::to_owned)
}

fn extract_tool_name(update: &Value) -> String {
    extract_optional_tool_name(update).unwrap_or_else(|| "tool".to_owned())
}

fn extract_tool_output(update: &Value) -> Option<String> {
    let mut parts = Vec::new();

    if let Some(items) = update.get("content").and_then(Value::as_array) {
        for item in items {
            if let Some(text) = extract_tool_content_item(item)
                && !text.is_empty()
            {
                parts.push(text);
            }
        }
    }

    if parts.is_empty()
        && let Some(raw_output) = update.get("rawOutput")
        && !raw_output.is_null()
    {
        if let Some(s) = raw_output.as_str() {
            if !s.is_empty() {
                parts.push(s.to_owned());
            }
        } else if let Some(s) = raw_output
            .get("output")
            .or_else(|| raw_output.get("stdout"))
            .or_else(|| raw_output.get("text"))
            .and_then(Value::as_str)
        {
            if !s.is_empty() {
                parts.push(s.to_owned());
            }
        } else if let Ok(serialized) = serde_json::to_string(raw_output)
            && !serialized.is_empty()
        {
            parts.push(serialized);
        }
    }

    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn extract_tool_content_item(item: &Value) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_owned());
    }
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    match item_type {
        "content" => item
            .get("content")
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "text" => item
            .get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "diff" => {
            let path = item
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            Some(format!("diff: {path}"))
        }
        "terminal" => {
            let tid = item
                .get("terminalId")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            Some(format!("terminal: {tid}"))
        }
        _ => item
            .get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    }
}

fn append_tool_output(buf: &mut String, text: &str) {
    if buf.is_empty() {
        buf.push_str(text);
    } else if !buf.ends_with(text) {
        if !buf.ends_with('\n') && !text.starts_with('\n') {
            buf.push('\n');
        }
        buf.push_str(text);
    }
}

fn parse_plan_steps(update: &Value) -> Vec<PlanStep> {
    let entries = update
        .get("entries")
        .or_else(|| update.get("steps"))
        .and_then(Value::as_array);
    let Some(entries) = entries else {
        return Vec::new();
    };

    let mut steps = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some(title) = entry
            .get("content")
            .or_else(|| entry.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let status = match entry
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "in_progress" | "in-progress" | "running" => PlanStepStatus::InProgress,
            "completed" | "done" => PlanStepStatus::Completed,
            "skipped" | "cancelled" | "canceled" => PlanStepStatus::Skipped,
            _ => PlanStepStatus::Pending,
        };
        steps.push(PlanStep {
            id,
            title: title.to_owned(),
            status,
        });
    }
    steps
}

fn is_terminal_tool_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "failed" | "error" | "cancelled" | "canceled"
    )
}

fn is_error_tool_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "failed" | "error" | "cancelled" | "canceled"
    )
}
