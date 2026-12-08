//! Cross-platform OS backend trait (`PlatformBackend`) + per-OS capability stub.
//!
//! The OS-specific drivers implement this trait without exposing native handles to callers.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::Serialize;
use thiserror::Error;

use crate::geometry::{DisplayInfo, RectU32};
use crate::types::{
    AxNode, ComputerAction, ExecutionTier, PermissionState, PermissionStatus, TargetContext,
    WindowInfo,
};

/// Boxed future helper matching `pigcode-host` conventions without adding `async-trait`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The strongest evidence available for delivery of an input action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionDelivery {
    NotApplicable,
    NotDelivered,
    DeliveryUncertain,
    DeliveredUnverified,
    DeliveredVerified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRetry {
    NotApplicable,
    Safe,
    ObserveFirst,
    NotNeeded,
}

/// A specific postcondition actually observed by the native backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionVerification {
    ValueReadBack,
    ToggleStateChanged,
    ControlStateReadBack,
    WindowBoundsReadBack,
    SelectionConfirmed,
    ForegroundApplication,
    ForegroundWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ActionReceipt {
    pub delivery: ActionDelivery,
    pub retry: ActionRetry,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<ActionVerification>,
}

impl ActionReceipt {
    pub(crate) const fn observation() -> Self {
        Self::new(ActionDelivery::NotApplicable, ActionRetry::NotApplicable)
    }

    pub(crate) const fn not_delivered() -> Self {
        Self::new(ActionDelivery::NotDelivered, ActionRetry::Safe)
    }

    /// Action was refused by policy, approval denial, kill-switch, or invalid parameters before
    /// delivery and MUST NOT be retried blindly (`retryHint: "never"`).
    pub(crate) const fn blocked() -> Self {
        Self::new(ActionDelivery::NotDelivered, ActionRetry::NotNeeded)
    }

    /// True when the input may have already reached the target application (callers must observe
    /// before retrying non-idempotent actions).
    #[must_use]
    pub const fn action_sent(&self) -> bool {
        matches!(
            self.delivery,
            ActionDelivery::DeliveryUncertain
                | ActionDelivery::DeliveredUnverified
                | ActionDelivery::DeliveredVerified
        )
    }

    /// Machine-readable retry guidance (`"retry" | "reobserve" | "never"`).
    #[must_use]
    pub const fn retry_hint(&self) -> &'static str {
        match self.retry {
            ActionRetry::Safe => "retry",
            ActionRetry::ObserveFirst => "reobserve",
            ActionRetry::NotNeeded | ActionRetry::NotApplicable => "never",
        }
    }

    pub(crate) const fn new(delivery: ActionDelivery, retry: ActionRetry) -> Self {
        Self {
            delivery,
            retry,
            verification: None,
        }
    }
}

#[derive(Debug)]
pub struct ActionExecution {
    pub text: String,
    pub receipt: ActionReceipt,
}

impl ActionExecution {
    #[must_use]
    pub fn new(text: impl Into<String>, verification: Option<ActionVerification>) -> Self {
        match verification {
            Some(evidence) => Self::verified(text, evidence),
            None => Self::submitted(text),
        }
    }

