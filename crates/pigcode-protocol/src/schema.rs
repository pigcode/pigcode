//! Canonical Draft 2020-12 JSON Schema registry and zero-dependency pure Dart 3 code generator
//! for `pigcode-protocol` v1.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;

use crate::admin::{
    ADMIN_MAX_LINE_BYTES, ADMIN_METHODS, AdminError, AdminErrorCode, AdminRequest, AdminResponse,
    HOST_LOCK_STARTUP_GRACE_SECS, HostLockRecord, HostStopParams, HostStopResult,
    UNIX_SOCK_MAX_PATH_BYTES, admin_methods,
};
use crate::bots::{
    BotAvatarConfig, BotBackupModel, BotChangedParams, BotChannelAuthorKind,
    BotChannelChangedParams, BotChannelCreateParams, BotChannelCreateResult,
    BotChannelDeleteParams, BotChannelDeleteResult, BotChannelDispatch,
    BotChannelDispatchChangedParams, BotChannelDispatchStatus, BotChannelId, BotChannelListParams,
    BotChannelListResult, BotChannelMessage, BotChannelMessageAppendedParams, BotChannelMessageId,
    BotChannelMessagesParams, BotChannelMessagesResult, BotChannelRetryParams,
    BotChannelRetryResult, BotChannelSendParams, BotChannelSendResult, BotChannelSummary,
    BotChannelUpdateParams, BotChannelUpdateResult, BotCodeWorktreeMode, BotConnectorChangedParams,
    BotConnectorConnectionState, BotConnectorDeleteParams, BotConnectorDeleteResult,
    BotConnectorDirection, BotConnectorDispatchInboundParams, BotConnectorDispatchInboundResult,
    BotConnectorEventId, BotConnectorEventStatus, BotConnectorEventSummary,
    BotConnectorEventsParams, BotConnectorEventsResult, BotConnectorId, BotConnectorKind,
    BotConnectorListParams, BotConnectorListResult, BotConnectorPairingChangedParams,
    BotConnectorPairingListParams, BotConnectorPairingListResult, BotConnectorPairingResolveParams,
    BotConnectorPairingResolveResult, BotConnectorPairingStatus, BotConnectorPairingSummary,
    BotConnectorSummary, BotConnectorTestParams, BotConnectorTestResult, BotConnectorTransport,
    BotConnectorUpsertParams, BotConnectorUpsertResult, BotCreateParams, BotCreateResult,
    BotDeleteParams, BotDeleteResult, BotDetail, BotDocReadParams, BotDocReadResult,
    BotDocWriteParams, BotDocWriteResult, BotEstopChangedParams, BotEstopSetParams, BotEstopStatus,
    BotExternalActionPolicy, BotGetParams, BotGetResult, BotId, BotItemAnswerParams,
    BotItemAnswerResult, BotItemChangedParams, BotItemId, BotItemListParams, BotItemListResult,
    BotItemQuestion, BotItemSnoozeParams, BotItemSnoozeResult, BotItemStatus, BotItemSummary,
    BotLearningChangedParams, BotLearningClearGuardsParams, BotLearningClearGuardsResult,
    BotLearningDecideParams, BotLearningDecideResult, BotLearningId, BotLearningKind,
    BotLearningListParams, BotLearningListResult, BotLearningProposal, BotLearningReviewParams,
    BotLearningReviewResult, BotLearningStatus, BotListParams, BotListResult, BotMemoryMode,
    BotNotifyPolicy, BotPermissionLevel, BotRoutineDeleteResult, BotRoutineId, BotRoutineIdParams,
    BotRoutineListParams, BotRoutineListResult, BotRoutineMissedPolicy, BotRoutineRunChangedParams,
    BotRoutineRunId, BotRoutineRunNowResult, BotRoutineRunStatus, BotRoutineRunSummary,
    BotRoutineSessionMode, BotRoutineSummary, BotRoutineToggleParams, BotRoutineToggleResult,
    BotRoutineTriggerKind, BotRoutineUpsertParams, BotRoutineUpsertResult, BotSkillDeleteParams,
    BotSkillDeleteResult, BotSkillListParams, BotSkillListResult, BotSkillSummary, BotSummary,
    BotTaskArchiveParams, BotTaskArchiveResult, BotTaskChangedParams, BotTaskCreateParams,
    BotTaskCreateResult, BotTaskListParams, BotTaskListResult, BotTaskRenameParams, BotTaskState,
    BotTaskSummary, BotThreadKind, BotToolGrants, BotTopicNewParams, BotTopicNewResult,
    BotUnattendedPolicy, BotUpdateParams, BotUpdateResult, BotWorkspaceParams, BotWorkspaceResult,
    HostDesktopActivityParams, HostDesktopActivityResult, InitiatorKind,
};
use crate::domain::{
    AcpAuthMethodSummary, AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult,
    AcpRegistryEntry, AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, AgentConfigSummary,
    AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod, AgentInstanceOption,
    AgentInstanceOrigin, AgentInstanceUsageSnapshot, AgentLocalUsageSummary, AgentModelOption,
    AgentModelSelection, AgentModelUsageSummary, AgentUsageLimits, AgentUsageUnavailableReason,
    AgentUsageWindow, AgentUsageWindowKind, AgentVersionInfo, AgentVersionStatus, ApprovalDecision,
    ApprovalPayload, AttachmentId, CapabilityChangeKind, CheckpointId, CheckpointPhase,
    CheckpointSummary, CommandId, CommandReceipt, DESKTOP_MAX_IMAGE_BYTES, DelegatedTaskStatus,
    DelegatedTaskView, DelegatedTaskWorkState, DeltaKind, DeviceId, DevicePlatform, DeviceRole,
    DeviceSummary, HostEvent, HostId, HostSummary, ImageAttachmentRef, MAX_MESSAGE_ATTACHMENTS,
    MOBILE_MAX_IMAGE_BYTES, McpDiscoveredFile, McpProbeSummary, McpServerEntry, McpServerScope,
    McpServerSource, McpToolSummary, McpTransport, ModelEffortOption, NoticeLevel,
    PendingRequestKind, PendingRequestView, PermissionMode, PlanStep, PlanStepStatus, ProjectId,
    ProjectSummary, QuestionAnswer, QuestionItem, QuestionOption, RequestActionState, RequestId,
    RunId, RunStatus, RunSummary, SkillDetail, SkillRef, SkillScope, SkillSource, SkillSummary,
    SubagentProfile, ThreadContextUsage, ThreadContextUsageSource, ThreadEvent, ThreadEventPayload,
    ThreadId, ThreadStatus, ThreadSummary, UsageBucketSlice, UsageInstanceBreakdown,
    UsageKpiSummary, UsageLogEntry, UsageLogSortBy, UsageModelBreakdown, UsageRange,
    UsageTimeBucket, WorktreeId, WorktreeStatus, WorktreeSummary,
};
use crate::framing::FRAGMENT_MARKER;
use crate::kb::{
    KB_ASSET_MAX_CHUNK_BYTES, KB_DEFAULT_SEARCH_LIMIT, KB_DEFAULT_TRASH_RETENTION_DAYS,
    KB_DEFAULT_VIEW_PAGE_SIZE, KB_SCHEMA_VERSION, KbAgentPolicy, KbAnchor, KbAnchorKind,
    KbAskAnswerParams, KbAskClaim, KbAskInstallParams, KbAskModel, KbAskModelState,
    KbAskOpenParams, KbAskOpenResult, KbAskPrepareParams, KbAskPreview, KbAskReleaseParams,
    KbAskReleaseResult, KbAskResult, KbAskScope, KbAskSource, KbAskSourceState, KbAskStatus,
    KbAssetConfig, KbAssetReadChunkParams, KbAssetReadChunkResult, KbAssetStrategy, KbAssetSummary,
    KbAssetUploadChunkParams, KbAssetUploadChunkResult, KbBacklinkItem, KbBoardColumn, KbBoardPage,
    KbBoardPageParams, KbBookmarkItem, KbBookmarksListParams, KbBookmarksListResult,
    KbBookmarksSetParams, KbBookmarksSetResult, KbCaptureParams, KbCaptureResult, KbChangeKind,
    KbChangedParams, KbConfigureParams, KbConfigureResult, KbConflictDetail, KbCreateParams,
    KbCreateResult, KbDailyNotesConfig, KbDailyOpenParams, KbDailyOpenResult, KbDataView,
    KbDiagnosticKind, KbDistillCommitParams, KbDistillCommitResult, KbDistillDraft,
    KbDistillPreviewParams, KbDistillPreviewResult, KbFieldDef, KbFieldKind, KbFilterExpr,
    KbFilterOp, KbGraphCluster, KbGraphEdge, KbGraphGlobalParams, KbGraphLocalParams, KbGraphNode,
    KbGraphResult, KbHistoryDiffParams, KbHistoryDiffResult, KbHistoryListParams,
    KbHistoryListResult, KbHistoryRestoreParams, KbHistoryRestoreResult, KbId,
    KbImportExternalParams, KbImportExternalResult, KbImportReport, KbImportSourceKind,
    KbInboxConfig, KbLinkKind, KbLinksBacklinksParams, KbLinksBacklinksResult, KbLinksConfig,
    KbLinksOutlinksParams, KbLinksOutlinksResult, KbListParams, KbListResult, KbManifest,
    KbManualAction, KbManualCommitParams, KbManualCommitResult, KbManualExcerpt, KbManualKey,
    KbManualOutline, KbManualOutlineParams, KbManualReceipt, KbManualRefineParams,
    KbManualRefineResult, KbManualReleaseResult, KbManualRevertParams, KbManualReview,
    KbManualReviewParams, KbManualSection, KbManualTarget, KbManualTargetsParams,
    KbManualTargetsResult, KbMentionScope, KbMountProjectParams, KbMountProjectResult,
    KbNoteChangeKind, KbNoteChangedParams, KbNoteCreateParams, KbNoteCreateResult,
    KbNoteDeleteParams, KbNoteDeleteResult, KbNoteDetail, KbNoteReadParams, KbNoteReadResult,
    KbNoteRenameParams, KbNoteRenameResult, KbNoteRestoreParams, KbNoteRestoreResult, KbNoteSource,
    KbNoteSummary, KbNoteType, KbNoteUpdateParams, KbNoteUpdateResult, KbOutlinkItem,
    KbProjectMount, KbPropertyDiagnostic, KbRegisterParams, KbRegisterResult, KbReindexParams,
    KbReindexResult, KbReviewCase, KbReviewCaseAction, KbReviewCaseParams, KbReviewCategory,
    KbReviewCount, KbReviewFilesParams, KbReviewFilesResult, KbReviewHint, KbReviewLink,
    KbReviewListParams, KbReviewRemoveParams, KbReviewResult, KbReviewScope, KbReviewVerifyParams,
    KbSchemaChangeKind, KbSchemaChangedParams, KbSearchHit, KbSearchParams, KbSearchPassage,
    KbSearchQuery, KbSearchResult, KbSelectOption, KbSetupConfirmParams, KbSetupKind, KbSetupPlan,
    KbSetupPreviewParams, KbSetupResult, KbSnapshotId, KbSnapshotReason, KbSnapshotSummary,
    KbSortDirection, KbSortRule, KbSubscribeParams, KbSubscribeResult, KbSummary, KbTaskItem,
    KbTaskListParams, KbTaskListResult, KbTaskSetCheckedParams, KbTaskSetCheckedResult,
    KbTaskSetDueParams, KbTemplateApplyParams, KbTemplateApplyResult, KbTemplateListParams,
    KbTemplateListResult, KbTemplateSummary, KbTrashId, KbTrashItem, KbTrashItemKind,
    KbTrashListParams, KbTrashListResult, KbTrashPurgeParams, KbTrashPurgeResult, KbTreeNode,
    KbTreeNodeKind, KbTreeParams, KbTreeResult, KbTypeDeleteParams, KbTypeDeleteResult,
    KbTypeListParams, KbTypeListResult, KbTypeUpsertParams, KbTypeUpsertResult,
    KbUnmountProjectParams, KbUnmountProjectResult, KbUnregisterParams, KbUnregisterResult,
    KbUnsubscribeParams, KbUnsubscribeResult, KbViewDeleteParams, KbViewDeleteResult, KbViewGroup,
    KbViewLayout, KbViewListParams, KbViewListResult, KbViewQueryParams, KbViewQueryResult,
    KbViewRow, KbViewSource, KbViewUpsertParams, KbViewUpsertResult,
};
use crate::methods::AcpRegistryPrepareParams;
use crate::methods::AcpRegistryPrepareResult;
use crate::methods::AgentCreateParams;
use crate::methods::AgentCreateSource;
use crate::methods::AgentMutationResult;
use crate::methods::AgentResetParams;
use crate::methods::{
    AcpRegistryInstallParams, AcpRegistryInstallResult, AcpRegistryListParams,
    AcpRegistryListResult, AcpRegistryUninstallParams, AcpRegistryUninstallResult,
    AgentAuthCancelParams, AgentAuthCancelResult, AgentAuthLogoutParams, AgentAuthLogoutResult,
    AgentAuthRespondParams, AgentAuthStartParams, AgentAuthStatusParams, AgentCatalogResult,
    AgentConfigureParams, AgentConfigureResult, AgentDefaultsGetResult, AgentDefaultsSetParams,
    AgentDefaultsSetResult, AgentDeleteParams, AgentDeleteResult, AgentDriverInfo, AgentListResult,
    AgentProbeParams, AgentProbeResult, AgentUsageCheckParams, AgentUsageCheckResult,
    AgentVersionCheckParams, AgentVersionCheckResult, AgentVersionUpdateParams,
    AgentVersionUpdateResult, AttachmentReadParams, AttachmentReadResult, AttachmentUploadParams,
    AttachmentUploadResult, BotTerminalOpenParams, CapabilitiesChangedParams,
    CheckpointCreateParams, CheckpointCreateResult, CheckpointDiffParams, CheckpointDiffResult,
    CheckpointListParams, CheckpointListResult, CheckpointRestoreParams, CheckpointRestoreResult,
    CommandReceiptParams, CommandReceiptResult, DESKTOP_ONLY_METHODS, DevicesListResult,
    DevicesRevokeParams, DevicesRevokeResult, HostSetNameParams, HostSetNameResult,
    HostStatusResult, MOBILE_ALLOWED_METHODS, McpDeleteParams, McpDeleteResult, McpImportParams,
    McpImportResult, McpListParams, McpListResult, McpProbeParams, McpProbeResult, McpToggleParams,
    McpToggleResult, McpUpsertParams, McpUpsertResult, PairingCancelParams, PairingCancelResult,
    PairingConfirmParams, PairingConfirmResult, PairingStartParams, PairingStartResult,
    PairingViewResult, ProjectAddParams, ProjectAddResult, ProjectChangedParams, ProjectListParams,
    ProjectListResult, ProjectRemoveParams, ProjectRemoveResult, PushRegisterParams,
    PushRegisterResult, PushUnregisterParams, PushUnregisterResult, RESERVED_EXTENSION_NAMESPACES,
    RelayAcknowledgeParams, RelayAcknowledgeResult, RelayClearResult, RelayTestAndSaveParams,
    RelayTestAndSaveResult, RelayViewResult, RequestDetailsParams, RequestDetailsResult,
    RequestPendingParams, RequestResolvedParams, RunAnswerQuestionParams, RunAnswerQuestionResult,
    RunInterruptParams, RunInterruptResult, RunRespondApprovalParams, RunRespondApprovalResult,
    RunStartParams, RunStartResult, RunSteerParams, RunSteerResult, SkillDeleteParams,
    SkillDeleteResult, SkillImportParams, SkillImportResult, SkillListParams, SkillListResult,
    SkillReadParams, SkillReadResult, SkillToggleParams, SkillToggleResult, SkillUpsertParams,
    SkillUpsertResult, SubagentDeleteParams, SubagentDeleteResult, SubagentListResult,
    SubagentUpsertParams, SubagentUpsertResult, TerminalCloseParams, TerminalCloseResult,
    TerminalExitNotification, TerminalOpenParams, TerminalOpenResult, TerminalOutputNotification,
    TerminalResizeParams, TerminalResizeResult, TerminalWriteParams, TerminalWriteResult,
    ThreadChangedParams, ThreadCompactParams, ThreadCompactResult, ThreadContextUsageParams,
    ThreadCreateParams, ThreadCreateResult, ThreadDeltaParams, ThreadDraftOptionsParams,
    ThreadDraftOptionsResult, ThreadEventParams, ThreadEventsParams, ThreadEventsResult,
    ThreadForkParams, ThreadForkResult, ThreadListParams, ThreadListResult,
    ThreadListSubagentsParams, ThreadListSubagentsResult, ThreadRewindParams, ThreadRewindResult,
    ThreadRewoundParams, ThreadSubscribeParams, ThreadSubscribeResult, ThreadUnsubscribeParams,
    ThreadUnsubscribeResult, ThreadUpdateParams, ThreadUpdateResult, UsageSummaryParams,
    UsageSummaryResult, WorktreeCreateParams, WorktreeCreateResult, WorktreeListParams,
    WorktreeListResult, WorktreeRemoveParams, WorktreeRemoveResult, desktop_only, notifications,
    shared,
};
use crate::noise::{
    FINGERPRINT_HEX_LEN, NOISE_DEFAULT_PROLOGUE, NOISE_PROTOCOL_NAME, PAIRING_CHECK_DOMAIN,
    STATIC_KEY_B64URL_LEN, STATIC_KEY_BYTES,
};
use crate::pairing::{
    DESKTOP_PAIR_TYPE, DESKTOP_PAIR_URI_PREFIX, DesktopPairPayload, HANDSHAKE_STEP_TIMEOUT_SECS,
    HandshakeControlFrame, HandshakeStage, MOBILE_PAIR_TYPE, MOBILE_QR_MAX_BYTES,
    MobilePairPayload, NoiseMsg0Payload, NoiseMsg1Payload, PAIRING_DEFAULT_TTL_SECS,
    PAIRING_PAYLOAD_VERSION, TransportChannel,
};
use crate::relay::{
    RELAY_CAPABILITY_APNS, RELAY_CAPABILITY_STATUS, RELAY_DEFAULT_PORT,
    RELAY_FIRST_FRAME_TIMEOUT_SECS, RELAY_HEALTH_PATH, RELAY_HEARTBEAT_SECONDS,
    RELAY_HEARTBEAT_TIMEOUT_SECONDS, RELAY_MAX_CONTROL_FRAME_BYTES,
    RELAY_MAX_HOST_BINARY_FRAME_BYTES, RELAY_MAX_PEERS_PER_HOST, RELAY_MAX_WATCHERS_PER_HOST,
    RELAY_PROTOCOL_VERSION, RELAY_SESSION_PREFIX_BYTES, RELAY_WS_PATH, RelayApnsEnvironment,
    RelayApnsExtension, RelayControlFrame, RelayExtensions, RelayHealthResponse,
    RelayHostLifecycleState, RelayHostStatusState, RelayProbeStatus, RelayPushStatus,
    RelayResultStatus,
};
use crate::rpc::{
    ErrorCode, JSONRPC_VERSION, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest,
    RpcSuccess,
};
use crate::{
    DESKTOP_MAX_MESSAGE_BYTES, FRAGMENT_HEADER_BYTES, MAX_FRAGMENT_CHUNK_BYTES,
    MAX_NOISE_CIPHERTEXT_BYTES, MAX_NOISE_PLAINTEXT_BYTES, MAX_PROTOCOL_VERSION,
    MIN_PROTOCOL_VERSION, MOBILE_MAX_MESSAGE_BYTES, NOISE_AEAD_TAG_BYTES, PROTOCOL_VERSION,
};

/// Relative path (from the `pigcode/` workspace root) of the exported Draft 2020-12 JSON Schema.
pub const PROTOCOL_SCHEMA_RELATIVE_PATH: &str =
    "crates/pigcode-protocol/fixtures/generated/protocol-v1.schema.json";

/// Relative path (from the `pigcode/` workspace root) of the Dart protocol package barrel library.
pub const DART_BARREL_RELATIVE_PATH: &str =
    "apps/mobile/packages/pigcode_protocol_dart/lib/pigcode_protocol.dart";

/// Relative directory (from the `pigcode/` workspace root) of generated Dart model sources.
pub const DART_SRC_RELATIVE_DIR: &str = "apps/mobile/packages/pigcode_protocol_dart/lib/src";

/// Canonical `$id` URI embedded in the exported Draft 2020-12 JSON Schema.
pub const PROTOCOL_SCHEMA_ID: &str = "https://pigcode.dev/schemas/protocol-v1.schema.json";

/// Returns the protocol version targeted by the schema exporter.
#[must_use]
pub const fn schema_protocol_version() -> u32 {
    PROTOCOL_VERSION
}

/// Returns the default `pigcode/` workspace root resolved from `CARGO_MANIFEST_DIR`.
#[must_use]
pub fn default_workspace_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest_dir.to_path_buf())
}

/// A single generated artifact relative to the `pigcode/` workspace root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedFile {
    pub relative_path: String,
    pub contents: String,
}

/// Summary of differences detected by [`check_workspace`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriftReport {
    pub missing: Vec<String>,
    pub modified: Vec<String>,
    pub unexpected: Vec<String>,
}

impl DriftReport {
    /// Returns `true` when every generated artifact exists and matches byte-for-byte with no stale files.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.modified.is_empty() && self.unexpected.is_empty()
    }
}

/// Errors returned while generating, writing, or checking schema and Dart 3 artifacts.
#[derive(Debug, Error)]
pub enum SchemaExportError {
    #[error("failed to serialize JSON schema: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("unsupported or malformed JSON schema for `{name}`: {reason}")]
    InvalidSchema { name: String, reason: String },
    #[error("unmapped schema definition `{name}` has no target Dart module")]
    UnmappedDefinition { name: String },
}

