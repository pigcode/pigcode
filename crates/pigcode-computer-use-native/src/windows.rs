//! Native Windows Computer Use driver built on Microsoft `windows-sys` (`MIT OR Apache-2.0`).
//!
//! Capabilities:
//! - UIPI / UAC elevation readiness check (`OpenProcessToken` + `TokenElevation`) and
//!   Per-Monitor v2 DPI query (`EnumDisplayMonitors` + `GetDpiForMonitor`).
//! - Top-level window enumeration (`EnumWindows` + `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)`)
//!   with **Authenticode signature verification** (`WinVerifyTrust` / `WINTRUST_ACTION_GENERIC_VERIFY_V2`)
//!   and UWP/Packaged App `GetApplicationUserModelId` (AUMID).
//! - Background single-window capture via `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT)` and
//!   virtual-desktop `BitBlt` capture with automatic BGRA->RGBA conversion & sensitive-window redaction.
//! - Multi-monitor negative-coordinate `SendInput` (`MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`,
//!   `KEYEVENTF_UNICODE` for full CJK input, `dwExtraInfo = synthetic_event_magic`).

use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;
use std::time::Duration;

use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::geometry::{VirtualDesktopBounds, global_to_windows_sendinput_abs};
use pigcode_computer_use::{
    AppIdentity, AxNode, BackendError, ComputerAction, DisplayInfo, ExecutionTier, MouseButton,
    PermissionState, PermissionStatus, PlatformBackend, PolicyEngine, RectI32, ScrollDirection,
    TargetContext, WindowInfo,
};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW,
    HDC, HMONITOR, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WinVerifyTrust,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows_sys::Win32::Storage::Xps::PrintWindow;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_LWIN, VK_MENU, VK_RETURN,
    VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE,
    SetForegroundWindow, ShowWindow,
};
use windows_sys::core::BOOL;

use crate::{ExcludedWindowRegistry, compute_sensitive_rects};

const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const WHEEL_DELTA: i32 = 120;

/// Concrete Windows [`PlatformBackend`].
pub struct WindowsNativeBackend {
    excluded: ExcludedWindowRegistry,
}

