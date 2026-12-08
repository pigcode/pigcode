//! Canonical Computer Use domain types shared across OS backends, batch execution, and MCP tools.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::geometry::RectI32;
use crate::policy::AppIdentity;

/// Execution isolation tier supported on the host OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTier {
    /// Controls apps on the active user desktop with allowlist, privacy redaction, and kill-switch.
    DirectHost,
    /// Isolated headless compositor (Linux `smithay`/`wlroots`/`Xvfb`), zero cursor/focus conflict.
    HeadlessCompositor,
    /// Container or native VM sandbox (Apple `Virtualization.framework`, Windows Sandbox/WSL2, Docker).
    IsolatedSandbox,
}

/// Mouse button for pointer actions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// Four-way scroll direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

/// How [`ComputerAction::AxSelectText`] positions the selection inside an editable control.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextSelectionType {
    #[default]
    Text,
    CursorBefore,
    CursorAfter,
}

/// Clipboard payload encoding for [`ComputerAction::Paste`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PasteFormat {
    #[default]
    Text,
    #[serde(alias = "md")]
    Markdown,
    Html,
}

/// Optional post-batch Accessibility state returned inside the same tool call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReturnStateMode {
    #[default]
    None,
    Compact,
    Full,
}

/// Resolves an unambiguous `(start_utf16, length_utf16)` range in `haystack` for semantic text
/// selection (`prefix` + `text` + `suffix`), failing closed on 0 or >1 matches.
pub fn resolve_text_selection_range(
    haystack: &str,
    text: &str,
    prefix: Option<&str>,
    suffix: Option<&str>,
    selection_type: TextSelectionType,
) -> Result<(usize, usize), String> {
    if text.is_empty() {
        return Err("select_text 的 `text` 不能为空".to_owned());
    }
    let pre = prefix.unwrap_or("");
    let suf = suffix.unwrap_or("");
    let needle = format!("{pre}{text}{suf}");
    let mut matches = Vec::new();
    let mut offset = 0usize;
    while offset <= haystack.len() {
        let Some(pos) = haystack[offset..].find(&needle) else {
            break;
        };
        let abs = offset + pos;
        matches.push(abs + pre.len());
        if matches.len() > 1 {
            return Err(format!(
                "文本 `{text}` 在控件中出现多次，请提供 `prefix` 或 `suffix` 消歧"
            ));
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        offset = abs + step;
    }
    let Some(byte_start) = matches.first().copied() else {
        return Err(format!("控件文本中未找到目标片段 `{text}`"));
    };
    let byte_end = byte_start + text.len();
    let start_utf16 = haystack[..byte_start].encode_utf16().count();
    let len_utf16 = haystack[byte_start..byte_end].encode_utf16().count();
    let range = match selection_type {
        TextSelectionType::Text => (start_utf16, len_utf16),
        TextSelectionType::CursorBefore => (start_utf16, 0),
        TextSelectionType::CursorAfter => (start_utf16 + len_utf16, 0),
    };
    Ok(range)
}

/// Normalized action set covering Anthropic/OpenAI/Gemini GA primitives plus hybrid AX actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ComputerAction {
    Screenshot {
        #[serde(default, alias = "windowId", skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
    },
    DisplayScreenshot {
        #[serde(alias = "displayId")]
        display_id: String,
    },
    /// Click a pixel in the encoded image returned by a scoped screenshot.
    ClickImage {
        #[serde(
            default,
            alias = "screenshotId",
            skip_serializing_if = "Option::is_none"
        )]
        screenshot_id: Option<String>,
        coordinate: [u32; 2],
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "default_click_count")]
        clicks: u8,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    /// Native full-resolution crop in VLM screenshot space `[x0, y0, x1, y1]`.
    Zoom {
        region: [u32; 4],
    },
    ListWindows,
    AxSnapshot {
        #[serde(default, alias = "windowId", skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default = "default_ax_max_depth", alias = "maxDepth")]
        max_depth: u8,
        #[serde(default, alias = "disableDiffing")]
        disable_diffing: bool,
    },
    /// Cursor-free semantic press via OS Accessibility (`AXPress` / `InvokePattern` / AT-SPI `DoAction`).
    AxPress {
        #[serde(alias = "elementId")]
        element_id: String,
    },
    /// Invokes any OS-advertised semantic Accessibility action (e.g. `AXShowMenu`, `AXIncrement`, `Expand`).
    AxPerformAction {
        #[serde(alias = "elementId")]
        element_id: String,
        #[serde(alias = "axAction", alias = "actionName")]
        ax_action: String,
    },
    /// Cursor-free semantic text write via OS Accessibility (`AXSetValue` / `ValuePattern::SetValue`).
    AxSetValue {
        #[serde(alias = "elementId")]
        element_id: String,
        #[serde(alias = "text")]
        value: String,
    },
    /// Selects a disambiguated text span or positions the caret inside an editable Accessibility control.
    AxSelectText {
        #[serde(alias = "elementId")]
        element_id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        suffix: Option<String>,
        #[serde(default, alias = "selectionType")]
        selection_type: TextSelectionType,
    },
    AxSetChecked {
        #[serde(alias = "elementId")]
        element_id: String,
        checked: bool,
    },
    AxSetExpanded {
        #[serde(alias = "elementId")]
        element_id: String,
        expanded: bool,
    },
    MoveWindow {
        x: i32,
        y: i32,
    },
    ResizeWindow {
        width: u32,
        height: u32,
    },
    CursorPosition,
    MouseMove {
        coordinate: [i32; 2],
    },
    Click {
        #[serde(default)]
        button: MouseButton,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[i32; 2]>,
        #[serde(default = "default_click_count")]
        clicks: u8,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    MouseDown {
        #[serde(default)]
        button: MouseButton,
    },
    MouseUp {
        #[serde(default)]
        button: MouseButton,
    },
    Drag {
        start: [i32; 2],
        end: [i32; 2],
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Scroll {
        #[serde(alias = "scrollDirection", alias = "scroll_direction")]
        direction: ScrollDirection,
        #[serde(
            default = "default_scroll_amount",
            alias = "scrollAmount",
            alias = "scroll_amount"
        )]
        amount: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[i32; 2]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Type {
        #[serde(alias = "value")]
        text: String,
    },
    /// Pastes plain text, Markdown, or HTML into the target window while saving and restoring the user's clipboard.
    Paste {
        #[serde(alias = "value")]
        text: String,
        #[serde(default)]
        format: PasteFormat,
    },
    Key {
        /// Key or chord (e.g. `"Return"`, `"ctrl+s"`, `"cmd+shift+p"`).
        #[serde(alias = "key", alias = "text")]
        combo: String,
        #[serde(default = "default_key_repeat")]
        repeat: u8,
    },
    HoldKey {
        #[serde(alias = "key", alias = "text")]
        combo: String,
        #[serde(alias = "durationMs", alias = "ms")]
        duration_ms: u64,
    },
    /// Launches or activates a desktop application by name, macOS bundle ID, or Windows AUMID.
    OpenApp {
        app: String,
    },
    /// Focuses an existing desktop application window by name, title substring, or bundle/AUMID.
    FocusApp {
        app: String,
    },
    Wait {
        #[serde(alias = "durationMs", alias = "ms")]
        duration_ms: u64,
    },
}

