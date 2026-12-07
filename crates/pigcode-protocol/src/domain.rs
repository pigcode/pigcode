//! Unified domain entities, roles, statuses, and thread events for Pigcode v1.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bots::{
    BotEstopStatus, BotId, BotItemSummary, BotRoutineRunSummary, BotSummary, BotTaskSummary,
};
use crate::kb::{KbChangeKind, KbId, KbNoteChangeKind, KbSchemaChangeKind, KbSummary};
use crate::rpc::ErrorCode;
use crate::{DESKTOP_MAX_MESSAGE_BYTES, MOBILE_MAX_MESSAGE_BYTES};

/// Preserve an explicit JSON null in a partial update. Missing fields mean "keep".
pub(crate) fn deserialize_double_option<'de, T, D>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Maximum number of image attachments permitted on a single user message.
pub const MAX_MESSAGE_ATTACHMENTS: usize = 6;

/// Maximum raw image byte size permitted for Mobile attachment uploads (5 MiB; fits comfortably
/// inside `MOBILE_MAX_MESSAGE_BYTES = 16_777_216` after base64 expansion).
pub const MOBILE_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

/// Maximum raw image byte size permitted for Desktop attachment uploads (10 MiB; fits comfortably
/// inside `DESKTOP_MAX_MESSAGE_BYTES = 16_777_216` after base64 expansion).
pub const DESKTOP_MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Strongly-typed Host identifier (`sha256_hex(raw_32B_pubkey)` for paired hosts, or `"local"`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct HostId(pub String);

/// Strongly-typed Device identifier (`sha256_hex(raw_32B_pubkey)`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct DeviceId(pub String);

/// Strongly-typed Project identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ProjectId(pub String);

/// Strongly-typed Thread identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ThreadId(pub String);

/// Strongly-typed Run identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct RunId(pub String);

/// Strongly-typed pending approval or question Request identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct RequestId(pub String);

/// Strongly-typed session workspace Worktree identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct WorktreeId(pub String);

/// Strongly-typed Checkpoint identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct CheckpointId(pub String);

/// Strongly-typed idempotent Command identifier (UUID).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct CommandId(pub String);

/// Strongly-typed image Attachment identifier.
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct AttachmentId(pub String);

/// Lightweight image attachment metadata carried in thread events and RPC responses
/// (never exposes host-local filesystem absolute paths).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachmentRef {
    pub id: AttachmentId,
    pub mime_type: String,
    pub file_name: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// Paired device access role enforcing strict authority separation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DeviceRole {
    Desktop,
    Mobile,
}

impl DeviceRole {
    /// Maximum reassembled message size allowed for this device role.
    #[must_use]
    pub const fn max_message_bytes(self) -> usize {
        match self {
            Self::Desktop => DESKTOP_MAX_MESSAGE_BYTES,
            Self::Mobile => MOBILE_MAX_MESSAGE_BYTES,
        }
    }

    /// Whether this role is permitted to pair directly over LAN without a relay.
    #[must_use]
    pub const fn allows_lan_pairing(self) -> bool {
        matches!(self, Self::Desktop)
    }

    /// Whether the declared device platform is permitted for this role.
    #[must_use]
    pub const fn allows_platform(self, platform: DevicePlatform) -> bool {
        match self {
            Self::Desktop => matches!(
                platform,
                DevicePlatform::Macos | DevicePlatform::Linux | DevicePlatform::Windows
            ),
            Self::Mobile => matches!(platform, DevicePlatform::Ios | DevicePlatform::Android),
        }
    }
}

/// Operating system platform declared by a pairing device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DevicePlatform {
    Macos,
    Linux,
    Windows,
    Ios,
    Android,
}

/// Paired device record returned by `devices.list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSummary {
    pub device_id: DeviceId,
    pub name: String,
    pub role: DeviceRole,
    pub platform: DevicePlatform,
    pub public_key: String,
    pub paired_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_revision: Option<String>,
    pub online: bool,
    /// Forward-compatible extension slot (e.g. future `apns` push registration metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Value>,
}

/// Lightweight host descriptor used by multi-host clients and local CLI status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostSummary {
    pub id: HostId,
    pub name: String,
    pub is_local: bool,
    pub protocol_version: u32,
}

/// High-level lifecycle status of a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadStatus {
    Idle,
    Queued,
    Running,
    WaitingApproval,
    Completed,
    Failed,
    Interrupted,
}

/// Detailed lifecycle status of a single agent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RunStatus {
    Queued,
    Running,
    WaitingApproval,
    WaitingInput,
    Completed,
    Failed,
    Interrupted,
}

impl RunStatus {
    /// Projects a run status onto the thread-level status enum.
    #[must_use]
    pub const fn to_thread_status(self) -> ThreadStatus {
        match self {
            Self::Queued => ThreadStatus::Queued,
            Self::Running => ThreadStatus::Running,
            Self::WaitingApproval | Self::WaitingInput => ThreadStatus::WaitingApproval,
            Self::Completed => ThreadStatus::Completed,
            Self::Failed => ThreadStatus::Failed,
            Self::Interrupted => ThreadStatus::Interrupted,
        }
    }
}

/// Execution permission tier applied to an agent run (defaults to `full-access` for new threads).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    ApprovalRequired,
    AutoAcceptEdits,
    Auto,
    #[default]
    FullAccess,
}

/// Kind of interactive user request currently blocking an agent run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PendingRequestKind {
    Approval,
    Question,
}

/// User decision for a pending tool approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowForSession,
    Deny,
}

/// Outcome returned when resolving an approval or question request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RequestActionState {
    Applied,
    AlreadyHandled,
    Expired,
}

/// Checkpoint lifecycle phase recorded for a thread run or manual snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CheckpointPhase {
    Baseline,
    Final,
    Manual,
}

/// Severity level for system notices appended to a thread timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

/// Stream delta category carried by `thread.delta` notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DeltaKind {
    Text,
    Reasoning,
    Tool,
}

/// Status of an individual step in an agent's plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PlanStepStatus {
    Pending,
    InProgress,
    Completed,
    Skipped,
}

/// Single step in an agent plan update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlanStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub status: PlanStepStatus,
}

/// Status of a session workspace Git worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum WorktreeStatus {
    Active,
    Deleted,
}

/// Project summary shared across Desktop and Mobile (with `rootPath` redacted for Mobile).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: ProjectId,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_git: Option<bool>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
}

impl ProjectSummary {
    /// Returns a role-appropriate copy, stripping host filesystem paths for Mobile clients.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut copy = self.clone();
        if role == DeviceRole::Mobile {
            copy.root_path = None;
        }
        copy
    }
}

