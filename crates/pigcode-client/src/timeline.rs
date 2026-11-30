//! Per-thread event timeline reducer, live streaming delta buffer, pending request tracker,
//! and UI-ready timeline projection.

use std::collections::BTreeMap;

use pigcode_protocol::methods::{ThreadEventsResult, ThreadSubscribeResult};
use pigcode_protocol::{
    CheckpointId, CheckpointPhase, CheckpointSummary, DeltaKind, NoticeLevel, PendingRequestKind,
    PendingRequestView, PlanStep, RequestId, RunId, RunStatus, RunSummary, ThreadEvent,
    ThreadEventPayload,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    /// Applies the initial/catch-up snapshot returned by `thread.subscribe`.
    pub fn apply_subscribe_snapshot(&mut self, res: ThreadSubscribeResult) {
        self.merge_events(res.events);
        self.latest_seq = self.latest_seq.max(res.latest_seq);
        self.has_more = res.has_more;
        self.active_run = res.active_run;
        self.rebuild_derived_state();
        if self.active_run.is_none() {
            self.clear_streaming();
        }
    }

    /// Applies a backward/forward page returned by `thread.events`.
    pub fn apply_events_page(&mut self, res: ThreadEventsResult) {
        self.merge_events(res.events);
        self.latest_seq = self.latest_seq.max(res.latest_seq);
        self.has_more = res.has_more;
        self.rebuild_derived_state();
    }

    /// Applies one incremental `HostEvent::ThreadEvent`.
    pub fn apply_event(&mut self, event: ThreadEvent) {
        self.latest_seq = self.latest_seq.max(event.seq);
        match &event.payload {
            ThreadEventPayload::RunQueued { .. } => {
                if let Some(run_id) = event.run_id.clone() {
                    self.active_run = Some(RunSummary {
                        id: run_id,
                        thread_id: event.thread_id.clone(),
                        status: RunStatus::Queued,
                        started_at: event.created_at.clone(),
                        completed_at: None,
                        error_code: None,
                        error_message: None,
                        checkpoint_id: None,
                    });
                }
            }
            ThreadEventPayload::RunStarted { .. } => {
                self.clear_streaming();
                if let Some(run_id) = event.run_id.clone() {
                    self.active_run = Some(RunSummary {
                        id: run_id,
                        thread_id: event.thread_id.clone(),
                        status: RunStatus::Running,
                        started_at: event.created_at.clone(),
                        completed_at: None,
                        error_code: None,
                        error_message: None,
                        checkpoint_id: None,
                    });
                }
            }
            ThreadEventPayload::MessageAssistant {
                parent_tool_use_id, ..
            } => {
                if parent_tool_use_id.is_none() {
                    self.streaming_text.clear();
                }
            }
            ThreadEventPayload::Reasoning {
                parent_tool_use_id, ..
            } => {
                if parent_tool_use_id.is_none() {
                    self.streaming_reasoning.clear();
                }
            }
            ThreadEventPayload::ToolCompleted { tool_id, .. } => {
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
                if let Some(run) = &mut self.active_run {
                    run.status = RunStatus::WaitingApproval;
                }
            }
            ThreadEventPayload::ApprovalResolved { request_id, .. } => {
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
                if let Some(run) = &mut self.active_run {
                    run.status = RunStatus::WaitingInput;
                }
            }
            ThreadEventPayload::QuestionAnswered { request_id, .. } => {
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
            ThreadEventPayload::RunCompleted { .. }
            | ThreadEventPayload::RunFailed { .. }
            | ThreadEventPayload::RunInterrupted { .. } => {
                self.active_run = None;
                self.pending_requests.clear();
                self.clear_streaming();
            }
            _ => {}
        }
        self.merge_events(vec![event]);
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
            self.streaming_run_id = Some(run_id);
            self.streaming_revision = 0;
            self.streaming_text.clear();
            self.streaming_reasoning.clear();
            self.streaming_tool_outputs.clear();
        }
        if revision < self.streaming_revision {
            return;
        }
        self.streaming_revision = revision;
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
                ThreadEventPayload::MessageUser { text } => {
                    out.push(TimelineItem::UserMessage {
                        seq: ev.seq,
                        text: text.clone(),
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

    fn merge_events(&mut self, incoming: Vec<ThreadEvent>) {
        if incoming.is_empty() {
            return;
        }
        let mut by_seq: BTreeMap<u64, ThreadEvent> = self
            .events
            .drain(..)
            .map(|e| (e.seq, e))
            .collect();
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
                    pending.clear();
                }
                _ => {}
            }
        }

        self.plan_steps = plan;
        // Only retain unresolved requests if there is an active run on the thread.
        if self.active_run.is_some() {
            self.pending_requests = pending;
        } else {
            self.pending_requests.clear();
        }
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
