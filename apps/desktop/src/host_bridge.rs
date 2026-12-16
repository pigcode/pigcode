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
use connections::InternalMsg;
use pigcode_client::{
    CapabilityRpcExt, ClientRpcFuture, HostChannel, HostRpcCaller, HostSlot, OfflineSnapshot,
    RemoteHostCredentials, RemotePairingUpdate, RemoteRpcSession,
};
use pigcode_host::crypto::MasterKey;
use pigcode_host::rpc::RoleRpcDispatcher;
use pigcode_host::settings::SettingsStore;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::kb::{
    KB_ASSET_MAX_CHUNK_BYTES, KbAssetReadChunkParams, KbAssetReadChunkResult, KbAssetSummary,
    KbBacklinkItem, KbBookmarkItem, KbBookmarksListParams, KbBookmarksListResult,
    KbBookmarksSetParams, KbBookmarksSetResult, KbConfigureParams, KbConfigureResult,
    KbConflictDetail, KbCreateParams, KbCreateResult, KbDailyOpenParams, KbDailyOpenResult,
    KbDataView, KbDistillCommitParams, KbDistillCommitResult, KbDistillDraft,
    KbDistillPreviewParams, KbDistillPreviewResult, KbGraphGlobalParams, KbGraphLocalParams,
    KbGraphResult, KbHistoryDiffParams, KbHistoryDiffResult, KbHistoryListParams,
    KbHistoryListResult, KbHistoryRestoreParams, KbHistoryRestoreResult, KbId,
    KbImportExternalParams, KbImportExternalResult, KbImportReport, KbLinksBacklinksParams,
    KbLinksBacklinksResult, KbLinksOutlinksParams, KbLinksOutlinksResult, KbListParams,
    KbListResult, KbMountProjectParams, KbMountProjectResult, KbNoteCreateParams,
    KbNoteCreateResult, KbNoteDeleteParams, KbNoteDeleteResult, KbNoteDetail, KbNoteReadParams,
    KbNoteReadResult, KbNoteRenameParams, KbNoteRenameResult, KbNoteRestoreParams,
    KbNoteRestoreResult, KbNoteType, KbNoteUpdateParams, KbNoteUpdateResult, KbOutlinkItem,
    KbRegisterParams, KbRegisterResult, KbReindexParams, KbReindexResult, KbSearchParams,
    KbSearchResult, KbSnapshotId, KbSnapshotSummary, KbSubscribeParams, KbSubscribeResult,
    KbSummary, KbTemplateApplyParams, KbTemplateApplyResult, KbTemplateListParams,
    KbTemplateListResult, KbTemplateSummary, KbTrashItem, KbTrashListParams, KbTrashListResult,
    KbTrashPurgeParams, KbTrashPurgeResult, KbTreeNode, KbTreeParams, KbTreeResult,
    KbTypeDeleteParams, KbTypeDeleteResult, KbTypeListParams, KbTypeListResult, KbTypeUpsertParams,
    KbTypeUpsertResult, KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams,
    KbUnregisterResult, KbViewDeleteParams, KbViewDeleteResult, KbViewListParams, KbViewListResult,
    KbViewQueryParams, KbViewQueryResult, KbViewUpsertParams, KbViewUpsertResult,
};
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
use pigcode_protocol::pairing::{DesktopPairPayload, TransportChannel};
use pigcode_protocol::relay::RelayApnsEnvironment;
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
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
    HostSummary, McpProbeSummary, McpServerEntry, PermissionMode, ProjectId, ProjectSummary,
    QuestionAnswer, RequestId, RunId, SkillDetail, SkillRef, SkillSummary, SubagentProfile,
    ThreadId, ThreadSummary, WorktreeId, WorktreeSummary,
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
// Separate the opt-in layout from general preferences. A bad/stale
// workspace must never reset appearance, host or conversation settings.
const KEY_KB_WORKSPACE: &str = "desktop.kbWorkspace";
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_enabled: Option<bool>,
    /// Left and top shares of the KB workspace, in basis points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_split_ratios: Option<[u16; 2]>,
}

#[derive(Debug)]
pub enum KbPassageTarget {
    Block { index: u32, sha256: String },
    Anchor(String),
}

/// Local display intent carried back unchanged after a host note read.
#[derive(Debug)]
pub enum KbReveal {
    Search(String),
    Passage {
        note_key: String,
        content_sha256: String,
        target: KbPassageTarget,
    },
    Anchor(String),
    Reference(String),
    Task {
        block_index: u32,
        content_sha256: String,
    },
}

/// Private reads for restoring tabs. They must not activate a pane, create
/// a missing note or overwrite an editor via the regular open-note reducer.
#[derive(Debug)]
pub enum KbPageRead {
    Note { path: String, key: Option<String> },
    View(String),
}
#[derive(Debug)]
pub enum KbPageContent {
    Note(Box<KbNoteDetail>),
    View(Box<KbDataView>),
}

/// Purpose tag for native folder picker invoked from Knowledge Base management UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbFolderPickPurpose {
    RegisterExisting,
    CreateLocation,
    ImportSource,
    ImportTarget,
}

/// Purpose tag distinguishing callers of `kb.search` so results route to the right UI panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbSearchPurpose {
    Mention {
        generation: u64,
    },
    QuickSwitcher {
        generation: u64,
    },
    WikilinkCompletion {
        pane_index: usize,
        generation: u64,
    },
    KbIndexHydrate {
        kb_id: KbId,
        generation: u64,
        cursor: Option<String>,
    },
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
        kb_refs: Vec<pigcode_protocol::KbTurnRef>,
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
        kb_refs: Vec<pigcode_protocol::KbTurnRef>,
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
        kb_refs: Vec<pigcode_protocol::KbTurnRef>,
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
        request_id: Uuid,
        cancelled: tokio::sync::oneshot::Receiver<()>,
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
    SaveKbWorkspace {
        seq: u64,
        prefs: Box<crate::ui::kb::WorkspacePrefs>,
    },
    KbReadPage {
        ticket: u64,
        host_id: HostId,
        kb_id: KbId,
        target: KbPageRead,
    },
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
    ProjectTerminalOpen {
        request_id: Uuid,
        host_id: HostId,
        params: pigcode_protocol::methods::TerminalOpenParams,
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
    // --- Knowledge Base (Slice 3) commands ---
    KbList {
        host_id: HostId,
    },
    KbPickFolder {
        purpose: KbFolderPickPurpose,
    },
    KbCreate {
        host_id: HostId,
        params: KbCreateParams,
    },
    KbRegister {
        host_id: HostId,
        params: KbRegisterParams,
    },
    KbImportExternal {
        host_id: HostId,
        params: KbImportExternalParams,
    },
    KbUnregister {
        host_id: HostId,
        params: KbUnregisterParams,
    },
    KbConfigure {
        host_id: HostId,
        params: KbConfigureParams,
    },
    KbMountProject {
        host_id: HostId,
        params: KbMountProjectParams,
    },
    KbUnmountProject {
        host_id: HostId,
        params: KbUnmountProjectParams,
    },
    KbReindex {
        host_id: HostId,
        params: KbReindexParams,
    },
    KbSubscribe {
        host_id: HostId,
        kb_id: KbId,
    },
    KbTree {
        host_id: HostId,
        params: KbTreeParams,
    },
    KbNoteRead {
        host_id: HostId,
        kb_id: KbId,
        rel_path: Option<String>,
        note_key: Option<String>,
        target_pane: usize,
        open_in_new_tab: bool,
        reveal: Option<KbReveal>,
        is_hot_reload: bool,
        is_embed_preview: bool,
    },
    KbNoteCreate {
        host_id: HostId,
        params: KbNoteCreateParams,
        target_pane: usize,
    },
    KbCapture {
        host_id: HostId,
        params: pigcode_protocol::kb::KbCaptureParams,
        legacy_path: Option<String>,
    },
    KbNoteSaveCopy {
        host_id: HostId,
        tab_id: String,
        params: KbNoteCreateParams,
        request_seq: u64,
    },
    KbNoteUpdate {
        host_id: HostId,
        tab_id: String,
        params: KbNoteUpdateParams,
        request_seq: u64,
    },
    KbNoteRename {
        host_id: HostId,
        params: KbNoteRenameParams,
    },
    KbNoteDelete {
        host_id: HostId,
        params: KbNoteDeleteParams,
    },
    KbNoteRestore {
        host_id: HostId,
        params: KbNoteRestoreParams,
    },
    KbTrashList {
        host_id: HostId,
        kb_id: KbId,
    },
    KbTrashPurge {
        host_id: HostId,
        params: KbTrashPurgeParams,
    },
    KbHistoryList {
        revision: u64,
        host_id: HostId,
        kb_id: KbId,
        note_key: Option<String>,
        rel_path: Option<String>,
    },
    KbHistoryDiff {
        revision: u64,
        host_id: HostId,
        kb_id: KbId,
        snapshot_id: KbSnapshotId,
    },
    KbHistoryRestore {
        open_paths: std::collections::HashSet<String>,
        host_id: HostId,
        params: KbHistoryRestoreParams,
    },
    KbSearch {
        host_id: HostId,
        params: KbSearchParams,
        purpose: KbSearchPurpose,
    },
    KbAsk {
        host_id: HostId,
        ticket: Uuid,
        request: Box<kb_ask::AskCommand>,
    },
    KbManual {
        host_id: HostId,
        ticket: Uuid,
        request: Box<kb_manual::ManualCommand>,
    },
    KbSetup {
        host_id: HostId,
        id: Uuid,
        request: kb_setup::Command,
    },
    KbReview {
        host_id: HostId,
        ticket: Uuid,
        request: Box<kb_review::ReviewCommand>,
    },
    KbLinksRefresh {
        host_id: HostId,
        kb_id: KbId,
        note_key: Option<String>,
        rel_path: Option<String>,
    },
    KbTypeList {
        host_id: HostId,
        kb_id: KbId,
    },
    KbTypeUpsert {
        host_id: HostId,
        params: KbTypeUpsertParams,
    },
    KbTypeDelete {
        host_id: HostId,
        params: KbTypeDeleteParams,
    },
    KbGraphLocal {
        host_id: HostId,
        params: KbGraphLocalParams,
    },
    KbTaskList {
        host_id: HostId,
        tab_id: Option<String>,
        generation: u64,
        params: pigcode_protocol::kb::KbTaskListParams,
    },
    KbTaskSet {
        action: crate::ui::kb::TaskAction,
        host_id: HostId,
        tab_id: String,
        params: pigcode_protocol::kb::KbTaskSetCheckedParams,
    },
    KbGraphGlobal {
        host_id: HostId,
        params: KbGraphGlobalParams,
        tab_id: String,
    },
    KbViewList {
        host_id: HostId,
        kb_id: KbId,
    },
    KbBoard(Box<kb_board::Request>),
    KbViewQuery {
        host_id: HostId,
        params: KbViewQueryParams,
        generation: u64,
        tab_id: String,
    },
    KbViewUpsert {
        editing_tab: Option<String>,
        host_id: HostId,
        params: KbViewUpsertParams,
    },
    KbViewDelete {
        host_id: HostId,
        params: KbViewDeleteParams,
    },
    KbNotePatchProperties {
        host_id: HostId,
        params: KbNoteUpdateParams,
        tab_id: String,
        seq: u64,
    },
    KbDistillPreview {
        request_id: Uuid,
        host_id: HostId,
        params: KbDistillPreviewParams,
    },
    KbDistillCommit {
        request_id: Uuid,
        host_id: HostId,
        params: KbDistillCommitParams,
    },
    KbTemplateList {
        host_id: HostId,
        kb_id: KbId,
    },
    KbTemplateApply {
        host_id: HostId,
        params: KbTemplateApplyParams,
        target_pane: usize,
    },
    KbDailyOpen {
        host_id: HostId,
        params: KbDailyOpenParams,
        target_pane: usize,
    },
    KbBookmarksList {
        host_id: HostId,
        kb_id: KbId,
    },
    KbBookmarksSet {
        host_id: HostId,
        params: KbBookmarksSetParams,
    },
    KbInsertImages {
        host_id: HostId,
        kb_id: KbId,
        tab_id: String,
        files: Vec<rune::FileHandle>,
    },
    KbAssetLoad {
        host_id: HostId,
        kb_id: KbId,
        rel_path: String,
        cached_sha256: Option<String>,
    },
    Shutdown,
}