/// Unified thread summary shared across Desktop and Mobile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadSummary {
    pub id: ThreadId,
    pub host_id: HostId,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<ThreadId>,
    pub title: String,
    pub status: ThreadStatus,
    pub pinned: bool,
    pub archived: bool,
    pub unread: bool,
    pub read_seq: u64,
    pub latest_seq: u64,
    pub default_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_id: Option<String>,
    /// Actual model ID reported by the Agent adapter for [`Self::observed_model_run_id`] (never
    /// populated from planned `RunStarted.model_id` or Bot default configuration).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_model_id: Option<String>,
    /// Run ID whose Adapter reported [`Self::observed_model_id`], allowing clients to distinguish
    /// the current run's confirmed actual model from a previous turn's model or planned start model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_model_run_id: Option<RunId>,
    pub permission_mode: PermissionMode,
    pub plan_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_kind: Option<PendingRequestKind>,
    pub updated_at: String,
}

/// Active or completed agent run metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub id: RunId,
    pub thread_id: ThreadId,
    pub status: RunStatus,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<CheckpointId>,
}

/// Tool approval details presented to the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalPayload {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk_level: Option<String>,
    #[serde(default)]
    pub allows_session_grant: bool,
}

/// Selectable choice within an interactive agent question.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Structured question item presented by an agent (e.g. `AskUserQuestion`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub question: String,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
}

/// User answer submitted for a single [`QuestionItem`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionAnswer {
    pub question_id: String,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_text: Option<String>,
}

/// View of a pending approval or question request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PendingRequestView {
    pub id: RequestId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub kind: PendingRequestKind,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ApprovalPayload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<QuestionItem>>,
}

/// Append-only thread timeline event paginated strictly by monotonic `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadEvent {
    pub seq: u64,
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub created_at: String,
    pub payload: ThreadEventPayload,
}

/// Tagged union of all canonical thread timeline event payloads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ThreadEventPayload {
    RunQueued {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
    },
    RunStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
    },
    RunCompleted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        checkpoint_id: Option<CheckpointId>,
    },
    RunFailed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error_code: Option<ErrorCode>,
        message: String,
    },
    RunInterrupted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    MessageUser {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<ImageAttachmentRef>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skill_refs: Vec<SkillRef>,
    },
    MessageAssistant {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    Reasoning {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolStarted {
        tool_id: String,
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    ToolCompleted {
        tool_id: String,
        tool_name: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_tool_use_id: Option<String>,
    },
    SubagentStarted {
        tool_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_thread_id: Option<ThreadId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_agent_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_model_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        isolation: Option<String>,
    },
    SubagentCompleted {
        tool_id: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        child_thread_id: Option<ThreadId>,
    },
    PlanUpdated {
        steps: Vec<PlanStep>,
    },
    ApprovalRequested {
        request_id: RequestId,
        approval: ApprovalPayload,
    },
    ApprovalResolved {
        request_id: RequestId,
        decision: ApprovalDecision,
    },
    QuestionRequested {
        request_id: RequestId,
        questions: Vec<QuestionItem>,
    },
    QuestionAnswered {
        request_id: RequestId,
        answers: Vec<QuestionAnswer>,
    },
    CheckpointCreated {
        checkpoint_id: CheckpointId,
        phase: CheckpointPhase,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    Notice {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        level: Option<NoticeLevel>,
    },
    /// Forward-compatible fallback for unrecognized event kinds sent by newer hosts.
    #[serde(other)]
    Unknown,
}

/// Lifecycle state of a cross-agent delegated child task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum DelegatedTaskStatus {
    Queued,
    Starting,
    Running,
    Waiting,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl DelegatedTaskStatus {
    /// Returns `true` when this task has settled into a terminal state.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

/// Live progress phase returned by `task_status` and Desktop subagent views.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DelegatedTaskWorkState {
    Working,
    WaitingForChildren,
    ResultAvailable,
}

/// Summary view of one host-orchestrated cross-agent delegated child task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DelegatedTaskView {
    pub id: String,
    pub parent_thread_id: ThreadId,
    pub parent_run_id: RunId,
    pub child_thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_run_id: Option<RunId>,
    pub tool_call_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub target_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model_id: Option<String>,
    pub isolation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    pub depth: u32,
    pub status: DelegatedTaskStatus,
    pub work_state: DelegatedTaskWorkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_kind: Option<PendingRequestKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

/// Reusable built-in or user-defined subagent role preset configured under `Settings -> 子代理`
/// and invokable directly via `@Subagent` or `delegate_task(profile=...)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SubagentProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model_id: Option<String>,
    #[serde(default = "default_subagent_isolation")]
    pub isolation: String,
    #[serde(default)]
    pub read_only: bool,
    /// Optional explicit permission mode (`"inherit"` / `None`, `"approval-required"`,
    /// `"auto-accept-edits"`, `"full-access"`, or `"plan"`). Always clamped against parent ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Optional ZCode-aligned allowlist of permitted tools (empty = inherit all / 默认所有权限).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    #[serde(default = "default_subagent_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
}

fn default_subagent_isolation() -> String {
    "shared".to_owned()
}

const fn default_subagent_enabled() -> bool {
    true
}

/// Selectable reasoning effort level supported by a specific model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ModelEffortOption {
    pub value: String,
    pub label: String,
}

/// Model option offered by a configured agent instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<ModelEffortOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn is_false(v: &bool) -> bool {
    !*v
}

/// Origin category of a configured or discovered Agent instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentInstanceOrigin {
    /// Built-in native default slot (e.g. `claude`); cannot be deleted, supports reset to default.
    BuiltinDefault,
    /// Local runnable preset CLI auto-discovered from `PATH` (e.g. `opencode`, `antigravity`).
    AutoDiscovered,
    /// Managed instance installed from the official ACP Registry.
    Registry,
    /// User-created additional instance (extra Claude/Codex/OpenCode/Antigravity or custom ACP).
    Custom,
}

/// A fixed instance that runs the selected Host's CLI with its own configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultAgentSlot {
    pub id: &'static str,
    pub agent_id: &'static str,
    pub preset_id: Option<&'static str>,
    pub display_name: &'static str,
    pub cli: &'static str,
    pub enabled_by_default: bool,
}

impl DefaultAgentSlot {
    pub const ALL: [Self; 6] = [
        Self::native("codex", "Codex"),
        Self::native("claude", "Claude Code"),
        Self::acp(
            "antigravity",
            "antigravity-acp",
            "Antigravity",
            "agy",
            false,
        ),
        Self::acp(
            "opencode-acp",
            "opencode-acp",
            "OpenCode",
            "opencode",
            false,
        ),
        Self::acp("kiro-acp", "kiro-acp", "Kiro", "kiro-cli", false),
        Self::acp("goose-acp", "goose-acp", "Goose", "goose", false),
    ];

    const fn native(id: &'static str, display_name: &'static str) -> Self {
        Self {
            id,
            agent_id: id,
            preset_id: None,
            display_name,
            cli: id,
            enabled_by_default: true,
        }
    }

    const fn acp(
        id: &'static str,
        preset_id: &'static str,
        display_name: &'static str,
        cli: &'static str,
        enabled_by_default: bool,
    ) -> Self {
        Self {
            id,
            agent_id: "acp",
            preset_id: Some(preset_id),
            display_name,
            cli,
            enabled_by_default,
        }
    }

