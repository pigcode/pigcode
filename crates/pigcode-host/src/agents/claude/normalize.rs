//! Bidirectional `stream-json` NDJSON parsing, bounded line reading, event normalization,
//! `parent_tool_use_id` subagent attribution, `lastText` deduplication, forward-compatible
//! unknown-event degradation, and `is_session_not_found` classification (RFC 02 D5 & §5.2).
//!
//! Wire shapes follow the MIT-licensed `anthropics/claude-agent-sdk-python` reference protocol.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_protocol::{
    AgentUsageWindow, AgentUsageWindowKind, DESKTOP_MAX_IMAGE_BYTES, DeltaKind, NoticeLevel,
    PlanStep, PlanStepStatus,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tracing::debug;

use crate::agents::adapter::{
    AgentError, AgentEvent, DEFAULT_IMAGE_ONLY_PROMPT, TurnImageAttachment, TurnOutcome,
    TurnUsageStats,
};

/// Hard per-line byte cap for stdout NDJSON frames (`16 MiB`) preventing unbounded OOM allocation.
pub const MAX_NDJSON_LINE_BYTES: usize = 16 * 1024 * 1024;

/// Tool names emitted by Claude Code CLI when launching a nested subagent task.
const SUBAGENT_TOOL_NAMES: &[&str] = &["Task", "Agent"];

/// Error returned while reading bounded NDJSON lines from child `stdout`.
#[derive(Debug, Error)]
pub enum LineReadError {
    #[error("I/O error while reading Claude stream-json line: {0}")]
    Io(#[from] std::io::Error),
    #[error("Claude stream-json line exceeded maximum limit of {max_bytes} bytes")]
    LineTooLong { max_bytes: usize },
}

/// Reads one newline-delimited UTF-8 line incrementally, failing immediately if the line exceeds
/// `max_bytes` BEFORE allocating beyond the cap.
///
/// Returns `Ok(None)` on clean EOF with no trailing bytes.
pub async fn read_bounded_line<R>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, LineReadError>
where
    R: AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(newline_pos) > max_bytes {
                reader.consume(newline_pos + 1);
                return Err(LineReadError::LineTooLong { max_bytes });
            }
            buf.extend_from_slice(&available[..newline_pos]);
            reader.consume(newline_pos + 1);
            break;
        }

        let chunk_len = available.len();
        if buf.len().saturating_add(chunk_len) > max_bytes {
            reader.consume(chunk_len);
            return Err(LineReadError::LineTooLong { max_bytes });
        }
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
    }

    if buf.last() == Some(&b'\r') {
        buf.pop();
    }

    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Builds the outbound `stdin` NDJSON payload for sending a user prompt turn (RFC 02 §5.2).
///
/// When `attachments` is empty, preserves the exact plain-string `"content": prompt` form.
/// When `attachments` is non-empty, reads each attachment file, base64-encodes it, and emits
/// Anthropic `stream-json` content blocks (`image` blocks followed by a `text` block).
pub fn build_user_message_json(
    prompt: &str,
    attachments: &[TurnImageAttachment],
) -> Result<Value, AgentError> {
    if attachments.is_empty() {
        return Ok(json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": prompt,
            },
            "parent_tool_use_id": Value::Null,
        }));
    }

    let mut content_blocks = Vec::with_capacity(attachments.len() + 1);
    for att in attachments {
        let bytes = std::fs::read(&att.path).map_err(|err| AgentError::Internal {
            message: format!(
                "failed to read attachment `{}` ({}): {err}",
                att.meta.id.0, att.meta.file_name
            ),
        })?;
        if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
            return Err(AgentError::InvalidConfig {
                message: format!(
                    "attachment `{}` exceeds maximum image size ({DESKTOP_MAX_IMAGE_BYTES} bytes)",
                    att.meta.id.0
                ),
            });
        }
        let encoded = BASE64_STANDARD.encode(&bytes);
        content_blocks.push(json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": att.meta.mime_type,
                "data": encoded,
            }
        }));
    }

    let effective_prompt = if prompt.trim().is_empty() {
        DEFAULT_IMAGE_ONLY_PROMPT
    } else {
        prompt
    };
    content_blocks.push(json!({
        "type": "text",
        "text": effective_prompt,
    }));

    Ok(json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": content_blocks,
        },
        "parent_tool_use_id": Value::Null,
    }))
}

/// Top-level inbound Claude Code CLI `stream-json` message envelope.
///
/// Unknown event types degrade safely to [`ClaudeWireMessage::Unknown`] via `#[serde(other)]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClaudeWireMessage {
    System(SystemMessage),
    StreamEvent(StreamEventMessage),
    Assistant(AssistantMessageEnvelope),
    User(UserMessageEnvelope),
    Result(ResultMessage),
    RateLimitEvent(RateLimitEventMessage),
    ControlRequest(InboundControlRequest),
    ControlResponse(InboundControlResponse),
    /// Forward-compatible sink for unknown event types introduced by future CLI versions.
    #[serde(other)]
    Unknown,
}

/// `type: "system"` frame (e.g. `subtype: "init"`, `"compact_boundary"`, `"status"`, etc.).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SystemMessage {
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub slash_commands: Vec<Value>,
    #[serde(default)]
    pub permission_mode: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, alias = "compactMetadata")]
    pub compact_metadata: Option<Value>,
    #[serde(default, alias = "compactResult")]
    pub compact_result: Option<String>,
    #[serde(default, alias = "compactError")]
    pub compact_error: Option<String>,
}

/// `type: "stream_event"` wrapper carrying Anthropic Messages API streaming deltas.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StreamEventMessage {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
    #[serde(default)]
    pub event: Value,
}

/// `type: "assistant"` message frame carrying completed text, thinking, and `tool_use` blocks.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AssistantMessageEnvelope {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
    #[serde(default)]
    pub message: AssistantMessageBody,
    #[serde(default)]
    pub error: Option<Value>,
}

/// Inner `message` body of an `assistant` envelope.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AssistantMessageBody {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub content: Vec<Value>,
    #[serde(default)]
    pub usage: Option<Value>,
}

/// `type: "user"` message frame carrying `tool_result` blocks (or echoed user text).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UserMessageEnvelope {
    #[serde(default)]
    pub uuid: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub parent_tool_use_id: Option<String>,
    #[serde(default)]
    pub message: UserMessageBody,
}

/// Inner `message` body of a `user` envelope (`content` may be a string or block array).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UserMessageBody {
    #[serde(default)]
    pub content: Value,
}

/// `type: "result"` terminal turn frame.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ResultMessage {
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub errors: Vec<Value>,
    #[serde(default)]
    pub usage: Option<Value>,
    #[serde(default)]
    pub num_turns: Option<u32>,
    #[serde(default)]
    pub total_cost_usd: Option<f64>,
    #[serde(default, alias = "modelUsage")]
    pub model_usage: Option<Value>,
}

/// `type: "rate_limit_event"` live quota / rate-limit notification frame.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RateLimitEventMessage {
    #[serde(default, alias = "rateLimitInfo")]
    pub rate_limit_info: Option<Value>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Inbound `type: "control_request"` sent by Claude Code CLI to the host over `stdout`.
#[derive(Debug, Clone, Deserialize)]
pub struct InboundControlRequest {
    pub request_id: String,
    pub request: InboundControlRequestPayload,
}

/// Typed `request` payload inside an inbound `control_request`.
///
/// Unknown subtypes degrade safely to [`InboundControlRequestPayload::Unknown`].
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum InboundControlRequestPayload {
    CanUseTool {
        tool_name: String,
        #[serde(default)]
        input: Value,
        #[serde(default)]
        permission_suggestions: Option<Value>,
        #[serde(default)]
        blocked_path: Option<String>,
        #[serde(default)]
        decision_reason: Option<String>,
        #[serde(default)]
        tool_use_id: Option<String>,
        #[serde(default)]
        agent_id: Option<String>,
    },
    /// Forward-compatible fallback for unrecognized control request subtypes.
    #[serde(other)]
    Unknown,
}

/// Inbound `type: "control_response"` sent by Claude Code CLI replying to a host `control_request`.
#[derive(Debug, Clone, Deserialize)]
pub struct InboundControlResponse {
    pub response: InboundControlResponseBody,
}

/// Typed `response` body inside an inbound `control_response`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum InboundControlResponseBody {
    Success {
        request_id: String,
        #[serde(default)]
        response: Option<Value>,
    },
    Error {
        request_id: String,
        #[serde(default)]
        error: Option<String>,
    },
    /// Forward-compatible fallback for unrecognized control response subtypes.
    #[serde(other)]
    Unknown,
}

/// Typed Anthropic content block inside `assistant.message.content`, with `#[serde(other)]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AssistantContentBlock {
    Text {
        #[serde(default)]
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    ToolUse {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        input: Value,
    },
    #[serde(other)]
    Unknown,
}

/// Typed Anthropic stream event inside `stream_event.event`, with `#[serde(other)]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicStreamEvent {
    MessageStart {
        #[serde(default)]
        message: Value,
    },
    ContentBlockStart {
        #[serde(default)]
        index: usize,
        #[serde(default)]
        content_block: Value,
    },
    ContentBlockDelta {
        #[serde(default)]
        index: usize,
        #[serde(default)]
        delta: AnthropicDelta,
    },
    ContentBlockStop {
        #[serde(default)]
        index: usize,
    },
    MessageDelta {
        #[serde(default)]
        usage: Option<Value>,
    },
    MessageStop,
    #[serde(other)]
    Other,
}

/// Accumulated token usage for the currently streaming main-thread Anthropic API call.
///
/// Native Anthropic SSE sends prompt/cache counts in `message_start` and final `output_tokens`
/// in `message_delta`, whereas OpenAI-compatible proxies (e.g. `opencode-go` / DeepSeek) may
/// emit zeroes in `message_start` and deliver the real prompt + cache + output counts only in
/// `message_delta`. Merging non-zero fields across both frames handles both protocols accurately.
#[derive(Debug, Clone, Default)]
struct StreamCallUsage {
    prompt_cache_expires_at_ms: Option<i64>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
}