/// Complete catalog of every Pigcode v1 protocol type registered into Draft 2020-12 JSON Schema.
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ProtocolV1Schema {
    // --- rpc.rs ---
    error_code: ErrorCode,
    rpc_request: RpcRequest,
    rpc_success: RpcSuccess,
    rpc_error: RpcError,
    rpc_failure: RpcFailure,
    rpc_notification: RpcNotification,
    rpc_message: RpcMessage,

    // --- domain.rs ---
    host_id: HostId,
    device_id: DeviceId,
    project_id: ProjectId,
    thread_id: ThreadId,
    run_id: RunId,
    request_id: RequestId,
    worktree_id: WorktreeId,
    checkpoint_id: CheckpointId,
    command_id: CommandId,
    attachment_id: AttachmentId,
    image_attachment_ref: ImageAttachmentRef,
    device_role: DeviceRole,
    device_platform: DevicePlatform,
    device_summary: DeviceSummary,
    host_summary: HostSummary,
    thread_status: ThreadStatus,
    run_status: RunStatus,
    permission_mode: PermissionMode,
    pending_request_kind: PendingRequestKind,
    approval_decision: ApprovalDecision,
    request_action_state: RequestActionState,
    checkpoint_phase: CheckpointPhase,
    notice_level: NoticeLevel,
    delta_kind: DeltaKind,
    plan_step_status: PlanStepStatus,
    plan_step: PlanStep,
    worktree_status: WorktreeStatus,
    project_summary: ProjectSummary,
    thread_summary: ThreadSummary,
    run_summary: RunSummary,
    approval_payload: ApprovalPayload,
    question_option: QuestionOption,
    question_item: QuestionItem,
    question_answer: QuestionAnswer,
    pending_request_view: PendingRequestView,
    thread_event: ThreadEvent,
    thread_event_payload: ThreadEventPayload,
    delegated_task_status: DelegatedTaskStatus,
    delegated_task_work_state: DelegatedTaskWorkState,
    delegated_task_view: DelegatedTaskView,
    subagent_profile: SubagentProfile,
    model_effort_option: ModelEffortOption,
    agent_model_option: AgentModelOption,
    agent_instance_origin: AgentInstanceOrigin,
    agent_auth_state: AgentAuthState,
    agent_auth_phase: AgentAuthPhase,
    agent_auth_status_result: AgentAuthStatusResult,
    agent_install_method: AgentInstallMethod,
    agent_version_status: AgentVersionStatus,
    agent_version_info: AgentVersionInfo,
    agent_usage_window_kind: AgentUsageWindowKind,
    agent_usage_unavailable_reason: AgentUsageUnavailableReason,
    agent_usage_window: AgentUsageWindow,
    agent_usage_limits: AgentUsageLimits,
    agent_model_usage_summary: AgentModelUsageSummary,
    agent_local_usage_summary: AgentLocalUsageSummary,
    agent_instance_usage_snapshot: AgentInstanceUsageSnapshot,
    usage_range: UsageRange,
    usage_log_sort_by: UsageLogSortBy,
    usage_kpi_summary: UsageKpiSummary,
    usage_bucket_slice: UsageBucketSlice,
    usage_time_bucket: UsageTimeBucket,
    usage_instance_breakdown: UsageInstanceBreakdown,
    usage_model_breakdown: UsageModelBreakdown,
    usage_log_entry: UsageLogEntry,
    thread_context_usage_source: ThreadContextUsageSource,
    thread_context_usage: ThreadContextUsage,
    agent_model_selection: AgentModelSelection,
    agent_defaults_config: AgentDefaultsConfig,
    agent_fallback_notice: AgentFallbackNotice,
    agent_config_summary: AgentConfigSummary,
    agent_instance_option: AgentInstanceOption,
    worktree_summary: WorktreeSummary,
    checkpoint_summary: CheckpointSummary,
    command_receipt: CommandReceipt,
    capability_change_kind: CapabilityChangeKind,
    mcp_transport: McpTransport,
    mcp_server_scope: McpServerScope,
    mcp_server_source: McpServerSource,
    mcp_tool_summary: McpToolSummary,
    mcp_probe_summary: McpProbeSummary,
    mcp_server_entry: McpServerEntry,
    mcp_discovered_file: McpDiscoveredFile,
    skill_scope: SkillScope,
    skill_source: SkillSource,
    skill_summary: SkillSummary,
    skill_detail: SkillDetail,
    skill_ref: SkillRef,
    acp_distribution_kind: AcpDistributionKind,
    acp_auth_method_summary: AcpAuthMethodSummary,
    acp_probe_capabilities: AcpProbeCapabilities,
    acp_probe_result: AcpProbeResult,
    acp_registry_entry: AcpRegistryEntry,
    host_event: HostEvent,

    // --- methods.rs (shared) ---
    host_status_result: HostStatusResult,
    relay_acknowledge_params: RelayAcknowledgeParams,
    relay_acknowledge_result: RelayAcknowledgeResult,
    project_list_params: ProjectListParams,
    project_list_result: ProjectListResult,
    thread_list_params: ThreadListParams,
    thread_list_result: ThreadListResult,
    thread_list_subagents_params: ThreadListSubagentsParams,
    thread_list_subagents_result: ThreadListSubagentsResult,
    thread_draft_options_params: ThreadDraftOptionsParams,
    thread_draft_options_result: ThreadDraftOptionsResult,
    thread_create_params: ThreadCreateParams,
    thread_create_result: ThreadCreateResult,
    thread_update_params: ThreadUpdateParams,
    thread_update_result: ThreadUpdateResult,
    thread_subscribe_params: ThreadSubscribeParams,
    thread_subscribe_result: ThreadSubscribeResult,
    thread_unsubscribe_params: ThreadUnsubscribeParams,
    thread_unsubscribe_result: ThreadUnsubscribeResult,
    thread_events_params: ThreadEventsParams,
    thread_events_result: ThreadEventsResult,
    thread_rewind_params: ThreadRewindParams,
    thread_rewind_result: ThreadRewindResult,
    thread_fork_params: ThreadForkParams,
    thread_fork_result: ThreadForkResult,
    thread_compact_params: ThreadCompactParams,
    thread_compact_result: ThreadCompactResult,
    run_start_params: RunStartParams,
    run_start_result: RunStartResult,
    run_interrupt_params: RunInterruptParams,
    run_interrupt_result: RunInterruptResult,
    run_steer_params: RunSteerParams,
    run_steer_result: RunSteerResult,
    command_receipt_params: CommandReceiptParams,
    command_receipt_result: CommandReceiptResult,
    request_details_params: RequestDetailsParams,
    request_details_result: RequestDetailsResult,
    run_respond_approval_params: RunRespondApprovalParams,
    run_respond_approval_result: RunRespondApprovalResult,
    run_answer_question_params: RunAnswerQuestionParams,
    run_answer_question_result: RunAnswerQuestionResult,
    mcp_list_params: McpListParams,
    mcp_list_result: McpListResult,
    skill_list_params: SkillListParams,
    skill_list_result: SkillListResult,
    push_register_params: PushRegisterParams,
    push_register_result: PushRegisterResult,
    push_unregister_params: PushUnregisterParams,
    push_unregister_result: PushUnregisterResult,
    terminal_open_params: TerminalOpenParams,
    bot_terminal_open_params: BotTerminalOpenParams,
    terminal_open_result: TerminalOpenResult,
    terminal_write_params: TerminalWriteParams,
    terminal_write_result: TerminalWriteResult,
    terminal_resize_params: TerminalResizeParams,
    terminal_resize_result: TerminalResizeResult,
    terminal_close_params: TerminalCloseParams,
    terminal_close_result: TerminalCloseResult,

    // --- methods.rs (notifications) ---
    project_changed_params: ProjectChangedParams,
    thread_changed_params: ThreadChangedParams,
    thread_event_params: ThreadEventParams,
    thread_delta_params: ThreadDeltaParams,
    thread_context_usage_params: ThreadContextUsageParams,
    thread_rewound_params: ThreadRewoundParams,
    request_pending_params: RequestPendingParams,
    request_resolved_params: RequestResolvedParams,
    capabilities_changed_params: CapabilitiesChangedParams,
    terminal_output_notification: TerminalOutputNotification,
    terminal_exit_notification: TerminalExitNotification,

    // --- methods.rs (desktop-only) ---
    project_add_params: ProjectAddParams,
    project_add_result: ProjectAddResult,
    project_remove_params: ProjectRemoveParams,
    project_remove_result: ProjectRemoveResult,
    worktree_list_params: WorktreeListParams,
    worktree_list_result: WorktreeListResult,
    worktree_create_params: WorktreeCreateParams,
    worktree_create_result: WorktreeCreateResult,
    worktree_remove_params: WorktreeRemoveParams,
    worktree_remove_result: WorktreeRemoveResult,
    checkpoint_list_params: CheckpointListParams,
    checkpoint_list_result: CheckpointListResult,
    checkpoint_create_params: CheckpointCreateParams,
    checkpoint_create_result: CheckpointCreateResult,
    checkpoint_diff_params: CheckpointDiffParams,
    checkpoint_diff_result: CheckpointDiffResult,
    checkpoint_restore_params: CheckpointRestoreParams,
    checkpoint_restore_result: CheckpointRestoreResult,
    relay_view_result: RelayViewResult,
    relay_test_and_save_params: RelayTestAndSaveParams,
    relay_test_and_save_result: RelayTestAndSaveResult,
    relay_clear_result: RelayClearResult,
    pairing_start_params: PairingStartParams,
    pairing_start_result: PairingStartResult,
    pairing_confirm_params: PairingConfirmParams,
    pairing_confirm_result: PairingConfirmResult,
    pairing_cancel_params: PairingCancelParams,
    pairing_cancel_result: PairingCancelResult,
    pairing_view_result: PairingViewResult,
    devices_list_result: DevicesListResult,
    devices_revoke_params: DevicesRevokeParams,
    devices_revoke_result: DevicesRevokeResult,
    host_set_name_params: HostSetNameParams,
    host_set_name_result: HostSetNameResult,
    agent_catalog_result: AgentCatalogResult,
    agent_driver_info: AgentDriverInfo,
    agent_create_params: AgentCreateParams,
    agent_create_source: AgentCreateSource,
    agent_mutation_result: AgentMutationResult,
    agent_reset_params: AgentResetParams,
    acp_registry_prepare_params: AcpRegistryPrepareParams,
    acp_registry_prepare_result: AcpRegistryPrepareResult,
    agent_list_result: AgentListResult,
    agent_configure_params: AgentConfigureParams,
    agent_configure_result: AgentConfigureResult,
    attachment_upload_params: AttachmentUploadParams,
    attachment_upload_result: AttachmentUploadResult,
    attachment_read_params: AttachmentReadParams,
    attachment_read_result: AttachmentReadResult,
    mcp_upsert_params: McpUpsertParams,
    mcp_upsert_result: McpUpsertResult,
    mcp_toggle_params: McpToggleParams,
    mcp_toggle_result: McpToggleResult,
    mcp_delete_params: McpDeleteParams,
    mcp_delete_result: McpDeleteResult,
    mcp_probe_params: McpProbeParams,
    mcp_probe_result: McpProbeResult,
    mcp_import_params: McpImportParams,
    mcp_import_result: McpImportResult,
    skill_read_params: SkillReadParams,
    skill_read_result: SkillReadResult,
    skill_upsert_params: SkillUpsertParams,
    skill_upsert_result: SkillUpsertResult,
    skill_toggle_params: SkillToggleParams,
    skill_toggle_result: SkillToggleResult,
    skill_delete_params: SkillDeleteParams,
    skill_delete_result: SkillDeleteResult,
    skill_import_params: SkillImportParams,
    skill_import_result: SkillImportResult,
    agent_delete_params: AgentDeleteParams,
    agent_delete_result: AgentDeleteResult,
    agent_probe_params: AgentProbeParams,
    agent_probe_result: AgentProbeResult,
    acp_registry_list_params: AcpRegistryListParams,
    acp_registry_list_result: AcpRegistryListResult,
    acp_registry_install_params: AcpRegistryInstallParams,
    acp_registry_install_result: AcpRegistryInstallResult,
    acp_registry_uninstall_params: AcpRegistryUninstallParams,
    acp_registry_uninstall_result: AcpRegistryUninstallResult,
    agent_auth_start_params: AgentAuthStartParams,
    agent_auth_status_params: AgentAuthStatusParams,
    agent_auth_respond_params: AgentAuthRespondParams,
    agent_auth_cancel_params: AgentAuthCancelParams,
    agent_auth_cancel_result: AgentAuthCancelResult,
    agent_auth_logout_params: AgentAuthLogoutParams,
    agent_auth_logout_result: AgentAuthLogoutResult,
    agent_version_check_params: AgentVersionCheckParams,
    agent_version_check_result: AgentVersionCheckResult,
    agent_version_update_params: AgentVersionUpdateParams,
    agent_version_update_result: AgentVersionUpdateResult,
    agent_usage_check_params: AgentUsageCheckParams,
    agent_usage_check_result: AgentUsageCheckResult,
    usage_summary_params: UsageSummaryParams,
    usage_summary_result: UsageSummaryResult,
    agent_defaults_get_result: AgentDefaultsGetResult,
    agent_defaults_set_params: AgentDefaultsSetParams,
    agent_defaults_set_result: AgentDefaultsSetResult,
    subagent_list_result: SubagentListResult,
    subagent_upsert_params: SubagentUpsertParams,
    subagent_upsert_result: SubagentUpsertResult,
    subagent_delete_params: SubagentDeleteParams,
    subagent_delete_result: SubagentDeleteResult,

    // --- relay.rs ---
    relay_health_response: RelayHealthResponse,
    relay_probe_status: RelayProbeStatus,
    relay_result_status: RelayResultStatus,
    relay_host_lifecycle_state: RelayHostLifecycleState,
    relay_host_status_state: RelayHostStatusState,
    relay_apns_environment: RelayApnsEnvironment,
    relay_apns_extension: RelayApnsExtension,
    relay_extensions: RelayExtensions,
    relay_push_status: RelayPushStatus,
    relay_control_frame: RelayControlFrame,

    // --- pairing.rs ---
    handshake_stage: HandshakeStage,
    transport_channel: TransportChannel,
    mobile_pair_payload: MobilePairPayload,
    desktop_pair_payload: DesktopPairPayload,
    noise_msg0_payload: NoiseMsg0Payload,
    noise_msg1_payload: NoiseMsg1Payload,
    handshake_control_frame: HandshakeControlFrame,

    // --- admin.rs ---
    host_lock_record: HostLockRecord,
    admin_error_code: AdminErrorCode,
    admin_error: AdminError,
    admin_request: AdminRequest,
    admin_response: AdminResponse,
    host_stop_params: HostStopParams,
    host_stop_result: HostStopResult,

    // --- bots.rs ---
    bot_id: BotId,
    bot_item_id: BotItemId,
    bot_routine_id: BotRoutineId,
    bot_routine_run_id: BotRoutineRunId,
    bot_permission_level: BotPermissionLevel,
    bot_external_action_policy: BotExternalActionPolicy,
    bot_unattended_policy: BotUnattendedPolicy,
    bot_code_worktree_mode: BotCodeWorktreeMode,
    bot_memory_mode: BotMemoryMode,
    bot_thread_kind: BotThreadKind,
    bot_task_state: BotTaskState,
    bot_item_status: BotItemStatus,
    bot_routine_trigger_kind: BotRoutineTriggerKind,
    bot_routine_session_mode: BotRoutineSessionMode,
    bot_routine_missed_policy: BotRoutineMissedPolicy,
    bot_routine_run_status: BotRoutineRunStatus,
    initiator_kind: InitiatorKind,
    bot_avatar_config: BotAvatarConfig,
    bot_backup_model: BotBackupModel,
    bot_tool_grants: BotToolGrants,
    bot_notify_policy: BotNotifyPolicy,
    bot_item_question: BotItemQuestion,
    bot_summary: BotSummary,
    bot_detail: BotDetail,
    bot_task_summary: BotTaskSummary,
    bot_item_summary: BotItemSummary,
    bot_routine_summary: BotRoutineSummary,
    bot_routine_run_summary: BotRoutineRunSummary,
    bot_estop_status: BotEstopStatus,
    bot_list_params: BotListParams,
    bot_list_result: BotListResult,
    bot_get_params: BotGetParams,
    bot_get_result: BotGetResult,
    bot_create_params: BotCreateParams,
    bot_create_result: BotCreateResult,
    bot_update_params: BotUpdateParams,
    bot_update_result: BotUpdateResult,
    bot_delete_params: BotDeleteParams,
    bot_delete_result: BotDeleteResult,
    bot_doc_read_params: BotDocReadParams,
    bot_doc_read_result: BotDocReadResult,
    bot_doc_write_params: BotDocWriteParams,
    bot_doc_write_result: BotDocWriteResult,
    bot_task_list_params: BotTaskListParams,
    bot_task_list_result: BotTaskListResult,
    bot_task_create_params: BotTaskCreateParams,
    bot_task_create_result: BotTaskCreateResult,
    bot_task_archive_params: BotTaskArchiveParams,
    bot_task_archive_result: BotTaskArchiveResult,
    bot_task_rename_params: BotTaskRenameParams,
    bot_workspace_params: BotWorkspaceParams,
    bot_workspace_result: BotWorkspaceResult,
    bot_item_list_params: BotItemListParams,
    bot_item_list_result: BotItemListResult,
    bot_item_answer_params: BotItemAnswerParams,
    bot_item_answer_result: BotItemAnswerResult,
    bot_item_snooze_params: BotItemSnoozeParams,
    bot_item_snooze_result: BotItemSnoozeResult,
    bot_routine_list_params: BotRoutineListParams,
    bot_routine_list_result: BotRoutineListResult,
    bot_routine_upsert_params: BotRoutineUpsertParams,
    bot_routine_upsert_result: BotRoutineUpsertResult,
    bot_routine_toggle_params: BotRoutineToggleParams,
    bot_routine_toggle_result: BotRoutineToggleResult,
    bot_routine_id_params: BotRoutineIdParams,
    bot_routine_run_now_result: BotRoutineRunNowResult,
    bot_routine_delete_result: BotRoutineDeleteResult,
    bot_estop_set_params: BotEstopSetParams,
    host_desktop_activity_params: HostDesktopActivityParams,
    host_desktop_activity_result: HostDesktopActivityResult,
    bot_changed_params: BotChangedParams,
    bot_task_changed_params: BotTaskChangedParams,
    bot_item_changed_params: BotItemChangedParams,
    bot_routine_run_changed_params: BotRoutineRunChangedParams,
    bot_estop_changed_params: BotEstopChangedParams,
    bot_learning_id: BotLearningId,
    bot_learning_kind: BotLearningKind,
    bot_learning_status: BotLearningStatus,
    bot_learning_proposal: BotLearningProposal,
    bot_skill_summary: BotSkillSummary,
    bot_learning_list_params: BotLearningListParams,
    bot_learning_list_result: BotLearningListResult,
    bot_learning_review_params: BotLearningReviewParams,
    bot_learning_review_result: BotLearningReviewResult,
    bot_learning_decide_params: BotLearningDecideParams,
    bot_learning_decide_result: BotLearningDecideResult,
    bot_learning_clear_guards_params: BotLearningClearGuardsParams,
    bot_learning_clear_guards_result: BotLearningClearGuardsResult,
    bot_skill_list_params: BotSkillListParams,
    bot_skill_list_result: BotSkillListResult,
    bot_skill_delete_params: BotSkillDeleteParams,
    bot_skill_delete_result: BotSkillDeleteResult,
    bot_learning_changed_params: BotLearningChangedParams,
    bot_connector_id: BotConnectorId,
    bot_connector_event_id: BotConnectorEventId,
    bot_connector_kind: BotConnectorKind,
    bot_connector_transport: BotConnectorTransport,
    bot_connector_connection_state: BotConnectorConnectionState,
    bot_connector_pairing_status: BotConnectorPairingStatus,
    bot_connector_direction: BotConnectorDirection,
    bot_connector_event_status: BotConnectorEventStatus,
    bot_connector_summary: BotConnectorSummary,
    bot_connector_event_summary: BotConnectorEventSummary,
    bot_connector_pairing_summary: BotConnectorPairingSummary,
    bot_connector_list_params: BotConnectorListParams,
    bot_connector_list_result: BotConnectorListResult,
    bot_connector_upsert_params: BotConnectorUpsertParams,
    bot_connector_upsert_result: BotConnectorUpsertResult,
    bot_connector_delete_params: BotConnectorDeleteParams,
    bot_connector_delete_result: BotConnectorDeleteResult,
    bot_connector_test_params: BotConnectorTestParams,
    bot_connector_test_result: BotConnectorTestResult,
    bot_connector_events_params: BotConnectorEventsParams,
    bot_connector_events_result: BotConnectorEventsResult,
    bot_connector_dispatch_inbound_params: BotConnectorDispatchInboundParams,
    bot_connector_dispatch_inbound_result: BotConnectorDispatchInboundResult,
    bot_connector_changed_params: BotConnectorChangedParams,
    bot_connector_pairing_list_params: BotConnectorPairingListParams,
    bot_connector_pairing_list_result: BotConnectorPairingListResult,
    bot_connector_pairing_resolve_params: BotConnectorPairingResolveParams,
    bot_connector_pairing_resolve_result: BotConnectorPairingResolveResult,
    bot_connector_pairing_changed_params: BotConnectorPairingChangedParams,
    bot_channel_id: BotChannelId,
    bot_channel_message_id: BotChannelMessageId,
    bot_channel_author_kind: BotChannelAuthorKind,
    bot_channel_summary: BotChannelSummary,
    bot_channel_message: BotChannelMessage,
    bot_channel_list_params: BotChannelListParams,
    bot_channel_list_result: BotChannelListResult,
    bot_channel_create_params: BotChannelCreateParams,
    bot_channel_create_result: BotChannelCreateResult,
    bot_channel_update_params: BotChannelUpdateParams,
    bot_channel_update_result: BotChannelUpdateResult,
    bot_channel_delete_params: BotChannelDeleteParams,
    bot_channel_delete_result: BotChannelDeleteResult,
    bot_channel_messages_params: BotChannelMessagesParams,
    bot_channel_messages_result: BotChannelMessagesResult,
    bot_channel_send_params: BotChannelSendParams,
    bot_channel_send_result: BotChannelSendResult,
    bot_channel_changed_params: BotChannelChangedParams,
    bot_channel_message_appended_params: BotChannelMessageAppendedParams,
    bot_channel_dispatch_status: BotChannelDispatchStatus,
    bot_channel_dispatch: BotChannelDispatch,
    bot_channel_dispatch_changed_params: BotChannelDispatchChangedParams,
    bot_channel_retry_params: BotChannelRetryParams,
    bot_channel_retry_result: BotChannelRetryResult,
    bot_topic_new_params: BotTopicNewParams,
    bot_topic_new_result: BotTopicNewResult,
    // --- kb.rs ---
    kb_id: KbId,
    kb_snapshot_id: KbSnapshotId,
    kb_trash_id: KbTrashId,
    kb_agent_policy: KbAgentPolicy,
    kb_change_kind: KbChangeKind,
    kb_note_change_kind: KbNoteChangeKind,
    kb_schema_change_kind: KbSchemaChangeKind,
    kb_field_kind: KbFieldKind,
    kb_diagnostic_kind: KbDiagnosticKind,
    kb_view_layout: KbViewLayout,
    kb_filter_op: KbFilterOp,
    kb_sort_direction: KbSortDirection,
    kb_link_kind: KbLinkKind,
    kb_anchor_kind: KbAnchorKind,
    kb_snapshot_reason: KbSnapshotReason,
    kb_trash_item_kind: KbTrashItemKind,
    kb_tree_node_kind: KbTreeNodeKind,
    kb_asset_strategy: KbAssetStrategy,
    kb_import_source_kind: KbImportSourceKind,
    kb_project_mount: KbProjectMount,
    kb_summary: KbSummary,
    kb_asset_config: KbAssetConfig,
    kb_daily_notes_config: KbDailyNotesConfig,
    kb_inbox_config: KbInboxConfig,
    kb_links_config: KbLinksConfig,
    kb_manifest: KbManifest,
    kb_select_option: KbSelectOption,
    kb_field_def: KbFieldDef,
    kb_note_type: KbNoteType,
    kb_property_diagnostic: KbPropertyDiagnostic,
    kb_note_source: KbNoteSource,
    kb_anchor: KbAnchor,
    kb_tree_node: KbTreeNode,
    kb_note_summary: KbNoteSummary,
    kb_note_detail: KbNoteDetail,
    kb_conflict_detail: KbConflictDetail,
    kb_view_source: KbViewSource,
    kb_filter_expr: KbFilterExpr,
    kb_sort_rule: KbSortRule,
    kb_data_view: KbDataView,
    kb_view_row: KbViewRow,
    kb_view_group: KbViewGroup,
    kb_view_query_result: KbViewQueryResult,
    kb_backlink_item: KbBacklinkItem,
    kb_outlink_item: KbOutlinkItem,
    kb_graph_node: KbGraphNode,
    kb_graph_edge: KbGraphEdge,
    kb_graph_cluster: KbGraphCluster,
    kb_graph_result: KbGraphResult,
    kb_mention_scope: KbMentionScope,
    kb_search_passage: KbSearchPassage,
    kb_search_query: KbSearchQuery,
    kb_search_hit: KbSearchHit,
    kb_snapshot_summary: KbSnapshotSummary,
    kb_trash_item: KbTrashItem,
    kb_template_summary: KbTemplateSummary,
    kb_bookmark_item: KbBookmarkItem,
    kb_asset_summary: KbAssetSummary,
    kb_distill_draft: KbDistillDraft,
    kb_import_report: KbImportReport,
    kb_create_params: KbCreateParams,
    kb_create_result: KbCreateResult,
    kb_register_params: KbRegisterParams,
    kb_register_result: KbRegisterResult,
    kb_unregister_params: KbUnregisterParams,
    kb_unregister_result: KbUnregisterResult,
    kb_configure_params: KbConfigureParams,
    kb_configure_result: KbConfigureResult,
    kb_mount_project_params: KbMountProjectParams,
    kb_mount_project_result: KbMountProjectResult,
    kb_unmount_project_params: KbUnmountProjectParams,
    kb_unmount_project_result: KbUnmountProjectResult,
    kb_reindex_params: KbReindexParams,
    kb_reindex_result: KbReindexResult,
    kb_import_external_params: KbImportExternalParams,
    kb_import_external_result: KbImportExternalResult,
    kb_list_params: KbListParams,
    kb_list_result: KbListResult,
    kb_tree_params: KbTreeParams,
    kb_tree_result: KbTreeResult,
    kb_subscribe_params: KbSubscribeParams,
    kb_subscribe_result: KbSubscribeResult,
    kb_unsubscribe_params: KbUnsubscribeParams,
    kb_unsubscribe_result: KbUnsubscribeResult,
    kb_note_read_params: KbNoteReadParams,
    kb_note_read_result: KbNoteReadResult,
    kb_note_create_params: KbNoteCreateParams,
    kb_note_create_result: KbNoteCreateResult,
    kb_note_update_params: KbNoteUpdateParams,
    kb_note_update_result: KbNoteUpdateResult,
    kb_note_rename_params: KbNoteRenameParams,
    kb_note_rename_result: KbNoteRenameResult,
    kb_note_delete_params: KbNoteDeleteParams,
    kb_note_delete_result: KbNoteDeleteResult,
    kb_note_restore_params: KbNoteRestoreParams,
    kb_note_restore_result: KbNoteRestoreResult,
    kb_trash_list_params: KbTrashListParams,
    kb_trash_list_result: KbTrashListResult,
    kb_trash_purge_params: KbTrashPurgeParams,
    kb_trash_purge_result: KbTrashPurgeResult,
    kb_history_list_params: KbHistoryListParams,
    kb_history_list_result: KbHistoryListResult,
    kb_history_diff_params: KbHistoryDiffParams,
    kb_history_diff_result: KbHistoryDiffResult,
    kb_history_restore_params: KbHistoryRestoreParams,
    kb_history_restore_result: KbHistoryRestoreResult,
    kb_search_params: KbSearchParams,
    kb_search_result: KbSearchResult,
    kb_links_backlinks_params: KbLinksBacklinksParams,
    kb_links_backlinks_result: KbLinksBacklinksResult,
    kb_links_outlinks_params: KbLinksOutlinksParams,
    kb_links_outlinks_result: KbLinksOutlinksResult,
    kb_graph_local_params: KbGraphLocalParams,
    kb_graph_global_params: KbGraphGlobalParams,
    kb_type_list_params: KbTypeListParams,
    kb_type_list_result: KbTypeListResult,
    kb_type_upsert_params: KbTypeUpsertParams,
    kb_type_upsert_result: KbTypeUpsertResult,
    kb_type_delete_params: KbTypeDeleteParams,
    kb_type_delete_result: KbTypeDeleteResult,
    kb_view_list_params: KbViewListParams,
    kb_view_list_result: KbViewListResult,
    kb_view_query_params: KbViewQueryParams,
    kb_view_upsert_params: KbViewUpsertParams,
    kb_view_upsert_result: KbViewUpsertResult,
    kb_view_delete_params: KbViewDeleteParams,
    kb_view_delete_result: KbViewDeleteResult,
    kb_template_list_params: KbTemplateListParams,
    kb_template_list_result: KbTemplateListResult,
    kb_template_apply_params: KbTemplateApplyParams,
    kb_template_apply_result: KbTemplateApplyResult,
    kb_daily_open_params: KbDailyOpenParams,
    kb_daily_open_result: KbDailyOpenResult,
    kb_bookmarks_list_params: KbBookmarksListParams,
    kb_bookmarks_list_result: KbBookmarksListResult,
    kb_bookmarks_set_params: KbBookmarksSetParams,
    kb_bookmarks_set_result: KbBookmarksSetResult,
    kb_task_item: KbTaskItem,
    kb_capture_params: KbCaptureParams,
    kb_capture_result: KbCaptureResult,
    kb_task_list_params: KbTaskListParams,
    kb_task_list_result: KbTaskListResult,
    kb_task_set_due_params: KbTaskSetDueParams,
    kb_task_set_checked_params: KbTaskSetCheckedParams,
    kb_task_set_checked_result: KbTaskSetCheckedResult,
    kb_asset_upload_chunk_params: KbAssetUploadChunkParams,
    kb_asset_upload_chunk_result: KbAssetUploadChunkResult,
    kb_asset_read_chunk_params: KbAssetReadChunkParams,
    kb_asset_read_chunk_result: KbAssetReadChunkResult,
    kb_distill_preview_params: KbDistillPreviewParams,
    kb_distill_preview_result: KbDistillPreviewResult,
    kb_distill_commit_params: KbDistillCommitParams,
    kb_distill_commit_result: KbDistillCommitResult,
    kb_changed_params: KbChangedParams,
    kb_note_changed_params: KbNoteChangedParams,
    kb_schema_changed_params: KbSchemaChangedParams,
    kb_ask_scope: KbAskScope,
    kb_ask_model_state: KbAskModelState,
    kb_ask_model: KbAskModel,
    kb_ask_install_params: KbAskInstallParams,
    kb_ask_prepare_params: KbAskPrepareParams,
    kb_ask_source: KbAskSource,
    kb_ask_preview: KbAskPreview,
    kb_ask_answer_params: KbAskAnswerParams,
    kb_ask_status: KbAskStatus,
    kb_ask_claim: KbAskClaim,
    kb_ask_result: KbAskResult,
    kb_ask_open_params: KbAskOpenParams,
    kb_ask_source_state: KbAskSourceState,
    kb_ask_open_result: KbAskOpenResult,
    kb_ask_release_params: KbAskReleaseParams,
    kb_ask_release_result: KbAskReleaseResult,
    kb_manual_action: KbManualAction,
    kb_manual_target: KbManualTarget,
    kb_manual_section: KbManualSection,
    kb_manual_excerpt: KbManualExcerpt,
    kb_manual_targets_params: KbManualTargetsParams,
    kb_manual_targets_result: KbManualTargetsResult,
    kb_manual_outline_params: KbManualOutlineParams,
    kb_manual_outline: KbManualOutline,
    kb_manual_review_params: KbManualReviewParams,
    kb_manual_key: KbManualKey,
    kb_manual_review: KbManualReview,
    kb_manual_commit_params: KbManualCommitParams,
    kb_manual_receipt: KbManualReceipt,
    kb_manual_commit_result: KbManualCommitResult,
    kb_manual_revert_params: KbManualRevertParams,
    kb_manual_release_result: KbManualReleaseResult,
    kb_manual_refine_params: KbManualRefineParams,
    kb_manual_refine_result: KbManualRefineResult,
    kb_review_scope: KbReviewScope,
    kb_review_count: KbReviewCount,
    kb_review_hint: KbReviewHint,
    kb_review_link: KbReviewLink,
    kb_review_case: KbReviewCase,
    kb_review_list_params: KbReviewListParams,
    kb_review_result: KbReviewResult,
    kb_review_verify_params: KbReviewVerifyParams,
    kb_review_remove_params: KbReviewRemoveParams,
    kb_review_case_params: KbReviewCaseParams,
    kb_review_files_params: KbReviewFilesParams,
    kb_review_files_result: KbReviewFilesResult,
    kb_board_column: KbBoardColumn,
    kb_board_page: KbBoardPage,
    kb_board_page_params: KbBoardPageParams,
    kb_setup_kind: KbSetupKind,
    kb_setup_preview_params: KbSetupPreviewParams,
    kb_setup_plan: KbSetupPlan,
    kb_setup_confirm_params: KbSetupConfirmParams,
    kb_setup_result: KbSetupResult,
    kb_review_category: KbReviewCategory,
    kb_review_case_action: KbReviewCaseAction,
}

