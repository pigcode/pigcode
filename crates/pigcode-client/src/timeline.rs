//! Per-thread event timeline reducer, live streaming delta buffer, pending request tracker,
//! and UI-ready timeline projection.

use std::collections::{BTreeMap, HashSet};

use pigcode_protocol::methods::{ThreadEventsResult, ThreadSubscribeResult};
use pigcode_protocol::{
    CheckpointId, CheckpointPhase, CheckpointSummary, DeltaKind, ImageAttachmentRef, NoticeLevel,
    PendingRequestKind, PendingRequestView, PlanStep, QuestionAnswer, QuestionItem, RequestId,
    RunId, RunStatus, RunSummary, SkillRef, ThreadContextUsage, ThreadEvent, ThreadEventPayload,
    ThreadId,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Lifecycle status of a projected conversation turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStatus {
    Queued,
    Running,
    Waiting,
    Completed,
    Failed,
    Interrupted,
}

impl TurnStatus {
    /// Returns `true` once the turn has reached a terminal outcome.
    #[must_use]
    pub const fn is_ended(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Interrupted)
    }
}

/// Execution status of a tool or subagent invocation inside a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Completed,
    Error,
    Stopped,
}

/// Semantic family of a tool call, matching `pigcode-electron`'s `tool-identity.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolFamily {
    FileRead,
    FileWrite,
    Search,
    WebFetch,
    Shell,
    Browser,
    ComputerUse,
    Mcp,
    Skill,
    Subagent,
    Todo,
    TaskOutput,
    TaskStop,
    Question,
    SwitchMode,
    PlanGuidance,
    Message,
    Unknown,
}

/// Summary-group bucket for consecutive tool calls (`Explore` / `Run` / `Change`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryCategory {
    Explore,
    Run,
    Change,
}

/// Representative icon priority for a collapsed [`WorkEntry::SummaryGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryIconKind {
    Browser,
    ComputerUse,
    Change,
    Run,
    Explore,
    Reasoning,
}

/// Single tool invocation projected into a [`ProjectedTurn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnToolCall {
    pub id: String,
    pub name: String,
    pub summary: Option<String>,
    pub command: Option<String>,
    pub file_path: Option<String>,
    pub output: Option<String>,
    pub status: ToolStatus,
    pub pending_approval: bool,
}

/// Nested subagent invocation projected into a [`ProjectedTurn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnSubagentCall {
    pub tool_id: String,
    pub name: Option<String>,
    pub prompt: Option<String>,
    pub summary: Option<String>,
    pub status: ToolStatus,
    pub child_thread_id: Option<ThreadId>,
    pub target_agent_id: Option<String>,
    pub target_model_id: Option<String>,
    pub isolation: Option<String>,
}

/// Interactive question request/answer pair projected into a [`ProjectedTurn`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnQuestionItem {
    pub request_id: RequestId,
    pub questions: Vec<QuestionItem>,
    pub answers: Vec<QuestionAnswer>,
}

/// Ordered process item belonging to a turn's `work` list (Layer 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnWorkItem {
    Message {
        key: String,
        seq: u64,
        text: String,
    },
    Reasoning {
        key: String,
        seq: Option<u64>,
        text: String,
        streaming: bool,
    },
    Tool {
        key: String,
        tool: TurnToolCall,
    },
    Subagent {
        key: String,
        subagent: TurnSubagentCall,
    },
    Question {
        key: String,
        question: TurnQuestionItem,
    },
}

impl TurnWorkItem {
    /// Stable item key used for UI reconciliation and independent collapse state.
    #[must_use]
    pub fn key(&self) -> &str {
        match self {
            Self::Message { key, .. }
            | Self::Reasoning { key, .. }
            | Self::Tool { key, .. }
            | Self::Subagent { key, .. }
            | Self::Question { key, .. } => key,
        }
    }
}

/// Final assistant answer rendered outside the collapsible `work` region of a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnAnswer {
    pub seq: Option<u64>,
    pub text: String,
    pub streaming: bool,
}

/// Canonical notice key emitted by `pigcode-host` when a run stays silent past `stall_timeout`.
pub const RUN_STALLED_NOTICE_KEY: &str = "run.stalled";

/// System notice rendered outside the collapsible `work` region so it remains visible when collapsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnNotice {
    pub key: String,
    /// Optional semantic notice key from `ThreadEventPayload::Notice.key` (e.g. `"run.stalled"`).
    pub notice_key: Option<String>,
    pub level: NoticeLevel,
    pub message: String,
    /// `true` when subsequent forward activity or clean completion has superseded a transient
    /// notice (such as `"run.stalled"`).
    pub resolved: bool,
}

impl TurnNotice {
    /// Returns `true` when this notice is a scheduler stall alert (`"run.stalled"` or its legacy
    /// persisted English message format).
    #[must_use]
    pub fn is_stall_notice(&self) -> bool {
        self.notice_key.as_deref() == Some(RUN_STALLED_NOTICE_KEY)
            || self.message.contains("has produced no events for ")
    }
}

/// Checkpoint recorded for a turn (kept outside `work` so checkpoints never split summary groups).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnCheckpoint {
    pub checkpoint_id: CheckpointId,
    pub phase: CheckpointPhase,
    pub label: Option<String>,
}

/// Per-file added/removed line stats extracted from completed `FileWrite` tools in a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnFileChange {
    pub path: String,
    pub added: usize,
    pub removed: usize,
}

/// Metadata extracted when a turn's `user_text` is an internal system wakeup prompt
/// synthesized by Pigcode's cross-agent delegation reactor (`[子代理完成通知]` / `[子代理提问通知]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentWakeupInfo {
    /// Concise Chinese one-line label for the quiet transition strip and turn navigator.
    pub label: String,
    /// `true` when woken by a child subagent's pending `AskUserQuestion`.
    pub is_question: bool,
    /// Number of subagents referenced in this wakeup notification.
    pub task_count: usize,
}

/// Electron-faithful two-layer turn projection: user message + collapsible `work` + final `answer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectedTurn {
    pub key: String,
    pub run_id: Option<RunId>,
    pub status: TurnStatus,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub user_seq: Option<u64>,
    pub user_text: Option<String>,
    pub user_attachments: Vec<ImageAttachmentRef>,
    pub user_skill_refs: Vec<SkillRef>,
    pub work: Vec<TurnWorkItem>,
    pub answer: Option<TurnAnswer>,
    pub notices: Vec<TurnNotice>,
    pub error: Option<String>,
    pub interrupted_reason: Option<String>,
    pub files: Vec<TurnFileChange>,
    pub checkpoints: Vec<TurnCheckpoint>,
}

impl ProjectedTurn {
    /// Returns `true` when this turn carries user text, image attachments, and/or skill references.
    #[must_use]
    pub fn has_user_message(&self) -> bool {
        self.user_text.is_some()
            || !self.user_attachments.is_empty()
            || !self.user_skill_refs.is_empty()
    }

    /// Returns `true` when this turn represents a native asynchronous `/compact` run
    /// (`run_compact_<uuid>`) rather than a regular user prompt turn.
    #[must_use]
    pub fn is_compaction(&self) -> bool {
        !self.has_user_message()
            && self
                .run_id
                .as_ref()
                .is_some_and(|rid| rid.0.starts_with("run_compact_"))
    }

    /// Returns `true` when Layer 1 (`work`) must stay expanded and non-toggleable.
    ///
    /// Matches `pigcode-electron`'s `turn-view.tsx`: active, failed, interrupted, or answerless
    /// turns keep their work trace open; completed turns with a final answer collapse by default.
    #[must_use]
    pub fn is_work_forced_open(&self) -> bool {
        !self.status.is_ended()
            || matches!(self.status, TurnStatus::Failed | TurnStatus::Interrupted)
            || (self.answer.is_none() && !self.work.is_empty())
    }

    /// Returns `true` when the outer `WorkHeader` is user-toggleable.
    #[must_use]
    pub fn can_toggle_work(&self) -> bool {
        !self.work.is_empty() && !self.is_work_forced_open()
    }

    /// Elapsed turn duration in whole seconds when both timestamps are valid RFC 3339 strings.
    #[must_use]
    pub fn elapsed_secs(&self) -> Option<u64> {
        turn_elapsed_secs(self.started_at.as_deref(), self.ended_at.as_deref())
    }

    /// Returns `(first_baseline, last_final)` checkpoint IDs for this turn when both exist.
    #[must_use]
    pub fn checkpoint_pair(&self) -> Option<(&CheckpointId, &CheckpointId)> {
        let baseline = self
            .checkpoints
            .iter()
            .find(|cp| cp.phase == CheckpointPhase::Baseline)
            .map(|cp| &cp.checkpoint_id)?;
        let final_cp = self
            .checkpoints
            .iter()
            .rev()
            .find(|cp| cp.phase == CheckpointPhase::Final)
            .map(|cp| &cp.checkpoint_id)?;
        Some((baseline, final_cp))
    }

    /// Groups consecutive summary-eligible reasoning and tool items into [`WorkEntry::SummaryGroup`]s.
    #[must_use]
    pub fn grouped_work(&self) -> Vec<WorkEntry> {
        group_summaries(&self.work)
    }

    /// Groups work items while optionally excluding promoted cross-agent delegated subagent cards
    /// (`child_thread_id.is_some()`) that render permanently outside the collapsible work region.
    #[must_use]
    pub fn grouped_work_excluding_promoted_subagents(&self) -> Vec<WorkEntry> {
        let filtered: Vec<TurnWorkItem> = self
            .work
            .iter()
            .filter(|item| {
                !matches!(
                    item,
                    TurnWorkItem::Subagent { subagent, .. } if subagent.child_thread_id.is_some()
                )
            })
            .cloned()
            .collect();
        group_summaries(&filtered)
    }

    /// Returns all cross-agent delegated subagent calls (`child_thread_id.is_some()`) in this turn
    /// so UI layers can render them as first-class persistent cards outside the collapsed trace.
    #[must_use]
    pub fn delegated_subagents(&self) -> Vec<&TurnSubagentCall> {
        self.work
            .iter()
            .filter_map(|item| match item {
                TurnWorkItem::Subagent { subagent, .. } if subagent.child_thread_id.is_some() => {
                    Some(subagent)
                }
                _ => None,
            })
            .collect()
    }

    /// Returns `true` when this turn contains work items beyond promoted cross-agent subagent cards.
    #[must_use]
    pub fn has_non_promoted_work(&self) -> bool {
        self.work.iter().any(|item| {
            !matches!(
                item,
                TurnWorkItem::Subagent { subagent, .. } if subagent.child_thread_id.is_some()
            )
        })
    }

    /// Detects whether this turn was triggered by Pigcode's automatic cross-agent subagent
    /// completion or question wakeup reactor rather than direct user input.
    #[must_use]
    pub fn subagent_wakeup_info(&self) -> Option<SubagentWakeupInfo> {
        let raw = self.user_text.as_deref()?.trim();
        if raw.starts_with("[子代理完成通知]") {
            let titles = extract_wakeup_titles(raw);
            let count = titles.len().max(1);
            let label = match titles.as_slice() {
                [single] => format!("子代理「{single}」已完成 · 自动唤醒继续处理"),
                many if many.len() > 1 => {
                    format!("{} 个子代理已完成 · 自动唤醒继续处理", many.len())
                }
                _ => "子代理已完成 · 自动唤醒继续处理".to_owned(),
            };
            return Some(SubagentWakeupInfo {
                label,
                is_question: false,
                task_count: count,
            });
        }
        if raw.starts_with("[子代理提问通知]") {
            let title = extract_wakeup_question_title(raw);
            let label = match title {
                Some(t) => format!("子代理「{t}」提出待确认问题 · 自动唤醒"),
                None => "子代理提出待确认问题 · 自动唤醒".to_owned(),
            };
            return Some(SubagentWakeupInfo {
                label,
                is_question: true,
                task_count: 1,
            });
        }
        None
    }
}

fn extract_wakeup_titles(raw: &str) -> Vec<String> {
    let mut titles = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        // New inline format: `<subagent_result task_id="..." title="..." ...>`
        if let Some(rest) = trimmed.strip_prefix("<subagent_result")
            && let Some(title) = extract_quoted_attr(rest, "title=\"")
        {
            titles.push(title);
            continue;
        }
        // Legacy format: `- task_id=... title="..."`
        if trimmed.starts_with("- task_id=")
            && let Some(title) = extract_quoted_attr(trimmed, "title=\"")
        {
            titles.push(title);
        }
    }
    titles
}

fn extract_wakeup_question_title(raw: &str) -> Option<String> {
    if let Some(start) = raw.find('「') {
        let rest = &raw[start + '「'.len_utf8()..];
        if let Some(end) = rest.find('」') {
            let title = rest[..end].trim();
            if !title.is_empty() {
                return Some(title.to_owned());
            }
        }
    }
    extract_quoted_attr(raw, "title=\"")
}

fn extract_quoted_attr(haystack: &str, key: &str) -> Option<String> {
    let idx = haystack.find(key)?;
    let rest = &haystack[idx + key.len()..];
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    (!val.is_empty()).then(|| val.to_owned())
}

/// Entry inside a turn's Layer 2 work list after [`group_summaries`] folding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkEntry {
    Item(TurnWorkItem),
    SummaryGroup {
        key: String,
        items: Vec<TurnWorkItem>,
    },
}

/// Aggregated action statistics for a [`WorkEntry::SummaryGroup`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryCounts {
    pub explore: usize,
    pub run: usize,
    pub browser: usize,
    pub computer_use: usize,
    pub computer_use_app: Option<String>,
    pub files: Vec<String>,
    pub unresolved: usize,
}

impl SummaryCounts {
    /// Total counted tool actions (excluding reasoning items).
    #[must_use]
    pub fn total_actions(&self) -> usize {
        self.explore
            + self.run
            + self.browser
            + self.computer_use
            + self.files.len()
            + self.unresolved
    }
}

/// Inline screenshot attachment reference extracted from a Browser Use or Computer Use tool output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolScreenshotAttachment {
    pub attachment_id: String,
    pub image_size: Option<[u32; 2]>,
    pub label: Option<String>,
}

/// Single tool invocation merged from `ToolStarted` + live `DeltaKind::Tool` + `ToolCompleted`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolTraceItem {
    pub tool_id: String,
    pub tool_name: String,
    pub summary: Option<String>,
    pub file_path: Option<String>,
    pub output: Option<String>,
    pub completed: bool,
    pub is_error: bool,
}

/// High-level render-ready timeline item projected from raw [`ThreadEvent`]s + live stream buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineItem {
    UserMessage {
        seq: u64,
        text: String,
        attachments: Vec<ImageAttachmentRef>,
        skill_refs: Vec<SkillRef>,
    },
    Reasoning {
        text: String,
        streaming: bool,
    },
    AssistantMessage {
        seq: Option<u64>,
        text: String,
        streaming: bool,
    },
    ToolGroup {
        items: Vec<ToolTraceItem>,
    },
    Subagent {
        tool_id: String,
        name: Option<String>,
        prompt: Option<String>,
        summary: Option<String>,
        completed: bool,
        is_error: bool,
    },
    Checkpoint {
        checkpoint_id: CheckpointId,
        phase: CheckpointPhase,
        label: Option<String>,
    },
    Notice {
        level: NoticeLevel,
        message: String,
    },
    RunFailed {
        message: String,
    },
    RunInterrupted {
        reason: Option<String>,
    },
}

/// Persisted + live streaming timeline state for one thread.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTimeline {
    pub events: Vec<ThreadEvent>,
    pub latest_seq: u64,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<RunSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<ThreadContextUsage>,
    #[serde(default)]
    pub checkpoints: Vec<CheckpointSummary>,
    #[serde(default)]
    pub plan_steps: Vec<PlanStep>,
    #[serde(default)]
    pub pending_requests: Vec<PendingRequestView>,
    #[serde(skip)]
    pub streaming_run_id: Option<RunId>,
    #[serde(skip)]
    pub streaming_revision: u64,
    #[serde(skip)]
    pub streaming_text: String,
    #[serde(skip)]
    pub streaming_reasoning: String,
    #[serde(skip)]
    pub streaming_tool_outputs: BTreeMap<String, String>,
}

