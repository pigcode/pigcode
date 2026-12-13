//! Non-blocking bridge between the Rune GPU UI thread and the async Tokio runtime hosting
//! the embedded `pigcode_host::HostRuntime` plus any paired `RemoteRpcSession` peers.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_client::{
    BotRpcExt, CapabilityRpcExt, ClientRpcFuture, HostChannel, HostRpcCaller, HostSlot,
    OfflineSnapshot, RemoteHostCredentials, RemotePairingUpdate, RemoteRpcSession,
};
use pigcode_host::crypto::MasterKey;
use pigcode_host::rpc::RoleRpcDispatcher;
use pigcode_host::settings::SettingsStore;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::methods::{
    AcpRegistryInstallParams, AcpRegistryInstallResult, AcpRegistryListParams,
    AcpRegistryListResult, AcpRegistryUninstallParams, AcpRegistryUninstallResult,
    AgentAuthCancelParams, AgentAuthCancelResult, AgentAuthLogoutParams, AgentAuthLogoutResult,
    AgentAuthRespondParams, AgentAuthStartParams, AgentAuthStatusParams, AgentConfigureParams,
    AgentConfigureResult, AgentDefaultsGetResult, AgentDefaultsSetParams, AgentDefaultsSetResult,
    AgentDeleteParams, AgentDeleteResult, AgentListResult, AgentProbeParams, AgentProbeResult,
    AgentUsageCheckParams, AgentUsageCheckResult, AgentVersionCheckParams, AgentVersionCheckResult,
    AgentVersionUpdateParams, AgentVersionUpdateResult, AttachmentReadParams, AttachmentReadResult,
    AttachmentUploadParams, AttachmentUploadResult, CheckpointCreateParams, CheckpointCreateResult,
    CheckpointDiffParams, CheckpointDiffResult, CheckpointListParams, CheckpointListResult,
    CheckpointRestoreParams, CheckpointRestoreResult, DevicesListResult, DevicesRevokeParams,
    HostSetNameParams, HostSetNameResult, HostStatusResult, McpDeleteParams, McpDeleteResult,
    McpImportParams, McpImportResult, McpListParams, McpListResult, McpProbeParams, McpProbeResult,
    McpToggleParams, McpToggleResult, McpUpsertParams, McpUpsertResult, PairingCancelParams,
    PairingConfirmParams, PairingConfirmResult, PairingStartParams, PairingStartResult,
    PairingViewResult, ProjectAddParams, ProjectAddResult, ProjectListResult, ProjectRemoveParams,
    RelayClearResult, RelayTestAndSaveParams, RelayTestAndSaveResult, RelayViewResult,
    RunAnswerQuestionParams, RunInterruptParams, RunRespondApprovalParams, RunStartParams,
    RunStartResult, RunSteerParams, RunSteerResult, SkillDeleteParams, SkillDeleteResult,
    SkillImportParams, SkillImportResult, SkillListParams, SkillListResult, SkillReadParams,
    SkillReadResult, SkillToggleParams, SkillToggleResult, SkillUpsertParams, SkillUpsertResult,
    SubagentDeleteParams, SubagentDeleteResult, SubagentListResult, SubagentUpsertParams,
    SubagentUpsertResult, ThreadCompactParams, ThreadCompactResult, ThreadCreateParams,
    ThreadCreateResult, ThreadDraftOptionsParams, ThreadDraftOptionsResult, ThreadEventsParams,
    ThreadEventsResult, ThreadForkParams, ThreadForkResult, ThreadListParams, ThreadListResult,
    ThreadListSubagentsParams, ThreadListSubagentsResult, ThreadRewindParams, ThreadRewindResult,
    ThreadSubscribeParams, ThreadSubscribeResult, ThreadUpdateParams, UsageSummaryParams,
    UsageSummaryResult, WorktreeCreateParams, WorktreeCreateResult, WorktreeListParams,
    WorktreeListResult, desktop_only, shared,
};
use pigcode_protocol::noise::{StaticKeypair, StaticPrivateKey};
use pigcode_protocol::pairing::{DesktopPairPayload, TransportChannel};
use pigcode_protocol::relay::RelayApnsEnvironment;
use pigcode_protocol::rpc::{RpcMessage, RpcRequest};
use pigcode_protocol::{
    AcpProbeResult, AgentAuthPhase, AgentAuthStatusResult, AgentDefaultsConfig,
    AgentFallbackNotice, AgentInstanceOption, ApprovalDecision, AttachmentId,
    BotChannelCreateParams, BotChannelId, BotChannelListParams, BotChannelMessageId,
    BotChannelMessagesResult, BotChannelRetryParams, BotChannelRetryResult, BotChannelSendParams,
    BotChannelSendResult, BotChannelSummary, BotChannelUpdateParams, BotConnectorEventSummary,
    BotConnectorId, BotConnectorListResult, BotConnectorPairingListParams,
    BotConnectorPairingListResult, BotConnectorPairingResolveResult, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTestResult, BotConnectorUpsertParams, BotCreateParams,
    BotDeleteParams, BotDetail, BotDocReadResult, BotDocWriteResult, BotEstopSetParams,
    BotEstopStatus, BotId, BotItemAnswerParams, BotItemId, BotItemListParams, BotItemSnoozeParams,
    BotItemSummary, BotLearningClearGuardsResult, BotLearningDecideParams, BotLearningDecideResult,
    BotLearningId, BotLearningListResult, BotLearningReviewResult, BotListParams, BotListResult,
    BotRoutineId, BotRoutineListResult, BotRoutineRunSummary, BotRoutineSummary,
    BotRoutineToggleParams, BotRoutineUpsertParams, BotSkillSummary, BotTaskArchiveParams,
    BotTaskCreateParams, BotTaskSummary, BotUpdateParams, CheckpointId, CheckpointSummary,
    CommandId, DelegatedTaskView, DeviceId, DeviceRole, DeviceSummary, HostEvent, HostId,
    HostSummary, McpProbeSummary, McpServerEntry, PROTOCOL_VERSION, PermissionMode, ProjectId,
    ProjectSummary, QuestionAnswer, RequestId, RunId, SkillDetail, SkillRef, SkillSummary,
    SubagentProfile, ThreadId, ThreadSummary, WorktreeId, WorktreeSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc as tokio_mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::app_update::{
    self, AppUpdateAsset, AppUpdateCheckOutcome, AppUpdateDownload, CURRENT_APP_VERSION,
    UpdateCheckSource, current_target_triple,
};

const KEY_DESKTOP_UI_PREFS: &str = "desktop.uiPrefs";
const KEY_DESKTOP_CLIENT_KEY: &str = "desktop.clientIdentity";
const KEY_DESKTOP_REMOTE_HOSTS: &str = "desktop.remoteHosts";
const OFFLINE_CACHE_FILE_NAME: &str = "desktop-cache.json";

/// Persisted desktop UI preferences stored in `<profileDir>/settings.json["desktop.uiPrefs"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopUiPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frosted_chrome: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore_last_thread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_permission_mode: Option<PermissionMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running_send_mode: Option<crate::state::RunningSendMode>,
    #[serde(default)]
    pub host_colors: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appearance: Option<crate::ui::theme::AppearanceConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_details_open: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub favorite_models: Vec<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub favorite_models_by_host: HashMap<String, std::collections::BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboarding_completed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_check_app_updates: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_ring_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub show_cua_composer_entry: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::state::deserialize_optional_workbench_layout"
    )]
    pub workbench_layout: Option<crate::state::PersistedWorkbenchLayout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_workbench_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_open_topics: Vec<(HostId, BotId, Vec<ThreadId>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_topic_models: Vec<(HostId, BotId, ThreadId, crate::bots_types::BotChatModel)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_channel_read_at: Vec<(HostId, BotChannelId, String)>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub bot_chat_drafts: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub bot_channel_drafts: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub bot_pinned_messages: HashMap<String, Vec<crate::bots_types::BotPinnedMessage>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bot_welcome_dismissed: Vec<String>,
}

/// Host M3 capability status surfaced from `host.status` (APNs offline push + remote terminal).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostM3Status {
    pub apns_enabled: bool,
    pub apns_environments: Vec<RelayApnsEnvironment>,
    pub remote_terminal_enabled: bool,
}

impl HostM3Status {
    #[must_use]
    pub fn from_status_result(status: &HostStatusResult) -> Self {
        Self {
            apns_enabled: status.apns_enabled,
            apns_environments: status.apns_environments.clone(),
            remote_terminal_enabled: status.remote_terminal_enabled,
        }
    }
}

/// Complete initial/refreshed snapshot hydrated from a single Host (local or remote).
#[derive(Debug, Clone)]
pub struct HostHydrationPayload {
    pub slot: HostSlot,
    pub projects: Vec<ProjectSummary>,
    pub threads: Vec<ThreadSummary>,
    pub worktrees: HashMap<ProjectId, Vec<WorktreeSummary>>,
    pub project_git_info: HashMap<ProjectId, (bool, Option<String>)>,
    pub agents: Vec<AgentInstanceOption>,
    pub default_instance_id: Option<String>,
    pub default_model_id: Option<String>,
    pub fallback_notice: Option<AgentFallbackNotice>,
    pub agent_defaults: AgentDefaultsConfig,
    pub relay_view: Option<RelayViewResult>,
    pub pairing_view: Option<PairingViewResult>,
    pub devices: Vec<DeviceSummary>,
    pub host_status: HostM3Status,
    pub bots: Option<BotListResult>,
    pub bot_items: Option<Vec<BotItemSummary>>,
    pub bot_channels: Option<Vec<BotChannelSummary>>,
    pub bot_pairings: Option<Vec<BotConnectorPairingSummary>>,
}

/// Raw image bytes queued from the UI composer to be uploaded via `attachment.upload`.
#[derive(Clone)]
pub struct UploadImagePayload {
    pub local_id: u64,
    pub file_name: String,
    pub mime_type: String,
    pub bytes: Arc<[u8]>,
}

impl fmt::Debug for UploadImagePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UploadImagePayload")
            .field("local_id", &self.local_id)
            .field("file_name", &self.file_name)
            .field("mime_type", &self.mime_type)
            .field("bytes_len", &self.bytes.len())
            .finish()
    }
}

/// Commands dispatched asynchronously from the Rune UI thread to the Host runtime thread.
#[derive(Debug)]
pub enum BridgeCommand {
    PickProjectFolder {
        host_id: HostId,
    },
    ProjectAdd {
        host_id: HostId,
        root_path: String,
        name: Option<String>,
    },
    ProjectRemove {
        host_id: HostId,
        project_id: ProjectId,
    },
    WorktreeList {
        host_id: HostId,
        project_id: ProjectId,
    },
    WorktreeCreate {
        host_id: HostId,
        project_id: ProjectId,
        branch: String,
        base_ref: Option<String>,
    },
    ThreadOpen {
        host_id: HostId,
        thread_id: ThreadId,
        after_seq: Option<u64>,
    },
    ThreadListSubagents {
        host_id: HostId,
        thread_id: ThreadId,
    },
    SubagentSubscribe {
        host_id: HostId,
        thread_id: ThreadId,
    },
    ThreadLoadOlder {
        host_id: HostId,
        thread_id: ThreadId,
        before_seq: u64,
    },
    ThreadCreate {
        local_send_id: u64,
        host_id: HostId,
        project_id: ProjectId,
        worktree_id: Option<WorktreeId>,
        instance_id: String,
        model_id: Option<String>,
        effort: Option<String>,
        permission_mode: PermissionMode,
        plan_mode: bool,
        text: String,
        images: Vec<UploadImagePayload>,
        skill_refs: Vec<SkillRef>,
    },
    ThreadUpdate {
        host_id: HostId,
        thread_id: ThreadId,
        pinned: Option<bool>,
        archived: Option<bool>,
        read_seq: Option<u64>,
    },
    ThreadRewind {
        host_id: HostId,
        thread_id: ThreadId,
        before_seq: u64,
        restore_code: bool,
        checkpoint_id: Option<CheckpointId>,
    },
    ThreadFork {
        host_id: HostId,
        thread_id: ThreadId,
        through_seq: Option<u64>,
        title: Option<String>,
    },
    ThreadCompact {
        host_id: HostId,
        thread_id: ThreadId,
        instructions: Option<String>,
    },
    RunStart {
        local_send_id: u64,
        host_id: HostId,
        thread_id: ThreadId,
        text: String,
        instance_id: Option<String>,
        model_id: Option<String>,
        effort: Option<String>,
        permission_mode: Option<PermissionMode>,
        plan_mode: Option<bool>,
        images: Vec<UploadImagePayload>,
        skill_refs: Vec<SkillRef>,
    },
    AttachmentRead {
        host_id: HostId,
        thread_id: Option<ThreadId>,
        attachment_id: AttachmentId,
    },
    RunInterrupt {
        host_id: HostId,
        thread_id: ThreadId,
        run_id: Option<RunId>,
    },
    RunSteer {
        local_steer_id: u64,
        host_id: HostId,
        thread_id: ThreadId,
        run_id: Option<RunId>,
        text: String,
        images: Vec<UploadImagePayload>,
        skill_refs: Vec<SkillRef>,
    },
    RespondApproval {
        host_id: HostId,
        request_id: RequestId,
        decision: ApprovalDecision,
        reason: Option<String>,
    },
    AnswerQuestion {
        host_id: HostId,
        request_id: RequestId,
        answers: Vec<QuestionAnswer>,
    },
    CheckpointList {
        host_id: HostId,
        thread_id: ThreadId,
    },
    CheckpointCreate {
        host_id: HostId,
        thread_id: ThreadId,
        label: Option<String>,
    },
    CheckpointDiff {
        host_id: HostId,
        thread_id: ThreadId,
        from_checkpoint_id: Option<CheckpointId>,
        to_checkpoint_id: Option<CheckpointId>,
        request_id: Option<uuid::Uuid>,
    },
    TurnCheckpointDiff {
        host_id: HostId,
        thread_id: ThreadId,
        from_checkpoint_id: CheckpointId,
        to_checkpoint_id: CheckpointId,
    },
    CheckpointRestore {
        host_id: HostId,
        thread_id: ThreadId,
        checkpoint_id: CheckpointId,
    },
    AgentCatalog {
        host_id: HostId,
        request_id: Uuid,
    },
    AgentCreate {
        host_id: HostId,
        params: Box<pigcode_protocol::methods::AgentCreateParams>,
    },
    AgentReset {
        host_id: HostId,
        params: pigcode_protocol::methods::AgentResetParams,
    },
    AcpRegistryPrepare {
        host_id: HostId,
        request_id: Uuid,
        params: pigcode_protocol::methods::AcpRegistryPrepareParams,
    },
    AgentRefresh {
        host_id: HostId,
    },
    AgentConfigure {
        host_id: HostId,
        instance_id: Option<String>,
        agent_id: String,
        display_name: Option<String>,
        config: Value,
        silent: bool,
        select_after_save: bool,
    },
    AgentDelete {
        host_id: HostId,
        instance_id: String,
        remove_registry_files: bool,
    },
    AgentProbe {
        host_id: HostId,
        params: AgentProbeParams,
        is_draft: bool,
    },
    AgentAuthStart {
        host_id: HostId,
        instance_id: String,
    },
    AgentAuthRespond {
        host_id: HostId,
        login_session_id: String,
        code: String,
    },
    AgentAuthCancel {
        host_id: HostId,
        login_session_id: String,
    },
    AgentAuthLogout {
        host_id: HostId,
        instance_id: String,
    },
    AgentVersionCheck {
        host_id: HostId,
        instance_id: Option<String>,
        force_refresh: bool,
    },
    AgentVersionUpdate {
        host_id: HostId,
        instance_id: String,
        target_version: Option<String>,
    },
    AgentUsageCheck {
        host_id: HostId,
        instance_id: Option<String>,
        force_refresh: bool,
    },
    UsageSummary {
        host_id: HostId,
        request_id: u64,
        params: UsageSummaryParams,
    },
    AgentDefaultsGet {
        host_id: HostId,
    },
    AgentDefaultsSet {
        host_id: HostId,
        params: AgentDefaultsSetParams,
    },
    FetchDraftOptions {
        host_id: HostId,
        project_id: Option<ProjectId>,
    },
    AcpRegistryList {
        host_id: HostId,
        force_refresh: bool,
    },
    AcpRegistryInstall {
        host_id: HostId,
        params: AcpRegistryInstallParams,
    },
    AcpRegistryUninstall {
        host_id: HostId,
        params: AcpRegistryUninstallParams,
    },
    McpList {
        host_id: HostId,
        project_id: Option<ProjectId>,
        for_composer: bool,
    },
    McpUpsert {
        host_id: HostId,
        params: McpUpsertParams,
        list_project_id: Option<ProjectId>,
        probe_after_save: bool,
        request_id: Uuid,
    },
    McpToggle {
        host_id: HostId,
        params: McpToggleParams,
        list_project_id: Option<ProjectId>,
    },
    McpDelete {
        host_id: HostId,
        id: String,
        list_project_id: Option<ProjectId>,
    },
    McpProbe {
        request_id: Uuid,
        host_id: HostId,
        id: String,
        project_id: Option<ProjectId>,
    },
    McpImport {
        host_id: HostId,
        params: McpImportParams,
        list_project_id: Option<ProjectId>,
        request_id: Option<Uuid>,
    },
    SkillList {
        host_id: HostId,
        project_id: Option<ProjectId>,
        for_composer: bool,
    },
    SkillRead {
        host_id: HostId,
        id: String,
        project_id: Option<ProjectId>,
    },
    SkillUpsert {
        host_id: HostId,
        params: SkillUpsertParams,
        list_project_id: Option<ProjectId>,
    },
    SkillToggle {
        host_id: HostId,
        params: SkillToggleParams,
        list_project_id: Option<ProjectId>,
    },
    SkillDelete {
        host_id: HostId,
        params: SkillDeleteParams,
        list_project_id: Option<ProjectId>,
    },
    SkillImport {
        host_id: HostId,
        params: SkillImportParams,
        list_project_id: Option<ProjectId>,
    },
    PickSkillImportFolder,
    SubagentList {
        host_id: HostId,
    },
    SubagentUpsert {
        host_id: HostId,
        params: SubagentUpsertParams,
    },
    SubagentDelete {
        host_id: HostId,
        params: SubagentDeleteParams,
    },
    HostSetName {
        host_id: HostId,
        host_name: String,
    },
    RelayTestAndSave {
        host_id: HostId,
        relay_url: String,
        relay_token: String,
    },
    RelayClear {
        host_id: HostId,
    },
    PairingStart {
        request_id: Uuid,
        host_id: HostId,
        role: DeviceRole,
    },
    PairingView {
        session_id: String,
        host_id: HostId,
    },
    PairingConfirm {
        host_id: HostId,
        session_id: String,
        verification_code: String,
    },
    PairingCancel {
        host_id: HostId,
        session_id: String,
    },
    DeviceRevoke {
        host_id: HostId,
        device_id: DeviceId,
    },
    PairRemoteHost {
        payload_input: String,
        display_name: Option<String>,
        allow_loopback: bool,
    },
    ReconnectRemoteHost {
        host_id: HostId,
    },
    RemoveRemoteHost {
        host_id: HostId,
    },
    SaveUiPrefs(Box<DesktopUiPrefs>),
    SaveOfflineSnapshot(OfflineSnapshot),
    RefreshWorkspaceGit {
        root: PathBuf,
        request_id: Uuid,
    },
    GitSwitchBranch {
        root: PathBuf,
        request_id: Uuid,
        branch: String,
        create: bool,
    },
    RefreshHostStatus {
        host_id: HostId,
    },
    CheckAppUpdate {
        silent: bool,
        url_override: Option<String>,
    },
    DownloadAppUpdate {
        asset: AppUpdateAsset,
        allow_loopback_http: bool,
    },
    BotList {
        host_id: HostId,
    },
    BotGet {
        host_id: HostId,
        bot_id: BotId,
        request_gen: u64,
    },
    BotCreate {
        host_id: HostId,
        params: Box<BotCreateParams>,
        draft_submit_gen: u64,
    },
    BotUpdate {
        host_id: HostId,
        params: Box<BotUpdateParams>,
        /// Non-`None` strictly for debounced/manual identity field saves (`name`/`title`/`description`),
        /// carrying the caller's `identity_save_gen` so unrelated policy/avatar updates never
        /// clear or overwrite live user edits in the identity fields.
        identity_save_gen: Option<u64>,
        /// Monotonic per-submit generation across BOTH identity and non-identity updates so
        /// out-of-order responses never roll back newer committed store state.
        update_gen: u64,
    },
    BotDelete {
        host_id: HostId,
        params: BotDeleteParams,
    },
    BotSoulRead {
        host_id: HostId,
        bot_id: BotId,
        load_gen: u64,
    },
    BotSoulWrite {
        host_id: HostId,
        bot_id: BotId,
        content: String,
        save_gen: u64,
    },
    BotMemoryRead {
        host_id: HostId,
        bot_id: BotId,
        load_gen: u64,
    },
    BotMemoryWrite {
        host_id: HostId,
        bot_id: BotId,
        content: String,
        save_gen: u64,
    },
    BotTaskList {
        host_id: HostId,
        params: pigcode_protocol::BotTaskListParams,
    },
    BotTerminalOpen {
        host_id: HostId,
        params: pigcode_protocol::methods::BotTerminalOpenParams,
    },
    BotWorkspaceGet {
        host_id: HostId,
        params: pigcode_protocol::bots::BotWorkspaceParams,
    },
    BotTaskRename {
        host_id: HostId,
        params: pigcode_protocol::bots::BotTaskRenameParams,
    },
    BotTaskCreate {
        host_id: HostId,
        params: BotTaskCreateParams,
        draft_submit_gen: u64,
    },
    BotTaskArchive {
        host_id: HostId,
        params: BotTaskArchiveParams,
    },
    BotItemList {
        host_id: HostId,
        params: BotItemListParams,
        request_gen: u64,
    },
    BotItemAnswer {
        host_id: HostId,
        params: BotItemAnswerParams,
    },
    BotItemSnooze {
        host_id: HostId,
        params: BotItemSnoozeParams,
    },
    BotRoutineList {
        host_id: HostId,
        bot_id: BotId,
    },
    BotRoutineUpsert {
        host_id: HostId,
        params: Box<BotRoutineUpsertParams>,
        /// Monotonic `routine_draft_gen` when submitted from `routine_draft`; `None` for non-draft updates.
        draft_submit_gen: Option<u64>,
    },
    /// Saves a Home「定时任务」entry directly into Host `bot_routines`, automatically creating
    /// the local `scheduled-assistant` Bot (when `target_bot_id` is `None`) and ensuring Workspace
    /// project linkage when `params.target_project_id` is set.
    HomeScheduleSave {
        host_id: HostId,
        target_bot_id: Option<BotId>,
        default_agent_id: String,
        default_instance_id: Option<String>,
        default_model_id: Option<String>,
        bot_detail_gen: u64,
        params: Box<BotRoutineUpsertParams>,
        submit_gen: u64,
    },
    BotRoutineToggle {
        host_id: HostId,
        bot_id: BotId,
        params: BotRoutineToggleParams,
    },
    BotRoutineRunNow {
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    },
    BotRoutineDelete {
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    },
    BotEstopSet {
        host_id: HostId,
        params: BotEstopSetParams,
    },
    BotLearningList {
        host_id: HostId,
        bot_id: BotId,
        include_decided: bool,
        /// Suppress error toasts for background fan-out hydration across all Bots.
        silent: bool,
    },
    BotLearningReview {
        host_id: HostId,
        bot_id: BotId,
        include_skills: bool,
    },
    BotLearningDecide {
        host_id: HostId,
        params: BotLearningDecideParams,
    },
    BotLearningClearGuards {
        host_id: HostId,
        bot_id: BotId,
    },
    BotSkillList {
        host_id: HostId,
        bot_id: BotId,
    },
    BotSkillDelete {
        host_id: HostId,
        bot_id: BotId,
        slug: String,
    },
    BotConnectorList {
        host_id: HostId,
        bot_id: BotId,
    },
    BotConnectorUpsert {
        host_id: HostId,
        params: Box<BotConnectorUpsertParams>,
        /// Monotonic `connector_draft_gen` when submitted from `connector_draft`; `None`
        /// for background toggles (e.g. row enable switch) so toggling or stale responses never
        /// wipe an open/newer draft.
        draft_submit_gen: Option<u64>,
    },
    BotConnectorDelete {
        host_id: HostId,
        bot_id: BotId,
        connector_id: BotConnectorId,
    },
    BotConnectorTest {
        host_id: HostId,
        bot_id: BotId,
        connector_id: BotConnectorId,
    },
    BotConnectorEvents {
        host_id: HostId,
        bot_id: BotId,
    },
    BotConnectorPairingList {
        host_id: HostId,
        bot_id: Option<BotId>,
        connector_id: Option<BotConnectorId>,
    },
    BotConnectorPairingResolve {
        host_id: HostId,
        code: String,
        approve: bool,
    },
    BotChannelList {
        host_id: HostId,
        request_gen: u64,
    },
    BotChannelCreate {
        host_id: HostId,
        params: BotChannelCreateParams,
        draft_submit_gen: u64,
    },
    BotChannelUpdate {
        host_id: HostId,
        params: BotChannelUpdateParams,
    },
    BotChannelDelete {
        host_id: HostId,
        channel_id: BotChannelId,
    },
    BotChannelMessages {
        host_id: HostId,
        channel_id: BotChannelId,
        before_message_id: Option<BotChannelMessageId>,
    },
    BotChannelSend {
        host_id: HostId,
        params: BotChannelSendParams,
    },
    BotChannelRetry {
        host_id: HostId,
        params: BotChannelRetryParams,
    },
    HostDesktopActivity {
        idle_secs: u64,
        window_focused: bool,
    },
    Shutdown,
}

