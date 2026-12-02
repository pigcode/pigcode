//! Unified domain entities, roles, statuses, and thread events for Pigcode v1.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rpc::ErrorCode;
use crate::{DESKTOP_MAX_MESSAGE_BYTES, MOBILE_MAX_MESSAGE_BYTES};

/// Maximum number of image attachments permitted on a single user message.
pub const MAX_MESSAGE_ATTACHMENTS: usize = 6;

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
    },
    SubagentCompleted {
        tool_id: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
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

/// Model option offered by a configured agent instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOption {
    pub id: String,
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
}

/// Configured agent instance offered in thread draft options and agent management.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceOption {
    pub id: String,
    pub agent_id: String,
    pub display_name: String,
    pub available: bool,
    #[serde(default)]
    pub models: Vec<AgentModelOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default)]
    pub supported_permission_modes: Vec<PermissionMode>,
    #[serde(default)]
    pub supports_plan_mode: bool,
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
    RequestPending {
        request: PendingRequestView,
    },
    RequestResolved {
        request_id: RequestId,
        thread_id: ThreadId,
        run_id: RunId,
        state: RequestActionState,
    },
}
