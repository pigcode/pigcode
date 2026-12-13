//! ACP `session/update` event normalization, streaming delta accumulation, and session metadata
//! extraction (RFC 02 §5.3).
//!
//! Normalizes streaming text (`agent_message_chunk`), reasoning (`agent_thought_chunk`), tool call
//! lifecycles (`tool_call` / `tool_call_update`), structured plans (`plan`), slash commands
//! (`available_commands_update`), mode transitions (`current_mode_update`), and config options
//! (`config_option_update`), while gracefully ignoring any unknown update variants.

use std::collections::{BTreeSet, HashMap, HashSet};

use pigcode_protocol::{
    AgentModelOption, DeltaKind, ModelEffortOption, PermissionMode, PlanStep, PlanStepStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::debug;

use crate::agents::adapter::{AgentEvent, AgentSlashCommand, TurnUsageStats};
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

/// Raw ACP model descriptor advertised in legacy `session/new` `models.availableModels`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAvailableModel {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
}

/// Ordered canonical reasoning effort levels shared across Antigravity, OpenCode, Claude, and ACP.
pub const CANONICAL_EFFORT_LEVELS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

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

/// Final classification of an ACP `/compact` command turn (aligned with Orca `acpCompactionEnd`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpCompactionOutcome {
    Compacted {
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        usage_fresh: bool,
    },
    Skipped(String),
    Cancelled,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AcpCompactionStatus {
    InProgress,
    Completed,
    Cancelled,
    Failed(Option<String>),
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
    latest_usage: Option<TurnUsageStats>,
    /// True during an explicit `/compact` command turn (absorbs internal text/thought output).
    compact_mode: bool,
    /// True for agents like Antigravity (`agy`) whose `usage_update` during compaction reports
    /// the summarization call's pre-compaction total rather than compacted context (Orca parity).
    compaction_usage_is_stale: bool,
    compact_reply: String,
    compact_failed: Option<String>,
    compact_cancelled: bool,
    compact_usage_reported: bool,
    passive_compaction_emitted: bool,
}

impl TurnNormalizer {
    /// Creates a fresh normalizer for one `session/prompt` turn.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a normalizer configured for an explicit `/compact` command turn.
    #[must_use]
    pub fn new_compact(compaction_usage_is_stale: bool) -> Self {
        Self {
            compact_mode: true,
            compaction_usage_is_stale,
            ..Self::default()
        }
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
                if self.compact_mode {
                    if let Some(chunk) = extract_chunk_text(update) {
                        self.compact_reply.push_str(&chunk);
                    }
                    out.events.push(AgentEvent::Activity);
                } else {
                    self.handle_agent_message_chunk(update, parent_tool_use_id, &mut out);
                }
            }
            "agent_thought_chunk" => {
                if self.compact_mode {
                    out.events.push(AgentEvent::Activity);
                } else {
                    self.handle_agent_thought_chunk(update, parent_tool_use_id, &mut out);
                }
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
            "usage_update" => {
                if self.compact_mode && self.compaction_usage_is_stale {
                    // Antigravity (`agy`) emits the summarization call's pre-compaction total here;
                    // drop it to match Orca `ANTIGRAVITY_ACP_DIALECT.compactionUsageIsStale`.
                    out.events.push(AgentEvent::Activity);
                } else {
                    if let Some(stats) = extract_usage_from_acp_value(update) {
                        let merged = merge_acp_usage(Some(stats), self.latest_usage.clone())
                            .expect("non-empty usage");
                        self.latest_usage = Some(merged.clone());
                        if self.compact_mode {
                            self.compact_usage_reported = true;
                        }
                        out.events.push(AgentEvent::ContextUsageUpdated(merged));
                    }
                    out.events.push(AgentEvent::Activity);
                }
            }
            "compaction_update" | "session_info_update" => {
                if let Some(status) = parse_acp_compaction_status(kind, update) {
                    self.handle_compaction_status(status, &mut out);
                } else {
                    out.events.push(AgentEvent::Activity);
                }
            }
            "user_message_chunk" => {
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

    /// Consumes the latest turn usage telemetry observed from ACP `usage_update` notifications.
    pub fn take_usage(&mut self) -> Option<TurnUsageStats> {
        self.latest_usage.take()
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

    fn handle_compaction_status(
        &mut self,
        status: AcpCompactionStatus,
        out: &mut NormalizedUpdate,
    ) {
        if self.compact_mode {
            match status {
                AcpCompactionStatus::InProgress | AcpCompactionStatus::Completed => {
                    out.events.push(AgentEvent::Activity);
                }
                AcpCompactionStatus::Cancelled => {
                    self.compact_cancelled = true;
                    out.events.push(AgentEvent::Activity);
                }
                AcpCompactionStatus::Failed(err) => {
                    self.compact_failed =
                        Some(err.unwrap_or_else(|| "Agent 原生上下文压缩失败".to_owned()));
                    out.events.push(AgentEvent::Activity);
                }
            }
            return;
        }

        // Passive auto-compaction during a normal turn.
        if matches!(status, AcpCompactionStatus::Completed) && !self.passive_compaction_emitted {
            self.passive_compaction_emitted = true;
            out.events.push(AgentEvent::ContextCompacted {
                pre_tokens: None,
                post_tokens: None,
                summary: None,
                usage_fresh: false,
            });
        } else {
            out.events.push(AgentEvent::Activity);
        }
    }

    /// Evaluates the final outcome of an explicit `/compact` ACP command turn (exact parity with
    /// Orca `acpCompactionEnd`).
    pub fn finish_compaction(&mut self, stop_reason: Option<&str>) -> AcpCompactionOutcome {
        if stop_reason == Some("cancelled") || self.compact_cancelled {
            return AcpCompactionOutcome::Cancelled;
        }
        if let Some(err) = self.compact_failed.take() {
            return AcpCompactionOutcome::Failed(err);
        }
        let reply_trimmed = self.compact_reply.trim();
        if is_acp_compaction_skipped_reply(reply_trimmed) {
            return AcpCompactionOutcome::Skipped(reply_trimmed.to_owned());
        }
        let (pre_tokens, post_tokens) = parse_compaction_reply_tokens(reply_trimmed);
        AcpCompactionOutcome::Compacted {
            pre_tokens,
            post_tokens,
            usage_fresh: self.compact_usage_reported,
        }
    }
}

/// Parses standard ACP `compaction_update` and OpenCode's `session_info_update._meta["opencode/compaction"]`
/// marker (exact parity with Orca `opencode-dialect.ts`).
fn parse_acp_compaction_status(kind: &str, update: &Value) -> Option<AcpCompactionStatus> {
    if kind == "compaction_update" {
        let status = update.get("status").and_then(Value::as_str)?;
        return match status {
            "in_progress" | "started" => Some(AcpCompactionStatus::InProgress),
            "completed" => Some(AcpCompactionStatus::Completed),
            "cancelled" => Some(AcpCompactionStatus::Cancelled),
            "failed" => {
                let err = update
                    .get("error")
                    .and_then(|e| {
                        e.as_str()
                            .or_else(|| e.get("message").and_then(Value::as_str))
                    })
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned);
                Some(AcpCompactionStatus::Failed(err))
            }
            _ => None,
        };
    }

    if kind == "session_info_update" {
        let marker = update
            .get("_meta")
            .and_then(|m| m.get("opencode/compaction"))
            .and_then(Value::as_object)?;
        let status = marker.get("status").and_then(Value::as_str)?;
        return match status {
            "started" | "in_progress" => Some(AcpCompactionStatus::InProgress),
            "completed" => Some(AcpCompactionStatus::Completed),
            "failed" => {
                let err_obj = marker.get("error").and_then(Value::as_object);
                let err_type = err_obj
                    .and_then(|e| e.get("type"))
                    .and_then(Value::as_str)
                    .or_else(|| marker.get("reason").and_then(Value::as_str))
                    .unwrap_or("");
                if matches!(err_type, "aborted" | "compaction.interrupted") {
                    return Some(AcpCompactionStatus::Cancelled);
                }
                let err_msg = err_obj
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty() && !(err_type == "compaction.failed" && s.contains('\n'))
                    })
                    .map(ToOwned::to_owned);
                Some(AcpCompactionStatus::Failed(err_msg))
            }
            _ => None,
        };
    }
    None
}

