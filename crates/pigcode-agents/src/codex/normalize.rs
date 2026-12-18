//! Stateful normalizer mapping `codex app-server` v2 server notifications onto Pigcode's
//! canonical [`AgentEvent`] stream and [`TurnUsageStats`].

use std::collections::{HashMap, HashSet};

use pigcode_protocol::{
    AgentUsageWindow, AgentUsageWindowKind, DeltaKind, NoticeLevel, PlanStep, PlanStepStatus,
};
use serde_json::{Value, json};

use crate::adapter::{AgentEvent, TurnUsageStats};
use crate::support::model_limits::resolve_thread_model_context_window;

/// Terminal turn state observed when `turn/completed` arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexTurnStatus {
    Completed,
    Interrupted,
    Failed(String),
}

/// Stateful per-turn event normalizer for `codex app-server` notifications.
#[derive(Debug, Default)]
pub struct CodexTurnNormalizer {
    active_thread_id: String,
    active_turn_id: Option<String>,
    /// Tracks item IDs that already emitted streaming text deltas.
    streamed_text_items: HashSet<String>,
    /// Accumulated assistant text per item for fallback final_text reporting.
    assistant_text_by_item: HashMap<String, String>,
    /// Last completed assistant text (used if `MessageAssistant` wasn't emitted).
    last_assistant_text: Option<String>,
    /// Tracks whether at least one `MessageAssistant` event was emitted during the turn.
    emitted_assistant_message: bool,
    /// Tracks item IDs that already emitted streaming reasoning deltas.
    streamed_reasoning_items: HashSet<String>,
    /// Tracks active tool names by `item_id` so `item/completed` uses matching names.
    tool_names: HashMap<String, String>,
    /// Tracks target file paths announced by `item/started` for `fileChange` items so Codex v2
    /// `item/fileChange/requestApproval` (which carries only `itemId` / optional `grantRoot`)
    /// can be enriched with exact file paths before Host policy evaluation.
    file_change_paths: HashMap<String, Vec<String>>,
    /// Tracks collab subagent thread IDs spawned by the active turn so child lifecycle
    /// notifications don't prematurely complete or pollute the parent turn.
    child_thread_ids: HashSet<String>,
    /// Latest token & context usage snapshot received from `thread/tokenUsage/updated`.
    usage: TurnUsageStats,
    /// Terminal turn status once `turn/completed` is observed for the active thread.
    terminal_status: Option<CodexTurnStatus>,
    /// True when driving an explicit `thread/compact/start` command turn.
    compact_mode: bool,
    /// Most recently observed context occupancy (`last.totalTokens`) for compaction delta capture.
    last_observed_context_tokens: Option<u64>,
    /// Most recently observed cumulative spend (`total.totalTokens`) to separate Codex's
    /// zero-spend post-compaction usage restatement from the summarization call's own usage
    /// (exact port of Orca `codex-structured-journal-compactions.ts`).
    last_total_spent_tokens: Option<u64>,
    compacting_before_tokens: Option<u64>,
    compacting_after_tokens: Option<u64>,
    saw_compaction: bool,
    compacted_emitted: bool,
    emitted_post_compaction_usage: bool,
}