const fn default_ax_max_depth() -> u8 {
    12
}

const fn default_click_count() -> u8 {
    1
}

const fn default_scroll_amount() -> i32 {
    3
}

const fn default_key_repeat() -> u8 {
    1
}

impl ComputerAction {
    /// Short snake_case kind name for logging, audit entries, and approval summaries.
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Screenshot { .. } | Self::DisplayScreenshot { .. } => "screenshot",
            Self::ClickImage { .. } => "click_image",
            Self::Zoom { .. } => "zoom",
            Self::ListWindows => "list_windows",
            Self::AxSnapshot { .. } => "ax_snapshot",
            Self::AxPress { .. } => "ax_press",
            Self::AxPerformAction { .. } => "ax_perform_action",
            Self::AxSetValue { .. } => "ax_set_value",
            Self::AxSelectText { .. } => "ax_select_text",
            Self::AxSetChecked { .. } => "ax_set_checked",
            Self::AxSetExpanded { .. } => "ax_set_expanded",
            Self::MoveWindow { .. } => "move_window",
            Self::ResizeWindow { .. } => "resize_window",
            Self::CursorPosition => "cursor_position",
            Self::MouseMove { .. } => "mouse_move",
            Self::Click { .. } => "click",
            Self::MouseDown { .. } => "mouse_down",
            Self::MouseUp { .. } => "mouse_up",
            Self::Drag { .. } => "drag",
            Self::Scroll { .. } => "scroll",
            Self::Type { .. } => "type",
            Self::Paste { .. } => "paste",
            Self::Key { .. } => "key",
            Self::HoldKey { .. } => "hold_key",
            Self::OpenApp { .. } => "open_app",
            Self::FocusApp { .. } => "focus_app",
            Self::Wait { .. } => "wait",
        }
    }

    /// True if this action is purely observational and mutates no UI state.
    #[must_use]
    pub const fn is_read_only(&self) -> bool {
        matches!(
            self,
            Self::Screenshot { .. }
                | Self::DisplayScreenshot { .. }
                | Self::Zoom { .. }
                | Self::ListWindows
                | Self::AxSnapshot { .. }
                | Self::CursorPosition
                | Self::Wait { .. }
        )
    }

    #[must_use]
    pub fn element_id(&self) -> Option<&str> {
        match self {
            Self::AxPress { element_id }
            | Self::AxPerformAction { element_id, .. }
            | Self::AxSetValue { element_id, .. }
            | Self::AxSelectText { element_id, .. }
            | Self::AxSetChecked { element_id, .. }
            | Self::AxSetExpanded { element_id, .. } => Some(element_id),
            _ => None,
        }
    }

    #[must_use]
    pub fn matches_window_bounds(&self, bounds: RectI32) -> bool {
        match self {
            Self::MoveWindow { x, y } => (*x, *y) == (bounds.x, bounds.y),
            Self::ResizeWindow { width, height } => {
                (*width, *height) == (bounds.width, bounds.height)
            }
            _ => false,
        }
    }

    /// Returns the explicit coordinate targeted by this action, if any.
    #[must_use]
    pub const fn target_coordinate(&self) -> Option<[i32; 2]> {
        match self {
            Self::MouseMove { coordinate } => Some(*coordinate),
            Self::Click { coordinate, .. } | Self::Scroll { coordinate, .. } => *coordinate,
            Self::Drag { start, .. } => Some(*start),
            _ => None,
        }
    }

    #[must_use]
    pub const fn uses_cursor_position(&self) -> bool {
        matches!(
            self,
            Self::Click {
                coordinate: None,
                ..
            } | Self::Scroll {
                coordinate: None,
                ..
            } | Self::MouseDown { .. }
                | Self::MouseUp { .. }
        )
    }
}

