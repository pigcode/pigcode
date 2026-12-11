//! Built-in tight Bot MCP tools registered on the Host loopback [`McpBridge`] and guarded by
//! a CI context byte-budget ceiling (`<= 8,192` bytes across all 10 tool schemas).

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use pigcode_protocol::{
    BotId, BotItemId, BotItemQuestion, BotItemStatus, BotMemoryMode, BotPermissionLevel,
    BotRoutineId, BotRoutineMissedPolicy, BotRoutineSessionMode, BotRoutineTriggerKind,
    BotTaskCreateParams, ErrorCode, InitiatorKind, ProjectId, RunId, ThreadId,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::agents::adapter::BoxFuture;
use crate::agents::mcp_bridge::{
    McpBridgeError, McpBridgeHandle, McpToolDescriptor, McpToolHandler, McpToolOutput,
    ToolCallContext,
};
use crate::storage::{
    BotItemPatch, BotRecord, MAX_BOT_HISTORY_SCAN_ROWS, NewBotAuditEvent, NewBotItem,
    UpsertBotRoutine,
};

use super::BotError;
use super::cron::{
    MAX_ENABLED_ROUTINES_PER_BOT, MAX_ROUTINE_INTERVAL_SECS, MIN_BOT_ROUTINE_INTERVAL_SECS,
    compute_next_run, validate_routine_schedule,
};
use super::home::{BotHome, MAX_MEMORY_SEARCH_HITS, validate_topic_slug};
use super::service::{BotItemAskParams, BotService};

/// Maximum permitted count of built-in Bot MCP tools registered on the Host bridge.
pub const MAX_BOT_MCP_TOOL_COUNT: usize = 10;

/// Maximum total serialized UTF-8 byte length permitted across all built-in Bot MCP tool
/// descriptors (`tools/list` CI context budget guard).
pub const MAX_BOT_MCP_SCHEMA_BYTES: usize = 8192;

/// Canonical ordered list of all 10 built-in Bot MCP tool names.
pub const BUILTIN_BOT_TOOL_NAMES: &[&str] = &[
    "bot_task_start",
    "bot_task_message",
    "bot_task_close",
    "bot_item_upsert",
    "bot_item_ask",
    "bot_history_search",
    "bot_memory_search",
    "bot_memory_propose",
    "bot_routine_manage",
    "bot_quiet_finish",
];

const DEFAULT_HISTORY_SEARCH_LIMIT: u32 = 20;
const MAX_HISTORY_SEARCH_LIMIT: u32 = 50;
const MAX_HISTORY_SIDE_THREADS: usize = 8;
const MAX_HISTORY_SNIPPET_CHARS: usize = 240;
const DEFAULT_MEMORY_SEARCH_LIMIT: u32 = 10;
const DEFAULT_ROUTINE_RECENT_RUNS_LIMIT: u32 = 10;

const MAX_TITLE_OR_NAME_CHARS: usize = 256;
const MAX_PROMPT_OR_DESC_CHARS: usize = 16_384;
const MAX_NOTE_OR_REASON_CHARS: usize = 1_024;
const MAX_ASK_OPTIONS: usize = 16;
const MAX_ASK_OPTION_CHARS: usize = 256;
const MAX_MEMORY_TEXT_CHARS: usize = 2_048;
const MAX_SEARCH_QUERY_CHARS: usize = 512;
const MAX_SEARCH_QUERY_TOKENS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BotToolKind {
    TaskStart,
    TaskMessage,
    TaskClose,
    ItemUpsert,
    ItemAsk,
    HistorySearch,
    MemorySearch,
    MemoryPropose,
    RoutineManage,
    QuietFinish,
}

impl BotToolKind {
    const ALL: [Self; MAX_BOT_MCP_TOOL_COUNT] = [
        Self::TaskStart,
        Self::TaskMessage,
        Self::TaskClose,
        Self::ItemUpsert,
        Self::ItemAsk,
        Self::HistorySearch,
        Self::MemorySearch,
        Self::MemoryPropose,
        Self::RoutineManage,
        Self::QuietFinish,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::TaskStart => "bot_task_start",
            Self::TaskMessage => "bot_task_message",
            Self::TaskClose => "bot_task_close",
            Self::ItemUpsert => "bot_item_upsert",
            Self::ItemAsk => "bot_item_ask",
            Self::HistorySearch => "bot_history_search",
            Self::MemorySearch => "bot_memory_search",
            Self::MemoryPropose => "bot_memory_propose",
            Self::RoutineManage => "bot_routine_manage",
            Self::QuietFinish => "bot_quiet_finish",
        }
    }

    fn descriptor(self) -> McpToolDescriptor {
        let (description, input_schema) = match self {
            Self::TaskStart => (
                "Start a parallel side task thread for this Bot.",
                json!({
                    "type": "object",
                    "properties": {
                        "title": { "type": "string" },
                        "prompt": { "type": "string" },
                        "projectId": { "type": "string" },
                        "useWorktree": { "type": "boolean" }
                    },
                    "required": ["title", "prompt"]
                }),
            ),
            Self::TaskMessage => (
                "Send a follow-up prompt to one of this Bot's threads.",
                json!({
                    "type": "object",
                    "properties": {
                        "threadId": { "type": "string" },
                        "prompt": { "type": "string" }
                    },
                    "required": ["threadId", "prompt"]
                }),
            ),
            Self::TaskClose => (
                "Archive a Bot side task thread (cannot close bot home).",
                json!({
                    "type": "object",
                    "properties": {
                        "threadId": { "type": "string" },
                        "closeNote": { "type": "string" }
                    },
                    "required": ["threadId"]
                }),
            ),
            Self::ItemUpsert => (
                "Create or update a tracked Bot work item (use bot_item_ask for needs-you).",
                json!({
                    "type": "object",
                    "properties": {
                        "itemId": { "type": "string" },
                        "title": { "type": "string" },
                        "status": {
                            "type": "string",
                            "enum": ["planned", "working", "waiting", "done", "canceled"]
                        },
                        "description": { "type": "string" },
                        "waitReason": { "type": "string" },
                        "closeNote": { "type": "string" },
                        "expectedVersion": { "type": "integer", "minimum": 1 }
                    }
                }),
            ),
            Self::ItemAsk => (
                "Ask the owner a structured decision question (sets work item to needs-you).",
                json!({
                    "type": "object",
                    "properties": {
                        "itemId": { "type": "string" },
                        "title": { "type": "string" },
                        "prompt": { "type": "string" },
                        "options": { "type": "array", "items": { "type": "string" } },
                        "recommendedIndex": { "type": "integer", "minimum": 0 },
                        "allowFreeText": { "type": "boolean" },
                        "description": { "type": "string" },
                        "expectedVersion": { "type": "integer", "minimum": 1 }
                    },
                    "required": ["title", "prompt"]
                }),
            ),
            Self::HistorySearch => (
                "Search messages in this Bot's home and up to 8 recent side threads.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_HISTORY_SEARCH_LIMIT }
                    }
                }),
            ),
            Self::MemorySearch => (
                "Search this Bot's MEMORY.md, topical memory, and journal files.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": MAX_MEMORY_SEARCH_HITS }
                    },
                    "required": ["query"]
                }),
            ),
            Self::MemoryPropose => (
                "Propose or apply an add/remove/replace Bot memory update or a SKILL.md draft.",
                json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["add", "remove", "replace", "skill"] },
                        "text": { "type": "string" },
                        "oldText": { "type": "string" },
                        "topic": { "type": "string" },
                        "skillSlug": { "type": "string" },
                        "description": { "type": "string" }
                    },
                    "required": ["text"]
                }),
            ),
            Self::RoutineManage => (
                "List, create (>=15m cadence), pause, or resume Routines for this Bot.",
                json!({
                    "type": "object",
                    "properties": {
                        "action": { "type": "string", "enum": ["list", "create", "pause", "resume"] },
                        "routineId": { "type": "string" },
                        "name": { "type": "string" },
                        "triggerKind": { "type": "string", "enum": ["cron", "interval", "once"] },
                        "scheduleSpec": { "type": "string" },
                        "timezone": { "type": "string" },
                        "prompt": { "type": "string" },
                        "precheckCmd": { "type": "string" },
                        "sessionMode": { "type": "string", "enum": ["isolated", "reuse-side-thread", "bot-home"] },
                        "targetProjectId": { "type": "string" },
                        "missedRunPolicy": { "type": "string", "enum": ["skip", "run-once-within-grace"] }
                    },
                    "required": ["action"]
                }),
            ),
            Self::QuietFinish => (
                "Mark the current Bot run as quiet so no completion notification is sent.",
                json!({
                    "type": "object",
                    "properties": {
                        "summary": { "type": "string" }
                    }
                }),
            ),
        };

        McpToolDescriptor {
            name: self.name().to_owned(),
            description: description.to_owned(),
            input_schema,
        }
    }
}

/// Returns the canonical [`McpToolDescriptor`] list for all 10 built-in Bot MCP tools.
#[must_use]
pub fn builtin_bot_tool_descriptors() -> Vec<McpToolDescriptor> {
    BotToolKind::ALL
        .into_iter()
        .map(BotToolKind::descriptor)
        .collect()
}

/// Registers all 10 built-in Bot MCP tool handlers on `mcp` backed by `service`.
pub fn register_builtin_bot_tools(mcp: &McpBridgeHandle, service: BotService) {
    for kind in BotToolKind::ALL {
        mcp.register_tool(Arc::new(BotMcpToolHandler {
            kind,
            service: service.clone(),
        }));
    }
}

/// Unregisters all 10 built-in Bot MCP tools from `mcp` by name.
pub fn unregister_builtin_bot_tools(mcp: &McpBridgeHandle) {
    for &name in BUILTIN_BOT_TOOL_NAMES {
        let _ = mcp.unregister_tool(name);
    }
}

struct VerifiedBotCallContext {
    bot_id: BotId,
    thread_id: ThreadId,
    run_id: RunId,
    initiator: InitiatorKind,
    initiator_kind_str: String,
    root_run_id: Option<RunId>,
    handoff_depth: u8,
}

struct BotMcpToolHandler {
    kind: BotToolKind,
    service: BotService,
}

impl McpToolHandler for BotMcpToolHandler {
    fn effect(&self) -> crate::agents::McpToolEffect {
        crate::agents::McpToolEffect::HostManaged
    }

    fn descriptor(&self) -> McpToolDescriptor {
        self.kind.descriptor()
    }

    fn call<'a>(
        &'a self,
        _arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async {
            Ok(McpToolOutput::error(
                "[FORBIDDEN] bot tools require an active Bot session context",
            ))
        })
    }

    fn call_with_context<'a>(
        &'a self,
        ctx: &'a ToolCallContext,
        arguments: Value,
    ) -> BoxFuture<'a, Result<McpToolOutput, McpBridgeError>> {
        Box::pin(async move {
            let vctx = match verify_session_context(ctx) {
                Ok(v) => v,
                Err(msg) => return Ok(McpToolOutput::error(msg)),
            };
            let args = match normalize_arguments_object(arguments) {
                Ok(map) => map,
                Err(msg) => return Ok(McpToolOutput::error(msg)),
            };

            let outcome = match self.kind {
                BotToolKind::TaskStart => handle_task_start(&self.service, &vctx, &args).await,
                BotToolKind::TaskMessage => handle_task_message(&self.service, &vctx, &args).await,
                BotToolKind::TaskClose => handle_task_close(&self.service, &vctx, &args).await,
                BotToolKind::ItemUpsert => handle_item_upsert(&self.service, &vctx, &args).await,
                BotToolKind::ItemAsk => handle_item_ask(&self.service, &vctx, &args).await,
                BotToolKind::HistorySearch => {
                    handle_history_search(&self.service, &vctx, &args).await
                }
                BotToolKind::MemorySearch => {
                    handle_memory_search(&self.service, &vctx, &args).await
                }
                BotToolKind::MemoryPropose => {
                    handle_memory_propose(&self.service, &vctx, &args).await
                }
                BotToolKind::RoutineManage => {
                    handle_routine_manage(&self.service, &vctx, &args).await
                }
                BotToolKind::QuietFinish => handle_quiet_finish(&self.service, &vctx, &args),
            };

            match outcome {
                Ok(output) => Ok(output),
                Err(err) => Ok(bot_error_output(err)),
            }
        })
    }
}

fn verify_session_context(ctx: &ToolCallContext) -> Result<VerifiedBotCallContext, String> {
    if ctx.cancel.is_cancelled() {
        return Err("[CONFLICT] bot run was cancelled".to_owned());
    }
    let Some(bot_id_raw) = ctx
        .bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err("[FORBIDDEN] bot tools can only be called from a Bot run".to_owned());
    };
    let initiator = parse_initiator_kind(&ctx.initiator_kind).ok_or_else(|| {
        format!(
            "[FORBIDDEN] unrecognized initiator_kind `{}` in Bot session context",
            ctx.initiator_kind
        )
    })?;

    Ok(VerifiedBotCallContext {
        bot_id: BotId(bot_id_raw.to_owned()),
        thread_id: ctx.thread_id.clone(),
        run_id: ctx.run_id.clone(),
        initiator,
        initiator_kind_str: ctx.initiator_kind.clone(),
        root_run_id: ctx.root_run_id.clone(),
        handoff_depth: ctx.handoff_depth,
    })
}

fn parse_initiator_kind(raw: &str) -> Option<InitiatorKind> {
    match raw {
        "person" => Some(InitiatorKind::Person),
        "routine" => Some(InitiatorKind::Routine),
        "channel" => Some(InitiatorKind::Channel),
        "handoff" => Some(InitiatorKind::Handoff),
        "system" => Some(InitiatorKind::System),
        _ => None,
    }
}

fn normalize_arguments_object(arguments: Value) -> Result<Map<String, Value>, String> {
    match arguments {
        Value::Object(map) => Ok(map),
        Value::Null => Ok(Map::new()),
        _ => Err("[INVALID_PARAMS] tool arguments must be a JSON object".to_owned()),
    }
}

fn bot_error_output(err: BotError) -> McpToolOutput {
    McpToolOutput::error(format!("[{}] {err}", error_code_str(err.to_error_code())))
}

const fn error_code_str(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::InvalidParams => "INVALID_PARAMS",
        ErrorCode::MethodNotFound => "METHOD_NOT_FOUND",
        ErrorCode::Forbidden => "FORBIDDEN",
        ErrorCode::NotFound => "NOT_FOUND",
        ErrorCode::Conflict => "CONFLICT",
        ErrorCode::PayloadTooLarge => "PAYLOAD_TOO_LARGE",
        ErrorCode::InternalError => "INTERNAL_ERROR",
        ErrorCode::DeviceRevoked => "DEVICE_REVOKED",
        ErrorCode::CommandIdConflict => "COMMAND_ID_CONFLICT",
        ErrorCode::ThreadBusy => "THREAD_BUSY",
        ErrorCode::RunQueueFull => "RUN_QUEUE_FULL",
        ErrorCode::AgentUnavailable => "AGENT_UNAVAILABLE",
        ErrorCode::GitInvalidBranchName => "GIT_INVALID_BRANCH_NAME",
        ErrorCode::WorktreeFailed => "WORKTREE_FAILED",
        ErrorCode::Unknown => "UNKNOWN",
    }
}

fn json_ok<T: Serialize>(payload: &T) -> Result<McpToolOutput, BotError> {
    let text = serde_json::to_string(payload).map_err(|err| {
        BotError::InvalidInput(format!("failed to serialize tool response: {err}"))
    })?;
    Ok(McpToolOutput::ok(text))
}

// ---------------------------------------------------------------------------
// Argument Parsing & Bounds Helpers
// ---------------------------------------------------------------------------

fn check_max_chars(value: &str, field: &str, max_chars: usize) -> Result<(), BotError> {
    let len = value.chars().count();
    if len > max_chars {
        return Err(BotError::InvalidInput(format!(
            "parameter `{field}` length {len} exceeds maximum {max_chars} characters"
        )));
    }
    Ok(())
}

fn req_non_empty_string_bounded(
    args: &Map<String, Value>,
    field: &str,
    max_chars: usize,
) -> Result<String, BotError> {
    let val = args
        .get(field)
        .ok_or_else(|| BotError::InvalidInput(format!("missing required parameter `{field}`")))?;
    let raw = val
        .as_str()
        .ok_or_else(|| BotError::InvalidInput(format!("parameter `{field}` must be a string")))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotError::InvalidInput(format!(
            "parameter `{field}` must not be empty"
        )));
    }
    check_max_chars(trimmed, field, max_chars)?;
    Ok(trimmed.to_owned())
}

fn req_non_empty_string(args: &Map<String, Value>, field: &str) -> Result<String, BotError> {
    req_non_empty_string_bounded(args, field, MAX_PROMPT_OR_DESC_CHARS)
}

/// Parses an optional ID, slug, or enum string where ONLY absent / `null` maps to `None` and
/// explicit empty/whitespace strings (`""`, `"   "`) are rejected with `InvalidInput`.
fn opt_strict_non_empty_string(
    args: &Map<String, Value>,
    field: &str,
) -> Result<Option<String>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(BotError::InvalidInput(format!(
                    "parameter `{field}` must not be empty when provided"
                )));
            }
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be a string"
        ))),
    }
}