/// Never infer cache lifetime from a subscription or the turn's cumulative
/// usage. A cache-only read gives no reliable deadline for background work.
fn cache_expiry(usage: &Value, first_observed_ms: i64) -> Option<i64> {
    let creation = usage.get("cache_creation")?;
    let minutes = if creation
        .get("ephemeral_1h_input_tokens")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0)
    {
        60
    } else if creation
        .get("ephemeral_5m_input_tokens")
        .and_then(Value::as_u64)
        .is_some_and(|n| n > 0)
    {
        5
    } else {
        return None;
    };
    first_observed_ms.checked_add(minutes * 60_000)
}

impl StreamCallUsage {
    fn merge_value(&mut self, usage_val: &Value) {
        let Some(u) = usage_val.as_object() else {
            return;
        };
        if self.prompt_cache_expires_at_ms.is_none() {
            self.prompt_cache_expires_at_ms =
                cache_expiry(usage_val, chrono::Utc::now().timestamp_millis());
        }
        if let Some(v) = u.get("input_tokens").and_then(Value::as_u64)
            && (v > 0 || self.input_tokens == 0)
        {
            self.input_tokens = v;
        }
        if let Some(v) = u.get("output_tokens").and_then(Value::as_u64)
            && (v > 0 || self.output_tokens == 0)
        {
            self.output_tokens = v;
        }
        if let Some(v) = u.get("cache_read_input_tokens").and_then(Value::as_u64)
            && (v > 0 || self.cache_read_input_tokens == 0)
        {
            self.cache_read_input_tokens = v;
        }
        if let Some(v) = u.get("cache_creation_input_tokens").and_then(Value::as_u64)
            && (v > 0 || self.cache_creation_input_tokens == 0)
        {
            self.cache_creation_input_tokens = v;
        }
    }

    fn to_turn_usage_stats(&self, tracked_model_id: Option<&str>) -> Option<TurnUsageStats> {
        let cached_input_tokens = self
            .cache_read_input_tokens
            .saturating_add(self.cache_creation_input_tokens);
        let context_used = self.input_tokens.saturating_add(cached_input_tokens);
        if context_used == 0 {
            return None;
        }
        let model_id = tracked_model_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        Some(TurnUsageStats {
            prompt_cache_expires_at_ms: self.prompt_cache_expires_at_ms,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cached_input_tokens,
            cache_creation_tokens: self.cache_creation_input_tokens,
            reasoning_tokens: 0,
            context_used_tokens: Some(context_used),
            context_window: None,
            last_input_tokens: Some(self.input_tokens),
            last_cache_read_tokens: Some(self.cache_read_input_tokens),
            last_cache_creation_tokens: Some(self.cache_creation_input_tokens),
            last_output_tokens: Some(self.output_tokens),
            last_reasoning_tokens: None,
            cost_usd: None,
            model_id,
        })
    }
}

/// Typed delta payload inside `content_block_delta.delta`, with `#[serde(other)]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum AnthropicDelta {
    TextDelta {
        #[serde(default)]
        text: String,
    },
    ThinkingDelta {
        #[serde(default)]
        thinking: String,
    },
    InputJsonDelta {
        #[serde(default)]
        partial_json: String,
    },
    #[default]
    #[serde(other)]
    Unknown,
}

/// Parses a single `stdout` NDJSON line into [`ClaudeWireMessage`].
///
/// If the line is valid JSON whose structure diverges from a known variant (e.g. a future CLI
/// revision alters an optional field type), degrades cleanly to [`ClaudeWireMessage::Unknown`]
/// instead of crashing the turn. Returns `Err` only when the line is not valid JSON.
pub fn parse_wire_message(line: &str) -> Result<ClaudeWireMessage, serde_json::Error> {
    let trimmed = line.trim();
    match serde_json::from_str::<ClaudeWireMessage>(trimmed) {
        Ok(msg) => Ok(msg),
        Err(typed_err) => match serde_json::from_str::<Value>(trimmed) {
            Ok(_) => {
                debug!(
                    error = %typed_err,
                    "degrading unrecognized/incompatible Claude stream-json frame to Unknown"
                );
                Ok(ClaudeWireMessage::Unknown)
            }
            Err(json_err) => Err(json_err),
        },
    }
}

/// Action returned by [`StreamNormalizer::normalize_message`] for each inbound wire message.
#[derive(Debug)]
pub enum NormalizedAction {
    /// Zero or more normalized [`AgentEvent`]s to forward to the host sink.
    Events(Vec<AgentEvent>),
    /// An inbound CLI `control_request` (e.g. `can_use_tool`) requiring a `control_response`.
    ControlRequest(InboundControlRequest),
    /// An inbound CLI `control_response` replying to a host-initiated `control_request`.
    ControlResponse(InboundControlResponse),
    /// Normal turn completion (`type: "result"`, `is_error: false`).
    Completed {
        events: Vec<AgentEvent>,
        outcome: TurnOutcome,
    },
    /// Terminal turn failure (`type: "result"`, `is_error: true` or error subtype).
    Failed {
        events: Vec<AgentEvent>,
        error: AgentError,
    },
}

/// Stateful per-turn normalizer converting Claude Code CLI `stream-json` frames into Pigcode's
/// canonical [`AgentEvent`] stream with `parent_tool_use_id` subagent grouping and `lastText`
/// deduplication.
#[derive(Debug, Default)]
pub struct StreamNormalizer {
    native_session_id: Option<String>,
    model_id: Option<String>,
    last_text_by_scope: HashMap<Option<String>, String>,
    last_reasoning_by_scope: HashMap<Option<String>, String>,
    seen_tool_ids: HashSet<String>,
    tool_names: HashMap<String, String>,
    subagent_tool_ids: HashSet<String>,
    stream_tool_blocks: HashMap<(Option<String>, usize), String>,
    last_assistant_error: Option<String>,
    last_context_usage: Option<TurnUsageStats>,
    current_stream_usage: Option<StreamCallUsage>,
    main_stream_calls: u32,
    seen_main_assistant_ids: HashSet<String>,
    anonymous_main_assistant_calls: u32,
    /// True when executing a manual `/compact` command turn (absorbs hidden command output and
    /// requires `compact_boundary` evidence, matching Orca `claude-command-turn.ts`).
    compact_mode: bool,
    saw_compact_boundary: bool,
    held_compact_error: Option<String>,
    hidden_compact_reply: String,
}

impl StreamNormalizer {
    /// Creates a new normalizer optionally seeded with a resumed `native_session_id`.
    #[must_use]
    pub fn new(initial_native_session_id: Option<String>) -> Self {
        Self {
            native_session_id: initial_native_session_id,
            ..Self::default()
        }
    }

    /// Creates a normalizer configured for a manual `/compact` command turn.
    #[must_use]
    pub fn new_compact(initial_native_session_id: Option<String>) -> Self {
        Self {
            native_session_id: initial_native_session_id,
            compact_mode: true,
            ..Self::default()
        }
    }

    /// Returns the most recently observed native Claude session ID.
    #[must_use]
    pub fn native_session_id(&self) -> Option<&str> {
        self.native_session_id.as_deref()
    }

    /// Returns the last emitted assistant text recorded for the given `parent_tool_use_id` scope.
    #[must_use]
    pub fn last_text(&self, parent_tool_use_id: Option<&str>) -> Option<&str> {
        let key = parent_tool_use_id.map(ToOwned::to_owned);
        self.last_text_by_scope.get(&key).map(String::as_str)
    }

    fn observed_main_api_calls(&self) -> u32 {
        let assistant_calls = u32::try_from(self.seen_main_assistant_ids.len())
            .unwrap_or(u32::MAX)
            .saturating_add(self.anonymous_main_assistant_calls);
        self.main_stream_calls.max(assistant_calls)
    }

    /// Processes a single parsed [`ClaudeWireMessage`] and returns normalized events or control actions.
    pub fn normalize_message(&mut self, msg: ClaudeWireMessage) -> NormalizedAction {
        match msg {
            ClaudeWireMessage::System(sys) => self.normalize_system(sys),
            ClaudeWireMessage::StreamEvent(ev) => self.normalize_stream_event(ev),
            ClaudeWireMessage::Assistant(env) => self.normalize_assistant(env),
            ClaudeWireMessage::User(env) => self.normalize_user(env),
            ClaudeWireMessage::Result(res) => self.normalize_result(res),
            ClaudeWireMessage::RateLimitEvent(ev) => self.normalize_rate_limit_event(ev),
            ClaudeWireMessage::ControlRequest(req) => NormalizedAction::ControlRequest(req),
            ClaudeWireMessage::ControlResponse(resp) => NormalizedAction::ControlResponse(resp),
            ClaudeWireMessage::Unknown => NormalizedAction::Events(vec![AgentEvent::Activity]),
        }
    }

    fn normalize_system(&mut self, sys: SystemMessage) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(sys.session_id) {
            self.native_session_id = Some(sid);
        }
        if let Some(model) = non_empty_trimmed(sys.model) {
            self.model_id = Some(model);
        }

        let is_root = non_empty_trimmed(sys.parent_tool_use_id).is_none();

        if sys.subtype.as_deref() == Some("init")
            && let Some(native_session_id) = self.native_session_id.clone()
        {
            return NormalizedAction::Events(vec![AgentEvent::SessionStarted {
                native_session_id,
                model_id: self.model_id.clone(),
            }]);
        }