    #[must_use]
    pub fn find(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.id == id)
    }
}

/// Observed authentication state of an Agent instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentAuthState {
    Authenticated,
    Unauthenticated,
    NeedsReauth,
    Configured,
    Unknown,
}

/// Lifecycle phase of an asynchronous per-instance Host CLI authentication flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentAuthPhase {
    Starting,
    AwaitingBrowser,
    AwaitingCode,
    Verifying,
    Succeeded,
    Failed,
    Cancelled,
}

/// Progress and completion payload for `agent.authStart`, `agent.authStatus`, and `agent.authRespond`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthStatusResult {
    pub login_session_id: String,
    pub instance_id: String,
    pub phase: AgentAuthPhase,
    /// Validated `https://` OAuth authorization URL captured from CLI output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// Optional device authorization code (e.g. Codex `--device-auth` flow).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_state: Option<AgentAuthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_summary: Option<String>,
}

/// Detected installation channel for an Agent CLI binary on the Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentInstallMethod {
    Native,
    BunGlobal,
    NpmGlobal,
    PnpmGlobal,
    YarnGlobal,
    HomebrewFormula,
    HomebrewCask,
    AcpRegistry,
    Mise,
    Nix,
    Manual,
    Unknown,
}

/// Comparison status between an Agent's local binary version and upstream latest version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentVersionStatus {
    Current,
    UpdateAvailable,
    Unknown,
}

/// Desktop-only version control, install-method, and upgrade capability metadata attached to an
/// [`AgentInstanceOption`] or returned from `agent.versionCheck` / `agent.versionUpdate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentVersionInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    pub status: AgentVersionStatus,
    pub install_method: AgentInstallMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_method_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_name: Option<String>,
    #[serde(default)]
    pub can_update: bool,
    #[serde(default)]
    pub supports_version_pinning: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_versions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Time-window category for an Agent subscription / rate-limit usage bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentUsageWindowKind {
    Session,
    Weekly,
    Monthly,
    Other,
}

/// Reason why subscription rate-limit windows are unavailable for an Agent instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentUsageUnavailableReason {
    Unsupported,
    Unauthenticated,
    ProbeFailed,
}

/// A single rate-limit / quota utilization window returned by an Agent CLI or provider API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsageWindow {
    pub id: String,
    pub kind: AgentUsageWindowKind,
    pub label: String,
    /// Utilization percentage in `0.0..=100.0` (rounded to 1 decimal place).
    pub used_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u32>,
}

/// Subscription quota & rate-limit windows probed for a single Agent instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsageLimits {
    pub checked_at_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<AgentUsageWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<AgentUsageUnavailableReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Per-model token & cost rollup inside [`AgentLocalUsageSummary`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelUsageSummary {
    pub model_id: String,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    pub turns: u64,
}

/// Local token/turn/cost usage aggregated from Host SQLite `run_usage` (and Claude JSONL logs).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentLocalUsageSummary {
    #[serde(default)]
    pub today_tokens: u64,
    #[serde(default)]
    pub week_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub today_input_tokens: u64,
    #[serde(default)]
    pub today_output_tokens: u64,
    #[serde(default)]
    pub today_cached_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    #[serde(default)]
    pub today_turns: u64,
    #[serde(default)]
    pub week_turns: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<AgentModelUsageSummary>,
}

/// Combined remote quota limits and local token/cost telemetry for a single Agent instance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceUsageSnapshot {
    pub instance_id: String,
    pub limits: AgentUsageLimits,
    pub local_usage: AgentLocalUsageSummary,
}

/// Time window preset for the desktop Usage dashboard (`usage.summary`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UsageRange {
    #[default]
    Today,
    Last24Hours,
    Last7Days,
    Last14Days,
    Last30Days,
    All,
    Custom,
}

/// Sort order for paginated per-request usage logs returned by `usage.summary`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum UsageLogSortBy {
    #[default]
    TimeDesc,
    CostDesc,
    TokensDesc,
    LatencyDesc,
    SpeedDesc,
}

/// Top-level Hero KPI rollup returned by `usage.summary`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageKpiSummary {
    /// Fresh (non-cached, non-cache-write) input tokens.
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// Cache read tokens.
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Cache creation (write) tokens.
    #[serde(default)]
    pub cache_creation_tokens: u64,
    /// Thinking / reasoning tokens (already accounted inside `output_tokens`).
    #[serde(default)]
    pub reasoning_tokens: u64,
    /// Total tokens (`input_tokens + output_tokens + cached_input_tokens + cache_creation_tokens`).
    #[serde(default)]
    pub total_tokens: u64,
    /// Cache hit rate in `0.0..=1.0` (`cached_input_tokens / (input_tokens + cache_creation_tokens + cached_input_tokens)`).
    #[serde(default)]
    pub cache_hit_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cost_usd: Option<f64>,
    #[serde(default)]
    pub total_turns: u64,
    /// Average end-to-end request latency in milliseconds across timed requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<f64>,
    /// Average time-to-first-token (TTFT) in milliseconds across requests with TTFT telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_first_token_ms: Option<f64>,
    /// Average output generation throughput (`tokens / sec`) across timed requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_output_tps: Option<f64>,
}

/// Per-instance contribution slice inside a [`UsageTimeBucket`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageBucketSlice {
    pub instance_id: String,
    pub provider_kind: String,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
}

/// Single time-series bucket returned by `usage.summary` (hourly for `Today`/`Last24Hours`, daily/weekly otherwise).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageTimeBucket {
    pub start_ms: i64,
    pub end_ms: i64,
    pub label: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
    #[serde(default)]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_instance: Vec<UsageBucketSlice>,
}

/// Per-instance aggregated usage breakdown row returned by `usage.summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageInstanceBreakdown {
    pub instance_id: String,
    pub display_name: String,
    pub provider_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default)]
    pub cache_hit_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub turns: u64,
    /// Percentage share (`0.0..=100.0`) of filtered total tokens.
    #[serde(default)]
    pub share_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_output_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<f64>,
}

/// Per-model aggregated usage breakdown row returned by `usage.summary`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageModelBreakdown {
    pub model_id: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default)]
    pub turns: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_output_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<f64>,
}

/// Single invocation log entry returned by `usage.summary` with full token, cost, and timing telemetry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UsageLogEntry {
    pub id: String,
    pub instance_id: String,
    pub display_name: String,
    pub provider_kind: String,
    pub model_id: String,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_token_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_source: Option<String>,
    pub created_at_ms: i64,
}

/// Origin of a thread's [`ThreadContextUsage`] telemetry snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ThreadContextUsageSource {
    /// Reported live by the active agent adapter during or at the end of a turn.
    #[default]
    Live,
    /// Aggregated from persisted local `run_usage` records for this thread.
    RunUsage,
    /// Backfilled from locally indexed native agent session logs (`external_usage_records`).
    SessionLog,
}

