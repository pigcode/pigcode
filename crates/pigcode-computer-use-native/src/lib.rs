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
    read_system_clipboard_for_display(None)
}

fn read_system_clipboard_for_display(display: Option<&str>) -> Result<String, BackendError> {
    #[cfg(not(target_os = "linux"))]
    let _ = display;

    #[cfg(target_os = "macos")]
    {
        Ok(macos_pasteboard::read_plain_text().unwrap_or_default())
    }
    #[cfg(target_os = "windows")]
    {
        win32_clipboard::read_plain_text()
    }
    #[cfg(target_os = "linux")]
    {
        let force_x11 = display.is_some();
        let prefer_x11 = force_x11
            || (std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
                && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()));
        let candidates: &[(&str, &[&str])] = if force_x11 {
            &[
                ("xclip", &["-selection", "clipboard", "-o"]),
                ("xsel", &["--clipboard", "--output"]),
            ]
        } else if prefer_x11 {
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
            let mut cmd = std::process::Command::new(bin);
            cmd.args(args);
            if let Some(d) = display {
                cmd.env("DISPLAY", d).env_remove("WAYLAND_DISPLAY");
            }
            if let Ok(out) = cmd.output()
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
        Err(BackendError::Execution(
            "clipboard unsupported on this OS".into(),
        ))
    }
}

/// Writes UTF-8 plain text into the host OS clipboard (aligned with `cc-haha` `write_clipboard`).
pub fn write_system_clipboard(text: &str) -> Result<(), BackendError> {
    write_system_clipboard_for_display(text, None)
}

fn write_system_clipboard_for_display(
    text: &str,
    display: Option<&str>,
) -> Result<(), BackendError> {
    #[cfg(not(target_os = "linux"))]
    let _ = display;

    #[cfg(target_os = "macos")]
    {
        macos_pasteboard::write_payload(text, None, false).map(|_| ())
    }
    #[cfg(target_os = "windows")]
    {
        win32_clipboard::write_plain_text(text, false).map(|_| ())
    }
    #[cfg(target_os = "linux")]
    {
        use std::io::Write as _;
        let force_x11 = display.is_some();
        let prefer_x11 = force_x11
            || (std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
                && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()));
        let candidates: &[(&str, &[&str])] = if force_x11 {
            &[
                ("xclip", &["-selection", "clipboard"]),
                ("xsel", &["--clipboard", "--input"]),
            ]
        } else if prefer_x11 {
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
            let mut cmd = std::process::Command::new(bin);
            cmd.args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if let Some(d) = display {
                cmd.env("DISPLAY", d).env_remove("WAYLAND_DISPLAY");
            }
            if let Ok(mut child) = cmd.spawn() {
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
        Err(BackendError::Execution(
            "clipboard unsupported on this OS".into(),
        ))
    }
}

#[cfg(target_os = "macos")]
mod macos_pasteboard {
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSString};
    use pigcode_computer_use::BackendError;

    const MAX_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
    const UTF8_TEXT_UTI: &str = "public.utf8-plain-text";
    const RTF_UTI: &str = "public.rtf";
    const TRANSIENT_TYPE: &str = "org.nspasteboard.TransientType";
    const AUTO_GENERATED_TYPE: &str = "org.nspasteboard.AutoGeneratedType";

    #[derive(Debug, Clone)]
    pub(crate) struct PasteboardSnapshot {
        pub(crate) items: Vec<Vec<(String, Vec<u8>)>>,
        pub(crate) complete: bool,
    }

    pub(crate) fn read_plain_text() -> Option<String> {
        objc2::rc::autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let uti = NSString::from_str(UTF8_TEXT_UTI);
            pb.stringForType(&uti).map(|s| s.to_string())
        })
    }

    pub(crate) fn snapshot_all() -> PasteboardSnapshot {
        objc2::rc::autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            let Some(pb_items) = pb.pasteboardItems() else {
                return PasteboardSnapshot {
                    items: Vec::new(),
                    complete: true,
                };
            };
            let mut total_bytes = 0usize;
            let mut complete = true;
            let mut items = Vec::with_capacity(pb_items.len());
            for item in pb_items.iter() {
                let types = item.types();
                let mut pairs = Vec::with_capacity(types.len());
                for ty in types.iter() {
                    if let Some(data) = item.dataForType(&ty) {
                        let bytes = data.to_vec();
                        if total_bytes.saturating_add(bytes.len()) > MAX_SNAPSHOT_BYTES {
                            complete = false;
                            break;
                        }
                        total_bytes = total_bytes.saturating_add(bytes.len());
                        pairs.push((ty.to_string(), bytes));
                    }
                }
                if !pairs.is_empty() {
                    items.push(pairs);
                }
                if !complete {
                    break;
                }
            }
            PasteboardSnapshot { items, complete }
        })
    }

    pub(crate) fn write_payload(
        plain: &str,
        rtf: Option<&[u8]>,
        transient: bool,
    ) -> Result<isize, BackendError> {
        objc2::rc::autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            pb.clearContents();
            let item = NSPasteboardItem::new();
            let text_uti = NSString::from_str(UTF8_TEXT_UTI);
            let text_val = NSString::from_str(plain);
            let _ = item.setString_forType(&text_val, &text_uti);
            if let Some(rtf_bytes) = rtf {
                let rtf_uti = NSString::from_str(RTF_UTI);
                let rtf_data = NSData::with_bytes(rtf_bytes);
                let _ = item.setData_forType(&rtf_data, &rtf_uti);
            }
            if transient {
                let empty = NSData::with_bytes(&[]);
                let transient_uti = NSString::from_str(TRANSIENT_TYPE);
                let auto_uti = NSString::from_str(AUTO_GENERATED_TYPE);
                let _ = item.setData_forType(&empty, &transient_uti);
                let _ = item.setData_forType(&empty, &auto_uti);
            }
            let obj: Retained<ProtocolObject<dyn NSPasteboardWriting>> =
                ProtocolObject::from_retained(item);
            let arr = NSArray::from_retained_slice(&[obj]);
            if !pb.writeObjects(&arr) {
                return Err(BackendError::Execution(
                    "macOS NSPasteboard 写入剪贴板失败".into(),
                ));
            }
            Ok(pb.changeCount())
        })
    }

    pub(crate) fn restore_if_unchanged(
        snapshot: &PasteboardSnapshot,
        expected_change_count: isize,
    ) {
        if !snapshot.complete {
            return;
        }
        objc2::rc::autoreleasepool(|_| {
            let pb = NSPasteboard::generalPasteboard();
            if pb.changeCount() != expected_change_count {
                return;
            }
            pb.clearContents();
            if snapshot.items.is_empty() {
                return;
            }
            let mut objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
                Vec::with_capacity(snapshot.items.len());
            for pairs in &snapshot.items {
                let item = NSPasteboardItem::new();
                for (ty, bytes) in pairs {
                    let uti = NSString::from_str(ty);
                    let data = NSData::with_bytes(bytes);
                    let _ = item.setData_forType(&data, &uti);
                }
                objects.push(ProtocolObject::from_retained(item));
            }
            let arr = NSArray::from_retained_slice(&objects);
            let _ = pb.writeObjects(&arr);
        });
    }
}