/// Asynchronous events pushed back from the Host runtime thread to the Rune UI thread.
#[derive(Debug)]
pub enum BridgeEvent {
    UiPrefsLoaded(DesktopUiPrefs),
    KbWorkspaceLoaded(Box<crate::ui::kb::WorkspacePrefs>),
    KbLocalReady(Box<crate::ui::kb::local::LocalBook>),
    KbLocalWritten {
        autosave: bool,
        seq: u64,
        success: bool,
    },
    KbWorkspaceSaved {
        seq: u64,
        saved: bool,
    },
    KbPageLoaded {
        ticket: u64,
        content: Option<KbPageContent>,
    },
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
        host_id: HostId,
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
        local_send_id: u64,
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
    AgentConfigureFailed {
        host_id: HostId,
        instance_id: Option<String>,
        error: String,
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
        force_refresh: bool,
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
        force_refresh: bool,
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
        request_id: Uuid,
        host_name: String,
        verification_code: String,
    },
    RemotePairingFinished {
        request_id: Uuid,
        result: Result<(), String>,
    },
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
        run_id: RunId,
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
    ProjectTerminalOpened {
        request_id: Uuid,
        result: Result<
            (
                pigcode_protocol::methods::TerminalOpenResult,
                tokio_mpsc::UnboundedSender<crate::terminal_view::RemoteTerminalInput>,
            ),
            String,
        >,
    },
    RemoteTerminalOutput {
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
    // --- Knowledge Base (Slice 3) events ---
    KbListLoaded {
        host_id: HostId,
        kbs: Vec<KbSummary>,
    },
    KbListFailed {
        host_id: HostId,
        error: String,
    },
    KbFolderPicked {
        purpose: KbFolderPickPurpose,
        path: String,
    },
    KbConfigured {
        host_id: HostId,
        kb_id: KbId,
        result: Result<Box<KbSummary>, String>,
    },
    KbMutated {
        host_id: HostId,
        kb: KbSummary,
        toast: String,
        select_kb: bool,
    },
    KbImportCompleted {
        host_id: HostId,
        report: KbImportReport,
    },
    KbImportFailed {
        error: String,
    },
    KbUnregistered {
        host_id: HostId,
        kb_id: KbId,
        deleted_files: bool,
    },
    KbReindexed {
        kb_id: KbId,
        result: Result<KbReindexResult, String>,
    },
    KbTreeFailed {
        kb_id: KbId,
        error: String,
    },
    KbTreeLoaded {
        kb_id: KbId,
        root: Vec<KbTreeNode>,
        total_notes: u64,
    },
    KbNoteLoaded {
        host_id: HostId,
        kb_id: KbId,
        note: Box<KbNoteDetail>,
        target_pane: usize,
        open_in_new_tab: bool,
        reveal: Option<KbReveal>,
        is_hot_reload: bool,
        is_embed_preview: bool,
    },
    KbNoteCreateFailed {
        kb_id: KbId,
        rel_path: String,
        error: String,
    },
    KbNoteCreated {
        host_id: HostId,
        kb_id: KbId,
        note: Box<KbNoteDetail>,
        target_pane: usize,
        toast: Option<String>,
    },
    KbCaptured {
        host_id: HostId,
        kb_id: KbId,
        token: String,
        probe: bool,
        result: Result<Option<String>, String>,
    },
    KbNoteCopySaved {
        tab_id: String,
        request_seq: u64,
        sent_raw: String,
        sent_properties: Option<std::collections::BTreeMap<String, Value>>,
        note: Box<KbNoteDetail>,
    },
    KbNoteUpdated {
        kb_id: KbId,
        tab_id: String,
        note: Box<KbNoteDetail>,
        sent_body: String,
        sent_properties: Option<std::collections::BTreeMap<String, Value>>,
        request_seq: u64,
    },
    KbNoteConflict {
        tab_id: String,
        conflict: Box<KbConflictDetail>,
        request_seq: u64,
    },
    KbNoteSaveFailed {
        tab_id: String,
        request_seq: u64,
        error: String,
    },
    KbNoteRenameFailed {
        host_id: HostId,
        params: KbNoteRenameParams,
        error: String,
    },
    KbNoteRenamed {
        host_id: HostId,
        kb_id: KbId,
        from_rel_path: String,
        result: Box<KbNoteRenameResult>,
    },
    KbNoteDeleted {
        kb_id: KbId,
        rel_path: String,
        trash_item: KbTrashItem,
    },
    KbNoteRestored {
        host_id: HostId,
        kb_id: KbId,
        result: Box<KbNoteRestoreResult>,
    },
    KbTrashLoaded {
        kb_id: KbId,
        items: Vec<KbTrashItem>,
    },
    KbTrashPurged {
        kb_id: KbId,
        purged_count: u64,
    },
    KbHistoryLoaded {
        revision: u64,
        kb_id: KbId,
        note_key: Option<String>,
        snapshots: Result<Vec<KbSnapshotSummary>, String>,
    },
    KbHistoryDiffLoaded {
        revision: u64,
        kb_id: KbId,
        snapshot_id: KbSnapshotId,
        diff: Result<Box<KbHistoryDiffResult>, String>,
    },
    KbHistoryRestored {
        host_id: HostId,
        kb_id: KbId,
        result: KbHistoryRestoreResult,
    },
    KbSearchLoaded {
        host_id: HostId,
        purpose: KbSearchPurpose,
        result: Result<KbSearchResult, String>,
    },
    KbAskReturned {
        host_id: HostId,
        ticket: Uuid,
        result: Result<Box<kb_ask::AskReply>, String>,
    },
    KbManualReturned {
        host_id: HostId,
        ticket: Uuid,
        result: Result<kb_manual::ManualReply, kb_manual::ManualFailure>,
    },
    KbSetupReturned {
        host_id: HostId,
        id: Uuid,
        result: Result<Box<kb_setup::Reply>, String>,
    },
    KbReviewReturned {
        host_id: HostId,
        ticket: Uuid,
        result: Result<Box<kb_review::ReviewReply>, kb_review::ReviewFailure>,
    },
    KbLinksLoaded {
        kb_id: KbId,
        note_key: String,
        backlinks: Vec<KbBacklinkItem>,
        outlinks: Vec<KbOutlinkItem>,
    },
    KbTypesLoaded {
        kb_id: KbId,
        types: Vec<KbNoteType>,
    },
    KbTypeMutated {
        kb_id: KbId,
        toast: String,
    },
    KbGraphLocalLoaded {
        kb_id: KbId,
        note_key: Option<String>,
        result: Result<Box<KbGraphResult>, String>,
    },
    KbTasksLoaded {
        tab_id: Option<String>,
        kb_id: KbId,
        generation: u64,
        result: Result<Box<pigcode_protocol::kb::KbTaskListResult>, String>,
    },
    KbTaskSaved {
        tab_id: String,
        params: pigcode_protocol::kb::KbTaskSetCheckedParams,
        result: Result<pigcode_protocol::kb::KbTaskSetCheckedResult, String>,
    },
    KbGraphGlobalLoaded {
        tab_id: String,
        result: Result<Box<KbGraphResult>, String>,
    },
    KbViewsLoaded {
        kb_id: KbId,
        views: Vec<KbDataView>,
    },
    KbBoardReturned(Box<kb_board::Response>),
    KbViewQueried {
        tab_id: String,
        generation: u64,
        cursor: Option<String>,
        result: Result<Box<KbViewQueryResult>, String>,
    },
    KbViewMutated {
        kb_id: KbId,
        slug: String,
        view: Option<Box<KbDataView>>,
        toast: String,
    },
    KbViewSettingsSaved {
        tab_id: String,
        result: Result<Box<KbDataView>, String>,
    },
    KbNotePropertiesPatched {
        tab_id: String,
        seq: u64,
        result: Result<Box<KbNoteDetail>, String>,
    },
    KbDistillPreviewLoaded {
        request_id: Uuid,
        draft: Result<Box<KbDistillDraft>, String>,
    },
    KbDistillCommitted {
        request_id: Uuid,
        host_id: HostId,
        kb_id: KbId,
        note: Result<Box<KbNoteDetail>, String>,
    },
    KbTemplatesLoaded {
        kb_id: KbId,
        templates: Vec<KbTemplateSummary>,
    },
    KbBookmarksLoaded {
        kb_id: KbId,
        items: Vec<KbBookmarkItem>,
    },
    KbImagesUploaded {
        kb_id: KbId,
        tab_id: String,
        paths: Vec<String>,
        error: Option<String>,
    },
    KbAssetLoaded {
        kb_id: KbId,
        asset: KbAssetSummary,
        bytes: Option<Arc<[u8]>>,
        not_modified: bool,
    },
    KbAssetFailed {
        kb_id: KbId,
        rel_path: String,
        error: String,
    },
    Toast(String),
    Error(String),
}

/// Non-blocking handle owned by `DesktopState` to communicate with the embedded Host runtime.
pub struct HostBridge {
    recent_input: usage_warmup::RecentInput,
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
                recent_input: Default::default(),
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

