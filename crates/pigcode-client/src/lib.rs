//! UI-agnostic multi-host client state machine, per-thread timeline reducer, offline snapshot
//! cache, and remote Noise IK initiator client.

pub mod remote;
pub mod timeline;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use pigcode_protocol::methods::{
    AccountDeleteParams, AccountDeleteResult, AccountListParams, AccountListResult,
    AccountRenameParams, AccountRenameResult, AccountSelectParams, AccountSelectResult,
    AccountSignInCancelParams, AccountSignInCancelResult, AccountSignInStartParams,
    AccountSignInStartResult, AccountSignInStatusParams, AccountUpsertApiGatewayParams,
    AccountUpsertApiGatewayResult, AcpRegistryInstallParams, AcpRegistryInstallResult,
    AcpRegistryListParams, AcpRegistryListResult, AcpRegistryUninstallParams,
    AcpRegistryUninstallResult, AgentDeleteParams, AgentDeleteResult, AgentProbeParams,
    AgentProbeResult, McpDeleteParams, McpDeleteResult, McpImportParams, McpImportResult,
    McpListParams, McpListResult, McpProbeParams, McpProbeResult, McpToggleParams, McpToggleResult,
    McpUpsertParams, McpUpsertResult, PairingViewResult, RelayViewResult, SkillDeleteParams,
    SkillDeleteResult, SkillImportParams, SkillImportResult, SkillListParams, SkillListResult,
    SkillReadParams, SkillReadResult, SkillToggleParams, SkillToggleResult, SkillUpsertParams,
    SkillUpsertResult, ThreadEventsResult, ThreadSubscribeResult, desktop_only, shared,
};
use pigcode_protocol::{
    AccountSignInStatusResult, AgentInstanceOption, CheckpointSummary, DeviceSummary, HostEvent,
    HostId, HostSummary, ProjectId, ProjectSummary, ThreadEventPayload, ThreadId, ThreadStatus,
    ThreadSummary, WorktreeSummary,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use pigcode_protocol::{
    AccountAuthState, AccountFamily, AccountFamilyState, AccountSignInPhase, AcpAuthMethodSummary,
    AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult, AcpRegistryEntry,
    AgentAccountBinding, AgentAccountKind, AgentAccountSummary, AgentConfigSummary,
    AgentInstanceOrigin, AgentModelOption, AttachmentId, CapabilityChangeKind, ImageAttachmentRef,
    McpDiscoveredFile, McpProbeSummary, McpServerEntry, McpServerScope, McpServerSource,
    McpToolSummary, McpTransport, ModelEffortOption, SkillDetail, SkillRef, SkillScope,
    SkillSource, SkillSummary, SystemDefaultAccountSummary,
};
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

/// Dyn-compatible boxed future returned by [`HostRpcCaller`] and [`CapabilityRpcExt`].
pub type ClientRpcFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Transport-agnostic JSON-RPC 2.0 caller implemented by both local desktop dispatchers and
/// [`RemoteRpcSession`], unlocking uniform typed M3 capability methods (`mcp_*`, `skill_*`,
/// `agent_delete`, `agent_probe`, `acp_registry_*`) across local and remote Hosts.
pub trait HostRpcCaller: Send + Sync {
    type Error: From<serde_json::Error> + Send + 'static;

    /// Dispatches a single JSON-RPC 2.0 request and returns its JSON `result` value.
    fn call_json_rpc<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> ClientRpcFuture<'a, Result<Value, Self::Error>>;
}

impl HostRpcCaller for RemoteRpcSession {
    type Error = RemoteClientError;

    fn call_json_rpc<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> ClientRpcFuture<'a, Result<Value, Self::Error>> {
        Box::pin(async move {
            if method == desktop_only::ACP_REGISTRY_INSTALL {
                self.call_raw_with_timeout(method, params, std::time::Duration::from_secs(180))
                    .await
            } else {
                self.call_raw(method, params).await
            }
        })
    }
}