/// Top-level window descriptor returned by OS backends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WindowInfo {
    pub window_id: String,
    pub pid: u32,
    pub title: String,
    pub app_name: String,
    pub identity: AppIdentity,
    pub bounds: RectI32,
    pub is_focused: bool,
    pub is_minimized: bool,
    /// True if this window belongs to a password manager, OS security prompt, or Pigcode itself.
    #[serde(default)]
    pub is_sensitive_excluded: bool,
    /// Optional OS accessibility subrole (e.g. `AXStandardWindow`, `AXDialog`); absent on leftover CG surfaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subrole: Option<String>,
    /// Bounded content preview sampled from untitled windows to aid disambiguation (never an identifier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    /// True when this window is the application's AX main window.
    #[serde(default)]
    pub is_main: bool,
    /// True when the OS compositor reports this window as onscreen/operable (false for closed ghost surfaces).
    #[serde(default = "default_true")]
    pub onscreen: bool,
}

const fn default_true() -> bool {
    true
}

impl WindowInfo {
    #[must_use]
    pub fn same_window(&self, other: &Self) -> bool {
        self.window_id == other.window_id
            && self.pid == other.pid
            && self.identity == other.identity
            && self.is_sensitive_excluded == other.is_sensitive_excluded
    }
}

/// Compact semantic accessibility node with an opaque ID from one observation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AxNode {
    pub id: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<RectI32>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub is_password: bool,
    #[serde(default)]
    pub supports_press: bool,
    #[serde(default)]
    pub supports_set_value: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// OS-advertised semantic actions (e.g. `AXPress`, `AXShowMenu`, `AXIncrement`, `Expand`, `Invoke`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
}