        if is_root && sys.subtype.as_deref() == Some("compact_boundary") {
            let (pre_tokens, post_tokens) =
                extract_claude_compact_tokens(sys.compact_metadata.as_ref());
            self.saw_compact_boundary = true;
            return NormalizedAction::Events(vec![AgentEvent::ContextCompacted {
                pre_tokens,
                post_tokens,
                summary: None,
                usage_fresh: post_tokens.is_some(),
            }]);
        }

        if is_root && sys.compact_result.as_deref() == Some("failed") {
            let err = non_empty_trimmed(sys.compact_error)
                .unwrap_or_else(|| "Claude 上下文压缩失败".to_owned());
            self.held_compact_error = Some(err);
        }

        NormalizedAction::Events(vec![AgentEvent::Activity])
    }

    fn normalize_stream_event(&mut self, msg: StreamEventMessage) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(msg.session_id) {
            self.native_session_id = Some(sid);
        }
        let parent_tool_use_id = non_empty_trimmed(msg.parent_tool_use_id);
        if self.compact_mode && parent_tool_use_id.is_none() {
            return NormalizedAction::Events(vec![AgentEvent::Activity]);
        }

        let Ok(parsed) = serde_json::from_value::<AnthropicStreamEvent>(msg.event) else {
            return NormalizedAction::Events(vec![AgentEvent::Activity]);
        };

        match parsed {
            AnthropicStreamEvent::MessageStart { message } => {
                if let Some(model) = message
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != "<synthetic>")
                {
                    self.model_id = Some(model.to_owned());
                }
                if parent_tool_use_id.is_none() {
                    self.main_stream_calls = self.main_stream_calls.saturating_add(1);
                    let mut usage = StreamCallUsage::default();
                    if let Some(u) = message.get("usage") {
                        usage.merge_value(u);
                    }
                    let maybe_stats = usage.to_turn_usage_stats(self.model_id.as_deref());
                    self.current_stream_usage = Some(usage);
                    if let Some(stats) = maybe_stats {
                        self.last_context_usage = Some(stats.clone());
                        return NormalizedAction::Events(vec![AgentEvent::ContextUsageUpdated(
                            stats,
                        )]);
                    }
                }
                NormalizedAction::Events(vec![AgentEvent::Activity])
            }
            AnthropicStreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                if content_block.get("type").and_then(Value::as_str) == Some("tool_use")
                    && let Some(tool_id) = content_block
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                {
                    self.stream_tool_blocks
                        .insert((parent_tool_use_id, index), tool_id.to_owned());
                }
                NormalizedAction::Events(vec![AgentEvent::Activity])
            }
            AnthropicStreamEvent::ContentBlockDelta { index, delta } => match delta {
                AnthropicDelta::TextDelta { text } if !text.is_empty() => {
                    NormalizedAction::Events(vec![AgentEvent::Delta {
                        kind: DeltaKind::Text,
                        delta: text,
                        tool_id: None,
                        parent_tool_use_id,
                    }])
                }
                AnthropicDelta::ThinkingDelta { thinking } if !thinking.is_empty() => {
                    NormalizedAction::Events(vec![AgentEvent::Delta {
                        kind: DeltaKind::Reasoning,
                        delta: thinking,
                        tool_id: None,
                        parent_tool_use_id,
                    }])
                }
                AnthropicDelta::InputJsonDelta { partial_json } if !partial_json.is_empty() => {
                    let tool_id = self
                        .stream_tool_blocks
                        .get(&(parent_tool_use_id.clone(), index))
                        .cloned();
                    NormalizedAction::Events(vec![AgentEvent::Delta {
                        kind: DeltaKind::Tool,
                        delta: partial_json,
                        tool_id,
                        parent_tool_use_id,
                    }])
                }
                _ => NormalizedAction::Events(vec![AgentEvent::Activity]),
            },
            AnthropicStreamEvent::ContentBlockStop { index } => {
                self.stream_tool_blocks.remove(&(parent_tool_use_id, index));
                NormalizedAction::Events(vec![AgentEvent::Activity])
            }
            AnthropicStreamEvent::MessageDelta { usage } => {
                if parent_tool_use_id.is_none()
                    && let Some(u) = usage.as_ref()
                {
                    let cur = self
                        .current_stream_usage
                        .get_or_insert_with(Default::default);
                    cur.merge_value(u);
                    if let Some(stats) = cur.to_turn_usage_stats(self.model_id.as_deref()) {
                        self.last_context_usage = Some(stats.clone());
                        return NormalizedAction::Events(vec![AgentEvent::ContextUsageUpdated(
                            stats,
                        )]);
                    }
                }
                NormalizedAction::Events(vec![AgentEvent::Activity])
            }
            AnthropicStreamEvent::MessageStop => {
                if parent_tool_use_id.is_none() {
                    self.current_stream_usage = None;
                }
                self.stream_tool_blocks
                    .retain(|(scope, _), _| scope != &parent_tool_use_id);
                NormalizedAction::Events(vec![AgentEvent::Activity])
            }
            AnthropicStreamEvent::Other => NormalizedAction::Events(vec![AgentEvent::Activity]),
        }
    }

    fn normalize_assistant(&mut self, env: AssistantMessageEnvelope) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(env.session_id) {
            self.native_session_id = Some(sid);
        }
        if let Some(model) = non_empty_trimmed(env.message.model) {
            self.model_id = Some(model);
        }
        let parent_tool_use_id = non_empty_trimmed(env.parent_tool_use_id);
        if self.compact_mode && parent_tool_use_id.is_none() {
            for raw_block in env.message.content {
                if let Ok(AssistantContentBlock::Text { text }) =
                    serde_json::from_value::<AssistantContentBlock>(raw_block)
                    && !text.trim().is_empty()
                {
                    if !self.hidden_compact_reply.is_empty() {
                        self.hidden_compact_reply.push('\n');
                    }
                    self.hidden_compact_reply.push_str(text.trim());
                }
            }
            if let Some(error_val) = env.error.filter(|v| !v.is_null())
                && let Some(err_str) = extract_error_value_string(&error_val)
            {
                self.last_assistant_error = Some(err_str);
            }
            return NormalizedAction::Events(vec![AgentEvent::Activity]);
        }
        let mut events = Vec::new();
        if parent_tool_use_id.is_none() {
            if let Some(msg_id) = non_empty_trimmed(env.message.id) {
                self.seen_main_assistant_ids.insert(msg_id);
            } else {
                self.anonymous_main_assistant_calls =
                    self.anonymous_main_assistant_calls.saturating_add(1);
            }
            if let Some(usage_val) = env.message.usage.as_ref()
                && let Some(mut stats) =
                    extract_claude_assistant_usage(usage_val, self.model_id.as_deref())
            {
                if stats.context_used_tokens.unwrap_or(0) > 0 {
                    if let Some(expires) =
                        cache_expiry(usage_val, chrono::Utc::now().timestamp_millis())
                    {
                        stats.prompt_cache_expires_at_ms = Some(
                            self.last_context_usage
                                .as_ref()
                                .filter(|prev| {
                                    prev.context_used_tokens == stats.context_used_tokens
                                })
                                .and_then(|prev| prev.prompt_cache_expires_at_ms)
                                .map_or(expires, |earlier| earlier.min(expires)),
                        );
                    }
                    self.last_context_usage = Some(stats.clone());
                    events.push(AgentEvent::ContextUsageUpdated(stats));
                } else if stats.last_output_tokens.unwrap_or(0) > 0
                    && let Some(prev) = self.last_context_usage.as_mut()
                {
                    // Never clobber valid prompt/cache context occupancy with an output-only delta.
                    prev.last_output_tokens = stats.last_output_tokens;
                    prev.output_tokens = stats.output_tokens;
                    events.push(AgentEvent::ContextUsageUpdated(prev.clone()));
                }
            }
        }
        let mut text_parts = Vec::new();
        let mut thinking_parts = Vec::new();

        for raw_block in env.message.content {
            let Ok(block) = serde_json::from_value::<AssistantContentBlock>(raw_block) else {
                continue;
            };
            match block {
                AssistantContentBlock::Thinking { thinking } => {
                    if !thinking.is_empty() {
                        thinking_parts.push(thinking);
                    }
                }
                AssistantContentBlock::Text { text } => {
                    if !text.is_empty() {
                        text_parts.push(text);
                    }
                }
                AssistantContentBlock::ToolUse { id, name, input } => {
                    let tool_id = id.trim().to_owned();
                    let tool_name = name.trim().to_owned();
                    if tool_id.is_empty() || tool_name.is_empty() {
                        continue;
                    }
                    if !self.seen_tool_ids.insert(tool_id.clone()) {
                        continue;
                    }
                    self.tool_names.insert(tool_id.clone(), tool_name.clone());

                    if is_subagent_tool(&tool_name) {
                        self.subagent_tool_ids.insert(tool_id.clone());
                        let subagent_name = extract_subagent_name(&input);
                        let subagent_prompt = input
                            .get("prompt")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                        events.push(AgentEvent::SubagentStarted {
                            tool_id,
                            name: subagent_name,
                            prompt: subagent_prompt,
                        });
                    } else {
                        let summary = summarize_tool_input(&tool_name, &input);
                        let maybe_plan_steps = if tool_name == "TodoWrite" {
                            extract_todo_plan_steps(&input)
                        } else {
                            None
                        };
                        events.push(AgentEvent::ToolStarted {
                            tool_id,
                            tool_name,
                            summary,
                            input: (!input.is_null()).then(|| strip_large_base64_fields(&input)),
                            parent_tool_use_id: parent_tool_use_id.clone(),
                        });
                        if let Some(steps) = maybe_plan_steps {
                            events.push(AgentEvent::PlanUpdated { steps });
                        }
                    }
                }
                AssistantContentBlock::Unknown => {}
            }
        }

        if !thinking_parts.is_empty() {
            let combined_thinking = thinking_parts.join("\n");
            let is_duplicate = self
                .last_reasoning_by_scope
                .get(&parent_tool_use_id)
                .is_some_and(|prev| prev == &combined_thinking);
            if !is_duplicate {
                self.last_reasoning_by_scope
                    .insert(parent_tool_use_id.clone(), combined_thinking.clone());
                events.push(AgentEvent::Reasoning {
                    text: combined_thinking,
                    parent_tool_use_id: parent_tool_use_id.clone(),
                });
            }
        }

        if !text_parts.is_empty() {
            let combined_text = text_parts.join("");
            let is_duplicate = self
                .last_text_by_scope
                .get(&parent_tool_use_id)
                .is_some_and(|prev| prev == &combined_text);
            if !is_duplicate {
                self.last_text_by_scope
                    .insert(parent_tool_use_id.clone(), combined_text.clone());
                events.push(AgentEvent::MessageAssistant {
                    text: combined_text,
                    parent_tool_use_id,
                });
            }
        }

        if let Some(error_val) = env.error.filter(|v| !v.is_null())
            && let Some(err_str) = extract_error_value_string(&error_val)
        {
            self.last_assistant_error = Some(err_str.clone());
            events.push(AgentEvent::Notice {
                key: Some("claude.assistant_error".to_owned()),
                message: err_str,
                level: Some(NoticeLevel::Warning),
            });
        }

        if events.is_empty() {
            events.push(AgentEvent::Activity);
        }
        NormalizedAction::Events(events)
    }

    fn normalize_user(&mut self, env: UserMessageEnvelope) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(env.session_id) {
            self.native_session_id = Some(sid);
        }
        let parent_tool_use_id = non_empty_trimmed(env.parent_tool_use_id);
        if self.compact_mode && parent_tool_use_id.is_none() {
            if let Some(raw_text) = env.message.content.as_str()
                && let Some(stdout) = extract_local_command_stdout(raw_text)
                && !stdout.is_empty()
            {
                if !self.hidden_compact_reply.is_empty() {
                    self.hidden_compact_reply.push('\n');
                }
                self.hidden_compact_reply.push_str(&stdout);
            }
            return NormalizedAction::Events(vec![AgentEvent::Activity]);
        }
        let mut events = Vec::new();

        if let Some(blocks) = env.message.content.as_array() {
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                    continue;
                }
                let Some(tool_id) = block
                    .get("tool_use_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(ToOwned::to_owned)
                else {
                    continue;
                };
                let is_error = block
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let output = block.get("content").and_then(flatten_tool_result_content);

                if self.subagent_tool_ids.contains(&tool_id) {
                    events.push(AgentEvent::SubagentCompleted {
                        tool_id,
                        is_error,
                        summary: output,
                    });
                } else {
                    let tool_name = self
                        .tool_names
                        .get(&tool_id)
                        .cloned()
                        .unwrap_or_else(|| "unknown".to_owned());
                    events.push(AgentEvent::ToolCompleted {
                        tool_id,
                        tool_name,
                        is_error,
                        output,
                        parent_tool_use_id: parent_tool_use_id.clone(),
                    });
                }
            }
        }

        if events.is_empty() {
            events.push(AgentEvent::Activity);
        }
        NormalizedAction::Events(events)
    }

    fn normalize_result(&mut self, mut res: ResultMessage) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(res.session_id.take()) {
            self.native_session_id = Some(sid);
        }
        let subtype = res.subtype.as_deref().unwrap_or("success");
        let is_error_subtype = subtype.starts_with("error");

        if self.compact_mode {
            if self.saw_compact_boundary {
                let outcome = TurnOutcome {
                    native_session_id: self.native_session_id.clone(),
                    final_text: None,
                    stop_reason: non_empty_trimmed(res.stop_reason)
                        .or_else(|| Some("compacted".to_owned())),
                    dispose_after_turn: true,
                    // Do not let the summarization call's raw usage overwrite the compacted token count.
                    usage: None,
                };
                return NormalizedAction::Completed {
                    events: Vec::new(),
                    outcome,
                };
            }

            if res.is_error || is_error_subtype || self.held_compact_error.is_some() {
                let message = self.held_compact_error.take().unwrap_or_else(|| {
                    collect_result_error_message(&res, self.last_assistant_error.as_deref())
                });
                let error = classify_claude_error(
                    &message,
                    self.native_session_id.clone(),
                    self.last_assistant_error.as_deref(),
                );
                return NormalizedAction::Failed {
                    events: Vec::new(),
                    error,
                };
            }

            // Claude ended `/compact` without emitting `compact_boundary` (e.g. conversation too
            // small or already compact). Surface a clean warning instead of faking success.
            let detail = res
                .result
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .or_else(|| {
                    let s = self.hidden_compact_reply.trim();
                    (!s.is_empty()).then(|| s.to_owned())
                })
                .unwrap_or_else(|| "当前会话内容较少，Claude 无需压缩上下文".to_owned());
            let outcome = TurnOutcome {
                native_session_id: self.native_session_id.clone(),
                final_text: None,
                stop_reason: non_empty_trimmed(res.stop_reason)
                    .or_else(|| Some("compact_skipped".to_owned())),
                dispose_after_turn: true,
                usage: None,
            };
            return NormalizedAction::Completed {
                events: vec![AgentEvent::Notice {
                    key: Some("context-compact-skipped".to_owned()),
                    message: detail,
                    level: Some(NoticeLevel::Warning),
                }],
                outcome,
            };
        }

        if res.is_error || is_error_subtype {
            let mut events = Vec::new();
            if let Some(compact_err) = self.held_compact_error.take() {
                events.push(AgentEvent::Notice {
                    key: Some("context-compact-failed".to_owned()),
                    message: format!("Claude 自动压缩失败：{compact_err}"),
                    level: Some(NoticeLevel::Error),
                });
            }
            let message = collect_result_error_message(&res, self.last_assistant_error.as_deref());
            let error = classify_claude_error(
                &message,
                self.native_session_id.clone(),
                self.last_assistant_error.as_deref(),
            );
            return NormalizedAction::Failed { events, error };
        }

        let mut events = Vec::new();
        if let Some(result_text) = res.result.as_deref().filter(|text| !text.is_empty()) {
            let already_emitted = self
                .last_text_by_scope
                .get(&None)
                .is_some_and(|prev| prev == result_text);
            if !already_emitted {
                let owned = result_text.to_owned();
                self.last_text_by_scope.insert(None, owned.clone());
                events.push(AgentEvent::MessageAssistant {
                    text: owned,
                    parent_tool_use_id: None,
                });
            }
        }

        let is_multi_api_call =
            res.num_turns.unwrap_or(0) > 1 || self.observed_main_api_calls() > 1;
        let recovered_from_jsonl = if self
            .last_context_usage
            .as_ref()
            .and_then(|u| u.context_used_tokens)
            .unwrap_or(0)
            == 0
            && is_multi_api_call
        {
            self.native_session_id
                .as_deref()
                .and_then(read_last_claude_session_context_usage)
        } else {
            None
        };
        let effective_last_context = self
            .last_context_usage
            .as_ref()
            .filter(|u| u.context_used_tokens.unwrap_or(0) > 0)
            .or(recovered_from_jsonl.as_ref());

        let usage = extract_claude_result_usage(
            &res,
            self.model_id.as_deref(),
            effective_last_context,
            is_multi_api_call,
        );
        let outcome = TurnOutcome {
            native_session_id: self.native_session_id.clone(),
            final_text: None,
            stop_reason: non_empty_trimmed(res.stop_reason).or_else(|| Some(subtype.to_owned())),
            dispose_after_turn: true,
            usage,
        };

        NormalizedAction::Completed { events, outcome }
    }

    fn normalize_rate_limit_event(&mut self, ev: RateLimitEventMessage) -> NormalizedAction {
        if let Some(sid) = non_empty_trimmed(ev.session_id) {
            self.native_session_id = Some(sid);
        }
        if let Some(info) = ev.rate_limit_info.as_ref()
            && let Some((window, plan)) = parse_claude_rate_limit_info(info)
        {
            return NormalizedAction::Events(vec![AgentEvent::RateLimitObserved { window, plan }]);
        }
        NormalizedAction::Events(vec![AgentEvent::Activity])
    }
}