impl ThreadTimeline {
    /// Clone only the persisted tail. In-progress deltas can be far larger
    /// than the final answer and do not belong in a disconnected snapshot.
    pub(crate) fn offline_tail(&self) -> Self {
        const OFFLINE_EVENTS: usize = 200;
        let start = self.events.len().saturating_sub(OFFLINE_EVENTS);
        Self {
            events: self.events[start..].to_vec(),
            latest_seq: self.latest_seq,
            has_more: start > 0 || self.has_more,
            active_run: self.active_run.clone(),
            context_usage: self.context_usage.clone(),
            checkpoints: self.checkpoints.clone(),
            plan_steps: self.plan_steps.clone(),
            pending_requests: self.pending_requests.clone(),
            ..Self::default()
        }
    }

    /// Applies the initial/catch-up snapshot returned by `thread.subscribe`.
    pub fn apply_subscribe_snapshot(&mut self, res: ThreadSubscribeResult) {
        // A paged tail ends at the host tip. Keep older cached pages only when the
        // boundary is known to overlap: seq is global and gaps are not evidence of
        // missing events. With a disjoint cache, paging must start from the new tail.
        let mut has_more = res.has_more;
        if res.has_more
            && res.events.last().is_some_and(|ev| ev.seq == res.latest_seq)
            && let Some(first) = res.events.first()
        {
            match self.events.binary_search_by_key(&first.seq, |ev| ev.seq) {
                Ok(0) => {}
                Ok(_) => has_more = self.has_more,
                Err(start) => {
                    self.events.drain(..start);
                }
            }
        }
        self.merge_events(res.events);
        self.latest_seq = self.latest_seq.max(res.latest_seq);
        self.has_more = has_more;
        // The live feed may arrive before the subscription response. Replay just
        // its lifecycle changes against the host's owner, without replaying text
        // or resetting deltas that arrived after those events.
        self.active_run = res.active_run;
        let start = self.events.partition_point(|ev| ev.seq <= res.latest_seq);
        for ev in &self.events[start..] {
            advance_run(&mut self.active_run, ev);
        }
        if res.context_usage.is_some() {
            self.context_usage = res.context_usage;
        }
        self.rebuild_derived_state();
        if self.active_run.as_ref().map(|run| &run.id) != self.streaming_run_id.as_ref() {
            self.clear_streaming();
        }
    }

    /// Truncates the timeline strictly before `before_seq` after a `thread.rewind` event,
    /// immediately removing rewound user messages, assistant replies, tool traces, and stale plans.
    pub fn apply_rewound(&mut self, before_seq: u64, latest_seq: u64) {
        self.events.retain(|ev| ev.seq < before_seq);
        self.latest_seq = latest_seq;
        self.active_run = None;
        self.clear_streaming();
        self.pending_requests.clear();
        if self.events.is_empty() {
            self.context_usage = None;
            self.has_more = false;
        }
        self.rebuild_derived_state();
    }

    /// Updates the live or post-run context window telemetry for this thread.
    pub fn apply_context_usage(&mut self, usage: ThreadContextUsage) {
        self.context_usage = Some(usage);
    }

    /// Applies a backward/forward page returned by `thread.events`.
    pub fn apply_events_page(&mut self, res: ThreadEventsResult) {
        self.merge_events(res.events);
        self.latest_seq = self.latest_seq.max(res.latest_seq);
        self.has_more = res.has_more;
        self.rebuild_derived_state();
    }

    /// A subscription snapshot and the live stream can overlap. Match the
    /// whole event so corrected payloads at an existing seq can still replace it.
    #[must_use]
    pub fn contains_event(&self, event: &ThreadEvent) -> bool {
        self.events.last().is_some_and(|last| last.seq >= event.seq)
            && self
                .events
                .binary_search_by_key(&event.seq, |ev| ev.seq)
                .is_ok_and(|index| self.events[index] == *event)
    }

    /// Applies one incremental `HostEvent::ThreadEvent`.
    pub fn apply_event(&mut self, event: ThreadEvent) {
        if self.contains_event(&event) {
            return;
        }
        self.latest_seq = self.latest_seq.max(event.seq);
        let owns_stream = event.run_id.is_none() || event.run_id == self.streaming_run_id;
        match &event.payload {
            ThreadEventPayload::RunStarted { .. } if self.streaming_run_id != event.run_id => {
                self.clear_streaming();
            }
            ThreadEventPayload::MessageAssistant {
                parent_tool_use_id: None,
                ..
            } if owns_stream => {
                self.streaming_text.clear();
            }
            ThreadEventPayload::Reasoning {
                parent_tool_use_id: None,
                ..
            } if owns_stream => {
                self.streaming_reasoning.clear();
            }
            ThreadEventPayload::ToolCompleted { tool_id, .. } if owns_stream => {
                let _ = self.streaming_tool_outputs.remove(tool_id);
            }
            ThreadEventPayload::PlanUpdated { steps } => {
                self.plan_steps = steps.clone();
            }
            ThreadEventPayload::ApprovalRequested {
                request_id,
                approval,
            } => {
                if !self.pending_requests.iter().any(|r| &r.id == request_id)
                    && let Some(run_id) = event.run_id.clone()
                {
                    self.pending_requests.push(PendingRequestView {
                        id: request_id.clone(),
                        thread_id: event.thread_id.clone(),
                        run_id,
                        kind: PendingRequestKind::Approval,
                        created_at: event.created_at.clone(),
                        approval: Some(approval.clone()),
                        questions: None,
                    });
                }
            }
            ThreadEventPayload::QuestionRequested {
                request_id,
                questions,
            } => {
                if !self.pending_requests.iter().any(|r| &r.id == request_id)
                    && let Some(run_id) = event.run_id.clone()
                {
                    self.pending_requests.push(PendingRequestView {
                        id: request_id.clone(),
                        thread_id: event.thread_id.clone(),
                        run_id,
                        kind: PendingRequestKind::Question,
                        created_at: event.created_at.clone(),
                        approval: None,
                        questions: Some(questions.clone()),
                    });
                }
            }
            ThreadEventPayload::ApprovalResolved { request_id, .. }
            | ThreadEventPayload::QuestionAnswered { request_id, .. } => {
                self.pending_requests.retain(|r| &r.id != request_id);
            }
            ThreadEventPayload::RunCompleted { .. }
            | ThreadEventPayload::RunFailed { .. }
            | ThreadEventPayload::RunInterrupted { .. } => {
                // Cancelling a follow-up is not a completion of the executing turn.
                let ended = event.run_id.as_ref();
                self.pending_requests
                    .retain(|request| ended.is_some_and(|id| *id != request.run_id));
                if owns_stream {
                    self.clear_streaming();
                }
            }
            _ => {}
        }
        advance_run(&mut self.active_run, &event);
        if matches!(
            event.payload,
            ThreadEventPayload::ApprovalResolved { .. }
                | ThreadEventPayload::QuestionAnswered { .. }
        ) {
            self.restore_waiting_status();
        }
        // Live events normally arrive in sequence. Keep the existing allocation and avoid
        // indexing the whole history again for every new event.
        if self.events.last().is_none_or(|last| last.seq < event.seq) {
            self.events.push(event);
        } else {
            match self.events.binary_search_by_key(&event.seq, |ev| ev.seq) {
                Ok(index) => self.events[index] = event,
                Err(index) => self.events.insert(index, event),
            }
        }
    }

    /// Applies one incremental `HostEvent::ThreadDelta`.
    pub fn apply_delta(
        &mut self,
        run_id: RunId,
        revision: u64,
        kind: DeltaKind,
        delta: &str,
        tool_id: Option<&str>,
    ) {
        if self.streaming_run_id.as_ref() != Some(&run_id) {
            // An old chunk can arrive after a terminal event, or even after another
            // run has started. Check this only on a stream change, never per token.
            if self.active_run.as_ref().is_none_or(|run| run.id != run_id)
                && self.events.iter().rev().any(|event| {
                    event.run_id.as_ref() == Some(&run_id)
                        && matches!(
                            event.payload,
                            ThreadEventPayload::RunCompleted { .. }
                                | ThreadEventPayload::RunFailed { .. }
                                | ThreadEventPayload::RunInterrupted { .. }
                        )
                })
            {
                return;
            }
            self.streaming_run_id = Some(run_id);
            self.streaming_revision = 0;
            self.streaming_text.clear();
            self.streaming_reasoning.clear();
            self.streaming_tool_outputs.clear();
        }
        // The desktop host numbers all delta kinds in one sequence per run.
        // Legacy unnumbered chunks must not reset the last numbered revision.
        if revision != 0 {
            if revision <= self.streaming_revision {
                return;
            }
            self.streaming_revision = revision;
        }
        match kind {
            DeltaKind::Text => self.streaming_text.push_str(delta),
            DeltaKind::Reasoning => self.streaming_reasoning.push_str(delta),
            DeltaKind::Tool => {
                if let Some(tid) = tool_id {
                    self.streaming_tool_outputs
                        .entry(tid.to_owned())
                        .or_default()
                        .push_str(delta);
                }
            }
        }
    }

    /// Records a newly pending approval/question request pushed by the host.
    pub fn apply_request_pending(&mut self, request: PendingRequestView) {
        if let Some(existing) = self
            .pending_requests
            .iter_mut()
            .find(|r| r.id == request.id)
        {
            *existing = request;
        } else {
            self.pending_requests.push(request);
        }
    }

    /// Removes a resolved approval/question request.
    pub fn apply_request_resolved(&mut self, request_id: &RequestId) {
        self.pending_requests.retain(|r| &r.id != request_id);
        if self.pending_requests.is_empty()
            && let Some(run) = &mut self.active_run
            && matches!(
                run.status,
                RunStatus::WaitingApproval | RunStatus::WaitingInput
            )
        {
            run.status = RunStatus::Running;
        }
    }

    /// Returns the first unresolved pending approval or interactive question, if any.
    #[must_use]
    pub fn first_pending_request(&self) -> Option<&PendingRequestView> {
        self.pending_requests.first()
    }

