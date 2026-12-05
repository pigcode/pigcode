//! Cross-platform OS backend trait (`PlatformBackend`) + per-OS capability stub.
//!
//! Concrete OS FFI drivers (macOS `ScreenCaptureKit`+`AXUIElement`+`CGEvent`, Windows
//! `WGC/DXGI`+`IUIAutomation`+`SendInput`, Linux `smithay`/`wlroots`/Portal+`libei`+`AT-SPI2`)
//! implement this trait in isolated OS-specific modules without exposing any `unsafe` to callers.

use std::future::Future;
use std::pin::Pin;

use thiserror::Error;

use crate::geometry::{DisplayInfo, RectU32};
use crate::types::{
    AxNode, ComputerAction, ExecutionTier, PermissionState, PermissionStatus, TargetContext,
    WindowInfo,
};

/// Boxed future helper matching `pigcode-host` conventions without adding `async-trait`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Raw RGBA capture frame produced by an OS backend prior to redaction & guarded encoding.
#[derive(Debug, Clone)]
pub struct RawCaptureFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub display: DisplayInfo,
    /// Sensitive third-party window rectangles (in capture pixel space) to black-box redact.
    pub sensitive_rects: Vec<RectU32>,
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
    #[error("desktop input or capture failed: {0}")]
    Execution(String),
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

    /// Inspects the live target window & field sensitivity right before an action executes (anti-race).
    fn inspect_target(
        &self,
        coordinate: Option<[i32; 2]>,
    ) -> BoxFuture<'_, Result<TargetContext, BackendError>>;

    /// Captures a window (via `SCContentFilter(desktopIndependentWindow:)` / WGC `HWND`) or display.
    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>>;

    /// Extracts a bounded semantic accessibility tree (`AXUIElement` / `IUIAutomation` / `AT-SPI2`).
    fn ax_snapshot(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>>;

    /// Returns current global logical cursor coordinates `[x, y]`.
    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>>;

    /// Executes a single mutating action (AX semantic or synthesized input with CJK safety).
    fn execute_action(
        &self,
        action: &ComputerAction,
        synthetic_event_magic: u64,
    ) -> BoxFuture<'_, Result<String, BackendError>>;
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

    fn inspect_target(
        &self,
        _coordinate: Option<[i32; 2]>,
    ) -> BoxFuture<'_, Result<TargetContext, BackendError>> {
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

    fn execute_action(
        &self,
        _action: &ComputerAction,
        _synthetic_event_magic: u64,
    ) -> BoxFuture<'_, Result<String, BackendError>> {
        Box::pin(async {
            Err(BackendError::NotConnected {
                os: Self::current_os(),
                detail: "OS input injection FFI pending Phase 2 wiring".to_owned(),
            })
        })
    }
}