impl WindowsNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        Self { excluded }
    }

    fn list_displays_sync(&self) -> Result<Vec<DisplayInfo>, BackendError> {
        let mut displays: Vec<DisplayInfo> = Vec::new();
        // SAFETY: `EnumDisplayMonitors` synchronously invokes `enum_monitor_cb` with pointer to `displays`.
        unsafe extern "system" fn enum_monitor_cb(
            hmon: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let out = unsafe { &mut *(lparam as *mut Vec<DisplayInfo>) };
            let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            // The API writes the full MONITORINFOEXW when cbSize requests it.
            if unsafe { GetMonitorInfoW(hmon, (&raw mut info).cast()) } == 0 {
                return 1;
            }
            let r = info.monitorInfo.rcMonitor;
            let pw = (r.right - r.left).max(1) as u32;
            let ph = (r.bottom - r.top).max(1) as u32;
            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
            let scale = f64::from(dpi_x.max(96)) / 96.0;
            let lw = (f64::from(pw) / scale).round().max(1.0) as u32;
            let lh = (f64::from(ph) / scale).round().max(1.0) as u32;
            let is_primary = (info.monitorInfo.dwFlags & 1) != 0;
            out.push(DisplayInfo {
                id: format!("monitor_{}", out.len()),
                name: if is_primary {
                    "主显示器".to_owned()
                } else {
                    format!("显示器 {}", out.len() + 1)
                },
                origin_x: r.left,
                origin_y: r.top,
                logical_width: lw,
                logical_height: lh,
                physical_width: pw,
                physical_height: ph,
                scale_factor: scale,
                is_primary,
            });
            1
        }

        unsafe {
            EnumDisplayMonitors(
                ptr::null_mut(),
                ptr::null(),
                Some(enum_monitor_cb),
                (&mut displays as *mut Vec<DisplayInfo>) as LPARAM,
            );
        }
        Ok(displays)
    }

    fn list_windows_sync(&self) -> Result<Vec<WindowInfo>, BackendError> {
        struct EnumCtx<'a> {
            fg: HWND,
            my_pid: u32,
            excluded: &'a ExcludedWindowRegistry,
            out: Vec<WindowInfo>,
        }
        let mut ctx = EnumCtx {
            // SAFETY: pure Win32 foreground handle query.
            fg: unsafe { GetForegroundWindow() },
            my_pid: std::process::id(),
            excluded: &self.excluded,
            out: Vec::new(),
        };

        unsafe extern "system" fn enum_win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam as *mut EnumCtx<'_>) };
            if unsafe { IsWindowVisible(hwnd) } == 0 {
                return 1;
            }
            let title_len = unsafe { GetWindowTextLengthW(hwnd) };
            if title_len <= 0 {
                return 1;
            }
            let mut title_buf = vec![0u16; (title_len + 1) as usize];
            let copied =
                unsafe { GetWindowTextW(hwnd, title_buf.as_mut_ptr(), title_buf.len() as i32) };
            let title = OsString::from_wide(&title_buf[..copied.max(0) as usize])
                .to_string_lossy()
                .into_owned();
            if title.trim().is_empty() {
                return 1;
            }

            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let dwm_ok = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&mut rect as *mut RECT).cast(),
                    std::mem::size_of::<RECT>() as u32,
                )
            } == 0;
            if !dwm_ok {
                unsafe {
                    GetWindowRect(hwnd, &mut rect);
                }
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            if width < 10 || height < 10 {
                return 1;
            }

            let mut pid: u32 = 0;
            unsafe {
                GetWindowThreadProcessId(hwnd, &mut pid);
            }
            let (exe_path, aumid, authenticode_verified) = inspect_win32_process(pid);
            let original_filename = exe_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|s| s.to_string_lossy().into_owned());
            let app_name = exe_path
                .as_deref()
                .and_then(|p| Path::new(p).file_stem())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| title.clone());
            let identity = if let Some(aumid_val) = aumid {
                AppIdentity::WindowsMsix { aumid: aumid_val }
            } else {
                AppIdentity::WindowsExe {
                    publisher_name: None,
                    product_name: Some(app_name.clone()),
                    original_filename,
                    signature_verified: authenticode_verified,
                    signature_tampered: false,
                }
            };
            let wid_num = hwnd as usize as u64;
            let is_sensitive_excluded = pid == ctx.my_pid
                || ctx.excluded.contains(wid_num)
                || PolicyEngine::hard_block_reason(&identity).is_some();

            ctx.out.push(WindowInfo {
                window_id: wid_num.to_string(),
                pid,
                title,
                app_name,
                identity,
                bounds: RectI32::new(rect.left, rect.top, width as u32, height as u32),
                is_focused: hwnd == ctx.fg,
                is_minimized: unsafe { IsIconic(hwnd) } != 0,
                is_sensitive_excluded,
            });
            1
        }

        // SAFETY: synchronous Win32 window enumeration borrowing `ctx` on stack.
        unsafe {
            EnumWindows(Some(enum_win_cb), (&mut ctx as *mut EnumCtx<'_>) as LPARAM);
        }
        Ok(ctx.out)
    }

    fn capture_rgba_sync(&self, window_id: Option<&str>) -> Result<RawCaptureFrame, BackendError> {
        let windows = self.list_windows_sync().unwrap_or_default();
        if let Some(wid_str) = window_id {
            let wid_num = wid_str
                .parse::<u64>()
                .map_err(|_| BackendError::NotFound(format!("invalid HWND `{wid_str}`")))?;
            if self.excluded.contains(wid_num) {
                return Err(BackendError::PermissionDenied(
                    "拒绝截取 Pigcode 自身窗口（防自拍递归保护）".to_owned(),
                ));
            }
            let hwnd = wid_num as usize as HWND;
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: queries target window bounding rectangle.
            unsafe {
                GetWindowRect(hwnd, &mut rect);
            }
            let w = (rect.right - rect.left).max(1) as u32;
            let h = (rect.bottom - rect.top).max(1) as u32;
            let rgba = capture_hwnd_print_window(hwnd, w, h)?;
            return Ok(RawCaptureFrame {
                width: w,
                height: h,
                rgba,
                display: DisplayInfo {
                    id: format!("hwnd_{wid_num}"),
                    name: wid_str.to_owned(),
                    origin_x: rect.left,
                    origin_y: rect.top,
                    logical_width: w,
                    logical_height: h,
                    physical_width: w,
                    physical_height: h,
                    scale_factor: 1.0,
                    is_primary: false,
                },
                sensitive_rects: Vec::new(),
            });
        }

        // SAFETY: pure Win32 virtual desktop metric queries.
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1) as u32,
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1) as u32,
            )
        };
        let rgba = capture_virtual_desktop_bitblt(vx, vy, vw, vh)?;
        let display = DisplayInfo {
            id: "virtual_desktop".to_owned(),
            name: "Windows 虚拟桌面".to_owned(),
            origin_x: vx,
            origin_y: vy,
            logical_width: vw,
            logical_height: vh,
            physical_width: vw,
            physical_height: vh,
            scale_factor: 1.0,
            is_primary: true,
        };
        let sensitive_rects = compute_sensitive_rects(&windows, &display, vw, vh);
        Ok(RawCaptureFrame {
            width: vw,
            height: vh,
            rgba,
            display,
            sensitive_rects,
        })
    }

    fn execute_action_sync(
        &self,
        action: &ComputerAction,
        magic: u64,
    ) -> Result<String, BackendError> {
        let extra = magic as usize;
        match action {
            ComputerAction::MouseMove { coordinate } => {
                send_mouse_abs(coordinate[0], coordinate[1], MOUSEEVENTF_MOVE, 0, extra)?;
                Ok(format!("moved to ({}, {})", coordinate[0], coordinate[1]))
            }
            ComputerAction::Click {
                button,
                coordinate,
                clicks,
                ..
            } => {
                let (x, y) = match coordinate {
                    Some([cx, cy]) => (*cx, *cy),
                    None => current_cursor_pos()?,
                };
                let (down, up) = match button {
                    MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                    MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                    MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
                };
                let count = (*clicks).clamp(1, 3);
                for _ in 0..count {
                    send_mouse_abs(x, y, MOUSEEVENTF_MOVE | down, 0, extra)?;
                    send_mouse_abs(x, y, up, 0, extra)?;
                }
                Ok(format!("clicked {button:?} x{count} at ({x}, {y})"))
            }
            ComputerAction::MouseDown { button } => {
                let (x, y) = current_cursor_pos()?;
                let down = match button {
                    MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
                    MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
                    MouseButton::Middle => MOUSEEVENTF_MIDDLEDOWN,
                };
                send_mouse_abs(x, y, down, 0, extra)?;
                Ok(format!("mouse_down {button:?}"))
            }
            ComputerAction::MouseUp { button } => {
                let (x, y) = current_cursor_pos()?;
                let up = match button {
                    MouseButton::Left => MOUSEEVENTF_LEFTUP,
                    MouseButton::Right => MOUSEEVENTF_RIGHTUP,
                    MouseButton::Middle => MOUSEEVENTF_MIDDLEUP,
                };
                send_mouse_abs(x, y, up, 0, extra)?;
                Ok(format!("mouse_up {button:?}"))
            }
            ComputerAction::Drag { start, end, .. } => {
                send_mouse_abs(
                    start[0],
                    start[1],
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_LEFTDOWN,
                    0,
                    extra,
                )?;
                send_mouse_abs(end[0], end[1], MOUSEEVENTF_MOVE, 0, extra)?;
                send_mouse_abs(end[0], end[1], MOUSEEVENTF_LEFTUP, 0, extra)?;
                Ok(format!(
                    "dragged ({}, {}) -> ({}, {})",
                    start[0], start[1], end[0], end[1]
                ))
            }
            ComputerAction::Scroll {
                direction,
                amount,
                coordinate,
                ..
            } => {
                let (x, y) = match coordinate {
                    Some([cx, cy]) => (*cx, *cy),
                    None => current_cursor_pos()?,
                };
                let delta = (*amount).abs().max(1) * WHEEL_DELTA;
                let (flags, data) = match direction {
                    ScrollDirection::Up => (MOUSEEVENTF_WHEEL, delta as u32),
                    ScrollDirection::Down => (MOUSEEVENTF_WHEEL, (-delta) as u32),
                    ScrollDirection::Right => (MOUSEEVENTF_HWHEEL, delta as u32),
                    ScrollDirection::Left => (MOUSEEVENTF_HWHEEL, (-delta) as u32),
                };
                send_mouse_abs(x, y, MOUSEEVENTF_MOVE | flags, data, extra)?;
                Ok(format!("scrolled {direction:?} {amount}"))
            }
            ComputerAction::Type { text } => {
                let mut inputs = Vec::new();
                for unit in text.encode_utf16() {
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: 0,
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE,
                                time: 0,
                                dwExtraInfo: extra,
                            },
                        },
                    });
                    inputs.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: 0,
                                wScan: unit,
                                dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                                time: 0,
                                dwExtraInfo: extra,
                            },
                        },
                    });
                }
                if !inputs.is_empty() {
                    // SAFETY: valid contiguous INPUT slice.
                    unsafe {
                        SendInput(
                            inputs.len() as u32,
                            inputs.as_ptr(),
                            std::mem::size_of::<INPUT>() as i32,
                        );
                    }
                }
                Ok(format!("typed {} chars", text.chars().count()))
            }
            ComputerAction::Key { combo, repeat } => {
                let (mods, vk) = parse_windows_key_combo(combo)?;
                let times = (*repeat).clamp(1, 20);
                for _ in 0..times {
                    send_vk_chord(&mods, vk, extra);
                }
                Ok(format!("pressed `{combo}` x{times}"))
            }
            ComputerAction::HoldKey { combo, duration_ms } => {
                let (mods, vk) = parse_windows_key_combo(combo)?;
                send_vk_slice(&mods, false, extra);
                send_vk_slice(&[vk], false, extra);
                std::thread::sleep(Duration::from_millis((*duration_ms).min(5_000)));
                send_vk_slice(&[vk], true, extra);
                send_vk_slice(&mods, true, extra);
                Ok(format!("held `{combo}` for {duration_ms}ms"))
            }
            ComputerAction::FocusApp { app } => {
                let q = app.trim().to_ascii_lowercase();
                let wins = self.list_windows_sync()?;
                let Some(win) = wins.into_iter().find(|w| {
                    !w.is_sensitive_excluded
                        && (w.app_name.to_ascii_lowercase().contains(&q)
                            || w.title.to_ascii_lowercase().contains(&q))
                }) else {
                    return Err(BackendError::NotFound(format!(
                        "未找到匹配 `{app}` 的可见窗口"
                    )));
                };
                let hwnd = win
                    .window_id
                    .parse::<usize>()
                    .map_err(|_| BackendError::Execution("invalid HWND".to_owned()))?
                    as HWND;
                // SAFETY: HWND came directly from EnumWindows.
                unsafe {
                    if IsIconic(hwnd) != 0 {
                        ShowWindow(hwnd, SW_RESTORE);
                    }
                    SetForegroundWindow(hwnd);
                }
                Ok(format!("focused `{}`", win.title))
            }
            ComputerAction::OpenApp { app } => {
                let trimmed = app.trim();
                if trimmed.is_empty()
                    || trimmed
                        .chars()
                        .any(|c| matches!(c, '\0' | '\n' | '\r' | '&' | '|' | ';'))
                {
                    return Err(BackendError::Execution(format!(
                        "invalid Windows app target `{app}`"
                    )));
                }
                std::process::Command::new("cmd")
                    .args(["/C", "start", "", trimmed])
                    .spawn()
                    .map_err(|e| BackendError::Execution(format!("start app failed: {e}")))?;
                Ok(format!("launched `{trimmed}`"))
            }
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                Ok(format!("waited {duration_ms}ms"))
            }
            other => Ok(format!("handled {}", other.kind_name())),
        }
    }
}

