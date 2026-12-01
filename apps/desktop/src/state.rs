//! Desktop UI state machine backing the Pigcode Rune desktop shell.
//!
//! Bridges `pigcode_client::ClientStore`, M0 Gate 1 (`ComposerState`), and M0 Gate 2
//! (`TerminalViewState`) with the M2 desktop shell:
//! - Primary rail (Home + Settings at bottom, drag-resizable 48px <-> 176px)
//! - Mixed local/remote hosts & flat thread sidebar
//! - New-thread composer & active-thread transcript + approval card
//! - `anomalyco/opencode-rune`-inspired multi-tab workbench + bottom terminal drawer
//! - Settings pages (General, Appearance, Mobile, Remote Hosts, Agent) & `⌘K` command palette.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pigcode_client::ClientStore;
use pigcode_host::{HostConfig, HostRuntime};
use pigcode_protocol::methods::{PairingStartResult, PairingViewResult, RelayViewResult};
use pigcode_protocol::{
    DeviceSummary, HostEvent, HostId, HostSummary, PROTOCOL_VERSION, PermissionMode, ProjectId,
    ProjectSummary, ThreadId, ThreadStatus, ThreadSummary,
};
use rune::{Ime, PointerPress, TextEdit, Tx};
use rune_kit::diff::{DiffMode, DiffState, parse as parse_diff};

use crate::composer::ComposerState;
use crate::host_bridge::HostBridge;
use crate::terminal_view::TerminalViewState;
use crate::ui::theme::{AccentPreset, AppearanceConfig, HostDotColor, ThemeMode};
use crate::workspace_fs::{WorkspaceFilesState, diff_stats, load_workspace_git_diff};

pub const RAIL_COLLAPSED_W: f32 = 48.0;
pub const RAIL_EXPANDED_W: f32 = 176.0;
pub const RAIL_SNAP_THRESHOLD: f32 = 110.0;
pub const SIDEBAR_DEFAULT_W: f32 = 260.0;
pub const SIDEBAR_MIN_W: f32 = 190.0;
pub const SIDEBAR_MAX_W: f32 = 400.0;
pub const WORKBENCH_DEFAULT_W: f32 = 420.0;
pub const WORKBENCH_MIN_W: f32 = 280.0;
pub const WORKBENCH_MAX_W: f32 = 680.0;
pub const MAIN_MIN_W: f32 = 340.0;
pub const TERMINAL_DRAWER_DEFAULT_FRAC: f32 = 0.24;
pub const TERMINAL_DRAWER_MIN_FRAC: f32 = 0.14;
pub const TERMINAL_DRAWER_MAX_FRAC: f32 = 0.65;
pub const RECENTLY_CLOSED_LIMIT: usize = 30;

/// Which split divider is currently being dragged or hovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitterId {
    Sidebar,
    Workbench,
    Terminal,
}

/// Primary icon rail navigation (first phase: Home + bottom Settings only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrimaryNav {
    #[default]
    Home,
    Settings,
}

/// Active view inside Home (New Thread empty state, Schedules view, or Active Thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HomeView {
    NewThread,
    Schedules,
    Thread(String),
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
            Self::Daemon => "守护进程、中继与识别色",
        }
    }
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
    pub agent_name: String,
    pub status: ThreadStatus,
    pub pinned: bool,
    pub archived: bool,
    pub unread: bool,
    pub updated_rank: u32,
}