fn extract_claude_assistant_usage(
    usage_val: &Value,
    tracked_model_id: Option<&str>,
) -> Option<TurnUsageStats> {
    let u = usage_val.as_object()?;
    let input_tokens = u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let output_tokens = u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
    let cache_read = u
        .get("cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_create = u
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached_input_tokens = cache_read.saturating_add(cache_create);
    let context_used = input_tokens.saturating_add(cached_input_tokens);
    if context_used == 0 && output_tokens == 0 {
        return None;
    }
    let model_id = tracked_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Some(TurnUsageStats {
        prompt_cache_expires_at_ms: None,
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_tokens: cache_create,
        reasoning_tokens: 0,
        context_used_tokens: Some(context_used),
        context_window: None,
        last_input_tokens: Some(input_tokens),
        last_cache_read_tokens: Some(cache_read),
        last_cache_creation_tokens: Some(cache_create),
        last_output_tokens: Some(output_tokens),
        last_reasoning_tokens: None,
        cost_usd: None,
        model_id,
    })
}

fn extract_claude_context_window(
    model_usage: Option<&Value>,
    preferred_model: Option<&str>,
) -> Option<u64> {
    let map = model_usage.and_then(Value::as_object)?;
    let read_window = |entry: &Value| -> Option<u64> {
        entry
            .get("contextWindow")
            .or_else(|| entry.get("context_window"))
            .and_then(Value::as_u64)
            .filter(|&w| w > 0)
    };
    if let Some(model) = preferred_model
        && let Some(entry) = map.get(model)
        && let Some(w) = read_window(entry)
    {
        return Some(w);
    }
    map.values().find_map(read_window)
}

/// Reads the last main-thread (non-sidechain, non-synthetic) `assistant` entry's single-request
/// context usage from Claude Code's native session JSONL (`<claude_dir>/projects/*/<session_id>.jsonl`).
///
/// Used both as a fallback when a streaming proxy omits per-message usage on multi-tool turns and
/// to heal historical `run_usage` rows that previously stored the multi-call cumulative sum.
pub(crate) fn read_last_claude_session_context_usage(session_id: &str) -> Option<TurnUsageStats> {
    let mut dirs = Vec::new();
    if let Some(cfg) = std::env::var_os("CLAUDE_CONFIG_DIR")
        && !cfg.is_empty()
    {
        dirs.push(PathBuf::from(cfg));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let default_dir = PathBuf::from(home).join(".claude");
        if !dirs.contains(&default_dir) {
            dirs.push(default_dir);
        }
    }
    read_last_claude_session_context_usage_in_dirs(session_id, &dirs)
}

pub(crate) fn read_last_claude_session_context_usage_in_dirs(
    session_id: &str,
    claude_dirs: &[PathBuf],
) -> Option<TurnUsageStats> {
    let sid = session_id.trim();
    if sid.is_empty()
        || sid.contains('/')
        || sid.contains('\\')
        || sid.contains("..")
        || sid.contains('\0')
    {
        return None;
    }
    let filename = format!("{sid}.jsonl");
    let mut best_match: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in claude_dirs {
        let projects_dir = dir.join("projects");
        let Ok(entries) = std::fs::read_dir(&projects_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let candidate = entry.path().join(&filename);
            if let Ok(meta) = std::fs::metadata(&candidate)
                && meta.is_file()
            {
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                if best_match
                    .as_ref()
                    .is_none_or(|(prev, _)| modified >= *prev)
                {
                    best_match = Some((modified, candidate));
                }
            }
        }
    }
    let (_, path) = best_match?;
    parse_last_claude_jsonl_context_usage(&path)
}

fn parse_last_claude_jsonl_context_usage(path: &Path) -> Option<TurnUsageStats> {
    const TAIL_CAP_BYTES: u64 = 1024 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_CAP_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut buf = Vec::with_capacity((len - start).min(TAIL_CAP_BYTES) as usize);
    file.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if val.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(msg) = val.get("message").and_then(Value::as_object) else {
            continue;
        };
        let model = msg
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if model == Some("<synthetic>") {
            continue;
        }
        let Some(usage_val) = msg.get("usage") else {
            continue;
        };
        if let Some(stats) = extract_claude_assistant_usage(usage_val, model)
            && stats.context_used_tokens.unwrap_or(0) > 0
        {
            return Some(stats);
        }
    }
    None
}