/// Builds the canonicalized Draft 2020-12 JSON Schema for all Pigcode v1 protocol types.
#[must_use]
pub fn protocol_v1_schema_value() -> Value {
    let raw = SchemaSettings::draft2020_12()
        .for_deserialize()
        .into_generator()
        .into_root_schema_for::<ProtocolV1Schema>();

    let mut value = serde_json::to_value(&raw).expect("schemars Schema must serialize to Value");
    if let Some(obj) = value.as_object_mut() {
        obj.insert(
            "$id".to_owned(),
            Value::String(PROTOCOL_SCHEMA_ID.to_owned()),
        );
        obj.insert(
            "title".to_owned(),
            Value::String("PigcodeProtocolV1".to_owned()),
        );
        obj.insert(
            "description".to_owned(),
            Value::String(
                "Canonical Pigcode v1 protocol JSON Schema (Draft 2020-12, forward-compatible)."
                    .to_owned(),
            ),
        );
        obj.insert(
            "x-protocolVersion".to_owned(),
            Value::from(PROTOCOL_VERSION),
        );
    }
    canonicalize_json(value)
}

fn protocol_v1_serialize_schema_value() -> Value {
    let raw = SchemaSettings::draft2020_12()
        .for_serialize()
        .into_generator()
        .into_root_schema_for::<ProtocolV1Schema>();
    canonicalize_json(serde_json::to_value(&raw).expect("schemars Schema must serialize to Value"))
}

/// Recursively canonicalizes a JSON value so every object has deterministically sorted keys
/// and every `"required"` keyword array is deterministically sorted.
fn canonicalize_json(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let sorted: BTreeMap<String, Value> = map
                .into_iter()
                .map(|(k, v)| {
                    let v = if k == "required" {
                        sort_string_array(v)
                    } else {
                        canonicalize_json(v)
                    };
                    (k, v)
                })
                .collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k, v);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize_json).collect()),
        other => other,
    }
}

fn sort_string_array(value: Value) -> Value {
    match value {
        Value::Array(items) => {
            if items.iter().all(Value::is_string) {
                let mut strings: Vec<String> = items
                    .into_iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                strings.sort();
                strings.dedup();
                Value::Array(strings.into_iter().map(Value::String).collect())
            } else {
                Value::Array(items.into_iter().map(canonicalize_json).collect())
            }
        }
        other => canonicalize_json(other),
    }
}

/// Renders the canonical Draft 2020-12 JSON Schema as pretty-printed UTF-8 JSON with a trailing newline.
pub fn render_protocol_v1_schema_json() -> Result<String, SchemaExportError> {
    let schema = protocol_v1_schema_value();
    let mut rendered = serde_json::to_string_pretty(&schema)?;
    rendered.push('\n');
    Ok(rendered)
}

/// Generates all protocol artifacts (JSON Schema + zero-dependency pure Dart 3 package files).
pub fn generate_all_artifacts() -> Result<Vec<GeneratedFile>, SchemaExportError> {
    let mut files = Vec::new();
    files.push(GeneratedFile {
        relative_path: PROTOCOL_SCHEMA_RELATIVE_PATH.to_owned(),
        contents: render_protocol_v1_schema_json()?,
    });
    files.extend(generate_dart_files()?);
    Ok(files)
}

