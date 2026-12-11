//! Bot-specific Desktop Rune UI state and form draft structs (extracted from `state.rs` to keep
//! shared desktop state slim and minimize cross-branch merge surface).

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use pigcode_protocol::{
    AgentAuthState, AgentInstanceOption, BotChannelId, BotChannelMessageId, BotConnectorId,
    BotConnectorKind, BotConnectorTransport, BotId, BotItemId, BotLearningId, BotPermissionLevel,
    BotRoutineId, BotRoutineMissedPolicy, BotRoutineSessionMode, BotRoutineTriggerKind,
    BotUnattendedPolicy, HostId, ProjectId, SkillRef, SkillSummary, ThreadId,
};
use rune::TextEdit;
use serde::{Deserialize, Serialize};

use crate::state::{BOT_AVATAR_COLORS, RunningSendMode};

/// Filter tabs at the top of the left Bot list (`全部 | 未读 | 待处理`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotListFilter {
    #[default]
    All,
    Unread,
    NeedsYou,
}

/// In-place drill-down page inside the collapsible right Bot Settings Drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotDrawerPage {
    #[default]
    Root,
    BackupModels,
    Soul,
    Memory,
    Skills,
    Connectors,
    Routines,
    Items,
    Permissions,
    Policies,
    Advanced,
}

/// Active quote-reply reference stacked above the Bot chat composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotReplyQuote {
    pub message_key: String,
    pub author_name: String,
    pub preview: String,
}

/// Pinned message entry surfaced in the Bot thread's pinned bar (persisted in `DesktopUiPrefs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotPinnedMessage {
    pub message_key: String,
    pub author_name: String,
    pub preview: String,
}

/// Model and reasoning effort for a desktop conversation's next turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotChatModel {
    pub instance_id: String,
    pub model_id: Option<String>,
    pub effort: Option<String>,
}

/// Complete per-thread Bot chat draft isolated by `(HostId, BotId, ThreadId)` so switching
/// between Main, Side Threads, or different Bots never leaks or destroys unsent content.
#[derive(Debug, Clone, Default)]
pub struct BotThreadDraft {
    pub text: String,
    pub reply_quote: Option<BotReplyQuote>,
    pub skills: Vec<SkillRef>,
    pub images: Vec<crate::composer::ComposerImageDraft>,
    /// The failed submission that automatically filled this draft, if any.
    pub restored_failed_send_id: Option<u64>,
}

impl BotThreadDraft {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
            && self.reply_quote.is_none()
            && self.skills.is_empty()
            && self.images.is_empty()
    }

    pub fn matches_failed_send(&self, snapshot: &BotPendingSendSnapshot) -> bool {
        self.restored_failed_send_id == Some(snapshot.send_id)
            && self.text == snapshot.raw_text
            && self.reply_quote == snapshot.reply_quote
            && self.skills == snapshot.skills
            && self.images == snapshot.images
    }
}

/// Complete snapshot of an in-flight or failed Bot message send so offline/upload/RPC failures can
/// restore text + images + quote + skills without clobbering new user drafts or leaking across threads.
#[derive(Debug, Clone)]
pub struct BotPendingSendSnapshot {
    pub send_id: u64,
    pub host_id: HostId,
    pub bot_id: BotId,
    pub thread_id: ThreadId,
    pub raw_text: String,
    pub reply_quote: Option<BotReplyQuote>,
    pub skills: Vec<SkillRef>,
    pub images: Vec<crate::composer::ComposerImageDraft>,
    pub error: Option<String>,
}

/// Message queued while a Bot thread is actively running (`RunningSendMode::Queue` / `Steer`).
#[derive(Debug, Clone)]
pub struct BotQueuedMessage {
    pub host_id: HostId,
    pub bot_id: BotId,
    pub text: String,
    pub skill_refs: Vec<SkillRef>,
    pub images: Vec<crate::composer::ComposerImageDraft>,
}

/// Visual schedule mode for OpenBot-style Routine schedule picker (`BotDrawerPage::Routines`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotRoutineSchedulePreset {
    #[default]
    Interval,
    Daily,
    Weekdays,
    Weekly,
    CustomCron,
    Once,
}

/// Quote-preserving shell argument splitter for MCP channel plugin args (handles single/double
/// quotes and backslash escapes so paths containing spaces stay intact).
#[must_use]
pub fn split_shell_args(raw: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;
    let mut started = false;

    for ch in raw.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            started = true;
            continue;
        }
        if ch == '\\' && !in_single {
            escape = true;
            started = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            started = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            started = true;
            continue;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if started {
                args.push(std::mem::take(&mut cur));
                started = false;
            }
            continue;
        }
        cur.push(ch);
        started = true;
    }
    if started {
        args.push(cur);
    }
    args
}