impl CodexTurnNormalizer {
    #[must_use]
    pub fn new(active_thread_id: String, model_id: Option<String>) -> Self {
        let mut usage = TurnUsageStats::default();
        if let Some(ref m) = model_id {
            usage.context_window = resolve_thread_model_context_window(&[m], Some("codex"), None);
        }
        Self {
            active_thread_id,
            usage,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn new_compact(
        active_thread_id: String,
        model_id: Option<String>,
        prior_context_tokens: Option<u64>,
    ) -> Self {
        let mut norm = Self::new(active_thread_id, model_id);
        norm.compact_mode = true;
        norm.last_observed_context_tokens = prior_context_tokens.filter(|&v| v > 0);
        norm
    }

    #[must_use]
    pub fn saw_compaction(&self) -> bool {
        self.saw_compaction
    }

    /// Returns file paths announced on `item/started` for a Codex v2 `fileChange` item.
    #[must_use]
    pub fn file_change_paths(&self, item_id: &str) -> Option<&[String]> {
        self.file_change_paths.get(item_id).map(Vec::as_slice)
    }

    pub fn set_active_turn_id(&mut self, turn_id: String) {
        self.active_turn_id = Some(turn_id);
    }

    #[must_use]
    pub fn active_turn_id(&self) -> Option<&str> {
        self.active_turn_id.as_deref()
    }

    #[must_use]
    pub fn terminal_status(&self) -> Option<&CodexTurnStatus> {
        self.terminal_status.as_ref()
    }

    #[must_use]
    pub fn final_usage(&self) -> Option<TurnUsageStats> {
        self.usage
            .has_data()
            .then(|| self.usage.clone().with_split_cache_fallback())
    }

    #[must_use]
    pub fn fallback_final_text(&self) -> Option<String> {
        if self.emitted_assistant_message {
            None
        } else {
            self.last_assistant_text.clone()
        }
    }

    /// Processes one inbound `codex app-server` notification and returns zero or more
    /// normalized Pigcode [`AgentEvent`]s.
    pub fn handle_notification(&mut self, method: &str, params: &Value) -> Vec<AgentEvent> {
        // Rate limit updates are account-scoped (no threadId).
        if method == "account/rateLimits/updated" {
            return parse_rate_limit_events(params);
        }

        // Ignore notifications from child collab subagent threads for thread/turn lifecycle.
        if let Some(tid) = notification_thread_id(method, params)
            && tid != self.active_thread_id
            && (self.child_thread_ids.contains(tid) || is_thread_scoped_lifecycle(method))
        {
            return Vec::new();
        }

        match method {
            "turn/started" => {
                if let Some(tid) = params
                    .get("turn")
                    .and_then(|t| t.get("id"))
                    .and_then(Value::as_str)
                {
                    self.active_turn_id = Some(tid.to_owned());
                }
                vec![AgentEvent::Activity]
            }
            "item/agentMessage/delta" => {
                if self.compact_mode {
                    return vec![AgentEvent::Activity];
                }
                let Some(delta) = params.get("delta").and_then(Value::as_str) else {
                    return Vec::new();
                };
                if delta.is_empty() {
                    return Vec::new();
                }
                if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
                    self.streamed_text_items.insert(item_id.to_owned());
                    self.assistant_text_by_item
                        .entry(item_id.to_owned())
                        .or_default()
                        .push_str(delta);
                }
                vec![AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: delta.to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                }]
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                let Some(delta) = params.get("delta").and_then(Value::as_str) else {
                    return Vec::new();
                };
                if delta.is_empty() {
                    return Vec::new();
                }
                if let Some(item_id) = params.get("itemId").and_then(Value::as_str) {
                    self.streamed_reasoning_items.insert(item_id.to_owned());
                }
                vec![AgentEvent::Delta {
                    kind: DeltaKind::Reasoning,
                    delta: delta.to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                }]
            }
            "item/reasoning/summaryPartAdded" => {
                vec![AgentEvent::Delta {
                    kind: DeltaKind::Reasoning,
                    delta: "\n\n".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                }]
            }
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                let Some(delta) = params.get("delta").and_then(Value::as_str) else {
                    return Vec::new();
                };
                if delta.is_empty() {
                    return Vec::new();
                }
                let tool_id = params
                    .get("itemId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                vec![AgentEvent::Delta {
                    kind: DeltaKind::Tool,
                    delta: delta.to_owned(),
                    tool_id,
                    parent_tool_use_id: None,
                }]
            }
            "item/started" => {
                let Some(item) = params.get("item") else {
                    return Vec::new();
                };
                self.handle_item_started(item)
            }
            "item/completed" => {
                let Some(item) = params.get("item") else {
                    return Vec::new();
                };
                self.handle_item_completed(item)
            }
            "turn/plan/updated" => {
                let steps = parse_plan_steps(params);
                if steps.is_empty() {
                    Vec::new()
                } else {
                    vec![AgentEvent::PlanUpdated { steps }]
                }
            }
            "thread/tokenUsage/updated" => self.handle_token_usage(params),
            "thread/compacted" => self.complete_compaction(),
            "turn/completed" => {
                let turn = params.get("turn").unwrap_or(&Value::Null);
                let status = turn
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("completed");
                match status {
                    "interrupted" | "cancelled" => {
                        self.terminal_status = Some(CodexTurnStatus::Interrupted);
                    }
                    "failed" => {
                        let msg = turn
                            .get("error")
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("Codex 回合执行失败")
                            .to_owned();
                        self.terminal_status = Some(CodexTurnStatus::Failed(msg));
                    }
                    _ => {
                        self.terminal_status = Some(CodexTurnStatus::Completed);
                    }
                }
                Vec::new()
            }
            "error" => {
                let will_retry = params
                    .get("willRetry")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let msg = params
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .or_else(|| params.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Codex 运行错误")
                    .to_owned();
                if will_retry {
                    vec![AgentEvent::Notice {
                        key: Some("codex_retry".to_owned()),
                        message: msg,
                        level: Some(NoticeLevel::Warning),
                    }]
                } else {
                    self.terminal_status = Some(CodexTurnStatus::Failed(msg.clone()));
                    vec![AgentEvent::Notice {
                        key: Some("codex_error".to_owned()),
                        message: msg,
                        level: Some(NoticeLevel::Error),
                    }]
                }
            }
            "warning" | "configWarning" => {
                let msg = params
                    .get("message")
                    .or_else(|| params.get("summary"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(msg) = msg {
                    if is_benign_codex_advisory_warning(msg) {
                        tracing::debug!(
                            warning = %msg,
                            "ignoring benign codex advisory warning"
                        );
                        return vec![AgentEvent::Activity];
                    }
                    return vec![AgentEvent::Notice {
                        key: None,
                        message: msg.to_owned(),
                        level: Some(NoticeLevel::Warning),
                    }];
                }
                Vec::new()
            }
            "model/rerouted" => {
                if let Some(turn_id) = params.get("turnId").and_then(Value::as_str)
                    && self
                        .active_turn_id
                        .as_deref()
                        .is_some_and(|active| active != turn_id)
                {
                    return Vec::new();
                }
                if let Some(to_model) = params
                    .get("toModel")
                    .or_else(|| params.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    self.usage.model_id = Some(to_model.to_owned());
                    return vec![AgentEvent::ModelObserved {
                        model_id: to_model.to_owned(),
                    }];
                }
                vec![AgentEvent::Activity]
            }
            _ => vec![AgentEvent::Activity],
        }
    }

    fn handle_item_started(&mut self, item: &Value) -> Vec<AgentEvent> {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if item_id.is_empty() {
            return Vec::new();
        }

        match item_type {
            "commandExecution" => {
                let cmd = item
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.tool_names.insert(item_id.clone(), "Bash".to_owned());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: "Bash".to_owned(),
                    summary: cmd.clone(),
                    input: Some(json!({
                        "command": cmd,
                        "cwd": item.get("cwd"),
                    })),
                    parent_tool_use_id: None,
                }]
            }
            "fileChange" => {
                let paths = extract_file_change_paths(item);
                if !paths.is_empty() {
                    self.file_change_paths
                        .insert(item_id.clone(), paths.clone());
                }
                let summary = if paths.is_empty() {
                    Some("修改文件".to_owned())
                } else {
                    Some(paths.join(", "))
                };
                self.tool_names.insert(item_id.clone(), "Edit".to_owned());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: "Edit".to_owned(),
                    summary,
                    input: Some(json!({ "changes": item.get("changes") })),
                    parent_tool_use_id: None,
                }]
            }
            "mcpToolCall" => {
                let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
                let tool = item.get("tool").and_then(Value::as_str).unwrap_or("call");
                let tool_name = format!("mcp__{server}__{tool}");
                self.tool_names.insert(item_id.clone(), tool_name.clone());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: tool_name.clone(),
                    summary: Some(format!("{server}.{tool}")),
                    input: item.get("arguments").map(strip_large_base64_fields),
                    parent_tool_use_id: None,
                }]
            }
            "dynamicToolCall" => {
                let tool_name = item
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_owned();
                self.tool_names.insert(item_id.clone(), tool_name.clone());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: tool_name.clone(),
                    summary: Some(tool_name),
                    input: item.get("arguments").map(strip_large_base64_fields),
                    parent_tool_use_id: None,
                }]
            }
            "webSearch" => {
                let query = item.get("query").and_then(Value::as_str).map(str::to_owned);
                self.tool_names
                    .insert(item_id.clone(), "WebSearch".to_owned());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: "WebSearch".to_owned(),
                    summary: query.clone(),
                    input: Some(json!({ "query": query })),
                    parent_tool_use_id: None,
                }]
            }
            "imageView" => {
                let path = item.get("path").and_then(Value::as_str).map(str::to_owned);
                self.tool_names.insert(item_id.clone(), "Read".to_owned());
                vec![AgentEvent::ToolStarted {
                    tool_id: item_id,
                    tool_name: "Read".to_owned(),
                    summary: path.clone(),
                    input: Some(json!({ "file_path": path })),
                    parent_tool_use_id: None,
                }]
            }
            "collabAgentToolCall" => {
                if let Some(arr) = item.get("receiverThreadIds").and_then(Value::as_array) {
                    for tid in arr.iter().filter_map(Value::as_str) {
                        self.child_thread_ids.insert(tid.to_owned());
                    }
                }
                let name = item
                    .get("tool")
                    .or_else(|| item.get("model"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let prompt = item
                    .get("prompt")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                vec![AgentEvent::SubagentStarted {
                    tool_id: item_id,
                    name,
                    prompt,
                }]
            }
            "contextCompaction" => {
                self.compacting_before_tokens = self.last_observed_context_tokens;
                self.compacting_after_tokens = None;
                vec![AgentEvent::Activity]
            }
            _ => vec![AgentEvent::Activity],
        }
    }

    fn handle_item_completed(&mut self, item: &Value) -> Vec<AgentEvent> {
        let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        let item_id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        match item_type {
            "agentMessage" => {
                if self.compact_mode {
                    return Vec::new();
                }
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .filter(|s| !s.is_empty())
                    .or_else(|| self.assistant_text_by_item.remove(&item_id));
                let Some(text) = text else {
                    return Vec::new();
                };
                self.last_assistant_text = Some(text.clone());
                self.emitted_assistant_message = true;
                vec![AgentEvent::MessageAssistant {
                    text,
                    parent_tool_use_id: None,
                }]
            }
            "plan" => {
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(t) = text {
                    self.last_assistant_text = Some(t.to_owned());
                    self.emitted_assistant_message = true;
                    vec![AgentEvent::MessageAssistant {
                        text: t.to_owned(),
                        parent_tool_use_id: None,
                    }]
                } else {
                    Vec::new()
                }
            }
            "reasoning" => {
                let text = extract_reasoning_text(item);
                if text.is_empty() {
                    Vec::new()
                } else {
                    vec![AgentEvent::Reasoning {
                        text,
                        parent_tool_use_id: None,
                    }]
                }
            }
            "commandExecution" => {
                let tool_name = self
                    .tool_names
                    .remove(&item_id)
                    .unwrap_or_else(|| "Bash".to_owned());
                let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                let exit_code = item.get("exitCode").and_then(Value::as_i64);
                let is_error =
                    status == "failed" || status == "declined" || exit_code.is_some_and(|c| c != 0);
                let output = item
                    .get("aggregatedOutput")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id: None,
                }]
            }
            "fileChange" => {
                let tool_name = self
                    .tool_names
                    .remove(&item_id)
                    .unwrap_or_else(|| "Edit".to_owned());
                let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                let is_error = status == "failed" || status == "declined";
                let paths = extract_file_change_paths(item);
                let output = (!paths.is_empty()).then(|| paths.join("\n"));
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id: None,
                }]
            }
            "mcpToolCall" => {
                let tool_name = self.tool_names.remove(&item_id).unwrap_or_else(|| {
                    let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
                    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("call");
                    format!("mcp__{server}__{tool}")
                });
                let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                let err_msg = item
                    .get("error")
                    .and_then(|e| {
                        e.get("message")
                            .and_then(Value::as_str)
                            .or_else(|| e.as_str())
                    })
                    .map(str::to_owned);
                let is_error = status == "failed" || err_msg.is_some();
                let output = err_msg.or_else(|| {
                    item.get("result")
                        .filter(|v| !v.is_null())
                        .map(summarize_mcp_tool_result)
                });
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id: None,
                }]
            }
            "dynamicToolCall" => {
                let tool_name = self.tool_names.remove(&item_id).unwrap_or_else(|| {
                    item.get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_owned()
                });
                let is_error = item.get("success").and_then(Value::as_bool) == Some(false)
                    || item.get("status").and_then(Value::as_str) == Some("failed");
                let output = item
                    .get("contentItems")
                    .filter(|v| !v.is_null())
                    .map(summarize_mcp_tool_result);
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id: None,
                }]
            }
            "webSearch" => {
                let tool_name = self
                    .tool_names
                    .remove(&item_id)
                    .unwrap_or_else(|| "WebSearch".to_owned());
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error: false,
                    output: item.get("query").and_then(Value::as_str).map(str::to_owned),
                    parent_tool_use_id: None,
                }]
            }
            "imageView" => {
                let tool_name = self
                    .tool_names
                    .remove(&item_id)
                    .unwrap_or_else(|| "Read".to_owned());
                vec![AgentEvent::ToolCompleted {
                    tool_id: item_id,
                    tool_name,
                    is_error: false,
                    output: item.get("path").and_then(Value::as_str).map(str::to_owned),
                    parent_tool_use_id: None,
                }]
            }
            "collabAgentToolCall" => {
                let status = item.get("status").and_then(Value::as_str).unwrap_or("");
                let is_error = status == "failed";
                vec![AgentEvent::SubagentCompleted {
                    tool_id: item_id,
                    is_error,
                    summary: item
                        .get("prompt")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }]
            }
            "contextCompaction" => self.complete_compaction(),
            _ => Vec::new(),
        }
    }

    fn complete_compaction(&mut self) -> Vec<AgentEvent> {
        self.saw_compaction = true;
        if self.compacted_emitted {
            return vec![AgentEvent::Activity];
        }
        self.compacted_emitted = true;
        let pre_tokens = self
            .compacting_before_tokens
            .take()
            .or(self.last_observed_context_tokens);
        let post_tokens = self.compacting_after_tokens.take();
        if let Some(post) = post_tokens {
            self.last_observed_context_tokens = Some(post);
        }
        vec![AgentEvent::ContextCompacted {
            pre_tokens,
            post_tokens,
            summary: None,
            usage_fresh: self.emitted_post_compaction_usage,
        }]
    }

    fn handle_token_usage(&mut self, params: &Value) -> Vec<AgentEvent> {
        let Some(tu) = params.get("tokenUsage") else {
            return Vec::new();
        };
        if let Some(cw) = tu
            .get("modelContextWindow")
            .and_then(Value::as_u64)
            .filter(|&v| v > 0)
        {
            self.usage.context_window = Some(cw);
        }

        let mut total_spent: Option<u64> = None;
        if let Some(total) = tu.get("total") {
            let raw_in = u64_field(total, "inputTokens");
            let cached = u64_field(total, "cachedInputTokens");
            let cache_write = u64_field(total, "cacheWriteInputTokens");
            let fresh_in = raw_in.saturating_sub(cached).saturating_sub(cache_write);
            let output = u64_field(total, "outputTokens");
            let reasoning = u64_field(total, "reasoningOutputTokens");
            let explicit_total = u64_field(total, "totalTokens");
            let spent = if explicit_total > 0 {
                explicit_total
            } else {
                raw_in.saturating_add(output)
            };
            if spent > 0 {
                total_spent = Some(spent);
            }
            self.usage.input_tokens = fresh_in;
            self.usage.cached_input_tokens = cached;
            self.usage.cache_creation_tokens = cache_write;
            self.usage.output_tokens = output;
            self.usage.reasoning_tokens = reasoning.min(output);
        }

        let mut last_used: Option<u64> = None;
        if let Some(last) = tu.get("last") {
            let raw_in = u64_field(last, "inputTokens");
            let cached = u64_field(last, "cachedInputTokens");
            let cache_write = u64_field(last, "cacheWriteInputTokens");
            let fresh_in = raw_in.saturating_sub(cached).saturating_sub(cache_write);
            let output = u64_field(last, "outputTokens");
            let reasoning = u64_field(last, "reasoningOutputTokens");
            let ctx_used = fresh_in.saturating_add(cached).saturating_add(cache_write);
            let explicit_last_total = u64_field(last, "totalTokens");
            let observed_used = if ctx_used > 0 {
                Some(ctx_used)
            } else if explicit_last_total > 0 {
                Some(explicit_last_total)
            } else {
                None
            };
            last_used = observed_used;
            if let Some(u) = observed_used {
                self.usage.context_used_tokens = Some(u);
            }
            self.usage.last_input_tokens = Some(fresh_in);
            self.usage.last_cache_read_tokens = Some(cached);
            self.usage.last_cache_creation_tokens = Some(cache_write);
            self.usage.last_output_tokens = Some(output);
            self.usage.last_reasoning_tokens = Some(reasoning.min(output));
        }

        let spent_unchanged = match (self.last_total_spent_tokens, total_spent) {
            (Some(prev), Some(curr)) => prev == curr,
            (None, None) => true,
            _ => false,
        };
        if self.compacting_before_tokens.is_some() || self.compact_mode {
            if spent_unchanged {
                self.compacting_after_tokens = last_used;
                if last_used.is_some() {
                    self.emitted_post_compaction_usage = true;
                }
            } else {
                // Capture initial pre-compaction context from the first baseline frame when
                // `prior_context_tokens` was not supplied by the caller.
                if self.compacting_before_tokens.is_none()
                    && self.last_total_spent_tokens.is_none()
                    && last_used.is_some()
                {
                    self.compacting_before_tokens = last_used;
                }
                // Summarization call itself spent tokens — do not confuse with compacted size.
                self.compacting_after_tokens = None;
            }
        }
        if let Some(u) = last_used {
            self.last_observed_context_tokens = Some(u);
        }
        if let Some(s) = total_spent {
            self.last_total_spent_tokens = Some(s);
        }

        if self.compact_mode {
            return vec![AgentEvent::Activity];
        }

        if self.usage.has_data() {
            // Live events include writes in the cached total. Keep the stored
            // Codex v1 read/write counters separate, even across repeated frames.
            let mut live = self.usage.clone();
            live.cached_input_tokens = live
                .cached_input_tokens
                .saturating_add(live.cache_creation_tokens);
            vec![AgentEvent::ContextUsageUpdated(live)]
        } else {
            Vec::new()
        }
    }
}