/// Real-time and cumulative context window telemetry for a conversation thread.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ThreadContextUsage {
    /// Live Claude cache expiry, derived only from a main-request cache write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_expires_at_ms: Option<i64>,
    /// Current context window occupancy in tokens (latest turn's `input + cache_read + cache_creation`,
    /// or the adapter's direct `used` window count).
    #[serde(default)]
    pub context_used_tokens: u64,
    /// Active model context window limit in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Fresh (uncached) input tokens on the most recent turn.
    #[serde(default)]
    pub last_input_tokens: u64,
    /// Cache read tokens on the most recent turn.
    #[serde(default)]
    pub last_cache_read_tokens: u64,
    /// Cache creation (write) tokens on the most recent turn.
    #[serde(default)]
    pub last_cache_creation_tokens: u64,
    /// Output tokens on the most recent turn.
    #[serde(default)]
    pub last_output_tokens: u64,
    /// Reasoning / thinking tokens on the most recent turn, when reported separately.
    #[serde(default)]
    pub last_reasoning_tokens: u64,
    /// Total turns counted for this thread.
    #[serde(default)]
    pub turn_count: u32,
    /// Cumulative input tokens across the thread (fresh + cache read + cache creation).
    #[serde(default)]
    pub total_input_tokens: u64,
    /// Cumulative output tokens across the thread.
    #[serde(default)]
    pub total_output_tokens: u64,
    /// Cumulative estimated cost in USD across the thread, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    /// Model identifier associated with the latest context reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Provenance of the telemetry snapshot.
    #[serde(default)]
    pub source: ThreadContextUsageSource,
    /// Unix timestamp in milliseconds of the latest reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

/// Concrete Agent instance + optional model selection used for global/project defaults & fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelSelection {
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// Host-persisted global default Agent selection, quota-exhaustion fallback, and per-project overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefaultsConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_selection: Option<AgentModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_selection: Option<AgentModelSelection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_overrides: BTreeMap<String, AgentModelSelection>,
    /// Per-project instance switches. Absence inherits the host switch and never
    /// changes a project's default model or bypasses missing adapters.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub project_availability: BTreeMap<String, BTreeMap<String, bool>>,
}

impl AgentDefaultsConfig {
    #[must_use]
    pub fn instance_enabled(
        &self,
        project: Option<&str>,
        instance_id: &str,
        host_enabled: bool,
    ) -> bool {
        project
            .and_then(|id| self.project_availability.get(id.trim()))
            .and_then(|overrides| overrides.get(instance_id))
            .copied()
            .unwrap_or(host_enabled)
    }

    pub fn set_instance_enabled(
        &mut self,
        project: &str,
        instance_id: &str,
        enabled: Option<bool>,
    ) {
        if let Some(enabled) = enabled {
            self.project_availability
                .entry(project.to_owned())
                .or_default()
                .insert(instance_id.to_owned(), enabled);
        } else if let Some(overrides) = self.project_availability.get_mut(project) {
            overrides.remove(instance_id);
            if overrides.is_empty() {
                self.project_availability.remove(project);
            }
        }
    }

    pub fn forget_instance_switches(&mut self, instance_id: &str) {
        self.project_availability.retain(|_, overrides| {
            overrides.remove(instance_id);
            !overrides.is_empty()
        });
    }
}

/// Quiet notification metadata emitted on `thread.draftOptions` when quota exhaustion triggered
/// automatic fallback from the configured default instance to the fallback instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentFallbackNotice {
    pub from_instance_id: String,
    pub from_display_name: String,
    pub to_instance_id: String,
    pub to_display_name: String,
    pub window_label: String,
}

/// Per-instance Claude settings. Automatic background work is opt-in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ClaudeIdleCompaction {
    #[default]
    OnReturn,
    BeforeCacheExpires,
    Off,
}

pub const CLAUDE_IDLE_MIN_TOKENS: u64 = 200_000;
pub const CLAUDE_COMPACT_RANGE: std::ops::RangeInclusive<u32> = 100_000..=1_000_000;

/// Desktop-only sanitized Agent launch configuration summary returned on [`AgentInstanceOption`]
/// (never includes plaintext secrets; omitted for [`DeviceRole::Mobile`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compact_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_compaction: Option<ClaudeIdleCompaction>,
    /// Desktop only. "managed" uses the host's pinned Codex runtime and a private home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup_mode: Option<String>,
    /// External OpenCode server address, never including credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method_id: Option<String>,
    #[serde(default)]
    pub live_only: bool,
    /// Isolated or custom configuration directory override (e.g. `CLAUDE_CONFIG_DIR`,
    /// `CODEX_HOME`, `OPENCODE_CONFIG_DIR`, or Antigravity `--gemini-dir` / `GEMINI_HOME`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<String>,
    /// Codex Shadow Home path (shares sessions/config from `configDir` or `~/.codex` while
    /// keeping `auth.json` and `models_cache.json` isolated per instance).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_home: Option<String>,
    /// Optional Antigravity Enterprise/Vertex GCP project ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcp_project: Option<String>,
    /// Optional Antigravity Enterprise/Vertex GCP location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcp_location: Option<String>,
    /// Whether a legacy single-slot API key secret exists on this instance.
    #[serde(default, skip_serializing_if = "is_false")]
    pub has_api_key: bool,
    /// Resolved absolute executable path detected by the Host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_binary_path: Option<String>,
}

/// Configured agent instance offered in thread draft options and agent management.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceOption {
    /// Public catalog type. The adapter (e.g. acp) can be shared by several drivers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_kind: Option<String>,
    pub id: String,
    pub agent_id: String,
    pub display_name: String,
    pub available: bool,
    // Older clients defaulted an omitted flag to false. Always emit it on the
    // wire, but keep interpreting an omitted flag from a v1 host as enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AgentInstanceOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_state: Option<AgentAuthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_summary: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub can_sign_in: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub can_sign_out: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_version: Option<String>,
    #[serde(default)]
    pub models: Vec<AgentModelOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_models: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub customized: bool,
    #[serde(default)]
    pub supported_permission_modes: Vec<PermissionMode>,
    #[serde(default)]
    pub supports_plan_mode: bool,
    /// Desktop-only sanitized launch configuration summary (never populated for Mobile role).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_summary: Option<AgentConfigSummary>,
    /// Desktop-only version control and install-method metadata (never populated for Mobile role).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_info: Option<AgentVersionInfo>,
    /// Desktop-only cached subscription quota & rate-limit windows (never populated for Mobile role).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_limits: Option<AgentUsageLimits>,
}

impl AgentInstanceOption {
    #[must_use]
    pub fn is_selectable(&self) -> bool {
        self.enabled
            && self.available
            && !matches!(
                self.auth_state,
                Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth)
            )
    }

    /// Projects this agent instance option for `role`, preserving `accent_color` and `preset_id`
    /// while stripping host filesystem paths, auth summaries, and Desktop-only management metadata
    /// (`config_summary`, `version_info`, `usage_limits`, `auth_summary`, `can_sign_in`,
    /// `can_sign_out`) and sanitizing host paths inside `status_message` for [`DeviceRole::Mobile`].
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut cloned = self.clone();
        if role == DeviceRole::Mobile {
            cloned.config_summary = None;
            cloned.version_info = None;
            cloned.usage_limits = None;
            cloned.auth_summary = None;
            cloned.can_sign_in = false;
            cloned.can_sign_out = false;
            cloned.status_message = cloned
                .status_message
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
        }
        cloned
    }
}

