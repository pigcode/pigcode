//! Unified domain entities, roles, statuses, and thread events for Pigcode v1.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::rpc::ErrorCode;
use crate::{DESKTOP_MAX_MESSAGE_BYTES, MOBILE_MAX_MESSAGE_BYTES};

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

const fn is_true(v: &bool) -> bool {
    *v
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

/// Desktop-only sanitized Agent launch configuration summary returned on [`AgentInstanceOption`]
/// (never includes plaintext secrets; omitted for [`DeviceRole::Mobile`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfigSummary {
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
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentInstanceOption {
    pub id: String,
    pub agent_id: String,
    pub display_name: String,
    pub available: bool,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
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
/// `http://`/`https://` URLs, slash-commands (`/login`), and ordinary prose.
#[must_use]
pub fn sanitize_host_paths_for_mobile(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // Preserve http:// and https:// URLs verbatim.
        if input[i..].starts_with("https://") || input[i..].starts_with("http://") {
            let start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                let ch = input[i..].chars().next().unwrap();
                if matches!(ch, '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';') {
                    break;
                }
                i += ch.len_utf8();
            }
            out.push_str(&input[start..i]);
            continue;
        }

        let prev_is_boundary = if i == 0 {
            true
        } else {
            let prev = input[..i].chars().next_back().unwrap();
            prev.is_whitespace()
                || matches!(
                    prev,
                    '"' | '\'' | '`' | '(' | '[' | '{' | '=' | ':' | ',' | ';' | '：' | '（'
                )
        };

        if prev_is_boundary {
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
            // 3. Unix absolute path: `/segment/...` or known FS root `/usr`, `/Users`, etc.
            if bytes[i] == b'/' && i + 1 < len {
                let next = bytes[i + 1];
                if next.is_ascii_alphanumeric() || matches!(next, b'.' | b'_' | b'-') {
                    let end = consume_path_token(input, i);
                    let token = &input[i..end];
                    let has_nested_slash = token[1..].contains('/');
                    let known_root = matches!(
                        token.split('/').nth(1),
                        Some(
                            "bin"
                                | "sbin"
                                | "usr"
                                | "opt"
                                | "var"
                                | "tmp"
                                | "etc"
                                | "home"
                                | "root"
                                | "Users"
                                | "Applications"
                                | "Library"
                                | "System"
                                | "Volumes"
                                | "private"
                                | "nix"
                        )
                    );
                    if has_nested_slash || known_root {
                        i = end;
                        out.push_str("[host path]");
                        continue;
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

fn consume_path_token(input: &str, start: usize) -> usize {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = start;
    while i < len {
        let ch = input[i..].chars().next().unwrap();
        if ch.is_whitespace()
            || matches!(
                ch,
                '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | '，' | '。' | '）'
            )
        {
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
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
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
}
