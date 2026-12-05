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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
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

/// Normalized action set covering Anthropic/OpenAI/Gemini GA primitives plus hybrid AX actions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ComputerAction {
    Screenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
    },
    /// Native full-resolution crop in VLM screenshot space `[x0, y0, x1, y1]`.
    Zoom {
        region: [u32; 4],
    },
    ListWindows,
    AxSnapshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default = "default_ax_max_depth")]
        max_depth: u8,
    },
    /// Cursor-free semantic press via OS Accessibility (`AXPress` / `InvokePattern` / AT-SPI `DoAction`).
    AxPress {
        element_id: String,
    },
    /// Cursor-free semantic text write via OS Accessibility (`AXSetValue` / `ValuePattern::SetValue`).
    AxSetValue {
        element_id: String,
        value: String,
    },
    CursorPosition,
    MouseMove {
        coordinate: [i32; 2],
    },
    Click {
        button: MouseButton,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[i32; 2]>,
        #[serde(default = "default_click_count")]
        clicks: u8,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    MouseDown {
        button: MouseButton,
    },
    MouseUp {
        button: MouseButton,
    },
    Drag {
        start: [i32; 2],
        end: [i32; 2],
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Scroll {
        direction: ScrollDirection,
        amount: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[i32; 2]>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<String>,
    },
    Type {
        text: String,
    },
    Key {
        /// Key or chord (e.g. `"Return"`, `"ctrl+s"`, `"cmd+shift+p"`).
        combo: String,
        #[serde(default = "default_key_repeat")]
        repeat: u8,
    },
    HoldKey {
        combo: String,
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
        duration_ms: u64,
    },
}

const fn default_ax_max_depth() -> u8 {
    12
}

const fn default_click_count() -> u8 {
    1
}

const fn default_key_repeat() -> u8 {
    1
}

impl ComputerAction {
    /// Short snake_case kind name for logging, audit entries, and approval summaries.
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Screenshot { .. } => "screenshot",
            Self::Zoom { .. } => "zoom",
            Self::ListWindows => "list_windows",
            Self::AxSnapshot { .. } => "ax_snapshot",
            Self::AxPress { .. } => "ax_press",
            Self::AxSetValue { .. } => "ax_set_value",
            Self::CursorPosition => "cursor_position",
            Self::MouseMove { .. } => "mouse_move",
            Self::Click { .. } => "click",
            Self::MouseDown { .. } => "mouse_down",
            Self::MouseUp { .. } => "mouse_up",
            Self::Drag { .. } => "drag",
            Self::Scroll { .. } => "scroll",
            Self::Type { .. } => "type",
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
                | Self::Zoom { .. }
                | Self::ListWindows
                | Self::AxSnapshot { .. }
                | Self::CursorPosition
                | Self::Wait { .. }
        )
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
}

/// Compact semantic accessibility node with opaque short ID (`ax1..axN`).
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
}

/// Live context inspected immediately before an action executes (anti-race verification).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TargetContext {
    pub window: Option<WindowInfo>,
    pub is_password_field: bool,
    pub is_submit_or_financial: bool,
    pub model_requested_confirmation: bool,
    pub confirmation_reason: Option<String>,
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

/// Cross-platform OS permission diagnostic snapshot shown in Settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PermissionStatus {
    pub os: String,
    pub screen_capture: PermissionState,
    pub accessibility: PermissionState,
    pub input_injection: PermissionState,
    pub recommended_tier: ExecutionTier,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guidance: Vec<String>,
}