/// Extension trait providing strongly-typed async M3 capability RPCs over any [`HostRpcCaller`].
pub trait CapabilityRpcExt: HostRpcCaller {
    fn call_capability_typed<'a, P, R>(
        &'a self,
        method: &'a str,
        params: &'a P,
    ) -> ClientRpcFuture<'a, Result<R, Self::Error>>
    where
        P: Serialize + Sync,
        R: DeserializeOwned + Send + 'static,
    {
        Box::pin(async move {
            let encoded = serde_json::to_value(params)?;
            let raw = self.call_json_rpc(method, Some(encoded)).await?;
            Ok(serde_json::from_value(raw)?)
        })
    }

    fn mcp_list<'a>(
        &'a self,
        params: &'a McpListParams,
    ) -> ClientRpcFuture<'a, Result<McpListResult, Self::Error>> {
        self.call_capability_typed(shared::MCP_LIST, params)
    }

    fn mcp_upsert<'a>(
        &'a self,
        params: &'a McpUpsertParams,
    ) -> ClientRpcFuture<'a, Result<McpUpsertResult, Self::Error>> {
        self.call_capability_typed(desktop_only::MCP_UPSERT, params)
    }

    fn mcp_toggle<'a>(
        &'a self,
        params: &'a McpToggleParams,
    ) -> ClientRpcFuture<'a, Result<McpToggleResult, Self::Error>> {
        self.call_capability_typed(desktop_only::MCP_TOGGLE, params)
    }

    fn mcp_delete<'a>(
        &'a self,
        params: &'a McpDeleteParams,
    ) -> ClientRpcFuture<'a, Result<McpDeleteResult, Self::Error>> {
        self.call_capability_typed(desktop_only::MCP_DELETE, params)
    }

    fn mcp_probe<'a>(
        &'a self,
        params: &'a McpProbeParams,
    ) -> ClientRpcFuture<'a, Result<McpProbeResult, Self::Error>> {
        self.call_capability_typed(desktop_only::MCP_PROBE, params)
    }

    fn mcp_import<'a>(
        &'a self,
        params: &'a McpImportParams,
    ) -> ClientRpcFuture<'a, Result<McpImportResult, Self::Error>> {
        self.call_capability_typed(desktop_only::MCP_IMPORT, params)
    }

    fn skill_list<'a>(
        &'a self,
        params: &'a SkillListParams,
    ) -> ClientRpcFuture<'a, Result<SkillListResult, Self::Error>> {
        self.call_capability_typed(shared::SKILL_LIST, params)
    }

    fn skill_read<'a>(
        &'a self,
        params: &'a SkillReadParams,
    ) -> ClientRpcFuture<'a, Result<SkillReadResult, Self::Error>> {
        self.call_capability_typed(desktop_only::SKILL_READ, params)
    }

    fn skill_upsert<'a>(
        &'a self,
        params: &'a SkillUpsertParams,
    ) -> ClientRpcFuture<'a, Result<SkillUpsertResult, Self::Error>> {
        self.call_capability_typed(desktop_only::SKILL_UPSERT, params)
    }

    fn skill_toggle<'a>(
        &'a self,
        params: &'a SkillToggleParams,
    ) -> ClientRpcFuture<'a, Result<SkillToggleResult, Self::Error>> {
        self.call_capability_typed(desktop_only::SKILL_TOGGLE, params)
    }

    fn skill_delete<'a>(
        &'a self,
        params: &'a SkillDeleteParams,
    ) -> ClientRpcFuture<'a, Result<SkillDeleteResult, Self::Error>> {
        self.call_capability_typed(desktop_only::SKILL_DELETE, params)
    }

    fn skill_import<'a>(
        &'a self,
        params: &'a SkillImportParams,
    ) -> ClientRpcFuture<'a, Result<SkillImportResult, Self::Error>> {
        self.call_capability_typed(desktop_only::SKILL_IMPORT, params)
    }

    fn agent_delete<'a>(
        &'a self,
        params: &'a AgentDeleteParams,
    ) -> ClientRpcFuture<'a, Result<AgentDeleteResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_DELETE, params)
    }

    fn agent_probe<'a>(
        &'a self,
        params: &'a AgentProbeParams,
    ) -> ClientRpcFuture<'a, Result<AgentProbeResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_PROBE, params)
    }

    fn acp_registry_list<'a>(
        &'a self,
        params: &'a AcpRegistryListParams,
    ) -> ClientRpcFuture<'a, Result<AcpRegistryListResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACP_REGISTRY_LIST, params)
    }

    fn acp_registry_install<'a>(
        &'a self,
        params: &'a AcpRegistryInstallParams,
    ) -> ClientRpcFuture<'a, Result<AcpRegistryInstallResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACP_REGISTRY_INSTALL, params)
    }

    fn acp_registry_uninstall<'a>(
        &'a self,
        params: &'a AcpRegistryUninstallParams,
    ) -> ClientRpcFuture<'a, Result<AcpRegistryUninstallResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACP_REGISTRY_UNINSTALL, params)
    }

    fn account_list<'a>(
        &'a self,
        params: &'a AccountListParams,
    ) -> ClientRpcFuture<'a, Result<AccountListResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_LIST, params)
    }

    fn account_select<'a>(
        &'a self,
        params: &'a AccountSelectParams,
    ) -> ClientRpcFuture<'a, Result<AccountSelectResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_SELECT, params)
    }

    fn account_sign_in_start<'a>(
        &'a self,
        params: &'a AccountSignInStartParams,
    ) -> ClientRpcFuture<'a, Result<AccountSignInStartResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_SIGN_IN_START, params)
    }

    fn account_sign_in_status<'a>(
        &'a self,
        params: &'a AccountSignInStatusParams,
    ) -> ClientRpcFuture<'a, Result<AccountSignInStatusResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_SIGN_IN_STATUS, params)
    }

    fn account_sign_in_cancel<'a>(
        &'a self,
        params: &'a AccountSignInCancelParams,
    ) -> ClientRpcFuture<'a, Result<AccountSignInCancelResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_SIGN_IN_CANCEL, params)
    }

    fn account_upsert_api_gateway<'a>(
        &'a self,
        params: &'a AccountUpsertApiGatewayParams,
    ) -> ClientRpcFuture<'a, Result<AccountUpsertApiGatewayResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_UPSERT_API_GATEWAY, params)
    }

    fn account_rename<'a>(
        &'a self,
        params: &'a AccountRenameParams,
    ) -> ClientRpcFuture<'a, Result<AccountRenameResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_RENAME, params)
    }

    fn account_delete<'a>(
        &'a self,
        params: &'a AccountDeleteParams,
    ) -> ClientRpcFuture<'a, Result<AccountDeleteResult, Self::Error>> {
        self.call_capability_typed(desktop_only::ACCOUNT_DELETE, params)
    }
}