/// Formats shell argument tokens back into a single editable line, quoting tokens containing
/// whitespace or quotes so round-tripping through [`split_shell_args`] is lossless.
#[must_use]
pub fn format_shell_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty()
                || arg
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
            {
                let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{escaped}\"")
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Inline form state inside `BotDrawerPage::Connectors` for creating or editing a connector.
#[derive(Debug, Clone)]
pub struct BotConnectorDraft {
    pub open: bool,
    pub editing_id: Option<BotConnectorId>,
    pub kind: BotConnectorKind,
    pub transport: BotConnectorTransport,
    pub name_edit: TextEdit,
    pub outbound_url_edit: TextEdit,
    pub app_id_edit: TextEdit,
    pub app_secret_edit: TextEdit,
    pub app_token_edit: TextEdit,
    pub chat_target_edit: TextEdit,
    pub allowed_senders_edit: TextEdit,
    pub group_mention_only: bool,
    pub signing_secret_edit: TextEdit,
    pub bot_token_edit: TextEdit,
    pub mcp_command_edit: TextEdit,
    pub mcp_args_edit: TextEdit,
    pub clear_outbound_url: bool,
    pub clear_signing_secret: bool,
    pub clear_bot_token: bool,
    pub clear_app_secret: bool,
    pub clear_app_token: bool,
    pub existing_has_outbound_url: bool,
    pub existing_has_signing_secret: bool,
    pub existing_has_bot_token: bool,
    pub existing_has_app_secret: bool,
    pub existing_has_app_token: bool,
    /// Original persisted kind & secret presence captured when opening an in-place edit so
    /// switching `kind` or `transport` always emits explicit `clear_*` flags for orphaned secrets.
    pub original_kind: Option<BotConnectorKind>,
    pub original_has_outbound_url: bool,
    pub original_has_signing_secret: bool,
    pub original_has_bot_token: bool,
    pub original_has_app_secret: bool,
    pub original_has_app_token: bool,
    pub auto_reply: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

impl BotConnectorDraft {
    #[must_use]
    pub const fn default_transport_for_kind(kind: BotConnectorKind) -> BotConnectorTransport {
        match kind {
            BotConnectorKind::Webhook => BotConnectorTransport::Webhook,
            BotConnectorKind::McpChannel => BotConnectorTransport::McpPlugin,
            BotConnectorKind::Telegram
            | BotConnectorKind::Feishu
            | BotConnectorKind::Slack
            | BotConnectorKind::Discord => BotConnectorTransport::Outbound,
        }
    }

    /// Switches connector `kind`, updates `transport` to its default, and clears fields that do
    /// not belong to the newly chosen kind so stale hidden inputs never poison validation or save.
    pub fn set_kind(&mut self, kind: BotConnectorKind) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.transport = Self::default_transport_for_kind(kind);
        self.error = None;
        self.outbound_url_edit.replace_text("");
        self.app_id_edit.replace_text("");
        self.app_secret_edit.replace_text("");
        self.app_token_edit.replace_text("");
        self.signing_secret_edit.replace_text("");
        self.bot_token_edit.replace_text("");
        self.mcp_command_edit.replace_text("");
        self.mcp_args_edit.replace_text("");
        self.clear_outbound_url = false;
        self.clear_signing_secret = false;
        self.clear_bot_token = false;
        self.clear_app_secret = false;
        self.clear_app_token = false;
        self.existing_has_outbound_url = false;
        self.existing_has_signing_secret = false;
        self.existing_has_bot_token = false;
        self.existing_has_app_secret = false;
        self.existing_has_app_token = false;
    }

    /// Switches connector `transport` (`Outbound` <-> `Webhook`) and clears transport-exclusive
    /// hidden fields so leftover webhook URLs or socket tokens do not cause hidden validation errors.
    pub fn set_transport(&mut self, transport: BotConnectorTransport) {
        if self.transport == transport {
            return;
        }
        self.transport = transport;
        self.error = None;
        match transport {
            BotConnectorTransport::Outbound => {
                self.outbound_url_edit.replace_text("");
                self.signing_secret_edit.replace_text("");
                self.clear_outbound_url = false;
                self.clear_signing_secret = false;
                self.existing_has_outbound_url = false;
                self.existing_has_signing_secret = false;
            }
            BotConnectorTransport::Webhook => {
                self.app_id_edit.replace_text("");
                self.app_secret_edit.replace_text("");
                self.app_token_edit.replace_text("");
                self.clear_app_secret = false;
                self.clear_app_token = false;
                self.existing_has_app_secret = false;
                self.existing_has_app_token = false;
            }
            BotConnectorTransport::McpPlugin => {
                self.outbound_url_edit.replace_text("");
                self.signing_secret_edit.replace_text("");
                self.bot_token_edit.replace_text("");
                self.app_id_edit.replace_text("");
                self.app_secret_edit.replace_text("");
                self.app_token_edit.replace_text("");
                self.clear_outbound_url = false;
                self.clear_signing_secret = false;
                self.clear_bot_token = false;
                self.clear_app_secret = false;
                self.clear_app_token = false;
                self.existing_has_outbound_url = false;
                self.existing_has_signing_secret = false;
                self.existing_has_bot_token = false;
                self.existing_has_app_secret = false;
                self.existing_has_app_token = false;
            }
        }
    }
}

