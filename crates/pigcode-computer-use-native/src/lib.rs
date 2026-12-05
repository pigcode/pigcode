//! Isolated tri-OS native Computer Use drivers implementing [`pigcode_computer_use::PlatformBackend`].
//!
//! Architectural boundaries:
//! - Only this crate permits OS FFI (`unsafe_code = "allow"`), keeping `pigcode-host`,
//!   `pigcode-desktop`, `pigcode-computer-use`, and `pigcode-browser-engine` strictly
//!   `unsafe_code = "forbid"`.
//! - 100% commercial-safe dependencies (Apple system frameworks + MIT/Apache-2.0 `objc2`,
//!   Microsoft `windows-sys`, MIT/Apache-2.0 `x11rb`). Zero GPL/AGPL/FSL crates.
//! - macOS: `CGPreflightScreenCaptureAccess` + `AXIsProcessTrusted` + `CGWindowListCopyWindowInfo`
//!   + `NSRunningApplication` bundle identity + `AXUIElement` tree/press/setValue + `CGWindowListCreateImage`
//!     per-window background capture + `CGEvent` input tagged with `kCGEventSourceUserData = magic`.
//! - Windows: `OpenProcessToken` UIPI check + `EnumDisplayMonitors`/`GetDpiForMonitor` +
//!   `EnumWindows`/`WinVerifyTrust` Authenticode/`GetApplicationUserModelId` + `PrintWindow`
//!   per-HWND background capture + `SendInput` virtual-desktop coordinates tagged with `dwExtraInfo`.
//! - Linux: defaults to `ExecutionTier::HeadlessCompositor` (isolated Xvfb/wlroots display),
//!   probes Wayland Portal (`org.freedesktop.portal.ScreenCast`/`RemoteDesktop`) & AT-SPI2,
//!   and drives X11/Xvfb natively via pure-Rust `x11rb` + `xtest`.

use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use pigcode_computer_use::{
    DisplayInfo, PlatformBackend, PolicyEngine, RectI32, RectU32, WindowInfo,
};

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "windows")]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;

/// Shared set of OS window IDs belonging to Pigcode itself (e.g. Rune `WindowHandle::window_number()`),
/// excluded from screen capture & window targeting to prevent self-capture recursion.
#[derive(Debug, Default, Clone)]
pub struct ExcludedWindowRegistry {
    ids: Arc<RwLock<HashSet<u64>>>,
}

impl ExcludedWindowRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self, window_id: u64) {
        if window_id == 0 {
            return;
        }
        self.ids
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(window_id);
    }

    pub fn remove(&self, window_id: u64) {
        self.ids
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&window_id);
    }

    pub fn replace_all(&self, ids: impl IntoIterator<Item = u64>) {
        let mut guard = self.ids.write().unwrap_or_else(|p| p.into_inner());
        guard.clear();
        for id in ids {
            if id != 0 {
                guard.insert(id);
            }
        }
    }

    #[must_use]
    pub fn contains(&self, window_id: u64) -> bool {
        self.ids
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&window_id)
    }

    #[must_use]
    pub fn snapshot(&self) -> Vec<u64> {
        self.ids
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
            .collect()
    }
}

/// Returns the concrete native [`PlatformBackend`] for the current host operating system.
#[must_use]
pub fn default_native_backend(excluded: ExcludedWindowRegistry) -> Arc<dyn PlatformBackend> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacOsNativeBackend::new(excluded))
    }
    #[cfg(target_os = "windows")]
    {
        Arc::new(windows::WindowsNativeBackend::new(excluded))
    }
    #[cfg(target_os = "linux")]
    {
        Arc::new(linux::LinuxNativeBackend::new(excluded))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = excluded;
        Arc::new(pigcode_computer_use::StubPlatformBackend)
    }
}