fn extract_claude_result_usage(
    res: &ResultMessage,
    tracked_model_id: Option<&str>,
    last_context: Option<&TurnUsageStats>,
    is_multi_api_call: bool,
) -> Option<TurnUsageStats> {
    let usage_obj = res.usage.as_ref().and_then(Value::as_object);
    let input_tokens = usage_obj
        .and_then(|u| u.get("input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let output_tokens = usage_obj
        .and_then(|u| u.get("output_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_read = usage_obj
        .and_then(|u| u.get("cache_read_input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cache_create = usage_obj
        .and_then(|u| u.get("cache_creation_input_tokens").and_then(Value::as_u64))
        .unwrap_or(0);
    let cached_input_tokens = cache_read.saturating_add(cache_create);
    let cost_usd = res.total_cost_usd.filter(|c| c.is_finite() && *c >= 0.0);

    let model_id = tracked_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            res.model_usage
                .as_ref()
                .and_then(Value::as_object)
                .and_then(|m| m.keys().next().cloned())
        });
    let context_window =
        extract_claude_context_window(res.model_usage.as_ref(), model_id.as_deref());

    // `res.usage` is the cumulative sum across ALL API calls made during this turn. Only fall back
    // to it as single-request context occupancy when this turn performed at most 1 API call; on
    // multi-call tool loops (`num_turns > 1`), summing all calls would massively over-report the
    // live context window (e.g. 22 calls × 45K -> 1.01M instead of the true 60K).
    let allow_result_fallback = !is_multi_api_call;
    let context_used_tokens = last_context
        .and_then(|c| c.context_used_tokens)
        .filter(|&v| v > 0)
        .or_else(|| {
            if !allow_result_fallback {
                return None;
            }
            let sum = input_tokens.saturating_add(cached_input_tokens);
            (sum > 0).then_some(sum)
        });
    let last_input_tokens = last_context.and_then(|c| c.last_input_tokens).or_else(|| {
        (allow_result_fallback && (input_tokens > 0 || cached_input_tokens > 0))
            .then_some(input_tokens)
    });
    let last_cache_read_tokens =
        last_context
            .and_then(|c| c.last_cache_read_tokens)
            .or_else(|| {
                (allow_result_fallback && (cache_read > 0 || cache_create > 0 || input_tokens > 0))
                    .then_some(cache_read)
            });
    let last_cache_creation_tokens = last_context
        .and_then(|c| c.last_cache_creation_tokens)
        .or_else(|| {
            (allow_result_fallback && (input_tokens > 0 || cached_input_tokens > 0))
                .then_some(cache_create)
        });
    let last_output_tokens = last_context
        .and_then(|c| c.last_output_tokens)
        .or_else(|| (allow_result_fallback && output_tokens > 0).then_some(output_tokens));

    let stats = TurnUsageStats {
        prompt_cache_expires_at_ms: last_context.and_then(|u| u.prompt_cache_expires_at_ms),
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_tokens: cache_create,
        reasoning_tokens: 0,
        context_used_tokens,
        context_window,
        last_input_tokens,
        last_cache_read_tokens,
        last_cache_creation_tokens,
        last_output_tokens,
        last_reasoning_tokens: None,
        cost_usd,
        model_id,
    };
    stats.has_data().then_some(stats)
}

/// Parses a Claude `rate_limit_event.rate_limit_info` object into a normalized [`AgentUsageWindow`].
#[must_use]
pub fn parse_claude_rate_limit_info(info: &Value) -> Option<(AgentUsageWindow, Option<String>)> {
    let obj = info.as_object()?;
    let raw_type = obj
        .get("rateLimitType")
        .or_else(|| obj.get("rate_limit_type"))
        .or_else(|| obj.get("type"))
        .and_then(Value::as_str)?
        .trim();
    if raw_type.is_empty() {
        return None;
    }

    let raw_util = obj
        .get("utilization")
        .or_else(|| obj.get("usedPercent"))
        .or_else(|| obj.get("used_percent"))
        .and_then(Value::as_f64)?;
    if !raw_util.is_finite() {
        return None;
    }
    let pct_raw = if raw_util <= 1.0 && obj.get("utilization").is_some() {
        raw_util * 100.0
    } else {
        raw_util
    };
    let used_percent = (pct_raw.clamp(0.0, 100.0) * 10.0).round() / 10.0;

    let resets_at_ms = parse_flexible_timestamp_ms(
        obj.get("resetsAt")
            .or_else(|| obj.get("resets_at"))
            .or_else(|| obj.get("resetAt")),
    );

    let (kind, label, window_duration_mins) = match raw_type {
        "five_hour" => (
            AgentUsageWindowKind::Session,
            "5 小时会话".to_owned(),
            Some(300),
        ),
        "seven_day" => (
            AgentUsageWindowKind::Weekly,
            "每周限额".to_owned(),
            Some(10_080),
        ),
        "overage" | "extra_usage" => (AgentUsageWindowKind::Monthly, "超额预算".to_owned(), None),
        other if other.starts_with("seven_day_") => {
            let model = other.trim_start_matches("seven_day_");
            (
                AgentUsageWindowKind::Weekly,
                format!("每周 · {model}"),
                Some(10_080),
            )
        }
        other => (AgentUsageWindowKind::Other, other.to_owned(), None),
    };

    let plan = obj
        .get("subscriptionType")
        .or_else(|| obj.get("subscription_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    Some((
        AgentUsageWindow {
            id: raw_type.to_owned(),
            kind,
            label,
            used_percent,
            resets_at_ms,
            window_duration_mins,
        },
        plan,
    ))
}

fn extract_claude_compact_tokens(metadata: Option<&Value>) -> (Option<u64>, Option<u64>) {
    let Some(obj) = metadata.and_then(Value::as_object) else {
        return (None, None);
    };
    let read_pos = |keys: &[&str]| -> Option<u64> {
        keys.iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_u64))
            .filter(|&v| v > 0)
    };
    (
        read_pos(&["pre_tokens", "preTokens"]),
        read_pos(&["post_tokens", "postTokens"]),
    )
}

fn extract_local_command_stdout(raw: &str) -> Option<String> {
    const OPEN: &str = "<local-command-stdout>";
    const CLOSE: &str = "</local-command-stdout>";
    let start = raw.find(OPEN)? + OPEN.len();
    let end = raw[start..].find(CLOSE)? + start;
    let body = raw[start..end].trim();
    (!body.is_empty()).then(|| body.to_owned())
}

fn parse_flexible_timestamp_ms(val: Option<&Value>) -> Option<i64> {
    let val = val?;
    if let Some(n) = val.as_i64() {
        if n <= 0 {
            return None;
        }
        // Distinguish seconds (~1e9) vs milliseconds (~1e12).
        return Some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    if let Some(f) = val.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        let n = f.round() as i64;
        return (n > 0).then_some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
            let ms = dt.timestamp_millis();
            return (ms > 0).then_some(ms);
        }
        if let Ok(n) = s.parse::<i64>()
            && n > 0
        {
            return Some(if n < 10_000_000_000 { n * 1000 } else { n });
        }
    }
    None
}

/// Returns `true` when `message` indicates that a resumed Claude native session no longer exists
/// on disk or is invalid, triggering Pigcode's single-retry 16k-token handoff (RFC 02 §5.1–§5.2).
#[must_use]
pub fn matches_session_not_found_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();

    const DIRECT_PATTERNS: &[&str] = &[
        "no conversation found",
        "no session found",
        "session not found",
        "conversation not found",
        "could not find session",
        "could not find conversation",
        "unable to find session",
        "unable to find conversation",
        "unknown session",
        "invalid session id",
        "invalid session_id",
        "session_not_found",
    ];
    if DIRECT_PATTERNS.iter().any(|pat| lower.contains(pat)) {
        return true;
    }

    let mentions_session = lower.contains("session") || lower.contains("conversation");
    let mentions_missing = lower.contains("not found")
        || lower.contains("does not exist")
        || lower.contains("no longer exists")
        || lower.contains("expired")
        || lower.contains("missing");
    mentions_session && mentions_missing
}