impl Default for BotConnectorDraft {
    fn default() -> Self {
        Self {
            open: false,
            editing_id: None,
            kind: BotConnectorKind::Feishu,
            transport: BotConnectorTransport::Outbound,
            name_edit: TextEdit::new(""),
            outbound_url_edit: TextEdit::new(""),
            app_id_edit: TextEdit::new(""),
            app_secret_edit: TextEdit::new(""),
            app_token_edit: TextEdit::new(""),
            chat_target_edit: TextEdit::new(""),
            allowed_senders_edit: TextEdit::new(""),
            group_mention_only: true,
            signing_secret_edit: TextEdit::new(""),
            bot_token_edit: TextEdit::new(""),
            mcp_command_edit: TextEdit::new(""),
            mcp_args_edit: TextEdit::new(""),
            clear_outbound_url: false,
            clear_signing_secret: false,
            clear_bot_token: false,
            clear_app_secret: false,
            clear_app_token: false,
            existing_has_outbound_url: false,
            existing_has_signing_secret: false,
            existing_has_bot_token: false,
            existing_has_app_secret: false,
            existing_has_app_token: false,
            original_kind: None,
            original_has_outbound_url: false,
            original_has_signing_secret: false,
            original_has_bot_token: false,
            original_has_app_secret: false,
            original_has_app_token: false,
            auto_reply: true,
            submitting: false,
            error: None,
        }
    }
}

/// Draft form state for the "新建群聊频道" modal.
#[derive(Debug, Clone)]
pub struct BotChannelCreateDraft {
    pub open: bool,
    pub host_id: String,
    pub name_edit: TextEdit,
    pub topic_edit: TextEdit,
    pub member_bot_ids: Vec<BotId>,
    pub default_bot_id: Option<BotId>,
    pub submitting: bool,
    pub error: Option<String>,
}

impl Default for BotChannelCreateDraft {
    fn default() -> Self {
        Self {
            open: false,
            host_id: String::new(),
            name_edit: TextEdit::new(""),
            topic_edit: TextEdit::new(""),
            member_bot_ids: Vec::new(),
            default_bot_id: None,
            submitting: false,
            error: None,
        }
    }
}

/// Filter strip inside the `工作项` drawer sub-page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BotItemFilter {
    #[default]
    All,
    NeedsYou,
    Active,
    Closed,
}

/// Kind of security-widening action gated by the confirmation modal (P1 #23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotPolicyConfirmKind {
    PermissionLevel {
        from: BotPermissionLevel,
        to: BotPermissionLevel,
    },
    ExternalActionAuto,
    UnattendedAuto,
}

/// Pending confirmation dialog payload when widening a Bot's permission tier or auto-approval gates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPermissionConfirm {
    pub host_id: HostId,
    pub bot_id: BotId,
    pub bot_name: String,
    pub kind: BotPolicyConfirmKind,
}

#[derive(Clone, Copy)]
pub(crate) enum BotCreateAgentStatus {
    Ready,
    AuthUnverified,
    NeedsAuth,
    MissingCli,
    Unavailable,
}

impl BotCreateAgentStatus {
    pub(crate) fn from_instance(agent: &AgentInstanceOption) -> Self {
        if !agent.available {
            return if agent
                .config_summary
                .as_ref()
                .is_some_and(|config| config.resolved_binary_path.is_none())
            {
                Self::MissingCli
            } else {
                Self::Unavailable
            };
        }
        match agent.auth_state {
            Some(AgentAuthState::Authenticated | AgentAuthState::Configured) => Self::Ready,
            Some(AgentAuthState::Unauthenticated | AgentAuthState::NeedsReauth) => Self::NeedsAuth,
            Some(AgentAuthState::Unknown) | None => Self::AuthUnverified,
        }
    }

    pub(crate) const fn can_create(self) -> bool {
        matches!(self, Self::Ready | Self::AuthUnverified)
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Ready => "已就绪",
            Self::AuthUnverified => "暂无法验证",
            Self::NeedsAuth => "待认证",
            Self::MissingCli => "未安装",
            Self::Unavailable => "不可用",
        }
    }
}

/// Draft form state for creating an assistant.
#[derive(Debug, Clone)]
pub struct BotCreateDraft {
    pub open: bool,
    pub host_id: String,
    pub name_edit: TextEdit,
    pub desc_edit: TextEdit,
    pub avatar_hex: String,
    pub avatar_emoji: Option<String>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub model_menu_open: bool,
    pub request_id: uuid::Uuid,
    pub submitting: bool,
    pub error: Option<String>,
}

impl Default for BotCreateDraft {
    fn default() -> Self {
        Self {
            open: false,
            host_id: String::new(),
            name_edit: TextEdit::new(""),
            desc_edit: TextEdit::new(""),
            avatar_hex: BOT_AVATAR_COLORS[0].to_owned(),
            avatar_emoji: None,
            instance_id: None,
            model_id: None,
            effort: None,
            model_menu_open: false,
            request_id: uuid::Uuid::new_v4(),
            submitting: false,
            error: None,
        }
    }
}

