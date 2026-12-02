//! UI-agnostic multi-host client state machine, per-thread timeline reducer, offline snapshot
//! cache, and remote Noise IK initiator client.

pub mod remote;
pub mod timeline;

use std::collections::BTreeMap;

use pigcode_protocol::methods::{
    PairingViewResult, RelayViewResult, ThreadEventsResult, ThreadSubscribeResult,
};
use pigcode_protocol::{
    AgentInstanceOption, CheckpointSummary, DeviceSummary, HostEvent, HostId, HostSummary,
    ProjectId, ProjectSummary, ThreadEventPayload, ThreadId, ThreadStatus, ThreadSummary,
    WorktreeSummary,
};
use serde::{Deserialize, Serialize};

pub use pigcode_protocol::{AttachmentId, ImageAttachmentRef};
pub use remote::{
    RemoteClientError, RemoteHostCredentials, RemotePairingUpdate, RemoteRpcSession,
    RemoteSessionWelcome, current_desktop_platform, notification_to_host_event,
};
pub use timeline::{
    ProjectedTurn, SummaryCategory, SummaryCounts, SummaryIconKind, ThreadTimeline, TimelineItem,
    ToolFamily, ToolStatus, ToolTraceItem, TurnAnswer, TurnCheckpoint, TurnFileChange, TurnNotice,
    TurnQuestionItem, TurnStatus, TurnSubagentCall, TurnToolCall, TurnWorkItem, WorkEntry,
    active_summary_item, classify_tool_family, group_summaries, is_empty_streaming_shell,
    is_hidden_tool, joins_summary, summary_category, summary_counts, summary_icon_kind,
    turn_elapsed_secs,
};

/// Active transport channel connecting this client to a Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostChannel {
    LocalKernel,
    LanDirect,
    Relay,
    OfflineCache,
}

impl HostChannel {
    /// Human-readable Chinese label for UI display.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LocalKernel => "本机内核",
            Self::LanDirect => "直连 LAN",
            Self::Relay => "经中继",
            Self::OfflineCache => "离线 · 只读缓存",
        }
    }
}

/// Complete per-host runtime & metadata slot managed by [`ClientStore`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostSlot {
    pub summary: HostSummary,
    pub online: bool,
    pub channel: HostChannel,
    #[serde(default)]
    pub runtime: String,
    #[serde(default)]
    pub active_runs: u32,
    #[serde(default)]
    pub pending_requests: u32,
    #[serde(default)]
    pub agents: Vec<AgentInstanceOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_view: Option<RelayViewResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pairing_view: Option<PairingViewResult>,
    #[serde(default)]
    pub devices: Vec<DeviceSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

impl HostSlot {
    /// Constructs a default online slot from a [`HostSummary`].
    #[must_use]
    pub fn from_summary(summary: HostSummary) -> Self {
        let channel = if summary.is_local {
            HostChannel::LocalKernel
        } else {
            HostChannel::OfflineCache
        };
        let online = summary.is_local;
        Self {
            summary,
            online,
            channel,
            runtime: String::new(),
            active_runs: 0,
            pending_requests: 0,
            agents: Vec::new(),
            default_instance_id: None,
            relay_view: None,
            pairing_view: None,
            devices: Vec::new(),
            last_error: None,
        }
    }
}

/// Serializable read-only snapshot persisted on disk so offline remote hosts stay browsable.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineSnapshot {
    pub hosts: Vec<HostSummary>,
    pub projects: Vec<(HostId, ProjectSummary)>,
    pub threads: Vec<ThreadSummary>,
    pub timelines: BTreeMap<String, ThreadTimeline>,
}

/// Multi-host UI-agnostic client state reducer.
#[derive(Debug, Default, Clone)]
pub struct ClientStore {
    hosts: BTreeMap<String, HostSummary>,
    host_slots: BTreeMap<String, HostSlot>,
    projects: BTreeMap<String, ProjectSummary>,
    project_hosts: BTreeMap<String, HostId>,
    threads: BTreeMap<String, ThreadSummary>,
    timelines: BTreeMap<String, ThreadTimeline>,
    worktrees: BTreeMap<String, Vec<WorktreeSummary>>,
}

