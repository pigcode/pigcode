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
    BackendError, DesktopLeaseManager, DisplayInfo, KillSwitch, PasteFormat, PlatformBackend,
    PolicyEngine, RectI32, RectU32, WindowInfo,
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

/// Identifies the concrete application that OS privacy settings (macOS TCC) will prompt/attribute
/// permissions to — either the packaged `Pigcode.app` bundle itself or the enclosing terminal / IDE
/// app when running via `cargo run` during development.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsPermissionTarget {
    /// Human-readable application name as shown in System Settings (e.g. `Pigcode`, `Ghostty`, `Cursor`).
    pub display_name: String,
    /// Path to the `.app` bundle (or executable fallback) that can be revealed in Finder / added via `+`.
    pub app_path: std::path::PathBuf,
    /// `true` when running as an unbundled dev binary so TCC attributes grants to the enclosing host app.
    pub is_dev_host_app: bool,
}

/// Detects the exact application that macOS TCC / OS privacy settings expect the user to authorize.
#[must_use]
pub fn detect_os_permission_target() -> OsPermissionTarget {
    #[cfg(target_os = "macos")]
    {
        macos::detect_permission_target_macos()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("pigcode"));
        let display_name = exe
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Pigcode")
            .to_owned();
        OsPermissionTarget {
            display_name,
            app_path: exe,
            is_dev_host_app: false,
        }
    }
}