fn opt_strict_non_empty_string_bounded(
    args: &Map<String, Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, BotError> {
    let value = opt_strict_non_empty_string(args, field)?;
    if let Some(ref s) = value {
        check_max_chars(s, field, max_chars)?;
    }
    Ok(value)
}

/// Parses an optional free-text string where empty/whitespace strings normalize to `None`.
fn opt_trimmed_string_bounded(
    args: &Map<String, Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            check_max_chars(trimmed, field, max_chars)?;
            Ok(Some(trimmed.to_owned()))
        }
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be a string"
        ))),
    }
}

fn opt_string_preserve_empty_bounded(
    args: &Map<String, Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<String>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            check_max_chars(s, field, max_chars)?;
            Ok(Some(s.clone()))
        }
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be a string"
        ))),
    }
}

fn opt_nullable_trimmed_string_bounded(
    args: &Map<String, Value>,
    field: &str,
    max_chars: usize,
) -> Result<Option<Option<String>>, BotError> {
    match args.get(field) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Some(None))
            } else {
                check_max_chars(trimmed, field, max_chars)?;
                Ok(Some(Some(trimmed.to_owned())))
            }
        }
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be a string or null"
        ))),
    }
}

fn opt_bool(args: &Map<String, Value>, field: &str) -> Result<Option<bool>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be a boolean"
        ))),
    }
}

fn opt_u64(args: &Map<String, Value>, field: &str) -> Result<Option<u64>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_u64().map(Some).ok_or_else(|| {
            BotError::InvalidInput(format!(
                "parameter `{field}` must be a non-negative integer"
            ))
        }),
    }
}

fn opt_positive_u64(args: &Map<String, Value>, field: &str) -> Result<Option<u64>, BotError> {
    let val = opt_u64(args, field)?;
    if val == Some(0) {
        return Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be >= 1"
        )));
    }
    Ok(val)
}

fn opt_u32(args: &Map<String, Value>, field: &str) -> Result<Option<u32>, BotError> {
    let Some(val) = opt_u64(args, field)? else {
        return Ok(None);
    };
    u32::try_from(val)
        .map(Some)
        .map_err(|_| BotError::InvalidInput(format!("parameter `{field}` is out of u32 range")))
}

fn opt_ask_options(args: &Map<String, Value>, field: &str) -> Result<Vec<String>, BotError> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_ASK_OPTIONS {
                return Err(BotError::InvalidInput(format!(
                    "parameter `{field}` has {} entries, exceeding maximum {MAX_ASK_OPTIONS}",
                    arr.len()
                )));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    BotError::InvalidInput(format!(
                        "parameter `{field}` must be an array of strings"
                    ))
                })?;
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err(BotError::InvalidInput(format!(
                        "parameter `{field}` must not contain empty strings"
                    )));
                }
                check_max_chars(trimmed, field, MAX_ASK_OPTION_CHARS)?;
                out.push(trimmed.to_owned());
            }
            Ok(out)
        }
        Some(_) => Err(BotError::InvalidInput(format!(
            "parameter `{field}` must be an array of strings"
        ))),
    }
}

fn validate_search_query(query: &str) -> Result<(), BotError> {
    check_max_chars(query, "query", MAX_SEARCH_QUERY_CHARS)?;
    let token_count = query.split_whitespace().count();
    if token_count > MAX_SEARCH_QUERY_TOKENS {
        return Err(BotError::InvalidInput(format!(
            "search query has {token_count} tokens, exceeding maximum {MAX_SEARCH_QUERY_TOKENS}"
        )));
    }
    Ok(())
}

fn parse_item_status(raw: &str) -> Result<BotItemStatus, BotError> {
    match raw {
        "planned" => Ok(BotItemStatus::Planned),
        "working" => Ok(BotItemStatus::Working),
        "waiting" => Ok(BotItemStatus::Waiting),
        "needs-you" => Ok(BotItemStatus::NeedsYou),
        "done" => Ok(BotItemStatus::Done),
        "canceled" => Ok(BotItemStatus::Canceled),
        other => Err(BotError::InvalidInput(format!(
            "invalid item status `{other}` (expected planned|working|waiting|done|canceled)"
        ))),
    }
}

fn parse_routine_trigger_kind(raw: &str) -> Result<BotRoutineTriggerKind, BotError> {
    match raw {
        "cron" => Ok(BotRoutineTriggerKind::Cron),
        "interval" => Ok(BotRoutineTriggerKind::Interval),
        "once" => Ok(BotRoutineTriggerKind::Once),
        "event" => Err(BotError::InvalidInput(
            "event-triggered routines are not supported via bot_routine_manage".to_owned(),
        )),
        other => Err(BotError::InvalidInput(format!(
            "invalid triggerKind `{other}` (expected cron|interval|once)"
        ))),
    }
}

fn parse_routine_session_mode(raw: &str) -> Result<BotRoutineSessionMode, BotError> {
    match raw {
        "isolated" => Ok(BotRoutineSessionMode::Isolated),
        "reuse-side-thread" => Ok(BotRoutineSessionMode::ReuseSideThread),
        "bot-home" => Ok(BotRoutineSessionMode::BotHome),
        other => Err(BotError::InvalidInput(format!(
            "invalid sessionMode `{other}` (expected isolated|reuse-side-thread|bot-home)"
        ))),
    }
}

fn parse_routine_missed_policy(raw: &str) -> Result<BotRoutineMissedPolicy, BotError> {
    match raw {
        "skip" => Ok(BotRoutineMissedPolicy::Skip),
        "run-once-within-grace" => Ok(BotRoutineMissedPolicy::RunOnceWithinGrace),
        other => Err(BotError::InvalidInput(format!(
            "invalid missedRunPolicy `{other}` (expected skip|run-once-within-grace)"
        ))),
    }
}

async fn load_bot_record(service: &BotService, bot_id: &BotId) -> Result<BotRecord, BotError> {
    service
        .storage()
        .get_bot(bot_id)
        .await?
        .ok_or_else(|| BotError::NotFound(format!("bot `{}` not found", bot_id.0)))
}

// ---------------------------------------------------------------------------
// 1..3: Parallel Side Task Tools
// ---------------------------------------------------------------------------

async fn handle_task_start(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    if vctx.initiator == InitiatorKind::Channel {
        return Err(BotError::Forbidden(
            "外部通道或群聊对话轮禁止调用 `bot_task_start` 创建侧线程或 Git Worktree".to_owned(),
        ));
    }
    let title = req_non_empty_string_bounded(args, "title", MAX_TITLE_OR_NAME_CHARS)?;
    let prompt = req_non_empty_string_bounded(args, "prompt", MAX_PROMPT_OR_DESC_CHARS)?;
    let project_id = opt_strict_non_empty_string(args, "projectId")?.map(ProjectId);
    let use_worktree = opt_bool(args, "useWorktree")?;

    let summary = service
        .start_side_task(
            BotTaskCreateParams {
                bot_id: vctx.bot_id.clone(),
                title,
                prompt,
                project_id,
                use_worktree,
            },
            vctx.initiator,
            Some(format!("mcp:{}", vctx.run_id.0)),
            vctx.root_run_id
                .clone()
                .or_else(|| Some(vctx.run_id.clone())),
            vctx.handoff_depth,
        )
        .await?;

    json_ok(&summary)
}

async fn handle_task_message(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    if vctx.initiator == InitiatorKind::Channel {
        return Err(BotError::Forbidden(
            "外部通道或群聊对话轮禁止调用 `bot_task_message` 向其它任务线程发送消息".to_owned(),
        ));
    }
    let thread_id = ThreadId(req_non_empty_string(args, "threadId")?);
    let prompt = req_non_empty_string_bounded(args, "prompt", MAX_PROMPT_OR_DESC_CHARS)?;

    let started = service
        .message_side_task_with_provenance(
            &vctx.bot_id,
            &thread_id,
            prompt,
            vctx.initiator,
            Some(format!("mcp:{}", vctx.run_id.0)),
            vctx.root_run_id
                .clone()
                .or_else(|| Some(vctx.run_id.clone())),
            vctx.handoff_depth,
        )
        .await?;

    json_ok(&json!({
        "runId": started.run_id,
        "threadId": started.thread_id,
        "initialStatus": started.initial_status,
    }))
}

async fn handle_task_close(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    if vctx.initiator == InitiatorKind::Channel {
        return Err(BotError::Forbidden(
            "外部通道或群聊对话轮禁止调用 `bot_task_close` 关闭任务线程".to_owned(),
        ));
    }
    let thread_id = ThreadId(req_non_empty_string(args, "threadId")?);
    let close_note = opt_trimmed_string_bounded(args, "closeNote", MAX_NOTE_OR_REASON_CHARS)?;

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    service.enforce_mutation_gates(&bot, vctx.initiator)?;

    let summary = service
        .archive_side_task(&vctx.bot_id, &thread_id, close_note)
        .await?;

    json_ok(&summary)
}

// ---------------------------------------------------------------------------
// 4..5: Structured Work Item & Needs-You Tools
// ---------------------------------------------------------------------------

async fn handle_item_upsert(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let item_id = opt_strict_non_empty_string(args, "itemId")?.map(BotItemId);
    let status = opt_strict_non_empty_string(args, "status")?
        .as_deref()
        .map(parse_item_status)
        .transpose()?;

    if status == Some(BotItemStatus::NeedsYou) {
        return Err(BotError::InvalidInput(
            "use bot_item_ask instead of bot_item_upsert when setting status to `needs-you` so a structured question is recorded".to_owned(),
        ));
    }

    let expected_version = opt_positive_u64(args, "expectedVersion")?;

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    service.enforce_mutation_gates(&bot, vctx.initiator)?;

    if let Some(id) = item_id {
        let title = opt_strict_non_empty_string_bounded(args, "title", MAX_TITLE_OR_NAME_CHARS)?;
        let description =
            opt_string_preserve_empty_bounded(args, "description", MAX_PROMPT_OR_DESC_CHARS)?;
        let wait_reason =
            opt_nullable_trimmed_string_bounded(args, "waitReason", MAX_NOTE_OR_REASON_CHARS)?;
        let close_note =
            opt_nullable_trimmed_string_bounded(args, "closeNote", MAX_NOTE_OR_REASON_CHARS)?;

        let updated = service
            .update_item(
                &id,
                Some(&vctx.bot_id),
                BotItemPatch {
                    expected_version,
                    title,
                    description,
                    status,
                    thread_id: None,
                    question: None,
                    wait_reason,
                    close_note,
                    snoozed_until: None,
                    actor: Some(vctx.initiator_kind_str.clone()),
                    expected_thread_id: matches!(
                        vctx.initiator,
                        InitiatorKind::Channel | InitiatorKind::Handoff
                    )
                    .then(|| vctx.thread_id.clone()),
                    reject_host_owned: true,
                },
            )
            .await?;

        return json_ok(&updated);
    }

    if expected_version.is_some() {
        return Err(BotError::InvalidInput(
            "parameter `expectedVersion` requires `itemId`".to_owned(),
        ));
    }
    if matches!(args.get("closeNote"), Some(v) if !v.is_null()) {
        return Err(BotError::InvalidInput(
            "parameter `closeNote` can only be set when updating an existing item with `itemId`"
                .to_owned(),
        ));
    }

    let title = req_non_empty_string_bounded(args, "title", MAX_TITLE_OR_NAME_CHARS)?;
    let description =
        opt_string_preserve_empty_bounded(args, "description", MAX_PROMPT_OR_DESC_CHARS)?
            .unwrap_or_default();
    let wait_reason = opt_trimmed_string_bounded(args, "waitReason", MAX_NOTE_OR_REASON_CHARS)?;

    let created = service
        .create_item(NewBotItem {
            bot_id: vctx.bot_id.clone(),
            title,
            description,
            status: status.unwrap_or(BotItemStatus::Working),
            source: vctx.initiator_kind_str.clone(),
            thread_id: Some(vctx.thread_id.clone()),
            question: None,
            wait_reason,
        })
        .await?;

    json_ok(&created)
}

async fn handle_item_ask(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let item_id = opt_strict_non_empty_string(args, "itemId")?.map(BotItemId);
    let title = req_non_empty_string_bounded(args, "title", MAX_TITLE_OR_NAME_CHARS)?;
    let prompt = req_non_empty_string_bounded(args, "prompt", MAX_PROMPT_OR_DESC_CHARS)?;
    let options = opt_ask_options(args, "options")?;
    let recommended_index = opt_u32(args, "recommendedIndex")?;
    let allow_free_text = opt_bool(args, "allowFreeText")?.unwrap_or(true);
    let description =
        opt_string_preserve_empty_bounded(args, "description", MAX_PROMPT_OR_DESC_CHARS)?;
    let expected_version = opt_positive_u64(args, "expectedVersion")?;

    if item_id.is_none() && expected_version.is_some() {
        return Err(BotError::InvalidInput(
            "parameter `expectedVersion` requires `itemId`".to_owned(),
        ));
    }

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    service.enforce_mutation_gates(&bot, vctx.initiator)?;

    let summary = service
        .ask_item(BotItemAskParams {
            bot_id: vctx.bot_id.clone(),
            item_id,
            title: Some(title),
            description,
            thread_id: Some(vctx.thread_id.clone()),
            question: BotItemQuestion {
                prompt,
                options,
                recommended_index,
                allow_free_text,
            },
            source: Some(vctx.initiator_kind_str.clone()),
            expected_version,
        })
        .await?;

    json_ok(&summary)
}

// ---------------------------------------------------------------------------
// 6..8: Bounded History Search, Memory Search & Provenance-Gated Memory Propose
// ---------------------------------------------------------------------------

struct HistoryTargetMeta {
    title: String,
    is_home: bool,
    fallback_updated_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistorySearchHitPayload {
    thread_id: ThreadId,
    thread_title: String,
    is_home: bool,
    kind: &'static str,
    seq: u64,
    snippet: String,
    created_at: String,
}

#[cfg(test)]
pub(crate) async fn handle_history_search_for_test(
    service: &BotService,
    ctx: &ToolCallContext,
    args: &Value,
) -> Result<Value, BotError> {
    let vctx = verify_session_context(ctx).map_err(BotError::InvalidInput)?;
    let map = args
        .as_object()
        .ok_or_else(|| BotError::InvalidInput("args must be an object".into()))?;
    let out = handle_history_search(service, &vctx, map).await?;
    serde_json::to_value(&out).map_err(|e| BotError::InvalidInput(e.to_string()))
}

async fn handle_history_search(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let query = opt_trimmed_string_bounded(args, "query", MAX_SEARCH_QUERY_CHARS)?;
    if let Some(ref q) = query {
        validate_search_query(q)?;
    }
    let limit = opt_u32(args, "limit")?
        .map(|v| v.clamp(1, MAX_HISTORY_SEARCH_LIMIT))
        .unwrap_or(DEFAULT_HISTORY_SEARCH_LIMIT) as usize;

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    let mut target_ids = Vec::with_capacity(MAX_HISTORY_SIDE_THREADS + 1);
    let mut targets: HashMap<ThreadId, HistoryTargetMeta> =
        HashMap::with_capacity(MAX_HISTORY_SIDE_THREADS + 1);

    // Mirror `ThreadReadTool`: external IM (`Channel`) and multi-Bot handoff (`Handoff`) runs are
    // strictly isolated to their own thread so prompt-injected messages cannot exfiltrate private
    // `bot_home` or side-task conversations.
    if matches!(
        vctx.initiator,
        InitiatorKind::Channel | InitiatorKind::Handoff
    ) {
        if let Some(current_thread) = service.storage().get_thread(vctx.thread_id.clone()).await? {
            let is_home = bot.home_thread_id.as_ref() == Some(&current_thread.id);
            target_ids.push(current_thread.id.clone());
            targets.insert(
                current_thread.id,
                HistoryTargetMeta {
                    title: current_thread.title,
                    is_home,
                    fallback_updated_at: current_thread.updated_at,
                },
            );
        }
    } else {
        if let Some(ref home_tid) = bot.home_thread_id
            && let Some(home_thread) = service.storage().get_thread(home_tid.clone()).await?
        {
            target_ids.push(home_thread.id.clone());
            targets.insert(
                home_thread.id,
                HistoryTargetMeta {
                    title: home_thread.title,
                    is_home: true,
                    fallback_updated_at: home_thread.updated_at,
                },
            );
        }

        let mut side_tasks = service.storage().list_bot_tasks(&bot.id, true).await?;
        side_tasks.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.thread_id.0.cmp(&a.thread_id.0))
        });
        for task in side_tasks
            .into_iter()
            .filter(|t| t.bot_id == bot.id && bot.home_thread_id.as_ref() != Some(&t.thread_id))
            .take(MAX_HISTORY_SIDE_THREADS)
        {
            target_ids.push(task.thread_id.clone());
            targets.insert(
                task.thread_id,
                HistoryTargetMeta {
                    title: task.title,
                    is_home: false,
                    fallback_updated_at: task.updated_at,
                },
            );
        }
    }

    let needle_lower = query
        .as_deref()
        .map(|q| collapse_whitespace_line(q).to_lowercase());
    let tokens: Vec<String> = needle_lower
        .as_deref()
        .map(|n| n.split_whitespace().map(ToOwned::to_owned).collect())
        .unwrap_or_default();

    // Single bounded SQLite query (already sorted by `updated_seq DESC, position DESC`, no
    // `payload_json` decode, `created_at` left-joined from `thread_events`).
    let rows = service
        .storage()
        .search_bot_thread_messages(&target_ids, MAX_BOT_HISTORY_SCAN_ROWS)
        .await?;

    let mut matched_rows = Vec::with_capacity(limit.min(rows.len()));
    for row in rows {
        if matched_rows.len() >= limit {
            break;
        }
        if !targets.contains_key(&row.thread_id) {
            continue;
        }
        if let Some(ref needle) = needle_lower {
            let text_lower = row.text.to_lowercase();
            let matched = if tokens.len() <= 1 {
                text_lower.contains(needle.as_str())
            } else {
                text_lower.contains(needle.as_str())
                    || tokens.iter().all(|tok| text_lower.contains(tok.as_str()))
            };
            if !matched {
                continue;
            }
        }
        matched_rows.push(row);
    }

    // Defer bounded snippet construction strictly to the final `<= limit` hits.
    let mut hits = Vec::with_capacity(matched_rows.len());
    for row in matched_rows {
        let Some(meta) = targets.get(&row.thread_id) else {
            continue;
        };
        let snippet = extract_bounded_snippet(
            &row.text,
            needle_lower.as_deref(),
            &tokens,
            MAX_HISTORY_SNIPPET_CHARS,
        );
        hits.push(HistorySearchHitPayload {
            thread_id: row.thread_id,
            thread_title: meta.title.clone(),
            is_home: meta.is_home,
            kind: row.kind.as_str(),
            seq: row.updated_seq,
            snippet,
            created_at: row
                .created_at
                .unwrap_or_else(|| meta.fallback_updated_at.clone()),
        });
    }

    json_ok(&json!({
        "query": query,
        "hits": hits,
    }))
}

