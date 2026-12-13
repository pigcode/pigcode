//! Explicit settings on a Claude instance. A manual reminder is never allowed
//! to issue a background command or take over a different account's thread.
use super::{DesktopState, HomeView};
use pigcode_protocol::domain::{
    CLAUDE_COMPACT_RANGE, CLAUDE_IDLE_MIN_TOKENS, ClaudeIdleCompaction,
};
use pigcode_protocol::{AgentConfigSummary, HostId, ThreadId, ThreadStatus};
use rune::TextEdit;
use serde_json::{Map, Value, json};

#[derive(Default)]
pub struct ClaudeCompactionDraft {
    pub window: TextEdit,
    pub idle: ClaudeIdleCompaction,
}

impl ClaudeCompactionDraft {
    pub fn from_config(config: Option<&AgentConfigSummary>) -> Self {
        Self {
            window: TextEdit::new(
                config
                    .and_then(|cfg| cfg.auto_compact_window)
                    .map(|n| n.to_string())
                    .unwrap_or_default(),
            ),
            idle: config
                .and_then(|cfg| cfg.idle_compaction)
                .unwrap_or_default(),
        }
    }

    pub fn settings(&self) -> Result<Option<u32>, String> {
        let s = self.window.text.trim();
        if s.is_empty() {
            return Ok(None);
        }
        s.parse::<u32>()
            .ok()
            .filter(|v| CLAUDE_COMPACT_RANGE.contains(v) && v.to_string() == s)
            .map(Some)
            .ok_or_else(|| "自动压缩阈值需为 100000 至 1000000 之间的整数".into())
    }

    pub fn changed(&self, config: Option<&AgentConfigSummary>) -> bool {
        self.settings().ok() != Some(config.and_then(|c| c.auto_compact_window))
            || self.idle != config.and_then(|c| c.idle_compaction).unwrap_or_default()
    }

    pub fn patch(&self, config: Option<&AgentConfigSummary>) -> Result<Map<String, Value>, String> {
        let mut map = Map::new();
        let window = self.settings()?;
        if window != config.and_then(|c| c.auto_compact_window) {
            map.insert("autoCompactWindow".to_owned(), json!(window));
        }
        if self.idle != config.and_then(|c| c.idle_compaction).unwrap_or_default() {
            map.insert("idleCompaction".to_owned(), json!(self.idle));
        }
        Ok(map)
    }
}

impl DesktopState {
    pub fn claude_compaction_supported(&self) -> bool {
        self.settings
            .agent_setup
            .catalog
            .as_ref()
            .is_some_and(|catalog| {
                catalog.drivers.iter().any(|d| {
                    d.driver_kind == "claudeAgent"
                        && d.capabilities.iter().any(|k| k == "claudeCompaction")
                })
            })
    }

    pub fn idle_compaction_reminder(&self, now: i64) -> Option<(HostId, ThreadId, i64)> {
        let HomeView::Thread(tid) = &self.home_view else {
            return None;
        };
        let thread_id = ThreadId(tid.clone());
        let thread = self.store.thread(&thread_id)?;
        let usage = self.store.timeline(&thread_id)?.context_usage.as_ref()?;
        let updated = usage.updated_at_ms?;
        if usage.context_used_tokens < CLAUDE_IDLE_MIN_TOKENS
            || thread.archived
            || thread.pending_kind.is_some()
            || thread.status != ThreadStatus::Completed
            || thread.parent_thread_id.is_some()
            || thread.default_agent_id != "claude"
            || thread.last_agent_id.as_deref() != Some("claude")
            || thread
                .last_run_id
                .as_ref()
                .is_some_and(|id| id.0.starts_with("run_compact_"))
            || self.is_active_thread_running()
        {
            return None;
        }
        let id = thread.default_instance_id.as_deref().unwrap_or("claude");
        if self
            .selected_instance_id
            .as_deref()
            .is_some_and(|selected| selected != id)
        {
            return None;
        }
        let instance = self
            .project_agent_options(&thread.host_id.0, Some(&thread.project_id.0))
            .iter()
            .find(|i| i.id == id && i.agent_id == "claude" && i.is_selectable())?;
        if instance
            .config_summary
            .as_ref()
            .and_then(|c| c.idle_compaction)
            == Some(ClaudeIdleCompaction::Off)
        {
            return None;
        }
        // For old hosts with no TTL, wait an hour and only suggest the native action.
        let when = usage
            .prompt_cache_expires_at_ms
            .unwrap_or_else(|| updated.saturating_add(3_600_000));
        let key = (thread.host_id.clone(), thread.id.clone(), updated);
        (now >= when && self.dismissed_claude_compaction.as_ref() != Some(&key)).then_some(key)
    }
}
