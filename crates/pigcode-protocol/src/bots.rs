//! Canonical Pigcode Bots v1 domain models and JSON-RPC payloads.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::domain::{DeviceRole, HostId, ProjectId, RunId, SkillRef, ThreadId, WorktreeId};
use crate::sanitize_host_paths_for_mobile;

macro_rules! id_newtype {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(
            Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(transparent)]
        pub struct $name(pub String);
    };
}

id_newtype!(
    BotId,
    "Strongly-typed persistent Bot identifier (`bot_<uuid>`)."
);

/// A persistent browser profile, private to this Bot within a Host's profile directory.
pub fn bot_browser_profile(bot: &BotId) -> String {
    format!("assistant-{}", bot.0)
}

pub const ASSISTANT_BROWSER_TAB_PREFIX: &str = "workbench-browser-assistant-";

pub fn assistant_browser_tab(thread: &str) -> String {
    format!("{ASSISTANT_BROWSER_TAB_PREFIX}{thread}")
}

pub fn is_assistant_browser_tab_for(thread: &str, tab: &str) -> bool {
    tab.strip_prefix(ASSISTANT_BROWSER_TAB_PREFIX)
        .and_then(|tail| tail.strip_prefix(thread))
        .is_some_and(|tail| tail.is_empty() || tail.starts_with("--"))
}
id_newtype!(
    BotItemId,
    "Strongly-typed Bot Item identifier (`item_<uuid>`)."
);
id_newtype!(
    BotRoutineId,
    "Strongly-typed Bot Routine identifier (`rtn_<uuid>`)."
);
id_newtype!(
    BotRoutineRunId,
    "Strongly-typed Bot Routine execution record identifier (`rrun_<uuid>`)."
);
id_newtype!(
    BotLearningId,
    "Strongly-typed Bot Learning proposal identifier (`lrn_<uuid>`)."
);

/// Workspace filesystem and command permission tier configured per Bot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotPermissionLevel {
    #[default]
    Workspace,
    Ask,
    Full,
}

/// Gate policy for irreversible or externally visible actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotExternalActionPolicy {
    #[default]
    Ask,
    Auto,
}

/// Policy applied when an unattended initiator (Routine / Channel / Handoff) hits an approval gate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotUnattendedPolicy {
    #[default]
    ParkNeedsYou,
    FailClosed,
    Auto,
}

/// Git Worktree isolation mode for Bot code side tasks bound to a Git project.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotCodeWorktreeMode {
    #[default]
    Auto,
    Shared,
}

/// Strategy governing how a Bot updates `MEMORY.md` and topical memory files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotMemoryMode {
    #[default]
    Auto,
    Review,
    Off,
}

/// Classification of a thread row indicating whether it belongs to the user or a Bot context.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotThreadKind {
    #[default]
    User,
    BotHome,
    BotSideTask,
    BotRoutine,
    BotChannel,
}

/// Lifecycle state of a Bot parallel side task thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotTaskState {
    Running,
    Queued,
    Idle,
    Archived,
}

/// Lifecycle state of a structured Bot work item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotItemStatus {
    Planned,
    Working,
    Waiting,
    NeedsYou,
    Done,
    Canceled,
}

/// Scheduling trigger mechanism for a Host-side Bot Routine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotRoutineTriggerKind {
    Cron,
    Interval,
    Once,
    Event,
}

/// Thread allocation strategy when a Bot Routine fires.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotRoutineSessionMode {
    #[default]
    Isolated,
    ReuseSideThread,
    BotHome,
}

/// Behavior when a Routine's scheduled slot passed while the Host was asleep or offline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotRoutineMissedPolicy {
    #[default]
    Skip,
    RunOnceWithinGrace,
}

/// Outcome of a single scheduled Routine execution slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotRoutineRunStatus {
    SkippedPrecheck,
    SkippedQuota,
    SkippedEstop,
    Running,
    QuietOk,
    Notified,
    Failed,
}

/// Provenance actor that initiated a Bot run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum InitiatorKind {
    #[default]
    Person,
    Routine,
    Channel,
    Handoff,
    System,
}

/// Visual avatar and chat bubble tint metadata for a Bot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotAvatarConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyph: Option<String>,
    /// Optional hex color (`#RRGGBB`) tinting this Bot's chat bubbles in IM view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_color_hex: Option<String>,
}