fn is_acp_compaction_skipped_reply(reply: &str) -> bool {
    if reply.is_empty() {
        return false;
    }
    let lower = reply.to_ascii_lowercase();
    lower.contains("nothing to compact")
        || lower.contains("session too small")
        || lower.contains("too few messages")
        || lower.contains("already compact")
        || reply.contains("无需压缩")
}

/// Parses optional `Tokens: 32639 -> 17109` or `64,000 -> 11,000` metrics reported in ACP replies.
fn parse_compaction_reply_tokens(reply: &str) -> (Option<u64>, Option<u64>) {
    let Some(arrow_pos) = reply.find("->").or_else(|| reply.find('→')) else {
        return (None, None);
    };
    let arrow_len = if reply[arrow_pos..].starts_with("->") {
        2
    } else {
        '→'.len_utf8()
    };
    let parse_num = |raw: &str| -> Option<u64> {
        let cleaned: String = raw.chars().filter(char::is_ascii_digit).collect();
        cleaned.parse::<u64>().ok().filter(|&v| v > 0)
    };
    let before = reply[..arrow_pos]
        .split(|c: char| !c.is_ascii_digit() && c != ',')
        .rfind(|s| s.chars().any(|c| c.is_ascii_digit()))
        .and_then(parse_num);
    let after = reply[arrow_pos + arrow_len..]
        .split(|c: char| !c.is_ascii_digit() && c != ',')
        .find(|s| s.chars().any(|c| c.is_ascii_digit()))
        .and_then(parse_num);
    (before, after)
}