/// Replaces host filesystem path tokens inside human-readable diagnostic messages with
/// `[host path]` before sending them to [`DeviceRole::Mobile`] clients, while preserving
/// non-`file://` URLs (`http://`, `https://`, `ws://`, `postgres://`, etc.), slash-commands
/// (`/login`), and ordinary prose.
#[must_use]
pub fn sanitize_host_paths_for_mobile(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // Preserve non-`file://` URLs (case-insensitive scheme, e.g. `HTTP://`, `https://`,
        // `ws://`, `postgres://`, `redis://`, `s3://`) verbatim, stopping cleanly on Unicode
        // whitespace, angle brackets (`>`), closing delimiters, and CJK punctuation so adjacent
        // host paths (e.g. `<https://ex.com>/Users/alice/.ssh/id_rsa`) are still redacted.
        let prev_is_url_boundary = i == 0
            || !input[..i]
                .chars()
                .next_back()
                .unwrap()
                .is_ascii_alphanumeric();
        if prev_is_url_boundary && starts_with_non_file_url_scheme(input, i) {
            let start = i;
            let scheme_sep = input[start..].find("://").unwrap_or(0);
            let authority_start = start + scheme_sep + 3;
            let mut in_authority = true;
            let mut in_ipv6_host = false;
            let mut in_query_or_frag = false;
            while i < len {
                let ch = input[i..].chars().next().unwrap();
                if i >= authority_start {
                    if in_authority {
                        if in_ipv6_host {
                            if ch == ']' {
                                in_ipv6_host = false;
                                i += 1;
                                continue;
                            }
                            if ch.is_ascii_hexdigit() || matches!(ch, ':' | '.' | '%') {
                                i += 1;
                                continue;
                            }
                            // R10-P1-6: If a Windows drive prefix (`[C:\...`) appeared inside a
                            // malformed bracketed authority, rewind before `C:` so the outer loop
                            // hands the intact Windows path to the redactor.
                            if ch == '\\'
                                && i >= start + 3
                                && bytes[i - 1] == b':'
                                && bytes[i - 2].is_ascii_alphabetic()
                                && bytes[i - 3] == b'['
                            {
                                i -= 2;
                            }
                            // Malformed IPv6 literal: stop before the invalid character.
                            break;
                        }
                        if ch == '[' {
                            let at_host_start = i == authority_start || bytes[i - 1] == b'@';
                            if at_host_start {
                                in_ipv6_host = true;
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        if matches!(ch, '/' | '?' | '#') {
                            in_authority = false;
                        }
                    } else if ch == '[' {
                        break;
                    }
                }
                if matches!(ch, '?' | '#') {
                    in_query_or_frag = true;
                }
                if ch == '\\' && !in_query_or_frag {
                    // R9-P1-10 / R10-P1-6: If a Windows drive prefix (`C:`) sits immediately before
                    // `\` inside the URL path/authority (e.g. `https://example.com/C:\Users\bob\.env`
                    // or `https://example.com/open+C:\Users\bob\.env`), rewind before `C:` so the
                    // outer loop hands the intact Windows path to the redactor.
                    if i >= start + 3
                        && bytes[i - 1] == b':'
                        && bytes[i - 2].is_ascii_alphabetic()
                        && matches!(
                            bytes[i - 3],
                            b'/' | b':'
                                | b'['
                                | b'('
                                | b'@'
                                | b'='
                                | b'+'
                                | b'-'
                                | b'_'
                                | b'~'
                                | b'!'
                        )
                    {
                        i -= 2;
                    }
                    break;
                }
                if ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\''
                            | '`'
                            | '('
                            | ')'
                            | ']'
                            | '}'
                            | '{'
                            | '|'
                            | '^'
                            | '<'
                            | '>'
                            | ','
                            | ';'
                            | '，'
                            | '。'
                            | '；'
                            | '：'
                            | '、'
                            | '！'
                            | '？'
                            | '（'
                            | '）'
                            | '【'
                            | '】'
                            | '「'
                            | '」'
                            | '『'
                            | '』'
                            | '《'
                            | '》'
                            | '“'
                            | '”'
                            | '‘'
                            | '’'
                    )
                {
                    break;
                }
                i += ch.len_utf8();
            }
            out.push_str(&redact_embedded_local_paths_in_url(&input[start..i]));
            continue;
        }

        let (prev_is_boundary, prev_is_cjk_text) = if i == 0 {
            (true, false)
        } else {
            let prev = input[..i].chars().next_back().unwrap();
            let punct_boundary = prev.is_whitespace()
                || matches!(
                    prev,
                    '"' | '\''
                        | '`'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | '<'
                        | '>'
                        | '='
                        | ':'
                        | ','
                        | ';'
                        | '|'
                        | '^'
                        | '\\'
                        | '&'
                        | '!'
                        | '*'
                        | '_'
                        | '~'
                        | '+'
                        | '-'
                        | '#'
                        | '@'
                        | '：'
                        | '（'
                        | '）'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '【'
                        | '】'
                        | '《'
                        | '》'
                        | '“'
                        | '”'
                        | '‘'
                        | '’'
                        | '、'
                        | '，'
                        | '。'
                        | '；'
                        | '！'
                        | '？'
                );
            let cjk_text = !punct_boundary && !prev.is_ascii() && prev.is_alphanumeric();
            (punct_boundary || cjk_text, cjk_text)
        };

        // R10-P1-6: Check Windows UNC / device paths (`\\server\share` / `\\\\server\\share`)
        // BEFORE `prev_is_boundary` so URL-path-attached UNC paths (e.g.
        // `https://example.com/\\fileserver\share\secret.txt` or
        // `https://example.com/foo\\fileserver\share\secret.txt`) are caught from the very first
        // backslash without splitting `\\` across characters.
        if bytes[i] == b'\\'
            && let Some(end) = match_windows_unc_end(input, i)
        {
            i = end;
            out.push_str("[host path]");
            continue;
        }

        // Windows backslash drive path preceded by `/` (e.g. `https://example.com/C:\Users\bob\.env`
        // after rewinding past the URL path's trailing slash).
        if i > 0
            && bytes[i - 1] == b'/'
            && i + 2 < len
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && bytes[i + 2] == b'\\'
        {
            i = consume_path_token(input, i);
            out.push_str("[host path]");
            continue;
        }

        if prev_is_boundary {
            // 0. GFM strikethrough `~~`: emit delimiter intact so `~~/Users/alice/secret~~` and
            //    `~~C:\Users\bob\secret~~` start path detection right after `~~`.
            if i + 1 < len && bytes[i] == b'~' && bytes[i + 1] == b'~' {
                out.push_str("~~");
                i += 2;
                continue;
            }
            // 0a. Local filesystem URI (`file://`, triple-slash empty-authority `sqlite:///` /
            //     `unix:///` / `git+file:///`, `*+file://`, `vscode://file/`, `cursor://file/`).
            if starts_with_local_fs_uri_scheme(input, i) {
                i = consume_path_token(input, i);
                out.push_str("[host path]");
                continue;
            }
            // 0b. Windows UNC / device path (`\\server\share`, `\\?\C:\...`, `\\.\pipe\...`,
            //     and shell-escaped `\\\\server\\share\\...`). Strictly requires valid UNC host
            //     characters and a proper single-`\` (or `\\` for 4-backslash escaped UNC)
            //     separator so shell/regex escapes (`\\r\\n`, `\\d+\\s+`, `\\1\\2`) are NOT
            //     falsely redacted.
            if let Some(end) = match_windows_unc_end(input, i) {
                i = end;
                out.push_str("[host path]");
                continue;
            }
            // 1. Windows absolute path: `C:\...` or `C:/...`
            if i + 2 < len
                && bytes[i].is_ascii_alphabetic()
                && bytes[i + 1] == b':'
                && matches!(bytes[i + 2], b'\\' | b'/')
            {
                i = consume_path_token(input, i);
                out.push_str("[host path]");
                continue;
            }
            // 2. Tilde home path: `~/...` or `~\...`
            if i + 1 < len && bytes[i] == b'~' && matches!(bytes[i + 1], b'/' | b'\\') {
                i = consume_path_token(input, i);
                out.push_str("[host path]");
                continue;
            }
            // 3. Unix absolute path (including repeated leading slashes like `//Users/...` or
            //    `///etc/passwd`): `/segment/...` or known FS root `/usr`, `/Users`, etc.
            //    When immediately preceded by CJK text (`已读取/Users/...`), require a known root
            //    so prose like `设计/UI/UX` is preserved while `已读取/Users/alice/.ssh` is redacted.
            if bytes[i] == b'/' {
                let mut first_seg_start = i;
                while first_seg_start < len && bytes[first_seg_start] == b'/' {
                    first_seg_start += 1;
                }
                let leading_slashes = first_seg_start - i;
                if first_seg_start < len {
                    let next = bytes[first_seg_start];
                    if next.is_ascii_alphanumeric() || matches!(next, b'.' | b'_' | b'-') {
                        let end = consume_path_token(input, i);
                        let rest = &input[first_seg_start..end];
                        let first_seg = rest.split('/').next().unwrap_or("");
                        let has_nested_slash = rest.contains('/');
                        let first_seg_lower = first_seg.to_ascii_lowercase();
                        let known_root = matches!(
                            first_seg_lower.as_str(),
                            "bin"
                                | "sbin"
                                | "usr"
                                | "opt"
                                | "var"
                                | "tmp"
                                | "etc"
                                | "home"
                                | "root"
                                | "users"
                                | "applications"
                                | "library"
                                | "system"
                                | "volumes"
                                | "private"
                                | "nix"
                                | "mnt"
                                | "srv"
                                | "media"
                                | "run"
                        );
                        let looks_protocol_relative_url = leading_slashes == 2
                            && !first_seg.starts_with('.')
                            && first_seg.contains('.');
                        let should_redact = if prev_is_cjk_text {
                            known_root
                        } else if leading_slashes == 1 {
                            has_nested_slash || known_root
                        } else {
                            known_root
                                || (leading_slashes >= 3 && has_nested_slash)
                                || (has_nested_slash && !looks_protocol_relative_url)
                        };
                        if should_redact {
                            i = end;
                            out.push_str("[host path]");
                            continue;
                        }
                    }
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Returns `true` when `input[start..]` starts with a local-filesystem URI scheme:
/// - `file://...` (case-insensitive)
/// - Any triple-slash empty-authority URI (`sqlite:///...`, `unix:///...`, `git+file:///...`)
/// - Any compound `+file://` / `-file://` / `.file://` URI scheme
/// - Local IDE file deep links (`vscode://file/...`, `vscode-insiders://file/...`,
///   `cursor://file/...`, `windsurf://file/...`)
#[must_use]
pub fn starts_with_local_fs_uri_scheme(input: &str, start: usize) -> bool {
    let bytes = &input.as_bytes()[start..];
    if bytes.len() < 5 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    let mut j = 1usize;
    let limit = bytes.len().min(16);
    while j < limit && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'+' | b'-' | b'.'))
    {
        j += 1;
    }
    if j < 2 || j + 3 > bytes.len() || &bytes[j..j + 3] != b"://" {
        return false;
    }
    let scheme = &bytes[..j];
    if scheme.eq_ignore_ascii_case(b"file") {
        return true;
    }
    // Triple-slash empty-authority URIs (`sqlite:///...`, `unix:///...`, `git+file:///...`)
    // carry local filesystem paths rather than remote hostnames.
    if bytes.get(j + 3) == Some(&b'/') {
        return true;
    }
    if scheme.len() > 5 {
        let suffix = &scheme[scheme.len() - 5..];
        if suffix.eq_ignore_ascii_case(b"+file")
            || suffix.eq_ignore_ascii_case(b"-file")
            || suffix.eq_ignore_ascii_case(b".file")
        {
            return true;
        }
    }
    let after = &bytes[j + 3..];
    (scheme.eq_ignore_ascii_case(b"vscode")
        || scheme.eq_ignore_ascii_case(b"vscode-insiders")
        || scheme.eq_ignore_ascii_case(b"cursor")
        || scheme.eq_ignore_ascii_case(b"windsurf"))
        && after.len() >= 5
        && after[..5].eq_ignore_ascii_case(b"file/")
}

/// Returns `true` when `input[start..]` starts with an RFC 3986 ASCII URL scheme of length
/// `2..=16` followed by `://` that is NOT a local filesystem URI (see
/// [`starts_with_local_fs_uri_scheme`]). Requiring length `>= 2` ensures single-letter Windows
/// drives (`C://...`) are never mistaken for URL schemes.
#[must_use]
pub fn starts_with_non_file_url_scheme(input: &str, start: usize) -> bool {
    let bytes = &input.as_bytes()[start..];
    if bytes.len() < 5 || !bytes[0].is_ascii_alphabetic() {
        return false;
    }
    let mut j = 1usize;
    let limit = bytes.len().min(16);
    while j < limit && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'+' | b'-' | b'.'))
    {
        j += 1;
    }
    if j < 2 || j + 3 > bytes.len() {
        return false;
    }
    if &bytes[j..j + 3] != b"://" {
        return false;
    }
    !starts_with_local_fs_uri_scheme(input, start)
}

/// Redacts unambiguous local host-path values embedded in a preserved URL's query/fragment
/// parameters (e.g. `https://example.com/open?u=file:///Users/alice/.ssh/id_rsa&p=C:\Users\bob\.env`
/// or backslash-smuggled `?a=1\C:\Users\bob\.env`, `?a=1\/Users/alice/.ssh/id_rsa`), while
/// keeping normal URL path segments (`/oauth/cb`, `/users/123`) completely untouched.
fn redact_embedded_local_paths_in_url(url: &str) -> String {
    let Some(qf_idx) = url.find(['?', '#']) else {
        return url.to_owned();
    };
    let qf = &url[qf_idx..];
    let qf_bytes = qf.as_bytes();
    let qf_len = qf_bytes.len();
    let mut out = String::with_capacity(url.len());
    out.push_str(&url[..qf_idx]);

    let mut pos = 0usize;
    while pos < qf_len {
        let ch = qf[pos..].chars().next().unwrap();
        // R9-P1-10: Check Windows UNC paths (`\\server\share` / `\\\\server\\share`) BEFORE
        // consuming `\` so `https://example.com?a=1\\fileserver\share\secret.txt` is caught from
        // the very first backslash.
        if ch == '\\' && match_windows_unc_end(qf, pos).is_some() {
            while pos < qf_len {
                let next_ch = qf[pos..].chars().next().unwrap();
                if matches!(next_ch, '&' | '#') {
                    break;
                }
                pos += next_ch.len_utf8();
            }
            out.push_str("[host path]");
            continue;
        }
        out.push(ch);
        pos += ch.len_utf8();
        if !matches!(
            ch,
            '?' | '&' | '#' | '=' | '\\' | '+' | '(' | ':' | '@' | '/' | '-' | '_' | '~'
        ) || pos >= qf_len
        {
            continue;
        }
        let is_local_uri = starts_with_local_fs_uri_scheme(qf, pos);
        let is_win_drive = pos + 2 < qf_len
            && qf_bytes[pos].is_ascii_alphabetic()
            && qf_bytes[pos + 1] == b':'
            && matches!(qf_bytes[pos + 2], b'\\' | b'/');
        let is_tilde =
            pos + 1 < qf_len && qf_bytes[pos] == b'~' && matches!(qf_bytes[pos + 1], b'/' | b'\\');
        let is_unc = match_windows_unc_end(qf, pos).is_some();
        let is_backslash_unix_path = ch == '\\'
            && qf_bytes[pos] == b'/'
            && pos + 1 < qf_len
            && (qf_bytes[pos + 1].is_ascii_alphanumeric()
                || matches!(qf_bytes[pos + 1], b'.' | b'_' | b'-' | b'/'));
        if is_local_uri || is_win_drive || is_tilde || is_unc || is_backslash_unix_path {
            while pos < qf_len {
                let next_ch = qf[pos..].chars().next().unwrap();
                if matches!(next_ch, '&' | '#') {
                    break;
                }
                pos += next_ch.len_utf8();
            }
            out.push_str("[host path]");
        }
    }
    out
}

fn match_windows_unc_end(input: &str, start: usize) -> Option<usize> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    if start + 4 > len || bytes[start] != b'\\' || bytes[start + 1] != b'\\' {
        return None;
    }
    let (escaped_shell, host_start) =
        if start + 4 < len && bytes[start + 2] == b'\\' && bytes[start + 3] == b'\\' {
            (true, start + 4)
        } else {
            (false, start + 2)
        };
    if host_start >= len || bytes[host_start] == b'\\' {
        return None;
    }
    let end = consume_path_token(input, start);
    if host_start >= end {
        return None;
    }
    let rest = &bytes[host_start..end];
    let sep_pos = rest.iter().position(|&b| b == b'\\')?;
    if sep_pos == 0 {
        return None;
    }
    let host = &rest[..sep_pos];
    let valid_host = host == b"?"
        || host == b"."
        || host
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if !valid_host {
        return None;
    }
    let after_sep = if escaped_shell {
        // Shell-escaped UNC uses `\\` between host and share (`\\\\fileserver\\share\\file`).
        if sep_pos + 2 >= rest.len() || rest[sep_pos + 1] != b'\\' {
            return None;
        }
        sep_pos + 2
    } else {
        // Raw UNC uses a SINGLE `\` (`\\server\share`), rejecting `\\r\\n` / `\\n\\n` escapes.
        if sep_pos + 1 >= rest.len() || rest[sep_pos + 1] == b'\\' {
            return None;
        }
        sep_pos + 1
    };
    let share_first = rest[after_sep];
    if share_first.is_ascii_alphanumeric() || matches!(share_first, b'.' | b'_' | b'-' | b'$') {
        Some(end)
    } else {
        None
    }
}