/// Fallback agent/model candidate tried when a Bot's primary instance hits quota limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotBackupModel {
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

/// Per-Bot third-party MCP server & tool allow/deny grants enforced by Host `BotToolRelay`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotToolGrants {
    /// Optional server allowlist (server ID or display name glob patterns). Empty means all bound
    /// servers are allowed unless listed in `denied_servers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_servers: Vec<String>,
    /// Server denylist (server ID or display name glob patterns). Always takes precedence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_servers: Vec<String>,
    /// Optional tool allowlist (`server:tool`, `server__tool`, or bare `tool` glob patterns).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_tools: Vec<String>,
    /// Tool denylist (`server:tool`, `server__tool`, or bare `tool` glob patterns). Always takes
    /// precedence over `allowed_tools`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub denied_tools: Vec<String>,
}

impl BotToolGrants {
    /// Returns `true` when no server or tool grant restrictions are configured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.allowed_servers.is_empty()
            && self.denied_servers.is_empty()
            && self.allowed_tools.is_empty()
            && self.denied_tools.is_empty()
    }
}

const fn default_true() -> bool {
    true
}

const fn default_desktop_suppress_secs() -> u64 {
    30
}

const fn default_mobile_cascade_secs() -> u64 {
    60
}

fn default_utc() -> String {
    "UTC".to_owned()
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

/// Per-Bot notification and Desktop-suppression cascade settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotNotifyPolicy {
    #[serde(default = "default_true")]
    pub needs_you: bool,
    #[serde(default = "default_true")]
    pub failures: bool,
    #[serde(default)]
    pub task_complete: bool,
    #[serde(default = "default_desktop_suppress_secs")]
    pub desktop_suppress_secs: u64,
    #[serde(default = "default_mobile_cascade_secs")]
    pub mobile_cascade_secs: u64,
}

impl Default for BotNotifyPolicy {
    fn default() -> Self {
        Self {
            needs_you: true,
            failures: true,
            task_complete: false,
            desktop_suppress_secs: default_desktop_suppress_secs(),
            mobile_cascade_secs: default_mobile_cascade_secs(),
        }
    }
}

/// Structured decision prompt attached to a `NeedsYou` Bot Item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemQuestion {
    pub prompt: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_index: Option<u32>,
    #[serde(default = "default_true")]
    pub allow_free_text: bool,
}

/// Lightweight Bot summary used in fleet lists and change notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSummary {
    pub id: BotId,
    pub host_id: HostId,
    pub slug: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub avatar: BotAvatarConfig,
    pub default_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_thread_id: Option<ThreadId>,
    pub permission_level: BotPermissionLevel,
    pub paused: bool,
    pub needs_you_count: u32,
    pub active_task_count: u32,
    pub main_unread: bool,
    pub side_unread_dot: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_preview: Option<String>,
    pub updated_at: String,
}

/// Full Bot configuration detail returned by `bot.get`, `bot.create`, and `bot.update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDetail {
    pub summary: BotSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub backup_models: Vec<BotBackupModel>,
    #[serde(default)]
    pub linked_project_ids: Vec<ProjectId>,
    #[serde(default)]
    pub excluded_folders: Vec<String>,
    pub external_action_policy: BotExternalActionPolicy,
    pub unattended_policy: BotUnattendedPolicy,
    pub code_task_worktree_mode: BotCodeWorktreeMode,
    pub max_concurrent_tasks: u32,
    pub memory_mode: BotMemoryMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_grants: Option<BotToolGrants>,
    pub notify_policy: BotNotifyPolicy,
    pub created_at: String,
}

impl BotDetail {
    /// Returns a role-appropriate copy, clearing host-local `excluded_folders` paths and
    /// desktop-managed `tool_grants` for Mobile clients.
    #[must_use]
    pub fn for_role(mut self, role: DeviceRole) -> Self {
        if role == DeviceRole::Mobile {
            self.excluded_folders.clear();
            self.tool_grants = None;
        }
        self
    }
}