/// Draft form state for launching a new Bot parallel side thread.
#[derive(Debug, Clone)]
pub struct BotSideTaskDraft {
    pub open: bool,
    pub title_edit: TextEdit,
    pub prompt_edit: TextEdit,
    pub project_id: Option<ProjectId>,
    pub use_worktree: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

impl Default for BotSideTaskDraft {
    fn default() -> Self {
        Self {
            open: false,
            title_edit: TextEdit::new(""),
            prompt_edit: TextEdit::new(""),
            project_id: None,
            use_worktree: true,
            submitting: false,
            error: None,
        }
    }
}

/// Returns the local wall-clock timezone specification accepted by `bots::cron::parse_timezone_offset`
/// (`"UTC"` at zero offset, otherwise fixed offset `±HH:MM` such as `"+08:00"`).
#[must_use]
pub fn default_local_timezone_spec() -> String {
    let offset = *chrono::Local::now().offset();
    if offset.local_minus_utc() == 0 {
        "UTC".to_owned()
    } else {
        offset.to_string()
    }
}

/// Inline form state inside `BotDrawerPage::Routines` for creating or editing a Routine.
#[derive(Debug, Clone)]
pub struct BotRoutineDraft {
    pub open: bool,
    pub editing_id: Option<BotRoutineId>,
    pub enabled: bool,
    pub name_edit: TextEdit,
    pub trigger_kind: BotRoutineTriggerKind,
    pub schedule_preset: BotRoutineSchedulePreset,
    pub interval_minutes: u32,
    pub hour: u8,
    pub minute: u8,
    /// Monday (`0`) through Sunday (`6`) bitmask for weekly schedules.
    pub weekdays: [bool; 7],
    pub schedule_edit: TextEdit,
    pub timezone_edit: TextEdit,
    pub precheck_edit: TextEdit,
    pub session_mode: BotRoutineSessionMode,
    pub target_project_id: Option<ProjectId>,
    pub unattended_override: Option<BotUnattendedPolicy>,
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub skill_refs: Vec<SkillRef>,
    pub missed_run_policy: BotRoutineMissedPolicy,
    pub prompt_edit: TextEdit,
    pub submitting: bool,
    pub error: Option<String>,
}

impl Default for BotRoutineDraft {
    fn default() -> Self {
        Self {
            open: false,
            editing_id: None,
            enabled: true,
            name_edit: TextEdit::new(""),
            trigger_kind: BotRoutineTriggerKind::Interval,
            schedule_preset: BotRoutineSchedulePreset::Interval,
            interval_minutes: 30,
            hour: 9,
            minute: 0,
            weekdays: [true, true, true, true, true, false, false],
            schedule_edit: TextEdit::new("1800"),
            timezone_edit: TextEdit::new(default_local_timezone_spec()),
            precheck_edit: TextEdit::new(""),
            session_mode: BotRoutineSessionMode::Isolated,
            target_project_id: None,
            unattended_override: None,
            agent_id: None,
            instance_id: None,
            model_id: None,
            effort: None,
            skill_refs: Vec::new(),
            missed_run_policy: BotRoutineMissedPolicy::Skip,
            prompt_edit: TextEdit::new(""),
            submitting: false,
            error: None,
        }
    }
}

impl BotRoutineDraft {
    /// Synchronizes `trigger_kind` and `schedule_edit` from the visual preset controls.
    pub fn sync_schedule_from_visual(&mut self) {
        match self.schedule_preset {
            BotRoutineSchedulePreset::Interval => {
                self.trigger_kind = BotRoutineTriggerKind::Interval;
                let mins = self.interval_minutes.max(15);
                let secs = u64::from(mins) * 60;
                self.schedule_edit.replace_text(secs.to_string());
            }
            BotRoutineSchedulePreset::Daily => {
                self.trigger_kind = BotRoutineTriggerKind::Cron;
                self.schedule_edit
                    .replace_text(format!("{} {} * * *", self.minute, self.hour));
            }
            BotRoutineSchedulePreset::Weekdays => {
                self.trigger_kind = BotRoutineTriggerKind::Cron;
                self.schedule_edit
                    .replace_text(format!("{} {} * * 1-5", self.minute, self.hour));
            }
            BotRoutineSchedulePreset::Weekly => {
                self.trigger_kind = BotRoutineTriggerKind::Cron;
                // Cron DOW: 0=Sun, 1=Mon..6=Sat; weekdays[0]=Mon..weekdays[6]=Sun.
                let mut dows = Vec::new();
                for (idx, &on) in self.weekdays.iter().enumerate() {
                    if on {
                        let cron_dow = if idx == 6 { 0 } else { idx + 1 };
                        dows.push(cron_dow.to_string());
                    }
                }
                let dow_field = if dows.is_empty() {
                    "1".to_owned()
                } else {
                    dows.join(",")
                };
                self.schedule_edit
                    .replace_text(format!("{} {} * * {}", self.minute, self.hour, dow_field));
            }
            BotRoutineSchedulePreset::CustomCron => {
                self.trigger_kind = BotRoutineTriggerKind::Cron;
                let cur = self.schedule_edit.text.trim();
                if cur.is_empty()
                    || cur.bytes().all(|b| b.is_ascii_digit())
                    || cur.ends_with('m')
                    || cur.ends_with('h')
                    || cur.ends_with('s')
                {
                    self.schedule_edit.replace_text("0 9 * * 1-5");
                }
            }
            BotRoutineSchedulePreset::Once => {
                self.trigger_kind = BotRoutineTriggerKind::Once;
                if !self.schedule_edit.text.contains('T') {
                    let target = chrono::Local::now() + chrono::Duration::hours(1);
                    self.schedule_edit.replace_text(target.to_rfc3339());
                }
            }
        }
    }
}

/// Parses an interval schedule spec (`"30m"`, `"2h"`, `"900s"`, `"1800"`) into minutes for
/// backfilling [`BotRoutineDraft::interval_minutes`] when editing an existing routine.
#[must_use]
pub fn parse_interval_minutes_spec(spec: &str) -> Option<u32> {
    let trimmed = spec.trim().to_ascii_lowercase();
    if let Some(m) = trimmed.strip_suffix('m') {
        m.trim().parse::<u32>().ok().filter(|&v| v > 0)
    } else if let Some(h) = trimmed.strip_suffix('h') {
        h.trim()
            .parse::<u32>()
            .ok()
            .and_then(|v| v.checked_mul(60))
            .filter(|&v| v > 0)
    } else if let Some(d) = trimmed.strip_suffix('d') {
        d.trim()
            .parse::<u32>()
            .ok()
            .and_then(|v| v.checked_mul(1440))
            .filter(|&v| v > 0)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        s.trim()
            .parse::<u32>()
            .ok()
            .map(|secs| secs.div_ceil(60).max(1))
    } else {
        trimmed
            .parse::<u32>()
            .ok()
            .map(|secs| secs.div_ceil(60).max(1))
    }
}

/// Desktop Rune UI state backing the 3-column `Bots` experience (`PrimaryNav::Bots`).
#[derive(Debug, Clone)]
pub struct BotsUiState {
    pub search_edit: TextEdit,
    pub filter: BotListFilter,
    pub selected_bot: Option<(HostId, BotId)>,
    /// `None` => Main permanent thread (`home_thread_id`); `Some(tid)` => specific side thread.
    pub active_side_thread_id: Option<ThreadId>,
    pub open_topics: HashMap<(HostId, BotId), Vec<ThreadId>>,
    pub topic_models: HashMap<(HostId, BotId, ThreadId), BotChatModel>,
    pub pending_default_models: HashMap<(HostId, BotId), (u64, BotChatModel)>,
    pub create_menu_open: bool,
    pub topic_tabs_menu_open: bool,
    pub header_model_menu_open: bool,
    pub channel_read_at: HashMap<(HostId, BotChannelId), String>,
    pub drawer_page: BotDrawerPage,
    pub item_filter: BotItemFilter,
    pub chat_composer_edit: TextEdit,
    pub edit_bot_key: Option<(HostId, BotId)>,
    pub name_edit: TextEdit,
    pub title_edit: TextEdit,
    pub desc_edit: TextEdit,
    pub identity_dirty: bool,
    pub identity_dirty_since: Option<Instant>,
    pub identity_saving: bool,
    pub identity_save_gen: u64,
    pub identity_saving_gen: Option<u64>,
    pub identity_last_applied_gen: HashMap<(HostId, BotId), u64>,
    /// Monotonic counter assigned to every `BridgeCommand::BotUpdate` (identity and non-identity)
    /// so out-of-order responses can never roll back newer committed store state.
    pub next_bot_update_gen: u64,
    pub bot_update_last_applied_gen: HashMap<(HostId, BotId), u64>,
    pub bot_detail_last_applied_gen: HashMap<(HostId, BotId), u64>,
    pub host_bot_detail_floor_gen: HashMap<HostId, u64>,
    pub create_draft_gen: u64,
    pub side_task_draft_gen: u64,
    pub channel_create_draft_gen: u64,
    pub connector_draft_gen: u64,
    pub routine_draft_gen: u64,
    pub soul_edit: TextEdit,
    pub soul_loaded_for: Option<(HostId, BotId)>,
    pub soul_loading: bool,
    pub soul_load_gen: u64,
    pub soul_saving: bool,
    pub soul_dirty: bool,
    pub soul_save_gen: u64,
    pub soul_saving_gen: Option<u64>,
    pub soul_saved_content: Option<String>,
    pub memory_edit: TextEdit,
    pub memory_loaded_for: Option<(HostId, BotId)>,
    pub memory_loading: bool,
    pub memory_load_gen: u64,
    pub memory_saving: bool,
    pub memory_dirty: bool,
    pub memory_save_gen: u64,
    pub memory_saving_gen: Option<u64>,
    pub memory_saved_content: Option<String>,
    pub item_reply_edits: HashMap<(HostId, BotItemId), TextEdit>,
    pub answering_item_ids: HashSet<(HostId, BotItemId)>,
    pub snooze_menu_item_id: Option<(HostId, BotItemId)>,
    pub next_bot_list_req_gen: u64,
    pub channel_list_gen: HashMap<HostId, u64>,
    pub host_item_list_gen: HashMap<HostId, u64>,
    pub bot_item_list_gen: HashMap<(HostId, BotId), u64>,
    pub item_list_fetch_seqs: std::collections::BTreeMap<u64, (HostId, Option<BotId>, u64)>,
    pub pending_bot_sends: HashMap<u64, BotPendingSendSnapshot>,
    /// Per-thread full composer drafts isolated by `(HostId, BotId, ThreadId)`.
    pub thread_drafts: HashMap<(HostId, BotId, ThreadId), BotThreadDraft>,
    /// Key of the thread currently bound to the live `chat_composer_edit` / images / skills / quote.
    pub active_draft_key: Option<(HostId, BotId, ThreadId)>,
    /// Last persisted Bot chat draft `(key, text)` and debounce timestamp for auto-persisting unsent drafts.
    pub last_persisted_chat_draft: Option<((HostId, BotId, ThreadId), String)>,
    pub chat_draft_dirty_since: Option<Instant>,
    /// Per-submission failed send payloads preserved on their original `(HostId, BotId, ThreadId)`
    /// without ever being clobbered by subsequent messages or overwriting one another.
    pub failed_bot_sends: HashMap<(HostId, BotId, ThreadId), Vec<BotPendingSendSnapshot>>,
    pub pending_question_selected: HashMap<String, Vec<String>>,
    pub pending_question_custom: HashMap<String, TextEdit>,
    pub excluded_folder_edit: TextEdit,
    pub permission_confirm: Option<BotPermissionConfirm>,
    pub delete_confirm_open: bool,
    pub delete_purge_files: bool,
    pub create_draft: BotCreateDraft,
    pub side_task_draft: BotSideTaskDraft,
    pub routine_draft: BotRoutineDraft,
    pub model_menu_open: bool,
    pub backup_model_menu_open: bool,
    pub model_picker_tab: String,
    pub model_picker_search: TextEdit,
    pub avatar_popover_open: bool,
    pub chat_color_popover_open: bool,
    pub chat_stick_bottom: bool,
    /// OpenBot-style IM conversation state (strictly isolated from Home threads).
    pub welcome_dismissed_bots: HashSet<(HostId, BotId)>,
    pub reply_quote: Option<BotReplyQuote>,
    pub reactions: HashMap<(ThreadId, String), Vec<String>>,
    pub pinned_messages: HashMap<(HostId, ThreadId), Vec<BotPinnedMessage>>,
    pub highlighted_message_key: Option<(ThreadId, String)>,
    pub pinned_popover_open: bool,
    pub reaction_picker_key: Option<String>,
    pub message_more_menu_key: Option<String>,
    pub expanded_step_turns: HashSet<String>,
    /// OpenBot-style Bot Composer & Advanced drawer state.
    pub composer_add_menu_open: bool,
    pub composer_skill_picker_open: bool,
    pub composer_skill_search_edit: TextEdit,
    pub composer_context_popover_open: bool,
    pub composer_skills: Vec<SkillRef>,
    pub composer_images: Vec<crate::composer::ComposerImageDraft>,
    pub busy_message_mode: RunningSendMode,
    pub queued_messages: HashMap<(HostId, ThreadId), Vec<BotQueuedMessage>>,
    pub pending_steer_inflight: HashMap<u64, (ThreadId, BotQueuedMessage)>,
    pub pending_steer_after_interrupt: HashMap<(HostId, ThreadId), BotQueuedMessage>,
    pub user_interrupted_threads: HashSet<(HostId, ThreadId)>,
    pub skills_search_edit: TextEdit,
    pub skills_by_host: HashMap<HostId, Vec<SkillSummary>>,
    pub enabled_skill_ids_by_bot: HashMap<(HostId, BotId), HashSet<String>>,
    pub expanded_bot_skill_slugs: HashSet<(HostId, BotId, String)>,
    pub confirm_delete_skill: Option<(HostId, BotId, String)>,
    pub confirm_delete_routine: Option<(HostId, BotId, BotRoutineId, String)>,
    pub clear_history_modal_open: bool,
    pub starting_new_topic: bool,
    /// Pillar 1 Auto-Learning UI busy states (scoped per Host).
    pub learning_reviewing: HashSet<(HostId, BotId)>,
    pub deciding_learning_ids: HashSet<(HostId, BotLearningId)>,
    /// Pillar 2 External Connectors & DM Pairing UI state (scoped per Host).
    pub connector_draft: BotConnectorDraft,
    pub testing_connector_ids: HashSet<(HostId, BotConnectorId)>,
    pub resolving_pairing_codes: HashSet<(HostId, String)>,
    pub confirm_delete_connector: Option<(HostId, BotId, BotConnectorId, String)>,
    /// Pillar 3 Multi-Bot Group Channels UI state.
    pub selected_channel: Option<(HostId, BotChannelId)>,
    pub channel_composer_edit: TextEdit,
    pub channel_explicit_mentions: Vec<BotId>,
    pub channel_drafts: HashMap<(HostId, BotChannelId), (String, Vec<BotId>)>,
    pub active_channel_draft_key: Option<(HostId, BotChannelId)>,
    pub last_persisted_channel_draft: Option<((HostId, BotChannelId), String)>,
    pub channel_draft_dirty_since: Option<Instant>,
    pub channel_stick_bottom: bool,
    pub channel_loading_older: HashSet<(HostId, BotChannelId)>,
    pub channel_retrying: HashSet<(HostId, BotChannelId, BotChannelMessageId)>,
    pub channel_name_edit: TextEdit,
    pub channel_topic_edit: TextEdit,
    pub channel_create_draft: BotChannelCreateDraft,
    pub channel_sending: HashSet<(HostId, BotChannelId)>,
    pub channel_pending_bots: HashMap<(HostId, BotChannelId), Vec<BotId>>,
    pub channel_delete_confirm_open: bool,
    /// Cached `botId` read once from `<local_profile_dir>/schedules.json.migrated` off the render
    /// loop so `view()` never performs synchronous filesystem I/O.
    pub migrated_home_schedule_bot_id: Option<BotId>,
    /// Interactive approval requests whose long payload (>2,000 chars or >24 lines) has been
    /// explicitly expanded by the user before approving (anti-truncation safeguard).
    pub expanded_approval_ids: HashSet<pigcode_protocol::RequestId>,
}

impl Default for BotsUiState {
    fn default() -> Self {
        Self {
            search_edit: TextEdit::new(""),
            filter: BotListFilter::All,
            selected_bot: None,
            active_side_thread_id: None,
            open_topics: HashMap::new(),
            topic_models: HashMap::new(),
            pending_default_models: HashMap::new(),
            create_menu_open: false,
            topic_tabs_menu_open: false,
            header_model_menu_open: false,
            channel_read_at: HashMap::new(),
            drawer_page: BotDrawerPage::Root,
            item_filter: BotItemFilter::All,
            chat_composer_edit: TextEdit::new(""),
            edit_bot_key: None,
            name_edit: TextEdit::new(""),
            title_edit: TextEdit::new(""),
            desc_edit: TextEdit::new(""),
            identity_dirty: false,
            identity_dirty_since: None,
            identity_saving: false,
            identity_save_gen: 0,
            identity_saving_gen: None,
            identity_last_applied_gen: HashMap::new(),
            next_bot_update_gen: 0,
            bot_update_last_applied_gen: HashMap::new(),
            bot_detail_last_applied_gen: HashMap::new(),
            host_bot_detail_floor_gen: HashMap::new(),
            create_draft_gen: 0,
            side_task_draft_gen: 0,
            channel_create_draft_gen: 0,
            connector_draft_gen: 0,
            routine_draft_gen: 0,
            soul_edit: TextEdit::new(""),
            soul_loaded_for: None,
            soul_loading: false,
            soul_load_gen: 0,
            soul_saving: false,
            soul_dirty: false,
            soul_save_gen: 0,
            soul_saving_gen: None,
            soul_saved_content: None,
            memory_edit: TextEdit::new(""),
            memory_loaded_for: None,
            memory_loading: false,
            memory_load_gen: 0,
            memory_saving: false,
            memory_dirty: false,
            memory_save_gen: 0,
            memory_saving_gen: None,
            memory_saved_content: None,
            item_reply_edits: HashMap::new(),
            answering_item_ids: HashSet::new(),
            snooze_menu_item_id: None,
            next_bot_list_req_gen: 0,
            channel_list_gen: HashMap::new(),
            host_item_list_gen: HashMap::new(),
            bot_item_list_gen: HashMap::new(),
            item_list_fetch_seqs: std::collections::BTreeMap::new(),
            pending_bot_sends: HashMap::new(),
            thread_drafts: HashMap::new(),
            active_draft_key: None,
            last_persisted_chat_draft: None,
            chat_draft_dirty_since: None,
            failed_bot_sends: HashMap::new(),
            pending_question_selected: HashMap::new(),
            pending_question_custom: HashMap::new(),
            excluded_folder_edit: TextEdit::new(""),
            permission_confirm: None,
            delete_confirm_open: false,
            delete_purge_files: false,
            create_draft: BotCreateDraft::default(),
            side_task_draft: BotSideTaskDraft::default(),
            routine_draft: BotRoutineDraft::default(),
            model_menu_open: false,
            backup_model_menu_open: false,
            model_picker_tab: String::new(),
            model_picker_search: TextEdit::new(""),
            avatar_popover_open: false,
            chat_color_popover_open: false,
            chat_stick_bottom: true,
            welcome_dismissed_bots: HashSet::new(),
            reply_quote: None,
            reactions: HashMap::new(),
            pinned_messages: HashMap::new(),
            highlighted_message_key: None,
            pinned_popover_open: false,
            reaction_picker_key: None,
            message_more_menu_key: None,
            expanded_step_turns: HashSet::new(),
            composer_add_menu_open: false,
            composer_skill_picker_open: false,
            composer_skill_search_edit: TextEdit::new(""),
            composer_context_popover_open: false,
            composer_skills: Vec::new(),
            composer_images: Vec::new(),
            busy_message_mode: RunningSendMode::Queue,
            queued_messages: HashMap::new(),
            pending_steer_inflight: HashMap::new(),
            pending_steer_after_interrupt: HashMap::new(),
            user_interrupted_threads: HashSet::new(),
            skills_search_edit: TextEdit::new(""),
            skills_by_host: HashMap::new(),
            enabled_skill_ids_by_bot: HashMap::new(),
            expanded_bot_skill_slugs: HashSet::new(),
            confirm_delete_skill: None,
            confirm_delete_routine: None,
            clear_history_modal_open: false,
            starting_new_topic: false,
            learning_reviewing: HashSet::new(),
            deciding_learning_ids: HashSet::new(),
            connector_draft: BotConnectorDraft::default(),
            testing_connector_ids: HashSet::new(),
            resolving_pairing_codes: HashSet::new(),
            confirm_delete_connector: None,
            selected_channel: None,
            channel_composer_edit: TextEdit::new(""),
            channel_explicit_mentions: Vec::new(),
            channel_drafts: HashMap::new(),
            active_channel_draft_key: None,
            last_persisted_channel_draft: None,
            channel_draft_dirty_since: None,
            channel_stick_bottom: true,
            channel_loading_older: HashSet::new(),
            channel_retrying: HashSet::new(),
            channel_name_edit: TextEdit::new(""),
            channel_topic_edit: TextEdit::new(""),
            channel_create_draft: BotChannelCreateDraft::default(),
            channel_sending: HashSet::new(),
            channel_pending_bots: HashMap::new(),
            channel_delete_confirm_open: false,
            migrated_home_schedule_bot_id: None,
            expanded_approval_ids: HashSet::new(),
        }
    }
}

impl BotsUiState {
    /// Dismisses the "新建 Bot" modal and advances `create_draft_gen` so any late response
    /// from an abandoned submission is ignored.
    pub fn dismiss_create_bot_modal(&mut self) {
        self.create_draft.open = false;
        self.create_draft.model_menu_open = false;
        self.create_draft.submitting = false;
        self.create_draft_gen = self.create_draft_gen.wrapping_add(1);
    }