#[cfg(target_os = "windows")]
mod win32_clipboard {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr;
    use std::time::Duration;

    use pigcode_computer_use::BackendError;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;

    struct OpenClipboardGuard;

    impl OpenClipboardGuard {
        fn open() -> Result<Self, BackendError> {
            for _ in 0..15 {
                // SAFETY: acquires global clipboard ownership without an HWND owner.
                if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                    return Ok(Self);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(BackendError::Execution(
                "Windows OpenClipboard 失败（剪贴板正被其他进程占用）".into(),
            ))
        }
    }

    impl Drop for OpenClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: balances the successful `OpenClipboard` in `Self::open`.
            unsafe {
                CloseClipboard();
            }
        }
    }

    fn alloc_moveable_bytes(bytes: &[u8]) -> Result<*mut core::ffi::c_void, BackendError> {
        // SAFETY: allocates a GMEM_MOVEABLE buffer and copies `bytes` into it before unlocking.
        unsafe {
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
            if hmem.is_null() {
                return Err(BackendError::Execution("GlobalAlloc 失败".into()));
            }
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                GlobalFree(hmem);
                return Err(BackendError::Execution("GlobalLock 失败".into()));
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            GlobalUnlock(hmem);
            Ok(hmem)
        }
    }

    fn set_transient_dword_marker(name: &str) {
        let mut wide: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().collect();
        wide.push(0);
        // SAFETY: registers standard Windows clipboard privacy format and writes DWORD 0.
        unsafe {
            let fmt = RegisterClipboardFormatW(wide.as_ptr());
            if fmt == 0 {
                return;
            }
            if let Ok(hmem) = alloc_moveable_bytes(&0u32.to_ne_bytes())
                && SetClipboardData(fmt, hmem).is_null()
            {
                GlobalFree(hmem);
            }
        }
    }

    pub(crate) fn read_plain_text() -> Result<String, BackendError> {
        let _guard = OpenClipboardGuard::open()?;
        // SAFETY: `OpenClipboardGuard` holds clipboard ownership for the duration of the lock.
        unsafe {
            let hmem = GetClipboardData(u32::from(CF_UNICODETEXT));
            if hmem.is_null() {
                return Ok(String::new());
            }
            let max_units = GlobalSize(hmem) / 2;
            if max_units == 0 {
                return Ok(String::new());
            }
            let ptr = GlobalLock(hmem).cast::<u16>();
            if ptr.is_null() {
                return Err(BackendError::Execution("GlobalLock 读取剪贴板失败".into()));
            }
            let slice = std::slice::from_raw_parts(ptr, max_units);
            let len = slice.iter().position(|&u| u == 0).unwrap_or(slice.len());
            let text = OsString::from_wide(&slice[..len])
                .to_string_lossy()
                .into_owned();
            GlobalUnlock(hmem);
            Ok(text)
        }
    }

    pub(crate) fn write_plain_text(text: &str, transient: bool) -> Result<u32, BackendError> {
        let mut wide: Vec<u16> = std::ffi::OsStr::new(text).encode_wide().collect();
        wide.push(0);
        let byte_len = wide.len().saturating_mul(2);
        let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), byte_len) };
        let hmem = alloc_moveable_bytes(bytes)?;
        {
            let _guard = match OpenClipboardGuard::open() {
                Ok(g) => g,
                Err(err) => {
                    unsafe {
                        GlobalFree(hmem);
                    }
                    return Err(err);
                }
            };
            // SAFETY: owns clipboard via `OpenClipboardGuard`; OS takes ownership of `hmem` on success.
            unsafe {
                if EmptyClipboard() == 0 {
                    GlobalFree(hmem);
                    return Err(BackendError::Execution(
                        "Windows EmptyClipboard 失败".into(),
                    ));
                }
                if SetClipboardData(u32::from(CF_UNICODETEXT), hmem).is_null() {
                    GlobalFree(hmem);
                    return Err(BackendError::Execution(
                        "Windows SetClipboardData 失败".into(),
                    ));
                }
            }
            if transient {
                set_transient_dword_marker("ExcludeClipboardContentFromMonitorProcessing");
                set_transient_dword_marker("CanIncludeInClipboardHistory");
            }
        }
        Ok(unsafe { GetClipboardSequenceNumber() })
    }

    pub(crate) fn current_sequence() -> u32 {
        // SAFETY: pure Win32 sequence counter query.
        unsafe { GetClipboardSequenceNumber() }
    }
}