/// Summary of a Bot parallel side task thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskSummary {
    pub thread_id: ThreadId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub title: String,
    pub state: BotTaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_id: Option<WorktreeId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine_id: Option<BotRoutineId>,
    /// `true` when this archived entry originated as a rotated Bot main conversation topic
    /// (`bot.topic.new`) rather than a parallel side task.
    #[serde(default)]
    pub is_archived_topic: bool,
    /// A prompt has been accepted or a message exists in this topic. Older hosts listed histories without this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_conversation: Option<bool>,
    pub unread: bool,
    pub updated_at: String,
}

impl BotTaskSummary {
    /// Legacy hosts emitted the same idle task summary for a reserved tab and a real conversation.
    pub fn needs_history_probe(&self) -> bool {
        self.has_conversation.is_none()
            && self.state == BotTaskState::Idle
            && self.project_id.is_none()
            && self.worktree_id.is_none()
            && self.routine_id.is_none()
            && !self.is_archived_topic
    }
}

/// Summary of a tracked Bot work item or `NeedsYou` decision card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemSummary {
    pub id: BotItemId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub number: u32,
    pub title: String,
    pub description: String,
    pub status: BotItemStatus,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<BotItemQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<String>,
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
}

/// Summary of a Host-scheduled Bot Routine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineSummary {
    pub id: BotRoutineId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub name: String,
    pub enabled: bool,
    pub trigger_kind: BotRoutineTriggerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck_cmd: Option<String>,
    pub session_mode: BotRoutineSessionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended_override: Option<BotUnattendedPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub skill_refs: Vec<SkillRef>,
    pub missed_run_policy: BotRoutineMissedPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_hold_until: Option<String>,
    pub consecutive_failures: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_paused_reason: Option<String>,
    pub updated_at: String,
}

impl BotRoutineSummary {
    /// Returns a role-appropriate copy, redacting host-local `precheck_cmd` for Mobile clients.
    #[must_use]
    pub fn for_role(mut self, role: DeviceRole) -> Self {
        if role == DeviceRole::Mobile {
            self.precheck_cmd = None;
        }
        self
    }
}

/// Execution history record for a single scheduled Routine slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineRunSummary {
    pub id: BotRoutineRunId,
    pub routine_id: BotRoutineId,
    pub scheduled_instant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub status: BotRoutineRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

/// Global fail-safe Emergency Stop (`ESTOP`) state on a Host.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotEstopStatus {
    pub engaged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