impl PlatformBackend for WindowsNativeBackend {
    fn execution_tier(&self) -> ExecutionTier {
        ExecutionTier::DirectHost
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            let elevated = is_process_elevated();
            let mut guidance = Vec::new();
            if !elevated {
                guidance.push(
                    "当前以标准用户权限运行，受 Windows UIPI 保护的管理员窗口将自动跳过。"
                        .to_owned(),
                );
            }
            Ok(PermissionStatus {
                os: "windows".to_owned(),
                screen_capture: PermissionState::Granted,
                accessibility: PermissionState::Granted,
                input_injection: PermissionState::Granted,
                recommended_tier: ExecutionTier::DirectHost,
                guidance,
            })
        })
    }

    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
        Box::pin(async { self.list_displays_sync() })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
        Box::pin(async { self.list_windows_sync() })
    }

    fn inspect_target(
        &self,
        coordinate: Option<[i32; 2]>,
    ) -> BoxFuture<'_, Result<TargetContext, BackendError>> {
        Box::pin(async move {
            let windows = self.list_windows_sync()?;
            let window = if let Some([x, y]) = coordinate {
                windows
                    .iter()
                    .find(|w| {
                        x >= w.bounds.x
                            && x < w.bounds.x.saturating_add(w.bounds.width as i32)
                            && y >= w.bounds.y
                            && y < w.bounds.y.saturating_add(w.bounds.height as i32)
                    })
                    .cloned()
            } else {
                windows.iter().find(|w| w.is_focused).cloned()
            };
            Ok(TargetContext {
                window,
                ..Default::default()
            })
        })
    }

    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.capture_rgba_sync(wid.as_deref()) })
    }

    fn ax_snapshot(
        &self,
        _window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            let (x, y) = current_cursor_pos()?;
            Ok([x, y])
        })
    }

    fn execute_action(
        &self,
        action: &ComputerAction,
        synthetic_event_magic: u64,
    ) -> BoxFuture<'_, Result<String, BackendError>> {
        let act = action.clone();
        Box::pin(async move { self.execute_action_sync(&act, synthetic_event_magic) })
    }
}