    /// Returns whether this thread has an active queued/running/waiting run.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active_run.is_some()
    }

    /// Clears transient delta buffers.
    pub fn clear_streaming(&mut self) {
        self.streaming_run_id = None;
        self.streaming_revision = 0;
        self.streaming_text.clear();
        self.streaming_reasoning.clear();
        self.streaming_tool_outputs.clear();
    }

    /// Projects raw events + live streaming buffers into UI-ready [`TimelineItem`] entries.
    #[must_use]
    pub fn projected_items(&self) -> Vec<TimelineItem> {
        let mut out: Vec<TimelineItem> = Vec::new();
        // Map tool_id -> (index in `out`, index inside `ToolGroup.items`)
        let mut tool_positions: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        // Map subagent tool_id -> index in `out`
        let mut subagent_positions: BTreeMap<String, usize> = BTreeMap::new();

        for ev in &self.events {
            match &ev.payload {
                ThreadEventPayload::MessageUser {
                    text,
                    attachments,
                    skill_refs,
                } => {
                    out.push(TimelineItem::UserMessage {
                        seq: ev.seq,
                        text: text.clone(),
                        attachments: attachments.clone(),
                        skill_refs: skill_refs.clone(),
                    });
                }
                ThreadEventPayload::Reasoning {
                    text,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_none() && !text.trim().is_empty() {
                        out.push(TimelineItem::Reasoning {
                            text: text.clone(),
                            streaming: false,
                        });
                    }
                }
                ThreadEventPayload::MessageAssistant {
                    text,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_none() && !text.trim().is_empty() {
                        out.push(TimelineItem::AssistantMessage {
                            seq: Some(ev.seq),
                            text: text.clone(),
                            streaming: false,
                        });
                    }
                }
                ThreadEventPayload::ToolStarted {
                    tool_id,
                    tool_name,
                    summary,
                    input,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some() {
                        continue;
                    }
                    let file_path = extract_file_path_from_input(input.as_ref());
                    let live_output = self.streaming_tool_outputs.get(tool_id).cloned();
                    let item = ToolTraceItem {
                        tool_id: tool_id.clone(),
                        tool_name: tool_name.clone(),
                        summary: summary.clone(),
                        file_path,
                        output: live_output,
                        completed: false,
                        is_error: false,
                    };
                    if let Some(TimelineItem::ToolGroup { items }) = out.last_mut() {
                        let item_idx = items.len();
                        items.push(item);
                        tool_positions.insert(tool_id.clone(), (out.len() - 1, item_idx));
                    } else {
                        let out_idx = out.len();
                        out.push(TimelineItem::ToolGroup { items: vec![item] });
                        tool_positions.insert(tool_id.clone(), (out_idx, 0));
                    }
                }
                ThreadEventPayload::ToolCompleted {
                    tool_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some() {
                        continue;
                    }
                    if let Some(&(group_idx, item_idx)) = tool_positions.get(tool_id) {
                        if let Some(TimelineItem::ToolGroup { items }) = out.get_mut(group_idx)
                            && let Some(entry) = items.get_mut(item_idx)
                        {
                            entry.completed = true;
                            entry.is_error = *is_error;
                            if output.is_some() {
                                entry.output = output.clone();
                            }
                        }
                    } else {
                        let item = ToolTraceItem {
                            tool_id: tool_id.clone(),
                            tool_name: tool_name.clone(),
                            summary: None,
                            file_path: None,
                            output: output.clone(),
                            completed: true,
                            is_error: *is_error,
                        };
                        if let Some(TimelineItem::ToolGroup { items }) = out.last_mut() {
                            let item_idx = items.len();
                            items.push(item);
                            tool_positions.insert(tool_id.clone(), (out.len() - 1, item_idx));
                        } else {
                            let out_idx = out.len();
                            out.push(TimelineItem::ToolGroup { items: vec![item] });
                            tool_positions.insert(tool_id.clone(), (out_idx, 0));
                        }
                    }
                }
                ThreadEventPayload::SubagentStarted {
                    tool_id,
                    name,
                    prompt,
                    ..
                } => {
                    let idx = out.len();
                    out.push(TimelineItem::Subagent {
                        tool_id: tool_id.clone(),
                        name: name.clone(),
                        prompt: prompt.clone(),
                        summary: None,
                        completed: false,
                        is_error: false,
                    });
                    subagent_positions.insert(tool_id.clone(), idx);
                }
                ThreadEventPayload::SubagentCompleted {
                    tool_id,
                    is_error,
                    summary,
                    ..
                } => {
                    if let Some(&idx) = subagent_positions.get(tool_id)
                        && let Some(TimelineItem::Subagent {
                            summary: slot_summary,
                            completed,
                            is_error: slot_err,
                            ..
                        }) = out.get_mut(idx)
                    {
                        *completed = true;
                        *slot_err = *is_error;
                        *slot_summary = summary.clone();
                    }
                }
                ThreadEventPayload::CheckpointCreated {
                    checkpoint_id,
                    phase,
                    label,
                } => {
                    out.push(TimelineItem::Checkpoint {
                        checkpoint_id: checkpoint_id.clone(),
                        phase: *phase,
                        label: label.clone(),
                    });
                }
                ThreadEventPayload::Notice { message, level, .. } => {
                    out.push(TimelineItem::Notice {
                        level: level.unwrap_or(NoticeLevel::Info),
                        message: message.clone(),
                    });
                }
                ThreadEventPayload::RunFailed { message, .. } => {
                    out.push(TimelineItem::RunFailed {
                        message: message.clone(),
                    });
                }
                ThreadEventPayload::RunInterrupted { reason } => {
                    out.push(TimelineItem::RunInterrupted {
                        reason: reason.clone(),
                    });
                }
                ThreadEventPayload::RunQueued { .. }
                | ThreadEventPayload::RunStarted { .. }
                | ThreadEventPayload::RunCompleted { .. }
                | ThreadEventPayload::PlanUpdated { .. }
                | ThreadEventPayload::ApprovalRequested { .. }
                | ThreadEventPayload::ApprovalResolved { .. }
                | ThreadEventPayload::QuestionRequested { .. }
                | ThreadEventPayload::QuestionAnswered { .. }
                | ThreadEventPayload::Unknown => {}
            }
        }

        if !self.streaming_reasoning.trim().is_empty() {
            out.push(TimelineItem::Reasoning {
                text: self.streaming_reasoning.clone(),
                streaming: true,
            });
        }
        if !self.streaming_text.trim().is_empty() {
            out.push(TimelineItem::AssistantMessage {
                seq: None,
                text: self.streaming_text.clone(),
                streaming: true,
            });
        }

        out
    }

    /// Projects raw events + live streaming buffers into Electron-faithful two-layer
    /// [`ProjectedTurn`]s (user prompt + collapsible `work` trace + final `answer`).
    #[must_use]
    pub fn projected_turns(&self) -> Vec<ProjectedTurn> {
        let subagent_ids: HashSet<&str> = self
            .events
            .iter()
            .filter_map(|ev| match &ev.payload {
                ThreadEventPayload::SubagentStarted { tool_id, .. } => Some(tool_id.as_str()),
                _ => None,
            })
            .collect();

        let mut builders: Vec<TurnBuilder> = Vec::new();
        let mut run_to_turn: BTreeMap<String, usize> = BTreeMap::new();

        for ev in &self.events {
            match &ev.payload {
                ThreadEventPayload::MessageUser {
                    text,
                    attachments,
                    skill_refs,
                } => {
                    if let Some(prev) = builders.last_mut()
                        && !prev.explicitly_ended
                    {
                        prev.implicitly_end();
                    }
                    let idx = builders.len();
                    let key = match &ev.run_id {
                        Some(rid) => format!("run:{}", rid.0),
                        None => format!("seq:{}", ev.seq),
                    };
                    if let Some(rid) = &ev.run_id {
                        run_to_turn.insert(rid.0.clone(), idx);
                    }
                    builders.push(TurnBuilder::new_user(
                        key,
                        ev.run_id.clone(),
                        ev.seq,
                        text.clone(),
                        attachments.clone(),
                        skill_refs.clone(),
                        ev.created_at.clone(),
                    ));
                }
                ThreadEventPayload::RunQueued { .. } => {
                    let idx = ensure_turn_for_lifecycle(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let turn = &mut builders[idx];
                    turn.saw_run_lifecycle = true;
                    if !turn.explicitly_ended {
                        turn.turn.status = TurnStatus::Queued;
                    }
                    if turn.turn.started_at.is_none() {
                        turn.turn.started_at = Some(ev.created_at.clone());
                    }
                }
                ThreadEventPayload::RunStarted { .. } => {
                    let idx = ensure_turn_for_lifecycle(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let turn = &mut builders[idx];
                    turn.saw_run_lifecycle = true;
                    if !turn.explicitly_ended {
                        turn.turn.status = TurnStatus::Running;
                    }
                    // Authoritative execution start timestamp (excludes queue wait time).
                    turn.turn.started_at = Some(ev.created_at.clone());
                }
                ThreadEventPayload::Reasoning {
                    text,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some() || text.trim().is_empty() {
                        continue;
                    }
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    builders[idx].resolve_stall_notices();
                    builders[idx].turn.work.push(TurnWorkItem::Reasoning {
                        key: format!("reasoning-{}", ev.seq),
                        seq: Some(ev.seq),
                        text: text.clone(),
                        streaming: false,
                    });
                }
                ThreadEventPayload::MessageAssistant {
                    text,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some() || text.trim().is_empty() {
                        continue;
                    }
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    builders[idx].resolve_stall_notices();
                    builders[idx].turn.work.push(TurnWorkItem::Message {
                        key: format!("msg-{}", ev.seq),
                        seq: ev.seq,
                        text: text.clone(),
                    });
                }
                ThreadEventPayload::ToolStarted {
                    tool_id,
                    tool_name,
                    summary,
                    input,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some()
                        || is_hidden_tool(tool_name)
                        || subagent_ids.contains(tool_id.as_str())
                    {
                        continue;
                    }
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let file_path = extract_file_path_from_input(input.as_ref());
                    let command = extract_command_from_input(input.as_ref());
                    let live_output = self.streaming_tool_outputs.get(tool_id).cloned();
                    let tool = TurnToolCall {
                        id: tool_id.clone(),
                        name: tool_name.clone(),
                        summary: summary.clone(),
                        command,
                        file_path,
                        output: live_output,
                        status: ToolStatus::Running,
                        pending_approval: false,
                    };
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    if let Some(inp) = input.as_ref() {
                        builder.tool_inputs.insert(tool_id.clone(), inp.clone());
                    }
                    if let Some(&pos) = builder.tool_positions.get(tool_id) {
                        if let Some(TurnWorkItem::Tool { tool: existing, .. }) =
                            builder.turn.work.get_mut(pos)
                        {
                            *existing = tool;
                        }
                    } else {
                        let pos = builder.turn.work.len();
                        builder.turn.work.push(TurnWorkItem::Tool {
                            key: format!("tool-{tool_id}"),
                            tool,
                        });
                        builder.tool_positions.insert(tool_id.clone(), pos);
                    }
                }
                ThreadEventPayload::ToolCompleted {
                    tool_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id,
                } => {
                    if parent_tool_use_id.is_some()
                        || is_hidden_tool(tool_name)
                        || subagent_ids.contains(tool_id.as_str())
                    {
                        continue;
                    }
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    let status = if *is_error {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Completed
                    };
                    if let Some(&pos) = builder.tool_positions.get(tool_id) {
                        if let Some(TurnWorkItem::Tool { tool, .. }) =
                            builder.turn.work.get_mut(pos)
                        {
                            tool.status = status;
                            tool.pending_approval = false;
                            if output.is_some() {
                                tool.output = output.clone();
                            }
                        }
                    } else {
                        let pos = builder.turn.work.len();
                        builder.turn.work.push(TurnWorkItem::Tool {
                            key: format!("tool-{tool_id}"),
                            tool: TurnToolCall {
                                id: tool_id.clone(),
                                name: tool_name.clone(),
                                summary: None,
                                command: None,
                                file_path: None,
                                output: output.clone(),
                                status,
                                pending_approval: false,
                            },
                        });
                        builder.tool_positions.insert(tool_id.clone(), pos);
                    }
                }
                ThreadEventPayload::SubagentStarted {
                    tool_id,
                    name,
                    prompt,
                    child_thread_id,
                    target_agent_id,
                    target_model_id,
                    isolation,
                } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    let subagent = TurnSubagentCall {
                        tool_id: tool_id.clone(),
                        name: name.clone(),
                        prompt: prompt.clone(),
                        summary: None,
                        status: ToolStatus::Running,
                        child_thread_id: child_thread_id.clone(),
                        target_agent_id: target_agent_id.clone(),
                        target_model_id: target_model_id.clone(),
                        isolation: isolation.clone(),
                    };
                    if let Some(&pos) = builder.subagent_positions.get(tool_id) {
                        if let Some(TurnWorkItem::Subagent {
                            subagent: existing, ..
                        }) = builder.turn.work.get_mut(pos)
                        {
                            *existing = subagent;
                        }
                    } else {
                        let pos = builder.turn.work.len();
                        builder.turn.work.push(TurnWorkItem::Subagent {
                            key: format!("subagent-{tool_id}"),
                            subagent,
                        });
                        builder.subagent_positions.insert(tool_id.clone(), pos);
                    }
                }
                ThreadEventPayload::SubagentCompleted {
                    tool_id,
                    is_error,
                    summary,
                    child_thread_id,
                } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    if let Some(&pos) = builder.subagent_positions.get(tool_id)
                        && let Some(TurnWorkItem::Subagent { subagent, .. }) =
                            builder.turn.work.get_mut(pos)
                    {
                        subagent.status = if *is_error {
                            ToolStatus::Error
                        } else {
                            ToolStatus::Completed
                        };
                        subagent.summary = summary.clone();
                        if child_thread_id.is_some() {
                            subagent.child_thread_id = child_thread_id.clone();
                        }
                    }
                }
                ThreadEventPayload::ApprovalRequested {
                    request_id,
                    approval,
                } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.pending_approvals.retain(|(id, _)| id != request_id);
                    builder
                        .pending_approvals
                        .push((request_id.clone(), approval.tool_name.clone()));
                    if !builder.explicitly_ended {
                        builder.turn.status = TurnStatus::Waiting;
                    }
                }
                ThreadEventPayload::ApprovalResolved { request_id, .. } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.pending_approvals.retain(|(id, _)| id != request_id);
                    if !builder.explicitly_ended
                        && builder.pending_approvals.is_empty()
                        && builder.pending_questions.is_empty()
                        && builder.turn.status == TurnStatus::Waiting
                    {
                        builder.turn.status = TurnStatus::Running;
                    }
                }
                ThreadEventPayload::QuestionRequested {
                    request_id,
                    questions,
                } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    if !builder.pending_questions.contains(request_id) {
                        builder.pending_questions.push(request_id.clone());
                    }
                    if let Some(&pos) = builder.question_positions.get(&request_id.0) {
                        if let Some(TurnWorkItem::Question { question, .. }) =
                            builder.turn.work.get_mut(pos)
                        {
                            question.questions = questions.clone();
                        }
                    } else {
                        let pos = builder.turn.work.len();
                        builder.turn.work.push(TurnWorkItem::Question {
                            key: format!("question-{}", request_id.0),
                            question: TurnQuestionItem {
                                request_id: request_id.clone(),
                                questions: questions.clone(),
                                answers: Vec::new(),
                            },
                        });
                        builder.question_positions.insert(request_id.0.clone(), pos);
                    }
                    if !builder.explicitly_ended {
                        builder.turn.status = TurnStatus::Waiting;
                    }
                }
                ThreadEventPayload::QuestionAnswered {
                    request_id,
                    answers,
                } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.pending_questions.retain(|id| id != request_id);
                    if let Some(&pos) = builder.question_positions.get(&request_id.0)
                        && let Some(TurnWorkItem::Question { question, .. }) =
                            builder.turn.work.get_mut(pos)
                    {
                        question.answers = answers.clone();
                    }
                    if !builder.explicitly_ended
                        && builder.pending_approvals.is_empty()
                        && builder.pending_questions.is_empty()
                        && builder.turn.status == TurnStatus::Waiting
                    {
                        builder.turn.status = TurnStatus::Running;
                    }
                }
                ThreadEventPayload::CheckpointCreated {
                    checkpoint_id,
                    phase,
                    label,
                } => {
                    // Checkpoints live on `turn.checkpoints` so they never split `SummaryGroup`s.
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    builders[idx].turn.checkpoints.push(TurnCheckpoint {
                        checkpoint_id: checkpoint_id.clone(),
                        phase: *phase,
                        label: label.clone(),
                    });
                }
                ThreadEventPayload::Notice {
                    key,
                    message,
                    level,
                } => {
                    // Notices live outside `turn.work` so they stay visible when work is collapsed.
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    builders[idx].turn.notices.push(TurnNotice {
                        key: format!("notice-{}", ev.seq),
                        notice_key: key.clone(),
                        level: level.unwrap_or(NoticeLevel::Info),
                        message: message.clone(),
                        resolved: false,
                    });
                }
                ThreadEventPayload::RunCompleted { .. } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.explicitly_ended = true;
                    builder.pending_approvals.clear();
                    builder.pending_questions.clear();
                    builder.turn.status = TurnStatus::Completed;
                    builder.turn.ended_at = Some(ev.created_at.clone());
                }
                ThreadEventPayload::RunFailed { message, .. } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.explicitly_ended = true;
                    builder.pending_approvals.clear();
                    builder.pending_questions.clear();
                    builder.turn.status = TurnStatus::Failed;
                    builder.turn.ended_at = Some(ev.created_at.clone());
                    builder.turn.error = Some(message.clone());
                }
                ThreadEventPayload::RunInterrupted { reason } => {
                    let idx = ensure_turn_for_event(
                        &mut builders,
                        &mut run_to_turn,
                        ev.run_id.as_ref(),
                        ev.seq,
                        &ev.created_at,
                    );
                    let builder = &mut builders[idx];
                    builder.resolve_stall_notices();
                    builder.explicitly_ended = true;
                    builder.pending_approvals.clear();
                    builder.pending_questions.clear();
                    builder.turn.status = TurnStatus::Interrupted;
                    builder.turn.ended_at = Some(ev.created_at.clone());
                    builder.turn.interrupted_reason = reason.clone();
                }
                ThreadEventPayload::PlanUpdated { .. } => {
                    if let Some(run_id) = ev.run_id.as_ref()
                        && let Some(&idx) = run_to_turn.get(&run_id.0)
                    {
                        builders[idx].resolve_stall_notices();
                    }
                }
                ThreadEventPayload::Unknown => {}
            }
        }

        // Attach live streaming buffers & active-run status to the active/trailing turn.
        let has_live_reasoning = !self.streaming_reasoning.trim().is_empty();
        let has_live_text = !self.streaming_text.trim().is_empty();
        let live_target_run_id = self
            .streaming_run_id
            .as_ref()
            .or_else(|| self.active_run.as_ref().map(|r| &r.id));

        if let Some(target_idx) =
            resolve_active_turn_index(&builders, &run_to_turn, live_target_run_id)
        {
            let builder = &mut builders[target_idx];
            if !builder.explicitly_ended {
                if let Some(active) = &self.active_run
                    && (builder.turn.run_id.as_ref() == Some(&active.id)
                        || builder.turn.run_id.is_none())
                {
                    builder.turn.status = match active.status {
                        RunStatus::Queued => TurnStatus::Queued,
                        RunStatus::Running => TurnStatus::Running,
                        RunStatus::WaitingApproval | RunStatus::WaitingInput => TurnStatus::Waiting,
                        RunStatus::Completed => TurnStatus::Completed,
                        RunStatus::Failed => TurnStatus::Failed,
                        RunStatus::Interrupted => TurnStatus::Interrupted,
                    };
                } else if has_live_reasoning || has_live_text {
                    builder.turn.status = TurnStatus::Running;
                }
                if has_live_reasoning {
                    let key = format!("stream-reasoning-{}", builder.turn.key);
                    builder.turn.work.push(TurnWorkItem::Reasoning {
                        key,
                        seq: None,
                        text: self.streaming_reasoning.clone(),
                        streaming: true,
                    });
                }
                if has_live_text {
                    builder.turn.answer = Some(TurnAnswer {
                        seq: None,
                        text: self.streaming_text.clone(),
                        streaming: true,
                    });
                }
            }
        } else if has_live_reasoning || has_live_text {
            // Live stream arrived before any persisted event.
            let key = live_target_run_id
                .map(|r| format!("run:{}", r.0))
                .unwrap_or_else(|| "live-stream".into());
            let mut builder = TurnBuilder::new_synthetic(key, live_target_run_id.cloned(), None);
            builder.saw_run_lifecycle = true;
            if has_live_reasoning {
                let rkey = format!("stream-reasoning-{}", builder.turn.key);
                builder.turn.work.push(TurnWorkItem::Reasoning {
                    key: rkey,
                    seq: None,
                    text: self.streaming_reasoning.clone(),
                    streaming: true,
                });
            }
            if has_live_text {
                builder.turn.answer = Some(TurnAnswer {
                    seq: None,
                    text: self.streaming_text.clone(),
                    streaming: true,
                });
            }
            builders.push(builder);
        }

        // Merge any host-pushed `pending_requests` approvals onto matching active turns.
        for req in &self.pending_requests {
            if req.kind == PendingRequestKind::Approval
                && let Some(approval) = &req.approval
                && let Some(&idx) = run_to_turn.get(&req.run_id.0)
            {
                let builder = &mut builders[idx];
                if !builder.explicitly_ended {
                    if !builder
                        .pending_approvals
                        .iter()
                        .any(|(id, _)| id == &req.id)
                    {
                        builder
                            .pending_approvals
                            .push((req.id.clone(), approval.tool_name.clone()));
                    }
                    builder.turn.status = TurnStatus::Waiting;
                }
            }
        }

        let last_idx = builders.len().saturating_sub(1);
        builders
            .into_iter()
            .enumerate()
            .map(|(idx, mut builder)| {
                let is_last = idx == last_idx;
                let matches_active = self.active_run.as_ref().is_some_and(|r| {
                    builder.turn.run_id.as_ref() == Some(&r.id)
                        || (is_last && builder.turn.run_id.is_none())
                });
                let has_stream_or_pending = is_last
                    && (has_live_reasoning
                        || has_live_text
                        || !builder.pending_approvals.is_empty()
                        || !builder.pending_questions.is_empty());

                if !builder.explicitly_ended {
                    if !is_last && !matches_active {
                        builder.implicitly_end();
                    } else if is_last
                        && !matches_active
                        && !has_stream_or_pending
                        && !builder.saw_run_lifecycle
                    {
                        // Synthetic/historical turn with no RunStarted/RunCompleted lifecycle:
                        // finalize if no tool/subagent is still running.
                        if !builder.has_running_work() {
                            builder.turn.status = TurnStatus::Completed;
                        }
                    }
                }

                builder.finalize()
            })
            .collect()
    }

    fn merge_events(&mut self, mut incoming: Vec<ThreadEvent>) {
        let Some(first) = incoming.first() else {
            return;
        };
        // The normal forward and backward pages are sorted and disjoint.
        // Reserve the last-write-wins merge for overlaps and unordered input.
        if incoming.is_sorted_by(|a, b| a.seq < b.seq) {
            if self.events.last().is_none_or(|last| last.seq < first.seq) {
                self.events.extend(incoming);
                return;
            }
            if let (Some(previous), Some(current)) = (incoming.last(), self.events.first())
                && previous.seq < current.seq
            {
                incoming.append(&mut self.events);
                self.events = incoming;
                return;
            }
        }
        let mut by_seq: BTreeMap<u64, ThreadEvent> =
            self.events.drain(..).map(|e| (e.seq, e)).collect();
        for ev in incoming {
            by_seq.insert(ev.seq, ev);
        }
        self.events = by_seq.into_values().collect();
    }

    fn rebuild_derived_state(&mut self) {
        let mut plan: Vec<PlanStep> = Vec::new();
        let mut pending: Vec<PendingRequestView> = Vec::new();

        for ev in &self.events {
            match &ev.payload {
                ThreadEventPayload::PlanUpdated { steps } => {
                    plan = steps.clone();
                }
                ThreadEventPayload::ApprovalRequested {
                    request_id,
                    approval,
                } => {
                    if let Some(run_id) = ev.run_id.clone() {
                        pending.retain(|r| &r.id != request_id);
                        pending.push(PendingRequestView {
                            id: request_id.clone(),
                            thread_id: ev.thread_id.clone(),
                            run_id,
                            kind: PendingRequestKind::Approval,
                            created_at: ev.created_at.clone(),
                            approval: Some(approval.clone()),
                            questions: None,
                        });
                    }
                }
                ThreadEventPayload::QuestionRequested {
                    request_id,
                    questions,
                } => {
                    if let Some(run_id) = ev.run_id.clone() {
                        pending.retain(|r| &r.id != request_id);
                        pending.push(PendingRequestView {
                            id: request_id.clone(),
                            thread_id: ev.thread_id.clone(),
                            run_id,
                            kind: PendingRequestKind::Question,
                            created_at: ev.created_at.clone(),
                            approval: None,
                            questions: Some(questions.clone()),
                        });
                    }
                }
                ThreadEventPayload::ApprovalResolved { request_id, .. }
                | ThreadEventPayload::QuestionAnswered { request_id, .. } => {
                    pending.retain(|r| &r.id != request_id);
                }
                ThreadEventPayload::RunCompleted { .. }
                | ThreadEventPayload::RunFailed { .. }
                | ThreadEventPayload::RunInterrupted { .. } => {
                    pending.retain(|request| {
                        ev.run_id.as_ref().is_some_and(|id| *id != request.run_id)
                    });
                }
                _ => {}
            }
        }

        self.plan_steps = plan;
        // Only retain unresolved requests if there is an active run on the thread.
        if let Some(run) = &self.active_run {
            pending.retain(|request| request.run_id == run.id);
            self.pending_requests = pending;
            self.restore_waiting_status();
        } else {
            self.pending_requests.clear();
        }
    }

    fn restore_waiting_status(&mut self) {
        if let Some(run) = &mut self.active_run
            && let Some(request) = self.pending_requests.iter().find(|r| r.run_id == run.id)
        {
            run.status = match request.kind {
                PendingRequestKind::Approval => RunStatus::WaitingApproval,
                PendingRequestKind::Question => RunStatus::WaitingInput,
            };
        }
    }
}