    #[must_use]
    pub fn submitted(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            receipt: ActionReceipt::new(
                ActionDelivery::DeliveredUnverified,
                ActionRetry::ObserveFirst,
            ),
        }
    }

    /// The live control already reported the exact requested state; no input was dispatched.
    #[must_use]
    pub fn unchanged_state(desired: bool) -> Self {
        Self::unchanged(
            format!("控件已是请求状态 {desired}"),
            Some(ActionVerification::ControlStateReadBack),
        )
    }

    /// The requested state required no mutation.
    #[must_use]
    pub fn unchanged(text: impl Into<String>, verification: Option<ActionVerification>) -> Self {
        Self {
            text: text.into(),
            receipt: ActionReceipt {
                delivery: ActionDelivery::NotDelivered,
                retry: ActionRetry::NotNeeded,
                verification,
            },
        }
    }

    #[must_use]
    pub fn verified(text: impl Into<String>, verification: ActionVerification) -> Self {
        Self {
            text: text.into(),
            receipt: ActionReceipt {
                delivery: ActionDelivery::DeliveredVerified,
                retry: ActionRetry::NotNeeded,
                verification: Some(verification),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureFreshness {
    Verified,
    Unverified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureScope {
    Window,
    Display,
    PortalSelection,
}

/// Raw RGBA capture frame produced by an OS backend prior to redaction & guarded encoding.
#[derive(Debug, Clone)]
pub struct RawCaptureFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub display: DisplayInfo,
    /// Whether the platform supplied a fresh frame with verifiable source timing.
    pub freshness: CaptureFreshness,
    pub scope: CaptureScope,
    /// Sensitive third-party window rectangles (in capture pixel space) to black-box redact.
    pub sensitive_rects: Vec<RectU32>,
}

/// Single composited RGBA8 window frame pushed by a persistent live preview stream.
///
/// macOS `ScreenCaptureKit` outputs composited BGRA→RGBA8 frames (opaque window interior with
/// compositor-supplied rounded-corner alpha); Windows and Linux polling streams output opaque
/// RGBA8 frames (`alpha = 255`).
#[derive(Debug, Clone)]
pub struct LiveFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// RAII handle controlling a running background live preview stream. Dropping or calling `stop()`
/// guarantees native capture resources (e.g. macOS `SCStream`) are torn down without GPU leaks.
pub trait WindowStreamHandle: Send + Sync {
    fn stop(&self);
}

/// Errors produced by an OS Computer Use backend.
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("OS permission denied: {0}")]
    PermissionDenied(String),
    #[error("target window or element not found: {0}")]
    NotFound(String),
    #[error("platform capability not yet connected on {os}: {detail}")]
    NotConnected { os: &'static str, detail: String },
    #[error("unsupported backend capability: {0}")]
    Unsupported(String),
    #[error("desktop input or capture failed: {0}")]
    Execution(String),
    #[error("{0}")]
    ActionNotDelivered(String),
}

impl BackendError {
    /// Marks a native failure proved to have happened before any input was dispatched.
    #[must_use]
    pub fn before_delivery(self) -> Self {
        match self {
            Self::ActionNotDelivered(_) | Self::PermissionDenied(_) => self,
            _ => Self::ActionNotDelivered(self.to_string()),
        }
    }

    pub(crate) fn failed_action_receipt(&self) -> ActionReceipt {
        match self {
            Self::PermissionDenied(_) | Self::Unsupported(_) => ActionReceipt::blocked(),
            Self::ActionNotDelivered(_) | Self::NotConnected { .. } => {
                ActionReceipt::not_delivered()
            }
            Self::NotFound(_) | Self::Execution(_) => {
                ActionReceipt::new(ActionDelivery::DeliveryUncertain, ActionRetry::ObserveFirst)
            }
        }
    }
}

/// Unified async interface implemented by macOS, Windows, Linux, and mock backends.
pub trait PlatformBackend: Send + Sync {
    /// Active isolation tier of this backend instance.
    fn execution_tier(&self) -> ExecutionTier;

    /// Checks OS-level permissions and returns actionable setup guidance.
    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>>;

    /// Lists connected displays with exact logical/physical geometry and negative multi-monitor offsets.
    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>>;

    /// Lists visible top-level windows with verified [`crate::policy::AppIdentity`].
    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>>;

    /// Resolves the window or element that will actually receive this action so the Host can
    /// check its identity and sensitivity before authorizing delivery.
    fn inspect_target<'a>(
        &'a self,
        action: &'a ComputerAction,
        window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>>;

    /// Captures a window or display. Backends report the freshness they can prove.
    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>>;

    fn capture_display(
        &self,
        _display_id: &str,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotFound(
                "该后端不支持按显示器截图".to_owned(),
            ))
        })
    }

    /// Captures one explicitly requested screenshot. A backend can open a system picker here.
    fn capture_screenshot(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        self.capture_rgba(window_id)
    }

    /// Describes the scope of a system-picker screenshot for the Host approval prompt.
    fn screenshot_consent(&self, _window_id: Option<&str>) -> Option<&'static str> {
        None
    }

    /// Extracts a bounded semantic accessibility tree (`AXUIElement` / `IUIAutomation` / `AT-SPI2`).
    fn ax_snapshot(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>>;

    /// Reads password-field bounding boxes in desktop logical coordinates for screenshot redaction
    /// WITHOUT disturbing the backend's AX element-ref cache.
    fn ax_password_rects(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<crate::geometry::RectI32>, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move {
            let nodes = self.ax_snapshot(wid.as_deref(), 6).await?;
            Ok(nodes
                .into_iter()
                .filter(|n| n.is_password)
                .filter_map(|n| n.bounds)
                .collect())
        })
    }

    /// Resolves previously returned AX element IDs directly against cached native handles when
    /// supported, returning fresh live attributes without minting incompatible snapshot prefixes.
    fn resolve_ax_elements<'a>(
        &'a self,
        window_id: Option<&'a str>,
        element_ids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async move {
            let nodes = self.ax_snapshot(window_id, 12).await?;
            let id_set: std::collections::HashSet<&str> =
                element_ids.iter().map(String::as_str).collect();
            Ok(nodes
                .into_iter()
                .filter(|n| id_set.contains(n.id.as_str()))
                .collect())
        })
    }

    /// Returns true if the backend still holds a live native handle for `element_id`.
    /// Used by `BatchRuntime` to avoid returning an empty AX diff after backend cache eviction.
    fn ax_element_cache_contains(&self, _element_id: &str) -> bool {
        true
    }

    /// Best-effort identity resolution for an installed-but-not-running application query
    /// (e.g., `"Calculator"` -> `com.apple.calculator` on macOS) used by `computer_request_access`.
    fn resolve_app_identity<'a>(
        &'a self,
        _app_query: &'a str,
    ) -> BoxFuture<'a, Option<crate::policy::AppIdentity>> {
        Box::pin(async { None })
    }

    /// Returns current global logical cursor coordinates `[x, y]`.
    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>>;

    /// Executes a single mutating action against the target that was authorized.
    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        target: &'a TargetContext,
        synthetic_event_magic: u64,
    ) -> BoxFuture<'a, Result<ActionExecution, BackendError>>;

    /// Best-effort release of any held OS modifier keys / mouse buttons after an abort or kill-switch.
    fn release_held_inputs(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }

    /// Starts a persistent background live preview stream for `window_id`, pushing composited
    /// RGBA8 frames to `on_frame` scaled within `max_dim` at up to `fps` frames per second.
    fn start_window_stream(
        &self,
        _window_id: &str,
        _max_dim: u32,
        _fps: u32,
        _on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    ) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
        Err(BackendError::Unsupported(
            "当前后端不支持持久化实时预览流".to_owned(),
        ))
    }

    /// Probes whether desktop logical point `(x, y)` is currently visible on `target_pid` or
    /// occluded by another non-excluded window.
    fn probe_point_occlusion(
        &self,
        _x: f32,
        _y: f32,
        _target_pid: u32,
    ) -> crate::ghost_cursor::OcclusionProbe {
        crate::ghost_cursor::OcclusionProbe::Visible
    }
}

