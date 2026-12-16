//! UI-agnostic multi-host client state machine, per-thread timeline reducer, offline snapshot
//! cache, and remote Noise IK initiator client.

pub mod bots;
pub mod remote;
pub mod timeline;

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use pigcode_protocol::methods::{
    AcpRegistryInstallParams, AcpRegistryInstallResult, AcpRegistryListParams,
    AcpRegistryListResult, AcpRegistryUninstallParams, AcpRegistryUninstallResult,
    AgentAuthCancelParams, AgentAuthCancelResult, AgentAuthLogoutParams, AgentAuthLogoutResult,
    AgentAuthRespondParams, AgentAuthStartParams, AgentAuthStatusParams, AgentDefaultsGetResult,
    AgentDefaultsSetParams, AgentDefaultsSetResult, AgentDeleteParams, AgentDeleteResult,
    AgentProbeParams, AgentProbeResult, AgentUsageCheckParams, AgentUsageCheckResult,
    AgentVersionCheckParams, AgentVersionCheckResult, AgentVersionUpdateParams,
    AgentVersionUpdateResult, McpDeleteParams, McpDeleteResult, McpImportParams, McpImportResult,
    McpListParams, McpListResult, McpProbeParams, McpProbeResult, McpToggleParams, McpToggleResult,
    McpUpsertParams, McpUpsertResult, PairingViewResult, RelayViewResult, SkillDeleteParams,
    SkillDeleteResult, SkillImportParams, SkillImportResult, SkillListParams, SkillListResult,
    SkillReadParams, SkillReadResult, SkillToggleParams, SkillToggleResult, SkillUpsertParams,
    SkillUpsertResult, ThreadEventsResult, ThreadSubscribeResult, UsageSummaryParams,
    UsageSummaryResult, desktop_only, shared,
};
use pigcode_protocol::{
    AgentInstanceOption, CheckpointSummary, DeviceSummary, HostEvent, HostId, HostSummary,
    ProjectId, ProjectSummary, ThreadEventPayload, ThreadId, ThreadStatus, ThreadSummary,
    WorktreeSummary,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use bots::{BotRpcExt, BotsState, MAX_CACHED_ROUTINE_RUNS_PER_BOT, is_item_snoozed_at};
pub use pigcode_protocol::kb;
pub use pigcode_protocol::{
    AcpAuthMethodSummary, AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult,
    AcpRegistryEntry, AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, AgentConfigSummary,
    AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod, AgentInstanceOrigin,
    AgentInstanceUsageSnapshot, AgentLocalUsageSummary, AgentModelOption, AgentModelSelection,
    AgentModelUsageSummary, AgentUsageLimits, AgentUsageUnavailableReason, AgentUsageWindow,
    AgentUsageWindowKind, AgentVersionInfo, AgentVersionStatus, AttachmentId, BotAvatarConfig,
    BotBackupModel, BotCodeWorktreeMode, BotCreateParams, BotCreateResult, BotDeleteParams,
    BotDeleteResult, BotDetail, BotDocReadParams, BotDocReadResult, BotDocWriteParams,
    BotDocWriteResult, BotEstopSetParams, BotEstopStatus, BotExternalActionPolicy, BotGetParams,
    BotGetResult, BotId, BotItemAnswerParams, BotItemAnswerResult, BotItemId, BotItemListParams,
    BotItemListResult, BotItemQuestion, BotItemSnoozeParams, BotItemSnoozeResult, BotItemStatus,
    BotItemSummary, BotListParams, BotListResult, BotMemoryMode, BotNotifyPolicy,
    BotPermissionLevel, BotRoutineDeleteResult, BotRoutineId, BotRoutineIdParams,
    BotRoutineListParams, BotRoutineListResult, BotRoutineMissedPolicy, BotRoutineRunId,
    BotRoutineRunNowResult, BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode,
    BotRoutineSummary, BotRoutineToggleParams, BotRoutineToggleResult, BotRoutineTriggerKind,
    BotRoutineUpsertParams, BotRoutineUpsertResult, BotSummary, BotTaskArchiveParams,
    BotTaskArchiveResult, BotTaskCreateParams, BotTaskCreateResult, BotTaskListParams,
    BotTaskListResult, BotTaskState, BotTaskSummary, BotThreadKind, BotUnattendedPolicy,
    BotUpdateParams, BotUpdateResult, CapabilityChangeKind, HostDesktopActivityParams,
    HostDesktopActivityResult, ImageAttachmentRef, InitiatorKind, McpDiscoveredFile,
    McpProbeSummary, McpServerEntry, McpServerScope, McpServerSource, McpToolSummary, McpTransport,
    ModelEffortOption, SkillDetail, SkillRef, SkillScope, SkillSource, SkillSummary,
    UsageBucketSlice, UsageInstanceBreakdown, UsageKpiSummary, UsageLogEntry, UsageModelBreakdown,
    UsageRange, UsageTimeBucket,
};
pub use remote::{
    RemoteClientError, RemoteHostCredentials, RemotePairingUpdate, RemoteRpcSession,
    RemoteSessionWelcome, current_desktop_platform, notification_to_host_event,
};
pub use timeline::{
    ProjectedTurn, RUN_STALLED_NOTICE_KEY, SubagentWakeupInfo, SummaryCategory, SummaryCounts,
    SummaryIconKind, ThreadTimeline, TimelineItem, ToolFamily, ToolScreenshotAttachment,
    ToolStatus, ToolTraceItem, TurnAnswer, TurnCheckpoint, TurnFileChange, TurnNotice,
    TurnQuestionItem, TurnStatus, TurnSubagentCall, TurnToolCall, TurnWorkItem, WorkEntry,
    active_summary_item, classify_tool_family, extract_tool_screenshot_attachments,
    group_summaries, is_empty_streaming_shell, is_hidden_tool, joins_summary, parse_leading_json,
    summary_category, summary_counts, summary_icon_kind, turn_elapsed_secs,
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
            if matches!(
                method,
                desktop_only::ACP_REGISTRY_INSTALL
                    | desktop_only::ACP_REGISTRY_PREPARE
                    | desktop_only::AGENT_VERSION_UPDATE
            ) {
                self.call_raw_with_timeout(method, params, std::time::Duration::from_secs(200))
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

    fn agent_auth_start<'a>(
        &'a self,
        params: &'a AgentAuthStartParams,
    ) -> ClientRpcFuture<'a, Result<AgentAuthStatusResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_AUTH_START, params)
    }

    fn agent_auth_status<'a>(
        &'a self,
        params: &'a AgentAuthStatusParams,
    ) -> ClientRpcFuture<'a, Result<AgentAuthStatusResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_AUTH_STATUS, params)
    }

    fn agent_auth_respond<'a>(
        &'a self,
        params: &'a AgentAuthRespondParams,
    ) -> ClientRpcFuture<'a, Result<AgentAuthStatusResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_AUTH_RESPOND, params)
    }

    fn agent_auth_cancel<'a>(
        &'a self,
        params: &'a AgentAuthCancelParams,
    ) -> ClientRpcFuture<'a, Result<AgentAuthCancelResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_AUTH_CANCEL, params)
    }

    fn agent_auth_logout<'a>(
        &'a self,
        params: &'a AgentAuthLogoutParams,
    ) -> ClientRpcFuture<'a, Result<AgentAuthLogoutResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_AUTH_LOGOUT, params)
    }

    fn agent_version_check<'a>(
        &'a self,
        params: &'a AgentVersionCheckParams,
    ) -> ClientRpcFuture<'a, Result<AgentVersionCheckResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_VERSION_CHECK, params)
    }

    fn agent_version_update<'a>(
        &'a self,
        params: &'a AgentVersionUpdateParams,
    ) -> ClientRpcFuture<'a, Result<AgentVersionUpdateResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_VERSION_UPDATE, params)
    }

    fn agent_usage_check<'a>(
        &'a self,
        params: &'a AgentUsageCheckParams,
    ) -> ClientRpcFuture<'a, Result<AgentUsageCheckResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_USAGE_CHECK, params)
    }

    fn usage_summary<'a>(
        &'a self,
        params: &'a UsageSummaryParams,
    ) -> ClientRpcFuture<'a, Result<UsageSummaryResult, Self::Error>> {
        self.call_capability_typed(desktop_only::USAGE_SUMMARY, params)
    }

    fn agent_defaults_get<'a>(
        &'a self,
    ) -> ClientRpcFuture<'a, Result<AgentDefaultsGetResult, Self::Error>> {
        Box::pin(async move {
            let raw = self
                .call_json_rpc(
                    desktop_only::AGENT_DEFAULTS_GET,
                    Some(serde_json::json!({})),
                )
                .await?;
            Ok(serde_json::from_value(raw)?)
        })
    }

    fn agent_defaults_set<'a>(
        &'a self,
        params: &'a AgentDefaultsSetParams,
    ) -> ClientRpcFuture<'a, Result<AgentDefaultsSetResult, Self::Error>> {
        self.call_capability_typed(desktop_only::AGENT_DEFAULTS_SET, params)
    }
}