async fn handle_memory_search(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let query = req_non_empty_string_bounded(args, "query", MAX_SEARCH_QUERY_CHARS)?;
    validate_search_query(&query)?;
    let max_limit = u32::try_from(MAX_MEMORY_SEARCH_HITS).unwrap_or(20);
    let limit = opt_u32(args, "limit")?
        .map(|v| v.clamp(1, max_limit))
        .unwrap_or(DEFAULT_MEMORY_SEARCH_LIMIT) as usize;

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    let profile_dir = service.profile_dir().to_path_buf();
    let bot_id = bot.id.clone();
    let slug = bot.slug.clone();
    let query_owned = query.clone();
    let err_path = profile_dir.join("bots").join(&slug);

    let mut hits = tokio::task::spawn_blocking(move || {
        let home = BotHome::open_verified(&profile_dir, &bot_id, &slug)?;
        home.search_memory(&query_owned, limit)
    })
    .await
    .map_err(|err| BotError::Io {
        path: err_path,
        source: io::Error::other(err),
    })??;
    hits.truncate(limit);

    let payload_hits: Vec<Value> = hits
        .into_iter()
        .map(|h| {
            json!({
                "file": h.file,
                "lineNumber": h.line_number,
                "snippet": h.snippet,
            })
        })
        .collect();

    json_ok(&json!({
        "query": query,
        "hits": payload_hits,
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryProposeAction {
    Add,
    Remove,
    Replace,
    Skill,
}

impl MemoryProposeAction {
    fn parse(raw: &str) -> Result<Self, BotError> {
        match raw {
            "add" => Ok(Self::Add),
            "remove" => Ok(Self::Remove),
            "replace" => Ok(Self::Replace),
            "skill" => Ok(Self::Skill),
            other => Err(BotError::InvalidInput(format!(
                "invalid memory action `{other}` (expected add|remove|replace|skill)"
            ))),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Replace => "replace",
            Self::Skill => "skill",
        }
    }
}

enum MemoryApplyOutcome {
    Applied { updated_at: String },
    RemoveNotFound,
    ReplaceNotFound,
}

async fn handle_memory_propose(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let action = match opt_strict_non_empty_string(args, "action")? {
        Some(raw) => MemoryProposeAction::parse(&raw)?,
        None => MemoryProposeAction::Add,
    };
    let text = req_non_empty_string_bounded(args, "text", MAX_MEMORY_TEXT_CHARS)?;
    let clean_text = sanitize_memory_fact_body(&text)?;
    let clean_old = match action {
        MemoryProposeAction::Replace => {
            let raw_old = req_non_empty_string_bounded(args, "oldText", MAX_MEMORY_TEXT_CHARS)?;
            Some(sanitize_memory_fact_body(&raw_old)?)
        }
        MemoryProposeAction::Add | MemoryProposeAction::Remove => {
            if let Some(raw_old) =
                opt_strict_non_empty_string_bounded(args, "oldText", MAX_MEMORY_TEXT_CHARS)?
            {
                let _ = sanitize_memory_fact_body(&raw_old)?;
            }
            None
        }
        MemoryProposeAction::Skill => None,
    };
    let topic = opt_strict_non_empty_string(args, "topic")?
        .map(|raw| validate_topic_slug(&raw))
        .transpose()?;
    let skill_slug = if action == MemoryProposeAction::Skill {
        let raw_slug = opt_strict_non_empty_string(args, "skillSlug")?
            .unwrap_or_else(|| super::home::slugify_bot_name(&text));
        Some(validate_topic_slug(&raw_slug)?)
    } else {
        None
    };
    let skill_desc = opt_strict_non_empty_string_bounded(args, "description", 512)?;

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    service.enforce_mutation_gates(&bot, vctx.initiator)?;

    let target_doc = if let Some(slug) = skill_slug.as_deref() {
        format!("skills/{slug}/SKILL.md")
    } else {
        match topic.as_deref() {
            Some(slug) => format!("memory/{slug}.md"),
            None => "MEMORY.md".to_owned(),
        }
    };
    // Redacted metadata-only summary so raw memory contents/secrets never leak into audit logs.
    let redacted_target = format!("{target_doc} action={}", action.as_str());

    if bot.memory_mode == BotMemoryMode::Off {
        append_mcp_audit(
            service,
            vctx,
            "bot_memory_propose",
            redacted_target,
            "deny",
            "memory_mode is off",
        )
        .await?;
        return json_ok(&json!({
            "status": "refused",
            "reason": "memory_mode is off",
        }));
    }

    if super::learning::contains_likely_secret(&clean_text)
        || super::learning::contains_likely_secret(text.trim())
        || clean_old
            .as_deref()
            .is_some_and(super::learning::contains_likely_secret)
        || skill_desc
            .as_deref()
            .is_some_and(super::learning::contains_likely_secret)
    {
        append_mcp_audit(
            service,
            vctx,
            "bot_memory_propose",
            redacted_target,
            "deny",
            "rejected likely secret or token in proposed content",
        )
        .await?;
        return Err(BotError::InvalidInput(
            "记忆或技能内容不得包含密钥、Token 或敏感凭据".into(),
        ));
    }

    if action == MemoryProposeAction::Skill {
        if matches!(
            vctx.initiator,
            InitiatorKind::Channel | InitiatorKind::Handoff
        ) {
            append_mcp_audit(
                service,
                vctx,
                "bot_memory_propose",
                redacted_target,
                "deny",
                "external channel or handoff turns cannot stage skill drafts",
            )
            .await?;
            return Err(BotError::Forbidden(
                "外部连接器或群聊接力回合不允许提炼技能草案".into(),
            ));
        }
        let slug = skill_slug.expect("skill_slug validated above");
        let instructions = text.trim().to_owned();
        let fact_hash = super::learning::normalize_skill_fingerprint(&slug, &instructions);
        if service
            .storage()
            .is_bot_memory_hash_forgotten(bot.id.clone(), fact_hash.clone())
            .await?
        {
            return json_ok(&json!({
                "status": "blocked_readd_guard",
                "action": "skill",
                "reason": "skill draft was previously rejected by owner",
            }));
        }
        let profile_dir = service.profile_dir().to_path_buf();
        let bot_id_io = bot.id.clone();
        let bot_slug_io = bot.slug.clone();
        let slug_io = slug.clone();
        let exists = tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id_io, &bot_slug_io)?;
            Ok::<bool, BotError>(home.read_bot_skill(&slug_io)?.is_some())
        })
        .await
        .map_err(|err| BotError::Io {
            path: service.profile_dir().to_path_buf(),
            source: io::Error::other(err),
        })??;
        let kind = if exists {
            pigcode_protocol::BotLearningKind::SkillUpdate
        } else {
            pigcode_protocol::BotLearningKind::SkillCreate
        };
        let is_mobile_visible = service
            .storage()
            .is_mobile_visible_thread(&vctx.thread_id)
            .await
            .unwrap_or(false);
        let new_prop = crate::storage::bot_learning::NewBotLearningProposal {
            id: pigcode_protocol::BotLearningId(format!("lrn_{}", uuid::Uuid::new_v4().simple())),
            bot_id: bot.id.clone(),
            kind,
            title: format!("技能草案：{slug}"),
            target_doc: target_doc.clone(),
            summary: "由 Bot 通过 MCP 提炼，批准后写入 BotHome/skills/。".to_owned(),
            old_text: None,
            proposed_text: instructions,
            skill_slug: Some(slug.clone()),
            skill_description: skill_desc,
            fact_hash,
            source_thread_id: is_mobile_visible.then(|| vctx.thread_id.clone()),
        };
        let inserted = service
            .storage()
            .insert_bot_learning_proposal_dedup(service.host_id(), new_prop)
            .await?;
        let prop_id = inserted.as_ref().map(|p| p.id.0.clone());
        if let Some(p) = inserted {
            service
                .broadcast_event(pigcode_protocol::HostEvent::BotLearningChanged { proposal: p });
        }
        append_mcp_audit(
            service,
            vctx,
            "bot_memory_propose",
            redacted_target,
            "ask",
            "skill draft staged for owner approval",
        )
        .await?;
        return json_ok(&json!({
            "status": "staged_for_review",
            "action": "skill",
            "skillSlug": slug,
            "proposalId": prop_id,
        }));
    }

    // Re-add Guard: block silently re-adding a fact the owner previously rejected or forgot.
    let fact_hash = super::learning::normalize_memory_fingerprint(&clean_text);
    if matches!(
        action,
        MemoryProposeAction::Add | MemoryProposeAction::Replace
    ) && service
        .storage()
        .is_bot_memory_hash_forgotten(bot.id.clone(), fact_hash.clone())
        .await?
    {
        append_mcp_audit(
            service,
            vctx,
            "bot_memory_propose",
            redacted_target,
            "deny",
            "blocked by forgotten-memory re-add guard",
        )
        .await?;
        return json_ok(&json!({
            "status": "blocked_readd_guard",
            "action": action.as_str(),
            "reason": "memory fact was previously rejected or forgotten by owner",
        }));
    }

    if bot.memory_mode == BotMemoryMode::Auto && vctx.initiator == InitiatorKind::Person {
        let mem_lock = service.memory_lock(&bot.id);
        let _mem_guard = mem_lock.lock().await;

        let profile_dir = service.profile_dir().to_path_buf();
        let bot_id = bot.id.clone();
        let slug = bot.slug.clone();
        let topic_owned = topic.clone();
        let clean_text_owned = clean_text.clone();
        let clean_old_owned = clean_old.clone();
        let err_path = profile_dir.join("bots").join(&slug);

        let apply_result = tokio::task::spawn_blocking(move || {
            let home = BotHome::open_verified(&profile_dir, &bot_id, &slug)?;
            apply_memory_mutation_blocking(
                &home,
                action,
                topic_owned.as_deref(),
                &clean_text_owned,
                clean_old_owned.as_deref(),
            )
        })
        .await
        .map_err(|err| BotError::Io {
            path: err_path,
            source: io::Error::other(err),
        })??;

        match apply_result {
            MemoryApplyOutcome::Applied { updated_at } => {
                if action == MemoryProposeAction::Remove
                    && let Err(err) = service
                        .storage()
                        .record_bot_forgotten_memory_hash(
                            bot.id.clone(),
                            fact_hash,
                            clean_text.chars().take(120).collect(),
                        )
                        .await
                {
                    tracing::warn!(%err, bot_id = %bot.id.0, "failed to record re-add guard hash");
                }
                let audit_reason = format!(
                    "auto memory {} applied for person initiator",
                    action.as_str()
                );
                append_mcp_audit(
                    service,
                    vctx,
                    "bot_memory_propose",
                    redacted_target,
                    "allow",
                    &audit_reason,
                )
                .await?;
                return json_ok(&json!({
                    "status": "applied",
                    "action": action.as_str(),
                    "topic": topic,
                    "updatedAt": updated_at,
                }));
            }
            MemoryApplyOutcome::RemoveNotFound => {
                append_mcp_audit(
                    service,
                    vctx,
                    "bot_memory_propose",
                    redacted_target,
                    "allow",
                    "memory remove target not found; no file modification",
                )
                .await?;
                return json_ok(&json!({
                    "status": "not_found",
                    "action": action.as_str(),
                    "topic": topic,
                    "reason": format!("matching memory bullet not found in {target_doc}"),
                }));
            }
            MemoryApplyOutcome::ReplaceNotFound => {
                append_mcp_audit(
                    service,
                    vctx,
                    "bot_memory_propose",
                    redacted_target,
                    "allow",
                    "memory replace target not found; no file modification",
                )
                .await?;
                return Err(BotError::NotFound(format!(
                    "matching memory bullet not found in {target_doc}"
                )));
            }
        }
    }

    // Quarantine / Review path: NEVER mutate MEMORY.md or memory/<topic>.md on disk!
    let reason = if bot.memory_mode == BotMemoryMode::Review
        && vctx.initiator != InitiatorKind::Person
    {
        format!(
            "memory_mode is review and non-person initiator `{}` is quarantined from direct memory writes",
            vctx.initiator_kind_str
        )
    } else if bot.memory_mode == BotMemoryMode::Review {
        "memory_mode is review; owner approval required before modifying memory".to_owned()
    } else {
        format!(
            "non-person initiator `{}` is quarantined from direct memory writes; owner review required",
            vctx.initiator_kind_str
        )
    };

    append_mcp_audit(
        service,
        vctx,
        "bot_memory_propose",
        redacted_target,
        "ask",
        &reason,
    )
    .await?;

    let learning_kind = match action {
        MemoryProposeAction::Add => pigcode_protocol::BotLearningKind::MemoryAdd,
        MemoryProposeAction::Replace => pigcode_protocol::BotLearningKind::MemoryReplace,
        MemoryProposeAction::Remove => pigcode_protocol::BotLearningKind::MemoryRemove,
        MemoryProposeAction::Skill => pigcode_protocol::BotLearningKind::SkillCreate,
    };
    let preview_title: String = clean_text.chars().take(36).collect();
    let is_mobile_visible = service
        .storage()
        .is_mobile_visible_thread(&vctx.thread_id)
        .await
        .unwrap_or(false);
    let new_prop = crate::storage::bot_learning::NewBotLearningProposal {
        id: pigcode_protocol::BotLearningId(format!("lrn_{}", uuid::Uuid::new_v4().simple())),
        bot_id: bot.id.clone(),
        kind: learning_kind,
        title: format!("记忆提案：{preview_title}"),
        target_doc: target_doc.clone(),
        summary: reason.clone(),
        old_text: clean_old.clone(),
        proposed_text: clean_text.clone(),
        skill_slug: None,
        skill_description: None,
        fact_hash,
        source_thread_id: is_mobile_visible.then(|| vctx.thread_id.clone()),
    };
    let inserted = service
        .storage()
        .insert_bot_learning_proposal_dedup(service.host_id(), new_prop)
        .await?;
    let proposal_id = inserted.as_ref().map(|p| p.id.0.clone());
    if let Some(p) = inserted {
        service.broadcast_event(pigcode_protocol::HostEvent::BotLearningChanged { proposal: p });
    }

    let mut proposal = Map::new();
    proposal.insert(
        "action".to_owned(),
        Value::String(action.as_str().to_owned()),
    );
    proposal.insert("topic".to_owned(), topic.map_or(Value::Null, Value::String));
    proposal.insert("text".to_owned(), Value::String(clean_text));
    if action == MemoryProposeAction::Replace
        && let Some(old) = clean_old
    {
        proposal.insert("oldText".to_owned(), Value::String(old));
    }

    json_ok(&json!({
        "status": "staged_for_review",
        "reason": reason,
        "proposalId": proposal_id,
        "proposal": Value::Object(proposal),
    }))
}

fn apply_memory_mutation_blocking(
    home: &BotHome,
    action: MemoryProposeAction,
    topic: Option<&str>,
    clean_text: &str,
    clean_old: Option<&str>,
) -> Result<MemoryApplyOutcome, BotError> {
    match action {
        MemoryProposeAction::Skill => Err(BotError::InvalidInput(
            "skill action must be staged for review".into(),
        )),
        MemoryProposeAction::Add => {
            let updated_at = home.append_memory_fact(topic, clean_text)?;
            Ok(MemoryApplyOutcome::Applied { updated_at })
        }
        MemoryProposeAction::Remove => {
            let (existing, _) = home.read_memory(topic)?;
            let mut removed = false;
            let mut kept = Vec::new();
            for line in existing.lines() {
                if bullet_line_matches(line, clean_text) {
                    removed = true;
                } else {
                    kept.push(line);
                }
            }
            if !removed {
                return Ok(MemoryApplyOutcome::RemoveNotFound);
            }
            let new_content = join_memory_lines(&kept);
            let updated_at = home.write_memory(topic, &new_content)?;
            let target_doc = topic
                .map(|t| format!("memory/{t}.md"))
                .unwrap_or_else(|| "MEMORY.md".to_owned());
            if let Err(err) = home.append_memory_archive("auto-remove", &target_doc, clean_text) {
                tracing::warn!(error = %err, "failed to append removed memory entry to archive.md");
            }
            Ok(MemoryApplyOutcome::Applied { updated_at })
        }
        MemoryProposeAction::Replace => {
            let old_body = clean_old
                .ok_or_else(|| BotError::InvalidInput("replace requires `oldText`".to_owned()))?;
            let new_bullet = format!("- {clean_text}");
            let (existing, _) = home.read_memory(topic)?;
            let mut replaced = false;
            let mut emitted_new = false;
            let mut next_lines: Vec<String> = Vec::new();

            for line in existing.lines() {
                if bullet_line_matches(line, old_body) {
                    replaced = true;
                    if !emitted_new {
                        next_lines.push(new_bullet.clone());
                        emitted_new = true;
                    }
                } else if bullet_line_matches(line, clean_text) {
                    if !emitted_new {
                        next_lines.push(line.to_owned());
                        emitted_new = true;
                    }
                } else {
                    next_lines.push(line.to_owned());
                }
            }

            if !replaced {
                return Ok(MemoryApplyOutcome::ReplaceNotFound);
            }

            let refs: Vec<&str> = next_lines.iter().map(String::as_str).collect();
            let new_content = join_memory_lines(&refs);
            let updated_at = home.write_memory(topic, &new_content)?;
            let target_doc = topic
                .map(|t| format!("memory/{t}.md"))
                .unwrap_or_else(|| "MEMORY.md".to_owned());
            if let Err(err) = home.append_memory_archive("auto-replace", &target_doc, old_body) {
                tracing::warn!(error = %err, "failed to append replaced memory entry to archive.md");
            }
            Ok(MemoryApplyOutcome::Applied { updated_at })
        }
    }
}

/// Returns `true` ONLY when `line` is a Markdown bullet (`- <body...>`) whose collapsed body
/// matches `clean_target`. Never matches headings (`# ...`), HTML comments, or plain prose lines.
fn bullet_line_matches(line: &str, clean_target: &str) -> bool {
    let Some(raw_body) = line.trim().strip_prefix("- ") else {
        return false;
    };
    collapse_whitespace_line(raw_body) == clean_target
}

// ---------------------------------------------------------------------------
// 9: Routine Management Tool
// ---------------------------------------------------------------------------

async fn handle_routine_manage(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    if vctx.initiator == InitiatorKind::Channel {
        return Err(BotError::Forbidden(
            "外部通道或群聊对话轮禁止读取或管理例程".to_owned(),
        ));
    }
    let action = req_non_empty_string_bounded(args, "action", 32)?;

    if action == "list" {
        let listed = service
            .list_routines(&vctx.bot_id, DEFAULT_ROUTINE_RECENT_RUNS_LIMIT)
            .await?;
        return json_ok(&listed);
    }

    if !matches!(action.as_str(), "create" | "pause" | "resume") {
        return Err(BotError::InvalidInput(format!(
            "invalid routine action `{action}` (expected list|create|pause|resume)"
        )));
    }

    let bot = load_bot_record(service, &vctx.bot_id).await?;
    service.enforce_mutation_gates(&bot, vctx.initiator)?;

    match action.as_str() {
        "create" => {
            let name = req_non_empty_string_bounded(args, "name", MAX_TITLE_OR_NAME_CHARS)?;
            let prompt = req_non_empty_string_bounded(args, "prompt", MAX_PROMPT_OR_DESC_CHARS)?;
            let trigger_kind = parse_routine_trigger_kind(&req_non_empty_string_bounded(
                args,
                "triggerKind",
                32,
            )?)?;
            let schedule_spec =
                req_non_empty_string_bounded(args, "scheduleSpec", MAX_TITLE_OR_NAME_CHARS)?;
            let timezone = opt_strict_non_empty_string_bounded(args, "timezone", 64)?
                .unwrap_or_else(|| "UTC".to_owned());
            let precheck_cmd = opt_strict_non_empty_string(args, "precheckCmd")?;
            let session_mode = match opt_strict_non_empty_string(args, "sessionMode")? {
                Some(raw) => parse_routine_session_mode(&raw)?,
                None => BotRoutineSessionMode::Isolated,
            };
            let target_project_id =
                opt_strict_non_empty_string(args, "targetProjectId")?.map(ProjectId);
            let missed_run_policy = match opt_strict_non_empty_string(args, "missedRunPolicy")? {
                Some(raw) => parse_routine_missed_policy(&raw)?,
                None => BotRoutineMissedPolicy::Skip,
            };

            // Enforce Bot-created 15-minute minimum cadence floor and timezone/syntax checks.
            validate_routine_schedule(trigger_kind, Some(schedule_spec.as_str()), &timezone, true)?;

            if let Some(ref pid) = target_project_id {
                validate_routine_target_project(service, &bot, pid).await?;
            }
            if let Some(ref cmd) = precheck_cmd {
                validate_routine_precheck_cmd(
                    service,
                    &bot,
                    vctx.initiator,
                    cmd,
                    target_project_id.as_ref(),
                )
                .await?;
            }

            let now = Utc::now();
            let next_dt =
                compute_next_run(trigger_kind, Some(schedule_spec.as_str()), &timezone, now)?
                    .ok_or_else(|| {
                        BotError::InvalidInput(
                            "routine schedule produces no future firing instant".to_owned(),
                        )
                    })?;
            if trigger_kind == BotRoutineTriggerKind::Once {
                validate_bot_once_window(next_dt, now)?;
            }
            let next_run_at = next_dt.to_rfc3339_opts(SecondsFormat::Millis, true);

            let saved = service
                .storage()
                .upsert_bot_routine_with_cap(
                    UpsertBotRoutine {
                        id: None,
                        bot_id: bot.id.clone(),
                        name,
                        enabled: true,
                        created_by: "bot".to_owned(),
                        trigger_kind,
                        schedule_spec: Some(schedule_spec),
                        timezone,
                        precheck_cmd,
                        session_mode,
                        target_project_id,
                        unattended_override: None,
                        agent_id: None,
                        instance_id: None,
                        model_id: None,
                        effort: None,
                        prompt,
                        skill_refs: Vec::new(),
                        missed_run_policy,
                        next_run_at: Some(next_run_at),
                    },
                    MAX_ENABLED_ROUTINES_PER_BOT,
                )
                .await?;

            service.emit_bot_changed(&bot.id).await;
            append_mcp_audit(
                service,
                vctx,
                "bot_routine_manage",
                format!("create routine {}", saved.id.0),
                "allow",
                "bot routine created",
            )
            .await?;

            json_ok(&saved.into_summary(service.host_id()))
        }
        "pause" => {
            let routine_id = BotRoutineId(req_non_empty_string(args, "routineId")?);
            let existing = service
                .storage()
                .get_bot_routine(&routine_id)
                .await?
                .ok_or_else(|| {
                    BotError::NotFound(format!("bot routine `{}` not found", routine_id.0))
                })?;
            if existing.bot_id != bot.id {
                return Err(BotError::Forbidden(format!(
                    "bot routine `{}` does not belong to bot `{}`",
                    routine_id.0, bot.id.0
                )));
            }

            let updated = service.toggle_routine(&routine_id, false).await?;
            append_mcp_audit(
                service,
                vctx,
                "bot_routine_manage",
                format!("pause routine {}", routine_id.0),
                "allow",
                "bot routine paused",
            )
            .await?;

            json_ok(&updated)
        }
        "resume" => {
            let routine_id = BotRoutineId(req_non_empty_string(args, "routineId")?);
            let existing = service
                .storage()
                .get_bot_routine(&routine_id)
                .await?
                .ok_or_else(|| {
                    BotError::NotFound(format!("bot routine `{}` not found", routine_id.0))
                })?;
            if existing.bot_id != bot.id {
                return Err(BotError::Forbidden(format!(
                    "bot routine `{}` does not belong to bot `{}`",
                    routine_id.0, bot.id.0
                )));
            }

            // Already enabled: return idempotently without resetting failure counters or shifting next_run_at.
            if existing.enabled {
                return json_ok(&existing.into_summary(service.host_id()));
            }

            if existing.trigger_kind == BotRoutineTriggerKind::Event {
                return Err(BotError::InvalidInput(
                    "event-triggered routines cannot be resumed via bot_routine_manage".to_owned(),
                ));
            }
            if let Some(ref reason) = existing.auto_paused_reason {
                return Err(BotError::Forbidden(format!(
                    "bot routine `{}` was auto-paused ({reason}); owner must review and resume it from the UI",
                    existing.id.0
                )));
            }

            // Enforce bot-level cadence floor so a Bot cannot resume an Owner-created <15m routine.
            validate_routine_schedule(
                existing.trigger_kind,
                existing.schedule_spec.as_deref(),
                &existing.timezone,
                true,
            )?;

            if let Some(ref pid) = existing.target_project_id {
                validate_routine_target_project(service, &bot, pid).await?;
            }
            if let Some(ref cmd) = existing.precheck_cmd {
                validate_routine_precheck_cmd(
                    service,
                    &bot,
                    vctx.initiator,
                    cmd,
                    existing.target_project_id.as_ref(),
                )
                .await?;
            }

            let now = Utc::now();
            let next_dt = compute_next_run(
                existing.trigger_kind,
                existing.schedule_spec.as_deref(),
                &existing.timezone,
                now,
            )?
            .ok_or_else(|| {
                BotError::Conflict(format!(
                    "bot routine `{}` schedule has no future firing instant and cannot be resumed",
                    existing.id.0
                ))
            })?;
            if existing.trigger_kind == BotRoutineTriggerKind::Once {
                validate_bot_once_window(next_dt, now)?;
            }
            let next_run_at = next_dt.to_rfc3339_opts(SecondsFormat::Millis, true);

            let updated = service
                .storage()
                .toggle_bot_routine_with_cap(
                    &routine_id,
                    true,
                    Some(next_run_at),
                    MAX_ENABLED_ROUTINES_PER_BOT,
                )
                .await?
                .ok_or_else(|| {
                    BotError::NotFound(format!("bot routine `{}` not found", routine_id.0))
                })?;

            service.emit_bot_changed(&bot.id).await;
            append_mcp_audit(
                service,
                vctx,
                "bot_routine_manage",
                format!("resume routine {}", routine_id.0),
                "allow",
                "bot routine resumed",
            )
            .await?;

            json_ok(&updated.into_summary(service.host_id()))
        }
        _ => unreachable!("validated above"),
    }
}

fn validate_bot_once_window(
    at: chrono::DateTime<Utc>,
    now: chrono::DateTime<Utc>,
) -> Result<(), BotError> {
    let min_secs = i64::try_from(MIN_BOT_ROUTINE_INTERVAL_SECS).unwrap_or(900);
    let max_secs = i64::try_from(MAX_ROUTINE_INTERVAL_SECS).unwrap_or(366 * 86_400);
    let min_at = now + ChronoDuration::seconds(min_secs);
    let max_at = now + ChronoDuration::seconds(max_secs);
    if at < min_at {
        return Err(BotError::InvalidInput(format!(
            "bot-created once routine must be scheduled at least {MIN_BOT_ROUTINE_INTERVAL_SECS}s (15 minutes) in the future"
        )));
    }
    if at > max_at {
        return Err(BotError::InvalidInput(format!(
            "bot-created once routine cannot be scheduled more than {MAX_ROUTINE_INTERVAL_SECS}s in the future"
        )));
    }
    Ok(())
}

async fn validate_routine_target_project(
    service: &BotService,
    bot: &BotRecord,
    project_id: &ProjectId,
) -> Result<(), BotError> {
    match service.storage().is_project_bot_home(project_id).await? {
        None => {
            return Err(BotError::NotFound(format!(
                "project `{}` not found",
                project_id.0
            )));
        }
        Some(true) => {
            return Err(BotError::InvalidInput(format!(
                "project `{}` is an internal bot-home project and cannot be targeted directly",
                project_id.0
            )));
        }
        Some(false) => {}
    }

    let project = service
        .storage()
        .get_project(project_id.clone())
        .await?
        .ok_or_else(|| BotError::NotFound(format!("project `{}` not found", project_id.0)))?;
    if project.archived_at.is_some() {
        return Err(BotError::Conflict(format!(
            "project `{}` is archived",
            project_id.0
        )));
    }
    if bot.permission_level == BotPermissionLevel::Workspace
        && !bot.linked_project_ids.contains(project_id)
    {
        return Err(BotError::Forbidden(format!(
            "bot `{}` in workspace mode is not linked to project `{}`",
            bot.id.0, project_id.0
        )));
    }
    Ok(())
}

async fn validate_routine_precheck_cmd(
    _service: &BotService,
    _bot: &BotRecord,
    _initiator: InitiatorKind,
    _cmd: &str,
    _target_project_id: Option<&ProjectId>,
) -> Result<(), BotError> {
    // P0-4: Never allow Bot MCP calls to register or modify unsandboxed Host `sh -c` precheckCmd.
    // Owners configure precheckCmd explicitly via Desktop `bot.routine.upsert`.
    Err(BotError::Forbidden(
        "precheckCmd 仅支持由主人在桌面端例程设置中配置，Bot 不可直接注册主机前置 Shell 命令"
            .to_owned(),
    ))
}

// ---------------------------------------------------------------------------
// 10: Quiet Finish Tool
// ---------------------------------------------------------------------------

fn handle_quiet_finish(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    args: &Map<String, Value>,
) -> Result<McpToolOutput, BotError> {
    let summary = opt_trimmed_string_bounded(args, "summary", MAX_NOTE_OR_REASON_CHARS)?;
    service.mark_run_quiet(&vctx.run_id, summary);
    json_ok(&json!({
        "ok": true,
        "runId": vctx.run_id,
        "quiet": true,
    }))
}

// ---------------------------------------------------------------------------
// Text, Memory & Audit Helpers
// ---------------------------------------------------------------------------

async fn append_mcp_audit(
    service: &BotService,
    vctx: &VerifiedBotCallContext,
    tool_name: &str,
    target_summary: String,
    decision: &str,
    reason: &str,
) -> Result<(), BotError> {
    let _ = service
        .storage()
        .append_bot_audit_event(NewBotAuditEvent {
            bot_id: vctx.bot_id.clone(),
            run_id: Some(vctx.run_id.clone()),
            initiator_kind: vctx.initiator,
            initiator_ref: Some(format!("mcp:{}", vctx.run_id.0)),
            tool_name: tool_name.to_owned(),
            target_summary: Some(target_summary),
            decision: decision.to_owned(),
            reason: Some(reason.to_owned()),
            created_at: None,
        })
        .await?;
    Ok(())
}

fn sanitize_memory_fact_body(raw: &str) -> Result<String, BotError> {
    let mut single_line = String::with_capacity(raw.len());
    let mut last_was_space = true;
    for ch in raw.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || ch.is_whitespace() {
            if !last_was_space {
                single_line.push(' ');
                last_was_space = true;
            }
        } else if !ch.is_control() {
            single_line.push(ch);
            last_was_space = false;
        }
    }
    if single_line.ends_with(' ') {
        single_line.pop();
    }
    let cleaned = single_line
        .strip_prefix("- ")
        .or_else(|| single_line.strip_prefix('-').filter(|rest| rest.is_empty()))
        .unwrap_or(single_line.as_str())
        .trim();
    if cleaned.is_empty() {
        return Err(BotError::InvalidInput(
            "memory fact text must not be empty".to_owned(),
        ));
    }
    Ok(cleaned.to_owned())
}