fn u64_field(obj: &Value, key: &str) -> u64 {
    obj.get(key)
        .and_then(|v| v.as_u64().or_else(|| v.as_i64().map(|n| n.max(0) as u64)))
        .unwrap_or(0)
}

fn notification_thread_id<'a>(method: &str, params: &'a Value) -> Option<&'a str> {
    if method == "thread/started" {
        params
            .get("thread")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
    } else {
        params.get("threadId").and_then(Value::as_str)
    }
}

fn is_thread_scoped_lifecycle(method: &str) -> bool {
    matches!(
        method,
        "thread/started"
            | "thread/status/changed"
            | "thread/archived"
            | "thread/closed"
            | "thread/tokenUsage/updated"
            | "model/rerouted"
            | "turn/started"
            | "turn/completed"
            | "turn/plan/updated"
            | "item/started"
            | "item/completed"
            | "item/agentMessage/delta"
            | "item/plan/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/textDelta"
            | "item/commandExecution/outputDelta"
            | "item/fileChange/outputDelta"
    )
}

fn extract_file_change_paths(item: &Value) -> Vec<String> {
    let Some(changes) = item.get("changes").and_then(Value::as_array) else {
        return Vec::new();
    };
    changes
        .iter()
        .filter_map(|c| {
            c.get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn extract_reasoning_text(item: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for field in ["summary", "content"] {
        if let Some(arr) = item.get(field).and_then(Value::as_array) {
            for entry in arr {
                if let Some(s) = entry.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                } else if let Some(s) = entry.get("text").and_then(Value::as_str) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        parts.push(trimmed.to_owned());
                    }
                }
            }
        }
        if !parts.is_empty() {
            break;
        }
    }
    parts.join("\n\n")
}