/// Apply only run ownership and status, independently of ephemeral stream buffers.
fn advance_run(active: &mut Option<RunSummary>, event: &ThreadEvent) {
    let start = match event.payload {
        ThreadEventPayload::RunQueued { .. } if active.is_none() => Some(RunStatus::Queued),
        ThreadEventPayload::RunStarted { .. } => Some(RunStatus::Running),
        _ => None,
    };
    if let Some(status) = start
        && let Some(id) = &event.run_id
    {
        *active = Some(RunSummary {
            id: id.clone(),
            thread_id: event.thread_id.clone(),
            status,
            started_at: event.created_at.clone(),
            completed_at: None,
            error_code: None,
            error_message: None,
            checkpoint_id: None,
        });
        return;
    }
    let Some(run) = active else { return };
    if event.run_id.as_ref().is_some_and(|id| run.id != *id) {
        return;
    }
    match event.payload {
        ThreadEventPayload::RunCompleted { .. }
        | ThreadEventPayload::RunFailed { .. }
        | ThreadEventPayload::RunInterrupted { .. } => *active = None,
        ThreadEventPayload::ApprovalRequested { .. } => run.status = RunStatus::WaitingApproval,
        ThreadEventPayload::QuestionRequested { .. } => run.status = RunStatus::WaitingInput,
        ThreadEventPayload::ApprovalResolved { .. }
        | ThreadEventPayload::QuestionAnswered { .. }
            if matches!(
                run.status,
                RunStatus::WaitingApproval | RunStatus::WaitingInput
            ) =>
        {
            run.status = RunStatus::Running;
        }
        _ => {}
    }
}

