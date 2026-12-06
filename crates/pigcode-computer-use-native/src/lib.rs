//! Isolated tri-OS native Computer Use drivers implementing [`pigcode_computer_use::PlatformBackend`].
//!
//! Architectural boundaries:
//! - Only this crate permits OS FFI (`unsafe_code = "allow"`), keeping `pigcode-host`,
//!   `pigcode-desktop`, `pigcode-computer-use`, and `pigcode-browser-engine` strictly
//!   `unsafe_code = "forbid"`.
//! - 100% commercial-safe dependencies (Apple system frameworks + MIT/Apache-2.0 `objc2`,
//!   Microsoft `windows-sys`, MIT/Apache-2.0 `x11rb`). Zero GPL/AGPL/FSL crates.
//! - macOS: `CGPreflightScreenCaptureAccess` + `AXIsProcessTrusted` + `CGWindowListCopyWindowInfo`
//!   + `NSRunningApplication` bundle identity + `AXUIElement` tree/press/setValue
//!   + ScreenCaptureKit with window-server frame timing + tagged `CGEvent` input.
//! - Windows: `OpenProcessToken` UIPI check + `EnumDisplayMonitors`/`GetDpiForMonitor` +
//!   `EnumWindows`/`WinVerifyTrust` Authenticode/`GetApplicationUserModelId` + `PrintWindow`
//!   per-HWND background capture + `SendInput` virtual-desktop coordinates tagged with `dwExtraInfo`.
//! - Linux: defaults to `ExecutionTier::HeadlessCompositor` (isolated Xvfb/wlroots display),
//!   uses the one-shot Wayland Screenshot Portal and AT-SPI2,
//!   and drives X11/Xvfb natively via pure-Rust `x11rb` + `xtest`.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use pigcode_computer_use::{
    BackendError, DesktopLeaseManager, DisplayInfo, KillSwitch, PlatformBackend, PolicyEngine,
    RectI32, RectU32, WindowInfo,
};

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
mod macos_capture;

#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "windows")]
mod windows_accessibility;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
mod linux_accessibility;
#[cfg(target_os = "linux")]
mod linux_portal;

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn input_window(
    windows: Vec<WindowInfo>,
    window_id: Option<&str>,
    coordinate: Option<[i32; 2]>,
) -> Result<WindowInfo, BackendError> {
    let window = windows
        .into_iter()
        .find(|window| {
            if let Some(id) = window_id {
                window.window_id == id
            } else if let Some([x, y]) = coordinate {
                window.bounds.contains(x, y)
            } else {
                window.is_focused
            }
        })
        .ok_or_else(|| BackendError::NotFound("找不到可验证的目标窗口".to_owned()))?;
    if window.is_sensitive_excluded {
        return Err(BackendError::PermissionDenied(
            "目标窗口受桌面操作保护".to_owned(),
        ));
    }
    if window.pid == 0 || window.is_minimized {
        return Err(BackendError::NotFound(
            "目标窗口已最小化或没有可验证的进程".to_owned(),
        ));
    }
    if let Some([x, y]) = coordinate
        && !window.bounds.contains(x, y)
    {
        return Err(BackendError::Execution(
            "操作坐标超出目标窗口，请重新观察".to_owned(),
        ));
    }
    Ok(window)
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn verify_window(approved: Option<&WindowInfo>, live: &WindowInfo) -> Result<(), BackendError> {
    if approved.is_some_and(|approved| approved.same_window(live)) && !live.is_sensitive_excluded {
        Ok(())
    } else {
        Err(BackendError::NotFound(
            "已确认的目标窗口发生变化，请重新观察".to_owned(),
        ))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn ax_snapshot_prefix() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    format!("ax{}", &id[..12])
}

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

/// OS privacy/automation permission categories surfaced in Pigcode's Desktop Computer Use pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsPermissionKind {
    ScreenCapture,
    Accessibility,
    InputMonitoring,
}

/// Triggers the native OS permission prompt and/or opens the matching System Settings privacy pane.
pub fn request_os_permission(kind: OsPermissionKind) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        macos::request_permission_macos(kind)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = kind;
        std::process::Command::new("cmd")
            .args(["/C", "start", "ms-settings:privacy"])
            .spawn()
            .map_err(|e| format!("无法打开 Windows 隐私设置: {e}"))?;
        Ok("已打开 Windows 隐私设置，请确认应用具备桌面交互权限".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        let _ = kind;
        Ok("Linux 推荐使用无头合成器（Xvfb / cage）或通过 XDG Desktop Portal 授权共享".to_owned())
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = kind;
        Err("当前操作系统暂不支持自动化权限引导".to_owned())
    }
}