/// Writes all generated JSON Schema and Dart 3 files to `workspace_root`, removing stale `.dart`
/// files inside `apps/mobile/packages/pigcode_protocol_dart/lib/src`.
pub fn export_to_workspace(workspace_root: &Path) -> Result<Vec<String>, SchemaExportError> {
    let files = generate_all_artifacts()?;
    let expected_src_files: BTreeSet<String> = files
        .iter()
        .filter_map(|f| {
            f.relative_path
                .strip_prefix(&format!("{DART_SRC_RELATIVE_DIR}/"))
                .map(str::to_owned)
        })
        .collect();

    let dart_src_dir = workspace_root.join(DART_SRC_RELATIVE_DIR);
    if dart_src_dir.is_dir() {
        let entries = fs::read_dir(&dart_src_dir).map_err(|source| SchemaExportError::Io {
            path: dart_src_dir.display().to_string(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| SchemaExportError::Io {
                path: dart_src_dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("dart")
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !expected_src_files.contains(name)
            {
                fs::remove_file(&path).map_err(|source| SchemaExportError::Io {
                    path: path.display().to_string(),
                    source,
                })?;
            }
        }
    }

    let mut written = Vec::with_capacity(files.len());
    for file in files {
        let full_path = workspace_root.join(&file.relative_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).map_err(|source| SchemaExportError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
        fs::write(&full_path, file.contents.as_bytes()).map_err(|source| {
            SchemaExportError::Io {
                path: full_path.display().to_string(),
                source,
            }
        })?;
        written.push(file.relative_path);
    }

    Ok(written)
}

/// Checks whether the workspace's generated JSON Schema and Dart 3 files match the current Rust
/// protocol definitions byte-for-byte.
pub fn check_workspace(workspace_root: &Path) -> Result<DriftReport, SchemaExportError> {
    let files = generate_all_artifacts()?;
    let mut report = DriftReport::default();

    let mut expected_src_files = BTreeSet::new();
    for file in &files {
        if let Some(name) = file
            .relative_path
            .strip_prefix(&format!("{DART_SRC_RELATIVE_DIR}/"))
        {
            expected_src_files.insert(name.to_owned());
        }

        let full_path = workspace_root.join(&file.relative_path);
        match fs::read_to_string(&full_path) {
            Ok(disk) => {
                if disk != file.contents {
                    report.modified.push(file.relative_path.clone());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                report.missing.push(file.relative_path.clone());
            }
            Err(source) => {
                return Err(SchemaExportError::Io {
                    path: full_path.display().to_string(),
                    source,
                });
            }
        }
    }

    let dart_src_dir = workspace_root.join(DART_SRC_RELATIVE_DIR);
    if dart_src_dir.is_dir() {
        let entries = fs::read_dir(&dart_src_dir).map_err(|source| SchemaExportError::Io {
            path: dart_src_dir.display().to_string(),
            source,
        })?;
        for entry in entries {
            let entry = entry.map_err(|source| SchemaExportError::Io {
                path: dart_src_dir.display().to_string(),
                source,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("dart")
                && let Some(name) = path.file_name().and_then(|n| n.to_str())
                && !expected_src_files.contains(name)
            {
                report
                    .unexpected
                    .push(format!("{DART_SRC_RELATIVE_DIR}/{name}"));
            }
        }
    }

    report.missing.sort();
    report.modified.sort();
    report.unexpected.sort();

    Ok(report)
}

// ===========================================================================
// Pure Dart 3 Schema-Driven Code Generator
// ===========================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum DartModule {
    Rpc,
    Domain,
    Methods,
    Relay,
    Pairing,
    Admin,
    Kb,
}

impl DartModule {
    const ALL: [Self; 7] = [
        Self::Rpc,
        Self::Domain,
        Self::Methods,
        Self::Relay,
        Self::Pairing,
        Self::Admin,
        Self::Kb,
    ];

    const fn file_name(self) -> &'static str {
        match self {
            Self::Rpc => "rpc.dart",
            Self::Domain => "domain.dart",
            Self::Methods => "methods.dart",
            Self::Relay => "relay.dart",
            Self::Pairing => "pairing.dart",
            Self::Admin => "admin.dart",
            Self::Kb => "kb.dart",
        }
    }

    const fn doc_title(self) -> &'static str {
        match self {
            Self::Rpc => "Standard JSON-RPC 2.0 envelopes and unified error codes.",
            Self::Domain => "Unified domain entities, roles, statuses, and thread timeline events.",
            Self::Methods => "Canonical JSON-RPC 2.0 request, response, and notification payloads.",
            Self::Relay => "Relay v1 control frames, healthz payload, and APNs extension slots.",
            Self::Pairing => "Pairing payloads and five-stage handshake control frames.",
            Self::Admin => "Local host.lock record and host.sock NDJSON control contracts.",
            Self::Kb => {
                "Pigcode Knowledge Base domain DTOs, filters, graph, and kb.* RPC payloads."
            }
        }
    }
}

fn module_for_def(name: &str) -> Result<DartModule, SchemaExportError> {
    let module = match name {
        "ErrorCode" | "RpcRequest" | "RpcSuccess" | "RpcError" | "RpcFailure"
        | "RpcNotification" | "RpcMessage" => DartModule::Rpc,

        "HostId"
        | "DeviceId"
        | "ProjectId"
        | "ThreadId"
        | "RunId"
        | "RequestId"
        | "WorktreeId"
        | "CheckpointId"
        | "CommandId"
        | "AttachmentId"
        | "ImageAttachmentRef"
        | "DeviceRole"
        | "DevicePlatform"
        | "DeviceSummary"
        | "HostSummary"
        | "ThreadStatus"
        | "RunStatus"
        | "PermissionMode"
        | "PendingRequestKind"
        | "ApprovalDecision"
        | "RequestActionState"
        | "CheckpointPhase"
        | "NoticeLevel"
        | "DeltaKind"
        | "PlanStepStatus"
        | "PlanStep"
        | "WorktreeStatus"
        | "ProjectSummary"
        | "ThreadSummary"
        | "RunSummary"
        | "ApprovalPayload"
        | "QuestionOption"
        | "QuestionItem"
        | "QuestionAnswer"
        | "PendingRequestView"
        | "ThreadEvent"
        | "ThreadEventPayload"
        | "DelegatedTaskStatus"
        | "DelegatedTaskWorkState"
        | "DelegatedTaskView"
        | "SubagentProfile"
        | "ModelEffortOption"
        | "AgentModelOption"
        | "AgentInstanceOrigin"
        | "AgentAuthState"
        | "AgentAuthPhase"
        | "AgentAuthStatusResult"
        | "AgentInstallMethod"
        | "AgentVersionStatus"
        | "AgentVersionInfo"
        | "AgentUsageWindowKind"
        | "AgentUsageUnavailableReason"
        | "AgentUsageWindow"
        | "AgentUsageLimits"
        | "AgentModelUsageSummary"
        | "AgentLocalUsageSummary"
        | "AgentInstanceUsageSnapshot"
        | "UsageRange"
        | "UsageLogSortBy"
        | "UsageKpiSummary"
        | "UsageBucketSlice"
        | "UsageTimeBucket"
        | "UsageInstanceBreakdown"
        | "UsageModelBreakdown"
        | "UsageLogEntry"
        | "ThreadContextUsageSource"
        | "ThreadContextUsage"
        | "AgentModelSelection"
        | "AgentDefaultsConfig"
        | "ClaudeIdleCompaction"
        | "AgentFallbackNotice"
        | "AgentConfigSummary"
        | "AgentInstanceOption"
        | "WorktreeSummary"
        | "CheckpointSummary"
        | "CommandReceipt"
        | "CapabilityChangeKind"
        | "McpTransport"
        | "McpServerScope"
        | "McpServerSource"
        | "McpToolSummary"
        | "McpProbeSummary"
        | "McpServerEntry"
        | "McpDiscoveredFile"
        | "SkillScope"
        | "SkillSource"
        | "SkillSummary"
        | "SkillDetail"
        | "SkillRef"
        | "AcpDistributionKind"
        | "AcpAuthMethodSummary"
        | "AcpProbeCapabilities"
        | "AcpProbeResult"
        | "AcpRegistryEntry"
        | "HostEvent"
        | "BotId"
        | "BotItemId"
        | "BotRoutineId"
        | "BotRoutineRunId"
        | "BotPermissionLevel"
        | "BotExternalActionPolicy"
        | "BotUnattendedPolicy"
        | "BotCodeWorktreeMode"
        | "BotMemoryMode"
        | "BotThreadKind"
        | "BotTaskState"
        | "BotItemStatus"
        | "BotRoutineTriggerKind"
        | "BotRoutineSessionMode"
        | "BotRoutineMissedPolicy"
        | "BotRoutineRunStatus"
        | "InitiatorKind"
        | "BotAvatarConfig"
        | "BotBackupModel"
        | "BotToolGrants"
        | "BotNotifyPolicy"
        | "BotItemQuestion"
        | "BotSummary"
        | "BotDetail"
        | "BotTaskSummary"
        | "BotItemSummary"
        | "BotRoutineSummary"
        | "BotRoutineRunSummary"
        | "BotEstopStatus"
        | "BotLearningId"
        | "BotLearningKind"
        | "BotLearningStatus"
        | "BotLearningProposal"
        | "BotSkillSummary"
        | "BotConnectorId"
        | "BotConnectorEventId"
        | "BotConnectorKind"
        | "BotConnectorTransport"
        | "BotConnectorConnectionState"
        | "BotConnectorPairingStatus"
        | "BotConnectorDirection"
        | "BotConnectorEventStatus"
        | "BotConnectorSummary"
        | "BotConnectorEventSummary"
        | "BotConnectorPairingSummary"
        | "BotChannelId"
        | "BotChannelMessageId"
        | "BotChannelAuthorKind"
        | "BotChannelSummary"
        | "BotChannelMessage"
        | "BotChannelDispatchStatus"
        | "BotChannelDispatch" => DartModule::Domain,

        "HostStatusResult"
        | "RelayAcknowledgeParams"
        | "RelayAcknowledgeResult"
        | "ProjectListParams"
        | "ProjectListResult"
        | "ThreadListParams"
        | "ThreadListResult"
        | "ThreadListSubagentsParams"
        | "ThreadListSubagentsResult"
        | "ThreadDraftOptionsParams"
        | "ThreadDraftOptionsResult"
        | "ThreadCreateParams"
        | "ThreadCreateResult"
        | "ThreadUpdateParams"
        | "ThreadUpdateResult"
        | "ThreadSubscribeParams"
        | "ThreadSubscribeResult"
        | "ThreadUnsubscribeParams"
        | "ThreadUnsubscribeResult"
        | "ThreadEventsParams"
        | "ThreadEventsResult"
        | "ThreadRewindParams"
        | "ThreadRewindResult"
        | "ThreadForkParams"
        | "ThreadForkResult"
        | "ThreadCompactParams"
        | "ThreadCompactResult"
        | "RunStartParams"
        | "RunStartResult"
        | "RunInterruptParams"
        | "RunInterruptResult"
        | "RunSteerParams"
        | "RunSteerResult"
        | "CommandReceiptParams"
        | "CommandReceiptResult"
        | "RequestDetailsParams"
        | "RequestDetailsResult"
        | "RunRespondApprovalParams"
        | "RunRespondApprovalResult"
        | "RunAnswerQuestionParams"
        | "RunAnswerQuestionResult"
        | "ProjectChangedParams"
        | "ThreadChangedParams"
        | "ThreadEventParams"
        | "ThreadDeltaParams"
        | "ThreadContextUsageParams"
        | "ThreadRewoundParams"
        | "RequestPendingParams"
        | "RequestResolvedParams"
        | "ProjectAddParams"
        | "ProjectAddResult"
        | "ProjectRemoveParams"
        | "ProjectRemoveResult"
        | "WorktreeListParams"
        | "WorktreeListResult"
        | "WorktreeCreateParams"
        | "WorktreeCreateResult"
        | "WorktreeRemoveParams"
        | "WorktreeRemoveResult"
        | "CheckpointListParams"
        | "CheckpointListResult"
        | "CheckpointCreateParams"
        | "CheckpointCreateResult"
        | "CheckpointDiffParams"
        | "CheckpointDiffResult"
        | "CheckpointRestoreParams"
        | "CheckpointRestoreResult"
        | "RelayViewResult"
        | "RelayTestAndSaveParams"
        | "RelayTestAndSaveResult"
        | "RelayClearResult"
        | "PairingStartParams"
        | "PairingStartResult"
        | "PairingConfirmParams"
        | "PairingConfirmResult"
        | "PairingCancelParams"
        | "PairingCancelResult"
        | "PairingViewResult"
        | "DevicesListResult"
        | "DevicesRevokeParams"
        | "DevicesRevokeResult"
        | "HostSetNameParams"
        | "HostSetNameResult"
        | "AgentInstanceReferences"
        | "AgentDriverInfo"
        | "AgentCatalogResult"
        | "AgentCreateParams"
        | "AgentCreateSource"
        | "AgentMutationResult"
        | "AgentResetParams"
        | "AcpRegistryPrepareParams"
        | "AcpRegistryPrepareResult"
        | "AgentListResult"
        | "AgentConfigureParams"
        | "AgentConfigureResult"
        | "AttachmentUploadParams"
        | "AttachmentUploadResult"
        | "AttachmentReadParams"
        | "AttachmentReadResult"
        | "CapabilitiesChangedParams"
        | "McpListParams"
        | "McpListResult"
        | "McpUpsertParams"
        | "McpUpsertResult"
        | "McpToggleParams"
        | "McpToggleResult"
        | "McpDeleteParams"
        | "McpDeleteResult"
        | "McpProbeParams"
        | "McpProbeResult"
        | "McpImportParams"
        | "McpImportResult"
        | "SkillListParams"
        | "SkillListResult"
        | "SkillReadParams"
        | "SkillReadResult"
        | "SkillUpsertParams"
        | "SkillUpsertResult"
        | "SkillToggleParams"
        | "SkillToggleResult"
        | "SkillDeleteParams"
        | "SkillDeleteResult"
        | "SkillImportParams"
        | "SkillImportResult"
        | "AgentDeleteParams"
        | "AgentDeleteResult"
        | "AgentProbeParams"
        | "AgentProbeResult"
        | "AcpRegistryListParams"
        | "AcpRegistryListResult"
        | "AcpRegistryInstallParams"
        | "AcpRegistryInstallResult"
        | "AcpRegistryUninstallParams"
        | "AcpRegistryUninstallResult"
        | "AgentAuthStartParams"
        | "AgentAuthStatusParams"
        | "AgentAuthRespondParams"
        | "AgentAuthCancelParams"
        | "AgentAuthCancelResult"
        | "AgentAuthLogoutParams"
        | "AgentAuthLogoutResult"
        | "AgentVersionCheckParams"
        | "AgentVersionCheckResult"
        | "AgentVersionUpdateParams"
        | "AgentVersionUpdateResult"
        | "AgentUsageCheckParams"
        | "AgentUsageCheckResult"
        | "UsageSummaryParams"
        | "UsageSummaryResult"
        | "AgentDefaultsGetResult"
        | "ProjectAgentAvailability"
        | "AgentDefaultsSetParams"
        | "AgentDefaultsSetResult"
        | "SubagentListResult"
        | "SubagentUpsertParams"
        | "SubagentUpsertResult"
        | "SubagentDeleteParams"
        | "SubagentDeleteResult"
        | "PushRegisterParams"
        | "PushRegisterResult"
        | "PushUnregisterParams"
        | "PushUnregisterResult"
        | "TerminalOpenParams"
        | "BotTerminalOpenParams"
        | "TerminalOpenResult"
        | "TerminalWriteParams"
        | "TerminalWriteResult"
        | "TerminalResizeParams"
        | "TerminalResizeResult"
        | "TerminalCloseParams"
        | "TerminalCloseResult"
        | "TerminalOutputNotification"
        | "TerminalExitNotification"
        | "BotListParams"
        | "BotListResult"
        | "BotGetParams"
        | "BotGetResult"
        | "BotCreateParams"
        | "BotCreateResult"
        | "BotUpdateParams"
        | "BotUpdateResult"
        | "BotDeleteParams"
        | "BotDeleteResult"
        | "BotDocReadParams"
        | "BotDocReadResult"
        | "BotDocWriteParams"
        | "BotDocWriteResult"
        | "BotTaskListParams"
        | "BotTaskListResult"
        | "BotTaskCreateParams"
        | "BotTaskCreateResult"
        | "BotTaskArchiveParams"
        | "BotTaskArchiveResult"
        | "BotTaskRenameParams"
        | "BotWorkspaceParams"
        | "BotWorkspaceResult"
        | "BotItemListParams"
        | "BotItemListResult"
        | "BotItemAnswerParams"
        | "BotItemAnswerResult"
        | "BotItemSnoozeParams"
        | "BotItemSnoozeResult"
        | "BotRoutineListParams"
        | "BotRoutineListResult"
        | "BotRoutineUpsertParams"
        | "BotRoutineUpsertResult"
        | "BotRoutineToggleParams"
        | "BotRoutineToggleResult"
        | "BotRoutineIdParams"
        | "BotRoutineRunNowResult"
        | "BotRoutineDeleteResult"
        | "BotEstopSetParams"
        | "HostDesktopActivityParams"
        | "HostDesktopActivityResult"
        | "BotChangedParams"
        | "BotTaskChangedParams"
        | "BotItemChangedParams"
        | "BotRoutineRunChangedParams"
        | "BotEstopChangedParams"
        | "BotLearningListParams"
        | "BotLearningListResult"
        | "BotLearningReviewParams"
        | "BotLearningReviewResult"
        | "BotLearningDecideParams"
        | "BotLearningDecideResult"
        | "BotLearningClearGuardsParams"
        | "BotLearningClearGuardsResult"
        | "BotSkillListParams"
        | "BotSkillListResult"
        | "BotSkillDeleteParams"
        | "BotSkillDeleteResult"
        | "BotLearningChangedParams"
        | "BotConnectorListParams"
        | "BotConnectorListResult"
        | "BotConnectorUpsertParams"
        | "BotConnectorUpsertResult"
        | "BotConnectorDeleteParams"
        | "BotConnectorDeleteResult"
        | "BotConnectorTestParams"
        | "BotConnectorTestResult"
        | "BotConnectorEventsParams"
        | "BotConnectorEventsResult"
        | "BotConnectorDispatchInboundParams"
        | "BotConnectorDispatchInboundResult"
        | "BotConnectorChangedParams"
        | "BotConnectorPairingListParams"
        | "BotConnectorPairingListResult"
        | "BotConnectorPairingResolveParams"
        | "BotConnectorPairingResolveResult"
        | "BotConnectorPairingChangedParams"
        | "BotChannelListParams"
        | "BotChannelListResult"
        | "BotChannelCreateParams"
        | "BotChannelCreateResult"
        | "BotChannelUpdateParams"
        | "BotChannelUpdateResult"
        | "BotChannelDeleteParams"
        | "BotChannelDeleteResult"
        | "BotChannelMessagesParams"
        | "BotChannelMessagesResult"
        | "BotChannelSendParams"
        | "BotChannelSendResult"
        | "BotChannelChangedParams"
        | "BotChannelMessageAppendedParams"
        | "BotChannelDispatchChangedParams"
        | "BotChannelRetryParams"
        | "BotChannelRetryResult"
        | "BotTopicNewParams"
        | "BotTopicNewResult" => DartModule::Methods,

        "RelayHealthResponse"
        | "RelayProbeStatus"
        | "RelayResultStatus"
        | "RelayHostLifecycleState"
        | "RelayHostStatusState"
        | "RelayApnsEnvironment"
        | "RelayApnsExtension"
        | "RelayExtensions"
        | "RelayPushStatus"
        | "RelayControlFrame" => DartModule::Relay,

        "HandshakeStage"
        | "TransportChannel"
        | "MobilePairPayload"
        | "DesktopPairPayload"
        | "NoiseMsg0Payload"
        | "NoiseMsg1Payload"
        | "HandshakeControlFrame" => DartModule::Pairing,

        "HostLockRecord" | "AdminErrorCode" | "AdminError" | "AdminRequest" | "AdminResponse"
        | "HostStopParams" | "HostStopResult" => DartModule::Admin,

        "KbId"
        | "KbSnapshotId"
        | "KbTrashId"
        | "KbAgentPolicy"
        | "KbChangeKind"
        | "KbNoteChangeKind"
        | "KbSchemaChangeKind"
        | "KbFieldKind"
        | "KbDiagnosticKind"
        | "KbViewLayout"
        | "KbFilterOp"
        | "KbSortDirection"
        | "KbLinkKind"
        | "KbAnchorKind"
        | "KbSnapshotReason"
        | "KbTrashItemKind"
        | "KbTreeNodeKind"
        | "KbAssetStrategy"
        | "KbImportSourceKind"
        | "KbProjectMount"
        | "KbSummary"
        | "KbAssetConfig"
        | "KbDailyNotesConfig"
        | "KbInboxConfig"
        | "KbLinksConfig"
        | "KbManifest"
        | "KbSelectOption"
        | "KbFieldDef"
        | "KbNoteType"
        | "KbPropertyDiagnostic"
        | "KbNoteSource"
        | "KbReferenceKind"
        | "KbTurnRef"
        | "KbAnchor"
        | "KbTreeNode"
        | "KbNoteSummary"
        | "KbNoteDetail"
        | "KbConflictDetail"
        | "KbViewSource"
        | "KbFilterExpr"
        | "KbSortRule"
        | "KbDataView"
        | "KbViewRow"
        | "KbViewGroup"
        | "KbViewQueryResult"
        | "KbBacklinkItem"
        | "KbOutlinkItem"
        | "KbGraphNode"
        | "KbGraphEdge"
        | "KbGraphCluster"
        | "KbGraphResult"
        | "KbMentionScope"
        | "KbSearchPassage"
        | "KbSearchQuery"
        | "KbSearchHit"
        | "KbSnapshotSummary"
        | "KbTrashItem"
        | "KbTemplateSummary"
        | "KbBookmarkItem"
        | "KbAssetSummary"
        | "KbDistillDraft"
        | "KbDistillExtraction"
        | "KbImportReport"
        | "KbCreateParams"
        | "KbCreateResult"
        | "KbRegisterParams"
        | "KbRegisterResult"
        | "KbUnregisterParams"
        | "KbUnregisterResult"
        | "KbConfigureParams"
        | "KbConfigureResult"
        | "KbMountProjectParams"
        | "KbMountProjectResult"
        | "KbUnmountProjectParams"
        | "KbUnmountProjectResult"
        | "KbReindexParams"
        | "KbReindexResult"
        | "KbImportExternalParams"
        | "KbImportExternalResult"
        | "KbListParams"
        | "KbListResult"
        | "KbTreeParams"
        | "KbTreeResult"
        | "KbSubscribeParams"
        | "KbSubscribeResult"
        | "KbUnsubscribeParams"
        | "KbUnsubscribeResult"
        | "KbNoteReadParams"
        | "KbNoteReadResult"
        | "KbNoteCreateParams"
        | "KbNoteCreateResult"
        | "KbNoteUpdateParams"
        | "KbNoteUpdateResult"
        | "KbNoteRenameParams"
        | "KbNoteRenameResult"
        | "KbNoteDeleteParams"
        | "KbNoteDeleteResult"
        | "KbNoteRestoreParams"
        | "KbNoteRestoreResult"
        | "KbTrashListParams"
        | "KbTrashListResult"
        | "KbTrashPurgeParams"
        | "KbTrashPurgeResult"
        | "KbHistoryListParams"
        | "KbHistoryListResult"
        | "KbHistoryDiffParams"
        | "KbHistoryDiffResult"
        | "KbHistoryRestoreParams"
        | "KbHistoryRestoreResult"
        | "KbSearchParams"
        | "KbSearchResult"
        | "KbLinksBacklinksParams"
        | "KbLinksBacklinksResult"
        | "KbLinksOutlinksParams"
        | "KbLinksOutlinksResult"
        | "KbGraphLocalParams"
        | "KbGraphGlobalParams"
        | "KbTypeListParams"
        | "KbTypeListResult"
        | "KbTypeUpsertParams"
        | "KbTypeUpsertResult"
        | "KbTypeDeleteParams"
        | "KbTypeDeleteResult"
        | "KbViewListParams"
        | "KbViewListResult"
        | "KbViewQueryParams"
        | "KbViewUpsertParams"
        | "KbViewUpsertResult"
        | "KbViewDeleteParams"
        | "KbViewDeleteResult"
        | "KbTemplateListParams"
        | "KbTemplateListResult"
        | "KbTemplateApplyParams"
        | "KbTemplateApplyResult"
        | "KbDailyOpenParams"
        | "KbDailyOpenResult"
        | "KbBookmarksListParams"
        | "KbBookmarksListResult"
        | "KbBookmarksSetParams"
        | "KbBookmarksSetResult"
        | "KbTaskItem"
        | "KbCaptureParams"
        | "KbCaptureResult"
        | "KbTaskListParams"
        | "KbTaskListResult"
        | "KbTaskSetDueParams"
        | "KbTaskSetCheckedParams"
        | "KbTaskSetCheckedResult"
        | "KbAssetUploadChunkParams"
        | "KbAssetUploadChunkResult"
        | "KbAssetReadChunkParams"
        | "KbAssetReadChunkResult"
        | "KbDistillPreviewParams"
        | "KbDistillPreviewResult"
        | "KbDistillCommitParams"
        | "KbDistillCommitResult"
        | "KbChangedParams"
        | "KbNoteChangedParams"
        | "KbAskScope"
        | "KbAskModelState"
        | "KbAskModel"
        | "KbAskInstallParams"
        | "KbAskPrepareParams"
        | "KbAskSource"
        | "KbAskPreview"
        | "KbAskAnswerParams"
        | "KbAskStatus"
        | "KbAskClaim"
        | "KbAskResult"
        | "KbAskOpenParams"
        | "KbAskSourceState"
        | "KbAskOpenResult"
        | "KbAskReleaseParams"
        | "KbAskReleaseResult"
        | "KbManualAction"
        | "KbManualTarget"
        | "KbManualSection"
        | "KbManualExcerpt"
        | "KbManualTargetsParams"
        | "KbManualTargetsResult"
        | "KbManualOutlineParams"
        | "KbManualOutline"
        | "KbManualReviewParams"
        | "KbManualKey"
        | "KbManualReview"
        | "KbManualCommitParams"
        | "KbManualReceipt"
        | "KbManualCommitResult"
        | "KbManualRevertParams"
        | "KbManualReleaseResult"
        | "KbManualRefineParams"
        | "KbManualRefineResult"
        | "KbReviewScope"
        | "KbReviewCount"
        | "KbReviewHint"
        | "KbReviewLink"
        | "KbReviewCase"
        | "KbReviewListParams"
        | "KbReviewResult"
        | "KbReviewVerifyParams"
        | "KbReviewRemoveParams"
        | "KbReviewCaseParams"
        | "KbReviewFilesParams"
        | "KbReviewFilesResult"
        | "KbBoardColumn"
        | "KbBoardPage"
        | "KbBoardPageParams"
        | "KbSetupKind"
        | "KbSetupPreviewParams"
        | "KbSetupPlan"
        | "KbSetupConfirmParams"
        | "KbSetupResult"
        | "KbReviewCategory"
        | "KbReviewCaseAction"
        | "KbSchemaChangedParams" => DartModule::Kb,

        other => {
            return Err(SchemaExportError::UnmappedDefinition {
                name: other.to_owned(),
            });
        }
    };
    Ok(module)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DartType {
    String,
    Int,
    Double,
    Bool,
    Any,
    Ref(String),
    List(Box<Self>),
}

impl DartType {
    fn base_dart_name(&self) -> String {
        match self {
            Self::String => "String".to_owned(),
            Self::Int => "int".to_owned(),
            Self::Double => "double".to_owned(),
            Self::Bool => "bool".to_owned(),
            Self::Any => "Object?".to_owned(),
            Self::Ref(name) => name.clone(),
            Self::List(inner) => format!("List<{}>", inner.base_dart_name()),
        }
    }

    fn dart_name(&self, nullable: bool) -> String {
        match self {
            Self::Any => "Object?".to_owned(),
            _ if nullable => format!("{}?", self.base_dart_name()),
            _ => self.base_dart_name(),
        }
    }

    fn collect_refs(&self, out: &mut BTreeSet<String>) {
        match self {
            Self::Ref(name) => {
                out.insert(name.clone());
            }
            Self::List(inner) => inner.collect_refs(out),
            Self::String | Self::Int | Self::Double | Self::Bool | Self::Any => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DefKind {
    TypedefString,
    Enum,
    Struct,
    TaggedUnion,
    UntaggedUnion,
}

#[derive(Debug, Clone)]
struct FieldSpec {
    json_name: String,
    dart_name: String,
    ty: DartType,
    nullable: bool,
    deser_required: bool,
    ser_required: bool,
    default_value: Option<Value>,
}

#[derive(Debug, Clone)]
struct StructSpec {
    name: String,
    doc: Option<String>,
    parent_sealed: Option<String>,
    fields: Vec<FieldSpec>,
}

#[derive(Debug, Clone)]
struct EnumSpec {
    name: String,
    doc: Option<String>,
    /// `(dart_variant_name, wire_value)`
    variants: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct TaggedVariantSpec {
    class_name: String,
    wire_tag: String,
    doc: Option<String>,
    fields: Vec<FieldSpec>,
}

#[derive(Debug, Clone)]
struct TaggedUnionSpec {
    name: String,
    doc: Option<String>,
    tag_field: String,
    variants: Vec<TaggedVariantSpec>,
}

#[derive(Debug, Clone)]
struct UntaggedUnionSpec {
    name: String,
    doc: Option<String>,
    member_refs: Vec<String>,
}

#[derive(Debug, Clone)]
enum IrDef {
    TypedefString { name: String, doc: Option<String> },
    Enum(EnumSpec),
    Struct(StructSpec),
    TaggedUnion(TaggedUnionSpec),
    UntaggedUnion(UntaggedUnionSpec),
}

impl IrDef {
    fn name(&self) -> &str {
        match self {
            Self::TypedefString { name, .. } => name,
            Self::Enum(e) => &e.name,
            Self::Struct(s) => &s.name,
            Self::TaggedUnion(u) => &u.name,
            Self::UntaggedUnion(u) => &u.name,
        }
    }

    fn kind(&self) -> DefKind {
        match self {
            Self::TypedefString { .. } => DefKind::TypedefString,
            Self::Enum(_) => DefKind::Enum,
            Self::Struct(_) => DefKind::Struct,
            Self::TaggedUnion(_) => DefKind::TaggedUnion,
            Self::UntaggedUnion(_) => DefKind::UntaggedUnion,
        }
    }
}

/// Generates all zero-dependency pure Dart 3 source files from the canonical `schemars` schemas
/// and Rust protocol constants.
pub fn generate_dart_files() -> Result<Vec<GeneratedFile>, SchemaExportError> {
    let deser_root = protocol_v1_schema_value();
    let ser_root = protocol_v1_serialize_schema_value();

    let deser_defs = deser_root
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or_else(|| SchemaExportError::InvalidSchema {
            name: "$root".to_owned(),
            reason: "missing $defs map".to_owned(),
        })?;
    let ser_defs = ser_root
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or_else(|| SchemaExportError::InvalidSchema {
            name: "$root".to_owned(),
            reason: "missing serialize $defs map".to_owned(),
        })?;

    // First pass: lower every $def into our typed IR.
    let mut lowered: BTreeMap<String, IrDef> = BTreeMap::new();
    for (name, deser_def) in deser_defs {
        let _ = module_for_def(name)?;
        let ser_def = ser_defs.get(name).unwrap_or(deser_def);
        let ir = lower_def(name, deser_def, ser_def)?;
        lowered.insert(name.clone(), ir);
    }

    // Link untagged union members (`RpcMessage` -> `RpcRequest` / `RpcSuccess` / `RpcFailure` / `RpcNotification`).
    let mut parent_links: BTreeMap<String, String> = BTreeMap::new();
    for def in lowered.values() {
        if let IrDef::UntaggedUnion(union) = def {
            for member in &union.member_refs {
                parent_links.insert(member.clone(), union.name.clone());
            }
        }
    }
    for (member, parent) in parent_links {
        if let Some(IrDef::Struct(s)) = lowered.get_mut(&member) {
            s.parent_sealed = Some(parent);
        }
    }

    let def_kinds: BTreeMap<String, DefKind> =
        lowered.iter().map(|(k, v)| (k.clone(), v.kind())).collect();

    // Group lowered definitions by target Dart module.
    let mut by_module: BTreeMap<DartModule, Vec<&IrDef>> = BTreeMap::new();
    for module in DartModule::ALL {
        by_module.insert(module, Vec::new());
    }
    for def in lowered.values() {
        let module = module_for_def(def.name())?;
        by_module.entry(module).or_default().push(def);
    }
    // Sort within each module: typedefs -> enums -> untagged unions -> structs -> tagged unions, then by name.
    for defs in by_module.values_mut() {
        defs.sort_by(|a, b| {
            let rank = |k: DefKind| match k {
                DefKind::TypedefString => 0,
                DefKind::Enum => 1,
                DefKind::UntaggedUnion => 2,
                DefKind::Struct => 3,
                DefKind::TaggedUnion => 4,
            };
            rank(a.kind())
                .cmp(&rank(b.kind()))
                .then_with(|| a.name().cmp(b.name()))
        });
    }

    let mut files = Vec::new();
    files.push(GeneratedFile {
        relative_path: DART_BARREL_RELATIVE_PATH.to_owned(),
        contents: render_dart_barrel(),
    });
    files.push(GeneratedFile {
        relative_path: format!("{DART_SRC_RELATIVE_DIR}/json_helpers.dart"),
        contents: render_dart_json_helpers(),
    });
    files.push(GeneratedFile {
        relative_path: format!("{DART_SRC_RELATIVE_DIR}/constants.dart"),
        contents: render_dart_constants(),
    });

    for module in DartModule::ALL {
        let defs = by_module.get(&module).map(Vec::as_slice).unwrap_or(&[]);
        let rendered = render_dart_module(module, defs, &def_kinds, &lowered)?;
        files.push(GeneratedFile {
            relative_path: format!("{DART_SRC_RELATIVE_DIR}/{}", module.file_name()),
            contents: rendered,
        });
    }

    Ok(files)
}

fn lower_def(name: &str, deser: &Value, ser: &Value) -> Result<IrDef, SchemaExportError> {
    let obj = deser
        .as_object()
        .ok_or_else(|| SchemaExportError::InvalidSchema {
            name: name.to_owned(),
            reason: "definition must be a JSON object".to_owned(),
        })?;
    let doc = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::to_owned);

    // 1. Plain string enum (`{"type": "string", "enum": [...]}`).
    if obj.get("type").and_then(Value::as_str) == Some("string")
        && let Some(enum_arr) = obj.get("enum").and_then(Value::as_array)
    {
        let raw_values = extract_string_list(name, enum_arr)?;
        return Ok(IrDef::Enum(build_enum_spec(name, doc, &raw_values)));
    }

    // 2. Transparent string newtype (`{"type": "string"}` without enum/const/oneOf/anyOf).
    if obj.get("type").and_then(Value::as_str) == Some("string")
        && !obj.contains_key("const")
        && !obj.contains_key("oneOf")
        && !obj.contains_key("anyOf")
    {
        return Ok(IrDef::TypedefString {
            name: name.to_owned(),
            doc,
        });
    }

    // 3. `oneOf` -> either string enum (e.g. `ErrorCode` with documented `#[serde(other)] Unknown`)
    //    or internally tagged union (e.g. `ThreadEventPayload`, `HostEvent`, `RelayControlFrame`, ...).
    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        if is_string_enum_one_of(one_of) {
            let mut raw_values = Vec::new();
            for branch in one_of {
                if let Some(arr) = branch.get("enum").and_then(Value::as_array) {
                    raw_values.extend(extract_string_list(name, arr)?);
                } else if let Some(s) = branch.get("const").and_then(Value::as_str) {
                    raw_values.push(s.to_owned());
                }
            }
            return Ok(IrDef::Enum(build_enum_spec(name, doc, &raw_values)));
        }

        let ser_branches = ser
            .get("oneOf")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        return Ok(IrDef::TaggedUnion(lower_tagged_union(
            name,
            doc,
            one_of,
            ser_branches,
        )?));
    }

    // 4. `anyOf` of `$ref` objects -> untagged union (`RpcMessage`).
    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        let mut refs = Vec::new();
        for branch in any_of {
            let r = branch
                .get("$ref")
                .and_then(Value::as_str)
                .and_then(strip_def_ref)
                .ok_or_else(|| SchemaExportError::InvalidSchema {
                    name: name.to_owned(),
                    reason: "untagged union branch must be a $ref".to_owned(),
                })?;
            refs.push(r.to_owned());
        }
        return Ok(IrDef::UntaggedUnion(UntaggedUnionSpec {
            name: name.to_owned(),
            doc,
            member_refs: refs,
        }));
    }

    // 5. Object schema: either a single-variant internally-tagged union (`NoiseMsg1Payload`)
    //    or a plain struct (`final class`).
    if obj.get("type").and_then(Value::as_str) == Some("object") {
        if detect_tag_field(obj).is_some() {
            let deser_slice = std::slice::from_ref(deser);
            let ser_slice = std::slice::from_ref(ser);
            return Ok(IrDef::TaggedUnion(lower_tagged_union(
                name,
                doc,
                deser_slice,
                ser_slice,
            )?));
        }

        let fields = lower_object_fields(name, obj, ser.as_object(), None)?;
        return Ok(IrDef::Struct(StructSpec {
            name: name.to_owned(),
            doc,
            parent_sealed: None,
            fields,
        }));
    }

    Err(SchemaExportError::InvalidSchema {
        name: name.to_owned(),
        reason: format!("unhandled schema shape: {deser}"),
    })
}

fn is_string_enum_one_of(branches: &[Value]) -> bool {
    !branches.is_empty()
        && branches.iter().all(|b| {
            b.get("type").and_then(Value::as_str) == Some("string")
                && (b.get("enum").is_some() || b.get("const").is_some())
        })
}

fn extract_string_list(name: &str, arr: &[Value]) -> Result<Vec<String>, SchemaExportError> {
    arr.iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| SchemaExportError::InvalidSchema {
                    name: name.to_owned(),
                    reason: "expected string enum value".to_owned(),
                })
        })
        .collect()
}

fn build_enum_spec(name: &str, doc: Option<String>, wire_values: &[String]) -> EnumSpec {
    let is_screaming = wire_values
        .iter()
        .any(|v| v.chars().any(|c| c.is_ascii_uppercase()) && v.contains('_'));

    let mut variants = Vec::new();
    let mut seen_dart = BTreeSet::new();
    let mut has_unknown = false;

    for raw in wire_values {
        let dart_ident = wire_to_lower_camel(raw);
        if dart_ident == "unknown" {
            has_unknown = true;
            // Place `unknown` last for clean ordering.
            continue;
        }
        if seen_dart.insert(dart_ident.clone()) {
            variants.push((dart_ident, raw.clone()));
        }
    }

    let unknown_wire = if has_unknown {
        wire_values
            .iter()
            .find(|v| wire_to_lower_camel(v) == "unknown")
            .cloned()
            .unwrap_or_else(|| {
                if is_screaming {
                    "UNKNOWN".to_owned()
                } else {
                    "unknown".to_owned()
                }
            })
    } else if is_screaming {
        "UNKNOWN".to_owned()
    } else {
        "unknown".to_owned()
    };
    variants.push(("unknown".to_owned(), unknown_wire));

    EnumSpec {
        name: name.to_owned(),
        doc,
        variants,
    }
}

fn detect_tag_field(obj: &Map<String, Value>) -> Option<String> {
    let props = obj.get("properties")?.as_object()?;
    for candidate in ["kind", "type", "mode"] {
        if let Some(prop_obj) = props.get(candidate).and_then(Value::as_object)
            && prop_obj.get("const").and_then(Value::as_str).is_some()
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn lower_tagged_union(
    name: &str,
    doc: Option<String>,
    deser_branches: &[Value],
    ser_branches: &[Value],
) -> Result<TaggedUnionSpec, SchemaExportError> {
    let first_obj = deser_branches
        .first()
        .and_then(Value::as_object)
        .ok_or_else(|| SchemaExportError::InvalidSchema {
            name: name.to_owned(),
            reason: "tagged union has no branches".to_owned(),
        })?;
    let tag_field =
        detect_tag_field(first_obj).ok_or_else(|| SchemaExportError::InvalidSchema {
            name: name.to_owned(),
            reason: "tagged union branches missing const `type` or `kind` discriminator".to_owned(),
        })?;

    // Index serialize branches by their const tag value so Serialize/Deserialize match even if order differs.
    let mut ser_by_tag: BTreeMap<String, &Map<String, Value>> = BTreeMap::new();
    for branch in ser_branches {
        if let Some(obj) = branch.as_object()
            && let Some(tag) = extract_branch_tag(obj, &tag_field)
        {
            ser_by_tag.insert(tag, obj);
        }
    }

    let mut variants = Vec::new();
    for branch in deser_branches {
        let obj = branch
            .as_object()
            .ok_or_else(|| SchemaExportError::InvalidSchema {
                name: name.to_owned(),
                reason: "tagged union branch must be an object".to_owned(),
            })?;
        let wire_tag = extract_branch_tag(obj, &tag_field).ok_or_else(|| {
            SchemaExportError::InvalidSchema {
                name: name.to_owned(),
                reason: format!("tagged union branch missing const `{tag_field}`"),
            }
        })?;

        // Skip Rust's `#[serde(other)] Unknown` ("unknown") variant here because we always emit
        // a dedicated `<Union>Unknown` catch-all preserving rawTag and rawJson.
        if wire_tag == "unknown" {
            continue;
        }

        let ser_obj = ser_by_tag.get(&wire_tag).copied();
        let fields = lower_object_fields(name, obj, ser_obj, Some(&tag_field))?;
        let variant_doc = obj
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let class_name = tagged_variant_class_name(name, &wire_tag);

        variants.push(TaggedVariantSpec {
            class_name,
            wire_tag,
            doc: variant_doc,
            fields,
        });
    }

    Ok(TaggedUnionSpec {
        name: name.to_owned(),
        doc,
        tag_field,
        variants,
    })
}

fn extract_branch_tag(obj: &Map<String, Value>, tag_field: &str) -> Option<String> {
    obj.get("properties")?
        .as_object()?
        .get(tag_field)?
        .as_object()?
        .get("const")?
        .as_str()
        .map(str::to_owned)
}

fn tagged_variant_class_name(union_name: &str, wire_tag: &str) -> String {
    // Strip redundant leading namespace prefix (e.g. `RelayControlFrame` + `relay.probeResult` -> `ProbeResult`).
    let stripped = if let Some((prefix, rest)) = wire_tag.split_once('.') {
        let prefix_pascal = wire_to_pascal(prefix);
        if union_name.starts_with(&prefix_pascal) {
            rest
        } else {
            wire_tag
        }
    } else {
        wire_tag
    };
    format!("{union_name}{}", wire_to_pascal(stripped))
}

fn lower_object_fields(
    owner_name: &str,
    deser_obj: &Map<String, Value>,
    ser_obj: Option<&Map<String, Value>>,
    skip_tag_field: Option<&str>,
) -> Result<Vec<FieldSpec>, SchemaExportError> {
    let deser_props = deser_obj
        .get("properties")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let deser_required = extract_required_set(deser_obj);
    let ser_required = ser_obj
        .map(extract_required_set)
        .unwrap_or_else(|| deser_required.clone());

    let mut fields = Vec::new();
    for (prop_name, prop_schema) in deser_props {
        if skip_tag_field == Some(prop_name.as_str()) {
            continue;
        }
        let (ty, nullable, default_value) =
            parse_property_type(owner_name, &prop_name, &prop_schema)?;
        let dart_name = sanitize_dart_ident(&prop_name);
        fields.push(FieldSpec {
            deser_required: deser_required.contains(&prop_name),
            ser_required: ser_required.contains(&prop_name),
            json_name: prop_name,
            dart_name,
            ty,
            nullable,
            default_value,
        });
    }

    Ok(fields)
}

fn extract_required_set(obj: &Map<String, Value>) -> BTreeSet<String> {
    obj.get("required")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_property_type(
    owner_name: &str,
    prop_name: &str,
    schema: &Value,
) -> Result<(DartType, bool, Option<Value>), SchemaExportError> {
    // Unconstrained schema (`true` or `{}`) represents `serde_json::Value`.
    if schema.as_bool() == Some(true) {
        return Ok((DartType::Any, true, None));
    }

    let obj = schema
        .as_object()
        .ok_or_else(|| SchemaExportError::InvalidSchema {
            name: format!("{owner_name}.{prop_name}"),
            reason: format!("unexpected non-object property schema: {schema}"),
        })?;

    let default_value = obj.get("default").cloned();

    // Unconstrained object schema with only metadata (`description` / `default`) -> `serde_json::Value`.
    if !obj.contains_key("type")
        && !obj.contains_key("$ref")
        && !obj.contains_key("anyOf")
        && !obj.contains_key("oneOf")
    {
        return Ok((DartType::Any, true, default_value));
    }

    // Direct `$ref`.
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        let target = strip_def_ref(ref_str).ok_or_else(|| SchemaExportError::InvalidSchema {
            name: format!("{owner_name}.{prop_name}"),
            reason: format!("unsupported $ref target `{ref_str}`"),
        })?;
        return Ok((DartType::Ref(target.to_owned()), false, default_value));
    }

    // Nullable wrapper `{"anyOf": [<inner>, {"type": "null"}]}`.
    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        let mut non_null = Vec::new();
        let mut has_null = false;
        for branch in any_of {
            if branch.get("type").and_then(Value::as_str) == Some("null") {
                has_null = true;
            } else {
                non_null.push(branch);
            }
        }
        if has_null && non_null.len() == 1 {
            let (inner_ty, _, _) = parse_property_type(owner_name, prop_name, non_null[0])?;
            return Ok((inner_ty, true, default_value));
        }
    }

    // `type` string or `["<type>", "null"]` array.
    if let Some(ty_val) = obj.get("type") {
        let (primary, nullable) = match ty_val {
            Value::String(s) => (s.as_str(), false),
            Value::Array(arr) => {
                let mut non_null = Vec::new();
                let mut has_null = false;
                for item in arr {
                    if let Some(s) = item.as_str() {
                        if s == "null" {
                            has_null = true;
                        } else {
                            non_null.push(s);
                        }
                    }
                }
                if non_null.len() != 1 {
                    return Err(SchemaExportError::InvalidSchema {
                        name: format!("{owner_name}.{prop_name}"),
                        reason: format!("unsupported union type array: {ty_val}"),
                    });
                }
                (non_null[0], has_null)
            }
            _ => {
                return Err(SchemaExportError::InvalidSchema {
                    name: format!("{owner_name}.{prop_name}"),
                    reason: format!("unexpected `type` keyword: {ty_val}"),
                });
            }
        };

        let dart_ty = match primary {
            "string" => DartType::String,
            "integer" => DartType::Int,
            "number" => DartType::Double,
            "boolean" => DartType::Bool,
            "array" => {
                let items = obj
                    .get("items")
                    .ok_or_else(|| SchemaExportError::InvalidSchema {
                        name: format!("{owner_name}.{prop_name}"),
                        reason: "array schema missing `items`".to_owned(),
                    })?;
                let (item_ty, _, _) =
                    parse_property_type(owner_name, &format!("{prop_name}[]"), items)?;
                DartType::List(Box::new(item_ty))
            }
            "object" => DartType::Any,
            other => {
                return Err(SchemaExportError::InvalidSchema {
                    name: format!("{owner_name}.{prop_name}"),
                    reason: format!("unsupported primitive JSON Schema type `{other}`"),
                });
            }
        };

        return Ok((dart_ty, nullable, default_value));
    }

    Err(SchemaExportError::InvalidSchema {
        name: format!("{owner_name}.{prop_name}"),
        reason: format!("could not lower property schema: {schema}"),
    })
}

fn strip_def_ref(ref_str: &str) -> Option<&str> {
    ref_str.strip_prefix("#/$defs/")
}

// ---------------------------------------------------------------------------
// Dart Rendering Helpers
// ---------------------------------------------------------------------------

fn dart_generated_header(summary: &str) -> String {
    format!(
        "// GENERATED CODE - DO NOT MODIFY BY HAND.\n\
         // Generated by `cargo run -p pigcode-protocol --bin export_schema`.\n\
         // Protocol version: {PROTOCOL_VERSION}\n\
         // {summary}\n\n"
    )
}

fn render_dart_barrel() -> String {
    let mut out =
        dart_generated_header("Public barrel for Pigcode v1 protocol models and constants.");
    out.push_str("export 'src/admin.dart';\n");
    out.push_str("export 'src/constants.dart';\n");
    out.push_str("export 'src/domain.dart';\n");
    out.push_str("export 'src/kb.dart';\n");
    out.push_str("export 'src/methods.dart';\n");
    out.push_str("export 'src/pairing.dart';\n");
    out.push_str("export 'src/relay.dart';\n");
    out.push_str("export 'src/rpc.dart';\n");
    out
}

fn render_dart_json_helpers() -> String {
    let mut out = dart_generated_header("Zero-dependency JSON decoding and deep equality helpers.");
    out.push_str(
        r#"/// Reads a required JSON object map at [key].
Map<String, Object?> readJsonObject(
  Map<String, Object?> json,
  String key,
) {
  final value = json[key];
  if (value is Map<String, Object?>) {
    return value;
  }
  if (value is Map) {
    return _coerceJsonMap(value, key);
  }
  throw FormatException('Expected JSON object for "$key", got $value.');
}

/// Reads an optional JSON object map at [key], returning `null` when absent or `null`.
Map<String, Object?>? readOptionalJsonObject(
  Map<String, Object?> json,
  String key,
) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is Map<String, Object?>) {
    return value;
  }
  if (value is Map) {
    return _coerceJsonMap(value, key);
  }
  throw FormatException('Expected JSON object or null for "$key", got $value.');
}

/// Reads an optional nested model at [key], returning `null` when absent or `null`.
T? readOptionalJsonModel<T>(
  Map<String, Object?> json,
  String key,
  T Function(Map<String, Object?> raw) decode,
) {
  final raw = readOptionalJsonObject(json, key);
  return raw == null ? null : decode(raw);
}

/// Reads an optional enum wire string at [key], degrading unknown strings via [decode].
T? readOptionalJsonEnum<T>(
  Map<String, Object?> json,
  String key,
  T Function(Object? raw) decode,
) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is String) {
    return decode(value);
  }
  throw FormatException('Expected string or null for "$key", got $value.');
}

/// Reads a required string at [key].
String readJsonString(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value is String) {
    return value;
  }
  throw FormatException('Expected string for "$key", got $value.');
}

/// Reads an optional string at [key].
String? readOptionalJsonString(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is String) {
    return value;
  }
  throw FormatException('Expected string or null for "$key", got $value.');
}