/// Reveals the authorization target `.app` bundle / binary in Finder (macOS) or Explorer (Windows)
/// so users can drag it directly into System Settings or select it via `+` without hunting paths.
pub fn reveal_os_permission_target(target: &OsPermissionTarget) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg("-R")
            .arg(&target.app_path)
            .spawn()
            .map_err(|e| format!("无法在访达中定位 {}：{e}", target.display_name))?;
        Ok(format!(
            "已在访达中高亮显示「{}」，可直接拖入系统设置列表或通过 + 添加",
            target.display_name
        ))
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(format!("/select,{}", target.app_path.display()))
            .spawn()
            .map_err(|e| format!("无法在资源管理器中定位 {}：{e}", target.display_name))?;
        Ok(format!("已在资源管理器中定位「{}」", target.display_name))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        Ok(format!("当前应用路径：{}", target.app_path.display()))
    }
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
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; Get-Clipboard -Raw",
            ])
            .output()
            .map_err(|e| BackendError::Execution(format!("Get-Clipboard failed: {e}")))?;
        if !out.status.success() {
            return Err(BackendError::Execution("Get-Clipboard exited with error".into()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
    #[cfg(target_os = "linux")]
    {
        let prefer_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty());
        let candidates: &[(&str, &[&str])] = if prefer_x11 {
            &[
                ("xclip", &["-selection", "clipboard", "-o"]),
                ("xsel", &["--clipboard", "--output"]),
                ("wl-paste", &["--no-newline"]),
            ]
        } else {
            &[
                ("wl-paste", &["--no-newline"]),
                ("xclip", &["-selection", "clipboard", "-o"]),
                ("xsel", &["--clipboard", "--output"]),
            ]
        };
        for &(bin, args) in candidates {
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
        // Use UTF-8 stdin + `Set-Clipboard` instead of OEM-codepage `clip.exe` so CJK text never mojibakes.
        let mut child = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::InputEncoding = [System.Text.Encoding]::UTF8; $t = [Console]::In.ReadToEnd(); Set-Clipboard -Value $t",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| BackendError::Execution(format!("Set-Clipboard failed: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| BackendError::Execution(format!("Set-Clipboard write failed: {e}")))?;
        }
        let status = child
            .wait()
            .map_err(|e| BackendError::Execution(format!("Set-Clipboard wait failed: {e}")))?;
        if !status.success() {
            return Err(BackendError::Execution(
                "Set-Clipboard exited with error".into(),
            ));
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let prefer_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty());
        let candidates: &[(&str, &[&str])] = if prefer_x11 {
            &[
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
                ("wl-copy", &[]),
            ]
        } else {
            &[
                ("wl-copy", &[]),
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        };
        for &(bin, args) in candidates {
            if let Ok(mut child) = std::process::Command::new(bin)
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    drop(stdin.write_all(text.as_bytes()));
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

/// Snapshot of the host clipboard so [`ClipboardGuard`] can restore the user's previous clipboard
/// immediately after a [`pigcode_computer_use::ComputerAction::Paste`] finishes.
#[derive(Debug, Clone)]
pub struct ClipboardSnapshot {
    text: Option<String>,
}

/// RAII guard that snapshots the host clipboard, writes formatted paste payload, and restores the
/// user's original clipboard content on drop (even if paste fails midway).
pub struct ClipboardGuard {
    previous: ClipboardSnapshot,
}

impl ClipboardGuard {
    /// Captures the current clipboard text and replaces it with `content` formatted per `format`.
    pub fn swap_for_paste(content: &str, format: PasteFormat) -> Result<Self, BackendError> {
        let previous = ClipboardSnapshot {
            text: read_system_clipboard().ok(),
        };
        write_rich_clipboard(content, format)?;
        Ok(Self { previous })
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        if let Some(prev) = self.previous.text.as_deref() {
            drop(write_system_clipboard(prev));
        }
    }
}

/// Writes `content` into the host clipboard in plain text, Markdown-rendered HTML/RTF, or raw HTML.
pub fn write_rich_clipboard(content: &str, format: PasteFormat) -> Result<(), BackendError> {
    match format {
        PasteFormat::Text => write_system_clipboard(content),
        PasteFormat::Markdown => {
            let html = markdown_to_basic_html(content);
            write_html_clipboard(&html, content)
        }
        PasteFormat::Html => write_html_clipboard(content, content),
    }
}

fn write_html_clipboard(html: &str, plain_fallback: &str) -> Result<(), BackendError> {
    use std::io::Write as _;
    #[cfg(target_os = "macos")]
    {
        // Convert HTML to RTF using macOS's built-in `textutil`, feeding stdin on a helper thread so
        // payloads >64 KiB cannot deadlock the stdout pipe before `wait_with_output()`.
        if let Ok(mut tu) = std::process::Command::new("/usr/bin/textutil")
            .args(["-stdin", "-format", "html", "-convert", "rtf", "-stdout"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            let writer = tu.stdin.take().map(|mut stdin| {
                let bytes = html.as_bytes().to_vec();
                std::thread::spawn(move || {
                    drop(stdin.write_all(&bytes));
                })
            });
            let out_res = tu.wait_with_output();
            if let Some(handle) = writer {
                drop(handle.join());
            }
            if let Ok(out) = out_res
                && out.status.success()
                && !out.stdout.is_empty()
                && let Ok(mut pb) = std::process::Command::new("/usr/bin/pbcopy")
                    .args(["-Prefer", "rtf"])
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
            {
                if let Some(mut stdin) = pb.stdin.take() {
                    drop(stdin.write_all(&out.stdout));
                }
                if pb.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        write_system_clipboard(plain_fallback)
    }
    #[cfg(target_os = "linux")]
    {
        let prefer_x11 = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
            && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty());
        let candidates: &[(&str, &[&str])] = if prefer_x11 {
            &[
                ("xclip", &["-selection", "clipboard", "-t", "text/html"]),
                ("wl-copy", &["--type", "text/html"]),
            ]
        } else {
            &[
                ("wl-copy", &["--type", "text/html"]),
                ("xclip", &["-selection", "clipboard", "-t", "text/html"]),
            ]
        };
        for &(bin, args) in candidates {
            if let Ok(mut child) = std::process::Command::new(bin)
                .args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    drop(stdin.write_all(html.as_bytes()));
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        write_system_clipboard(plain_fallback)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = html;
        write_system_clipboard(plain_fallback)
    }
}

/// Minimal dependency-free Markdown -> HTML converter for `PasteFormat::Markdown`.
#[must_use]
pub fn markdown_to_basic_html(markdown: &str) -> String {
    fn escape_html(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }
    fn inline(s: &str) -> String {
        let mut out = String::new();
        let chars: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if i + 1 < chars.len()
                && chars[i] == '*'
                && chars[i + 1] == '*'
                && let Some(end) = (i + 2..chars.len().saturating_sub(1))
                    .find(|&j| chars[j] == '*' && chars[j + 1] == '*')
            {
                let inner: String = chars[i + 2..end].iter().collect();
                out.push_str("<strong>");
                out.push_str(&escape_html(&inner));
                out.push_str("</strong>");
                i = end + 2;
                continue;
            }
            if chars[i] == '`'
                && let Some(end) = (i + 1..chars.len()).find(|&j| chars[j] == '`')
            {
                let inner: String = chars[i + 1..end].iter().collect();
                out.push_str("<code>");
                out.push_str(&escape_html(&inner));
                out.push_str("</code>");
                i = end + 1;
                continue;
            }
            match chars[i] {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                c => out.push(c),
            }
            i += 1;
        }
        out
    }

    let mut html = String::from("<!DOCTYPE html><html><meta charset=\"utf-8\"><body>");
    let mut in_ul = false;
    for raw_line in markdown.replace("\r\n", "\n").lines() {
        let line = raw_line.trim_end();
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            if !in_ul {
                html.push_str("<ul>");
                in_ul = true;
            }
            html.push_str("<li>");
            html.push_str(&inline(item));
            html.push_str("</li>");
            continue;
        }
        if in_ul {
            html.push_str("</ul>");
            in_ul = false;
        }
        if let Some(h) = line.strip_prefix("### ") {
            html.push_str("<h3>");
            html.push_str(&inline(h));
            html.push_str("</h3>");
        } else if let Some(h) = line.strip_prefix("## ") {
            html.push_str("<h2>");
            html.push_str(&inline(h));
            html.push_str("</h2>");
        } else if let Some(h) = line.strip_prefix("# ") {
            html.push_str("<h1>");
            html.push_str(&inline(h));
            html.push_str("</h1>");
        } else if line.is_empty() {
            html.push_str("<br>");
        } else {
            html.push_str("<p>");
            html.push_str(&inline(line));
            html.push_str("</p>");
        }
    }
    if in_ul {
        html.push_str("</ul>");
    }
    html.push_str("</body></html>");
    html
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
                subrole: None,
                text_preview: None,
                is_main: false,
                onscreen: true,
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
                subrole: None,
                text_preview: None,
                is_main: true,
                onscreen: true,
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