impl<T: HostRpcCaller + ?Sized> CapabilityRpcExt for T {}

/// Extension trait providing strongly-typed async Knowledge Base (`kb.*`) RPCs over any [`HostRpcCaller`].
pub trait KbRpcExt: HostRpcCaller {
    fn call_kb_typed<'a, P, R>(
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

    fn kb_list<'a>(
        &'a self,
        params: &'a kb::KbListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_LIST, params)
    }

    fn kb_create<'a>(
        &'a self,
        params: &'a kb::KbCreateParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbCreateResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_CREATE, params)
    }

    fn kb_register<'a>(
        &'a self,
        params: &'a kb::KbRegisterParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbRegisterResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_REGISTER, params)
    }

    fn kb_unregister<'a>(
        &'a self,
        params: &'a kb::KbUnregisterParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbUnregisterResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_UNREGISTER, params)
    }

    fn kb_configure<'a>(
        &'a self,
        params: &'a kb::KbConfigureParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbConfigureResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_CONFIGURE, params)
    }

    fn kb_mount_project<'a>(
        &'a self,
        params: &'a kb::KbMountProjectParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbMountProjectResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_MOUNT_PROJECT, params)
    }

    fn kb_unmount_project<'a>(
        &'a self,
        params: &'a kb::KbUnmountProjectParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbUnmountProjectResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_UNMOUNT_PROJECT, params)
    }

    fn kb_reindex<'a>(
        &'a self,
        params: &'a kb::KbReindexParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReindexResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_REINDEX, params)
    }

    fn kb_import_external<'a>(
        &'a self,
        params: &'a kb::KbImportExternalParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbImportExternalResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_IMPORT_EXTERNAL, params)
    }

    fn kb_setup_preview<'a>(
        &'a self,
        params: &'a kb::KbSetupPreviewParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbSetupPlan, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_SETUP_PREVIEW, params)
    }

    fn kb_setup_confirm<'a>(
        &'a self,
        params: &'a kb::KbSetupConfirmParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbSetupResult, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_SETUP_CONFIRM, params)
    }

    fn kb_tree<'a>(
        &'a self,
        params: &'a kb::KbTreeParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTreeResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TREE, params)
    }

    fn kb_subscribe<'a>(
        &'a self,
        params: &'a kb::KbSubscribeParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbSubscribeResult, Self::Error>> {
        self.call_kb_typed(shared::KB_SUBSCRIBE, params)
    }

    fn kb_unsubscribe<'a>(
        &'a self,
        params: &'a kb::KbUnsubscribeParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbUnsubscribeResult, Self::Error>> {
        self.call_kb_typed(shared::KB_UNSUBSCRIBE, params)
    }

    fn kb_note_read<'a>(
        &'a self,
        params: &'a kb::KbNoteReadParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteReadResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_READ, params)
    }

    fn kb_note_create<'a>(
        &'a self,
        params: &'a kb::KbNoteCreateParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteCreateResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_CREATE, params)
    }

    fn kb_note_update<'a>(
        &'a self,
        params: &'a kb::KbNoteUpdateParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteUpdateResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_UPDATE, params)
    }

    fn kb_note_rename<'a>(
        &'a self,
        params: &'a kb::KbNoteRenameParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteRenameResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_RENAME, params)
    }

    fn kb_note_delete<'a>(
        &'a self,
        params: &'a kb::KbNoteDeleteParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteDeleteResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_DELETE, params)
    }

    fn kb_note_restore<'a>(
        &'a self,
        params: &'a kb::KbNoteRestoreParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbNoteRestoreResult, Self::Error>> {
        self.call_kb_typed(shared::KB_NOTE_RESTORE, params)
    }

    fn kb_trash_list<'a>(
        &'a self,
        params: &'a kb::KbTrashListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTrashListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TRASH_LIST, params)
    }

    fn kb_trash_purge<'a>(
        &'a self,
        params: &'a kb::KbTrashPurgeParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTrashPurgeResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TRASH_PURGE, params)
    }

    fn kb_history_list<'a>(
        &'a self,
        params: &'a kb::KbHistoryListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbHistoryListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_HISTORY_LIST, params)
    }

    fn kb_history_diff<'a>(
        &'a self,
        params: &'a kb::KbHistoryDiffParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbHistoryDiffResult, Self::Error>> {
        self.call_kb_typed(shared::KB_HISTORY_DIFF, params)
    }

    fn kb_history_restore<'a>(
        &'a self,
        params: &'a kb::KbHistoryRestoreParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbHistoryRestoreResult, Self::Error>> {
        self.call_kb_typed(shared::KB_HISTORY_RESTORE, params)
    }

    fn kb_search<'a>(
        &'a self,
        params: &'a kb::KbSearchParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbSearchResult, Self::Error>> {
        self.call_kb_typed(shared::KB_SEARCH, params)
    }

    fn kb_links_backlinks<'a>(
        &'a self,
        params: &'a kb::KbLinksBacklinksParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbLinksBacklinksResult, Self::Error>> {
        self.call_kb_typed(shared::KB_LINKS_BACKLINKS, params)
    }

    fn kb_links_outlinks<'a>(
        &'a self,
        params: &'a kb::KbLinksOutlinksParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbLinksOutlinksResult, Self::Error>> {
        self.call_kb_typed(shared::KB_LINKS_OUTLINKS, params)
    }

    fn kb_graph_local<'a>(
        &'a self,
        params: &'a kb::KbGraphLocalParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbGraphResult, Self::Error>> {
        self.call_kb_typed(shared::KB_GRAPH_LOCAL, params)
    }

    fn kb_graph_global<'a>(
        &'a self,
        params: &'a kb::KbGraphGlobalParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbGraphResult, Self::Error>> {
        self.call_kb_typed(shared::KB_GRAPH_GLOBAL, params)
    }

    fn kb_type_list<'a>(
        &'a self,
        params: &'a kb::KbTypeListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTypeListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TYPE_LIST, params)
    }

    fn kb_type_upsert<'a>(
        &'a self,
        params: &'a kb::KbTypeUpsertParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTypeUpsertResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TYPE_UPSERT, params)
    }

    fn kb_type_delete<'a>(
        &'a self,
        params: &'a kb::KbTypeDeleteParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTypeDeleteResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TYPE_DELETE, params)
    }

    fn kb_view_list<'a>(
        &'a self,
        params: &'a kb::KbViewListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbViewListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_VIEW_LIST, params)
    }

    fn kb_view_query<'a>(
        &'a self,
        params: &'a kb::KbViewQueryParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbViewQueryResult, Self::Error>> {
        self.call_kb_typed(shared::KB_VIEW_QUERY, params)
    }

    fn kb_view_upsert<'a>(
        &'a self,
        params: &'a kb::KbViewUpsertParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbViewUpsertResult, Self::Error>> {
        self.call_kb_typed(shared::KB_VIEW_UPSERT, params)
    }

    fn kb_view_delete<'a>(
        &'a self,
        params: &'a kb::KbViewDeleteParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbViewDeleteResult, Self::Error>> {
        self.call_kb_typed(shared::KB_VIEW_DELETE, params)
    }

    fn kb_ask_status<'a>(
        &'a self,
        params: &'a (),
    ) -> ClientRpcFuture<'a, Result<kb::KbAskModel, Self::Error>> {
        self.call_kb_typed(shared::KB_ASK_STATUS, params)
    }
    fn kb_ask_prepare<'a>(
        &'a self,
        params: &'a kb::KbAskPrepareParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAskPreview, Self::Error>> {
        self.call_kb_typed(shared::KB_ASK_PREPARE, params)
    }
    fn kb_ask_answer<'a>(
        &'a self,
        params: &'a kb::KbAskAnswerParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAskResult, Self::Error>> {
        self.call_kb_typed(shared::KB_ASK_ANSWER, params)
    }
    fn kb_ask_open<'a>(
        &'a self,
        params: &'a kb::KbAskOpenParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAskOpenResult, Self::Error>> {
        self.call_kb_typed(shared::KB_ASK_OPEN, params)
    }
    fn kb_ask_release<'a>(
        &'a self,
        params: &'a kb::KbAskReleaseParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAskReleaseResult, Self::Error>> {
        self.call_kb_typed(shared::KB_ASK_RELEASE, params)
    }
    fn kb_ask_install<'a>(
        &'a self,
        params: &'a kb::KbAskInstallParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAskModel, Self::Error>> {
        self.call_kb_typed(desktop_only::KB_ASK_INSTALL, params)
    }
    fn kb_manual_targets<'a>(
        &'a self,
        params: &'a kb::KbManualTargetsParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualTargetsResult, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_TARGETS, params)
    }
    fn kb_manual_outline<'a>(
        &'a self,
        params: &'a kb::KbManualOutlineParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualOutline, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_OUTLINE, params)
    }
    fn kb_manual_review<'a>(
        &'a self,
        params: &'a kb::KbManualReviewParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualReview, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_REVIEW, params)
    }
    fn kb_manual_commit<'a>(
        &'a self,
        params: &'a kb::KbManualCommitParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualCommitResult, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_COMMIT, params)
    }
    fn kb_manual_revert<'a>(
        &'a self,
        params: &'a kb::KbManualRevertParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualReview, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_REVERT, params)
    }
    fn kb_manual_release<'a>(
        &'a self,
        params: &'a kb::KbManualKey,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualReleaseResult, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_RELEASE, params)
    }
    fn kb_manual_refine<'a>(
        &'a self,
        params: &'a kb::KbManualRefineParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbManualRefineResult, Self::Error>> {
        self.call_kb_typed(shared::KB_MANUAL_REFINE, params)
    }

    fn kb_review_list<'a>(
        &'a self,
        params: &'a kb::KbReviewListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReviewResult, Self::Error>> {
        self.call_kb_typed(shared::KB_REVIEW_LIST, params)
    }

    fn kb_review_verify<'a>(
        &'a self,
        params: &'a kb::KbReviewVerifyParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReviewResult, Self::Error>> {
        self.call_kb_typed(shared::KB_REVIEW_VERIFY, params)
    }

    fn kb_review_remove<'a>(
        &'a self,
        params: &'a kb::KbReviewRemoveParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReviewResult, Self::Error>> {
        self.call_kb_typed(shared::KB_REVIEW_REMOVE, params)
    }

    fn kb_review_case<'a>(
        &'a self,
        params: &'a kb::KbReviewCaseParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReviewResult, Self::Error>> {
        self.call_kb_typed(shared::KB_REVIEW_CASE, params)
    }
    fn kb_review_files<'a>(
        &'a self,
        params: &'a kb::KbReviewFilesParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbReviewFilesResult, Self::Error>> {
        self.call_kb_typed(shared::KB_REVIEW_FILES, params)
    }

    fn kb_board_page<'a>(
        &'a self,
        params: &'a kb::KbBoardPageParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbBoardPage, Self::Error>> {
        self.call_kb_typed(shared::KB_BOARD_PAGE, params)
    }
    fn kb_distill_preview<'a>(
        &'a self,
        params: &'a kb::KbDistillPreviewParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbDistillPreviewResult, Self::Error>> {
        self.call_kb_typed(shared::KB_DISTILL_PREVIEW, params)
    }

    fn kb_distill_commit<'a>(
        &'a self,
        params: &'a kb::KbDistillCommitParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbDistillCommitResult, Self::Error>> {
        self.call_kb_typed(shared::KB_DISTILL_COMMIT, params)
    }

    fn kb_template_list<'a>(
        &'a self,
        params: &'a kb::KbTemplateListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTemplateListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TEMPLATE_LIST, params)
    }

    fn kb_template_apply<'a>(
        &'a self,
        params: &'a kb::KbTemplateApplyParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTemplateApplyResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TEMPLATE_APPLY, params)
    }

    fn kb_daily_open<'a>(
        &'a self,
        params: &'a kb::KbDailyOpenParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbDailyOpenResult, Self::Error>> {
        self.call_kb_typed(shared::KB_DAILY_OPEN, params)
    }

    fn kb_bookmarks_list<'a>(
        &'a self,
        params: &'a kb::KbBookmarksListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbBookmarksListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_BOOKMARKS_LIST, params)
    }

    fn kb_bookmarks_set<'a>(
        &'a self,
        params: &'a kb::KbBookmarksSetParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbBookmarksSetResult, Self::Error>> {
        self.call_kb_typed(shared::KB_BOOKMARKS_SET, params)
    }

    fn kb_task_list<'a>(
        &'a self,
        params: &'a kb::KbTaskListParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTaskListResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TASK_LIST, params)
    }

    fn kb_task_set_checked<'a>(
        &'a self,
        params: &'a kb::KbTaskSetCheckedParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbTaskSetCheckedResult, Self::Error>> {
        self.call_kb_typed(shared::KB_TASK_SET_CHECKED, params)
    }

    fn kb_asset_read_chunk<'a>(
        &'a self,
        params: &'a kb::KbAssetReadChunkParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAssetReadChunkResult, Self::Error>> {
        self.call_kb_typed(shared::KB_ASSET_READ_CHUNK, params)
    }

    fn kb_asset_upload_chunk<'a>(
        &'a self,
        params: &'a kb::KbAssetUploadChunkParams,
    ) -> ClientRpcFuture<'a, Result<kb::KbAssetUploadChunkResult, Self::Error>> {
        self.call_kb_typed(shared::KB_ASSET_UPLOAD_CHUNK, params)
    }
}