impl<T: HostRpcCaller + ?Sized> CapabilityRpcExt for T {}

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
    capabilities_revisions: BTreeMap<String, u64>,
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
        let _ = self.capabilities_revisions.remove(&host_id.0);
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

    /// Monotonic counter incremented each time `HostEvent::CapabilitiesChanged` arrives for `host_id`.
    #[must_use]
    pub fn host_capabilities_revision(&self, host_id: &HostId) -> u64 {
        self.capabilities_revisions
            .get(&host_id.0)
            .copied()
            .unwrap_or(0)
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
            HostEvent::CapabilitiesChanged { .. } => {
                if let Some(hid) = host_id {
                    let rev = self
                        .capabilities_revisions
                        .entry(hid.0.clone())
                        .or_insert(0);
                    *rev = rev.saturating_add(1);
                }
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
                        skill_refs: Vec::new(),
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

    #[test]
    fn capabilities_changed_notification_and_store_revision() {
        let notif = pigcode_protocol::RpcNotification::new(
            pigcode_protocol::methods::notifications::CAPABILITIES_CHANGED,
            json!({
                "kind": "skills",
                "projectId": "proj_1"
            }),
        );
        let event = notification_to_host_event(&notif).expect("capabilities.changed event");
        assert_eq!(
            event,
            HostEvent::CapabilitiesChanged {
                kind: CapabilityChangeKind::Skills,
                project_id: Some(ProjectId("proj_1".into())),
            }
        );

        let mut store = ClientStore::new();
        let host_id = HostId("local".into());
        assert_eq!(store.host_capabilities_revision(&host_id), 0);
        store.apply_event_for_host(&host_id, event);
        assert_eq!(store.host_capabilities_revision(&host_id), 1);
        store.apply_event_for_host(
            &host_id,
            HostEvent::CapabilitiesChanged {
                kind: CapabilityChangeKind::Agents,
                project_id: None,
            },
        );
        assert_eq!(store.host_capabilities_revision(&host_id), 2);
    }

    #[tokio::test]
    async fn capability_rpc_ext_account_methods_dispatch_expected_wire_names() {
        use std::sync::Mutex;

        struct MockCaller {
            calls: Mutex<Vec<(String, Option<Value>)>>,
        }

        impl HostRpcCaller for MockCaller {
            type Error = serde_json::Error;

            fn call_json_rpc<'a>(
                &'a self,
                method: &'a str,
                params: Option<Value>,
            ) -> ClientRpcFuture<'a, Result<Value, Self::Error>> {
                let method = method.to_owned();
                Box::pin(async move {
                    self.calls
                        .lock()
                        .expect("lock calls")
                        .push((method.clone(), params));
                    let sample_family = json!({
                        "family": "claude",
                        "activeAccountId": null,
                        "systemDefault": {
                            "family": "claude",
                            "available": true,
                            "authState": "authenticated"
                        },
                        "accounts": []
                    });
                    let resp = match method.as_str() {
                        desktop_only::ACCOUNT_LIST => json!({
                            "families": [sample_family]
                        }),
                        desktop_only::ACCOUNT_SELECT => json!({
                            "familyState": {
                                "family": "claude",
                                "activeAccountId": "acct_1",
                                "systemDefault": {
                                    "family": "claude",
                                    "available": true,
                                    "authState": "authenticated"
                                },
                                "accounts": []
                            }
                        }),
                        desktop_only::ACCOUNT_SIGN_IN_START => json!({
                            "loginSessionId": "signin_1",
                            "accountId": "acct_2",
                            "family": "codex",
                            "phase": "awaiting-browser",
                            "authUrl": "https://auth.openai.com/authorize?state=1"
                        }),
                        desktop_only::ACCOUNT_SIGN_IN_STATUS => json!({
                            "loginSessionId": "signin_1",
                            "accountId": "acct_2",
                            "family": "codex",
                            "phase": "succeeded"
                        }),
                        desktop_only::ACCOUNT_SIGN_IN_CANCEL => json!({
                            "cancelled": true
                        }),
                        desktop_only::ACCOUNT_UPSERT_API_GATEWAY => json!({
                            "account": {
                                "id": "gw_1",
                                "family": "claude",
                                "kind": "api-gateway",
                                "label": "GLM Coding",
                                "authState": "authenticated",
                                "hasApiKey": true,
                                "baseUrl": "https://open.bigmodel.cn/api/anthropic",
                                "providerPreset": "glm-coding",
                                "createdAtMs": 1_764_750_000_000i64
                            },
                            "familyState": sample_family
                        }),
                        desktop_only::ACCOUNT_RENAME => json!({
                            "account": {
                                "id": "gw_1",
                                "family": "claude",
                                "kind": "api-gateway",
                                "label": "GLM 团队",
                                "authState": "authenticated",
                                "hasApiKey": true,
                                "createdAtMs": 1_764_750_000_000i64
                            }
                        }),
                        desktop_only::ACCOUNT_DELETE => json!({
                            "deleted": true,
                            "familyState": sample_family
                        }),
                        other => panic!("unexpected RPC method: {other}"),
                    };
                    Ok(resp)
                })
            }
        }

        let caller = MockCaller {
            calls: Mutex::new(Vec::new()),
        };

        let listed = caller
            .account_list(&AccountListParams {
                family: Some(AccountFamily::Claude),
            })
            .await
            .expect("account_list");
        assert_eq!(listed.families.len(), 1);
        assert_eq!(listed.families[0].family, AccountFamily::Claude);

        let selected = caller
            .account_select(&AccountSelectParams {
                family: AccountFamily::Claude,
                account_id: Some("acct_1".into()),
            })
            .await
            .expect("account_select");
        assert_eq!(
            selected.family_state.active_account_id.as_deref(),
            Some("acct_1")
        );

        let started = caller
            .account_sign_in_start(&AccountSignInStartParams {
                family: AccountFamily::Codex,
                account_id: None,
                label: Some("Work".into()),
            })
            .await
            .expect("account_sign_in_start");
        assert_eq!(started.login_session_id, "signin_1");
        assert_eq!(started.phase, AccountSignInPhase::AwaitingBrowser);

        let status = caller
            .account_sign_in_status(&AccountSignInStatusParams {
                login_session_id: "signin_1".into(),
            })
            .await
            .expect("account_sign_in_status");
        assert_eq!(status.phase, AccountSignInPhase::Succeeded);

        let cancelled = caller
            .account_sign_in_cancel(&AccountSignInCancelParams {
                login_session_id: "signin_1".into(),
            })
            .await
            .expect("account_sign_in_cancel");
        assert!(cancelled.cancelled);

        let upserted = caller
            .account_upsert_api_gateway(&AccountUpsertApiGatewayParams {
                family: AccountFamily::Claude,
                account_id: None,
                label: "GLM Coding".into(),
                provider_preset: Some("glm-coding".into()),
                base_url: Some("https://open.bigmodel.cn/api/anthropic".into()),
                api_key: Some("secret-token".into()),
                auth_env_var: Some("ANTHROPIC_AUTH_TOKEN".into()),
                model_overrides: BTreeMap::new(),
            })
            .await
            .expect("account_upsert_api_gateway");
        assert_eq!(upserted.account.id, "gw_1");
        assert!(upserted.account.has_api_key);
        assert_eq!(
            upserted.account.provider_preset.as_deref(),
            Some("glm-coding")
        );

        let renamed = caller
            .account_rename(&AccountRenameParams {
                account_id: "gw_1".into(),
                label: "GLM 团队".into(),
            })
            .await
            .expect("account_rename");
        assert_eq!(renamed.account.label, "GLM 团队");
        assert!(renamed.account.has_api_key);

        let deleted = caller
            .account_delete(&AccountDeleteParams {
                account_id: "gw_1".into(),
            })
            .await
            .expect("account_delete");
        assert!(deleted.deleted);
        assert_eq!(deleted.family_state.active_account_id, None);

        let methods: Vec<String> = caller
            .calls
            .lock()
            .expect("lock calls")
            .iter()
            .map(|(m, _)| m.clone())
            .collect();
        assert_eq!(
            methods,
            vec![
                desktop_only::ACCOUNT_LIST,
                desktop_only::ACCOUNT_SELECT,
                desktop_only::ACCOUNT_SIGN_IN_START,
                desktop_only::ACCOUNT_SIGN_IN_STATUS,
                desktop_only::ACCOUNT_SIGN_IN_CANCEL,
                desktop_only::ACCOUNT_UPSERT_API_GATEWAY,
                desktop_only::ACCOUNT_RENAME,
                desktop_only::ACCOUNT_DELETE,
            ]
        );
    }
}