fn is_process_elevated() -> bool {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: queries current process elevation token and always closes handle.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut out_len: u32 = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&mut elev as *mut TOKEN_ELEVATION).cast(),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut out_len,
        );
        CloseHandle(token);
        ok != 0 && elev.TokenIsElevated != 0
    }
}

fn inspect_win32_process(pid: u32) -> (Option<String>, Option<String>, bool) {
    // SAFETY: opens process with limited query rights and always closes handle.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return (None, None, false);
    }

    let mut path_buf = vec![0u16; 1024];
    let mut path_len = path_buf.len() as u32;
    let exe_path = if unsafe {
        QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            path_buf.as_mut_ptr(),
            &mut path_len,
        )
    } != 0
    {
        Some(
            OsString::from_wide(&path_buf[..path_len as usize])
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };

    let mut aumid_len: u32 = 256;
    let mut aumid_buf = vec![0u16; aumid_len as usize];
    let aumid = if unsafe {
        GetApplicationUserModelId(proc_handle, &mut aumid_len, aumid_buf.as_mut_ptr())
    } == 0
        && aumid_len > 1
    {
        Some(
            OsString::from_wide(&aumid_buf[..(aumid_len - 1) as usize])
                .to_string_lossy()
                .into_owned(),
        )
    } else {
        None
    };

    unsafe {
        CloseHandle(proc_handle);
    }

    let authenticode_verified = exe_path.as_deref().is_some_and(verify_authenticode_file);
    (exe_path, aumid, authenticode_verified)
}