/// Default compile-safe platform backend reporting OS-specific tier recommendations before
/// concrete native FFI crates are wired in Phase 2.
#[derive(Debug, Default, Clone)]
pub struct StubPlatformBackend;

impl StubPlatformBackend {
    #[must_use]
    pub const fn current_os() -> &'static str {
        #[cfg(target_os = "macos")]
        {
            "macos"
        }
        #[cfg(target_os = "windows")]
        {
            "windows"
        }
        #[cfg(target_os = "linux")]
        {
            "linux"
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            "unknown"
        }
    }

    #[must_use]
    pub const fn recommended_tier_for_current_os() -> ExecutionTier {
        #[cfg(target_os = "linux")]
        {
            // Linux defaults to true headless isolated compositor (zero cursor/focus conflict).
            ExecutionTier::HeadlessCompositor
        }
        #[cfg(not(target_os = "linux"))]
        {
            ExecutionTier::DirectHost
        }
    }
}

impl PlatformBackend for StubPlatformBackend {
    fn execution_tier(&self) -> ExecutionTier {
        Self::recommended_tier_for_current_os()
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            let os = Self::current_os().to_owned();
            let guidance = match Self::current_os() {
                "macos" => vec![
                    "请在「系统设置 → 隐私与安全性 → 录屏与系统录音」授予 Pigcode 权限。".to_owned(),
                    "请在「系统设置 → 隐私与安全性 → 辅助功能」授予 Pigcode 权限。".to_owned(),
                ],
                "windows" => vec![
                    "Windows 前台模式无需额外 TCC 权限；受 UAC/UIPI 保护的管理员窗口将自动跳过。".to_owned(),
                ],
                "linux" => vec![
                    "推荐使用独立无头合成器后台模式（零权限弹窗、零光标冲突）；协作模式需 xdg-desktop-portal 1.20+。".to_owned(),
                ],
                _ => vec!["当前操作系统尚未接入原生 Computer Use 驱动。".to_owned()],
            };
            Ok(PermissionStatus {
                os,
                screen_capture: PermissionState::NotDetermined,
                accessibility: PermissionState::NotDetermined,
                input_injection: PermissionState::NotDetermined,
                input_monitoring: if Self::current_os() == "macos" {
                    PermissionState::NotDetermined
                } else {
                    PermissionState::NotApplicable
                },
                recommended_tier: Self::recommended_tier_for_current_os(),
                guidance,
            })
        })
    }

    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS display enumeration FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS window enumeration FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn inspect_target<'a>(
        &'a self,
        _action: &'a ComputerAction,
        _window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS target inspection FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn capture_rgba(
        &self,
        _window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS screen capture FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn ax_snapshot(
        &self,
        _window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS accessibility tree FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS cursor query FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }

    fn execute_action<'a>(
        &'a self,
        _action: &'a ComputerAction,
        _target: &'a TargetContext,
        _synthetic_event_magic: u64,
    ) -> BoxFuture<'a, Result<ActionExecution, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS input injection FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ghost_cursor::OcclusionProbe;

    #[test]
    fn stub_backend_default_stream_is_unsupported_and_occlusion_is_visible() {
        let backend = StubPlatformBackend;
        let err = match backend.start_window_stream("1", 640, 4, Arc::new(|_frame| {})) {
            Ok(_) => panic!("stub backend must reject live stream"),
            Err(err) => err,
        };
        assert!(matches!(err, BackendError::Unsupported(_)));
        assert_eq!(
            backend.probe_point_occlusion(100.0, 200.0, 42),
            OcclusionProbe::Visible
        );
    }
}