    /// Dismisses the "启动侧线程" modal and advances `side_task_draft_gen` so any late
    /// response from an abandoned submission is ignored.
    pub fn dismiss_side_task_modal(&mut self) {
        self.side_task_draft.open = false;
        self.side_task_draft.submitting = false;
        self.side_task_draft_gen = self.side_task_draft_gen.wrapping_add(1);
    }

    /// Dismisses the "新建群聊频道" modal and advances `channel_create_draft_gen` so any late
    /// response from an abandoned submission is ignored.
    pub fn dismiss_channel_create_modal(&mut self) {
        self.channel_create_draft.open = false;
        self.channel_create_draft.submitting = false;
        self.channel_create_draft_gen = self.channel_create_draft_gen.wrapping_add(1);
    }

    /// Resets the inline connector editor draft and advances `connector_draft_gen` so any
    /// in-flight response from an earlier submission is ignored.
    pub fn reset_connector_draft(&mut self) {
        self.connector_draft_gen = self.connector_draft_gen.wrapping_add(1);
        self.connector_draft = BotConnectorDraft::default();
    }

    /// Opens a fresh inline connector creation draft and advances `connector_draft_gen`.
    pub fn open_new_connector_draft(&mut self) {
        self.confirm_delete_connector = None;
        self.reset_connector_draft();
        self.connector_draft.open = true;
    }

    /// Resets the inline routine editor draft and advances `routine_draft_gen` so any
    /// in-flight response from an earlier submission is ignored.
    pub fn reset_routine_draft(&mut self) {
        self.routine_draft_gen = self.routine_draft_gen.wrapping_add(1);
        self.routine_draft = BotRoutineDraft::default();
    }

    /// Opens a fresh inline routine creation draft and advances `routine_draft_gen`.
    pub fn open_new_routine_draft(&mut self) {
        self.confirm_delete_routine = None;
        self.reset_routine_draft();
        self.routine_draft.open = true;
    }

    /// Clears all pending Bot drawer & destructive confirmation states so hidden inline
    /// confirmations can never linger across page navigation or silently swallow `Esc`.
    pub fn clear_confirmations(&mut self) {
        self.delete_confirm_open = false;
        self.delete_purge_files = false;
        self.channel_delete_confirm_open = false;
        self.confirm_delete_connector = None;
        self.confirm_delete_skill = None;
        self.confirm_delete_routine = None;
        self.clear_history_modal_open = false;
        self.permission_confirm = None;
    }
}