/// Checks whether an [`AgentError`] represents a missing Claude native session.
#[must_use]
pub fn is_claude_session_not_found_error(error: &AgentError) -> bool {
    match error {
        AgentError::SessionNotFound { .. } => true,
        AgentError::Protocol { message, .. }
        | AgentError::Process { message }
        | AgentError::Internal { message } => matches_session_not_found_message(message),
        _ => false,
    }
}

/// Classifies a Claude CLI error message into the most specific [`AgentError`] variant.
#[must_use]
pub fn classify_claude_error(
    message: &str,
    native_session_id: Option<String>,
    assistant_error_hint: Option<&str>,
) -> AgentError {
    if matches_session_not_found_message(message) {
        return AgentError::SessionNotFound {
            native_session_id,
            message: message.to_owned(),
        };
    }

    let lower = message.to_ascii_lowercase();
    let hint_lower = assistant_error_hint
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if lower.contains("interrupted") || lower.contains("aborted by user") {
        return AgentError::Interrupted {
            reason: message.to_owned(),
        };
    }

    if hint_lower.contains("authentication")
        || lower.contains("authentication_failed")
        || lower.contains("not logged in")
        || lower.contains("invalid api key")
        || lower.contains("please run `claude login`")
        || lower.contains("please run /login")
    {
        return AgentError::AuthRequired {
            message: message.to_owned(),
        };
    }

    AgentError::Protocol {
        code: None,
        message: message.to_owned(),
    }
}

/// Builds a concise single-line summary for common Claude Code tools (`Bash`, `Read`, `Edit`,
/// `Write`, `Grep`, `Glob`, etc.).
#[must_use]
pub fn summarize_tool_input(tool_name: &str, input: &Value) -> Option<String> {
    if let Some(desc) = input
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(desc.to_owned());
    }

    match tool_name {
        "Bash" => input
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        "Read" | "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => input
            .get("file_path")
            .or_else(|| input.get("notebook_path"))
            .or_else(|| input.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        "Grep" | "Glob" => input
            .get("pattern")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        "WebFetch" => input
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        "WebSearch" => input
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
        _ => None,
    }
}

/// Extracts [`PlanStep`] entries when Claude invokes the `TodoWrite` tool.
#[must_use]
pub fn extract_todo_plan_steps(input: &Value) -> Option<Vec<PlanStep>> {
    let todos = input.get("todos")?.as_array()?;
    let mut steps = Vec::with_capacity(todos.len());
    for item in todos {
        let title = item
            .get("content")
            .or_else(|| item.get("title"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let status = match item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
        {
            "in_progress" | "in-progress" => PlanStepStatus::InProgress,
            "completed" | "done" => PlanStepStatus::Completed,
            "skipped" | "cancelled" | "canceled" => PlanStepStatus::Skipped,
            _ => PlanStepStatus::Pending,
        };
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        steps.push(PlanStep {
            id,
            title: title.to_owned(),
            status,
        });
    }
    (!steps.is_empty()).then_some(steps)
}

fn is_subagent_tool(tool_name: &str) -> bool {
    SUBAGENT_TOOL_NAMES.contains(&tool_name)
}

fn extract_subagent_name(input: &Value) -> Option<String> {
    input
        .get("description")
        .or_else(|| input.get("subagent_type"))
        .or_else(|| input.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn flatten_tool_result_content(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_owned());
                } else if item
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("image"))
                {
                    let mime = item
                        .get("source")
                        .and_then(|src| src.get("media_type"))
                        .or_else(|| item.get("mimeType"))
                        .or_else(|| item.get("mime_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    let b64_len = item
                        .get("source")
                        .and_then(|src| src.get("data"))
                        .or_else(|| item.get("data"))
                        .and_then(Value::as_str)
                        .map_or(0, str::len);
                    let approx_kib = ((b64_len * 3) / 4).div_ceil(1024);
                    parts.push(format!("[image: {mime}, ~{approx_kib} KiB]"));
                } else if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_owned());
                }
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        other => serde_json::to_string(&strip_large_base64_fields(other)).ok(),
    }
}

pub(crate) fn strip_large_base64_fields(value: &Value) -> Value {
    match value {
        Value::String(s)
            if s.len() > 2048
                && s.starts_with("data:")
                && s[..s.len().min(128)].contains(";base64,") =>
        {
            let approx_kib = ((s.len() * 3) / 4).div_ceil(1024);
            Value::String(format!("[binary payload omitted, ~{approx_kib} KiB]"))
        }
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
                        || k.eq_ignore_ascii_case("dataUrl")
                        || ((k.eq_ignore_ascii_case("url") || k.eq_ignore_ascii_case("uri"))
                            && s.starts_with("data:")))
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

fn collect_result_error_message(res: &ResultMessage, assistant_error: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(text) = res
        .result
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parts.push(text.to_owned());
    }
    for err in &res.errors {
        if let Some(text) = extract_error_value_string(err)
            && !parts.contains(&text)
        {
            parts.push(text);
        }
    }
    if parts.is_empty()
        && let Some(hint) = assistant_error.map(str::trim).filter(|s| !s.is_empty())
    {
        parts.push(hint.to_owned());
    }
    if parts.is_empty() {
        let subtype = res.subtype.as_deref().unwrap_or("error_during_execution");
        format!("Claude Code CLI returned error result ({subtype})")
    } else {
        parts.join("; ")
    }
}

fn extract_error_value_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if trimmed.len() > 2048
                && trimmed.starts_with("data:")
                && trimmed[..trimmed.len().min(128)].contains(";base64,")
            {
                let approx_kib = ((trimmed.len() * 3) / 4).div_ceil(1024);
                return Some(format!("[binary payload omitted, ~{approx_kib} KiB]"));
            }
            Some(trimmed.to_owned())
        }
        Value::Object(map) => map
            .get("message")
            .or_else(|| map.get("error"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| serde_json::to_string(&strip_large_base64_fields(val)).ok()),
        Value::Null => None,
        other => serde_json::to_string(&strip_large_base64_fields(other)).ok(),
    }
}