/// Asynchronous events pushed back from the Host runtime thread to the Rune UI thread.
#[derive(Debug)]
pub enum BridgeEvent {
    UiPrefsLoaded(DesktopUiPrefs),
    OfflineSnapshotLoaded(OfflineSnapshot),
    LocalHostReady {
        host_id: HostId,
        lan_addr: Option<String>,
        profile_dir: PathBuf,
    },
    LocalDesktopLeases(pigcode_computer_use::DesktopLeaseManager),
    LocalHostError(String),
    HostHydrated(Box<HostHydrationPayload>),
    HostDisconnected {
        host_id: HostId,
        reason: String,
    },
    HostEvent {
        host_id: HostId,
        event: HostEvent,
    },
    ProjectAdded {
        host_id: HostId,
        project: ProjectSummary,
    },
    ProjectGitProbed {
        project_id: ProjectId,
        is_git: bool,
        branch: Option<String>,
    },
    WorktreesLoaded {
        project_id: ProjectId,
        worktrees: Vec<WorktreeSummary>,
    },
    WorktreeCreated {
        project_id: ProjectId,
        worktree: WorktreeSummary,
    },
    ThreadSubscribed {
        thread_id: ThreadId,
        snapshot: ThreadSubscribeResult,
    },
    ThreadSubagentsLoaded {
        thread_id: ThreadId,
        tasks: Vec<DelegatedTaskView>,
    },
    ThreadEventsLoaded {
        thread_id: ThreadId,
        page: ThreadEventsResult,
    },
    ThreadCreated {
        host_id: HostId,
        result: ThreadCreateResult,
    },
    ThreadRewoundResult {
        thread_id: ThreadId,
        result: ThreadRewindResult,
    },
    ThreadForked {
        host_id: HostId,
        thread: ThreadSummary,
    },
    ThreadCompacted {
        thread_id: ThreadId,
        result: ThreadCompactResult,
    },
    AttachmentsUploaded {
        uploaded: Vec<(AttachmentId, UploadImagePayload)>,
    },
    AttachmentLoaded {
        attachment_id: AttachmentId,
        mime_type: String,
        bytes: Arc<[u8]>,
    },
    AttachmentReadFailed {
        attachment_id: AttachmentId,
    },
    CheckpointsLoaded {
        host_id: HostId,
        thread_id: ThreadId,
        checkpoints: Vec<CheckpointSummary>,
    },
    CheckpointDiffLoaded {
        host_id: HostId,
        thread_id: ThreadId,
        request_id: Option<uuid::Uuid>,
        result: Result<CheckpointDiffResult, String>,
    },
    TurnCheckpointDiffLoaded {
        from_checkpoint_id: CheckpointId,
        to_checkpoint_id: CheckpointId,
        diff: Option<CheckpointDiffResult>,
    },
    CheckpointRestored {
        host_id: HostId,
        thread_id: ThreadId,
        checkpoint_id: CheckpointId,
    },
    AgentCatalogLoaded {
        host_id: HostId,
        request_id: Uuid,
        result: Result<Option<pigcode_protocol::methods::AgentCatalogResult>, String>,
    },
    AgentCreated {
        host_id: HostId,
        command_id: pigcode_protocol::CommandId,
        result: Result<pigcode_protocol::methods::AgentMutationResult, String>,
    },
    AgentReset {
        host_id: HostId,
        result: Result<pigcode_protocol::methods::AgentMutationResult, String>,
    },
    AcpRegistryPrepared {
        host_id: HostId,
        request_id: Uuid,
        result: Result<pigcode_protocol::methods::AcpRegistryPrepareResult, String>,
    },
    AgentsUpdated {
        host_id: HostId,
        instances: Vec<AgentInstanceOption>,
    },
    AgentConfigured {
        host_id: HostId,
        instance: Box<AgentInstanceOption>,
        select_after_save: bool,
    },
    AgentDeleted {
        host_id: HostId,
        instance_id: String,
    },
    AgentProbed {
        host_id: HostId,
        instance_id: Option<String>,
        is_draft: bool,
        result: Result<AcpProbeResult, String>,
    },
    AgentAuthUpdated {
        host_id: HostId,
        instance_id: Option<String>,
        login_session_id: Option<String>,
        from_respond: bool,
        result: Result<Box<AgentAuthStatusResult>, String>,
    },
    AgentAuthCancelled {
        host_id: HostId,
        login_session_id: String,
        cancelled: bool,
    },
    AgentAuthLoggedOut {
        host_id: HostId,
        instance_id: String,
        result: Result<AgentAuthLogoutResult, String>,
    },
    AgentVersionsChecked {
        host_id: HostId,
        instance_id: Option<String>,
        result: Result<AgentVersionCheckResult, String>,
    },
    AgentVersionUpdated {
        host_id: HostId,
        instance_id: String,
        target_version: Option<String>,
        result: Result<Box<AgentVersionUpdateResult>, String>,
    },
    AgentUsageChecked {
        host_id: HostId,
        instance_id: Option<String>,
        result: Result<AgentUsageCheckResult, String>,
    },
    UsageSummaryLoaded {
        host_id: HostId,
        request_id: u64,
        result: Result<UsageSummaryResult, String>,
    },
    AgentDefaultsLoaded {
        host_id: HostId,
        result: Result<AgentDefaultsConfig, String>,
    },
    AgentDefaultsUpdated {
        host_id: HostId,
        result: Result<AgentDefaultsConfig, String>,
    },
    DraftOptionsLoaded {
        host_id: HostId,
        project_id: Option<ProjectId>,
        result: Result<ThreadDraftOptionsResult, String>,
    },
    AcpRegistryLoaded {
        host_id: HostId,
        result: Result<AcpRegistryListResult, String>,
    },
    AcpRegistryInstalled {
        host_id: HostId,
        registry_id: String,
        result: Result<Box<AcpRegistryInstallResult>, String>,
    },
    AcpRegistryUninstalled {
        host_id: HostId,
        instance_id: String,
        result: Result<(), String>,
    },
    McpListLoaded {
        host_id: HostId,
        project_id: Option<ProjectId>,
        for_composer: bool,
        result: Result<McpListResult, String>,
    },
    McpUpserted {
        probe_after_save: bool,
        list_project_id: Option<ProjectId>,
        host_id: HostId,
        server: McpServerEntry,
        request_id: Uuid,
    },
    McpSaveFailed {
        host_id: HostId,
        request_id: Uuid,
        probe_id: Option<String>,
        error: String,
    },
    McpProbed {
        request_id: Uuid,
        host_id: HostId,
        id: String,
        result: Result<McpProbeSummary, String>,
    },
    McpImported {
        host_id: HostId,
        imported_ids: Vec<String>,
        skipped: usize,
        request_id: Option<Uuid>,
    },
    SkillListLoaded {
        host_id: HostId,
        project_id: Option<ProjectId>,
        for_composer: bool,
        result: Result<SkillListResult, String>,
    },
    SkillReadLoaded {
        host_id: HostId,
        result: Result<SkillDetail, String>,
    },
    SkillSaved {
        host_id: HostId,
        skill: SkillSummary,
    },
    SkillImportFolderPicked(String),
    SubagentsLoaded {
        host_id: HostId,
        profiles: Vec<SubagentProfile>,
    },
    SubagentSaved {
        profile: SubagentProfile,
    },
    SubagentDeleted {
        reset_to_default: bool,
    },
    HostNameUpdated {
        host_id: HostId,
        host_name: String,
    },
    RelayUpdated {
        host_id: HostId,
        view: RelayViewResult,
        toast: Option<String>,
    },
    PairingStartFailed {
        request_id: Uuid,
        error: String,
    },
    PairingStarted {
        request_id: Uuid,
        host_id: HostId,
        started: PairingStartResult,
        view: Option<PairingViewResult>,
    },
    PairingViewUpdated {
        session_id: String,
        host_id: HostId,
        view: PairingViewResult,
    },
    PairingConfirmed {
        session_id: String,
        host_id: HostId,
        result: PairingConfirmResult,
        devices: Option<Vec<DeviceSummary>>,
    },
    DevicesUpdated {
        host_id: HostId,
        devices: Vec<DeviceSummary>,
    },
    RemotePairingAwaitingApproval {
        host_name: String,
        verification_code: String,
    },
    RemotePairingFailed(String),
    RemoteHostRemoved(HostId),
    WorkspaceGitFailed {
        request_id: Uuid,
        error: String,
    },
    WorkspaceGitLoaded {
        root: PathBuf,
        request_id: Uuid,
        is_git_repo: bool,
        branch: Option<String>,
        branches: Vec<String>,
        diff: Result<crate::workspace_fs::WorkspaceGitDiff, String>,
        checkout_notice: Option<String>,
    },
    SendAccepted {
        local_id: u64,
    },
    SendFailed {
        local_id: u64,
        error: String,
    },
    RunSteerOutcome {
        local_steer_id: u64,
        thread_id: ThreadId,
        steered: bool,
        error: Option<String>,
    },
    HostStatusLoaded {
        host_id: HostId,
        status: HostM3Status,
    },
    AppUpdateChecked {
        silent: bool,
        result: Result<AppUpdateCheckOutcome, String>,
    },
    AppUpdateDownloadProgress {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    AppUpdateDownloaded {
        result: Result<AppUpdateDownload, String>,
    },
    BotListLoaded {
        host_id: HostId,
        result: BotListResult,
    },
    BotDetailLoaded {
        host_id: HostId,
        request_gen: u64,
        bot: Box<BotDetail>,
    },
    BotCreated {
        host_id: HostId,
        draft_submit_gen: u64,
        result: Result<Box<BotDetail>, String>,
    },
    BotUpdated {
        host_id: HostId,
        bot_id: BotId,
        identity_save_gen: Option<u64>,
        update_gen: u64,
        result: Result<Box<BotDetail>, String>,
    },
    BotDeleted {
        host_id: HostId,
        bot_id: BotId,
        result: Result<bool, String>,
    },
    BotSoulLoaded {
        host_id: HostId,
        bot_id: BotId,
        load_gen: u64,
        result: Result<BotDocReadResult, String>,
    },
    BotSoulSaved {
        host_id: HostId,
        bot_id: BotId,
        save_gen: u64,
        result: Result<BotDocWriteResult, String>,
    },
    BotMemoryLoaded {
        host_id: HostId,
        bot_id: BotId,
        load_gen: u64,
        result: Result<BotDocReadResult, String>,
    },
    BotMemorySaved {
        host_id: HostId,
        bot_id: BotId,
        save_gen: u64,
        result: Result<BotDocWriteResult, String>,
    },
    BotTasksLoaded {
        host_id: HostId,
        bot_id: BotId,
        tasks: Vec<BotTaskSummary>,
    },
    BotWorkspaceLoaded {
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        result: Result<pigcode_protocol::bots::BotWorkspaceResult, String>,
        home_entries: Vec<crate::workspace_fs::DirEntryInfo>,
        topic_entries: Vec<crate::workspace_fs::DirEntryInfo>,
    },
    BotTerminalOpened {
        host_id: HostId,
        bot_id: BotId,
        thread_id: ThreadId,
        terminal: pigcode_protocol::methods::TerminalOpenResult,
        sender: tokio_mpsc::UnboundedSender<crate::terminal_view::RemoteTerminalInput>,
    },
    BotTerminalOutput {
        host_id: HostId,
        session_id: String,
        data: Option<String>,
    },
    BotTaskCreated {
        host_id: HostId,
        bot_id: BotId,
        draft_submit_gen: u64,
        result: Result<BotTaskSummary, String>,
    },
    BotTaskArchived {
        host_id: HostId,
        result: Result<BotTaskSummary, String>,
    },
    BotItemsLoaded {
        host_id: HostId,
        bot_id: Option<BotId>,
        request_gen: u64,
        items: Vec<BotItemSummary>,
    },
    BotItemsLoadFailed {
        host_id: HostId,
        bot_id: Option<BotId>,
        request_gen: u64,
    },
    BotItemAnswered {
        host_id: HostId,
        item_id: BotItemId,
        result: Result<BotItemSummary, String>,
    },
    BotItemSnoozed {
        host_id: HostId,
        result: Result<BotItemSummary, String>,
    },
    BotRoutinesLoaded {
        host_id: HostId,
        bot_id: BotId,
        result: BotRoutineListResult,
    },
    BotRoutineUpserted {
        host_id: HostId,
        bot_id: BotId,
        draft_submit_gen: Option<u64>,
        result: Result<BotRoutineSummary, String>,
    },
    HomeScheduleSaved {
        host_id: HostId,
        bot_id: Option<BotId>,
        submit_gen: u64,
        bot_detail_gen: u64,
        bot_detail: Option<Box<BotDetail>>,
        result: Result<BotRoutineSummary, String>,
    },
    BotRoutineToggled {
        host_id: HostId,
        bot_id: BotId,
        result: Result<BotRoutineSummary, String>,
    },
    BotRoutineRunNowDone {
        host_id: HostId,
        bot_id: BotId,
        result: Result<BotRoutineRunSummary, String>,
    },
    BotRoutineDeleted {
        host_id: HostId,
        bot_id: BotId,
        result: Result<bool, String>,
    },
    BotEstopUpdated {
        host_id: HostId,
        estop: BotEstopStatus,
    },
    BotLearningsLoaded {
        host_id: HostId,
        bot_id: BotId,
        silent: bool,
        result: Result<BotLearningListResult, String>,
    },
    BotLearningReviewed {
        host_id: HostId,
        bot_id: BotId,
        result: Result<BotLearningReviewResult, String>,
    },
    BotLearningDecided {
        host_id: HostId,
        bot_id: BotId,
        proposal_id: BotLearningId,
        result: Result<BotLearningDecideResult, String>,
    },
    BotLearningGuardsCleared {
        host_id: HostId,
        bot_id: BotId,
        result: Result<BotLearningClearGuardsResult, String>,
    },
    BotSkillsLoaded {
        host_id: HostId,
        bot_id: BotId,
        result: Result<Vec<BotSkillSummary>, String>,
    },
    BotSkillDeleted {
        host_id: HostId,
        bot_id: BotId,
        slug: String,
        result: Result<bool, String>,
    },
    BotConnectorsLoaded {
        host_id: HostId,
        bot_id: BotId,
        result: Result<BotConnectorListResult, String>,
    },
    BotConnectorUpserted {
        host_id: HostId,
        bot_id: BotId,
        draft_submit_gen: Option<u64>,
        result: Result<BotConnectorSummary, String>,
    },
    BotConnectorDeleted {
        host_id: HostId,
        bot_id: BotId,
        result: Result<bool, String>,
    },
    BotConnectorTested {
        host_id: HostId,
        bot_id: BotId,
        connector_id: BotConnectorId,
        result: Result<BotConnectorTestResult, String>,
    },
    BotConnectorEventsLoaded {
        host_id: HostId,
        bot_id: BotId,
        result: Result<Vec<BotConnectorEventSummary>, String>,
    },
    BotConnectorPairingsLoaded {
        host_id: HostId,
        bot_id: Option<BotId>,
        result: Result<Vec<BotConnectorPairingSummary>, String>,
    },
    BotConnectorPairingResolved {
        host_id: HostId,
        code: String,
        approve: bool,
        result: Result<BotConnectorPairingResolveResult, String>,
    },
    BotChannelsLoaded {
        host_id: HostId,
        request_gen: u64,
        result: Result<Vec<BotChannelSummary>, String>,
    },
    BotChannelCreated {
        host_id: HostId,
        draft_submit_gen: u64,
        result: Result<BotChannelSummary, String>,
    },
    BotChannelUpdated {
        host_id: HostId,
        result: Result<BotChannelSummary, String>,
    },
    BotChannelDeleted {
        host_id: HostId,
        channel_id: BotChannelId,
        result: Result<bool, String>,
    },
    BotChannelMessagesLoaded {
        host_id: HostId,
        channel_id: BotChannelId,
        before_message_id: Option<BotChannelMessageId>,
        result: Result<BotChannelMessagesResult, String>,
    },
    BotChannelSent {
        host_id: HostId,
        channel_id: BotChannelId,
        text: String,
        explicit_mention_bot_ids: Vec<BotId>,
        result: Result<BotChannelSendResult, String>,
    },
    BotChannelRetried {
        host_id: HostId,
        channel_id: BotChannelId,
        message_id: BotChannelMessageId,
        result: Result<BotChannelRetryResult, String>,
    },
    Toast(String),
    Error(String),
}

/// Non-blocking handle owned by `DesktopState` to communicate with the embedded Host runtime.
pub struct HostBridge {
    cmd_tx: tokio_mpsc::UnboundedSender<BridgeCommand>,
    event_rx: mpsc::Receiver<BridgeEvent>,
    worker: Option<JoinHandle<()>>,
}

impl HostBridge {
    /// Creates an in-memory channel-backed `HostBridge` for deterministic state-machine unit tests
    /// that inspect emitted [`BridgeCommand`]s without booting a real Host runtime.
    #[cfg(test)]
    #[must_use]
    pub fn mock_channel() -> (Self, tokio_mpsc::UnboundedReceiver<BridgeCommand>) {
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
        let (_event_tx, event_rx) = mpsc::channel();
        (
            Self {
                cmd_tx,
                event_rx,
                worker: None,
            },
            cmd_rx,
        )
    }