fn parse_plan_steps(params: &Value) -> Vec<PlanStep> {
    let Some(arr) = params.get("plan").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(idx, step)| {
            let title = step
                .get("step")
                .or_else(|| step.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let status = match step
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("pending")
            {
                "inProgress" | "in_progress" => PlanStepStatus::InProgress,
                "completed" => PlanStepStatus::Completed,
                "skipped" => PlanStepStatus::Skipped,
                _ => PlanStepStatus::Pending,
            };
            Some(PlanStep {
                id: Some(format!("step_{idx}")),
                title,
                status,
            })
        })
        .collect()
}

fn parse_rate_limit_events(params: &Value) -> Vec<AgentEvent> {
    let Some(rl) = params.get("rateLimits") else {
        return Vec::new();
    };
    let plan = rl
        .get("planType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "unknown")
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => s.to_owned(),
            }
        });

    let mut out = Vec::new();
    for (field, id, default_kind, default_label) in [
        (
            "primary",
            "five_hour",
            AgentUsageWindowKind::Session,
            "5 小时会话",
        ),
        (
            "secondary",
            "weekly",
            AgentUsageWindowKind::Weekly,
            "每周限额",
        ),
    ] {
        let Some(win) = rl.get(field).filter(|v| v.is_object()) else {
            continue;
        };
        let Some(used_pct) = win.get("usedPercent").and_then(Value::as_f64) else {
            continue;
        };
        let duration_mins = win
            .get("windowDurationMins")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        let resets_at_ms = win.get("resetsAt").and_then(Value::as_i64).map(|ts| {
            if ts > 0 && ts < 10_000_000_000 {
                ts.saturating_mul(1000)
            } else {
                ts
            }
        });
        let (kind, label) = match duration_mins {
            Some(m) if m >= 7 * 24 * 60 - 60 => (AgentUsageWindowKind::Weekly, "每周限额"),
            Some(m) if m <= 360 => (AgentUsageWindowKind::Session, "5 小时会话"),
            _ => (default_kind, default_label),
        };
        out.push(AgentEvent::RateLimitObserved {
            window: AgentUsageWindow {
                id: id.to_owned(),
                kind,
                label: label.to_owned(),
                used_percent: (used_pct.clamp(0.0, 100.0) * 10.0).round() / 10.0,
                resets_at_ms,
                window_duration_mins: duration_mins,
            },
            plan: plan.clone(),
        });
    }
    out
}