/// RAII handle owning a background OS hardware kill-switch listener thread.
/// Dropping stops the event listener cleanly without leaking threads or OS hooks.
pub struct HardwareKillSwitchGuard {
    stop_flag: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for HardwareKillSwitchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HardwareKillSwitchGuard")
            .field("stopped", &self.stop_flag.load(Ordering::Relaxed))
            .finish()
    }
}

impl Drop for HardwareKillSwitchGuard {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.join_handle.take() {
            drop(handle.join());
        }
    }
}

/// Starts a real listen-only OS hardware event monitor that trips `kill_switch` immediately on
/// physical `Ctrl+Shift+Esc` (always) or physical Escape/mouse takeover (while an Agent holds a
/// desktop lease), ignoring Pigcode's own synthetic events stamped with `synthetic_event_magic`.
///
/// Returns `None` gracefully when the current OS or permissions do not permit installing a global
/// listen-only event hook.
#[must_use]
pub fn start_hardware_kill_switch_monitor(
    kill_switch: KillSwitch,
    leases: Option<DesktopLeaseManager>,
) -> Option<HardwareKillSwitchGuard> {
    #[cfg(target_os = "macos")]
    {
        macos::start_hardware_kill_switch_macos(kill_switch, leases)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (kill_switch, leases);
        None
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

/// Reads UTF-8 plain text from the host OS clipboard (aligned with `cc-haha` `read_clipboard`).
pub fn read_system_clipboard() -> Result<String, BackendError> {
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/pbpaste")
            .env("LANG", "en_US.UTF-8")
            .output()
            .map_err(|e| BackendError::Execution(format!("pbpaste failed: {e}")))?;
        if !out.status.success() {
            return Err(BackendError::Execution("pbpaste exited with error".into()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    #[cfg(target_os = "windows")]
    {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Get-Clipboard -Raw"])
            .output()
            .map_err(|e| BackendError::Execution(format!("Get-Clipboard failed: {e}")))?;
        if !out.status.success() {
            return Err(BackendError::Execution("Get-Clipboard exited with error".into()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    #[cfg(target_os = "linux")]
    {
        for (bin, args) in [
            ("wl-paste", &["--no-newline"][..]),
            ("xclip", &["-selection", "clipboard", "-o"][..]),
            ("xsel", &["--clipboard", "--output"][..]),
        ] {
            if let Ok(out) = std::process::Command::new(bin).args(args).output()
                && out.status.success()
            {
                return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
            }
        }
        Err(BackendError::Execution(
            "Linux 剪贴板读取需要安装 wl-paste、xclip 或 xsel".into(),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        Err(BackendError::Execution("clipboard unsupported on this OS".into()))
    }
}

/// Writes UTF-8 plain text into the host OS clipboard (aligned with `cc-haha` `write_clipboard`).
pub fn write_system_clipboard(text: &str) -> Result<(), BackendError> {
    use std::io::Write as _;
    #[cfg(target_os = "macos")]
    {
        let mut child = std::process::Command::new("/usr/bin/pbcopy")
            .env("LANG", "en_US.UTF-8")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| BackendError::Execution(format!("pbcopy failed: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| BackendError::Execution(format!("pbcopy write failed: {e}")))?;
        }
        let status = child
            .wait()
            .map_err(|e| BackendError::Execution(format!("pbcopy wait failed: {e}")))?;
        if !status.success() {
            return Err(BackendError::Execution("pbcopy exited with error".into()));
        }
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        let mut child = std::process::Command::new("clip")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| BackendError::Execution(format!("clip.exe failed: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| BackendError::Execution(format!("clip write failed: {e}")))?;
        }
        let status = child
            .wait()
            .map_err(|e| BackendError::Execution(format!("clip wait failed: {e}")))?;
        if !status.success() {
            return Err(BackendError::Execution("clip.exe exited with error".into()));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        for (bin, args) in [
            ("wl-copy", &[][..]),
            ("xclip", &["-selection", "clipboard"][..]),
            ("xsel", &["--clipboard", "--input"][..]),
        ] {
            if let Ok(mut child) = std::process::Command::new(bin)
                .args(args)
                .stdin(std::process::Stdio::piped())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(text.as_bytes());
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        Err(BackendError::Execution(
            "Linux 剪贴板写入需要安装 wl-copy、xclip 或 xsel".into(),
        ))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = text;
        Err(BackendError::Execution("clipboard unsupported on this OS".into()))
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