/// Extracts token/cost telemetry from an ACP `session/prompt` result or `usage_update` payload.
#[must_use]
pub fn extract_usage_from_acp_value(val: &Value) -> Option<TurnUsageStats> {
    let usage_obj = val
        .get("usage")
        .and_then(Value::as_object)
        .or_else(|| val.as_object())?;

    let read_u64 = |keys: &[&str]| -> u64 {
        keys.iter()
            .find_map(|k| usage_obj.get(*k).and_then(Value::as_u64))
            .unwrap_or(0)
    };

    let read_opt_u64 = |keys: &[&str]| -> Option<u64> {
        keys.iter().find_map(|k| {
            usage_obj
                .get(*k)
                .or_else(|| val.get(*k))
                .and_then(Value::as_u64)
        })
    };

    let mut input_tokens = read_u64(&[
        "inputTokens",
        "input_tokens",
        "promptTokens",
        "prompt_tokens",
    ]);
    let output_tokens = read_u64(&[
        "outputTokens",
        "output_tokens",
        "completionTokens",
        "completion_tokens",
    ]);
    let cached_read = read_u64(&[
        "cachedReadTokens",
        "cached_read_tokens",
        "cachedInputTokens",
        "cached_input_tokens",
        "cacheReadInputTokens",
        "cache_read_input_tokens",
    ]);
    let cached_write = read_u64(&[
        "cachedWriteTokens",
        "cached_write_tokens",
        "cacheCreationInputTokens",
        "cache_creation_input_tokens",
    ]);
    let reasoning_tokens = read_u64(&[
        "reasoningTokens",
        "reasoning_tokens",
        "thoughtTokens",
        "thought_tokens",
    ]);
    let cached_input_tokens = cached_read.saturating_add(cached_write);

    let explicit_used = read_opt_u64(&[
        "used",
        "contextUsed",
        "context_used",
        "contextUsedTokens",
        "context_used_tokens",
    ])
    .filter(|&v| v > 0);
    let context_window = read_opt_u64(&[
        "size",
        "contextWindow",
        "context_window",
        "maxTokens",
        "max_tokens",
    ])
    .filter(|&v| v > 0);

    let has_breakdown = input_tokens > 0 || output_tokens > 0 || cached_input_tokens > 0;
    // Some ACP agents report only `totalTokens` / `used` without input/output breakdown.
    if !has_breakdown {
        input_tokens = explicit_used
            .or_else(|| read_opt_u64(&["totalTokens", "total_tokens"]))
            .unwrap_or(0);
    }

    let context_used_tokens = explicit_used.or_else(|| {
        let sum = input_tokens.saturating_add(cached_input_tokens);
        (sum > 0).then_some(sum)
    });

    let cost_usd = usage_obj
        .get("cost")
        .or_else(|| val.get("cost"))
        .and_then(|c| {
            c.as_f64().or_else(|| {
                c.as_object().and_then(|o| {
                    o.get("amount")
                        .or_else(|| o.get("usd"))
                        .and_then(Value::as_f64)
                })
            })
        })
        .or_else(|| {
            usage_obj
                .get("costUsd")
                .or_else(|| usage_obj.get("cost_usd"))
                .or_else(|| usage_obj.get("totalCostUsd"))
                .or_else(|| usage_obj.get("total_cost_usd"))
                .and_then(Value::as_f64)
        })
        .filter(|c| c.is_finite() && *c >= 0.0);

    let model_id = usage_obj
        .get("modelId")
        .or_else(|| usage_obj.get("model_id"))
        .or_else(|| usage_obj.get("model"))
        .or_else(|| val.get("modelId"))
        .or_else(|| val.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let stats = TurnUsageStats {
        prompt_cache_expires_at_ms: None,
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_tokens: cached_write,
        reasoning_tokens,
        context_used_tokens,
        context_window,
        last_input_tokens: has_breakdown.then_some(input_tokens),
        last_cache_read_tokens: has_breakdown.then_some(cached_read),
        last_cache_creation_tokens: (has_breakdown && cached_write > 0).then_some(cached_write),
        last_output_tokens: (output_tokens > 0).then_some(output_tokens),
        last_reasoning_tokens: (reasoning_tokens > 0).then_some(reasoning_tokens),
        cost_usd,
        model_id,
    };
    stats.has_data().then_some(stats)
}

/// Merges two ACP [`TurnUsageStats`] readings (e.g. final `session/prompt` result + mid-turn
/// `usage_update` window counters), preferring non-zero / present fields from `primary` while
/// retaining `context_used_tokens`, `context_window`, or token breakdowns from `fallback`.
#[must_use]
pub fn merge_acp_usage(
    primary: Option<TurnUsageStats>,
    fallback: Option<TurnUsageStats>,
) -> Option<TurnUsageStats> {
    match (primary, fallback) {
        (Some(p), Some(f)) => {
            let merged = TurnUsageStats {
                prompt_cache_expires_at_ms: None,
                input_tokens: if p.input_tokens > 0 {
                    p.input_tokens
                } else {
                    f.input_tokens
                },
                output_tokens: if p.output_tokens > 0 {
                    p.output_tokens
                } else {
                    f.output_tokens
                },
                cached_input_tokens: if p.cached_input_tokens > 0 {
                    p.cached_input_tokens
                } else {
                    f.cached_input_tokens
                },
                cache_creation_tokens: if p.cache_creation_tokens > 0 {
                    p.cache_creation_tokens
                } else {
                    f.cache_creation_tokens
                },
                reasoning_tokens: if p.reasoning_tokens > 0 {
                    p.reasoning_tokens
                } else {
                    f.reasoning_tokens
                },
                context_used_tokens: p.context_used_tokens.or(f.context_used_tokens),
                context_window: p.context_window.or(f.context_window),
                last_input_tokens: p.last_input_tokens.or(f.last_input_tokens),
                last_cache_read_tokens: p.last_cache_read_tokens.or(f.last_cache_read_tokens),
                last_cache_creation_tokens: p
                    .last_cache_creation_tokens
                    .or(f.last_cache_creation_tokens),
                last_output_tokens: p.last_output_tokens.or(f.last_output_tokens),
                last_reasoning_tokens: p.last_reasoning_tokens.or(f.last_reasoning_tokens),
                cost_usd: p.cost_usd.or(f.cost_usd),
                model_id: p.model_id.or(f.model_id),
            };
            merged.has_data().then_some(merged)
        }
        (Some(p), None) => Some(p),
        (None, Some(f)) => Some(f),
        (None, None) => None,
    }
}

impl TurnNormalizer {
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
                input: input.as_ref().map(strip_large_base64_fields),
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
                input: input.as_ref().map(strip_large_base64_fields),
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

/// Returns a clean human-readable display label for a reasoning effort level value.
#[must_use]
pub fn effort_display_label(value: &str) -> String {
    let trimmed = value.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "none" => "None".to_owned(),
        "minimal" => "Minimal".to_owned(),
        "low" => "Low".to_owned(),
        "medium" => "Medium".to_owned(),
        "high" => "High".to_owned(),
        "xhigh" | "x-high" | "extra_high" | "extra-high" => "Extra High".to_owned(),
        "max" => "Max".to_owned(),
        _ => trimmed
            .split(['_', '-', ' '])
            .filter(|part| !part.is_empty())
            .map(|part| {
                let mut chars = part.chars();
                match chars.next() {
                    Some(first) => {
                        let mut word = first.to_uppercase().collect::<String>();
                        word.push_str(&chars.as_str().to_ascii_lowercase());
                        word
                    }
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Returns the canonical ordering rank of an effort level (`0..7` for canonical levels,
/// `CANONICAL_EFFORT_LEVELS.len()` for custom levels).
#[must_use]
pub fn canonical_effort_rank(value: &str) -> usize {
    let lower = value.trim().to_ascii_lowercase();
    CANONICAL_EFFORT_LEVELS
        .iter()
        .position(|&lvl| lvl == lower)
        .unwrap_or(CANONICAL_EFFORT_LEVELS.len())
}

/// Deduplicates (case-insensitively) and orders `efforts` according to [`CANONICAL_EFFORT_LEVELS`],
/// preserving relative order for non-canonical levels.
pub fn sort_model_efforts(efforts: &mut Vec<ModelEffortOption>) {
    let mut seen = HashSet::new();
    efforts.retain(|opt| seen.insert(opt.value.to_ascii_lowercase()));
    efforts.sort_by_key(|opt| canonical_effort_rank(&opt.value));
}

/// Parses a level-suffixed model ID (`<family>-<level>` or `<family>:<level>`) where `<level>`
/// is one of [`CANONICAL_EFFORT_LEVELS`], returning `(family_id, separator, canonical_level)`.
#[must_use]
pub fn parse_antigravity_level_model_id(id: &str) -> Option<(String, char, String)> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return None;
    }
    for sep in [':', '-'] {
        if let Some((family, raw_level)) = trimmed.rsplit_once(sep) {
            let family = family.trim();
            let level = raw_level.trim().to_ascii_lowercase();
            if !family.is_empty() && CANONICAL_EFFORT_LEVELS.contains(&level.as_str()) {
                return Some((family.to_owned(), sep, level));
            }
        }
    }
    None
}

fn level_display_aliases(level: &str) -> &'static [&'static str] {
    match level {
        "none" => &["none"],
        "minimal" => &["minimal", "min"],
        "low" => &["low"],
        "medium" => &["medium", "med"],
        "high" => &["high"],
        "xhigh" => &["xhigh", "x-high", "extra high", "extra-high", "extra_high"],
        "max" => &["max", "maximum"],
        _ => &[],
    }
}

fn strip_effort_suffix_from_display_name(display_name: &str, level: &str) -> String {
    let trimmed = display_name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let aliases = level_display_aliases(level);

    if let Some((head, tail)) = trimmed.rsplit_once(':') {
        let tail_lower = tail.trim().to_ascii_lowercase();
        if tail_lower == level || aliases.contains(&tail_lower.as_str()) {
            let head_trimmed = head.trim();
            if !head_trimmed.is_empty() {
                return head_trimmed.to_owned();
            }
        }
    }

    if let Some(without_close) = trimmed.strip_suffix(')')
        && let Some((head, inside)) = without_close.rsplit_once('(')
    {
        let inside_lower = inside.trim().to_ascii_lowercase();
        if inside_lower == level || aliases.contains(&inside_lower.as_str()) {
            let head_trimmed = head.trim();
            if !head_trimmed.is_empty() {
                return head_trimmed.to_owned();
            }
        }
    }

    trimmed.to_owned()
}

/// Collapses flat level-suffixed model catalogs (Antigravity `<family>-<level>` and gateway
/// `<family>:<level>`) into clean model family entries with ordered per-model [`ModelEffortOption`]
/// lists:
/// - `<family>-<level>` collapses when `>= 2` distinct canonical levels exist AND `<family>` is
///   NOT itself present as a standalone model.
/// - `<family>:<level>` collapses when `>= 2` distinct canonical levels exist even if a bare
///   `<family>` entry is also present.
#[must_use]
pub fn collapse_antigravity_models(raw_models: Vec<AgentModelOption>) -> Vec<AgentModelOption> {
    if raw_models.is_empty() {
        return raw_models;
    }

    let exact_ids: HashSet<String> = raw_models
        .iter()
        .map(|m| m.id.trim().to_ascii_lowercase())
        .collect();

    // Group distinct levels by `(family_lower, sep)`.
    let mut colon_levels: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut dash_levels: HashMap<String, BTreeSet<String>> = HashMap::new();
    for m in &raw_models {
        if let Some((family, sep, level)) = parse_antigravity_level_model_id(&m.id) {
            let key = family.to_ascii_lowercase();
            match sep {
                ':' => {
                    colon_levels.entry(key).or_default().insert(level);
                }
                '-' => {
                    dash_levels.entry(key).or_default().insert(level);
                }
                _ => {}
            }
        }
    }

    let collapsible_colon: HashSet<String> = colon_levels
        .into_iter()
        .filter(|(_, levels)| levels.len() >= 2)
        .map(|(k, _)| k)
        .collect();
    let collapsible_dash: HashSet<String> = dash_levels
        .into_iter()
        .filter(|(k, levels)| levels.len() >= 2 && !exact_ids.contains(k))
        .map(|(k, _)| k)
        .collect();

    if collapsible_colon.is_empty() && collapsible_dash.is_empty() {
        return raw_models;
    }

    struct CollapsedFamily {
        id: String,
        display_name: String,
        has_bare_base: bool,
        context_window: Option<u32>,
        levels: Vec<String>,
        first_level: Option<String>,
        bare_default_effort: Option<String>,
    }

    let mut families: HashMap<String, CollapsedFamily> = HashMap::new();
    // Pre-pass: gather complete metadata for every collapsible family.
    for m in &raw_models {
        let lower_id = m.id.trim().to_ascii_lowercase();
        if collapsible_colon.contains(&lower_id) {
            let entry = families
                .entry(lower_id.clone())
                .or_insert_with(|| CollapsedFamily {
                    id: m.id.trim().to_owned(),
                    display_name: m.display_name.trim().to_owned(),
                    has_bare_base: true,
                    context_window: m.context_window,
                    levels: Vec::new(),
                    first_level: None,
                    bare_default_effort: m.default_effort.clone(),
                });
            entry.id = m.id.trim().to_owned();
            entry.display_name = m.display_name.trim().to_owned();
            entry.has_bare_base = true;
            if entry.context_window.is_none() {
                entry.context_window = m.context_window;
            }
            if entry.bare_default_effort.is_none() {
                entry.bare_default_effort = m.default_effort.clone();
            }
            continue;
        }

        if let Some((family, sep, level)) = parse_antigravity_level_model_id(&m.id) {
            let key = family.to_ascii_lowercase();
            let matches = (sep == ':' && collapsible_colon.contains(&key))
                || (sep == '-' && collapsible_dash.contains(&key));
            if matches {
                let stripped = strip_effort_suffix_from_display_name(&m.display_name, &level);
                let display_name = if stripped.is_empty() {
                    family.clone()
                } else {
                    stripped
                };
                let entry = families.entry(key).or_insert_with(|| CollapsedFamily {
                    id: family.clone(),
                    display_name,
                    has_bare_base: false,
                    context_window: m.context_window,
                    levels: Vec::new(),
                    first_level: None,
                    bare_default_effort: None,
                });
                if entry.context_window.is_none() {
                    entry.context_window = m.context_window;
                }
                if entry.first_level.is_none() {
                    entry.first_level = Some(level.clone());
                }
                if !entry.levels.iter().any(|existing| existing == &level) {
                    entry.levels.push(level);
                }
            }
        }
    }

    // Emit models preserving first-occurrence order.
    let mut out = Vec::with_capacity(raw_models.len());
    let mut emitted_families: HashSet<String> = HashSet::new();
    let mut emitted_ids: HashSet<String> = HashSet::new();

    for m in raw_models {
        let lower_id = m.id.trim().to_ascii_lowercase();
        let collapsed_key = if collapsible_colon.contains(&lower_id) {
            Some(lower_id.clone())
        } else if let Some((family, sep, _)) = parse_antigravity_level_model_id(&m.id) {
            let key = family.to_ascii_lowercase();
            let matches = (sep == ':' && collapsible_colon.contains(&key))
                || (sep == '-' && collapsible_dash.contains(&key));
            matches.then_some(key)
        } else {
            None
        };

        if let Some(key) = collapsed_key {
            if emitted_families.insert(key.clone())
                && let Some(fam) = families.remove(&key)
            {
                let mut efforts: Vec<ModelEffortOption> = fam
                    .levels
                    .into_iter()
                    .map(|lvl| ModelEffortOption {
                        label: effort_display_label(&lvl),
                        value: lvl,
                    })
                    .collect();
                sort_model_efforts(&mut efforts);
                let default_effort = if fam.has_bare_base {
                    fam.bare_default_effort
                } else {
                    fam.first_level
                };
                if emitted_ids.insert(fam.id.to_ascii_lowercase()) {
                    out.push(AgentModelOption {
                        id: fam.id,
                        display_name: fam.display_name,
                        context_window: fam.context_window,
                        efforts,
                        default_effort,
                    });
                }
            }
        } else if emitted_ids.insert(lower_id) {
            out.push(m);
        }
    }

    out
}

/// Finds the ACP `configOptions` entry representing model selection (`category == "model"`
/// preferred, falling back to `id == "model"`).
#[must_use]
pub fn find_model_config_option(options: &[AcpConfigOption]) -> Option<&AcpConfigOption> {
    options
        .iter()
        .find(|opt| {
            opt.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("model"))
        })
        .or_else(|| {
            options
                .iter()
                .find(|opt| opt.id.eq_ignore_ascii_case("model"))
        })
}

/// Finds the ACP `configOptions` entry representing reasoning effort / thinking depth
/// (`category == "thought_level"` preferred, falling back to `id` in
/// `["thought_level", "effort", "reasoning_effort", "reasoningEffort"]`).
#[must_use]
pub fn find_thought_level_config_option(options: &[AcpConfigOption]) -> Option<&AcpConfigOption> {
    options
        .iter()
        .find(|opt| {
            opt.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("thought_level"))
        })
        .or_else(|| {
            options.iter().find(|opt| {
                opt.id.eq_ignore_ascii_case("thought_level")
                    || opt.id.eq_ignore_ascii_case("effort")
                    || opt.id.eq_ignore_ascii_case("reasoning_effort")
                    || opt.id.eq_ignore_ascii_case("reasoningEffort")
            })
        })
}

/// Extracts selectable effort choices and active default effort from an ACP `thought_level`
/// [`AcpConfigOption`], filtering out any `"default"` sentinel choice while preserving order.
#[must_use]
pub fn extract_efforts_from_thought_level_option(
    opt: &AcpConfigOption,
) -> (Vec<ModelEffortOption>, Option<String>) {
    let mut efforts = Vec::new();
    let mut seen = HashSet::new();

    for choice in &opt.options {
        let val = choice.value.trim();
        if val.is_empty() || val.eq_ignore_ascii_case("default") {
            continue;
        }
        if !seen.insert(val.to_ascii_lowercase()) {
            continue;
        }
        let raw_name = choice.name.trim();
        let label = if !raw_name.is_empty() && !raw_name.eq_ignore_ascii_case(val) {
            raw_name.to_owned()
        } else {
            effort_display_label(val)
        };
        efforts.push(ModelEffortOption {
            value: val.to_owned(),
            label,
        });
    }

    let default_effort = opt
        .current_value
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
        .map(|v| {
            efforts
                .iter()
                .find(|e| e.value.eq_ignore_ascii_case(v))
                .map(|e| e.value.clone())
                .unwrap_or_else(|| v.to_owned())
        });

    (efforts, default_effort)
}

/// Parses raw ACP `models.availableModels` descriptors from a `session/new` / `session/resume` /
/// `session/load` result.
#[must_use]
pub fn parse_available_models(result: &Value) -> Vec<AcpAvailableModel> {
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
        let name = item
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
        models.push(AcpAvailableModel {
            id: id.to_owned(),
            name,
            context_window,
        });
    }
    models
}

/// Returns `true` when `result["models"]["availableModels"]` already encodes multi-level model
/// families (such as Antigravity `<family>-<level>` or `<family>:<level>`) whose per-model
/// `efforts` can be derived statically without per-model `session/set_config_option` probing.
#[must_use]
pub fn available_models_supply_family_efforts(result: &Value) -> bool {
    let raw: Vec<AgentModelOption> = parse_available_models(result)
        .into_iter()
        .map(|m| AgentModelOption {
            id: m.id,
            display_name: m.name,
            context_window: m.context_window,
            efforts: Vec::new(),
            default_effort: None,
        })
        .collect();
    collapse_antigravity_models(raw)
        .into_iter()
        .any(|m| !m.efforts.is_empty())
}

fn apply_live_thought_level_to_active_model(
    models: &mut [AgentModelOption],
    active_model_id: Option<&str>,
    thought_opt: Option<&AcpConfigOption>,
) {
    let Some(opt) = thought_opt else {
        return;
    };
    let (live_efforts, live_default) = extract_efforts_from_thought_level_option(opt);
    let active_trimmed = active_model_id.map(str::trim).filter(|s| !s.is_empty());

    let target_idx = if let Some(active) = active_trimmed {
        models
            .iter()
            .position(|m| m.id.eq_ignore_ascii_case(active))
            .or_else(|| {
                parse_antigravity_level_model_id(active).and_then(|(family, _, _)| {
                    models
                        .iter()
                        .position(|m| m.id.eq_ignore_ascii_case(&family))
                })
            })
    } else if models.len() == 1 {
        Some(0)
    } else {
        None
    };

    if let Some(idx) = target_idx {
        models[idx].efforts = live_efforts;
        models[idx].default_effort = live_default;
    }
}

/// Extracts [`AgentModelOption`] entries from ACP `configOptions` with `category == "model"` or
/// `id == "model"`, collapsing any gateway `:<level>` choices and attaching live `thought_level`
/// efforts onto the currently active model.
#[must_use]
pub fn extract_models_from_config_options(options: &[AcpConfigOption]) -> Vec<AgentModelOption> {
    let mut raw_models = Vec::new();
    let mut active_model_id: Option<String> = None;

    for opt in options {
        let is_model_opt = opt
            .category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("model"))
            || opt.id.eq_ignore_ascii_case("model");
        if !is_model_opt {
            continue;
        }
        if active_model_id.is_none() {
            active_model_id = opt
                .current_value
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
        }
        for choice in &opt.options {
            raw_models.push(AgentModelOption {
                id: choice.value.clone(),
                display_name: choice.name.clone(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            });
        }
    }

    let mut models = collapse_antigravity_models(raw_models);
    let thought_opt = find_thought_level_config_option(options);
    apply_live_thought_level_to_active_model(&mut models, active_model_id.as_deref(), thought_opt);
    models
}

/// Extracts [`AgentModelOption`] entries from ACP `session/new` `configOptions` (`model` +
/// `thought_level`) merged with `models.availableModels` (deriving family `efforts` from
/// `availableModels`, collapsing gateway `:<level>` choices, and giving live `thought_level`
/// precedence for the currently active model).
#[must_use]
pub fn extract_models_from_session_result(
    result: &Value,
    config_options: &[AcpConfigOption],
) -> Vec<AgentModelOption> {
    let raw_available = parse_available_models(result);
    let exact_ctx_by_id: HashMap<String, u32> = raw_available
        .iter()
        .filter_map(|m| m.context_window.map(|ctx| (m.id.to_ascii_lowercase(), ctx)))
        .collect();
    let available_as_options: Vec<AgentModelOption> = raw_available
        .into_iter()
        .map(|m| AgentModelOption {
            id: m.id,
            display_name: m.name,
            context_window: m.context_window,
            efforts: Vec::new(),
            default_effort: None,
        })
        .collect();
    let collapsed_available = collapse_antigravity_models(available_as_options);

    let thought_opt = find_thought_level_config_option(config_options);
    let model_opt = find_model_config_option(config_options);

    if let Some(m_opt) = model_opt
        && !m_opt.options.is_empty()
    {
        let raw_config_models: Vec<AgentModelOption> = m_opt
            .options
            .iter()
            .map(|choice| AgentModelOption {
                id: choice.value.clone(),
                display_name: choice.name.clone(),
                context_window: exact_ctx_by_id
                    .get(&choice.value.to_ascii_lowercase())
                    .copied(),
                efforts: Vec::new(),
                default_effort: None,
            })
            .collect();
        let mut models = collapse_antigravity_models(raw_config_models);

        // Attach family efforts & context windows derived from `models.availableModels`.
        let family_meta_by_id: HashMap<String, &AgentModelOption> = collapsed_available
            .iter()
            .map(|m| (m.id.to_ascii_lowercase(), m))
            .collect();
        for model in &mut models {
            if let Some(fam) = family_meta_by_id.get(&model.id.to_ascii_lowercase()) {
                if model.efforts.is_empty() && !fam.efforts.is_empty() {
                    model.efforts = fam.efforts.clone();
                }
                if model.default_effort.is_none() && fam.default_effort.is_some() {
                    model.default_effort = fam.default_effort.clone();
                }
                if model.context_window.is_none() && fam.context_window.is_some() {
                    model.context_window = fam.context_window;
                }
            }
        }

        // Live `thought_level` configOption takes precedence for the currently active model.
        let active_model_id = m_opt
            .current_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        apply_live_thought_level_to_active_model(&mut models, active_model_id, thought_opt);
        return models;
    }

    // No `model` configOption: use collapsed `models.availableModels` directly, applying live
    // `thought_level` (if present) onto `models.currentModelId`.
    let mut models = collapsed_available;
    let current_model_id = result
        .get("models")
        .and_then(|m| m.get("currentModelId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    apply_live_thought_level_to_active_model(&mut models, current_model_id, thought_opt);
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
        } else if let Ok(serialized) = serde_json::to_string(&strip_large_base64_fields(raw_output))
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

fn strip_large_base64_fields(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                if let Value::String(s) = v
                    && s.len() > 2048
                    && (k.eq_ignore_ascii_case("data")
                        || k.eq_ignore_ascii_case("blob")
                        || k.eq_ignore_ascii_case("base64")
                        || k.eq_ignore_ascii_case("image_url")
                        || k.eq_ignore_ascii_case("imageUrl")
                        || k.eq_ignore_ascii_case("image_base64")
                        || k.eq_ignore_ascii_case("imageBase64")
                        || k.eq_ignore_ascii_case("data_url")
                        || k.eq_ignore_ascii_case("dataUrl"))
                {
                    let approx_kib = ((s.len() * 3) / 4).div_ceil(1024);
                    out.insert(
                        k.clone(),
                        Value::String(format!("[binary payload omitted, ~{approx_kib} KiB]")),
                    );
                } else {
                    out.insert(k.clone(), strip_large_base64_fields(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(strip_large_base64_fields).collect()),
        other => other.clone(),
    }
}

fn extract_tool_content_item(item: &Value) -> Option<String> {
    if let Some(s) = item.as_str() {
        return Some(s.to_owned());
    }
    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
    match item_type {
        "content" => item.get("content").and_then(|c| {
            if c.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t.eq_ignore_ascii_case("image"))
            {
                Some(format_acp_image_placeholder(c))
            } else {
                c.get("text").and_then(Value::as_str).map(ToOwned::to_owned)
            }
        }),
        "image" => Some(format_acp_image_placeholder(item)),
        "text" => item
            .get("text")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        "diff" => {
            let path = item
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let old_text = item
                .get("oldText")
                .or_else(|| item.get("old_text"))
                .and_then(Value::as_str);
            let new_text = item
                .get("newText")
                .or_else(|| item.get("new_text"))
                .and_then(Value::as_str);
            Some(format_acp_diff_content(path, old_text, new_text))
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

fn format_acp_diff_content(path: &str, old_text: Option<&str>, new_text: Option<&str>) -> String {
    const MAX_DIFF_BYTES: usize = 64 * 1024;
    const MAX_LCS_CELLS: usize = 250_000;

    if old_text.is_none() && new_text.is_none() {
        return format!("diff: {path}");
    }
    let old_lines: Vec<&str> = old_text.unwrap_or("").lines().collect();
    let new_lines: Vec<&str> = new_text.unwrap_or("").lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];
    if old_mid.is_empty() && new_mid.is_empty() {
        return format!("diff: {path}");
    }

    let (old_hdr, new_hdr) = if path.starts_with('/') {
        (path.to_owned(), path.to_owned())
    } else {
        (format!("a/{path}"), format!("b/{path}"))
    };
    let mut out = format!(
        "--- {old_hdr}\n+++ {new_hdr}\n@@ -{},{} +{},{} @@",
        prefix + 1,
        old_mid.len(),
        prefix + 1,
        new_mid.len()
    );

    let mut push_line = |sigil: char, line: &str| -> bool {
        if out.len() + 2 + line.len() > MAX_DIFF_BYTES {
            return false;
        }
        out.push('\n');
        out.push(sigil);
        out.push_str(line);
        true
    };

    let m = old_mid.len();
    let n = new_mid.len();
    if m.saturating_mul(n) <= MAX_LCS_CELLS {
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * cols + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                if !push_line(' ', old_mid[i]) {
                    break;
                }
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                if !push_line('-', old_mid[i]) {
                    break;
                }
                i += 1;
            } else {
                if !push_line('+', new_mid[j]) {
                    break;
                }
                j += 1;
            }
        }
        while i < m {
            if !push_line('-', old_mid[i]) {
                break;
            }
            i += 1;
        }
        while j < n {
            if !push_line('+', new_mid[j]) {
                break;
            }
            j += 1;
        }
    } else {
        for line in old_mid {
            if !push_line('-', line) {
                break;
            }
        }
        for line in new_mid {
            if !push_line('+', line) {
                break;
            }
        }
    }
    out
}

fn format_acp_image_placeholder(item: &Value) -> String {
    let mime = item
        .get("mimeType")
        .or_else(|| item.get("mime_type"))
        .and_then(Value::as_str)
        .unwrap_or("image/png");
    let b64_len = item.get("data").and_then(Value::as_str).map_or(0, str::len);
    let approx_kib = ((b64_len * 3) / 4).div_ceil(1024);
    format!("[image: {mime}, ~{approx_kib} KiB]")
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

#[cfg(test)]
mod context_usage_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn acp_usage_update_emits_live_context_and_merges_with_prompt_result() {
        let mut norm = TurnNormalizer::new();
        let out = norm.handle_session_update(&json!({
            "sessionUpdate": "usage_update",
            "used": 42_500,
            "size": 200_000,
            "cost": { "amount": 0.015, "currency": "USD" }
        }));
        let live = out
            .events
            .iter()
            .find_map(|e| match e {
                AgentEvent::ContextUsageUpdated(u) => Some(u),
                _ => None,
            })
            .expect("usage_update must emit ContextUsageUpdated");
        assert_eq!(live.context_used_tokens, Some(42_500));
        assert_eq!(live.context_window, Some(200_000));
        assert_eq!(live.cost_usd, Some(0.015));

        let prompt_usage = extract_usage_from_acp_value(&json!({
            "usage": {
                "inputTokens": 2_500,
                "cachedReadTokens": 40_000,
                "outputTokens": 600,
                "reasoningTokens": 120
            }
        }));
        let merged = merge_acp_usage(prompt_usage, norm.take_usage()).expect("merged usage");
        assert_eq!(merged.context_used_tokens, Some(42_500));
        assert_eq!(merged.context_window, Some(200_000));
        assert_eq!(merged.last_input_tokens, Some(2_500));
        assert_eq!(merged.last_cache_read_tokens, Some(40_000));
        assert_eq!(merged.last_output_tokens, Some(600));
        assert_eq!(merged.last_reasoning_tokens, Some(120));
        assert_eq!(merged.cost_usd, Some(0.015));
    }

    #[test]
    fn acp_compact_turn_handles_opencode_meta_and_aborted_cancellation() {
        let mut norm = TurnNormalizer::new_compact(false);
        let started = norm.handle_session_update(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {
                "opencode/compaction": { "status": "started" }
            }
        }));
        assert!(
            started
                .events
                .iter()
                .all(|e| matches!(e, AgentEvent::Activity))
        );

        // Assistant text chunks during compact mode must be absorbed (no visible bubble)
        // while preserving any `Tokens: X -> Y` token telemetry in the hidden reply buffer.
        let absorbed = norm.handle_session_update(&json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Compacted conversation. Tokens: 64,000 -> 11,000" }
        }));
        assert!(
            absorbed
                .events
                .iter()
                .all(|e| matches!(e, AgentEvent::Activity))
        );

        let done = norm.handle_session_update(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {
                "opencode/compaction": { "status": "completed" }
            }
        }));
        assert!(
            done.events
                .iter()
                .all(|e| matches!(e, AgentEvent::Activity))
        );
        assert_eq!(
            norm.finish_compaction(Some("end_turn")),
            AcpCompactionOutcome::Compacted {
                pre_tokens: Some(64_000),
                post_tokens: Some(11_000),
                usage_fresh: false,
            }
        );

        // OpenCode `error.type == "compaction.interrupted"` / `"aborted"` maps to Cancelled.
        let mut cancelled_norm = TurnNormalizer::new_compact(false);
        let _ = cancelled_norm.handle_session_update(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {
                "opencode/compaction": {
                    "status": "failed",
                    "error": { "type": "compaction.interrupted" }
                }
            }
        }));
        assert_eq!(
            cancelled_norm.finish_compaction(Some("end_turn")),
            AcpCompactionOutcome::Cancelled
        );

        // Passive auto-compaction during a normal prompt turn emits `ContextCompacted` directly.
        let mut normal_norm = TurnNormalizer::new();
        let passive = normal_norm.handle_session_update(&json!({
            "sessionUpdate": "session_info_update",
            "_meta": {
                "opencode/compaction": { "status": "completed" }
            }
        }));
        assert!(passive.events.iter().any(|e| matches!(
            e,
            AgentEvent::ContextCompacted {
                pre_tokens: None,
                post_tokens: None,
                usage_fresh: false,
                ..
            }
        )));
    }

    #[test]
    fn acp_compact_turn_suppresses_stale_antigravity_usage_update() {
        let mut norm = TurnNormalizer::new_compact(true);
        let stale_usage = norm.handle_session_update(&json!({
            "sessionUpdate": "usage_update",
            "used": 145_000,
            "size": 200_000
        }));
        assert!(
            !stale_usage
                .events
                .iter()
                .any(|e| matches!(e, AgentEvent::ContextUsageUpdated(_))),
            "Antigravity stale compaction usage_update must be suppressed"
        );
        assert!(norm.take_usage().is_none());

        let _ = norm.handle_session_update(&json!({
            "sessionUpdate": "compaction_update",
            "status": "completed"
        }));
        assert_eq!(
            norm.finish_compaction(Some("end_turn")),
            AcpCompactionOutcome::Compacted {
                pre_tokens: None,
                post_tokens: None,
                usage_fresh: false,
            }
        );
    }

    #[test]
    fn extract_tool_content_item_formats_acp_diff_with_accurate_line_deltas() {
        let fallback = extract_tool_content_item(&json!({
            "type": "diff",
            "path": "/repo/src/lib.rs"
        }))
        .expect("fallback diff output");
        assert_eq!(fallback, "diff: /repo/src/lib.rs");

        let old_src = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn add_works() {\n        assert_eq!(add(2, 3), 5);\n    }\n}\n";
        let new_src = "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\npub fn multiply(a: i32, b: i32) -> i32 {\n    a * b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n\n    #[test]\n    fn add_works() {\n        assert_eq!(add(2, 3), 5);\n    }\n\n    #[test]\n    fn multiply_works() {\n        assert_eq!(multiply(2, 3), 6);\n    }\n}\n";
        let rendered = extract_tool_content_item(&json!({
            "type": "diff",
            "path": "/repo/src/lib.rs",
            "oldText": old_src,
            "newText": new_src
        }))
        .expect("unified diff output");
        assert!(rendered.starts_with("--- /repo/src/lib.rs\n+++ /repo/src/lib.rs\n@@ "));
        let added = rendered
            .lines()
            .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
            .count();
        let removed = rendered
            .lines()
            .filter(|l| l.starts_with('-') && !l.starts_with("---"))
            .count();
        assert_eq!(added, 9);
        assert_eq!(removed, 0);
    }
}