impl ClientStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_host(&mut self, host: HostSummary) {
        let id = host.id.0.clone();
        self.hosts.insert(id.clone(), host.clone());
        self.host_slots
            .entry(id)
            .and_modify(|slot| slot.summary = host.clone())
            .or_insert_with(|| HostSlot::from_summary(host));
    }

    pub fn upsert_host_slot(&mut self, slot: HostSlot) {
        let id = slot.summary.id.0.clone();
        self.hosts.insert(id.clone(), slot.summary.clone());
        self.host_slots.insert(id, slot);
    }

    pub fn set_host_offline(&mut self, host_id: &HostId, reason: Option<String>) {
        if let Some(slot) = self.host_slots.get_mut(&host_id.0) {
            slot.online = false;
            slot.channel = HostChannel::OfflineCache;
            slot.last_error = reason;
        }
    }

    pub fn remove_host(&mut self, host_id: &HostId) {
        let _ = self.hosts.remove(&host_id.0);
        let _ = self.host_slots.remove(&host_id.0);
        let removed_projects: Vec<String> = self
            .project_hosts
            .iter()
            .filter(|(_, hid)| *hid == host_id)
            .map(|(pid, _)| pid.clone())
            .collect();
        for pid in removed_projects {
            let _ = self.projects.remove(&pid);
            let _ = self.project_hosts.remove(&pid);
            let _ = self.worktrees.remove(&pid);
        }
        let removed_threads: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, th)| &th.host_id == host_id)
            .map(|(tid, _)| tid.clone())
            .collect();
        for tid in removed_threads {
            let _ = self.threads.remove(&tid);
            let _ = self.timelines.remove(&tid);
        }
    }

    pub fn hosts(&self) -> impl Iterator<Item = &HostSummary> {
        self.hosts.values()
    }

    pub fn host_slots(&self) -> impl Iterator<Item = &HostSlot> {
        self.host_slots.values()
    }

    #[must_use]
    pub fn host_slot(&self, id: &HostId) -> Option<&HostSlot> {
        self.host_slots.get(&id.0)
    }

    pub fn host_slot_mut(&mut self, id: &HostId) -> Option<&mut HostSlot> {
        self.host_slots.get_mut(&id.0)
    }

    pub fn projects(&self) -> impl Iterator<Item = &ProjectSummary> {
        self.projects.values()
    }

    pub fn threads(&self) -> impl Iterator<Item = &ThreadSummary> {
        self.threads.values()
    }

    #[must_use]
    pub fn project(&self, id: &ProjectId) -> Option<&ProjectSummary> {
        self.projects.get(&id.0)
    }

    #[must_use]
    pub fn project_host(&self, id: &ProjectId) -> Option<&HostId> {
        self.project_hosts.get(&id.0)
    }

    #[must_use]
    pub fn thread(&self, id: &ThreadId) -> Option<&ThreadSummary> {
        self.threads.get(&id.0)
    }

    /// Marks a thread as read up to `seq` locally so the active open thread never flashes unread.
    pub fn mark_thread_read(&mut self, id: &ThreadId, seq: u64) {
        if let Some(th) = self.threads.get_mut(&id.0) {
            if seq > th.read_seq {
                th.read_seq = seq;
            }
            th.unread = false;
        }
    }

    #[must_use]
    pub fn host(&self, id: &HostId) -> Option<&HostSummary> {
        self.hosts.get(&id.0)
    }

    #[must_use]
    pub fn timeline(&self, id: &ThreadId) -> Option<&ThreadTimeline> {
        self.timelines.get(&id.0)
    }

    pub fn timeline_mut(&mut self, id: &ThreadId) -> &mut ThreadTimeline {
        self.timelines.entry(id.0.clone()).or_default()
    }

    /// Replaces the complete project list for `host_id` (e.g. after `project.list` hydration).
    pub fn set_host_projects(&mut self, host_id: &HostId, projects: Vec<ProjectSummary>) {
        let stale: Vec<String> = self
            .project_hosts
            .iter()
            .filter(|(_, hid)| *hid == host_id)
            .map(|(pid, _)| pid.clone())
            .collect();
        for pid in stale {
            let _ = self.projects.remove(&pid);
            let _ = self.project_hosts.remove(&pid);
        }
        for project in projects {
            let pid = project.id.0.clone();
            self.projects.insert(pid.clone(), project);
            self.project_hosts.insert(pid, host_id.clone());
        }
    }

    /// Replaces the complete thread list for `host_id` (e.g. after `thread.list` hydration).
    pub fn set_host_threads(&mut self, host_id: &HostId, threads: Vec<ThreadSummary>) {
        let stale: Vec<String> = self
            .threads
            .iter()
            .filter(|(_, th)| &th.host_id == host_id)
            .map(|(tid, _)| tid.clone())
            .collect();
        for tid in stale {
            let _ = self.threads.remove(&tid);
        }
        for thread in threads {
            self.threads.insert(thread.id.0.clone(), thread);
        }
    }

    /// Updates cached Agent instances for `host_id`.
    pub fn set_host_agents(
        &mut self,
        host_id: &HostId,
        agents: Vec<AgentInstanceOption>,
        default_instance_id: Option<String>,
    ) {
        if let Some(slot) = self.host_slots.get_mut(&host_id.0) {
            slot.agents = agents;
            if default_instance_id.is_some() {
                slot.default_instance_id = default_instance_id;
            } else if slot.default_instance_id.is_none() {
                slot.default_instance_id = slot
                    .agents
                    .iter()
                    .find(|a| a.available)
                    .or_else(|| slot.agents.first())
                    .map(|a| a.id.clone());
            }
        }
    }

    /// Applies `thread.subscribe` snapshot to a thread's timeline.
    pub fn apply_thread_subscribe(&mut self, thread_id: &ThreadId, res: ThreadSubscribeResult) {
        let latest = res.latest_seq;
        self.timeline_mut(thread_id).apply_subscribe_snapshot(res);
        if let Some(th) = self.threads.get_mut(&thread_id.0) {
            th.latest_seq = th.latest_seq.max(latest);
        }
    }

    /// Applies `thread.events` page to a thread's timeline.
    pub fn apply_thread_events(&mut self, thread_id: &ThreadId, res: ThreadEventsResult) {
        let latest = res.latest_seq;
        self.timeline_mut(thread_id).apply_events_page(res);
        if let Some(th) = self.threads.get_mut(&thread_id.0) {
            th.latest_seq = th.latest_seq.max(latest);
        }
    }

    /// Updates the cached checkpoints list for a thread.
    pub fn set_thread_checkpoints(
        &mut self,
        thread_id: &ThreadId,
        checkpoints: Vec<CheckpointSummary>,
    ) {
        self.timeline_mut(thread_id).checkpoints = checkpoints;
    }

    /// Updates the cached worktrees list for a project.
    pub fn set_project_worktrees(
        &mut self,
        project_id: &ProjectId,
        worktrees: Vec<WorktreeSummary>,
    ) {
        self.worktrees.insert(project_id.0.clone(), worktrees);
    }

    /// Returns cached worktrees for a project.
    #[must_use]
    pub fn worktrees_for_project(&self, project_id: &ProjectId) -> &[WorktreeSummary] {
        self.worktrees
            .get(&project_id.0)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Reduces a [`HostEvent`] without explicit host tagging (kept for M0/M1 compatibility).
    pub fn apply_event(&mut self, event: HostEvent) {
        let fallback_host = self.hosts.values().next().map(|h| h.id.clone());
        self.apply_event_inner(fallback_host.as_ref(), event);
    }

    /// Reduces a [`HostEvent`] originating from `host_id`.
    pub fn apply_event_for_host(&mut self, host_id: &HostId, event: HostEvent) {
        self.apply_event_inner(Some(host_id), event);
    }

    fn apply_event_inner(&mut self, host_id: Option<&HostId>, event: HostEvent) {
        match event {
            HostEvent::ProjectChanged { project, removed } => {
                if removed {
                    let _ = self.projects.remove(&project.id.0);
                    let _ = self.project_hosts.remove(&project.id.0);
                    let _ = self.worktrees.remove(&project.id.0);
                } else {
                    let pid = project.id.0.clone();
                    self.projects.insert(pid.clone(), project);
                    if let Some(hid) = host_id {
                        self.project_hosts.insert(pid, hid.clone());
                    }
                }
            }
            HostEvent::ThreadChanged { thread } => {
                self.threads.insert(thread.id.0.clone(), thread);
            }
            HostEvent::ThreadEvent { event } => {
                let tid = event.thread_id.clone();
                if let Some(thread) = self.threads.get_mut(&tid.0) {
                    thread.latest_seq = thread.latest_seq.max(event.seq);
                    thread.updated_at.clone_from(&event.created_at);
                    match &event.payload {
                        ThreadEventPayload::RunQueued { .. } => {
                            thread.status = ThreadStatus::Queued;
                        }
                        ThreadEventPayload::RunStarted { .. } => {
                            thread.status = ThreadStatus::Running;
                        }
                        ThreadEventPayload::RunCompleted { .. } => {
                            thread.status = ThreadStatus::Completed;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::RunFailed { .. } => {
                            thread.status = ThreadStatus::Failed;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::RunInterrupted { .. } => {
                            thread.status = ThreadStatus::Interrupted;
                            thread.pending_kind = None;
                        }
                        ThreadEventPayload::ApprovalRequested { .. }
                        | ThreadEventPayload::QuestionRequested { .. } => {
                            thread.status = ThreadStatus::WaitingApproval;
                        }
                        ThreadEventPayload::ApprovalResolved { .. }
                        | ThreadEventPayload::QuestionAnswered { .. } => {
                            thread.status = ThreadStatus::Running;
                            thread.pending_kind = None;
                        }
                        _ => {}
                    }
                }
                self.timeline_mut(&tid).apply_event(event);
            }
            HostEvent::ThreadDelta {
                thread_id,
                run_id,
                revision,
                kind,
                delta,
                tool_id,
            } => {
                self.timeline_mut(&thread_id).apply_delta(
                    run_id,
                    revision,
                    kind,
                    &delta,
                    tool_id.as_deref(),
                );
            }
            HostEvent::RequestPending { request } => {
                if let Some(thread) = self.threads.get_mut(&request.thread_id.0) {
                    thread.status = ThreadStatus::WaitingApproval;
                    thread.pending_kind = Some(request.kind);
                }
                let tid = request.thread_id.clone();
                self.timeline_mut(&tid).apply_request_pending(request);
            }
            HostEvent::RequestResolved {
                request_id,
                thread_id,
                ..
            } => {
                if let Some(thread) = self.threads.get_mut(&thread_id.0) {
                    thread.pending_kind = None;
                    if thread.status == ThreadStatus::WaitingApproval {
                        thread.status = ThreadStatus::Running;
                    }
                }
                self.timeline_mut(&thread_id)
                    .apply_request_resolved(&request_id);
            }
        }
    }

    /// Exports a serializable read-only snapshot of remote hosts, projects, threads, and timelines
    /// for offline cache persistence.
    #[must_use]
    pub fn export_remote_snapshot(&self) -> OfflineSnapshot {
        let remote_hosts: Vec<HostSummary> = self
            .hosts
            .values()
            .filter(|h| !h.is_local)
            .cloned()
            .collect();
        let remote_ids: std::collections::HashSet<&str> =
            remote_hosts.iter().map(|h| h.id.0.as_str()).collect();

        let projects = self
            .projects
            .values()
            .filter_map(|p| {
                let hid = self.project_hosts.get(&p.id.0)?;
                remote_ids
                    .contains(hid.0.as_str())
                    .then(|| (hid.clone(), p.clone()))
            })
            .collect();

        let threads: Vec<ThreadSummary> = self
            .threads
            .values()
            .filter(|th| remote_ids.contains(th.host_id.0.as_str()))
            .cloned()
            .collect();

        let mut timelines = BTreeMap::new();
        for th in &threads {
            if let Some(tl) = self.timelines.get(&th.id.0) {
                let mut trimmed = tl.clone();
                // Retain last 200 events per thread to keep offline cache fast and compact.
                if trimmed.events.len() > 200 {
                    let drop_n = trimmed.events.len() - 200;
                    trimmed.events.drain(0..drop_n);
                    trimmed.has_more = true;
                }
                timelines.insert(th.id.0.clone(), trimmed);
            }
        }

        OfflineSnapshot {
            hosts: remote_hosts,
            projects,
            threads,
            timelines,
        }
    }

    /// Loads an offline snapshot into the store without overwriting live online hosts.
    pub fn load_offline_snapshot(&mut self, snap: OfflineSnapshot) {
        for host in snap.hosts {
            if self
                .host_slots
                .get(&host.id.0)
                .is_some_and(|slot| slot.online)
            {
                continue;
            }
            let mut slot = HostSlot::from_summary(host);
            slot.online = false;
            slot.channel = HostChannel::OfflineCache;
            self.upsert_host_slot(slot);
        }
        for (hid, proj) in snap.projects {
            if self.host_slots.get(&hid.0).is_some_and(|s| s.online) {
                continue;
            }
            let pid = proj.id.0.clone();
            self.projects.entry(pid.clone()).or_insert(proj);
            self.project_hosts.entry(pid).or_insert(hid);
        }
        for th in snap.threads {
            if self.host_slots.get(&th.host_id.0).is_some_and(|s| s.online) {
                continue;
            }
            self.threads.entry(th.id.0.clone()).or_insert(th);
        }
        for (tid, tl) in snap.timelines {
            self.timelines.entry(tid).or_insert(tl);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::{
        ApprovalPayload, DeltaKind, PROTOCOL_VERSION, PendingRequestKind, PendingRequestView,
        PermissionMode, RequestActionState, RequestId, RunId, ThreadEvent,
    };
    use serde_json::json;

    #[test]
    fn reducer_tracks_multi_host_threads_and_run_status() {
        let mut store = ClientStore::new();
        let host_id = HostId("nas-01".into());
        let project_id = ProjectId("proj_1".into());
        store.register_host(HostSummary {
            id: host_id.clone(),
            name: "NAS Host".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        let thread_id = ThreadId("th_42".into());
        store.apply_event(HostEvent::ThreadChanged {
            thread: ThreadSummary {
                id: thread_id.clone(),
                host_id: host_id.clone(),
                project_id,
                title: "验证多主机状态归约".into(),
                status: ThreadStatus::Queued,
                pinned: false,
                archived: false,
                unread: false,
                read_seq: 0,
                latest_seq: 1,
                default_agent_id: "claude".into(),
                default_instance_id: None,
                last_agent_id: None,
                last_model_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                last_run_id: Some(RunId("run_1".into())),
                worktree_id: None,
                pending_kind: None,
                updated_at: "2026-11-30T00:00:00Z".into(),
            },
        });
        store.apply_event(HostEvent::ThreadEvent {
            event: ThreadEvent {
                seq: 2,
                thread_id: thread_id.clone(),
                run_id: Some(RunId("run_1".into())),
                created_at: "2026-11-30T00:00:05Z".into(),
                payload: ThreadEventPayload::RunCompleted {
                    checkpoint_id: None,
                },
            },
        });

        assert_eq!(store.host(&host_id).unwrap().name, "NAS Host");
        let thread = store.thread(&thread_id).unwrap();
        assert_eq!(thread.status, ThreadStatus::Completed);
        assert_eq!(thread.latest_seq, 2);
    }

    #[test]
    fn timeline_projects_streaming_deltas_tool_groups_and_approvals() {
        let mut store = ClientStore::new();
        let host_id = HostId("local".into());
        let thread_id = ThreadId("th_stream".into());
        let run_id = RunId("run_stream".into());
        store.register_host(HostSummary {
            id: host_id.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        });
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadChanged {
                thread: ThreadSummary {
                    id: thread_id.clone(),
                    host_id: host_id.clone(),
                    project_id: ProjectId("proj_1".into()),
                    title: "Streaming".into(),
                    status: ThreadStatus::Running,
                    pinned: false,
                    archived: false,
                    unread: false,
                    read_seq: 0,
                    latest_seq: 0,
                    default_agent_id: "claude".into(),
                    default_instance_id: None,
                    last_agent_id: None,
                    last_model_id: None,
                    permission_mode: PermissionMode::ApprovalRequired,
                    plan_mode: false,
                    last_run_id: Some(run_id.clone()),
                    worktree_id: None,
                    pending_kind: None,
                    updated_at: "2026-12-01T00:00:00Z".into(),
                },
            },
        );

        // User prompt + tool started + live delta + pending approval
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 1,
                    thread_id: thread_id.clone(),
                    run_id: Some(run_id.clone()),
                    created_at: "2026-12-01T00:00:01Z".into(),
                    payload: ThreadEventPayload::MessageUser {
                        text: "检查 README".into(),
                        attachments: Vec::new(),
                    },
                },
            },
        );
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 2,
                    thread_id: thread_id.clone(),
                    run_id: Some(run_id.clone()),
                    created_at: "2026-12-01T00:00:02Z".into(),
                    payload: ThreadEventPayload::ToolStarted {
                        tool_id: "t1".into(),
                        tool_name: "Read".into(),
                        summary: Some("README.md".into()),
                        input: Some(json!({ "file_path": "README.md" })),
                        parent_tool_use_id: None,
                    },
                },
            },
        );
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadDelta {
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                revision: 1,
                kind: DeltaKind::Text,
                delta: "正在分析 ".into(),
                tool_id: None,
            },
        );
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadDelta {
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                revision: 2,
                kind: DeltaKind::Text,
                delta: "README.md".into(),
                tool_id: None,
            },
        );
        let req_id = RequestId("req_1".into());
        store.apply_event_for_host(
            &host_id,
            HostEvent::RequestPending {
                request: PendingRequestView {
                    id: req_id.clone(),
                    thread_id: thread_id.clone(),
                    run_id: run_id.clone(),
                    kind: PendingRequestKind::Approval,
                    created_at: "2026-12-01T00:00:03Z".into(),
                    approval: Some(ApprovalPayload {
                        tool_name: "Bash".into(),
                        summary: Some("run cargo test".into()),
                        command: Some("cargo test".into()),
                        input: None,
                        risk_level: Some("medium".into()),
                        allows_session_grant: true,
                    }),
                    questions: None,
                },
            },
        );

        let tl = store.timeline(&thread_id).expect("timeline");
        assert!(tl.first_pending_request().is_some());
        let projected = tl.projected_items();
        assert_eq!(projected.len(), 3);
        assert!(matches!(
            &projected[1],
            TimelineItem::ToolGroup { items } if items[0].file_path.as_deref() == Some("README.md")
        ));
        assert!(matches!(
            &projected[2],
            TimelineItem::AssistantMessage { text, streaming: true, .. } if text == "正在分析 README.md"
        ));

        // Resolve approval and finalize assistant message -> streaming buffer clears.
        store.apply_event_for_host(
            &host_id,
            HostEvent::RequestResolved {
                request_id: req_id,
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                state: RequestActionState::Applied,
            },
        );
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 3,
                    thread_id: thread_id.clone(),
                    run_id: Some(run_id),
                    created_at: "2026-12-01T00:00:04Z".into(),
                    payload: ThreadEventPayload::MessageAssistant {
                        text: "分析完成。".into(),
                        parent_tool_use_id: None,
                    },
                },
            },
        );

        let tl = store.timeline(&thread_id).expect("timeline");
        assert!(tl.first_pending_request().is_none());
        assert!(tl.streaming_text.is_empty());
        assert_eq!(
            store.thread(&thread_id).unwrap().status,
            ThreadStatus::Running
        );
    }

    #[test]
    fn offline_snapshot_roundtrips_remote_hosts_only() {
        let mut store = ClientStore::new();
        let local_id = HostId("local".into());
        let remote_id = HostId("remote-1".into());
        store.register_host(HostSummary {
            id: local_id.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: PROTOCOL_VERSION,
        });
        store.register_host(HostSummary {
            id: remote_id.clone(),
            name: "Linux Build".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });
        store.apply_event_for_host(
            &remote_id,
            HostEvent::ProjectChanged {
                project: ProjectSummary {
                    id: ProjectId("p_rem".into()),
                    name: "relay".into(),
                    root_path: Some("/srv/relay".into()),
                    created_at: "2026-12-01T00:00:00Z".into(),
                    archived_at: None,
                },
                removed: false,
            },
        );

        let snap = store.export_remote_snapshot();
        assert_eq!(snap.hosts.len(), 1);
        assert_eq!(snap.projects.len(), 1);

        let mut restored = ClientStore::new();
        restored.load_offline_snapshot(snap);
        let slot = restored
            .host_slot(&remote_id)
            .expect("restored remote slot");
        assert!(!slot.online);
        assert_eq!(slot.channel, HostChannel::OfflineCache);
        assert_eq!(
            restored.project(&ProjectId("p_rem".into())).unwrap().name,
            "relay"
        );
    }
}