fn extract_file_path_from_input(input: Option<&Value>) -> Option<String> {
    let obj = input?.as_object()?;
    for key in ["file_path", "filePath", "path", "target_file", "filename"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn extract_command_from_input(input: Option<&Value>) -> Option<String> {
    let obj = input?.as_object()?;
    for key in ["command", "cmd", "script", "command_line"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn normalize_file_path(raw: &str) -> Option<String> {
    let mut trimmed = raw.trim();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest;
    }
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn tool_change_file_path(tool: &TurnToolCall) -> Option<String> {
    if let Some(fp) = tool.file_path.as_deref().and_then(normalize_file_path) {
        return Some(fp);
    }
    // Fall back to a single-token summary that looks like a path when `input` lacked `file_path`.
    tool.summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(char::is_whitespace))
        .and_then(normalize_file_path)
}

/// Strips `mcp__<server>__` transport prefixes so UI renderers display clean tool names.
#[must_use]
pub fn strip_mcp_tool_prefix(name: &str) -> &str {
    let trimmed = name.trim();
    if let Some(rest) = trimmed.strip_prefix("mcp__")
        && let Some((_, tool)) = rest.split_once("__")
        && !tool.is_empty()
    {
        return tool;
    }
    trimmed
}

/// Classifies a tool name into its semantic [`ToolFamily`], matching `pigcode-electron`'s
/// `tool-identity.ts`.
#[must_use]
pub fn classify_tool_family(name: &str) -> ToolFamily {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return ToolFamily::Unknown;
    }
    // Classify built-in Browser Use and Computer Use MCP tools BEFORE the generic `mcp__`
    // fallback so they receive first-class icons, labels, and transcript cards.
    let short = strip_mcp_tool_prefix(&lower);
    if lower.starts_with("mcp__browser-use__")
        || lower.starts_with("mcp__pigcode-browser-use__")
        || short.starts_with("browser_")
        || short.starts_with("browser.")
        || short.starts_with("playwright")
    {
        return ToolFamily::Browser;
    }
    if lower.starts_with("mcp__desktop-control__")
        || lower.starts_with("mcp__computer-use__")
        || lower.starts_with("mcp__pigcode-computer-use__")
        || short.starts_with("computer_")
        || short.starts_with("computer.")
    {
        return ToolFamily::ComputerUse;
    }
    if lower.starts_with("mcp__") {
        return ToolFamily::Mcp;
    }

    match lower.as_str() {
        // Hidden planning/todo tools MUST match before substring fallbacks (e.g. `todowrite`).
        "todowrite" | "todo_write" | "todoread" | "todo_read" | "update_plan" | "taskcreate"
        | "task_create" | "taskupdate" | "task_update" | "tasklist" | "task_list" | "taskget"
        | "task_get" => ToolFamily::Todo,
        "enterplanmode" | "enter_plan_mode" => ToolFamily::PlanGuidance,
        "exitplanmode" | "exit_plan_mode" | "switch_mode" => ToolFamily::SwitchMode,
        "askuserquestion" | "ask_user_question" | "question" => ToolFamily::Question,
        "agent" | "task" | "spawn_agent" => ToolFamily::Subagent,
        "read" | "read_file" | "readfile" | "view" | "view_file" | "cat" | "head"
        | "notebookread" | "notebook_read" | "thread_read" | "readsession" | "read_session"
        | "listsessions" | "list_sessions" => ToolFamily::FileRead,
        "write"
        | "write_file"
        | "writefile"
        | "create_file"
        | "edit"
        | "edit_file"
        | "multiedit"
        | "multi_edit"
        | "notebookedit"
        | "notebook_edit"
        | "applypatch"
        | "apply_patch"
        | "patch"
        | "str_replace_based_edit_tool"
        | "str_replace_editor" => ToolFamily::FileWrite,
        "glob" | "grep" | "rg" | "ripgrep" | "ls" | "list" | "list_dir" | "find"
        | "find_by_name" | "grep_search" | "search" | "websearch" | "web_search" | "toolsearch"
        | "localtoolsearch" | "lsp" => ToolFamily::Search,
        "webfetch" | "web_fetch" | "fetch" => ToolFamily::WebFetch,
        "bash" | "shell" | "exec" | "exec_command" | "local_shell" | "run_command" | "terminal"
        | "sendtosession" | "send_to_session" | "waitsessions" | "wait_sessions" => {
            ToolFamily::Shell
        }
        "skill" => ToolFamily::Skill,
        "taskoutput" | "task_output" | "bashoutput" | "bash_output" => ToolFamily::TaskOutput,
        "taskstop" | "task_stop" | "killshell" | "kill_shell" | "killbash" | "kill_bash" => {
            ToolFamily::TaskStop
        }
        _ if lower.contains("bash") || lower.contains("shell") || lower.contains("exec") => {
            ToolFamily::Shell
        }
        _ if lower.contains("edit") || lower.contains("write") || lower.contains("patch") => {
            ToolFamily::FileWrite
        }
        _ if lower.contains("grep") || lower.contains("glob") || lower.contains("search") => {
            ToolFamily::Search
        }
        _ if lower.contains("read") => ToolFamily::FileRead,
        _ => ToolFamily::Unknown,
    }
}

/// Returns `true` for internal planning/todo tools excluded from a turn's `work` list.
#[must_use]
pub fn is_hidden_tool(name: &str) -> bool {
    matches!(
        classify_tool_family(name),
        ToolFamily::Todo | ToolFamily::PlanGuidance
    )
}

/// Maps a [`TurnToolCall`] to its Layer 2 summary bucket (`Explore` / `Run` / `Change`),
/// returning `None` for boundary tools (subagents, questions, unknown tools, etc.).
#[must_use]
pub fn summary_category(tool: &TurnToolCall) -> Option<SummaryCategory> {
    match classify_tool_family(&tool.name) {
        ToolFamily::FileRead | ToolFamily::Search | ToolFamily::WebFetch => {
            Some(SummaryCategory::Explore)
        }
        ToolFamily::Shell
        | ToolFamily::Browser
        | ToolFamily::ComputerUse
        | ToolFamily::Mcp
        | ToolFamily::Skill
        | ToolFamily::TaskOutput
        | ToolFamily::TaskStop => Some(SummaryCategory::Run),
        ToolFamily::FileWrite => Some(SummaryCategory::Change),
        ToolFamily::Subagent
        | ToolFamily::Todo
        | ToolFamily::Question
        | ToolFamily::SwitchMode
        | ToolFamily::PlanGuidance
        | ToolFamily::Message
        | ToolFamily::Unknown => None,
    }
}

/// Returns `true` for a still-running shell invocation whose command text has not arrived yet.
///
/// Filtered out of [`group_summaries`] and [`summary_counts`] to avoid flashing empty shell rows.
#[must_use]
pub fn is_empty_streaming_shell(tool: &TurnToolCall) -> bool {
    if tool.status != ToolStatus::Running || tool.pending_approval {
        return false;
    }
    if classify_tool_family(&tool.name) != ToolFamily::Shell {
        return false;
    }
    let has_cmd = tool
        .command
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_summary = tool
        .summary
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    !has_cmd && !has_summary
}

/// Returns `true` if a [`TurnWorkItem`] folds into a contiguous [`WorkEntry::SummaryGroup`].
///
/// `Reasoning` always joins without incrementing action counts; `Tool` joins when not awaiting
/// approval and mapped to `Explore` / `Run` / `Change`. Intermediate `Message`, `Subagent`,
/// `Question`, and pending-approval/unknown tools are hard boundaries.
#[must_use]
pub fn joins_summary(item: &TurnWorkItem) -> bool {
    match item {
        TurnWorkItem::Reasoning { .. } => true,
        TurnWorkItem::Tool { tool, .. } => {
            !tool.pending_approval && summary_category(tool).is_some()
        }
        TurnWorkItem::Message { .. }
        | TurnWorkItem::Subagent { .. }
        | TurnWorkItem::Question { .. } => false,
    }
}

/// Folds consecutive summary-eligible items (`Reasoning` + `Explore`/`Run`/`Change` tools) into
/// [`WorkEntry::SummaryGroup`] runs of length >= 2, preserving singletons and boundaries as
/// [`WorkEntry::Item`]. Empty streaming shell calls are skipped.
#[must_use]
pub fn group_summaries(work: &[TurnWorkItem]) -> Vec<WorkEntry> {
    let mut entries: Vec<WorkEntry> = Vec::new();
    let mut run: Vec<TurnWorkItem> = Vec::new();

    let flush_run = |entries: &mut Vec<WorkEntry>, run: &mut Vec<TurnWorkItem>| {
        if run.len() >= 2 {
            let key = format!("group-{}", run[0].key());
            entries.push(WorkEntry::SummaryGroup {
                key,
                items: std::mem::take(run),
            });
        } else if let Some(single) = run.pop() {
            entries.push(WorkEntry::Item(single));
        }
    };

    for item in work {
        if let TurnWorkItem::Tool { tool, .. } = item
            && is_empty_streaming_shell(tool)
        {
            continue;
        }
        if joins_summary(item) {
            run.push(item.clone());
        } else {
            flush_run(&mut entries, &mut run);
            entries.push(WorkEntry::Item(item.clone()));
        }
    }
    flush_run(&mut entries, &mut run);

    entries
}

pub fn parse_leading_json(raw: &str) -> Option<serde_json::Value> {
    let trimmed = raw.trim_start();
    if !trimmed.starts_with('{') {
        return None;
    }
    serde_json::Deserializer::from_str(trimmed)
        .into_iter::<serde_json::Value>()
        .next()
        .and_then(Result::ok)
}

/// Extracts persistent Host screenshot attachment IDs from a Browser Use or Computer Use
/// [`TurnToolCall::output`] payload so desktop UIs can render inline clickable thumbnails.
#[must_use]
pub fn extract_tool_screenshot_attachments(tool: &TurnToolCall) -> Vec<ToolScreenshotAttachment> {
    let Some(val) = tool.output.as_deref().and_then(parse_leading_json) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_from = |obj: &serde_json::Value, fallback_label: Option<String>| {
        let Some(att_id) = obj
            .get("attachmentId")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if out
            .iter()
            .any(|existing: &ToolScreenshotAttachment| existing.attachment_id == att_id)
        {
            return;
        }
        let image_size = obj
            .get("imageSize")
            .and_then(serde_json::Value::as_array)
            .filter(|arr| arr.len() == 2)
            .and_then(|arr| Some([arr[0].as_u64()? as u32, arr[1].as_u64()? as u32]));
        let label = obj
            .get("text")
            .or_else(|| obj.get("summary"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or(fallback_label);
        out.push(ToolScreenshotAttachment {
            attachment_id: att_id.to_owned(),
            image_size,
            label,
        });
    };

    let top_label = val
        .get("postState")
        .and_then(|ps| ps.get("frontmostApp"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| val.get("title").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    push_from(&val, top_label.clone());
    if let Some(steps) = val.get("steps").and_then(serde_json::Value::as_array) {
        for step in steps {
            push_from(step, top_label.clone());
        }
    }
    out
}

fn extract_cu_app_name_from_tool(tool: &TurnToolCall) -> Option<String> {
    let val = tool.output.as_deref().and_then(parse_leading_json)?;
    val.get("postState")
        .and_then(|ps| ps.get("frontmostApp"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            val.get("window")
                .and_then(|w| w.get("appName"))
                .and_then(serde_json::Value::as_str)
        })
        .or_else(|| val.get("appName").and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Computes action statistics for a [`WorkEntry::SummaryGroup`].
///
/// `Reasoning` items do NOT increment `explore`, `run`, `browser`, `computer_use`, `files`, or `unresolved`.
#[must_use]
pub fn summary_counts(items: &[TurnWorkItem]) -> SummaryCounts {
    let mut counts = SummaryCounts::default();
    for item in items {
        let TurnWorkItem::Tool { tool, .. } = item else {
            continue;
        };
        if is_empty_streaming_shell(tool) {
            continue;
        }
        match classify_tool_family(&tool.name) {
            ToolFamily::Browser => {
                counts.browser += 1;
                continue;
            }
            ToolFamily::ComputerUse => {
                counts.computer_use += 1;
                if let Some(app) = extract_cu_app_name_from_tool(tool) {
                    counts.computer_use_app = Some(app);
                }
                continue;
            }
            _ => {}
        }
        match summary_category(tool) {
            Some(SummaryCategory::Explore) => counts.explore += 1,
            Some(SummaryCategory::Run) => counts.run += 1,
            Some(SummaryCategory::Change) => {
                if let Some(fp) = tool_change_file_path(tool) {
                    if !counts.files.iter().any(|existing| existing == &fp) {
                        counts.files.push(fp);
                    }
                } else {
                    counts.unresolved += 1;
                }
            }
            None => {}
        }
    }
    counts
}

/// Selects the highest-priority representative icon for a [`WorkEntry::SummaryGroup`]:
/// `Browser > ComputerUse > Change > Run > Explore > Reasoning`.
#[must_use]
pub fn summary_icon_kind(items: &[TurnWorkItem]) -> SummaryIconKind {
    let mut best: Option<(u8, SummaryIconKind)> = None;
    for item in items {
        let TurnWorkItem::Tool { tool, .. } = item else {
            continue;
        };
        if is_empty_streaming_shell(tool) {
            continue;
        }
        let family = classify_tool_family(&tool.name);
        let candidate = if family == ToolFamily::Browser {
            Some((0u8, SummaryIconKind::Browser))
        } else if family == ToolFamily::ComputerUse {
            Some((1u8, SummaryIconKind::ComputerUse))
        } else {
            match summary_category(tool) {
                Some(SummaryCategory::Change) => Some((2u8, SummaryIconKind::Change)),
                Some(SummaryCategory::Run) => Some((3u8, SummaryIconKind::Run)),
                Some(SummaryCategory::Explore) => Some((4u8, SummaryIconKind::Explore)),
                None => None,
            }
        };
        if let Some((prio, kind)) = candidate
            && best.is_none_or(|(cur, _)| prio < cur)
        {
            best = Some((prio, kind));
            if prio == 0 {
                break;
            }
        }
    }
    best.map_or(SummaryIconKind::Reasoning, |(_, kind)| kind)
}

/// Returns the active item to preview in a live tail [`WorkEntry::SummaryGroup`] header:
/// prefers the latest running tool or streaming reasoning block, falling back to `items.last()`.
#[must_use]
pub fn active_summary_item(items: &[TurnWorkItem]) -> Option<&TurnWorkItem> {
    items
        .iter()
        .rev()
        .find(|item| match item {
            TurnWorkItem::Tool { tool, .. } => tool.status == ToolStatus::Running,
            TurnWorkItem::Reasoning { streaming, .. } => *streaming,
            _ => false,
        })
        .or_else(|| items.last())
}

/// Parses two RFC 3339 timestamps and returns elapsed whole seconds (rounded to nearest second).
/// Returns `None` if either timestamp is absent or malformed.
#[must_use]
pub fn turn_elapsed_secs(started_at: Option<&str>, ended_at: Option<&str>) -> Option<u64> {
    let start_ms = parse_rfc3339_millis(started_at?)?;
    let end_ms = parse_rfc3339_millis(ended_at?)?;
    if end_ms <= start_ms {
        return Some(0);
    }
    let delta_ms = (end_ms - start_ms) as u64;
    Some(delta_ms.saturating_add(500) / 1000)
}

pub(crate) fn parse_rfc3339_millis(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.len() < 20 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || (bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let minute: i64 = s.get(14..16)?.parse().ok()?;
    let second: i64 = s.get(17..19)?.parse().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let mut rest = s.get(19..)?;
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if frac_len == 0 {
            return None;
        }
        let frac = &after_dot[..frac_len];
        let mut scale = 100i64;
        for b in frac.bytes().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
        rest = &after_dot[frac_len..];
    }

    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) {
        let rb = rest.as_bytes();
        if rb[3] != b':' {
            return None;
        }
        let sign = if rb[0] == b'-' { -1 } else { 1 };
        let oh: i64 = rest.get(1..3)?.parse().ok()?;
        let om: i64 = rest.get(4..6)?.parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    Some(secs * 1000 + millis)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

struct TurnBuilder {
    turn: ProjectedTurn,
    explicitly_ended: bool,
    saw_run_lifecycle: bool,
    tool_positions: BTreeMap<String, usize>,
    tool_inputs: BTreeMap<String, Value>,
    subagent_positions: BTreeMap<String, usize>,
    question_positions: BTreeMap<String, usize>,
    pending_approvals: Vec<(RequestId, String)>,
    pending_questions: Vec<RequestId>,
}

impl TurnBuilder {
    fn new_user(
        key: String,
        run_id: Option<RunId>,
        user_seq: u64,
        user_text: String,
        user_attachments: Vec<ImageAttachmentRef>,
        user_skill_refs: Vec<SkillRef>,
        created_at: String,
    ) -> Self {
        let normalized_text = if user_text.trim().is_empty() && !user_attachments.is_empty() {
            None
        } else {
            Some(user_text)
        };
        Self {
            turn: ProjectedTurn {
                key,
                run_id,
                status: TurnStatus::Running,
                started_at: Some(created_at),
                ended_at: None,
                user_seq: Some(user_seq),
                user_text: normalized_text,
                user_attachments,
                user_skill_refs,
                work: Vec::new(),
                answer: None,
                notices: Vec::new(),
                error: None,
                interrupted_reason: None,
                files: Vec::new(),
                checkpoints: Vec::new(),
            },
            explicitly_ended: false,
            saw_run_lifecycle: false,
            tool_positions: BTreeMap::new(),
            tool_inputs: BTreeMap::new(),
            subagent_positions: BTreeMap::new(),
            question_positions: BTreeMap::new(),
            pending_approvals: Vec::new(),
            pending_questions: Vec::new(),
        }
    }

    fn new_synthetic(key: String, run_id: Option<RunId>, started_at: Option<String>) -> Self {
        Self {
            turn: ProjectedTurn {
                key,
                run_id,
                status: TurnStatus::Running,
                started_at,
                ended_at: None,
                user_seq: None,
                user_text: None,
                user_attachments: Vec::new(),
                user_skill_refs: Vec::new(),
                work: Vec::new(),
                answer: None,
                notices: Vec::new(),
                error: None,
                interrupted_reason: None,
                files: Vec::new(),
                checkpoints: Vec::new(),
            },
            explicitly_ended: false,
            saw_run_lifecycle: false,
            tool_positions: BTreeMap::new(),
            tool_inputs: BTreeMap::new(),
            subagent_positions: BTreeMap::new(),
            question_positions: BTreeMap::new(),
            pending_approvals: Vec::new(),
            pending_questions: Vec::new(),
        }
    }

    fn has_running_work(&self) -> bool {
        self.turn.work.iter().any(|item| match item {
            TurnWorkItem::Tool { tool, .. } => tool.status == ToolStatus::Running,
            TurnWorkItem::Subagent { subagent, .. } => subagent.status == ToolStatus::Running,
            _ => false,
        })
    }

    fn resolve_stall_notices(&mut self) {
        for notice in &mut self.turn.notices {
            if notice.is_stall_notice() {
                notice.resolved = true;
            }
        }
    }

    fn implicitly_end(&mut self) {
        self.explicitly_ended = true;
        self.pending_approvals.clear();
        self.pending_questions.clear();
        if self.has_running_work() {
            self.turn.status = TurnStatus::Interrupted;
        } else {
            self.turn.status = TurnStatus::Completed;
            self.resolve_stall_notices();
        }
    }

    fn finalize(mut self) -> ProjectedTurn {
        if self.turn.status == TurnStatus::Completed {
            self.resolve_stall_notices();
        }
        if self.turn.status.is_ended() {
            // Stop any still-running tools/subagents left behind when a turn ends.
            for item in &mut self.turn.work {
                match item {
                    TurnWorkItem::Tool { tool, .. } => {
                        tool.pending_approval = false;
                        if tool.status == ToolStatus::Running {
                            tool.status = ToolStatus::Stopped;
                        }
                    }
                    TurnWorkItem::Subagent { subagent, .. }
                        if subagent.status == ToolStatus::Running =>
                    {
                        subagent.status = ToolStatus::Stopped;
                    }
                    _ => {}
                }
            }

            // Pop ONLY the trailing assistant message out of `work` into `turn.answer`;
            // earlier intermediate narration paragraphs remain inside `turn.work`.
            if self.turn.answer.is_none()
                && matches!(self.turn.work.last(), Some(TurnWorkItem::Message { .. }))
                && let Some(TurnWorkItem::Message { seq, text, .. }) = self.turn.work.pop()
            {
                self.turn.answer = Some(TurnAnswer {
                    seq: Some(seq),
                    text,
                    streaming: false,
                });
            }
        } else if !self.pending_approvals.is_empty() {
            // Mark matching active tool(s) as pending_approval so they break out of SummaryGroup.
            for (_, approval_tool_name) in &self.pending_approvals {
                let mut matched = false;
                for item in self.turn.work.iter_mut().rev() {
                    if let TurnWorkItem::Tool { tool, .. } = item
                        && tool.status == ToolStatus::Running
                        && !tool.pending_approval
                        && tool.name.eq_ignore_ascii_case(approval_tool_name)
                    {
                        tool.pending_approval = true;
                        matched = true;
                        break;
                    }
                }
                if !matched {
                    for item in self.turn.work.iter_mut().rev() {
                        if let TurnWorkItem::Tool { tool, .. } = item
                            && tool.status == ToolStatus::Running
                            && !tool.pending_approval
                        {
                            tool.pending_approval = true;
                            break;
                        }
                    }
                }
            }
        }

        // Collect merged per-file line stats from completed `FileWrite` tools in this turn.
        for item in &self.turn.work {
            if let TurnWorkItem::Tool { tool, .. } = item
                && tool.status == ToolStatus::Completed
                && summary_category(tool) == Some(SummaryCategory::Change)
            {
                let input = self.tool_inputs.get(&tool.id);
                let changes = extract_turn_file_changes(tool, input);
                for change in changes {
                    merge_turn_file_change(&mut self.turn.files, change);
                }
            }
        }

        self.turn
    }
}

fn normalize_change_path(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_start_matches("./");
    let stripped = trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
        .unwrap_or(trimmed);
    if stripped.is_empty() || stripped == "/dev/null" {
        None
    } else {
        Some(stripped.to_owned())
    }
}

fn merge_turn_file_change(dst: &mut Vec<TurnFileChange>, change: TurnFileChange) {
    if let Some(existing) = dst.iter_mut().find(|c| c.path == change.path) {
        existing.added += change.added;
        existing.removed += change.removed;
    } else {
        dst.push(change);
    }
}

fn count_lines_nonempty(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.lines().count()
    }
}

/// Computes `(added, removed)` line counts between `old` and `new` strings via trimmed LCS.
fn diff_string_lines(old: &str, new: &str) -> (usize, usize) {
    let old_lines: Vec<&str> = if old.is_empty() {
        Vec::new()
    } else {
        old.lines().collect()
    };
    let new_lines: Vec<&str> = if new.is_empty() {
        Vec::new()
    } else {
        new.lines().collect()
    };

    let mut prefix = 0;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let a = &old_lines[prefix..old_end];
    let b = &new_lines[prefix..new_end];
    if a.is_empty() || b.is_empty() {
        return (b.len(), a.len());
    }
    if a.len().saturating_mul(b.len()) > 20_000 {
        return (b.len(), a.len());
    }

    let mut prev = vec![0usize; b.len() + 1];
    let mut curr = vec![0usize; b.len() + 1];
    for &la in a {
        for (j, &lb) in b.iter().enumerate() {
            curr[j + 1] = if la == lb {
                prev[j] + 1
            } else {
                prev[j + 1].max(curr[j])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
        curr.fill(0);
    }
    let lcs = prev[b.len()];
    (b.len() - lcs, a.len() - lcs)
}

/// Parses either OpenAI `*** Begin Patch` (`apply_patch`) or standard unified diff text into
/// per-file `(path, added, removed)` entries.
fn parse_patch_file_changes(patch: &str, fallback_path: Option<&str>) -> Vec<TurnFileChange> {
    let mut out: Vec<TurnFileChange> = Vec::new();
    let mut current: Option<TurnFileChange> = None;
    let mut saw_file_header = false;

    let flush = |out: &mut Vec<TurnFileChange>, current: &mut Option<TurnFileChange>| {
        if let Some(item) = current.take() {
            merge_turn_file_change(out, item);
        }
    };

    let mut in_apply_patch = patch.contains("*** Begin Patch")
        || patch.contains("*** Update File:")
        || patch.contains("*** Add File:")
        || patch.contains("*** Delete File:");

    for line in patch.lines() {
        if let Some(rest) = line
            .strip_prefix("*** Update File: ")
            .or_else(|| line.strip_prefix("*** Add File: "))
            .or_else(|| line.strip_prefix("*** Delete File: "))
        {
            in_apply_patch = true;
            saw_file_header = true;
            flush(&mut out, &mut current);
            if let Some(path) = normalize_change_path(rest) {
                current = Some(TurnFileChange {
                    path,
                    added: 0,
                    removed: 0,
                });
            }
            continue;
        }
        if line.starts_with("*** Move to: ") {
            if let Some(path) = line
                .strip_prefix("*** Move to: ")
                .and_then(normalize_change_path)
                && let Some(cur) = current.as_mut()
            {
                cur.path = path;
            }
            continue;
        }
        if line.starts_with("*** ") || line.starts_with("@@") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            saw_file_header = true;
            flush(&mut out, &mut current);
            if let Some(path) = rest
                .split_whitespace()
                .last()
                .and_then(normalize_change_path)
            {
                current = Some(TurnFileChange {
                    path,
                    added: 0,
                    removed: 0,
                });
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            if let Some(path) = normalize_change_path(rest) {
                saw_file_header = true;
                if let Some(cur) = current.as_mut() {
                    cur.path = path;
                } else {
                    current = Some(TurnFileChange {
                        path,
                        added: 0,
                        removed: 0,
                    });
                }
            }
            continue;
        }
        if line.starts_with("--- ") {
            if current.is_none()
                && let Some(path) = line.strip_prefix("--- ").and_then(normalize_change_path)
            {
                saw_file_header = true;
                current = Some(TurnFileChange {
                    path,
                    added: 0,
                    removed: 0,
                });
            }
            continue;
        }

        if let Some(cur) = current.as_mut() {
            if line.starts_with('+') {
                cur.added += 1;
            } else if line.starts_with('-') {
                cur.removed += 1;
            }
        } else if !in_apply_patch
            && !saw_file_header
            && let Some(fp) = fallback_path
        {
            if line.starts_with('+') {
                current = Some(TurnFileChange {
                    path: fp.to_owned(),
                    added: 1,
                    removed: 0,
                });
            } else if line.starts_with('-') {
                current = Some(TurnFileChange {
                    path: fp.to_owned(),
                    added: 0,
                    removed: 1,
                });
            }
        }
    }
    flush(&mut out, &mut current);
    out
}

fn extract_turn_file_changes(tool: &TurnToolCall, input: Option<&Value>) -> Vec<TurnFileChange> {
    let fallback_path = tool_change_file_path(tool);

    if let Some(val) = input {
        // 1. Direct string or object carrying unified diff / apply_patch text.
        let patch_str = val.as_str().or_else(|| {
            val.as_object().and_then(|obj| {
                ["patch", "diff", "input", "patchText", "patch_text"]
                    .iter()
                    .find_map(|k| obj.get(*k).and_then(Value::as_str))
            })
        });
        if let Some(patch) = patch_str {
            let parsed = parse_patch_file_changes(patch, fallback_path.as_deref());
            if !parsed.is_empty() {
                return parsed;
            }
        }

        if let Some(obj) = val.as_object() {
            let path = fallback_path.clone().or_else(|| {
                extract_file_path_from_input(Some(val)).and_then(|p| normalize_change_path(&p))
            });

            // 2. Multi-edit `edits[]` array.
            if let Some(edits) = obj.get("edits").and_then(Value::as_array) {
                let mut total_add = 0usize;
                let mut total_rem = 0usize;
                for edit in edits {
                    let Some(eo) = edit.as_object() else { continue };
                    let old_s = ["old_string", "oldText", "old_str", "search", "old"]
                        .iter()
                        .find_map(|k| eo.get(*k).and_then(Value::as_str))
                        .unwrap_or("");
                    let new_s = ["new_string", "newText", "new_str", "replace", "new"]
                        .iter()
                        .find_map(|k| eo.get(*k).and_then(Value::as_str))
                        .unwrap_or("");
                    let (a, r) = diff_string_lines(old_s, new_s);
                    total_add += a;
                    total_rem += r;
                }
                if let Some(p) = path {
                    return vec![TurnFileChange {
                        path: p,
                        added: total_add,
                        removed: total_rem,
                    }];
                }
            }

            // 3. Single `old_string` / `new_string` edit.
            let old_opt = ["old_string", "oldText", "old_str", "search"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_str));
            let new_opt = ["new_string", "newText", "new_str", "replace"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_str));
            if old_opt.is_some() || new_opt.is_some() {
                let (added, removed) =
                    diff_string_lines(old_opt.unwrap_or(""), new_opt.unwrap_or(""));
                if let Some(p) = path {
                    return vec![TurnFileChange {
                        path: p,
                        added,
                        removed,
                    }];
                }
            }

            // 4. Full-file Write (`content` / `new_content` / `text`).
            if let Some(content) = ["content", "new_content", "text", "file_text"]
                .iter()
                .find_map(|k| obj.get(*k).and_then(Value::as_str))
                && let Some(p) = path
            {
                return vec![TurnFileChange {
                    path: p,
                    added: count_lines_nonempty(content),
                    removed: 0,
                }];
            }
        }
    }

    // 5. Fallback to unified diff present in tool output.
    if let Some(out) = tool.output.as_deref() {
        let parsed = parse_patch_file_changes(out, fallback_path.as_deref());
        if !parsed.is_empty() {
            return parsed;
        }
    }

    // 6. Final fallback: path only with (0, 0).
    fallback_path
        .map(|path| {
            vec![TurnFileChange {
                path,
                added: 0,
                removed: 0,
            }]
        })
        .unwrap_or_default()
}

/// Ensures a turn exists for `RunQueued`/`RunStarted`, pairing a preceding bare
/// `MessageUser { run_id: None }` into the same turn instead of splitting into two turns.
fn ensure_turn_for_lifecycle(
    builders: &mut Vec<TurnBuilder>,
    run_to_turn: &mut BTreeMap<String, usize>,
    run_id: Option<&RunId>,
    seq: u64,
    created_at: &str,
) -> usize {
    if let Some(rid) = run_id {
        if let Some(&idx) = run_to_turn.get(&rid.0) {
            return idx;
        }
        // Pair `MessageUser { run_id: None }` immediately followed by `RunQueued`/`RunStarted { run_id: Some(r) }`.
        if let Some(idx) = builders.len().checked_sub(1) {
            let last = &mut builders[idx];
            if last.turn.run_id.is_none()
                && !last.explicitly_ended
                && last.turn.has_user_message()
                && last.turn.work.is_empty()
                && last.turn.answer.is_none()
            {
                last.turn.run_id = Some(rid.clone());
                last.turn.key = format!("run:{}", rid.0);
                run_to_turn.insert(rid.0.clone(), idx);
                return idx;
            }
        }
        if let Some(prev) = builders.last_mut()
            && !prev.explicitly_ended
        {
            prev.implicitly_end();
        }
        let idx = builders.len();
        builders.push(TurnBuilder::new_synthetic(
            format!("run:{}", rid.0),
            Some(rid.clone()),
            Some(created_at.to_owned()),
        ));
        run_to_turn.insert(rid.0.clone(), idx);
        return idx;
    }

    if let Some(last_idx) = builders.len().checked_sub(1)
        && !builders[last_idx].explicitly_ended
    {
        return last_idx;
    }

    let idx = builders.len();
    builders.push(TurnBuilder::new_synthetic(
        format!("seq:{seq}"),
        None,
        Some(created_at.to_owned()),
    ));
    idx
}

fn ensure_turn_for_event(
    builders: &mut Vec<TurnBuilder>,
    run_to_turn: &mut BTreeMap<String, usize>,
    run_id: Option<&RunId>,
    seq: u64,
    created_at: &str,
) -> usize {
    if let Some(rid) = run_id {
        if let Some(&idx) = run_to_turn.get(&rid.0) {
            return idx;
        }
        if let Some(idx) = builders.len().checked_sub(1) {
            let last = &mut builders[idx];
            if last.turn.run_id.is_none() && !last.explicitly_ended && last.turn.has_user_message()
            {
                last.turn.run_id = Some(rid.clone());
                last.turn.key = format!("run:{}", rid.0);
                run_to_turn.insert(rid.0.clone(), idx);
                return idx;
            }
        }
        let idx = builders.len();
        builders.push(TurnBuilder::new_synthetic(
            format!("run:{}", rid.0),
            Some(rid.clone()),
            Some(created_at.to_owned()),
        ));
        run_to_turn.insert(rid.0.clone(), idx);
        return idx;
    }

    if let Some(last_idx) = builders.len().checked_sub(1) {
        return last_idx;
    }

    let idx = builders.len();
    builders.push(TurnBuilder::new_synthetic(
        format!("seq:{seq}"),
        None,
        Some(created_at.to_owned()),
    ));
    idx
}

fn resolve_active_turn_index(
    builders: &[TurnBuilder],
    run_to_turn: &BTreeMap<String, usize>,
    run_id: Option<&RunId>,
) -> Option<usize> {
    if let Some(rid) = run_id
        && let Some(&idx) = run_to_turn.get(&rid.0)
    {
        return Some(idx);
    }
    builders.len().checked_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::{ApprovalPayload, ThreadId};
    use serde_json::json;

    fn mk_event(
        seq: u64,
        run_id: Option<&str>,
        created_at: &str,
        payload: ThreadEventPayload,
    ) -> ThreadEvent {
        ThreadEvent {
            seq,
            thread_id: ThreadId("th_1".into()),
            run_id: run_id.map(|r| RunId(r.into())),
            created_at: created_at.into(),
            payload,
        }
    }

    #[test]
    fn offline_tail_skips_live_buffers_and_preserves_tail_order_and_paging() {
        let message = |seq| {
            mk_event(
                seq,
                Some("r"),
                "2026-12-01T00:00:02Z",
                ThreadEventPayload::MessageAssistant {
                    text: seq.to_string(),
                    parent_tool_use_id: None,
                },
            )
        };
        let mut timeline = ThreadTimeline {
            events: (205..=410).map(message).collect(),
            latest_seq: 410,
            streaming_text: "unused".repeat(100_000),
            streaming_reasoning: "unused".into(),
            streaming_run_id: Some(RunId("current".into())),
            ..Default::default()
        };
        timeline.merge_events((1..=204).map(message).collect());
        assert!(timeline.events.iter().map(|e| e.seq).eq(1..=410));
        let cache = timeline.offline_tail();
        assert!(cache.has_more);
        assert_eq!(cache.latest_seq, 410);
        assert!(cache.events.iter().map(|e| e.seq).eq(211..=410));
        assert!(cache.streaming_text.is_empty() && cache.streaming_reasoning.is_empty());
        assert!(cache.streaming_run_id.is_none());
        assert_eq!(timeline.events.len(), 410);
        assert!(!timeline.streaming_text.is_empty());
        assert!(cache.offline_tail().has_more);
        assert!(!ThreadTimeline::default().offline_tail().has_more);
    }

    #[test]
    fn replayed_desktop_deltas_do_not_duplicate_text_or_reset_the_watermark() {
        let mut tl = ThreadTimeline::default();
        let run = RunId("run".into());
        for (revision, delta) in [(1, "一"), (1, "一"), (2, "二"), (1, "一")] {
            tl.apply_delta(run.clone(), revision, DeltaKind::Text, delta, None);
        }
        assert_eq!(tl.streaming_text, "一二");
        for _ in 0..2 {
            tl.apply_delta(run.clone(), 3, DeltaKind::Reasoning, "思考", None);
            tl.apply_delta(run.clone(), 4, DeltaKind::Tool, "输出", Some("tool"));
        }
        tl.apply_delta(run.clone(), 0, DeltaKind::Text, "末", None);
        tl.apply_delta(run, 4, DeltaKind::Tool, "重复", Some("tool"));
        assert_eq!(tl.streaming_text, "一二末");
        assert_eq!(tl.streaming_revision, 4);
        assert_eq!(tl.streaming_reasoning, "思考");
        assert_eq!(tl.streaming_tool_outputs["tool"], "输出");

        let next = RunId("next".into());
        for chunk in ["新", "消息"] {
            tl.apply_delta(next.clone(), 0, DeltaKind::Text, chunk, None);
        }
        tl.apply_delta(next, 1, DeltaKind::Text, "。", None);
        assert_eq!(tl.streaming_text, "新消息。");
        assert!(tl.streaming_tool_outputs.is_empty());
    }

    #[test]
    fn a_delayed_delta_from_a_finished_run_cannot_replace_the_live_reply() {
        let mut tl = ThreadTimeline::default();
        tl.apply_event(mk_event(
            1,
            Some("old"),
            "2026-12-01T10:00:00Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));
        let old = RunId("old".into());
        tl.apply_delta(old.clone(), 2, DeltaKind::Text, "迟到", None);
        assert!(tl.streaming_run_id.is_none());
        let live = RunId("live".into());
        tl.apply_delta(live.clone(), 1, DeltaKind::Text, "最新", None);
        tl.apply_delta(old, 3, DeltaKind::Text, "过期", None);
        assert_eq!(tl.streaming_run_id, Some(live));
        assert_eq!(tl.streaming_text, "最新");
        tl.apply_event(mk_event(
            2,
            Some("old"),
            "2026-12-01T10:00:01Z",
            ThreadEventPayload::MessageAssistant {
                text: "其他任务的最终回复".into(),
                parent_tool_use_id: None,
            },
        ));
        assert_eq!(tl.streaming_text, "最新");
    }

    #[test]
    fn disconnected_tail_keeps_missing_history_reachable_and_preserves_live_updates() {
        let ev = |seq| {
            mk_event(
                seq,
                None,
                "2026-12-01T10:00:00Z",
                ThreadEventPayload::Reasoning {
                    text: seq.to_string(),
                    parent_tool_use_id: None,
                },
            )
        };
        let mut tl = ThreadTimeline::default();
        for seq in [2, 10, 70] {
            tl.apply_event(ev(seq));
        }
        tl.apply_subscribe_snapshot(ThreadSubscribeResult {
            events: vec![ev(41), ev(60)],
            latest_seq: 60,
            has_more: true,
            active_run: None,
            context_usage: None,
            thread: None,
        });
        // An older cache ending at 10 would make 10..41 unreachable via before_seq.
        assert_eq!(tl.events.first().unwrap().seq, 41);
        assert_eq!(tl.events.last().unwrap().seq, 70);
        assert!(tl.has_more);
        tl.apply_events_page(ThreadEventsResult {
            events: vec![ev(2), ev(10), ev(31)],
            latest_seq: 70,
            has_more: false,
        });
        // An overlapping snapshot should not discard the older pages just loaded.
        tl.apply_subscribe_snapshot(ThreadSubscribeResult {
            events: vec![ev(60), ev(70)],
            latest_seq: 70,
            has_more: true,
            active_run: None,
            context_usage: None,
            thread: None,
        });
        assert_eq!(
            tl.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [2, 10, 31, 41, 60, 70]
        );
        assert!(!tl.has_more);
    }

    #[test]
    fn subscription_replays_only_the_run_transitions_after_its_snapshot() {
        let time = "2026-12-01T10:00:00Z";
        let snapshot = || ThreadSubscribeResult {
            events: vec![],
            latest_seq: 40,
            has_more: false,
            active_run: Some(RunSummary {
                id: RunId("active".into()),
                thread_id: ThreadId("th_1".into()),
                status: RunStatus::Running,
                started_at: time.into(),
                completed_at: None,
                error_code: None,
                error_message: None,
                checkpoint_id: None,
            }),
            context_usage: None,
            thread: None,
        };
        let send = |seq, id, payload| mk_event(seq, Some(id), time, payload);
        let mut tl = ThreadTimeline::default();
        tl.apply_event(send(
            43,
            "queued",
            ThreadEventPayload::RunQueued {
                agent_id: None,
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_delta(RunId("active".into()), 1, DeltaKind::Text, "继续", None);
        tl.apply_subscribe_snapshot(snapshot());
        assert_eq!(tl.active_run.as_ref().unwrap().id.0, "active");
        assert_eq!(tl.streaming_text, "继续");
        tl.apply_event(send(
            47,
            "queued",
            ThreadEventPayload::RunInterrupted { reason: None },
        ));
        tl.apply_event(send(
            50,
            "active",
            ThreadEventPayload::QuestionRequested {
                request_id: RequestId("question".into()),
                questions: vec![],
            },
        ));
        tl.apply_subscribe_snapshot(snapshot());
        assert_eq!(
            tl.active_run.as_ref().unwrap().status,
            RunStatus::WaitingInput
        );
        tl.apply_event(send(
            51,
            "active",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));
        tl.apply_subscribe_snapshot(snapshot());
        assert!(tl.active_run.is_none());
        assert!(tl.streaming_text.is_empty());
        tl.apply_event(send(
            52,
            "next",
            ThreadEventPayload::RunStarted {
                agent_id: None,
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_subscribe_snapshot(snapshot());
        assert_eq!(tl.active_run.as_ref().unwrap().id.0, "next");
    }

    #[test]
    fn cancelling_a_queued_run_preserves_the_active_stream_and_pending_approval() {
        let mut tl = ThreadTimeline::default();
        let send = |seq, run, payload| mk_event(seq, Some(run), "2026-12-01T10:00:00Z", payload);
        tl.apply_event(send(
            1,
            "active",
            ThreadEventPayload::RunStarted {
                agent_id: None,
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_delta(RunId("active".into()), 1, DeltaKind::Text, "尚未完成", None);
        tl.apply_event(send(
            2,
            "active",
            ThreadEventPayload::ApprovalRequested {
                request_id: RequestId("decision".into()),
                approval: ApprovalPayload {
                    tool_name: "test".into(),
                    summary: None,
                    command: None,
                    input: None,
                    risk_level: None,
                    allows_session_grant: false,
                },
            },
        ));
        tl.apply_event(send(
            3,
            "queued",
            ThreadEventPayload::RunQueued {
                agent_id: None,
                instance_id: None,
                model_id: None,
            },
        ));
        assert_eq!(tl.active_run.as_ref().unwrap().id.0, "active");
        tl.apply_event(send(
            4,
            "queued",
            ThreadEventPayload::RunInterrupted { reason: None },
        ));
        assert_eq!(tl.streaming_text, "尚未完成");
        assert_eq!(
            tl.active_run.as_ref().unwrap().status,
            RunStatus::WaitingApproval
        );
        assert_eq!(tl.first_pending_request().unwrap().id.0, "decision");
        tl.apply_events_page(ThreadEventsResult {
            events: vec![],
            latest_seq: 4,
            has_more: false,
        });
        assert_eq!(tl.first_pending_request().unwrap().id.0, "decision");
        assert_eq!(tl.events.len(), 4);
    }

    #[test]
    fn timeline_merges_pages_and_live_events_in_order_with_last_write_winning() {
        let mut tl = ThreadTimeline::default();
        let event = |seq, text: &str| {
            mk_event(
                seq,
                None,
                "2026-12-01T10:00:00Z",
                ThreadEventPayload::Reasoning {
                    text: text.into(),
                    parent_tool_use_id: None,
                },
            )
        };
        let mut expected = BTreeMap::new();
        for seq in [10, 12, 11, 9, 13, 12] {
            let ev = event(seq, "live");
            expected.insert(seq, ev.clone());
            tl.apply_event(ev);
        }
        for page in [vec![1, 2, 3], vec![14, 15], vec![4, 7, 6, 4, 9, 12], vec![]] {
            let events: Vec<_> = page
                .into_iter()
                .enumerate()
                .map(|(i, seq)| {
                    let ev = event(seq, &format!("page {i}"));
                    expected.insert(seq, ev.clone());
                    ev
                })
                .collect();
            tl.apply_events_page(ThreadEventsResult {
                events,
                latest_seq: 15,
                has_more: false,
            });
            assert_eq!(tl.events, expected.values().cloned().collect::<Vec<_>>());
        }
        tl.apply_rewound(9, 7);
        tl.apply_event(event(9, "after rewind"));
        assert_eq!(tl.events.last(), Some(&event(9, "after rewind")));
        assert_eq!(tl.latest_seq, 9);
    }

    #[test]
    fn multi_wave_reasoning_bash_and_checkpoints_merge_into_single_summary_group() {
        let mut tl = ThreadTimeline::default();
        let mut seq = 0u64;
        let mut next = || {
            seq += 1;
            seq
        };
        let rid = Some("run_multi");

        // user -> run-started -> baseline checkpoint -> reasoning + intermediate msg + 3 bash
        // -> reasoning + 3 bash -> reasoning + 2 bash -> reasoning + 1 bash
        // -> final answer -> final checkpoint -> run-completed
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "请逐项检查并验证工作区".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:01Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:01Z",
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("cp_base".into()),
                phase: CheckpointPhase::Baseline,
                label: Some("before".into()),
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:02Z",
            ThreadEventPayload::Reasoning {
                text: "先确定检查范围".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:03Z",
            ThreadEventPayload::MessageAssistant {
                text: "我先执行第一轮状态与测试检查。".into(),
                parent_tool_use_id: None,
            },
        ));

        let waves = [
            (None, 3usize),
            (Some("第一轮通过，继续第二轮检查"), 3usize),
            (Some("继续验证子包 clippy"), 2usize),
            (Some("最后确认 git diff 状态"), 1usize),
        ];
        let mut cmd_idx = 0usize;
        for (thought, count) in waves {
            if let Some(t) = thought {
                tl.apply_event(mk_event(
                    next(),
                    rid,
                    "2026-12-01T10:00:05Z",
                    ThreadEventPayload::Reasoning {
                        text: t.into(),
                        parent_tool_use_id: None,
                    },
                ));
            }
            for _ in 0..count {
                cmd_idx += 1;
                let tid = format!("bash_{cmd_idx}");
                tl.apply_event(mk_event(
                    next(),
                    rid,
                    "2026-12-01T10:00:06Z",
                    ThreadEventPayload::ToolStarted {
                        tool_id: tid.clone(),
                        tool_name: "Bash".into(),
                        summary: Some(format!("cargo test --step {cmd_idx}")),
                        input: Some(json!({ "command": format!("cargo test --step {cmd_idx}") })),
                        parent_tool_use_id: None,
                    },
                ));
                tl.apply_event(mk_event(
                    next(),
                    rid,
                    "2026-12-01T10:00:07Z",
                    ThreadEventPayload::ToolCompleted {
                        tool_id: tid,
                        tool_name: "Bash".into(),
                        is_error: false,
                        output: Some("ok".into()),
                        parent_tool_use_id: None,
                    },
                ));
            }
        }

        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:18Z",
            ThreadEventPayload::MessageAssistant {
                text: "全部 9 条命令检查通过，可以交付。".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:19Z",
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("cp_final".into()),
                phase: CheckpointPhase::Final,
                label: Some("after".into()),
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T10:00:19Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: Some(CheckpointId("cp_final".into())),
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert_eq!(turn.status, TurnStatus::Completed);
        assert_eq!(turn.elapsed_secs(), Some(18));
        assert!(!turn.is_work_forced_open());
        assert!(turn.can_toggle_work());
        assert_eq!(turn.checkpoints.len(), 2);
        assert_eq!(
            turn.answer.as_ref().map(|a| a.text.as_str()),
            Some("全部 9 条命令检查通过，可以交付。")
        );

        // Intermediate message stays inside `turn.work`; all 4 waves (9 bash + 3 reasoning) merge
        // into ONE single `SummaryGroup` after the intermediate message!
        let grouped = turn.grouped_work();
        assert_eq!(
            grouped.len(),
            3,
            "expected [standalone Reasoning, intermediate Message, 1 merged SummaryGroup], got {grouped:?}"
        );
        assert!(matches!(
            &grouped[0],
            WorkEntry::Item(TurnWorkItem::Reasoning { .. })
        ));
        assert!(matches!(
            &grouped[1],
            WorkEntry::Item(TurnWorkItem::Message { text, .. })
                if text == "我先执行第一轮状态与测试检查。"
        ));
        match &grouped[2] {
            WorkEntry::SummaryGroup { items, .. } => {
                assert_eq!(items.len(), 12, "9 bash + 3 interleaved reasoning");
                let counts = summary_counts(items);
                assert_eq!(counts.run, 9, "reasoning must not inflate run count");
                assert_eq!(counts.explore, 0);
                assert!(counts.files.is_empty());
                assert_eq!(summary_icon_kind(items), SummaryIconKind::Run);
            }
            other => panic!("expected merged SummaryGroup, got {other:?}"),
        }
    }

    #[test]
    fn twenty_one_command_session_with_interleaved_reasoning_and_checkpoints_collapses_into_one_group()
     {
        let mut tl = ThreadTimeline::default();
        let mut seq = 0u64;
        let mut next = || {
            seq += 1;
            seq
        };
        let rid = Some("run_21");

        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T12:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "跑完整套 21 条诊断命令".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T12:00:00Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T12:00:00Z",
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("cp_0".into()),
                phase: CheckpointPhase::Baseline,
                label: None,
            },
        ));

        for i in 1..=21usize {
            if i % 4 == 1 {
                tl.apply_event(mk_event(
                    next(),
                    rid,
                    "2026-12-01T12:00:10Z",
                    ThreadEventPayload::Reasoning {
                        text: format!("阶段思考 {i}"),
                        parent_tool_use_id: None,
                    },
                ));
            }
            if i == 10 {
                // Mid-run checkpoint must never split the SummaryGroup.
                tl.apply_event(mk_event(
                    next(),
                    rid,
                    "2026-12-01T12:00:20Z",
                    ThreadEventPayload::CheckpointCreated {
                        checkpoint_id: CheckpointId("cp_mid".into()),
                        phase: CheckpointPhase::Manual,
                        label: Some("mid".into()),
                    },
                ));
            }
            let tid = format!("cmd_{i}");
            tl.apply_event(mk_event(
                next(),
                rid,
                "2026-12-01T12:00:15Z",
                ThreadEventPayload::ToolStarted {
                    tool_id: tid.clone(),
                    tool_name: "Bash".into(),
                    summary: Some(format!("step {i}")),
                    input: Some(json!({ "command": format!("echo step-{i}") })),
                    parent_tool_use_id: None,
                },
            ));
            tl.apply_event(mk_event(
                next(),
                rid,
                "2026-12-01T12:00:16Z",
                ThreadEventPayload::ToolCompleted {
                    tool_id: tid,
                    tool_name: "Bash".into(),
                    is_error: false,
                    output: Some("done".into()),
                    parent_tool_use_id: None,
                },
            ));
        }

        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T12:00:42Z",
            ThreadEventPayload::MessageAssistant {
                text: "21 条诊断命令全部完成。".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            next(),
            rid,
            "2026-12-01T12:00:42Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].elapsed_secs(), Some(42));
        let grouped = turns[0].grouped_work();
        assert_eq!(
            grouped.len(),
            1,
            "all 21 commands + reasoning must merge into 1 SummaryGroup"
        );
        match &grouped[0] {
            WorkEntry::SummaryGroup { items, .. } => {
                let counts = summary_counts(items);
                assert_eq!(counts.run, 21);
                assert_eq!(counts.explore, 0);
                assert!(counts.files.is_empty());
            }
            other => panic!("expected single SummaryGroup, got {other:?}"),
        }
    }

    #[test]
    fn user_message_without_run_id_pairs_with_immediately_following_run_started() {
        let mut tl = ThreadTimeline::default();
        tl.apply_event(mk_event(
            1,
            None,
            "2026-12-01T08:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "帮我查一下依赖".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            Some("run_pair"),
            "2026-12-01T08:00:01Z",
            ThreadEventPayload::RunQueued {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            3,
            Some("run_pair"),
            "2026-12-01T08:00:02Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            4,
            Some("run_pair"),
            "2026-12-01T08:00:05Z",
            ThreadEventPayload::MessageAssistant {
                text: "已核对 Cargo.toml。".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            5,
            Some("run_pair"),
            "2026-12-01T08:00:05Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(
            turns.len(),
            1,
            "MessageUser(run_id: None) + RunQueued/RunStarted(run_id: Some) must pair into ONE turn"
        );
        assert_eq!(turns[0].run_id, Some(RunId("run_pair".into())));
        assert_eq!(turns[0].user_text.as_deref(), Some("帮我查一下依赖"));
        assert_eq!(
            turns[0].answer.as_ref().map(|a| a.text.as_str()),
            Some("已核对 Cargo.toml。")
        );
        assert_eq!(turns[0].elapsed_secs(), Some(3));
    }

    #[test]
    fn pending_approval_breaks_summary_group_empty_shell_and_hidden_tools_filtered() {
        let mut tl = ThreadTimeline::default();
        let rid = Some("run_ap");
        tl.apply_event(mk_event(
            1,
            rid,
            "2026-12-01T09:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "修改并运行测试".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            rid,
            "2026-12-01T09:00:00Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        // Hidden todo tool must not enter `turn.work`.
        tl.apply_event(mk_event(
            3,
            rid,
            "2026-12-01T09:00:01Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "todo_1".into(),
                tool_name: "TodoWrite".into(),
                summary: Some("plan".into()),
                input: None,
                parent_tool_use_id: None,
            },
        ));
        // Two explore tools -> merge into 1 SummaryGroup.
        for (i, fp) in ["Cargo.toml", "src/lib.rs"].iter().enumerate() {
            let tid = format!("read_{i}");
            tl.apply_event(mk_event(
                4 + i as u64 * 2,
                rid,
                "2026-12-01T09:00:02Z",
                ThreadEventPayload::ToolStarted {
                    tool_id: tid.clone(),
                    tool_name: "Read".into(),
                    summary: Some((*fp).into()),
                    input: Some(json!({ "file_path": fp })),
                    parent_tool_use_id: None,
                },
            ));
            tl.apply_event(mk_event(
                5 + i as u64 * 2,
                rid,
                "2026-12-01T09:00:02Z",
                ThreadEventPayload::ToolCompleted {
                    tool_id: tid,
                    tool_name: "Read".into(),
                    is_error: false,
                    output: Some("content".into()),
                    parent_tool_use_id: None,
                },
            ));
        }
        // Empty streaming shell -> filtered out of `group_summaries`.
        tl.apply_event(mk_event(
            8,
            rid,
            "2026-12-01T09:00:03Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "shell_empty".into(),
                tool_name: "Bash".into(),
                summary: None,
                input: None,
                parent_tool_use_id: None,
            },
        ));
        // Pending approval shell -> breaks out of SummaryGroup as standalone item.
        tl.apply_event(mk_event(
            9,
            rid,
            "2026-12-01T09:00:04Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "shell_ap".into(),
                tool_name: "Bash".into(),
                summary: Some("rm -rf build".into()),
                input: Some(json!({ "command": "rm -rf build" })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            10,
            rid,
            "2026-12-01T09:00:04Z",
            ThreadEventPayload::ApprovalRequested {
                request_id: RequestId("req_ap".into()),
                approval: ApprovalPayload {
                    tool_name: "Bash".into(),
                    summary: Some("rm -rf build".into()),
                    command: Some("rm -rf build".into()),
                    input: None,
                    risk_level: Some("high".into()),
                    allows_session_grant: false,
                },
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 1);
        assert_eq!(turns[0].status, TurnStatus::Waiting);
        assert!(turns[0].is_work_forced_open());
        let grouped = turns[0].grouped_work();
        assert_eq!(
            grouped.len(),
            2,
            "expected [SummaryGroup(2 reads), standalone pending Bash]"
        );
        assert!(matches!(&grouped[0], WorkEntry::SummaryGroup { items, .. } if items.len() == 2));
        assert!(matches!(
            &grouped[1],
            WorkEntry::Item(TurnWorkItem::Tool { tool, .. })
                if tool.id == "shell_ap" && tool.pending_approval
        ));
    }

    #[test]
    fn interrupted_turn_stops_running_tools_and_keeps_notices_outside_work() {
        let mut tl = ThreadTimeline::default();
        let rid = Some("run_int");
        tl.apply_event(mk_event(
            1,
            rid,
            "2026-12-01T11:00:00+08:00",
            ThreadEventPayload::MessageUser {
                text: "执行构建".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            rid,
            "2026-12-01T11:00:00.200+08:00",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            3,
            rid,
            "2026-12-01T11:00:01+08:00",
            ThreadEventPayload::Notice {
                key: Some("env".into()),
                message: "工作区存在未提交改动".into(),
                level: Some(NoticeLevel::Warning),
            },
        ));
        tl.apply_event(mk_event(
            4,
            rid,
            "2026-12-01T11:00:02+08:00",
            ThreadEventPayload::ToolStarted {
                tool_id: "b1".into(),
                tool_name: "Bash".into(),
                summary: Some("cargo build".into()),
                input: Some(json!({ "command": "cargo build" })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            5,
            rid,
            "2026-12-01T11:00:04.200+08:00",
            ThreadEventPayload::RunInterrupted {
                reason: Some("user-cancel".into()),
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert_eq!(turn.status, TurnStatus::Interrupted);
        assert!(turn.is_work_forced_open());
        assert!(!turn.can_toggle_work());
        assert_eq!(turn.elapsed_secs(), Some(4));
        assert_eq!(turn.notices.len(), 1);
        assert_eq!(turn.notices[0].message, "工作区存在未提交改动");
        assert!(matches!(
            turn.work.first(),
            Some(TurnWorkItem::Tool { tool, .. }) if tool.status == ToolStatus::Stopped
        ));
    }

    #[test]
    fn summary_icon_priority_and_change_file_dedup() {
        let mk_tool = |id: &str, name: &str, fp: Option<&str>| TurnWorkItem::Tool {
            key: format!("tool-{id}"),
            tool: TurnToolCall {
                id: id.into(),
                name: name.into(),
                summary: fp.map(str::to_owned),
                command: None,
                file_path: fp.map(str::to_owned),
                output: None,
                status: ToolStatus::Completed,
                pending_approval: false,
            },
        };

        let items = vec![
            mk_tool("1", "Read", Some("README.md")),
            mk_tool("2", "Bash", None),
            mk_tool("3", "Edit", Some("./src/lib.rs")),
            mk_tool("4", "Edit", Some("src/lib.rs")),
        ];
        let counts = summary_counts(&items);
        assert_eq!(counts.explore, 1);
        assert_eq!(counts.run, 1);
        assert_eq!(counts.files, vec!["src/lib.rs".to_owned()]);
        assert_eq!(counts.unresolved, 0);
        assert_eq!(summary_icon_kind(&items), SummaryIconKind::Change);

        let mut with_browser = items;
        with_browser.push(mk_tool("5", "browser_navigate", None));
        assert_eq!(summary_icon_kind(&with_browser), SummaryIconKind::Browser);

        let reasoning_only = vec![TurnWorkItem::Reasoning {
            key: "r1".into(),
            seq: Some(1),
            text: "thinking".into(),
            streaming: false,
        }];
        assert_eq!(
            summary_icon_kind(&reasoning_only),
            SummaryIconKind::Reasoning
        );
        assert_eq!(summary_counts(&reasoning_only).total_actions(), 0);
    }

    #[test]
    fn projected_turn_extracts_and_merges_file_changes_and_checkpoint_pair() {
        let r1 = Some("r1");
        let mut tl = ThreadTimeline::default();
        tl.apply_event(mk_event(
            1,
            r1,
            "2026-04-12T10:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "Edit theme and add helper".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            r1,
            "2026-04-12T10:00:00Z",
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("cp_base_1".into()),
                phase: CheckpointPhase::Baseline,
                label: None,
            },
        ));
        // Edit #1 to src/theme.rs (+2 -1)
        tl.apply_event(mk_event(
            3,
            r1,
            "2026-04-12T10:00:01Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "ed1".into(),
                tool_name: "Edit".into(),
                summary: Some("src/theme.rs".into()),
                input: Some(json!({
                    "file_path": "./src/theme.rs",
                    "old_string": "let a = 1;\nlet b = 2;",
                    "new_string": "let a = 1;\nlet b = 3;\nlet c = 4;"
                })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            4,
            r1,
            "2026-04-12T10:00:02Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: "ed1".into(),
                tool_name: "Edit".into(),
                is_error: false,
                output: Some("ok".into()),
                parent_tool_use_id: None,
            },
        ));
        // Edit #2 to same file src/theme.rs (+1 -0) -> merges to (+3 -1)
        tl.apply_event(mk_event(
            5,
            r1,
            "2026-04-12T10:00:03Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "ed2".into(),
                tool_name: "Edit".into(),
                summary: Some("src/theme.rs".into()),
                input: Some(json!({
                    "file_path": "src/theme.rs",
                    "old_string": "let c = 4;",
                    "new_string": "let c = 4;\nlet d = 5;"
                })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            6,
            r1,
            "2026-04-12T10:00:04Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: "ed2".into(),
                tool_name: "Edit".into(),
                is_error: false,
                output: Some("ok".into()),
                parent_tool_use_id: None,
            },
        ));
        // Failed edit must NOT be counted
        tl.apply_event(mk_event(
            7,
            r1,
            "2026-04-12T10:00:05Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "ed_fail".into(),
                tool_name: "Edit".into(),
                summary: Some("src/ignored.rs".into()),
                input: Some(json!({
                    "file_path": "src/ignored.rs",
                    "old_string": "x",
                    "new_string": "y\nz"
                })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            8,
            r1,
            "2026-04-12T10:00:06Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: "ed_fail".into(),
                tool_name: "Edit".into(),
                is_error: true,
                output: Some("mismatch".into()),
                parent_tool_use_id: None,
            },
        ));
        // Write new file (+3 -0)
        tl.apply_event(mk_event(
            9,
            r1,
            "2026-04-12T10:00:07Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "w1".into(),
                tool_name: "Write".into(),
                summary: Some("src/helper.rs".into()),
                input: Some(json!({
                    "file_path": "src/helper.rs",
                    "content": "pub fn ok() -> bool {\n    true\n}\n"
                })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            10,
            r1,
            "2026-04-12T10:00:08Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: "w1".into(),
                tool_name: "Write".into(),
                is_error: false,
                output: Some("written".into()),
                parent_tool_use_id: None,
            },
        ));
        // Multi-file apply_patch updating src/helper.rs (+1 -1) and adding src/nav.rs (+2 -0)
        tl.apply_event(mk_event(
            11,
            r1,
            "2026-04-12T10:00:08Z",
            ThreadEventPayload::ToolStarted {
                tool_id: "p1".into(),
                tool_name: "apply_patch".into(),
                summary: None,
                input: Some(json!({
                    "patch": "*** Begin Patch\n*** Update File: src/helper.rs\n@@\n-    true\n+    false\n*** Add File: src/nav.rs\n+pub fn nav() {}\n+pub const W: f32 = 48.0;\n*** End Patch"
                })),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            12,
            r1,
            "2026-04-12T10:00:09Z",
            ThreadEventPayload::ToolCompleted {
                tool_id: "p1".into(),
                tool_name: "apply_patch".into(),
                is_error: false,
                output: Some("patched".into()),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            13,
            r1,
            "2026-04-12T10:00:09Z",
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("cp_final_1".into()),
                phase: CheckpointPhase::Final,
                label: None,
            },
        ));
        tl.apply_event(mk_event(
            14,
            r1,
            "2026-04-12T10:00:10Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: Some(CheckpointId("cp_final_1".into())),
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 1);
        assert_eq!(
            turns[0].files,
            vec![
                TurnFileChange {
                    path: "src/theme.rs".into(),
                    added: 3,
                    removed: 1,
                },
                TurnFileChange {
                    path: "src/helper.rs".into(),
                    added: 4,
                    removed: 1,
                },
                TurnFileChange {
                    path: "src/nav.rs".into(),
                    added: 2,
                    removed: 0,
                },
            ]
        );
        assert_eq!(
            turns[0].checkpoint_pair(),
            Some((
                &CheckpointId("cp_base_1".into()),
                &CheckpointId("cp_final_1".into()),
            ))
        );
    }

    #[test]
    fn projected_turns_populate_user_attachments_and_bind_pure_image_turns() {
        use pigcode_protocol::{AttachmentId, ImageAttachmentRef};

        let att1 = ImageAttachmentRef {
            id: AttachmentId("att_1".into()),
            mime_type: "image/png".into(),
            file_name: "wireframe.png".into(),
            size_bytes: 2048,
            width: Some(800),
            height: Some(600),
        };
        let att2 = ImageAttachmentRef {
            id: AttachmentId("att_2".into()),
            mime_type: "image/webp".into(),
            file_name: "bug.webp".into(),
            size_bytes: 4096,
            width: Some(1024),
            height: Some(768),
        };

        let mut tl = ThreadTimeline::default();

        // Turn 1: Pure-image MessageUser with run_id: None followed by RunQueued/RunStarted ->
        // must pair into ONE turn cleanly with `user_text == None` and `user_attachments == [att1]`.
        tl.apply_event(mk_event(
            1,
            None,
            "2026-12-02T10:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "   ".into(),
                attachments: vec![att1.clone()],
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            Some("run_img_1"),
            "2026-12-02T10:00:01Z",
            ThreadEventPayload::RunQueued {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            3,
            Some("run_img_1"),
            "2026-12-02T10:00:02Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            4,
            Some("run_img_1"),
            "2026-12-02T10:00:03Z",
            ThreadEventPayload::MessageAssistant {
                text: "已查看线框图".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            5,
            Some("run_img_1"),
            "2026-12-02T10:00:04Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        // Turn 2: Text + image MessageUser with explicit run_id
        tl.apply_event(mk_event(
            6,
            Some("run_img_2"),
            "2026-12-02T10:01:00Z",
            ThreadEventPayload::MessageUser {
                text: "帮我定位这个界面错位".into(),
                attachments: vec![att2.clone()],
                skill_refs: vec![SkillRef {
                    id: "project-agents:review".into(),
                    name: "review".into(),
                }],
            },
        ));
        tl.apply_event(mk_event(
            7,
            Some("run_img_2"),
            "2026-12-02T10:01:01Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            8,
            Some("run_img_2"),
            "2026-12-02T10:01:03Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(
            turns.len(),
            2,
            "pure-image turn must not split into two turns"
        );

        assert_eq!(turns[0].run_id, Some(RunId("run_img_1".into())));
        assert_eq!(turns[0].user_seq, Some(1));
        assert_eq!(turns[0].user_text, None);
        assert_eq!(turns[0].user_attachments, vec![att1.clone()]);
        assert!(turns[0].has_user_message());
        assert_eq!(
            turns[0].answer.as_ref().map(|a| a.text.as_str()),
            Some("已查看线框图")
        );

        assert_eq!(turns[1].run_id, Some(RunId("run_img_2".into())));
        assert_eq!(turns[1].user_text.as_deref(), Some("帮我定位这个界面错位"));
        assert_eq!(turns[1].user_attachments, vec![att2.clone()]);
        assert_eq!(
            turns[1].user_skill_refs,
            vec![SkillRef {
                id: "project-agents:review".into(),
                name: "review".into(),
            }]
        );
        assert!(turns[1].has_user_message());

        let items = tl.projected_items();
        assert!(matches!(
            &items[0],
            TimelineItem::UserMessage { seq: 1, attachments, skill_refs, .. }
                if attachments == &[att1] && skill_refs.is_empty()
        ));
        assert!(items.iter().any(|item| matches!(
            item,
            TimelineItem::UserMessage { seq: 6, skill_refs, .. }
                if skill_refs.len() == 1 && skill_refs[0].id == "project-agents:review"
        )));
    }

    #[test]
    fn stall_notice_tracks_resolution_and_recognizes_legacy_format() {
        let mut tl = ThreadTimeline::default();
        tl.apply_event(mk_event(
            1,
            Some("run_s1"),
            "2026-12-07T01:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "请打开 example.com".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            Some("run_s1"),
            "2026-12-07T01:00:01Z",
            ThreadEventPayload::RunStarted {
                agent_id: Some("claude".into()),
                instance_id: None,
                model_id: None,
            },
        ));
        tl.apply_event(mk_event(
            3,
            Some("run_s1"),
            "2026-12-07T01:02:01Z",
            ThreadEventPayload::Notice {
                key: Some(RUN_STALLED_NOTICE_KEY.into()),
                message: "Run run_s1 has produced no events for 120s.".into(),
                level: Some(NoticeLevel::Warning),
            },
        ));

        // While still silent and running, stall notice remains unresolved.
        let active_turns = tl.projected_turns();
        assert_eq!(active_turns.len(), 1);
        assert_eq!(active_turns[0].notices.len(), 1);
        assert!(active_turns[0].notices[0].is_stall_notice());
        assert_eq!(
            active_turns[0].notices[0].notice_key.as_deref(),
            Some(RUN_STALLED_NOTICE_KEY)
        );
        assert!(!active_turns[0].notices[0].resolved);

        // Once forward activity arrives, earlier stall notice is marked resolved.
        tl.apply_event(mk_event(
            4,
            Some("run_s1"),
            "2026-12-07T01:05:00Z",
            ThreadEventPayload::MessageAssistant {
                text: "已打开 https://example.com。".into(),
                parent_tool_use_id: None,
            },
        ));
        let resumed_turns = tl.projected_turns();
        assert!(resumed_turns[0].notices[0].resolved);

        // Legacy stall notice persisted without `key` is still recognized.
        let mut legacy = ThreadTimeline::default();
        legacy.apply_event(mk_event(
            1,
            Some("run_legacy"),
            "2026-12-07T01:00:00Z",
            ThreadEventPayload::Notice {
                key: None,
                message: "Run run_legacy has produced no events for 120s.".into(),
                level: Some(NoticeLevel::Warning),
            },
        ));
        legacy.apply_event(mk_event(
            2,
            Some("run_legacy"),
            "2026-12-07T01:02:05Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));
        let legacy_turns = legacy.projected_turns();
        assert!(legacy_turns[0].notices[0].is_stall_notice());
        assert!(legacy_turns[0].notices[0].resolved);
    }

    #[test]
    fn classify_tool_family_and_summary_match_both_new_and_legacy_cua_and_browser_names() {
        for cu_tool in [
            "mcp__desktop-control__computer_click",
            "mcp__desktop-control__computer_open_app",
            "mcp__desktop-control__click",
            "MCP__DESKTOP-CONTROL__SCREENSHOT",
            "mcp__computer-use__computer_click",
            "mcp__computer-use__computer_open_app",
            "mcp__computer-use__click",
            "mcp__pigcode-computer-use__computer_click",
            "mcp__pigcode-computer-use__computer_appshot",
            "mcp__pigcode-computer-use__click",
            "MCP__COMPUTER-USE__SCREENSHOT",
        ] {
            assert_eq!(
                classify_tool_family(cu_tool),
                ToolFamily::ComputerUse,
                "expected ToolFamily::ComputerUse for `{cu_tool}`"
            );
        }

        for bu_tool in [
            "mcp__browser-use__browser_open",
            "mcp__browser-use__browser_screenshot",
            "mcp__browser-use__navigate",
            "mcp__pigcode-browser-use__browser_open",
            "mcp__pigcode-browser-use__browser_run",
            "mcp__pigcode-browser-use__navigate",
            "MCP__BROWSER-USE__SCREENSHOT",
        ] {
            assert_eq!(
                classify_tool_family(bu_tool),
                ToolFamily::Browser,
                "expected ToolFamily::Browser for `{bu_tool}`"
            );
        }

        assert_eq!(
            strip_mcp_tool_prefix("mcp__desktop-control__computer_click"),
            "computer_click"
        );
        assert_eq!(
            strip_mcp_tool_prefix("mcp__computer-use__computer_click"),
            "computer_click"
        );
        assert_eq!(
            strip_mcp_tool_prefix("mcp__pigcode-computer-use__computer_click"),
            "computer_click"
        );
        assert_eq!(
            strip_mcp_tool_prefix("mcp__browser-use__browser_open"),
            "browser_open"
        );
        assert_eq!(
            strip_mcp_tool_prefix("mcp__pigcode-browser-use__browser_open"),
            "browser_open"
        );

        let mk_cu_item = |id: &str, name: &str| TurnWorkItem::Tool {
            key: format!("tool-{id}"),
            tool: TurnToolCall {
                id: id.to_owned(),
                name: name.to_owned(),
                summary: None,
                command: None,
                file_path: None,
                output: Some(r#"{"window":{"appName":"Calculator"}}"#.to_owned()),
                status: ToolStatus::Completed,
                pending_approval: false,
            },
        };
        let cu_items = vec![
            mk_cu_item("0", "mcp__desktop-control__computer_click"),
            mk_cu_item("1", "mcp__computer-use__click"),
            mk_cu_item("2", "mcp__pigcode-computer-use__computer_appshot"),
        ];
        let cu_counts = summary_counts(&cu_items);
        assert_eq!(cu_counts.computer_use, 3);
        assert_eq!(cu_counts.computer_use_app.as_deref(), Some("Calculator"));
        assert_eq!(summary_icon_kind(&cu_items), SummaryIconKind::ComputerUse);

        let bu_items = vec![
            mk_cu_item("3", "mcp__browser-use__open"),
            mk_cu_item("4", "mcp__pigcode-browser-use__browser_snapshot"),
        ];
        let bu_counts = summary_counts(&bu_items);
        assert_eq!(bu_counts.browser, 2);
        assert_eq!(summary_icon_kind(&bu_items), SummaryIconKind::Browser);
    }

    #[test]
    fn subagent_wakeup_info_and_delegated_subagents_classification() {
        let mut tl = ThreadTimeline::default();
        tl.apply_event(mk_event(
            1,
            Some("run_1"),
            "2026-12-10T01:00:00Z",
            ThreadEventPayload::MessageUser {
                text: "请审查 src/lib.rs".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            2,
            Some("run_1"),
            "2026-12-10T01:00:01Z",
            ThreadEventPayload::SubagentStarted {
                tool_id: "delegate_task_1".into(),
                name: Some("Claude Code · 只读代码审查".into()),
                prompt: Some("审查 src/lib.rs".into()),
                child_thread_id: Some(ThreadId("th_child_1".into())),
                target_agent_id: Some("claude".into()),
                target_model_id: Some("opencode-go/glm-5.4".into()),
                isolation: Some("shared".into()),
            },
        ));
        tl.apply_event(mk_event(
            3,
            Some("run_1"),
            "2026-12-10T01:00:02Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        // Wakeup Turn 2 (inline `<subagent_result>` format).
        tl.apply_event(mk_event(
            4,
            Some("run_2"),
            "2026-12-10T01:00:15Z",
            ThreadEventPayload::MessageUser {
                text: "[子代理完成通知]\n以下委派子代理已完成运行：\n\n<subagent_result task_id=\"task_1\" title=\"只读代码审查\" agent=\"claude\" status=\"completed\">\n发现 3 个问题\n</subagent_result>".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));
        tl.apply_event(mk_event(
            5,
            Some("run_2"),
            "2026-12-10T01:00:16Z",
            ThreadEventPayload::MessageAssistant {
                text: "汇总完成".into(),
                parent_tool_use_id: None,
            },
        ));
        tl.apply_event(mk_event(
            6,
            Some("run_2"),
            "2026-12-10T01:00:17Z",
            ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            },
        ));

        // Wakeup Turn 3 (question wakeup).
        tl.apply_event(mk_event(
            7,
            Some("run_3"),
            "2026-12-10T01:01:00Z",
            ThreadEventPayload::MessageUser {
                text: "[子代理提问通知]\n委派子代理「架构方案」向你提出问题".into(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ));

        let turns = tl.projected_turns();
        assert_eq!(turns.len(), 3);
        assert!(turns[0].subagent_wakeup_info().is_none());
        assert_eq!(turns[0].delegated_subagents().len(), 1);
        assert!(!turns[0].has_non_promoted_work());

        let w1 = turns[1].subagent_wakeup_info().expect("wakeup turn");
        assert!(!w1.is_question);
        assert_eq!(w1.task_count, 1);
        assert_eq!(w1.label, "子代理「只读代码审查」已完成 · 自动唤醒继续处理");

        let w2 = turns[2].subagent_wakeup_info().expect("question wakeup");
        assert!(w2.is_question);
        assert_eq!(w2.label, "子代理「架构方案」提出待确认问题 · 自动唤醒");
    }
}