fn verify_authenticode_file(path: &str) -> bool {
    let mut wide: Vec<u16> = Path::new(path).as_os_str().encode_wide().collect();
    wide.push(0);
    let mut file_info: WINTRUST_FILE_INFO = unsafe { std::mem::zeroed() };
    file_info.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as u32;
    file_info.pcwszFilePath = wide.as_ptr();

    let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    data.Anonymous = WINTRUST_DATA_0 {
        pFile: &mut file_info,
    };
    data.dwStateAction = WTD_STATEACTION_VERIFY;

    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: verifies Authenticode signature without UI and closes verification state handle.
    let status = unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            ptr::null_mut(),
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    status == 0
}

fn capture_hwnd_print_window(hwnd: HWND, width: u32, height: u32) -> Result<Vec<u8>, BackendError> {
    // SAFETY: GDI DC/bitmap lifecycle is strictly paired with DeleteObject/DeleteDC/ReleaseDC.
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        let old = SelectObject(mem_dc, bmp);
        let ok = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0;
        let rgba = if ok {
            read_bitmap_rgba(mem_dc, bmp, width, height)
        } else {
            Err(BackendError::Execution(
                "PrintWindow(PW_RENDERFULLCONTENT) failed".to_owned(),
            ))
        };
        SelectObject(mem_dc, old);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);
        rgba
    }
}

fn capture_virtual_desktop_bitblt(
    vx: i32,
    vy: i32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, BackendError> {
    // SAFETY: GDI DC/bitmap lifecycle is strictly paired with DeleteObject/DeleteDC/ReleaseDC.
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        let mem_dc = CreateCompatibleDC(screen_dc);
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        let old = SelectObject(mem_dc, bmp);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            width as i32,
            height as i32,
            screen_dc,
            vx,
            vy,
            SRCCOPY,
        ) != 0;
        let rgba = if ok {
            read_bitmap_rgba(mem_dc, bmp, width, height)
        } else {
            Err(BackendError::Execution("BitBlt capture failed".to_owned()))
        };
        SelectObject(mem_dc, old);
        DeleteObject(bmp);
        DeleteDC(mem_dc);
        ReleaseDC(ptr::null_mut(), screen_dc);
        rgba
    }
}