/// Reads a required integer at [key].
int readJsonInt(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value is int) {
    return value;
  }
  throw FormatException('Expected int for "$key", got $value.');
}

/// Reads an optional integer at [key].
int? readOptionalJsonInt(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is int) {
    return value;
  }
  throw FormatException('Expected int or null for "$key", got $value.');
}

/// Reads a required double at [key].
double readJsonDouble(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value is num) {
    return value.toDouble();
  }
  throw FormatException('Expected number for "$key", got $value.');
}

/// Reads an optional double at [key].
double? readOptionalJsonDouble(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is num) {
    return value.toDouble();
  }
  throw FormatException('Expected number or null for "$key", got $value.');
}

/// Reads a required boolean at [key].
bool readJsonBool(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value is bool) {
    return value;
  }
  throw FormatException('Expected bool for "$key", got $value.');
}

/// Reads an optional boolean at [key].
bool? readOptionalJsonBool(Map<String, Object?> json, String key) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is bool) {
    return value;
  }
  throw FormatException('Expected bool or null for "$key", got $value.');
}

/// Reads a required dynamic JSON value whose key must be present (value may be `null`).
Object? readRequiredJsonAny(Map<String, Object?> json, String key) {
  if (!json.containsKey(key)) {
    throw FormatException('Missing required key "$key".');
  }
  return json[key];
}