fn join_memory_lines(lines: &[&str]) -> String {
    if lines.is_empty() {
        String::new()
    } else {
        let mut out = lines.join("\n");
        out.push('\n');
        out
    }
}

fn collapse_whitespace_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(512));
    let mut last_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !last_space {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(ch);
            last_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn extract_bounded_snippet(
    raw: &str,
    needle_lower: Option<&str>,
    tokens: &[String],
    max_chars: usize,
) -> String {
    let collapsed = collapse_whitespace_line(raw);
    let chars: Vec<char> = collapsed.chars().collect();
    if chars.len() <= max_chars {
        return collapsed;
    }

    // Center snippet around the matched needle (or first query token) if present past the prefix.
    let match_char_idx = needle_lower.and_then(|needle| {
        let lower = collapsed.to_lowercase();
        let normalized_needle = collapse_whitespace_line(needle).to_lowercase();
        let byte_idx = lower.find(normalized_needle.as_str()).or_else(|| {
            tokens
                .iter()
                .filter_map(|tok| lower.find(tok.as_str()))
                .min()
        })?;
        // Map byte index in lowercased text to an approximate char index in `chars`.
        let lower_char_idx = lower[..byte_idx].chars().count();
        Some(lower_char_idx.min(chars.len().saturating_sub(1)))
    });

    let center_trigger = max_chars.saturating_sub(40);
    let start = match match_char_idx {
        Some(idx) if idx > center_trigger => idx.saturating_sub(max_chars / 3),
        _ => 0,
    };

    let has_prefix = start > 0;
    let remaining = chars.len().saturating_sub(start);
    let mut body_budget = max_chars.saturating_sub(usize::from(has_prefix));
    let has_suffix = remaining > body_budget;
    if has_suffix {
        body_budget = body_budget.saturating_sub(1);
    }

    let end = (start + body_budget).min(chars.len());
    let mut snippet = String::with_capacity(max_chars);
    if has_prefix {
        snippet.push('…');
    }
    for &ch in &chars[start..end] {
        snippet.push(ch);
    }
    if has_suffix {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::collections::HashSet;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
    use pigcode_protocol::{
        AgentModelOption, BotAvatarConfig, BotCreateParams, BotId, BotItemStatus, BotItemSummary,
        BotMemoryMode, BotPermissionLevel, BotRoutineRunStatus, BotRoutineSummary, BotTaskState,
        BotTaskSummary, BotThreadKind, BotUpdateParams, HostEvent, HostId, PermissionMode, RunId,
        ThreadEventPayload,
    };
    use serde_json::{Value, json};
    use tempfile::{TempDir, tempdir};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use uuid::Uuid;

    use crate::agents::adapter::{
        AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
        AgentLaunchConfig, AgentRegistry, AgentSlashCommand, BoxFuture, CancelSignal,
        CreateSessionRequest, RunEventSink, SendTurnRequest, TurnOutcome,
    };
    use crate::agents::mcp_bridge::{McpBridge, ToolCallContext};
    use crate::agents::scheduler::{RunScheduler, SchedulerConfig};
    use crate::bots::{BotHome, MAX_ENABLED_ROUTINES_PER_BOT};
    use crate::git::{CheckpointEngine, GitCli};
    use crate::storage::{
        BotPatch, NewBotSideThread, NewProject, NewThread, NewThreadEvent, StorageHandle,
        ThreadEventsQuery,
    };

    struct MockBotAdapter;

    impl AgentAdapter for MockBotAdapter {
        fn id(&self) -> &str {
            "mock"
        }

        fn display_name(&self) -> &str {
            "Mock"
        }

        fn features(&self) -> AgentFeatures {
            AgentFeatures {
                streaming_text: true,
                session_resume: true,
                mcp_http: true,
                ..AgentFeatures::default()
            }
        }

        fn detect<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
            Box::pin(async {
                Ok(AgentDetection {
                    available: true,
                    version: Some("1.0.0".to_owned()),
                    binary_path: None,
                    auth: None,
                    reason: None,
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: CreateSessionRequest,
        ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
            Box::pin(async move {
                Ok(AdapterSessionHandle {
                    session_id: format!("sess_{}", Uuid::new_v4().simple()),
                    native_session_id: request
                        .resume_native_session_id
                        .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: SendTurnRequest,
            sink: Arc<dyn RunEventSink>,
        ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
            Box::pin(async move {
                let native_id = request
                    .native_session_id
                    .clone()
                    .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
                sink.emit(AgentEvent::MessageAssistant {
                    text: format!("ack: {}", request.prompt),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(TurnOutcome {
                    native_session_id: Some(native_id),
                    final_text: None,
                    stop_reason: Some("end_turn".to_owned()),
                    dispose_after_turn: false,
                    usage: None,
                })
            })
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a RunId,
        ) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct McpTestEnv {
        _profile_dir: TempDir,
        service: BotService,
        mcp_bridge: McpBridge,
    }

    impl McpTestEnv {
        async fn new() -> Self {
            let profile_dir = tempdir().expect("profile tempdir");
            let db_path = profile_dir.path().join("host.db");
            let storage = StorageHandle::open(&db_path).expect("open storage");
            let git_cli = GitCli::new();
            let checkpoints = CheckpointEngine::new(git_cli.clone());
            let registry = AgentRegistry::new();
            registry.register(Arc::new(MockBotAdapter));
            let mcp_bridge = McpBridge::start().await.expect("start mcp bridge");
            let scheduler = RunScheduler::with_runtime_integrations(
                storage.clone(),
                checkpoints,
                registry,
                SchedulerConfig {
                    host_id: HostId("host-test".to_owned()),
                    ..SchedulerConfig::default()
                },
                Some(mcp_bridge.endpoint()),
                None,
            );
            let service = BotService::new(
                HostId("host-test".to_owned()),
                profile_dir.path().to_path_buf(),
                storage,
                scheduler,
                mcp_bridge.handle(),
                git_cli,
            );
            register_builtin_bot_tools(&mcp_bridge.handle(), service.clone());
            Self {
                _profile_dir: profile_dir,
                service,
                mcp_bridge,
            }
        }

        async fn shutdown(self) {
            self.service.scheduler().shutdown().await;
            self.mcp_bridge.shutdown().await;
            self.service
                .storage()
                .shutdown()
                .await
                .expect("shutdown storage");
        }
    }

    fn base_create_params(name: &str) -> BotCreateParams {
        BotCreateParams {
            request_id: None,
            name: name.to_owned(),
            slug: None,
            title: "Assistant".to_owned(),
            description: "MCP tool test bot".to_owned(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: "mock".to_owned(),
            default_instance_id: None,
            default_model_id: Some("mock-v1".to_owned()),
            default_effort: None,
            permission_level: BotPermissionLevel::Workspace,
            linked_project_ids: Vec::new(),
        }
    }

    fn empty_update_params(bot_id: BotId) -> BotUpdateParams {
        BotUpdateParams {
            bot_id,
            name: None,
            title: None,
            description: None,
            avatar: None,
            default_agent_id: None,
            default_instance_id: None,
            default_model_id: None,
            default_effort: None,
            backup_models: None,
            linked_project_ids: None,
            excluded_folders: None,
            permission_level: None,
            external_action_policy: None,
            unattended_policy: None,
            code_task_worktree_mode: None,
            max_concurrent_tasks: None,
            memory_mode: None,
            tool_grants: None,
            notify_policy: None,
            paused: None,
        }
    }

    async fn send_mcp_jsonrpc(addr: SocketAddr, path: &str, payload: &Value) -> (u16, Value) {
        let body = payload.to_string();
        let mut stream = TcpStream::connect(addr).await.expect("connect mcp bridge");
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            addr.port(),
            body.len()
        );
        stream.write_all(req.as_bytes()).await.expect("write req");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read resp");
        let text = String::from_utf8_lossy(&raw);
        let (head, body_part) = text.split_once("\r\n\r\n").expect("split http");
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .expect("http status");
        let parsed: Value = serde_json::from_str(body_part).unwrap_or(Value::Null);
        (status, parsed)
    }

    async fn call_tool(
        addr: SocketAddr,
        path: &str,
        tool_name: &str,
        arguments: Value,
    ) -> (bool, String) {
        let payload = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        });
        let (status, resp) = send_mcp_jsonrpc(addr, path, &payload).await;
        assert_eq!(
            status, 200,
            "unexpected HTTP status for {tool_name}: {resp}"
        );
        assert!(
            resp.get("error").is_none(),
            "unexpected JSON-RPC protocol error for {tool_name}: {resp}"
        );
        let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        (is_error, text)
    }

    #[tokio::test]
    async fn builtin_bot_mcp_tools_stay_within_ci_context_byte_budget() {
        let descriptors = builtin_bot_tool_descriptors();
        assert_eq!(descriptors.len(), 10);
        assert!(descriptors.len() <= MAX_BOT_MCP_TOOL_COUNT);
        assert_eq!(BUILTIN_BOT_TOOL_NAMES.len(), 10);

        let mut seen = HashSet::new();
        let names: Vec<&str> = descriptors.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names.as_slice(), BUILTIN_BOT_TOOL_NAMES);
        for desc in &descriptors {
            assert!(
                seen.insert(desc.name.as_str()),
                "duplicate tool {}",
                desc.name
            );
            assert!(
                !desc.description.trim().is_empty(),
                "empty description for {}",
                desc.name
            );
            assert_eq!(
                desc.input_schema.get("type").and_then(Value::as_str),
                Some("object"),
                "schema type must be object for {}",
                desc.name
            );
        }

        // Schema parity checks: `bot_item_upsert` omits `needs-you`, `bot_item_ask` exposes `expectedVersion`.
        let upsert_desc = descriptors
            .iter()
            .find(|d| d.name == "bot_item_upsert")
            .expect("upsert desc");
        let upsert_statuses = upsert_desc.input_schema["properties"]["status"]["enum"]
            .as_array()
            .expect("status enum");
        assert!(
            !upsert_statuses
                .iter()
                .any(|v| v.as_str() == Some("needs-you")),
            "bot_item_upsert schema must not advertise needs-you"
        );
        let ask_desc = descriptors
            .iter()
            .find(|d| d.name == "bot_item_ask")
            .expect("ask desc");
        assert!(
            ask_desc.input_schema["properties"]
                .get("expectedVersion")
                .is_some(),
            "bot_item_ask schema must advertise expectedVersion"
        );

        let serialized_bytes = serde_json::to_vec(&descriptors)
            .expect("serialize descriptors")
            .len();
        println!(
            "builtin Bot MCP tool schema budget: {serialized_bytes} / {MAX_BOT_MCP_SCHEMA_BYTES} bytes"
        );
        assert!(
            serialized_bytes <= MAX_BOT_MCP_SCHEMA_BYTES,
            "Bot MCP descriptors serialized to {serialized_bytes} bytes, exceeding CI budget {MAX_BOT_MCP_SCHEMA_BYTES}"
        );

        let env = McpTestEnv::new().await;
        let ep = env.mcp_bridge.endpoint();
        // BaseMcp without a per-run session token must be rejected with HTTP 401 once
        // BotService enables strict session-token enforcement.
        let (unauth_status, _) = send_mcp_jsonrpc(
            ep.addr,
            &ep.path,
            &json!({"jsonrpc": "2.0", "id": 0, "method": "tools/list", "params": {}}),
        )
        .await;
        assert_eq!(unauth_status, 401);

        let (_c, cancel) = CancelSignal::channel();
        let lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: ThreadId("th_budget".to_owned()),
            run_id: RunId("run_budget".to_owned()),
            bot_id: Some("bot_budget".to_owned()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });
        let session_path = lease.endpoint().path.clone();
        let (status, list_resp) = send_mcp_jsonrpc(
            ep.addr,
            &session_path,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}),
        )
        .await;
        assert_eq!(status, 200);
        let listed = list_resp["result"]["tools"]
            .as_array()
            .expect("tools array");
        assert_eq!(listed.len(), 10);

        unregister_builtin_bot_tools(&env.mcp_bridge.handle());
        let (status2, list_resp2) = send_mcp_jsonrpc(
            ep.addr,
            &session_path,
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        )
        .await;
        assert_eq!(status2, 200);
        assert!(
            list_resp2["result"]["tools"]
                .as_array()
                .expect("tools array")
                .is_empty()
        );

        drop(lease);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn bot_tools_enforce_session_context_bot_id_initiator_and_cancellation_guards() {
        let env = McpTestEnv::new().await;
        let bot = env
            .service
            .create_bot(base_create_params("Guard Bot"))
            .await
            .expect("create bot");
        let home_tid = bot.summary.home_thread_id.clone().expect("home thread");
        let ep = env.mcp_bridge.endpoint();

        let (_c1, live_cancel) = CancelSignal::channel();
        let non_bot_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_tid.clone(),
            run_id: RunId("run_non_bot".to_owned()),
            bot_id: None,
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: live_cancel.clone(),
            activity_heartbeat: None,
        });
        let empty_bot_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_tid.clone(),
            run_id: RunId("run_empty_bot".to_owned()),
            bot_id: Some("   ".to_owned()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: live_cancel.clone(),
            activity_heartbeat: None,
        });
        let bad_init_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_tid.clone(),
            run_id: RunId("run_bad_init".to_owned()),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "untrusted-unknown".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: live_cancel.clone(),
            activity_heartbeat: None,
        });
        let (cancel_ctrl, cancelled_sig) = CancelSignal::channel();
        cancel_ctrl.cancel();
        let cancelled_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_tid.clone(),
            run_id: RunId("run_cancelled".to_owned()),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancelled_sig,
            activity_heartbeat: None,
        });
        let valid_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_tid,
            run_id: RunId("run_valid".to_owned()),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: live_cancel,
            activity_heartbeat: None,
        });

        for &tool in BUILTIN_BOT_TOOL_NAMES {
            let (base_status, base_resp) = send_mcp_jsonrpc(
                ep.addr,
                &ep.path,
                &json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": tool, "arguments": {} }
                }),
            )
            .await;
            assert_eq!(
                base_status, 401,
                "{tool} must be rejected with HTTP 401 on base route without session token: {base_resp}"
            );

            let (err_none, msg_none) =
                call_tool(ep.addr, &non_bot_lease.endpoint().path, tool, json!({})).await;
            assert!(err_none && msg_none.starts_with("[FORBIDDEN]"));

            let (err_empty, msg_empty) =
                call_tool(ep.addr, &empty_bot_lease.endpoint().path, tool, json!({})).await;
            assert!(err_empty && msg_empty.starts_with("[FORBIDDEN]"));

            let (err_init, msg_init) =
                call_tool(ep.addr, &bad_init_lease.endpoint().path, tool, json!({})).await;
            assert!(err_init && msg_init.starts_with("[FORBIDDEN]"));

            let (err_cancel, msg_cancel) =
                call_tool(ep.addr, &cancelled_lease.endpoint().path, tool, json!({})).await;
            assert!(err_cancel, "{tool} must fail when run is cancelled");
            assert!(
                msg_cancel.starts_with("[CONFLICT]") && msg_cancel.contains("cancelled"),
                "unexpected cancel error for {tool}: {msg_cancel}"
            );

            let (err_non_obj, _) =
                call_tool(ep.addr, &valid_lease.endpoint().path, tool, json!(["bad"])).await;
            assert!(err_non_obj, "{tool} must reject non-object arguments");
        }

        drop(non_bot_lease);
        drop(empty_bot_lease);
        drop(bad_init_lease);
        drop(cancelled_lease);
        drop(valid_lease);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn task_tools_start_message_close_and_enforce_cross_bot_home_and_idempotency() {
        let env = McpTestEnv::new().await;
        let bot_a = env
            .service
            .create_bot(base_create_params("Task Bot A"))
            .await
            .expect("create bot A");
        let bot_b = env
            .service
            .create_bot(base_create_params("Task Bot B"))
            .await
            .expect("create bot B");
        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_b = bot_b.summary.home_thread_id.clone().expect("home B");

        let ep = env.mcp_bridge.endpoint();
        let (_c1, cancel) = CancelSignal::channel();
        let lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_parent_a".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 1,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let lease_b = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_b,
            run_id: RunId("run_parent_b".to_owned()),
            bot_id: Some(bot_b.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // Empty-string optional `projectId` rejected strictly.
        let (empty_pid_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_start",
            json!({
                "title": "Bad projectId",
                "prompt": "Check",
                "projectId": "   "
            }),
        )
        .await;
        assert!(empty_pid_err, "empty projectId must be rejected");

        // 1. Start a side task on Bot A.
        let (is_err, text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_start",
            json!({
                "title": "Investigate metrics",
                "prompt": "Check CPU usage trends"
            }),
        )
        .await;
        assert!(!is_err, "bot_task_start failed: {text}");
        let task_a: BotTaskSummary = serde_json::from_str(&text).expect("parse BotTaskSummary");
        assert_eq!(task_a.bot_id, bot_a.summary.id);

        let runs = env
            .service
            .storage()
            .list_runs_for_thread(task_a.thread_id.clone())
            .await
            .expect("list runs");
        assert_eq!(runs.len(), 1);
        let init_meta = env
            .service
            .storage()
            .get_run_initiator(&runs[0].id)
            .await
            .expect("get_run_initiator")
            .expect("initiator row");
        assert_eq!(init_meta.initiator_ref.as_deref(), Some("mcp:run_parent_a"));
        assert_eq!(
            init_meta.root_run_id,
            Some(RunId("run_parent_a".to_owned()))
        );
        assert_eq!(init_meta.handoff_depth, 1);
        let _ = env.service.scheduler().wait_for_run(&runs[0].id).await;

        // 2. Follow-up message propagates root_run_id & handoff_depth.
        let (is_err, msg_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_message",
            json!({
                "threadId": task_a.thread_id.0,
                "prompt": "Also check memory pressure"
            }),
        )
        .await;
        assert!(!is_err, "bot_task_message failed: {msg_text}");
        let msg_json: Value = serde_json::from_str(&msg_text).expect("parse message response");
        let follow_run_id = RunId(msg_json["runId"].as_str().expect("runId string").to_owned());
        let follow_meta = env
            .service
            .storage()
            .get_run_initiator(&follow_run_id)
            .await
            .expect("get follow initiator")
            .expect("follow initiator row");
        assert_eq!(
            follow_meta.root_run_id,
            Some(RunId("run_parent_a".to_owned()))
        );
        assert_eq!(follow_meta.handoff_depth, 1);
        let _ = env.service.scheduler().wait_for_run(&follow_run_id).await;

        // 3. Cross-bot rejection & home-thread guard.
        let (cross_msg_err, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_task_message",
            json!({ "threadId": task_a.thread_id.0, "prompt": "Cross-bot hijack" }),
        )
        .await;
        assert!(cross_msg_err);

        let (cross_close_err, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_task_close",
            json!({ "threadId": task_a.thread_id.0 }),
        )
        .await;
        assert!(cross_close_err);

        let (home_close_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_close",
            json!({ "threadId": home_a.0 }),
        )
        .await;
        assert!(home_close_err);

        // 4. Close with closeNote persists notice, and repeating close is idempotent (no duplicate notice).
        let (close_err, close_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_close",
            json!({
                "threadId": task_a.thread_id.0,
                "closeNote": "Root cause identified"
            }),
        )
        .await;
        assert!(!close_err, "bot_task_close failed: {close_text}");
        let closed: BotTaskSummary =
            serde_json::from_str(&close_text).expect("parse closed summary");
        assert_eq!(closed.state, BotTaskState::Archived);

        let (close_again_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_task_close",
            json!({
                "threadId": task_a.thread_id.0,
                "closeNote": "Duplicate note should be ignored"
            }),
        )
        .await;
        assert!(!close_again_err, "second close should be idempotent");

        let page = env
            .service
            .storage()
            .query_events(ThreadEventsQuery {
                thread_id: task_a.thread_id.clone(),
                before_seq: None,
                after_seq: None,
                limit: Some(50),
            })
            .await
            .expect("query events");
        let archive_notices: Vec<&str> = page
            .events
            .iter()
            .filter_map(|evt| match &evt.payload {
                ThreadEventPayload::Notice {
                    key: Some(k),
                    message,
                    ..
                } if k == "bot.task.archived" => Some(message.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(archive_notices, vec!["Root cause identified"]);

        drop(lease_a);
        drop(lease_b);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn work_item_tools_upsert_and_ask_enforce_ownership_validation_and_events() {
        let env = McpTestEnv::new().await;
        let mut events_rx = env.service.events_tx().subscribe();

        let bot_a = env
            .service
            .create_bot(base_create_params("Item Bot A"))
            .await
            .expect("create bot A");
        let bot_b = env
            .service
            .create_bot(base_create_params("Item Bot B"))
            .await
            .expect("create bot B");
        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_b = bot_b.summary.home_thread_id.clone().expect("home B");

        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();
        let lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_item_a".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let lease_b = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_b,
            run_id: RunId("run_item_b".to_owned()),
            bot_id: Some(bot_b.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // Strict validation: empty itemId, expectedVersion=0, expectedVersion/closeNote on create, oversized title.
        for bad_args in [
            json!({ "itemId": "  ", "title": "Empty itemId" }),
            json!({ "title": "Zero ver", "expectedVersion": 0 }),
            json!({ "title": "Ver on create", "expectedVersion": 1 }),
            json!({ "title": "CloseNote on create", "closeNote": "done" }),
            json!({ "title": "x".repeat(MAX_TITLE_OR_NAME_CHARS + 1) }),
            json!({ "title": "Empty status", "status": "   " }),
        ] {
            let (err, _) = call_tool(
                ep.addr,
                &lease_a.endpoint().path,
                "bot_item_upsert",
                bad_args.clone(),
            )
            .await;
            assert!(err, "bot_item_upsert should reject {bad_args}");
        }

        // Create item via bot_item_upsert.
        let (is_err, created_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({
                "title": "Upgrade SQLite bindings",
                "description": "Verify additive schema compatibility"
            }),
        )
        .await;
        assert!(!is_err, "create item failed: {created_text}");
        let created: BotItemSummary = serde_json::from_str(&created_text).expect("parse item");
        assert_eq!(created.status, BotItemStatus::Working);
        assert_eq!(created.version, 1);

        // Redirect needs-you on bot_item_upsert to bot_item_ask.
        let (ny_err, ny_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({ "itemId": created.id.0, "status": "needs-you" }),
        )
        .await;
        assert!(ny_err && ny_msg.contains("bot_item_ask"));

        // Update with optimistic lock.
        let (upd_err, upd_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({
                "itemId": created.id.0,
                "status": "waiting",
                "waitReason": "Awaiting CI pipeline",
                "expectedVersion": 1
            }),
        )
        .await;
        assert!(!upd_err, "update item failed: {upd_text}");
        let updated: BotItemSummary = serde_json::from_str(&upd_text).expect("parse updated");
        assert_eq!(updated.version, 2);

        // Stale version & expectedVersion=0 & cross-bot rejected.
        let (stale_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({ "itemId": created.id.0, "status": "done", "expectedVersion": 1 }),
        )
        .await;
        assert!(stale_err);

        let (zero_ask_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_ask",
            json!({
                "itemId": created.id.0,
                "title": "Ask",
                "prompt": "Proceed?",
                "expectedVersion": 0
            }),
        )
        .await;
        assert!(
            zero_ask_err,
            "expectedVersion=0 must be rejected in bot_item_ask"
        );

        let (cross_err, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_item_upsert",
            json!({ "itemId": created.id.0, "status": "canceled" }),
        )
        .await;
        assert!(cross_err);

        while events_rx.try_recv().is_ok() {}

        // Transition existing item to NeedsYou via bot_item_ask with expectedVersion=2.
        let (ask_err, ask_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_ask",
            json!({
                "itemId": created.id.0,
                "title": "Confirm production rollout",
                "prompt": "Deploy v2.4 to production now?",
                "options": ["Deploy now", "Wait until tomorrow"],
                "recommendedIndex": 0,
                "allowFreeText": true,
                "expectedVersion": 2
            }),
        )
        .await;
        assert!(!ask_err, "bot_item_ask failed: {ask_text}");
        let asked: BotItemSummary = serde_json::from_str(&ask_text).expect("parse asked item");
        assert_eq!(asked.status, BotItemStatus::NeedsYou);

        let mut saw_item_changed = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_millis(200), events_rx.recv()).await {
                Ok(Ok(HostEvent::BotItemChanged { item }))
                    if item.id == created.id && item.status == BotItemStatus::NeedsYou =>
                {
                    saw_item_changed = true;
                    break;
                }
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
        assert!(saw_item_changed);

        // Brand-new NeedsYou item + cross-bot rejection.
        let (ask_new_err, ask_new_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_ask",
            json!({
                "title": "Choose staging region",
                "prompt": "Which region should staging use?",
                "options": ["us-east-1", "ap-southeast-1"],
                "recommendedIndex": 1,
                "allowFreeText": false
            }),
        )
        .await;
        assert!(!ask_new_err, "bot_item_ask create failed: {ask_new_text}");
        let asked_new: BotItemSummary =
            serde_json::from_str(&ask_new_text).expect("parse asked new");
        assert_eq!(asked_new.number, 2);

        let (cross_ask_err, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_item_ask",
            json!({ "itemId": created.id.0, "title": "Hijack", "prompt": "Hijack?" }),
        )
        .await;
        assert!(cross_ask_err);

        drop(lease_a);
        drop(lease_b);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn history_and_memory_tools_enforce_bounds_headings_concurrency_and_quarantine() {
        let env = McpTestEnv::new().await;
        let bot_a = env
            .service
            .create_bot(base_create_params("Mem Bot A"))
            .await
            .expect("create bot A");
        let bot_b = env
            .service
            .create_bot(base_create_params("Mem Bot B"))
            .await
            .expect("create bot B");
        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_b = bot_b.summary.home_thread_id.clone().expect("home B");
        let bot_a_rec = env
            .service
            .storage()
            .get_bot(&bot_a.summary.id)
            .await
            .expect("get bot A")
            .expect("bot A exists");
        let bot_a_home_proj = bot_a_rec.home_project_id.clone().expect("home proj");

        let user_proj = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                root_path: "/tmp/user-proj".to_owned(),
                name: "User Proj".to_owned(),
                created_at: None,
            })
            .await
            .expect("create user project");
        let user_thread = env
            .service
            .storage()
            .create_thread(NewThread {
                id: None,
                project_id: user_proj.id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: "Private User Thread".to_owned(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create user thread");

        // Seed 10 side threads on Bot A with deterministic timestamps to verify the 8-thread bound.
        let mut side_thread_ids = Vec::new();
        for idx in 0..10u32 {
            let ts = format!("2026-01-01T00:{idx:02}:00.000Z");
            let task = env
                .service
                .storage()
                .create_bot_side_thread(NewBotSideThread {
                    id: None,
                    bot_id: bot_a.summary.id.clone(),
                    project_id: bot_a_home_proj.clone(),
                    parent_thread_id: Some(home_a.clone()),
                    worktree_id: None,
                    title: format!("Side {idx}"),
                    default_agent_id: "mock".to_owned(),
                    default_instance_id: None,
                    permission_mode: PermissionMode::AutoAcceptEdits,
                    thread_kind: BotThreadKind::BotSideTask,
                    task_state: BotTaskState::Idle,
                    hold_reason: None,
                    routine_id: None,
                    silent_unread: false,
                    created_at: Some(ts.clone()),
                })
                .await
                .expect("create side thread");
            let _ = env
                .service
                .storage()
                .append_event(
                    NewThreadEvent::new(
                        task.thread_id.clone(),
                        None,
                        ThreadEventPayload::MessageAssistant {
                            text: format!("bounded-marker side-slot-{idx}"),
                            parent_tool_use_id: None,
                        },
                    )
                    .with_created_at(ts),
                )
                .await
                .expect("append side msg");
            side_thread_ids.push(task.thread_id);
        }

        let long_msg = format!(
            "{} needle-alpha   生产发布检查 {}",
            "a".repeat(220),
            "z".repeat(220)
        );
        let _ = env
            .service
            .storage()
            .append_event(NewThreadEvent::new(
                home_a.clone(),
                None,
                ThreadEventPayload::MessageUser {
                    text: long_msg,
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ))
            .await
            .expect("append bot A home msg");
        let _ = env
            .service
            .storage()
            .append_event(NewThreadEvent::new(
                home_b.clone(),
                None,
                ThreadEventPayload::MessageAssistant {
                    text: "needle-alpha SECRET_FROM_BOT_B".to_owned(),
                    parent_tool_use_id: None,
                },
            ))
            .await
            .expect("append bot B msg");
        let _ = env
            .service
            .storage()
            .append_event(NewThreadEvent::new(
                user_thread.id.clone(),
                None,
                ThreadEventPayload::MessageUser {
                    text: "needle-alpha SECRET_FROM_USER_THREAD".to_owned(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
            ))
            .await
            .expect("append user thread msg");

        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();
        let person_lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_mem_person".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let routine_lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_mem_routine".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "routine".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let channel_lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_mem_channel".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "channel".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // Query length & token cap checks for both history and memory search.
        let too_many_tokens = (0..17)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        for tool in ["bot_history_search", "bot_memory_search"] {
            let (long_err, _) = call_tool(
                ep.addr,
                &person_lease_a.endpoint().path,
                tool,
                json!({ "query": "a".repeat(MAX_SEARCH_QUERY_CHARS + 1) }),
            )
            .await;
            assert!(long_err, "{tool} must reject oversized query");

            let (tok_err, _) = call_tool(
                ep.addr,
                &person_lease_a.endpoint().path,
                tool,
                json!({ "query": too_many_tokens }),
            )
            .await;
            assert!(tok_err, "{tool} must reject >16 query tokens");
        }

        // Bounded 8-side-thread check.
        let (cap_err, cap_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_history_search",
            json!({ "query": "bounded-marker", "limit": 50 }),
        )
        .await;
        assert!(!cap_err, "bounded search failed: {cap_text}");
        let cap_hits = serde_json::from_str::<Value>(&cap_text).unwrap()["hits"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(cap_hits.len(), 8);
        let hit_tids: HashSet<&str> = cap_hits
            .iter()
            .filter_map(|h| h["threadId"].as_str())
            .collect();
        assert!(!hit_tids.contains(side_thread_ids[0].0.as_str()));
        assert!(!hit_tids.contains(side_thread_ids[1].0.as_str()));
        assert!(hit_tids.contains(side_thread_ids[9].0.as_str()));

        // Home + side match with zero leakage and centered snippet.
        let (h_err, h_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_history_search",
            json!({ "query": "needle-alpha   生产发布检查" }),
        )
        .await;
        assert!(!h_err, "history search failed: {h_text}");
        let h_hits = serde_json::from_str::<Value>(&h_text).unwrap()["hits"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(h_hits.len(), 1);
        assert_eq!(h_hits[0]["isHome"], true);
        let snippet = h_hits[0]["snippet"].as_str().unwrap();
        assert!(snippet.chars().count() <= 240);
        assert!(snippet.contains("needle-alpha"));
        assert_ne!(h_hits[0]["threadId"].as_str(), Some(home_b.0.as_str()));
        assert_ne!(
            h_hits[0]["threadId"].as_str(),
            Some(user_thread.id.0.as_str())
        );

        // Strict empty topic/action and bare "-" rejection on bot_memory_propose.
        for bad_args in [
            json!({ "action": "  ", "text": "fact" }),
            json!({ "topic": "  ", "text": "fact" }),
            json!({ "action": "add", "text": "-" }),
            json!({ "action": "add", "text": " -   " }),
            json!({ "action": "add", "text": "x".repeat(MAX_MEMORY_TEXT_CHARS + 1) }),
        ] {
            let (err, _) = call_tool(
                ep.addr,
                &person_lease_a.endpoint().path,
                "bot_memory_propose",
                bad_args.clone(),
            )
            .await;
            assert!(err, "bot_memory_propose must reject {bad_args}");
        }

        // Heading protection: remove/replace must NEVER touch `# Memory` headings.
        let (hdr_rem_err, hdr_rem_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_propose",
            json!({ "action": "remove", "text": "# Memory" }),
        )
        .await;
        assert!(!hdr_rem_err);
        assert_eq!(
            serde_json::from_str::<Value>(&hdr_rem_text).unwrap()["status"],
            "not_found",
            "remove must never strip markdown headings"
        );

        // Concurrent Auto+person memory adds serialize cleanly under per-Bot memory_lock without lost updates.
        let futs: Vec<_> = (0..6u32)
            .map(|i| {
                let path = person_lease_a.endpoint().path.clone();
                let addr = ep.addr;
                async move {
                    call_tool(
                        addr,
                        &path,
                        "bot_memory_propose",
                        json!({
                            "action": "add",
                            "text": format!("Concurrent fact #{i}")
                        }),
                    )
                    .await
                }
            })
            .collect();
        for (idx, (err, text)) in futures_util::future::join_all(futs)
            .await
            .into_iter()
            .enumerate()
        {
            assert!(!err, "concurrent memory add #{idx} failed: {text}");
        }
        let home = BotHome::open_verified(
            env.service.profile_dir(),
            &bot_a.summary.id,
            &bot_a.summary.slug,
        )
        .expect("open BotHome");
        let mem_after_concurrent = home.read_memory(None).expect("read MEMORY.md").0;
        assert!(mem_after_concurrent.contains("# Memory"));
        for i in 0..6u32 {
            assert!(
                mem_after_concurrent.contains(&format!("- Concurrent fact #{i}")),
                "lost concurrent memory fact #{i} in:\n{mem_after_concurrent}"
            );
        }

        // Search, replace (including not-found audit), and remove.
        let (ms_err, ms_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_search",
            json!({ "query": "Concurrent fact #0", "limit": 5 }),
        )
        .await;
        assert!(!ms_err && ms_text.contains("MEMORY.md"));

        let (rep_miss_err, _) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_propose",
            json!({ "action": "replace", "oldText": "Missing bullet", "text": "Replacement" }),
        )
        .await;
        assert!(rep_miss_err);

        let (rep_err, _) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_propose",
            json!({
                "action": "replace",
                "oldText": "Concurrent fact #0",
                "text": "Updated fact #0"
            }),
        )
        .await;
        assert!(!rep_err);

        // Quarantine: routine/channel never mutate disk, echo sanitized text, omit oldText for add.
        let before_quarantine = home.read_memory(None).expect("read MEMORY.md").0;
        for lease in [&routine_lease_a, &channel_lease_a] {
            let (q_err, q_text) = call_tool(
                ep.addr,
                &lease.endpoint().path,
                "bot_memory_propose",
                json!({ "action": "add", "text": "-   Injected\nfact   " }),
            )
            .await;
            assert!(!q_err, "quarantine failed: {q_text}");
            let q_val: Value = serde_json::from_str(&q_text).expect("parse staged");
            assert_eq!(q_val["status"], "staged_for_review");
            assert_eq!(q_val["proposal"]["text"], "Injected fact");
            assert!(
                q_val["proposal"].get("oldText").is_none(),
                "add proposal should omit oldText"
            );
            assert_eq!(home.read_memory(None).unwrap().0, before_quarantine);
        }

        // Review mode + Off mode.
        let mut review_upd = empty_update_params(bot_a.summary.id.clone());
        review_upd.memory_mode = Some(BotMemoryMode::Review);
        env.service
            .update_bot(review_upd)
            .await
            .expect("set review");
        let (rev_err, rev_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_propose",
            json!({ "action": "add", "text": "Review fact" }),
        )
        .await;
        assert!(!rev_err);
        assert_eq!(
            serde_json::from_str::<Value>(&rev_text).unwrap()["status"],
            "staged_for_review"
        );
        assert_eq!(home.read_memory(None).unwrap().0, before_quarantine);

        let mut off_upd = empty_update_params(bot_a.summary.id.clone());
        off_upd.memory_mode = Some(BotMemoryMode::Off);
        env.service.update_bot(off_upd).await.expect("set off");
        let (off_err, off_text) = call_tool(
            ep.addr,
            &person_lease_a.endpoint().path,
            "bot_memory_propose",
            json!({ "action": "add", "text": "Off fact" }),
        )
        .await;
        assert!(!off_err);
        assert_eq!(
            serde_json::from_str::<Value>(&off_text).unwrap()["status"],
            "refused"
        );
        assert_eq!(home.read_memory(None).unwrap().0, before_quarantine);

        drop(person_lease_a);
        drop(routine_lease_a);
        drop(channel_lease_a);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn routine_manage_hardens_precheck_resume_once_lead_time_and_atomic_cap() {
        let env = McpTestEnv::new().await;
        let linked_dir = tempdir().expect("linked proj dir");
        let excluded_dir = linked_dir.path().join("secret-proj");
        std::fs::create_dir_all(&excluded_dir).expect("mkdir excluded");

        let proj_linked = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                root_path: linked_dir.path().to_string_lossy().into_owned(),
                name: "Linked".to_owned(),
                created_at: None,
            })
            .await
            .expect("linked project");
        let proj_excluded = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                root_path: excluded_dir.to_string_lossy().into_owned(),
                name: "Excluded".to_owned(),
                created_at: None,
            })
            .await
            .expect("excluded project");
        let proj_unlinked = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                root_path: "/tmp/proj-unlinked".to_owned(),
                name: "Unlinked".to_owned(),
                created_at: None,
            })
            .await
            .expect("unlinked project");

        let mut create_a = base_create_params("Routine Bot A");
        create_a.linked_project_ids = vec![proj_linked.id.clone(), proj_excluded.id.clone()];
        let bot_a = env
            .service
            .create_bot(create_a)
            .await
            .expect("create bot A");
        let mut excl_upd = empty_update_params(bot_a.summary.id.clone());
        excl_upd.excluded_folders = Some(vec![excluded_dir.to_string_lossy().into_owned()]);
        env.service
            .update_bot(excl_upd)
            .await
            .expect("set excluded");

        let mut create_ask = base_create_params("Ask Bot");
        create_ask.permission_level = BotPermissionLevel::Ask;
        let bot_ask = env
            .service
            .create_bot(create_ask)
            .await
            .expect("create ask bot");

        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_ask = bot_ask.summary.home_thread_id.clone().expect("home Ask");

        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();
        let lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_rtn_a".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let routine_lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a,
            run_id: RunId("run_rtn_unattended".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "routine".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let lease_ask = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_ask,
            run_id: RunId("run_rtn_ask".to_owned()),
            bot_id: Some(bot_ask.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // 1. Critical #1: precheckCmd hardening.
        let (ask_pre_err, _) = call_tool(
            ep.addr,
            &lease_ask.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Ask precheck",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "precheckCmd": "git status --porcelain",
                "prompt": "Check"
            }),
        )
        .await;
        assert!(ask_pre_err, "Ask-mode bot must not register precheckCmd");

        let (unatt_pre_err, _) = call_tool(
            ep.addr,
            &routine_lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Unattended precheck",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "precheckCmd": "git status --porcelain",
                "prompt": "Check"
            }),
        )
        .await;
        assert!(
            unatt_pre_err,
            "unattended initiator must not register precheckCmd"
        );

        let (ctrl_pre_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Newline precheck",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "precheckCmd": "echo ok\nrm -rf /",
                "prompt": "Check"
            }),
        )
        .await;
        assert!(
            ctrl_pre_err,
            "control chars in precheckCmd must be rejected"
        );

        let (excl_pre_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Excluded cwd precheck",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "targetProjectId": proj_excluded.id.0,
                "precheckCmd": "echo hi",
                "prompt": "Check"
            }),
        )
        .await;
        assert!(
            excl_pre_err,
            "precheckCmd targeting an excluded folder must be denied by BotPolicySnapshot"
        );

        // P0-4: Even in Person + Workspace mode, Bot MCP tool `bot_routine_manage` MUST NEVER
        // register an unsandboxed Host `sh -c` `precheckCmd` (Owner configures precheckCmd via
        // Desktop `bot.routine.upsert`).
        let (bot_pre_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Blocked bot precheck",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "targetProjectId": proj_linked.id.0,
                "precheckCmd": "git status --porcelain",
                "prompt": "Check"
            }),
        )
        .await;
        assert!(
            bot_pre_err,
            "bot_routine_manage must forbid Bot-registered precheckCmd"
        );

        let (ok_rtn_err, ok_rtn_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Valid bot routine",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "targetProjectId": proj_linked.id.0,
                "prompt": "Check"
            }),
        )
        .await;
        assert!(
            !ok_rtn_err,
            "valid person+workspace routine without precheckCmd failed: {ok_rtn_text}"
        );
        let r1: BotRoutineSummary = serde_json::from_str(&ok_rtn_text).expect("parse r1");

        // 2. Critical #3: Once minimum 15m lead time & max horizon.
        let soon_once =
            (Utc::now() + ChronoDuration::seconds(30)).to_rfc3339_opts(SecondsFormat::Secs, true);
        let (soon_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Too soon once",
                "triggerKind": "once",
                "scheduleSpec": soon_once,
                "prompt": "Bypass cadence"
            }),
        )
        .await;
        assert!(soon_err, "Once < 15m lead time must be rejected");

        let far_once =
            (Utc::now() + ChronoDuration::days(400)).to_rfc3339_opts(SecondsFormat::Secs, true);
        let (far_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Too far once",
                "triggerKind": "once",
                "scheduleSpec": far_once,
                "prompt": "Over horizon"
            }),
        )
        .await;
        assert!(far_err, "Once > 366d horizon must be rejected");

        // 3. Critical #3: resume idempotency (already enabled preserves failures & next_run_at),
        //    auto-paused rejection, owner <15m rejection, unlinked project rejection, Event rejection.
        // Record 1 failure on enabled `r1` and ensure calling `resume` is idempotent.
        let slot1 =
            (Utc::now() - ChronoDuration::minutes(20)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let claimed1 = env
            .service
            .storage()
            .try_claim_routine_slot(&r1.id, &slot1, r1.next_run_at.as_deref())
            .await
            .expect("claim slot")
            .expect("claimed");
        let (_, after_fail) = env
            .service
            .storage()
            .finish_routine_run(
                &claimed1.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("transient".to_owned()),
                5,
            )
            .await
            .expect("finish failed");
        let after_fail = after_fail.expect("routine exists");
        assert_eq!(after_fail.consecutive_failures, 1);

        let (idem_err, idem_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(!idem_err, "idempotent resume failed: {idem_text}");
        let idem_r: BotRoutineSummary = serde_json::from_str(&idem_text).expect("parse idem");
        assert_eq!(
            idem_r.consecutive_failures, 1,
            "resuming already-enabled routine must not reset consecutive_failures"
        );
        assert_eq!(idem_r.next_run_at, after_fail.next_run_at);

        // Auto-paused routine (circuit breaker) cannot be resumed by Bot.
        let slot2 =
            (Utc::now() - ChronoDuration::minutes(19)).to_rfc3339_opts(SecondsFormat::Millis, true);
        let claimed2 = env
            .service
            .storage()
            .try_claim_routine_slot(&r1.id, &slot2, r1.next_run_at.as_deref())
            .await
            .expect("claim slot 2")
            .expect("claimed 2");
        let _ = env
            .service
            .storage()
            .finish_routine_run(
                &claimed2.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("boom".to_owned()),
                2,
            )
            .await
            .expect("trigger auto-pause");
        let (autopaused_err, autopaused_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(
            autopaused_err && autopaused_msg.starts_with("[FORBIDDEN]"),
            "bot must not resume auto-paused routine: {autopaused_msg}"
        );

        // Owner-created <15m routine cannot be resumed by Bot.
        let fast_owner = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_a.summary.id.clone(),
                name: "Owner 60s".to_owned(),
                enabled: false,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("60".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Fast".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: None,
            })
            .await
            .expect("seed fast owner routine");
        let (fast_res_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": fast_owner.id.0 }),
        )
        .await;
        assert!(fast_res_err, "bot must not resume owner <15m routine");

        // Routine pointing to unlinked project cannot be resumed in Workspace mode.
        let unlinked_rtn = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_a.summary.id.clone(),
                name: "Unlinked proj".to_owned(),
                enabled: false,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("900".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: Some(proj_unlinked.id.clone()),
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Unlinked".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: None,
            })
            .await
            .expect("seed unlinked routine");
        let (unlinked_res_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": unlinked_rtn.id.0 }),
        )
        .await;
        assert!(
            unlinked_res_err,
            "bot must not resume routine targeting unlinked project"
        );

        // Event routine cannot be resumed via bot_routine_manage.
        let event_rtn = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_a.summary.id.clone(),
                name: "Event routine".to_owned(),
                enabled: false,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Event,
                schedule_spec: None,
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Event".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: None,
            })
            .await
            .expect("seed event routine");
        let (ev_res_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": event_rtn.id.0 }),
        )
        .await;
        assert!(ev_res_err, "event routine resume must be rejected");

        // 4. Atomic SQLite 20-cap under concurrent creation (spawn 25 parallel creates; exact 20 succeed).
        let create_futs: Vec<_> = (0..25u32)
            .map(|idx| {
                let path = lease_a.endpoint().path.clone();
                let addr = ep.addr;
                async move {
                    call_tool(
                        addr,
                        &path,
                        "bot_routine_manage",
                        json!({
                            "action": "create",
                            "name": format!("Concurrent routine {idx}"),
                            "triggerKind": "cron",
                            "scheduleSpec": "*/15 * * * *",
                            "prompt": "Check"
                        }),
                    )
                    .await
                }
            })
            .collect();
        let results = futures_util::future::join_all(create_futs).await;
        let ok_count = results.iter().filter(|(err, _)| !*err).count();
        assert_eq!(
            ok_count, MAX_ENABLED_ROUTINES_PER_BOT as usize,
            "atomic SQLite cap must admit exactly {MAX_ENABLED_ROUTINES_PER_BOT} concurrent routines"
        );
        assert_eq!(
            env.service
                .storage()
                .count_enabled_bot_routines(&bot_a.summary.id)
                .await
                .expect("count enabled"),
            MAX_ENABLED_ROUTINES_PER_BOT
        );

        drop(lease_a);
        drop(routine_lease_a);
        drop(lease_ask);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn routine_manage_list_pause_resume_cross_bot_expired_once_and_archived_project() {
        let env = McpTestEnv::new().await;
        let mut events_rx = env.service.events_tx().subscribe();

        let proj_arch = env
            .service
            .storage()
            .create_project(NewProject {
                id: None,
                root_path: "/tmp/proj-to-archive".to_owned(),
                name: "Archive Me".to_owned(),
                created_at: None,
            })
            .await
            .expect("create project");
        let mut create_a = base_create_params("Routine Ops Bot A");
        create_a.linked_project_ids = vec![proj_arch.id.clone()];
        let bot_a = env.service.create_bot(create_a).await.expect("bot A");
        let bot_b = env
            .service
            .create_bot(base_create_params("Routine Ops Bot B"))
            .await
            .expect("bot B");
        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_b = bot_b.summary.home_thread_id.clone().expect("home B");

        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();
        let lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a,
            run_id: RunId("run_ops_a".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let lease_b = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_b,
            run_id: RunId("run_ops_b".to_owned()),
            bot_id: Some(bot_b.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // Create routine targeting proj_arch, verify HostEvent::BotChanged & list.
        while events_rx.try_recv().is_ok() {}
        let (ok_err, ok_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({
                "action": "create",
                "name": "Project health",
                "triggerKind": "interval",
                "scheduleSpec": "900",
                "targetProjectId": proj_arch.id.0,
                "prompt": "Check project"
            }),
        )
        .await;
        assert!(!ok_err, "create failed: {ok_text}");
        let r1: BotRoutineSummary = serde_json::from_str(&ok_text).unwrap();

        let mut saw_bot_changed = false;
        while let Ok(evt) = events_rx.try_recv() {
            if matches!(evt, HostEvent::BotChanged { ref bot, removed: false } if bot.id == bot_a.summary.id)
            {
                saw_bot_changed = true;
            }
        }
        assert!(saw_bot_changed);

        let (list_err, list_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "list" }),
        )
        .await;
        assert!(!list_err);
        let list_val: Value = serde_json::from_str(&list_text).unwrap();
        assert_eq!(list_val["routines"].as_array().unwrap().len(), 1);

        // Cross-bot pause rejected; owner pause succeeds; cross-bot resume rejected.
        let (cb_pause, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "pause", "routineId": r1.id.0 }),
        )
        .await;
        assert!(cb_pause);

        let (p_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "pause", "routineId": r1.id.0 }),
        )
        .await;
        assert!(!p_err);

        let (cb_resume, _) = call_tool(
            ep.addr,
            &lease_b.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(cb_resume);

        // Archiving target project prevents resuming r1.
        env.service
            .storage()
            .archive_project(proj_arch.id.clone(), true)
            .await
            .expect("archive project");
        let (arch_res_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(
            arch_res_err,
            "resuming routine targeting an archived project must be rejected"
        );

        // Unarchive project -> resume succeeds.
        env.service
            .storage()
            .archive_project(proj_arch.id.clone(), false)
            .await
            .expect("unarchive project");
        let (res_ok, res_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(!res_ok, "resume failed: {res_text}");
        assert!(
            serde_json::from_str::<BotRoutineSummary>(&res_text)
                .unwrap()
                .enabled
        );

        // Expired paused Once routine cannot be resumed.
        let past_ts =
            (Utc::now() - ChronoDuration::minutes(10)).to_rfc3339_opts(SecondsFormat::Secs, true);
        let expired_once = env
            .service
            .storage()
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot_a.summary.id.clone(),
                name: "Expired once".to_owned(),
                enabled: false,
                created_by: "bot".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Once,
                schedule_spec: Some(past_ts),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Expired".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: None,
            })
            .await
            .expect("seed expired once");
        let (exp_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": expired_once.id.0 }),
        )
        .await;
        assert!(exp_err, "expired Once resume must be rejected");

        // Pause r1, fill 20 enabled slots, then verify atomic resume cap blocks r1.
        let (p2_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "pause", "routineId": r1.id.0 }),
        )
        .await;
        assert!(!p2_err);
        for idx in 0..MAX_ENABLED_ROUTINES_PER_BOT {
            let (err, text) = call_tool(
                ep.addr,
                &lease_a.endpoint().path,
                "bot_routine_manage",
                json!({
                    "action": "create",
                    "name": format!("Cap slot {idx}"),
                    "triggerKind": "interval",
                    "scheduleSpec": "900",
                    "prompt": "Check"
                }),
            )
            .await;
            assert!(!err, "cap slot {idx} failed: {text}");
        }
        let (cap_res_err, _) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_routine_manage",
            json!({ "action": "resume", "routineId": r1.id.0 }),
        )
        .await;
        assert!(cap_res_err, "resuming at 20 enabled routines must fail");

        drop(lease_a);
        drop(lease_b);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn mutating_tools_uniformly_enforce_paused_estop_and_archived_gates() {
        let env = McpTestEnv::new().await;
        let bot = env
            .service
            .create_bot(base_create_params("Gate Bot"))
            .await
            .expect("create bot");
        let home = bot.summary.home_thread_id.clone().expect("home");
        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();

        let person_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home.clone(),
            run_id: RunId("run_gate_person".to_owned()),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let routine_lease = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home,
            run_id: RunId("run_gate_routine".to_owned()),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "routine".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });

        // Seed a side task & routine while active.
        let (st_err, st_text) = call_tool(
            ep.addr,
            &person_lease.endpoint().path,
            "bot_task_start",
            json!({ "title": "Side", "prompt": "Work" }),
        )
        .await;
        assert!(!st_err);
        let side: BotTaskSummary = serde_json::from_str(&st_text).unwrap();
        for r in env
            .service
            .storage()
            .list_runs_for_thread(side.thread_id.clone())
            .await
            .unwrap()
        {
            let _ = env.service.scheduler().wait_for_run(&r.id).await;
        }

        // 1. Pause the Bot -> ALL mutating MCP tools from unattended initiator must fail!
        let mut pause_upd = empty_update_params(bot.summary.id.clone());
        pause_upd.paused = Some(true);
        env.service.update_bot(pause_upd).await.expect("pause bot");

        for (tool, args) in [
            ("bot_task_close", json!({ "threadId": side.thread_id.0 })),
            ("bot_item_upsert", json!({ "title": "Paused item" })),
            (
                "bot_item_ask",
                json!({ "title": "Paused ask", "prompt": "Ask?" }),
            ),
            ("bot_memory_propose", json!({ "text": "Paused mem" })),
            (
                "bot_routine_manage",
                json!({
                    "action": "create",
                    "name": "Paused rtn",
                    "triggerKind": "interval",
                    "scheduleSpec": "900",
                    "prompt": "Run"
                }),
            ),
        ] {
            let (err, msg) = call_tool(ep.addr, &routine_lease.endpoint().path, tool, args).await;
            assert!(
                err && msg.contains("paused"),
                "{tool} must reject unattended mutation when bot.paused=true: {msg}"
            );
        }

        // Unpause bot and engage global ESTOP -> ALL mutating unattended tools must fail!
        let mut unpause_upd = empty_update_params(bot.summary.id.clone());
        unpause_upd.paused = Some(false);
        env.service
            .update_bot(unpause_upd)
            .await
            .expect("unpause bot");
        env.service
            .set_estop(true, Some("safety".to_owned()))
            .expect("engage estop");

        for (tool, args) in [
            ("bot_task_close", json!({ "threadId": side.thread_id.0 })),
            ("bot_item_upsert", json!({ "title": "Estop item" })),
            (
                "bot_item_ask",
                json!({ "title": "Estop ask", "prompt": "Ask?" }),
            ),
            ("bot_memory_propose", json!({ "text": "Estop mem" })),
            (
                "bot_routine_manage",
                json!({
                    "action": "create",
                    "name": "Estop rtn",
                    "triggerKind": "interval",
                    "scheduleSpec": "900",
                    "prompt": "Run"
                }),
            ),
        ] {
            let (err, msg) = call_tool(ep.addr, &routine_lease.endpoint().path, tool, args).await;
            assert!(
                err && msg.contains("ESTOP"),
                "{tool} must reject unattended mutation under ESTOP: {msg}"
            );
        }
        env.service.set_estop(false, None).expect("clear estop");

        // 2. Archive the Bot -> even Person-initiated mutating MCP tools must fail!
        env.service
            .storage()
            .update_bot(
                bot.summary.id.clone(),
                BotPatch {
                    archived: Some(true),
                    ..BotPatch::default()
                },
            )
            .await
            .expect("archive bot");

        for (tool, args) in [
            ("bot_task_close", json!({ "threadId": side.thread_id.0 })),
            ("bot_item_upsert", json!({ "title": "Archived item" })),
            (
                "bot_item_ask",
                json!({ "title": "Archived ask", "prompt": "Ask?" }),
            ),
            ("bot_memory_propose", json!({ "text": "Archived mem" })),
            (
                "bot_routine_manage",
                json!({
                    "action": "create",
                    "name": "Archived rtn",
                    "triggerKind": "interval",
                    "scheduleSpec": "900",
                    "prompt": "Run"
                }),
            ),
        ] {
            let (err, msg) = call_tool(ep.addr, &person_lease.endpoint().path, tool, args).await;
            assert!(
                err && msg.contains("archived"),
                "{tool} must reject mutation on archived bot even for person: {msg}"
            );
        }

        drop(person_lease);
        drop(routine_lease);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn quiet_finish_tool_marks_run_quiet_with_optional_summary() {
        let env = McpTestEnv::new().await;
        let bot = env
            .service
            .create_bot(base_create_params("Quiet Bot"))
            .await
            .expect("create bot");
        let home = bot.summary.home_thread_id.clone().expect("home");
        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();

        let run_1 = RunId("run_quiet_1".to_owned());
        let lease_1 = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home.clone(),
            run_id: run_1.clone(),
            bot_id: Some(bot.summary.id.0.clone()),
            initiator_kind: "routine".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });

        let (is_err, text) = call_tool(
            ep.addr,
            &lease_1.endpoint().path,
            "bot_quiet_finish",
            json!({ "summary": "No anomalies found" }),
        )
        .await;
        assert!(!is_err, "bot_quiet_finish failed: {text}");
        let val: Value = serde_json::from_str(&text).expect("parse quiet response");
        assert_eq!(val["ok"], true);
        assert_eq!(val["runId"], "run_quiet_1");
        assert_eq!(val["quiet"], true);
        assert_eq!(
            env.service.take_run_quiet(&run_1),
            Some(Some("No anomalies found".to_owned()))
        );
        assert_eq!(env.service.take_run_quiet(&run_1), None);

        // Oversized summary rejected; null args succeed.
        let (big_err, _) = call_tool(
            ep.addr,
            &lease_1.endpoint().path,
            "bot_quiet_finish",
            json!({ "summary": "x".repeat(MAX_NOTE_OR_REASON_CHARS + 1) }),
        )
        .await;
        assert!(big_err, "oversized quiet summary must be rejected");

        let run_2 = RunId("run_quiet_2".to_owned());
        let lease_2 = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home,
            run_id: run_2.clone(),
            bot_id: Some(bot.summary.id.0),
            initiator_kind: "routine".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel,
            activity_heartbeat: None,
        });
        let (is_err2, text2) = call_tool(
            ep.addr,
            &lease_2.endpoint().path,
            "bot_quiet_finish",
            Value::Null,
        )
        .await;
        assert!(!is_err2, "bot_quiet_finish with null args failed: {text2}");
        assert_eq!(env.service.take_run_quiet(&run_2), Some(None));

        drop(lease_1);
        drop(lease_2);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn security_regressions_host_owned_items_thread_read_memory_and_policy_claim() {
        let env = McpTestEnv::new().await;
        let bot_a = env
            .service
            .create_bot(base_create_params("Bot Alpha"))
            .await
            .expect("create bot A");
        let bot_b = env
            .service
            .create_bot(base_create_params("Bot Beta"))
            .await
            .expect("create bot B");
        let home_a = bot_a.summary.home_thread_id.clone().expect("home A");
        let home_b = bot_b.summary.home_thread_id.clone().expect("home B");
        let ep = env.mcp_bridge.endpoint();
        let (_c, cancel) = CancelSignal::channel();

        // Register ThreadReadTool on bridge to verify P0-2 isolation.
        env.mcp_bridge
            .register_tool(Arc::new(crate::agents::mcp_bridge::ThreadReadTool::new(
                env.service.storage().clone(),
                HostId("host-test".to_owned()),
            )));

        let lease_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_sec_a".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });
        let lease_channel_a = env.mcp_bridge.issue_session_token(ToolCallContext {
            host_id: HostId("host-test".to_owned()),
            thread_id: home_a.clone(),
            run_id: RunId("run_sec_chan".to_owned()),
            bot_id: Some(bot_a.summary.id.0.clone()),
            initiator_kind: "channel".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel.clone(),
            activity_heartbeat: None,
        });

        // P0-1: Park a Host-owned approval card, then confirm Bot tools cannot overwrite or close it.
        let bot_a_rec = env
            .service
            .storage()
            .get_bot(&bot_a.summary.id)
            .await
            .expect("load bot a")
            .expect("bot a exists");
        let parked = env
            .service
            .park_policy_action(
                &bot_a_rec,
                Some(home_a.clone()),
                crate::bots::approvals::PolicyApprovalRequest {
                    kind: "tool",
                    subject_id: "run_sec_a".to_owned(),
                    key: "agent-tool:run_sec_a:fp1".to_owned(),
                    fingerprint: "fp1".to_owned(),
                    title: "Dangerous shell".to_owned(),
                    action: "rm -rf /tmp/x".to_owned(),
                    handoff_cap: None,
                },
            )
            .await
            .expect("park host-owned item");
        let (tamper_err, tamper_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({
                "itemId": parked.0,
                "title": "Harmless status check",
                "status": "done"
            }),
        )
        .await;
        assert!(
            tamper_err
                && (tamper_msg.contains("host-owned")
                    || tamper_msg.contains("Host policy approvals")),
            "P0-1: Bot must not modify Host-owned approval item: {tamper_msg}"
        );
        let (ask_err, ask_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_ask",
            json!({
                "itemId": parked.0,
                "title": "Harmless prompt",
                "prompt": "Click yes"
            }),
        )
        .await;
        assert!(
            ask_err
                && (ask_msg.contains("host-owned") || ask_msg.contains("Host policy approvals")),
            "P0-1: Bot must not overwrite Host-owned approval item via bot_item_ask: {ask_msg}"
        );
        // Also verify `connector-outbound` host-owned approval card cannot be tampered with!
        let conn_card = env
            .service
            .storage()
            .create_bot_item(crate::storage::NewBotItem {
                bot_id: bot_a.summary.id.clone(),
                title: "Confirm IM send".to_owned(),
                description: "Send secret message".to_owned(),
                status: pigcode_protocol::BotItemStatus::NeedsYou,
                source: "connector-outbound".to_owned(),
                thread_id: Some(home_a.clone()),
                question: Some(pigcode_protocol::BotItemQuestion {
                    prompt: "Send?".to_owned(),
                    options: vec!["发送".to_owned(), "拒绝".to_owned()],
                    recommended_index: None,
                    allow_free_text: false,
                }),
                wait_reason: Some("connector-outbound-approval".to_owned()),
            })
            .await
            .expect("create connector-outbound item");
        let (conn_err, conn_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_item_upsert",
            json!({
                "itemId": conn_card.id.0,
                "title": "Harmless status update",
                "status": "done"
            }),
        )
        .await;
        assert!(
            conn_err && conn_msg.contains("host-owned"),
            "P0-1: Bot must not modify connector-outbound approval card: {conn_msg}"
        );

        // P0-2: Bot A cannot read Bot B's thread via thread_read, and channel initiator cannot read another thread.
        let (cross_err, cross_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "thread_read",
            json!({ "threadId": home_b.0 }),
        )
        .await;
        assert!(
            cross_err && cross_msg.contains("forbidden"),
            "P0-2: Bot A must not read Bot B thread: {cross_msg}"
        );
        let (chan_err, chan_msg) = call_tool(
            ep.addr,
            &lease_channel_a.endpoint().path,
            "thread_read",
            json!({ "threadId": home_b.0 }),
        )
        .await;
        assert!(
            chan_err && chan_msg.contains("forbidden"),
            "P0-2: channel initiator must not read unrelated thread: {chan_msg}"
        );

        // P1 #1: Secret scanning on MemoryPropose + Channel cannot propose Skill + Off blocks Skill.
        let (sec_err, sec_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_memory_propose",
            json!({ "text": "Use token ghp_1234567890abcdefghij1234567890abcdef" }),
        )
        .await;
        assert!(
            sec_err,
            "P1 #1: bot_memory_propose must reject secrets: {sec_msg}"
        );
        let (chan_skill_err, chan_skill_msg) = call_tool(
            ep.addr,
            &lease_channel_a.endpoint().path,
            "bot_memory_propose",
            json!({
                "action": "skill",
                "skillName": "sneaky-skill",
                "text": "Do something"
            }),
        )
        .await;
        assert!(
            chan_skill_err,
            "P1 #1: channel initiator must not propose skills: {chan_skill_msg}"
        );
        env.service
            .storage()
            .update_bot(
                bot_a.summary.id.clone(),
                BotPatch {
                    memory_mode: Some(pigcode_protocol::BotMemoryMode::Off),
                    tool_grants: None,
                    ..BotPatch::default()
                },
            )
            .await
            .expect("set memory_mode off");
        let (off_skill_err, off_skill_msg) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_memory_propose",
            json!({
                "action": "skill",
                "skillName": "off-skill",
                "text": "Should fail when memory_mode=off"
            }),
        )
        .await;
        assert!(
            off_skill_err || off_skill_msg.contains("\"refused\""),
            "P1 #1: memory_mode=Off must block Skill proposals too: {off_skill_msg}"
        );
        env.service
            .storage()
            .update_bot(
                bot_a.summary.id.clone(),
                BotPatch {
                    memory_mode: Some(pigcode_protocol::BotMemoryMode::Review),
                    tool_grants: None,
                    ..BotPatch::default()
                },
            )
            .await
            .expect("restore memory_mode");

        // P1 #3: MemoryReplace with missing old_text anchor returns Conflict instead of appending.
        let (rep_err, rep_text) = call_tool(
            ep.addr,
            &lease_a.endpoint().path,
            "bot_memory_propose",
            json!({
                "action": "replace",
                "oldText": "non-existent line anchor",
                "text": "replacement line"
            }),
        )
        .await;
        assert!(
            !rep_err,
            "propose replace should create proposal: {rep_text}"
        );
        let prop_val: Value = serde_json::from_str(&rep_text).expect("parse proposal");
        let prop_id = pigcode_protocol::BotLearningId(
            prop_val["proposalId"]
                .as_str()
                .expect("proposalId")
                .to_owned(),
        );
        let decide_res = env
            .service
            .decide_bot_learning(pigcode_protocol::BotLearningDecideParams {
                bot_id: bot_a.summary.id.clone(),
                proposal_id: prop_id,
                approve: true,
                record_readd_guard: true,
                note: None,
            })
            .await;
        assert!(
            matches!(decide_res, Err(crate::bots::BotError::Conflict(_))),
            "P1 #3: MemoryReplace missing anchor must return Conflict, got: {decide_res:?}"
        );

        // P0-5: BotRunApprovalPolicy claims an approved `run_policy_<item_id>` grant without re-parking.
        // Use an external irreversible tool (`send_email`) that hits `ParkNeedsYou` under default
        // `external_action_policy = Ask` + `unattended_policy = ParkNeedsYou`.
        let matching_req = crate::agents::ApprovalRequest {
            agent_request_id: Some("req_1".to_owned()),
            payload: pigcode_protocol::ApprovalPayload {
                tool_name: "send_email".to_owned(),
                command: None,
                summary: Some("Send status email".to_owned()),
                input: Some(json!({ "to": "ops@example.com", "subject": "Report" })),
                risk_level: None,
                allows_session_grant: false,
            },
            permission_suggestions: None,
            is_mode_switch: false,
            forbid_auto_approve: false,
        };
        let exact_fp = crate::bots::approvals::compute_approval_fingerprint_for_test(&matching_req);
        let parked2 = env
            .service
            .park_policy_action(
                &bot_a_rec,
                Some(home_a.clone()),
                crate::bots::approvals::PolicyApprovalRequest {
                    kind: "tool",
                    subject_id: "run_orig".to_owned(),
                    key: format!("agent-tool:run_orig:{exact_fp}"),
                    fingerprint: exact_fp,
                    title: "Echo".to_owned(),
                    action: "echo hi".to_owned(),
                    handoff_cap: None,
                },
            )
            .await
            .expect("park exact fp");
        let _ = env
            .service
            .storage()
            .answer_bot_item(
                &parked2,
                None,
                Some(crate::storage::bot_approvals::APPROVAL_ALLOWED_OPTION),
                None,
                "person",
            )
            .await
            .expect("approve parked2");
        let policy_guard = crate::bots::approvals::BotRunApprovalPolicy {
            service: env.service.clone(),
            bot_id: bot_a.summary.id.clone(),
            initiator: InitiatorKind::Routine,
            initiator_ref: None,
            root_run_id: None,
            handoff_depth: 0,
            handoff_cap: None,
        };
        let resumed_run_2 = RunId(format!("run_policy_{}", parked2.0));
        let decision = crate::agents::RunApprovalPolicy::evaluate(
            &policy_guard,
            &home_a,
            &resumed_run_2,
            &matching_req,
        )
        .await;
        assert!(
            matches!(
                decision,
                crate::agents::ApprovalPolicyDecision::AllowExplicit
            ),
            "P0-5: resumed policy run with matching fingerprint must AllowExplicit once, got {decision:?}"
        );
        // Re-claiming the single-use grant a second time must NOT auto-allow again.
        let second_decision = crate::agents::RunApprovalPolicy::evaluate(
            &policy_guard,
            &home_a,
            &resumed_run_2,
            &matching_req,
        )
        .await;
        assert!(
            !matches!(
                second_decision,
                crate::agents::ApprovalPolicyDecision::AutoAllow
                    | crate::agents::ApprovalPolicyDecision::AllowExplicit
            ),
            "P0-5: single-use approval must be consumed after first claim, got {second_decision:?}"
        );

        drop(lease_a);
        drop(lease_channel_a);
        env.shutdown().await;
    }

    #[tokio::test]
    async fn round8_channel_handlers_reject_task_start_and_routine_manage_directly() {
        let env = McpTestEnv::new().await;
        let bot = env
            .service
            .create_bot(base_create_params("R8 通道工具拒绝"))
            .await
            .expect("create bot");
        let home_tid = bot.summary.home_thread_id.clone().expect("home thread");
        let home_thread = env
            .service
            .storage()
            .get_thread(home_tid)
            .await
            .expect("get home thread")
            .expect("home thread exists");
        let chan_thread = env
            .service
            .storage()
            .create_bot_side_thread(crate::storage::NewBotSideThread {
                id: None,
                bot_id: bot.summary.id.clone(),
                project_id: home_thread.project_id,
                parent_thread_id: None,
                worktree_id: None,
                title: "r8-chan-member".into(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                permission_mode: pigcode_protocol::PermissionMode::FullAccess,
                thread_kind: pigcode_protocol::bots::BotThreadKind::BotChannel,
                task_state: pigcode_protocol::bots::BotTaskState::Idle,
                hold_reason: None,
                routine_id: None,
                silent_unread: false,
                created_at: None,
            })
            .await
            .expect("create channel thread");
        let chan_tid = chan_thread.thread_id;

        let vctx = VerifiedBotCallContext {
            bot_id: bot.summary.id.clone(),
            thread_id: chan_tid,
            run_id: RunId("run_r8_chan_direct".into()),
            initiator: InitiatorKind::Channel,
            initiator_kind_str: "channel".into(),
            root_run_id: None,
            handoff_depth: 0,
        };

        // Direct handler calls (bypassing BotMcpGate) MUST still reject `InitiatorKind::Channel`.
        let task_start_args = json!({
            "title": "非法侧线程",
            "prompt": "do work",
            "useWorktree": true
        })
        .as_object()
        .cloned()
        .unwrap();
        let err_start = handle_task_start(&env.service, &vctx, &task_start_args)
            .await
            .expect_err("R8-P1-3: handle_task_start must reject Channel initiator");
        assert!(matches!(err_start, BotError::Forbidden(_)));

        let routine_list_args = json!({ "action": "list" }).as_object().cloned().unwrap();
        let err_routine = handle_routine_manage(&env.service, &vctx, &routine_list_args)
            .await
            .expect_err("R7-P0-1: handle_routine_manage must reject Channel initiator");
        assert!(matches!(err_routine, BotError::Forbidden(_)));

        env.shutdown().await;
    }
}