// ---------------------------------------------------------------------------
// RPC Params & Results
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotListParams {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotListResult {
    pub bots: Vec<BotSummary>,
    pub estop: BotEstopStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotGetParams {
    pub bot_id: BotId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotGetResult {
    pub bot: BotDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotCreateParams {
    /// A client-generated UUID reused when retrying the same creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub avatar: BotAvatarConfig,
    pub default_agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    #[serde(default)]
    pub permission_level: BotPermissionLevel,
    #[serde(default)]
    pub linked_project_ids: Vec<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotCreateResult {
    pub bot: BotDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotUpdateParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<BotAvatarConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_id: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_instance_id: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_model_id: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "deserialize_double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub default_effort: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_models: Option<Vec<BotBackupModel>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_project_ids: Option<Vec<ProjectId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_folders: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_level: Option<BotPermissionLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_action_policy: Option<BotExternalActionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended_policy: Option<BotUnattendedPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_task_worktree_mode: Option<BotCodeWorktreeMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent_tasks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mode: Option<BotMemoryMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_grants: Option<BotToolGrants>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_policy: Option<BotNotifyPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotUpdateResult {
    pub bot: BotDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDeleteParams {
    pub bot_id: BotId,
    #[serde(default)]
    pub purge_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDocReadParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDocReadResult {
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDocWriteParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotDocWriteResult {
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskListParams {
    pub bot_id: BotId,
    #[serde(default)]
    pub include_archived: bool,
    /// Empty topics known to the requesting desktop through its own tabs or drafts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_thread_ids: Vec<ThreadId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskListResult {
    pub tasks: Vec<BotTaskSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskCreateParams {
    pub bot_id: BotId,
    pub title: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_worktree: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskCreateResult {
    pub task: BotTaskSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskArchiveParams {
    pub bot_id: BotId,
    pub thread_id: ThreadId,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskArchiveResult {
    pub task: BotTaskSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskRenameParams {
    pub bot_id: BotId,
    pub thread_id: ThreadId,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotWorkspaceParams {
    pub bot_id: BotId,
    pub thread_id: ThreadId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotWorkspaceResult {
    pub home_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_dir: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    #[serde(default)]
    pub only_needs_you: bool,
    #[serde(default)]
    pub include_closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemListResult {
    pub items: Vec<BotItemSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemAnswerParams {
    pub item_id: BotItemId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_option_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemAnswerResult {
    pub item: BotItemSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemSnoozeParams {
    pub item_id: BotItemId,
    pub snooze_minutes: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemSnoozeResult {
    pub item: BotItemSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineListParams {
    pub bot_id: BotId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineListResult {
    pub routines: Vec<BotRoutineSummary>,
    pub recent_runs: Vec<BotRoutineRunSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineUpsertParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<BotRoutineId>,
    pub bot_id: BotId,
    pub name: String,
    pub enabled: bool,
    pub trigger_kind: BotRoutineTriggerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule_spec: Option<String>,
    #[serde(default = "default_utc")]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precheck_cmd: Option<String>,
    #[serde(default)]
    pub session_mode: BotRoutineSessionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended_override: Option<BotUnattendedPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub skill_refs: Vec<SkillRef>,
    #[serde(default)]
    pub missed_run_policy: BotRoutineMissedPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineUpsertResult {
    pub routine: BotRoutineSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineToggleParams {
    pub routine_id: BotRoutineId,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineToggleResult {
    pub routine: BotRoutineSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineIdParams {
    pub routine_id: BotRoutineId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineRunNowResult {
    pub run: BotRoutineRunSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotEstopSetParams {
    pub engaged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostDesktopActivityParams {
    pub idle_secs: u64,
    pub window_focused: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostDesktopActivityResult {
    pub recorded: bool,
}

// ---------------------------------------------------------------------------
// Real-Time Notification Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChangedParams {
    pub bot: BotSummary,
    #[serde(default)]
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTaskChangedParams {
    pub task: BotTaskSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotItemChangedParams {
    pub item: BotItemSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotRoutineRunChangedParams {
    pub bot_id: BotId,
    pub run: BotRoutineRunSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotEstopChangedParams {
    pub estop: BotEstopStatus,
}

// ---------------------------------------------------------------------------
// Pillar 1: Auto-Learning, Memory Review & Skill Distillation
// ---------------------------------------------------------------------------

/// Classification of a proposed Bot learning change (memory edit or distilled `SKILL.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotLearningKind {
    MemoryAdd,
    MemoryReplace,
    MemoryRemove,
    SkillCreate,
    SkillUpdate,
}

/// Review status of a [`BotLearningProposal`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotLearningStatus {
    #[default]
    Pending,
    Approved,
    Rejected,
}

/// Structured learning proposal generated by `bot_memory_propose` or `bot.learning.review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningProposal {
    pub id: BotLearningId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub kind: BotLearningKind,
    pub status: BotLearningStatus,
    pub title: String,
    pub target_doc: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_text: Option<String>,
    pub proposed_text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skill_description: Option<String>,
    pub fact_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
}

/// Learned Bot-scoped `SKILL.md` stored under `<bot_home>/skills/<slug>/SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillSummary {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub revision: u32,
    pub instructions: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningListParams {
    pub bot_id: BotId,
    #[serde(default)]
    pub include_decided: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningListResult {
    pub proposals: Vec<BotLearningProposal>,
    pub forgotten_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reviewed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningReviewParams {
    pub bot_id: BotId,
    #[serde(default = "default_true")]
    pub include_skills: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningReviewResult {
    pub created_proposals: Vec<BotLearningProposal>,
    pub scanned_events: u32,
    pub skipped_by_readd_guard: u32,
    pub last_reviewed_at: String,
}

impl BotLearningProposal {
    /// Projects this proposal for `role`, redacting host filesystem paths on `DeviceRole::Mobile`.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.title = sanitize_host_paths_for_mobile(&out.title);
            out.summary = sanitize_host_paths_for_mobile(&out.summary);
            out.old_text = out.old_text.as_deref().map(sanitize_host_paths_for_mobile);
            out.proposed_text = sanitize_host_paths_for_mobile(&out.proposed_text);
            out.skill_description = out
                .skill_description
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
            out.decision_note = out
                .decision_note
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningDecideParams {
    pub bot_id: BotId,
    pub proposal_id: BotLearningId,
    pub approve: bool,
    /// When `approve == false`, records the fact fingerprint in the Re-add Guard so future
    /// reviews never silently re-propose the rejected memory.
    #[serde(default = "default_true")]
    pub record_readd_guard: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningDecideResult {
    pub proposal: BotLearningProposal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningClearGuardsParams {
    pub bot_id: BotId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningClearGuardsResult {
    pub cleared_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillListParams {
    pub bot_id: BotId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillListResult {
    pub skills: Vec<BotSkillSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillDeleteParams {
    pub bot_id: BotId,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotSkillDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotLearningChangedParams {
    pub proposal: BotLearningProposal,
}

// ---------------------------------------------------------------------------
// Pillar 2: External IM & Webhook Connectors (`bot.connector.*`)
// ---------------------------------------------------------------------------

/// Unique identifier for a Bot external connector (`conn_<uuid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BotConnectorId(pub String);

/// Unique identifier for a persisted connector event ledger entry (`cev_<uuid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BotConnectorEventId(pub String);

/// Supported external connector & IM channel types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorKind {
    Webhook,
    Telegram,
    Feishu,
    Slack,
    Discord,
    McpChannel,
}

/// Inbound/outbound transport strategy for an external connector.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorTransport {
    /// Outbound long-lived connection (Telegram `getUpdates`, Feishu official WS, Slack Socket
    /// Mode WSS, Discord Gateway WSS) — requires zero public IP or reverse proxy.
    #[default]
    Outbound,
    /// Inbound HTTP webhook callback (`POST /webhooks/<route_token>`).
    Webhook,
    /// Out-of-process MCP Push Channel plugin (`capabilities.pigcode.channel`).
    McpPlugin,
}

/// Live runtime connection status of an outbound or MCP-plugin connector driver.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorConnectionState {
    #[default]
    Idle,
    Connecting,
    Connected,
    Error,
    Stopped,
}

/// Status of an 8-digit DM pairing challenge generated when an unknown sender messages a Bot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorPairingStatus {
    Pending,
    Approved,
    Rejected,
    Expired,
}

/// Direction of a connector event recorded in `bot_connector_events`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorDirection {
    Inbound,
    Outbound,
}

/// Disposition status of an inbound or outbound connector event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotConnectorEventStatus {
    Accepted,
    RejectedSignature,
    RejectedSender,
    SkippedDuplicate,
    SkippedPaused,
    SkippedEstop,
    ParkedNeedsYou,
    Delivered,
    Failed,
}

/// Non-secret summary of a Bot external connector.
///
/// Signing secrets and bot tokens are sealed at rest with `MasterKey` AES-256-GCM and NEVER
/// serialized on wire responses; Mobile redaction additionally scrubs `route_token` and
/// `inbound_url`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorSummary {
    pub id: BotConnectorId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub kind: BotConnectorKind,
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub transport: BotConnectorTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_target: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_senders: Vec<String>,
    #[serde(default = "default_true")]
    pub group_mention_only: bool,
    #[serde(default)]
    pub has_signing_secret: bool,
    #[serde(default)]
    pub has_bot_token: bool,
    #[serde(default)]
    pub has_app_secret: bool,
    #[serde(default)]
    pub has_app_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_args: Vec<String>,
    #[serde(default)]
    pub auto_reply: bool,
    #[serde(default)]
    pub connection_state: BotConnectorConnectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_error: Option<String>,
    #[serde(default)]
    pub pending_pairing_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl BotConnectorSummary {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.route_token = None;
            out.inbound_url = None;
            out.outbound_url_preview = None;
            out.app_id = None;
            out.mcp_command = None;
            out.mcp_args.clear();
            out.connection_error = out
                .connection_error
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
            out.last_error = out
                .last_error
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
        }
        out
    }
}

/// Recorded inbound or outbound connector delivery/webhook event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorEventSummary {
    pub id: BotConnectorEventId,
    pub connector_id: BotConnectorId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub direction: BotConnectorDirection,
    pub status: BotConnectorEventStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_label: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorListParams {
    pub bot_id: BotId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorListResult {
    pub connectors: Vec<BotConnectorSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook_base_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorUpsertParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<BotConnectorId>,
    pub kind: BotConnectorKind,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<BotConnectorTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outbound_url: Option<String>,
    #[serde(default)]
    pub clear_outbound_url: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_token: Option<String>,
    #[serde(default)]
    pub clear_app_secret: bool,
    #[serde(default)]
    pub clear_app_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_target: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_senders: Vec<String>,
    #[serde(default = "default_true")]
    pub group_mention_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_token: Option<String>,
    #[serde(default)]
    pub clear_signing_secret: bool,
    #[serde(default)]
    pub clear_bot_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_args: Vec<String>,
    #[serde(default = "default_true")]
    pub auto_reply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorUpsertResult {
    pub connector: BotConnectorSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorDeleteParams {
    pub bot_id: BotId,
    pub connector_id: BotConnectorId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorTestParams {
    pub bot_id: BotId,
    pub connector_id: BotConnectorId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorTestResult {
    pub ok: bool,
    pub status: BotConnectorEventStatus,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<BotConnectorEventSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorEventsParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<BotConnectorId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorEventsResult {
    pub events: Vec<BotConnectorEventSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorDispatchInboundParams {
    pub route_token: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
    pub raw_body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorDispatchInboundResult {
    pub status: BotConnectorEventStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<BotConnectorEventSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorChangedParams {
    pub connector: BotConnectorSummary,
    #[serde(default)]
    pub removed: bool,
}

/// Pending or resolved 8-digit DM pairing request generated for an unknown external IM sender.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingSummary {
    pub code: String,
    pub connector_id: BotConnectorId,
    pub bot_id: BotId,
    pub host_id: HostId,
    pub kind: BotConnectorKind,
    pub connector_name: String,
    pub sender_id: String,
    pub sender_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
    pub status: BotConnectorPairingStatus,
    pub expires_at: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

impl BotConnectorPairingSummary {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.connector_name = sanitize_host_paths_for_mobile(&out.connector_name);
            out.sender_label = sanitize_host_paths_for_mobile(&out.sender_label);
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector_id: Option<BotConnectorId>,
    #[serde(default = "default_true")]
    pub only_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingListResult {
    pub requests: Vec<BotConnectorPairingSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingResolveParams {
    pub code: String,
    pub approve: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingResolveResult {
    pub request: BotConnectorPairingSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotConnectorPairingChangedParams {
    pub request: BotConnectorPairingSummary,
}

// ---------------------------------------------------------------------------
// Pillar 3: Multi-Bot Group Channels (`bot.channel.*`)
// ---------------------------------------------------------------------------

/// Unique identifier for a multi-Bot collaboration group channel (`chn_<uuid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BotChannelId(pub String);

/// Unique identifier for a message posted in a multi-Bot group channel (`cmsg_<uuid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct BotChannelMessageId(pub String);

/// Author role of a multi-Bot group channel message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotChannelAuthorKind {
    User,
    Bot,
    System,
}

/// Summary & configuration of a multi-Bot group chat channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelSummary {
    pub id: BotChannelId,
    pub host_id: HostId,
    pub name: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub member_bot_ids: Vec<BotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_bot_id: Option<BotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<String>,
    #[serde(default)]
    pub message_count: u32,
    /// This group has a retryable dispatch or a participant run waiting for a response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_attention: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

/// Durable lifecycle status of a single Bot dispatch triggered by a group channel message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum BotChannelDispatchStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Skipped,
    Interrupted,
}

impl BotChannelDispatchStatus {
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Skipped | Self::Interrupted
        )
    }

    #[must_use]
    pub const fn can_retry(self) -> bool {
        matches!(self, Self::Failed | Self::Skipped | Self::Interrupted)
    }
}

/// Durable per-message, per-Bot dispatch status record inside a multi-Bot group channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelDispatch {
    pub id: String,
    pub channel_id: BotChannelId,
    pub host_id: HostId,
    pub source_message_id: BotChannelMessageId,
    pub bot_id: BotId,
    pub bot_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_message_id: Option<BotChannelMessageId>,
    pub status: BotChannelDispatchStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Monotonic dispatch attempt counter (1 for the initial dispatch, incremented atomically on
    /// every accepted retry) used for compare-and-swap retry deduplication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    pub created_at: String,
    pub updated_at: String,
}

impl BotChannelDispatch {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.bot_name = sanitize_host_paths_for_mobile(&out.bot_name);
            out.reason = out.reason.as_deref().map(sanitize_host_paths_for_mobile);
        }
        out
    }
}

/// Single persisted message inside a multi-Bot group chat channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelMessage {
    pub id: BotChannelMessageId,
    pub channel_id: BotChannelId,
    pub host_id: HostId,
    pub author_kind: BotChannelAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_bot_id: Option<BotId>,
    pub author_name: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentioned_bot_ids: Vec<BotId>,
    #[serde(default)]
    pub handoff_depth: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatches: Vec<BotChannelDispatch>,
    /// Monotonic Host-assigned storage sequence (`rowid`) preserving exact insertion order even
    /// when multiple messages share the same millisecond timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    pub created_at: String,
}

impl BotChannelSummary {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.name = sanitize_host_paths_for_mobile(&out.name);
            out.topic = sanitize_host_paths_for_mobile(&out.topic);
            out.last_message_preview = out
                .last_message_preview
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
        }
        out
    }
}

impl BotChannelMessage {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.author_name = sanitize_host_paths_for_mobile(&out.author_name);
            out.text = sanitize_host_paths_for_mobile(&out.text);
            out.dispatches = out.dispatches.iter().map(|d| d.for_role(role)).collect();
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelListParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelListResult {
    pub channels: Vec<BotChannelSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelCreateParams {
    pub name: String,
    #[serde(default)]
    pub topic: String,
    #[serde(default)]
    pub member_bot_ids: Vec<BotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_bot_id: Option<BotId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelCreateResult {
    pub channel: BotChannelSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelUpdateParams {
    pub channel_id: BotChannelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_bot_ids: Option<Vec<BotId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_bot_id: Option<BotId>,
    #[serde(default)]
    pub clear_default_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelUpdateResult {
    pub channel: BotChannelSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelDeleteParams {
    pub channel_id: BotChannelId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelDeleteResult {
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelMessagesParams {
    pub channel_id: BotChannelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_message_id: Option<BotChannelMessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelMessagesResult {
    pub messages: Vec<BotChannelMessage>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_message_id: Option<BotChannelMessageId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelSendParams {
    pub channel_id: BotChannelId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explicit_mention_bot_ids: Vec<BotId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelSendResult {
    pub message: BotChannelMessage,
    #[serde(default)]
    pub dispatched_bot_ids: Vec<BotId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dispatches: Vec<BotChannelDispatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelRetryParams {
    pub channel_id: BotChannelId,
    pub message_id: BotChannelMessageId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_id: Option<BotId>,
    /// Optional expected dispatch attempt version observed by the caller before clicking Retry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_attempt: Option<u64>,
    /// Optional expected previous `runId` observed by the caller on the failed dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_run_id: Option<RunId>,
    /// Optional expected `updatedAt` timestamp observed by the caller on the failed dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelRetryResult {
    pub dispatches: Vec<BotChannelDispatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelChangedParams {
    pub channel: BotChannelSummary,
    #[serde(default)]
    pub removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelMessageAppendedParams {
    pub message: BotChannelMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotChannelDispatchChangedParams {
    pub dispatch: BotChannelDispatch,
}

/// Opens a side topic of an assistant with a permanent main conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTopicNewParams {
    pub bot_id: BotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// Result of `bot.topic.new`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BotTopicNewResult {
    pub bot: BotSummary,
    pub home_thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<BotTaskSummary>,
    /// Archived main threads reported by older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_topic: Option<BotTaskSummary>,
}

impl BotTopicNewResult {
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut out = self.clone();
        if role == DeviceRole::Mobile {
            out.bot.description = sanitize_host_paths_for_mobile(&out.bot.description);
            out.bot.last_preview = out
                .bot
                .last_preview
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
            for topic in out.topic.iter_mut().chain(out.archived_topic.iter_mut()) {
                topic.title = sanitize_host_paths_for_mobile(&topic.title);
                topic.hold_reason = topic
                    .hold_reason
                    .as_deref()
                    .map(sanitize_host_paths_for_mobile);
            }
        }
        out
    }
}