impl<T: HostRpcCaller + ?Sized> KbRpcExt for T {}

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
    bots: BotsState,
    kbs_by_host: BTreeMap<String, Vec<kb::KbSummary>>,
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
        self.bots.mark_host_channels_pending_hydration(host_id);
    }

    pub fn remove_host(&mut self, host_id: &HostId) {
        let _ = self.hosts.remove(&host_id.0);
        let _ = self.host_slots.remove(&host_id.0);
        let _ = self.capabilities_revisions.remove(&host_id.0);
        let _ = self.kbs_by_host.remove(&host_id.0);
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
        self.bots.remove_host(host_id);
    }

    /// Returns a read-only view of multi-host Pigcode Bots state.
    #[must_use]
    pub fn bots(&self) -> &BotsState {
        &self.bots
    }

    /// Returns a mutable handle to multi-host Pigcode Bots state.
    pub fn bots_mut(&mut self) -> &mut BotsState {
        &mut self.bots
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
        let host_id = self.threads.get(&id.0).map(|t| t.host_id.clone());
        if let Some(th) = self.threads.get_mut(&id.0) {
            if seq > th.read_seq {
                th.read_seq = seq;
            }
            th.unread = false;
        }
        self.bots.mark_home_thread_read(host_id.as_ref(), id);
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

    /// Replaces the complete Knowledge Base list cached for `host_id`.
    pub fn set_host_kbs(&mut self, host_id: &HostId, kbs: Vec<kb::KbSummary>) {
        self.kbs_by_host.insert(host_id.0.clone(), kbs);
    }

    /// Returns cached Knowledge Base summaries belonging to `host_id`.
    #[must_use]
    pub fn host_kbs(&self, host_id: &HostId) -> &[kb::KbSummary] {
        self.kbs_by_host
            .get(&host_id.0)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Iterates over all Knowledge Base summaries across every known host.
    pub fn all_kbs(&self) -> impl Iterator<Item = &kb::KbSummary> {
        self.kbs_by_host.values().flat_map(|v| v.iter())
    }

    /// Reduces a [`HostEvent`] without explicit host tagging (kept for M0/M1 compatibility).
    ///
    /// Events that embed their own `host_id` (`BotChanged`, `BotTaskChanged`, `BotItemChanged`)
    /// route directly to that host rather than defaulting to the first registered host.
    pub fn apply_event(&mut self, event: HostEvent) {
        self.apply_event_inner(None, event);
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
                    let effective_host = host_id
                        .cloned()
                        .or_else(|| self.hosts.values().next().map(|h| h.id.clone()));
                    if let Some(hid) = effective_host {
                        self.project_hosts.insert(pid, hid);
                    }
                }
            }
            HostEvent::ThreadChanged { thread } => {
                if !thread.unread && thread.read_seq >= thread.latest_seq {
                    self.bots
                        .mark_home_thread_read(Some(&thread.host_id), &thread.id);
                }
                self.bots.bump_home_thread_activity(
                    Some(&thread.host_id),
                    &thread.id,
                    &thread.updated_at,
                );
                self.threads.insert(thread.id.0.clone(), thread);
            }
            HostEvent::ThreadEvent { event } => {
                let tid = event.thread_id.clone();
                if matches!(
                    event.payload,
                    ThreadEventPayload::MessageUser { .. }
                        | ThreadEventPayload::MessageAssistant { .. }
                        | ThreadEventPayload::RunCompleted { .. }
                ) {
                    self.bots
                        .bump_home_thread_activity(host_id, &tid, &event.created_at);
                }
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
            HostEvent::ThreadContextUsageUpdated { thread_id, usage } => {
                self.timeline_mut(&thread_id).apply_context_usage(usage);
            }
            HostEvent::ThreadRewound {
                thread_id,
                before_seq,
                latest_seq,
            } => {
                if let Some(thread) = self.threads.get_mut(&thread_id.0) {
                    thread.latest_seq = latest_seq;
                    thread.read_seq = thread.read_seq.min(latest_seq);
                    thread.pending_kind = None;
                    thread.status = if latest_seq == 0 {
                        ThreadStatus::Idle
                    } else {
                        ThreadStatus::Completed
                    };
                }
                self.timeline_mut(&thread_id)
                    .apply_rewound(before_seq, latest_seq);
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
                let effective_host = host_id
                    .cloned()
                    .or_else(|| self.hosts.values().next().map(|h| h.id.clone()));
                if let Some(hid) = effective_host {
                    let rev = self.capabilities_revisions.entry(hid.0).or_insert(0);
                    *rev = rev.saturating_add(1);
                }
            }
            HostEvent::BotChanged { .. }
            | HostEvent::BotTaskChanged { .. }
            | HostEvent::BotItemChanged { .. }
            | HostEvent::BotRoutineRunChanged { .. }
            | HostEvent::BotEstopChanged { .. }
            | HostEvent::BotLearningChanged { .. }
            | HostEvent::BotConnectorChanged { .. }
            | HostEvent::BotConnectorPairingChanged { .. }
            | HostEvent::BotChannelChanged { .. }
            | HostEvent::BotChannelMessageAppended { .. }
            | HostEvent::BotChannelDispatchChanged { .. } => {
                let effective_host = host_id
                    .cloned()
                    .or_else(|| match &event {
                        HostEvent::BotChanged { bot, .. } => Some(bot.host_id.clone()),
                        HostEvent::BotTaskChanged { task } => Some(task.host_id.clone()),
                        HostEvent::BotItemChanged { item } => Some(item.host_id.clone()),
                        HostEvent::BotLearningChanged { proposal } => {
                            Some(proposal.host_id.clone())
                        }
                        HostEvent::BotConnectorChanged { connector, .. } => {
                            Some(connector.host_id.clone())
                        }
                        HostEvent::BotConnectorPairingChanged { request } => {
                            Some(request.host_id.clone())
                        }
                        HostEvent::BotChannelChanged { channel, .. } => {
                            Some(channel.host_id.clone())
                        }
                        HostEvent::BotChannelMessageAppended { message } => {
                            Some(message.host_id.clone())
                        }
                        HostEvent::BotChannelDispatchChanged { dispatch } => {
                            Some(dispatch.host_id.clone())
                        }
                        _ => None,
                    })
                    .or_else(|| self.hosts.values().next().map(|h| h.id.clone()));
                if let Some(hid) = effective_host {
                    self.bots.apply_event(&hid, &event);
                }
            }
            HostEvent::KbChanged {
                kb_id, kind, kb, ..
            } => {
                if let Some(hid) = host_id {
                    let list = self.kbs_by_host.entry(hid.0.clone()).or_default();
                    if kind == kb::KbChangeKind::Unregistered {
                        list.retain(|entry| entry.id != kb_id);
                    } else if let Some(summary) = kb {
                        if let Some(slot) = list.iter_mut().find(|entry| entry.id == summary.id) {
                            *slot = summary;
                        } else {
                            list.push(summary);
                        }
                    }
                }
            }
            HostEvent::KbNoteChanged { .. } | HostEvent::KbSchemaChanged { .. } => {}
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
                timelines.insert(th.id.0.clone(), tl.offline_tail());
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
                parent_thread_id: None,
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
                observed_model_id: None,
                observed_model_run_id: None,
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
                    parent_thread_id: None,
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
                    observed_model_id: None,
                    observed_model_run_id: None,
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
                    is_git: None,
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
    async fn capability_rpc_ext_agent_auth_methods_dispatch_expected_wire_names() {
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
                    let resp = match method.as_str() {
                        desktop_only::AGENT_AUTH_START => json!({
                            "loginSessionId": "auth_1",
                            "instanceId": "antigravity-work",
                            "phase": "awaiting-code",
                            "authUrl": "https://accounts.google.com/o/oauth2/auth?redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=xyz"
                        }),
                        desktop_only::AGENT_AUTH_STATUS => json!({
                            "loginSessionId": "auth_1",
                            "instanceId": "antigravity-work",
                            "phase": "verifying"
                        }),
                        desktop_only::AGENT_AUTH_RESPOND => json!({
                            "loginSessionId": "auth_1",
                            "instanceId": "antigravity-work",
                            "phase": "succeeded",
                            "authState": "authenticated",
                            "authSummary": "Google 账号（独立目录）"
                        }),
                        desktop_only::AGENT_AUTH_CANCEL => json!({
                            "loginSessionId": "auth_1",
                            "cancelled": true
                        }),
                        desktop_only::AGENT_AUTH_LOGOUT => json!({
                            "instanceId": "antigravity-work",
                            "loggedOut": true,
                            "authState": "unauthenticated",
                            "authSummary": "未登录 · 请点击使用 Google 登录"
                        }),
                        desktop_only::AGENT_VERSION_CHECK => json!({
                            "versions": {
                                "claude": {
                                    "currentVersion": "2.1.0",
                                    "latestVersion": "2.2.0",
                                    "status": "update-available",
                                    "installMethod": "npm-global",
                                    "installMethodLabel": "npm 全局",
                                    "packageName": "@anthropic-ai/claude-code",
                                    "canUpdate": true,
                                    "supportsVersionPinning": true,
                                    "availableVersions": ["2.2.0", "2.1.0"],
                                    "updateCommand": "npm install -g @anthropic-ai/claude-code@latest",
                                    "checkedAtMs": 1700000000000i64
                                }
                            },
                            "checkedAtMs": 1700000000000i64
                        }),
                        desktop_only::AGENT_VERSION_UPDATE => json!({
                            "instanceId": "claude",
                            "previousVersion": "2.1.0",
                            "currentVersion": "2.2.0",
                            "updated": true,
                            "message": "已更新至 v2.2.0",
                            "versionInfo": {
                                "currentVersion": "2.2.0",
                                "latestVersion": "2.2.0",
                                "status": "current",
                                "installMethod": "npm-global",
                                "installMethodLabel": "npm 全局",
                                "packageName": "@anthropic-ai/claude-code",
                                "canUpdate": true,
                                "supportsVersionPinning": true,
                                "availableVersions": ["2.2.0", "2.1.0"],
                                "updateCommand": "npm install -g @anthropic-ai/claude-code@latest",
                                "checkedAtMs": 1700000001000i64
                            }
                        }),
                        desktop_only::AGENT_USAGE_CHECK => json!({
                            "checkedAtMs": 1700000002000i64,
                            "usage": {
                                "claude": {
                                    "instanceId": "claude",
                                    "limits": {
                                        "checkedAtMs": 1700000002000i64,
                                        "plan": "max",
                                        "windows": [
                                            {
                                                "id": "five_hour",
                                                "kind": "session",
                                                "label": "5 小时会话",
                                                "usedPercent": 21.5,
                                                "resetsAtMs": 1700018002000i64,
                                                "windowDurationMins": 300
                                            }
                                        ]
                                    },
                                    "localUsage": {
                                        "todayTokens": 12000,
                                        "weekTokens": 48000,
                                        "totalTokens": 96000,
                                        "todayInputTokens": 8000,
                                        "todayOutputTokens": 2500,
                                        "todayCachedTokens": 1500,
                                        "todayCostUsd": 0.35,
                                        "weekCostUsd": 1.4,
                                        "totalCostUsd": 2.9,
                                        "todayTurns": 3,
                                        "weekTurns": 12,
                                        "byModel": [
                                            {
                                                "modelId": "claude-sonnet-4-5",
                                                "totalTokens": 96000,
                                                "costUsd": 2.9,
                                                "turns": 12
                                            }
                                        ]
                                    }
                                }
                            }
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

        let started = caller
            .agent_auth_start(&AgentAuthStartParams {
                instance_id: "antigravity-work".into(),
            })
            .await
            .expect("agent_auth_start");
        assert_eq!(started.login_session_id, "auth_1");
        assert_eq!(started.phase, AgentAuthPhase::AwaitingCode);
        assert!(started.auth_url.is_some());

        let status = caller
            .agent_auth_status(&AgentAuthStatusParams {
                login_session_id: "auth_1".into(),
            })
            .await
            .expect("agent_auth_status");
        assert_eq!(status.phase, AgentAuthPhase::Verifying);

        let responded = caller
            .agent_auth_respond(&AgentAuthRespondParams {
                login_session_id: "auth_1".into(),
                code: "4/0AbCdEf".into(),
            })
            .await
            .expect("agent_auth_respond");
        assert_eq!(responded.phase, AgentAuthPhase::Succeeded);
        assert_eq!(responded.auth_state, Some(AgentAuthState::Authenticated));

        let cancelled = caller
            .agent_auth_cancel(&AgentAuthCancelParams {
                login_session_id: "auth_1".into(),
            })
            .await
            .expect("agent_auth_cancel");
        assert_eq!(cancelled.login_session_id, "auth_1");
        assert!(cancelled.cancelled);

        let logged_out = caller
            .agent_auth_logout(&AgentAuthLogoutParams {
                instance_id: "antigravity-work".into(),
            })
            .await
            .expect("agent_auth_logout");
        assert_eq!(logged_out.instance_id, "antigravity-work");
        assert!(logged_out.logged_out);
        assert_eq!(logged_out.auth_state, AgentAuthState::Unauthenticated);

        let checked = caller
            .agent_version_check(&AgentVersionCheckParams {
                instance_id: Some("claude".into()),
                force_refresh: true,
            })
            .await
            .expect("agent_version_check");
        assert_eq!(
            checked.versions["claude"].status,
            AgentVersionStatus::UpdateAvailable
        );
        assert_eq!(
            checked.versions["claude"].install_method,
            AgentInstallMethod::NpmGlobal
        );

        let updated = caller
            .agent_version_update(&AgentVersionUpdateParams {
                instance_id: "claude".into(),
                target_version: Some("2.2.0".into()),
            })
            .await
            .expect("agent_version_update");
        assert!(updated.updated);
        assert_eq!(updated.previous_version.as_deref(), Some("2.1.0"));
        assert_eq!(updated.current_version.as_deref(), Some("2.2.0"));
        assert_eq!(updated.version_info.status, AgentVersionStatus::Current);

        let usage = caller
            .agent_usage_check(&AgentUsageCheckParams {
                instance_id: Some("claude".into()),
                force_refresh: true,
            })
            .await
            .expect("agent_usage_check");
        assert_eq!(usage.checked_at_ms, 1_700_000_002_000);
        let snap = &usage.usage["claude"];
        assert_eq!(snap.limits.plan.as_deref(), Some("max"));
        assert_eq!(snap.limits.windows.len(), 1);
        assert_eq!(snap.limits.windows[0].kind, AgentUsageWindowKind::Session);
        assert_eq!(snap.local_usage.today_tokens, 12_000);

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
                desktop_only::AGENT_AUTH_START,
                desktop_only::AGENT_AUTH_STATUS,
                desktop_only::AGENT_AUTH_RESPOND,
                desktop_only::AGENT_AUTH_CANCEL,
                desktop_only::AGENT_AUTH_LOGOUT,
                desktop_only::AGENT_VERSION_CHECK,
                desktop_only::AGENT_VERSION_UPDATE,
                desktop_only::AGENT_USAGE_CHECK,
            ]
        );
    }

    #[test]
    fn mark_thread_read_and_thread_events_sync_bot_home_thread() {
        let host_id = HostId("host_bot_sync".into());
        let bot_id = pigcode_protocol::BotId("bot_1".into());
        let home_tid = ThreadId("th_bot_home".into());
        let mut store = ClientStore::new();
        store.register_host(HostSummary {
            id: host_id.clone(),
            name: "Local".into(),
            is_local: true,
            protocol_version: 1,
        });
        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadChanged {
                thread: ThreadSummary {
                    id: home_tid.clone(),
                    host_id: host_id.clone(),
                    project_id: ProjectId("proj_home".into()),
                    title: "主对话".into(),
                    status: ThreadStatus::Completed,
                    pinned: false,
                    archived: false,
                    unread: true,
                    read_seq: 1,
                    latest_seq: 3,
                    default_agent_id: "claude".into(),
                    default_instance_id: None,
                    last_agent_id: None,
                    last_model_id: None,
                    observed_model_id: None,
                    observed_model_run_id: None,
                    permission_mode: PermissionMode::ApprovalRequired,
                    plan_mode: false,
                    last_run_id: None,
                    worktree_id: None,
                    parent_thread_id: None,
                    pending_kind: None,
                    updated_at: "2026-12-10T12:52:00Z".into(),
                },
            },
        );
        store.bots_mut().set_host_bots(
            &host_id,
            pigcode_protocol::BotListResult {
                bots: vec![pigcode_protocol::BotSummary {
                    id: bot_id.clone(),
                    host_id: host_id.clone(),
                    slug: "reviewer".into(),
                    name: "代码巡检官".into(),
                    title: "审核".into(),
                    description: String::new(),
                    avatar: pigcode_protocol::BotAvatarConfig::default(),
                    default_agent_id: "claude".into(),
                    default_instance_id: Some("claude".into()),
                    default_model_id: None,
                    home_thread_id: Some(home_tid.clone()),
                    permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
                    paused: false,
                    needs_you_count: 0,
                    active_task_count: 0,
                    main_unread: true,
                    side_unread_dot: false,
                    last_preview: None,
                    updated_at: "2026-12-10T12:52:00Z".into(),
                }],
                estop: pigcode_protocol::BotEstopStatus::default(),
            },
        );

        assert!(
            store.bots().bot(&host_id, &bot_id).unwrap().main_unread,
            "initial state should be unread"
        );
        store.mark_thread_read(&home_tid, 3);
        assert!(
            !store.bots().bot(&host_id, &bot_id).unwrap().main_unread,
            "mark_thread_read must clear main_unread on matching Bot home thread"
        );

        store.apply_event_for_host(
            &host_id,
            HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 4,
                    thread_id: home_tid.clone(),
                    run_id: None,
                    created_at: "2026-12-10T13:15:00Z".into(),
                    payload: ThreadEventPayload::MessageAssistant {
                        text: "ok".into(),
                        parent_tool_use_id: None,
                    },
                },
            },
        );
        assert_eq!(
            store.bots().bot(&host_id, &bot_id).unwrap().updated_at,
            "2026-12-10T13:15:00Z",
            "newer home-thread assistant event must advance cached Bot updated_at"
        );
    }

    #[tokio::test]
    async fn kb_rpc_ext_and_store_sync_and_conflict_detail() {
        let host_id = HostId("host_kb_test".into());
        let sample_kb = kb::KbSummary {
            id: kb::KbId("kb_01TEST00000000000000000000".into()),
            host_id: host_id.clone(),
            name: "架构知识库".into(),
            root_path: Some("/tmp/kb-arch".into()),
            description: "核心设计".into(),
            global_enabled: true,
            default_agent_policy: kb::KbAgentPolicy::ApprovalWrite,
            trash_retention_days: 30,
            has_meta_layer: true,
            inbox_dir: None,
            manifest: None,
            note_count: 2,
            review_counts: Vec::new(),
            mounted_projects: Vec::new(),
            created_at: "2026-12-07T00:00:00Z".into(),
            updated_at: "2026-12-07T00:00:00Z".into(),
        };

        let mut store = ClientStore::new();
        store.set_host_kbs(&host_id, vec![sample_kb.clone()]);
        assert_eq!(store.host_kbs(&host_id).len(), 1);
        assert_eq!(store.all_kbs().count(), 1);

        let mut updated_kb = sample_kb.clone();
        updated_kb.name = "更新后知识库".into();
        store.apply_event_for_host(
            &host_id,
            HostEvent::KbChanged {
                kb_id: sample_kb.id.clone(),
                kind: kb::KbChangeKind::Updated,
                kb: Some(updated_kb),
                indexed_notes: Some(3),
                total_notes: Some(3),
            },
        );
        assert_eq!(store.host_kbs(&host_id)[0].name, "更新后知识库");

        store.apply_event_for_host(
            &host_id,
            HostEvent::KbChanged {
                kb_id: sample_kb.id.clone(),
                kind: kb::KbChangeKind::Unregistered,
                kb: None,
                indexed_notes: None,
                total_notes: None,
            },
        );
        assert!(store.host_kbs(&host_id).is_empty());

        // Verify KbConflictDetail extraction from RemoteClientError::Rpc
        let conflict = kb::KbConflictDetail {
            kb_id: sample_kb.id.clone(),
            note_key: "nt_01TEST".into(),
            rel_path: "intro.md".into(),
            expected_revision: 1,
            current_revision: 2,
            remote_note: kb::KbNoteDetail {
                summary: kb::KbNoteSummary {
                    content_sha256: None,
                    note_key: "nt_01TEST".into(),
                    note_id: Some("nt_01TEST".into()),
                    rel_path: "intro.md".into(),
                    folder: String::new(),
                    title: "Intro".into(),
                    note_type: None,
                    aliases: Vec::new(),
                    tags: Vec::new(),
                    revision: 2,
                    byte_size: 12,
                    word_count: 2,
                    backlink_count: 0,
                    outlink_count: 0,
                    has_frontmatter: false,
                    created_at: "2026-12-07T00:00:00Z".into(),
                    updated_at: "2026-12-07T00:00:01Z".into(),
                },
                raw_content: "# Remote\n".into(),
                body: "# Remote\n".into(),
                content_sha256: "abc".into(),
                properties: BTreeMap::new(),
                source: None,
                diagnostics: Vec::new(),
                anchors: Vec::new(),
            },
        };
        let err = RemoteClientError::Rpc {
            code: pigcode_protocol::rpc::ErrorCode::Conflict,
            message: "revision mismatch".into(),
            details: Some(serde_json::to_value(&conflict).expect("encode conflict")),
        };
        let extracted = err.kb_conflict_detail().expect("extract KbConflictDetail");
        assert_eq!(extracted.current_revision, 2);
        assert_eq!(extracted.remote_note.raw_content, "# Remote\n");
    }
}