fn consume_path_token(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i < len {
        let ch = input[i..].chars().next().unwrap();
        if ch.is_whitespace()
            || matches!(
                ch,
                '"' | '\''
                    | '`'
                    | ')'
                    | ']'
                    | '}'
                    | '>'
                    | ','
                    | ';'
                    | '*'
                    | '，'
                    | '。'
                    | '；'
                    | '：'
                    | '！'
                    | '？'
                    | '）'
                    | '」'
                    | '』'
                    | '】'
                    | '》'
                    | '”'
                    | '’'
                    | '、'
            )
        {
            break;
        }
        // Stop before GFM strikethrough closing `~~` while preserving single-tilde paths (`PROGRA~1`).
        if ch == '~' && i + 1 < len && bytes[i + 1] == b'~' {
            break;
        }
        // Stop before trailing punctuation like `: ` (e.g. `path/to/bin: exit 1`).
        if ch == ':' && i > start + 1 {
            let next_i = i + 1;
            if next_i >= len || bytes[next_i].is_ascii_whitespace() {
                break;
            }
        }
        i += ch.len_utf8();
    }
    i
}

/// Session workspace Git worktree summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeSummary {
    pub id: WorktreeId,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: WorktreeStatus,
    pub external: bool,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<String>,
}

/// Checkpoint metadata summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointSummary {
    pub id: CheckpointId,
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub phase: CheckpointPhase,
    pub git_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub created_at: String,
}