unsafe fn read_bitmap_rgba(
    dc: HDC,
    bmp: *mut std::ffi::c_void,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, BackendError> {
    let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = width as i32;
    bi.bmiHeader.biHeight = -(height as i32); // top-down DIB
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;

    let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            dc,
            bmp,
            0,
            height,
            buf.as_mut_ptr().cast(),
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return Err(BackendError::Execution("GetDIBits returned 0".to_owned()));
    }
    let (chunks, _) = buf.as_chunks_mut::<4>();
    for px in chunks {
        px.swap(0, 2); // BGRA -> RGBA
        px[3] = 255;
    }
    Ok(buf)
}

fn current_cursor_pos() -> Result<(i32, i32), BackendError> {
    let mut pt = POINT { x: 0, y: 0 };
    // SAFETY: writes current desktop cursor coordinates into stack POINT.
    if unsafe { GetCursorPos(&mut pt) } == 0 {
        return Err(BackendError::Execution("GetCursorPos failed".to_owned()));
    }
    Ok((pt.x, pt.y))
}

fn send_mouse_abs(
    x: i32,
    y: i32,
    flags: u32,
    mouse_data: u32,
    extra: usize,
) -> Result<(), BackendError> {
    // SAFETY: queries virtual screen bounds and sends absolute virtual-desktop mouse INPUT.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    };
    let (nx, ny) = global_to_windows_sendinput_abs(
        x,
        y,
        VirtualDesktopBounds {
            x: vx,
            y: vy,
            width: vw as u32,
            height: vh as u32,
        },
    );
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: mouse_data,
                dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: extra,
            },
        },
    };
    let sent = unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) };
    if sent == 0 {
        return Err(BackendError::PermissionDenied(
            "SendInput 被系统拦截（目标窗口可能处于受 UIPI 保护的管理员权限）".to_owned(),
        ));
    }
    Ok(())
}

fn parse_windows_key_combo(combo: &str) -> Result<(Vec<u16>, u16), BackendError> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(BackendError::Execution("empty key combo".to_owned()));
    }
    let mut mods = Vec::new();
    let key_part = if parts.len() > 1 {
        for p in &parts[..parts.len() - 1] {
            let vk = match p.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => VK_CONTROL,
                "shift" => VK_SHIFT,
                "alt" | "option" => VK_MENU,
                "win" | "super" | "meta" | "cmd" => VK_LWIN,
                _ => continue,
            };
            mods.push(vk);
        }
        parts[parts.len() - 1]
    } else {
        parts[0]
    };
    let vk = match key_part.to_ascii_lowercase().as_str() {
        "return" | "enter" => VK_RETURN,
        "tab" => VK_TAB,
        "space" => VK_SPACE,
        "backspace" => VK_BACK,
        "delete" => VK_DELETE,
        "escape" | "esc" => VK_ESCAPE,
        "left" | "arrowleft" => VK_LEFT,
        "right" | "arrowright" => VK_RIGHT,
        "up" | "arrowup" => VK_UP,
        "down" | "arrowdown" => VK_DOWN,
        s if s.len() == 1 => {
            let b = s.as_bytes()[0].to_ascii_uppercase();
            if b.is_ascii_alphanumeric() {
                u16::from(b)
            } else {
                return Err(BackendError::Execution(format!(
                    "unsupported Windows key `{s}`"
                )));
            }
        }
        other => {
            return Err(BackendError::Execution(format!(
                "unsupported Windows key `{other}`"
            )));
        }
    };
    Ok((mods, vk))
}

fn send_vk_chord(mods: &[u16], vk: u16, extra: usize) {
    send_vk_slice(mods, false, extra);
    send_vk_slice(&[vk], false, extra);
    send_vk_slice(&[vk], true, extra);
    send_vk_slice(mods, true, extra);
}

fn send_vk_slice(vks: &[u16], key_up: bool, extra: usize) {
    let inputs: Vec<INPUT> = vks
        .iter()
        .map(|&vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: extra,
                },
            },
        })
        .collect();
    if !inputs.is_empty() {
        // SAFETY: valid contiguous INPUT slice.
        unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}