/// Reads a required JSON list at [key] and maps each item with [decode].
List<T> readJsonList<T>(
  Map<String, Object?> json,
  String key,
  T Function(Object? item) decode,
) {
  final value = json[key];
  if (value is List) {
    return List<T>.unmodifiable(value.map(decode));
  }
  throw FormatException('Expected list for "$key", got $value.');
}

/// Reads an optional JSON list at [key], returning `null` when absent or `null`.
List<T>? readOptionalJsonList<T>(
  Map<String, Object?> json,
  String key,
  T Function(Object? item) decode,
) {
  final value = json[key];
  if (value == null) {
    return null;
  }
  if (value is List) {
    return List<T>.unmodifiable(value.map(decode));
  }
  throw FormatException('Expected list or null for "$key", got $value.');
}

/// Coerces an arbitrary decoded JSON element into a `Map<String, Object?>`.
Map<String, Object?> coerceJsonObject(Object? value, String context) {
  if (value is Map<String, Object?>) {
    return value;
  }
  if (value is Map) {
    return _coerceJsonMap(value, context);
  }
  throw FormatException('Expected JSON object for "$context", got $value.');
}

/// Coerces an arbitrary decoded JSON element into a `String`.
String coerceJsonString(Object? value, String context) {
  if (value is String) {
    return value;
  }
  throw FormatException('Expected string for "$context", got $value.');
}

/// Coerces an arbitrary decoded JSON element into an `int`.
int coerceJsonInt(Object? value, String context) {
  if (value is int) {
    return value;
  }
  throw FormatException('Expected int for "$context", got $value.');
}

/// Coerces an arbitrary decoded JSON element into a `double`.
double coerceJsonDouble(Object? value, String context) {
  if (value is num) {
    return value.toDouble();
  }
  throw FormatException('Expected number for "$context", got $value.');
}

/// Coerces an arbitrary decoded JSON element into a `bool`.
bool coerceJsonBool(Object? value, String context) {
  if (value is bool) {
    return value;
  }
  throw FormatException('Expected bool for "$context", got $value.');
}

Map<String, Object?> _coerceJsonMap(Map<Object?, Object?> raw, String context) {
  final result = <String, Object?>{};
  for (final entry in raw.entries) {
    final key = entry.key;
    if (key is! String) {
      throw FormatException(
        'Expected string key in JSON object "$context", got $key.',
      );
    }
    result[key] = entry.value;
  }
  return result;
}

/// Deep structural equality supporting primitives, lists, maps, and protocol models.
bool jsonDeepEquals(Object? a, Object? b) {
  if (identical(a, b)) {
    return true;
  }
  if (a is List && b is List) {
    if (a.length != b.length) {
      return false;
    }
    for (var i = 0; i < a.length; i++) {
      if (!jsonDeepEquals(a[i], b[i])) {
        return false;
      }
    }
    return true;
  }
  if (a is Map && b is Map) {
    if (a.length != b.length) {
      return false;
    }
    for (final entry in a.entries) {
      if (!b.containsKey(entry.key) ||
          !jsonDeepEquals(entry.value, b[entry.key])) {
        return false;
      }
    }
    return true;
  }
  return a == b;
}

/// Deep structural hash compatible with [jsonDeepEquals].
int jsonDeepHash(Object? value) {
  if (value is List) {
    return Object.hashAll(value.map(jsonDeepHash));
  }
  if (value is Map) {
    final keys = value.keys.toList()
      ..sort((a, b) => a.toString().compareTo(b.toString()));
    return Object.hashAll(
      keys.map((k) => Object.hash(k, jsonDeepHash(value[k]))),
    );
  }
  return value.hashCode;
}
"#,
    );
    out
}