        let recent_input = usage_warmup::RecentInput::default();
        let activity = recent_input.clone();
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
                rt.block_on(Box::pin(run_bridge_actor(
                    options, cmd_rx, emitter, activity,
                )));
            })
            .ok();

        Self {
            recent_input,
            cmd_tx,
            event_rx,
            worker,
        }
    }

    pub(crate) fn note_kb_input(&self) {
        self.recent_input.record(std::time::Instant::now());
    }

    /// Sends a non-blocking command to the async Host runtime thread.
    pub fn send(&self, cmd: BridgeCommand) {
        if self.cmd_tx.send(cmd).is_err() {
            debug!("HostBridge command dropped: runtime thread exited");
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.cmd_tx.is_closed()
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
    profiles: Result<remote_profiles::RemoteProfiles, String>,
    reconnecting: HashMap<HostId, Uuid>,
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

async fn run_bridge_actor(
    options: HostStartOptions,
    mut cmd_rx: tokio_mpsc::UnboundedReceiver<BridgeCommand>,
    emitter: UiEmitter,
    recent_input: usage_warmup::RecentInput,
) {
    let profile_dir = options.config.profile_dir.clone();
    let allow_insecure_loopback = options.relay_connect_options.allow_insecure_loopback;
    let disable_ambient_cli_discovery = options.disable_ambient_cli_discovery;
    let settings_store = SettingsStore::in_profile_dir(&profile_dir);

    // Load desktop UI preferences immediately.
    if let Ok(outcome) = settings_store.load() {
        if let Ok(Some(prefs)) = outcome
            .document
            .get_typed::<DesktopUiPrefs>(KEY_DESKTOP_UI_PREFS)
        {
            emitter.send(BridgeEvent::UiPrefsLoaded(prefs));
        }
        if let Ok(Some(workspace)) = outcome.document.get_typed(KEY_KB_WORKSPACE) {
            emitter.send(BridgeEvent::KbWorkspaceLoaded(workspace));
        }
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

    emitter.send(BridgeEvent::KbLocalReady(Box::new(
        crate::ui::kb::local::LocalBook::open(&profile_dir, emitter.clone()),
    )));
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

    let profiles = MasterKey::load_or_create(&profile_dir)
        .map_err(|_| "无法读取主密钥，已暂停远程主机连接".to_string())
        .and_then(|key| remote_profiles::RemoteProfiles::load(&settings_store, key));
    match &profiles {
        Ok(profiles) => {
            let snapshot =
                profiles.restore_snapshot(read_offline_snapshot(&profile_dir).unwrap_or_default());
            if !snapshot.hosts.is_empty() {
                emitter.send(BridgeEvent::OfflineSnapshotLoaded(snapshot));
            }
        }
        Err(error) => emitter.send(BridgeEvent::Toast(error.clone())),
    }

    let (internal_tx, mut internal_rx) = tokio_mpsc::unbounded_channel();
    let mut ctx = BridgeContext {
        local_host_id: local_host_id.clone(),
        local_rpc: local_rpc.clone(),
        profile_dir: profile_dir.clone(),
        settings_store,
        profiles,
        reconnecting: HashMap::new(),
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

    // Hydrate local host immediately. Speculative quota checks are
    // independent of initial state and can start several CLI processes.
    let mut warm_quota = false;
    match hydration::hydrate_host(RpcTarget::Local(ctx.local_rpc.clone()), &ctx.local_host_id).await
    {
        Ok(hydrated) => {
            ctx.emitter
                .send(BridgeEvent::HostHydrated(Box::new(hydrated)));
            warm_quota = !disable_ambient_cli_discovery;
        }
        Err(err) => {
            warn!(error = %err, "initial local host hydration failed");
            ctx.emitter.send(BridgeEvent::LocalHostError(format!(
                "无法加载本机数据：{err}"
            )));
        }
    }

    if let Ok(profiles) = &ctx.profiles {
        let ids = profiles.hosts.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            ctx.reconnect(id);
        }
    }

    // Poll the low-priority warm-up after commands and connection events.
    // Explicit requests always go through immediately. Shutdown drops
    // the timer, so it cannot start a probe after the window has closed.
    let capacity = usage_warmup::wait_for_capacity(&recent_input);
    tokio::pin!(capacity);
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
                if usage_warmup::covers_local_quota(&cmd, &ctx.local_host_id) {
                    warm_quota = false;
                }
                Box::pin(handle_command(&mut ctx, cmd)).await;
            }
            maybe_internal = internal_rx.recv() => {
                let Some(msg) = maybe_internal else {
                    continue;
                };
                ctx.apply_connection_event(msg, !disable_ambient_cli_discovery);
            }
            () = &mut capacity, if warm_quota => {
                warm_quota = false;
                let cmd = BridgeCommand::AgentUsageCheck {
                    host_id: ctx.local_host_id.clone(),
                    instance_id: None,
                    force_refresh: false,
                };
                Box::pin(handle_command(&mut ctx, cmd)).await;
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
                        drop(tokio::spawn(async move {
                            let (is_git, branch) =
                                workspace_git::inspect_head(Path::new(&root)).await;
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
                        drop(tokio::spawn(async move {
                            let (is_git, branch) =
                                workspace_git::inspect_head(Path::new(&root)).await;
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
                    ctx.emitter.send(BridgeEvent::ThreadSubscribed {
                        host_id: host_id.clone(),
                        thread_id: thread_id.clone(),
                        snapshot,
                    });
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
                    host_id,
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
            kb_refs,
            skill_refs,
        } => {
            if let Err(error) = check_turn_support(ctx, &host_id, &text, &kb_refs).await {
                ctx.emitter.send(BridgeEvent::SendFailed {
                    local_id: local_send_id,
                    error,
                });
                return;
            }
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
                    kb_refs,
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
                        local_send_id,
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
                            host_id,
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
            kb_refs,
            skill_refs,
        } => {
            if let Err(error) = check_turn_support(ctx, &host_id, &text, &kb_refs).await {
                ctx.emitter.send(BridgeEvent::SendFailed {
                    local_id: local_send_id,
                    error,
                });
                return;
            }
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
                    kb_refs,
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
                Ok(started) => {
                    ctx.emitter.send(BridgeEvent::SendAccepted {
                        local_id: local_send_id,
                        run_id: started.run_id,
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
            kb_refs,
            skill_refs,
        } => {
            if let Err(error) = check_turn_support(ctx, &host_id, &text, &kb_refs).await {
                ctx.emitter.send(BridgeEvent::RunSteerOutcome {
                    local_steer_id,
                    thread_id,
                    steered: false,
                    error: Some(error),
                });
                return;
            }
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
                    kb_refs,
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
                    instance_id: instance_id.clone(),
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
                Err(err) => ctx.emitter.send(BridgeEvent::AgentConfigureFailed {
                    host_id,
                    instance_id,
                    error: format!("配置 Agent 失败：{err}"),
                }),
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
                        force_refresh,
                        host_id,
                        instance_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentVersionsChecked {
                force_refresh,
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
                        force_refresh,
                        host_id,
                        instance_id,
                        result,
                    });
                }));
            }
            Err(err) => ctx.emitter.send(BridgeEvent::AgentUsageChecked {
                force_refresh,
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
            request_id,
            mut cancelled,
            payload_input,
            display_name,
            allow_loopback,
        } => {
            let payload = match DesktopPairPayload::from_uri_or_json(&payload_input) {
                Ok(p) => p,
                Err(_) => {
                    ctx.emitter.send(BridgeEvent::RemotePairingFinished {
                        request_id,
                        result: Err("配对链接无效，请从主机重新复制".into()),
                    });
                    return;
                }
            };
            let priv_key = match &ctx.profiles {
                Ok(profiles) => profiles.identity.clone(),
                Err(err) => {
                    ctx.emitter.send(BridgeEvent::RemotePairingFinished {
                        request_id,
                        result: Err(err.clone()),
                    });
                    return;
                }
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
                let connect = RemoteRpcSession::pair_desktop(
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
                                request_id,
                                host_name,
                                verification_code,
                            });
                        }
                    },
                );
                let result = tokio::select! {
                    biased;
                    _ = &mut cancelled => return,
                    result = connect => result,
                };
                match result {
                    Ok((mut creds, session)) => {
                        if let Some(name) = custom_name {
                            creds.host_name = name;
                        }
                        drop(internal_tx.send(InternalMsg::Connected {
                            origin: connections::Origin::Pair {
                                request_id,
                                cancelled,
                            },
                            creds,
                            session: Box::new(session),
                        }));
                    }
                    Err(err) => {
                        emitter.send(BridgeEvent::RemotePairingFinished {
                            request_id,
                            result: Err(connections::connection_message(&err).to_owned()),
                        });
                    }
                }
            }));
        }
        BridgeCommand::ReconnectRemoteHost { host_id } => ctx.reconnect(host_id),
        BridgeCommand::RemoveRemoteHost { host_id } => ctx.remove_remote(host_id),
        BridgeCommand::SaveKbWorkspace { seq, prefs } => {
            let result = ctx
                .settings_store
                .update(|doc| doc.set_typed(KEY_KB_WORKSPACE, prefs.as_ref()));
            if let Err(err) = &result {
                debug!(error=%err,"failed to persist the knowledge workspace");
            }
            ctx.emitter.send(BridgeEvent::KbWorkspaceSaved {
                seq,
                saved: result.is_ok(),
            });
        }
        BridgeCommand::KbReadPage {
            ticket,
            host_id,
            kb_id,
            target,
        } => {
            let content = match target {
                KbPageRead::Note { key, path } => {
                    let params = KbNoteReadParams {
                        kb_id,
                        rel_path: key.is_none().then_some(path),
                        note_key: key,
                        anchor: None,
                    };
                    dispatch_typed::<_, KbNoteReadResult>(
                        ctx,
                        &host_id,
                        shared::KB_NOTE_READ,
                        Some(&params),
                    )
                    .await
                    .ok()
                    .map(|res| KbPageContent::Note(Box::new(res.note)))
                }
                KbPageRead::View(slug) => dispatch_typed::<_, KbViewListResult>(
                    ctx,
                    &host_id,
                    shared::KB_VIEW_LIST,
                    Some(&KbViewListParams { kb_id }),
                )
                .await
                .ok()
                .and_then(|res| res.views.into_iter().find(|v| v.slug == slug))
                .map(|view| KbPageContent::View(Box::new(view))),
            };
            ctx.emitter
                .send(BridgeEvent::KbPageLoaded { ticket, content });
        }
        BridgeCommand::SaveUiPrefs(prefs) => {
            if let Err(err) = ctx
                .settings_store
                .update(|doc| doc.set_typed(KEY_DESKTOP_UI_PREFS, prefs.as_ref()))
            {
                debug!(error = %err, "failed to persist desktop UI prefs");
            }
        }
        BridgeCommand::SaveOfflineSnapshot(mut snap) => {
            if let Ok(profiles) = &ctx.profiles {
                profiles.filter_snapshot(&mut snap);
                if let Err(err) = write_offline_snapshot(&ctx.profile_dir, &snap) {
                    warn!(%err, "failed to persist the offline desktop cache");
                }
            }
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
        BridgeCommand::BotTerminalOpen { host_id, params } => {
            terminal::open(ctx, host_id, terminal::Target::Bot(params));
        }
        BridgeCommand::ProjectTerminalOpen {
            request_id,
            host_id,
            params,
        } => {
            terminal::open(ctx, host_id, terminal::Target::Project(request_id, params));
        }
        BridgeCommand::KbList { host_id } => {
            match dispatch_typed::<_, KbListResult>(
                ctx,
                &host_id,
                shared::KB_LIST,
                Some(&KbListParams::default()),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbListLoaded {
                    host_id,
                    kbs: res.kbs,
                }),
                Err(err) => ctx.emitter.send(BridgeEvent::KbListFailed {
                    host_id,
                    error: err.to_string(),
                }),
            }
        }
        BridgeCommand::KbPickFolder { purpose } => {
            let emitter = ctx.emitter.clone();
            let prompt = match purpose {
                KbFolderPickPurpose::RegisterExisting => "选择已有本地目录挂载为知识库（零侵入）",
                KbFolderPickPurpose::CreateLocation => "选择新建知识库的存放目录",
                KbFolderPickPurpose::ImportSource => {
                    "选择要单向导入的外部目录（Obsidian 笔记库或 Markdown 文件夹）"
                }
                KbFolderPickPurpose::ImportTarget => "选择导入后知识库的存放目录（可选）",
            };
            drop(tokio::task::spawn_blocking(move || {
                if let Some(path) = pick_native_folder_with_prompt(prompt) {
                    emitter.send(BridgeEvent::KbFolderPicked {
                        purpose,
                        path: path.to_string_lossy().into_owned(),
                    });
                }
            }));
        }
        BridgeCommand::KbCreate { host_id, params } => {
            match dispatch_typed::<_, KbCreateResult>(
                ctx,
                &host_id,
                desktop_only::KB_CREATE,
                Some(&params),
            )
            .await
            {
                Ok(res) => {
                    let name = res.kb.name.clone();
                    ctx.emitter.send(BridgeEvent::KbMutated {
                        host_id,
                        kb: res.kb,
                        toast: format!("已创建知识库「{name}」"),
                        select_kb: true,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("创建知识库失败: {err}"))),
            }
        }
        BridgeCommand::KbRegister { host_id, params } => {
            match dispatch_typed::<_, KbRegisterResult>(
                ctx,
                &host_id,
                desktop_only::KB_REGISTER,
                Some(&params),
            )
            .await
            {
                Ok(res) => {
                    let name = res.kb.name.clone();
                    ctx.emitter.send(BridgeEvent::KbMutated {
                        host_id,
                        kb: res.kb,
                        toast: format!("已挂载知识库「{name}」"),
                        select_kb: true,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("挂载目录失败: {err}"))),
            }
        }
        BridgeCommand::KbImportExternal { host_id, params } => {
            match dispatch_typed::<_, KbImportExternalResult>(
                ctx,
                &host_id,
                desktop_only::KB_IMPORT_EXTERNAL,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbImportCompleted {
                    host_id,
                    report: res.report,
                }),
                Err(err) => ctx.emitter.send(BridgeEvent::KbImportFailed {
                    error: format!("导入外部知识库失败: {err}"),
                }),
            }
        }
        BridgeCommand::KbUnregister { host_id, params } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbUnregisterResult>(
                ctx,
                &host_id,
                desktop_only::KB_UNREGISTER,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbUnregistered {
                    host_id,
                    kb_id,
                    deleted_files: res.deleted_files,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("移除知识库失败: {err}"))),
            }
        }
        BridgeCommand::KbConfigure { host_id, params } => {
            let result = dispatch_typed::<_, KbConfigureResult>(
                ctx,
                &host_id,
                desktop_only::KB_CONFIGURE,
                Some(&params),
            )
            .await
            .map(|reply| Box::new(reply.kb));
            ctx.emitter.send(BridgeEvent::KbConfigured {
                host_id,
                kb_id: params.kb_id,
                result,
            });
        }
        BridgeCommand::KbMountProject { host_id, params } => {
            match dispatch_typed::<_, KbMountProjectResult>(
                ctx,
                &host_id,
                desktop_only::KB_MOUNT_PROJECT,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbMutated {
                    host_id,
                    kb: res.kb,
                    toast: "已更新项目挂载配置".into(),
                    select_kb: false,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("挂载项目失败: {err}"))),
            }
        }
        BridgeCommand::KbUnmountProject { host_id, params } => {
            match dispatch_typed::<_, KbUnmountProjectResult>(
                ctx,
                &host_id,
                desktop_only::KB_UNMOUNT_PROJECT,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbMutated {
                    host_id,
                    kb: res.kb,
                    toast: "已取消项目挂载".into(),
                    select_kb: false,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("取消项目挂载失败: {err}"))),
            }
        }
        BridgeCommand::KbReindex { host_id, params } => {
            let result = dispatch_typed::<_, KbReindexResult>(
                ctx,
                &host_id,
                desktop_only::KB_REINDEX,
                Some(&params),
            )
            .await
            .map_err(|err| err.to_string());
            ctx.emitter.send(BridgeEvent::KbReindexed {
                kb_id: params.kb_id,
                result,
            });
        }
        BridgeCommand::KbSubscribe { host_id, kb_id } => {
            let params = KbSubscribeParams { kb_id };
            drop(
                dispatch_typed::<_, KbSubscribeResult>(
                    ctx,
                    &host_id,
                    shared::KB_SUBSCRIBE,
                    Some(&params),
                )
                .await,
            );
        }
        BridgeCommand::KbTree { host_id, params } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbTreeResult>(ctx, &host_id, shared::KB_TREE, Some(&params))
                .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbTreeLoaded {
                    kb_id,
                    root: res.root,
                    total_notes: res.total_notes,
                }),
                Err(err) => ctx.emitter.send(BridgeEvent::KbTreeFailed {
                    kb_id,
                    error: err.to_string(),
                }),
            }
        }
        BridgeCommand::KbNoteRead {
            host_id,
            kb_id,
            rel_path,
            note_key,
            target_pane,
            open_in_new_tab,
            reveal,
            is_hot_reload,
            is_embed_preview,
        } => {
            let params = KbNoteReadParams {
                kb_id: kb_id.clone(),
                rel_path,
                note_key,
                anchor: None,
            };
            match dispatch_typed::<_, KbNoteReadResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_READ,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbNoteLoaded {
                    host_id,
                    kb_id,
                    note: Box::new(res.note),
                    target_pane,
                    open_in_new_tab,
                    reveal,
                    is_hot_reload,
                    is_embed_preview,
                }),
                Err(err) => {
                    if !is_hot_reload && !is_embed_preview {
                        ctx.emitter
                            .send(BridgeEvent::Error(format!("读取笔记失败: {err}")));
                    }
                }
            }
        }
        BridgeCommand::KbNoteCreate {
            host_id,
            params,
            target_pane,
        } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbNoteCreateResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_CREATE,
                Some(&params),
            )
            .await
            {
                Ok(res) => {
                    let title = res.note.summary.title.clone();
                    ctx.emitter.send(BridgeEvent::KbNoteCreated {
                        host_id,
                        kb_id,
                        note: Box::new(res.note),
                        target_pane,
                        toast: Some(format!("已新建笔记「{title}」")),
                    });
                }
                Err(err) => ctx.emitter.send(BridgeEvent::KbNoteCreateFailed {
                    kb_id,
                    rel_path: params.rel_path,
                    error: format!("新建笔记失败：{err}"),
                }),
            }
        }
        BridgeCommand::KbCapture {
            host_id,
            params,
            legacy_path,
        } => {
            let kb_id = params.kb_id.clone();
            let probe = params.body.is_none();
            let result = match dispatch_typed_detailed::<_, pigcode_protocol::kb::KbCaptureResult>(
                ctx,
                &host_id,
                shared::KB_CAPTURE,
                Some(&params),
            )
            .await
            {
                Ok(reply) => Ok(reply.rel_path),
                Err(e) if e.code == Some(ErrorCode::MethodNotFound) => {
                    // Only a first submission may fall back. An old host cannot
                    // distinguish a lost reply from a request that never arrived.
                    if let (Some(rel_path), Some(body)) = (legacy_path, params.body) {
                        let mut note = KbNoteCreateParams {
                            receipt_id: None,
                            kb_id: kb_id.clone(),
                            rel_path,
                            body,
                            title: None,
                            note_type: None,
                            properties: None,
                            tags: Vec::new(),
                            aliases: Vec::new(),
                            source: None,
                        };
                        create_unique_note(ctx, &host_id, &mut note)
                            .await
                            .map(|n| Some(n.summary.rel_path))
                    } else {
                        Err("旧版主机无法确认上一次保存，请先核对收件箱。".into())
                    }
                }
                Err(e) => Err(e.message),
            };
            ctx.emitter.send(BridgeEvent::KbCaptured {
                host_id,
                kb_id,
                token: params.capture_id,
                probe,
                result,
            });
        }
        BridgeCommand::KbNoteSaveCopy {
            host_id,
            tab_id,
            mut params,
            request_seq,
        } => match create_unique_note(ctx, &host_id, &mut params).await {
            Ok(note) => ctx.emitter.send(BridgeEvent::KbNoteCopySaved {
                tab_id,
                request_seq,
                sent_raw: params.body,
                sent_properties: params.properties,
                note,
            }),
            Err(error) => ctx.emitter.send(BridgeEvent::KbNoteSaveFailed {
                tab_id,
                request_seq,
                error,
            }),
        },
        BridgeCommand::KbNoteUpdate {
            host_id,
            tab_id,
            params,
            request_seq,
        } => {
            let params = with_write_receipt(params);
            let kb_id = params.kb_id.clone();
            match dispatch_typed_detailed::<_, KbNoteUpdateResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_UPDATE,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbNoteUpdated {
                    kb_id,
                    tab_id,
                    sent_body: params.body.or(params.raw_content).unwrap_or_default(),
                    sent_properties: params.properties,
                    note: Box::new(res.note),
                    request_seq,
                }),
                Err(err) => {
                    if err.code == Some(ErrorCode::Conflict)
                        && let Some(details) = err.details
                        && let Ok(conflict) = serde_json::from_value::<KbConflictDetail>(details)
                    {
                        ctx.emitter.send(BridgeEvent::KbNoteConflict {
                            tab_id,
                            conflict: Box::new(conflict),
                            request_seq,
                        });
                    } else {
                        ctx.emitter.send(BridgeEvent::KbNoteSaveFailed {
                            tab_id,
                            request_seq,
                            error: err.message,
                        });
                    }
                }
            }
        }
        BridgeCommand::KbNoteRename { host_id, params } => {
            let kb_id = params.kb_id.clone();
            let from_rel_path = params.from_rel_path.clone();
            match dispatch_typed::<_, KbNoteRenameResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_RENAME,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbNoteRenamed {
                    host_id,
                    kb_id,
                    from_rel_path,
                    result: Box::new(res),
                }),
                Err(error) => ctx.emitter.send(BridgeEvent::KbNoteRenameFailed {
                    host_id,
                    params,
                    error: error.to_string(),
                }),
            }
        }
        BridgeCommand::KbNoteDelete { host_id, params } => {
            let kb_id = params.kb_id.clone();
            let rel_path = params.rel_path.clone();
            match dispatch_typed::<_, KbNoteDeleteResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_DELETE,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbNoteDeleted {
                    kb_id,
                    rel_path,
                    trash_item: res.trash_item,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除笔记失败: {err}"))),
            }
        }
        BridgeCommand::KbNoteRestore { host_id, params } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbNoteRestoreResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_RESTORE,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbNoteRestored {
                    host_id,
                    kb_id,
                    result: Box::new(res),
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("恢复笔记失败: {err}"))),
            }
        }
        BridgeCommand::KbTrashList { host_id, kb_id } => {
            let params = KbTrashListParams {
                kb_id: kb_id.clone(),
            };
            match dispatch_typed::<_, KbTrashListResult>(
                ctx,
                &host_id,
                shared::KB_TRASH_LIST,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbTrashLoaded {
                    kb_id,
                    items: res.items,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("加载回收站失败: {err}"))),
            }
        }
        BridgeCommand::KbTrashPurge { host_id, params } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbTrashPurgeResult>(
                ctx,
                &host_id,
                shared::KB_TRASH_PURGE,
                Some(&params),
            )
            .await
            {
                Ok(res) => ctx.emitter.send(BridgeEvent::KbTrashPurged {
                    kb_id,
                    purged_count: res.purged_count,
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("清空回收站失败: {err}"))),
            }
        }
        BridgeCommand::KbHistoryList {
            revision,
            host_id,
            kb_id,
            note_key,
            rel_path,
        } => {
            let params = KbHistoryListParams {
                kb_id: kb_id.clone(),
                note_key,
                rel_path: rel_path.clone(),
                batch_group_id: None,
                limit: Some(50),
            };
            let history = dispatch_typed::<_, KbHistoryListResult>(
                ctx,
                &host_id,
                shared::KB_HISTORY_LIST,
                Some(&params),
            )
            .await;
            ctx.emitter.send(BridgeEvent::KbHistoryLoaded {
                revision,
                kb_id,
                note_key: params.note_key,
                snapshots: history.map(|res| res.snapshots),
            });
        }
        BridgeCommand::KbHistoryDiff {
            revision,
            host_id,
            kb_id,
            snapshot_id,
        } => {
            let params = KbHistoryDiffParams {
                kb_id: kb_id.clone(),
                snapshot_id,
                against_snapshot_id: None,
            };
            let diff = dispatch_typed::<_, KbHistoryDiffResult>(
                ctx,
                &host_id,
                shared::KB_HISTORY_DIFF,
                Some(&params),
            )
            .await
            .map(Box::new);
            ctx.emitter.send(BridgeEvent::KbHistoryDiffLoaded {
                revision,
                kb_id,
                snapshot_id: params.snapshot_id,
                diff,
            });
        }
        BridgeCommand::KbHistoryRestore {
            host_id,
            params,
            open_paths,
        } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbHistoryRestoreResult>(
                ctx,
                &host_id,
                shared::KB_HISTORY_RESTORE,
                Some(&params),
            )
            .await
            {
                Ok(result) => {
                    // Refresh the actual open documents before announcing completion.
                    // A batch can also mention removed files and view/type metadata.
                    for path in result
                        .restored_paths
                        .iter()
                        .filter(|p| open_paths.contains(*p))
                    {
                        let read = KbNoteReadParams {
                            kb_id: kb_id.clone(),
                            rel_path: Some(path.clone()),
                            note_key: None,
                            anchor: None,
                        };
                        if let Ok(row) = dispatch_typed::<_, KbNoteReadResult>(
                            ctx,
                            &host_id,
                            shared::KB_NOTE_READ,
                            Some(&read),
                        )
                        .await
                        {
                            ctx.emitter.send(BridgeEvent::KbNoteLoaded {
                                host_id: host_id.clone(),
                                kb_id: kb_id.clone(),
                                note: Box::new(row.note),
                                target_pane: 0,
                                open_in_new_tab: false,
                                reveal: None,
                                is_hot_reload: true,
                                is_embed_preview: false,
                            });
                        }
                    }
                    ctx.emitter.send(BridgeEvent::KbHistoryRestored {
                        host_id,
                        kb_id,
                        result,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("回滚版本失败: {err}"))),
            }
        }
        BridgeCommand::KbAsk {
            host_id,
            ticket,
            request,
        } => kb_ask::dispatch(ctx, host_id, ticket, *request),
        BridgeCommand::KbManual {
            host_id,
            ticket,
            request,
        } => kb_manual::dispatch(ctx, host_id, ticket, *request),
        BridgeCommand::KbSetup {
            host_id,
            id,
            request,
        } => kb_setup::dispatch(ctx, host_id, id, request),
        BridgeCommand::KbReview {
            host_id,
            ticket,
            request,
        } => kb_review::dispatch(ctx, host_id, ticket, *request),
        BridgeCommand::KbSearch {
            host_id,
            params,
            purpose,
        } => {
            let result = dispatch_typed::<_, KbSearchResult>(
                ctx,
                &host_id,
                shared::KB_SEARCH,
                Some(&params),
            )
            .await;
            ctx.emitter.send(BridgeEvent::KbSearchLoaded {
                host_id,
                purpose,
                result,
            });
        }
        BridgeCommand::KbLinksRefresh {
            host_id,
            kb_id,
            note_key,
            rel_path,
        } => {
            let back_params = KbLinksBacklinksParams {
                kb_id: kb_id.clone(),
                note_key: note_key.clone(),
                rel_path: rel_path.clone(),
            };
            let out_params = KbLinksOutlinksParams {
                kb_id,
                note_key: note_key.clone(),
                rel_path,
            };
            let back = dispatch_typed::<_, KbLinksBacklinksResult>(
                ctx,
                &host_id,
                shared::KB_LINKS_BACKLINKS,
                Some(&back_params),
            )
            .await
            .ok();
            let out = dispatch_typed::<_, KbLinksOutlinksResult>(
                ctx,
                &host_id,
                shared::KB_LINKS_OUTLINKS,
                Some(&out_params),
            )
            .await
            .ok();
            let resolved_key = back
                .as_ref()
                .map(|r| r.note_key.clone())
                .or_else(|| out.as_ref().map(|r| r.note_key.clone()))
                .or(note_key)
                .unwrap_or_default();
            ctx.emitter.send(BridgeEvent::KbLinksLoaded {
                kb_id: back_params.kb_id,
                note_key: resolved_key,
                backlinks: back.map(|r| r.backlinks).unwrap_or_default(),
                outlinks: out.map(|r| r.outlinks).unwrap_or_default(),
            });
        }
        BridgeCommand::KbTypeList { host_id, kb_id } => {
            let params = KbTypeListParams {
                kb_id: kb_id.clone(),
            };
            if let Ok(res) = dispatch_typed::<_, KbTypeListResult>(
                ctx,
                &host_id,
                shared::KB_TYPE_LIST,
                Some(&params),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::KbTypesLoaded {
                    kb_id,
                    types: res.types,
                });
            }
        }
        BridgeCommand::KbTypeUpsert { host_id, params } => {
            let kb_id = params.kb_id.clone();
            let name = params.note_type.name.clone();
            match dispatch_typed::<_, KbTypeUpsertResult>(
                ctx,
                &host_id,
                shared::KB_TYPE_UPSERT,
                Some(&params),
            )
            .await
            {
                Ok(_) => ctx.emitter.send(BridgeEvent::KbTypeMutated {
                    kb_id,
                    toast: format!("已保存笔记类型「{name}」"),
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("保存笔记类型失败: {err}"))),
            }
        }
        BridgeCommand::KbTypeDelete { host_id, params } => {
            let kb_id = params.kb_id.clone();
            let slug = params.slug.clone();
            match dispatch_typed::<_, KbTypeDeleteResult>(
                ctx,
                &host_id,
                shared::KB_TYPE_DELETE,
                Some(&params),
            )
            .await
            {
                Ok(_) => ctx.emitter.send(BridgeEvent::KbTypeMutated {
                    kb_id,
                    toast: format!("已删除笔记类型「{slug}」"),
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除笔记类型失败: {err}"))),
            }
        }
        BridgeCommand::KbGraphLocal { host_id, params } => {
            let result = dispatch_typed::<_, KbGraphResult>(
                ctx,
                &host_id,
                shared::KB_GRAPH_LOCAL,
                Some(&params),
            )
            .await
            .map(Box::new);
            ctx.emitter.send(BridgeEvent::KbGraphLocalLoaded {
                kb_id: params.kb_id,
                note_key: params.note_key,
                result,
            });
        }
        BridgeCommand::KbTaskList {
            host_id,
            params,
            tab_id,
            generation,
        } => {
            let result = dispatch_typed::<_, pigcode_protocol::kb::KbTaskListResult>(
                ctx,
                &host_id,
                shared::KB_TASK_LIST,
                Some(&params),
            )
            .await
            .map(Box::new);
            ctx.emitter.send(BridgeEvent::KbTasksLoaded {
                tab_id,
                kb_id: params.kb_id,
                generation,
                result,
            });
        }
        BridgeCommand::KbTaskSet {
            host_id,
            tab_id,
            params,
            action,
        } => {
            use crate::ui::kb::TaskAction;
            let result = match action {
                TaskAction::Checkbox => {
                    dispatch_typed(ctx, &host_id, shared::KB_TASK_SET_CHECKED, Some(&params)).await
                }
                TaskAction::Deadline { after, .. } => {
                    dispatch_typed(
                        ctx,
                        &host_id,
                        shared::KB_TASK_SET_DUE,
                        Some(&pigcode_protocol::kb::KbTaskSetDueParams {
                            target: params.clone(),
                            due_date: after,
                        }),
                    )
                    .await
                }
            };
            ctx.emitter.send(BridgeEvent::KbTaskSaved {
                tab_id,
                params,
                result,
            });
        }
        BridgeCommand::KbGraphGlobal {
            host_id,
            params,
            tab_id,
        } => {
            let result = dispatch_typed::<_, KbGraphResult>(
                ctx,
                &host_id,
                shared::KB_GRAPH_GLOBAL,
                Some(&params),
            )
            .await
            .map(Box::new);
            ctx.emitter
                .send(BridgeEvent::KbGraphGlobalLoaded { tab_id, result });
        }
        BridgeCommand::KbViewList { host_id, kb_id } => {
            let params = KbViewListParams {
                kb_id: kb_id.clone(),
            };
            if let Ok(res) = dispatch_typed::<_, KbViewListResult>(
                ctx,
                &host_id,
                shared::KB_VIEW_LIST,
                Some(&params),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::KbViewsLoaded {
                    kb_id,
                    views: res.views,
                });
            }
        }
        BridgeCommand::KbBoard(r) => kb_board::dispatch(ctx, *r),
        BridgeCommand::KbViewQuery {
            host_id,
            params,
            generation,
            tab_id,
        } => {
            let result = dispatch_typed::<_, KbViewQueryResult>(
                ctx,
                &host_id,
                shared::KB_VIEW_QUERY,
                Some(&params),
            )
            .await
            .map(Box::new);
            ctx.emitter.send(BridgeEvent::KbViewQueried {
                tab_id,
                result,
                generation,
                cursor: params.cursor,
            });
        }
        BridgeCommand::KbViewUpsert {
            host_id,
            params,
            editing_tab,
        } => {
            let kb_id = params.kb_id.clone();
            let slug = params.view.slug.clone();
            let name = params.view.name.clone();
            let result = dispatch_typed::<_, KbViewUpsertResult>(
                ctx,
                &host_id,
                shared::KB_VIEW_UPSERT,
                Some(&params),
            )
            .await;
            if let Some(tab_id) = editing_tab {
                ctx.emitter.send(BridgeEvent::KbViewSettingsSaved {
                    tab_id,
                    result: result.map(|r| Box::new(r.view)),
                });
            } else {
                match result {
                    Ok(res) => ctx.emitter.send(BridgeEvent::KbViewMutated {
                        kb_id,
                        slug,
                        view: Some(Box::new(res.view)),
                        toast: format!("已保存数据视图「{name}」"),
                    }),
                    Err(err) => ctx
                        .emitter
                        .send(BridgeEvent::Error(format!("保存数据视图失败: {err}"))),
                }
            }
        }
        BridgeCommand::KbViewDelete { host_id, params } => {
            let kb_id = params.kb_id.clone();
            let slug = params.slug.clone();
            match dispatch_typed::<_, KbViewDeleteResult>(
                ctx,
                &host_id,
                shared::KB_VIEW_DELETE,
                Some(&params),
            )
            .await
            {
                Ok(_) => ctx.emitter.send(BridgeEvent::KbViewMutated {
                    kb_id,
                    slug,
                    view: None,
                    toast: "已删除视图，笔记已保留".to_owned(),
                }),
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("删除数据视图失败: {err}"))),
            }
        }
        BridgeCommand::KbNotePatchProperties {
            host_id,
            params,
            tab_id,
            seq,
        } => {
            let params = with_write_receipt(params);
            let result = dispatch_typed::<_, KbNoteUpdateResult>(
                ctx,
                &host_id,
                shared::KB_NOTE_UPDATE,
                Some(&params),
            )
            .await
            .map(|res| Box::new(res.note))
            .map_err(|err| err.to_string());
            ctx.emitter.send(BridgeEvent::KbNotePropertiesPatched {
                tab_id,
                seq,
                result,
            });
        }
        BridgeCommand::KbDistillPreview {
            request_id,
            host_id,
            params,
        } => {
            let draft = dispatch_typed::<_, KbDistillPreviewResult>(
                ctx,
                &host_id,
                shared::KB_DISTILL_PREVIEW,
                Some(&params),
            )
            .await
            .map(|res| Box::new(res.draft));
            ctx.emitter
                .send(BridgeEvent::KbDistillPreviewLoaded { request_id, draft });
        }
        BridgeCommand::KbDistillCommit {
            request_id,
            host_id,
            params,
        } => {
            let kb_id = params.kb_id.clone();
            let note = dispatch_typed::<_, KbDistillCommitResult>(
                ctx,
                &host_id,
                shared::KB_DISTILL_COMMIT,
                Some(&params),
            )
            .await
            .map(|res| Box::new(res.note));
            ctx.emitter.send(BridgeEvent::KbDistillCommitted {
                request_id,
                host_id,
                kb_id,
                note,
            });
        }
        BridgeCommand::KbTemplateList { host_id, kb_id } => {
            let params = KbTemplateListParams {
                kb_id: kb_id.clone(),
            };
            if let Ok(res) = dispatch_typed::<_, KbTemplateListResult>(
                ctx,
                &host_id,
                shared::KB_TEMPLATE_LIST,
                Some(&params),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::KbTemplatesLoaded {
                    kb_id,
                    templates: res.templates,
                });
            }
        }
        BridgeCommand::KbTemplateApply {
            host_id,
            params,
            target_pane,
        } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed_detailed::<_, KbTemplateApplyResult>(
                ctx,
                &host_id,
                shared::KB_TEMPLATE_APPLY,
                Some(&params),
            )
            .await
            {
                Ok(KbTemplateApplyResult {
                    note: Some(note), ..
                }) => {
                    let title = note.summary.title.clone();
                    ctx.emitter.send(BridgeEvent::KbNoteCreated {
                        host_id,
                        kb_id,
                        note: Box::new(note),
                        target_pane,
                        toast: Some(format!("已应用模板创建「{title}」")),
                    });
                }
                result => {
                    let error = match result {
                        Err(e) if e.code == Some(ErrorCode::Conflict) => {
                            "该路径已有笔记，请更换路径或清空路径使用自动命名。".to_owned()
                        }
                        Err(e) => format!("应用模板失败，{}", e.message),
                        Ok(_) => "主机没有返回新笔记，请刷新目录确认。".to_owned(),
                    };
                    ctx.emitter.send(BridgeEvent::KbNoteCreateFailed {
                        kb_id,
                        rel_path: params.target_rel_path,
                        error,
                    });
                }
            }
        }
        BridgeCommand::KbDailyOpen {
            host_id,
            params,
            target_pane,
        } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbDailyOpenResult>(
                ctx,
                &host_id,
                shared::KB_DAILY_OPEN,
                Some(&params),
            )
            .await
            {
                Ok(res) => {
                    let msg = if res.created {
                        Some(format!("已创建今日日记「{}」", res.note.summary.title))
                    } else {
                        None
                    };
                    ctx.emitter.send(BridgeEvent::KbNoteCreated {
                        host_id,
                        kb_id,
                        note: Box::new(res.note),
                        target_pane,
                        toast: msg,
                    });
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("打开今日日记失败: {err}"))),
            }
        }
        BridgeCommand::KbBookmarksList { host_id, kb_id } => {
            let params = KbBookmarksListParams {
                kb_id: kb_id.clone(),
            };
            if let Ok(res) = dispatch_typed::<_, KbBookmarksListResult>(
                ctx,
                &host_id,
                shared::KB_BOOKMARKS_LIST,
                Some(&params),
            )
            .await
            {
                ctx.emitter.send(BridgeEvent::KbBookmarksLoaded {
                    kb_id,
                    items: res.items,
                });
            }
        }
        BridgeCommand::KbBookmarksSet { host_id, params } => {
            let kb_id = params.kb_id.clone();
            match dispatch_typed::<_, KbBookmarksSetResult>(
                ctx,
                &host_id,
                shared::KB_BOOKMARKS_SET,
                Some(&params),
            )
            .await
            {
                Ok(res) => {
                    // The host merges note changes with the current bookmark
                    // list. Report the confirmed state, not the request.
                    let added = params.changed_note.as_deref().map(|target| {
                        res.items
                            .iter()
                            .any(|b| b.kind == "note" && b.target == target)
                    });
                    ctx.emitter.send(BridgeEvent::KbBookmarksLoaded {
                        kb_id,
                        items: res.items,
                    });
                    if let Some(added) = added {
                        let message = if added {
                            "已添加书签"
                        } else {
                            "已取消书签"
                        };
                        ctx.emitter.send(BridgeEvent::Toast(message.into()));
                    }
                }
                Err(err) => ctx
                    .emitter
                    .send(BridgeEvent::Error(format!("更新书签失败，{err}"))),
            }
        }
        BridgeCommand::KbInsertImages {
            host_id,
            kb_id,
            tab_id,
            files,
        } => {
            let target = resolve_rpc_target(ctx, &host_id);
            let emitter = ctx.emitter.clone();
            drop(tokio::spawn(async move {
                let mut paths = Vec::new();
                let mut error = None;
                match target {
                    Ok(target) => {
                        for file in files {
                            match kb_images::upload(&target, &kb_id, file).await {
                                Ok((asset, bytes)) => {
                                    paths.push(asset.rel_path.clone());
                                    emitter.send(BridgeEvent::KbAssetLoaded {
                                        kb_id: kb_id.clone(),
                                        asset,
                                        bytes: Some(bytes),
                                        not_modified: false,
                                    });
                                }
                                Err(reason) => {
                                    error.get_or_insert(reason);
                                }
                            }
                        }
                    }
                    Err(offline) => error = Some(offline),
                }
                emitter.send(BridgeEvent::KbImagesUploaded {
                    tab_id,
                    kb_id,
                    paths,
                    error,
                });
            }));
        }
        BridgeCommand::KbAssetLoad {
            host_id,
            kb_id,
            rel_path,
            cached_sha256,
        } => {
            let target = resolve_rpc_target(ctx, &host_id);
            let emitter = ctx.emitter.clone();
            drop(tokio::spawn(async move {
                emitter.send(match target {
                    Ok(target) => kb_images::download(target, kb_id, rel_path, cached_sha256).await,
                    Err(error) => BridgeEvent::KbAssetFailed {
                        kb_id,
                        rel_path,
                        error,
                    },
                });
            }));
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

// A retry after an unacknowledged save is identical even if the retry is
// manual rather than a timed autosave. Compute off the Rune rendering thread.
fn with_write_receipt(mut p: KbNoteUpdateParams) -> KbNoteUpdateParams {
    let reason = p.snapshot_reason.take();
    if p.receipt_id.is_none()
        && let Ok(payload) = serde_json::to_vec(&p)
    {
        p.receipt_id = Some(pigcode_host::kb::sha256_hex(&payload));
    }
    p.snapshot_reason = reason;
    p
}

struct RpcCallError {
    code: Option<ErrorCode>,
    message: String,
    details: Option<Value>,
}

impl RpcTarget {
    async fn call_typed_detailed<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, RpcCallError> {
        let params_val = match params {
            Some(p) => Some(serde_json::to_value(p).map_err(|e| RpcCallError {
                code: None,
                message: e.to_string(),
                details: None,
            })?),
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
                        serde_json::from_value(ok.result).map_err(|e| RpcCallError {
                            code: None,
                            message: e.to_string(),
                            details: None,
                        })
                    }
                    RpcMessage::Failure(fail) => Err(RpcCallError {
                        code: Some(fail.error.code),
                        message: fail.error.message,
                        details: fail.error.details,
                    }),
                    _ => Err(RpcCallError {
                        code: None,
                        message: "unexpected JSON-RPC reply".into(),
                        details: None,
                    }),
                }
            }
            Self::Remote(remote) => match remote.call_raw(method, params_val).await {
                Ok(raw) => serde_json::from_value(raw).map_err(|e| RpcCallError {
                    code: None,
                    message: e.to_string(),
                    details: None,
                }),
                Err(pigcode_client::RemoteClientError::Rpc {
                    code,
                    message,
                    details,
                }) => Err(RpcCallError {
                    code: Some(code),
                    message,
                    details,
                }),
                Err(err) => Err(RpcCallError {
                    code: None,
                    message: err.to_string(),
                    details: None,
                }),
            },
        }
    }

    pub(crate) async fn call_typed<P: Serialize, R: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, String> {
        self.call_typed_detailed(method, params)
            .await
            .map_err(|e| e.message)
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

/// Create-only, including a race with external editors after generating a
/// name from the cached tree. Never turn a collision into an update.
async fn create_unique_note(
    ctx: &BridgeContext,
    host: &HostId,
    params: &mut KbNoteCreateParams,
) -> Result<Box<KbNoteDetail>, String> {
    let stem = params.rel_path.trim_end_matches(".md").to_owned();
    let operation = params.receipt_id.take();
    for attempt in 1..=20 {
        if attempt > 1 {
            params.rel_path = format!("{stem} {attempt}.md");
        }
        if let Some(id) = &operation {
            params.receipt_id = None;
            let data = serde_json::to_vec(&(id, &*params)).map_err(|e| e.to_string())?;
            params.receipt_id = Some(pigcode_host::kb::sha256_hex(&data));
        }
        match dispatch_typed_detailed::<_, KbNoteCreateResult>(
            ctx,
            host,
            shared::KB_NOTE_CREATE,
            Some(params),
        )
        .await
        {
            Ok(res) => return Ok(Box::new(res.note)),
            Err(err) if err.code == Some(ErrorCode::Conflict) => continue,
            Err(err) => return Err(err.message),
        }
    }
    Err("同名文件较多，请换个标题重试".into())
}

async fn dispatch_typed_detailed<P: Serialize, R: serde::de::DeserializeOwned>(
    ctx: &BridgeContext,
    host_id: &HostId,
    method: &str,
    params: Option<&P>,
) -> Result<R, RpcCallError> {
    let target = resolve_rpc_target(ctx, host_id).map_err(|message| RpcCallError {
        code: None,
        message,
        details: None,
    })?;
    target.call_typed_detailed(method, params).await
}

// Do not send an explicit choice to an older host that silently ignores
// unknown JSON fields. Query the current connection, never the saved sidebar.
async fn check_turn_support(
    ctx: &BridgeContext,
    host_id: &HostId,
    text: &str,
    refs: &[pigcode_protocol::KbTurnRef],
) -> Result<(), String> {
    if refs.is_empty() && pigcode_host::kb::parse_kb_prompt_mentions(text).is_empty() {
        return Ok(());
    }
    if refs.iter().any(|r| &r.host_id != host_id) {
        return Err("引用来自其他主机，请移除或重新选择。".into());
    }
    let result: KbListResult = dispatch_typed(
        ctx,
        host_id,
        shared::KB_LIST,
        Some(&KbListParams::default()),
    )
    .await?;
    if result.supports_turn_refs {
        Ok(())
    } else {
        Err("当前主机无法核对知识库引用，请升级主机或移除引用后发送。".into())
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

fn read_offline_snapshot(profile_dir: &Path) -> Option<OfflineSnapshot> {
    let path = profile_dir.join(OFFLINE_CACHE_FILE_NAME);
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_offline_snapshot(profile_dir: &Path, snap: &OfflineSnapshot) -> std::io::Result<()> {
    use std::io::Write;
    let mut staged = tempfile::NamedTempFile::new_in(profile_dir)?;
    {
        let mut writer = std::io::BufWriter::new(staged.as_file_mut());
        serde_json::to_writer(&mut writer, snap)?;
        writer.flush()?;
    }
    staged.as_file().sync_all()?;
    staged
        .persist(profile_dir.join(OFFLINE_CACHE_FILE_NAME))
        .map_err(|err| err.error)?;
    Ok(())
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
        if let Some((branch, create)) = &checkout
            && let Err(error) = workspace_git::switch_branch(&root, branch, *create).await
        {
            emitter.send(BridgeEvent::WorkspaceGitFailed { request_id, error });
            return;
        }
        let (is_git_repo, branch) = workspace_git::inspect_head(&root).await;
        let branches = if is_git_repo {
            workspace_git::local_branches(&root, branch.as_deref()).await
        } else {
            Vec::new()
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

mod agent_setup;
mod connections;
mod hydration;
pub(crate) mod kb_ask;
pub(crate) mod kb_board;
mod kb_images;
pub(crate) mod kb_manual;
pub(crate) mod kb_review;
pub(crate) mod kb_setup;
mod remote_profiles;
mod terminal;
mod usage_warmup;
mod workspace_git;