    /// Boots the embedded production `HostRuntime` while sharing Desktop's live Computer Use
    /// `KillSwitch`, `ExcludedWindowRegistry`, and transient `CuaVisualEventBus` so UI emergency
    /// stop, self-capture exclusion, ghost cursors, and live preview streams stay synchronized.
    #[must_use]
    pub fn start_default_with_computer_use(
        wake_cb: Arc<dyn Fn() + Send + Sync>,
        kill_switch: Option<pigcode_computer_use::KillSwitch>,
        excluded_windows: Option<pigcode_computer_use_native::ExcludedWindowRegistry>,
        visual_bus: Option<Arc<pigcode_computer_use::CuaVisualEventBus>>,
    ) -> Self {
        let mut cfg = HostConfig::resolve(None).unwrap_or_else(|_| HostConfig::local_default());
        cfg.runtime = "desktop".into();
        if let Ok(name) = sysinfo::System::host_name() {
            let trimmed = name.trim().trim_end_matches(".local").to_owned();
            if !trimmed.is_empty() {
                cfg.display_name = trimmed;
            }
        }
        let mut options = HostStartOptions::new(cfg);
        options.computer_use_kill_switch_override = kill_switch;
        options.computer_use_excluded_windows_override = excluded_windows;
        options.computer_use_visual_bus_override = visual_bus;
        Self::start_with_options(options, wake_cb)
    }

    /// Boots the embedded `HostRuntime` with custom [`HostStartOptions`] (used for isolated
    /// `TempDir` + mock `AgentAdapter` integration tests).
    #[must_use]
    pub fn start_with_options(
        options: HostStartOptions,
        wake_cb: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = tokio_mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel();
        let emitter = UiEmitter {
            tx: event_tx,
            wake: wake_cb,
        };

        let worker = std::thread::Builder::new()
            .name("pigcode-host-bridge".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(err) => {
                        emitter.send(BridgeEvent::LocalHostError(format!(
                            "Tokio 运行时初始化失败: {err}"
                        )));
                        return;
                    }
                };
                rt.block_on(Box::pin(run_bridge_actor(options, cmd_rx, emitter)));
            })
            .ok();

        Self {
            cmd_tx,
            event_rx,
            worker,
        }
    }

    /// Sends a non-blocking command to the async Host runtime thread.
    pub fn send(&self, cmd: BridgeCommand) {
        if self.cmd_tx.send(cmd).is_err() {
            debug!("HostBridge command dropped: runtime thread exited");
        }
    }

    /// Drains all pending [`BridgeEvent`]s without blocking the Rune UI thread.
    pub fn drain_events(&self) -> Vec<BridgeEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.event_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Gracefully shuts down the embedded Host runtime and joins its background thread.
    pub fn shutdown(&mut self) {
        drop(self.cmd_tx.send(BridgeCommand::Shutdown));
        if let Some(handle) = self.worker.take() {
            drop(handle.join());
        }
    }
}