/// Compact incremental diff (or full observation) of an Accessibility tree for one window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AxTreeDiff {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// `"full"` on initial observation or `disableDiffing: true`; `"diff"` on subsequent observations.
    pub mode: String,
    pub total_nodes: usize,
    pub unchanged_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<AxNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<AxNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<AxNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_ids: Vec<String>,
    /// `(old_id, new_id)` mapping for unchanged nodes whose backend snapshot ID rotated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unchanged_id_remaps: Vec<(String, String)>,
}

/// Computes a structural diff between `previous` and `current` AX snapshots keyed by `(role, name, bounds)`
/// / position so unchanged controls are omitted while IDs from `current` remain directly actionable.
#[must_use]
pub fn compute_ax_diff(
    previous: Option<&[AxNode]>,
    current: &[AxNode],
    window_id: Option<&str>,
    disable_diffing: bool,
) -> AxTreeDiff {
    let Some(prev) = previous.filter(|_| !disable_diffing) else {
        return AxTreeDiff {
            window_id: window_id.map(str::to_owned),
            mode: "full".to_owned(),
            total_nodes: current.len(),
            unchanged_count: 0,
            nodes: current.to_vec(),
            added: Vec::new(),
            changed: Vec::new(),
            removed_ids: Vec::new(),
            unchanged_id_remaps: Vec::new(),
        };
    };

    #[derive(PartialEq, Eq)]
    struct AxFingerprint<'a> {
        role: &'a str,
        name: Option<&'a str>,
        value: Option<&'a str>,
        enabled: bool,
        focused: bool,
        is_password: bool,
        supports_press: bool,
        supports_set_value: bool,
        checked: Option<bool>,
        expanded: Option<bool>,
        bounds: Option<RectI32>,
        actions: &'a [String],
    }

    #[derive(PartialEq, Eq, Hash)]
    struct AxIdentityKey<'a> {
        role: &'a str,
        name: &'a str,
        bounds: Option<(i32, i32, u32, u32)>,
        ordinal: usize,
    }

    fn ax_fingerprint(n: &AxNode) -> AxFingerprint<'_> {
        AxFingerprint {
            role: n.role.as_str(),
            name: n.name.as_deref(),
            value: n.value.as_deref(),
            enabled: n.enabled,
            focused: n.focused,
            is_password: n.is_password,
            supports_press: n.supports_press,
            supports_set_value: n.supports_set_value,
            checked: n.checked,
            expanded: n.expanded,
            bounds: n.bounds,
            actions: n.actions.as_slice(),
        }
    }
    type BaseKey<'a> = (&'a str, &'a str, Option<(i32, i32, u32, u32)>);
    let mut prev_counts: std::collections::HashMap<BaseKey<'_>, usize> =
        std::collections::HashMap::with_capacity(prev.len());
    let mut prev_map = std::collections::HashMap::with_capacity(prev.len());
    for node in prev {
        let base: BaseKey<'_> = (
            node.role.as_str(),
            node.name.as_deref().unwrap_or(""),
            node.bounds.map(|b| (b.x, b.y, b.width, b.height)),
        );
        let ord = prev_counts.entry(base).or_insert(0);
        let key = AxIdentityKey {
            role: base.0,
            name: base.1,
            bounds: base.2,
            ordinal: *ord,
        };
        *ord += 1;
        prev_map.insert(key, node);
    }

    let mut curr_counts: std::collections::HashMap<BaseKey<'_>, usize> =
        std::collections::HashMap::with_capacity(current.len());
    let mut matched_prev = std::collections::HashSet::new();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut unchanged_id_remaps = Vec::new();
    let mut unchanged_count = 0usize;

    for node in current {
        let base = (
            node.role.as_str(),
            node.name.as_deref().unwrap_or(""),
            node.bounds.map(|b| (b.x, b.y, b.width, b.height)),
        );
        let ord = curr_counts.entry(base).or_insert(0);
        let key = AxIdentityKey {
            role: base.0,
            name: base.1,
            bounds: base.2,
            ordinal: *ord,
        };
        *ord += 1;
        if let Some(old) = prev_map.get(&key) {
            matched_prev.insert(old.id.as_str());
            if ax_fingerprint(old) == ax_fingerprint(node) {
                unchanged_count += 1;
                if old.id != node.id {
                    unchanged_id_remaps.push((old.id.clone(), node.id.clone()));
                }
            } else {
                changed.push(node.clone());
            }
        } else {
            added.push(node.clone());
        }
    }

    let removed_ids: Vec<String> = prev
        .iter()
        .filter(|n| !matched_prev.contains(n.id.as_str()))
        .map(|n| n.id.clone())
        .collect();

    AxTreeDiff {
        window_id: window_id.map(str::to_owned),
        mode: "diff".to_owned(),
        total_nodes: current.len(),
        unchanged_count,
        nodes: Vec::new(),
        added,
        changed,
        removed_ids,
        unchanged_id_remaps,
    }
}