fn is_benign_codex_advisory_warning(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("configured service tier") && lower.contains("will be omitted from requests")
}

/// Summarizes an MCP `mcpToolCall` result for timeline persistence without dumping raw Base64
/// image blobs into SQLite `thread_events` or Mobile sync payloads.
fn summarize_mcp_tool_result(value: &Value) -> String {
    if let Some(content) = value.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for block in content {
            let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
            if block_type.eq_ignore_ascii_case("image") {
                let mime = block
                    .get("mimeType")
                    .or_else(|| block.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                let approx_kib = block
                    .get("data")
                    .and_then(Value::as_str)
                    .map(|s| ((s.len() * 3) / 4).div_ceil(1024))
                    .unwrap_or(0);
                parts.push(format!("[image: {mime}, ~{approx_kib} KiB]"));
            } else if let Some(text) = block.get("text").and_then(Value::as_str) {
                parts.push(text.to_owned());
            } else if let Some(s) = block.as_str() {
                parts.push(s.to_owned());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }

    let sanitized = strip_large_base64_fields(value);
    serde_json::to_string_pretty(&sanitized).unwrap_or_else(|_| sanitized.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_streaming_text_reasoning_tools_usage_and_completion() {
        let mut norm = CodexTurnNormalizer::new("th_1".into(), Some("gpt-5.4".into()));

        let evs = norm.handle_notification(
            "item/reasoning/summaryTextDelta",
            &json!({"threadId": "th_1", "itemId": "r1", "delta": "Checking files"}),
        );
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::Delta { kind: DeltaKind::Reasoning, delta, .. }] if delta == "Checking files"
        ));

        let evs = norm.handle_notification(
            "item/started",
            &json!({
                "threadId": "th_1",
                "item": {"id": "cmd_1", "type": "commandExecution", "command": "cargo test", "cwd": "/tmp"}
            }),
        );
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::ToolStarted { tool_id, tool_name, .. }] if tool_id == "cmd_1" && tool_name == "Bash"
        ));

        let evs = norm.handle_notification(
            "item/completed",
            &json!({
                "threadId": "th_1",
                "item": {"id": "cmd_1", "type": "commandExecution", "status": "completed", "exitCode": 0, "aggregatedOutput": "ok"}
            }),
        );
        assert!(matches!(
            evs.as_slice(),
            [AgentEvent::ToolCompleted { tool_id, is_error: false, .. }] if tool_id == "cmd_1"
        ));

        let evs = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th_1",
                "tokenUsage": {
                    "modelContextWindow": 400000,
                    "total": {"inputTokens": 50000, "cachedInputTokens": 40000, "cacheWriteInputTokens": 2000, "outputTokens": 1200, "reasoningOutputTokens": 400},
                    "last": {"inputTokens": 30000, "cachedInputTokens": 25000, "cacheWriteInputTokens": 1000, "outputTokens": 600, "reasoningOutputTokens": 200}
                }
            }),
        );
        let [AgentEvent::ContextUsageUpdated(live)] = evs.as_slice() else {
            panic!("missing live usage");
        };
        assert_eq!(live.input_tokens + live.cached_input_tokens, 50_000);
        assert_eq!(live.last_cache_read_tokens, Some(25_000));
        assert_eq!(live.last_cache_creation_tokens, Some(1_000));
        assert_eq!(live.effective_context_used(), 30_000);
        let usage = norm.final_usage().unwrap();
        assert_eq!(usage.input_tokens, 8000);
        assert_eq!(usage.cached_input_tokens, 40000);
        assert_eq!(usage.cache_creation_tokens, 2000);
        assert_eq!(usage.context_used_tokens, Some(30000));
        assert_eq!(usage.context_window, Some(400000));
        assert_eq!(usage.model_id, None);
        assert!(
            norm.handle_notification(
                "model/rerouted",
                &json!({"threadId": "another-thread", "toModel": "unrelated"}),
            )
            .is_empty()
        );
        assert_eq!(
            norm.handle_notification(
                "model/rerouted",
                &json!({"threadId": "th_1", "toModel": "gpt-observed"}),
            ),
            vec![AgentEvent::ModelObserved {
                model_id: "gpt-observed".into(),
            }]
        );
        assert_eq!(
            norm.final_usage()
                .and_then(|usage| usage.model_id)
                .as_deref(),
            Some("gpt-observed")
        );

        norm.handle_notification(
            "turn/completed",
            &json!({"threadId": "th_1", "turn": {"id": "turn_1", "status": "completed"}}),
        );
        assert_eq!(norm.terminal_status(), Some(&CodexTurnStatus::Completed));
    }

    #[test]
    fn total_only_usage_preserves_writes_in_live_and_persisted_context() {
        let mut norm = CodexTurnNormalizer::new("th_1".into(), None);
        for input in [50_000, 52_000] {
            let events = norm.handle_notification(
                "thread/tokenUsage/updated",
                &json!({
                    "threadId": "th_1",
                    "tokenUsage": {
                        "total": {"inputTokens": input, "cachedInputTokens": 40000, "cacheWriteInputTokens": 2000}
                    }
                }),
            );
            let [AgentEvent::ContextUsageUpdated(live)] = events.as_slice() else {
                panic!("missing live usage");
            };
            assert_eq!(live.effective_context_used(), input);
            let persisted = norm.final_usage().unwrap();
            assert_eq!(persisted.effective_context_used(), input);
            assert_eq!(persisted.cached_input_tokens, 40_000);
            assert_eq!(persisted.cache_creation_tokens, 2_000);
        }
    }

    #[test]
    fn suppresses_child_collab_thread_notifications() {
        let mut norm = CodexTurnNormalizer::new("parent_th".into(), None);
        norm.handle_notification(
            "item/started",
            &json!({
                "threadId": "parent_th",
                "item": {
                    "id": "sub_1",
                    "type": "collabAgentToolCall",
                    "tool": "spawn_agent",
                    "receiverThreadIds": ["child_th"],
                    "prompt": "inspect tests"
                }
            }),
        );
        let evs = norm.handle_notification(
            "turn/completed",
            &json!({"threadId": "child_th", "turn": {"id": "t_child", "status": "completed"}}),
        );
        assert!(evs.is_empty());
        assert_eq!(norm.terminal_status(), None);
    }

    #[test]
    fn suppresses_benign_service_tier_advisory_warning_but_keeps_actionable_warnings() {
        let mut norm = CodexTurnNormalizer::new("th_1".into(), None);
        let benign = norm.handle_notification(
            "warning",
            &json!({
                "threadId": "th_1",
                "message": "Configured service tier `ultrafast` is not advertised as supported for model `opencode-go/deepseek-v4.1-flash` and will be omitted from requests."
            }),
        );
        assert_eq!(benign, vec![AgentEvent::Activity]);

        let actionable = norm.handle_notification(
            "warning",
            &json!({
                "threadId": "th_1",
                "message": "Workspace sandbox degraded to read-only"
            }),
        );
        assert!(matches!(
            actionable.as_slice(),
            [AgentEvent::Notice {
                level: Some(NoticeLevel::Warning),
                message,
                ..
            }] if message == "Workspace sandbox degraded to read-only"
        ));
    }

    #[test]
    fn codex_compact_turn_disambiguates_zero_spend_tokens_and_dedups_boundary() {
        let mut norm = CodexTurnNormalizer::new_compact(
            "th_codex_1".into(),
            Some("gpt-5.4".into()),
            Some(92_000),
        );

        // 1. `item/started` with `contextCompaction` starts compaction tracking.
        let started = norm.handle_notification(
            "item/started",
            &json!({
                "threadId": "th_codex_1",
                "item": { "id": "cmp_1", "type": "contextCompaction" }
            }),
        );
        assert!(started.iter().all(|e| matches!(e, AgentEvent::Activity)));

        // 2. First `thread/tokenUsage/updated` increases cumulative total (summarization spend)
        //    -> must NOT be treated as compacted post_tokens!
        let spend_ev = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th_codex_1",
                "tokenUsage": {
                    "modelContextWindow": 258_400,
                    "total": { "totalTokens": 100_000, "inputTokens": 95_000, "outputTokens": 5_000 },
                    "last": { "totalTokens": 95_000, "inputTokens": 92_000, "outputTokens": 3_000 }
                }
            }),
        );
        assert!(spend_ev.iter().all(|e| matches!(e, AgentEvent::Activity)));

        // 3. Second `thread/tokenUsage/updated` has unchanged `total.totalTokens` (100_000)
        //    and lower `last.totalTokens` (14_500, with `inputTokens: 0` matching real codex 0.173)
        //    -> exact Orca zero-spend post-compaction size!
        let post_ev = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "th_codex_1",
                "tokenUsage": {
                    "modelContextWindow": 258_400,
                    "total": { "totalTokens": 100_000, "inputTokens": 95_000, "outputTokens": 5_000 },
                    "last": { "totalTokens": 14_500, "inputTokens": 0, "cachedInputTokens": 0, "outputTokens": 0 }
                }
            }),
        );
        assert!(post_ev.iter().all(|e| matches!(e, AgentEvent::Activity)));

        // 4. `item/completed` emits single `ContextCompacted` with `pre=92_000, post=14_500`.
        let completed = norm.handle_notification(
            "item/completed",
            &json!({
                "threadId": "th_codex_1",
                "item": { "id": "cmp_1", "type": "contextCompaction" }
            }),
        );
        assert!(matches!(
            completed.as_slice(),
            [AgentEvent::ContextCompacted {
                pre_tokens: Some(92_000),
                post_tokens: Some(14_500),
                usage_fresh: true,
                ..
            }]
        ));
        assert!(norm.saw_compaction());

        // 5. Subsequent `thread/compacted` notification for the same compaction is deduplicated.
        let dup =
            norm.handle_notification("thread/compacted", &json!({ "threadId": "th_codex_1" }));
        assert!(dup.iter().all(|e| matches!(e, AgentEvent::Activity)));
    }

    #[test]
    fn codex_compact_turn_matches_empirical_codex_0173_three_frame_trace() {
        let mut norm = CodexTurnNormalizer::new_compact(
            "01a245b9-e8ec-72d2-b850-c817543b1ce4".into(),
            None,
            None,
        );
        let _ = norm.handle_notification(
            "item/started",
            &json!({
                "threadId": "01a245b9-e8ec-72d2-b850-c817543b1ce4",
                "item": { "type": "contextCompaction", "id": "cmp_real" }
            }),
        );
        // Frame 1: pre-compaction baseline (102,154)
        let _ = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "01a245b9-e8ec-72d2-b850-c817543b1ce4",
                "tokenUsage": {
                    "total": { "totalTokens": 102154, "inputTokens": 102125, "cachedInputTokens": 64, "outputTokens": 29 },
                    "last": { "totalTokens": 102154, "inputTokens": 102125, "cachedInputTokens": 64, "outputTokens": 29 }
                }
            }),
        );
        // Frame 2: summarization call spend (+3,386 -> total 105,540)
        let _ = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "01a245b9-e8ec-72d2-b850-c817543b1ce4",
                "tokenUsage": {
                    "total": { "totalTokens": 105540, "inputTokens": 105158, "cachedInputTokens": 64, "outputTokens": 382 },
                    "last": { "totalTokens": 3386, "inputTokens": 3033, "cachedInputTokens": 0, "outputTokens": 353 }
                }
            }),
        );
        // Frame 3: zero-spend post-compaction estimate (total unchanged 105,540, last.totalTokens=6421, inputTokens=0)
        let _ = norm.handle_notification(
            "thread/tokenUsage/updated",
            &json!({
                "threadId": "01a245b9-e8ec-72d2-b850-c817543b1ce4",
                "tokenUsage": {
                    "total": { "totalTokens": 105540, "inputTokens": 105158, "cachedInputTokens": 64, "outputTokens": 382 },
                    "last": { "totalTokens": 6421, "inputTokens": 0, "cachedInputTokens": 0, "outputTokens": 0 }
                }
            }),
        );
        let done = norm.handle_notification(
            "item/completed",
            &json!({
                "threadId": "01a245b9-e8ec-72d2-b850-c817543b1ce4",
                "item": { "type": "contextCompaction", "id": "cmp_real" }
            }),
        );
        assert!(matches!(
            done.as_slice(),
            [AgentEvent::ContextCompacted {
                pre_tokens: Some(102_125),
                post_tokens: Some(6_421),
                usage_fresh: true,
                ..
            }]
        ));
    }
}
