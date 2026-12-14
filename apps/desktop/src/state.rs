//! Desktop UI state machine backing the Pigcode Rune desktop shell.
//!
//! Bridges `pigcode_client::ClientStore`, M0 Gate 1 (`ComposerState`), and M0 Gate 2
//! (`TerminalViewState`) with the M2 desktop shell:
//! - Primary rail (Home + Settings at bottom, drag-resizable 48px <-> 176px)
//! - Mixed local/remote hosts & flat thread sidebar
//! - New-thread composer & active-thread transcript + approval card
//! - `anomalyco/opencode-rune`-inspired multi-tab workbench + bottom terminal drawer
//! - Settings pages (General, Appearance, Mobile, Remote Hosts, Agent) & `⌘K` command palette.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pigcode_client::ClientStore;
use pigcode_host::{HostConfig, HostRuntime};
use pigcode_protocol::domain::DefaultAgentSlot;
use pigcode_protocol::methods::{RelayViewResult, UsageSummaryResult};
use pigcode_protocol::{
    AcpAuthMethodSummary, AcpDistributionKind, AcpProbeCapabilities, AcpProbeResult,
    AcpRegistryEntry, AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, AgentConfigSummary,
    AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod, AgentInstanceOption,
    AgentInstanceOrigin, AgentLocalUsageSummary, AgentModelOption, AgentModelUsageSummary,
    AgentUsageLimits, AgentUsageUnavailableReason, AgentUsageWindow, AgentUsageWindowKind,
    AgentVersionInfo, AgentVersionStatus, BotId, BotRoutineId, BotRoutineSessionMode,
    BotRoutineTriggerKind, BotTaskSummary, CheckpointId, DelegatedTaskView, DeviceSummary,
    HostEvent, HostId, HostSummary, McpDiscoveredFile, McpProbeSummary, McpServerEntry,
    McpServerScope, McpServerSource, McpToolSummary, McpTransport, ModelEffortOption,
    PROTOCOL_VERSION, PermissionMode, ProjectId, ProjectSummary, SkillRef, SkillScope, SkillSource,
    SkillSummary, SubagentProfile, ThreadId, ThreadStatus, ThreadSummary, UsageBucketSlice,
    UsageInstanceBreakdown, UsageKpiSummary, UsageLogEntry, UsageLogSortBy, UsageModelBreakdown,
    UsageRange, UsageTimeBucket, WorktreeId, WorktreeStatus, WorktreeSummary,
};
use rune::{
    Anim, Curve, Easing, Image, ImageCache, Ime, Live, OverlayHandle, Phase, PointerPress, Spring,
    TextEdit, Tx,
};
use rune_kit::ImageZoom;
use rune_kit::diff::{DiffMode, DiffState, parse as parse_diff};
use serde::{Deserialize, Serialize};

use crate::app_update::{AppUpdateDownload, AppUpdateRelease};
use crate::browser_pane::BrowserPaneState;
use crate::composer::{ComposerDraftSnapshot, ComposerImageDraft, ComposerState};
use crate::computer_use_pane::ComputerUsePaneState;
use crate::host_bridge::{BridgeCommand, HostBridge, HostM3Status};
use crate::terminal_view::TerminalViewState;
use crate::ui::cua_pip_overlay::CuaIndicatorOverlayState;
use crate::ui::theme::{AccentPreset, AppearanceConfig, HostDotColor, MotionPref, ThemeMode};
use crate::workspace_fs::{WorkspaceFilesState, diff_stats};

pub const RAIL_COLLAPSED_W: f32 = 48.0;
pub const RAIL_EXPANDED_W: f32 = 176.0;
pub const RAIL_SNAP_THRESHOLD: f32 = 110.0;
pub const SIDEBAR_DEFAULT_W: f32 = 260.0;
pub const SIDEBAR_MIN_W: f32 = 220.0;
pub const SIDEBAR_MAX_W: f32 = 400.0;
pub const WORKBENCH_DEFAULT_W: f32 = 420.0;
/// Default right workbench expansion ratio (45% of available content width).
pub const WORKBENCH_DEFAULT_RATIO: f32 = 0.45;
pub const WORKBENCH_DEFAULT_MIN_EXPANDED_W: f32 = 520.0;
pub const WORKBENCH_MIN_W: f32 = 300.0;
pub const WORKBENCH_MAXIMIZE_SNAP_MARGIN: f32 = 160.0;
pub const MAIN_MIN_W: f32 = 340.0;
pub const BOT_DRAWER_W: f32 = 320.0;
pub const BOT_AVATAR_COLORS: &[&str] = &[
    "#E05252", "#3B82F6", "#10B981", "#D97706", "#8B5CF6", "#14B8A6",
];
pub const BOT_AVATAR_EMOJIS: &[&str] = &["⚡", "🛡️", "🔍", "📊", "📝", "🚀"];
/// Curated OpenBot-inspired chat bubble tint colors (`(display_name, hex)`).
pub const BOT_CHAT_COLORS: &[(&str, &str)] = &[
    ("珊瑚红", "#E05252"),
    ("钴蓝", "#2563EB"),
    ("翡翠绿", "#16A34A"),
    ("琥珀金", "#D97706"),
    ("紫罗兰", "#7C3AED"),
    ("青碧", "#0D9488"),
    ("玫瑰粉", "#DB2777"),
];
/// Quick emoji reaction strip for Bot IM bubbles (matching OpenBot's inline `☺` reaction picker).
pub const BOT_REACTION_EMOJIS: &[&str] = &["👍", "❤️", "🎉", "👀", "🔥", "🤔"];
pub const TERMINAL_DRAWER_DEFAULT_FRAC: f32 = 0.24;
pub const TERMINAL_DRAWER_MIN_FRAC: f32 = 0.14;
pub const TERMINAL_DRAWER_MAX_FRAC: f32 = 0.65;
pub const RECENTLY_CLOSED_LIMIT: usize = 30;
/// Minimum main-column width required to dock `ThreadDetails` persistently beside the transcript
/// (matching `pigcode-electron` `thread-details.tsx` responsive breakpoint).
pub const THREAD_DETAILS_DOCK_MIN_W: f32 = 920.0;

/// Which split divider is currently being dragged or hovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitterId {
    Sidebar,
    Workbench,
    Terminal,
    FileExplorer,
}

/// Primary icon rail navigation: Home + Bots (top) + bottom Usage ring + Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrimaryNav {
    #[default]
    Home,
    Bots,
    Usage,
    Settings,
    KnowledgeBase,
}

pub use crate::bots_types::{
    BotChannelCreateDraft, BotConnectorDraft, BotCreateDraft, BotDrawerPage, BotItemFilter,
    BotListFilter, BotPermissionConfirm, BotPinnedMessage, BotPolicyConfirmKind, BotQueuedMessage,
    BotReplyQuote, BotRoutineDraft, BotRoutineSchedulePreset, BotSideTaskDraft, BotsUiState,
    default_local_timezone_spec, format_shell_args, parse_interval_minutes_spec, split_shell_args,
};

/// Top-level split tabs inside the dedicated Usage page (`用量分析 | 账号额度`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageTopTab {
    #[default]
    Quotas,
    Analytics,
}

/// Active trend chart metric toggle on the dedicated Usage dashboard (`Token | 费用 | 请求数`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageChartMetric {
    #[default]
    Tokens,
    Cost,
    Turns,
}

/// Active detail table tab on the dedicated Usage dashboard (`请求明细 | 按模型 | 按实例`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageDetailTab {
    #[default]
    RecentLogs,
    ByModel,
    ByInstance,
}

/// Client-side sort order for aggregated `按模型` / `按实例` tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageAggSortBy {
    #[default]
    Tokens,
    Cost,
    Turns,
    Speed,
}

impl UsageAggSortBy {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tokens => "Token 最多",
            Self::Cost => "费用最高",
            Self::Turns => "请求最多",
            Self::Speed => "速率最快",
        }
    }
}

/// Active calendar click target inside the custom date-range popover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UsageDateField {
    #[default]
    Start,
    End,
}

/// Which capsule dropdown / popover menu is currently open on the Usage dashboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageDropdownKind {
    Instance,
    Model,
    Ring,
    DateRange,
    RefreshInterval,
    LogSort,
    AggSort,
}

/// Which capsule dropdown menu is currently open in `设置 → 通用 → 默认 Agent 与回退`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneralDefaultsMenu {
    DefaultAgent,
    DefaultModel,
    FallbackAgent,
    FallbackModel,
}

/// Resolved display metadata for the left primary rail remaining-quota ring.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageRingDisplay {
    /// Remaining quota percentage in `0.0..=100.0` (`None` when no quota windows exist yet).
    pub remaining_pct: Option<f32>,
    /// Monitored instance ID, if resolved.
    pub instance_id: Option<String>,
    /// Human-readable instance display name.
    pub instance_name: String,
    /// Key quota window label (e.g. `5 小时会话`, `Go 5 小时`).
    pub window_label: Option<String>,
    /// Reset timestamp of the key quota window (UTC epoch ms).
    pub resets_at_ms: Option<i64>,
    /// Whether the ring is currently following automatic selection.
    pub is_auto: bool,
    /// Optional instance accent color hex (`#RRGGBB`) for subtle center diamond tinting.
    pub accent_color: Option<String>,
}

/// UI state backing the dedicated full-width「用量」dashboard (`PrimaryNav::Usage`).
#[derive(Debug, Clone)]
pub struct UsageDashboardState {
    pub top_tab: UsageTopTab,
    pub range: UsageRange,
    pub custom_start_ms: Option<i64>,
    pub custom_end_ms: Option<i64>,
    /// Picker draft only. The committed range uses custom_end_ms == None for live.
    pub custom_live_end: bool,
    pub cal_year: i32,
    pub cal_month: u32,
    pub date_field: UsageDateField,
    pub start_date_edit: TextEdit,
    pub start_time_edit: TextEdit,
    pub end_date_edit: TextEdit,
    pub end_time_edit: TextEdit,
    pub date_error: Option<String>,
    pub provider_filter: Option<String>,
    pub instance_filter: Option<String>,
    pub model_filter: Option<String>,
    pub search_edit: TextEdit,
    pub last_submitted_query: String,
    pub last_search_edit_at: Option<Instant>,
    pub sort_by: UsageLogSortBy,
    pub agg_sort_by: UsageAggSortBy,
    pub page: u32,
    pub page_size: u32,
    pub chart_metric: UsageChartMetric,
    pub detail_tab: UsageDetailTab,
    pub selected_log_id: Option<String>,
    pub selected_quota_instance_id: Option<String>,
    pub selected_quota_window_id: Option<String>,
    pub open_dropdown: Option<UsageDropdownKind>,
    pub hovered_bucket: Option<usize>,
    pub ring_menu_open: bool,
    pub refresh_interval_secs: u64,
    pub last_auto_refresh_at: Instant,
    pub loading: bool,
    pub error: Option<String>,
    pub summary: Option<UsageSummaryResult>,
    /// Filters, session IDs and summary rows belong to exactly one host.
    pub host_id: Option<HostId>,
    pub request_id: u64,
    pub query: Option<pigcode_protocol::methods::UsageSummaryParams>,
    pub pending_search: String,
    pub pending_quota_hosts: HashSet<HostId>,
}

impl Default for UsageDashboardState {
    fn default() -> Self {
        use chrono::{Datelike, Duration as ChronoDuration, Local};
        let now = Local::now();
        let start = now - ChronoDuration::days(6);
        Self {
            top_tab: UsageTopTab::Quotas,
            range: UsageRange::Last7Days,
            custom_start_ms: None,
            custom_end_ms: None,
            custom_live_end: true,
            cal_year: now.year(),
            cal_month: now.month(),
            date_field: UsageDateField::Start,
            start_date_edit: TextEdit::new(start.format("%Y-%m-%d").to_string()),
            start_time_edit: TextEdit::new("00:00".to_owned()),
            end_date_edit: TextEdit::new(now.format("%Y-%m-%d").to_string()),
            end_time_edit: TextEdit::new(now.format("%H:%M").to_string()),
            date_error: None,
            provider_filter: None,
            instance_filter: None,
            model_filter: None,
            search_edit: TextEdit::new(String::new()),
            last_submitted_query: String::new(),
            last_search_edit_at: None,
            sort_by: UsageLogSortBy::TimeDesc,
            agg_sort_by: UsageAggSortBy::Tokens,
            page: 0,
            page_size: 25,
            chart_metric: UsageChartMetric::Tokens,
            detail_tab: UsageDetailTab::RecentLogs,
            selected_log_id: None,
            selected_quota_instance_id: None,
            selected_quota_window_id: None,
            open_dropdown: None,
            hovered_bucket: None,
            ring_menu_open: false,
            refresh_interval_secs: 30,
            last_auto_refresh_at: Instant::now(),
            loading: false,
            error: None,
            summary: None,
            host_id: None,
            request_id: 0,
            query: None,
            pending_search: String::new(),
            pending_quota_hosts: HashSet::new(),
        }
    }
}

impl UsageDashboardState {
    #[must_use]
    pub fn sample() -> Self {
        Self {
            summary: Some(sample_usage_summary(UsageRange::Last7Days)),
            ..Self::default()
        }
    }

    pub fn bind_host(&mut self, host_id: &HostId) {
        if self.host_id.as_ref() == Some(host_id) {
            return;
        }
        if self.host_id.is_some() {
            self.provider_filter = None;
            self.instance_filter = None;
            self.model_filter = None;
            self.clear_search();
            self.selected_log_id = None;
            self.selected_quota_instance_id = None;
            self.selected_quota_window_id = None;
            self.open_dropdown = None;
            self.hovered_bucket = None;
            self.page = 0;
            self.query = None;
            self.summary = None;
            self.error = None;
        }
        self.host_id = Some(host_id.clone());
    }

    pub fn clear_search(&mut self) {
        self.search_edit.replace_text("");
        self.last_submitted_query.clear();
        self.last_search_edit_at = None;
        self.pending_search.clear();
    }
}

/// Active view inside Home (New Thread, Schedules, Pending Thread, or Active Thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeView {
    NewThread,
    Schedules,
    /// Optimistic active-thread view shown immediately on New-Thread submit so the user bubble
    /// launches via `Tx::launch` in the exact input frame before `ThreadCreated` lands.
    PendingThread(u64),
    Thread(String),
}

pub const SCHEDULE_PRESETS: &[(u32, &str)] = &[
    (30, "每 30 分钟"),
    (60, "每小时"),
    (360, "每 6 小时"),
    (1440, "每天"),
];

/// Display order for weekday pickers (`周一`..`周日`), paired with cron DOW (`1..=6, 0`).
pub const SCHEDULE_WEEKDAYS: &[(usize, u8, &str, &str)] = &[
    (0, 1, "周一", "星期一"),
    (1, 2, "周二", "星期二"),
    (2, 3, "周三", "星期三"),
    (3, 4, "周四", "星期四"),
    (4, 5, "周五", "星期五"),
    (5, 6, "周六", "星期六"),
    (6, 0, "周日", "星期日"),
];

/// Returns `true` when `slug` belongs to the dedicated Home「定时任务」assistant Bot
/// (`"scheduled-assistant"` or a disambiguated fallback `"scheduled-assistant-<suffix>"`).
#[must_use]
pub(crate) fn is_scheduled_assistant_slug(slug: &str) -> bool {
    slug == "scheduled-assistant" || slug.starts_with("scheduled-assistant-")
}

/// Parses an interval schedule specification (`"75"`, `"75s"`, `"30m"`, `"2h"`, `"1d"`) into
/// exact seconds without rounding away sub-minute precision.
#[must_use]
pub fn parse_interval_seconds_spec(spec: &str) -> Option<u64> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(num) = lower.strip_suffix('s') {
        return num.trim().parse::<u64>().ok().filter(|&v| v > 0);
    }
    if let Some(num) = lower.strip_suffix('m') {
        return num
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .and_then(|v| v.checked_mul(60));
    }
    if let Some(num) = lower.strip_suffix('h') {
        return num
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .and_then(|v| v.checked_mul(3600));
    }
    if let Some(num) = lower.strip_suffix('d') {
        return num
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&v| v > 0)
            .and_then(|v| v.checked_mul(86_400));
    }
    lower.parse::<u64>().ok().filter(|&v| v > 0)
}

/// Formats an interval in exact seconds into natural Chinese (`每 75 秒` / `每 30 分钟` / `每 6 小时`).
#[must_use]
pub fn schedule_label_for_secs(interval_secs: u64) -> String {
    if interval_secs.is_multiple_of(60) {
        let mins = (interval_secs / 60).min(u64::from(u32::MAX)) as u32;
        return schedule_label_for_mins(mins);
    }
    format!("每 {interval_secs} 秒")
}

#[must_use]
pub fn schedule_label_for_mins(interval_mins: u32) -> String {
    SCHEDULE_PRESETS
        .iter()
        .find(|(m, _)| *m == interval_mins)
        .map(|(_, label)| (*label).to_owned())
        .unwrap_or_else(|| {
            if interval_mins >= 60 && interval_mins.is_multiple_of(60) {
                format!("每 {} 小时", interval_mins / 60)
            } else {
                format!("每 {interval_mins} 分钟")
            }
        })
}

/// Formats selected weekdays (`[Mon..Sun]`) as `"周一、周四"`.
#[must_use]
pub fn format_schedule_weekdays(mask: &[bool; 7]) -> String {
    let parts: Vec<&str> = SCHEDULE_WEEKDAYS
        .iter()
        .filter(|(idx, _, _, _)| mask[*idx])
        .map(|(_, _, short, _)| *short)
        .collect();
    parts.join("、")
}

/// Parses a comma-separated cron DOW field (`"1,3,5"`, `"0"`, `"7"`) into `[Mon..Sun]`.
#[must_use]
pub fn parse_cron_dow_mask(spec: &str) -> Option<[bool; 7]> {
    let mut mask = [false; 7];
    let mut any = false;
    for tok in spec.split(',') {
        let trimmed = tok.trim();
        if let Some((a, b)) = trimmed.split_once('-') {
            let start = a.trim().parse::<u8>().ok()?;
            let end = b.trim().parse::<u8>().ok()?;
            if start > 7 || end > 7 || start > end {
                return None;
            }
            for d in start..=end {
                match d {
                    0 | 7 => mask[6] = true,
                    1..=6 => mask[(d - 1) as usize] = true,
                    _ => return None,
                }
                any = true;
            }
        } else {
            match trimmed.parse::<u8>().ok()? {
                0 | 7 => mask[6] = true,
                d @ 1..=6 => mask[(d - 1) as usize] = true,
                _ => return None,
            }
            any = true;
        }
    }
    any.then_some(mask)
}

/// Formats a Host [`pigcode_protocol::BotRoutineSummary`] trigger + spec into natural Chinese
/// aligned with `pigcode-electron`'s `formatRule` (`工作日 09:00`, `每天 10:00`, `每周五 16:00`, etc.).
#[must_use]
pub fn format_routine_schedule_label(
    trigger_kind: BotRoutineTriggerKind,
    schedule_spec: Option<&str>,
) -> String {
    let raw = schedule_spec.unwrap_or("").trim();
    match trigger_kind {
        BotRoutineTriggerKind::Interval => {
            if let Some(secs) = parse_interval_seconds_spec(raw) {
                schedule_label_for_secs(secs)
            } else if raw.is_empty() {
                "按间隔".to_owned()
            } else {
                format!("间隔 {raw}")
            }
        }
        BotRoutineTriggerKind::Cron => {
            if raw.is_empty() {
                return "Cron 计划".to_owned();
            }
            let parts: Vec<&str> = raw.split_whitespace().collect();
            if parts.len() == 5
                && let Ok(m) = parts[0].parse::<u8>()
                && m < 60
                && parts[3] == "*"
            {
                if parts[1] == "*" && parts[2] == "*" && parts[4] == "*" {
                    return format!("每小时的第 {m:02} 分");
                }
                if let Ok(h) = parts[1].parse::<u8>()
                    && h < 24
                {
                    if parts[2] == "*" {
                        if parts[4] == "*" {
                            return format!("每天 {h:02}:{m:02}");
                        }
                        if parts[4] == "1-5" {
                            return format!("工作日 {h:02}:{m:02}");
                        }
                        if let Some(mask) = parse_cron_dow_mask(parts[4]) {
                            let days = format_schedule_weekdays(&mask);
                            return format!("每{days} {h:02}:{m:02}");
                        }
                    } else if parts[4] == "*"
                        && let Ok(dom) = parts[2].parse::<u8>()
                        && (1..=31).contains(&dom)
                    {
                        return format!("每月 {dom} 号 {h:02}:{m:02}");
                    }
                }
            }
            format!("Cron {raw}")
        }
        BotRoutineTriggerKind::Once => {
            if raw.is_empty() {
                "单次执行".to_owned()
            } else {
                let short = raw.get(..16).unwrap_or(raw).replace('T', " ");
                format!("单次 {short}")
            }
        }
        BotRoutineTriggerKind::Event => "事件触发".to_owned(),
    }
}

/// Visual status classification matching `pigcode-electron` `ScheduleStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeScheduleStatus {
    Active,
    Paused,
    Completed,
}

impl HomeScheduleStatus {
    #[must_use]
    pub fn of(routine: &pigcode_protocol::BotRoutineSummary) -> Self {
        if routine.enabled {
            Self::Active
        } else if routine.trigger_kind == BotRoutineTriggerKind::Once
            && routine.next_run_at.is_none()
        {
            Self::Completed
        } else {
            Self::Paused
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Active => "已开启",
            Self::Paused => "已暂停",
            Self::Completed => "已结束",
        }
    }
}

/// Status filter pill on the Home「定时任务」list page (`全部 | 已开启 | 已暂停 | 已结束`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeScheduleFilter {
    #[default]
    All,
    Active,
    Paused,
    Completed,
}

impl HomeScheduleFilter {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Active => "已开启",
            Self::Paused => "已暂停",
            Self::Completed => "已结束",
        }
    }

    #[must_use]
    pub fn matches(self, status: HomeScheduleStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => status == HomeScheduleStatus::Active,
            Self::Paused => status == HomeScheduleStatus::Paused,
            Self::Completed => status == HomeScheduleStatus::Completed,
        }
    }
}

/// Two-page navigation mode inside `HomeView::Schedules` (matching `pigcode-electron` `SchedulesPage`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HomeSchedulesViewMode {
    #[default]
    List,
    Create,
    Edit {
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    },
}

/// Sub-tab inside the Edit task page (`设置 | 运行记录`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeScheduleEditorTab {
    #[default]
    Settings,
    History,
}

/// Schedule rule frequency options matching `pigcode-electron` `ScheduleRuleField`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HomeScheduleFrequency {
    #[default]
    Daily,
    Weekdays,
    Weekly,
    Monthly,
    Hourly,
    Custom,
}

impl HomeScheduleFrequency {
    pub const ALL: &'static [Self] = &[
        Self::Daily,
        Self::Weekdays,
        Self::Weekly,
        Self::Monthly,
        Self::Hourly,
        Self::Custom,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Daily => "每天",
            Self::Weekdays => "工作日",
            Self::Weekly => "每周",
            Self::Monthly => "每月",
            Self::Hourly => "每小时",
            Self::Custom => "自定义",
        }
    }
}

/// Built-in starter template card matching `pigcode-electron` `SCHEDULE_TEMPLATES`.
#[derive(Debug, Clone, Copy)]
pub struct HomeScheduleTemplate {
    pub id: &'static str,
    pub title: &'static str,
    pub prompt: &'static str,
    pub frequency: HomeScheduleFrequency,
    pub hour: u8,
    pub minute: u8,
    pub weekdays: [bool; 7],
    pub when_label: &'static str,
}

pub const HOME_SCHEDULE_TEMPLATES: &[HomeScheduleTemplate] = &[
    HomeScheduleTemplate {
        id: "standup",
        title: "每日总结",
        prompt: "总结最近一天的提交、改动和要跟进的事，写成 6 条以内的晨会总结。只看，不改文件。",
        frequency: HomeScheduleFrequency::Weekdays,
        hour: 9,
        minute: 0,
        weekdays: [true, true, true, true, true, false, false],
        when_label: "工作日 09:00",
    },
    HomeScheduleTemplate {
        id: "risk",
        title: "找问题",
        prompt: "检查最近的代码改动，找出可能出错、丢数据、绕过权限或漏掉资源的地方，写上文件和行号。只看，不改文件。",
        frequency: HomeScheduleFrequency::Daily,
        hour: 10,
        minute: 0,
        weekdays: [true, true, true, true, true, true, true],
        when_label: "每天 10:00",
    },
    HomeScheduleTemplate {
        id: "release",
        title: "更新说明",
        prompt: "整理这一周合并的改动，按新功能、修复、体验改进和工程改进分好类，写一份能直接发布的更新说明。",
        frequency: HomeScheduleFrequency::Weekly,
        hour: 16,
        minute: 0,
        weekdays: [false, false, false, false, true, false, false],
        when_label: "每周五 16:00",
    },
    HomeScheduleTemplate {
        id: "docs",
        title: "查过时文档",
        prompt: "对照最近的代码、配置和接口改动，找出文档里过时的地方，列出文件和要改的内容。",
        frequency: HomeScheduleFrequency::Weekly,
        hour: 15,
        minute: 0,
        weekdays: [false, false, true, false, false, false, false],
        when_label: "每周三 15:00",
    },
];

/// Anchored popover menus inside `HomeView::Schedules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeSchedulePopover {
    CardMenu {
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    },
    EditorMore,
    RuleFrequency,
    RuleWeekdays,
    RuleMonthDay,
    RuleHour,
    RuleMinute,
    FormProject,
    FormHost,
    FormAgentModel,
}

/// Modal confirmation dialogs inside `HomeView::Schedules` (matching `ScheduleConfirmDialog`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeScheduleConfirm {
    Delete {
        host_id: HostId,
        bot_id: BotId,
        routine_id: BotRoutineId,
    },
    DiscardEdits,
}

/// Create/edit form state for the Home「定时任务」editor sub-page (backed by Host `bot_routines`).
pub struct HomeScheduleDraftForm {
    pub editing_target: Option<(HostId, BotId, BotRoutineId)>,
    pub name: TextEdit,
    pub host_id: Option<String>,
    pub project_id: Option<String>,
    pub frequency: HomeScheduleFrequency,
    pub hour: u8,
    pub minute: u8,
    pub weekdays: [bool; 7],
    pub month_day: u8,
    pub custom_trigger_kind: BotRoutineTriggerKind,
    pub interval_secs: u64,
    pub cron_expr: TextEdit,
    pub prompt: TextEdit,
    pub session_mode: BotRoutineSessionMode,
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub preserved_enabled: bool,
    pub preserved_timezone: String,
    pub preserved_precheck_cmd: Option<String>,
    pub preserved_unattended_override: Option<pigcode_protocol::BotUnattendedPolicy>,
    pub preserved_skill_refs: Vec<SkillRef>,
    pub preserved_missed_run_policy: pigcode_protocol::BotRoutineMissedPolicy,
    pub initial_signature: String,
    pub submitting: bool,
    pub submit_gen: u64,
    pub error: Option<String>,
}

impl Default for HomeScheduleDraftForm {
    fn default() -> Self {
        Self {
            editing_target: None,
            name: TextEdit::new(""),
            host_id: None,
            project_id: None,
            frequency: HomeScheduleFrequency::Daily,
            hour: 9,
            minute: 0,
            weekdays: [true, false, false, false, false, false, false],
            month_day: 1,
            custom_trigger_kind: BotRoutineTriggerKind::Interval,
            interval_secs: 3600,
            cron_expr: TextEdit::new("0 9 * * *"),
            prompt: TextEdit::new(""),
            session_mode: BotRoutineSessionMode::Isolated,
            agent_id: None,
            instance_id: None,
            model_id: None,
            effort: None,
            preserved_enabled: true,
            preserved_timezone: default_local_timezone_spec(),
            preserved_precheck_cmd: None,
            preserved_unattended_override: None,
            preserved_skill_refs: Vec::new(),
            preserved_missed_run_policy: pigcode_protocol::BotRoutineMissedPolicy::Skip,
            initial_signature: String::new(),
            submitting: false,
            submit_gen: 0,
            error: None,
        }
    }
}

impl HomeScheduleDraftForm {
    /// Converts the structured rule controls into a Host `(BotRoutineTriggerKind, Option<String>)`.
    pub fn resolved_schedule(&self) -> Result<(BotRoutineTriggerKind, Option<String>), String> {
        let hour = self.hour.min(23);
        let minute = self.minute.min(59);
        match self.frequency {
            HomeScheduleFrequency::Daily => Ok((
                BotRoutineTriggerKind::Cron,
                Some(format!("{minute} {hour} * * *")),
            )),
            HomeScheduleFrequency::Weekdays => Ok((
                BotRoutineTriggerKind::Cron,
                Some(format!("{minute} {hour} * * 1-5")),
            )),
            HomeScheduleFrequency::Weekly => {
                let dows: Vec<String> = SCHEDULE_WEEKDAYS
                    .iter()
                    .filter(|(idx, _, _, _)| self.weekdays[*idx])
                    .map(|(_, dow, _, _)| dow.to_string())
                    .collect();
                if dows.is_empty() {
                    return Err("至少选一天".to_owned());
                }
                Ok((
                    BotRoutineTriggerKind::Cron,
                    Some(format!("{minute} {hour} * * {}", dows.join(","))),
                ))
            }
            HomeScheduleFrequency::Monthly => {
                let dom = self.month_day.clamp(1, 31);
                Ok((
                    BotRoutineTriggerKind::Cron,
                    Some(format!("{minute} {hour} {dom} * *")),
                ))
            }
            HomeScheduleFrequency::Hourly => Ok((
                BotRoutineTriggerKind::Cron,
                Some(format!("{minute} * * * *")),
            )),
            HomeScheduleFrequency::Custom => match self.custom_trigger_kind {
                BotRoutineTriggerKind::Interval => {
                    let secs = self.interval_secs.max(60);
                    Ok((BotRoutineTriggerKind::Interval, Some(secs.to_string())))
                }
                BotRoutineTriggerKind::Cron => {
                    let expr = self.cron_expr.text.trim().to_owned();
                    if expr.is_empty() {
                        Err("请填写 Cron 表达式（例如 0 9 * * *）".to_owned())
                    } else {
                        Ok((BotRoutineTriggerKind::Cron, Some(expr)))
                    }
                }
                BotRoutineTriggerKind::Once => {
                    let expr = self.cron_expr.text.trim().to_owned();
                    if expr.is_empty() {
                        Err("请填写 RFC3339 执行时间".to_owned())
                    } else {
                        Ok((BotRoutineTriggerKind::Once, Some(expr)))
                    }
                }
                BotRoutineTriggerKind::Event => {
                    let expr = self.cron_expr.text.trim().to_owned();
                    Ok((
                        BotRoutineTriggerKind::Event,
                        (!expr.is_empty()).then_some(expr),
                    ))
                }
            },
        }
    }

    /// Validates the resolved schedule against Host's exact `validate_routine_schedule` engine.
    pub fn validated_schedule(&self) -> Result<(BotRoutineTriggerKind, Option<String>), String> {
        let (kind, spec) = self.resolved_schedule()?;
        if kind == BotRoutineTriggerKind::Event {
            return Err("当前版本暂不支持在首页编辑保存事件触发型定时任务".to_owned());
        }
        let tz = if self.preserved_timezone.trim().is_empty() {
            default_local_timezone_spec()
        } else {
            self.preserved_timezone.clone()
        };
        pigcode_host::bots::validate_routine_schedule(kind, spec.as_deref(), &tz, false)
            .map_err(|err| format!("规则格式有误：{err}"))?;
        Ok((kind, spec))
    }

    /// Returns `true` when the task explicitly overrides the default Agent/Model/Effort.
    #[must_use]
    pub fn has_explicit_model_override(&self) -> bool {
        self.agent_id
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .instance_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self
                .model_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            || self.effort.as_deref().is_some_and(|s| !s.trim().is_empty())
    }

    /// Stable snapshot signature for dirty-state detection when clicking `< 定时任务`.
    #[must_use]
    pub fn compute_signature(&self) -> String {
        format!(
            "{:?}|{}|{}|{}|{:?}|{}:{}|{:?}|{}|{:?}|{}|{}|{:?}|{}|{}|{}|{}",
            self.editing_target,
            self.name.text.trim(),
            self.host_id.as_deref().unwrap_or(""),
            self.project_id.as_deref().unwrap_or(""),
            self.frequency,
            self.hour,
            self.minute,
            self.weekdays,
            self.month_day,
            self.custom_trigger_kind,
            self.interval_secs,
            self.cron_expr.text.trim(),
            (self.prompt.text.trim(), self.session_mode),
            self.agent_id.as_deref().unwrap_or(""),
            self.instance_id.as_deref().unwrap_or(""),
            self.model_id.as_deref().unwrap_or(""),
            self.effort.as_deref().unwrap_or(""),
        )
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        !self.initial_signature.is_empty() && self.compute_signature() != self.initial_signature
    }
}

/// UI state for the Home「定时任务」view (`HomeView::Schedules`), aligned with `pigcode-electron`
/// (`List` <-> `Create`/`Edit`) and backed by durable Host `bot_routines`.
#[derive(Default)]
pub struct HomeSchedulesState {
    pub mode: HomeSchedulesViewMode,
    pub filter: HomeScheduleFilter,
    pub editor_tab: HomeScheduleEditorTab,
    pub form: HomeScheduleDraftForm,
    pub open_popover: Option<HomeSchedulePopover>,
    pub model_picker_tab: String,
    pub model_picker_search: TextEdit,
    pub confirm: Option<HomeScheduleConfirm>,
}

/// Sidebar grouping mode matching legacy `SidebarGrouping`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarGrouping {
    #[default]
    Project,
    Updated,
    Status,
}

impl SidebarGrouping {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Project => "按项目",
            Self::Updated => "按更新时间",
            Self::Status => "按状态",
        }
    }
}

/// Sidebar thread sorting mode matching legacy `SidebarThreadOrder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarThreadOrder {
    #[default]
    Updated,
    Status,
}

/// Sidebar status filter scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarStatusScope {
    #[default]
    All,
    Attention,
    Unread,
}

/// Active right-click context menu target inside the secondary sidebar.
#[derive(Debug, Clone)]
pub enum SidebarContextMenu {
    Project {
        project_id: String,
        point: PointerPress,
    },
    Worktree {
        project_id: String,
        worktree_id: Option<String>,
        label: String,
        point: PointerPress,
    },
    Thread {
        thread_id: String,
        point: PointerPress,
    },
}

/// Ordered project record rendered in the secondary sidebar.
#[derive(Debug, Clone)]
pub struct ProjectUiItem {
    pub id: String,
    pub name: String,
    pub host_id: String,
    pub root_path: Option<String>,
    pub is_git: bool,
    pub default_branch: Option<String>,
}

/// One live tab inside the bottom terminal drawer (matching legacy `terminal-drawer.tsx`).
pub struct BottomTerminalTab {
    pub seq: usize,
    pub terminal: TerminalViewState,
}

/// Secondary navigation sections inside Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsSection {
    General,
    Appearance,
    Mobile,
    RemoteHosts,
    #[default]
    Agents,
    Subagents,
    Mcp,
    Skills,
    BrowserUse,
    ComputerUse,
    Daemon,
}

impl SettingsSection {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "通用",
            Self::Appearance => "外观",
            Self::Mobile => "手机端",
            Self::RemoteHosts => "远程主机",
            Self::Agents => "Agent",
            Self::Subagents => "子代理",
            Self::Mcp => "MCP",
            Self::Skills => "Skills",
            Self::BrowserUse => "浏览器控制",
            Self::ComputerUse => "电脑控制",
            Self::Daemon => "守护进程与中继",
        }
    }
}

/// ZCode-aligned built-in tool choices configurable per Subagent profile.
pub const SUBAGENT_TOOL_OPTIONS: &[&str] = &[
    "Read",
    "Grep",
    "Glob",
    "Bash",
    "Edit",
    "Write",
    "WebFetch",
    "WebSearch",
    "TodoWrite",
];

/// Which capsule dropdown popover is currently open in the Subagent editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentEditorMenu {
    ModelPicker,
    PermissionMode,
}

/// Inline form draft for creating or editing a [`SubagentProfile`] in `Settings -> 子代理`.
#[derive(Debug, Clone)]
pub struct SubagentEditorDraft {
    /// `None` when editor is closed; `Some("")` when creating a new custom profile;
    /// `Some(profile_id)` when editing an existing built-in or custom profile.
    pub editing_id: Option<String>,
    pub is_builtin: bool,
    pub name: TextEdit,
    pub description: TextEdit,
    /// `""` means inherit parent / auto-select; otherwise `"claude"`, `"codex"`, `"opencode"`, etc.
    pub target_agent_id: String,
    pub target_instance_id: String,
    pub target_model_id: TextEdit,
    /// `"shared"` or `"worktree"`.
    pub isolation: String,
    pub read_only: bool,
    /// Explicit permission mode (`""` = inherit parent, `"approval-required"`,
    /// `"auto-accept-edits"`, `"full-access"`, `"plan"`).
    pub permission_mode: String,
    /// `false` = default all tools; `true` = restrict to `allowed_tools`.
    pub tools_mode_custom: bool,
    /// Selected tools when `tools_mode_custom` is true (subset of [`SUBAGENT_TOOL_OPTIONS`]).
    pub allowed_tools: Vec<String>,
    pub enabled: bool,
    pub system_prompt: TextEdit,
    /// Whether the optional `高级选项` (custom tool allowlist & enable toggle) disclosure is open.
    pub advanced_open: bool,
    /// Active capsule dropdown popover inside the Subagent editor.
    pub open_menu: Option<SubagentEditorMenu>,
    /// Active left-rail Agent instance tab inside the Subagent editor's two-column model picker.
    pub model_picker_tab: String,
    /// Live search input inside the Subagent editor's two-column model picker.
    pub model_search: TextEdit,
}

impl Default for SubagentEditorDraft {
    fn default() -> Self {
        Self {
            editing_id: None,
            is_builtin: false,
            name: TextEdit::new(""),
            description: TextEdit::new(""),
            target_agent_id: String::new(),
            target_instance_id: String::new(),
            target_model_id: TextEdit::new(""),
            isolation: "shared".to_owned(),
            read_only: false,
            permission_mode: String::new(),
            tools_mode_custom: false,
            allowed_tools: Vec::new(),
            enabled: true,
            system_prompt: TextEdit::new(""),
            advanced_open: false,
            open_menu: None,
            model_picker_tab: String::new(),
            model_search: TextEdit::new(""),
        }
    }
}

/// Sample / fallback built-in [`SubagentProfile`] presets used in non-live showcase mode.
#[must_use]
pub fn default_sample_subagent_profiles() -> Vec<SubagentProfile> {
    vec![
        SubagentProfile {
            id: "builtin:explore".into(),
            name: "Explore".into(),
            description: "只读快速检索与代码库探索，适合追踪调用链与定位关键实现".into(),
            system_prompt: "You are a fast, read-only codebase exploration specialist. Locate exact files, symbols, and call paths concisely without modifying any files. NEVER write plan files and NEVER call ExitPlanMode; return your findings directly as your final message.".into(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "shared".into(),
            read_only: true,
            permission_mode: Some("plan".into()),
            allowed_tools: vec!["Read".into(), "Grep".into(), "Glob".into()],
            enabled: true,
            builtin: true,
        },
        SubagentProfile {
            id: "builtin:reviewer".into(),
            name: "Reviewer".into(),
            description: "只读代码审查与缺陷排查，给出具体文件、行号与修复建议".into(),
            system_prompt: "You are a rigorous read-only code reviewer. Audit correctness, edge cases, concurrency, and security; cite exact file paths and line numbers without modifying files. NEVER write plan files and NEVER call ExitPlanMode; return your complete review directly as your final message.".into(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "shared".into(),
            read_only: true,
            permission_mode: Some("plan".into()),
            allowed_tools: vec!["Read".into(), "Grep".into(), "Glob".into()],
            enabled: true,
            builtin: true,
        },
        SubagentProfile {
            id: "builtin:general".into(),
            name: "General".into(),
            description: "通用工程子代理，默认在独立 Git Worktree 中并行实现与验证".into(),
            system_prompt: "You are an autonomous software engineering subagent. Implement the assigned task cleanly, run targeted verification, and report concrete outcomes.".into(),
            target_agent_id: None,
            target_instance_id: None,
            target_model_id: None,
            isolation: "worktree".into(),
            read_only: false,
            permission_mode: None,
            allowed_tools: Vec::new(),
            enabled: true,
            builtin: true,
        },
    ]
}

/// Host connection presentation metadata (used for mixed-host sidebar & settings).
#[derive(Debug, Clone)]
pub struct HostUiMeta {
    pub id: String,
    pub name: String,
    pub is_local: bool,
    pub online: bool,
    pub channel_label: String,
    pub dot: HostDotColor,
}

/// Approval state for the sample pending command card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalDecision {
    #[default]
    Pending,
    AllowedOnce,
    AllowedSession,
    Denied,
}

/// One UI-ready thread record combining `ClientStore` identity with presentation metadata.
#[derive(Debug, Clone)]
pub struct ThreadDisplay {
    pub id: String,
    pub project_id: String,
    pub host_id: String,
    pub title: String,
    pub subtitle: String,
    pub time_label: String,
    pub agent_id: String,
    pub instance_id: Option<String>,
    pub agent_name: String,
    pub worktree_id: Option<String>,
    pub worktree_branch: Option<String>,
    pub status: ThreadStatus,
    pub pinned: bool,
    pub archived: bool,
    pub unread: bool,
    pub updated_rank: u32,
}

/// Dynamic tab types inside the right multi-tab workbench (referencing `anomalyco/opencode-rune`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkbenchTabKind {
    #[serde(alias = "new_tab", alias = "newTab")]
    NewTab,
    #[serde(alias = "files")]
    Files,
    #[serde(alias = "diff")]
    Diff,
    #[serde(alias = "file_preview", alias = "filePreview")]
    FilePreview(String),
    #[serde(alias = "terminal")]
    Terminal(usize),
    #[serde(alias = "browser")]
    Browser,
    #[serde(alias = "checkpoints")]
    Checkpoints,
    BotTopics,
    BotSettings,
}

/// Scope for the right workbench `改动` (Diff) tab: strictly the current thread/session's
/// checkpoint diff vs full repository uncommitted worktree changes (`HEAD..WORKTREE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WorkbenchDiffScope {
    #[default]
    Session,
    Workspace,
}

/// Cached immutable Git diff stats & patch for one turn's `(baseline, final)` checkpoint pair.
#[derive(Debug, Clone, Default)]
pub struct TurnCheckpointDiff {
    pub files: Vec<(String, usize, usize)>,
    pub added: usize,
    pub removed: usize,
    pub patch: String,
}

impl TurnCheckpointDiff {
    #[must_use]
    pub fn from_patch(patch: &str) -> Self {
        let parsed = parse_diff(patch);
        let mut files = Vec::with_capacity(parsed.len());
        let mut added = 0usize;
        let mut removed = 0usize;
        for f in parsed {
            let a = f.additions();
            let r = f.deletions();
            added += a;
            removed += r;
            files.push((f.path().to_owned(), a, r));
        }
        Self {
            files,
            added,
            removed,
            patch: patch.to_owned(),
        }
    }
}

/// Interior-mutable scroll geometry cache for the side Turn Navigator so active-turn tracking
/// inside `on_scroll_offset` and `on_layout_any` never triggers per-pixel view rebuilds.
#[derive(Debug, Default)]
pub struct TurnNavScrollMetrics {
    pub scroll_viewport_top: f32,
    pub scroll_viewport_h: f32,
    pub scroll_y: f32,
    /// Content-space top `y` offset of each user turn bubble (indexed by user turn index).
    pub turn_tops: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkbenchTab {
    pub id: String,
    pub kind: WorkbenchTabKind,
    pub title: String,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default = "default_workbench_tab_closable")]
    pub closable: bool,
    #[serde(default)]
    pub preview: bool,
}

const fn default_workbench_tab_closable() -> bool {
    true
}

/// Persisted right-workbench tab layout snapshot.
///
/// Gracefully skips removed legacy tab kinds (such as `"ComputerUse"` / `"computer_use"`)
/// during deserialization and reconciles `active_tab_id` so old profiles never crash or render
/// blank tabs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedWorkbenchLayout {
    pub tabs: Vec<WorkbenchTab>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_tab_id: Option<String>,
}

/// Deserializes a list of persisted [`WorkbenchTab`] entries, silently skipping malformed
/// entries, empty/duplicate tab IDs, removed legacy tab kinds (such as `"ComputerUse"` /
/// `"computer_use"`), or unrecognized variants.
pub fn deserialize_workbench_tabs<'de, D>(deserializer: D) -> Result<Vec<WorkbenchTab>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    struct RawWorkbenchTab {
        id: String,
        kind: serde_json::Value,
        title: String,
        #[serde(default)]
        badge: Option<String>,
        #[serde(default = "default_workbench_tab_closable")]
        closable: bool,
        #[serde(default)]
        preview: bool,
    }

    let raw_items = Vec::<serde_json::Value>::deserialize(deserializer)?;
    let mut tabs = Vec::with_capacity(raw_items.len());
    let mut seen_ids = HashSet::with_capacity(raw_items.len());
    for item in raw_items {
        let Ok(raw) = serde_json::from_value::<RawWorkbenchTab>(item) else {
            continue;
        };
        if raw.id.trim().is_empty() {
            continue;
        }
        let Ok(kind) = serde_json::from_value::<WorkbenchTabKind>(raw.kind) else {
            continue;
        };
        if !seen_ids.insert(raw.id.clone()) {
            continue;
        }
        tabs.push(WorkbenchTab {
            id: raw.id,
            kind,
            title: raw.title,
            badge: raw.badge,
            closable: raw.closable,
            preview: raw.preview,
        });
    }
    Ok(tabs)
}

/// Fault-tolerant deserializer for an optional [`PersistedWorkbenchLayout`] inside
/// [`crate::host_bridge::DesktopUiPrefs`]: a corrupted `workbenchLayout` value degrades to
/// `None` instead of failing deserialization of unrelated user preferences.
pub fn deserialize_optional_workbench_layout<'de, D>(
    deserializer: D,
) -> Result<Option<PersistedWorkbenchLayout>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(raw.and_then(|val| serde_json::from_value::<PersistedWorkbenchLayout>(val).ok()))
}

impl<'de> Deserialize<'de> for PersistedWorkbenchLayout {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RawLayout {
            #[serde(default, deserialize_with = "deserialize_workbench_tabs")]
            tabs: Vec<WorkbenchTab>,
            #[serde(default, alias = "active_tab_id")]
            active_tab_id: Option<String>,
        }
        let raw = RawLayout::deserialize(deserializer)?;
        let active_tab_id = raw
            .active_tab_id
            .filter(|aid| raw.tabs.iter().any(|t| t.id == *aid))
            .or_else(|| raw.tabs.first().map(|t| t.id.clone()));
        Ok(Self {
            tabs: raw.tabs,
            active_tab_id,
        })
    }
}

/// Checkpoint creation phase matching legacy Pigcode Electron & Host `CheckpointPhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointPhase {
    Baseline,
    Final,
    Manual,
}

impl CheckpointPhase {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Baseline => "运行前基线",
            Self::Final => "运行后快照",
            Self::Manual => "手动检查点",
        }
    }
}

/// Normalizes host checkpoint labels, stripping raw internal English placeholders
/// (`"before run"`, `"after run"`, `"baseline"`, `"final"`, `"manual"`) so the Checkpoints
/// workbench displays crisp Chinese phase titles without redundant English labels.
#[must_use]
pub fn normalize_checkpoint_label(phase: CheckpointPhase, raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "before run"
            | "before-run"
            | "baseline"
            | "after run"
            | "after-run"
            | "final"
            | "manual"
            | "manual checkpoint"
    ) || trimmed == phase.label()
    {
        return None;
    }
    Some(trimmed.to_owned())
}

#[derive(Debug, Clone)]
pub struct CheckpointItem {
    pub id: String,
    pub phase: CheckpointPhase,
    pub label: Option<String>,
    pub created_at: String,
}

/// Non-blocking TCP/HTTP status for the Local Dev Preview (`Browser`) tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LocalPreviewProbeStatus {
    #[default]
    Idle,
    Checking,
    Online {
        status_code: Option<u16>,
        latency_ms: u64,
        title: Option<String>,
    },
    Offline {
        reason: String,
    },
}

/// Active surface shown inside Side Pane Full View (`⇧⌘F`): either the preview tab or full-width conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FullViewSurface {
    #[default]
    SidePane,
    Conversation,
}

/// Visual state of the floating conversation window overlaid on top of Side Pane Full View.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FloatingChatMode {
    #[default]
    Collapsed,
    Expanded,
    Minimized,
}

/// Seven edge/corner snap anchors for the floating conversation window inside Full View.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FloatingChatAnchor {
    TopLeft,
    TopRight,
    LeftCenter,
    RightCenter,
    BottomLeft,
    BottomCenter,
    #[default]
    BottomRight,
}

impl FloatingChatAnchor {
    pub const ALL: [Self; 7] = [
        Self::TopLeft,
        Self::TopRight,
        Self::LeftCenter,
        Self::RightCenter,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
    ];
}

pub const FLOATING_CHAT_MAX_W: f32 = 560.0;
pub const FLOATING_CHAT_EXPANDED_MAX_H: f32 = 640.0;
pub const FLOATING_CHAT_MINIMIZED_SIZE: f32 = 48.0;
pub const FLOATING_CHAT_MARGIN: f32 = 16.0;
pub const FLOATING_CHAT_DRAG_CLICK_EPS: f32 = 4.0;

/// Ephemeral geometry and presentation state for the Full View floating conversation host.
#[derive(Debug, Clone, Default)]
pub struct FullViewChatState {
    pub surface: FullViewSurface,
    pub floating_mode: FloatingChatMode,
    pub anchor: FloatingChatAnchor,
    pub controls_visible: bool,
    pub menu_open: bool,
    /// Temporary drag position `[left, top]` inside the full-view slot while dragging; `None` snaps to `anchor`.
    pub drag_pos: Option<[f32; 2]>,
    pub drag_origin: Option<[f32; 2]>,
    /// Measured `[width, height]` of the full-view content slot below the tab strip.
    pub slot_size: [f32; 2],
    /// Measured `[width, height]` of the floating chat card itself for exact bottom/center anchor snapping.
    pub measured_size: [f32; 2],
    /// Completed assistant reply preview shown above the collapsed floating composer (`(turn_key, preview)`).
    pub answer_bubble: Option<(String, String)>,
    pub seen_answer_turn_key: Option<String>,
}

impl FullViewChatState {
    #[must_use]
    pub fn effective_slot_size(&self) -> [f32; 2] {
        [self.slot_size[0].max(360.0), self.slot_size[1].max(260.0)]
    }

    #[must_use]
    pub fn floating_width(&self) -> f32 {
        let [slot_w, _] = self.effective_slot_size();
        match self.floating_mode {
            FloatingChatMode::Minimized => FLOATING_CHAT_MINIMIZED_SIZE,
            FloatingChatMode::Collapsed | FloatingChatMode::Expanded => {
                FLOATING_CHAT_MAX_W.min((slot_w - FLOATING_CHAT_MARGIN * 2.0).max(260.0))
            }
        }
    }

    #[must_use]
    pub fn expanded_height(&self) -> f32 {
        let [_, slot_h] = self.effective_slot_size();
        FLOATING_CHAT_EXPANDED_MAX_H.min((slot_h - FLOATING_CHAT_MARGIN * 2.0).max(260.0))
    }

    #[must_use]
    pub fn estimated_card_size(&self) -> [f32; 2] {
        let w = self.floating_width();
        let h = match self.floating_mode {
            FloatingChatMode::Minimized => FLOATING_CHAT_MINIMIZED_SIZE,
            FloatingChatMode::Expanded => self.expanded_height(),
            FloatingChatMode::Collapsed => {
                if self.measured_size[1] > 24.0 {
                    self.measured_size[1]
                } else {
                    84.0
                }
            }
        };
        [w, h]
    }

    #[must_use]
    pub fn anchor_position(&self, anchor: FloatingChatAnchor, width: f32, height: f32) -> [f32; 2] {
        let [slot_w, slot_h] = self.effective_slot_size();
        let m = FLOATING_CHAT_MARGIN;
        let max_x = (slot_w - width - m).max(m);
        let max_y = (slot_h - height - m).max(m);
        let mid_x = ((slot_w - width) * 0.5).clamp(m, max_x);
        let mid_y = ((slot_h - height) * 0.5).clamp(m, max_y);
        match anchor {
            FloatingChatAnchor::TopLeft => [m, m],
            FloatingChatAnchor::TopRight => [max_x, m],
            FloatingChatAnchor::LeftCenter => [m, mid_y],
            FloatingChatAnchor::RightCenter => [max_x, mid_y],
            FloatingChatAnchor::BottomLeft => [m, max_y],
            FloatingChatAnchor::BottomCenter => [mid_x, max_y],
            FloatingChatAnchor::BottomRight => [max_x, max_y],
        }
    }

    #[must_use]
    pub fn clamp_pos(&self, pos: [f32; 2], width: f32, height: f32) -> [f32; 2] {
        let [slot_w, slot_h] = self.effective_slot_size();
        let m = FLOATING_CHAT_MARGIN;
        let max_x = (slot_w - width - m).max(m);
        let max_y = (slot_h - height - m).max(m);
        [pos[0].clamp(m, max_x), pos[1].clamp(m, max_y)]
    }

    #[must_use]
    pub fn resolved_position(&self) -> [f32; 2] {
        let [w, h] = self.estimated_card_size();
        if let Some(pos) = self.drag_pos {
            self.clamp_pos(pos, w, h)
        } else {
            self.anchor_position(self.anchor, w, h)
        }
    }

    #[must_use]
    pub fn nearest_anchor(&self, pos: [f32; 2], width: f32, height: f32) -> FloatingChatAnchor {
        let mut best = self.anchor;
        let mut best_dist = f32::INFINITY;
        for candidate in FloatingChatAnchor::ALL {
            let [ax, ay] = self.anchor_position(candidate, width, height);
            let dx = pos[0] - ax;
            let dy = pos[1] - ay;
            let dist = dx * dx + dy * dy;
            if dist < best_dist {
                best_dist = dist;
                best = candidate;
            }
        }
        best
    }

    #[must_use]
    pub fn is_top_anchored(&self) -> bool {
        matches!(
            self.anchor,
            FloatingChatAnchor::TopLeft | FloatingChatAnchor::TopRight
        )
    }

    /// Handles pointer drag on the floating chat grip or minimized orb.
    /// Returns `true` when pointer release happened within `< 4px` (a click rather than a drag).
    pub fn handle_drag(&mut self, dx: f32, dy: f32, phase: Phase) -> bool {
        let [w, h] = self.estimated_card_size();
        match phase {
            Phase::Down => {
                let origin = self.resolved_position();
                self.drag_origin = Some(origin);
                self.drag_pos = Some(origin);
                false
            }
            Phase::Move => {
                let origin = self.drag_origin.unwrap_or_else(|| self.resolved_position());
                let moved = (dx * dx + dy * dy).sqrt() >= FLOATING_CHAT_DRAG_CLICK_EPS;
                if moved {
                    self.menu_open = false;
                }
                self.drag_pos = Some(self.clamp_pos([origin[0] + dx, origin[1] + dy], w, h));
                false
            }
            Phase::Up => {
                let origin = self
                    .drag_origin
                    .take()
                    .unwrap_or_else(|| self.resolved_position());
                let dist = (dx * dx + dy * dy).sqrt();
                let final_pos = self.clamp_pos([origin[0] + dx, origin[1] + dy], w, h);
                self.drag_pos = None;
                if dist < FLOATING_CHAT_DRAG_CLICK_EPS {
                    true
                } else {
                    self.anchor = self.nearest_anchor(final_pos, w, h);
                    false
                }
            }
        }
    }
}

pub struct WorkbenchState {
    pub open: bool,
    pub maximized: bool,
    pub width: f32,
    pub width_user_customized: bool,
    pub rendered_width: f32,
    pub preferred_width: Option<f32>,
    pub full_view_chat: FullViewChatState,
    pub tabs: Vec<WorkbenchTab>,
    pub active_tab_id: Option<String>,
    pub recently_closed: Vec<WorkbenchTab>,
    pub add_menu_open: bool,
    pub new_tab_query: TextEdit,
    pub next_new_tab_seq: usize,
    pub browser_url_edit: TextEdit,
    pub browser_probe: Arc<Mutex<LocalPreviewProbeStatus>>,
    pub browser_probe_snapshot: LocalPreviewProbeStatus,
    pub browser_pane: BrowserPaneState,
    pub computer_use_pane: ComputerUsePaneState,
    pub files: WorkspaceFilesState,
    parked_drafts: HashMap<PathBuf, HashMap<String, crate::workspace_fs::FileDraft>>,
    pub terminals: HashMap<usize, TerminalViewState>,
    pub diff_state: DiffState,
    pub diff_scope: WorkbenchDiffScope,
    pub diff_has_session_checkpoints: bool,
    pub diff_base_checkpoint_id: Option<String>,
    pub diff_to_checkpoint_id: Option<String>,
    pub diff_base_picker_open: bool,
    pub browser_more_menu_open: bool,
    pub pending_diff_scroll_path: Option<String>,
    pub pending_diff_scroll_awaiting_load: bool,
    pub diff_file_count: usize,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub diff_is_live_git: bool,
    pub checkpoints: Vec<CheckpointItem>,
    pub confirming_checkpoint_id: Option<String>,
    pub next_terminal_seq: usize,
    pub workspace_git_request: Option<uuid::Uuid>,
    pub diff_notice: Option<String>,
}

pub struct BotWorkbench {
    pub host_id: HostId,
    pub bot_id: pigcode_protocol::BotId,
    pub thread_id: ThreadId,
    pub worktree_id: Option<WorktreeId>,
    pub home_dir: Option<PathBuf>,
    pub topic_dir: Option<PathBuf>,
    pub remote_home_label: Option<String>,
    pub home_entries: Vec<crate::workspace_fs::DirEntryInfo>,
    pub topic_entries: Vec<crate::workspace_fs::DirEntryInfo>,
    pub topic_search: TextEdit,
    pub panel: WorkbenchState,
    pub diff_request_id: Option<uuid::Uuid>,
    pub diff_error: Option<String>,
}

impl WorkbenchState {
    pub fn sample() -> Self {
        let files = WorkspaceFilesState::default();
        let initial_file = files
            .selected_path
            .clone()
            .unwrap_or_else(|| "README.md".into());
        let initial_file_name = initial_file
            .rsplit('/')
            .next()
            .unwrap_or(&initial_file)
            .to_owned();

        // Preview scenes use stable fixtures. Live Git runs on the bridge.
        let mut diff_state = DiffState::new(parse_diff(SAMPLE_DIFF_PATCH));
        let (diff_file_count, diff_added, diff_removed) = diff_stats(&diff_state);
        diff_state.set_mode(DiffMode::Unified);

        let diff_badge = (diff_file_count > 0).then(|| diff_file_count.to_string());

        Self {
            open: true,
            maximized: false,
            width: WORKBENCH_DEFAULT_W,
            width_user_customized: false,
            rendered_width: WORKBENCH_DEFAULT_W,
            preferred_width: None,
            full_view_chat: FullViewChatState::default(),
            tabs: vec![
                WorkbenchTab {
                    id: "tab:files".into(),
                    kind: WorkbenchTabKind::Files,
                    title: "文件".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                },
                WorkbenchTab {
                    id: "tab:diff".into(),
                    kind: WorkbenchTabKind::Diff,
                    title: "改动".into(),
                    badge: diff_badge,
                    closable: true,
                    preview: false,
                },
                WorkbenchTab {
                    id: format!("tab:file:{initial_file}"),
                    kind: WorkbenchTabKind::FilePreview(initial_file),
                    title: initial_file_name,
                    badge: None,
                    closable: true,
                    preview: true,
                },
            ],
            active_tab_id: Some("tab:files".into()),
            recently_closed: Vec::new(),
            add_menu_open: false,
            new_tab_query: TextEdit::new(""),
            next_new_tab_seq: 1,
            browser_url_edit: TextEdit::new(""),
            browser_probe: Arc::new(Mutex::new(LocalPreviewProbeStatus::Idle)),
            browser_probe_snapshot: LocalPreviewProbeStatus::Idle,
            browser_pane: BrowserPaneState::default(),
            computer_use_pane: ComputerUsePaneState::default(),
            files,
            parked_drafts: HashMap::new(),
            terminals: HashMap::new(),
            diff_state,
            diff_scope: WorkbenchDiffScope::Session,
            diff_has_session_checkpoints: true,
            diff_base_checkpoint_id: None,
            diff_to_checkpoint_id: None,
            diff_base_picker_open: false,
            browser_more_menu_open: false,
            pending_diff_scroll_path: None,
            pending_diff_scroll_awaiting_load: false,
            diff_file_count,
            diff_added,
            diff_removed,
            diff_is_live_git: false,
            checkpoints: vec![
                CheckpointItem {
                    id: "cp_final_1".into(),
                    phase: CheckpointPhase::Final,
                    label: Some("重构桌面工作台与多标签布局".into()),
                    created_at: "刚刚".into(),
                },
                CheckpointItem {
                    id: "cp_manual_1".into(),
                    phase: CheckpointPhase::Manual,
                    label: Some("修改分割器与焦点边框前".into()),
                    created_at: "14:20".into(),
                },
                CheckpointItem {
                    id: "cp_base_1".into(),
                    phase: CheckpointPhase::Baseline,
                    label: None,
                    created_at: "13:05".into(),
                },
            ],
            confirming_checkpoint_id: None,
            next_terminal_seq: 1,
            workspace_git_request: None,
            diff_notice: None,
        }
    }

    /// Lightweight clean workbench state for live Host startup (no eager disk/git I/O, no mock
    /// diffs, zero pre-seeded tabs — opening an empty panel spawns a monochrome `"新标签页"`).
    #[must_use]
    pub fn empty_live() -> Self {
        let mut diff_state = DiffState::new(parse_diff(""));
        diff_state.set_mode(DiffMode::Unified);
        Self {
            open: false,
            maximized: false,
            width: WORKBENCH_DEFAULT_W,
            width_user_customized: false,
            rendered_width: WORKBENCH_DEFAULT_W,
            preferred_width: None,
            full_view_chat: FullViewChatState::default(),
            tabs: Vec::new(),
            active_tab_id: None,
            recently_closed: Vec::new(),
            add_menu_open: false,
            new_tab_query: TextEdit::new(""),
            next_new_tab_seq: 1,
            browser_url_edit: TextEdit::new(""),
            browser_probe: Arc::new(Mutex::new(LocalPreviewProbeStatus::Idle)),
            browser_probe_snapshot: LocalPreviewProbeStatus::Idle,
            browser_pane: BrowserPaneState::default(),
            computer_use_pane: ComputerUsePaneState::default(),
            files: WorkspaceFilesState::empty(),
            parked_drafts: HashMap::new(),
            terminals: HashMap::new(),
            diff_state,
            diff_scope: WorkbenchDiffScope::Session,
            diff_has_session_checkpoints: false,
            diff_base_checkpoint_id: None,
            diff_to_checkpoint_id: None,
            diff_base_picker_open: false,
            browser_more_menu_open: false,
            pending_diff_scroll_path: None,
            pending_diff_scroll_awaiting_load: false,
            diff_file_count: 0,
            diff_added: 0,
            diff_removed: 0,
            diff_is_live_git: true,
            checkpoints: Vec::new(),
            confirming_checkpoint_id: None,
            next_terminal_seq: 1,
            workspace_git_request: None,
            diff_notice: None,
        }
    }

    pub fn restore_persisted_layout(&mut self, layout: PersistedWorkbenchLayout) {
        let mut seen_ids = HashSet::with_capacity(layout.tabs.len());
        let mut tabs = Vec::with_capacity(layout.tabs.len());
        for tab in layout.tabs {
            if tab.id.trim().is_empty() || !seen_ids.insert(tab.id.clone()) {
                continue;
            }
            if let WorkbenchTabKind::Terminal(seq) = tab.kind {
                self.terminals.entry(seq).or_default();
                self.next_terminal_seq = self.next_terminal_seq.max(seq.saturating_add(1));
            }
            if let Some(seq) = tab
                .id
                .strip_prefix("tab:new:")
                .and_then(|s| s.parse::<usize>().ok())
            {
                self.next_new_tab_seq = self.next_new_tab_seq.max(seq.saturating_add(1));
            }
            tabs.push(tab);
        }
        if tabs.is_empty() {
            return;
        }
        self.active_tab_id = layout
            .active_tab_id
            .filter(|aid| tabs.iter().any(|t| t.id == *aid))
            .or_else(|| tabs.first().map(|t| t.id.clone()));
        self.tabs = tabs;
    }

    pub fn active_tab(&self) -> Option<&WorkbenchTab> {
        let id = self.active_tab_id.as_deref()?;
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn select_tab(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id).cloned() {
            let is_browser = tab.kind == WorkbenchTabKind::Browser;
            if let WorkbenchTabKind::FilePreview(path) = &tab.kind {
                let p = path.clone();
                self.files.ensure_loaded(&p);
            }
            if is_browser {
                if let Some(cef_tab_id) = tab.id.strip_prefix("tab:browser:") {
                    self.browser_pane.switch_webpage_tab(cef_tab_id);
                    let active_url = self.browser_pane.url.trim().to_owned();
                    if !active_url.is_empty() && active_url != "about:blank" {
                        self.browser_url_edit.replace_text(&active_url);
                    }
                }
            } else {
                self.browser_pane.handle_focus_change(false);
            }
            self.active_tab_id = Some(id.to_owned());
            self.full_view_chat.surface = FullViewSurface::SidePane;
            self.open = true;
        }
    }

    pub fn promote_preview(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.preview = false;
        }
    }

    /// Opens a fresh `"新标签页"` launcher tab and resets its search/URL input.
    pub fn open_new_tab(&mut self) {
        self.browser_pane.handle_focus_change(false);
        let seq = self.next_new_tab_seq;
        self.next_new_tab_seq += 1;
        let id = format!("tab:new:{seq}");
        self.new_tab_query.replace_text("");
        self.add_menu_open = false;
        self.open = true;
        self.active_tab_id = Some(id.clone());
        self.tabs.push(WorkbenchTab {
            id,
            kind: WorkbenchTabKind::NewTab,
            title: "新标签页".into(),
            badge: None,
            closable: true,
            preview: false,
        });
    }

    /// Launches `tab` by replacing the currently active `"新标签页"` tab in-place (or focusing an
    /// already-open singleton tab and closing the `"新标签页"`), falling back to `open_or_focus`
    /// when the active tab is not a `NewTab`.
    pub fn open_or_replace_new_tab(&mut self, tab: WorkbenchTab) {
        if tab.kind != WorkbenchTabKind::Browser {
            self.browser_pane.handle_focus_change(false);
        }
        self.open = true;
        self.add_menu_open = false;
        self.full_view_chat.surface = FullViewSurface::SidePane;
        if let WorkbenchTabKind::FilePreview(ref path) = tab.kind {
            self.files.ensure_loaded(path);
        }
        let active_new_idx = self.active_tab_id.as_deref().and_then(|aid| {
            self.tabs
                .iter()
                .position(|t| t.id == aid && matches!(t.kind, WorkbenchTabKind::NewTab))
        });
        if let Some(new_idx) = active_new_idx {
            if let Some(existing_idx) = self.tabs.iter().position(|t| t.id == tab.id) {
                let existing_id = self.tabs[existing_idx].id.clone();
                self.tabs.remove(new_idx);
                self.active_tab_id = Some(existing_id);
                return;
            }
            self.tabs[new_idx] = tab.clone();
            self.active_tab_id = Some(tab.id);
            return;
        }
        self.open_or_focus(tab);
    }

    pub fn open_or_focus(&mut self, tab: WorkbenchTab) {
        if tab.kind != WorkbenchTabKind::Browser {
            self.browser_pane.handle_focus_change(false);
        }
        self.open = true;
        self.full_view_chat.surface = FullViewSurface::SidePane;
        if let WorkbenchTabKind::FilePreview(ref path) = tab.kind {
            self.files.ensure_loaded(path);
        }
        if let Some(existing) = self.tabs.iter().find(|t| t.id == tab.id) {
            self.active_tab_id = Some(existing.id.clone());
            return;
        }
        // A draft outlives a transient preview. Promote it before reusing
        // the preview slot so it remains reachable from the tab bar.
        for existing in &mut self.tabs {
            if existing.preview
                && let WorkbenchTabKind::FilePreview(path) = &existing.kind
                && self.files.is_dirty(path)
            {
                existing.preview = false;
            }
        }
        if tab.preview
            && let Some(pos) = self.tabs.iter().position(|t| t.preview)
        {
            self.tabs[pos] = tab.clone();
            self.active_tab_id = Some(tab.id);
            return;
        }
        self.active_tab_id = Some(tab.id.clone());
        self.tabs.push(tab);
    }

    pub fn open_file_preview(&mut self, path: &str, pin: bool) {
        self.files.select_file(path);
        let file_name = path.rsplit('/').next().unwrap_or(path);
        self.open_or_replace_new_tab(WorkbenchTab {
            id: format!("tab:file:{path}"),
            kind: WorkbenchTabKind::FilePreview(path.to_owned()),
            title: file_name.to_owned(),
            badge: None,
            closable: true,
            preview: !pin && !self.files.is_dirty(path),
        });
    }

    /// Publish a terminal only after its backend is ready.
    pub(crate) fn add_terminal_tab(&mut self, term: TerminalViewState) -> usize {
        let seq = self.next_terminal_seq;
        self.next_terminal_seq += 1;
        self.terminals.insert(seq, term);
        let id = format!("tab:terminal:{seq}");
        self.open_or_replace_new_tab(WorkbenchTab {
            id,
            kind: WorkbenchTabKind::Terminal(seq),
            title: format!("终端 {seq}"),
            badge: None,
            closable: true,
            preview: false,
        });
        seq
    }

    pub fn close_tab(&mut self, id: &str) {
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let removed = self.tabs.remove(idx);
        if let WorkbenchTabKind::Terminal(seq) = removed.kind {
            self.terminals.remove(&seq);
        }
        if removed.kind == WorkbenchTabKind::Browser
            && let Some(cef_tab_id) = removed.id.strip_prefix("tab:browser:")
        {
            self.browser_pane.close_or_detach_workbench_tab(cef_tab_id);
        }
        if !matches!(removed.kind, WorkbenchTabKind::NewTab) {
            self.recently_closed.push(removed);
            if self.recently_closed.len() > RECENTLY_CLOSED_LIMIT {
                self.recently_closed.remove(0);
            }
        }
        if self.tabs.is_empty() {
            self.open = false;
            self.maximized = false;
            self.full_view_chat.surface = FullViewSurface::SidePane;
            self.full_view_chat.menu_open = false;
            self.add_menu_open = false;
            self.active_tab_id = None;
            self.browser_pane.handle_focus_change(false);
            return;
        }
        if self.active_tab_id.as_deref() == Some(id) {
            let next_idx = idx.min(self.tabs.len().saturating_sub(1));
            self.active_tab_id = self.tabs.get(next_idx).map(|t| t.id.clone());
            if let Some(next_tab) = self.active_tab().cloned() {
                if next_tab.kind == WorkbenchTabKind::Browser {
                    if let Some(cef_tab_id) = next_tab.id.strip_prefix("tab:browser:") {
                        self.browser_pane.switch_webpage_tab(cef_tab_id);
                    }
                } else {
                    self.browser_pane.handle_focus_change(false);
                }
            } else {
                self.browser_pane.handle_focus_change(false);
            }
        }
    }

    pub fn apply_patch_text(&mut self, patch_text: &str, is_live_git: bool) {
        let mode = self.diff_state.mode();
        let mut next = DiffState::new(parse_diff(patch_text));
        let (files, added, removed) = diff_stats(&next);
        next.set_mode(mode);
        next.set_wrap(self.diff_state.wrap());
        self.diff_notice = None;
        self.diff_state = next;
        self.diff_added = added;
        self.diff_removed = removed;
        self.diff_is_live_git = is_live_git;
        self.set_diff_file_count(files);
    }

    fn set_diff_file_count(&mut self, files: usize) {
        self.diff_file_count = files;
        if let Some(diff_tab) = self
            .tabs
            .iter_mut()
            .find(|t| matches!(t.kind, WorkbenchTabKind::Diff))
        {
            diff_tab.badge = (files > 0).then(|| files.to_string());
        }
    }

    pub fn refresh_diff(&mut self, result: Result<crate::workspace_fs::WorkspaceGitDiff, String>) {
        match result {
            Ok(diff) => {
                self.apply_patch_text(&diff.patch, true);
                if diff.truncated {
                    let shown = self.diff_file_count;
                    self.set_diff_file_count(diff.total_files);
                    self.diff_notice = Some(format!(
                        "已预览 {shown} / {} 个文件，增删行数仅统计已显示的内容。",
                        diff.total_files
                    ));
                }
            }
            Err(message) => self.diff_notice = Some(message),
        }
    }

    /// Switches the workbench root directory and clears stale file-preview tabs + diff without
    /// spawning synchronous `git` processes on the UI thread. Returns `true` if root changed.
    pub fn switch_workspace_root_deferred_diff(&mut self, root: PathBuf) -> bool {
        if self.files.root == root {
            return false;
        }
        let explorer_open = self.files.explorer_open;
        let explorer_width = self.files.explorer_width;
        let markdown_preview = self.files.markdown_preview;
        let wrap_lines = self.files.wrap_lines;
        let wake_cb = self.files.wake_cb();
        // Only retain unsaved edits while switching projects. Directory
        // indexes, file contents, image decoders and watchers stay disposable.
        let mut drafts = std::mem::take(&mut self.files.drafts);
        drafts.retain(|_, draft| draft.dirty);
        if !drafts.is_empty() && !self.files.root.as_os_str().is_empty() {
            self.parked_drafts.insert(self.files.root.clone(), drafts);
        }
        let mut next_files = if root.as_os_str().is_empty() {
            WorkspaceFilesState::empty()
        } else {
            WorkspaceFilesState::from_root(root)
        };
        next_files.explorer_open = explorer_open;
        next_files.explorer_width = explorer_width;
        next_files.markdown_preview = markdown_preview;
        next_files.wrap_lines = wrap_lines;
        if let Some(cb) = wake_cb {
            next_files.attach_wake_cb(cb);
        }
        self.files = next_files;
        self.new_tab_query.clear();
        self.tabs
            .retain(|t| !matches!(t.kind, WorkbenchTabKind::FilePreview(_)));
        self.recently_closed
            .retain(|t| !matches!(t.kind, WorkbenchTabKind::FilePreview(_)));
        if let Some(drafts) = self.parked_drafts.remove(&self.files.root) {
            self.files.drafts = drafts;
            let mut paths = self.files.drafts.keys().cloned().collect::<Vec<_>>();
            paths.sort();
            for path in paths {
                self.files.ensure_loaded(&path);
                if let Some(draft) = self.files.drafts.get_mut(&path) {
                    draft.edit.focused = false;
                }
                self.files.editing_paths.insert(path.clone());
                self.tabs.push(WorkbenchTab {
                    id: format!("tab:file:{path}"),
                    title: path.rsplit('/').next().unwrap_or(&path).to_owned(),
                    kind: WorkbenchTabKind::FilePreview(path),
                    closable: true,
                    badge: None,
                    preview: false,
                });
            }
        }
        if let Some(active) = self.active_tab_id.as_deref()
            && !self.tabs.iter().any(|t| t.id == active)
        {
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
        }
        self.workspace_git_request = None;
        self.apply_patch_text("", true);
        true
    }

    /// Clears showcase mock diffs, preview tabs, and checkpoints when attaching a live Host.
    pub fn clear_for_live_boot(&mut self) {
        self.parked_drafts.clear();
        self.workspace_git_request = None;
        self.checkpoints.clear();
        self.confirming_checkpoint_id = None;
        self.tabs
            .retain(|t| !matches!(t.kind, WorkbenchTabKind::FilePreview(_)));
        if let Some(active) = self.active_tab_id.as_deref()
            && !self.tabs.iter().any(|t| t.id == active)
        {
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
        }
        self.apply_patch_text("", true);
    }
}

/// Filter pills inside the `⌘K` command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PaletteFilter {
    #[default]
    All,
    Threads,
    Projects,
    Commands,
}

impl PaletteFilter {
    pub const ALL: &'static [Self] = &[Self::All, Self::Threads, Self::Projects, Self::Commands];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Threads => "会话",
            Self::Projects => "项目",
            Self::Commands => "命令",
        }
    }

    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Threads,
            Self::Threads => Self::Projects,
            Self::Projects => Self::Commands,
            Self::Commands => Self::All,
        }
    }
}

pub struct CommandPaletteState {
    pub open: bool,
    pub query: TextEdit,
    pub filter: PaletteFilter,
    pub selected: usize,
}

impl Default for CommandPaletteState {
    fn default() -> Self {
        Self {
            open: false,
            query: TextEdit::new(""),
            filter: PaletteFilter::All,
            selected: 0,
        }
    }
}

/// Windows / Linux cascading hamburger app menu state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppSubmenu {
    File,
    Edit,
    View,
    Window,
    Help,
}

#[derive(Debug, Default)]
pub struct AppMenuState {
    pub open: bool,
    pub submenu: Option<AppSubmenu>,
}

/// Curated 6-color Agent instance accent palette (RFC 06 §4.2).
pub const AGENT_ACCENT_PALETTE: &[(&str, &str)] = &[
    ("#2563EB", "蓝"),
    ("#16A34A", "绿"),
    ("#EA580C", "橙"),
    ("#DC2626", "红"),
    ("#7C3AED", "紫"),
    ("#0891B2", "青"),
];

/// Agent model row inside Settings -> Agent -> 模型管理.
#[derive(Debug, Clone)]
pub struct AgentModelItem {
    pub id: String,
    pub display_name: String,
    pub is_default: bool,
    pub enabled: bool,
    pub is_custom: bool,
    pub context_window: Option<u32>,
    pub efforts: Vec<ModelEffortOption>,
    pub default_effort: Option<String>,
}

pub(crate) fn sample_effort_options(levels: &[&str]) -> Vec<ModelEffortOption> {
    levels
        .iter()
        .map(|&v| {
            let label = match v {
                "none" => "None",
                "minimal" => "Minimal",
                "low" => "Low",
                "medium" => "Medium",
                "high" => "High",
                "xhigh" => "Extra High",
                "max" => "Max",
                other => other,
            };
            ModelEffortOption {
                value: v.to_owned(),
                label: label.to_owned(),
            }
        })
        .collect()
}

/// Concrete Agent instance item inside Settings -> Agent (T3 Code per-instance model).
#[derive(Debug, Clone, Default)]
pub struct AgentConfigItem {
    pub driver_kind: Option<String>,
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub installed: bool,
    pub enabled: bool,
    pub origin: Option<AgentInstanceOrigin>,
    pub version: Option<String>,
    pub status_message: Option<String>,
    pub auth_state: Option<AgentAuthState>,
    pub auth_summary: Option<String>,
    pub can_sign_in: bool,
    pub can_sign_out: bool,
    pub accent_color: Option<String>,
    pub preset_id: Option<String>,
    pub registry_id: Option<String>,
    pub registry_version: Option<String>,
    pub custom_models: Vec<String>,
    pub hidden_models: Vec<String>,
    pub customized: bool,
    pub resolved_binary_path: Option<String>,
    pub has_api_key: bool,
    pub install_hint: Option<String>,
    pub binary_path: String,
    pub config_dir: String,
    pub shadow_home: Option<String>,
    pub gcp_project: Option<String>,
    pub gcp_location: Option<String>,
    pub default_model_id: Option<String>,
    pub models: Vec<AgentModelItem>,
    pub config_summary: Option<AgentConfigSummary>,
    pub version_info: Option<AgentVersionInfo>,
    pub usage_limits: Option<AgentUsageLimits>,
    pub local_usage: Option<AgentLocalUsageSummary>,
}

/// Active step inside the T3 Code step-by-step `添加 Agent` modal wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddAgentWizardStep {
    #[default]
    SelectType,
    Identity,
    AuthConfig,
    Authenticate,
}

/// Secondary tab inside Step 1's collapsible `更多来源（官方 ACP 目录 / 自定义命令）` drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AddAgentMoreSourceTab {
    #[default]
    OfficialRegistry,
    ManualId,
    CustomCommand,
}

/// State for the `添加 Agent` wizard.
#[derive(Debug, Clone, Default)]
pub struct AddAgentWizardState {
    pub open: bool,
    pub step: AddAgentWizardStep,
    /// Collapsible `更多来源（官方 ACP 目录 / 自定义命令）` disclosure on Step 1.
    pub more_sources_open: bool,
    pub more_sources_tab: AddAgentMoreSourceTab,
    /// Collapsed `> 自定义配置目录（可选）` disclosure on Step 3 (OAuth modes).
    pub custom_dir_open: bool,
    /// Newly created instance ID when advancing from Step 3 -> Step 4 (`登录认证`).
    pub created_instance_id: Option<String>,
    /// True in live mode between `agent.configure` dispatch and `AgentConfigured` hydration.
    pub awaiting_creation: bool,
}

/// First-class Agent provider types supported by the T3 multi-instance wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MultiInstanceProvider {
    #[default]
    Codex,
    Claude,
    GrokBuild,
    OpenCode,
    Antigravity,
    Muse,
    Pi,
    Fx,
    Kiro,
    Acp,
}

impl MultiInstanceProvider {
    pub const GRID_ORDER: [Self; 4] =
        [Self::Claude, Self::Antigravity, Self::Codex, Self::OpenCode];

    #[must_use]
    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Claude => "Anthropic",
            Self::Antigravity => "Google",
            Self::Codex => "OpenAI",
            Self::OpenCode => "OpenCode",
            Self::GrokBuild => "Grok Build",
            Self::Kiro => "抢先体验",
            Self::Fx => "fx",
            Self::Pi => "Pi",
            Self::Muse => "Muse Code",
            Self::Acp => "ACP",
        }
    }
    #[must_use]
    pub fn display_name(self) -> &'static str {
        self.definition().label
    }
    #[must_use]
    pub fn short_name(self) -> &'static str {
        self.display_name()
    }
    /// The legacy host uses OpenCode through the ACP adapter.
    #[must_use]
    pub fn agent_id(self) -> &'static str {
        if self == Self::OpenCode {
            "acp"
        } else {
            self.definition().adapter
        }
    }
    #[must_use]
    pub const fn preset_id(self) -> Option<&'static str> {
        match self {
            Self::Antigravity => Some("antigravity-acp"),
            Self::OpenCode => Some("opencode-acp"),
            _ => None,
        }
    }

    #[must_use]
    pub fn default_agent_slot(self) -> Option<DefaultAgentSlot> {
        DefaultAgentSlot::ALL
            .into_iter()
            .find(|slot| slot.agent_id == self.agent_id() && slot.preset_id == self.preset_id())
    }

    #[must_use]
    pub fn slug_prefix(self) -> &'static str {
        self.definition().default_id.unwrap_or("acpRegistry")
    }
    #[must_use]
    pub fn brand_id(self) -> &'static str {
        crate::ui::icons::driver_key(self.agent_id(), Some(self.driver_kind()))
    }

    #[must_use]
    pub const fn config_dir_hint(self) -> (&'static str, &'static str) {
        match self {
            Self::Claude => (
                "CLAUDE_CONFIG_DIR",
                "可选：独立 CLAUDE_CONFIG_DIR（留空则使用本机默认目录）",
            ),
            Self::Codex => (
                "CODEX_HOME",
                "可选：独立 CODEX_HOME（留空则使用本机默认目录）",
            ),
            Self::OpenCode => (
                "OPENCODE_CONFIG_DIR",
                "可选：独立 OPENCODE_CONFIG_DIR（隔离模型与服务配置）",
            ),
            Self::Antigravity => (
                "--gemini-dir",
                "可选：独立 --gemini-dir 目录（隔离登录态与会话配置）",
            ),
            Self::Pi => ("PI_CODING_AGENT_DIR", "可选，使用独立的 Pi 配置目录"),
            _ => ("配置目录", "跟随所选主机"),
        }
    }

    #[must_use]
    pub const fn binary_placeholder(self) -> &'static str {
        match self {
            Self::Claude => "留空使用默认 claude",
            Self::Antigravity => "留空使用默认 agy",
            Self::OpenCode => "留空使用默认 opencode",
            Self::Pi => "pi",
            Self::Muse => "muse",
            Self::Kiro => "kiro-cli",
            Self::Fx => "fx",
            Self::GrokBuild => "node",
            Self::Acp => "可执行文件",

            Self::Codex => "留空使用默认 codex",
        }
    }

    #[must_use]
    pub fn from_agent(agent: &AgentConfigItem) -> Option<Self> {
        if let Some(kind) = agent.driver_kind.as_deref() {
            return Self::from_driver(kind).filter(|p| *p != Self::Acp);
        }
        Self::from_fields(
            &agent.agent_id,
            &agent.id,
            agent.preset_id.as_deref(),
            &agent.name,
        )
    }

    #[must_use]
    pub fn from_agent_option(agent: &AgentInstanceOption) -> Option<Self> {
        if let Some(kind) = agent.driver_kind.as_deref() {
            return Self::from_driver(kind).filter(|p| *p != Self::Acp);
        }
        Self::from_fields(
            &agent.agent_id,
            &agent.id,
            agent.preset_id.as_deref(),
            &agent.display_name,
        )
    }

    fn from_fields(agent_id: &str, id: &str, preset_id: Option<&str>, name: &str) -> Option<Self> {
        if agent_id.eq_ignore_ascii_case("claude") {
            return Some(Self::Claude);
        }
        if let Some(pid) = preset_id {
            let p = pid.to_ascii_lowercase();
            if p.contains("antigravity") || p.contains("agy") {
                return Some(Self::Antigravity);
            }
            if p.contains("opencode") {
                return Some(Self::OpenCode);
            }
            if p.contains("codex") {
                return Some(Self::Codex);
            }
            if p.contains("claude") {
                return Some(Self::Claude);
            }
        }
        match crate::ui::icons::detect_agent_brand(agent_id, Some(id), name) {
            Some(crate::ui::icons::AgentBrand::Claude) => Some(Self::Claude),
            Some(crate::ui::icons::AgentBrand::Antigravity) => Some(Self::Antigravity),
            Some(crate::ui::icons::AgentBrand::OpenCode) => Some(Self::OpenCode),
            Some(crate::ui::icons::AgentBrand::Codex) => Some(Self::Codex),
            _ => None,
        }
    }
}

/// Antigravity per-instance authentication method (maps directly to `authMethodId`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AntigravityAuthMode {
    #[default]
    OAuthPersonal,
    OAuthBusiness,
    GeminiApiKey,
    AgentPlatform,
}

impl AntigravityAuthMode {
    #[must_use]
    pub const fn auth_method_id(self) -> &'static str {
        match self {
            Self::OAuthPersonal => "oauth-personal",
            Self::OAuthBusiness => "oauth-business",
            Self::GeminiApiKey => "gemini-api-key",
            Self::AgentPlatform => "agent-platform",
        }
    }

    #[must_use]
    pub fn from_method_id(raw: Option<&str>) -> Self {
        match raw.map(str::trim).unwrap_or_default() {
            "oauth-business" => Self::OAuthBusiness,
            "gemini-api-key" => Self::GeminiApiKey,
            "agent-platform" => Self::AgentPlatform,
            _ => Self::OAuthPersonal,
        }
    }
}

/// Claude Code per-instance authentication mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClaudeAuthMode {
    #[default]
    OAuth,
    ApiKeyGateway,
}

/// Codex per-instance authentication mode in detail view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodexAuthMode {
    #[default]
    ChatGpt,
    ApiKeyGateway,
}

/// Codex per-instance authentication & isolation mode in `+ 添加 Agent -> 新建多开实例`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CodexCreateAuthMode {
    #[default]
    ChatGptShared,
    ChatGptIsolated,
    ApiKeyGateway,
}

/// Curated Claude API Key / Gateway quick presets `(id, label, default_base_url, secret_env_key)`.
pub const CLAUDE_GATEWAY_PRESETS: &[(&str, &str, &str, &str)] = &[
    ("anthropic", "Anthropic", "", "ANTHROPIC_API_KEY"),
    (
        "openrouter",
        "OpenRouter",
        "https://openrouter.ai/api",
        "ANTHROPIC_AUTH_TOKEN",
    ),
    (
        "deepseek",
        "DeepSeek",
        "https://api.deepseek.com/anthropic",
        "ANTHROPIC_AUTH_TOKEN",
    ),
    (
        "glm",
        "智谱",
        "https://open.bigmodel.cn/api/anthropic",
        "ANTHROPIC_AUTH_TOKEN",
    ),
    (
        "minimax",
        "MiniMax",
        "https://api.minimaxi.com/anthropic",
        "ANTHROPIC_AUTH_TOKEN",
    ),
    (
        "kimi",
        "Kimi",
        "https://api.moonshot.cn/anthropic",
        "ANTHROPIC_AUTH_TOKEN",
    ),
    ("custom", "自定义", "", "ANTHROPIC_AUTH_TOKEN"),
];

/// Infers the matching Claude gateway preset ID from a saved `ANTHROPIC_BASE_URL` and secret keys.
#[must_use]
pub fn detect_claude_gateway_preset(base_url: &str, secret_keys: &[String]) -> &'static str {
    let url = base_url.trim().to_ascii_lowercase();
    if url.is_empty() {
        if secret_keys
            .iter()
            .any(|k| k.eq_ignore_ascii_case("ANTHROPIC_API_KEY"))
        {
            return "anthropic";
        }
        return "custom";
    }
    if url.contains("openrouter.ai") {
        "openrouter"
    } else if url.contains("deepseek.com") {
        "deepseek"
    } else if url.contains("bigmodel.cn") || url.contains("zhipu") {
        "glm"
    } else if url.contains("minimaxi.com") || url.contains("minimax") {
        "minimax"
    } else if url.contains("moonshot.cn") || url.contains("kimi") {
        "kimi"
    } else {
        "custom"
    }
}

/// Active per-instance interactive sign-in flow state (`agent.authStart` -> `authRespond` / polling).
pub struct AgentAuthFlowUiState {
    pub instance_id: String,
    pub login_session_id: String,
    pub phase: AgentAuthPhase,
    pub auth_url: Option<String>,
    pub user_code: Option<String>,
    pub message: Option<String>,
    pub code_input: TextEdit,
    pub submitting: bool,
    /// Set when the user cancels while `agent.authStart` is still in-flight (`login_session_id`
    /// empty) so the returning session is immediately cancelled on the Host and never resurrects.
    pub cancel_requested: bool,
    pub error: Option<String>,
}

impl AgentAuthFlowUiState {
    #[must_use]
    pub fn starting(instance_id: impl Into<String>) -> Self {
        Self {
            instance_id: instance_id.into(),
            login_session_id: String::new(),
            phase: AgentAuthPhase::Starting,
            auth_url: None,
            user_code: None,
            message: None,
            code_input: TextEdit::new(""),
            submitting: false,
            cancel_requested: false,
            error: None,
        }
    }

    pub fn apply_status(&mut self, status: &AgentAuthStatusResult) {
        self.instance_id.clone_from(&status.instance_id);
        if !status.login_session_id.is_empty() {
            self.login_session_id.clone_from(&status.login_session_id);
        }
        self.phase = status.phase;
        if status.auth_url.is_some() {
            self.auth_url.clone_from(&status.auth_url);
        }
        if status.user_code.is_some() {
            self.user_code.clone_from(&status.user_code);
        }
        self.message.clone_from(&status.message);
        if !matches!(status.phase, AgentAuthPhase::Verifying) {
            self.submitting = false;
        }
        if status.phase == AgentAuthPhase::Failed {
            self.error = status.message.clone().or_else(|| Some("登录失败".into()));
        } else {
            self.error = None;
        }
    }
}

/// Inline editable detail draft for the currently selected Agent instance (auth, launch, env & naming).
pub struct AgentDetailDraft {
    pub claude_compaction: ClaudeCompactionDraft,
    pub server_url_edit: TextEdit,
    pub literal_args: Vec<TextEdit>,
    pub instance_id: String,
    pub display_name_edit: TextEdit,
    pub command_edit: TextEdit,
    pub args_edit: TextEdit,
    pub config_dir_edit: TextEdit,
    pub shadow_home_edit: TextEdit,
    pub auth_method_edit: TextEdit,
    pub antigravity_auth_mode: AntigravityAuthMode,
    pub claude_auth_mode: ClaudeAuthMode,
    pub codex_auth_mode: CodexAuthMode,
    pub claude_gateway_preset: String,
    pub auth_base_url_edit: TextEdit,
    pub auth_api_key_edit: TextEdit,
    pub gcp_project_edit: TextEdit,
    pub gcp_location_edit: TextEdit,
    pub auth_error: Option<String>,
    pub live_only: bool,
    pub env_rows: Vec<SecretKvRow>,
    pub original_secret_env_keys: Vec<String>,
    pub next_env_id: u64,
    pub advanced_open: bool,
    pub model_filter_edit: TextEdit,
    pub new_model_edit: TextEdit,
    pub error: Option<String>,
}

impl Default for AgentDetailDraft {
    fn default() -> Self {
        Self {
            claude_compaction: Default::default(),
            server_url_edit: TextEdit::default(),
            literal_args: Vec::new(),
            instance_id: String::new(),
            display_name_edit: TextEdit::new(""),
            command_edit: TextEdit::new(""),
            args_edit: TextEdit::new(""),
            config_dir_edit: TextEdit::new(""),
            shadow_home_edit: TextEdit::new(""),
            auth_method_edit: TextEdit::new(""),
            antigravity_auth_mode: AntigravityAuthMode::OAuthPersonal,
            claude_auth_mode: ClaudeAuthMode::OAuth,
            codex_auth_mode: CodexAuthMode::ChatGpt,
            claude_gateway_preset: "anthropic".into(),
            auth_base_url_edit: TextEdit::new(""),
            auth_api_key_edit: TextEdit::new(""),
            gcp_project_edit: TextEdit::new(""),
            gcp_location_edit: TextEdit::new(""),
            auth_error: None,
            live_only: false,
            env_rows: Vec::new(),
            original_secret_env_keys: Vec::new(),
            next_env_id: 1,
            advanced_open: false,
            model_filter_edit: TextEdit::new(""),
            new_model_edit: TextEdit::new(""),
            error: None,
        }
    }
}

/// Draft form for creating a new T3-style multi-instance Agent profile in `+ 添加 Agent`.
pub struct NewInstanceDraft {
    pub claude_compaction: ClaudeCompactionDraft,
    pub provider: MultiInstanceProvider,
    pub display_name_edit: TextEdit,
    pub instance_id_edit: TextEdit,
    /// A manual ID must not change when the label changes.
    pub custom_id_edited: bool,
    pub antigravity_auth_mode: AntigravityAuthMode,
    pub claude_auth_mode: ClaudeAuthMode,
    pub codex_auth_mode: CodexCreateAuthMode,
    pub claude_gateway_preset: String,
    pub auth_base_url_edit: TextEdit,
    pub auth_api_key_edit: TextEdit,
    pub gcp_project_edit: TextEdit,
    pub gcp_location_edit: TextEdit,
    pub accent_color: Option<String>,
    pub binary_path_edit: TextEdit,
    pub config_dir_edit: TextEdit,
    pub shadow_home_edit: TextEdit,
    pub server_url_edit: TextEdit,
    pub server_password_edit: TextEdit,
    pub args_edit: TextEdit,
    pub env_rows: Vec<SecretKvRow>,
    pub next_env_id: u64,
    pub advanced_open: bool,
    pub error: Option<String>,
}

impl NewInstanceDraft {
    #[must_use]
    pub fn for_provider(provider: MultiInstanceProvider) -> Self {
        Self {
            provider,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn supports_immediate_oauth(&self) -> bool {
        match self.provider {
            MultiInstanceProvider::Claude => matches!(self.claude_auth_mode, ClaudeAuthMode::OAuth),
            MultiInstanceProvider::Antigravity => {
                matches!(
                    self.antigravity_auth_mode,
                    AntigravityAuthMode::OAuthPersonal | AntigravityAuthMode::OAuthBusiness
                )
            }
            MultiInstanceProvider::Codex => matches!(
                self.codex_auth_mode,
                CodexCreateAuthMode::ChatGptShared | CodexCreateAuthMode::ChatGptIsolated
            ),
            _ => false,
        }
    }
}

impl Default for NewInstanceDraft {
    fn default() -> Self {
        Self {
            claude_compaction: Default::default(),
            provider: MultiInstanceProvider::Claude,
            display_name_edit: TextEdit::new(""),
            instance_id_edit: TextEdit::new(""),
            custom_id_edited: false,
            antigravity_auth_mode: AntigravityAuthMode::OAuthPersonal,
            claude_auth_mode: ClaudeAuthMode::OAuth,
            codex_auth_mode: CodexCreateAuthMode::ChatGptShared,
            claude_gateway_preset: "anthropic".into(),
            auth_base_url_edit: TextEdit::new(""),
            auth_api_key_edit: TextEdit::new(""),
            gcp_project_edit: TextEdit::new(""),
            gcp_location_edit: TextEdit::new(""),
            accent_color: None,
            binary_path_edit: TextEdit::new(""),
            config_dir_edit: TextEdit::new(""),
            shadow_home_edit: TextEdit::default(),
            server_url_edit: TextEdit::default(),
            server_password_edit: TextEdit::default(),
            args_edit: TextEdit::new(""),
            env_rows: vec![SecretKvRow::new(1, "", "", false, false)],
            next_env_id: 2,
            advanced_open: false,
            error: None,
        }
    }
}

/// Outbound desktop-to-remote-host pairing status shown in Settings -> Remote Hosts.
#[derive(Debug, Clone)]
pub enum RemotePairingBanner {
    Connecting,
    AwaitingApproval {
        host_name: String,
        verification_code: String,
    },
    Failed(String),
}

/// Which dropdown menu inside Settings -> 外观 is currently open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceMenuKind {
    ThemePreset,
    AccentPreset,
    ColorPicker(AppearanceHexField),
    UiFont,
    UiWeight,
    ContentFont,
    ContentWeight,
    CodeFont,
    CodeWeight,
}

/// Editable `#RRGGBB` color input fields in Settings -> 外观.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceHexField {
    Accent,
    Background,
    Foreground,
}

/// Editable numeric `px` font-size input fields in Settings -> 外观 -> 高级.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceFontSizeField {
    Ui,
    Content,
    Code,
}

/// Active modal dialog inside Settings -> 远程主机 (Orca-inspired progressive disclosure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteHostDialog {
    /// Add a remote Pigcode Host by pasting an access link (`pigcode://pair?v=1&d=...` or JSON).
    AddServer,
    /// Share this computer with another desktop or mobile device (QR code, link, active grants).
    ShareComputer,
    /// Safe confirmation dialog before disconnecting & removing a paired remote host.
    ConfirmRemove { host_id: String, host_name: String },
}

/// Reusable dynamic key-value row with optional secret flag (used by MCP Env/Headers & Custom ACP Env).
pub struct SecretKvRow {
    pub id: u64,
    pub key_edit: TextEdit,
    pub value_edit: TextEdit,
    pub is_secret: bool,
    pub has_existing_secret: bool,
    pub clear_existing_secret: bool,
    pub original_secret_key: Option<String>,
}

impl SecretKvRow {
    #[must_use]
    pub fn new(
        id: u64,
        key: &str,
        value: &str,
        is_secret: bool,
        has_existing_secret: bool,
    ) -> Self {
        Self {
            id,
            key_edit: TextEdit::new(key),
            value_edit: TextEdit::new(value),
            is_secret,
            has_existing_secret,
            clear_existing_secret: false,
            original_secret_key: has_existing_secret.then(|| key.to_owned()),
        }
    }

    pub fn renamed_secret(&self, is_header: bool) -> bool {
        self.original_secret_key.as_ref().is_some_and(|original| {
            let key = self.key_edit.text.trim();
            if is_header {
                !key.eq_ignore_ascii_case(original)
            } else {
                key != original
            }
        })
    }
}

/// Scope filter strip in Settings -> MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpScopeFilter {
    #[default]
    All,
    Global,
    Project,
}

/// Transport mode selector in the MCP add/edit form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum McpTransportChoice {
    #[default]
    Stdio,
    Http,
    Sse,
}

/// Active flat modal in Settings -> MCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpModal {
    Editor,
    ImportJson,
    ConfirmDelete {
        id: String,
        name: String,
        host_id: String,
    },
}

pub struct McpEditorDraft {
    pub editing_id: Option<String>,
    pub name_edit: TextEdit,
    pub scope_is_project: bool,
    pub project_id: Option<String>,
    pub transport: McpTransportChoice,
    pub command_edit: TextEdit,
    pub args_edit: TextEdit,
    pub cwd_edit: TextEdit,
    pub url_edit: TextEdit,
    pub kv_rows: Vec<SecretKvRow>,
    /// Sealed secret keys loaded when editing an existing server so `×`-removed or renamed keys
    /// explicitly send `""` to Host instead of being silently preserved.
    pub original_secret_keys: Vec<String>,
    pub next_kv_id: u64,
    pub enabled: bool,
    pub error: Option<String>,
    /// Stdio environment and HTTP/SSE headers are separate editing contexts.
    pub inactive_kv_rows: Vec<SecretKvRow>,
    pub pending_request: Option<uuid::Uuid>,
}

impl Default for McpEditorDraft {
    fn default() -> Self {
        Self {
            editing_id: None,
            name_edit: TextEdit::new(""),
            scope_is_project: false,
            project_id: None,
            transport: McpTransportChoice::Stdio,
            command_edit: TextEdit::new(""),
            args_edit: TextEdit::new(""),
            cwd_edit: TextEdit::new(""),
            url_edit: TextEdit::new(""),
            kv_rows: Vec::new(),
            original_secret_keys: Vec::new(),
            next_kv_id: 1,
            enabled: true,
            error: None,
            inactive_kv_rows: Vec::new(),
            pending_request: None,
        }
    }
}

pub struct McpImportDraft {
    pub scope_is_project: bool,
    pub project_id: Option<String>,
    pub overwrite: bool,
    pub json_edit: TextEdit,
    pub error: Option<String>,
    pub pending_request: Option<uuid::Uuid>,
}

impl Default for McpImportDraft {
    fn default() -> Self {
        Self {
            scope_is_project: false,
            project_id: None,
            overwrite: false,
            json_edit: TextEdit::new(""),
            error: None,
            pending_request: None,
        }
    }
}

/// Filter strip in Settings -> Skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SkillsFilter {
    #[default]
    All,
    GlobalManaged,
    ProjectSkills,
    ExternalDiscovered,
}

pub struct SkillEditorDraft {
    pub open: bool,
    pub editing_id: Option<String>,
    pub editable: bool,
    pub preview_mode: bool,
    pub scope_is_project: bool,
    pub project_id: Option<String>,
    pub name_edit: TextEdit,
    pub slug_edit: TextEdit,
    pub slug_touched: bool,
    pub desc_edit: TextEdit,
    pub body_edit: TextEdit,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub files: Vec<String>,
    pub path: Option<String>,
    pub source: Option<SkillSource>,
    pub error: Option<String>,
}

impl Default for SkillEditorDraft {
    fn default() -> Self {
        Self {
            open: false,
            editing_id: None,
            editable: true,
            preview_mode: false,
            scope_is_project: false,
            project_id: None,
            name_edit: TextEdit::new(""),
            slug_edit: TextEdit::new(""),
            slug_touched: false,
            desc_edit: TextEdit::new(""),
            body_edit: TextEdit::new(""),
            license: None,
            compatibility: None,
            metadata: BTreeMap::new(),
            files: Vec::new(),
            path: None,
            source: None,
            error: None,
        }
    }
}

pub struct SkillImportDraft {
    pub open: bool,
    pub source_path_edit: TextEdit,
    pub scope_is_project: bool,
    pub project_id: Option<String>,
    pub overwrite: bool,
    pub error: Option<String>,
}

impl Default for SkillImportDraft {
    fn default() -> Self {
        Self {
            open: false,
            source_path_edit: TextEdit::new(""),
            scope_is_project: false,
            project_id: None,
            overwrite: false,
            error: None,
        }
    }
}

pub struct CustomAcpDraft {
    pub open: bool,
    pub editing_instance_id: Option<String>,
    pub default_model_id: Option<String>,
    pub preset_id: Option<String>,
    pub display_name_edit: TextEdit,
    pub command_edit: TextEdit,
    pub args_edit: TextEdit,
    pub config_dir_edit: TextEdit,
    pub auth_method_edit: TextEdit,
    pub live_only: bool,
    pub env_rows: Vec<SecretKvRow>,
    /// Sealed `secretEnv` keys present when editing an existing ACP instance so removed/renamed
    /// keys explicitly emit `""` in `secretEnv` patch.
    pub original_secret_env_keys: Vec<String>,
    pub next_env_id: u64,
    pub probing: bool,
    pub probe_result: Option<AcpProbeResult>,
    pub error: Option<String>,
}

impl Default for CustomAcpDraft {
    fn default() -> Self {
        Self {
            open: false,
            editing_instance_id: None,
            default_model_id: None,
            preset_id: None,
            display_name_edit: TextEdit::new(""),
            command_edit: TextEdit::new(""),
            args_edit: TextEdit::new(""),
            config_dir_edit: TextEdit::new(""),
            auth_method_edit: TextEdit::new(""),
            live_only: false,
            env_rows: Vec::new(),
            original_secret_env_keys: Vec::new(),
            next_env_id: 1,
            probing: false,
            probe_result: None,
            error: None,
        }
    }
}

/// Steps for the First-Launch Onboarding 3-step centered modal wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnboardingStep {
    #[default]
    Welcome,
    SetupAgent,
    AddProject,
}

/// First-launch onboarding modal state.
#[derive(Debug, Clone, Default)]
pub struct OnboardingState {
    pub open: bool,
    pub step: OnboardingStep,
}

/// Lifecycle phase for Desktop app self-update checks and verified downloads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AppUpdatePhase {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest_version: String,
    },
    Available(AppUpdateRelease),
    Downloading {
        release: AppUpdateRelease,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
    },
    Downloaded {
        release: AppUpdateRelease,
        download: AppUpdateDownload,
    },
    Error(String),
}

/// Desktop self-update UI state inside `设置 → 通用 → 关于与更新`.
#[derive(Debug, Clone, Default)]
pub struct AppUpdateState {
    pub phase: AppUpdatePhase,
    /// Optional explicit update manifest URL override used by deterministic integration tests.
    pub test_url_override: Option<String>,
}

impl AppUpdateState {
    /// Returns true whenever a newer version is available, downloading, or downloaded.
    #[must_use]
    pub fn has_available_update(&self) -> bool {
        matches!(
            self.phase,
            AppUpdatePhase::Available(_)
                | AppUpdatePhase::Downloading { .. }
                | AppUpdatePhase::Downloaded { .. }
        )
    }

    /// Returns the discovered newer release metadata if any.
    #[must_use]
    pub fn available_release(&self) -> Option<&AppUpdateRelease> {
        match &self.phase {
            AppUpdatePhase::Available(rel)
            | AppUpdatePhase::Downloading { release: rel, .. }
            | AppUpdatePhase::Downloaded { release: rel, .. } => Some(rel),
            _ => None,
        }
    }
}

/// Default behavior when pressing `Enter` while the current thread's Agent turn is running.
/// Pressing `⌘↩` / `Ctrl+↩` always triggers the opposite mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunningSendMode {
    /// Add the message to the per-thread follow-up queue (auto-dispatched when the turn finishes).
    #[default]
    Queue,
    /// Immediately steer the active turn (native `turn/steer` where supported, else interrupt & send).
    Steer,
}

/// A follow-up message queued locally for a specific thread while an Agent turn is running.
#[derive(Debug, Clone)]
pub struct QueuedFollowUp {
    pub id: u64,
    pub text: String,
    pub attachments: Vec<ComposerImageDraft>,
    pub skill_refs: Vec<SkillRef>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    pub plan_mode: bool,
}

pub struct SettingsState {
    pub section: SettingsSection,
    pub search_edit: TextEdit,
    pub active_host_id: String,
    pub selected_agent_idx: usize,
    pub selected_agent_id: Option<String>,
    pub agent_compact_list: bool,
    pub agent_auth_flow: Option<AgentAuthFlowUiState>,
    /// Non-panicking scratch target for queued IME/focus callbacks if `agent_auth_flow` closes mid-edit.
    pub agent_auth_scratch_edit: TextEdit,
    pub agent_auth_busy_id: Option<String>,
    /// Instance IDs whose `agent.authStart` was cancelled before `login_session_id` returned (covers
    /// even the case where the user also dismissed the cancelled panel before `authStart` resolved).
    pub pending_cancel_auth_instances: HashSet<String>,
    pub pending_auto_auth_instance_id: Option<String>,
    pub agent_detail: AgentDetailDraft,
    pub add_agent_wizard: AddAgentWizardState,
    pub agent_setup: agent_setup::AgentSetup,
    pub new_instance_draft: NewInstanceDraft,
    pub pending_select_agent_id: Option<String>,
    pub pending_probe_agent_id: Option<String>,
    pub pending_confirm_delete_agent_id: Option<String>,
    pub agents: Vec<AgentConfigItem>,
    pub agent_binary_edit: TextEdit,
    pub add_agent_menu_open: bool,
    pub custom_acp: CustomAcpDraft,
    pub agent_probes: HashMap<String, AcpProbeResult>,
    pub agent_probing_ids: HashSet<String>,
    pub acp_registry_entries: Vec<AcpRegistryEntry>,
    pub acp_registry_host_platform: Option<String>,
    pub acp_registry_from_cache: bool,
    pub acp_registry_warning: Option<String>,
    pub acp_registry_loading: bool,
    pub acp_registry_search_edit: TextEdit,
    pub acp_registry_installing_ids: HashSet<String>,
    // Per-Agent version control, install-method & targeted version pinning state
    pub agent_version_checking: bool,
    pub agent_version_checking_ids: HashSet<String>,
    pub agent_version_updating_ids: HashSet<String>,
    pub agent_version_batch_updating: bool,
    pub agent_version_checked_hosts: HashSet<String>,
    pub agent_version_notices: HashMap<String, (bool, String)>,
    pub agent_version_picker_open: bool,
    pub agent_version_target_input: TextEdit,
    // Per-Agent Usage & Rate Limits state
    pub agent_usage_checking: bool,
    pub agent_usage_checking_ids: HashSet<String>,
    pub agent_usage_checked_hosts: HashSet<String>,
    pub agent_usage_errors: HashMap<String, String>,
    pub agent_local_usage_cache: HashMap<(String, String), AgentLocalUsageSummary>,
    pub composer_quota_banner_dismissed_key: Option<String>,
    // Slice 1: MCP capability plugin state
    pub mcp_scope_filter: McpScopeFilter,
    pub mcp_project_id: Option<String>,
    pub mcp_project_menu_open: bool,
    pub mcp_servers: Vec<McpServerEntry>,
    pub mcp_discovered_files: Vec<McpDiscoveredFile>,
    pub mcp_expanded_ids: HashSet<String>,
    pub mcp_pending_probes: HashMap<String, uuid::Uuid>,
    pub mcp_loading: bool,
    pub mcp_error: Option<String>,
    pub mcp_modal: Option<McpModal>,
    pub mcp_editor: McpEditorDraft,
    pub mcp_import: McpImportDraft,
    // Slice 2: Skills capability plugin state
    pub skills_filter: SkillsFilter,
    pub skills_project_id: Option<String>,
    pub skills_project_menu_open: bool,
    pub skills_search_edit: TextEdit,
    pub skills: Vec<SkillSummary>,
    pub skills_loading: bool,
    pub skills_error: Option<String>,
    pub skill_editor: SkillEditorDraft,
    pub skill_import: SkillImportDraft,
    pub host_name_edit: TextEdit,
    pub relay_url_edit: TextEdit,
    pub relay_token_edit: TextEdit,
    pub relay_view: Option<RelayViewResult>,
    pub remote_host_dialog: Option<RemoteHostDialog>,
    pub remote_pair_input: TextEdit,
    pub remote_pair_name_input: TextEdit,
    pub remote_pair_allow_loopback: bool,
    pub remote_pairing_banner: Option<RemotePairingBanner>,
    /// Dropping the sender retires an outgoing handshake, even if it is waiting for approval.
    pub remote_pairing_request: Option<(uuid::Uuid, tokio::sync::oneshot::Sender<()>)>,
    pub default_host_menu_open: bool,
    pub config_host_menu_open: bool,
    pub share_editing_name: bool,
    pub(crate) active_pairing: Option<pairing::ActivePairingState>,
    pub pairing_pending: Option<uuid::Uuid>,
    pub sharing_target: Option<HostId>,
    pub share_name_edit: TextEdit,
    pub(crate) pending_revoke: Option<pairing::RevokeTarget>,
    pub devices: Vec<DeviceSummary>,
    pub host_m3_status: HashMap<String, HostM3Status>,
    pub restore_last_thread: bool,
    pub default_permission_mode: PermissionMode,
    pub running_send_mode: RunningSendMode,
    pub onboarding_completed: bool,
    pub auto_check_app_updates: bool,
    pub app_update: AppUpdateState,
    pub relay_enabled: bool,
    pub pairing_role_mobile: bool,
    pub appearance_advanced_open: bool,
    pub appearance_editing_dark: bool,
    pub appearance_open_menu: Option<AppearanceMenuKind>,
    pub appearance_picker_hsv: (f32, f32, f32),
    pub appearance_accent_hex_edit: TextEdit,
    pub appearance_bg_hex_edit: TextEdit,
    pub appearance_fg_hex_edit: TextEdit,
    pub appearance_ui_size_edit: TextEdit,
    pub appearance_content_size_edit: TextEdit,
    pub appearance_code_size_edit: TextEdit,
    // Computer Use & Built-in Browser policy settings (persisted to `<profileDir>/computer-use.json`)
    pub cu_config: pigcode_computer_use::ComputerUseConfig,
    pub cu_hotkey_edit: TextEdit,
    pub browser_homepage_edit: TextEdit,
    pub browser_managed_binary_edit: TextEdit,
    pub browser_remote_cdp_edit: TextEdit,
    pub browser_route_agent_to_builtin: bool,
    pub browser_html_click_opens_browser: bool,
    pub browser_ignore_certificate_errors: bool,
    pub browser_default_browser_menu_open: bool,
    pub browser_chrome_import_in_progress: bool,
    pub browser_chrome_import_status: Option<String>,
    pub browser_clear_all_confirm_open: bool,
    pub show_cua_composer_entry: bool,
    // Persistent site permissions (`<profileDir>/browser-site-permissions.json`)
    pub browser_site_permissions: pigcode_browser_engine::BrowserSitePermissionsStore,
    pub cef_runtime_ready: bool,
    pub local_chrome_devtools_ready: bool,
    pub kb_enabled: bool,
}

impl SettingsState {
    fn sample() -> Self {
        let mut sample_probes = HashMap::new();
        sample_probes.insert(
            "codex".into(),
            AcpProbeResult {
                ok: true,
                latency_ms: 142,
                protocol_version: Some("1".into()),
                agent_name: Some("codex-acp".into()),
                agent_version: Some("0.9.4".into()),
                capabilities: AcpProbeCapabilities {
                    load_session: true,
                    resume_session: true,
                    mcp_http: true,
                    mcp_sse: false,
                    image_prompt: true,
                },
                auth_methods: vec![AcpAuthMethodSummary {
                    id: "openai-api-key".into(),
                    name: "OpenAI API Key".into(),
                    description: Some("使用 OPENAI_API_KEY 环境变量认证".into()),
                }],
                error: None,
                stderr_tail: None,
                probed_at_ms: 1_764_750_000_000,
            },
        );
        let sample_registry = vec![
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "codex-acp".into(),
                name: "Codex".into(),
                version: "0.9.4".into(),
                description: "OpenAI Codex 官方 ACP 协议适配，支持多模态与会话恢复".into(),
                repository: Some("https://github.com/zed-industries/codex-acp".into()),
                homepage: None,
                distribution_kind: AcpDistributionKind::Binary,
                installed_instance_id: Some("codex".into()),
                installed_version: Some("0.9.3".into()),
                update_available: true,
                local_cli_detected: true,
            },
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "claude-agent-acp".into(),
                name: "Claude Code".into(),
                version: "0.14.2".into(),
                description: "Anthropic Claude Code 官方 ACP 适配器，支持 HTTP MCP 与工具审批"
                    .into(),
                repository: Some("https://github.com/agentclientprotocol/claude-agent-acp".into()),
                homepage: None,
                distribution_kind: AcpDistributionKind::Npx,
                installed_instance_id: None,
                installed_version: None,
                update_available: false,
                local_cli_detected: false,
            },
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "kiro-cli".into(),
                name: "Kiro".into(),
                version: "0.8.0".into(),
                description: "规范驱动开发 Agent，支持 ACP 协议接入与项目上下文检索".into(),
                repository: Some("https://github.com/kirodotdev/kiro-cli".into()),
                homepage: None,
                distribution_kind: AcpDistributionKind::Npx,
                installed_instance_id: None,
                installed_version: None,
                update_available: false,
                local_cli_detected: false,
            },
            AcpRegistryEntry {
                entry_revision: None,
                license: None,
                id: "goose-acp".into(),
                name: "Goose".into(),
                version: "1.3.0".into(),
                description: "开源本地编码 Agent，支持 Python / uvx 隔离分发".into(),
                repository: None,
                homepage: None,
                distribution_kind: AcpDistributionKind::Uvx,
                installed_instance_id: None,
                installed_version: None,
                update_available: false,
                local_cli_detected: false,
            },
        ];
        let sample_mcp_servers = vec![
            McpServerEntry {
                id: "mcp_managed_fs".into(),
                name: "filesystem".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Managed {},
                pack: None,
                transport: McpTransport::Stdio {
                    command: "npx".into(),
                    args: vec![
                        "-y".into(),
                        "@modelcontextprotocol/server-filesystem".into(),
                        "/Users/dev/workspace".into(),
                    ],
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: Some(McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some("secure-filesystem-server".into()),
                    server_version: Some("0.6.2".into()),
                    tools: vec![
                        McpToolSummary {
                            name: "read_file".into(),
                            description: Some("读取允许目录下的 UTF-8 文件内容".into()),
                        },
                        McpToolSummary {
                            name: "list_directory".into(),
                            description: Some("列出目录子项及文件类型".into()),
                        },
                        McpToolSummary {
                            name: "search_files".into(),
                            description: Some("按通配符递归搜索文件路径".into()),
                        },
                    ],
                    latency_ms: 86,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            },
            McpServerEntry {
                id: "mcp_managed_linear".into(),
                name: "linear".into(),
                scope: McpServerScope::Project {
                    project_id: ProjectId("proj_pigcode".into()),
                },
                source: McpServerSource::Managed {},
                pack: None,
                transport: McpTransport::Http {
                    url: "https://mcp.linear.app/mcp".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: vec!["Authorization".into()],
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: Some(McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some("linear-mcp".into()),
                    server_version: Some("1.2.0".into()),
                    tools: vec![
                        McpToolSummary {
                            name: "list_issues".into(),
                            description: Some("检索当前团队的 Linear Issue 列表".into()),
                        },
                        McpToolSummary {
                            name: "update_issue".into(),
                            description: Some("更新 Issue 状态、负责人与评论".into()),
                        },
                    ],
                    latency_ms: 214,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            },
            McpServerEntry {
                id: "mcp_ext_github".into(),
                name: "github".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "claude".into(),
                    path: Some("~/.claude.json".into()),
                },
                pack: Some("claude".into()),
                transport: McpTransport::Stdio {
                    command: "npx".into(),
                    args: vec!["-y".into(), "@modelcontextprotocol/server-github".into()],
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: vec!["GITHUB_PERSONAL_ACCESS_TOKEN".into()],
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            McpServerEntry {
                id: "mcp_ext_opencode_github".into(),
                name: "github".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::ExternalCli {
                    cli: "opencode".into(),
                    path: Some("~/.config/opencode/opencode.json".into()),
                },
                pack: Some("opencode".into()),
                transport: McpTransport::Stdio {
                    command: "npx".into(),
                    args: vec!["-y".into(), "@modelcontextprotocol/server-github".into()],
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: Some("mcp_ext_github".into()),
                last_probe: None,
            },
            McpServerEntry {
                id: "mcp_ext_proj_sqlite".into(),
                name: "sqlite".into(),
                scope: McpServerScope::Project {
                    project_id: ProjectId("proj_pigcode".into()),
                },
                source: McpServerSource::ProjectFile {
                    path: Some(".mcp.json".into()),
                },
                pack: Some("project".into()),
                transport: McpTransport::Stdio {
                    command: "uvx".into(),
                    args: vec![
                        "mcp-server-sqlite".into(),
                        "--db-path".into(),
                        "dev.db".into(),
                    ],
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                enabled: false,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: None,
            },
            McpServerEntry {
                id: "builtin:pigcode".into(),
                name: "pigcode".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Builtin {},
                pack: None,
                transport: McpTransport::Http {
                    url: "http://127.0.0.1:0/mcp".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: Some(McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some("pigcode-host-bridge".into()),
                    server_version: Some("0.1.0".into()),
                    tools: vec![
                        McpToolSummary {
                            name: "pigcode_ask_user".into(),
                            description: Some("向桌面端或手机端发起结构化确认问题".into()),
                        },
                        McpToolSummary {
                            name: "pigcode_checkpoint".into(),
                            description: Some("在当前会话创建命名检查点".into()),
                        },
                    ],
                    latency_ms: 2,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            },
            McpServerEntry {
                id: "builtin:browser-use".into(),
                name: "browser-use".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Builtin {},
                pack: None,
                transport: McpTransport::Http {
                    url: "http://127.0.0.1:0/mcp/browser-use".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: Some(McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some("browser-use".into()),
                    server_version: Some("0.1.0".into()),
                    tools: vec![
                        McpToolSummary {
                            name: "browser_open".into(),
                            description: Some("在内置 CEF 浏览器中打开网页标签".into()),
                        },
                        McpToolSummary {
                            name: "browser_run".into(),
                            description: Some("批量执行语义化网页点击、输入与截图".into()),
                        },
                        McpToolSummary {
                            name: "browser_request_human".into(),
                            description: Some(
                                "暂停运行并交由用户在内置浏览器完成登录或验证".into(),
                            ),
                        },
                    ],
                    latency_ms: 1,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            },
            McpServerEntry {
                id: "builtin:computer-use".into(),
                name: "computer-use".into(),
                scope: McpServerScope::Global {},
                source: McpServerSource::Builtin {},
                pack: None,
                transport: McpTransport::Http {
                    url: "http://127.0.0.1:0/mcp/computer-use".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                enabled: true,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: Some(McpProbeSummary {
                    ok: true,
                    protocol_version: Some("2025-03-26".into()),
                    server_name: Some("computer-use".into()),
                    server_version: Some("0.1.0".into()),
                    tools: vec![
                        McpToolSummary {
                            name: "computer_appshot".into(),
                            description: Some("抓取脱敏窗口截图与语义 AX 树（Appshots）".into()),
                        },
                        McpToolSummary {
                            name: "computer_run".into(),
                            description: Some("在安全策略与急停保护下批量执行原生桌面操作".into()),
                        },
                    ],
                    latency_ms: 1,
                    error: None,
                    probed_at_ms: 1_764_750_000_000,
                }),
            },
        ];
        let sample_skills = vec![
            SkillSummary {
                id: "project-agents:tdd-workflow".into(),
                name: "tdd-workflow".into(),
                slug: "tdd-workflow".into(),
                description: "严格按红-绿-重构顺序编写 Rust / Flutter 单元测试后再落实现代码"
                    .into(),
                scope: SkillScope::Project {
                    project_id: ProjectId("proj_pigcode".into()),
                },
                source: SkillSource::ProjectAgents {
                    path: Some(".agents/skills/tdd-workflow/SKILL.md".into()),
                },
                pack: None,
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 3,
                editable: true,
            },
            SkillSummary {
                id: "managed-global:rust-review".into(),
                name: "rust-review".into(),
                slug: "rust-review".into(),
                description: "系统审查所有权、异步取消安全、unsafe 边界与 clippy 规范".into(),
                scope: SkillScope::Global {},
                source: SkillSource::ManagedGlobal {},
                pack: None,
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 2,
                editable: true,
            },
            SkillSummary {
                id: "external-claude:sql-audit".into(),
                name: "sql-audit".into(),
                slug: "sql-audit".into(),
                description: "核对 SQLite / PostgreSQL 迁移脚本索引、锁表风险与回滚路径".into(),
                scope: SkillScope::Global {},
                source: SkillSource::ExternalUser {
                    cli: "claude".into(),
                    path: Some("~/.claude/skills/sql-audit/SKILL.md".into()),
                },
                pack: Some("claude".into()),
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 1,
                editable: false,
            },
            SkillSummary {
                id: "external:claude-plugin:mattpocock-skills:pr".into(),
                name: "pr".into(),
                slug: "pr".into(),
                description: "整理分支改动并起草结构化 Pull Request 描述与测试清单".into(),
                scope: SkillScope::Global {},
                source: SkillSource::ExternalUser {
                    cli: "claude-plugin".into(),
                    path: Some("~/.claude/plugins/mattpocock-skills/skills/pr/SKILL.md".into()),
                },
                pack: Some("mattpocock-skills".into()),
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 1,
                editable: false,
            },
            SkillSummary {
                id: "external:claude-plugin:oh-my-claudecode:autopilot".into(),
                name: "autopilot".into(),
                slug: "autopilot".into(),
                description: "端到端规划、实现、测试与自检的多阶段自主开发工作流".into(),
                scope: SkillScope::Global {},
                source: SkillSource::ExternalUser {
                    cli: "claude-plugin".into(),
                    path: Some(
                        "~/.claude/plugins/oh-my-claudecode/skills/autopilot/SKILL.md".into(),
                    ),
                },
                pack: Some("oh-my-claudecode".into()),
                enabled: true,
                shadowed_by: None,
                diagnostic: None,
                file_count: 2,
                editable: false,
            },
            SkillSummary {
                id: "universal:release-notes".into(),
                name: "release-notes".into(),
                slug: "release-notes".into(),
                description: "根据 Git 提交记录整理中文里程碑发布说明与破坏性变更提示".into(),
                scope: SkillScope::Global {},
                source: SkillSource::UniversalUser {
                    path: Some("~/.agents/skills/release-notes/SKILL.md".into()),
                },
                pack: None,
                enabled: false,
                shadowed_by: None,
                diagnostic: None,
                file_count: 1,
                editable: false,
            },
        ];

        let claude_sample_version = AgentVersionInfo {
            current_version: Some("2.1.330".into()),
            latest_version: Some("2.1.335".into()),
            status: AgentVersionStatus::UpdateAvailable,
            install_method: AgentInstallMethod::BunGlobal,
            install_method_label: Some("Bun 全局".into()),
            package_name: Some("@anthropic-ai/claude-code".into()),
            can_update: true,
            supports_version_pinning: true,
            available_versions: vec![
                "2.1.335".into(),
                "2.1.334".into(),
                "2.1.332".into(),
                "2.1.330".into(),
                "2.1.328".into(),
                "2.1.320".into(),
            ],
            update_command: Some("bun add -g @anthropic-ai/claude-code@latest".into()),
            checked_at_ms: Some(1_764_800_000_000),
            message: None,
        };
        let codex_sample_version = AgentVersionInfo {
            current_version: Some("0.9.4".into()),
            latest_version: Some("0.9.4".into()),
            status: AgentVersionStatus::Current,
            install_method: AgentInstallMethod::AcpRegistry,
            install_method_label: Some("官方 ACP 目录".into()),
            package_name: Some("codex-acp".into()),
            can_update: true,
            supports_version_pinning: false,
            available_versions: Vec::new(),
            update_command: None,
            checked_at_ms: Some(1_764_800_000_000),
            message: None,
        };
        let antigravity_sample_version = AgentVersionInfo {
            current_version: Some("1.5.23".into()),
            latest_version: Some("1.5.23".into()),
            status: AgentVersionStatus::Current,
            install_method: AgentInstallMethod::Native,
            install_method_label: Some("Antigravity 官方安装".into()),
            package_name: None,
            can_update: true,
            supports_version_pinning: false,
            available_versions: Vec::new(),
            update_command: Some("agy update".into()),
            checked_at_ms: Some(1_764_800_000_000),
            message: None,
        };
        let opencode_sample_version = AgentVersionInfo {
            current_version: Some("2.4.4".into()),
            latest_version: Some("2.4.4".into()),
            status: AgentVersionStatus::Current,
            install_method: AgentInstallMethod::Native,
            install_method_label: Some("OpenCode 官方安装".into()),
            package_name: None,
            can_update: true,
            supports_version_pinning: true,
            available_versions: vec![
                "2.4.4".into(),
                "2.4.3".into(),
                "2.4.1".into(),
                "2.4.0".into(),
            ],
            update_command: Some("opencode upgrade".into()),
            checked_at_ms: Some(1_764_800_000_000),
            message: None,
        };

        let sample_agents = vec![
            AgentConfigItem {
                driver_kind: None,
                id: "claude".into(),
                agent_id: "claude".into(),
                name: "Claude Code".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::BuiltinDefault),
                version: Some("2.1.330".into()),
                status_message: Some("就绪".into()),
                auth_state: Some(AgentAuthState::Authenticated),
                auth_summary: Some("已登录 · dev@pigcode.dev (Max)".into()),
                can_sign_in: true,
                can_sign_out: false,
                accent_color: None,
                preset_id: None,
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: false,
                resolved_binary_path: Some("/usr/local/bin/claude".into()),
                has_api_key: false,
                install_hint: None,
                binary_path: String::new(),
                config_dir: String::new(),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("claude-sonnet-4-5".into()),
                models: vec![
                    AgentModelItem {
                        id: "claude-sonnet-4-5".into(),
                        display_name: "Claude Sonnet 4.5".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "claude-opus-4-1".into(),
                        display_name: "Claude Opus 4.1".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "claude-haiku-3-5".into(),
                        display_name: "Claude Haiku 3.5".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: None,
                    args: Vec::new(),
                    config_dir: None,
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    has_api_key: false,
                    auth_method_id: None,
                    live_only: false,
                    resolved_binary_path: Some("/usr/local/bin/claude".into()),
                }),
                version_info: Some(claude_sample_version.clone()),
                usage_limits: Some(sample_agent_usage_limits("claude")),
                local_usage: Some(sample_agent_local_usage("claude")),
            },
            AgentConfigItem {
                driver_kind: None,
                id: "claude-glm".into(),
                agent_id: "claude".into(),
                name: "Claude · GLM".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::Custom),
                version: Some("2.1.330".into()),
                status_message: Some("就绪".into()),
                auth_state: Some(AgentAuthState::Configured),
                auth_summary: Some("API 网关 · 智谱".into()),
                can_sign_in: false,
                can_sign_out: false,
                accent_color: Some("#2563EB".into()),
                preset_id: None,
                registry_id: None,
                registry_version: None,
                custom_models: vec!["glm-5".into()],
                hidden_models: vec!["claude-haiku-3-5".into()],
                customized: true,
                resolved_binary_path: Some("/usr/local/bin/claude".into()),
                has_api_key: true,
                install_hint: None,
                binary_path: String::new(),
                config_dir: "~/.pigcode/instances/claude/claude-glm".into(),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("glm-5".into()),
                models: vec![
                    AgentModelItem {
                        id: "glm-5".into(),
                        display_name: "glm-5".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: true,
                        context_window: None,
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "claude-sonnet-4-5".into(),
                        display_name: "Claude Sonnet 4.5".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "claude-haiku-3-5".into(),
                        display_name: "Claude Haiku 3.5".into(),
                        is_default: false,
                        enabled: false,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: None,
                    args: Vec::new(),
                    config_dir: Some("~/.pigcode/instances/claude/claude-glm".into()),
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::from([(
                        "ANTHROPIC_BASE_URL".into(),
                        "https://open.bigmodel.cn/api/anthropic".into(),
                    )]),
                    secret_env_keys: vec!["ANTHROPIC_AUTH_TOKEN".into()],
                    has_api_key: false,
                    auth_method_id: None,
                    live_only: false,
                    resolved_binary_path: Some("/usr/local/bin/claude".into()),
                }),
                version_info: Some(claude_sample_version),
                usage_limits: Some(sample_agent_usage_limits("claude-glm")),
                local_usage: Some(sample_agent_local_usage("claude-glm")),
            },
            AgentConfigItem {
                driver_kind: None,
                id: "codex".into(),
                agent_id: "codex".into(),
                name: "Codex".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::BuiltinDefault),
                version: Some("0.9.4".into()),
                status_message: Some("握手就绪".into()),
                auth_state: Some(AgentAuthState::Authenticated),
                auth_summary: Some("已登录 · ChatGPT (Plus)".into()),
                can_sign_in: true,
                can_sign_out: false,
                accent_color: None,
                preset_id: None,
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: true,
                resolved_binary_path: Some("/opt/homebrew/bin/codex".into()),
                has_api_key: false,
                install_hint: None,
                binary_path: "codex".into(),
                config_dir: String::new(),
                shadow_home: Some("~/.pigcode/instances/codex/codex".into()),
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("gpt-5.3-codex".into()),
                models: vec![
                    AgentModelItem {
                        id: "gpt-5.3-codex".into(),
                        display_name: "GPT-5.3 Codex".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(256),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("medium".into()),
                    },
                    AgentModelItem {
                        id: "o4-mini".into(),
                        display_name: "o4-mini".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("medium".into()),
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: Some("codex".into()),
                    args: Vec::new(),
                    config_dir: None,
                    shadow_home: Some("~/.pigcode/instances/codex/codex".into()),
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    has_api_key: false,
                    auth_method_id: None,
                    live_only: false,
                    resolved_binary_path: Some("/opt/homebrew/bin/codex".into()),
                }),
                version_info: Some(codex_sample_version),
                usage_limits: Some(sample_agent_usage_limits("codex")),
                local_usage: Some(sample_agent_local_usage("codex")),
            },
            AgentConfigItem {
                driver_kind: None,
                id: "antigravity".into(),
                agent_id: "acp".into(),
                name: "Antigravity".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::AutoDiscovered),
                version: Some("1.5.23".into()),
                status_message: Some("已自动发现本机 agy CLI".into()),
                auth_state: Some(AgentAuthState::Authenticated),
                auth_summary: Some("沿用本机 agy 登录".into()),
                can_sign_in: true,
                can_sign_out: false,
                accent_color: None,
                preset_id: Some("antigravity-acp".into()),
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: false,
                resolved_binary_path: Some("/usr/local/bin/agy".into()),
                has_api_key: false,
                install_hint: None,
                binary_path: "agy".into(),
                config_dir: String::new(),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("gemini-4-neon".into()),
                models: vec![
                    AgentModelItem {
                        id: "gemini-4-neon".into(),
                        display_name: "Gemini 4 Neon".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "gemini-4-carbon".into(),
                        display_name: "Gemini 4 Carbon".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("medium".into()),
                    },
                    AgentModelItem {
                        id: "gemini-4-hydrogen".into(),
                        display_name: "Gemini 4 Hydrogen".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "gemini-pro-orchestrator-neon".into(),
                        display_name: "Orchestrator (Neon)".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "gemini-pro-orchestrator".into(),
                        display_name: "Orchestrator (Carbon)".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "gemini-pro-orchestrator-argon".into(),
                        display_name: "Orchestrator (Argon)".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "claude-opus-5-5".into(),
                        display_name: "Claude Opus 5.5".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "claude-sonnet-5-5".into(),
                        display_name: "Claude Sonnet 5.5".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("high".into()),
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: Some("agy".into()),
                    args: vec!["acp".into()],
                    config_dir: None,
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    has_api_key: false,
                    auth_method_id: Some("oauth-personal".into()),
                    live_only: false,
                    resolved_binary_path: Some("/usr/local/bin/agy".into()),
                }),
                version_info: Some(antigravity_sample_version),
                usage_limits: Some(sample_agent_usage_limits("antigravity")),
                local_usage: Some(sample_agent_local_usage("antigravity")),
            },
            AgentConfigItem {
                driver_kind: None,
                id: "opencode".into(),
                agent_id: "acp".into(),
                name: "OpenCode".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::AutoDiscovered),
                version: Some("2.4.4".into()),
                status_message: Some("已自动发现本机 CLI".into()),
                auth_state: Some(AgentAuthState::Configured),
                auth_summary: None,
                can_sign_in: false,
                can_sign_out: false,
                accent_color: None,
                preset_id: Some("opencode-acp".into()),
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: false,
                resolved_binary_path: Some("/opt/homebrew/bin/opencode".into()),
                has_api_key: false,
                install_hint: None,
                binary_path: "opencode".into(),
                config_dir: String::new(),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("deepseek/deepseek-v4-pro".into()),
                models: vec![
                    AgentModelItem {
                        id: "deepseek/deepseek-v4-pro".into(),
                        display_name: "DeepSeek V4 Pro".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["none", "low", "high", "max"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "opencode/big-pickle".into(),
                        display_name: "Big Pickle".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "opencode/flint-40b-free".into(),
                        display_name: "Flint 40B Free".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                        default_effort: Some("medium".into()),
                    },
                    AgentModelItem {
                        id: "deepseek/deepseek-flash".into(),
                        display_name: "DeepSeek Flash".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "opencode-go/claude-haiku-5-5".into(),
                        display_name: "Claude Haiku 5.5".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "opencode-go/gemini-4-argon".into(),
                        display_name: "Gemini 4 Argon".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(1000),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("medium".into()),
                    },
                    AgentModelItem {
                        id: "opencode-go/glm-5.3".into(),
                        display_name: "GLM 5.3".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "opencode-go/glm-5.3-flash".into(),
                        display_name: "GLM 5.3 Flash".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "opencode-go/gpt-5.6-luna".into(),
                        display_name: "GPT-5.6 Luna".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(400),
                        efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "opencode-go/grok-4.7".into(),
                        display_name: "Grok 4.7".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(256),
                        efforts: sample_effort_options(&["low", "high"]),
                        default_effort: None,
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: Some("opencode".into()),
                    args: vec!["acp".into()],
                    config_dir: None,
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    has_api_key: false,
                    auth_method_id: None,
                    live_only: false,
                    resolved_binary_path: Some("/opt/homebrew/bin/opencode".into()),
                }),
                version_info: Some(opencode_sample_version.clone()),
                usage_limits: Some(sample_agent_usage_limits("opencode")),
                local_usage: Some(sample_agent_local_usage("opencode")),
            },
            AgentConfigItem {
                driver_kind: None,
                id: "opencode-company".into(),
                agent_id: "acp".into(),
                name: "OpenCode · 公司".into(),
                installed: true,
                enabled: true,
                origin: Some(AgentInstanceOrigin::Custom),
                version: Some("2.4.4".into()),
                status_message: Some("独立配置目录".into()),
                auth_state: Some(AgentAuthState::Configured),
                auth_summary: None,
                can_sign_in: false,
                can_sign_out: false,
                accent_color: Some("#16A34A".into()),
                preset_id: Some("opencode-acp".into()),
                registry_id: None,
                registry_version: None,
                custom_models: Vec::new(),
                hidden_models: Vec::new(),
                customized: true,
                resolved_binary_path: Some("/opt/homebrew/bin/opencode".into()),
                has_api_key: false,
                install_hint: None,
                binary_path: "opencode".into(),
                config_dir: "~/.config/opencode-company".into(),
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                default_model_id: Some("deepseek/deepseek-v4-pro".into()),
                models: vec![
                    AgentModelItem {
                        id: "deepseek/deepseek-v4-pro".into(),
                        display_name: "DeepSeek V4 Pro".into(),
                        is_default: true,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["none", "low", "high", "max"]),
                        default_effort: Some("high".into()),
                    },
                    AgentModelItem {
                        id: "opencode/big-pickle".into(),
                        display_name: "Big Pickle".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: Vec::new(),
                        default_effort: None,
                    },
                    AgentModelItem {
                        id: "opencode-go/glm-5.3".into(),
                        display_name: "GLM 5.3".into(),
                        is_default: false,
                        enabled: true,
                        is_custom: false,
                        context_window: Some(200),
                        efforts: sample_effort_options(&["low", "medium", "high"]),
                        default_effort: Some("high".into()),
                    },
                ],
                config_summary: Some(AgentConfigSummary {
                    auto_compact_window: None,
                    idle_compaction: None,
                    setup_mode: None,
                    server_url: None,
                    command: Some("opencode".into()),
                    args: vec!["acp".into()],
                    config_dir: Some("~/.config/opencode-company".into()),
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                    has_api_key: false,
                    auth_method_id: None,
                    live_only: false,
                    resolved_binary_path: Some("/opt/homebrew/bin/opencode".into()),
                }),
                version_info: Some(opencode_sample_version),
                usage_limits: Some(sample_agent_usage_limits("opencode-company")),
                local_usage: Some(sample_agent_local_usage("opencode-company")),
            },
        ];

        let mut detail_draft = AgentDetailDraft::default();
        if let Some(first) = sample_agents.first() {
            detail_draft.instance_id = first.id.clone();
            detail_draft.display_name_edit = TextEdit::new(&first.name);
            detail_draft.command_edit = TextEdit::new(&first.binary_path);
            detail_draft
                .env_rows
                .push(SecretKvRow::new(1, "", "", false, false));
            detail_draft.next_env_id = 2;
        }

        Self {
            section: SettingsSection::Agents,
            search_edit: TextEdit::new(""),
            active_host_id: "host_local".into(),
            selected_agent_idx: 0,
            selected_agent_id: Some("claude".into()),
            agent_compact_list: false,
            agent_auth_flow: None,
            agent_auth_scratch_edit: TextEdit::new(""),
            agent_auth_busy_id: None,
            pending_cancel_auth_instances: HashSet::new(),
            pending_auto_auth_instance_id: None,
            agent_detail: detail_draft,
            add_agent_wizard: AddAgentWizardState::default(),
            agent_setup: agent_setup::AgentSetup::default(),
            new_instance_draft: NewInstanceDraft::default(),
            pending_select_agent_id: None,
            pending_probe_agent_id: None,
            pending_confirm_delete_agent_id: None,
            agents: sample_agents,
            agent_binary_edit: TextEdit::new(""),
            add_agent_menu_open: false,
            custom_acp: CustomAcpDraft::default(),
            agent_probes: sample_probes,
            agent_probing_ids: HashSet::new(),
            acp_registry_entries: sample_registry,
            acp_registry_host_platform: Some("darwin-aarch64".into()),
            acp_registry_from_cache: false,
            acp_registry_warning: None,
            acp_registry_loading: false,
            acp_registry_search_edit: TextEdit::new(""),
            acp_registry_installing_ids: HashSet::new(),
            agent_version_checking: false,
            agent_version_checking_ids: HashSet::new(),
            agent_version_updating_ids: HashSet::new(),
            agent_version_batch_updating: false,
            agent_version_checked_hosts: HashSet::new(),
            agent_version_notices: HashMap::new(),
            agent_version_picker_open: false,
            agent_version_target_input: TextEdit::new(""),
            agent_usage_checking: false,
            agent_usage_checking_ids: HashSet::new(),
            agent_usage_checked_hosts: HashSet::new(),
            agent_usage_errors: HashMap::new(),
            agent_local_usage_cache: HashMap::new(),
            composer_quota_banner_dismissed_key: None,
            mcp_scope_filter: McpScopeFilter::All,
            mcp_project_id: Some("proj_pigcode".into()),
            mcp_project_menu_open: false,
            mcp_servers: sample_mcp_servers,
            mcp_discovered_files: vec![McpDiscoveredFile {
                source_kind: "claude".into(),
                path: Some("~/.claude.json".into()),
                server_count: 1,
                diagnostic: None,
            }],
            mcp_expanded_ids: HashSet::from(["mcp_managed_fs".into()]),
            mcp_pending_probes: HashMap::new(),
            mcp_loading: false,
            mcp_error: None,
            mcp_modal: None,
            mcp_editor: McpEditorDraft::default(),
            mcp_import: McpImportDraft::default(),
            skills_filter: SkillsFilter::All,
            skills_project_id: Some("proj_pigcode".into()),
            skills_project_menu_open: false,
            skills_search_edit: TextEdit::new(""),
            skills: sample_skills,
            skills_loading: false,
            skills_error: None,
            skill_editor: SkillEditorDraft::default(),
            skill_import: SkillImportDraft::default(),
            host_name_edit: TextEdit::new("MacBook Pro"),
            relay_url_edit: TextEdit::new(""),
            relay_token_edit: TextEdit::new(""),
            relay_view: None,
            remote_host_dialog: None,
            remote_pair_input: TextEdit::new(""),
            remote_pair_name_input: TextEdit::new(""),
            remote_pair_allow_loopback: false,
            remote_pairing_banner: None,
            remote_pairing_request: None,
            default_host_menu_open: false,
            config_host_menu_open: false,
            share_editing_name: false,
            active_pairing: None,
            pairing_pending: None,
            sharing_target: None,
            share_name_edit: TextEdit::new(""),
            pending_revoke: None,
            devices: Vec::new(),
            host_m3_status: HashMap::new(),
            restore_last_thread: true,
            default_permission_mode: PermissionMode::FullAccess,
            running_send_mode: RunningSendMode::Queue,
            onboarding_completed: true,
            auto_check_app_updates: true,
            app_update: AppUpdateState::default(),
            relay_enabled: true,
            pairing_role_mobile: true,
            appearance_advanced_open: false,
            appearance_editing_dark: false,
            appearance_open_menu: None,
            appearance_picker_hsv: (0.0, 0.0, 0.15),
            appearance_accent_hex_edit: TextEdit::new("#242424"),
            appearance_bg_hex_edit: TextEdit::new("#FFFFFF"),
            appearance_fg_hex_edit: TextEdit::new("#161616"),
            appearance_ui_size_edit: TextEdit::new("13"),
            appearance_content_size_edit: TextEdit::new("14"),
            appearance_code_size_edit: TextEdit::new("13"),
            cu_config: pigcode_computer_use::ComputerUseConfig::default(),
            cu_hotkey_edit: TextEdit::new("Ctrl+Shift+Esc"),
            browser_homepage_edit: TextEdit::new("https://www.baidu.com"),
            browser_managed_binary_edit: TextEdit::new(""),
            browser_remote_cdp_edit: TextEdit::new(""),
            browser_route_agent_to_builtin: true,
            browser_html_click_opens_browser: false,
            browser_ignore_certificate_errors: false,
            browser_default_browser_menu_open: false,
            browser_chrome_import_in_progress: false,
            browser_chrome_import_status: None,
            browser_clear_all_confirm_open: false,
            show_cua_composer_entry: true,
            browser_site_permissions: pigcode_browser_engine::BrowserSitePermissionsStore::default(
            ),
            cef_runtime_ready: false,
            local_chrome_devtools_ready: false,
            kb_enabled: true,
        }
    }
}

/// Optimistic user message echo kept from composer submit until the daemon echoes
/// `ThreadEventPayload::MessageUser`, enabling same-commit `Tx::launch` bubble flight
/// matching `anomalyco/opencode-rune` (`apps/desktop/src/session/inbox/send.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptimisticUserMessage {
    pub id: u64,
    pub thread_id: Option<String>,
    pub text: String,
    pub attachments: Vec<ComposerImageDraft>,
    pub skill_refs: Vec<SkillRef>,
    pub baseline_seq: u64,
    /// Set once a server-echoed `MessageUser` with `seq > baseline_seq` adopts this bubble's
    /// stable key (`u-local-{id}`) so handoff from optimistic echo to real turn has zero flicker.
    pub matched_seq: Option<u64>,
    pub run_id: Option<pigcode_protocol::RunId>,
    /// Local Unix timestamp in milliseconds captured on submit for the bubble chevron menu header.
    pub created_at_ms: i64,
}

/// Active full-window zoomable image lightbox overlay backed by `rune_kit::Preview`.
#[derive(Clone)]
pub struct ImageLightboxState {
    pub title: String,
    pub image: Image,
    pub natural_size: [f32; 2],
}

/// Icon identity carried across live `SummaryGroup` tail preview roll transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewIconKind {
    Brain,
    File,
    Search,
    Pencil,
    Globe,
    Laptop,
    Terminal,
    Plug,
    Spark,
}

/// Snapshot of one active `SummaryGroup` tail preview item (`[🧠 正在思考 ...]` or
/// `[>_ 已执行 ...]`) preserved across vertical roll-out / roll-in transitions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryPreviewSnapshot {
    pub item_key: String,
    pub icon: PreviewIconKind,
    pub verb: String,
    pub detail: String,
    pub is_reasoning: bool,
    pub is_running: bool,
    pub is_error: bool,
}

/// Per-frame GPU `Live` horizontal marquee bindings for a streaming reasoning single-line peek.
pub struct MarqueeFrame {
    pub display_w: f32,
    pub overflow: f32,
    pub offset: rune::live::Binding<[f32; 2]>,
}

/// Per-frame GPU `Live` vertical roll bindings for an active `SummaryGroup` tail preview switch.
pub struct PreviewRollFrame {
    pub current: SummaryPreviewSnapshot,
    pub outgoing: Option<SummaryPreviewSnapshot>,
    pub in_offset: rune::live::Binding<[f32; 2]>,
    pub in_opacity: rune::live::Binding<f32>,
    pub out_offset: rune::live::Binding<[f32; 2]>,
    pub out_opacity: rune::live::Binding<f32>,
}

struct MarqueeSlot {
    key: String,
    last_text: String,
    measured_text: String,
    measured_w: Option<f32>,
    last_max_viewport_w: f32,
    viewport_w: Option<f32>,
    offset: Live<[f32; 2]>,
}

struct PreviewRollSlot {
    key: String,
    current: SummaryPreviewSnapshot,
    outgoing: Option<SummaryPreviewSnapshot>,
    in_offset: Live<[f32; 2]>,
    in_opacity: Live<f32>,
    out_offset: Live<[f32; 2]>,
    out_opacity: Live<f32>,
}

/// Bounded GPU `Live` motion tracks driving server-driven streaming transcript animations even
/// across `spec.poll` (`Commit::Unprompted`) commits:
/// 1. Single-line horizontal moving-text marquee for streaming reasoning (`reasoning-peek`).
/// 2. Vertical roll cross-transition when an active `SummaryGroup` tail preview switches item type
///    (`思考` <-> `已执行 ...`).
#[derive(Default)]
pub struct TranscriptMotionState {
    marquees: RefCell<Vec<MarqueeSlot>>,
    rolls: RefCell<Vec<PreviewRollSlot>>,
}

const MAX_TRANSCRIPT_MOTION_SLOTS: usize = 16;

impl TranscriptMotionState {
    /// Clears cached animation tracks (e.g. when switching threads).
    pub fn clear(&self) {
        self.marquees.borrow_mut().clear();
        self.rolls.borrow_mut().clear();
    }

    /// Synchronizes a single-line streaming reasoning marquee track and returns smoothed horizontal
    /// translation bindings that glide newly streamed text leftward inside its soft-faded viewport.
    pub fn sync_marquee(
        &self,
        key: &str,
        text: &str,
        approx_w: f32,
        approx_delta: impl Fn(&str) -> f32,
        max_viewport_w: f32,
        reduce_motion: bool,
    ) -> MarqueeFrame {
        let mut slots = self.marquees.borrow_mut();
        let pos = if let Some(i) = slots.iter().position(|s| s.key == key) {
            i
        } else {
            if slots.len() >= MAX_TRANSCRIPT_MOTION_SLOTS {
                slots.remove(0);
            }
            let init_overflow = (approx_w - max_viewport_w).max(0.0);
            slots.push(MarqueeSlot {
                key: key.to_owned(),
                last_text: text.to_owned(),
                measured_text: String::new(),
                measured_w: None,
                last_max_viewport_w: max_viewport_w,
                viewport_w: None,
                offset: Live::new([-init_overflow, 0.0]),
            });
            slots.len() - 1
        };

        let slot = &mut slots[pos];
        let max_w_changed = (slot.last_max_viewport_w - max_viewport_w).abs() > 0.5;
        if max_w_changed {
            slot.last_max_viewport_w = max_viewport_w;
            slot.viewport_w = None;
        }
        let content_w = if let Some(mw) = slot.measured_w {
            if slot.measured_text == text {
                mw
            } else if !slot.measured_text.is_empty() && text.starts_with(&slot.measured_text) {
                mw + approx_delta(&text[slot.measured_text.len()..])
            } else {
                approx_w
            }
        } else {
            approx_w
        };
        let eff_viewport_w = slot
            .viewport_w
            .map_or(max_viewport_w, |vw| vw.min(max_viewport_w));
        let overflow = (content_w - eff_viewport_w).max(0.0);
        let target_x = -overflow;
        let display_w = content_w.min(max_viewport_w).max(1.0);

        if reduce_motion {
            slot.last_text.clear();
            slot.last_text.push_str(text);
            let _ = slot.offset.snap([target_x, 0.0]);
            return MarqueeFrame {
                display_w,
                overflow,
                offset: (&slot.offset).into(),
            };
        }

        if slot.last_text != text {
            let shares_prefix = !slot.last_text.is_empty()
                && !text.is_empty()
                && text.chars().take(6).eq(slot.last_text.chars().take(6));
            if shares_prefix || slot.last_text.is_empty() {
                // Continuing the same streaming line: smoothly glide leftward as new tokens arrive.
                let _ = slot.offset.set([target_x, 0.0]);
            } else if overflow > 0.0 {
                // Switched to a fresh long line: glide from start of the line to its trailing edge.
                let _ = slot
                    .offset
                    .pulse([0.0, 0.0], [target_x, 0.0], Duration::ZERO);
            } else {
                // Switched to a fresh short line: snap cleanly to x = 0.
                let _ = slot.offset.snap([0.0, 0.0]);
            }
            slot.last_text.clear();
            slot.last_text.push_str(text);
        } else if max_w_changed {
            let _ = slot.offset.snap([target_x, 0.0]);
        }

        MarqueeFrame {
            display_w,
            overflow,
            offset: slot
                .offset
                .smooth_with(Curve::tween(0.24, Easing::EASE_OUT))
                .rest_with(Curve::tween(0.32, Easing::EASE_OUT)),
        }
    }

    /// Records the exact laid-out pixel width of the marquee clip viewport (`on_layout`) ONLY when
    /// parent flex actually shrunk it below `requested_display_w` (e.g., to leave room for the
    /// leading icon/verb and trailing chevron). When text is still shorter than the available row
    /// (`viewport_w >= requested_display_w - 0.5`), clears any stale flex ceiling so short
    /// incremental token growth stays pinned at `x = 0` with zero bounce or spurious left fade.
    pub fn record_marquee_viewport_width(
        &self,
        key: &str,
        viewport_w: f32,
        requested_display_w: f32,
        reduce_motion: bool,
    ) {
        if !viewport_w.is_finite() || viewport_w <= 0.0 {
            return;
        }
        let mut slots = self.marquees.borrow_mut();
        let Some(slot) = slots.iter_mut().find(|s| s.key == key) else {
            return;
        };
        let shrunk_by_parent = viewport_w < requested_display_w - 0.5;
        let next_vp = shrunk_by_parent.then_some(viewport_w);
        if match (slot.viewport_w, next_vp) {
            (None, None) => true,
            (Some(a), Some(b)) => (a - b).abs() < 0.5,
            _ => false,
        } {
            return;
        }
        let first_vp = slot.viewport_w.is_none();
        slot.viewport_w = next_vp;
        if let Some(measured_w) = slot.measured_w {
            let eff_vp = next_vp.unwrap_or(slot.last_max_viewport_w);
            let target_x = -(measured_w - eff_vp).max(0.0);
            if (target_x - slot.offset.get()[0]).abs() > 0.5 {
                if reduce_motion || first_vp || next_vp.is_none() {
                    let _ = slot.offset.snap([target_x, 0.0]);
                } else {
                    let _ = slot.offset.set([target_x, 0.0]);
                }
            }
        }
    }

    /// Records the exact Parley-laid-out pixel width of a marquee track from `on_layout`,
    /// refining its horizontal `Live` offset directly on the GPU without triggering a rebuild.
    pub fn record_marquee_width(
        &self,
        key: &str,
        text: &str,
        measured_w: f32,
        max_viewport_w: f32,
        reduce_motion: bool,
    ) {
        if !measured_w.is_finite() || measured_w <= 0.0 {
            return;
        }
        let mut slots = self.marquees.borrow_mut();
        let Some(slot) = slots.iter_mut().find(|s| s.key == key) else {
            return;
        };
        if slot.last_text != text {
            return;
        }
        let first_measure = slot.measured_w.is_none();
        slot.measured_text.clear();
        slot.measured_text.push_str(text);
        slot.measured_w = Some(measured_w);
        let eff_viewport_w = slot
            .viewport_w
            .map_or(max_viewport_w, |vw| vw.min(max_viewport_w));
        let target_x = -(measured_w - eff_viewport_w).max(0.0);
        if (target_x - slot.offset.get()[0]).abs() > 0.5 {
            if reduce_motion || first_measure {
                let _ = slot.offset.snap([target_x, 0.0]);
            } else {
                let _ = slot.offset.set([target_x, 0.0]);
            }
        }
    }

    /// Synchronizes an active `SummaryGroup` tail preview roll track: pulses incoming upward roll
    /// (`+15 -> 0`, opacity `0 -> 1`) and outgoing upward exit (`0 -> -14`, opacity `1 -> 0`)
    /// whenever the active item changes (`Reasoning` <-> `Tool` or `Tool A` -> `Tool B`).
    pub fn sync_preview_roll(
        &self,
        key: &str,
        next: SummaryPreviewSnapshot,
        reduce_motion: bool,
    ) -> PreviewRollFrame {
        let mut slots = self.rolls.borrow_mut();
        let pos = if let Some(i) = slots.iter().position(|s| s.key == key) {
            i
        } else {
            if slots.len() >= MAX_TRANSCRIPT_MOTION_SLOTS {
                slots.remove(0);
            }
            slots.push(PreviewRollSlot {
                key: key.to_owned(),
                current: next.clone(),
                outgoing: None,
                in_offset: Live::new([0.0, 0.0]),
                in_opacity: Live::new(1.0),
                out_offset: Live::new([0.0, 0.0]),
                out_opacity: Live::new(0.0),
            });
            slots.len() - 1
        };

        let slot = &mut slots[pos];
        if reduce_motion {
            slot.outgoing = None;
            slot.current = next;
            let _ = slot.in_offset.snap([0.0, 0.0]);
            let _ = slot.in_opacity.snap(1.0);
            let _ = slot.out_offset.snap([0.0, 0.0]);
            let _ = slot.out_opacity.snap(0.0);
            return PreviewRollFrame {
                current: slot.current.clone(),
                outgoing: None,
                in_offset: (&slot.in_offset).into(),
                in_opacity: (&slot.in_opacity).into(),
                out_offset: (&slot.out_offset).into(),
                out_opacity: (&slot.out_opacity).into(),
            };
        }

        if slot.current.item_key != next.item_key {
            let prev = std::mem::replace(&mut slot.current, next);
            slot.outgoing = Some(prev);
            let _ = slot
                .in_offset
                .pulse([0.0, 15.0], [0.0, 0.0], Duration::ZERO);
            let _ = slot.in_opacity.pulse(0.0, 1.0, Duration::from_millis(25));
            let _ = slot
                .out_offset
                .pulse([0.0, 0.0], [0.0, -14.0], Duration::ZERO);
            let _ = slot.out_opacity.pulse(1.0, 0.0, Duration::ZERO);
        } else {
            // Same active item continuing to stream: update details without re-triggering roll.
            slot.current = next;
        }

        PreviewRollFrame {
            current: slot.current.clone(),
            outgoing: slot.outgoing.clone(),
            in_offset: slot
                .in_offset
                .smooth_with(Anim::INSTANT)
                .rest_with(Spring::new(0.28, 0.0)),
            in_opacity: slot
                .in_opacity
                .smooth_with(Anim::INSTANT)
                .rest_with(Curve::tween(0.22, Easing::EASE_OUT)),
            out_offset: slot
                .out_offset
                .smooth_with(Anim::INSTANT)
                .rest_with(Spring::new(0.26, 0.0)),
            out_opacity: slot
                .out_opacity
                .smooth_with(Anim::INSTANT)
                .rest_with(Curve::ease_in_out(0.14)),
        }
    }
}

/// Open state for the `opencode-rune`-style user bubble chevron popover menu
/// (`今天, HH:MM` / `复制消息` / `从此消息创建新会话` / `撤销`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserMessageMenuState {
    pub anchor_key: String,
    pub message_key: String,
    pub body: String,
    pub timestamp_label: String,
    pub checkpoint_id: Option<String>,
    pub user_seq: Option<u64>,
    pub fork_through_seq: Option<u64>,
    pub skill_refs: Vec<SkillRef>,
}

/// Complete desktop application state.
/// Kind of live automation preview pinned in the active thread panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AutomationPreviewKind {
    Browser,
    #[default]
    ComputerUse,
}

pub const IN_APP_CUA_PIP_W: f32 = 304.0;
pub const IN_APP_CUA_PIP_H: f32 = 228.0;
pub const IN_APP_BROWSER_PIP_W: f32 = 344.0;
pub const IN_APP_BROWSER_PIP_H: f32 = 248.0;
pub const IN_APP_CUA_PIP_MIN_W: f32 = 236.0;
pub const IN_APP_CUA_PIP_MIN_H: f32 = 34.0;
pub const IN_APP_CUA_PIP_MARGIN: f32 = 16.0;
/// Diagonal cascade offset (`-28px` X, `-34px` Y) between stacked in-app floating preview windows
/// so every background window's full 32px titlebar peeks out cleanly above newer windows.
pub const IN_APP_PIP_CASCADE_STEP_X: f32 = 28.0;
pub const IN_APP_PIP_CASCADE_STEP_Y: f32 = 34.0;
pub const IN_APP_PIP_CASCADE_SLOTS: usize = 5;
pub const IN_APP_PIP_MAX_PER_THREAD: usize = 8;

/// Normalizes an application name or bundle identifier into a canonical lookup key for per-session
/// floating preview deduplication.
#[must_use]
pub fn normalize_cua_app_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    let base = trimmed.rsplit('.').next().unwrap_or(&trimmed);
    let compact = base.trim_end_matches(".app").trim();
    match compact {
        "计算器" | "calculator" => "calculator".to_owned(),
        "备忘录" | "notes" => "notes".to_owned(),
        "文本编辑" | "textedit" => "textedit".to_owned(),
        "访达" | "finder" => "finder".to_owned(),
        "预览" | "preview" => "preview".to_owned(),
        "日历" | "calendar" => "calendar".to_owned(),
        "时钟" | "clock" => "clock".to_owned(),
        "词典" | "dictionary" => "dictionary".to_owned(),
        "提醒事项" | "reminders" => "reminders".to_owned(),
        "终端" | "terminal" => "terminal".to_owned(),
        "系统设置" | "system settings" | "systempreferences" => "systemsettings".to_owned(),
        "safari浏览器" | "safari" => "safari".to_owned(),
        other => other.to_owned(),
    }
}

/// One independent in-app floating live preview window (either a built-in CEF browser tab or a
/// Computer Use target app/window) belonging to a single chat session (`thread_id`).
#[derive(Debug, Clone)]
pub struct FloatingPreviewWindow {
    /// Stable unique identifier within the session (`browser:<tab_id>` or `cua:<app_key>`).
    pub id: String,
    pub kind: AutomationPreviewKind,
    pub thread_id: String,
    pub run_id: Option<String>,
    pub dismissed_run_id: Option<String>,
    pub visible: bool,
    pub active: bool,
    pub completed: bool,
    pub minimized: bool,
    /// Stepped cascade slot (`0` = bottom-right anchor; `1, 2, ...` step up-left by `(-28, -34)`).
    pub cascade_slot: usize,
    /// Explicit `[x, y]` position inside `unified-content-container` after user drag (Browser
    /// in-app cards); `None` uses the window's cascade slot.
    pub pos: Option<[f32; 2]>,
    /// Explicit `[x, y]` logical top-left origin on the desktop after user `.window_drag()`
    /// (standalone OS Computer Use preview overlays); `None` uses bottom-right Edge cascading.
    pub screen_pos: Option<[f32; 2]>,
    /// Monotonic counter bumped by [`Self::reset_position`] so the OS overlay manager reclaims
    /// Rune's `PositionOwner` back to default bottom-right Edge placement.
    pub position_reset_epoch: u64,
    pub drag_origin: Option<[f32; 2]>,
    pub browser_tab_id: Option<String>,
    pub browser_url: Option<String>,
    pub target_app: String,
    pub previous_target_app: Option<String>,
    pub target_window_id: Option<String>,
    pub app_aliases: Vec<String>,
    pub action_label: String,
    pub pending_call_id: Option<String>,
    pub has_succeeded: bool,
    pub latest_attachment_id: Option<String>,
}

impl FloatingPreviewWindow {
    #[must_use]
    pub fn preview_cache_key(&self) -> String {
        format!("{}::{}", self.thread_id, self.id)
    }

    #[must_use]
    pub fn is_dismissed_for_current_run(&self) -> bool {
        self.dismissed_run_id.as_deref() == Some(self.run_id.as_deref().unwrap_or("__manual__"))
    }

    #[must_use]
    pub fn should_show(&self) -> bool {
        self.visible && !self.is_dismissed_for_current_run()
    }

    #[must_use]
    pub fn card_size(&self) -> [f32; 2] {
        if self.minimized {
            [IN_APP_CUA_PIP_MIN_W, IN_APP_CUA_PIP_MIN_H]
        } else {
            match self.kind {
                AutomationPreviewKind::Browser => [IN_APP_BROWSER_PIP_W, IN_APP_BROWSER_PIP_H],
                AutomationPreviewKind::ComputerUse => [IN_APP_CUA_PIP_W, IN_APP_CUA_PIP_H],
            }
        }
    }

    #[must_use]
    pub fn resolved_position(&self, container_size: [f32; 2], bottom_reserve: f32) -> [f32; 2] {
        let cw = container_size[0].max(260.0);
        let ch = container_size[1].max(240.0);
        let [w, h] = self.card_size();
        let m = IN_APP_CUA_PIP_MARGIN;
        let max_x = (cw - w - m).max(m);
        let max_y = (ch - h - m).max(m);
        let base_y = (ch - h - m - bottom_reserve.max(0.0)).max(m);
        match self.pos {
            Some([px, py]) => [px.clamp(m, max_x), py.clamp(m, max_y)],
            None => {
                let row = (self.cascade_slot % IN_APP_PIP_CASCADE_SLOTS) as f32;
                let col = (self.cascade_slot / IN_APP_PIP_CASCADE_SLOTS) as f32;
                let x = (max_x - row * IN_APP_PIP_CASCADE_STEP_X - col * 96.0).clamp(m, max_x);
                let y = (base_y - row * IN_APP_PIP_CASCADE_STEP_Y).clamp(m, max_y);
                [x, y]
            }
        }
    }

    pub fn handle_drag(
        &mut self,
        dx: f32,
        dy: f32,
        phase: Phase,
        container_size: [f32; 2],
        bottom_reserve: f32,
    ) {
        let cw = container_size[0].max(260.0);
        let ch = container_size[1].max(240.0);
        let [w, h] = self.card_size();
        let m = IN_APP_CUA_PIP_MARGIN;
        let max_x = (cw - w - m).max(m);
        let max_y = (ch - h - m).max(m);
        match phase {
            Phase::Down => {
                let origin = self.resolved_position(container_size, bottom_reserve);
                self.drag_origin = Some(origin);
            }
            Phase::Move => {
                if dx.abs() > 1.5 || dy.abs() > 1.5 || self.pos.is_some() {
                    let origin = self
                        .drag_origin
                        .unwrap_or_else(|| self.resolved_position(container_size, bottom_reserve));
                    self.pos = Some([
                        (origin[0] + dx).clamp(m, max_x),
                        (origin[1] + dy).clamp(m, max_y),
                    ]);
                }
            }
            Phase::Up => {
                if let Some(origin) = self.drag_origin.take()
                    && (dx.abs() > 1.5 || dy.abs() > 1.5 || self.pos.is_some())
                {
                    self.pos = Some([
                        (origin[0] + dx).clamp(m, max_x),
                        (origin[1] + dy).clamp(m, max_y),
                    ]);
                }
            }
        }
    }

    pub fn reset_position(&mut self) {
        self.pos = None;
        self.screen_pos = None;
        self.drag_origin = None;
        self.position_reset_epoch = self.position_reset_epoch.saturating_add(1);
    }

    pub fn toggle_minimized(&mut self) {
        self.minimized = !self.minimized;
    }

    pub fn dismiss(&mut self) {
        self.visible = false;
        self.drag_origin = None;
        self.dismissed_run_id = self.run_id.clone().or_else(|| Some("__manual__".into()));
    }

    pub fn record_alias(&mut self, raw: &str) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        let norm = normalize_cua_app_key(trimmed);
        if !norm.is_empty() && !self.app_aliases.iter().any(|a| a == &norm) {
            self.app_aliases.push(norm);
        }
        let low = trimmed.to_ascii_lowercase();
        if !self.app_aliases.iter().any(|a| a == &low) {
            self.app_aliases.push(low);
        }
    }

    #[must_use]
    pub fn matches_app(&self, raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let norm = normalize_cua_app_key(trimmed);
        let low = trimmed.to_ascii_lowercase();
        self.app_aliases.iter().any(|a| a == &norm || a == &low)
            || normalize_cua_app_key(&self.target_app) == norm
    }
}

/// Cleanup metadata for an evicted floating preview window (used to release per-window GPU pixels).
#[derive(Debug, Clone)]
pub struct EvictedPreview {
    pub cache_key: String,
    pub browser_tab_id: Option<String>,
}

/// Result of upserting a Computer Use floating preview window.
#[derive(Debug, Clone)]
pub struct UpsertCuaResult {
    pub window_id: String,
    pub renamed_cache_key: Option<(String, String)>,
    pub evicted: Vec<EvictedPreview>,
}

/// Per-session cascading multi-window manager for unified Browser Use & Computer Use in-app
/// floating live preview windows, plus tracking for the global click-through CUA safety indicator.
#[derive(Debug, Clone, Default)]
pub struct CuaPipSessionState {
    /// All floating preview windows across sessions, ordered back-to-front by z-order (the last
    /// visible window in a thread renders on top).
    pub windows: Vec<FloatingPreviewWindow>,
    /// Per-thread Agent-active Computer Use window ID (decoupled from user z-order clicks).
    pub active_agent_cua_window: HashMap<String, String>,
    /// Per-thread Agent-active Browser tab ID (decoupled from user z-order clicks).
    pub active_agent_browser_tab: HashMap<String, String>,
    pub last_pushed_indicator: bool,
    pub last_pushed_sig: String,
    pub indicator_excluded_window_number: Option<u32>,
}

impl CuaPipSessionState {
    #[must_use]
    pub fn visible_windows_for_thread(&self, thread_id: &str) -> Vec<&FloatingPreviewWindow> {
        self.windows
            .iter()
            .filter(|w| w.thread_id == thread_id && w.should_show())
            .collect()
    }

    #[cfg(test)]
    #[must_use]
    pub fn visible_cua_windows_for_thread(&self, thread_id: &str) -> Vec<&FloatingPreviewWindow> {
        self.windows
            .iter()
            .filter(|w| {
                w.thread_id == thread_id
                    && w.kind == AutomationPreviewKind::ComputerUse
                    && w.should_show()
            })
            .collect()
    }

    #[cfg(test)]
    #[must_use]
    pub fn visible_browser_windows_for_thread(
        &self,
        thread_id: &str,
    ) -> Vec<&FloatingPreviewWindow> {
        self.windows
            .iter()
            .filter(|w| {
                w.thread_id == thread_id
                    && w.kind == AutomationPreviewKind::Browser
                    && w.should_show()
            })
            .collect()
    }

    #[cfg(test)]
    #[must_use]
    pub fn top_visible_window_for_thread(&self, thread_id: &str) -> Option<&FloatingPreviewWindow> {
        self.windows
            .iter()
            .rev()
            .find(|w| w.thread_id == thread_id && w.should_show())
    }

    #[must_use]
    pub fn has_visible_window_for_thread(
        &self,
        thread_id: &str,
        kind: Option<AutomationPreviewKind>,
    ) -> bool {
        self.windows.iter().any(|w| {
            w.thread_id == thread_id
                && w.should_show()
                && kind.is_none_or(|expected| w.kind == expected)
        })
    }

    #[must_use]
    pub fn window(&self, thread_id: &str, window_id: &str) -> Option<&FloatingPreviewWindow> {
        self.windows
            .iter()
            .find(|w| w.thread_id == thread_id && w.id == window_id)
    }

    pub fn window_mut(
        &mut self,
        thread_id: &str,
        window_id: &str,
    ) -> Option<&mut FloatingPreviewWindow> {
        self.windows
            .iter_mut()
            .find(|w| w.thread_id == thread_id && w.id == window_id)
    }

    /// Returns the Agent's active Computer Use window (decoupled from user z-order and preview
    /// dismissal) so the OS-level click-through `Ctrl+Shift+Esc` safety cue always stays visible
    /// while desktop automation is actively running.
    #[must_use]
    pub fn active_cua_indicator_window(&self) -> Option<&FloatingPreviewWindow> {
        for (tid, wid) in &self.active_agent_cua_window {
            if let Some(w) = self.window(tid, wid)
                && w.kind == AutomationPreviewKind::ComputerUse
                && w.active
            {
                return Some(w);
            }
        }
        self.windows
            .iter()
            .rev()
            .find(|w| w.kind == AutomationPreviewKind::ComputerUse && w.active)
    }

    /// Returns the Agent's active Computer Use window to receive live PNG frame polling (preferring
    /// the Agent's current active target, never redirected by the user clicking a sibling card).
    #[must_use]
    pub fn active_cua_window_for_polling(
        &self,
        preferred_thread: Option<&str>,
    ) -> Option<&FloatingPreviewWindow> {
        if let Some(tid) = preferred_thread
            && let Some(wid) = self.active_agent_cua_window.get(tid)
            && let Some(w) = self.window(tid, wid)
            && w.kind == AutomationPreviewKind::ComputerUse
            && w.active
        {
            return Some(w);
        }
        self.active_cua_indicator_window()
    }

    #[must_use]
    pub fn should_show_indicator(&self, tripped: bool) -> bool {
        !tripped && self.active_cua_indicator_window().is_some()
    }

    /// Promotes `(thread_id, window_id)` to the top of the z-order stack without shifting its
    /// screen position so the window stays steady under the pointer.
    pub fn bring_to_front(&mut self, thread_id: &str, window_id: &str) -> bool {
        let Some(idx) = self
            .windows
            .iter()
            .position(|w| w.thread_id == thread_id && w.id == window_id)
        else {
            return false;
        };
        if idx + 1 < self.windows.len() {
            let win = self.windows.remove(idx);
            self.windows.push(win);
            return true;
        }
        false
    }

    /// Compacts `cascade_slot` values for visible unpinned windows of `kind` in `thread_id` into
    /// dense `0, 1, 2, ...` indices while preserving each window's relative cascade order.
    fn compact_cascade_slots_for_thread(&mut self, thread_id: &str, kind: AutomationPreviewKind) {
        let mut indices: Vec<(usize, usize)> = self
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                let unpinned = match kind {
                    AutomationPreviewKind::Browser => w.pos.is_none(),
                    AutomationPreviewKind::ComputerUse => w.screen_pos.is_none(),
                };
                w.thread_id == thread_id && w.kind == kind && w.should_show() && unpinned
            })
            .map(|(i, w)| (i, w.cascade_slot))
            .collect();
        // Keep smaller cascade slots first; break ties so newer windows (higher vec index) stay closer to 0.
        indices.sort_by(|(i1, s1), (i2, s2)| s1.cmp(s2).then_with(|| i2.cmp(i1)));
        for (slot, (idx, _)) in indices.into_iter().enumerate() {
            self.windows[idx].cascade_slot = slot;
        }
    }

    fn bump_cascade_slots_for_thread(&mut self, thread_id: &str, kind: AutomationPreviewKind) {
        self.compact_cascade_slots_for_thread(thread_id, kind);
        for w in &mut self.windows {
            let unpinned = match kind {
                AutomationPreviewKind::Browser => w.pos.is_none(),
                AutomationPreviewKind::ComputerUse => w.screen_pos.is_none(),
            };
            if w.thread_id == thread_id && w.kind == kind && w.should_show() && unpinned {
                w.cascade_slot = w.cascade_slot.saturating_add(1);
            }
        }
    }

    fn enforce_thread_cap(&mut self, thread_id: &str) -> Vec<EvictedPreview> {
        let mut evicted = Vec::new();
        while self
            .windows
            .iter()
            .filter(|w| w.thread_id == thread_id)
            .count()
            > IN_APP_PIP_MAX_PER_THREAD
        {
            let evict_idx = self
                .windows
                .iter()
                .position(|w| w.thread_id == thread_id && (!w.active || !w.should_show()))
                .or_else(|| self.windows.iter().position(|w| w.thread_id == thread_id));
            if let Some(idx) = evict_idx {
                let removed = self.windows.remove(idx);
                if self
                    .active_agent_cua_window
                    .get(thread_id)
                    .map(String::as_str)
                    == Some(removed.id.as_str())
                {
                    self.active_agent_cua_window.remove(thread_id);
                }
                if let Some(ref btid) = removed.browser_tab_id
                    && self
                        .active_agent_browser_tab
                        .get(thread_id)
                        .map(String::as_str)
                        == Some(btid.as_str())
                {
                    self.active_agent_browser_tab.remove(thread_id);
                }
                evicted.push(EvictedPreview {
                    cache_key: removed.preview_cache_key(),
                    browser_tab_id: removed.browser_tab_id,
                });
            } else {
                break;
            }
        }
        if !evicted.is_empty() {
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::Browser);
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
        }
        evicted
    }

    /// Creates or focuses a Browser tab floating preview window inside `thread_id`, cascading
    /// newly opened tabs diagonally so prior tabs remain readable and clickable.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_browser_window(
        &mut self,
        thread_id: &str,
        tab_id: &str,
        run_id: Option<String>,
        call_id: Option<&str>,
        title: String,
        url: Option<String>,
        action_label: String,
        mark_succeeded: bool,
    ) -> (String, Vec<EvictedPreview>) {
        let target_id = format!("browser:{tab_id}");
        if !tab_id.starts_with("pending:") {
            self.active_agent_browser_tab
                .insert(thread_id.to_owned(), tab_id.to_owned());
        }
        let existing_idx = self
            .windows
            .iter()
            .position(|w| {
                w.thread_id == thread_id
                    && w.kind == AutomationPreviewKind::Browser
                    && w.browser_tab_id.as_deref() == Some(tab_id)
            })
            .or_else(|| {
                call_id.and_then(|cid| {
                    self.windows.iter().position(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::Browser
                            && w.pending_call_id.as_deref() == Some(cid)
                    })
                })
            });

        if let Some(idx) = existing_idx {
            let mut win = self.windows.remove(idx);
            if let Some(cid) = call_id {
                // Remove any orphaned `browser:pending:{cid}` placeholder when a real tab_id
                // matched an already-open tab window.
                let pending_id = format!("browser:pending:{cid}");
                self.windows.retain(|w| {
                    !(w.thread_id == thread_id
                        && w.kind == AutomationPreviewKind::Browser
                        && w.id == pending_id)
                });
                for w in &mut self.windows {
                    if w.thread_id == thread_id
                        && w.kind == AutomationPreviewKind::Browser
                        && w.pending_call_id.as_deref() == Some(cid)
                    {
                        w.pending_call_id = None;
                    }
                }
            }
            if win.run_id != run_id {
                win.dismissed_run_id = None;
            }
            win.id = target_id.clone();
            win.browser_tab_id = Some(tab_id.to_owned());
            if let Some(u) = url {
                win.browser_url = Some(u);
            }
            if !title.trim().is_empty()
                && (win.target_app.trim().is_empty() || title != "内置浏览器")
            {
                win.target_app = title;
            }
            win.run_id = run_id;
            win.action_label = action_label;
            win.active = true;
            win.completed = false;
            win.visible = !win.is_dismissed_for_current_run();
            if mark_succeeded {
                win.has_succeeded = true;
                win.pending_call_id = None;
            } else if let Some(cid) = call_id {
                win.pending_call_id = Some(cid.to_owned());
            }
            self.windows.push(win);
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::Browser);
            return (target_id, Vec::new());
        }

        self.bump_cascade_slots_for_thread(thread_id, AutomationPreviewKind::Browser);
        self.windows.push(FloatingPreviewWindow {
            id: target_id.clone(),
            kind: AutomationPreviewKind::Browser,
            thread_id: thread_id.to_owned(),
            run_id,
            dismissed_run_id: None,
            visible: true,
            active: true,
            completed: false,
            minimized: false,
            cascade_slot: 0,
            pos: None,
            screen_pos: None,
            position_reset_epoch: 0,
            drag_origin: None,
            browser_tab_id: Some(tab_id.to_owned()),
            browser_url: url,
            target_app: if title.trim().is_empty() {
                "内置浏览器".to_owned()
            } else {
                title
            },
            previous_target_app: None,
            target_window_id: None,
            app_aliases: Vec::new(),
            action_label,
            pending_call_id: (!mark_succeeded)
                .then(|| call_id.map(ToOwned::to_owned))
                .flatten(),
            has_succeeded: mark_succeeded,
            latest_attachment_id: None,
        });
        let evicted = self.enforce_thread_cap(thread_id);
        (target_id, evicted)
    }

    /// Creates or focuses a Computer Use target app/window floating preview inside `thread_id`,
    /// deduplicating by `pending_call_id`, `window_id`, or normalized app alias.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_cua_window(
        &mut self,
        thread_id: &str,
        run_id: Option<String>,
        call_id: Option<&str>,
        app_name: Option<&str>,
        window_id: Option<&str>,
        fallback_label: &str,
        action_label: String,
        mark_succeeded: bool,
    ) -> UpsertCuaResult {
        let clean_app = app_name
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().all(|c| c.is_ascii_digit()));
        let clean_wid = window_id.map(str::trim).filter(|s| !s.is_empty());

        let call_match_idx = call_id.and_then(|cid| {
            self.windows.iter().position(|w| {
                w.thread_id == thread_id
                    && w.kind == AutomationPreviewKind::ComputerUse
                    && w.pending_call_id.as_deref() == Some(cid)
            })
        });
        let call_matched_valid = if let Some(idx) = call_match_idx {
            let win = &mut self.windows[idx];
            if win.has_succeeded
                && win.id != "cua:__desktop__"
                && clean_app.is_some_and(|app| !win.matches_app(app))
            {
                // A no-arg call provisionally tagged this confirmed app on ToolStarted, then
                // completed on a genuinely different frontmost app: clear the pending tag here and
                // route to the detected app's own window so aliases/pixels never mix across apps.
                win.pending_call_id = None;
                None
            } else {
                Some(idx)
            }
        } else {
            None
        };

        let existing_idx = call_matched_valid
            .or_else(|| {
                clean_wid.and_then(|wid| {
                    self.windows.iter().position(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::ComputerUse
                            && w.target_window_id.as_deref() == Some(wid)
                    })
                })
            })
            .or_else(|| {
                clean_app.and_then(|app| {
                    self.windows.iter().position(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::ComputerUse
                            && w.matches_app(app)
                    })
                })
            })
            .or_else(|| {
                // When a tool call omits both `app` and `windowId` (e.g. `computer_screenshot` or
                // `computer_key` against the current target), reuse the Agent's active CUA window
                // (never hijacked by user z-order clicks); or upgrade a generic placeholder once a
                // real app name arrives.
                if clean_app.is_none() && clean_wid.is_none() {
                    self.active_agent_cua_window
                        .get(thread_id)
                        .and_then(|aid| {
                            self.windows.iter().position(|w| {
                                w.thread_id == thread_id
                                    && w.kind == AutomationPreviewKind::ComputerUse
                                    && w.id == *aid
                            })
                        })
                        .or_else(|| {
                            self.windows.iter().rposition(|w| {
                                w.thread_id == thread_id
                                    && w.kind == AutomationPreviewKind::ComputerUse
                            })
                        })
                } else {
                    self.windows.iter().rposition(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::ComputerUse
                            && w.id == "cua:__desktop__"
                    })
                }
            });

        // Only the target CUA app currently driven by the Agent should remain `active = true`.
        for w in &mut self.windows {
            if w.thread_id == thread_id && w.kind == AutomationPreviewKind::ComputerUse {
                w.active = false;
            }
        }

        if let Some(idx) = existing_idx {
            let mut win = self.windows.remove(idx);
            let old_cache_key = win.preview_cache_key();
            if win.run_id != run_id {
                win.dismissed_run_id = None;
            }
            if let Some(app) = clean_app {
                if !win.target_app.trim().is_empty() && win.target_app != app {
                    win.previous_target_app = Some(win.target_app.clone());
                }
                win.target_app = app.to_owned();
                win.record_alias(app);
                if win.id == "cua:__desktop__" {
                    let norm = normalize_cua_app_key(app);
                    if !norm.is_empty() {
                        win.id = format!("cua:{norm}");
                    }
                }
            } else if win.target_app.trim().is_empty() {
                win.target_app = fallback_label.to_owned();
            }
            if let Some(wid) = clean_wid {
                win.target_window_id = Some(wid.to_owned());
            }
            win.run_id = run_id;
            win.action_label = action_label;
            win.active = true;
            win.completed = false;
            win.visible = !win.is_dismissed_for_current_run();
            if mark_succeeded {
                win.has_succeeded = true;
                win.previous_target_app = None;
                win.pending_call_id = None;
            } else if let Some(cid) = call_id {
                win.pending_call_id = Some(cid.to_owned());
            }
            let new_cache_key = win.preview_cache_key();
            let renamed_cache_key =
                (old_cache_key != new_cache_key).then_some((old_cache_key, new_cache_key));
            let out_id = win.id.clone();
            self.windows.push(win);
            self.active_agent_cua_window
                .insert(thread_id.to_owned(), out_id.clone());
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
            return UpsertCuaResult {
                window_id: out_id,
                renamed_cache_key,
                evicted: Vec::new(),
            };
        }

        let norm_key = clean_app
            .map(normalize_cua_app_key)
            .filter(|k| !k.is_empty())
            .or_else(|| clean_wid.map(|w| format!("win-{w}")))
            .unwrap_or_else(|| "__desktop__".to_owned());
        let id = format!("cua:{norm_key}");
        let display_app = clean_app
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| fallback_label.to_owned());

        self.bump_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
        let mut created = FloatingPreviewWindow {
            id: id.clone(),
            kind: AutomationPreviewKind::ComputerUse,
            thread_id: thread_id.to_owned(),
            run_id,
            dismissed_run_id: None,
            visible: true,
            active: true,
            completed: false,
            minimized: false,
            cascade_slot: 0,
            pos: None,
            screen_pos: None,
            position_reset_epoch: 0,
            drag_origin: None,
            browser_tab_id: None,
            browser_url: None,
            target_app: display_app,
            previous_target_app: None,
            target_window_id: clean_wid.map(ToOwned::to_owned),
            app_aliases: Vec::new(),
            action_label,
            pending_call_id: (!mark_succeeded)
                .then(|| call_id.map(ToOwned::to_owned))
                .flatten(),
            has_succeeded: mark_succeeded,
            latest_attachment_id: None,
        };
        if let Some(app) = clean_app {
            created.record_alias(app);
        }
        self.windows.push(created);
        self.active_agent_cua_window
            .insert(thread_id.to_owned(), id.clone());
        let evicted = self.enforce_thread_cap(thread_id);
        UpsertCuaResult {
            window_id: id,
            renamed_cache_key: None,
            evicted,
        }
    }

    pub fn remove_browser_tab(&mut self, thread_id: &str, tab_id: &str) -> bool {
        let before = self.windows.len();
        self.windows.retain(|w| {
            !(w.thread_id == thread_id
                && w.kind == AutomationPreviewKind::Browser
                && w.browser_tab_id.as_deref() == Some(tab_id))
        });
        let removed = self.windows.len() != before;
        if removed {
            if self
                .active_agent_browser_tab
                .get(thread_id)
                .map(String::as_str)
                == Some(tab_id)
            {
                let next = self
                    .windows
                    .iter()
                    .rev()
                    .find(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::Browser
                            && w.browser_tab_id
                                .as_deref()
                                .is_some_and(|tid| !tid.starts_with("pending:"))
                    })
                    .and_then(|w| w.browser_tab_id.clone());
                if let Some(next_tid) = next {
                    self.active_agent_browser_tab
                        .insert(thread_id.to_owned(), next_tid);
                } else {
                    self.active_agent_browser_tab.remove(thread_id);
                }
            }
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::Browser);
        }
        removed
    }

    /// Rolls back a failed CUA tool call (e.g. policy-blocked `open_app("com.apple.Terminal")`):
    /// removes a brand-new window that never succeeded, or restores `previous_target_app` on an
    /// already-active window.
    pub fn rollback_failed_cua_call(
        &mut self,
        thread_id: &str,
        call_id: Option<&str>,
    ) -> Option<String> {
        let idx = call_id
            .and_then(|cid| {
                self.windows.iter().position(|w| {
                    w.thread_id == thread_id
                        && w.kind == AutomationPreviewKind::ComputerUse
                        && w.pending_call_id.as_deref() == Some(cid)
                })
            })
            .or_else(|| {
                self.active_agent_cua_window.get(thread_id).and_then(|aid| {
                    self.windows.iter().position(|w| {
                        w.thread_id == thread_id
                            && w.kind == AutomationPreviewKind::ComputerUse
                            && w.id == *aid
                    })
                })
            })
            .or_else(|| {
                self.windows.iter().rposition(|w| {
                    w.thread_id == thread_id
                        && w.kind == AutomationPreviewKind::ComputerUse
                        && w.active
                })
            })?;

        if !self.windows[idx].has_succeeded && self.windows[idx].pending_call_id.is_some() {
            let removed = self.windows.remove(idx);
            if self
                .active_agent_cua_window
                .get(thread_id)
                .map(String::as_str)
                == Some(removed.id.as_str())
            {
                let next = self
                    .windows
                    .iter_mut()
                    .rev()
                    .find(|w| {
                        w.thread_id == thread_id && w.kind == AutomationPreviewKind::ComputerUse
                    })
                    .map(|w| {
                        if removed.active && !w.completed {
                            w.active = true;
                        }
                        w.id.clone()
                    });
                if let Some(next_id) = next {
                    self.active_agent_cua_window
                        .insert(thread_id.to_owned(), next_id);
                } else {
                    self.active_agent_cua_window.remove(thread_id);
                }
            }
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
            return Some(removed.preview_cache_key());
        }
        let win = &mut self.windows[idx];
        win.pending_call_id = None;
        if let Some(prev) = win.previous_target_app.take() {
            win.target_app = prev;
        }
        win.action_label = "桌面步骤出错".to_owned();
        None
    }

    /// Marks every window belonging to `thread_id` finished when a run terminates, returning
    /// `(preview_cache_key, target_app)` for active CUA windows so their final frame can refresh.
    pub fn mark_thread_run_finished(
        &mut self,
        thread_id: &str,
        completed_cleanly: bool,
    ) -> Vec<(String, String)> {
        let preferred_cua_id = self.active_agent_cua_window.remove(thread_id);
        self.active_agent_browser_tab.remove(thread_id);
        let mut cua_to_refresh = Vec::new();
        for w in &mut self.windows {
            if w.thread_id != thread_id {
                continue;
            }
            let was_active = w.active || preferred_cua_id.as_deref() == Some(w.id.as_str());
            w.active = false;
            w.completed = completed_cleanly;
            w.pending_call_id = None;
            w.action_label = match w.kind {
                AutomationPreviewKind::Browser => {
                    if completed_cleanly {
                        "浏览已完成".to_owned()
                    } else {
                        "浏览已结束".to_owned()
                    }
                }
                AutomationPreviewKind::ComputerUse => {
                    if was_active {
                        cua_to_refresh.push((w.preview_cache_key(), w.target_app.clone()));
                    }
                    if completed_cleanly {
                        "桌面操控已完成".to_owned()
                    } else {
                        // Align with ZCode `turn-failed`: failed/interrupted turns close/hide CUA
                        // preview windows cleanly without leaving a stale panel or green badge.
                        w.visible = false;
                        "桌面操控已结束".to_owned()
                    }
                }
            };
        }
        if !completed_cleanly {
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
        }
        cua_to_refresh
    }

    /// ZCode `pipBeginTurn` barrier: starting a new turn in `thread_id` clears the previous turn's
    /// green completion badge and dismissal markers and hides stale completed CUA preview windows
    /// until the new turn actually binds a desktop target (while preserving user `screen_pos`).
    pub fn begin_cua_turn_for_thread(&mut self, thread_id: &str, run_id: Option<&str>) -> bool {
        let mut changed = self.active_agent_cua_window.remove(thread_id).is_some();
        for w in &mut self.windows {
            if w.thread_id != thread_id || w.kind != AutomationPreviewKind::ComputerUse {
                continue;
            }
            if w.completed || w.active || w.visible || w.dismissed_run_id.is_some() {
                changed = true;
            }
            w.active = false;
            w.completed = false;
            w.visible = false;
            w.dismissed_run_id = None;
            w.pending_call_id = None;
            if let Some(rid) = run_id {
                w.run_id = Some(rid.to_owned());
            }
        }
        if changed {
            self.compact_cascade_slots_for_thread(thread_id, AutomationPreviewKind::ComputerUse);
        }
        changed
    }

    /// Permanently removes every Computer Use preview window belonging to `thread_id` (e.g. on
    /// `CuaVisualEvent::SessionClosed` or thread deletion), returning removed cache keys for GPU
    /// buffer cleanup.
    pub fn remove_cua_windows_for_thread(&mut self, thread_id: &str) -> Vec<String> {
        self.active_agent_cua_window.remove(thread_id);
        let mut removed_keys = Vec::new();
        self.windows.retain(|w| {
            if w.thread_id == thread_id && w.kind == AutomationPreviewKind::ComputerUse {
                removed_keys.push(w.preview_cache_key());
                false
            } else {
                true
            }
        });
        removed_keys
    }

    /// Marks any currently active CUA floating preview windows for `thread_id` inactive when
    /// `CuaVisualEvent::TurnEnded` or `SessionClosed` arrives, preserving any already-set
    /// `completed` status from `RunCompleted`.
    pub fn deactivate_cua_windows_for_thread(&mut self, thread_id: &str) -> bool {
        let mut changed = self.active_agent_cua_window.remove(thread_id).is_some();
        for w in &mut self.windows {
            if w.thread_id == thread_id && w.kind == AutomationPreviewKind::ComputerUse && w.active
            {
                w.active = false;
                w.pending_call_id = None;
                if !w.completed {
                    w.action_label = "桌面操控已结束".to_owned();
                }
                changed = true;
            }
        }
        changed
    }

    pub fn handle_drag(
        &mut self,
        thread_id: &str,
        window_id: &str,
        delta: [f32; 2],
        phase: Phase,
        container_size: [f32; 2],
        bottom_reserve: f32,
    ) {
        if matches!(phase, Phase::Down) {
            self.bring_to_front(thread_id, window_id);
        }
        if let Some(win) = self.window_mut(thread_id, window_id) {
            win.handle_drag(delta[0], delta[1], phase, container_size, bottom_reserve);
        }
    }

    pub fn reset_position(&mut self, thread_id: &str, window_id: &str) {
        let mut kind = None;
        if let Some(win) = self.window_mut(thread_id, window_id) {
            win.reset_position();
            win.cascade_slot = 0;
            kind = Some(win.kind);
        }
        if let Some(k) = kind {
            self.compact_cascade_slots_for_thread(thread_id, k);
        }
    }

    pub fn toggle_minimized(&mut self, thread_id: &str, window_id: &str) {
        self.bring_to_front(thread_id, window_id);
        if let Some(win) = self.window_mut(thread_id, window_id) {
            win.toggle_minimized();
        }
    }

    pub fn dismiss_window(&mut self, thread_id: &str, window_id: &str) {
        let mut kind = None;
        if let Some(win) = self.window_mut(thread_id, window_id) {
            win.dismiss();
            kind = Some(win.kind);
        }
        if let Some(k) = kind {
            self.compact_cascade_slots_for_thread(thread_id, k);
        }
    }
}

/// Non-modal confirmation state shown above the composer when a submission references one or
/// more currently disabled built-in capability MCPs (`builtin:computer-use` / `builtin:browser-use`).
#[derive(Debug, Clone)]
pub struct PendingCapabilityEnablePrompt {
    /// Deduplicated `(mcp_id, display_name)` pairs in first-seen order for all disabled built-in
    /// capabilities required by this submission.
    pub missing_mcps: Vec<(&'static str, &'static str)>,
    pub host_id: HostId,
    /// Stashed final outgoing text to dispatch when user chooses `[启用并发送]`.
    pub text: String,
    /// Stashed text-only outgoing text when user chooses `[仅发送文本]` (omitting disabled
    /// `[MCP: ...]` instructions or `/computer` / `/browser` / `/chrome` rewrites).
    pub text_only_text: String,
    /// Stashed `@file` / `@thread` mention pills for local showcase rendering.
    pub mention_pills: Vec<String>,
    /// Stashed pending image attachments.
    pub attachments: Vec<ComposerImageDraft>,
    /// Stashed skill references to pass alongside the message on `[启用并发送]`.
    pub skill_refs: Vec<SkillRef>,
    /// Optional running send mode override captured when the user pressed Enter / ⌘↵.
    pub override_running_mode: Option<RunningSendMode>,
    /// Lossless composer draft snapshot so `[取消]` restores text, inline pills, and attachments.
    pub draft_snapshot: ComposerDraftSnapshot,
}

pub struct DesktopState {
    pub store: ClientStore,
    pub live_mode: bool,
    pub host_bridge: Option<HostBridge>,
    pub local_host_id: Option<HostId>,
    pub local_lan_addr: Option<String>,
    pub local_profile_dir: Option<PathBuf>,
    pub local_host_error: Option<String>,
    pub host_colors: HashMap<String, HostDotColor>,
    pub composer: ComposerState,
    // Bottom terminal drawer multi-tab state (matching legacy `terminal-drawer.tsx`)
    pub bottom_terminals: Vec<BottomTerminalTab>,
    pub active_bottom_terminal_seq: Option<usize>,
    pub next_bottom_terminal_seq: usize,
    pub(crate) project_tools: project_tools::ProjectTools,
    // Appearance & window chrome
    pub theme_mode: ThemeMode,
    pub accent: AccentPreset,
    pub frosted_chrome: bool,
    pub appearance: AppearanceConfig,
    pub applied_mono_slot: &'static str,
    pub applied_color_scheme: rune::ColorScheme,
    pub window_focused: bool,
    // Primary & secondary navigation
    pub nav: PrimaryNav,
    pub home_view: HomeView,
    pub rail_width: f32,
    pub rail_drag_origin_w: Option<f32>,
    pub rail_hovered: Option<PrimaryNav>,
    pub sidebar_open: bool,
    pub sidebar_width: f32,
    pub sidebar_drag_origin_w: Option<f32>,
    pub workbench_drag_origin_w: Option<f32>,
    pub terminal_drag_origin_frac: Option<f32>,
    pub active_splitter: Option<SplitterId>,
    pub hovered_splitter: Option<SplitterId>,
    pub content_width: f32,
    pub content_height: f32,
    pub main_col_width: f32,
    pub main_col_height: f32,
    /// Measured width of `thread-transcript-stage` (reflects actual available width even when
    /// `ThreadDetails` is docked beside the transcript).
    pub transcript_stage_width: f32,
    // Secondary sidebar arrangement, expand state, and context menus
    pub projects: Vec<ProjectUiItem>,
    pub expanded_projects: HashSet<String>,
    /// Collapsed worktree keys (`"{project_id}::main"` or `"{project_id}::{worktree_id}"`);
    /// worktree rows default to expanded so newly hydrated worktrees are visible immediately.
    pub collapsed_worktrees: HashSet<String>,
    /// Per-bucket visible thread limits in the sidebar (`wt::{project_id}::{wt_suffix}`,
    /// `proj::{project_id}`, `flat::updated`, `status::{label}`). Buckets default to 5 (project /
    /// worktree) or 20 (flat / status) and expand incrementally on 「显示更多」.
    pub sidebar_group_visible_limits: HashMap<String, usize>,
    /// Sidebar buckets the user explicitly folded via 「显示更少」; cleared on thread switches
    /// or clicking 「显示更多」 so auto-reveal does not fight an explicit collapse.
    pub sidebar_group_user_folded: HashSet<String>,
    /// Whether the pinned sidebar section (> 20 items) is currently expanded.
    pub sidebar_pinned_expanded: bool,
    /// Probed Git repository status & main working directory branch per project ID.
    pub project_git_info: HashMap<String, (bool, Option<String>)>,
    pub sidebar_menu_open: bool,
    pub sidebar_grouping: SidebarGrouping,
    pub sidebar_thread_order: SidebarThreadOrder,
    pub sidebar_status_scope: SidebarStatusScope,
    pub sidebar_show_time: bool,
    pub sidebar_show_archived: bool,
    pub sidebar_context_menu: Option<SidebarContextMenu>,
    // Multi-host + thread display data + active composer selections
    pub hosts: Vec<HostUiMeta>,
    pub threads: Vec<ThreadDisplay>,
    pub selected_project_id: Option<String>,
    pub selected_host_id: String,
    pub selected_project_name: String,
    pub selected_host_name: String,
    pub selected_worktree_id: Option<String>,
    pub selected_branch: String,
    pub workspace_is_git: bool,
    pub workspace_branches: Vec<String>,
    pub selected_instance_id: Option<String>,
    pub selected_model_id: Option<String>,
    pub selected_permission_mode: PermissionMode,
    pub selected_plan_mode: bool,
    pub selected_effort: Option<String>,
    /// Per-`(host_id, instance_id, model_id)` reasoning effort memory so switching models restores each
    /// model's own preferred thinking depth cleanly.
    pub model_effort_prefs: HashMap<(String, String, String), Option<String>>,
    pub selected_agent_label: String,
    pub project_picker_open: bool,
    pub host_picker_open: bool,
    pub workdir_picker_open: bool,
    pub branch_picker_open: bool,
    pub agent_picker_open: bool,
    pub composer_attach_menu_open: bool,
    pub model_picker_tab: String,
    pub model_picker_search: TextEdit,
    pub model_picker_permission_open: bool,
    /// Pre-catalog favorites are the baseline until a host is customized.
    pub favorite_models: HashSet<String>,
    pub favorite_models_by_host: HashMap<String, std::collections::BTreeSet<String>>,
    pub branch_search_edit: TextEdit,
    pub new_branch_edit: TextEdit,
    pub new_worktree_edit: TextEdit,
    /// Independent per-block/per-group expand overrides keyed by stable block ID
    /// (reasoning blocks, tool groups, individual tools, subagents).
    pub transcript_block_expanded: HashMap<String, bool>,
    /// Per-code-block line-wrap overrides keyed by `<markdown-key>:<code-index>`.
    pub wrapped_code_blocks: HashSet<String>,
    /// Scroll-driven opacity (`0.0` at bottom, `1.0` when scrolled up) for the jump-to-bottom pill.
    pub transcript_jump_opacity: Live<f32>,
    /// GPU `Live` motion tracks for streaming reasoning horizontal marquee and summary-group
    /// tail preview vertical roll transitions across `spec.poll` commits.
    pub transcript_motion: TranscriptMotionState,
    /// Whether the transcript scroll viewport auto-sticks to the bottom (always `true` in normal
    /// runtime; only toggled by snap scenes inspecting top-of-turn work items).
    pub transcript_stick_bottom: bool,
    /// State-driven bottom-follow flag toggled strictly on `El::on_at_bottom_if` edge transitions
    /// (`offset >= max - 1.0`). Combined with `transcript_stick_bottom` and
    /// `transcript_at_bottom_exact` to gate `ScrollSpec.stick_bottom` so Rune's `settle_all()` on
    /// macOS window uncover/refocus never re-pins a scrolled-up viewport back to the bottom.
    pub transcript_follow_bottom: bool,
    /// Whether the transcript scroll viewport is currently near its bottom edge (72px threshold,
    /// updated from `on_scroll_offset`, driving the jump-to-bottom pill and `launch_sent_bubble`).
    pub transcript_at_bottom: Arc<AtomicBool>,
    /// Exact bottom proximity (`dist_from_bottom <= 1.0`), updated synchronously inside
    /// `on_scroll_offset` so even if `settle_all()` runs before `Action::AtBottom` drains,
    /// `view()` already sees `false` on the very first frame after scrolling up.
    pub transcript_at_bottom_exact: Arc<AtomicBool>,
    /// Last `ScrollSpec.stick_bottom` value committed by `view()`, used by `on_at_bottom_if` to
    /// ensure a mid-glide commit that temporarily saw `at_bottom_exact == false` still re-commits
    /// `stick_bottom: true` once the glide lands at bottom.
    pub transcript_committed_stick_bottom: Arc<AtomicBool>,
    /// Deferred bottom-scroll request set by `open_thread` (when no `&mut Tx` is in scope, e.g.
    /// async `HostConnected` thread restoration) and drained via `drain_pending_transcript_scroll`
    /// in `spec.poll` or immediately by `open_thread_tx`.
    pub pending_scroll_transcript_bottom: bool,
    /// Monotonic local send ID used to key newly submitted user bubbles (`u-local-{id}/bubble`)
    /// for Rune `Tx::launch` composer-to-transcript flights.
    pub next_local_send_id: u64,
    /// Optimistic live user messages pending or matched to daemon `MessageUser` echo.
    pub pending_live_sends: Vec<OptimisticUserMessage>,
    pub(crate) delivery: delivery::DeliveryState,
    /// Last bubble key passed to `tx.launch("composer_input", ...)` (observable for tests/diag).
    pub last_launched_bubble_key: Option<String>,
    /// Open floating action menu anchored to a user message bubble's inside-right chevron.
    pub user_message_menu: Option<UserMessageMenuState>,
    /// Optional element key whose Rune `.help(...)` tooltip is force-opened (used solely by
    /// headless visual verification snap scenes; always `None` during normal interactive use).
    pub force_tooltip_key: Option<String>,
    /// Temporary inline "copied" check-icon feedback key + expiry.
    pub copied_feedback_key: Option<String>,
    pub copied_feedback_expires_at: Option<Instant>,
    /// Cached immutable Git diffs per turn checkpoint pair `(baseline_id, final_id)`.
    pub turn_checkpoint_diffs: HashMap<(String, String), TurnCheckpointDiff>,
    /// Deduplication set for in-flight `BridgeCommand::TurnCheckpointDiff` requests.
    pub turn_checkpoint_diffs_in_flight: HashSet<(String, String)>,
    /// Side Turn Navigator hover / active / bookmark state.
    pub turn_nav_hovered_rail: Option<usize>,
    pub turn_nav_hovered_card: bool,
    pub turn_nav_active_preview: Option<usize>,
    /// Short grace deadline (~140ms) before dismissing the hover preview card after leaving both
    /// the tick bar and the hover-bridge card wrapper, eliminating flicker on pointer travel.
    pub turn_nav_close_deadline: Option<Instant>,
    pub force_turn_nav_preview_idx: Option<usize>,
    pub turn_nav_active_idx: usize,
    pub turn_nav_active_atomic: Arc<AtomicUsize>,
    pub turn_nav_scroll_metrics: Arc<Mutex<TurnNavScrollMetrics>>,
    pub bookmarked_turns: HashSet<(String, String)>,
    pub approval_decision: ApprovalDecision,
    pub approval_deny_feedback_open: bool,
    pub approval_deny_feedback_edit: TextEdit,
    pub approval_deny_feedback_req_id: Option<String>,
    pub plan_bar_expanded: bool,
    /// Per-thread queued follow-up messages submitted while an Agent run is in progress.
    pub thread_follow_up_queues: HashMap<String, Vec<QueuedFollowUp>>,
    pub next_follow_up_id: u64,
    pub follow_up_queue_expanded: bool,
    /// In-flight `run.steer` attempts keyed by `local_steer_id`, storing `(thread_id, item)`.
    pub pending_steer_inflight: HashMap<u64, (String, QueuedFollowUp)>,
    /// Steer item waiting for `run.interrupt` to settle before immediately starting the next run.
    pub pending_steer_after_interrupt: HashMap<String, QueuedFollowUp>,
    /// Threads explicitly stopped by the user via the Stop button (protects queued follow-ups
    /// from auto-draining until the user chooses to resume or send).
    pub user_interrupted_threads: HashSet<String>,
    pub question_draft_selected: HashMap<String, Vec<String>>,
    pub question_draft_custom: HashMap<String, TextEdit>,
    /// Active tab inside the center conversation header: `"main"`, `"subagent:<child_thread_id>"`,
    /// or `"subagent-directory"`.
    pub active_thread_tab: String,
    /// Explicitly opened subagent tabs per parent `thread_id` (`(child_thread_id, title_hint)`),
    /// merged with `delegated_tasks_by_thread` in the main conversation multi-tab strip.
    pub pinned_thread_subagent_tabs: HashMap<String, Vec<(String, String)>>,
    /// Delegated child thread IDs explicitly dismissed (`×`) from the main conversation header
    /// multi-tab strip; re-clicking a subagent row/item removes its ID here and re-focuses it.
    pub dismissed_thread_subagent_tabs: HashSet<String>,
    /// Parent `thread_id`s that currently have the `子代理目录` tab open in the main header.
    pub thread_subagent_directory_open: HashSet<String>,
    /// Cached host-orchestrated cross-agent delegated tasks keyed by parent `thread_id`.
    pub delegated_tasks_by_thread: HashMap<String, Vec<DelegatedTaskView>>,
    /// Compact bottom composer draft text per child `thread_id` opened in the right Workbench.
    pub workbench_subagent_drafts: HashMap<String, TextEdit>,
    /// Optional model override selected in the Workbench Subagent composer keyed by child `thread_id`.
    pub workbench_subagent_model_overrides: HashMap<String, String>,
    /// Child `thread_id` whose inline model picker popover is currently open in the Workbench.
    pub workbench_subagent_model_picker_open: Option<String>,
    /// Configured built-in and custom Subagent profiles hydrated from the active host.
    pub subagent_profiles: Vec<SubagentProfile>,
    /// Inline editor state for `Settings -> 子代理`.
    pub subagent_editor: SubagentEditorDraft,
    /// Search input in `Settings -> 子代理` list view (shown when > 6 profiles).
    pub subagent_search: TextEdit,
    /// Whether the ZCode-style above-composer Subagent Activity Popover is currently open.
    pub composer_subagent_popover_open: bool,
    /// Persistent docked `ThreadDetails` open state (preserved across thread switches and saved
    /// in `DesktopUiPrefs`; rendered docked when `main_col_width >= THREAD_DETAILS_DOCK_MIN_W`).
    pub thread_details_open: bool,
    /// Transient narrow-mode `ThreadDetails` popover state (closed on scrim click / Esc / thread
    /// switch / clicking diff without clobbering `thread_details_open`).
    pub thread_details_popover_open: bool,
    /// Transient composer context-window details popover open state.
    pub composer_context_popover_open: bool,
    /// Per-session floating preview & top-center indicator session coordinator.
    pub cua_pip: CuaPipSessionState,
    /// Standalone OS-level Computer Use preview overlay window pool (strictly session-scoped).
    pub cua_pip_overlays: crate::ui::cua_pip_window_overlay::CuaPipWindowOverlayManager,
    pub cua_indicator_overlay: Option<OverlayHandle<CuaIndicatorOverlayState>>,
    /// Transient in-process visual telemetry bus shared with the local embedded Host runtime.
    pub cua_visual_bus: Arc<pigcode_computer_use::CuaVisualEventBus>,
    /// Multi-session OS-level click-through Ghost Cursor overlay coordinator.
    pub ghost_cursors: crate::ui::cua_ghost_cursor_overlay::GhostCursorOverlayManager,
    /// Last active thread ID synced for CUA per-window live preview streams.
    pub last_cua_live_stream_thread: Option<String>,
    /// Last measured `[width, height]` of `thread-conversation-col` used to clamp the floating PiP.
    pub conversation_col_size: [f32; 2],
    /// Last measured height of the bottom composer dock so dragged PiP cards never cover it.
    pub composer_dock_height: f32,
    /// Completion toasts pushed by off-UI-thread maintenance workers (e.g. browser data wipe).
    pub pending_background_toasts: Arc<Mutex<VecDeque<String>>>,
    /// Completion results pushed by the background Chrome login-state importer worker.
    pub pending_chrome_import_results:
        Arc<Mutex<VecDeque<Result<pigcode_browser_engine::ChromeImportReport, String>>>>,
    /// Active file-tree right-click context menu (`(rel_path, [x, y])`).
    pub file_tree_context_menu: Option<(String, [f32; 2])>,
    pub(crate) visible_tree_watch: Option<crate::workspace_fs::VisibleTreeWatch>,
    /// Lazy loopback HTTP preview server for workspace `.html` files opened in the built-in browser.
    pub local_html_previews: HashMap<PathBuf, crate::local_html_preview::LocalHtmlPreviewServer>,
    pub pending_restore_thread_id: Option<String>,
    pub restored_initial_thread: bool,
    pub(crate) pending_read_receipts: HashMap<(HostId, ThreadId), u64>,
    // Workbench + bottom terminal drawer
    pub workbench: WorkbenchState,
    pub bot_workbench: Option<BotWorkbench>,
    pub bot_workbenches: HashMap<(HostId, pigcode_protocol::BotId, ThreadId), BotWorkbench>,
    pub bot_workbench_width: Option<f32>,
    pub channel_workbench: WorkbenchState,
    pub bot_topic_rename: Option<(ThreadId, TextEdit)>,
    pub desktop_leases: Option<pigcode_computer_use::DesktopLeaseManager>,
    pub selected_bot_topics: HashMap<(HostId, pigcode_protocol::BotId), ThreadId>,
    pub terminal_drawer_open: bool,
    pub terminal_drawer_frac: f32,
    pub wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    pub focus_window_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    pub window_size: [f32; 2],
    // Composer & transcript image attachments cache + full-window lightbox
    pub attachment_image_cache: ImageCache,
    pub composer_image_handles: HashMap<u64, Image>,
    pub attachment_images: HashMap<String, Image>,
    pub attachment_bytes: HashMap<String, Arc<[u8]>>,
    pub attachment_read_inflight: HashSet<String>,
    pub image_lightbox: Option<ImageLightboxState>,
    pub image_lightbox_zoom: ImageZoom,
    // Settings, usage dashboard, defaults, onboarding, command palette & Windows app menu
    pub usage: UsageDashboardState,
    pub usage_ring_instance_id: Option<String>,
    pub last_usage_warmup_at: Option<Instant>,
    pub project_agents: project_agents::ProjectAgents,
    pub dismissed_claude_compaction: Option<(HostId, ThreadId, i64)>,
    pub agent_defaults_by_host: HashMap<String, AgentDefaultsConfig>,
    pub draft_default_model_by_host: HashMap<String, Option<String>>,
    pub draft_fallback_notice: Option<AgentFallbackNotice>,
    pub draft_fallback_dismissed_key: Option<String>,
    /// True once the user explicitly chooses an Agent/Model in the Home Composer on the current
    /// host so asynchronous `DraftOptionsLoaded` refreshes (e.g. after adding/switching a project)
    /// do not overwrite their deliberate selection back to the host default.
    pub draft_model_explicitly_chosen: bool,
    /// Deduplication set for automatic `WorktreeList` refreshes triggered when a `ThreadChanged`
    /// event references a dynamically created Git worktree (e.g. from a Bot routine) not yet in
    /// the local client cache.
    pub worktree_refresh_inflight: HashSet<(HostId, ProjectId, WorktreeId)>,
    pub general_defaults_menu: Option<GeneralDefaultsMenu>,
    pub sidebar_project_defaults_submenu_open: bool,
    pub settings: SettingsState,
    pub bots: BotsUiState,
    pub home_schedules: HomeSchedulesState,
    pub last_desktop_activity_sent: Option<Instant>,
    pub last_desktop_activity_focused: Option<bool>,
    pub last_user_interaction: Instant,
    pub onboarding: OnboardingState,
    pub onboarding_checked_on_startup: bool,
    pub allow_startup_update_check: bool,
    pub startup_update_check_triggered: bool,
    pub palette: CommandPaletteState,
    pub app_menu: AppMenuState,
    pub pending_capability_enable: Option<PendingCapabilityEnablePrompt>,
    pub toast_message: Option<String>,
    pub toast_expires_at: Option<Instant>,
    // Knowledge Base workspace (enabled by default as of Slice 7; optionally overridden by `PIGCODE_ENABLE_KB`)
    pub kb_env_override: Option<bool>,
    pub kb: Box<crate::ui::kb::state::KbWorkspaceState>,
}

impl Default for DesktopState {
    fn default() -> Self {
        let host_runtime = HostRuntime::new(HostConfig::local_default());
        let local_summary = host_runtime.summary();
        let mut store = ClientStore::new();
        store.register_host(local_summary.clone());

        let remote_linux_id = HostId("host_linux_build".into());
        let remote_nas_id = HostId("host_nas_arm64".into());
        let remote_win_id = HostId("host_office_win11".into());
        store.register_host(HostSummary {
            id: remote_linux_id.clone(),
            name: "linux-build".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });
        store.register_host(HostSummary {
            id: remote_nas_id.clone(),
            name: "nas-arm64".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });
        store.register_host(HostSummary {
            id: remote_win_id.clone(),
            name: "office-win11".into(),
            is_local: false,
            protocol_version: PROTOCOL_VERSION,
        });

        let proj_pigcode = ProjectSummary {
            id: ProjectId("proj_pigcode".into()),
            name: "pigcode".into(),
            root_path: Some("~/workspace/rust/pigcode".into()),
            is_git: Some(true),
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        let proj_relay = ProjectSummary {
            id: ProjectId("proj_relay".into()),
            name: "pigcode-relay".into(),
            root_path: Some("/srv/pigcode/relay".into()),
            is_git: Some(true),
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        let proj_homelab = ProjectSummary {
            id: ProjectId("proj_homelab".into()),
            name: "homelab-ops".into(),
            root_path: Some("/volume1/homelab-ops".into()),
            is_git: Some(false),
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        for p in [&proj_pigcode, &proj_relay, &proj_homelab] {
            store.apply_event(HostEvent::ProjectChanged {
                project: p.clone(),
                removed: false,
            });
        }

        let wt_pigcode_feat = WorktreeSummary {
            id: WorktreeId("wt_feat_desktop".into()),
            project_id: proj_pigcode.id.clone(),
            thread_id: Some(ThreadId("th_worktree_ui".into())),
            path: "~/.pigcode/worktrees/pigcode/feat-m2-desktop".into(),
            branch: Some("feat/m2-desktop".into()),
            cwd: Some("~/.pigcode/worktrees/pigcode/feat-m2-desktop".into()),
            status: WorktreeStatus::Active,
            external: false,
            created_at: "2026-12-01T00:00:00Z".into(),
            removed_at: None,
        };
        let wt_relay_tls = WorktreeSummary {
            id: WorktreeId("wt_relay_tls".into()),
            project_id: proj_relay.id.clone(),
            thread_id: Some(ThreadId("th_tls".into())),
            path: "/srv/pigcode/worktrees/relay/fix-tls-reload".into(),
            branch: Some("fix/tls-reload".into()),
            cwd: Some("/srv/pigcode/worktrees/relay/fix-tls-reload".into()),
            status: WorktreeStatus::Active,
            external: false,
            created_at: "2026-12-01T00:00:00Z".into(),
            removed_at: None,
        };
        store.set_project_worktrees(&proj_pigcode.id, vec![wt_pigcode_feat]);
        store.set_project_worktrees(&proj_relay.id, vec![wt_relay_tls]);

        let sample_agents = sample_composer_agents();
        store.set_host_agents(
            &local_summary.id,
            sample_agents.clone(),
            Some("claude".into()),
        );
        store.set_host_agents(
            &remote_linux_id,
            sample_agents.clone(),
            Some("codex".into()),
        );
        store.set_host_agents(&remote_nas_id, sample_agents, Some("claude".into()));

        let threads = vec![
            ThreadDisplay {
                id: "th_showcase".into(),
                project_id: proj_pigcode.id.0.clone(),
                host_id: local_summary.id.0.clone(),
                title: "showcase".into(),
                subtitle: "检查 README 是否需要更新".into(),
                time_label: "刚刚".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                agent_name: "Claude Code".into(),
                worktree_id: None,
                worktree_branch: None,
                status: ThreadStatus::Running,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 6,
            },
            ThreadDisplay {
                id: "th_approve".into(),
                project_id: proj_pigcode.id.0.clone(),
                host_id: local_summary.id.0.clone(),
                title: "approve".into(),
                subtitle: "审批流与会话权限检查".into(),
                time_label: "刚刚".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                agent_name: "Claude Code".into(),
                worktree_id: None,
                worktree_branch: None,
                status: ThreadStatus::Idle,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 5,
            },
            ThreadDisplay {
                id: "th_worktree_ui".into(),
                project_id: proj_pigcode.id.0.clone(),
                host_id: local_summary.id.0.clone(),
                title: "Worktree 树形侧栏".into(),
                subtitle: "对齐多工作目录树形导航与品牌图标".into(),
                time_label: "5 分钟".into(),
                agent_id: "acp".into(),
                instance_id: Some("antigravity".into()),
                agent_name: "Antigravity".into(),
                worktree_id: Some("wt_feat_desktop".into()),
                worktree_branch: Some("feat/m2-desktop".into()),
                status: ThreadStatus::Completed,
                pinned: false,
                archived: false,
                unread: true,
                updated_rank: 4,
            },
            ThreadDisplay {
                id: "th_ws_slow".into(),
                project_id: proj_relay.id.0.clone(),
                host_id: remote_linux_id.0.clone(),
                title: "WS 慢消费者隔离".into(),
                subtitle: "为中继会话背压增加有界队列".into(),
                time_label: "10:42".into(),
                agent_id: "acp".into(),
                instance_id: Some("codex".into()),
                agent_name: "Codex".into(),
                worktree_id: None,
                worktree_branch: None,
                status: ThreadStatus::WaitingApproval,
                pinned: false,
                archived: false,
                unread: true,
                updated_rank: 3,
            },
            ThreadDisplay {
                id: "th_tls".into(),
                project_id: proj_relay.id.0.clone(),
                host_id: remote_linux_id.0.clone(),
                title: "TLS 证书加载".into(),
                subtitle: "验证 rustls 热重载边界".into(),
                time_label: "周一".into(),
                agent_id: "acp".into(),
                instance_id: Some("codex".into()),
                agent_name: "Codex".into(),
                worktree_id: Some("wt_relay_tls".into()),
                worktree_branch: Some("fix/tls-reload".into()),
                status: ThreadStatus::Completed,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 2,
            },
            ThreadDisplay {
                id: "th_docker".into(),
                project_id: proj_homelab.id.0.clone(),
                host_id: remote_nas_id.0.clone(),
                title: "Docker 备份脚本".into(),
                subtitle: "自动化增量快照校验".into(),
                time_label: "周日".into(),
                agent_id: "claude".into(),
                instance_id: Some("claude".into()),
                agent_name: "Claude Code".into(),
                worktree_id: None,
                worktree_branch: None,
                status: ThreadStatus::Idle,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 1,
            },
        ];

        let projects = vec![
            ProjectUiItem {
                id: proj_pigcode.id.0.clone(),
                name: proj_pigcode.name.clone(),
                host_id: local_summary.id.0.clone(),
                root_path: proj_pigcode.root_path.clone(),
                is_git: true,
                default_branch: Some("main".into()),
            },
            ProjectUiItem {
                id: proj_relay.id.0.clone(),
                name: proj_relay.name.clone(),
                host_id: remote_linux_id.0.clone(),
                root_path: proj_relay.root_path.clone(),
                is_git: true,
                default_branch: Some("main".into()),
            },
            ProjectUiItem {
                id: proj_homelab.id.0.clone(),
                name: proj_homelab.name.clone(),
                host_id: remote_nas_id.0.clone(),
                root_path: proj_homelab.root_path.clone(),
                is_git: false,
                default_branch: None,
            },
        ];
        let project_git_info: HashMap<String, (bool, Option<String>)> = projects
            .iter()
            .map(|p| (p.id.clone(), (p.is_git, p.default_branch.clone())))
            .collect();
        let expanded_projects: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();

        for th in &threads {
            store.apply_event(HostEvent::ThreadChanged {
                thread: ThreadSummary {
                    id: ThreadId(th.id.clone()),
                    host_id: HostId(th.host_id.clone()),
                    project_id: ProjectId(th.project_id.clone()),
                    parent_thread_id: None,
                    title: th.title.clone(),
                    status: th.status,
                    pinned: th.pinned,
                    archived: th.archived,
                    unread: th.unread,
                    read_seq: 0,
                    latest_seq: 1,
                    default_agent_id: th.agent_id.clone(),
                    default_instance_id: th.instance_id.clone(),
                    last_agent_id: Some(th.agent_id.clone()),
                    last_model_id: None,
                    observed_model_id: None,
                    observed_model_run_id: None,
                    permission_mode: PermissionMode::FullAccess,
                    plan_mode: false,
                    last_run_id: None,
                    worktree_id: th.worktree_id.clone().map(WorktreeId),
                    pending_kind: None,
                    updated_at: "2026-12-01T00:00:00Z".into(),
                },
            });
        }

        let hosts = vec![
            HostUiMeta {
                id: local_summary.id.0.clone(),
                name: "MacBook Pro".into(),
                is_local: true,
                online: true,
                channel_label: "本机内核".into(),
                dot: HostDotColor::Blue,
            },
            HostUiMeta {
                id: remote_linux_id.0.clone(),
                name: "linux-build".into(),
                is_local: false,
                online: true,
                channel_label: "直连 LAN".into(),
                dot: HostDotColor::Violet,
            },
            HostUiMeta {
                id: remote_nas_id.0.clone(),
                name: "nas-arm64".into(),
                is_local: false,
                online: true,
                channel_label: "经中继".into(),
                dot: HostDotColor::Slate,
            },
            HostUiMeta {
                id: remote_win_id.0,
                name: "office-win11".into(),
                is_local: false,
                online: false,
                channel_label: "2 小时前断开 · 仅可读缓存".into(),
                dot: HostDotColor::Slate,
            },
        ];

        let mut settings = SettingsState::sample();
        let local_id_str = local_summary.id.0.clone();
        settings.active_host_id = local_id_str.clone();
        let composer = ComposerState {
            available_skills: settings.skills.clone(),
            available_mcps: settings.mcp_servers.clone(),
            ..Default::default()
        };

        let workbench = WorkbenchState::sample();
        let mut initial_term = TerminalViewState::default();
        initial_term.cwd_name = workbench.files.root_name.clone();

        let mut state = Self {
            store,
            live_mode: false,
            host_bridge: None,
            local_host_id: None,
            local_lan_addr: None,
            local_profile_dir: None,
            local_host_error: None,
            host_colors: HashMap::new(),
            composer,
            bottom_terminals: vec![BottomTerminalTab {
                seq: 1,
                terminal: initial_term,
            }],
            active_bottom_terminal_seq: Some(1),
            next_bottom_terminal_seq: 2,
            project_tools: Default::default(),
            theme_mode: ThemeMode::Light,
            accent: AccentPreset::Graphite,
            frosted_chrome: true,
            appearance: AppearanceConfig::default(),
            applied_mono_slot: crate::ui::theme::BUNDLED_FONT_FAMILIES.1,
            applied_color_scheme: rune::ColorScheme::Light,
            window_focused: true,
            nav: PrimaryNav::Home,
            home_view: HomeView::Thread("th_showcase".into()),
            rail_width: RAIL_COLLAPSED_W,
            rail_drag_origin_w: None,
            rail_hovered: None,
            sidebar_open: true,
            sidebar_width: SIDEBAR_DEFAULT_W,
            sidebar_drag_origin_w: None,
            workbench_drag_origin_w: None,
            terminal_drag_origin_frac: None,
            active_splitter: None,
            hovered_splitter: None,
            content_width: 1306.0,
            content_height: 814.0,
            main_col_width: 960.0,
            main_col_height: 814.0,
            transcript_stage_width: 0.0,
            projects,
            expanded_projects,
            collapsed_worktrees: HashSet::new(),
            sidebar_group_visible_limits: HashMap::new(),
            sidebar_group_user_folded: HashSet::new(),
            sidebar_pinned_expanded: false,
            project_git_info,
            sidebar_menu_open: false,
            sidebar_grouping: SidebarGrouping::Project,
            sidebar_thread_order: SidebarThreadOrder::Updated,
            sidebar_status_scope: SidebarStatusScope::All,
            sidebar_show_time: true,
            sidebar_show_archived: false,
            sidebar_context_menu: None,
            hosts,
            threads,
            selected_project_id: Some(proj_pigcode.id.0),
            selected_host_id: local_id_str,
            selected_project_name: "pigcode".into(),
            selected_host_name: "MacBook Pro".into(),
            selected_worktree_id: None,
            selected_branch: "main".into(),
            workspace_is_git: true,
            workspace_branches: vec!["main".into(), "feat/m2-desktop".into()],
            selected_instance_id: Some("claude".into()),
            selected_model_id: Some("claude-sonnet-4-5".into()),
            selected_permission_mode: PermissionMode::FullAccess,
            selected_plan_mode: false,
            selected_effort: None,
            model_effort_prefs: HashMap::new(),
            selected_agent_label: "Claude Sonnet 4.5".into(),
            project_picker_open: false,
            host_picker_open: false,
            workdir_picker_open: false,
            branch_picker_open: false,
            agent_picker_open: false,
            composer_attach_menu_open: false,
            model_picker_tab: "claude".into(),
            model_picker_search: TextEdit::new(""),
            model_picker_permission_open: false,
            favorite_models_by_host: HashMap::new(),
            favorite_models: HashSet::from([
                "claude/claude-sonnet-4-5".into(),
                "codex/gpt-5.3-codex".into(),
            ]),
            branch_search_edit: TextEdit::new(""),
            new_branch_edit: TextEdit::new(""),
            new_worktree_edit: TextEdit::new(""),
            transcript_block_expanded: HashMap::new(),
            wrapped_code_blocks: HashSet::new(),
            transcript_jump_opacity: Live::new(0.0),
            transcript_motion: TranscriptMotionState::default(),
            transcript_stick_bottom: true,
            transcript_follow_bottom: true,
            transcript_at_bottom: Arc::new(AtomicBool::new(true)),
            transcript_at_bottom_exact: Arc::new(AtomicBool::new(true)),
            transcript_committed_stick_bottom: Arc::new(AtomicBool::new(true)),
            pending_scroll_transcript_bottom: false,
            next_local_send_id: 1,
            pending_live_sends: Vec::new(),
            delivery: delivery::DeliveryState::default(),
            last_launched_bubble_key: None,
            user_message_menu: None,
            force_tooltip_key: None,
            copied_feedback_key: None,
            copied_feedback_expires_at: None,
            turn_checkpoint_diffs: HashMap::new(),
            turn_checkpoint_diffs_in_flight: HashSet::new(),
            turn_nav_hovered_rail: None,
            turn_nav_hovered_card: false,
            turn_nav_active_preview: None,
            turn_nav_close_deadline: None,
            force_turn_nav_preview_idx: None,
            turn_nav_active_idx: 0,
            turn_nav_active_atomic: Arc::new(AtomicUsize::new(0)),
            turn_nav_scroll_metrics: Arc::new(Mutex::new(TurnNavScrollMetrics::default())),
            bookmarked_turns: HashSet::new(),
            approval_decision: ApprovalDecision::Pending,
            approval_deny_feedback_open: false,
            approval_deny_feedback_edit: TextEdit::new(""),
            approval_deny_feedback_req_id: None,
            plan_bar_expanded: false,
            thread_follow_up_queues: HashMap::new(),
            next_follow_up_id: 1,
            follow_up_queue_expanded: false,
            pending_steer_inflight: HashMap::new(),
            pending_steer_after_interrupt: HashMap::new(),
            user_interrupted_threads: HashSet::new(),
            question_draft_selected: HashMap::new(),
            question_draft_custom: HashMap::new(),
            active_thread_tab: "main".into(),
            pinned_thread_subagent_tabs: HashMap::new(),
            dismissed_thread_subagent_tabs: HashSet::new(),
            thread_subagent_directory_open: HashSet::new(),
            delegated_tasks_by_thread: HashMap::new(),
            workbench_subagent_drafts: HashMap::new(),
            workbench_subagent_model_overrides: HashMap::new(),
            workbench_subagent_model_picker_open: None,
            subagent_profiles: default_sample_subagent_profiles(),
            subagent_editor: SubagentEditorDraft::default(),
            subagent_search: TextEdit::new(""),
            composer_subagent_popover_open: false,
            thread_details_open: false,
            thread_details_popover_open: false,
            composer_context_popover_open: false,
            cua_pip: CuaPipSessionState::default(),
            cua_pip_overlays: crate::ui::cua_pip_window_overlay::CuaPipWindowOverlayManager::new(),
            cua_indicator_overlay: None,
            cua_visual_bus: pigcode_computer_use::CuaVisualEventBus::new(),
            ghost_cursors: crate::ui::cua_ghost_cursor_overlay::GhostCursorOverlayManager::new(),
            last_cua_live_stream_thread: None,
            conversation_col_size: [760.0, 740.0],
            composer_dock_height: 136.0,
            pending_background_toasts: Arc::new(Mutex::new(VecDeque::new())),
            pending_chrome_import_results: Arc::new(Mutex::new(VecDeque::new())),
            file_tree_context_menu: None,
            visible_tree_watch: None,
            local_html_previews: HashMap::new(),
            pending_restore_thread_id: None,
            restored_initial_thread: false,
            pending_read_receipts: HashMap::new(),
            workbench,
            bot_workbench: None,
            bot_workbenches: HashMap::new(),
            bot_workbench_width: None,
            channel_workbench: WorkbenchState::empty_live(),
            bot_topic_rename: None,
            desktop_leases: None,
            selected_bot_topics: HashMap::new(),
            terminal_drawer_open: true,
            terminal_drawer_frac: TERMINAL_DRAWER_DEFAULT_FRAC,
            wake_cb: None,
            focus_window_cb: None,
            window_size: [1360.0, 860.0],
            attachment_image_cache: ImageCache::new(Arc::new(|| {})),
            composer_image_handles: HashMap::new(),
            attachment_images: HashMap::new(),
            attachment_bytes: HashMap::new(),
            attachment_read_inflight: HashSet::new(),
            image_lightbox: None,
            image_lightbox_zoom: ImageZoom::new(),
            usage: UsageDashboardState::sample(),
            usage_ring_instance_id: None,
            last_usage_warmup_at: None,
            project_agents: Default::default(),
            dismissed_claude_compaction: None,
            agent_defaults_by_host: HashMap::new(),
            draft_default_model_by_host: HashMap::new(),
            draft_fallback_notice: None,
            draft_fallback_dismissed_key: None,
            draft_model_explicitly_chosen: false,
            worktree_refresh_inflight: HashSet::new(),
            general_defaults_menu: None,
            sidebar_project_defaults_submenu_open: false,
            settings,
            bots: BotsUiState::default(),
            home_schedules: HomeSchedulesState::default(),
            last_desktop_activity_sent: None,
            last_desktop_activity_focused: None,
            last_user_interaction: Instant::now(),
            onboarding: OnboardingState::default(),
            onboarding_checked_on_startup: true,
            allow_startup_update_check: false,
            startup_update_check_triggered: false,
            palette: CommandPaletteState::default(),
            app_menu: AppMenuState::default(),
            pending_capability_enable: None,
            toast_message: None,
            toast_expires_at: None,
            kb_env_override: None,
            kb: Box::default(),
        };
        state.sync_composer_thread_mentions();
        state
    }
}

impl DesktopState {
    /// Fast, zero-disk-I/O initial state for live production launches (avoids scanning the
    /// sample workspace or running `git diff` synchronously before the first frame paints).
    #[must_use]
    pub fn new_live() -> Self {
        let mut settings = SettingsState::sample();
        settings.agents.clear();
        settings.agent_auth_flow = None;
        settings.agent_auth_busy_id = None;
        settings.pending_cancel_auth_instances.clear();
        settings.pending_auto_auth_instance_id = None;
        settings.agent_detail = AgentDetailDraft::default();
        settings.selected_agent_id = None;
        settings.add_agent_wizard = AddAgentWizardState::default();
        settings.new_instance_draft = NewInstanceDraft::default();
        settings.pending_select_agent_id = None;
        settings.pending_probe_agent_id = None;
        settings.pending_confirm_delete_agent_id = None;
        settings.devices.clear();
        settings.host_m3_status.clear();
        settings.onboarding_completed = false;
        settings.auto_check_app_updates = true;
        settings.app_update = AppUpdateState::default();
        settings.mcp_servers.clear();
        settings.mcp_discovered_files.clear();
        settings.mcp_expanded_ids.clear();
        settings.mcp_project_id = None;
        settings.skills.clear();
        settings.skills_project_id = None;
        settings.acp_registry_entries.clear();
        settings.acp_registry_host_platform = None;
        settings.agent_probes.clear();
        settings.agent_version_checking = false;
        settings.agent_version_checking_ids.clear();
        settings.agent_version_updating_ids.clear();
        settings.agent_version_batch_updating = false;
        settings.agent_version_checked_hosts.clear();
        settings.agent_version_notices.clear();
        settings.agent_version_picker_open = false;
        settings.agent_version_target_input = TextEdit::new("");
        settings.agent_usage_checking = false;
        settings.agent_usage_checking_ids.clear();
        settings.agent_usage_checked_hosts.clear();
        settings.agent_usage_errors.clear();
        settings.agent_local_usage_cache.clear();
        settings.composer_quota_banner_dismissed_key = None;
        settings.active_host_id = "local".into();

        let mut composer = ComposerState::default();
        composer.available_skills.clear();
        composer.available_mcps.clear();

        let mut initial_term = TerminalViewState::default();
        initial_term.cwd_name = "本机".into();

        Self {
            store: ClientStore::new(),
            live_mode: true,
            host_bridge: None,
            local_host_id: None,
            local_lan_addr: None,
            local_profile_dir: None,
            local_host_error: None,
            host_colors: HashMap::new(),
            composer,
            bottom_terminals: vec![BottomTerminalTab {
                seq: 1,
                terminal: initial_term,
            }],
            active_bottom_terminal_seq: Some(1),
            next_bottom_terminal_seq: 2,
            project_tools: Default::default(),
            theme_mode: ThemeMode::Light,
            accent: AccentPreset::Graphite,
            frosted_chrome: true,
            appearance: AppearanceConfig::default(),
            applied_mono_slot: crate::ui::theme::BUNDLED_FONT_FAMILIES.1,
            applied_color_scheme: rune::ColorScheme::Light,
            window_focused: true,
            nav: PrimaryNav::Home,
            home_view: HomeView::NewThread,
            rail_width: RAIL_COLLAPSED_W,
            rail_drag_origin_w: None,
            rail_hovered: None,
            sidebar_open: true,
            sidebar_width: SIDEBAR_DEFAULT_W,
            sidebar_drag_origin_w: None,
            workbench_drag_origin_w: None,
            terminal_drag_origin_frac: None,
            active_splitter: None,
            hovered_splitter: None,
            content_width: 1306.0,
            content_height: 814.0,
            main_col_width: 960.0,
            main_col_height: 814.0,
            transcript_stage_width: 0.0,
            projects: Vec::new(),
            expanded_projects: HashSet::new(),
            collapsed_worktrees: HashSet::new(),
            sidebar_group_visible_limits: HashMap::new(),
            sidebar_group_user_folded: HashSet::new(),
            sidebar_pinned_expanded: false,
            project_git_info: HashMap::new(),
            sidebar_menu_open: false,
            sidebar_grouping: SidebarGrouping::Project,
            sidebar_thread_order: SidebarThreadOrder::Updated,
            sidebar_status_scope: SidebarStatusScope::All,
            sidebar_show_time: true,
            sidebar_show_archived: false,
            sidebar_context_menu: None,
            hosts: Vec::new(),
            threads: Vec::new(),
            selected_project_id: None,
            selected_host_id: "local".into(),
            selected_project_name: "未选择项目".into(),
            selected_host_name: "本机".into(),
            selected_worktree_id: None,
            selected_branch: String::new(),
            workspace_is_git: false,
            workspace_branches: Vec::new(),
            selected_instance_id: None,
            selected_model_id: None,
            selected_permission_mode: PermissionMode::FullAccess,
            selected_plan_mode: false,
            selected_effort: None,
            model_effort_prefs: HashMap::new(),
            selected_agent_label: "Agent".into(),
            project_picker_open: false,
            host_picker_open: false,
            workdir_picker_open: false,
            branch_picker_open: false,
            agent_picker_open: false,
            composer_attach_menu_open: false,
            model_picker_tab: String::new(),
            model_picker_search: TextEdit::new(""),
            model_picker_permission_open: false,
            favorite_models_by_host: HashMap::new(),
            favorite_models: HashSet::new(),
            branch_search_edit: TextEdit::new(""),
            new_branch_edit: TextEdit::new(""),
            new_worktree_edit: TextEdit::new(""),
            transcript_block_expanded: HashMap::new(),
            wrapped_code_blocks: HashSet::new(),
            transcript_jump_opacity: Live::new(0.0),
            transcript_motion: TranscriptMotionState::default(),
            transcript_stick_bottom: true,
            transcript_follow_bottom: true,
            transcript_at_bottom: Arc::new(AtomicBool::new(true)),
            transcript_at_bottom_exact: Arc::new(AtomicBool::new(true)),
            transcript_committed_stick_bottom: Arc::new(AtomicBool::new(true)),
            pending_scroll_transcript_bottom: false,
            next_local_send_id: 1,
            pending_live_sends: Vec::new(),
            delivery: delivery::DeliveryState::default(),
            last_launched_bubble_key: None,
            user_message_menu: None,
            force_tooltip_key: None,
            copied_feedback_key: None,
            copied_feedback_expires_at: None,
            turn_checkpoint_diffs: HashMap::new(),
            turn_checkpoint_diffs_in_flight: HashSet::new(),
            turn_nav_hovered_rail: None,
            turn_nav_hovered_card: false,
            turn_nav_active_preview: None,
            turn_nav_close_deadline: None,
            force_turn_nav_preview_idx: None,
            turn_nav_active_idx: 0,
            turn_nav_active_atomic: Arc::new(AtomicUsize::new(0)),
            turn_nav_scroll_metrics: Arc::new(Mutex::new(TurnNavScrollMetrics::default())),
            bookmarked_turns: HashSet::new(),
            approval_decision: ApprovalDecision::Pending,
            approval_deny_feedback_open: false,
            approval_deny_feedback_edit: TextEdit::new(""),
            approval_deny_feedback_req_id: None,
            plan_bar_expanded: false,
            thread_follow_up_queues: HashMap::new(),
            next_follow_up_id: 1,
            follow_up_queue_expanded: false,
            pending_steer_inflight: HashMap::new(),
            pending_steer_after_interrupt: HashMap::new(),
            user_interrupted_threads: HashSet::new(),
            question_draft_selected: HashMap::new(),
            question_draft_custom: HashMap::new(),
            active_thread_tab: "main".into(),
            pinned_thread_subagent_tabs: HashMap::new(),
            dismissed_thread_subagent_tabs: HashSet::new(),
            thread_subagent_directory_open: HashSet::new(),
            delegated_tasks_by_thread: HashMap::new(),
            workbench_subagent_drafts: HashMap::new(),
            workbench_subagent_model_overrides: HashMap::new(),
            workbench_subagent_model_picker_open: None,
            subagent_profiles: Vec::new(),
            subagent_editor: SubagentEditorDraft::default(),
            subagent_search: TextEdit::new(""),
            composer_subagent_popover_open: false,
            thread_details_open: false,
            thread_details_popover_open: false,
            composer_context_popover_open: false,
            cua_pip: CuaPipSessionState::default(),
            cua_pip_overlays: crate::ui::cua_pip_window_overlay::CuaPipWindowOverlayManager::new(),
            cua_indicator_overlay: None,
            cua_visual_bus: pigcode_computer_use::CuaVisualEventBus::new(),
            ghost_cursors: crate::ui::cua_ghost_cursor_overlay::GhostCursorOverlayManager::new(),
            last_cua_live_stream_thread: None,
            conversation_col_size: [760.0, 740.0],
            composer_dock_height: 136.0,
            pending_background_toasts: Arc::new(Mutex::new(VecDeque::new())),
            pending_chrome_import_results: Arc::new(Mutex::new(VecDeque::new())),
            file_tree_context_menu: None,
            visible_tree_watch: None,
            local_html_previews: HashMap::new(),
            pending_restore_thread_id: None,
            restored_initial_thread: false,
            pending_read_receipts: HashMap::new(),
            workbench: WorkbenchState::empty_live(),
            bot_workbench: None,
            bot_workbenches: HashMap::new(),
            bot_workbench_width: None,
            channel_workbench: WorkbenchState::empty_live(),
            bot_topic_rename: None,
            desktop_leases: None,
            selected_bot_topics: HashMap::new(),
            terminal_drawer_open: false,
            terminal_drawer_frac: TERMINAL_DRAWER_DEFAULT_FRAC,
            wake_cb: None,
            focus_window_cb: None,
            window_size: [1360.0, 860.0],
            attachment_image_cache: ImageCache::new(Arc::new(|| {})),
            composer_image_handles: HashMap::new(),
            attachment_images: HashMap::new(),
            attachment_bytes: HashMap::new(),
            attachment_read_inflight: HashSet::new(),
            image_lightbox: None,
            image_lightbox_zoom: ImageZoom::new(),
            usage: UsageDashboardState::default(),
            usage_ring_instance_id: None,
            last_usage_warmup_at: None,
            project_agents: Default::default(),
            dismissed_claude_compaction: None,
            agent_defaults_by_host: HashMap::new(),
            draft_default_model_by_host: HashMap::new(),
            draft_fallback_notice: None,
            draft_fallback_dismissed_key: None,
            draft_model_explicitly_chosen: false,
            worktree_refresh_inflight: HashSet::new(),
            general_defaults_menu: None,
            sidebar_project_defaults_submenu_open: false,
            settings,
            bots: BotsUiState::default(),
            home_schedules: HomeSchedulesState::default(),
            last_desktop_activity_sent: None,
            last_desktop_activity_focused: None,
            last_user_interaction: Instant::now(),
            onboarding: OnboardingState::default(),
            onboarding_checked_on_startup: false,
            allow_startup_update_check: false,
            startup_update_check_triggered: false,
            palette: CommandPaletteState::default(),
            app_menu: AppMenuState::default(),
            pending_capability_enable: None,
            toast_message: None,
            toast_expires_at: None,
            kb_env_override: std::env::var("PIGCODE_ENABLE_KB").ok().and_then(|v| {
                match v.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => Some(true),
                    "0" | "false" | "no" | "off" => Some(false),
                    _ => None,
                }
            }),
            kb: Box::default(),
        }
    }
    #[must_use]
    pub fn rail_is_expanded(&self) -> bool {
        self.rail_width >= RAIL_SNAP_THRESHOLD
    }

    pub fn snap_rail_after_drag(&mut self) {
        self.rail_width = if self.rail_width >= RAIL_SNAP_THRESHOLD {
            RAIL_EXPANDED_W
        } else {
            RAIL_COLLAPSED_W
        };
        self.rail_drag_origin_w = None;
    }

    pub fn active_bot_worktree_task(&self) -> Option<&BotTaskSummary> {
        let (host_id, bot_id) = self.bots.selected_bot.as_ref()?;
        let thread_id = self.bots.active_side_thread_id.as_ref()?;
        self.store
            .bots()
            .tasks_for_bot(host_id, bot_id)
            .iter()
            .find(|task| {
                &task.host_id == host_id
                    && &task.thread_id == thread_id
                    && task.worktree_id.is_some()
            })
    }

    pub fn bot_workbench_target(&self) -> Option<(&HostId, &ThreadId)> {
        if self.nav != PrimaryNav::Bots || self.bots.selected_channel.is_some() {
            return None;
        }
        let pane = self.bot_workbench.as_ref()?;
        let (host_id, bot_id) = self.bots.selected_bot.as_ref()?;
        let (_, thread_id) = self.active_bot_thread_id()?;
        (&pane.host_id == host_id && &pane.bot_id == bot_id && pane.thread_id == thread_id)
            .then_some((&pane.host_id, &pane.thread_id))
    }

    pub fn bot_workbench_git_target(&self) -> Option<(&HostId, &ThreadId)> {
        self.bot_workbench.as_ref()?.worktree_id.as_ref()?;
        self.bot_workbench_target()
    }

    pub fn current_workbench(&self) -> &WorkbenchState {
        if self.nav == PrimaryNav::Bots && self.bots.selected_channel.is_some() {
            return &self.channel_workbench;
        }
        if self.nav == PrimaryNav::Bots
            && let Some(workbench) = &self.bot_workbench
        {
            return &workbench.panel;
        }
        &self.workbench
    }

    pub fn current_workbench_mut(&mut self) -> &mut WorkbenchState {
        if self.nav == PrimaryNav::Bots && self.bots.selected_channel.is_some() {
            return &mut self.channel_workbench;
        }
        if self.nav == PrimaryNav::Bots
            && let Some(workbench) = &mut self.bot_workbench
        {
            return &mut workbench.panel;
        }
        &mut self.workbench
    }

    pub fn show_workbench(&self) -> bool {
        match self.nav {
            PrimaryNav::Bots if self.bots.create_draft.open => false,
            PrimaryNav::Home => self.workbench.open,
            PrimaryNav::Bots if self.bots.selected_channel.is_some() => self.channel_workbench.open,
            PrimaryNav::Bots => {
                self.bot_workbench_target().is_some() && self.current_workbench().open
            }
            _ => false,
        }
    }

    /// Available horizontal span outside the primary icon rail and secondary sidebar.
    #[must_use]
    pub fn workbench_full_avail(&self) -> f32 {
        let left_used = if self.sidebar_open {
            self.sidebar_width + 1.0
        } else {
            0.0
        };
        (self.content_width - left_used - 1.0).max(WORKBENCH_MIN_W)
    }

    /// Maximum split-mode width for the right workbench while keeping the main column `>= MAIN_MIN_W`.
    #[must_use]
    pub fn workbench_split_max(&self) -> f32 {
        let left_used = if self.sidebar_open {
            self.sidebar_width + 1.0
        } else {
            0.0
        };
        (self.content_width - left_used - MAIN_MIN_W - 1.0).max(WORKBENCH_MIN_W)
    }

    /// Persisted widths can come from a larger window. Constrain the very
    /// first layout too, even when content_width already equals the viewport.
    #[must_use]
    pub fn workbench_split_width(&self) -> f32 {
        self.current_workbench()
            .width
            .clamp(WORKBENCH_MIN_W, self.workbench_split_max())
    }

    pub fn workbench_uses_overlay(&self) -> bool {
        self.show_workbench()
            && !self.current_workbench().maximized
            && self.workbench_full_avail() < MAIN_MIN_W + BOT_DRAWER_W + 1.0
    }

    /// Clamps sidebar width while guaranteeing the center (or maximized workbench) pane keeps minimum room.
    pub fn set_sidebar_width(&mut self, width: f32) {
        let right_used = if self.show_workbench() {
            let workbench = self.current_workbench();
            if workbench.maximized {
                WORKBENCH_MIN_W + 1.0
            } else {
                workbench.width + MAIN_MIN_W + 2.0
            }
        } else {
            MAIN_MIN_W + 1.0
        };
        let avail_max = (self.content_width - right_used).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W);
        self.sidebar_width = width.clamp(SIDEBAR_MIN_W, avail_max);
    }

    /// Default expanded width (45% of available space outside sidebar, floor 520px when room permits).
    #[must_use]
    pub fn workbench_default_expanded_width(&self) -> f32 {
        let full = self.workbench_full_avail();
        let split_max = self.workbench_split_max();
        let min_preferred = WORKBENCH_DEFAULT_MIN_EXPANDED_W.min(split_max);
        (full * WORKBENCH_DEFAULT_RATIO)
            .max(min_preferred)
            .clamp(WORKBENCH_MIN_W, split_max)
    }

    /// Expands the workbench to the 45% default width when opening a preview surface and the user
    /// has not manually dragged a custom divider position.
    pub fn ensure_workbench_expanded_width(&mut self) {
        if !self.workbench.width_user_customized && self.content_width > 640.0 {
            self.workbench.width = self.workbench_default_expanded_width();
        }
    }

    /// Clamps right workbench width across the entire available split span (no 680px cap)
    /// while guaranteeing the center pane keeps at least `MAIN_MIN_W`.
    #[cfg(test)]
    pub fn set_workbench_width(&mut self, width: f32) {
        let avail_max = self.workbench_split_max();
        let workbench = self.current_workbench_mut();
        workbench.width = width.clamp(WORKBENCH_MIN_W, avail_max);
        workbench.preferred_width = Some(workbench.width);
        workbench.width_user_customized = true;
    }

    /// Continuous full-span drag for the right workbench divider:
    /// stretches past `680px` across the entire space outside primary + secondary nav,
    /// snaps smoothly into full-width (`maximized = true`) when dragged within
    /// `WORKBENCH_MAXIMIZE_SNAP_MARGIN` of `full_avail` (preserving pre-maximized `width`),
    /// and drags cleanly back into split view when pulled rightward from full-width.
    pub fn drag_workbench_to(&mut self, requested: f32) {
        let is_bot_nav = self.nav == PrimaryNav::Bots;
        let was_maximized = self.current_workbench().maximized;
        let full_avail = self.workbench_full_avail();
        let snap_threshold = (full_avail - WORKBENCH_MAXIMIZE_SNAP_MARGIN).max(WORKBENCH_MIN_W);
        if requested >= snap_threshold {
            self.current_workbench_mut().maximized = true;
            if !is_bot_nav && !was_maximized {
                self.workbench.full_view_chat.surface = FullViewSurface::SidePane;
                self.workbench.full_view_chat.menu_open = false;
                self.workbench.full_view_chat.answer_bubble = None;
                self.workbench.full_view_chat.measured_size = [0.0, 0.0];
                self.workbench.full_view_chat.seen_answer_turn_key = self
                    .latest_completed_assistant_turn_preview()
                    .map(|(k, _)| k);
            }
        } else {
            let split_max = self.workbench_split_max();
            {
                let workbench = self.current_workbench_mut();
                workbench.maximized = false;
                workbench.width = requested.clamp(WORKBENCH_MIN_W, split_max);
                workbench.preferred_width = Some(workbench.width);
                workbench.width_user_customized = true;
            }
            if is_bot_nav {
                self.bot_workbench_width = self.current_workbench().preferred_width;
            }
            if !is_bot_nav && was_maximized {
                self.workbench.full_view_chat.surface = FullViewSurface::SidePane;
                self.workbench.full_view_chat.menu_open = false;
                self.workbench.full_view_chat.answer_bubble = None;
                self.workbench.full_view_chat.drag_pos = None;
                self.workbench.full_view_chat.drag_origin = None;
            }
        }
    }

    /// Re-clamps sidebar and right workbench widths after window resize or toggling the sidebar open.
    pub fn clamp_panes_to_content_width(&mut self) {
        if self.content_width <= 320.0 {
            return;
        }
        let split_max = self.workbench_split_max();
        if let Some(preferred) = self.current_workbench().preferred_width {
            self.current_workbench_mut().width = preferred.clamp(WORKBENCH_MIN_W, split_max);
        } else if self.nav == PrimaryNav::Bots {
            let workbench = self.current_workbench_mut();
            workbench.width = workbench.width.clamp(WORKBENCH_MIN_W, split_max);
        } else if !self.workbench.width_user_customized
            && self.workbench.open
            && self.content_width > 640.0
            && self
                .workbench
                .active_tab()
                .is_some_and(|t| t.kind == WorkbenchTabKind::Browser)
        {
            self.workbench.width = self.workbench_default_expanded_width();
        } else if self.workbench.width > split_max {
            self.workbench.width = split_max;
        } else if self.workbench.width < WORKBENCH_MIN_W {
            self.workbench.width = WORKBENCH_MIN_W;
        }
        if self.sidebar_open {
            let max_sb =
                (self.content_width - MAIN_MIN_W - 1.0).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W);
            if self.sidebar_width > max_sb {
                self.sidebar_width = max_sb;
            }
        }
    }

    pub fn sidebar_visible(&self) -> bool {
        if self.nav == PrimaryNav::KnowledgeBase {
            self.kb.left_open
        } else {
            self.sidebar_open
        }
    }

    pub fn toggle_sidebar(&mut self) {
        if self.nav == PrimaryNav::KnowledgeBase {
            self.kb.left_open = !self.kb.left_open;
            return;
        }
        self.sidebar_open = !self.sidebar_open;
        if self.sidebar_open {
            self.clamp_panes_to_content_width();
        }
    }

    pub fn set_terminal_frac(&mut self, frac: f32) {
        self.terminal_drawer_frac = frac.clamp(TERMINAL_DRAWER_MIN_FRAC, TERMINAL_DRAWER_MAX_FRAC);
    }

    pub fn host_meta(&self, host_id: &str) -> Option<&HostUiMeta> {
        self.hosts.iter().find(|h| h.id == host_id)
    }

    pub fn active_thread(&self) -> Option<&ThreadDisplay> {
        match &self.home_view {
            HomeView::Thread(id) => self.threads.iter().find(|t| &t.id == id),
            HomeView::NewThread | HomeView::Schedules | HomeView::PendingThread(_) => None,
        }
    }

    pub fn project_by_id(&self, project_id: &str) -> Option<&ProjectUiItem> {
        self.projects.iter().find(|p| p.id == project_id)
    }

    pub fn open_new_thread(&mut self, tx: &mut Tx) {
        if self.onboarding.open {
            self.complete_onboarding();
        }
        self.nav = PrimaryNav::Home;
        self.bots.clear_confirmations();
        self.switch_home_editor(HomeView::NewThread);
        if !self.composer.has_content() && !self.composer.is_composing() {
            self.project_agents.needs_choice = false;
        }
        self.active_thread_tab = "main".into();
        self.thread_details_popover_open = false;
        self.user_message_menu = None;
        self.project_picker_open = false;
        self.host_picker_open = false;
        self.workdir_picker_open = false;
        self.branch_picker_open = false;
        self.agent_picker_open = false;
        self.composer_attach_menu_open = false;
        self.composer_context_popover_open = false;
        self.composer_subagent_popover_open = false;
        self.pending_capability_enable = None;
        self.usage.ring_menu_open = false;
        self.workbench.browser_pane.handle_focus_change(false);
        self.sync_cua_pip_overlays();
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.seen_answer_turn_key = None;
        self.workbench.full_view_chat.menu_open = false;
        self.unfocus_all_terminals();
        self.composer.edit.focused = true;
        self.request_draft_options_for_active_project();
        tx.focus_when_shown("composer_input", false);
    }

    /// Forks a real branch thread through `through_seq` via `thread.fork` in live mode (falling
    /// back to opening a pre-filled New Thread in showcase / unattached-store mode).
    pub fn fork_new_thread_from_message(
        &mut self,
        body: &str,
        through_seq: Option<u64>,
        tx: &mut Tx,
    ) {
        self.user_message_menu = None;
        if self.live_mode
            && let HomeView::Thread(tid) = &self.home_view
            && let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned()
        {
            self.send_bridge(BridgeCommand::ThreadFork {
                host_id: th.host_id,
                thread_id: th.id,
                through_seq,
                title: None,
            });
            self.show_toast("正在创建分支会话…");
            return;
        }
        self.open_new_thread(tx);
        self.composer.edit.replace_text(body);
        self.composer.edit.set_caret(self.composer.edit.text.len());
        self.composer.sync_after_change();
        self.show_toast("已载入该消息，发送即可创建新会话");
    }

    /// Rewinds / undoes from a user bubble ("撤销对话和代码" / "仅撤销对话" / "撤销"):
    /// truncates timeline & database strictly before `user_seq`, optionally restores workspace
    /// files from the baseline checkpoint, stops stale native agent sessions, and restores the
    /// prompt + skill chips back into the composer for immediate editing & resending.
    pub fn undo_user_message(
        &mut self,
        body: &str,
        user_seq: Option<u64>,
        checkpoint_id: Option<&str>,
        skill_refs: &[SkillRef],
        restore_code: bool,
        tx: &mut Tx,
    ) {
        self.user_message_menu = None;
        self.pending_capability_enable = None;
        self.workbench.browser_pane.handle_focus_change(false);
        if self.live_mode {
            if self.is_active_thread_running() {
                self.show_toast("请先停止当前运行后再撤销消息");
                return;
            }
            if let HomeView::Thread(tid) = &self.home_view
                && let Some(seq) = user_seq
                && let Some(th) = self.store.thread(&ThreadId(tid.clone())).cloned()
            {
                self.composer
                    .restore_message_with_inline_skills(body, skill_refs);
                self.composer.edit.focused = true;
                tx.focus_when_shown("composer_input", false);
                self.send_bridge(BridgeCommand::ThreadRewind {
                    host_id: th.host_id,
                    thread_id: th.id,
                    before_seq: seq,
                    restore_code,
                    checkpoint_id: checkpoint_id.map(|id| CheckpointId(id.to_owned())),
                });
                self.show_toast(if restore_code {
                    "正在撤销消息并还原代码…"
                } else {
                    "正在撤销消息…"
                });
                return;
            }
        }
        self.composer
            .restore_message_with_inline_skills(body, skill_refs);
        self.composer.edit.focused = true;
        tx.focus_when_shown("composer_input", false);
        if restore_code && checkpoint_id.is_some() {
            if self.live_mode
                && let Some(cp_id) = checkpoint_id
            {
                self.restore_checkpoint(cp_id, "撤销消息前");
                return;
            }
            self.show_toast("已将消息恢复至输入框（演示模式下不改动磁盘）");
        } else {
            self.show_toast("已将消息恢复至输入框");
        }
    }

    pub fn open_new_thread_for_project(&mut self, project_id: &str, tx: &mut Tx) {
        self.select_project(project_id);
        self.open_new_thread(tx);
    }

    /// Opens New Thread pre-bound to a specific Git worktree (`Some(id)`) or main working directory (`None`).
    pub fn open_new_thread_for_worktree(
        &mut self,
        project_id: &str,
        worktree_id: Option<&str>,
        tx: &mut Tx,
    ) {
        self.select_project(project_id);
        self.select_draft_worktree(worktree_id.map(ToOwned::to_owned));
        self.open_new_thread(tx);
    }

    #[must_use]
    pub fn worktree_collapse_key(project_id: &str, worktree_id: Option<&str>) -> String {
        match worktree_id {
            Some(wid) => format!("{project_id}::{wid}"),
            None => format!("{project_id}::main"),
        }
    }

    #[must_use]
    pub fn is_worktree_expanded(&self, project_id: &str, worktree_id: Option<&str>) -> bool {
        !self
            .collapsed_worktrees
            .contains(&Self::worktree_collapse_key(project_id, worktree_id))
    }

    pub fn toggle_worktree_expanded(&mut self, project_id: &str, worktree_id: Option<&str>) {
        let key = Self::worktree_collapse_key(project_id, worktree_id);
        if !self.collapsed_worktrees.remove(&key) {
            self.collapsed_worktrees.insert(key);
            let bucket_key = format!("wt::{project_id}::{}", worktree_id.unwrap_or("main"));
            self.sidebar_group_visible_limits.remove(&bucket_key);
            self.sidebar_group_user_folded.remove(&bucket_key);
        }
    }

    pub const SIDEBAR_GROUP_PAGE_SIZE: usize = 5;
    pub const SIDEBAR_FLAT_PAGE_SIZE: usize = 20;
    pub const SIDEBAR_PINNED_LIMIT: usize = 20;

    #[must_use]
    pub fn sidebar_group_visible_limit(&self, bucket_key: &str, default_step: usize) -> usize {
        self.sidebar_group_visible_limits
            .get(bucket_key)
            .copied()
            .unwrap_or(default_step)
    }

    pub fn expand_sidebar_group_more(&mut self, bucket_key: &str, step: usize, shown_now: usize) {
        self.sidebar_group_user_folded.remove(bucket_key);
        let base = self
            .sidebar_group_visible_limits
            .get(bucket_key)
            .copied()
            .unwrap_or(step)
            .max(shown_now);
        self.sidebar_group_visible_limits
            .insert(bucket_key.to_owned(), base.saturating_add(step));
    }

    pub fn collapse_sidebar_group(&mut self, bucket_key: &str) {
        self.sidebar_group_visible_limits.remove(bucket_key);
        self.sidebar_group_user_folded.insert(bucket_key.to_owned());
    }

    pub fn open_schedules(&mut self) {
        if self.onboarding.open {
            self.complete_onboarding();
        }
        let already_in_schedules =
            self.nav == PrimaryNav::Home && matches!(self.home_view, HomeView::Schedules);
        if already_in_schedules && self.home_schedules.mode != HomeSchedulesViewMode::List {
            self.request_home_schedule_back();
            return;
        }
        self.flush_active_bot_drafts_on_leave();
        self.nav = PrimaryNav::Home;
        self.bots.clear_confirmations();
        self.switch_home_editor(HomeView::Schedules);
        self.home_schedules.open_popover = None;
        self.home_schedules.confirm = None;
        if self.home_schedules.mode != HomeSchedulesViewMode::List
            && !self.home_schedules.form.is_dirty()
            && !self.home_schedules.form.submitting
        {
            self.close_home_schedule_form();
        }
        self.active_thread_tab = "main".into();
        self.thread_details_popover_open = false;
        self.composer_context_popover_open = false;
        self.composer_subagent_popover_open = false;
        self.user_message_menu = None;
        self.pending_capability_enable = None;
        self.workbench.browser_pane.handle_focus_change(false);
        self.sync_cua_pip_overlays();
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.seen_answer_turn_key = None;
        self.workbench.full_view_chat.menu_open = false;
        self.unfocus_all_terminals();
        self.refresh_home_schedules();
    }

    /// Returns `true` when the main conversation column is wide enough to dock `ThreadDetails`
    /// persistently beside the transcript without a backdrop scrim.
    #[must_use]
    pub fn can_dock_thread_details(&self) -> bool {
        self.main_col_width >= THREAD_DETAILS_DOCK_MIN_W
    }

    /// Returns `true` when `ThreadDetails` is currently visible (either docked or popover).
    #[must_use]
    pub fn is_thread_details_visible(&self) -> bool {
        if self.can_dock_thread_details() {
            self.thread_details_open
        } else {
            self.thread_details_popover_open
        }
    }

    /// Toggles `ThreadDetails` in the active responsive mode (persistent docked preference in
    /// wide mode vs transient popover in narrow mode).
    pub fn toggle_thread_details(&mut self) {
        if self.can_dock_thread_details() {
            self.thread_details_open = !self.thread_details_open;
            self.thread_details_popover_open = false;
            self.persist_ui_prefs();
        } else {
            self.thread_details_popover_open = !self.thread_details_popover_open;
        }
    }

    /// Toggles bookmark membership for `(thread_scope, turn_key)` in the Side Turn Navigator.
    pub fn toggle_turn_bookmark(&mut self, scope: &str, turn_key: &str) {
        let key = (scope.to_owned(), turn_key.to_owned());
        if !self.bookmarked_turns.remove(&key) {
            self.bookmarked_turns.insert(key);
        }
    }

    #[must_use]
    pub fn is_turn_bookmarked(&self, scope: &str, turn_key: &str) -> bool {
        self.bookmarked_turns
            .contains(&(scope.to_owned(), turn_key.to_owned()))
    }

    /// Syncs `turn_nav_active_idx` from the scroll-driven `AtomicUsize` without triggering view
    /// rebuilds on unchanged scroll ticks.
    pub fn sync_turn_nav_active_from_scroll(&mut self) -> bool {
        let next = self.turn_nav_active_atomic.load(Ordering::Relaxed);
        if next != self.turn_nav_active_idx {
            self.turn_nav_active_idx = next;
            return true;
        }
        false
    }

    /// Dismisses the Turn Navigator hover preview card once its ~140ms leave grace expires.
    pub fn expire_turn_nav_preview_if_needed(&mut self) -> bool {
        if let Some(deadline) = self.turn_nav_close_deadline
            && Instant::now() >= deadline
        {
            self.turn_nav_close_deadline = None;
            if self.turn_nav_hovered_rail.is_none()
                && !self.turn_nav_hovered_card
                && self.turn_nav_active_preview.is_some()
            {
                self.turn_nav_active_preview = None;
                return true;
            }
        }
        false
    }

    /// Resets transient Side Turn Navigator hover & layout metrics on thread switch.
    pub(crate) fn reset_turn_navigator_transient(&mut self) {
        self.turn_nav_hovered_rail = None;
        self.turn_nav_hovered_card = false;
        self.turn_nav_active_preview = None;
        self.turn_nav_close_deadline = None;
        self.turn_nav_active_idx = 0;
        self.turn_nav_active_atomic.store(0, Ordering::Relaxed);
        if let Ok(mut m) = self.turn_nav_scroll_metrics.lock() {
            m.turn_tops.clear();
            m.scroll_y = 0.0;
        }
    }

    /// Resets all transcript bottom-following trackers when opening/switching a thread,
    /// starting a new thread, jumping to bottom, or submitting a message that scrolls to bottom.
    pub(crate) fn reset_transcript_follow_bottom(&mut self) {
        self.transcript_follow_bottom = true;
        self.transcript_at_bottom.store(true, Ordering::Relaxed);
        self.transcript_at_bottom_exact
            .store(true, Ordering::Relaxed);
        self.transcript_jump_opacity.set(0.0);
    }

    pub fn open_thread(&mut self, thread_id: &str) {
        if self.onboarding.open {
            self.complete_onboarding();
        }
        self.flush_active_bot_drafts_on_leave();
        self.nav = PrimaryNav::Home;
        self.bots.clear_confirmations();
        self.switch_home_editor(HomeView::Thread(thread_id.to_owned()));
        self.active_thread_tab = "main".into();
        self.sidebar_group_user_folded.clear();
        // Preserve docked `thread_details_open` across thread switches; only dismiss narrow popover.
        self.thread_details_popover_open = false;
        self.user_message_menu = None;
        self.project_picker_open = false;
        self.host_picker_open = false;
        self.workdir_picker_open = false;
        self.branch_picker_open = false;
        self.agent_picker_open = false;
        self.composer_attach_menu_open = false;
        self.composer_context_popover_open = false;
        self.composer_subagent_popover_open = false;
        self.pending_capability_enable = None;
        self.usage.ring_menu_open = false;
        self.workbench.diff_base_checkpoint_id = None;
        self.workbench.diff_to_checkpoint_id = None;
        self.workbench.diff_base_picker_open = false;
        self.workbench.pending_diff_scroll_path = None;
        self.workbench.pending_diff_scroll_awaiting_load = false;
        self.question_draft_selected.clear();
        self.question_draft_custom.clear();
        self.transcript_motion.clear();
        self.reset_turn_navigator_transient();
        // Reset sticky bottom trackers so switching from a scrolled-up thread opens following the
        // bottom and never suppresses `Tx::launch` on the newly opened thread.
        self.reset_transcript_follow_bottom();
        self.pending_scroll_transcript_bottom = self.transcript_stick_bottom;
        if let Some(th) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            th.unread = false;
            if !self.live_mode {
                self.selected_project_id = Some(th.project_id.clone());
            }
        }
        self.on_thread_opened_live(thread_id);
        self.sync_cua_pip_overlays();
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.menu_open = false;
        self.workbench.full_view_chat.seen_answer_turn_key = self
            .latest_completed_assistant_turn_preview()
            .map(|(k, _)| k);
        self.sync_composer_thread_mentions();
    }

    /// Opens `thread_id` and immediately queues an instant scroll-to-bottom pin on `tx` so
    /// switching from a scrolled-up thread (under `tx.instant()` / `Commit::Instant`) never leaves
    /// the newly opened thread stuck at the previous thread's scroll offset.
    pub fn open_thread_tx(&mut self, thread_id: &str, tx: &mut Tx) {
        self.open_thread(thread_id);
        self.drain_pending_transcript_scroll(tx);
    }

    /// Drains any deferred `pending_scroll_transcript_bottom` flag queued by `open_thread` without
    /// a `&mut Tx` (e.g. async startup thread restoration inside `poll_host_bridge`).
    pub(crate) fn drain_pending_transcript_scroll(&mut self, tx: &mut Tx) -> bool {
        if std::mem::take(&mut self.pending_scroll_transcript_bottom)
            && self.transcript_stick_bottom
        {
            tx.scroll_to_bottom_instant("thread-transcript-scroll");
            return true;
        }
        false
    }

    pub fn toggle_project_expanded(&mut self, project_id: &str) {
        if self.expanded_projects.contains(project_id) {
            self.expanded_projects.remove(project_id);
            let proj_key = format!("proj::{project_id}");
            let wt_prefix = format!("wt::{project_id}::");
            self.sidebar_group_visible_limits
                .retain(|k, _| k != &proj_key && !k.starts_with(&wt_prefix));
            self.sidebar_group_user_folded
                .retain(|k| k != &proj_key && !k.starts_with(&wt_prefix));
        } else {
            self.expanded_projects.insert(project_id.to_owned());
        }
    }

    pub fn move_project_by(&mut self, project_id: &str, delta: isize) {
        let Some(idx) = self.projects.iter().position(|p| p.id == project_id) else {
            return;
        };
        let target = idx as isize + delta;
        if target < 0 || target >= self.projects.len() as isize {
            return;
        }
        self.projects.swap(idx, target as usize);
    }

    pub fn remove_project(&mut self, project_id: &str) {
        if self.live_mode {
            self.remove_project_live(project_id);
            return;
        }
        if let Some(idx) = self.projects.iter().position(|p| p.id == project_id) {
            let removed = self.projects.remove(idx);
            self.expanded_projects.remove(project_id);
            self.show_toast(format!("已从侧栏移除项目「{}」", removed.name));
        }
    }

    pub fn toggle_thread_pinned(&mut self, thread_id: &str) {
        let mut next = None;
        if let Some(th) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            th.pinned = !th.pinned;
            next = Some(th.pinned);
        }
        if let Some(pinned) = next {
            self.update_thread_live(thread_id, Some(pinned), None, None);
        }
    }

    pub fn toggle_thread_archived(&mut self, thread_id: &str) {
        let mut next = None;
        if let Some(th) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            th.archived = !th.archived;
            next = Some(th.archived);
        }
        if let Some(archived) = next {
            self.update_thread_live(thread_id, None, Some(archived), None);
        }
    }

    pub fn toggle_thread_unread(&mut self, thread_id: &str) {
        self.pending_read_receipts
            .retain(|(_, id), _| id.0 != thread_id);
        let mut next_read_seq = None;
        if let Some(th) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            th.unread = !th.unread;
            let latest = self
                .store
                .thread(&ThreadId(thread_id.to_owned()))
                .map_or(0, |t| t.latest_seq);
            next_read_seq = Some(if th.unread { 0 } else { latest });
        }
        if let Some(seq) = next_read_seq {
            self.update_thread_live(thread_id, None, None, Some(seq));
        }
    }

    pub fn mark_all_threads_read(&mut self) {
        self.pending_read_receipts.clear();
        let ids: Vec<String> = self
            .threads
            .iter()
            .filter(|th| th.unread)
            .map(|th| th.id.clone())
            .collect();
        for th in &mut self.threads {
            th.unread = false;
        }
        for tid in ids {
            let latest = self
                .store
                .thread(&ThreadId(tid.clone()))
                .map_or(0, |t| t.latest_seq);
            self.update_thread_live(&tid, None, None, Some(latest));
        }
    }

    pub fn open_settings(&mut self, section: SettingsSection) {
        self.flush_active_bot_drafts_on_leave();
        self.nav = PrimaryNav::Settings;
        self.bots.clear_confirmations();
        self.sidebar_open = true;
        self.settings.section = section;
        self.settings.pending_revoke = None;
        self.settings.config_host_menu_open = false;
        self.settings.search_edit = TextEdit::new("");
        self.settings.agent_version_picker_open = false;
        self.settings.browser_default_browser_menu_open = false;
        self.settings.browser_clear_all_confirm_open = false;
        self.workbench.browser_pane.handle_focus_change(false);
        self.sync_cua_pip_overlays();
        self.general_defaults_menu = None;
        self.usage.ring_menu_open = false;
        self.rail_hovered = None;
        self.sidebar_menu_open = false;
        self.sidebar_context_menu = None;
        self.user_message_menu = None;
        if section == SettingsSection::Appearance {
            self.sync_appearance_inputs(self.theme_mode == ThemeMode::Dark);
        }
        self.refresh_settings_section_data(section);
    }

    pub fn open_command_palette(&mut self, tx: &mut Tx) {
        self.palette.open = true;
        self.palette.selected = 0;
        self.palette.query.focused = true;
        self.composer.edit.focused = false;
        self.workbench.browser_pane.handle_focus_change(false);
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.menu_open = false;
        self.unfocus_all_terminals();
        tx.focus_when_shown("palette_search_input", false);
    }

    pub fn close_command_palette(&mut self) {
        self.palette.open = false;
        self.palette.query.focused = false;
    }

    // ---- Bottom terminal drawer multi-tab operations (matching legacy `terminal-drawer.tsx`) ----

    pub fn active_bottom_terminal(&self) -> Option<&TerminalViewState> {
        let active_seq = self.active_bottom_terminal_seq;
        self.bottom_terminals
            .iter()
            .find(|t| Some(t.seq) == active_seq)
            .or_else(|| self.bottom_terminals.first())
            .map(|t| &t.terminal)
    }

    pub fn active_bottom_terminal_mut(&mut self) -> Option<&mut TerminalViewState> {
        let active_seq = self.active_bottom_terminal_seq;
        let idx = self
            .bottom_terminals
            .iter()
            .position(|t| Some(t.seq) == active_seq)
            .or_else(|| (!self.bottom_terminals.is_empty()).then_some(0))?;
        Some(&mut self.bottom_terminals[idx].terminal)
    }

    /// Computes legacy Electron deduplicated bottom terminal tab titles (`pigcode`, `pigcode (2)`).
    #[must_use]
    pub fn bottom_terminal_titles(&self) -> Vec<String> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        self.bottom_terminals
            .iter()
            .map(|tab| {
                let base = if tab.terminal.cwd_name.is_empty() {
                    format!("终端 {}", tab.seq)
                } else {
                    tab.terminal.cwd_name.clone()
                };
                let count = counts.entry(base.clone()).or_insert(0);
                *count += 1;
                if *count > 1 {
                    format!("{base} ({count})")
                } else {
                    base
                }
            })
            .collect()
    }

    /// Before a project exists the desktop has one local draft workspace shared by
    /// its file browser and terminals. It is outside the project list.
    pub(crate) fn prepare_home_tool_workspace(&mut self) -> bool {
        if self.live_mode && self.is_active_workspace_remote() {
            return self.prepare_remote_tools();
        }
        if !self.live_mode
            || !matches!(self.home_view, HomeView::NewThread)
            || self
                .selected_project_id
                .as_deref()
                .is_some_and(|id| self.project_by_id(id).is_some())
        {
            return true;
        }
        self.bind_local_workspace();
        let Some(dir) = self
            .local_profile_dir
            .as_ref()
            .map(|dir| dir.join("draft-workspace"))
        else {
            // The launcher can open while the local host is connecting.
            return true;
        };
        if let Err(err) = std::fs::create_dir_all(&dir) {
            self.show_toast(format!("无法打开草稿工作区：{err}"));
            return false;
        }
        if self.workbench.switch_workspace_root_deferred_diff(dir) {
            self.workbench.files.root_name = "草稿工作区".into();
            self.composer.workspace_files = self.workbench.files.file_index_paths().to_vec();
            if self.workbench.open
                && self
                    .workbench
                    .active_tab()
                    .is_some_and(|tab| matches!(tab.kind, WorkbenchTabKind::Terminal(_)))
            {
                self.workbench.open_new_tab();
            }
            self.workspace_is_git = false;
            self.workspace_branches.clear();
            self.selected_branch.clear();
        }
        true
    }

    pub fn open_new_bottom_terminal(&mut self) -> usize {
        if !self.prepare_home_tool_workspace()
            || self.request_project_terminal(project_tools::Location::Drawer)
            || !self.local_terminal_ready()
        {
            return 0;
        }
        let seq = self.next_bottom_terminal_seq;
        self.next_bottom_terminal_seq += 1;
        let light = self.theme_mode != ThemeMode::Dark;
        let cwd = self.workbench.files.root.clone();
        let mut term = TerminalViewState::default();
        term.set_light_theme(light);
        term.cwd_name = self.workbench.files.root_name.clone();
        term.launch_directory = (!cwd.as_os_str().is_empty()).then(|| cwd.clone());
        if let Some(cb) = self.wake_cb.clone()
            && let Err(err) = term.attach_live_pty(Some(&cwd), cb)
        {
            self.show_toast(format!("无法打开终端：{err}"));
            return 0;
        }
        self.bottom_terminals.push(BottomTerminalTab {
            seq,
            terminal: term,
        });
        self.active_bottom_terminal_seq = Some(seq);
        self.terminal_drawer_open = true;
        seq
    }

    pub fn select_bottom_terminal(&mut self, seq: usize) {
        if self.bottom_terminals.iter().any(|t| t.seq == seq) {
            self.active_bottom_terminal_seq = Some(seq);
        }
    }

    pub fn close_bottom_terminal(&mut self, seq: usize) {
        let Some(pos) = self.bottom_terminals.iter().position(|t| t.seq == seq) else {
            return;
        };
        self.bottom_terminals.remove(pos);
        if self.bottom_terminals.is_empty() {
            self.active_bottom_terminal_seq = None;
            self.terminal_drawer_open = false;
            return;
        }
        if self.active_bottom_terminal_seq == Some(seq) {
            let next = self
                .bottom_terminals
                .get(pos)
                .or_else(|| {
                    pos.checked_sub(1)
                        .and_then(|i| self.bottom_terminals.get(i))
                })
                .or_else(|| self.bottom_terminals.first());
            self.active_bottom_terminal_seq = next.map(|t| t.seq);
        }
    }

    pub fn toggle_terminal_drawer(&mut self) {
        if self.nav == PrimaryNav::Bots {
            if self.bots.selected_channel.is_none()
                && !self.bots.create_draft.open
                && self.active_bot_thread_id().is_some()
            {
                self.toggle_bot_terminal();
            }
            return;
        }
        if self.nav != PrimaryNav::Home {
            return;
        }
        if self.terminal_drawer_open {
            self.terminal_drawer_open = false;
            return;
        }
        if !self.prepare_home_tool_workspace() {
            return;
        }
        self.show_bottom_terminal_for_workspace();
    }

    pub(crate) fn show_bottom_terminal_for_workspace(&mut self) {
        if self.remote_workspace_active() {
            if self
                .active_bottom_terminal()
                .is_some_and(|t| t.remote_id.is_some() && !t.is_exited())
            {
                self.terminal_drawer_open = true;
            } else {
                self.request_project_terminal(project_tools::Location::Drawer);
            }
            return;
        }
        if !self.local_terminal_ready() {
            return;
        }
        let cwd = self.workbench.files.root.clone();
        if self.bottom_terminals.is_empty() {
            self.open_new_bottom_terminal();
            return;
        }
        if self.live_mode
            && self
                .active_bottom_terminal()
                .and_then(|t| t.launch_directory.as_ref())
                .is_some_and(|path| path != &cwd)
        {
            if let Some(tab) = self.bottom_terminals.iter().find(|tab| {
                tab.terminal.launch_directory.as_ref() == Some(&cwd) && !tab.terminal.is_exited()
            }) {
                self.active_bottom_terminal_seq = Some(tab.seq);
            } else {
                self.open_new_bottom_terminal();
                return;
            }
        }
        if self.live_mode
            && let Some(wake) = self.wake_cb.clone()
            && let Some(term) = self.active_bottom_terminal_mut()
            && matches!(
                term.backend,
                crate::terminal_view::TerminalBackend::InMemory(_)
            )
            && let Err(err) = term.attach_live_pty(Some(&cwd), wake)
        {
            self.terminal_drawer_open = false;
            self.show_toast(format!("无法打开终端：{err}"));
            return;
        }
        self.terminal_drawer_open = true;
    }

    pub fn toggle_workbench(&mut self) {
        if self.nav == PrimaryNav::Bots && self.bots.selected_channel.is_some() {
            if self.channel_workbench.open {
                self.channel_workbench.open = false;
                self.channel_workbench.maximized = false;
                self.bots.channel_delete_confirm_open = false;
            } else {
                if let Some(channel) = self.selected_bot_channel_summary().cloned() {
                    self.bots.channel_name_edit.replace_text(&channel.name);
                    self.bots.channel_topic_edit.replace_text(&channel.topic);
                }
                self.channel_workbench.preferred_width = self.bot_workbench_width;
                self.channel_workbench.open_or_focus(WorkbenchTab {
                    id: "tab:channel-settings".into(),
                    kind: WorkbenchTabKind::BotSettings,
                    title: "群聊设置".into(),
                    badge: None,
                    closable: false,
                    preview: false,
                });
                self.clamp_panes_to_content_width();
            }
            return;
        }
        if self.nav == PrimaryNav::Bots {
            if self.show_workbench() {
                let panel = self.current_workbench_mut();
                panel.open = false;
                panel.maximized = false;
                panel.browser_pane.handle_focus_change(false);
            } else {
                self.open_bot_workbench();
            }
            return;
        }
        if self.workbench.open {
            self.workbench.open = false;
            self.workbench.maximized = false;
            self.workbench.add_menu_open = false;
            self.workbench.full_view_chat.menu_open = false;
            self.workbench.full_view_chat.answer_bubble = None;
            self.workbench.browser_pane.handle_focus_change(false);
        } else {
            if !self.prepare_home_tool_workspace() {
                return;
            }
            self.workbench.open = true;
            if self.workbench.tabs.is_empty() {
                self.workbench.open_new_tab();
            }
        }
    }

    pub fn toggle_workbench_maximize(&mut self) {
        if self.nav == PrimaryNav::Bots {
            if self.show_workbench() {
                let workbench = self.current_workbench_mut();
                workbench.maximized = !workbench.maximized;
            }
            return;
        }
        if !self.workbench.maximized {
            self.nav = PrimaryNav::Home;
            if !self.workbench.open {
                self.workbench.open = true;
                if self.workbench.tabs.is_empty() {
                    self.workbench.open_new_tab();
                }
            }
            self.workbench.maximized = true;
            self.workbench.full_view_chat.surface = FullViewSurface::SidePane;
            self.workbench.full_view_chat.floating_mode = FloatingChatMode::Collapsed;
            self.workbench.full_view_chat.menu_open = false;
            self.workbench.full_view_chat.controls_visible = false;
            self.workbench.full_view_chat.drag_pos = None;
            self.workbench.full_view_chat.drag_origin = None;
            self.workbench.full_view_chat.answer_bubble = None;
            if let Some(last_key) = self
                .latest_completed_assistant_turn_preview()
                .map(|(k, _)| k)
            {
                self.workbench.full_view_chat.seen_answer_turn_key = Some(last_key);
            }
        } else {
            self.workbench.maximized = false;
            self.workbench.full_view_chat.surface = FullViewSurface::SidePane;
            self.workbench.full_view_chat.menu_open = false;
            self.workbench.full_view_chat.controls_visible = false;
            self.workbench.full_view_chat.drag_pos = None;
            self.workbench.full_view_chat.drag_origin = None;
            self.workbench.full_view_chat.answer_bubble = None;
            self.clamp_panes_to_content_width();
        }
    }

    pub fn open_full_view_conversation_tab(&mut self) {
        if !self.workbench.maximized {
            return;
        }
        self.workbench.full_view_chat.surface = FullViewSurface::Conversation;
        self.workbench.full_view_chat.menu_open = false;
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.browser_pane.handle_focus_change(false);
        if let Some((turn_key, _)) = self.latest_completed_assistant_turn_preview() {
            self.workbench.full_view_chat.seen_answer_turn_key = Some(turn_key);
        }
    }

    pub fn set_full_view_floating_mode(&mut self, mode: FloatingChatMode, tx: Option<&mut Tx>) {
        self.workbench.full_view_chat.floating_mode = mode;
        self.workbench.full_view_chat.menu_open = false;
        self.workbench.full_view_chat.drag_pos = None;
        self.workbench.full_view_chat.drag_origin = None;
        self.workbench.full_view_chat.measured_size = [0.0, 0.0];
        if mode == FloatingChatMode::Expanded {
            self.workbench.full_view_chat.answer_bubble = None;
            if let Some((turn_key, _)) = self.latest_completed_assistant_turn_preview() {
                self.workbench.full_view_chat.seen_answer_turn_key = Some(turn_key);
            }
        }
        if matches!(
            mode,
            FloatingChatMode::Collapsed | FloatingChatMode::Expanded
        ) && let Some(tx) = tx
        {
            self.workbench.browser_pane.handle_focus_change(false);
            self.composer.edit.focused = true;
            tx.focus_when_shown("composer_input", false);
        }
    }

    pub fn latest_completed_assistant_turn_preview(&self) -> Option<(String, String)> {
        if self.is_active_thread_running() {
            return None;
        }
        let tl = self.active_timeline()?;
        let last_turn = tl.projected_turns().into_iter().last()?;
        let body = last_turn
            .answer
            .as_ref()
            .filter(|a| !a.streaming)
            .map(|a| a.text.as_str())?;
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return None;
        }
        let plain: String = trimmed
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let preview: String = if plain.chars().count() > 140 {
            let mut s: String = plain.chars().take(139).collect();
            s.push('…');
            s
        } else {
            plain
        };
        Some((last_turn.key, preview))
    }

    pub fn sync_full_view_chat_turn_state(&mut self) -> bool {
        if !self.workbench.open
            || !self.workbench.maximized
            || self.workbench.full_view_chat.surface != FullViewSurface::SidePane
        {
            return false;
        }
        let mut changed = false;
        let has_pending = self
            .active_timeline()
            .and_then(|tl| tl.first_pending_request())
            .is_some();
        if has_pending && self.workbench.full_view_chat.floating_mode == FloatingChatMode::Minimized
        {
            self.workbench.full_view_chat.floating_mode = FloatingChatMode::Collapsed;
            changed = true;
        }
        if let Some((turn_key, preview)) = self.latest_completed_assistant_turn_preview()
            && self
                .workbench
                .full_view_chat
                .seen_answer_turn_key
                .as_deref()
                != Some(turn_key.as_str())
        {
            self.workbench.full_view_chat.seen_answer_turn_key = Some(turn_key.clone());
            if self.workbench.full_view_chat.floating_mode == FloatingChatMode::Collapsed {
                self.workbench.full_view_chat.answer_bubble = Some((turn_key, preview));
                changed = true;
            }
        }
        changed
    }

    pub fn open_new_workbench_terminal(&mut self) -> usize {
        if self.nav != PrimaryNav::Bots
            && (!self.prepare_home_tool_workspace()
                || self.request_project_terminal(project_tools::Location::Workbench)
                || !self.local_terminal_ready())
        {
            return 0;
        }
        let cwd = if self.nav == PrimaryNav::Bots {
            self.open_bot_workbench();
            if self.is_active_bot_thread_archived() {
                self.show_toast("归档话题的终端需恢复后使用");
                return 0;
            }
            if let Some(pane) = &self.bot_workbench
                && self.local_host_id.as_ref() != Some(&pane.host_id)
            {
                self.send_bridge(BridgeCommand::BotTerminalOpen {
                    host_id: pane.host_id.clone(),
                    params: pigcode_protocol::methods::BotTerminalOpenParams {
                        bot_id: pane.bot_id.clone(),
                        thread_id: pane.thread_id.clone(),
                        cols: 80,
                        rows: 24,
                    },
                });
                return 0;
            }
            if self
                .bot_workbench
                .as_ref()
                .is_some_and(|pane| pane.worktree_id.is_some() && pane.topic_dir.is_none())
            {
                self.show_toast("正在确认话题的工作树目录");
                return 0;
            }
            let Some(cwd) = self
                .bot_workbench
                .as_ref()
                .and_then(|pane| pane.topic_dir.clone().or_else(|| pane.home_dir.clone()))
            else {
                self.show_toast("当前主机的助手目录尚未就绪");
                return 0;
            };
            cwd
        } else {
            self.workbench.files.root.clone()
        };
        let Some(term) = self.start_workbench_shell(&cwd) else {
            return 0;
        };
        self.current_workbench_mut().add_terminal_tab(term)
    }

    fn start_workbench_shell(&mut self, cwd: &Path) -> Option<TerminalViewState> {
        let mut term = TerminalViewState::default();
        term.set_light_theme(self.theme_mode != ThemeMode::Dark);
        if let Some(wake) = self.wake_cb.clone()
            && let Err(error) = term.attach_live_pty(Some(cwd), wake)
        {
            self.show_toast(format!("无法打开终端：{error}"));
            return None;
        }
        Some(term)
    }

    pub fn reopen_last_closed_workbench_tab(&mut self) {
        if self.nav == PrimaryNav::Bots {
            let Some(last) = self.current_workbench().recently_closed.last().cloned() else {
                return;
            };
            if matches!(last.kind, WorkbenchTabKind::Terminal(_)) {
                if self.is_active_bot_thread_archived() {
                    return;
                }
                self.current_workbench_mut().recently_closed.pop();
                self.open_new_workbench_terminal();
            } else {
                self.current_workbench_mut().recently_closed.pop();
                self.current_workbench_mut().open_or_replace_new_tab(last);
            }
            return;
        }
        if !self.prepare_home_tool_workspace() {
            return;
        }
        let Some(last) = self.workbench.recently_closed.last().cloned() else {
            return;
        };
        if let WorkbenchTabKind::Terminal(seq) = last.kind {
            if self.remote_workspace_active() {
                self.workbench.recently_closed.pop();
                self.request_project_terminal(project_tools::Location::Workbench);
                return;
            }
            if !self.local_terminal_ready() {
                return;
            }
            let cwd = self.workbench.files.root.clone();
            let Some(term) = self.start_workbench_shell(&cwd) else {
                return;
            };
            self.workbench.terminals.insert(seq, term);
        }
        self.workbench.recently_closed.pop();
        self.workbench.open_or_replace_new_tab(last);
    }

    fn unfocus_all_terminals(&mut self) {
        for tab in &mut self.bottom_terminals {
            tab.terminal.focused = false;
        }
        for term in self.workbench.terminals.values_mut() {
            term.focused = false;
        }
    }

    pub fn focus_terminal(&mut self, tx: &mut Tx) {
        self.composer.edit.focused = false;
        self.palette.query.focused = false;
        self.workbench.browser_pane.handle_focus_change(false);
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.menu_open = false;
        self.unfocus_all_terminals();
        if !self.prepare_home_tool_workspace() {
            return;
        }
        self.show_bottom_terminal_for_workspace();
        if let Some(term) = self.active_bottom_terminal_mut() {
            term.focused = true;
        }
        tx.focus("terminal_surface", false);
    }

    pub fn focus_workbench_terminal(&mut self, seq: usize, tx: &mut Tx) {
        self.composer.edit.focused = false;
        self.palette.query.focused = false;
        self.current_workbench_mut()
            .browser_pane
            .handle_focus_change(false);
        self.workbench.full_view_chat.answer_bubble = None;
        self.workbench.full_view_chat.menu_open = false;
        self.unfocus_all_terminals();
        if let Some(term) = self.current_workbench_mut().terminals.get_mut(&seq) {
            term.focused = true;
        }
        tx.focus(format!("wb_terminal_surface_{seq}"), false);
    }

    pub fn poll_terminals(&mut self) -> bool {
        let mut changed = false;
        let mut exited_bottom = Vec::new();
        for tab in &mut self.bottom_terminals {
            if tab.terminal.poll_updates() {
                changed = true;
            }
            if tab.terminal.is_exited() {
                exited_bottom.push(tab.seq);
            }
        }
        for seq in exited_bottom {
            self.close_bottom_terminal(seq);
            changed = true;
        }
        for term in self.workbench.terminals.values_mut() {
            if term.poll_updates() {
                changed = true;
            }
        }
        for pane in self
            .bot_workbench
            .iter_mut()
            .chain(self.bot_workbenches.values_mut())
        {
            for term in pane.panel.terminals.values_mut() {
                changed |= term.poll_updates();
            }
        }
        changed
    }

    pub(crate) fn focused_terminal_mut(&mut self) -> Option<&mut TerminalViewState> {
        if self.palette.open || self.onboarding.open || self.image_lightbox.is_some() {
            return None;
        }
        if self.show_workbench()
            && !(self.current_workbench().maximized
                && self.current_workbench().full_view_chat.surface == FullViewSurface::Conversation)
            && let Some(WorkbenchTabKind::Terminal(seq)) =
                self.current_workbench().active_tab().map(|tab| &tab.kind)
            && self
                .current_workbench()
                .terminals
                .get(seq)
                .is_some_and(|term| term.focused)
            && (self.nav != PrimaryNav::Bots || !self.is_active_bot_thread_archived())
        {
            let seq = *seq;
            return self.current_workbench_mut().terminals.get_mut(&seq);
        }
        if self.nav == PrimaryNav::Home
            && self.terminal_drawer_open
            && !(self.show_workbench()
                && (self.workbench_uses_overlay()
                    || (self.workbench.maximized
                        && self.workbench.full_view_chat.surface == FullViewSurface::SidePane)))
        {
            return self
                .active_bottom_terminal_mut()
                .filter(|term| term.focused);
        }
        None
    }

    pub fn on_ime(&mut self, ime: &Ime, _tx: &mut Tx) -> bool {
        self.record_user_interaction(Instant::now());
        if self.palette.open || self.onboarding.open || self.image_lightbox.is_some() {
            return false;
        }
        if self.show_workbench()
            && let Some(kind) = self
                .current_workbench()
                .active_tab()
                .map(|tab| tab.kind.clone())
        {
            match kind {
                WorkbenchTabKind::Browser
                    if self.current_workbench_mut().browser_pane.handle_ime(ime) =>
                {
                    return true;
                }
                WorkbenchTabKind::Terminal(seq)
                    if (self.nav != PrimaryNav::Bots || !self.is_active_bot_thread_archived())
                        && self
                            .current_workbench_mut()
                            .terminals
                            .get_mut(&seq)
                            .is_some_and(|terminal| terminal.handle_ime(ime)) =>
                {
                    return true;
                }
                _ => {}
            }
        }
        if self.nav == PrimaryNav::Home
            && let Some(term) = self.active_bottom_terminal_mut()
            && term.handle_ime(ime)
        {
            return true;
        }
        false
    }

    pub fn is_reduced_motion(&self) -> bool {
        matches!(self.appearance.reduce_motion, MotionPref::On)
    }

    pub(crate) fn allocate_local_send_id(&mut self) -> u64 {
        let id = self.next_local_send_id;
        self.next_local_send_id = self.next_local_send_id.saturating_add(1);
        id
    }

    /// Launches a newly submitted user bubble from the composer input (`composer_input`) to its
    /// destination slot (`{row_key}/bubble`) in the transcript, matching `anomalyco/opencode-rune`
    /// (`crates/session-view/src/composer/mod.rs::land`).
    ///
    /// - When the transcript is at the bottom (or transitioning from New Thread) and reduce-motion
    ///   is off: triggers Rune's native unclipped screen-space flight (`tx.launch`).
    /// - When scrolled up reading earlier turns: snaps smoothly to bottom without launching
    ///   offscreen.
    pub(crate) fn launch_sent_bubble(
        &mut self,
        bubble_row_key: &str,
        force_flight: bool,
        tx: &mut Tx,
    ) {
        let dest = format!("{bubble_row_key}/bubble");
        if self.is_reduced_motion() {
            if !force_flight
                && (!self.transcript_follow_bottom
                    || !self.transcript_at_bottom_exact.load(Ordering::Relaxed))
            {
                tx.scroll_to_bottom_instant("thread-transcript-scroll");
            }
            self.reset_transcript_follow_bottom();
            self.last_launched_bubble_key = None;
            return;
        }
        if force_flight || self.transcript_at_bottom.load(Ordering::Relaxed) {
            if !force_flight
                && (!self.transcript_follow_bottom
                    || !self.transcript_at_bottom_exact.load(Ordering::Relaxed))
            {
                tx.scroll_to_bottom_instant("thread-transcript-scroll");
            }
            self.reset_transcript_follow_bottom();
            tx.unclipped_flights();
            tx.launch("composer_input", dest.clone());
            self.last_launched_bubble_key = Some(dest);
        } else {
            tx.scroll_to_bottom_instant("thread-transcript-scroll");
            self.reset_transcript_follow_bottom();
            self.last_launched_bubble_key = None;
        }
    }

    #[cfg(test)]
    pub fn submit_composer(&mut self) {
        let mut scratch = Tx::default();
        self.submit_composer_tx(&mut scratch);
    }

    pub fn submit_composer_tx(&mut self, tx: &mut Tx) {
        if self.live_mode {
            self.submit_composer_live_tx(tx);
            return;
        }
        let body = self.composer.edit.text.trim().to_owned();
        if self.composer.pending_images.is_empty()
            && self.composer.pending_skills.is_empty()
            && self.composer.pending_mcps.is_empty()
            && self.composer.pending_kb_mentions.is_empty()
            && self.composer.edit.pills().next().is_none()
            && let Some(rewritten) = self.try_execute_slash_command(&body, tx)
        {
            if let Some(prompt) = rewritten {
                self.submit_plain_prompt_tx(prompt, tx);
            }
            return;
        }
        if self.intercept_disabled_capability_for_composer_submit(None) {
            return;
        }
        self.pending_capability_enable = None;
        let had_content = self.composer.has_content();
        let was_new_thread = matches!(self.home_view, HomeView::NewThread);
        if self.composer.submit() && had_content {
            if was_new_thread {
                self.home_view = HomeView::Thread("th_showcase".into());
            }
            if let Some(last) = self.composer.messages.last().cloned() {
                for img in &last.attachments {
                    self.cache_local_image_for_bubble(img);
                }
                let row_key = format!("u-local-{}", last.id);
                self.launch_sent_bubble(&row_key, was_new_thread, tx);
            }
        }
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, tx: &mut Tx) {
        self.theme_mode = mode;
        let dark = mode == ThemeMode::Dark;
        let light = !dark;
        for tab in &mut self.bottom_terminals {
            tab.terminal.set_light_theme(light);
        }
        for term in self.workbench.terminals.values_mut() {
            term.set_light_theme(light);
        }
        if !self.appearance.separate_light_dark {
            self.settings.appearance_editing_dark = dark;
            self.sync_appearance_inputs(dark);
        }
        let scheme = mode.color_scheme();
        self.applied_color_scheme = scheme;
        tx.set_color_scheme(scheme);
        self.persist_ui_prefs();
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some(msg.into());
        self.toast_expires_at = Some(Instant::now() + Duration::from_secs(3));
    }

    pub fn expire_toast_if_needed(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        if let Some(deadline) = self.toast_expires_at
            && now >= deadline
        {
            self.toast_message = None;
            self.toast_expires_at = None;
            changed = true;
        }
        if let Some(deadline) = self.copied_feedback_expires_at
            && now >= deadline
        {
            self.copied_feedback_key = None;
            self.copied_feedback_expires_at = None;
            changed = true;
        }
        if self.bots.identity_dirty
            && !self.bots.identity_saving
            && self.bots.name_edit.preedit().is_none()
            && self.bots.desc_edit.preedit().is_none()
            && let Some(dirty_at) = self.bots.identity_dirty_since
            && now.duration_since(dirty_at) >= Duration::from_millis(450)
            && !self.bots.name_edit.text.trim().is_empty()
        {
            self.bots.identity_dirty_since = None;
            self.save_bot_identity();
            changed = true;
        }
        if self.tick_bot_draft_autosave(now) {
            changed = true;
        }
        changed
    }

    /// Returns whether a transcript collapsible block (reasoning, tool group, tool detail,
    /// subagent) is currently expanded, falling back to `default_open` when never toggled.
    #[must_use]
    pub fn is_transcript_block_expanded(&self, key: &str, default_open: bool) -> bool {
        self.transcript_block_expanded
            .get(key)
            .copied()
            .unwrap_or(default_open)
    }

    /// Independently toggles one transcript collapsible block without affecting any other block.
    pub fn toggle_transcript_block(&mut self, key: &str, default_open: bool) {
        let next = !self.is_transcript_block_expanded(key, default_open);
        self.transcript_block_expanded.insert(key.to_owned(), next);
    }

    pub fn toggle_code_block_wrap(&mut self, key: &str) {
        if !self.wrapped_code_blocks.remove(key) {
            self.wrapped_code_blocks.insert(key.to_owned());
        }
    }

    #[must_use]
    pub fn is_copied_feedback_active(&self, key: &str) -> bool {
        self.copied_feedback_key.as_deref() == Some(key)
    }

    pub fn mark_copied(&mut self, key: impl Into<String>, toast_msg: impl Into<String>) {
        self.copied_feedback_key = Some(key.into());
        self.copied_feedback_expires_at = Some(Instant::now() + Duration::from_millis(1600));
        self.show_toast(toast_msg);
    }

    pub fn toggle_host_favorite_model(&mut self, host: &str, instance_id: &str, model_id: &str) {
        let key = format!("{instance_id}/{model_id}");
        let favorites = self
            .favorite_models_by_host
            .entry(host.to_owned())
            .or_insert_with(|| self.favorite_models.iter().cloned().collect());
        if !favorites.remove(&key) {
            favorites.insert(key);
        }
        self.persist_ui_prefs();
    }

    #[must_use]
    pub fn host_favorite_model(&self, host: &str, instance_id: &str, model_id: &str) -> bool {
        let key = format!("{instance_id}/{model_id}");
        self.favorite_models_by_host.get(host).map_or_else(
            || self.favorite_models.contains(&key),
            |set| set.contains(&key),
        )
    }

    #[cfg(test)]
    pub fn toggle_favorite_model(&mut self, instance_id: &str, model_id: &str) {
        self.toggle_host_favorite_model(&self.selected_host_id.clone(), instance_id, model_id);
    }

    #[cfg(test)]
    pub fn is_favorite_model(&self, instance_id: &str, model_id: &str) -> bool {
        self.host_favorite_model(&self.selected_host_id, instance_id, model_id)
    }
}

fn sample_composer_agents() -> Vec<AgentInstanceOption> {
    let all_perms = vec![
        PermissionMode::FullAccess,
        PermissionMode::AutoAcceptEdits,
        PermissionMode::ApprovalRequired,
        PermissionMode::Auto,
    ];
    vec![
        AgentInstanceOption {
            driver_kind: None,
            id: "claude".into(),
            agent_id: "claude".into(),
            display_name: "Claude Code".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            version: Some("2.1.330".into()),
            status_message: Some("就绪".into()),
            auth_state: Some(AgentAuthState::Authenticated),
            auth_summary: Some("已登录 · dev@pigcode.dev (Max)".into()),
            can_sign_in: true,
            can_sign_out: false,
            accent_color: None,
            preset_id: None,
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "claude-sonnet-4-5".into(),
                    display_name: "Claude Sonnet 4.5".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "claude-opus-4-1".into(),
                    display_name: "Claude Opus 4.1".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "claude-haiku-3-5".into(),
                    display_name: "Claude Haiku 3.5".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
            ],
            default_model_id: Some("claude-sonnet-4-5".into()),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            supported_permission_modes: all_perms.clone(),
            supports_plan_mode: true,
            customized: false,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("claude")),
        },
        AgentInstanceOption {
            driver_kind: None,
            id: "claude-glm".into(),
            agent_id: "claude".into(),
            display_name: "Claude · GLM".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::Custom),
            version: Some("2.1.330".into()),
            status_message: Some("就绪".into()),
            auth_state: Some(AgentAuthState::Configured),
            auth_summary: Some("API 网关 · 智谱".into()),
            can_sign_in: false,
            can_sign_out: false,
            accent_color: Some("#2563EB".into()),
            preset_id: None,
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "glm-5".into(),
                    display_name: "glm-5".into(),
                    context_window: None,
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "claude-sonnet-4-5".into(),
                    display_name: "Claude Sonnet 4.5".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "claude-haiku-3-5".into(),
                    display_name: "Claude Haiku 3.5".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
            ],
            default_model_id: Some("glm-5".into()),
            custom_models: vec!["glm-5".into()],
            hidden_models: vec!["claude-haiku-3-5".into()],
            supported_permission_modes: all_perms.clone(),
            supports_plan_mode: true,
            customized: true,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("claude-glm")),
        },
        AgentInstanceOption {
            driver_kind: None,
            id: "codex".into(),
            agent_id: "codex".into(),
            display_name: "Codex".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            version: Some("0.9.4".into()),
            status_message: Some("握手就绪".into()),
            auth_state: Some(AgentAuthState::Authenticated),
            auth_summary: Some("已登录 · ChatGPT (Plus)".into()),
            can_sign_in: true,
            can_sign_out: false,
            accent_color: None,
            preset_id: None,
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "gpt-5.3-codex".into(),
                    display_name: "GPT-5.3 Codex".into(),
                    context_window: Some(256),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("medium".into()),
                },
                AgentModelOption {
                    id: "o4-mini".into(),
                    display_name: "o4-mini".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("medium".into()),
                },
            ],
            default_model_id: Some("gpt-5.3-codex".into()),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            supported_permission_modes: all_perms.clone(),
            supports_plan_mode: true,
            customized: true,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("codex")),
        },
        AgentInstanceOption {
            driver_kind: None,
            id: "antigravity".into(),
            agent_id: "acp".into(),
            display_name: "Antigravity".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::AutoDiscovered),
            version: Some("1.5.23".into()),
            status_message: Some("已自动发现本机 agy CLI".into()),
            auth_state: Some(AgentAuthState::Authenticated),
            auth_summary: Some("沿用本机 agy 登录".into()),
            can_sign_in: true,
            can_sign_out: false,
            accent_color: None,
            preset_id: Some("antigravity-acp".into()),
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "gemini-4-neon".into(),
                    display_name: "Gemini 4 Neon".into(),
                    context_window: Some(1000),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "gemini-4-carbon".into(),
                    display_name: "Gemini 4 Carbon".into(),
                    context_window: Some(1000),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("medium".into()),
                },
                AgentModelOption {
                    id: "gemini-4-hydrogen".into(),
                    display_name: "Gemini 4 Hydrogen".into(),
                    context_window: Some(1000),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "gemini-pro-orchestrator-neon".into(),
                    display_name: "Orchestrator (Neon)".into(),
                    context_window: Some(1000),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "gemini-pro-orchestrator".into(),
                    display_name: "Orchestrator (Carbon)".into(),
                    context_window: Some(1000),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "gemini-pro-orchestrator-argon".into(),
                    display_name: "Orchestrator (Argon)".into(),
                    context_window: Some(1000),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "claude-opus-5-5".into(),
                    display_name: "Claude Opus 5.5".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "claude-sonnet-5-5".into(),
                    display_name: "Claude Sonnet 5.5".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("high".into()),
                },
            ],
            default_model_id: Some("gemini-4-neon".into()),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            supported_permission_modes: all_perms.clone(),
            supports_plan_mode: true,
            customized: false,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("antigravity")),
        },
        AgentInstanceOption {
            driver_kind: None,
            id: "opencode".into(),
            agent_id: "acp".into(),
            display_name: "OpenCode".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::AutoDiscovered),
            version: Some("2.4.4".into()),
            status_message: Some("已自动发现本机 CLI".into()),
            auth_state: Some(AgentAuthState::Configured),
            auth_summary: None,
            can_sign_in: false,
            can_sign_out: false,
            accent_color: None,
            preset_id: Some("opencode-acp".into()),
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "deepseek/deepseek-v4-pro".into(),
                    display_name: "DeepSeek V4 Pro".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["none", "low", "high", "max"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "opencode/big-pickle".into(),
                    display_name: "Big Pickle".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "opencode/flint-40b-free".into(),
                    display_name: "Flint 40B Free".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh", "max"]),
                    default_effort: Some("medium".into()),
                },
                AgentModelOption {
                    id: "deepseek/deepseek-flash".into(),
                    display_name: "DeepSeek Flash".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "opencode-go/claude-haiku-5-5".into(),
                    display_name: "Claude Haiku 5.5".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "opencode-go/gemini-4-argon".into(),
                    display_name: "Gemini 4 Argon".into(),
                    context_window: Some(1000),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("medium".into()),
                },
                AgentModelOption {
                    id: "opencode-go/glm-5.3".into(),
                    display_name: "GLM 5.3".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "opencode-go/glm-5.3-flash".into(),
                    display_name: "GLM 5.3 Flash".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "opencode-go/gpt-5.6-luna".into(),
                    display_name: "GPT-5.6 Luna".into(),
                    context_window: Some(400),
                    efforts: sample_effort_options(&["low", "medium", "high", "xhigh"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "opencode-go/grok-4.7".into(),
                    display_name: "Grok 4.7".into(),
                    context_window: Some(256),
                    efforts: sample_effort_options(&["low", "high"]),
                    default_effort: None,
                },
            ],
            default_model_id: Some("deepseek/deepseek-v4-pro".into()),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            supported_permission_modes: all_perms.clone(),
            supports_plan_mode: false,
            customized: false,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("opencode")),
        },
        AgentInstanceOption {
            driver_kind: None,
            id: "opencode-company".into(),
            agent_id: "acp".into(),
            display_name: "OpenCode · 公司".into(),
            available: true,
            enabled: true,
            origin: Some(AgentInstanceOrigin::Custom),
            version: Some("2.4.4".into()),
            status_message: Some("独立配置目录".into()),
            auth_state: Some(AgentAuthState::Configured),
            auth_summary: None,
            can_sign_in: false,
            can_sign_out: false,
            accent_color: Some("#16A34A".into()),
            preset_id: Some("opencode-acp".into()),
            registry_id: None,
            registry_version: None,
            models: vec![
                AgentModelOption {
                    id: "deepseek/deepseek-v4-pro".into(),
                    display_name: "DeepSeek V4 Pro".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["none", "low", "high", "max"]),
                    default_effort: Some("high".into()),
                },
                AgentModelOption {
                    id: "opencode/big-pickle".into(),
                    display_name: "Big Pickle".into(),
                    context_window: Some(200),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "opencode-go/glm-5.3".into(),
                    display_name: "GLM 5.3".into(),
                    context_window: Some(200),
                    efforts: sample_effort_options(&["low", "medium", "high"]),
                    default_effort: Some("high".into()),
                },
            ],
            default_model_id: Some("deepseek/deepseek-v4-pro".into()),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            supported_permission_modes: all_perms,
            supports_plan_mode: false,
            customized: true,
            config_summary: None,
            version_info: None,
            usage_limits: Some(sample_agent_usage_limits("opencode-company")),
        },
    ]
}

#[must_use]
pub(crate) fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis().min(i64::MAX as u128) as i64)
}

fn sample_agent_usage_limits(id: &str) -> AgentUsageLimits {
    let now = now_unix_ms();
    match id {
        "claude" => AgentUsageLimits {
            checked_at_ms: now,
            windows: vec![
                AgentUsageWindow {
                    id: "five_hour".into(),
                    kind: AgentUsageWindowKind::Session,
                    label: "5 小时会话".into(),
                    used_percent: 96.0,
                    resets_at_ms: Some(now + (72 * 60 + 30) * 1_000),
                    window_duration_mins: Some(300),
                },
                AgentUsageWindow {
                    id: "seven_day".into(),
                    kind: AgentUsageWindowKind::Weekly,
                    label: "每周限额".into(),
                    used_percent: 64.0,
                    resets_at_ms: Some(now + ((3 * 24 + 8) * 60 + 15) * 60_000),
                    window_duration_mins: Some(10_080),
                },
            ],
            plan: Some("Max".into()),
            unavailable_reason: None,
            message: None,
        },
        "claude-glm" => AgentUsageLimits {
            checked_at_ms: now,
            windows: Vec::new(),
            plan: None,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("API Key / 网关模式无订阅配额窗口".into()),
        },
        "antigravity" => AgentUsageLimits {
            checked_at_ms: now,
            windows: vec![
                AgentUsageWindow {
                    id: "gemini-5h".into(),
                    kind: AgentUsageWindowKind::Session,
                    label: "Gemini 模型 · 5 小时".into(),
                    used_percent: 24.0,
                    resets_at_ms: Some(now + (4 * 60 + 22) * 60_000 + 30_000),
                    window_duration_mins: Some(300),
                },
                AgentUsageWindow {
                    id: "gemini-weekly".into(),
                    kind: AgentUsageWindowKind::Weekly,
                    label: "Gemini 模型 · 每周".into(),
                    used_percent: 48.0,
                    resets_at_ms: Some(now + ((4 * 24 + 5) * 60 + 10) * 60_000),
                    window_duration_mins: Some(10_080),
                },
                AgentUsageWindow {
                    id: "claude-gpt-5h".into(),
                    kind: AgentUsageWindowKind::Session,
                    label: "Claude / GPT 模型 · 5 小时".into(),
                    used_percent: 82.0,
                    resets_at_ms: Some(now + (2 * 60 + 14) * 60_000 + 30_000),
                    window_duration_mins: Some(300),
                },
                AgentUsageWindow {
                    id: "claude-gpt-weekly".into(),
                    kind: AgentUsageWindowKind::Weekly,
                    label: "Claude / GPT 模型 · 每周".into(),
                    used_percent: 0.0,
                    resets_at_ms: None,
                    window_duration_mins: Some(10_080),
                },
            ],
            plan: Some("Pro".into()),
            unavailable_reason: None,
            message: None,
        },
        "codex" => AgentUsageLimits {
            checked_at_ms: now,
            windows: vec![
                AgentUsageWindow {
                    id: "primary".into(),
                    kind: AgentUsageWindowKind::Session,
                    label: "5 小时会话".into(),
                    used_percent: 18.0,
                    resets_at_ms: Some(now + (3 * 60 + 40) * 60_000),
                    window_duration_mins: Some(300),
                },
                AgentUsageWindow {
                    id: "secondary".into(),
                    kind: AgentUsageWindowKind::Weekly,
                    label: "每周限额".into(),
                    used_percent: 32.0,
                    resets_at_ms: Some(now + ((5 * 24 + 2) * 60 + 10) * 60_000),
                    window_duration_mins: Some(10_080),
                },
            ],
            plan: Some("Plus".into()),
            unavailable_reason: None,
            message: None,
        },
        "opencode" => AgentUsageLimits {
            checked_at_ms: now,
            windows: vec![
                AgentUsageWindow {
                    id: "go_rolling".into(),
                    kind: AgentUsageWindowKind::Session,
                    label: "Go 5 小时".into(),
                    used_percent: 32.0,
                    resets_at_ms: Some(now + (3 * 60 + 18) * 60_000),
                    window_duration_mins: Some(300),
                },
                AgentUsageWindow {
                    id: "go_weekly".into(),
                    kind: AgentUsageWindowKind::Weekly,
                    label: "Go 每周".into(),
                    used_percent: 44.0,
                    resets_at_ms: Some(now + ((4 * 24 + 9) * 60) * 60_000),
                    window_duration_mins: Some(10_080),
                },
                AgentUsageWindow {
                    id: "go_monthly".into(),
                    kind: AgentUsageWindowKind::Monthly,
                    label: "Go 每月".into(),
                    used_percent: 19.0,
                    resets_at_ms: Some(now + (18 * 24 * 60) * 60_000),
                    window_duration_mins: Some(43_200),
                },
            ],
            plan: Some("Go".into()),
            unavailable_reason: None,
            message: None,
        },
        _ => AgentUsageLimits {
            checked_at_ms: now,
            windows: Vec::new(),
            plan: None,
            unavailable_reason: Some(AgentUsageUnavailableReason::Unsupported),
            message: Some("此 Agent 暂不提供远程订阅配额窗口".into()),
        },
    }
}

/// Deterministic showcase summary used in demo / headless visual snap mode.
#[must_use]
pub(crate) fn sample_usage_summary(range: UsageRange) -> UsageSummaryResult {
    let now = now_unix_ms();
    let day_ms: i64 = 24 * 3_600_000;
    let labels = ["11-28", "11-29", "11-30", "12-01", "12-02", "12-03", "今日"];
    let agy_toks = [
        1_620_000u64,
        2_380_000,
        1_940_000,
        3_120_000,
        2_760_000,
        1_480_000,
        2_890_000,
    ];
    let claude_toks = [
        820_000u64, 1_140_000, 910_000, 1_490_000, 1_240_000, 690_000, 1_110_000,
    ];
    let codex_toks = [
        410_000u64, 640_000, 490_000, 810_000, 660_000, 380_000, 620_000,
    ];
    let opencode_toks = [
        380_000u64, 540_000, 730_000, 610_000, 820_000, 490_000, 780_000,
    ];
    let buckets: Vec<UsageTimeBucket> = (0..7)
        .map(|i| {
            let start = now - (6 - i as i64) * day_ms;
            let a = agy_toks[i];
            let c = claude_toks[i];
            let x = codex_toks[i];
            let o = opencode_toks[i];
            let total = a + c + x + o;
            let a_cost = a as f64 / 1_000_000.0 * 0.68;
            let c_cost = c as f64 / 1_000_000.0 * 1.45;
            let x_cost = x as f64 / 1_000_000.0 * 0.85;
            let o_cost = o as f64 / 1_000_000.0 * 0.42;
            let input_toks = (total as f64 * 0.08) as u64;
            let output_toks = (total as f64 * 0.03) as u64;
            let cache_write_toks = (total as f64 * 0.06) as u64;
            let cache_read_toks = total
                .saturating_sub(input_toks)
                .saturating_sub(output_toks)
                .saturating_sub(cache_write_toks);
            UsageTimeBucket {
                start_ms: start,
                end_ms: start + day_ms,
                label: labels[i].into(),
                input_tokens: input_toks,
                output_tokens: output_toks,
                cached_input_tokens: cache_read_toks,
                cache_creation_tokens: cache_write_toks,
                total_tokens: total,
                cost_usd: a_cost + c_cost + x_cost + o_cost,
                turns: 28 + (i as u64) * 5,
                by_instance: vec![
                    UsageBucketSlice {
                        instance_id: "antigravity".into(),
                        provider_kind: "antigravity".into(),
                        total_tokens: a,
                        cost_usd: a_cost,
                    },
                    UsageBucketSlice {
                        instance_id: "claude".into(),
                        provider_kind: "claude".into(),
                        total_tokens: c,
                        cost_usd: c_cost,
                    },
                    UsageBucketSlice {
                        instance_id: "opencode".into(),
                        provider_kind: "opencode".into(),
                        total_tokens: o,
                        cost_usd: o_cost,
                    },
                    UsageBucketSlice {
                        instance_id: "codex".into(),
                        provider_kind: "codex".into(),
                        total_tokens: x,
                        cost_usd: x_cost,
                    },
                ],
            }
        })
        .collect();
    let total_tokens: u64 = buckets.iter().map(|b| b.total_tokens).sum();
    let total_cost: f64 = buckets.iter().map(|b| b.cost_usd).sum();
    let total_turns: u64 = buckets.iter().map(|b| b.turns).sum();
    let a_sum: u64 = agy_toks.iter().sum();
    let c_sum: u64 = claude_toks.iter().sum();
    let x_sum: u64 = codex_toks.iter().sum();
    let o_sum: u64 = opencode_toks.iter().sum();

    let fresh_in = (total_tokens * 8) / 100;
    let cache_create = (total_tokens * 6) / 100;
    let output_toks = (total_tokens * 3) / 100;
    let cached_read = total_tokens
        .saturating_sub(fresh_in)
        .saturating_sub(cache_create)
        .saturating_sub(output_toks);

    UsageSummaryResult {
        range,
        range_start_ms: Some(now - 6 * day_ms),
        range_end_ms: Some(now),
        kpis: UsageKpiSummary {
            input_tokens: fresh_in,
            output_tokens: output_toks,
            cached_input_tokens: cached_read,
            cache_creation_tokens: cache_create,
            reasoning_tokens: (output_toks * 38) / 100,
            total_tokens,
            cache_hit_rate: cached_read as f64
                / (fresh_in + cache_create + cached_read).max(1) as f64,
            estimated_cost_usd: Some(total_cost),
            total_turns,
            avg_latency_ms: Some(9_420.0),
            avg_first_token_ms: Some(2_180.0),
            avg_output_tps: Some(124.6),
        },
        buckets,
        by_instance: vec![
            UsageInstanceBreakdown {
                instance_id: "antigravity".into(),
                display_name: "Antigravity".into(),
                provider_kind: "antigravity".into(),
                accent_color: Some("#7C3AED".into()),
                input_tokens: (a_sum * 7) / 100,
                output_tokens: (a_sum * 3) / 100,
                cached_input_tokens: (a_sum * 86) / 100,
                cache_creation_tokens: (a_sum * 4) / 100,
                total_tokens: a_sum,
                cache_hit_rate: 0.887,
                cost_usd: Some(a_sum as f64 / 1_000_000.0 * 0.68),
                turns: 118,
                share_percent: a_sum as f64 * 100.0 / total_tokens.max(1) as f64,
                avg_output_tps: Some(146.2),
                avg_latency_ms: Some(8_640.0),
            },
            UsageInstanceBreakdown {
                instance_id: "claude".into(),
                display_name: "Claude Code".into(),
                provider_kind: "claude".into(),
                accent_color: Some("#D97757".into()),
                input_tokens: (c_sum * 6) / 100,
                output_tokens: (c_sum * 3) / 100,
                cached_input_tokens: (c_sum * 79) / 100,
                cache_creation_tokens: (c_sum * 12) / 100,
                total_tokens: c_sum,
                cache_hit_rate: 0.814,
                cost_usd: Some(c_sum as f64 / 1_000_000.0 * 1.45),
                turns: 82,
                share_percent: c_sum as f64 * 100.0 / total_tokens.max(1) as f64,
                avg_output_tps: Some(112.8),
                avg_latency_ms: Some(11_250.0),
            },
            UsageInstanceBreakdown {
                instance_id: "opencode".into(),
                display_name: "OpenCode".into(),
                provider_kind: "opencode".into(),
                accent_color: Some("#0F766E".into()),
                input_tokens: (o_sum * 11) / 100,
                output_tokens: (o_sum * 4) / 100,
                cached_input_tokens: (o_sum * 80) / 100,
                cache_creation_tokens: (o_sum * 5) / 100,
                total_tokens: o_sum,
                cache_hit_rate: 0.833,
                cost_usd: Some(o_sum as f64 / 1_000_000.0 * 0.42),
                turns: 64,
                share_percent: o_sum as f64 * 100.0 / total_tokens.max(1) as f64,
                avg_output_tps: Some(134.5),
                avg_latency_ms: Some(7_810.0),
            },
            UsageInstanceBreakdown {
                instance_id: "codex".into(),
                display_name: "Codex".into(),
                provider_kind: "codex".into(),
                accent_color: Some("#2563EB".into()),
                input_tokens: (x_sum * 12) / 100,
                output_tokens: (x_sum * 4) / 100,
                cached_input_tokens: (x_sum * 84) / 100,
                cache_creation_tokens: 0,
                total_tokens: x_sum,
                cache_hit_rate: 0.875,
                cost_usd: Some(x_sum as f64 / 1_000_000.0 * 0.85),
                turns: 41,
                share_percent: x_sum as f64 * 100.0 / total_tokens.max(1) as f64,
                avg_output_tps: Some(98.4),
                avg_latency_ms: Some(10_420.0),
            },
        ],
        by_model: vec![
            UsageModelBreakdown {
                model_id: "gemini-4-neon-xhigh".into(),
                input_tokens: 1_120_000,
                output_tokens: 486_000,
                cached_input_tokens: 13_930_000,
                cache_creation_tokens: 654_000,
                total_tokens: a_sum,
                cost_usd: Some(11.01),
                turns: 118,
                avg_output_tps: Some(146.2),
                avg_latency_ms: Some(8_640.0),
            },
            UsageModelBreakdown {
                model_id: "claude-opus-4-6".into(),
                input_tokens: 444_000,
                output_tokens: 222_000,
                cached_input_tokens: 5_846_000,
                cache_creation_tokens: 888_000,
                total_tokens: c_sum,
                cost_usd: Some(10.73),
                turns: 82,
                avg_output_tps: Some(112.8),
                avg_latency_ms: Some(11_250.0),
            },
            UsageModelBreakdown {
                model_id: "deepseek-v4.1-flash".into(),
                input_tokens: 478_000,
                output_tokens: 174_000,
                cached_input_tokens: 3_480_000,
                cache_creation_tokens: 218_000,
                total_tokens: o_sum,
                cost_usd: Some(1.83),
                turns: 64,
                avg_output_tps: Some(134.5),
                avg_latency_ms: Some(7_810.0),
            },
            UsageModelBreakdown {
                model_id: "gpt-6.2-sol".into(),
                input_tokens: 481_000,
                output_tokens: 160_000,
                cached_input_tokens: 3_369_000,
                cache_creation_tokens: 0,
                total_tokens: x_sum,
                cost_usd: Some(3.41),
                turns: 41,
                avg_output_tps: Some(98.4),
                avg_latency_ms: Some(10_420.0),
            },
        ],
        recent_logs: vec![
            UsageLogEntry {
                id: "antigravity:antigravity:id:11:agy-req-979".into(),
                instance_id: "antigravity".into(),
                display_name: "Antigravity".into(),
                provider_kind: "antigravity".into(),
                model_id: "gemini-4-neon-xhigh".into(),
                input_tokens: 8_420,
                output_tokens: 1_940,
                cached_input_tokens: 112_600,
                cache_creation_tokens: 6_200,
                reasoning_tokens: 1_120,
                cost_usd: Some(0.071250),
                input_cost_usd: Some(0.025260),
                output_cost_usd: Some(0.029100),
                cache_read_cost_usd: Some(0.016890),
                cache_creation_cost_usd: Some(0.0),
                latency_ms: Some(12_789),
                first_token_ms: Some(3_420),
                output_tps: Some(207.1),
                session_id: Some("832bbf4d-5e3c-4686-8f74-80f6d9842b4d".into()),
                data_source: Some("antigravity_db".into()),
                created_at_ms: now - 3 * 60_000,
            },
            UsageLogEntry {
                id: "claude:claude:msg_019x:req_01A8f9".into(),
                instance_id: "claude".into(),
                display_name: "Claude Code".into(),
                provider_kind: "claude".into(),
                model_id: "claude-opus-4-6".into(),
                input_tokens: 3_120,
                output_tokens: 1_480,
                cached_input_tokens: 94_500,
                cache_creation_tokens: 14_200,
                reasoning_tokens: 0,
                cost_usd: Some(0.188600),
                input_cost_usd: Some(0.015600),
                output_cost_usd: Some(0.037000),
                cache_read_cost_usd: Some(0.047250),
                cache_creation_cost_usd: Some(0.088750),
                latency_ms: Some(14_620),
                first_token_ms: Some(2_840),
                output_tps: Some(125.6),
                session_id: Some("ses-claude-usage-v2".into()),
                data_source: Some("claude_jsonl".into()),
                created_at_ms: now - 11 * 60_000,
            },
            UsageLogEntry {
                id: "opencode:opencode:msg_v2_882".into(),
                instance_id: "opencode".into(),
                display_name: "OpenCode".into(),
                provider_kind: "opencode".into(),
                model_id: "deepseek-v4.1-flash".into(),
                input_tokens: 6_840,
                output_tokens: 1_381,
                cached_input_tokens: 58_400,
                cache_creation_tokens: 2_100,
                reasoning_tokens: 620,
                cost_usd: Some(0.004059),
                input_cost_usd: Some(0.002052),
                output_cost_usd: Some(0.001657),
                cache_read_cost_usd: Some(0.000350),
                cache_creation_cost_usd: Some(0.0),
                latency_ms: Some(13_140),
                first_token_ms: Some(1_163),
                output_tps: Some(115.3),
                session_id: Some("ses_01JM8OPENCODE".into()),
                data_source: Some("opencode_v2".into()),
                created_at_ms: now - 24 * 60_000,
            },
            UsageLogEntry {
                id: "codex:codex:resp:resp_01JX77".into(),
                instance_id: "codex".into(),
                display_name: "Codex".into(),
                provider_kind: "codex".into(),
                model_id: "gpt-6.2-sol".into(),
                input_tokens: 12_400,
                output_tokens: 1_120,
                cached_input_tokens: 86_200,
                cache_creation_tokens: 0,
                reasoning_tokens: 480,
                cost_usd: Some(0.044620),
                input_cost_usd: Some(0.024800),
                output_cost_usd: Some(0.011200),
                cache_read_cost_usd: Some(0.008620),
                cache_creation_cost_usd: Some(0.0),
                latency_ms: Some(10_820),
                first_token_ms: Some(1_950),
                output_tps: Some(103.5),
                session_id: Some("0196a3f1-codex-rollout".into()),
                data_source: Some("codex_zst".into()),
                created_at_ms: now - 47 * 60_000,
            },
            UsageLogEntry {
                id: "claude:claude:msg_019w:req_01A8b2".into(),
                instance_id: "claude".into(),
                display_name: "Claude Code".into(),
                provider_kind: "claude".into(),
                model_id: "claude-sonnet-4-6".into(),
                input_tokens: 1_850,
                output_tokens: 920,
                cached_input_tokens: 72_100,
                cache_creation_tokens: 4_800,
                reasoning_tokens: 0,
                cost_usd: Some(0.058980),
                input_cost_usd: Some(0.005550),
                output_cost_usd: Some(0.013800),
                cache_read_cost_usd: Some(0.021630),
                cache_creation_cost_usd: Some(0.018000),
                latency_ms: Some(8_140),
                first_token_ms: Some(1_480),
                output_tps: Some(138.1),
                session_id: Some("ses-claude-usage-v2".into()),
                data_source: Some("claude_jsonl".into()),
                created_at_ms: now - 76 * 60_000,
            },
            UsageLogEntry {
                id: "antigravity:antigravity:id:11:agy-req-972".into(),
                instance_id: "antigravity".into(),
                display_name: "Antigravity".into(),
                provider_kind: "antigravity".into(),
                model_id: "gemini-4-neon-xhigh".into(),
                input_tokens: 4_180,
                output_tokens: 2_310,
                cached_input_tokens: 128_400,
                cache_creation_tokens: 0,
                reasoning_tokens: 1_450,
                cost_usd: Some(0.066450),
                input_cost_usd: Some(0.012540),
                output_cost_usd: Some(0.034650),
                cache_read_cost_usd: Some(0.019260),
                cache_creation_cost_usd: Some(0.0),
                latency_ms: Some(15_920),
                first_token_ms: Some(2_890),
                output_tps: Some(177.3),
                session_id: Some("832bbf4d-5e3c-4686-8f74-80f6d9842b4d".into()),
                data_source: Some("antigravity_db".into()),
                created_at_ms: now - 118 * 60_000,
            },
        ],
        total_log_count: total_turns,
        page: 0,
        page_size: 25,
        available_models: vec![
            "claude-opus-4-6".into(),
            "claude-sonnet-4-6".into(),
            "deepseek-v4.1-flash".into(),
            "gemini-4-neon-xhigh".into(),
            "gpt-6.2-sol".into(),
        ],
        synced_at_ms: now,
    }
}

fn sample_agent_local_usage(id: &str) -> AgentLocalUsageSummary {
    match id {
        "claude" => AgentLocalUsageSummary {
            today_tokens: 184_200,
            week_tokens: 1_852_400,
            total_tokens: 6_420_000,
            today_input_tokens: 132_000,
            today_output_tokens: 34_200,
            today_cached_tokens: 18_000,
            today_cost_usd: Some(1.42),
            week_cost_usd: Some(12.85),
            total_cost_usd: Some(46.30),
            today_turns: 14,
            week_turns: 96,
            by_model: vec![
                AgentModelUsageSummary {
                    model_id: "claude-sonnet-4-5".into(),
                    total_tokens: 3_840_000,
                    cost_usd: Some(26.40),
                    turns: 58,
                },
                AgentModelUsageSummary {
                    model_id: "claude-opus-4-1".into(),
                    total_tokens: 1_960_000,
                    cost_usd: Some(17.10),
                    turns: 26,
                },
                AgentModelUsageSummary {
                    model_id: "claude-haiku-3-5".into(),
                    total_tokens: 620_000,
                    cost_usd: Some(2.80),
                    turns: 12,
                },
            ],
        },
        "claude-glm" => AgentLocalUsageSummary {
            today_tokens: 42_600,
            week_tokens: 318_000,
            total_tokens: 910_000,
            today_input_tokens: 31_000,
            today_output_tokens: 11_600,
            today_cached_tokens: 0,
            today_cost_usd: None,
            week_cost_usd: None,
            total_cost_usd: None,
            today_turns: 5,
            week_turns: 32,
            by_model: vec![AgentModelUsageSummary {
                model_id: "glm-5".into(),
                total_tokens: 910_000,
                cost_usd: None,
                turns: 32,
            }],
        },
        "antigravity" => AgentLocalUsageSummary {
            today_tokens: 96_500,
            week_tokens: 682_000,
            total_tokens: 2_140_000,
            today_input_tokens: 71_000,
            today_output_tokens: 25_500,
            today_cached_tokens: 12_400,
            today_cost_usd: None,
            week_cost_usd: None,
            total_cost_usd: None,
            today_turns: 9,
            week_turns: 54,
            by_model: vec![
                AgentModelUsageSummary {
                    model_id: "gemini-4-neon".into(),
                    total_tokens: 1_280_000,
                    cost_usd: None,
                    turns: 31,
                },
                AgentModelUsageSummary {
                    model_id: "claude-opus-5-5".into(),
                    total_tokens: 540_000,
                    cost_usd: None,
                    turns: 14,
                },
                AgentModelUsageSummary {
                    model_id: "gemini-4-carbon".into(),
                    total_tokens: 320_000,
                    cost_usd: None,
                    turns: 9,
                },
            ],
        },
        "codex" => AgentLocalUsageSummary {
            today_tokens: 64_000,
            week_tokens: 412_000,
            total_tokens: 1_120_000,
            today_input_tokens: 46_000,
            today_output_tokens: 18_000,
            today_cached_tokens: 9_000,
            today_cost_usd: None,
            week_cost_usd: None,
            total_cost_usd: None,
            today_turns: 6,
            week_turns: 38,
            by_model: vec![AgentModelUsageSummary {
                model_id: "gpt-5.3-codex".into(),
                total_tokens: 1_120_000,
                cost_usd: None,
                turns: 38,
            }],
        },
        _ => AgentLocalUsageSummary {
            today_tokens: 28_400,
            week_tokens: 194_000,
            total_tokens: 540_000,
            today_input_tokens: 20_400,
            today_output_tokens: 8_000,
            today_cached_tokens: 4_000,
            today_cost_usd: Some(0.18),
            week_cost_usd: Some(1.24),
            total_cost_usd: Some(3.40),
            today_turns: 4,
            week_turns: 21,
            by_model: vec![AgentModelUsageSummary {
                model_id: "deepseek/deepseek-v4-pro".into(),
                total_tokens: 540_000,
                cost_usd: Some(3.40),
                turns: 21,
            }],
        },
    }
}

pub const SAMPLE_DIFF_PATCH: &str = "\
diff --git a/crates/pigcode-protocol/src/protocol.rs b/crates/pigcode-protocol/src/protocol.rs
index 1f48b01..9a3e202 100644
--- a/crates/pigcode-protocol/src/protocol.rs
+++ b/crates/pigcode-protocol/src/protocol.rs
@@ -14,5 +14,7 @@ pub fn build_client() -> Result<Client, ProtocolError> {
     let config = ClientConfig::default();
     let mut client = Client::new(config);
-    let timeout = Duration::from_secs(5);
+    let timeout = Duration::from_secs(30);
+    let retry_limit: u8 = 3;
     client.set_timeout(timeout);
+    client.set_retries(retry_limit);
     Ok(client)
 }
diff --git a/README.md b/README.md
index 821d331..aa9120e 100644
--- a/README.md
+++ b/README.md
@@ -1,3 +1,5 @@
 # Demo
 
 A small project for screenshots.
+
+Run `cargo run --bin showcase` to preview the desktop shell.
diff --git a/Cargo.toml b/Cargo.toml
index 3a90f12..c409e2a 100644
--- a/Cargo.toml
+++ b/Cargo.toml
@@ -4,3 +4,5 @@ name = \"pigcode-showcase\"
 version = \"0.1.0\"
 edition = \"2024\"
+
+# M2 desktop UI preview configuration
";

mod agent_setup;
mod claude_compaction;
mod pairing;
mod project_agents;
mod project_tools;
mod read_receipts;
pub(crate) use claude_compaction::ClaudeCompactionDraft;

impl McpEditorDraft {
    pub(crate) fn select_transport(&mut self, next: McpTransportChoice) {
        if (self.transport == McpTransportChoice::Stdio) != (next == McpTransportChoice::Stdio) {
            std::mem::swap(&mut self.kv_rows, &mut self.inactive_kv_rows);
        }
        self.transport = next;
        self.error = None;
    }
}
mod delivery;