/// Idempotent command execution receipt persisted in `command_receipts`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandReceipt {
    pub command_id: CommandId,
    pub created_at: String,
    pub result: Value,
}

/// Category of host capability plugin mutation broadcast via `capabilities.changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CapabilityChangeKind {
    Mcp,
    Skills,
    Agents,
}

/// Sanitized MCP transport definition (secret values are sealed on the Host via `local:v1:` and
/// never transmitted back to clients; only secret key names are exposed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum McpTransport {
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secret_env_keys: Vec<String>,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secret_header_keys: Vec<String>,
    },
    Sse {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        secret_header_keys: Vec<String>,
    },
}

/// Visibility scope of an MCP server entry on a Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum McpServerScope {
    Global {},
    Project { project_id: ProjectId },
}

/// Origin of an MCP server entry (Pigcode-managed, built-in bridge, or read-only discovered).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum McpServerSource {
    Builtin {},
    Managed {},
    ProjectFile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    ExternalCli {
        cli: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

/// Single MCP tool metadata discovered during `mcp.probe`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpToolSummary {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Result summary of a live MCP `initialize` + `tools/list` probe on the target Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpProbeSummary {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolSummary>,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub probed_at_ms: i64,
}

/// Sanitized MCP server entry returned by `mcp.list` and capability mutations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpServerEntry {
    pub id: String,
    pub name: String,
    pub scope: McpServerScope,
    pub source: McpServerSource,
    /// Optional capability pack / series identifier (e.g. `mattpocock-skills`, `oh-my-claudecode`,
    /// `codex`, `claude`) used for hierarchical grouping and T3-style `skill:<pack>:<name>` /
    /// `mcp:<pack>:<name>` display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    pub transport: McpTransport,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_probe: Option<McpProbeSummary>,
}