fn non_empty_trimmed(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Serializes an outbound wire JSON value as a single NDJSON line ending with `\n`.
pub fn serialize_ndjson_line<T: Serialize>(value: &T) -> Result<String, AgentError> {
    let mut line = serde_json::to_string(value).map_err(|err| AgentError::Protocol {
        code: None,
        message: format!("failed to serialize Claude stream-json message: {err}"),
    })?;
    line.push('\n');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_streaming_dedups_last_text_and_groups_subagent_events() {
        let mut norm = StreamNormalizer::new(None);

        let init = parse_wire_message(
            r#"{"type":"system","subtype":"init","session_id":"sess-1","model":"claude-sonnet-4-5"}"#,
        )
        .expect("parse init");
        match norm.normalize_message(init) {
            NormalizedAction::Events(ev) => {
                assert_eq!(
                    ev,
                    vec![AgentEvent::SessionStarted {
                        native_session_id: "sess-1".to_owned(),
                        model_id: Some("claude-sonnet-4-5".to_owned()),
                    }]
                );
            }
            other => panic!("unexpected init action: {other:?}"),
        }

        // Subagent Task start
        let sub_start = parse_wire_message(
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_sub_1","name":"Task","input":{"description":"Inspect crate","prompt":"Check lib.rs"}}]}}"#,
        )
        .expect("parse subagent start");
        match norm.normalize_message(sub_start) {
            NormalizedAction::Events(ev) => {
                assert_eq!(
                    ev,
                    vec![AgentEvent::SubagentStarted {
                        tool_id: "toolu_sub_1".to_owned(),
                        name: Some("Inspect crate".to_owned()),
                        prompt: Some("Check lib.rs".to_owned()),
                    }]
                );
            }
            other => panic!("unexpected subagent action: {other:?}"),
        }

        // Nested delta preserves `parent_tool_use_id`
        let sub_delta = parse_wire_message(
            r#"{"type":"stream_event","parent_tool_use_id":"toolu_sub_1","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"sub chunk"}}}"#,
        )
        .expect("parse sub delta");
        match norm.normalize_message(sub_delta) {
            NormalizedAction::Events(ev) => {
                assert_eq!(
                    ev,
                    vec![AgentEvent::Delta {
                        kind: DeltaKind::Text,
                        delta: "sub chunk".to_owned(),
                        tool_id: None,
                        parent_tool_use_id: Some("toolu_sub_1".to_owned()),
                    }]
                );
            }
            other => panic!("unexpected sub delta action: {other:?}"),
        }

        // Assistant text followed by duplicate snapshot + result with same text -> emitted ONCE!
        let a1 = parse_wire_message(
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Final answer"}]}}"#,
        )
        .expect("parse a1");
        let a2 = parse_wire_message(
            r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"text","text":"Final answer"}]}}"#,
        )
        .expect("parse a2");
        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Final answer","session_id":"sess-1"}"#,
        )
        .expect("parse result");

        match norm.normalize_message(a1) {
            NormalizedAction::Events(ev) => {
                assert_eq!(
                    ev,
                    vec![AgentEvent::MessageAssistant {
                        text: "Final answer".to_owned(),
                        parent_tool_use_id: None,
                    }]
                );
            }
            other => panic!("unexpected a1: {other:?}"),
        }
        match norm.normalize_message(a2) {
            NormalizedAction::Events(ev) => assert_eq!(ev, vec![AgentEvent::Activity]),
            other => panic!("unexpected a2: {other:?}"),
        }
        match norm.normalize_message(res) {
            NormalizedAction::Completed { events, outcome } => {
                assert!(events.is_empty(), "result must not duplicate lastText");
                assert_eq!(outcome.native_session_id.as_deref(), Some("sess-1"));
                assert_eq!(outcome.final_text, None);
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn unknown_event_and_control_subtypes_degrade_safely() {
        let unknown_evt =
            parse_wire_message(r#"{"type":"future_custom_event","retry_after_ms":500}"#)
                .expect("unknown event parses");
        assert!(matches!(unknown_evt, ClaudeWireMessage::Unknown));

        // `rate_limit_event` without `rate_limit_info` degrades to Activity, while structured
        // `rate_limit_info` emits `AgentEvent::RateLimitObserved`.
        let mut norm = StreamNormalizer::new(None);
        let bare_rl = parse_wire_message(r#"{"type":"rate_limit_event","retry_after_ms":500}"#)
            .expect("bare rate_limit_event parses");
        assert!(matches!(
            norm.normalize_message(bare_rl),
            NormalizedAction::Events(ev) if ev == vec![AgentEvent::Activity]
        ));
        let full_rl = parse_wire_message(
            r#"{"type":"rate_limit_event","rate_limit_info":{"rateLimitType":"five_hour","utilization":0.425,"resetsAt":1760018000}}"#,
        )
        .expect("structured rate_limit_event parses");
        match norm.normalize_message(full_rl) {
            NormalizedAction::Events(ev) => {
                assert_eq!(ev.len(), 1);
                match &ev[0] {
                    AgentEvent::RateLimitObserved { window, .. } => {
                        assert_eq!(window.id, "five_hour");
                        assert_eq!(window.kind, AgentUsageWindowKind::Session);
                        assert_eq!(window.used_percent, 42.5);
                        assert_eq!(window.resets_at_ms, Some(1_760_018_000_000));
                    }
                    other => panic!("expected RateLimitObserved, got {other:?}"),
                }
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // `result` frame extracts token counts & total_cost_usd into TurnOutcome.usage.
        let res_msg = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"s1","total_cost_usd":0.125,"usage":{"input_tokens":1000,"output_tokens":250,"cache_read_input_tokens":400,"cache_creation_input_tokens":100},"modelUsage":{"claude-sonnet-4-5":{}}}"#,
        )
        .expect("result with usage parses");
        match norm.normalize_message(res_msg) {
            NormalizedAction::Completed { outcome, .. } => {
                let usage = outcome.usage.expect("usage extracted");
                assert_eq!(usage.input_tokens, 1000);
                assert_eq!(usage.output_tokens, 250);
                assert_eq!(usage.cached_input_tokens, 500);
                assert_eq!(usage.cost_usd, Some(0.125));
                assert_eq!(usage.model_id.as_deref(), Some("claude-sonnet-4-5"));
            }
            other => panic!("expected Completed, got {other:?}"),
        }

        let unknown_ctrl = parse_wire_message(
            r#"{"type":"control_request","request_id":"r-99","request":{"subtype":"future_hook","payload":123}}"#,
        )
        .expect("unknown control request parses");
        assert!(matches!(
            unknown_ctrl,
            ClaudeWireMessage::ControlRequest(InboundControlRequest {
                request: InboundControlRequestPayload::Unknown,
                ..
            })
        ));
        assert_eq!(parse_flexible_timestamp_ms(Some(&json!(0.1))), None);
        assert_eq!(parse_flexible_timestamp_ms(Some(&json!(0.0))), None);
        assert_eq!(
            parse_flexible_timestamp_ms(Some(&json!(1_770_000_000.0))),
            Some(1_770_000_000_000)
        );
    }

    #[test]
    fn detects_claude_session_not_found_diagnostics() {
        assert!(matches_session_not_found_message(
            "Error: No conversation found with session ID: 1234-5678"
        ));
        assert!(matches_session_not_found_message(
            "Session not found: sess_abc"
        ));
        assert!(!matches_session_not_found_message(
            "Rate limit exceeded, retry later"
        ));
    }

    #[test]
    fn cache_deadline_requires_a_write_with_a_known_lifetime() {
        let now = 1_000_000;
        assert_eq!(
            cache_expiry(&json!({"cache_read_input_tokens":410000}), now),
            None
        );
        assert_eq!(
            cache_expiry(
                &json!({"cache_creation":{"ephemeral_5m_input_tokens":16}}),
                now
            ),
            Some(now + 300000)
        );
        assert_eq!(
            cache_expiry(
                &json!({"cache_creation":{"ephemeral_1h_input_tokens":1,"ephemeral_5m_input_tokens":120}}),
                now
            ),
            Some(now + 3600000)
        );
    }

    #[test]
    fn tracks_main_thread_assistant_context_usage_and_ignores_subagent_usage() {
        let mut norm = StreamNormalizer::new(Some("sess-ctx".to_owned()));

        // First main-thread assistant message reports current single-request context occupancy.
        let asst1 = parse_wire_message(
            r#"{"type":"assistant","session_id":"sess-ctx","message":{"id":"m1","model":"claude-sonnet-4-6","content":[{"type":"text","text":"step 1"}],"usage":{"input_tokens":1200,"cache_read_input_tokens":38000,"cache_creation_input_tokens":800,"output_tokens":300}}}"#,
        )
        .expect("parse assistant 1");
        match norm.normalize_message(asst1) {
            NormalizedAction::Events(ev) => {
                let ctx = ev
                    .iter()
                    .find_map(|e| match e {
                        AgentEvent::ContextUsageUpdated(u) => Some(u),
                        _ => None,
                    })
                    .expect("main-thread assistant must emit ContextUsageUpdated");
                assert_eq!(ctx.context_used_tokens, Some(40_000));
                assert_eq!(ctx.last_input_tokens, Some(1200));
                assert_eq!(ctx.last_cache_read_tokens, Some(38_000));
                assert_eq!(ctx.last_cache_creation_tokens, Some(800));
                assert_eq!(ctx.last_output_tokens, Some(300));
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // Subagent assistant message must NOT overwrite parent thread context occupancy.
        let sub = parse_wire_message(
            r#"{"type":"assistant","session_id":"sess-ctx","parent_tool_use_id":"toolu_sub_1","message":{"id":"m2","model":"claude-haiku-4-5","content":[{"type":"text","text":"sub"}],"usage":{"input_tokens":100,"cache_read_input_tokens":500,"output_tokens":50}}}"#,
        )
        .expect("parse subagent assistant");
        match norm.normalize_message(sub) {
            NormalizedAction::Events(ev) => {
                assert!(
                    !ev.iter()
                        .any(|e| matches!(e, AgentEvent::ContextUsageUpdated(_))),
                    "subagent assistant must not emit main-thread ContextUsageUpdated"
                );
            }
            other => panic!("unexpected action: {other:?}"),
        }

        // Terminal result has cumulative multi-turn usage (3x bigger) + modelUsage.contextWindow.
        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-ctx","total_cost_usd":0.042,"usage":{"input_tokens":3600,"output_tokens":950,"cache_read_input_tokens":114000,"cache_creation_input_tokens":2400},"modelUsage":{"claude-sonnet-4-6":{"contextWindow":200000}}}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Completed { outcome, .. } => {
                let usage = outcome.usage.expect("result usage");
                assert_eq!(usage.input_tokens, 3600);
                assert_eq!(usage.cached_input_tokens, 116_400);
                assert_eq!(usage.context_used_tokens, Some(40_000));
                assert_eq!(usage.context_window, Some(200_000));
                assert_eq!(usage.last_input_tokens, Some(1200));
                assert_eq!(usage.last_cache_read_tokens, Some(38_000));
                assert_eq!(usage.last_cache_creation_tokens, Some(800));
                assert_eq!(usage.last_output_tokens, Some(300));
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn compact_turn_absorbs_hidden_frames_and_emits_context_compacted_on_boundary() {
        let mut norm = StreamNormalizer::new_compact(Some("sess-c1".into()));

        // Streaming delta & hidden assistant/user frames must be absorbed (no MessageAssistant/Delta).
        let stream_msg = parse_wire_message(
            r#"{"type":"stream_event","session_id":"sess-c1","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hidden summary"}}}"#,
        )
        .expect("parse stream_event");
        match norm.normalize_message(stream_msg) {
            NormalizedAction::Events(ev) => {
                assert!(ev.iter().all(|e| matches!(e, AgentEvent::Activity)));
            }
            other => panic!("expected Activity, got {other:?}"),
        }

        let hidden_asst = parse_wire_message(
            r#"{"type":"assistant","session_id":"sess-c1","message":{"id":"m1","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Summary..."}],"usage":{"input_tokens":80000,"output_tokens":1200}}}"#,
        )
        .expect("parse hidden assistant");
        match norm.normalize_message(hidden_asst) {
            NormalizedAction::Events(ev) => {
                assert!(ev.iter().all(|e| matches!(e, AgentEvent::Activity)));
            }
            other => panic!("expected Activity, got {other:?}"),
        }

        // Root `compact_boundary` emits `AgentEvent::ContextCompacted` with exact pre/post tokens.
        let boundary = parse_wire_message(
            r#"{"type":"system","subtype":"compact_boundary","session_id":"sess-c1","compact_metadata":{"trigger":"manual","pre_tokens":82400,"post_tokens":11800}}"#,
        )
        .expect("parse compact_boundary");
        match norm.normalize_message(boundary) {
            NormalizedAction::Events(ev) => {
                assert!(ev.iter().any(|e| matches!(
                    e,
                    AgentEvent::ContextCompacted {
                        pre_tokens: Some(82_400),
                        post_tokens: Some(11_800),
                        usage_fresh: true,
                        ..
                    }
                )));
            }
            other => panic!("expected ContextCompacted, got {other:?}"),
        }

        // Terminal result succeeds with `usage: None` so summarization spend does not clobber context.
        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-c1","result":"","usage":{"input_tokens":82400,"output_tokens":1200}}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Completed { events, outcome } => {
                assert!(events.is_empty());
                assert!(outcome.usage.is_none());
                assert_eq!(outcome.native_session_id.as_deref(), Some("sess-c1"));
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[test]
    fn compact_turn_without_boundary_warns_instead_of_faking_compaction() {
        let mut norm = StreamNormalizer::new_compact(Some("sess-c2".into()));

        let user_echo = parse_wire_message(
            r#"{"type":"user","session_id":"sess-c2","message":{"role":"user","content":"<local-command-stdout>Nothing to compact yet</local-command-stdout>"}}"#,
        )
        .expect("parse user stdout");
        let _ = norm.normalize_message(user_echo);

        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-c2","result":""}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Completed { events, outcome } => {
                assert_eq!(outcome.stop_reason.as_deref(), Some("compact_skipped"));
                assert!(outcome.usage.is_none());
                assert!(events.iter().any(|e| matches!(
                    e,
                    AgentEvent::Notice {
                        key: Some(k),
                        message,
                        level: Some(NoticeLevel::Warning),
                    } if k == "context-compact-skipped" && message.contains("Nothing to compact yet")
                )));
            }
            other => panic!("expected Completed with skip warning, got {other:?}"),
        }
    }

    #[test]
    fn compact_turn_failed_result_returns_error() {
        let mut norm = StreamNormalizer::new_compact(Some("sess-c3".into()));
        let status_fail = parse_wire_message(
            r#"{"type":"system","subtype":"status","session_id":"sess-c3","compact_result":"failed","compact_error":"prompt too short"}"#,
        )
        .expect("parse status fail");
        let _ = norm.normalize_message(status_fail);

        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-c3","result":""}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Failed { error, .. } => {
                assert!(error.to_string().contains("prompt too short"));
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn normal_turn_observes_passive_auto_compaction_boundary() {
        let mut norm = StreamNormalizer::new(Some("sess-auto".into()));
        let boundary = parse_wire_message(
            r#"{"type":"system","subtype":"compact_boundary","session_id":"sess-auto","compactMetadata":{"trigger":"auto","preTokens":160000,"postTokens":24000}}"#,
        )
        .expect("parse auto compact_boundary");
        match norm.normalize_message(boundary) {
            NormalizedAction::Events(ev) => {
                assert!(ev.iter().any(|e| matches!(
                    e,
                    AgentEvent::ContextCompacted {
                        pre_tokens: Some(160_000),
                        post_tokens: Some(24_000),
                        usage_fresh: true,
                        ..
                    }
                )));
            }
            other => panic!("expected ContextCompacted, got {other:?}"),
        }
    }

    #[test]
    fn stream_event_message_start_and_delta_preserve_single_request_context_on_multi_call_turn() {
        let mut norm = StreamNormalizer::new(Some("sess-stream-usage".into()));

        // Call 1 (via stream_event, proxy omits usage on assistant frame).
        let start1 = parse_wire_message(
            r#"{"type":"stream_event","session_id":"sess-stream-usage","event":{"type":"message_start","message":{"id":"msg_1","model":"deepseek-v4.1-flash","usage":{"input_tokens":12000,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":1}}}}"#,
        )
        .expect("parse start1");
        let _ = norm.normalize_message(start1);
        let stop1 = parse_wire_message(
            r#"{"type":"stream_event","session_id":"sess-stream-usage","event":{"type":"message_stop"}}"#,
        )
        .expect("parse stop1");
        let _ = norm.normalize_message(stop1);

        // Call 22 (final call): message_start carries prompt=0 (proxy style), message_delta carries
        // real last-request context (749 fresh + 59648 cache_read = 60397) + 676 output.
        let start2 = parse_wire_message(
            r#"{"type":"stream_event","session_id":"sess-stream-usage","event":{"type":"message_start","message":{"id":"msg_22","model":"deepseek-v4.1-flash","usage":{"input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0}}}}"#,
        )
        .expect("parse start2");
        let _ = norm.normalize_message(start2);
        let delta2 = parse_wire_message(
            r#"{"type":"stream_event","session_id":"sess-stream-usage","event":{"type":"message_delta","usage":{"input_tokens":749,"cache_read_input_tokens":59648,"output_tokens":676}}}"#,
        )
        .expect("parse delta2");
        match norm.normalize_message(delta2) {
            NormalizedAction::Events(ev) => {
                assert!(ev.iter().any(|e| matches!(
                    e,
                    AgentEvent::ContextUsageUpdated(stats)
                        if stats.context_used_tokens == Some(60_397)
                            && stats.last_input_tokens == Some(749)
                            && stats.last_cache_read_tokens == Some(59_648)
                            && stats.last_output_tokens == Some(676)
                )));
            }
            other => panic!("expected ContextUsageUpdated from message_delta, got {other:?}"),
        }

        // Assistant frame omits usage (or carries output-only usage) — must NOT clobber 60397!
        let asst = parse_wire_message(
            r#"{"type":"assistant","session_id":"sess-stream-usage","message":{"id":"msg_22","model":"deepseek-v4.1-flash","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":0,"output_tokens":680}}}"#,
        )
        .expect("parse asst");
        let _ = norm.normalize_message(asst);

        // Final result carries 22-call cumulative totals (1.01M). Context MUST remain 60,397!
        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-stream-usage","num_turns":22,"total_cost_usd":1.01,"usage":{"input_tokens":80152,"cache_read_input_tokens":926976,"cache_creation_input_tokens":0,"output_tokens":6017},"modelUsage":{"deepseek-v4.1-flash":{"contextWindow":1000000}}}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Completed { outcome, .. } => {
                let usage = outcome.usage.expect("turn usage");
                assert_eq!(usage.context_used_tokens, Some(60_397));
                assert_eq!(usage.last_input_tokens, Some(749));
                assert_eq!(usage.last_cache_read_tokens, Some(59_648));
                assert_eq!(usage.last_cache_creation_tokens, Some(0));
                assert_eq!(usage.last_output_tokens, Some(680));
                assert_eq!(usage.context_window, Some(1_000_000));
                // Cumulative billing totals still preserved verbatim!
                assert_eq!(usage.input_tokens, 80_152);
                assert_eq!(usage.cached_input_tokens, 926_976);
                assert_eq!(usage.output_tokens, 6_017);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[test]
    fn multi_turn_result_without_per_call_usage_never_overcounts_context_window() {
        let mut norm = StreamNormalizer::new(Some("sess-no-local-jsonl-999999".into()));
        let res = parse_wire_message(
            r#"{"type":"result","subtype":"success","session_id":"sess-no-local-jsonl-999999","num_turns":22,"total_cost_usd":1.01,"usage":{"input_tokens":80152,"cache_read_input_tokens":926976,"output_tokens":6017},"modelUsage":{"deepseek-v4.1-flash":{"contextWindow":1000000}}}"#,
        )
        .expect("parse result");
        match norm.normalize_message(res) {
            NormalizedAction::Completed { outcome, .. } => {
                let usage = outcome.usage.expect("turn usage");
                // Must NOT fabricate single-request context from 22-call cumulative sum!
                assert_eq!(usage.context_used_tokens, None);
                assert_eq!(usage.last_input_tokens, None);
                assert_eq!(usage.last_cache_read_tokens, None);
                // Cumulative totals still tracked accurately.
                assert_eq!(usage.input_tokens, 80_152);
                assert_eq!(usage.cached_input_tokens, 926_976);
                assert_eq!(usage.output_tokens, 6_017);
            }
            other => panic!("expected Completed, got {other:?}"),
        }
    }

    #[test]
    fn read_last_claude_session_context_usage_skips_sidechain_and_synthetic() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let proj = tmp.path().join("projects").join("-tmp-demo");
        std::fs::create_dir_all(&proj).expect("mkdir");
        let jsonl = proj.join("sess-heal-1.jsonl");
        let content = concat!(
            r#"{"type":"assistant","isSidechain":false,"message":{"model":"deepseek-v4.1-flash","usage":{"input_tokens":1000,"cache_read_input_tokens":10000,"output_tokens":100}}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":false,"message":{"model":"deepseek-v4.1-flash","usage":{"input_tokens":749,"cache_read_input_tokens":59648,"cache_creation_input_tokens":0,"output_tokens":676}}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"model":"deepseek-v4.1-flash","usage":{"input_tokens":500,"cache_read_input_tokens":1000,"output_tokens":50}}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":false,"message":{"model":"<synthetic>","usage":{"input_tokens":1,"cache_read_input_tokens":0,"output_tokens":1}}}"#,
            "\n",
        );
        std::fs::write(&jsonl, content).expect("write jsonl");

        let recovered = read_last_claude_session_context_usage_in_dirs(
            "sess-heal-1",
            &[tmp.path().to_path_buf()],
        )
        .expect("recovered context usage");
        assert_eq!(recovered.context_used_tokens, Some(60_397));
        assert_eq!(recovered.last_input_tokens, Some(749));
        assert_eq!(recovered.last_cache_read_tokens, Some(59_648));
        assert_eq!(recovered.last_cache_creation_tokens, Some(0));
        assert_eq!(recovered.last_output_tokens, Some(676));
    }
}