/// Computes pixel-space redaction rectangles for every hard-blocked / sensitive window overlapping
/// `display` so password managers, OS security prompts, terminals, and Pigcode itself are blacked
/// out before leaving the Host.
#[must_use]
pub fn compute_sensitive_rects(
    windows: &[WindowInfo],
    display: &DisplayInfo,
    capture_width: u32,
    capture_height: u32,
) -> Vec<RectU32> {
    let scale_x = if display.logical_width > 0 {
        f64::from(capture_width) / f64::from(display.logical_width)
    } else {
        1.0
    };
    let scale_y = if display.logical_height > 0 {
        f64::from(capture_height) / f64::from(display.logical_height)
    } else {
        1.0
    };

    let mut out = Vec::new();
    for win in windows {
        let is_sensitive =
            win.is_sensitive_excluded || PolicyEngine::hard_block_reason(&win.identity).is_some();
        if !is_sensitive || win.is_minimized {
            continue;
        }
        if let Some(rect) = project_window_to_capture(
            win.bounds,
            display,
            scale_x,
            scale_y,
            capture_width,
            capture_height,
        ) {
            out.push(rect);
        }
    }
    out
}

fn project_window_to_capture(
    bounds: RectI32,
    display: &DisplayInfo,
    scale_x: f64,
    scale_y: f64,
    capture_width: u32,
    capture_height: u32,
) -> Option<RectU32> {
    let rel_x0 = (f64::from(bounds.x - display.origin_x) * scale_x).floor();
    let rel_y0 = (f64::from(bounds.y - display.origin_y) * scale_y).floor();
    let rel_x1 = (f64::from(bounds.x.saturating_add(bounds.width as i32) - display.origin_x)
        * scale_x)
        .ceil();
    let rel_y1 = (f64::from(bounds.y.saturating_add(bounds.height as i32) - display.origin_y)
        * scale_y)
        .ceil();

    let x0 = rel_x0.clamp(0.0, f64::from(capture_width)) as u32;
    let y0 = rel_y0.clamp(0.0, f64::from(capture_height)) as u32;
    let x1 = rel_x1.clamp(0.0, f64::from(capture_width)) as u32;
    let y1 = rel_y1.clamp(0.0, f64::from(capture_height)) as u32;
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    if w == 0 || h == 0 {
        return None;
    }
    Some(RectU32::new(x0, y0, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_computer_use::AppIdentity;

    #[test]
    fn sensitive_window_redaction_projects_retina_and_negative_monitor_bounds() {
        let display = DisplayInfo {
            id: "d1".to_owned(),
            name: "Left Retina".to_owned(),
            origin_x: -1440,
            origin_y: 0,
            logical_width: 1440,
            logical_height: 900,
            physical_width: 2880,
            physical_height: 1800,
            scale_factor: 2.0,
            is_primary: false,
        };
        let wins = vec![
            WindowInfo {
                window_id: "1".to_owned(),
                pid: 100,
                title: "1Password".to_owned(),
                app_name: "1Password".to_owned(),
                identity: AppIdentity::MacOs {
                    bundle_id: "com.1password.1password".to_owned(),
                    team_id: None,
                    code_signed: true,
                },
                bounds: RectI32::new(-1400, 100, 300, 200),
                is_focused: false,
                is_minimized: false,
                is_sensitive_excluded: false,
            },
            WindowInfo {
                window_id: "2".to_owned(),
                pid: 200,
                title: "Notes".to_owned(),
                app_name: "Notes".to_owned(),
                identity: AppIdentity::MacOs {
                    bundle_id: "com.apple.Notes".to_owned(),
                    team_id: None,
                    code_signed: true,
                },
                bounds: RectI32::new(-1000, 100, 300, 200),
                is_focused: true,
                is_minimized: false,
                is_sensitive_excluded: false,
            },
        ];

        let rects = compute_sensitive_rects(&wins, &display, 2880, 1800);
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0], RectU32::new(80, 200, 600, 400));
    }

    #[test]
    fn excluded_window_registry_tracks_and_replaces_ids() {
        let reg = ExcludedWindowRegistry::new();
        reg.add(42);
        assert!(reg.contains(42));
        reg.replace_all([100, 200]);
        assert!(!reg.contains(42));
        assert!(reg.contains(100));
        assert!(reg.contains(200));
    }
}