/// Dynamic tab types inside the right multi-tab workbench (referencing `anomalyco/opencode-rune`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkbenchTabKind {
    Files,
    Diff,
    FilePreview(String),
    Terminal(usize),
    Browser,
    Checkpoints,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkbenchTab {
    pub id: String,
    pub kind: WorkbenchTabKind,
    pub title: String,
    pub badge: Option<String>,
    pub closable: bool,
    pub preview: bool,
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
            Self::Baseline => "基线",
            Self::Final => "结束",
            Self::Manual => "手动",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CheckpointItem {
    pub id: String,
    pub phase: CheckpointPhase,
    pub label: Option<String>,
    pub created_at: String,
}

pub struct WorkbenchState {
    pub open: bool,
    pub maximized: bool,
    pub width: f32,
    pub rendered_width: f32,
    pub tabs: Vec<WorkbenchTab>,
    pub active_tab_id: Option<String>,
    pub recently_closed: Vec<WorkbenchTab>,
    pub add_menu_open: bool,
    pub files: WorkspaceFilesState,
    pub terminals: HashMap<usize, TerminalViewState>,
    pub diff_state: DiffState,
    pub diff_file_count: usize,
    pub diff_added: usize,
    pub diff_removed: usize,
    pub diff_is_live_git: bool,
    pub checkpoints: Vec<CheckpointItem>,
    pub confirming_checkpoint_id: Option<String>,
    pub next_terminal_seq: usize,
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

        let (patch_text, is_live_git) = if cfg!(test) {
            (SAMPLE_DIFF_PATCH.to_owned(), false)
        } else {
            match load_workspace_git_diff(&files.root) {
                Some(live) => (live, true),
                None => (SAMPLE_DIFF_PATCH.to_owned(), false),
            }
        };
        let (diff_file_count, diff_added, diff_removed) = diff_stats(&patch_text);
        let mut diff_state = DiffState::new(parse_diff(&patch_text));
        diff_state.set_mode(DiffMode::Unified);

        let diff_badge = (diff_file_count > 0).then(|| diff_file_count.to_string());

        Self {
            open: true,
            maximized: false,
            width: WORKBENCH_DEFAULT_W,
            rendered_width: WORKBENCH_DEFAULT_W,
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
            files,
            terminals: HashMap::new(),
            diff_state,
            diff_file_count,
            diff_added,
            diff_removed,
            diff_is_live_git: is_live_git,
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
        }
    }

    /// Lightweight clean workbench state for live Host startup (no eager disk/git I/O, no mock diffs).
    #[must_use]
    pub fn empty_live() -> Self {
        let mut diff_state = DiffState::new(parse_diff(""));
        diff_state.set_mode(DiffMode::Unified);
        Self {
            open: false,
            maximized: false,
            width: WORKBENCH_DEFAULT_W,
            rendered_width: WORKBENCH_DEFAULT_W,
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
                    badge: None,
                    closable: true,
                    preview: false,
                },
            ],
            active_tab_id: Some("tab:files".into()),
            recently_closed: Vec::new(),
            add_menu_open: false,
            files: WorkspaceFilesState::empty(),
            terminals: HashMap::new(),
            diff_state,
            diff_file_count: 0,
            diff_added: 0,
            diff_removed: 0,
            diff_is_live_git: true,
            checkpoints: Vec::new(),
            confirming_checkpoint_id: None,
            next_terminal_seq: 1,
        }
    }

    pub fn active_tab(&self) -> Option<&WorkbenchTab> {
        let id = self.active_tab_id.as_deref()?;
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn select_tab(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id) {
            if let WorkbenchTabKind::FilePreview(path) = &tab.kind {
                let p = path.clone();
                self.files.ensure_loaded(&p);
            }
            self.active_tab_id = Some(id.to_owned());
            self.open = true;
        }
    }

    pub fn promote_preview(&mut self, id: &str) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
            tab.preview = false;
        }
    }

    pub fn open_or_focus(&mut self, tab: WorkbenchTab) {
        self.open = true;
        if let WorkbenchTabKind::FilePreview(ref path) = tab.kind {
            self.files.ensure_loaded(path);
        }
        if let Some(existing) = self.tabs.iter().find(|t| t.id == tab.id) {
            self.active_tab_id = Some(existing.id.clone());
            return;
        }
        // Replace existing preview tab when opening a new preview file, matching opencode-rune.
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
        self.open_or_focus(WorkbenchTab {
            id: format!("tab:file:{path}"),
            kind: WorkbenchTabKind::FilePreview(path.to_owned()),
            title: file_name.to_owned(),
            badge: None,
            closable: true,
            preview: !pin,
        });
    }

    pub fn open_new_terminal_tab_with_pty(
        &mut self,
        light_theme: bool,
        cwd: Option<&Path>,
        wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> usize {
        let seq = self.next_terminal_seq;
        self.next_terminal_seq += 1;
        let mut term = TerminalViewState::default();
        term.set_light_theme(light_theme);
        if let Some(cb) = wake_cb {
            drop(term.attach_live_pty(cwd, cb));
        }
        self.terminals.insert(seq, term);
        let id = format!("tab:terminal:{seq}");
        self.open_or_focus(WorkbenchTab {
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
        self.recently_closed.push(removed);
        if self.recently_closed.len() > RECENTLY_CLOSED_LIMIT {
            self.recently_closed.remove(0);
        }
        if self.active_tab_id.as_deref() == Some(id) {
            let next_idx = idx.min(self.tabs.len().saturating_sub(1));
            self.active_tab_id = self.tabs.get(next_idx).map(|t| t.id.clone());
        }
    }

    pub fn reopen_last_closed_with_pty(
        &mut self,
        light_theme: bool,
        cwd: Option<&Path>,
        wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        if let Some(tab) = self.recently_closed.pop() {
            if let WorkbenchTabKind::Terminal(seq) = tab.kind {
                let mut term = TerminalViewState::default();
                term.set_light_theme(light_theme);
                if let Some(cb) = wake_cb {
                    drop(term.attach_live_pty(cwd, cb));
                }
                self.terminals.insert(seq, term);
            }
            self.open_or_focus(tab);
        }
    }

    pub fn apply_patch_text(&mut self, patch_text: &str, is_live_git: bool) {
        let mode = self.diff_state.mode();
        let (files, added, removed) = diff_stats(patch_text);
        let mut next = DiffState::new(parse_diff(patch_text));
        next.set_mode(mode);
        self.diff_state = next;
        self.diff_file_count = files;
        self.diff_added = added;
        self.diff_removed = removed;
        self.diff_is_live_git = is_live_git;
        if let Some(diff_tab) = self
            .tabs
            .iter_mut()
            .find(|t| matches!(t.kind, WorkbenchTabKind::Diff))
        {
            diff_tab.badge = (files > 0).then(|| files.to_string());
        }
    }

    pub fn refresh_diff(&mut self) {
        let (patch_text, is_live_git) = match load_workspace_git_diff(&self.files.root) {
            Some(live) => (live, true),
            None => (String::new(), true),
        };
        self.apply_patch_text(&patch_text, is_live_git);
    }

    /// Switches the workbench root directory and clears stale file-preview tabs + diff without
    /// spawning synchronous `git` processes on the UI thread. Returns `true` if root changed.
    pub fn switch_workspace_root_deferred_diff(&mut self, root: PathBuf) -> bool {
        if self.files.root == root {
            return false;
        }
        let explorer_open = self.files.explorer_open;
        let markdown_preview = self.files.markdown_preview;
        let mut next_files = WorkspaceFilesState::from_root(root);
        next_files.explorer_open = explorer_open;
        next_files.markdown_preview = markdown_preview;
        self.files = next_files;
        // Close stale file-preview tabs belonging to the previous workspace root.
        self.tabs
            .retain(|t| !matches!(t.kind, WorkbenchTabKind::FilePreview(_)));
        if let Some(active) = self.active_tab_id.as_deref()
            && !self.tabs.iter().any(|t| t.id == active)
        {
            self.active_tab_id = self.tabs.first().map(|t| t.id.clone());
        }
        self.apply_patch_text("", true);
        true
    }

    /// Clears showcase mock diffs, preview tabs, and checkpoints when attaching a live Host.
    pub fn clear_for_live_boot(&mut self) {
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

/// Agent configuration item inside Settings -> Agent.
#[derive(Debug, Clone)]
pub struct AgentModelItem {
    pub id: String,
    pub display_name: String,
    pub is_default: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct AgentConfigItem {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub installed: bool,
    pub enabled: bool,
    pub install_hint: Option<String>,
    pub binary_path: String,
    pub config_dir: String,
    pub default_model_id: Option<String>,
    pub models: Vec<AgentModelItem>,
}

/// Active host-side pairing invitation started via `pairing.start`.
#[derive(Debug, Clone)]
pub struct ActivePairingState {
    pub started: PairingStartResult,
    pub view: Option<PairingViewResult>,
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

pub struct SettingsState {
    pub section: SettingsSection,
    pub search_edit: TextEdit,
    pub active_host_id: String,
    pub selected_agent_idx: usize,
    pub agents: Vec<AgentConfigItem>,
    pub new_model_edit: TextEdit,
    pub agent_binary_edit: TextEdit,
    pub agent_api_key_edit: TextEdit,
    pub add_agent_menu_open: bool,
    pub host_name_edit: TextEdit,
    pub relay_url_edit: TextEdit,
    pub relay_token_edit: TextEdit,
    pub relay_view: Option<RelayViewResult>,
    pub remote_host_dialog: Option<RemoteHostDialog>,
    pub remote_pair_input: TextEdit,
    pub remote_pair_name_input: TextEdit,
    pub remote_pair_allow_loopback: bool,
    pub remote_pairing_banner: Option<RemotePairingBanner>,
    pub default_host_menu_open: bool,
    pub share_editing_name: bool,
    pub active_pairing: Option<ActivePairingState>,
    pub confirm_code_edit: TextEdit,
    pub devices: Vec<DeviceSummary>,
    pub restore_last_thread: bool,
    pub default_permission_mode: PermissionMode,
    pub relay_enabled: bool,
    pub pairing_role_mobile: bool,
    pub appearance_advanced_open: bool,
    pub appearance_editing_dark: bool,
    pub appearance_open_menu: Option<AppearanceMenuKind>,
    pub appearance_accent_hex_edit: TextEdit,
    pub appearance_bg_hex_edit: TextEdit,
    pub appearance_fg_hex_edit: TextEdit,
    pub appearance_ui_size_edit: TextEdit,
    pub appearance_content_size_edit: TextEdit,
    pub appearance_code_size_edit: TextEdit,
}

impl SettingsState {
    fn sample() -> Self {
        Self {
            section: SettingsSection::Agents,
            search_edit: TextEdit::new(""),
            active_host_id: "host_local".into(),
            selected_agent_idx: 0,
            agents: vec![
                AgentConfigItem {
                    id: "claude".into(),
                    agent_id: "claude".into(),
                    name: "Claude Code".into(),
                    installed: false,
                    enabled: false,
                    install_hint: Some("先安装 Claude Code，再运行 claude auth login 登录".into()),
                    binary_path: "claude".into(),
                    config_dir: "~/.claude".into(),
                    default_model_id: Some("Default".into()),
                    models: vec![
                        AgentModelItem {
                            id: "Default".into(),
                            display_name: "Default".into(),
                            is_default: true,
                            enabled: true,
                        },
                        AgentModelItem {
                            id: "Opus".into(),
                            display_name: "Opus".into(),
                            is_default: false,
                            enabled: true,
                        },
                        AgentModelItem {
                            id: "Sonnet".into(),
                            display_name: "Sonnet".into(),
                            is_default: false,
                            enabled: true,
                        },
                        AgentModelItem {
                            id: "Haiku".into(),
                            display_name: "Haiku".into(),
                            is_default: false,
                            enabled: true,
                        },
                    ],
                },
                AgentConfigItem {
                    id: "codex".into(),
                    agent_id: "acp".into(),
                    name: "Codex".into(),
                    installed: true,
                    enabled: true,
                    install_hint: None,
                    binary_path: "codex-acp".into(),
                    config_dir: "~/.codex".into(),
                    default_model_id: Some("gpt-5.3-codex".into()),
                    models: vec![
                        AgentModelItem {
                            id: "gpt-5.3-codex".into(),
                            display_name: "gpt-5.3-codex".into(),
                            is_default: true,
                            enabled: true,
                        },
                        AgentModelItem {
                            id: "o4-mini".into(),
                            display_name: "o4-mini".into(),
                            is_default: false,
                            enabled: true,
                        },
                    ],
                },
                AgentConfigItem {
                    id: "antigravity".into(),
                    agent_id: "acp".into(),
                    name: "Antigravity".into(),
                    installed: true,
                    enabled: true,
                    install_hint: None,
                    binary_path: "agy".into(),
                    config_dir: "~/.gemini/antigravity".into(),
                    default_model_id: Some("Default".into()),
                    models: vec![AgentModelItem {
                        id: "Default".into(),
                        display_name: "Default".into(),
                        is_default: true,
                        enabled: true,
                    }],
                },
                AgentConfigItem {
                    id: "fake".into(),
                    agent_id: "acp".into(),
                    name: "Fake Agent".into(),
                    installed: true,
                    enabled: false,
                    install_hint: None,
                    binary_path: "fake-agent".into(),
                    config_dir: "~/.pigcode/fake".into(),
                    default_model_id: Some("Fake Sage".into()),
                    models: vec![AgentModelItem {
                        id: "Fake Sage".into(),
                        display_name: "Fake Sage".into(),
                        is_default: true,
                        enabled: true,
                    }],
                },
            ],
            new_model_edit: TextEdit::new(""),
            agent_binary_edit: TextEdit::new(""),
            agent_api_key_edit: TextEdit::new(""),
            add_agent_menu_open: false,
            host_name_edit: TextEdit::new("MacBook Pro"),
            relay_url_edit: TextEdit::new(""),
            relay_token_edit: TextEdit::new(""),
            relay_view: None,
            remote_host_dialog: None,
            remote_pair_input: TextEdit::new(""),
            remote_pair_name_input: TextEdit::new(""),
            remote_pair_allow_loopback: false,
            remote_pairing_banner: None,
            default_host_menu_open: false,
            share_editing_name: false,
            active_pairing: None,
            confirm_code_edit: TextEdit::new(""),
            devices: Vec::new(),
            restore_last_thread: true,
            default_permission_mode: PermissionMode::FullAccess,
            relay_enabled: true,
            pairing_role_mobile: true,
            appearance_advanced_open: false,
            appearance_editing_dark: false,
            appearance_open_menu: None,
            appearance_accent_hex_edit: TextEdit::new("#262626"),
            appearance_bg_hex_edit: TextEdit::new("#FFFFFF"),
            appearance_fg_hex_edit: TextEdit::new("#202020"),
            appearance_ui_size_edit: TextEdit::new("13"),
            appearance_content_size_edit: TextEdit::new("15"),
            appearance_code_size_edit: TextEdit::new("12"),
        }
    }
}

/// Complete desktop application state.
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
    // Appearance & window chrome
    pub theme_mode: ThemeMode,
    pub accent: AccentPreset,
    pub frosted_chrome: bool,
    pub appearance: AppearanceConfig,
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
    pub main_col_height: f32,
    // Secondary sidebar arrangement, expand state, and context menus
    pub projects: Vec<ProjectUiItem>,
    pub expanded_projects: HashSet<String>,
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
    pub selected_agent_label: String,
    pub project_picker_open: bool,
    pub host_picker_open: bool,
    pub workdir_picker_open: bool,
    pub branch_picker_open: bool,
    pub agent_picker_open: bool,
    pub branch_search_edit: TextEdit,
    pub new_branch_edit: TextEdit,
    pub new_worktree_edit: TextEdit,
    pub process_expanded: bool,
    pub expanded_tool_ids: HashSet<String>,
    pub approval_decision: ApprovalDecision,
    pub question_draft_selected: HashMap<String, Vec<String>>,
    pub question_draft_custom: HashMap<String, TextEdit>,
    pub active_thread_tab: String,
    pub thread_details_open: bool,
    pub pending_restore_thread_id: Option<String>,
    pub restored_initial_thread: bool,
    pub pairing_poll_counter: u32,
    // Workbench + bottom terminal drawer
    pub workbench: WorkbenchState,
    pub terminal_drawer_open: bool,
    pub terminal_drawer_frac: f32,
    pub pty_status: String,
    pub wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    // Settings, command palette & Windows app menu
    pub settings: SettingsState,
    pub palette: CommandPaletteState,
    pub app_menu: AppMenuState,
    pub toast_message: Option<String>,
    pub toast_expires_at: Option<Instant>,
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
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        let proj_relay = ProjectSummary {
            id: ProjectId("proj_relay".into()),
            name: "pigcode-relay".into(),
            root_path: Some("/srv/pigcode/relay".into()),
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        let proj_homelab = ProjectSummary {
            id: ProjectId("proj_homelab".into()),
            name: "homelab-ops".into(),
            root_path: Some("/volume1/homelab-ops".into()),
            created_at: "2026-12-01T00:00:00Z".into(),
            archived_at: None,
        };
        for p in [&proj_pigcode, &proj_relay, &proj_homelab] {
            store.apply_event(HostEvent::ProjectChanged {
                project: p.clone(),
                removed: false,
            });
        }

        let threads = vec![
            ThreadDisplay {
                id: "th_showcase".into(),
                project_id: proj_pigcode.id.0.clone(),
                host_id: local_summary.id.0.clone(),
                title: "showcase".into(),
                subtitle: "检查 README 是否需要更新".into(),
                time_label: "刚刚".into(),
                agent_name: "Claude Code".into(),
                status: ThreadStatus::Running,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 5,
            },
            ThreadDisplay {
                id: "th_approve".into(),
                project_id: proj_pigcode.id.0.clone(),
                host_id: local_summary.id.0.clone(),
                title: "approve".into(),
                subtitle: "审批流与会话权限检查".into(),
                time_label: "刚刚".into(),
                agent_name: "Claude Code".into(),
                status: ThreadStatus::Idle,
                pinned: false,
                archived: false,
                unread: false,
                updated_rank: 4,
            },
            ThreadDisplay {
                id: "th_ws_slow".into(),
                project_id: proj_relay.id.0.clone(),
                host_id: remote_linux_id.0.clone(),
                title: "WS 慢消费者隔离".into(),
                subtitle: "为中继会话背压增加有界队列".into(),
                time_label: "10:42".into(),
                agent_name: "Codex".into(),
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
                agent_name: "Codex".into(),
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
                agent_name: "Claude Code".into(),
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
            },
            ProjectUiItem {
                id: proj_relay.id.0.clone(),
                name: proj_relay.name.clone(),
                host_id: remote_linux_id.0.clone(),
                root_path: proj_relay.root_path.clone(),
            },
            ProjectUiItem {
                id: proj_homelab.id.0.clone(),
                name: proj_homelab.name.clone(),
                host_id: remote_nas_id.0.clone(),
                root_path: proj_homelab.root_path.clone(),
            },
        ];
        let expanded_projects: HashSet<String> = projects.iter().map(|p| p.id.clone()).collect();

        for th in &threads {
            store.apply_event(HostEvent::ThreadChanged {
                thread: ThreadSummary {
                    id: ThreadId(th.id.clone()),
                    host_id: HostId(th.host_id.clone()),
                    project_id: ProjectId(th.project_id.clone()),
                    title: th.title.clone(),
                    status: th.status,
                    pinned: false,
                    archived: false,
                    unread: false,
                    read_seq: 0,
                    latest_seq: 1,
                    default_agent_id: "claude".into(),
                    default_instance_id: None,
                    last_agent_id: None,
                    last_model_id: None,
                    permission_mode: PermissionMode::FullAccess,
                    plan_mode: false,
                    last_run_id: None,
                    worktree_id: None,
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

        let workbench = WorkbenchState::sample();
        let mut initial_term = TerminalViewState::default();
        initial_term.cwd_name = workbench.files.root_name.clone();

        Self {
            store,
            live_mode: false,
            host_bridge: None,
            local_host_id: None,
            local_lan_addr: None,
            local_profile_dir: None,
            local_host_error: None,
            host_colors: HashMap::new(),
            composer: ComposerState::default(),
            bottom_terminals: vec![BottomTerminalTab {
                seq: 1,
                terminal: initial_term,
            }],
            active_bottom_terminal_seq: Some(1),
            next_bottom_terminal_seq: 2,
            theme_mode: ThemeMode::Light,
            accent: AccentPreset::Graphite,
            frosted_chrome: true,
            appearance: AppearanceConfig::default(),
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
            main_col_height: 814.0,
            projects,
            expanded_projects,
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
            selected_model_id: None,
            selected_permission_mode: PermissionMode::FullAccess,
            selected_plan_mode: false,
            selected_agent_label: "Fake Sage".into(),
            project_picker_open: false,
            host_picker_open: false,
            workdir_picker_open: false,
            branch_picker_open: false,
            agent_picker_open: false,
            branch_search_edit: TextEdit::new(""),
            new_branch_edit: TextEdit::new(""),
            new_worktree_edit: TextEdit::new(""),
            process_expanded: true,
            expanded_tool_ids: HashSet::new(),
            approval_decision: ApprovalDecision::Pending,
            question_draft_selected: HashMap::new(),
            question_draft_custom: HashMap::new(),
            active_thread_tab: "main".into(),
            thread_details_open: false,
            pending_restore_thread_id: None,
            restored_initial_thread: false,
            pairing_poll_counter: 0,
            workbench,
            terminal_drawer_open: true,
            terminal_drawer_frac: TERMINAL_DRAWER_DEFAULT_FRAC,
            pty_status: "Headless 确定性仿真器".into(),
            wake_cb: None,
            settings,
            palette: CommandPaletteState::default(),
            app_menu: AppMenuState::default(),
            toast_message: None,
            toast_expires_at: None,
        }
    }
}

impl DesktopState {
    /// Fast, zero-disk-I/O initial state for live production launches (avoids scanning the
    /// sample workspace or running `git diff` synchronously before the first frame paints).
    #[must_use]
    pub fn new_live() -> Self {
        let mut settings = SettingsState::sample();
        settings.agents.clear();
        settings.devices.clear();
        settings.active_host_id = "local".into();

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
            composer: ComposerState::default(),
            bottom_terminals: vec![BottomTerminalTab {
                seq: 1,
                terminal: initial_term,
            }],
            active_bottom_terminal_seq: Some(1),
            next_bottom_terminal_seq: 2,
            theme_mode: ThemeMode::Light,
            accent: AccentPreset::Graphite,
            frosted_chrome: true,
            appearance: AppearanceConfig::default(),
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
            main_col_height: 814.0,
            projects: Vec::new(),
            expanded_projects: HashSet::new(),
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
            selected_agent_label: "Agent".into(),
            project_picker_open: false,
            host_picker_open: false,
            workdir_picker_open: false,
            branch_picker_open: false,
            agent_picker_open: false,
            branch_search_edit: TextEdit::new(""),
            new_branch_edit: TextEdit::new(""),
            new_worktree_edit: TextEdit::new(""),
            process_expanded: false,
            expanded_tool_ids: HashSet::new(),
            approval_decision: ApprovalDecision::Pending,
            question_draft_selected: HashMap::new(),
            question_draft_custom: HashMap::new(),
            active_thread_tab: "main".into(),
            thread_details_open: false,
            pending_restore_thread_id: None,
            restored_initial_thread: false,
            pairing_poll_counter: 0,
            workbench: WorkbenchState::empty_live(),
            terminal_drawer_open: false,
            terminal_drawer_frac: TERMINAL_DRAWER_DEFAULT_FRAC,
            pty_status: "正在启动本机 PTY…".into(),
            wake_cb: None,
            settings,
            palette: CommandPaletteState::default(),
            app_menu: AppMenuState::default(),
            toast_message: None,
            toast_expires_at: None,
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

    /// Clamps sidebar width while guaranteeing the center pane keeps at least `MAIN_MIN_W`.
    pub fn set_sidebar_width(&mut self, width: f32) {
        let right_used = if self.nav == PrimaryNav::Home && self.workbench.open {
            self.workbench.width
        } else {
            0.0
        };
        let avail_max =
            (self.content_width - right_used - MAIN_MIN_W).clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W);
        self.sidebar_width = width.clamp(SIDEBAR_MIN_W, avail_max);
    }

    /// Clamps right workbench width while guaranteeing the center pane keeps at least `MAIN_MIN_W`.
    pub fn set_workbench_width(&mut self, width: f32) {
        let left_used = if self.sidebar_open {
            self.sidebar_width
        } else {
            0.0
        };
        let avail_max =
            (self.content_width - left_used - MAIN_MIN_W).clamp(WORKBENCH_MIN_W, WORKBENCH_MAX_W);
        self.workbench.width = width.clamp(WORKBENCH_MIN_W, avail_max);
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
            HomeView::NewThread | HomeView::Schedules => None,
        }
    }

    pub fn project_by_id(&self, project_id: &str) -> Option<&ProjectUiItem> {
        self.projects.iter().find(|p| p.id == project_id)
    }

    pub fn open_new_thread(&mut self, tx: &mut Tx) {
        self.nav = PrimaryNav::Home;
        self.home_view = HomeView::NewThread;
        self.thread_details_open = false;
        self.project_picker_open = false;
        self.host_picker_open = false;
        self.workdir_picker_open = false;
        self.branch_picker_open = false;
        self.agent_picker_open = false;
        self.unfocus_all_terminals();
        self.composer.edit.focused = true;
        tx.focus_when_shown("composer_input", false);
    }

    pub fn open_new_thread_for_project(&mut self, project_id: &str, tx: &mut Tx) {
        self.select_project(project_id);
        self.open_new_thread(tx);
    }

    pub fn open_schedules(&mut self) {
        self.nav = PrimaryNav::Home;
        self.home_view = HomeView::Schedules;
        self.thread_details_open = false;
        self.unfocus_all_terminals();
    }

    pub fn open_thread(&mut self, thread_id: &str) {
        self.nav = PrimaryNav::Home;
        self.home_view = HomeView::Thread(thread_id.to_owned());
        self.active_thread_tab = "main".into();
        self.thread_details_open = false;
        self.project_picker_open = false;
        self.host_picker_open = false;
        self.workdir_picker_open = false;
        self.branch_picker_open = false;
        self.agent_picker_open = false;
        self.question_draft_selected.clear();
        self.question_draft_custom.clear();
        if let Some(th) = self.threads.iter_mut().find(|t| t.id == thread_id) {
            th.unread = false;
        }
        self.on_thread_opened_live(thread_id);
    }

    pub fn toggle_project_expanded(&mut self, project_id: &str) {
        if self.expanded_projects.contains(project_id) {
            self.expanded_projects.remove(project_id);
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
        self.nav = PrimaryNav::Settings;
        self.settings.section = section;
        self.rail_hovered = None;
        self.sidebar_menu_open = false;
        self.sidebar_context_menu = None;
    }

    pub fn open_command_palette(&mut self, tx: &mut Tx) {
        self.palette.open = true;
        self.palette.selected = 0;
        self.palette.query.focused = true;
        self.composer.edit.focused = false;
        self.unfocus_all_terminals();
        tx.focus_when_shown("palette_search_input", false);
    }

    pub fn close_command_palette(&mut self) {
        self.palette.open = false;
        self.palette.query.focused = false;
    }

    // ---- Bottom terminal drawer multi-tab operations (matching legacy `terminal-drawer.tsx`) ----

    #[cfg(test)]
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

    pub fn open_new_bottom_terminal(&mut self) -> usize {
        let seq = self.next_bottom_terminal_seq;
        self.next_bottom_terminal_seq += 1;
        let light = self.theme_mode != ThemeMode::Dark;
        let cwd = self.workbench.files.root.clone();
        let mut term = TerminalViewState::default();
        term.set_light_theme(light);
        term.cwd_name = self.workbench.files.root_name.clone();
        if let Some(cb) = self.wake_cb.clone() {
            drop(term.attach_live_pty(Some(&cwd), cb));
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
        self.terminal_drawer_open = !self.terminal_drawer_open;
        if self.terminal_drawer_open && self.bottom_terminals.is_empty() {
            let _ = self.open_new_bottom_terminal();
        }
    }

    pub fn toggle_workbench(&mut self) {
        self.workbench.open = !self.workbench.open;
        if !self.workbench.open {
            self.workbench.maximized = false;
        } else if self.workbench.tabs.is_empty() {
            self.reopen_last_closed_workbench_tab();
        }
    }

    pub fn toggle_workbench_maximize(&mut self) {
        if self.workbench.open {
            self.workbench.maximized = !self.workbench.maximized;
        }
    }

    pub fn open_new_workbench_terminal(&mut self) -> usize {
        let light = self.theme_mode != ThemeMode::Dark;
        let cwd = self.workbench.files.root.clone();
        let wake = self.wake_cb.clone();
        self.workbench
            .open_new_terminal_tab_with_pty(light, Some(&cwd), wake)
    }

    pub fn reopen_last_closed_workbench_tab(&mut self) {
        let light = self.theme_mode != ThemeMode::Dark;
        let cwd = self.workbench.files.root.clone();
        let wake = self.wake_cb.clone();
        self.workbench
            .reopen_last_closed_with_pty(light, Some(&cwd), wake);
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
        self.unfocus_all_terminals();
        self.terminal_drawer_open = true;
        if self.bottom_terminals.is_empty() {
            let _ = self.open_new_bottom_terminal();
        }
        if let Some(term) = self.active_bottom_terminal_mut() {
            term.focused = true;
        }
        tx.focus("terminal_surface", false);
    }

    pub fn focus_workbench_terminal(&mut self, seq: usize, tx: &mut Tx) {
        self.composer.edit.focused = false;
        self.palette.query.focused = false;
        self.unfocus_all_terminals();
        if let Some(term) = self.workbench.terminals.get_mut(&seq) {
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
        changed
    }

    pub fn on_ime(&mut self, ime: &Ime, _tx: &mut Tx) -> bool {
        if let Some(term) = self.active_bottom_terminal_mut()
            && term.handle_ime(ime)
        {
            return true;
        }
        for term in self.workbench.terminals.values_mut() {
            if term.handle_ime(ime) {
                return true;
            }
        }
        false
    }

    pub fn submit_composer(&mut self) {
        if self.live_mode {
            self.submit_composer_live();
            return;
        }
        let had_content = !self.composer.edit.text.trim().is_empty()
            || self.composer.edit.pills().next().is_some();
        self.composer.submit();
        if had_content && matches!(self.home_view, HomeView::NewThread) {
            self.home_view = HomeView::Thread("th_showcase".into());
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
        tx.set_color_scheme(mode.color_scheme());
        self.persist_ui_prefs();
    }

    pub fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast_message = Some(msg.into());
        self.toast_expires_at = Some(Instant::now() + Duration::from_secs(3));
    }

    pub fn expire_toast_if_needed(&mut self) -> bool {
        if let Some(deadline) = self.toast_expires_at
            && Instant::now() >= deadline
        {
            self.toast_message = None;
            self.toast_expires_at = None;
            return true;
        }
        false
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