/// Live context inspected immediately before an action executes (anti-race verification).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetContext {
    pub window: Option<WindowInfo>,
    /// Resolved identity for mutations that target an app before it has any window.
    pub app_identity: Option<AppIdentity>,
    pub coordinate: Option<[i32; 2]>,
    pub window_scoped: bool,
    pub is_password_field: bool,
    pub is_submit_or_financial: bool,
    pub model_requested_confirmation: bool,
    pub confirmation_reason: Option<String>,
}

impl TargetContext {
    /// Compares the identity, coordinate geometry and risk information authorized for an action.
    /// Window titles and focus can change without invalidating a window-scoped element action.
    #[must_use]
    pub fn same_target(&self, current: &Self) -> bool {
        let same_window = match (&self.window, &current.window) {
            (Some(expected), Some(current)) => {
                expected.same_window(current)
                    && expected.onscreen == current.onscreen
                    && expected.is_minimized == current.is_minimized
                    && (self.coordinate.is_none() || expected.bounds == current.bounds)
            }
            (None, None) => true,
            _ => false,
        };
        same_window
            && self.app_identity == current.app_identity
            && self.coordinate == current.coordinate
            && self.window_scoped == current.window_scoped
            && self.is_password_field == current.is_password_field
            && self.is_submit_or_financial == current.is_submit_or_financial
    }
}

/// Individual OS permission state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    Denied,
    NotDetermined,
    NotApplicable,
}

const fn default_not_applicable() -> PermissionState {
    PermissionState::NotApplicable
}

/// Cross-platform OS permission diagnostic snapshot shown in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStatus {
    pub os: String,
    pub screen_capture: PermissionState,
    pub accessibility: PermissionState,
    pub input_injection: PermissionState,
    /// Dedicated Input Monitoring status (`CGPreflightListenEventAccess` on macOS, `NotApplicable` elsewhere).
    #[serde(default = "default_not_applicable")]
    pub input_monitoring: PermissionState,
    pub recommended_tier: ExecutionTier,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guidance: Vec<String>,
}