/// Snapshot of the host clipboard so [`ClipboardGuard`] can restore the user's previous clipboard
/// immediately after a [`pigcode_computer_use::ComputerAction::Paste`] finishes.
#[derive(Debug, Clone)]
pub struct ClipboardSnapshot {
    #[cfg(target_os = "macos")]
    macos: macos_pasteboard::PasteboardSnapshot,
    #[cfg(not(target_os = "macos"))]
    text: Option<String>,
}

/// RAII guard that snapshots the host clipboard, writes formatted paste payload, and restores the
/// user's original clipboard content on drop (even if paste fails midway), without clobbering
/// concurrent user copies.
pub struct ClipboardGuard {
    previous: ClipboardSnapshot,
    #[cfg(target_os = "macos")]
    expected_change_count: isize,
    #[cfg(target_os = "windows")]
    expected_seq: u32,
    #[cfg(target_os = "linux")]
    display: Option<String>,
}

impl ClipboardGuard {
    /// Captures the current clipboard and replaces it with `content` formatted per `format`.
    pub fn swap_for_paste(content: &str, format: PasteFormat) -> Result<Self, BackendError> {
        Self::swap_for_paste_for_display(content, format, None)
    }

    /// Display-scoped clipboard swap (used by Linux isolated `Xvfb` sessions so the host Wayland
    /// clipboard is never touched).
    pub fn swap_for_paste_for_display(
        content: &str,
        format: PasteFormat,
        display: Option<&str>,
    ) -> Result<Self, BackendError> {
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            let previous = ClipboardSnapshot {
                macos: macos_pasteboard::snapshot_all(),
            };
            let expected_change_count = write_rich_clipboard_macos(content, format, true)?;
            Ok(Self {
                previous,
                expected_change_count,
            })
        }
        #[cfg(target_os = "windows")]
        {
            let _ = (display, format);
            let previous = ClipboardSnapshot {
                text: win32_clipboard::read_plain_text().ok(),
            };
            let expected_seq = win32_clipboard::write_plain_text(content, true)?;
            Ok(Self {
                previous,
                expected_seq,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let previous = ClipboardSnapshot {
                text: read_system_clipboard_for_display(display).ok(),
            };
            write_rich_clipboard_for_display(content, format, display)?;
            Ok(Self {
                previous,
                display: display.map(str::to_owned),
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (content, format, display);
            Err(BackendError::Execution(
                "clipboard unsupported on this OS".into(),
            ))
        }
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            macos_pasteboard::restore_if_unchanged(
                &self.previous.macos,
                self.expected_change_count,
            );
        }
        #[cfg(target_os = "windows")]
        {
            if win32_clipboard::current_sequence() == self.expected_seq
                && let Some(prev) = self.previous.text.as_deref()
            {
                drop(win32_clipboard::write_plain_text(prev, false));
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(prev) = self.previous.text.as_deref() {
                drop(write_system_clipboard_for_display(
                    prev,
                    self.display.as_deref(),
                ));
            }
        }
    }
}

/// Strips active/external-resource HTML constructs before feeding untrusted HTML into OS rich-text
/// converters (such as macOS `/usr/bin/textutil`, which otherwise fetches external `src`/`href`
/// URLs or local `file://` resources).
#[must_use]
pub fn sanitize_html_for_clipboard(raw_html: &str) -> String {
    fn strip_paired_tag(input: &str, tag: &str) -> String {
        let lower = input.to_ascii_lowercase();
        let open_needle = format!("<{tag}");
        let close_needle = format!("</{tag}>");
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0usize;
        while cursor < input.len() {
            if let Some(rel_start) = lower[cursor..].find(&open_needle) {
                let start = cursor + rel_start;
                let after = start + open_needle.len();
                let is_tag_boundary = lower
                    .as_bytes()
                    .get(after)
                    .is_none_or(|b| b.is_ascii_whitespace() || matches!(*b, b'>' | b'/'));
                if !is_tag_boundary {
                    out.push_str(&input[cursor..after]);
                    cursor = after;
                    continue;
                }
                out.push_str(&input[cursor..start]);
                if let Some(rel_end) = lower[after..].find(&close_needle) {
                    cursor = after + rel_end + close_needle.len();
                } else if let Some(rel_gt) = lower[after..].find('>') {
                    cursor = after + rel_gt + 1;
                } else {
                    cursor = input.len();
                }
            } else {
                out.push_str(&input[cursor..]);
                break;
            }
        }
        out
    }

    fn strip_void_tag(input: &str, tag: &str) -> String {
        let lower = input.to_ascii_lowercase();
        let open_needle = format!("<{tag}");
        let mut out = String::with_capacity(input.len());
        let mut cursor = 0usize;
        while cursor < input.len() {
            if let Some(rel_start) = lower[cursor..].find(&open_needle) {
                let start = cursor + rel_start;
                let after = start + open_needle.len();
                let is_tag_boundary = lower
                    .as_bytes()
                    .get(after)
                    .is_none_or(|b| b.is_ascii_whitespace() || matches!(*b, b'>' | b'/'));
                if !is_tag_boundary {
                    out.push_str(&input[cursor..after]);
                    cursor = after;
                    continue;
                }
                out.push_str(&input[cursor..start]);
                if let Some(rel_gt) = lower[after..].find('>') {
                    cursor = after + rel_gt + 1;
                } else {
                    cursor = input.len();
                }
            } else {
                out.push_str(&input[cursor..]);
                break;
            }
        }
        out
    }

    let mut clean = raw_html.to_owned();
    for paired in [
        "script", "iframe", "object", "style", "svg", "math", "applet",
    ] {
        clean = strip_paired_tag(&clean, paired);
    }
    for void_tag in [
        "img", "embed", "link", "meta", "base", "source", "track", "audio", "video",
    ] {
        clean = strip_void_tag(&clean, void_tag);
    }
    // Neutralize inline CSS `url(...)` and `@import` references inside remaining style attributes.
    let lower = clean.to_ascii_lowercase();
    if lower.contains("url(") || lower.contains("@import") {
        let mut scrubbed = String::with_capacity(clean.len());
        let mut i = 0usize;
        while i < clean.len() {
            if lower[i..].starts_with("url(") {
                scrubbed.push_str("none(");
                i += 4;
            } else if lower[i..].starts_with("@import") {
                scrubbed.push_str("/*blocked*/");
                i += 7;
            } else {
                let ch = clean[i..].chars().next().unwrap_or(' ');
                scrubbed.push(ch);
                i += ch.len_utf8();
            }
        }
        clean = scrubbed;
    }
    clean
}

#[cfg(target_os = "macos")]
fn convert_html_to_rtf_macos(html: &str) -> Option<Vec<u8>> {
    use std::io::{Read as _, Write as _};
    use std::time::{Duration, Instant};

    let sanitized = sanitize_html_for_clipboard(html);
    let mut tu = std::process::Command::new("/usr/bin/textutil")
        .args(["-stdin", "-format", "html", "-convert", "rtf", "-stdout"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let writer = tu.stdin.take().map(|mut stdin| {
        let bytes = sanitized.into_bytes();
        std::thread::spawn(move || {
            drop(stdin.write_all(&bytes));
        })
    });
    let reader = tu.stdout.take().map(|mut stdout| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            drop(stdout.read_to_end(&mut buf));
            buf
        })
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match tu.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                drop(tu.kill());
                drop(tu.wait());
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => {
                drop(tu.kill());
                drop(tu.wait());
                break None;
            }
        }
    };
    if let Some(handle) = writer {
        drop(handle.join());
    }
    let stdout_bytes = reader.and_then(|h| h.join().ok()).unwrap_or_default();
    if status.is_some_and(|s| s.success()) && !stdout_bytes.is_empty() {
        Some(stdout_bytes)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn write_rich_clipboard_macos(
    content: &str,
    format: PasteFormat,
    transient: bool,
) -> Result<isize, BackendError> {
    match format {
        PasteFormat::Text => macos_pasteboard::write_payload(content, None, transient),
        PasteFormat::Markdown => {
            let html = markdown_to_basic_html(content);
            let rtf = convert_html_to_rtf_macos(&html);
            macos_pasteboard::write_payload(content, rtf.as_deref(), transient)
        }
        PasteFormat::Html => {
            let rtf = convert_html_to_rtf_macos(content);
            macos_pasteboard::write_payload(content, rtf.as_deref(), transient)
        }
    }
}

/// Writes `content` into the host clipboard in plain text, Markdown-rendered HTML/RTF, or raw HTML.
pub fn write_rich_clipboard(content: &str, format: PasteFormat) -> Result<(), BackendError> {
    write_rich_clipboard_for_display(content, format, None)
}

fn write_rich_clipboard_for_display(
    content: &str,
    format: PasteFormat,
    display: Option<&str>,
) -> Result<(), BackendError> {
    #[cfg(target_os = "macos")]
    {
        let _ = display;
        write_rich_clipboard_macos(content, format, false).map(|_| ())
    }
    #[cfg(not(target_os = "macos"))]
    {
        match format {
            PasteFormat::Text => write_system_clipboard_for_display(content, display),
            PasteFormat::Markdown => {
                let html = markdown_to_basic_html(content);
                write_html_clipboard_for_display(&html, content, display)
            }
            PasteFormat::Html => {
                let html = sanitize_html_for_clipboard(content);
                write_html_clipboard_for_display(&html, content, display)
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn write_html_clipboard_for_display(
    html: &str,
    plain_fallback: &str,
    display: Option<&str>,
) -> Result<(), BackendError> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Write as _;
        let force_x11 = display.is_some();
        let prefer_x11 = force_x11
            || (std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
                && std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()));
        let candidates: &[(&str, &[&str])] = if force_x11 {
            &[("xclip", &["-selection", "clipboard", "-t", "text/html"])]
        } else if prefer_x11 {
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
            let mut cmd = std::process::Command::new(bin);
            cmd.args(args)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            if let Some(d) = display {
                cmd.env("DISPLAY", d).env_remove("WAYLAND_DISPLAY");
            }
            if let Ok(mut child) = cmd.spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    drop(stdin.write_all(html.as_bytes()));
                }
                if child.wait().is_ok_and(|s| s.success()) {
                    return Ok(());
                }
            }
        }
        write_system_clipboard_for_display(plain_fallback, display)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = html;
        write_system_clipboard_for_display(plain_fallback, display)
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
    let bx0 = i64::from(bounds.x);
    let by0 = i64::from(bounds.y);
    let bx1 = bx0.saturating_add(i64::from(bounds.width));
    let by1 = by0.saturating_add(i64::from(bounds.height));
    let dx = i64::from(display.origin_x);
    let dy = i64::from(display.origin_y);

    let rel_x0 = ((bx0 - dx) as f64 * scale_x).floor();
    let rel_y0 = ((by0 - dy) as f64 * scale_y).floor();
    let rel_x1 = ((bx1 - dx) as f64 * scale_x).ceil();
    let rel_y1 = ((by1 - dy) as f64 * scale_y).ceil();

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