fn render_dart_constants() -> String {
    let mut out = dart_generated_header(
        "Protocol constants, Noise/framing bounds, Relay/Pairing/Admin constants, RPC method names, and error code wire constants.",
    );

    let noise_prologue_str =
        std::str::from_utf8(NOISE_DEFAULT_PROLOGUE).expect("UTF-8 noise prologue");
    let pairing_domain_str =
        std::str::from_utf8(PAIRING_CHECK_DOMAIN).expect("UTF-8 pairing check domain");

    writeln!(
        out,
        "/// Core Pigcode v1 protocol, Noise IK, and 64 KiB framing constants."
    )
    .unwrap();
    writeln!(out, "abstract final class ProtocolConstants {{").unwrap();
    writeln!(
        out,
        "  static const int protocolVersion = {PROTOCOL_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int minProtocolVersion = {MIN_PROTOCOL_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxProtocolVersion = {MAX_PROTOCOL_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const String jsonRpcVersion = {};",
        dart_string_literal(JSONRPC_VERSION)
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxNoiseCiphertextBytes = {MAX_NOISE_CIPHERTEXT_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int noiseAeadTagBytes = {NOISE_AEAD_TAG_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxNoisePlaintextBytes = {MAX_NOISE_PLAINTEXT_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int fragmentHeaderBytes = {FRAGMENT_HEADER_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxFragmentChunkBytes = {MAX_FRAGMENT_CHUNK_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int mobileMaxMessageBytes = {MOBILE_MAX_MESSAGE_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int desktopMaxMessageBytes = {DESKTOP_MAX_MESSAGE_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxMessageAttachments = {MAX_MESSAGE_ATTACHMENTS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int mobileMaxImageBytes = {MOBILE_MAX_IMAGE_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int desktopMaxImageBytes = {DESKTOP_MAX_IMAGE_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int fragmentMarker = {FRAGMENT_MARKER};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const String noiseProtocolName = {};",
        dart_string_literal(NOISE_PROTOCOL_NAME)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String noiseDefaultPrologue = {};",
        dart_string_literal(noise_prologue_str)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String pairingCheckDomain = {};",
        dart_string_literal(pairing_domain_str)
    )
    .unwrap();
    writeln!(
        out,
        "  static const int staticKeyBytes = {STATIC_KEY_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int staticKeyB64UrlLen = {STATIC_KEY_B64URL_LEN};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int fingerprintHexLen = {FINGERPRINT_HEX_LEN};"
    )
    .unwrap();
    writeln!(out, "}}\n").unwrap();

    writeln!(
        out,
        "/// Relay v1 transport, framing, and capability constants."
    )
    .unwrap();
    writeln!(out, "abstract final class RelayConstants {{").unwrap();
    writeln!(
        out,
        "  static const int protocolVersion = {RELAY_PROTOCOL_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int defaultPort = {RELAY_DEFAULT_PORT};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const String wsPath = {};",
        dart_string_literal(RELAY_WS_PATH)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String healthPath = {};",
        dart_string_literal(RELAY_HEALTH_PATH)
    )
    .unwrap();
    writeln!(
        out,
        "  static const int firstFrameTimeoutSecs = {RELAY_FIRST_FRAME_TIMEOUT_SECS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxControlFrameBytes = {RELAY_MAX_CONTROL_FRAME_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int heartbeatSeconds = {RELAY_HEARTBEAT_SECONDS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int heartbeatTimeoutSeconds = {RELAY_HEARTBEAT_TIMEOUT_SECONDS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxPeersPerHost = {RELAY_MAX_PEERS_PER_HOST};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxWatchersPerHost = {RELAY_MAX_WATCHERS_PER_HOST};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int sessionPrefixBytes = {RELAY_SESSION_PREFIX_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int maxHostBinaryFrameBytes = {RELAY_MAX_HOST_BINARY_FRAME_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const String capabilityStatus = {};",
        dart_string_literal(RELAY_CAPABILITY_STATUS)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String capabilityApns = {};",
        dart_string_literal(RELAY_CAPABILITY_APNS)
    )
    .unwrap();
    writeln!(out, "}}\n").unwrap();

    writeln!(out, "/// Five-stage pairing payload and timeout constants.").unwrap();
    writeln!(out, "abstract final class PairingConstants {{").unwrap();
    writeln!(
        out,
        "  static const int payloadVersion = {PAIRING_PAYLOAD_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int mobileQrMaxBytes = {MOBILE_QR_MAX_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int defaultTtlSecs = {PAIRING_DEFAULT_TTL_SECS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int handshakeStepTimeoutSecs = {HANDSHAKE_STEP_TIMEOUT_SECS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const String mobilePairType = {};",
        dart_string_literal(MOBILE_PAIR_TYPE)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String desktopPairType = {};",
        dart_string_literal(DESKTOP_PAIR_TYPE)
    )
    .unwrap();
    writeln!(
        out,
        "  static const String desktopPairUriPrefix = {};",
        dart_string_literal(DESKTOP_PAIR_URI_PREFIX)
    )
    .unwrap();
    writeln!(out, "}}\n").unwrap();

    writeln!(
        out,
        "/// Local `host.lock` and `host.sock` admin channel constants."
    )
    .unwrap();
    writeln!(out, "abstract final class AdminConstants {{").unwrap();
    writeln!(
        out,
        "  static const int maxLineBytes = {ADMIN_MAX_LINE_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int hostLockStartupGraceSecs = {HOST_LOCK_STARTUP_GRACE_SECS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int unixSockMaxPathBytes = {UNIX_SOCK_MAX_PATH_BYTES};"
    )
    .unwrap();
    writeln!(out, "}}\n").unwrap();

    // Shared RPC method constants (Desktop + Mobile)
    let shared_consts = [
        ("hostStatus", shared::HOST_STATUS),
        ("relayAcknowledge", shared::RELAY_ACKNOWLEDGE),
        ("projectList", shared::PROJECT_LIST),
        ("threadList", shared::THREAD_LIST),
        ("threadDraftOptions", shared::THREAD_DRAFT_OPTIONS),
        ("threadCreate", shared::THREAD_CREATE),
        ("threadUpdate", shared::THREAD_UPDATE),
        ("threadSubscribe", shared::THREAD_SUBSCRIBE),
        ("threadUnsubscribe", shared::THREAD_UNSUBSCRIBE),
        ("threadEvents", shared::THREAD_EVENTS),
        ("threadRewind", shared::THREAD_REWIND),
        ("threadFork", shared::THREAD_FORK),
        ("threadCompact", shared::THREAD_COMPACT),
        ("runStart", shared::RUN_START),
        ("runInterrupt", shared::RUN_INTERRUPT),
        ("runSteer", shared::RUN_STEER),
        ("commandReceipt", shared::COMMAND_RECEIPT),
        ("requestDetails", shared::REQUEST_DETAILS),
        ("runRespondApproval", shared::RUN_RESPOND_APPROVAL),
        ("runAnswerQuestion", shared::RUN_ANSWER_QUESTION),
        ("mcpList", shared::MCP_LIST),
        ("skillList", shared::SKILL_LIST),
        ("attachmentUpload", shared::ATTACHMENT_UPLOAD),
        ("attachmentRead", shared::ATTACHMENT_READ),
        ("pushRegister", shared::PUSH_REGISTER),
        ("pushUnregister", shared::PUSH_UNREGISTER),
        ("terminalOpen", shared::TERMINAL_OPEN),
        ("terminalWrite", shared::TERMINAL_WRITE),
        ("terminalResize", shared::TERMINAL_RESIZE),
        ("terminalClose", shared::TERMINAL_CLOSE),
        ("botList", shared::BOT_LIST),
        ("botGet", shared::BOT_GET),
        ("botTaskList", shared::BOT_TASK_LIST),
        ("botTaskCreate", shared::BOT_TASK_CREATE),
        ("botTaskArchive", shared::BOT_TASK_ARCHIVE),
        ("botItemList", shared::BOT_ITEM_LIST),
        ("botItemAnswer", shared::BOT_ITEM_ANSWER),
        ("botItemSnooze", shared::BOT_ITEM_SNOOZE),
        ("botRoutineList", shared::BOT_ROUTINE_LIST),
        ("botRoutineRunNow", shared::BOT_ROUTINE_RUN_NOW),
        ("botRoutineToggle", shared::BOT_ROUTINE_TOGGLE),
        ("botEstopGet", shared::BOT_ESTOP_GET),
        ("botEstopSet", shared::BOT_ESTOP_SET),
        ("botLearningList", shared::BOT_LEARNING_LIST),
        ("botLearningDecide", shared::BOT_LEARNING_DECIDE),
        (
            "botConnectorPairingList",
            shared::BOT_CONNECTOR_PAIRING_LIST,
        ),
        (
            "botConnectorPairingResolve",
            shared::BOT_CONNECTOR_PAIRING_RESOLVE,
        ),
        ("botChannelList", shared::BOT_CHANNEL_LIST),
        ("botChannelMessages", shared::BOT_CHANNEL_MESSAGES),
        ("botChannelSend", shared::BOT_CHANNEL_SEND),
        ("botTopicNew", shared::BOT_TOPIC_NEW),
        ("botChannelRetry", shared::BOT_CHANNEL_RETRY),
        ("kbList", shared::KB_LIST),
        ("kbTree", shared::KB_TREE),
        ("kbSubscribe", shared::KB_SUBSCRIBE),
        ("kbUnsubscribe", shared::KB_UNSUBSCRIBE),
        ("kbNoteRead", shared::KB_NOTE_READ),
        ("kbNoteCreate", shared::KB_NOTE_CREATE),
        ("kbNoteUpdate", shared::KB_NOTE_UPDATE),
        ("kbNoteRename", shared::KB_NOTE_RENAME),
        ("kbNoteDelete", shared::KB_NOTE_DELETE),
        ("kbNoteRestore", shared::KB_NOTE_RESTORE),
        ("kbTrashList", shared::KB_TRASH_LIST),
        ("kbTrashPurge", shared::KB_TRASH_PURGE),
        ("kbHistoryList", shared::KB_HISTORY_LIST),
        ("kbHistoryDiff", shared::KB_HISTORY_DIFF),
        ("kbHistoryRestore", shared::KB_HISTORY_RESTORE),
        ("kbSearch", shared::KB_SEARCH),
        ("kbLinksBacklinks", shared::KB_LINKS_BACKLINKS),
        ("kbLinksOutlinks", shared::KB_LINKS_OUTLINKS),
        ("kbGraphLocal", shared::KB_GRAPH_LOCAL),
        ("kbGraphGlobal", shared::KB_GRAPH_GLOBAL),
        ("kbTypeList", shared::KB_TYPE_LIST),
        ("kbTypeUpsert", shared::KB_TYPE_UPSERT),
        ("kbTypeDelete", shared::KB_TYPE_DELETE),
        ("kbViewList", shared::KB_VIEW_LIST),
        ("kbViewQuery", shared::KB_VIEW_QUERY),
        ("kbViewUpsert", shared::KB_VIEW_UPSERT),
        ("kbViewDelete", shared::KB_VIEW_DELETE),
        ("kbTemplateList", shared::KB_TEMPLATE_LIST),
        ("kbTemplateApply", shared::KB_TEMPLATE_APPLY),
        ("kbDailyOpen", shared::KB_DAILY_OPEN),
        ("kbBookmarksList", shared::KB_BOOKMARKS_LIST),
        ("kbBookmarksSet", shared::KB_BOOKMARKS_SET),
        ("kbCapture", shared::KB_CAPTURE),
        ("kbTaskList", shared::KB_TASK_LIST),
        ("kbTaskSetDue", shared::KB_TASK_SET_DUE),
        ("kbTaskSetChecked", shared::KB_TASK_SET_CHECKED),
        ("kbAssetUploadChunk", shared::KB_ASSET_UPLOAD_CHUNK),
        ("kbAssetReadChunk", shared::KB_ASSET_READ_CHUNK),
        ("kbDistillPreview", shared::KB_DISTILL_PREVIEW),
        ("kbDistillCommit", shared::KB_DISTILL_COMMIT),
        ("kbAskStatus", shared::KB_ASK_STATUS),
        ("kbAskPrepare", shared::KB_ASK_PREPARE),
        ("kbAskAnswer", shared::KB_ASK_ANSWER),
        ("kbAskOpen", shared::KB_ASK_OPEN),
        ("kbAskRelease", shared::KB_ASK_RELEASE),
        ("kbManualTargets", shared::KB_MANUAL_TARGETS),
        ("kbManualOutline", shared::KB_MANUAL_OUTLINE),
        ("kbManualReview", shared::KB_MANUAL_REVIEW),
        ("kbManualCommit", shared::KB_MANUAL_COMMIT),
        ("kbManualRevert", shared::KB_MANUAL_REVERT),
        ("kbManualRelease", shared::KB_MANUAL_RELEASE),
        ("kbManualRefine", shared::KB_MANUAL_REFINE),
        ("kbReviewList", shared::KB_REVIEW_LIST),
        ("kbReviewVerify", shared::KB_REVIEW_VERIFY),
        ("kbReviewRemove", shared::KB_REVIEW_REMOVE),
        ("kbReviewCase", shared::KB_REVIEW_CASE),
        ("kbReviewFiles", shared::KB_REVIEW_FILES),
        ("kbBoardPage", shared::KB_BOARD_PAGE),
    ];
    writeln!(
        out,
        "/// Canonical JSON-RPC 2.0 methods shared by Desktop and Mobile."
    )
    .unwrap();
    writeln!(out, "abstract final class RpcMethods {{").unwrap();
    for (ident, wire) in shared_consts {
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(wire)
        )
        .unwrap();
    }
    writeln!(out, "\n  /// Explicit Mobile RPC allowlist.").unwrap();
    write_const_string_list(&mut out, "mobileAllowed", MOBILE_ALLOWED_METHODS);
    writeln!(
        out,
        "\n  /// Extension namespaces reserved in `session.welcome` for M2+."
    )
    .unwrap();
    write_const_string_list(
        &mut out,
        "reservedExtensionNamespaces",
        RESERVED_EXTENSION_NAMESPACES,
    );
    writeln!(out, "}}\n").unwrap();

    // Notification method constants
    let notif_consts = [
        ("projectChanged", notifications::PROJECT_CHANGED),
        ("threadChanged", notifications::THREAD_CHANGED),
        ("threadEvent", notifications::THREAD_EVENT),
        ("threadDelta", notifications::THREAD_DELTA),
        ("threadContextUsage", notifications::THREAD_CONTEXT_USAGE),
        ("threadRewound", notifications::THREAD_REWOUND),
        ("requestPending", notifications::REQUEST_PENDING),
        ("requestResolved", notifications::REQUEST_RESOLVED),
        ("capabilitiesChanged", notifications::CAPABILITIES_CHANGED),
        ("terminalOutput", notifications::TERMINAL_OUTPUT),
        ("terminalExit", notifications::TERMINAL_EXIT),
        ("botChanged", notifications::BOT_CHANGED),
        ("botTaskChanged", notifications::BOT_TASK_CHANGED),
        ("botItemChanged", notifications::BOT_ITEM_CHANGED),
        (
            "botRoutineRunChanged",
            notifications::BOT_ROUTINE_RUN_CHANGED,
        ),
        ("botEstopChanged", notifications::BOT_ESTOP_CHANGED),
        ("botLearningChanged", notifications::BOT_LEARNING_CHANGED),
        ("botConnectorChanged", notifications::BOT_CONNECTOR_CHANGED),
        (
            "botConnectorPairingChanged",
            notifications::BOT_CONNECTOR_PAIRING_CHANGED,
        ),
        ("botChannelChanged", notifications::BOT_CHANNEL_CHANGED),
        (
            "botChannelMessageAppended",
            notifications::BOT_CHANNEL_MESSAGE_APPENDED,
        ),
        (
            "botChannelDispatchChanged",
            notifications::BOT_CHANNEL_DISPATCH_CHANGED,
        ),
        ("kbChanged", notifications::KB_CHANGED),
        ("kbNoteChanged", notifications::KB_NOTE_CHANGED),
        ("kbSchemaChanged", notifications::KB_SCHEMA_CHANGED),
    ];
    writeln!(
        out,
        "/// Real-time server-to-client JSON-RPC 2.0 notification method names."
    )
    .unwrap();
    writeln!(out, "abstract final class RpcNotifications {{").unwrap();
    for (ident, wire) in notif_consts {
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(wire)
        )
        .unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    // Desktop-only method constants
    let desktop_consts = [
        ("projectAdd", desktop_only::PROJECT_ADD),
        ("projectRemove", desktop_only::PROJECT_REMOVE),
        ("worktreeList", desktop_only::WORKTREE_LIST),
        ("worktreeCreate", desktop_only::WORKTREE_CREATE),
        ("worktreeRemove", desktop_only::WORKTREE_REMOVE),
        ("checkpointList", desktop_only::CHECKPOINT_LIST),
        ("checkpointCreate", desktop_only::CHECKPOINT_CREATE),
        ("checkpointDiff", desktop_only::CHECKPOINT_DIFF),
        ("checkpointRestore", desktop_only::CHECKPOINT_RESTORE),
        ("relayView", desktop_only::RELAY_VIEW),
        ("relayTestAndSave", desktop_only::RELAY_TEST_AND_SAVE),
        ("relayClear", desktop_only::RELAY_CLEAR),
        ("pairingView", desktop_only::PAIRING_VIEW),
        ("pairingStart", desktop_only::PAIRING_START),
        ("pairingConfirm", desktop_only::PAIRING_CONFIRM),
        ("pairingCancel", desktop_only::PAIRING_CANCEL),
        ("devicesList", desktop_only::DEVICES_LIST),
        ("devicesRevoke", desktop_only::DEVICES_REVOKE),
        ("hostSetName", desktop_only::HOST_SET_NAME),
        ("agentList", desktop_only::AGENT_LIST),
        ("agentConfigure", desktop_only::AGENT_CONFIGURE),
        ("mcpUpsert", desktop_only::MCP_UPSERT),
        ("mcpToggle", desktop_only::MCP_TOGGLE),
        ("mcpDelete", desktop_only::MCP_DELETE),
        ("mcpProbe", desktop_only::MCP_PROBE),
        ("mcpImport", desktop_only::MCP_IMPORT),
        ("skillRead", desktop_only::SKILL_READ),
        ("skillUpsert", desktop_only::SKILL_UPSERT),
        ("skillToggle", desktop_only::SKILL_TOGGLE),
        ("skillDelete", desktop_only::SKILL_DELETE),
        ("skillImport", desktop_only::SKILL_IMPORT),
        ("agentDelete", desktop_only::AGENT_DELETE),
        ("agentProbe", desktop_only::AGENT_PROBE),
        ("acpRegistryList", desktop_only::ACP_REGISTRY_LIST),
        ("acpRegistryInstall", desktop_only::ACP_REGISTRY_INSTALL),
        ("acpRegistryUninstall", desktop_only::ACP_REGISTRY_UNINSTALL),
        ("agentAuthStart", desktop_only::AGENT_AUTH_START),
        ("agentAuthStatus", desktop_only::AGENT_AUTH_STATUS),
        ("agentAuthRespond", desktop_only::AGENT_AUTH_RESPOND),
        ("agentAuthCancel", desktop_only::AGENT_AUTH_CANCEL),
        ("agentAuthLogout", desktop_only::AGENT_AUTH_LOGOUT),
        ("agentVersionCheck", desktop_only::AGENT_VERSION_CHECK),
        ("agentVersionUpdate", desktop_only::AGENT_VERSION_UPDATE),
        ("agentUsageCheck", desktop_only::AGENT_USAGE_CHECK),
        ("usageSummary", desktop_only::USAGE_SUMMARY),
        ("agentDefaultsGet", desktop_only::AGENT_DEFAULTS_GET),
        ("agentDefaultsSet", desktop_only::AGENT_DEFAULTS_SET),
        ("botCreate", desktop_only::BOT_CREATE),
        ("botUpdate", desktop_only::BOT_UPDATE),
        ("botDelete", desktop_only::BOT_DELETE),
        ("botSoulRead", desktop_only::BOT_SOUL_READ),
        ("botSoulWrite", desktop_only::BOT_SOUL_WRITE),
        ("botMemoryRead", desktop_only::BOT_MEMORY_READ),
        ("botMemoryWrite", desktop_only::BOT_MEMORY_WRITE),
        ("botRoutineUpsert", desktop_only::BOT_ROUTINE_UPSERT),
        ("botRoutineDelete", desktop_only::BOT_ROUTINE_DELETE),
        ("hostDesktopActivity", desktop_only::HOST_DESKTOP_ACTIVITY),
        ("botLearningReview", desktop_only::BOT_LEARNING_REVIEW),
        (
            "botLearningClearGuards",
            desktop_only::BOT_LEARNING_CLEAR_GUARDS,
        ),
        ("botSkillList", desktop_only::BOT_SKILL_LIST),
        ("botSkillDelete", desktop_only::BOT_SKILL_DELETE),
        ("botConnectorList", desktop_only::BOT_CONNECTOR_LIST),
        ("botConnectorUpsert", desktop_only::BOT_CONNECTOR_UPSERT),
        ("botConnectorDelete", desktop_only::BOT_CONNECTOR_DELETE),
        ("botConnectorTest", desktop_only::BOT_CONNECTOR_TEST),
        ("botConnectorEvents", desktop_only::BOT_CONNECTOR_EVENTS),
        (
            "botConnectorDispatchInbound",
            desktop_only::BOT_CONNECTOR_DISPATCH_INBOUND,
        ),
        ("botChannelCreate", desktop_only::BOT_CHANNEL_CREATE),
        ("botChannelUpdate", desktop_only::BOT_CHANNEL_UPDATE),
        ("botChannelDelete", desktop_only::BOT_CHANNEL_DELETE),
        ("kbCreate", desktop_only::KB_CREATE),
        ("kbRegister", desktop_only::KB_REGISTER),
        ("kbUnregister", desktop_only::KB_UNREGISTER),
        ("kbConfigure", desktop_only::KB_CONFIGURE),
        ("kbMountProject", desktop_only::KB_MOUNT_PROJECT),
        ("kbUnmountProject", desktop_only::KB_UNMOUNT_PROJECT),
        ("kbReindex", desktop_only::KB_REINDEX),
        ("kbImportExternal", desktop_only::KB_IMPORT_EXTERNAL),
        ("kbAskInstall", desktop_only::KB_ASK_INSTALL),
        ("kbSetupPreview", desktop_only::KB_SETUP_PREVIEW),
        ("kbSetupConfirm", desktop_only::KB_SETUP_CONFIRM),
    ];
    writeln!(
        out,
        "/// Desktop-only full-control JSON-RPC 2.0 methods (rejected with `FORBIDDEN` for Mobile)."
    )
    .unwrap();
    writeln!(out, "abstract final class DesktopOnlyRpcMethods {{").unwrap();
    for (ident, wire) in desktop_consts {
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(wire)
        )
        .unwrap();
    }
    writeln!(out, "\n  /// Full list of Desktop-only methods.").unwrap();
    write_const_string_list(&mut out, "all", DESKTOP_ONLY_METHODS);
    writeln!(out, "}}\n").unwrap();

    // Admin methods
    let admin_consts = [
        ("hostStatus", admin_methods::HOST_STATUS),
        ("hostSetName", admin_methods::HOST_SET_NAME),
        ("hostStop", admin_methods::HOST_STOP),
        ("relayView", admin_methods::RELAY_VIEW),
        ("relayTestAndSave", admin_methods::RELAY_TEST_AND_SAVE),
        ("relayClear", admin_methods::RELAY_CLEAR),
        ("pairingView", admin_methods::PAIRING_VIEW),
        ("pairingStart", admin_methods::PAIRING_START),
        ("pairingCancel", admin_methods::PAIRING_CANCEL),
        ("pairingConfirm", admin_methods::PAIRING_CONFIRM),
        ("devicesList", admin_methods::DEVICES_LIST),
        ("devicesRevoke", admin_methods::DEVICES_REVOKE),
    ];
    writeln!(
        out,
        "/// Local `host.sock` / Named Pipe NDJSON admin method names."
    )
    .unwrap();
    writeln!(out, "abstract final class AdminMethods {{").unwrap();
    for (ident, wire) in admin_consts {
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(wire)
        )
        .unwrap();
    }
    writeln!(out, "\n  /// All supported local admin control methods.").unwrap();
    write_const_string_list(&mut out, "all", ADMIN_METHODS);
    writeln!(out, "}}\n").unwrap();

    // Error code wire string constants derived from Rust serde serialization
    let error_variants = [
        ("invalidParams", ErrorCode::InvalidParams),
        ("methodNotFound", ErrorCode::MethodNotFound),
        ("forbidden", ErrorCode::Forbidden),
        ("notFound", ErrorCode::NotFound),
        ("conflict", ErrorCode::Conflict),
        ("payloadTooLarge", ErrorCode::PayloadTooLarge),
        ("internalError", ErrorCode::InternalError),
        ("deviceRevoked", ErrorCode::DeviceRevoked),
        ("commandIdConflict", ErrorCode::CommandIdConflict),
        ("threadBusy", ErrorCode::ThreadBusy),
        ("runQueueFull", ErrorCode::RunQueueFull),
        ("agentUnavailable", ErrorCode::AgentUnavailable),
        ("gitInvalidBranchName", ErrorCode::GitInvalidBranchName),
        ("worktreeFailed", ErrorCode::WorktreeFailed),
        ("unknown", ErrorCode::Unknown),
    ];
    writeln!(
        out,
        "/// Unified stable wire error code strings shared by Desktop and Mobile."
    )
    .unwrap();
    writeln!(out, "abstract final class ErrorCodes {{").unwrap();
    for (ident, code) in error_variants {
        let wire = serde_json::to_value(code)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .expect("ErrorCode serializes to string");
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(&wire)
        )
        .unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    let admin_error_variants = [
        ("invalidJson", AdminErrorCode::InvalidJson),
        ("invalidRequest", AdminErrorCode::InvalidRequest),
        ("methodNotFound", AdminErrorCode::MethodNotFound),
        ("invalidParams", AdminErrorCode::InvalidParams),
        ("requestTooLarge", AdminErrorCode::RequestTooLarge),
        ("internalError", AdminErrorCode::InternalError),
    ];
    writeln!(
        out,
        "/// Local `host.sock` NDJSON admin error code wire strings."
    )
    .unwrap();
    writeln!(out, "abstract final class AdminErrorCodes {{").unwrap();
    for (ident, code) in admin_error_variants {
        let wire = serde_json::to_value(code)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .expect("AdminErrorCode serializes to string");
        writeln!(
            out,
            "  static const String {ident} = {};",
            dart_string_literal(&wire)
        )
        .unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    writeln!(
        out,
        "/// Knowledge Base chunking, schema version, and pagination constants."
    )
    .unwrap();
    writeln!(out, "abstract final class KbConstants {{").unwrap();
    writeln!(
        out,
        "  static const int schemaVersion = {KB_SCHEMA_VERSION};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int assetMaxChunkBytes = {KB_ASSET_MAX_CHUNK_BYTES};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int defaultTrashRetentionDays = {KB_DEFAULT_TRASH_RETENTION_DAYS};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int defaultSearchLimit = {KB_DEFAULT_SEARCH_LIMIT};"
    )
    .unwrap();
    writeln!(
        out,
        "  static const int defaultViewPageSize = {KB_DEFAULT_VIEW_PAGE_SIZE};"
    )
    .unwrap();
    writeln!(out, "}}").unwrap();

    out
}

fn write_const_string_list(out: &mut String, ident: &str, items: &[&str]) {
    writeln!(out, "  static const List<String> {ident} = <String>[").unwrap();
    for item in items {
        writeln!(out, "    {},", dart_string_literal(item)).unwrap();
    }
    writeln!(out, "  ];").unwrap();
}

fn render_dart_module(
    module: DartModule,
    defs: &[&IrDef],
    def_kinds: &BTreeMap<String, DefKind>,
    all_defs: &BTreeMap<String, IrDef>,
) -> Result<String, SchemaExportError> {
    let mut imports: BTreeSet<String> = BTreeSet::new();
    let mut body = String::new();

    // Determine required imports across all definitions in this module.
    let mut referenced_types = BTreeSet::new();
    let mut uses_helpers = false;
    let mut uses_constants = false;

    for def in defs {
        match def {
            IrDef::TypedefString { .. } | IrDef::Enum(_) => {}
            IrDef::UntaggedUnion(u) => {
                for m in &u.member_refs {
                    referenced_types.insert(m.clone());
                }
            }
            IrDef::Struct(s) => {
                uses_helpers = true;
                if matches!(
                    s.name.as_str(),
                    "RpcRequest"
                        | "RpcSuccess"
                        | "RpcFailure"
                        | "RpcNotification"
                        | "MobilePairPayload"
                        | "DesktopPairPayload"
                ) {
                    uses_constants = true;
                }
                for f in &s.fields {
                    f.ty.collect_refs(&mut referenced_types);
                }
            }
            IrDef::TaggedUnion(u) => {
                uses_helpers = true;
                for v in &u.variants {
                    for f in &v.fields {
                        f.ty.collect_refs(&mut referenced_types);
                    }
                }
            }
        }
    }

    if uses_constants {
        imports.insert("constants.dart".to_owned());
    }
    if uses_helpers {
        imports.insert("json_helpers.dart".to_owned());
    }
    for ref_name in referenced_types {
        let ref_module = module_for_def(&ref_name)?;
        if ref_module != module {
            imports.insert(ref_module.file_name().to_owned());
        }
    }

    for (idx, def) in defs.iter().enumerate() {
        if idx > 0 {
            body.push('\n');
        }
        match def {
            IrDef::TypedefString { name, doc } => {
                write_dart_doc(&mut body, doc.as_deref(), "");
                writeln!(body, "typedef {name} = String;").unwrap();
            }
            IrDef::Enum(e) => render_dart_enum(&mut body, e),
            IrDef::UntaggedUnion(u) => render_dart_untagged_union(&mut body, u),
            IrDef::Struct(s) => render_dart_struct(&mut body, s, def_kinds, all_defs),
            IrDef::TaggedUnion(u) => render_dart_tagged_union(&mut body, u, def_kinds, all_defs),
        }
    }

    let mut out = dart_generated_header(module.doc_title());
    for imp in imports {
        writeln!(out, "import '{imp}';").unwrap();
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&body);
    Ok(out)
}

fn render_dart_enum(out: &mut String, spec: &EnumSpec) {
    write_dart_doc(out, spec.doc.as_deref(), "");
    writeln!(out, "enum {} {{", spec.name).unwrap();
    for (idx, (dart_name, wire)) in spec.variants.iter().enumerate() {
        let suffix = if idx + 1 == spec.variants.len() {
            ";"
        } else {
            ","
        };
        writeln!(out, "  {dart_name}({}){suffix}", dart_string_literal(wire)).unwrap();
    }
    writeln!(out).unwrap();
    writeln!(out, "  const {}(this.wireValue);", spec.name).unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  final String wireValue;").unwrap();
    writeln!(out).unwrap();
    writeln!(
        out,
        "  /// Parses a wire value, degrading unknown values to [unknown]."
    )
    .unwrap();
    writeln!(out, "  static {} fromJson(Object? raw) {{", spec.name).unwrap();
    writeln!(out, "    if (raw is String) {{").unwrap();
    writeln!(out, "      for (final value in values) {{").unwrap();
    writeln!(out, "        if (value.wireValue == raw) {{").unwrap();
    writeln!(out, "          return value;").unwrap();
    writeln!(out, "        }}").unwrap();
    writeln!(out, "      }}").unwrap();
    writeln!(out, "    }}").unwrap();
    writeln!(out, "    return unknown;").unwrap();
    writeln!(out, "  }}").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  String toJson() => wireValue;").unwrap();

    if spec.name == "ErrorCode" {
        writeln!(out).unwrap();
        writeln!(
            out,
            "  /// Whether errors carrying this code are generally safe to retry."
        )
        .unwrap();
        writeln!(out, "  bool get defaultRetryable => switch (this) {{").unwrap();
        writeln!(out, "        ErrorCode.internalError ||").unwrap();
        writeln!(out, "        ErrorCode.threadBusy ||").unwrap();
        writeln!(out, "        ErrorCode.runQueueFull ||").unwrap();
        writeln!(out, "        ErrorCode.agentUnavailable => true,").unwrap();
        writeln!(out, "        _ => false,").unwrap();
        writeln!(out, "      }};").unwrap();
    }

    writeln!(out, "}}").unwrap();
}

fn render_dart_untagged_union(out: &mut String, spec: &UntaggedUnionSpec) {
    write_dart_doc(out, spec.doc.as_deref(), "");
    writeln!(out, "sealed class {} {{", spec.name).unwrap();
    writeln!(out, "  const {}();", spec.name).unwrap();
    writeln!(out).unwrap();
    writeln!(
        out,
        "  factory {}.fromJson(Map<String, Object?> json) {{",
        spec.name
    )
    .unwrap();
    if spec.name == "RpcMessage" {
        writeln!(
            out,
            "    if (json.containsKey('result') && json.containsKey('id')) {{"
        )
        .unwrap();
        writeln!(out, "      return RpcSuccess.fromJson(json);").unwrap();
        writeln!(out, "    }}").unwrap();
        writeln!(
            out,
            "    if (json.containsKey('error') && json.containsKey('id')) {{"
        )
        .unwrap();
        writeln!(out, "      return RpcFailure.fromJson(json);").unwrap();
        writeln!(out, "    }}").unwrap();
        writeln!(
            out,
            "    if (json.containsKey('method') && json.containsKey('id')) {{"
        )
        .unwrap();
        writeln!(out, "      return RpcRequest.fromJson(json);").unwrap();
        writeln!(out, "    }}").unwrap();
        writeln!(out, "    if (json.containsKey('method')) {{").unwrap();
        writeln!(out, "      return RpcNotification.fromJson(json);").unwrap();
        writeln!(out, "    }}").unwrap();
        writeln!(
            out,
            "    throw FormatException('Unrecognized JSON-RPC 2.0 message: $json');"
        )
        .unwrap();
    } else {
        writeln!(
            out,
            "    throw FormatException('Unsupported untagged union {}: $json');",
            spec.name
        )
        .unwrap();
    }
    writeln!(out, "  }}").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  Map<String, Object?> toJson();").unwrap();
    writeln!(out, "}}").unwrap();
}

fn render_dart_struct(
    out: &mut String,
    spec: &StructSpec,
    def_kinds: &BTreeMap<String, DefKind>,
    all_defs: &BTreeMap<String, IrDef>,
) {
    write_dart_doc(out, spec.doc.as_deref(), "");
    if let Some(parent) = &spec.parent_sealed {
        writeln!(out, "final class {} extends {parent} {{", spec.name).unwrap();
    } else {
        writeln!(out, "final class {} {{", spec.name).unwrap();
    }

    // Constructor
    if spec.fields.is_empty() {
        writeln!(out, "  const {}();", spec.name).unwrap();
    } else {
        writeln!(out, "  const {}({{", spec.name).unwrap();
        for f in &spec.fields {
            let param = ctor_param_expr(&spec.name, f, all_defs);
            writeln!(out, "    {param},").unwrap();
        }
        writeln!(out, "  }});").unwrap();
    }
    writeln!(out).unwrap();

    // fromJson factory
    writeln!(
        out,
        "  factory {}.fromJson(Map<String, Object?> json) {{",
        spec.name
    )
    .unwrap();
    if spec.fields.is_empty() {
        writeln!(out, "    return const {}();", spec.name).unwrap();
    } else {
        writeln!(out, "    return {}(", spec.name).unwrap();
        for f in &spec.fields {
            let decode_expr = field_from_json_expr(f, def_kinds, all_defs);
            writeln!(out, "      {}: {decode_expr},", f.dart_name).unwrap();
        }
        writeln!(out, "    );").unwrap();
    }
    writeln!(out, "  }}").unwrap();
    writeln!(out).unwrap();

    // Fields
    for f in &spec.fields {
        writeln!(
            out,
            "  final {} {};",
            f.ty.dart_name(f.nullable),
            f.dart_name
        )
        .unwrap();
    }
    if !spec.fields.is_empty() {
        writeln!(out).unwrap();
    }

    // toJson
    if spec.parent_sealed.is_some() {
        writeln!(out, "  @override").unwrap();
    }
    writeln!(
        out,
        "  Map<String, Object?> toJson() => <String, Object?>{{"
    )
    .unwrap();
    for f in &spec.fields {
        write_field_to_json_entry(out, f, def_kinds, "        ");
    }
    writeln!(out, "      }};").unwrap();

    // Equality, hashCode, toString
    write_value_semantics(out, &spec.name, &spec.fields, None);
    writeln!(out, "}}").unwrap();
}

fn render_dart_tagged_union(
    out: &mut String,
    spec: &TaggedUnionSpec,
    def_kinds: &BTreeMap<String, DefKind>,
    all_defs: &BTreeMap<String, IrDef>,
) {
    let unknown_class = format!("{}Unknown", spec.name);
    let tag_prop = &spec.tag_field;
    let raw_tag_field = format!("raw{}", wire_to_pascal(tag_prop));

    write_dart_doc(out, spec.doc.as_deref(), "");
    writeln!(out, "sealed class {} {{", spec.name).unwrap();
    writeln!(out, "  const {}();", spec.name).unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  String get {tag_prop};").unwrap();
    writeln!(out).unwrap();
    writeln!(
        out,
        "  factory {}.fromJson(Map<String, Object?> json) {{",
        spec.name
    )
    .unwrap();
    writeln!(
        out,
        "    final tag = json[{}];",
        dart_string_literal(tag_prop)
    )
    .unwrap();
    writeln!(out, "    return switch (tag) {{").unwrap();
    for v in &spec.variants {
        writeln!(
            out,
            "      {} => {}.fromJson(json),",
            dart_string_literal(&v.wire_tag),
            v.class_name
        )
        .unwrap();
    }
    writeln!(
        out,
        "      _ => {unknown_class}(\n        {raw_tag_field}: tag is String ? tag : 'unknown',\n        rawJson: Map<String, Object?>.unmodifiable(json),\n      ),"
    )
    .unwrap();
    writeln!(out, "    }};").unwrap();
    writeln!(out, "  }}").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  Map<String, Object?> toJson();").unwrap();
    writeln!(out, "}}").unwrap();

    for v in &spec.variants {
        writeln!(out).unwrap();
        write_dart_doc(out, v.doc.as_deref(), "");
        writeln!(out, "final class {} extends {} {{", v.class_name, spec.name).unwrap();
        if v.fields.is_empty() {
            writeln!(out, "  const {}();", v.class_name).unwrap();
        } else {
            writeln!(out, "  const {}({{", v.class_name).unwrap();
            for f in &v.fields {
                let param = ctor_param_expr(&v.class_name, f, all_defs);
                writeln!(out, "    {param},").unwrap();
            }
            writeln!(out, "  }});").unwrap();
        }
        writeln!(out).unwrap();
        writeln!(
            out,
            "  factory {}.fromJson(Map<String, Object?> json) {{",
            v.class_name
        )
        .unwrap();
        if v.fields.is_empty() {
            writeln!(out, "    return const {}();", v.class_name).unwrap();
        } else {
            writeln!(out, "    return {}(", v.class_name).unwrap();
            for f in &v.fields {
                let decode_expr = field_from_json_expr(f, def_kinds, all_defs);
                writeln!(out, "      {}: {decode_expr},", f.dart_name).unwrap();
            }
            writeln!(out, "    );").unwrap();
        }
        writeln!(out, "  }}").unwrap();
        writeln!(out).unwrap();
        writeln!(out, "  @override").unwrap();
        writeln!(
            out,
            "  String get {tag_prop} => {};",
            dart_string_literal(&v.wire_tag)
        )
        .unwrap();
        for f in &v.fields {
            writeln!(
                out,
                "  final {} {};",
                f.ty.dart_name(f.nullable),
                f.dart_name
            )
            .unwrap();
        }
        writeln!(out).unwrap();
        writeln!(out, "  @override").unwrap();
        writeln!(
            out,
            "  Map<String, Object?> toJson() => <String, Object?>{{"
        )
        .unwrap();
        writeln!(
            out,
            "        {}: {},",
            dart_string_literal(tag_prop),
            dart_string_literal(&v.wire_tag)
        )
        .unwrap();
        for f in &v.fields {
            write_field_to_json_entry(out, f, def_kinds, "        ");
        }
        writeln!(out, "      }};").unwrap();

        write_value_semantics(out, &v.class_name, &v.fields, Some(tag_prop));
        writeln!(out, "}}").unwrap();
    }

    // Forward-compatible Unknown variant
    writeln!(out).unwrap();
    writeln!(
        out,
        "/// Forward-compatible fallback for unrecognized `{}` variants.",
        spec.name
    )
    .unwrap();
    writeln!(out, "final class {unknown_class} extends {} {{", spec.name).unwrap();
    writeln!(out, "  const {unknown_class}({{").unwrap();
    writeln!(out, "    this.{raw_tag_field} = 'unknown',").unwrap();
    writeln!(out, "    this.rawJson = const <String, Object?>{{}},").unwrap();
    writeln!(out, "  }});").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  final String {raw_tag_field};").unwrap();
    writeln!(out, "  final Map<String, Object?> rawJson;").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    writeln!(out, "  String get {tag_prop} => {raw_tag_field};").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    writeln!(
        out,
        "  Map<String, Object?> toJson() => <String, Object?>{{"
    )
    .unwrap();
    writeln!(out, "        ...rawJson,").unwrap();
    writeln!(
        out,
        "        {}: {raw_tag_field},",
        dart_string_literal(tag_prop)
    )
    .unwrap();
    writeln!(out, "      }};").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    writeln!(out, "  bool operator ==(Object other) =>").unwrap();
    writeln!(out, "      identical(this, other) ||").unwrap();
    writeln!(out, "      (other is {unknown_class} &&").unwrap();
    writeln!(out, "          {raw_tag_field} == other.{raw_tag_field} &&").unwrap();
    writeln!(out, "          jsonDeepEquals(rawJson, other.rawJson));").unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    writeln!(
        out,
        "  int get hashCode => Object.hash({raw_tag_field}, jsonDeepHash(rawJson));"
    )
    .unwrap();
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    writeln!(
        out,
        "  String toString() => '{unknown_class}({raw_tag_field}: ${raw_tag_field}, rawJson: $rawJson)';"
    )
    .unwrap();
    writeln!(out, "}}").unwrap();
}

fn dart_field_default_expr(
    f: &FieldSpec,
    all_defs: &BTreeMap<String, IrDef>,
    allow_struct_default: bool,
) -> Option<String> {
    if f.nullable || f.deser_required {
        return None;
    }
    match &f.ty {
        DartType::Bool => {
            let d = f
                .default_value
                .as_ref()
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Some(d.to_string())
        }
        DartType::List(inner) => Some(format!("const <{}>[]", inner.base_dart_name())),
        DartType::Int => {
            let num = f.default_value.as_ref()?.as_number()?;
            if let Some(i) = num.as_i64() {
                Some(i.to_string())
            } else {
                num.as_u64().map(|u| u.to_string())
            }
        }
        DartType::Double => {
            let d = f.default_value.as_ref()?.as_f64()?;
            if !d.is_finite() {
                return None;
            }
            if d.fract() == 0.0 {
                Some(format!("{d:.1}"))
            } else {
                Some(d.to_string())
            }
        }
        DartType::String => f.default_value.as_ref()?.as_str().map(dart_string_literal),
        DartType::Ref(ref_name) => match all_defs.get(ref_name)? {
            IrDef::TypedefString { .. } => {
                f.default_value.as_ref()?.as_str().map(dart_string_literal)
            }
            IrDef::Enum(enum_spec) => {
                let wire = f.default_value.as_ref()?.as_str()?;
                let (dart_ident, _) = enum_spec.variants.iter().find(|(_, w)| w == wire)?;
                Some(format!("{ref_name}.{dart_ident}"))
            }
            IrDef::Struct(struct_spec) if allow_struct_default => {
                let default_obj = f.default_value.as_ref()?.as_object()?;
                if struct_matches_const_default_ctor(struct_spec, default_obj, all_defs) {
                    Some(format!("const {ref_name}()"))
                } else {
                    None
                }
            }
            _ => None,
        },
        DartType::Any => None,
    }
}

fn struct_matches_const_default_ctor(
    spec: &StructSpec,
    default_obj: &Map<String, Value>,
    all_defs: &BTreeMap<String, IrDef>,
) -> bool {
    // Every field on the target struct must be optional in its Dart `const` constructor.
    for sf in &spec.fields {
        let is_optional = sf.nullable
            || (sf.ty == DartType::Any && !sf.deser_required)
            || dart_field_default_expr(sf, all_defs, false).is_some();
        if !is_optional {
            return false;
        }
    }
    // Every key present in the schema default object must match the target field's Dart default.
    for (k, v) in default_obj {
        let Some(sf) = spec.fields.iter().find(|f| f.json_name == *k) else {
            return false;
        };
        let matches = match v {
            Value::Null => sf.nullable,
            Value::Array(arr) if arr.is_empty() => {
                matches!(sf.ty, DartType::List(_)) && !sf.deser_required
            }
            other => sf.default_value.as_ref() == Some(other),
        };
        if !matches {
            return false;
        }
    }
    true
}

fn ctor_param_expr(owner_name: &str, f: &FieldSpec, all_defs: &BTreeMap<String, IrDef>) -> String {
    // Provide ergonomic defaults for canonical envelope/payload discriminators & versions.
    match (owner_name, f.json_name.as_str()) {
        ("RpcRequest" | "RpcSuccess" | "RpcFailure" | "RpcNotification", "jsonrpc") => {
            return "this.jsonrpc = ProtocolConstants.jsonRpcVersion".to_owned();
        }
        ("MobilePairPayload", "type") => {
            return "this.type = PairingConstants.mobilePairType".to_owned();
        }
        ("MobilePairPayload", "version") => {
            return "this.version = PairingConstants.payloadVersion".to_owned();
        }
        ("DesktopPairPayload", "type") => {
            return "this.type = PairingConstants.desktopPairType".to_owned();
        }
        ("DesktopPairPayload", "version") => {
            return "this.version = PairingConstants.payloadVersion".to_owned();
        }
        _ => {}
    }

    if f.ty == DartType::Any {
        if f.deser_required {
            return format!("required this.{}", f.dart_name);
        }
        if f.ser_required {
            // e.g. `HandshakeControlFrameSessionWelcome.extensions` (`default_empty_object`).
            return format!("this.{} = const <String, Object?>{{}}", f.dart_name);
        }
        return format!("this.{}", f.dart_name);
    }

    if f.nullable {
        return format!("this.{}", f.dart_name);
    }

    if let Some(default_expr) = dart_field_default_expr(f, all_defs, true) {
        return format!("this.{} = {default_expr}", f.dart_name);
    }

    format!("required this.{}", f.dart_name)
}

fn field_from_json_expr(
    f: &FieldSpec,
    def_kinds: &BTreeMap<String, DefKind>,
    all_defs: &BTreeMap<String, IrDef>,
) -> String {
    let key = dart_string_literal(&f.json_name);
    let default_expr = dart_field_default_expr(f, all_defs, true);
    match &f.ty {
        DartType::Any => {
            if f.deser_required {
                format!("readRequiredJsonAny(json, {key})")
            } else if f.ser_required {
                // `#[serde(default = "default_empty_object")]` on `Value`
                format!("json.containsKey({key}) ? json[{key}] : const <String, Object?>{{}}")
            } else {
                format!("json[{key}]")
            }
        }
        DartType::String => {
            if f.nullable {
                format!("readOptionalJsonString(json, {key})")
            } else if let Some(d) = default_expr {
                format!("readOptionalJsonString(json, {key}) ?? {d}")
            } else {
                format!("readJsonString(json, {key})")
            }
        }
        DartType::Int => {
            if f.nullable {
                format!("readOptionalJsonInt(json, {key})")
            } else if let Some(d) = default_expr {
                format!("readOptionalJsonInt(json, {key}) ?? {d}")
            } else {
                format!("readJsonInt(json, {key})")
            }
        }
        DartType::Double => {
            if f.nullable {
                format!("readOptionalJsonDouble(json, {key})")
            } else if let Some(d) = default_expr {
                format!("readOptionalJsonDouble(json, {key}) ?? {d}")
            } else {
                format!("readJsonDouble(json, {key})")
            }
        }
        DartType::Bool => {
            if f.nullable {
                format!("readOptionalJsonBool(json, {key})")
            } else if let Some(d) = default_expr {
                format!("readOptionalJsonBool(json, {key}) ?? {d}")
            } else {
                format!("readJsonBool(json, {key})")
            }
        }
        DartType::Ref(ref_name) => match def_kinds.get(ref_name) {
            Some(DefKind::TypedefString) => {
                if f.nullable {
                    format!("readOptionalJsonString(json, {key})")
                } else if let Some(d) = default_expr {
                    format!("readOptionalJsonString(json, {key}) ?? {d}")
                } else {
                    format!("readJsonString(json, {key})")
                }
            }
            Some(DefKind::Enum) => {
                if f.nullable {
                    format!("readOptionalJsonEnum(json, {key}, {ref_name}.fromJson)")
                } else if let Some(d) = default_expr {
                    format!("readOptionalJsonEnum(json, {key}, {ref_name}.fromJson) ?? {d}")
                } else {
                    format!("{ref_name}.fromJson(readJsonString(json, {key}))")
                }
            }
            Some(DefKind::Struct | DefKind::TaggedUnion | DefKind::UntaggedUnion) | None => {
                if f.nullable {
                    format!("readOptionalJsonModel(json, {key}, {ref_name}.fromJson)")
                } else if let Some(d) = default_expr {
                    format!("readOptionalJsonModel(json, {key}, {ref_name}.fromJson) ?? {d}")
                } else {
                    format!("{ref_name}.fromJson(readJsonObject(json, {key}))")
                }
            }
        },
        DartType::List(inner) => {
            let elem_type = inner.base_dart_name();
            let item_decoder = list_item_decoder_expr(inner, &f.json_name, def_kinds);
            if f.nullable {
                format!("readOptionalJsonList<{elem_type}>(json, {key}, {item_decoder})")
            } else if !f.deser_required {
                format!(
                    "readOptionalJsonList<{elem_type}>(json, {key}, {item_decoder}) ?? const <{elem_type}>[]"
                )
            } else {
                format!("readJsonList<{elem_type}>(json, {key}, {item_decoder})")
            }
        }
    }
}

fn list_item_decoder_expr(
    inner: &DartType,
    field_json_name: &str,
    def_kinds: &BTreeMap<String, DefKind>,
) -> String {
    let ctx = dart_string_literal(field_json_name);
    match inner {
        DartType::String => format!("(item) => coerceJsonString(item, {ctx})"),
        DartType::Int => format!("(item) => coerceJsonInt(item, {ctx})"),
        DartType::Double => format!("(item) => coerceJsonDouble(item, {ctx})"),
        DartType::Bool => format!("(item) => coerceJsonBool(item, {ctx})"),
        DartType::Any => "(item) => item".to_owned(),
        DartType::Ref(ref_name) => match def_kinds.get(ref_name) {
            Some(DefKind::TypedefString) => format!("(item) => coerceJsonString(item, {ctx})"),
            Some(DefKind::Enum) => format!("{ref_name}.fromJson"),
            Some(DefKind::Struct | DefKind::TaggedUnion | DefKind::UntaggedUnion) | None => {
                format!("(item) => {ref_name}.fromJson(coerceJsonObject(item, {ctx}))")
            }
        },
        DartType::List(_) => "(item) => item".to_owned(),
    }
}

fn write_field_to_json_entry(
    out: &mut String,
    f: &FieldSpec,
    def_kinds: &BTreeMap<String, DefKind>,
    indent: &str,
) {
    let key = dart_string_literal(&f.json_name);
    let name = &f.dart_name;

    if f.ser_required {
        let val = encode_value_expr(name, &f.ty, f.nullable, def_kinds);
        writeln!(out, "{indent}{key}: {val},").unwrap();
        return;
    }

    // Field is conditionally skipped on serialization (`skip_serializing_if`).
    if f.nullable {
        let non_null_val = encode_value_expr("value", &f.ty, false, def_kinds);
        if non_null_val == "value" {
            writeln!(out, "{indent}if ({name} != null) {key}: {name},").unwrap();
        } else {
            writeln!(
                out,
                "{indent}if ({name} case final value?) {key}: {non_null_val},"
            )
            .unwrap();
        }
    } else if matches!(f.ty, DartType::List(_)) {
        let val = encode_value_expr(name, &f.ty, false, def_kinds);
        writeln!(out, "{indent}if ({name}.isNotEmpty) {key}: {val},").unwrap();
    } else if f.ty == DartType::Bool {
        let d = f
            .default_value
            .as_ref()
            .and_then(Value::as_bool)
            .unwrap_or(false);
        writeln!(out, "{indent}if ({name} != {d}) {key}: {name},").unwrap();
    } else {
        let val = encode_value_expr(name, &f.ty, false, def_kinds);
        writeln!(out, "{indent}{key}: {val},").unwrap();
    }
}

fn encode_value_expr(
    var: &str,
    ty: &DartType,
    nullable: bool,
    def_kinds: &BTreeMap<String, DefKind>,
) -> String {
    match ty {
        DartType::String | DartType::Int | DartType::Double | DartType::Bool | DartType::Any => {
            var.to_owned()
        }
        DartType::Ref(ref_name) => match def_kinds.get(ref_name) {
            Some(DefKind::TypedefString) => var.to_owned(),
            Some(
                DefKind::Enum | DefKind::Struct | DefKind::TaggedUnion | DefKind::UntaggedUnion,
            )
            | None => {
                if nullable {
                    format!("{var}?.toJson()")
                } else {
                    format!("{var}.toJson()")
                }
            }
        },
        DartType::List(inner) => {
            let elem_encode = encode_value_expr("item", inner, false, def_kinds);
            if elem_encode == "item" {
                var.to_owned()
            } else if nullable {
                format!("{var}?.map((item) => {elem_encode}).toList()")
            } else {
                format!("{var}.map((item) => {elem_encode}).toList()")
            }
        }
    }
}

fn write_value_semantics(
    out: &mut String,
    class_name: &str,
    fields: &[FieldSpec],
    _tag_prop: Option<&str>,
) {
    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    if fields.is_empty() {
        writeln!(
            out,
            "  bool operator ==(Object other) => identical(this, other) || other is {class_name};"
        )
        .unwrap();
        writeln!(out).unwrap();
        writeln!(out, "  @override").unwrap();
        writeln!(out, "  int get hashCode => ({class_name}).hashCode;").unwrap();
        writeln!(out).unwrap();
        writeln!(out, "  @override").unwrap();
        writeln!(out, "  String toString() => '{class_name}()';").unwrap();
        return;
    }

    writeln!(out, "  bool operator ==(Object other) =>").unwrap();
    writeln!(out, "      identical(this, other) ||").unwrap();
    writeln!(out, "      (other is {class_name} &&").unwrap();
    for (idx, f) in fields.iter().enumerate() {
        let name = &f.dart_name;
        let cmp = if needs_deep_equality(&f.ty) {
            format!("jsonDeepEquals({name}, other.{name})")
        } else {
            format!("{name} == other.{name}")
        };
        let suffix = if idx + 1 == fields.len() { ");" } else { " &&" };
        writeln!(out, "          {cmp}{suffix}").unwrap();
    }

    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    if fields.len() == 1 {
        let f = &fields[0];
        let h = field_hash_expr(f);
        writeln!(out, "  int get hashCode => {h};").unwrap();
    } else if fields.len() <= 20 {
        writeln!(out, "  int get hashCode => Object.hash(").unwrap();
        for f in fields {
            writeln!(out, "        {},", field_hash_expr(f)).unwrap();
        }
        writeln!(out, "      );").unwrap();
    } else {
        writeln!(out, "  int get hashCode => Object.hashAll(<Object?>[").unwrap();
        for f in fields {
            writeln!(out, "        {},", field_hash_expr(f)).unwrap();
        }
        writeln!(out, "      ]);").unwrap();
    }

    writeln!(out).unwrap();
    writeln!(out, "  @override").unwrap();
    let mut parts = Vec::with_capacity(fields.len());
    for f in fields {
        parts.push(format!("{}: ${}", f.dart_name, f.dart_name));
    }
    writeln!(
        out,
        "  String toString() => '{class_name}({})';",
        parts.join(", ")
    )
    .unwrap();
}

fn needs_deep_equality(ty: &DartType) -> bool {
    matches!(ty, DartType::List(_) | DartType::Any)
}

fn field_hash_expr(f: &FieldSpec) -> String {
    if needs_deep_equality(&f.ty) {
        format!("jsonDeepHash({})", f.dart_name)
    } else {
        format!("{}.hashCode", f.dart_name)
    }
}

fn write_dart_doc(out: &mut String, doc: Option<&str>, indent: &str) {
    let Some(doc) = doc else {
        return;
    };
    for line in doc.lines() {
        let cleaned = line.trim();
        if cleaned.is_empty() {
            writeln!(out, "{indent}///").unwrap();
        } else {
            // Convert Rust intra-doc `[`Type`]` / `[Type]` links to plain code spans so Dart
            // `comment_references` never trips on Rust symbol names.
            let sanitized = cleaned
                .replace("[`", "`")
                .replace("`]", "`")
                .replace(['[', ']'], "`");
            writeln!(out, "{indent}/// {sanitized}").unwrap();
        }
    }
}

fn dart_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn wire_to_pascal(raw: &str) -> String {
    let mut out = String::new();
    let mut cap_next = true;
    for ch in raw.chars() {
        if matches!(ch, '-' | '_' | '.' | ' ' | '/') {
            cap_next = true;
        } else if cap_next {
            out.extend(ch.to_uppercase());
            cap_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

fn wire_to_lower_camel(raw: &str) -> String {
    let all_caps_or_sep = raw.chars().all(|c| !c.is_ascii_lowercase());
    let mut out = String::new();
    let mut first_word = true;
    let mut cap_next = false;
    for ch in raw.chars() {
        if matches!(ch, '-' | '_' | '.' | ' ' | '/') {
            if !out.is_empty() {
                cap_next = true;
                first_word = false;
            }
            continue;
        }
        if first_word {
            if all_caps_or_sep {
                out.extend(ch.to_lowercase());
            } else {
                out.push(ch);
            }
        } else if cap_next {
            out.extend(ch.to_uppercase());
            cap_next = false;
        } else if all_caps_or_sep {
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    sanitize_dart_ident(&out)
}

fn sanitize_dart_ident(raw: &str) -> String {
    const RESERVED: &[&str] = &[
        "assert", "break", "case", "catch", "class", "const", "continue", "default", "do", "else",
        "enum", "extends", "false", "final", "finally", "for", "if", "in", "is", "new", "null",
        "rethrow", "return", "super", "switch", "this", "throw", "true", "try", "var", "void",
        "while", "with",
    ];
    if RESERVED.contains(&raw) {
        format!("{raw}Value")
    } else {
        raw.to_owned()
    }
}