/// Read-only external or project MCP configuration file scanned by the Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct McpDiscoveredFile {
    pub source_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub server_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Visibility scope of a `SKILL.md` entry on a Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum SkillScope {
    Global {},
    Project { project_id: ProjectId },
}

/// Discovery origin of a `SKILL.md` entry across the 5-tier precedence hierarchy (RFC 05 §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum SkillSource {
    ManagedGlobal {},
    ProjectAgents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    ProjectClaude {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    ExternalUser {
        cli: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    UniversalUser {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

impl SkillSource {
    /// Returns a role-appropriate copy, stripping host-local filesystem paths for Mobile clients.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        if role != DeviceRole::Mobile {
            return self.clone();
        }
        match self {
            Self::ManagedGlobal {} => Self::ManagedGlobal {},
            Self::ProjectAgents { .. } => Self::ProjectAgents { path: None },
            Self::ProjectClaude { .. } => Self::ProjectClaude { path: None },
            Self::ExternalUser { cli, .. } => Self::ExternalUser {
                cli: cli.clone(),
                path: None,
            },
            Self::UniversalUser { .. } => Self::UniversalUser { path: None },
        }
    }
}

/// Lightweight `SKILL.md` metadata summary returned by `skill.list` (never includes Markdown body;
/// host-local paths inside `source` are redacted for Mobile clients).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub scope: SkillScope,
    pub source: SkillSource,
    /// Optional capability pack / series identifier (e.g. `mattpocock-skills`, `oh-my-claudecode`,
    /// `codex`, `claude`) used for hierarchical grouping and T3-style `skill:<pack>:<name>` /
    /// `mcp:<pack>:<name>` display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack: Option<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    pub file_count: u32,
    pub editable: bool,
}

impl SkillSummary {
    /// Returns a role-appropriate copy, stripping host filesystem paths for Mobile clients.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut copy = self.clone();
        copy.source = copy.source.for_role(role);
        copy
    }
}

/// Full `SKILL.md` detail payload returned by Desktop-only `skill.read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillDetail {
    pub summary: SkillSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub frontmatter: BTreeMap<String, String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// Compact reference to an invoked Skill attached to `ThreadCreateParams` / `RunStartParams` and
/// persisted in `ThreadEventPayload::MessageUser` for inline Skill pill replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SkillRef {
    pub id: String,
    pub name: String,
}

/// Supported distribution mechanism for an official ACP Registry entry on the Host's OS/arch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AcpDistributionKind {
    Binary,
    Npx,
    Uvx,
    Unsupported,
}

/// Authentication method advertised by an ACP Agent during the `initialize` handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpAuthMethodSummary {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Capabilities advertised by an ACP Agent during the `initialize` probe handshake.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpProbeCapabilities {
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub resume_session: bool,
    #[serde(default)]
    pub mcp_http: bool,
    #[serde(default)]
    pub mcp_sse: bool,
    #[serde(default)]
    pub image_prompt: bool,
}

/// Result of a live ACP `initialize` handshake probe executed on the target Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpProbeResult {
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub capabilities: AcpProbeCapabilities,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth_methods: Vec<AcpAuthMethodSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_tail: Option<String>,
    pub probed_at_ms: i64,
}

/// Single entry from the official ACP Registry enriched with this Host's install status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AcpRegistryEntry {
    /// Opaque digest of the catalog source, target platform and full install
    /// description. Older hosts omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_revision: Option<String>,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    pub distribution_kind: AcpDistributionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(default)]
    pub update_available: bool,
    /// True when the underlying local CLI (e.g. `codex` for `codex-acp`) is detected on `PATH`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub local_cli_detected: bool,
}

/// Real-time host notification stream reduced by `pigcode-client`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum HostEvent {
    ProjectChanged {
        project: ProjectSummary,
        #[serde(default)]
        removed: bool,
    },
    ThreadChanged {
        thread: ThreadSummary,
    },
    ThreadEvent {
        event: ThreadEvent,
    },
    ThreadDelta {
        thread_id: ThreadId,
        run_id: RunId,
        revision: u64,
        kind: DeltaKind,
        delta: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_id: Option<String>,
    },
    ThreadContextUsageUpdated {
        thread_id: ThreadId,
        usage: ThreadContextUsage,
    },
    ThreadRewound {
        thread_id: ThreadId,
        before_seq: u64,
        latest_seq: u64,
    },
    RequestPending {
        request: PendingRequestView,
    },
    RequestResolved {
        request_id: RequestId,
        thread_id: ThreadId,
        run_id: RunId,
        state: RequestActionState,
    },
    CapabilitiesChanged {
        kind: CapabilityChangeKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<ProjectId>,
    },
    BotChanged {
        bot: BotSummary,
        #[serde(default)]
        removed: bool,
    },
    BotTaskChanged {
        task: BotTaskSummary,
    },
    BotItemChanged {
        item: BotItemSummary,
    },
    BotRoutineRunChanged {
        bot_id: BotId,
        run: BotRoutineRunSummary,
    },
    BotEstopChanged {
        estop: BotEstopStatus,
    },
    BotLearningChanged {
        proposal: crate::bots::BotLearningProposal,
    },
    BotConnectorChanged {
        connector: crate::bots::BotConnectorSummary,
        #[serde(default)]
        removed: bool,
    },
    BotConnectorPairingChanged {
        request: crate::bots::BotConnectorPairingSummary,
    },
    BotChannelChanged {
        channel: crate::bots::BotChannelSummary,
        #[serde(default)]
        removed: bool,
    },
    BotChannelMessageAppended {
        message: crate::bots::BotChannelMessage,
    },
    BotChannelDispatchChanged {
        dispatch: crate::bots::BotChannelDispatch,
    },
    KbChanged {
        kb_id: KbId,
        kind: KbChangeKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kb: Option<KbSummary>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        indexed_notes: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_notes: Option<u64>,
    },
    KbNoteChanged {
        kb_id: KbId,
        note_key: String,
        rel_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        previous_rel_path: Option<String>,
        revision: u64,
        kind: KbNoteChangeKind,
        actor: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_group_id: Option<String>,
    },
    KbSchemaChanged {
        kb_id: KbId,
        kind: KbSchemaChangeKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slug: Option<String>,
        #[serde(default)]
        removed: bool,
    },
}