impl Drop for HostBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone)]
pub(crate) struct UiEmitter {
    tx: mpsc::Sender<BridgeEvent>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl UiEmitter {
    pub(crate) fn send(&self, event: BridgeEvent) {
        if self.tx.send(event).is_ok() {
            (self.wake)();
        }
    }
}

pub(crate) struct BridgeContext {
    pub(crate) local_host_id: HostId,
    pub(crate) local_rpc: Arc<RoleRpcDispatcher>,
    profile_dir: PathBuf,
    settings_store: SettingsStore,
    client_private_key: Option<StaticPrivateKey>,
    remote_creds: HashMap<HostId, RemoteHostCredentials>,
    pub(crate) remote_sessions: HashMap<HostId, RemoteRpcSession>,
    oauth_poll_tasks: HashMap<String, tokio::task::JoinHandle<()>>,
    pub(crate) bot_update_tails: HashMap<(HostId, BotId), tokio::sync::oneshot::Receiver<()>>,
    agent_list_gen: agent_setup::AgentRefreshGenerations,
    agent_defaults_tails: HashMap<HostId, tokio::sync::oneshot::Receiver<()>>,
    draft_requests: HashMap<(HostId, Option<ProjectId>), Arc<AtomicU64>>,
    workspace_git_tails: HashMap<PathBuf, tokio::sync::oneshot::Receiver<()>>,
    allow_insecure_loopback: bool,
    pub(crate) emitter: UiEmitter,
    cmd_tx: tokio_mpsc::UnboundedSender<InternalMsg>,
}

enum InternalMsg {
    RemoteConnected {
        creds: RemoteHostCredentials,
        session: Box<RemoteRpcSession>,
    },
    RemoteDisconnected {
        host_id: HostId,
        reason: String,
    },
}

async fn run_bridge_actor(
    options: HostStartOptions,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<BridgeCommand>,
    emitter: UiEmitter,
) {
    let profile_dir = options.config.profile_dir.clone();
    let allow_insecure_loopback = options.relay_connect_options.allow_insecure_loopback;
    let disable_ambient_cli_discovery = options.disable_ambient_cli_discovery;
    let settings_store = SettingsStore::in_profile_dir(&profile_dir);

    // Load desktop UI preferences and offline remote-host cache immediately.
    if let Ok(outcome) = settings_store.load()
        && let Ok(Some(prefs)) = outcome
            .document
            .get_typed::<DesktopUiPrefs>(KEY_DESKTOP_UI_PREFS)
    {
        emitter.send(BridgeEvent::UiPrefsLoaded(prefs));
    }
    if let Some(snapshot) = read_offline_snapshot(&profile_dir) {
        emitter.send(BridgeEvent::OfflineSnapshotLoaded(snapshot));
    }

    let mut host = match HostRuntime::start_with_options(options).await {
        Ok(host) => host,
        Err(err) => {
            let err_text = err.to_string();
            let friendly = if err_text.contains("schema version")
                || err_text.contains("failed to deserialize")
            {
                format!(
                    "本机数据目录（{}）包含不兼容的旧版（Electron）或新版数据（{err_text}）。为避免破坏原数据，Host 已拒绝写入。可先备份旧目录，或通过环境变量 PIGCODE_PROFILE_DIR 指定新数据目录启动。",
                    profile_dir.display()
                )
            } else {
                format!(
                    "本机 Host 内核启动失败（请检查是否有其他 Pigcode 进程占用同一目录）：{err_text}"
                )
            };
            emitter.send(BridgeEvent::LocalHostError(friendly));
            while let Some(cmd) = cmd_rx.recv().await {
                if matches!(cmd, BridgeCommand::Shutdown) {
                    break;
                }
            }
            return;
        }
    };

    let local_host_id = host.host_id();
    let lan_addr = host
        .transport()
        .and_then(|t| t.lan_local_addr())
        .map(|a| format!("ws://{a}/ws"));
    let Some(local_rpc) = host.role_dispatcher().cloned() else {
        emitter.send(BridgeEvent::LocalHostError(
            "本机 Host 未挂载 RoleRpcDispatcher".into(),
        ));
        host.shutdown().await;
        return;
    };
    let Some(mut local_events) = local_rpc.desktop().map(|d| d.subscribe_events()) else {
        emitter.send(BridgeEvent::LocalHostError(
            "本机 Host 未挂载 DesktopRpcDispatcher".into(),
        ));
        host.shutdown().await;
        return;
    };

    emitter.send(BridgeEvent::LocalHostReady {
        host_id: local_host_id.clone(),
        lan_addr,
        profile_dir: profile_dir.clone(),
    });
    if let Some(computer) = host.computer_use() {
        emitter.send(BridgeEvent::LocalDesktopLeases(computer.leases().clone()));
    }

    // Forward live local Host events to UI.
    let local_emitter = emitter.clone();
    let local_hid = local_host_id.clone();
    let event_pump = tokio::spawn(async move {
        loop {
            match local_events.recv().await {
                Ok(event) => local_emitter.send(BridgeEvent::HostEvent {
                    host_id: local_hid.clone(),
                    event,
                }),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    warn!(skipped = n, "desktop UI lagged local HostEvent stream");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let master_key = MasterKey::load_or_create(&profile_dir).ok();
    let client_private_key = master_key
        .as_ref()
        .and_then(|mk| load_or_create_desktop_client_key(&settings_store, mk).ok());

    let saved_remotes = load_saved_remote_hosts(&settings_store);
    let mut remote_creds = HashMap::new();
    for cred in &saved_remotes {
        remote_creds.insert(cred.host_id.clone(), cred.clone());
    }

    let (internal_tx, mut internal_rx) = tokio_mpsc::unbounded_channel();
    let mut ctx = BridgeContext {
        local_host_id: local_host_id.clone(),
        local_rpc: local_rpc.clone(),
        profile_dir: profile_dir.clone(),
        settings_store,
        client_private_key,
        remote_creds,
        remote_sessions: HashMap::new(),
        oauth_poll_tasks: HashMap::new(),
        bot_update_tails: HashMap::new(),
        agent_list_gen: agent_setup::AgentRefreshGenerations::default(),
        agent_defaults_tails: HashMap::new(),
        draft_requests: HashMap::new(),
        workspace_git_tails: HashMap::new(),
        allow_insecure_loopback,
        emitter: emitter.clone(),
        cmd_tx: internal_tx.clone(),
    };

    // Hydrate local host immediately.
    match hydrate_local_host(&ctx.local_rpc, &ctx.local_host_id).await {
        Ok(hydrated) => {
            ctx.emitter
                .send(BridgeEvent::HostHydrated(Box::new(hydrated)));
            // Non-blocking warm-up so the bottom-rail remaining-quota ring populates shortly after launch.
            if !disable_ambient_cli_discovery {
                let warm_rpc = ctx.local_rpc.clone();
                let warm_host_id = ctx.local_host_id.clone();
                let warm_emitter = ctx.emitter.clone();
                drop(tokio::spawn(async move {
                    let params = AgentUsageCheckParams {
                        instance_id: None,
                        force_refresh: false,
                    };
                    let result = local_call::<_, AgentUsageCheckResult>(
                        &warm_rpc,
                        desktop_only::AGENT_USAGE_CHECK,
                        Some(&params),
                    )
                    .await;
                    warm_emitter.send(BridgeEvent::AgentUsageChecked {
                        host_id: warm_host_id,
                        instance_id: None,
                        result,
                    });
                }));
            }
        }
        Err(err) => {
            warn!(error = %err, "initial local host hydration failed");
            ctx.emitter.send(BridgeEvent::LocalHostError(format!(
                "本机 Host 初始化水合失败：{err}"
            )));
        }
    }

    // Attempt background reconnect to any saved remote hosts.
    if let Some(priv_key) = ctx.client_private_key.clone() {
        for cred in saved_remotes {
            spawn_remote_reconnect(
                priv_key.clone(),
                cred,
                ctx.allow_insecure_loopback,
                internal_tx.clone(),
                emitter.clone(),
            );
        }
    }

    // Main command + internal event loop.
    loop {
        tokio::select! {
            biased;
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    break;
                };
                if matches!(cmd, BridgeCommand::Shutdown) {
                    break;
                }
                Box::pin(handle_command(&mut ctx, cmd)).await;
            }
            maybe_internal = internal_rx.recv() => {
                let Some(msg) = maybe_internal else {
                    continue;
                };
                match msg {
                    InternalMsg::RemoteConnected { creds, session } => {
                        let session = *session;
                        let hid = creds.host_id.clone();
                        ctx.remote_creds.insert(hid.clone(), creds.clone());
                        save_remote_hosts(&ctx.settings_store, &ctx.remote_creds);
                        if let Some(old) = ctx.remote_sessions.insert(hid.clone(), session.clone()) {
                            old.close();
                        }
                        spawn_remote_event_pump(
                            hid.clone(),
                            session.clone(),
                            ctx.emitter.clone(),
                            ctx.cmd_tx.clone(),
                        );
                        match hydrate_remote_host(&session).await {
                            Ok(mut hydrated) => {
                                if !creds.host_name.trim().is_empty() {
                                    hydrated.slot.summary.name = creds.host_name.clone();
                                }
                                ctx.emitter.send(BridgeEvent::HostHydrated(Box::new(hydrated)));
                                if !disable_ambient_cli_discovery {
                                    let warm_session = session.clone();
                                    let warm_host_id = hid.clone();
                                    let warm_emitter = ctx.emitter.clone();
                                    drop(tokio::spawn(async move {
                                        let params = AgentUsageCheckParams {
                                            instance_id: None,
                                            force_refresh: false,
                                        };
                                        let result = warm_session
                                            .agent_usage_check(&params)
                                            .await
                                            .map_err(|e| e.to_string());
                                        warm_emitter.send(BridgeEvent::AgentUsageChecked {
                                            host_id: warm_host_id,
                                            instance_id: None,
                                            result,
                                        });
                                    }));
                                }
                            }
                            Err(err) => {
                                ctx.emitter.send(BridgeEvent::Error(format!(
                                    "远程主机 {} 数据拉取失败: {err}",
                                    creds.host_name
                                )));
                            }
                        }
                    }
                    InternalMsg::RemoteDisconnected { host_id, reason } => {
                        let _ = ctx.remote_sessions.remove(&host_id);
                        ctx.emitter.send(BridgeEvent::HostDisconnected { host_id, reason });
                    }
                }
            }
        }
    }

    for (_, handle) in ctx.oauth_poll_tasks.drain() {
        handle.abort();
    }
    for session in ctx.remote_sessions.values() {
        session.close();
    }
    event_pump.abort();
    host.shutdown().await;
}

pub(crate) fn mcp_probe_project(
    scope: &pigcode_protocol::McpServerScope,
    selected: Option<ProjectId>,
) -> Option<ProjectId> {
    match scope {
        pigcode_protocol::McpServerScope::Project { project_id } => Some(project_id.clone()),
        pigcode_protocol::McpServerScope::Global {} => selected,
    }
}

fn spawn_mcp_probe(
    ctx: &BridgeContext,
    request_id: Uuid,
    host_id: HostId,
    id: String,
    project_id: Option<ProjectId>,
) {
    match resolve_rpc_target(ctx, &host_id) {
        Ok(target) => {
            let emitter = ctx.emitter.clone();
            drop(tokio::spawn(async move {
                let result = target
                    .call_typed::<_, McpProbeResult>(
                        desktop_only::MCP_PROBE,
                        Some(&McpProbeParams {
                            id: id.clone(),
                            project_id,
                        }),
                    )
                    .await
                    .map(|r| r.probe);
                emitter.send(BridgeEvent::McpProbed {
                    request_id,
                    host_id,
                    id,
                    result,
                });
            }));
        }
        Err(err) => ctx.emitter.send(BridgeEvent::McpProbed {
            request_id,
            host_id,
            id,
            result: Err(err),
        }),
    }
}

async fn handle_command(ctx: &mut BridgeContext, cmd: BridgeCommand) {
    match cmd {
        BridgeCommand::PickProjectFolder { host_id } => {
            if host_id != ctx.local_host_id {
                ctx.emitter.send(BridgeEvent::Toast(
                    "远程主机请通过路径或远程 CLI 添加项目".into(),
                ));
                return;
            }
            let picked = tokio::task::spawn_blocking(pick_native_folder)
                .await
                .ok()
                .flatten();
            let Some(path) = picked else {
                return;
            };
            let path_str = path.to_string_lossy().into_owned();
            let res: Result<ProjectAddResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::PROJECT_ADD,
                Some(&ProjectAddParams {
                    root_path: path_str,
                    name: None,
                }),
            )
            .await;
            match res {
                Ok(added) => {
                    let project = added.project;
                    let pid = project.id.clone();
                    let root_path = project.root_path.clone();
                    ctx.emitter.send(BridgeEvent::ProjectAdded {
                        host_id: host_id.clone(),
                        project,
                    });
                    if let Ok(list) = dispatch_typed::<_, WorktreeListResult>(
                        ctx,
                        &host_id,
                        desktop_only::WORKTREE_LIST,
                        Some(&WorktreeListParams {
                            project_id: pid.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::WorktreesLoaded {
                            project_id: pid.clone(),
                            worktrees: list.worktrees,
                        });
                    }
                    if let Some(root) = root_path {
                        let emitter = ctx.emitter.clone();
                        drop(tokio::task::spawn_blocking(move || {
                            let (is_git, branch, _) = inspect_local_git(Path::new(&root));
                            emitter.send(BridgeEvent::ProjectGitProbed {
                                project_id: pid,
                                is_git,
                                branch,
                            });
                        }));
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("添加项目失败: {err}"))),
            }
        }
        BridgeCommand::ProjectAdd {
            host_id,
            root_path,
            name,
        } => {
            let res: Result<ProjectAddResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::PROJECT_ADD,
                Some(&ProjectAddParams { root_path, name }),
            )
            .await;
            match res {
                Ok(added) => {
                    let project = added.project;
                    let pid = project.id.clone();
                    let root_path = project.root_path.clone();
                    let is_local = host_id == ctx.local_host_id;
                    ctx.emitter.send(BridgeEvent::ProjectAdded {
                        host_id: host_id.clone(),
                        project,
                    });
                    if let Ok(list) = dispatch_typed::<_, WorktreeListResult>(
                        ctx,
                        &host_id,
                        desktop_only::WORKTREE_LIST,
                        Some(&WorktreeListParams {
                            project_id: pid.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::WorktreesLoaded {
                            project_id: pid.clone(),
                            worktrees: list.worktrees,
                        });
                    }
                    if is_local && let Some(root) = root_path {
                        let emitter = ctx.emitter.clone();
                        drop(tokio::task::spawn_blocking(move || {
                            let (is_git, branch, _) = inspect_local_git(Path::new(&root));
                            emitter.send(BridgeEvent::ProjectGitProbed {
                                project_id: pid,
                                is_git,
                                branch,
                            });
                        }));
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("添加项目失败: {err}"))),
            }
        }
        BridgeCommand::ProjectRemove {
            host_id,
            project_id,
        } => {
            let res: Result<Value, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::PROJECT_REMOVE,
                Some(&ProjectRemoveParams { project_id }),
            )
            .await;
            if let Err(err) = res {
                ctx.emitter
                    .send(BridgeEvent::Error(format!("移除项目失败: {err}")));
            }
        }
        BridgeCommand::WorktreeList {
            host_id,
            project_id,
        } => {
            let res: Result<WorktreeListResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::WORKTREE_LIST,
                Some(&WorktreeListParams {
                    project_id: project_id.clone(),
                }),
            )
            .await;
            if let Ok(list) = res {
                ctx.emitter.send(BridgeEvent::WorktreesLoaded {
                    project_id,
                    worktrees: list.worktrees,
                });
            }
        }
        BridgeCommand::WorktreeCreate {
            host_id,
            project_id,
            branch,
            base_ref,
        } => {
            let res: Result<WorktreeCreateResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::WORKTREE_CREATE,
                Some(&WorktreeCreateParams {
                    project_id: project_id.clone(),
                    branch,
                    base_ref,
                    thread_id: None,
                }),
            )
            .await;
            match res {
                Ok(created) => {
                    ctx.emitter.send(BridgeEvent::WorktreeCreated {
                        project_id: project_id.clone(),
                        worktree: created.worktree,
                    });
                    if let Ok(list) = dispatch_typed::<_, WorktreeListResult>(
                        ctx,
                        &host_id,
                        desktop_only::WORKTREE_LIST,
                        Some(&WorktreeListParams {
                            project_id: project_id.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::WorktreesLoaded {
                            project_id,
                            worktrees: list.worktrees,
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("创建 Worktree 失败: {err}"))),
            }
        }
        BridgeCommand::ThreadOpen {
            host_id,
            thread_id,
            after_seq,
        } => {
            let sub: Result<ThreadSubscribeResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::THREAD_SUBSCRIBE,
                Some(&ThreadSubscribeParams {
                    thread_id: thread_id.clone(),
                    after_seq,
                    limit: Some(200),
                }),
            )
            .await;
            match sub {
                Ok(snapshot) => {
                    let latest_seq = snapshot.latest_seq;
                    ctx.emitter.send(BridgeEvent::ThreadSubscribed {
                        thread_id: thread_id.clone(),
                        snapshot,
                    });
                    if latest_seq > 0 {
                        drop(
                            dispatch_typed::<_, Value>(
                                ctx,
                                &host_id,
                                shared::THREAD_UPDATE,
                                Some(&ThreadUpdateParams {
                                    thread_id: thread_id.clone(),
                                    pinned: None,
                                    archived: None,
                                    read_seq: Some(latest_seq),
                                }),
                            )
                            .await,
                        );
                    }
                    if let Ok(cps) = dispatch_typed::<_, CheckpointListResult>(
                        ctx,
                        &host_id,
                        desktop_only::CHECKPOINT_LIST,
                        Some(&CheckpointListParams {
                            thread_id: thread_id.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::CheckpointsLoaded {
                            host_id: host_id.clone(),
                            thread_id: thread_id.clone(),
                            checkpoints: cps.checkpoints,
                        });
                    }
                    if let Ok(subagents) = dispatch_typed::<_, ThreadListSubagentsResult>(
                        ctx,
                        &host_id,
                        shared::THREAD_LIST_SUBAGENTS,
                        Some(&ThreadListSubagentsParams {
                            thread_id: thread_id.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::ThreadSubagentsLoaded {
                            thread_id: thread_id.clone(),
                            tasks: subagents.tasks,
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("加载会话失败: {err}"))),
            }
        }
        BridgeCommand::ThreadListSubagents { host_id, thread_id } => {
            if let Ok(subagents) = dispatch_typed::<_, ThreadListSubagentsResult>(
                ctx,
                &host_id,
                shared::THREAD_LIST_SUBAGENTS,
                Some(&ThreadListSubagentsParams {
                    thread_id: thread_id.clone(),
                }),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::ThreadSubagentsLoaded {
                    thread_id,
                    tasks: subagents.tasks,
                });
            }
        }
        BridgeCommand::SubagentSubscribe { host_id, thread_id } => {
            if let Ok(snapshot) = dispatch_typed::<_, ThreadSubscribeResult>(
                ctx,
                &host_id,
                shared::THREAD_SUBSCRIBE,
                Some(&ThreadSubscribeParams {
                    thread_id: thread_id.clone(),
                    after_seq: None,
                    limit: Some(200),
                }),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::ThreadSubscribed {
                    thread_id,
                    snapshot,
                });
            }
        }
        BridgeCommand::ThreadLoadOlder {
            host_id,
            thread_id,
            before_seq,
        } => {
            if let Ok(page) = dispatch_typed::<_, ThreadEventsResult>(
                ctx,
                &host_id,
                shared::THREAD_EVENTS,
                Some(&ThreadEventsParams {
                    thread_id: thread_id.clone(),
                    before_seq: Some(before_seq),
                    after_seq: None,
                    limit: Some(100),
                }),
            )
            .await
            {
                ctx.emitter
                    .send(BridgeEvent::ThreadEventsLoaded { thread_id, page });
            }
        }
        BridgeCommand::ThreadCreate {
            local_send_id,
            host_id,
            project_id,
            worktree_id,
            instance_id,
            model_id,
            effort,
            permission_mode,
            plan_mode,
            text,
            images,
            skill_refs,
        } => {
            let attachment_ids = match upload_images_to_host(ctx, &host_id, None, images).await {
                Ok(ids) => ids,
                Err(err) => {
                    ctx.emitter.send(BridgeEvent::SendFailed {
                        local_id: local_send_id,
                        error: format!("上传图片失败: {err}"),
                    });
                    return;
                }
            };
            let res: Result<ThreadCreateResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::THREAD_CREATE,
                Some(&ThreadCreateParams {
                    command_id: CommandId(Uuid::new_v4().to_string()),
                    project_id,
                    worktree_id,
                    instance_id,
                    model_id,
                    effort,
                    permission_mode,
                    plan_mode: Some(plan_mode),
                    text,
                    attachment_ids,
                    skill_refs,
                }),
            )
            .await;
            match res {
                Ok(created) => {
                    let tid = created.thread.id.clone();
                    ctx.emitter.send(BridgeEvent::ThreadCreated {
                        host_id: host_id.clone(),
                        result: created,
                    });
                    if let Ok(snapshot) = dispatch_typed::<_, ThreadSubscribeResult>(
                        ctx,
                        &host_id,
                        shared::THREAD_SUBSCRIBE,
                        Some(&ThreadSubscribeParams {
                            thread_id: tid.clone(),
                            after_seq: None,
                            limit: Some(200),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::ThreadSubscribed {
                            thread_id: tid,
                            snapshot,
                        });
                    }
                }
                Err(err) => ctx.emitter.send(BridgeEvent::SendFailed {
                    local_id: local_send_id,
                    error: format!("发起新会话失败: {err}"),
                }),
            }
        }
        BridgeCommand::ThreadUpdate {
            host_id,
            thread_id,
            pinned,
            archived,
            read_seq,
        } => {
            if let Err(err) = dispatch_typed::<_, Value>(
                ctx,
                &host_id,
                shared::THREAD_UPDATE,
                Some(&ThreadUpdateParams {
                    thread_id,
                    pinned,
                    archived,
                    read_seq,
                }),
            )
            .await
            {
                ctx.emitter
                    .send(BridgeEvent::Error(format!("更新会话状态失败: {err}")));
            }
        }
        BridgeCommand::RunStart {
            local_send_id,
            host_id,
            thread_id,
            text,
            instance_id,
            model_id,
            effort,
            permission_mode,
            plan_mode,
            images,
            skill_refs,
        } => {
            let attachment_ids =
                match upload_images_to_host(ctx, &host_id, Some(thread_id.clone()), images).await {
                    Ok(ids) => ids,
                    Err(err) => {
                        ctx.emitter.send(BridgeEvent::SendFailed {
                            local_id: local_send_id,
                            error: format!("上传图片失败: {err}"),
                        });
                        return;
                    }
                };
            let res: Result<RunStartResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::RUN_START,
                Some(&RunStartParams {
                    command_id: CommandId(Uuid::new_v4().to_string()),
                    thread_id,
                    text,
                    instance_id,
                    model_id,
                    effort,
                    permission_mode,
                    plan_mode,
                    attachment_ids,
                    skill_refs,
                }),
            )
            .await;
            match res {
                Ok(_started) => {
                    ctx.emitter.send(BridgeEvent::SendAccepted {
                        local_id: local_send_id,
                    });
                }
                Err(err) => {
                    ctx.emitter.send(BridgeEvent::SendFailed {
                        local_id: local_send_id,
                        error: format!("发送消息失败: {err}"),
                    });
                }
            }
        }
        BridgeCommand::AttachmentRead {
            host_id,
            thread_id,
            attachment_id,
        } => {
            let res: Result<AttachmentReadResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::ATTACHMENT_READ,
                Some(&AttachmentReadParams {
                    attachment_id: attachment_id.clone(),
                    thread_id,
                }),
            )
            .await;
            match res {
                Ok(loaded) => match BASE64_STANDARD.decode(loaded.data_base64.as_bytes()) {
                    Ok(bytes) => {
                        ctx.emitter.send(BridgeEvent::AttachmentLoaded {
                            attachment_id: loaded.attachment.id,
                            mime_type: loaded.mime_type,
                            bytes: Arc::from(bytes),
                        });
                    }
                    Err(err) => {
                        warn!(?attachment_id, error = %err, "failed to base64-decode attachment");
                        ctx.emitter
                            .send(BridgeEvent::AttachmentReadFailed { attachment_id });
                    }
                },
                Err(err) => {
                    warn!(?attachment_id, error = %err, "attachment.read RPC failed");
                    ctx.emitter
                        .send(BridgeEvent::AttachmentReadFailed { attachment_id });
                }
            }
        }
        BridgeCommand::RunInterrupt {
            host_id,
            thread_id,
            run_id,
        } => {
            if let Err(err) = dispatch_typed::<_, Value>(
                ctx,
                &host_id,
                shared::RUN_INTERRUPT,
                Some(&RunInterruptParams { thread_id, run_id }),
            )
            .await
            {
                ctx.emitter
                    .send(BridgeEvent::Error(format!("中断运行失败: {err}")));
            }
        }
        BridgeCommand::RunSteer {
            local_steer_id,
            host_id,
            thread_id,
            run_id,
            text,
            images,
            skill_refs,
        } => {
            let attachment_ids =
                match upload_images_to_host(ctx, &host_id, Some(thread_id.clone()), images).await {
                    Ok(ids) => ids,
                    Err(err) => {
                        ctx.emitter.send(BridgeEvent::RunSteerOutcome {
                            local_steer_id,
                            thread_id,
                            steered: false,
                            error: Some(format!("上传插话图片失败: {err}")),
                        });
                        return;
                    }
                };
            let res: Result<RunSteerResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::RUN_STEER,
                Some(&RunSteerParams {
                    thread_id: thread_id.clone(),
                    run_id,
                    text,
                    attachment_ids,
                    skill_refs,
                }),
            )
            .await;
            match res {
                Ok(outcome) => {
                    ctx.emitter.send(BridgeEvent::RunSteerOutcome {
                        local_steer_id,
                        thread_id,
                        steered: outcome.steered,
                        error: None,
                    });
                }
                Err(err) => {
                    debug!(
                        ?thread_id,
                        error = %err,
                        "run.steer RPC unavailable or rejected; falling back to interrupt + send"
                    );
                    ctx.emitter.send(BridgeEvent::RunSteerOutcome {
                        local_steer_id,
                        thread_id,
                        steered: false,
                        error: None,
                    });
                }
            }
        }
        BridgeCommand::RespondApproval {
            host_id,
            request_id,
            decision,
            reason,
        } => {
            if let Err(err) = dispatch_typed::<_, Value>(
                ctx,
                &host_id,
                shared::RUN_RESPOND_APPROVAL,
                Some(&RunRespondApprovalParams {
                    request_id,
                    decision,
                    reason,
                }),
            )
            .await
            {
                ctx.emitter
                    .send(BridgeEvent::Error(format!("审批操作失败: {err}")));
            }
        }
        BridgeCommand::AnswerQuestion {
            host_id,
            request_id,
            answers,
        } => {
            if let Err(err) = dispatch_typed::<_, Value>(
                ctx,
                &host_id,
                shared::RUN_ANSWER_QUESTION,
                Some(&RunAnswerQuestionParams {
                    request_id,
                    answers,
                }),
            )
            .await
            {
                ctx.emitter
                    .send(BridgeEvent::Error(format!("提交回答失败: {err}")));
            }
        }
        BridgeCommand::CheckpointList { host_id, thread_id } => {
            if let Ok(res) = dispatch_typed::<_, CheckpointListResult>(
                ctx,
                &host_id,
                desktop_only::CHECKPOINT_LIST,
                Some(&CheckpointListParams {
                    thread_id: thread_id.clone(),
                }),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::CheckpointsLoaded {
                    host_id,
                    thread_id,
                    checkpoints: res.checkpoints,
                });
            }
        }
        BridgeCommand::CheckpointCreate {
            host_id,
            thread_id,
            label,
        } => {
            let res: Result<CheckpointCreateResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::CHECKPOINT_CREATE,
                Some(&CheckpointCreateParams {
                    thread_id: thread_id.clone(),
                    label,
                }),
            )
            .await;
            match res {
                Ok(_) => {
                    ctx.emitter
                        .send(BridgeEvent::Toast("已创建工作区检查点".into()));
                    if let Ok(list) = dispatch_typed::<_, CheckpointListResult>(
                        ctx,
                        &host_id,
                        desktop_only::CHECKPOINT_LIST,
                        Some(&CheckpointListParams {
                            thread_id: thread_id.clone(),
                        }),
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::CheckpointsLoaded {
                            host_id,
                            thread_id,
                            checkpoints: list.checkpoints,
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("创建检查点失败: {err}"))),
            }
        }
        BridgeCommand::CheckpointDiff {
            host_id,
            thread_id,
            from_checkpoint_id,
            to_checkpoint_id,
            request_id,
        } => {
            let result = dispatch_typed::<_, CheckpointDiffResult>(
                ctx,
                &host_id,
                desktop_only::CHECKPOINT_DIFF,
                Some(&CheckpointDiffParams {
                    thread_id: thread_id.clone(),
                    from_checkpoint_id,
                    to_checkpoint_id,
                    cursor: None,
                    limit_bytes: Some(256 * 1024),
                }),
            )
            .await;
            if result.is_ok() || request_id.is_some() {
                ctx.emitter.send(BridgeEvent::CheckpointDiffLoaded {
                    host_id,
                    thread_id,
                    request_id,
                    result,
                });
            }
        }
        BridgeCommand::TurnCheckpointDiff {
            host_id,
            thread_id,
            from_checkpoint_id,
            to_checkpoint_id,
        } => {
            let res = dispatch_typed::<_, CheckpointDiffResult>(
                ctx,
                &host_id,
                desktop_only::CHECKPOINT_DIFF,
                Some(&CheckpointDiffParams {
                    thread_id: thread_id.clone(),
                    from_checkpoint_id: Some(from_checkpoint_id.clone()),
                    to_checkpoint_id: Some(to_checkpoint_id.clone()),
                    cursor: None,
                    limit_bytes: Some(256 * 1024),
                }),
            )
            .await;
            ctx.emitter.send(BridgeEvent::TurnCheckpointDiffLoaded {
                from_checkpoint_id,
                to_checkpoint_id,
                diff: res.ok(),
            });
        }
        BridgeCommand::CheckpointRestore {
            host_id,
            thread_id,
            checkpoint_id,
        } => {
            let res: Result<CheckpointRestoreResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::CHECKPOINT_RESTORE,
                Some(&CheckpointRestoreParams {
                    thread_id: thread_id.clone(),
                    checkpoint_id: checkpoint_id.clone(),
                }),
            )
            .await;
            match res {
                Ok(restored) => {
                    ctx.emitter.send(BridgeEvent::CheckpointRestored {
                        host_id,
                        thread_id,
                        checkpoint_id: restored.checkpoint_id,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("恢复检查点失败: {err}"))),
            }
        }
        BridgeCommand::ThreadRewind {
            host_id,
            thread_id,
            before_seq,
            restore_code,
            checkpoint_id,
        } => {
            let res: Result<ThreadRewindResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::THREAD_REWIND,
                Some(&ThreadRewindParams {
                    thread_id: thread_id.clone(),
                    before_seq,
                    restore_code,
                    checkpoint_id,
                }),
            )
            .await;
            match res {
                Ok(result) => {
                    ctx.emitter
                        .send(BridgeEvent::ThreadRewoundResult { thread_id, result });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("撤销消息失败: {err}"))),
            }
        }
        BridgeCommand::ThreadFork {
            host_id,
            thread_id,
            through_seq,
            title,
        } => {
            let res: Result<ThreadForkResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::THREAD_FORK,
                Some(&ThreadForkParams {
                    thread_id,
                    through_seq,
                    title,
                }),
            )
            .await;
            match res {
                Ok(forked) => {
                    ctx.emitter.send(BridgeEvent::ThreadForked {
                        host_id,
                        thread: forked.thread,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("创建分支会话失败: {err}"))),
            }
        }
        BridgeCommand::ThreadCompact {
            host_id,
            thread_id,
            instructions,
        } => {
            let res: Result<ThreadCompactResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::THREAD_COMPACT,
                Some(&ThreadCompactParams {
                    thread_id: thread_id.clone(),
                    instructions,
                }),
            )
            .await;
            match res {
                Ok(result) => {
                    ctx.emitter
                        .send(BridgeEvent::ThreadCompacted { thread_id, result });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("压缩上下文失败: {err}"))),
            }
        }
        BridgeCommand::AgentCatalog {
            host_id,
            request_id,
        } => agent_setup::fetch(ctx, host_id, request_id),
        BridgeCommand::AcpRegistryPrepare {
            host_id,
            request_id,
            params,
        } => agent_setup::prepare(ctx, host_id, request_id, params),
        BridgeCommand::AgentCreate { host_id, params } => {
            let result =
                dispatch_typed(ctx, &host_id, desktop_only::AGENT_CREATE, Some(&*params)).await;
            let refresh = result.is_ok();
            ctx.emitter.send(BridgeEvent::AgentCreated {
                host_id: host_id.clone(),
                command_id: params.command_id,
                result,
            });
            if refresh {
                spawn_agent_list_refresh(ctx, &host_id, false);
            }
        }
        BridgeCommand::AgentReset { host_id, params } => {
            let result =
                dispatch_typed(ctx, &host_id, desktop_only::AGENT_RESET, Some(&params)).await;
            let refresh = result.is_ok();
            ctx.emitter.send(BridgeEvent::AgentReset {
                host_id: host_id.clone(),
                result,
            });
            if refresh {
                spawn_agent_list_refresh(ctx, &host_id, false);
            }
        }
        BridgeCommand::AgentRefresh { host_id } => {
            spawn_agent_list_refresh(ctx, &host_id, false);
        }
        BridgeCommand::AgentConfigure {
            host_id,
            instance_id,
            agent_id,
            display_name,
            config,
            silent,
            select_after_save,
        } => {
            ctx.agent_list_gen
                .for_host(&host_id)
                .fetch_add(1, Ordering::SeqCst);
            let resetting_default =
                config.get("resetToDefault").and_then(Value::as_bool) == Some(true);
            let res: Result<AgentConfigureResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_CONFIGURE,
                Some(&AgentConfigureParams {
                    instance_id,
                    agent_id,
                    display_name,
                    config,
                }),
            )
            .await;
            ctx.agent_list_gen
                .for_host(&host_id)
                .fetch_add(1, Ordering::SeqCst);
            match res {
                Ok(cfg) if resetting_default => {
                    if !cfg.instance.enabled {
                        ctx.emitter.send(BridgeEvent::AgentDeleted {
                            host_id: host_id.clone(),
                            instance_id: cfg.instance.id,
                        });
                    }
                    ctx.emitter
                        .send(BridgeEvent::Toast("已重置默认配置".into()));
                    spawn_agent_list_refresh(ctx, &host_id, false);
                }
                Ok(cfg) => {
                    if !silent {
                        ctx.emitter.send(BridgeEvent::Toast(format!(
                            "已保存 Agent「{}」配置",
                            cfg.instance.display_name
                        )));
                    }
                    ctx.emitter.send(BridgeEvent::AgentConfigured {
                        host_id,
                        instance: Box::new(cfg.instance),
                        select_after_save,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("配置 Agent 失败: {err}"))),
            }
        }
        BridgeCommand::AgentDelete {
            host_id,
            instance_id,
            remove_registry_files,
        } => {
            ctx.agent_list_gen
                .for_host(&host_id)
                .fetch_add(1, Ordering::SeqCst);
            let res: Result<AgentDeleteResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_DELETE,
                Some(&AgentDeleteParams {
                    instance_id: instance_id.clone(),
                    remove_registry_files,
                }),
            )
            .await;
            ctx.agent_list_gen
                .for_host(&host_id)
                .fetch_add(1, Ordering::SeqCst);
            match res {
                Ok(result) => {
                    if result.deleted {
                        ctx.emitter
                            .send(BridgeEvent::Toast(format!("已删除 Agent「{instance_id}」")));
                        ctx.emitter.send(BridgeEvent::AgentDeleted {
                            host_id: host_id.clone(),
                            instance_id: instance_id.clone(),
                        });
                    }
                    spawn_agent_list_refresh(ctx, &host_id, false);
                    if let Ok(target) = resolve_rpc_target(ctx, &host_id) {
                        let emitter = ctx.emitter.clone();
                        let hid = host_id.clone();
                        drop(tokio::spawn(async move {
                            let reg = target
                                .call_typed::<_, AcpRegistryListResult>(
                                    desktop_only::ACP_REGISTRY_LIST,
                                    Some(&AcpRegistryListParams {
                                        force_refresh: false,
                                    }),
                                )
                                .await;
                            if reg.is_ok() {
                                emitter.send(BridgeEvent::AcpRegistryLoaded {
                                    host_id: hid,
                                    result: reg,
                                });
                            }
                        }));
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除 Agent 失败: {err}"))),
            }
        }
        BridgeCommand::AgentProbe {
            host_id,
            params,
            is_draft,
        } => {
            let instance_id = params.instance_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    drop(tokio::spawn(async move {
                        let res = target
                            .call_typed::<_, AgentProbeResult>(
                                desktop_only::AGENT_PROBE,
                                Some(&params),
                            )
                            .await
                            .map(|r| r.probe);
                        emitter.send(BridgeEvent::AgentProbed {
                            host_id,
                            instance_id,
                            is_draft,
                            result: res,
                        });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AgentProbed {
                    host_id,
                    instance_id,
                    is_draft,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::AgentAuthStart {
            host_id,
            instance_id,
        } => {
            let res: Result<AgentAuthStatusResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_AUTH_START,
                Some(&AgentAuthStartParams {
                    instance_id: instance_id.clone(),
                }),
            )
            .await;
            match res {
                Ok(status) => {
                    let session_id = status.login_session_id.clone();
                    let should_poll = agent_auth_phase_needs_poll(status.phase);
                    let succeeded = status.phase == AgentAuthPhase::Succeeded;
                    ctx.emitter.send(BridgeEvent::AgentAuthUpdated {
                        host_id: host_id.clone(),
                        instance_id: Some(instance_id),
                        login_session_id: Some(session_id.clone()),
                        from_respond: false,
                        result: Ok(Box::new(status)),
                    });
                    if succeeded {
                        spawn_agent_list_refresh(ctx, &host_id, false);
                    } else if should_poll {
                        spawn_agent_auth_poll(ctx, &host_id, session_id);
                    }
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AgentAuthUpdated {
                    host_id,
                    instance_id: Some(instance_id),
                    login_session_id: None,
                    from_respond: false,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::AgentAuthRespond {
            host_id,
            login_session_id,
            code,
        } => {
            let res: Result<AgentAuthStatusResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_AUTH_RESPOND,
                Some(&AgentAuthRespondParams {
                    login_session_id: login_session_id.clone(),
                    code,
                }),
            )
            .await;
            match res {
                Ok(status) => {
                    let should_poll = agent_auth_phase_needs_poll(status.phase);
                    let ok_done = status.phase == AgentAuthPhase::Succeeded;
                    let inst_id = status.instance_id.clone();
                    ctx.emitter.send(BridgeEvent::AgentAuthUpdated {
                        host_id: host_id.clone(),
                        instance_id: Some(inst_id),
                        login_session_id: Some(login_session_id.clone()),
                        from_respond: true,
                        result: Ok(Box::new(status)),
                    });
                    if ok_done {
                        if let Some(handle) = ctx.oauth_poll_tasks.remove(&login_session_id) {
                            handle.abort();
                        }
                        spawn_agent_list_refresh(ctx, &host_id, false);
                    } else if should_poll {
                        spawn_agent_auth_poll(ctx, &host_id, login_session_id);
                    }
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AgentAuthUpdated {
                    host_id,
                    instance_id: None,
                    login_session_id: Some(login_session_id),
                    from_respond: true,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::AgentAuthCancel {
            host_id,
            login_session_id,
        } => {
            if let Some(handle) = ctx.oauth_poll_tasks.remove(&login_session_id) {
                handle.abort();
            }
            let res: Result<AgentAuthCancelResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_AUTH_CANCEL,
                Some(&AgentAuthCancelParams {
                    login_session_id: login_session_id.clone(),
                }),
            )
            .await;
            match res {
                Ok(cancelled) => {
                    ctx.emitter.send(BridgeEvent::AgentAuthCancelled {
                        host_id: host_id.clone(),
                        login_session_id,
                        cancelled: cancelled.cancelled,
                    });
                    if cancelled.cancelled {
                        ctx.emitter.send(BridgeEvent::Toast("已取消登录".into()));
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("取消登录失败: {err}"))),
            }
        }
        BridgeCommand::AgentAuthLogout {
            host_id,
            instance_id,
        } => {
            let res: Result<AgentAuthLogoutResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::AGENT_AUTH_LOGOUT,
                Some(&AgentAuthLogoutParams {
                    instance_id: instance_id.clone(),
                }),
            )
            .await;
            let ok = res.is_ok();
            ctx.emitter.send(BridgeEvent::AgentAuthLoggedOut {
                host_id: host_id.clone(),
                instance_id,
                result: res,
            });
            if ok {
                spawn_agent_list_refresh(ctx, &host_id, false);
            }
        }
        BridgeCommand::AcpRegistryList {
            host_id,
            force_refresh,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                drop(tokio::spawn(async move {
                    let result = target
                        .call_typed::<_, AcpRegistryListResult>(
                            desktop_only::ACP_REGISTRY_LIST,
                            Some(&AcpRegistryListParams { force_refresh }),
                        )
                        .await;
                    emitter.send(BridgeEvent::AcpRegistryLoaded { host_id, result });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AcpRegistryLoaded {
                host_id,
                result: Err(err),
            }),
        },
        BridgeCommand::AgentVersionCheck {
            host_id,
            instance_id,
            force_refresh,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let params = AgentVersionCheckParams {
                    instance_id: instance_id.clone(),
                    force_refresh,
                };
                drop(tokio::spawn(async move {
                    let result = match &target {
                        RpcTarget::Local(_) => {
                            target
                                .call_typed::<_, AgentVersionCheckResult>(
                                    desktop_only::AGENT_VERSION_CHECK,
                                    Some(&params),
                                )
                                .await
                        }
                        RpcTarget::Remote(remote) => remote
                            .agent_version_check(&params)
                            .await
                            .map_err(|e| e.to_string()),
                    };
                    emitter.send(BridgeEvent::AgentVersionsChecked {
                        host_id,
                        instance_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentVersionsChecked {
                host_id,
                instance_id,
                result: Err(err),
            }),
        },
        BridgeCommand::AgentVersionUpdate {
            host_id,
            instance_id,
            target_version,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let params = AgentVersionUpdateParams {
                    instance_id: instance_id.clone(),
                    target_version: target_version.clone(),
                };
                drop(tokio::spawn(async move {
                    let result = match &target {
                        RpcTarget::Local(_) => {
                            target
                                .call_typed::<_, AgentVersionUpdateResult>(
                                    desktop_only::AGENT_VERSION_UPDATE,
                                    Some(&params),
                                )
                                .await
                        }
                        RpcTarget::Remote(remote) => remote
                            .agent_version_update(&params)
                            .await
                            .map_err(|e| e.to_string()),
                    };
                    emitter.send(BridgeEvent::AgentVersionUpdated {
                        host_id,
                        instance_id,
                        target_version,
                        result: result.map(Box::new),
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentVersionUpdated {
                host_id,
                instance_id,
                target_version,
                result: Err(err),
            }),
        },
        BridgeCommand::AgentUsageCheck {
            host_id,
            instance_id,
            force_refresh,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let params = AgentUsageCheckParams {
                    instance_id: instance_id.clone(),
                    force_refresh,
                };
                drop(tokio::spawn(async move {
                    let result = match &target {
                        RpcTarget::Local(_) => {
                            target
                                .call_typed::<_, AgentUsageCheckResult>(
                                    desktop_only::AGENT_USAGE_CHECK,
                                    Some(&params),
                                )
                                .await
                        }
                        RpcTarget::Remote(remote) => remote
                            .agent_usage_check(&params)
                            .await
                            .map_err(|e| e.to_string()),
                    };
                    emitter.send(BridgeEvent::AgentUsageChecked {
                        host_id,
                        instance_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentUsageChecked {
                host_id,
                instance_id,
                result: Err(err),
            }),
        },
        BridgeCommand::UsageSummary {
            host_id,
            request_id,
            params,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                drop(tokio::spawn(async move {
                    let result = match &target {
                        RpcTarget::Local(_) => {
                            target
                                .call_typed::<_, UsageSummaryResult>(
                                    desktop_only::USAGE_SUMMARY,
                                    Some(&params),
                                )
                                .await
                        }
                        RpcTarget::Remote(remote) => remote
                            .usage_summary(&params)
                            .await
                            .map_err(|e| e.to_string()),
                    };
                    emitter.send(BridgeEvent::UsageSummaryLoaded {
                        host_id,
                        request_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::UsageSummaryLoaded {
                host_id,
                request_id,
                result: Err(err),
            }),
        },
        BridgeCommand::AgentDefaultsGet { host_id } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let (release, tail) = tokio::sync::oneshot::channel();
                let previous = ctx.agent_defaults_tails.insert(host_id.clone(), tail);
                drop(tokio::spawn(async move {
                    let _release = release;
                    if let Some(previous) = previous {
                        let _completion = previous.await;
                    }
                    let result = match &target {
                        RpcTarget::Local(_) => target
                            .call_typed::<Value, AgentDefaultsGetResult>(
                                desktop_only::AGENT_DEFAULTS_GET,
                                None,
                            )
                            .await
                            .map(|r| r.defaults),
                        RpcTarget::Remote(remote) => remote
                            .agent_defaults_get()
                            .await
                            .map(|r| r.defaults)
                            .map_err(|e| e.to_string()),
                    };
                    emitter.send(BridgeEvent::AgentDefaultsLoaded { host_id, result });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentDefaultsLoaded {
                host_id,
                result: Err(err),
            }),
        },
        BridgeCommand::AgentDefaultsSet { host_id, params } => {
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    // Apply rapid switch changes in click order, without blocking other hosts.
                    let (release, tail) = tokio::sync::oneshot::channel();
                    let previous = ctx.agent_defaults_tails.insert(host_id.clone(), tail);
                    drop(tokio::spawn(async move {
                        let _release = release;
                        if let Some(previous) = previous {
                            let _completion = previous.await;
                        }
                        let result = match &target {
                            RpcTarget::Local(_) => target
                                .call_typed::<_, AgentDefaultsSetResult>(
                                    desktop_only::AGENT_DEFAULTS_SET,
                                    Some(&params),
                                )
                                .await
                                .map(|r| r.defaults),
                            RpcTarget::Remote(remote) => remote
                                .agent_defaults_set(&params)
                                .await
                                .map(|r| r.defaults)
                                .map_err(|e| e.to_string()),
                        };
                        emitter.send(BridgeEvent::AgentDefaultsUpdated { host_id, result });
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AgentDefaultsUpdated {
                    host_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::FetchDraftOptions {
            host_id,
            project_id,
        } => match resolve_rpc_target(ctx, &host_id) {
            Ok(target) => {
                let emitter = ctx.emitter.clone();
                let params = ThreadDraftOptionsParams {
                    project_id: project_id.clone(),
                };
                ctx.draft_requests
                    .retain(|_, token| Arc::strong_count(token) > 1);
                let token = Arc::clone(
                    ctx.draft_requests
                        .entry((host_id.clone(), project_id.clone()))
                        .or_default(),
                );
                let request = token.fetch_add(1, Ordering::SeqCst) + 1;
                drop(tokio::spawn(async move {
                    let result = target
                        .call_typed::<_, ThreadDraftOptionsResult>(
                            shared::THREAD_DRAFT_OPTIONS,
                            Some(&params),
                        )
                        .await;
                    if request != token.load(Ordering::SeqCst) {
                        return;
                    }
                    emitter.send(BridgeEvent::DraftOptionsLoaded {
                        host_id,
                        project_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::DraftOptionsLoaded {
                host_id,
                project_id,
                result: Err(err),
            }),
        },
        BridgeCommand::AcpRegistryInstall { host_id, params } => {
            let registry_id = params.registry_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    drop(tokio::spawn(async move {
                        let result = match &target {
                            RpcTarget::Local(_) => {
                                target
                                    .call_typed::<_, AcpRegistryInstallResult>(
                                        desktop_only::ACP_REGISTRY_INSTALL,
                                        Some(&params),
                                    )
                                    .await
                            }
                            RpcTarget::Remote(remote) => remote
                                .acp_registry_install(&params)
                                .await
                                .map_err(|e| e.to_string()),
                        };
                        let ok = result.is_ok();
                        emitter.send(BridgeEvent::AcpRegistryInstalled {
                            host_id: host_id.clone(),
                            registry_id,
                            result: result.map(Box::new),
                        });
                        if ok {
                            if let Ok(list) = target
                                .call_typed::<Value, AgentListResult>(
                                    desktop_only::AGENT_LIST,
                                    None,
                                )
                                .await
                            {
                                emitter.send(BridgeEvent::AgentsUpdated {
                                    host_id: host_id.clone(),
                                    instances: list.instances,
                                });
                            }
                            let reg = target
                                .call_typed::<_, AcpRegistryListResult>(
                                    desktop_only::ACP_REGISTRY_LIST,
                                    Some(&AcpRegistryListParams {
                                        force_refresh: false,
                                    }),
                                )
                                .await;
                            if reg.is_ok() {
                                emitter.send(BridgeEvent::AcpRegistryLoaded {
                                    host_id,
                                    result: reg,
                                });
                            }
                        }
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AcpRegistryInstalled {
                    host_id,
                    registry_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::AcpRegistryUninstall { host_id, params } => {
            let instance_id = params.instance_id.clone();
            match resolve_rpc_target(ctx, &host_id) {
                Ok(target) => {
                    let emitter = ctx.emitter.clone();
                    drop(tokio::spawn(async move {
                        let result = target
                            .call_typed::<_, AcpRegistryUninstallResult>(
                                desktop_only::ACP_REGISTRY_UNINSTALL,
                                Some(&params),
                            )
                            .await
                            .map(|_| ());
                        let ok = result.is_ok();
                        emitter.send(BridgeEvent::AcpRegistryUninstalled {
                            host_id: host_id.clone(),
                            instance_id,
                            result,
                        });
                        if ok {
                            if let Ok(list) = target
                                .call_typed::<Value, AgentListResult>(
                                    desktop_only::AGENT_LIST,
                                    None,
                                )
                                .await
                            {
                                emitter.send(BridgeEvent::AgentsUpdated {
                                    host_id: host_id.clone(),
                                    instances: list.instances,
                                });
                            }
                            let reg = target
                                .call_typed::<_, AcpRegistryListResult>(
                                    desktop_only::ACP_REGISTRY_LIST,
                                    Some(&AcpRegistryListParams {
                                        force_refresh: false,
                                    }),
                                )
                                .await;
                            if reg.is_ok() {
                                emitter.send(BridgeEvent::AcpRegistryLoaded {
                                    host_id,
                                    result: reg,
                                });
                            }
                        }
                    }));
                }
                Err(err) => ctx.emitter.send(BridgeEvent::AcpRegistryUninstalled {
                    host_id,
                    instance_id,
                    result: Err(err),
                }),
            }
        }
        BridgeCommand::McpList {
            host_id,
            project_id,
            for_composer,
        } => {
            let result: Result<McpListResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::MCP_LIST,
                Some(&McpListParams {
                    project_id: project_id.clone(),
                }),
            )
            .await;
            ctx.emitter.send(BridgeEvent::McpListLoaded {
                host_id,
                project_id,
                for_composer,
                result,
            });
        }
        BridgeCommand::McpUpsert {
            host_id,
            request_id,
            params,
            list_project_id,
            probe_after_save,
        } => {
            let res: Result<McpUpsertResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::MCP_UPSERT, Some(&params)).await;
            match res {
                Ok(saved) => {
                    let saved_id = saved.server.id.clone();
                    let probe_project =
                        mcp_probe_project(&saved.server.scope, list_project_id.clone());
                    ctx.emitter.send(BridgeEvent::McpUpserted {
                        probe_after_save,
                        list_project_id: list_project_id.clone(),
                        host_id: host_id.clone(),
                        request_id,
                        server: saved.server,
                    });
                    let list = dispatch_typed::<_, McpListResult>(
                        ctx,
                        &host_id,
                        shared::MCP_LIST,
                        Some(&McpListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::McpListLoaded {
                        host_id: host_id.clone(),
                        project_id: list_project_id.clone(),
                        for_composer: false,
                        result: list,
                    });
                    if probe_after_save {
                        spawn_mcp_probe(ctx, request_id, host_id, saved_id, probe_project);
                    }
                }
                Err(err) => ctx.emitter.send(BridgeEvent::McpSaveFailed {
                    host_id,
                    request_id,
                    probe_id: params.id.filter(|_| probe_after_save),
                    error: format!("保存 MCP 服务器失败：{err}"),
                }),
            }
        }
        BridgeCommand::McpToggle {
            host_id,
            params,
            list_project_id,
        } => {
            let res: Result<McpToggleResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::MCP_TOGGLE, Some(&params)).await;
            match res {
                Ok(_) => {
                    let list = dispatch_typed::<_, McpListResult>(
                        ctx,
                        &host_id,
                        shared::MCP_LIST,
                        Some(&McpListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::McpListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("切换 MCP 状态失败: {err}"))),
            }
        }
        BridgeCommand::McpDelete {
            host_id,
            id,
            list_project_id,
        } => {
            let res: Result<McpDeleteResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::MCP_DELETE,
                Some(&McpDeleteParams { id }),
            )
            .await;
            match res {
                Ok(_) => {
                    ctx.emitter
                        .send(BridgeEvent::Toast("已删除托管 MCP 服务器".into()));
                    let list = dispatch_typed::<_, McpListResult>(
                        ctx,
                        &host_id,
                        shared::MCP_LIST,
                        Some(&McpListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::McpListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除 MCP 服务器失败: {err}"))),
            }
        }
        BridgeCommand::McpProbe {
            request_id,
            host_id,
            id,
            project_id,
        } => spawn_mcp_probe(ctx, request_id, host_id, id, project_id),
        BridgeCommand::McpImport {
            host_id,
            request_id,
            params,
            list_project_id,
        } => {
            let res: Result<McpImportResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::MCP_IMPORT, Some(&params)).await;
            match res {
                Ok(imp) => {
                    ctx.emitter.send(BridgeEvent::McpImported {
                        host_id: host_id.clone(),
                        request_id,
                        imported_ids: imp.imported.into_iter().map(|s| s.id).collect(),
                        skipped: imp.skipped.len(),
                    });
                    let list = dispatch_typed::<_, McpListResult>(
                        ctx,
                        &host_id,
                        shared::MCP_LIST,
                        Some(&McpListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::McpListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => {
                    let error = format!("导入 MCP 配置失败：{err}");
                    if let Some(request_id) = request_id {
                        ctx.emitter.send(BridgeEvent::McpSaveFailed {
                            host_id,
                            request_id,
                            probe_id: None,
                            error,
                        });
                    } else {
                        ctx.emitter.send(BridgeEvent::Error(error));
                    }
                }
            }
        }
        BridgeCommand::SkillList {
            host_id,
            project_id,
            for_composer,
        } => {
            let result: Result<SkillListResult, String> = dispatch_typed(
                ctx,
                &host_id,
                shared::SKILL_LIST,
                Some(&SkillListParams {
                    project_id: project_id.clone(),
                }),
            )
            .await;
            ctx.emitter.send(BridgeEvent::SkillListLoaded {
                host_id,
                project_id,
                for_composer,
                result,
            });
        }
        BridgeCommand::SkillRead {
            host_id,
            id,
            project_id,
        } => {
            let result: Result<SkillDetail, String> = dispatch_typed::<_, SkillReadResult>(
                ctx,
                &host_id,
                desktop_only::SKILL_READ,
                Some(&SkillReadParams { id, project_id }),
            )
            .await
            .map(|r| r.skill);
            ctx.emitter
                .send(BridgeEvent::SkillReadLoaded { host_id, result });
        }
        BridgeCommand::SkillUpsert {
            host_id,
            params,
            list_project_id,
        } => {
            let res: Result<SkillUpsertResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SKILL_UPSERT, Some(&params)).await;
            match res {
                Ok(saved) => {
                    ctx.emitter.send(BridgeEvent::SkillSaved {
                        host_id: host_id.clone(),
                        skill: saved.skill,
                    });
                    let list = dispatch_typed::<_, SkillListResult>(
                        ctx,
                        &host_id,
                        shared::SKILL_LIST,
                        Some(&SkillListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::SkillListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("保存 Skill 失败: {err}"))),
            }
        }
        BridgeCommand::SkillToggle {
            host_id,
            params,
            list_project_id,
        } => {
            let res: Result<SkillToggleResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SKILL_TOGGLE, Some(&params)).await;
            match res {
                Ok(_) => {
                    let list = dispatch_typed::<_, SkillListResult>(
                        ctx,
                        &host_id,
                        shared::SKILL_LIST,
                        Some(&SkillListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::SkillListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("切换 Skill 状态失败: {err}"))),
            }
        }
        BridgeCommand::SkillDelete {
            host_id,
            params,
            list_project_id,
        } => {
            let res: Result<SkillDeleteResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SKILL_DELETE, Some(&params)).await;
            match res {
                Ok(_) => {
                    ctx.emitter
                        .send(BridgeEvent::Toast("已删除托管 Skill".into()));
                    let list = dispatch_typed::<_, SkillListResult>(
                        ctx,
                        &host_id,
                        shared::SKILL_LIST,
                        Some(&SkillListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::SkillListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除 Skill 失败: {err}"))),
            }
        }
        BridgeCommand::SkillImport {
            host_id,
            params,
            list_project_id,
        } => {
            let res: Result<SkillImportResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SKILL_IMPORT, Some(&params)).await;
            match res {
                Ok(imp) => {
                    ctx.emitter.send(BridgeEvent::Toast(format!(
                        "已导入 Skill「{}」",
                        imp.skill.name
                    )));
                    let list = dispatch_typed::<_, SkillListResult>(
                        ctx,
                        &host_id,
                        shared::SKILL_LIST,
                        Some(&SkillListParams {
                            project_id: list_project_id.clone(),
                        }),
                    )
                    .await;
                    ctx.emitter.send(BridgeEvent::SkillListLoaded {
                        host_id,
                        project_id: list_project_id,
                        for_composer: false,
                        result: list,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("导入 Skill 失败: {err}"))),
            }
        }
        BridgeCommand::PickSkillImportFolder => {
            let emitter = ctx.emitter.clone();
            drop(tokio::task::spawn_blocking(move || {
                if let Some(path) = pick_native_folder_with_prompt("选择要导入的 Skill 文件夹")
                {
                    emitter.send(BridgeEvent::SkillImportFolderPicked(
                        path.to_string_lossy().into_owned(),
                    ));
                }
            }));
        }
        BridgeCommand::SubagentList { host_id } => {
            let res: Result<SubagentListResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SUBAGENT_LIST, None::<&Value>).await;
            if let Ok(list) = res {
                ctx.emitter.send(BridgeEvent::SubagentsLoaded {
                    host_id,
                    profiles: list.profiles,
                });
            }
        }
        BridgeCommand::SubagentUpsert { host_id, params } => {
            let res: Result<SubagentUpsertResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SUBAGENT_UPSERT, Some(&params)).await;
            match res {
                Ok(saved) => {
                    ctx.emitter.send(BridgeEvent::SubagentSaved {
                        profile: saved.profile,
                    });
                    if let Ok(list) = dispatch_typed::<Value, SubagentListResult>(
                        ctx,
                        &host_id,
                        desktop_only::SUBAGENT_LIST,
                        None,
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::SubagentsLoaded {
                            host_id,
                            profiles: list.profiles,
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("保存子代理配置失败: {err}"))),
            }
        }
        BridgeCommand::SubagentDelete { host_id, params } => {
            let id = params.id.clone();
            let res: Result<SubagentDeleteResult, String> =
                dispatch_typed(ctx, &host_id, desktop_only::SUBAGENT_DELETE, Some(&params)).await;
            match res {
                Ok(deleted) => {
                    let is_builtin_reset = id.starts_with("builtin:")
                        || matches!(id.as_str(), "explore" | "reviewer" | "general");
                    ctx.emitter.send(BridgeEvent::SubagentDeleted {
                        reset_to_default: is_builtin_reset,
                    });
                    ctx.emitter.send(BridgeEvent::SubagentsLoaded {
                        host_id,
                        profiles: deleted.profiles,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除子代理配置失败: {err}"))),
            }
        }
        BridgeCommand::HostSetName { host_id, host_name } => {
            let res: Result<HostSetNameResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::HOST_SET_NAME,
                Some(&HostSetNameParams { host_name }),
            )
            .await;
            match res {
                Ok(updated) => {
                    ctx.emitter.send(BridgeEvent::HostNameUpdated {
                        host_id,
                        host_name: updated.host_name,
                    });
                    ctx.emitter
                        .send(BridgeEvent::Toast("主机名称已保存".into()));
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("修改主机名失败: {err}"))),
            }
        }
        BridgeCommand::RelayTestAndSave {
            host_id,
            relay_url,
            relay_token,
        } => {
            let res: Result<RelayTestAndSaveResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::RELAY_TEST_AND_SAVE,
                Some(&RelayTestAndSaveParams {
                    relay_url,
                    relay_token,
                }),
            )
            .await;
            match res {
                Ok(saved) => {
                    let view = dispatch_typed::<Value, RelayViewResult>(
                        ctx,
                        &host_id,
                        desktop_only::RELAY_VIEW,
                        None,
                    )
                    .await
                    .unwrap_or(RelayViewResult {
                        configured: true,
                        relay_url: Some(saved.relay_url),
                        relay_revision: Some(saved.relay_revision),
                        connected: true,
                    });
                    ctx.emitter.send(BridgeEvent::RelayUpdated {
                        host_id: host_id.clone(),
                        view,
                        toast: Some("中继连接测试通过并已保存".into()),
                    });
                    if let Ok(status) = dispatch_typed::<Value, HostStatusResult>(
                        ctx,
                        &host_id,
                        shared::HOST_STATUS,
                        None,
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::HostStatusLoaded {
                            host_id,
                            status: HostM3Status::from_status_result(&status),
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("中继测试失败: {err}"))),
            }
        }
        BridgeCommand::RelayClear { host_id } => {
            let res: Result<RelayClearResult, String> =
                dispatch_typed::<Value, _>(ctx, &host_id, desktop_only::RELAY_CLEAR, None).await;
            match res {
                Ok(_) => {
                    let view = dispatch_typed::<Value, RelayViewResult>(
                        ctx,
                        &host_id,
                        desktop_only::RELAY_VIEW,
                        None,
                    )
                    .await
                    .unwrap_or(RelayViewResult {
                        configured: false,
                        relay_url: None,
                        relay_revision: None,
                        connected: false,
                    });
                    ctx.emitter.send(BridgeEvent::RelayUpdated {
                        host_id: host_id.clone(),
                        view,
                        toast: Some("已清除中继配置".into()),
                    });
                    if let Ok(status) = dispatch_typed::<Value, HostStatusResult>(
                        ctx,
                        &host_id,
                        shared::HOST_STATUS,
                        None,
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::HostStatusLoaded {
                            host_id,
                            status: HostM3Status::from_status_result(&status),
                        });
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("清除中继失败: {err}"))),
            }
        }
        BridgeCommand::PairingStart {
            host_id,
            role,
            request_id,
        } => {
            let res: Result<PairingStartResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::PAIRING_START,
                Some(&PairingStartParams {
                    role,
                    ttl_seconds: Some(180),
                }),
            )
            .await;
            match res {
                Ok(started) => {
                    let view = dispatch_typed::<Value, PairingViewResult>(
                        ctx,
                        &host_id,
                        desktop_only::PAIRING_VIEW,
                        None,
                    )
                    .await
                    .ok();
                    ctx.emitter.send(BridgeEvent::PairingStarted {
                        request_id,
                        host_id,
                        started,
                        view,
                    });
                }
                Err(err) => ctx.emitter.send(BridgeEvent::PairingStartFailed {
                    request_id,
                    error: err,
                }),
            }
        }
        BridgeCommand::PairingView {
            host_id,
            session_id,
        } => {
            if let Ok(view) = dispatch_typed::<Value, PairingViewResult>(
                ctx,
                &host_id,
                desktop_only::PAIRING_VIEW,
                None,
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::PairingViewUpdated {
                    host_id,
                    session_id,
                    view,
                });
            }
        }
        BridgeCommand::PairingConfirm {
            host_id,
            session_id,
            verification_code,
        } => {
            let res: Result<PairingConfirmResult, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::PAIRING_CONFIRM,
                Some(&PairingConfirmParams {
                    session_id: Some(session_id.clone()),
                    verification_code,
                }),
            )
            .await;
            match res {
                Ok(result) => {
                    let devices = dispatch_typed::<Value, DevicesListResult>(
                        ctx,
                        &host_id,
                        desktop_only::DEVICES_LIST,
                        None,
                    )
                    .await
                    .ok()
                    .map(|d| d.devices);
                    ctx.emitter.send(BridgeEvent::PairingConfirmed {
                        session_id,
                        host_id,
                        result,
                        devices,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("确认配对失败: {err}"))),
            }
        }
        BridgeCommand::PairingCancel {
            host_id,
            session_id,
        } => {
            if let Err(error) = dispatch_typed::<_, Value>(
                ctx,
                &host_id,
                desktop_only::PAIRING_CANCEL,
                Some(&PairingCancelParams {
                    session_id: Some(session_id),
                }),
            )
            .await
            {
                tracing::debug!(%error, "pairing invitation already ended or unavailable");
            }
        }
        BridgeCommand::DeviceRevoke { host_id, device_id } => {
            let res: Result<Value, String> = dispatch_typed(
                ctx,
                &host_id,
                desktop_only::DEVICES_REVOKE,
                Some(&DevicesRevokeParams { device_id }),
            )
            .await;
            match res {
                Ok(_) => {
                    if let Ok(list) = dispatch_typed::<Value, DevicesListResult>(
                        ctx,
                        &host_id,
                        desktop_only::DEVICES_LIST,
                        None,
                    )
                    .await
                    {
                        ctx.emitter.send(BridgeEvent::DevicesUpdated {
                            host_id,
                            devices: list.devices,
                        });
                    }
                    ctx.emitter
                        .send(BridgeEvent::Toast("已吊销配对设备".into()));
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("吊销设备失败: {err}"))),
            }
        }
        BridgeCommand::PairRemoteHost {
            payload_input,
            display_name,
            allow_loopback,
        } => {
            let payload = match DesktopPairPayload::from_uri_or_json(&payload_input) {
                Ok(p) => p,
                Err(err) => {
                    ctx.emitter.send(BridgeEvent::RemotePairingFailed(format!(
                        "配对凭据格式无效: {err}"
                    )));
                    return;
                }
            };
            let Some(priv_key) = ctx.client_private_key.clone() else {
                ctx.emitter.send(BridgeEvent::RemotePairingFailed(
                    "本机客户端密钥未初始化".into(),
                ));
                return;
            };
            let device_name = sysinfo::System::host_name()
                .ok()
                .map(|s| s.trim().trim_end_matches(".local").to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Pigcode Desktop".into());
            let allow_loopback = allow_loopback || ctx.allow_insecure_loopback;
            let custom_name = display_name
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let emitter = ctx.emitter.clone();
            let internal_tx = ctx.cmd_tx.clone();
            drop(tokio::spawn(async move {
                let cb_emitter = emitter.clone();
                match RemoteRpcSession::pair_desktop(
                    &priv_key,
                    &device_name,
                    &payload,
                    allow_loopback,
                    move |update| match update {
                        RemotePairingUpdate::AwaitingApproval {
                            host_name,
                            verification_code,
                            ..
                        } => {
                            cb_emitter.send(BridgeEvent::RemotePairingAwaitingApproval {
                                host_name,
                                verification_code,
                            });
                        }
                    },
                )
                .await
                {
                    Ok((mut creds, session)) => {
                        if let Some(name) = custom_name {
                            creds.host_name = name;
                        }
                        drop(internal_tx.send(InternalMsg::RemoteConnected {
                            creds,
                            session: Box::new(session),
                        }));
                    }
                    Err(err) => {
                        emitter.send(BridgeEvent::RemotePairingFailed(err.to_string()));
                    }
                }
            }));
        }
        BridgeCommand::ReconnectRemoteHost { host_id } => {
            let Some(creds) = ctx.remote_creds.get(&host_id).cloned() else {
                ctx.emitter
                    .send(BridgeEvent::Error("未找到该远程主机的已保存凭据".into()));
                return;
            };
            let Some(priv_key) = ctx.client_private_key.clone() else {
                return;
            };
            spawn_remote_reconnect(
                priv_key,
                creds,
                ctx.allow_insecure_loopback,
                ctx.cmd_tx.clone(),
                ctx.emitter.clone(),
            );
        }
        BridgeCommand::RemoveRemoteHost { host_id } => {
            if let Some(session) = ctx.remote_sessions.remove(&host_id) {
                session.close();
            }
            let _ = ctx.remote_creds.remove(&host_id);
            save_remote_hosts(&ctx.settings_store, &ctx.remote_creds);
            ctx.emitter.send(BridgeEvent::RemoteHostRemoved(host_id));
        }
        BridgeCommand::SaveUiPrefs(prefs) => {
            if let Err(err) = ctx
                .settings_store
                .update(|doc| doc.set_typed(KEY_DESKTOP_UI_PREFS, prefs.as_ref()))
            {
                debug!(error = %err, "failed to persist desktop UI prefs");
            }
        }
        BridgeCommand::SaveOfflineSnapshot(snap) => {
            write_offline_snapshot(&ctx.profile_dir, &snap);
        }
        BridgeCommand::RefreshWorkspaceGit { root, request_id } => {
            spawn_workspace_git_refresh(ctx, root, request_id, None);
        }
        BridgeCommand::GitSwitchBranch {
            root,
            request_id,
            branch,
            create,
        } => {
            spawn_workspace_git_refresh(ctx, root, request_id, Some((branch, create)));
        }
        BridgeCommand::RefreshHostStatus { host_id } => {
            if let Ok(status) =
                dispatch_typed::<Value, HostStatusResult>(ctx, &host_id, shared::HOST_STATUS, None)
                    .await
            {
                ctx.emitter.send(BridgeEvent::HostStatusLoaded {
                    host_id: host_id.clone(),
                    status: HostM3Status::from_status_result(&status),
                });
            }
            if let Ok(list) = dispatch_typed::<Value, DevicesListResult>(
                ctx,
                &host_id,
                desktop_only::DEVICES_LIST,
                None,
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::DevicesUpdated {
                    host_id,
                    devices: list.devices,
                });
            }
        }
        BridgeCommand::CheckAppUpdate {
            silent,
            url_override,
        } => {
            let emitter = ctx.emitter.clone();
            let source = match url_override {
                Some(url) if !url.trim().is_empty() => UpdateCheckSource {
                    url: url.trim().to_owned(),
                    allow_loopback_http: true,
                },
                _ => UpdateCheckSource::from_env_or_default(),
            };
            drop(tokio::spawn(async move {
                let result = app_update::check_for_updates(
                    &source,
                    CURRENT_APP_VERSION,
                    current_target_triple(),
                )
                .await;
                emitter.send(BridgeEvent::AppUpdateChecked { silent, result });
            }));
        }
        BridgeCommand::DownloadAppUpdate {
            asset,
            allow_loopback_http,
        } => {
            let emitter = ctx.emitter.clone();
            let profile_dir = ctx.profile_dir.clone();
            drop(tokio::spawn(async move {
                let progress_emitter = emitter.clone();
                let result = app_update::download_and_verify_update(
                    &profile_dir,
                    &asset,
                    allow_loopback_http,
                    move |downloaded_bytes, total_bytes| {
                        progress_emitter.send(BridgeEvent::AppUpdateDownloadProgress {
                            downloaded_bytes,
                            total_bytes,
                        });
                    },
                )
                .await;
                emitter.send(BridgeEvent::AppUpdateDownloaded { result });
            }));
        }
        cmd @ (BridgeCommand::BotList { .. }
        | BridgeCommand::BotGet { .. }
        | BridgeCommand::BotCreate { .. }
        | BridgeCommand::BotUpdate { .. }
        | BridgeCommand::BotDelete { .. }
        | BridgeCommand::BotSoulRead { .. }
        | BridgeCommand::BotSoulWrite { .. }
        | BridgeCommand::BotMemoryRead { .. }
        | BridgeCommand::BotMemoryWrite { .. }
        | BridgeCommand::BotTaskList { .. }
        | BridgeCommand::BotTaskCreate { .. }
        | BridgeCommand::BotTaskRename { .. }
        | BridgeCommand::BotWorkspaceGet { .. }
        | BridgeCommand::BotTerminalOpen { .. }
        | BridgeCommand::BotTaskArchive { .. }
        | BridgeCommand::BotItemList { .. }
        | BridgeCommand::BotItemAnswer { .. }
        | BridgeCommand::BotItemSnooze { .. }
        | BridgeCommand::BotRoutineList { .. }
        | BridgeCommand::BotRoutineUpsert { .. }
        | BridgeCommand::HomeScheduleSave { .. }
        | BridgeCommand::BotRoutineToggle { .. }
        | BridgeCommand::BotRoutineRunNow { .. }
        | BridgeCommand::BotRoutineDelete { .. }
        | BridgeCommand::BotEstopSet { .. }
        | BridgeCommand::BotLearningList { .. }
        | BridgeCommand::BotLearningReview { .. }
        | BridgeCommand::BotLearningDecide { .. }
        | BridgeCommand::BotLearningClearGuards { .. }
        | BridgeCommand::BotSkillList { .. }
        | BridgeCommand::BotSkillDelete { .. }
        | BridgeCommand::BotConnectorList { .. }
        | BridgeCommand::BotConnectorUpsert { .. }
        | BridgeCommand::BotConnectorDelete { .. }
        | BridgeCommand::BotConnectorTest { .. }
        | BridgeCommand::BotConnectorEvents { .. }
        | BridgeCommand::BotConnectorPairingList { .. }
        | BridgeCommand::BotConnectorPairingResolve { .. }
        | BridgeCommand::BotChannelList { .. }
        | BridgeCommand::BotChannelCreate { .. }
        | BridgeCommand::BotChannelUpdate { .. }
        | BridgeCommand::BotChannelDelete { .. }
        | BridgeCommand::BotChannelMessages { .. }
        | BridgeCommand::BotChannelSend { .. }
        | BridgeCommand::BotChannelRetry { .. }
        | BridgeCommand::HostDesktopActivity { .. }) => {
            crate::bots_bridge::dispatch_bot_command(ctx, cmd);
        }
        BridgeCommand::Shutdown => {}
    }
}

async fn upload_images_to_host(
    ctx: &BridgeContext,
    host_id: &HostId,
    thread_id: Option<ThreadId>,
    images: Vec<UploadImagePayload>,
) -> Result<Vec<AttachmentId>, String> {
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::with_capacity(images.len());
    let mut uploaded = Vec::with_capacity(images.len());
    for img in images {
        let params = AttachmentUploadParams {
            data_base64: BASE64_STANDARD.encode(&img.bytes),
            file_name: Some(img.file_name.clone()),
            mime_type: Some(img.mime_type.clone()),
            thread_id: thread_id.clone(),
        };
        let res: AttachmentUploadResult =
            dispatch_typed(ctx, host_id, shared::ATTACHMENT_UPLOAD, Some(&params)).await?;
        let id = res.attachment.id;
        ids.push(id.clone());
        uploaded.push((id, img));
    }
    ctx.emitter
        .send(BridgeEvent::AttachmentsUploaded { uploaded });
    Ok(ids)
}

#[derive(Debug)]
pub(crate) struct BridgeRpcError(String);

impl fmt::Display for BridgeRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<serde_json::Error> for BridgeRpcError {
    fn from(err: serde_json::Error) -> Self {
        Self(err.to_string())
    }
}

#[derive(Clone)]
pub(crate) enum RpcTarget {
    Local(Arc<RoleRpcDispatcher>),
    Remote(RemoteRpcSession),
}

impl HostRpcCaller for RpcTarget {
    type Error = BridgeRpcError;

    fn call_json_rpc<'a>(
        &'a self,
        method: &'a str,
        params: Option<Value>,
    ) -> ClientRpcFuture<'a, Result<Value, Self::Error>> {
        Box::pin(async move {
            match self {
                Self::Local(rpc) => {
                    let req = RpcRequest::new(
                        format!("local-{}", Uuid::new_v4().simple()),
                        method.to_owned(),
                        params,
                    );
                    match rpc.dispatch_local(req).await {
                        RpcMessage::Success(ok) => Ok(ok.result),
                        RpcMessage::Failure(fail) => Err(BridgeRpcError(fail.error.message)),
                        _ => Err(BridgeRpcError("unexpected JSON-RPC reply".into())),
                    }
                }
                Self::Remote(remote) => remote
                    .call_raw(method, params)
                    .await
                    .map_err(|e| BridgeRpcError(e.to_string())),
            }
        })
    }
}

impl RpcTarget {
    pub(crate) async fn call_typed<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, String> {
        let params_val = match params {
            Some(p) => Some(serde_json::to_value(p).map_err(|e| e.to_string())?),
            None => None,
        };
        match self {
            Self::Local(rpc) => {
                let req = RpcRequest::new(
                    format!("local-{}", Uuid::new_v4().simple()),
                    method.to_owned(),
                    params_val,
                );
                match rpc.dispatch_local(req).await {
                    RpcMessage::Success(ok) => {
                        serde_json::from_value(ok.result).map_err(|e| e.to_string())
                    }
                    RpcMessage::Failure(fail) => Err(fail.error.message),
                    _ => Err("unexpected JSON-RPC reply".into()),
                }
            }
            Self::Remote(remote) => {
                let raw = remote
                    .call_raw(method, params_val)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::from_value(raw).map_err(|e| e.to_string())
            }
        }
    }
}

pub(crate) fn resolve_rpc_target(
    ctx: &BridgeContext,
    host_id: &HostId,
) -> Result<RpcTarget, String> {
    if host_id == &ctx.local_host_id {
        Ok(RpcTarget::Local(ctx.local_rpc.clone()))
    } else if let Some(remote) = ctx.remote_sessions.get(host_id) {
        Ok(RpcTarget::Remote(remote.clone()))
    } else {
        Err("远程主机当前离线（仅只读缓存可用）".into())
    }
}

async fn dispatch_typed<P: Serialize, R: serde::de::DeserializeOwned>(
    ctx: &BridgeContext,
    host_id: &HostId,
    method: &str,
    params: Option<&P>,
) -> Result<R, String> {
    resolve_rpc_target(ctx, host_id)?
        .call_typed(method, params)
        .await
}

async fn local_call<P: Serialize, R: serde::de::DeserializeOwned>(
    rpc: &RoleRpcDispatcher,
    method: &str,
    params: Option<&P>,
) -> Result<R, String> {
    let val = match params {
        Some(p) => Some(serde_json::to_value(p).map_err(|e| e.to_string())?),
        None => None,
    };
    let req = RpcRequest::new(
        format!("hydrate-{}", Uuid::new_v4().simple()),
        method.to_owned(),
        val,
    );
    match rpc.dispatch_local(req).await {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).map_err(|e| e.to_string()),
        RpcMessage::Failure(fail) => Err(fail.error.message),
        _ => Err("unexpected JSON-RPC reply".into()),
    }
}

async fn hydrate_local_host(
    rpc: &RoleRpcDispatcher,
    host_id: &HostId,
) -> Result<HostHydrationPayload, String> {
    let started_at = std::time::Instant::now();
    let (
        status_res,
        projects_res,
        threads_res,
        draft_res,
        agent_defaults_res,
        relay_view_res,
        pairing_view_res,
        devices_res,
        bots_res,
        bot_items_res,
        bot_channels_res,
        bot_pairings_res,
    ) = tokio::join!(
        local_call::<Value, HostStatusResult>(rpc, shared::HOST_STATUS, None),
        local_call::<Value, ProjectListResult>(rpc, shared::PROJECT_LIST, None),
        local_call::<_, ThreadListResult>(
            rpc,
            shared::THREAD_LIST,
            Some(&ThreadListParams {
                project_id: None,
                include_archived: Some(true),
                cursor: None,
                limit: Some(200),
            }),
        ),
        local_call::<Value, ThreadDraftOptionsResult>(rpc, shared::THREAD_DRAFT_OPTIONS, None),
        local_call::<Value, AgentDefaultsGetResult>(rpc, desktop_only::AGENT_DEFAULTS_GET, None),
        local_call::<Value, RelayViewResult>(rpc, desktop_only::RELAY_VIEW, None),
        local_call::<Value, PairingViewResult>(rpc, desktop_only::PAIRING_VIEW, None),
        local_call::<Value, DevicesListResult>(rpc, desktop_only::DEVICES_LIST, None),
        local_call::<_, BotListResult>(
            rpc,
            shared::BOT_LIST,
            Some(&BotListParams {
                include_archived: false,
            }),
        ),
        local_call::<_, pigcode_protocol::BotItemListResult>(
            rpc,
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: None,
                only_needs_you: false,
                include_closed: true,
            }),
        ),
        local_call::<_, pigcode_protocol::BotChannelListResult>(
            rpc,
            shared::BOT_CHANNEL_LIST,
            Some(&BotChannelListParams {}),
        ),
        local_call::<_, BotConnectorPairingListResult>(
            rpc,
            shared::BOT_CONNECTOR_PAIRING_LIST,
            Some(&BotConnectorPairingListParams {
                bot_id: None,
                connector_id: None,
                only_pending: true,
            }),
        ),
    );

    let status = status_res.map_err(|e| format!("stage {}: {e}", shared::HOST_STATUS))?;
    let projects = projects_res.map_err(|e| format!("stage {}: {e}", shared::PROJECT_LIST))?;
    let threads = threads_res.map_err(|e| format!("stage {}: {e}", shared::THREAD_LIST))?;
    let draft = draft_res.unwrap_or(ThreadDraftOptionsResult {
        instances: Vec::new(),
        default_instance_id: None,
        default_model_id: None,
        fallback_notice: None,
    });
    let agent_defaults = agent_defaults_res.map(|r| r.defaults).unwrap_or_default();
    let relay_view = relay_view_res.ok();
    let pairing_view = pairing_view_res.ok();
    let devices = devices_res.map(|d| d.devices).unwrap_or_default();
    let bots = bots_res.ok();
    let bot_items = bot_items_res.map(|r| r.items).ok();
    let bot_channels = bot_channels_res.map(|r| r.channels).ok();
    let bot_pairings = bot_pairings_res.map(|r| r.requests).ok();
    let rpc_elapsed = started_at.elapsed();
    if rpc_elapsed >= std::time::Duration::from_secs(2) {
        warn!(
            elapsed_ms = rpc_elapsed.as_millis() as u64,
            agent_count = draft.instances.len(),
            project_count = projects.projects.len(),
            "local host hydration RPC batch completed slowly"
        );
    }

    let host_status = HostM3Status::from_status_result(&status);
    let summary = HostSummary {
        id: host_id.clone(),
        name: status.host_name.clone(),
        is_local: true,
        protocol_version: status.protocol_version,
    };
    let slot = HostSlot {
        summary,
        online: true,
        channel: HostChannel::LocalKernel,
        runtime: status.runtime,
        active_runs: status.active_runs,
        pending_requests: status.pending_requests,
        agents: draft.instances.clone(),
        default_instance_id: draft.default_instance_id.clone(),
        relay_view: relay_view.clone(),
        pairing_view: pairing_view.clone(),
        devices: devices.clone(),
        last_error: None,
    };

    let mut worktrees = HashMap::new();
    let mut project_git_info = HashMap::new();
    for proj in &projects.projects {
        let wts = local_call::<_, WorktreeListResult>(
            rpc,
            desktop_only::WORKTREE_LIST,
            Some(&WorktreeListParams {
                project_id: proj.id.clone(),
            }),
        )
        .await
        .map(|r| r.worktrees)
        .unwrap_or_default();
        let has_wts = !wts.is_empty();
        worktrees.insert(proj.id.clone(), wts);
        let (is_git, branch) = if let Some(root) = proj.root_path.clone() {
            tokio::time::timeout(
                std::time::Duration::from_secs(3),
                tokio::task::spawn_blocking(move || {
                    let (is_git, branch, _) = inspect_local_git(Path::new(&root));
                    (is_git, branch)
                }),
            )
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or((false, None))
        } else {
            (false, None)
        };
        project_git_info.insert(proj.id.clone(), (is_git || has_wts, branch));
    }

    Ok(HostHydrationPayload {
        slot,
        projects: projects.projects,
        threads: threads.threads,
        worktrees,
        project_git_info,
        agents: draft.instances,
        default_instance_id: draft.default_instance_id,
        default_model_id: draft.default_model_id,
        fallback_notice: draft.fallback_notice,
        agent_defaults,
        relay_view,
        pairing_view,
        devices,
        host_status,
        bots,
        bot_items,
        bot_channels,
        bot_pairings,
    })
}

async fn hydrate_remote_host(session: &RemoteRpcSession) -> Result<HostHydrationPayload, String> {
    let welcome = session.welcome();
    let status: HostStatusResult = session
        .call_typed::<Value, _>(shared::HOST_STATUS, None)
        .await
        .map_err(|e| e.to_string())?;
    let projects: ProjectListResult = session
        .call_typed::<Value, _>(shared::PROJECT_LIST, None)
        .await
        .map_err(|e| e.to_string())?;
    let threads: ThreadListResult = session
        .call_typed(
            shared::THREAD_LIST,
            Some(&ThreadListParams {
                project_id: None,
                include_archived: Some(true),
                cursor: None,
                limit: Some(200),
            }),
        )
        .await
        .map_err(|e| e.to_string())?;
    let draft: ThreadDraftOptionsResult = session
        .call_typed::<Value, _>(shared::THREAD_DRAFT_OPTIONS, None)
        .await
        .unwrap_or(ThreadDraftOptionsResult {
            instances: Vec::new(),
            default_instance_id: None,
            default_model_id: None,
            fallback_notice: None,
        });
    let agent_defaults = session
        .agent_defaults_get()
        .await
        .map(|r| r.defaults)
        .unwrap_or_default();
    let relay_view = session
        .call_typed::<Value, RelayViewResult>(desktop_only::RELAY_VIEW, None)
        .await
        .ok();
    let pairing_view = session
        .call_typed::<Value, PairingViewResult>(desktop_only::PAIRING_VIEW, None)
        .await
        .ok();
    let devices = session
        .call_typed::<Value, DevicesListResult>(desktop_only::DEVICES_LIST, None)
        .await
        .map(|d| d.devices)
        .unwrap_or_default();
    let bots = session
        .bot_list(&BotListParams {
            include_archived: false,
        })
        .await
        .ok();
    let bot_items = session
        .bot_item_list(&BotItemListParams {
            bot_id: None,
            only_needs_you: false,
            include_closed: true,
        })
        .await
        .map(|r| r.items)
        .ok();
    let bot_channels = session
        .bot_channel_list(&BotChannelListParams {})
        .await
        .map(|r| r.channels)
        .ok();
    let bot_pairings = session
        .bot_connector_pairing_list(&BotConnectorPairingListParams {
            bot_id: None,
            connector_id: None,
            only_pending: true,
        })
        .await
        .map(|r| r.requests)
        .ok();

    let host_status = HostM3Status::from_status_result(&status);
    let channel = match welcome.channel {
        TransportChannel::Lan => HostChannel::LanDirect,
        TransportChannel::Relay => HostChannel::Relay,
    };
    let summary = HostSummary {
        id: welcome.host_id.clone(),
        name: status.host_name.clone(),
        is_local: false,
        protocol_version: PROTOCOL_VERSION,
    };
    let slot = HostSlot {
        summary,
        online: true,
        channel,
        runtime: status.runtime,
        active_runs: status.active_runs,
        pending_requests: status.pending_requests,
        agents: draft.instances.clone(),
        default_instance_id: draft.default_instance_id.clone(),
        relay_view: relay_view.clone(),
        pairing_view: pairing_view.clone(),
        devices: devices.clone(),
        last_error: None,
    };

    let mut worktrees = HashMap::new();
    let mut project_git_info = HashMap::new();
    for proj in &projects.projects {
        let wts = session
            .call_typed::<_, WorktreeListResult>(
                desktop_only::WORKTREE_LIST,
                Some(&WorktreeListParams {
                    project_id: proj.id.clone(),
                }),
            )
            .await
            .map(|r| r.worktrees)
            .unwrap_or_default();
        let has_wt_thread = threads
            .threads
            .iter()
            .any(|th| th.project_id == proj.id && th.worktree_id.is_some());
        if !wts.is_empty() || has_wt_thread {
            project_git_info.insert(proj.id.clone(), (true, None));
        }
        worktrees.insert(proj.id.clone(), wts);
    }

    Ok(HostHydrationPayload {
        slot,
        projects: projects.projects,
        threads: threads.threads,
        worktrees,
        project_git_info,
        agents: draft.instances,
        default_instance_id: draft.default_instance_id,
        default_model_id: draft.default_model_id,
        fallback_notice: draft.fallback_notice,
        agent_defaults,
        relay_view,
        pairing_view,
        devices,
        host_status,
        bots,
        bot_items,
        bot_channels,
        bot_pairings,
    })
}

fn spawn_agent_list_refresh(ctx: &BridgeContext, host_id: &HostId, notify_toast: bool) {
    if let Ok(target) = resolve_rpc_target(ctx, host_id) {
        let emitter = ctx.emitter.clone();
        let hid = host_id.clone();
        let gen_counter = ctx.agent_list_gen.for_host(host_id);
        let my_gen = gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
        drop(tokio::spawn(async move {
            match target
                .call_typed::<Value, AgentListResult>(desktop_only::AGENT_LIST, None)
                .await
            {
                Ok(list) => {
                    if gen_counter.load(Ordering::SeqCst) == my_gen {
                        emitter.send(BridgeEvent::AgentsUpdated {
                            host_id: hid,
                            instances: list.instances,
                        });
                        if notify_toast {
                            emitter.send(BridgeEvent::Toast("已刷新 Agent 检测结果".into()));
                        }
                    }
                }
                Err(err) if notify_toast => {
                    emitter.send(BridgeEvent::Error(format!("扫描 Agent 失败: {err}")));
                }
                Err(_) => {}
            }
        }));
    }
}

const fn agent_auth_phase_needs_poll(phase: AgentAuthPhase) -> bool {
    matches!(
        phase,
        AgentAuthPhase::Starting | AgentAuthPhase::AwaitingBrowser | AgentAuthPhase::Verifying
    )
}

fn spawn_agent_auth_poll(ctx: &mut BridgeContext, host_id: &HostId, session_id: String) {
    let Ok(target) = resolve_rpc_target(ctx, host_id) else {
        return;
    };
    if let Some(prev) = ctx.oauth_poll_tasks.remove(&session_id) {
        prev.abort();
    }
    ctx.oauth_poll_tasks
        .retain(|_, handle| !handle.is_finished());
    let emitter = ctx.emitter.clone();
    let hid = host_id.clone();
    let sid = session_id.clone();
    let gen_counter = ctx.agent_list_gen.for_host(host_id);
    let handle = tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
            let poll_res = target
                .call_typed::<_, AgentAuthStatusResult>(
                    desktop_only::AGENT_AUTH_STATUS,
                    Some(&AgentAuthStatusParams {
                        login_session_id: sid.clone(),
                    }),
                )
                .await;
            match poll_res {
                Ok(st) => {
                    let keep_polling = agent_auth_phase_needs_poll(st.phase);
                    let ok_done = st.phase == AgentAuthPhase::Succeeded;
                    let inst_id = st.instance_id.clone();
                    emitter.send(BridgeEvent::AgentAuthUpdated {
                        host_id: hid.clone(),
                        instance_id: Some(inst_id),
                        login_session_id: Some(sid.clone()),
                        from_respond: false,
                        result: Ok(Box::new(st)),
                    });
                    if ok_done {
                        let my_gen = gen_counter.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Ok(agents) = target
                            .call_typed::<Value, AgentListResult>(desktop_only::AGENT_LIST, None)
                            .await
                            && gen_counter.load(Ordering::SeqCst) == my_gen
                        {
                            emitter.send(BridgeEvent::AgentsUpdated {
                                host_id: hid.clone(),
                                instances: agents.instances,
                            });
                        }
                    }
                    if !keep_polling {
                        break;
                    }
                }
                Err(err) => {
                    emitter.send(BridgeEvent::AgentAuthUpdated {
                        host_id: hid,
                        instance_id: None,
                        login_session_id: Some(sid),
                        from_respond: false,
                        result: Err(err),
                    });
                    break;
                }
            }
        }
    });
    ctx.oauth_poll_tasks.insert(session_id, handle);
}

/// Validates that `raw` is a strict `https://` URL safe to pass directly to OS URL openers
/// (allowing valid OAuth query delimiters such as `&`, `?`, `=`, `%` while rejecting whitespace,
/// control characters, quotes, backticks, angle brackets, and backslashes).
pub fn validate_external_https_url(raw: &str) -> Result<&str, String> {
    let url = raw.trim();
    let Some(rest) = url.strip_prefix("https://") else {
        return Err("登录链接不是有效的 https:// 地址".into());
    };
    if rest.is_empty()
        || rest.starts_with('/')
        || url.chars().any(|c| {
            c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`' | '\\')
        })
    {
        return Err("登录链接包含非法字符或格式无效".into());
    }
    Ok(url)
}

/// Validates that `raw` is a strict `https://` URL and opens it in the user's default system
/// browser without invoking a shell or blocking the UI thread.
pub fn open_external_https_url(raw: &str) -> Result<(), String> {
    let url = validate_external_https_url(raw)?;
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(url)
            .spawn()
            .map_err(|err| format!("无法打开系统浏览器: {err}"))?;
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map_err(|err| format!("无法打开系统浏览器: {err}"))?;
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn()
            .map_err(|err| format!("无法打开系统浏览器: {err}"))?;
    }
    Ok(())
}

fn spawn_remote_reconnect(
    priv_key: StaticPrivateKey,
    creds: RemoteHostCredentials,
    allow_insecure_loopback: bool,
    internal_tx: tokio_mpsc::UnboundedSender<InternalMsg>,
    emitter: UiEmitter,
) {
    drop(tokio::spawn(async move {
        match RemoteRpcSession::connect_desktop(&priv_key, &creds, allow_insecure_loopback).await {
            Ok(session) => {
                drop(internal_tx.send(InternalMsg::RemoteConnected {
                    creds,
                    session: Box::new(session),
                }));
            }
            Err(err) => {
                emitter.send(BridgeEvent::HostDisconnected {
                    host_id: creds.host_id,
                    reason: format!("重连失败: {err}"),
                });
            }
        }
    }));
}

fn spawn_remote_event_pump(
    host_id: HostId,
    session: RemoteRpcSession,
    emitter: UiEmitter,
    internal_tx: tokio_mpsc::UnboundedSender<InternalMsg>,
) {
    let mut events_rx = session.subscribe_events();
    let mut disconnected = session.disconnected_rx();
    drop(tokio::spawn(async move {
        loop {
            if *disconnected.borrow() {
                break;
            }
            tokio::select! {
                biased;
                _ = disconnected.changed() => {
                    if *disconnected.borrow() {
                        break;
                    }
                }
                res = events_rx.recv() => {
                    match res {
                        Ok(event) => emitter.send(BridgeEvent::HostEvent {
                            host_id: host_id.clone(),
                            event,
                        }),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
        drop(internal_tx.send(InternalMsg::RemoteDisconnected {
            host_id,
            reason: "连接已断开 · 只读缓存".into(),
        }));
    }));
}

fn load_or_create_desktop_client_key(
    settings_store: &SettingsStore,
    master_key: &MasterKey,
) -> Result<StaticPrivateKey, String> {
    if let Ok(outcome) = settings_store.load()
        && let Ok(Some(sealed)) = outcome.document.get_typed::<String>(KEY_DESKTOP_CLIENT_KEY)
        && let Ok(raw) = master_key.unseal_bytes(&sealed)
        && raw.len() == 32
    {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&raw);
        return Ok(StaticPrivateKey::from_bytes(arr));
    }

    let kp = StaticKeypair::generate().map_err(|e| e.to_string())?;
    let sealed = master_key
        .seal_bytes(kp.private.as_bytes())
        .map_err(|e| e.to_string())?;
    drop(settings_store.update(|doc| doc.set_typed(KEY_DESKTOP_CLIENT_KEY, &sealed)));
    Ok(kp.private)
}

fn load_saved_remote_hosts(settings_store: &SettingsStore) -> Vec<RemoteHostCredentials> {
    settings_store
        .load()
        .ok()
        .and_then(|o| {
            o.document
                .get_typed::<Vec<RemoteHostCredentials>>(KEY_DESKTOP_REMOTE_HOSTS)
                .ok()
                .flatten()
        })
        .unwrap_or_default()
}

fn save_remote_hosts(settings_store: &SettingsStore, map: &HashMap<HostId, RemoteHostCredentials>) {
    let mut list: Vec<RemoteHostCredentials> = map.values().cloned().collect();
    list.sort_by(|a, b| a.host_name.cmp(&b.host_name));
    drop(settings_store.update(|doc| doc.set_typed(KEY_DESKTOP_REMOTE_HOSTS, &list)));
}

fn read_offline_snapshot(profile_dir: &Path) -> Option<OfflineSnapshot> {
    let path = profile_dir.join(OFFLINE_CACHE_FILE_NAME);
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_offline_snapshot(profile_dir: &Path, snap: &OfflineSnapshot) {
    let path = profile_dir.join(OFFLINE_CACHE_FILE_NAME);
    if let Ok(bytes) = serde_json::to_vec(snap) {
        drop(std::fs::write(path, bytes));
    }
}

/// Opens a native OS folder selection dialog without blocking the Rune UI thread.
fn pick_native_folder() -> Option<PathBuf> {
    pick_native_folder_with_prompt("选择要添加到 Pigcode 的项目文件夹")
}

fn pick_native_folder_with_prompt(prompt: &str) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        let escaped = prompt.replace('"', "\\\"");
        let script = format!(r#"POSIX path of (choose folder with prompt "{escaped}")"#);
        let out = std::process::Command::new("osascript")
            .args(["-e", "tell current application to activate", "-e", &script])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let title_arg = format!("--title={prompt}");
        if let Ok(out) = std::process::Command::new("zenity")
            .args(["--file-selection", "--directory", &title_arg])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
        if let Ok(out) = std::process::Command::new("kdialog")
            .args(["--getexistingdirectory"])
            .output()
            && out.status.success()
        {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !s.is_empty() {
                return Some(PathBuf::from(s));
            }
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        let _ = prompt;
        let script = "Add-Type -AssemblyName System.Windows.Forms; $f = New-Object System.Windows.Forms.FolderBrowserDialog; if ($f.ShowDialog() -eq 'OK') { Write-Output $f.SelectedPath }";
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if s.is_empty() {
            None
        } else {
            Some(PathBuf::from(s))
        }
    }
}

/// Formats an ISO-8601 RFC3339 timestamp string into a concise Chinese relative label.
#[must_use]
pub fn format_relative_timestamp(iso: &str) -> String {
    let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return iso.to_owned();
    };
    let now = chrono::Utc::now();
    let delta = now.signed_duration_since(parsed.with_timezone(&chrono::Utc));
    if delta.num_seconds() < 90 {
        return "刚刚".into();
    }
    if delta.num_minutes() < 60 {
        return format!("{} 分钟前", delta.num_minutes());
    }
    let local_dt = parsed.with_timezone(&chrono::Local);
    let local_now = chrono::Local::now();
    if local_dt.date_naive() == local_now.date_naive() {
        return local_dt.format("%H:%M").to_string();
    }
    if (local_now.date_naive() - local_dt.date_naive()).num_days() == 1 {
        return "昨天".into();
    }
    if delta.num_days() < 7 {
        use chrono::Datelike;
        return match local_dt.weekday() {
            chrono::Weekday::Mon => "周一",
            chrono::Weekday::Tue => "周二",
            chrono::Weekday::Wed => "周三",
            chrono::Weekday::Thu => "周四",
            chrono::Weekday::Fri => "周五",
            chrono::Weekday::Sat => "周六",
            chrono::Weekday::Sun => "周日",
        }
        .into();
    }
    local_dt.format("%m-%d").to_string()
}

/// Resolves the current Git branch name for a local directory (best effort, non-panicking).
#[must_use]
pub fn detect_git_branch(dir: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if branch.is_empty() {
        None
    } else if branch == "HEAD" {
        // Detached HEAD: show short SHA matching legacy `游离 HEAD · <sha>`.
        let sha_out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "--short=7", "HEAD"])
            .output()
            .ok();
        let short_sha = sha_out
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty());
        Some(match short_sha {
            Some(sha) => format!("游离 HEAD · {sha}"),
            None => "游离 HEAD".into(),
        })
    } else {
        Some(branch)
    }
}

/// Refreshes draft and post-checkout views through the same off-UI path.
fn spawn_workspace_git_refresh(
    ctx: &mut BridgeContext,
    root: PathBuf,
    request_id: Uuid,
    checkout: Option<(String, bool)>,
) {
    // Reserve the position before spawning: scheduling tasks alone does not
    // guarantee that a subsequent read will observe the completed checkout.
    let emitter = ctx.emitter.clone();
    let (release, tail) = tokio::sync::oneshot::channel();
    ctx.workspace_git_tails.retain(|_, pending| {
        matches!(
            pending.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        )
    });
    let previous = ctx.workspace_git_tails.insert(root.clone(), tail);
    drop(tokio::spawn(async move {
        let _release = release;
        if let Some(previous) = previous {
            let _completion = previous.await;
        }
        let dir = root.clone();
        let inspected = tokio::task::spawn_blocking(move || {
            if let Some((branch, create)) = &checkout {
                switch_or_create_git_branch(&dir, branch, *create)?;
            }
            Ok::<_, String>((inspect_local_git(&dir), checkout))
        })
        .await;
        let ((is_git_repo, branch, branches), checkout) =
            match inspected.unwrap_or_else(|_| Err("无法检查工作区的 Git 状态".into())) {
                Ok(info) => info,
                Err(error) => {
                    emitter.send(BridgeEvent::WorkspaceGitFailed { request_id, error });
                    return;
                }
            };
        let diff = if is_git_repo {
            crate::workspace_fs::load_workspace_git_diff(&root).await
        } else {
            Ok(Default::default())
        };
        let checkout_notice = checkout.map(|(label, create)| {
            if create {
                format!("已创建并切换到分支「{label}」")
            } else {
                format!("已切换到分支「{label}」")
            }
        });
        emitter.send(BridgeEvent::WorkspaceGitLoaded {
            root,
            request_id,
            is_git_repo,
            branch,
            branches,
            diff,
            checkout_notice,
        });
    }));
}

/// Inspects whether `dir` is a Git repository, its active branch label, and local branches.
fn inspect_local_git(dir: &Path) -> (bool, Option<String>, Vec<String>) {
    let check = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--is-inside-work-tree"])
        .output();
    let is_git = check
        .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true");
    if !is_git {
        return (false, None, Vec::new());
    }
    let current = detect_git_branch(dir);
    let mut branches = Vec::new();
    if let Ok(out) = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["branch", "--format=%(refname:short)"])
        .output()
        && out.status.success()
    {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                branches.push(trimmed.to_owned());
            }
        }
    }
    if let Some(cur) = current.as_deref() {
        branches.sort_by(|a, b| (b == cur).cmp(&(a == cur)).then_with(|| a.cmp(b)));
    }
    (true, current, branches)
}

/// Validates a user-entered Git branch name and executes `git checkout` or `git checkout -b`.
fn switch_or_create_git_branch(dir: &Path, raw_branch: &str, create: bool) -> Result<(), String> {
    let branch = raw_branch.trim();
    if branch.is_empty()
        || branch.starts_with('-')
        || branch.contains("..")
        || branch.contains(char::is_whitespace)
        || branch.contains('\0')
    {
        return Err(format!("分支名不合法：{branch}"));
    }
    let mut cmd = std::process::Command::new("git");
    cmd.arg("-C").arg(dir).arg("checkout");
    if create {
        cmd.arg("-b").arg(branch);
    } else {
        cmd.arg(branch);
    }
    let out = cmd
        .output()
        .map_err(|err| format!("无法执行 git checkout：{err}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        Err(if stderr.is_empty() {
            format!("切换分支「{branch}」失败")
        } else {
            format!("切换分支失败：{stderr}")
        })
    }
}

mod agent_setup;
