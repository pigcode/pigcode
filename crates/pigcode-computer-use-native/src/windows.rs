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

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::geometry::{VirtualDesktopBounds, global_to_windows_sendinput_abs};
use pigcode_computer_use::{
    ActionExecution, ActionVerification, AppIdentity, AxNode, BackendError, CaptureFreshness,
    ComputerAction, DisplayInfo, ExecutionTier, MouseButton, PermissionState, PermissionStatus,
    PlatformBackend, PolicyEngine, RectI32, ScrollDirection, TargetContext, WindowInfo,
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
    EnumWindows, GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetSystemMetrics,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SW_RESTORE, SetForegroundWindow, ShowWindow, WindowFromPhysicalPoint,
};
use windows_sys::core::BOOL;

use crate::windows_accessibility::{self as uia, ElementRef};
use crate::{ExcludedWindowRegistry, compute_sensitive_rects, input_window, verify_window};

const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const WHEEL_DELTA: i32 = 120;

// Win32 hit testing, window rectangles, monitor origins and BitBlt must use the
// same coordinate space even when the embedding process is DPI-unaware.
struct PhysicalDpi(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
impl PhysicalDpi {
    fn enter() -> Self {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
        };
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}
impl Drop for PhysicalDpi {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(self.0);
            }
        }
    }
}

/// Concrete Windows [`PlatformBackend`].
#[derive(Clone)]
pub struct WindowsNativeBackend {
    excluded: ExcludedWindowRegistry,
    ax_cache: Arc<Mutex<HashMap<String, ElementRef>>>,
}

impl WindowsNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        Self {
            excluded,
            ax_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn action_ref(&self, id: &str, window_id: Option<&str>) -> Result<ElementRef, BackendError> {
        let element = self
            .ax_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| BackendError::NotFound("UIA 元素引用已过期，请重新观察".to_owned()))?;
        if window_id.is_some_and(|id| id != element.window.window_id) {
            return Err(BackendError::NotFound("UIA 元素不属于指定窗口".to_owned()));
        }
        let live = input_window(
            self.list_windows_sync()?,
            Some(&element.window.window_id),
            None,
        )?;
        verify_window(Some(&element.window), &live)?;
        Ok(element)
    }

    fn inspect_action_sync(
        &self,
        action: &ComputerAction,
        window_id: Option<&str>,
    ) -> Result<TargetContext, BackendError> {
        let _dpi = PhysicalDpi::enter();
        if let Some(element_id) = action.element_id() {
            let element = self.action_ref(element_id, window_id)?;
            return Ok(TargetContext {
                window: Some(element.window),
                window_scoped: true,
                is_password_field: element.password,
                ..Default::default()
            });
        }
        let coordinate = if action.uses_cursor_position() {
            let (x, y) = current_cursor_pos()?;
            Some([x, y])
        } else {
            action.target_coordinate()
        };
        if window_id.is_some() && matches!(action, ComputerAction::OpenApp { .. }) {
            return Err(BackendError::Execution(
                "请在窗口绑定批次之外打开应用".to_owned(),
            ));
        }
        let windows = self.list_windows_sync()?;
        if let ComputerAction::FocusApp { app } = action {
            let query = app.trim().to_lowercase();
            let window = windows
                .into_iter()
                .find(|window| {
                    window_id.is_none_or(|id| id == window.window_id)
                        && (window.app_name.to_lowercase().contains(&query)
                            || window.title.to_lowercase().contains(&query))
                })
                .ok_or_else(|| {
                    BackendError::NotFound("找不到与请求匹配的 Windows 窗口".to_owned())
                })?;
            if window.is_sensitive_excluded {
                return Err(BackendError::PermissionDenied(
                    "目标窗口受桌面操作保护".to_owned(),
                ));
            }
            return Ok(TargetContext {
                window: Some(window),
                window_scoped: window_id.is_some(),
                ..Default::default()
            });
        }
        if let ComputerAction::OpenApp { app } = action {
            let (_launch, identity) = resolve_windows_launch_target(app)?;
            if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
                return Err(BackendError::PermissionDenied(reason));
            }
            return Ok(TargetContext {
                app_identity: Some(identity),
                ..Default::default()
            });
        }
        let window = input_window(windows, window_id, coordinate)?;
        if let Some(point) = coordinate {
            verify_pointer_window(&window, point)?;
        }
        if let ComputerAction::Drag { end: [x, y], .. } = action
            && !window.bounds.contains(*x, *y)
        {
            return Err(BackendError::Execution(
                "拖拽的起点和终点必须在同一个窗口内".to_owned(),
            ));
        }
        Ok(TargetContext {
            window: Some(window),
            coordinate,
            window_scoped: window_id.is_some(),
            ..Default::default()
        })
    }

    fn list_displays_sync(&self) -> Result<Vec<DisplayInfo>, BackendError> {
        let _dpi = PhysicalDpi::enter();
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
        let _dpi = PhysicalDpi::enter();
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
            let (exe_path, aumid, authenticode_verified, signature_tampered) =
                inspect_win32_process(pid);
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
                    signature_tampered,
                }
            };
            let wid_num = hwnd as usize as u64;
            let is_sensitive_excluded = pid == ctx.my_pid
                || ctx.excluded.contains(wid_num)
                || PolicyEngine::hard_block_reason(&identity).is_some();

            let is_focused = hwnd == ctx.fg;
            let is_minimized = unsafe { IsIconic(hwnd) } != 0;
            ctx.out.push(WindowInfo {
                window_id: wid_num.to_string(),
                pid,
                title,
                app_name,
                identity,
                bounds: RectI32::new(rect.left, rect.top, width as u32, height as u32),
                is_focused,
                is_minimized,
                is_sensitive_excluded,
                subrole: None,
                text_preview: None,
                is_main: is_focused,
                onscreen: !is_minimized,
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
        let _dpi = PhysicalDpi::enter();
        let windows = self.list_windows_sync().unwrap_or_default();
        if let Some(wid_str) = window_id {
            let win = input_window(windows, Some(wid_str), None)?;
            let wid_num = win
                .window_id
                .parse::<u64>()
                .map_err(|_| BackendError::NotFound(format!("invalid HWND `{wid_str}`")))?;
            let hwnd = wid_num as usize as HWND;
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: queries target window bounding rectangle and checks return code.
            if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                return Err(BackendError::NotFound(format!(
                    "无法读取 Windows 窗口 `{wid_str}` 几何边界"
                )));
            }
            let w = (rect.right - rect.left).max(1) as u32;
            let h = (rect.bottom - rect.top).max(1) as u32;
            let rgba = capture_hwnd_print_window(hwnd, w, h)?;
            return Ok(RawCaptureFrame {
                width: w,
                height: h,
                rgba,
                freshness: CaptureFreshness::Unverified,
                scope: pigcode_computer_use::CaptureScope::Window,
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
            freshness: CaptureFreshness::Unverified,
            scope: pigcode_computer_use::CaptureScope::Display,
            display,
            sensitive_rects,
        })
    }

    fn execute_action_sync(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
        magic: u64,
    ) -> Result<String, BackendError> {
        let _dpi = PhysicalDpi::enter();
        let window_id = target
            .window
            .as_ref()
            .filter(|_| target.window_scoped)
            .map(|w| w.window_id.as_str());
        if !action.is_read_only() && !matches!(action, ComputerAction::OpenApp { .. }) {
            let live = self
                .inspect_action_sync(action, window_id)
                .map_err(BackendError::before_delivery)?;
            if !target.same_target(&live) {
                return Err(BackendError::NotFound(
                    "Windows 输入目标已变化，请重新观察".to_owned(),
                )
                .before_delivery());
            }
            if matches!(
                action,
                ComputerAction::Type { .. }
                    | ComputerAction::Paste { .. }
                    | ComputerAction::Key { .. }
                    | ComputerAction::HoldKey { .. }
            ) && !live.window.as_ref().is_some_and(|window| window.is_focused)
            {
                return Err(BackendError::PermissionDenied(
                    "Windows 物理键盘需要目标窗口位于前台".to_owned(),
                )
                .before_delivery());
            }
        }
        let extra = magic as usize;
        match action {
            ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. } => {
                use windows_sys::Win32::UI::WindowsAndMessaging::{
                    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER,
                    SetWindowPos,
                };
                let w = target
                    .window
                    .as_ref()
                    .filter(|_| target.window_scoped)
                    .ok_or_else(|| {
                        BackendError::NotFound("缺少目标窗口".into()).before_delivery()
                    })?;
                let hwnd = w
                    .window_id
                    .parse::<usize>()
                    .map_err(|_| BackendError::NotFound("无效 HWND".into()).before_delivery())?
                    as HWND;
                let mut rect = RECT::default();
                // GetWindowRect includes invisible borders that DWM omits in list_windows.
                if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
                    return Err(BackendError::NotFound("窗口几何不可读".into()).before_delivery());
                }
                let (x, y, width, height, mask) = match action {
                    ComputerAction::MoveWindow { x, y } => (
                        x.saturating_add(rect.left.saturating_sub(w.bounds.x)),
                        y.saturating_add(rect.top.saturating_sub(w.bounds.y)),
                        0,
                        0,
                        SWP_NOSIZE,
                    ),
                    ComputerAction::ResizeWindow { width, height } => (
                        0,
                        0,
                        (*width as i32).saturating_add(
                            rect.right
                                .saturating_sub(rect.left)
                                .saturating_sub(w.bounds.width as i32),
                        ),
                        (*height as i32).saturating_add(
                            rect.bottom
                                .saturating_sub(rect.top)
                                .saturating_sub(w.bounds.height as i32),
                        ),
                        SWP_NOMOVE,
                    ),
                    _ => unreachable!(),
                };
                if unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        x,
                        y,
                        width,
                        height,
                        mask | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER,
                    )
                } == 0
                {
                    return Err(BackendError::Execution(format!(
                        "设置窗口几何失败：{}",
                        std::io::Error::last_os_error()
                    )));
                }
                for _ in 0..10 {
                    if self.list_windows_sync()?.iter().any(|live| {
                        w.same_window(live) && action.matches_window_bounds(live.bounds)
                    }) {
                        return Ok("已核实窗口几何".into());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(BackendError::Execution(
                    "窗口未达到请求的位置或尺寸，请重新观察".into(),
                ))
            }
            ComputerAction::MouseMove { coordinate } => {
                send_mouse_abs(coordinate[0], coordinate[1], MOUSEEVENTF_MOVE, 0, extra)?;
                Ok(format!("moved to ({}, {})", coordinate[0], coordinate[1]))
            }
            ComputerAction::Click {
                button,
                coordinate: _,
                clicks,
                ..
            } => {
                let [x, y] = approved_point(target)?;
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
                let [x, y] = approved_point(target)?;
                let down = match button {
                    MouseButton::Left => MOUSEEVENTF_LEFTDOWN,
                    MouseButton::Right => MOUSEEVENTF_RIGHTDOWN,
                    MouseButton::Middle => MOUSEEVENTF_MIDDLEDOWN,
                };
                send_mouse_abs(x, y, down, 0, extra)?;
                Ok(format!("mouse_down {button:?}"))
            }
            ComputerAction::MouseUp { button } => {
                let [x, y] = approved_point(target)?;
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
                direction, amount, ..
            } => {
                let [x, y] = approved_point(target)?;
                let delta = amount.saturating_abs().clamp(1, 100) * WHEEL_DELTA;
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
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                for ch in normalized.chars() {
                    if ch == '\n' || ch == '\t' {
                        let vk = if ch == '\n' { VK_RETURN } else { VK_TAB };
                        for down in [true, false] {
                            inputs.push(INPUT {
                                r#type: INPUT_KEYBOARD,
                                Anonymous: INPUT_0 {
                                    ki: KEYBDINPUT {
                                        wVk: vk,
                                        wScan: 0,
                                        dwFlags: if down { 0 } else { KEYEVENTF_KEYUP },
                                        time: 0,
                                        dwExtraInfo: extra,
                                    },
                                },
                            });
                        }
                        continue;
                    }
                    let mut buf = [0u16; 2];
                    for &unit in ch.encode_utf16(&mut buf).iter() {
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
                }
                send_keyboard_inputs(&inputs)?;
                Ok(format!("typed {} chars", text.chars().count()))
            }
            ComputerAction::Paste { text, format } => {
                if target.is_password_field {
                    return Err(BackendError::PermissionDenied(
                        "目标控件为密码输入框，禁止通过剪贴板粘贴内容".to_owned(),
                    )
                    .before_delivery());
                }
                let _guard = crate::ClipboardGuard::swap_for_paste(text, *format)?;
                let (mods, vk) = parse_windows_key_combo("Ctrl+V")?;
                send_vk_chord(&mods, vk, extra)?;
                std::thread::sleep(Duration::from_millis(80));
                Ok(format!("pasted {} chars ({format:?})", text.chars().count()))
            }
            ComputerAction::Key { combo, repeat } => {
                let (mods, vk) = parse_windows_key_combo(combo)?;
                let times = (*repeat).clamp(1, 100);
                for _ in 0..times {
                    send_vk_chord(&mods, vk, extra)?;
                }
                Ok(format!("pressed `{combo}` x{times}"))
            }
            ComputerAction::HoldKey { combo, duration_ms } => {
                let (mods, vk) = parse_windows_key_combo(combo)?;
                let pressed = send_vk_slice(&mods, false, extra)
                    .and_then(|()| send_vk_slice(&[vk], false, extra));
                if pressed.is_ok() {
                    std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                }
                let released_key = send_vk_slice(&[vk], true, extra);
                let released_modifiers = send_vk_slice(&mods, true, extra);
                pressed.and(released_key).and(released_modifiers)?;
                Ok(format!("held `{combo}` for {duration_ms}ms"))
            }
            ComputerAction::FocusApp { .. } => {
                let window = target.window.as_ref().ok_or_else(|| {
                    BackendError::NotFound("没有已确认的 Windows 窗口".to_owned())
                })?;
                let hwnd = window
                    .window_id
                    .parse::<usize>()
                    .map_err(|_| BackendError::NotFound("无效的 Windows 窗口 ID".to_owned()))?
                    as HWND;
                // SAFETY: the HWND was just revalidated against the window approved by the Host.
                unsafe {
                    if IsIconic(hwnd) != 0 {
                        ShowWindow(hwnd, SW_RESTORE);
                    }
                    SetForegroundWindow(hwnd);
                }
                for _ in 0..15 {
                    if unsafe { GetForegroundWindow() } == hwnd {
                        return Ok(format!("focused {}", window.title));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(BackendError::Execution(
                    "Windows 未将窗口切换到前台".to_owned(),
                ))
            }
            ComputerAction::OpenApp { app } => {
                let (launch, identity) = resolve_windows_launch_target(app)?;
                if target.app_identity.as_ref() != Some(&identity) {
                    return Err(
                        BackendError::NotFound("Windows 启动目标已变化，请重新观察".to_owned())
                            .before_delivery(),
                    );
                }
                match launch {
                    WindowsLaunchTarget::Exe(exe_path) => {
                        std::process::Command::new(&exe_path).spawn().map_err(|e| {
                            BackendError::Execution(format!("start app failed: {e}"))
                        })?;
                    }
                    WindowsLaunchTarget::Aumid(aumid) => {
                        std::process::Command::new("explorer.exe")
                            .arg(format!("shell:AppsFolder\\{aumid}"))
                            .spawn()
                            .map_err(|e| {
                                BackendError::Execution(format!("start app failed: {e}"))
                            })?;
                    }
                }
                Ok(format!("launched `{}`", app.trim()))
            }
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                Ok(format!("waited {duration_ms}ms"))
            }
            other => Err(BackendError::Execution(format!(
                "Windows 不支持直接执行 {}",
                other.kind_name()
            ))),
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

    fn inspect_target<'a>(
        &'a self,
        action: &'a ComputerAction,
        window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        Box::pin(async move { self.inspect_action_sync(action, window_id) })
    }

    fn capture_display(&self, id: &str) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let id = id.to_owned();
        Box::pin(async move {
            let _dpi = PhysicalDpi::enter();
            let mut display = self
                .list_displays_sync()?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| BackendError::NotFound("目标显示器不可用".into()))?;
            let (width, height) = (display.physical_width, display.physical_height);
            let rgba =
                capture_virtual_desktop_bitblt(display.origin_x, display.origin_y, width, height)?;
            display.logical_width = width;
            display.logical_height = height;
            display.scale_factor = 1.0;
            let sensitive_rects =
                compute_sensitive_rects(&self.list_windows_sync()?, &display, width, height);
            Ok(RawCaptureFrame {
                rgba,
                width,
                height,
                display,
                sensitive_rects,
                scope: pigcode_computer_use::CaptureScope::Display,
                freshness: CaptureFreshness::Unverified,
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
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        let backend = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let window =
                    input_window(backend.list_windows_sync()?, window_id.as_deref(), None)?;
                let (nodes, refs) = uia::snapshot(&window, max_depth)?;
                *backend.ax_cache.lock().unwrap_or_else(|p| p.into_inner()) = refs;
                Ok(nodes)
            })
            .await
            .map_err(|err| BackendError::Execution(format!("UI Automation worker: {err}")))?
        })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            let _dpi = PhysicalDpi::enter();
            let (x, y) = current_cursor_pos()?;
            Ok([x, y])
        })
    }

    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        target: &'a TargetContext,
        synthetic_event_magic: u64,
    ) -> BoxFuture<'a, Result<ActionExecution, BackendError>> {
        Box::pin(async move {
            if let Some(element_id) = action.element_id() {
                let backend = self.clone();
                let action = action.clone();
                let id = element_id.to_owned();
                let approved = target.window.clone();
                return tokio::task::spawn_blocking(move || {
                    let reference = backend
                        .action_ref(&id, None)
                        .map_err(BackendError::before_delivery)?;
                    verify_window(approved.as_ref(), &reference.window)
                        .map_err(BackendError::before_delivery)?;
                    uia::execute(&reference, &action)
                })
                .await
                .map_err(|err| BackendError::Execution(format!("UI Automation worker: {err}")))?;
            }
            let message = self.execute_action_sync(action, target, synthetic_event_magic)?;
            let verification = match action {
                ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. } => {
                    Some(ActionVerification::WindowBoundsReadBack)
                }
                ComputerAction::FocusApp { .. } => Some(ActionVerification::ForegroundWindow),
                _ => None,
            };
            Ok(ActionExecution::new(message, verification))
        })
    }
}

fn approved_point(target: &TargetContext) -> Result<[i32; 2], BackendError> {
    target
        .coordinate
        .ok_or_else(|| BackendError::NotFound("鼠标动作缺少已检查的坐标".to_owned()))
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

enum WindowsLaunchTarget {
    Exe(std::path::PathBuf),
    Aumid(String),
}

fn resolve_windows_launch_target(
    raw: &str,
) -> Result<(WindowsLaunchTarget, AppIdentity), BackendError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(r"\\")
        || trimmed.starts_with("//")
        || trimmed.chars().any(|c| {
            matches!(
                c,
                '\0' | '\n' | '\r' | '&' | '|' | ';' | '^' | '%' | '>' | '<' | '(' | ')' | '"' | '`'
            )
        })
    {
        return Err(BackendError::PermissionDenied(format!(
            "非法的 Windows 应用标识 `{raw}`"
        )));
    }
    if let Some(reason) = PolicyEngine::hard_block_app_query(trimmed) {
        return Err(BackendError::PermissionDenied(reason));
    }
    if trimmed.contains('!')
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '!'))
    {
        let identity = AppIdentity::WindowsMsix {
            aumid: trimmed.to_owned(),
        };
        return Ok((WindowsLaunchTarget::Aumid(trimmed.to_owned()), identity));
    }
    let candidate = Path::new(trimmed);
    if !candidate.is_absolute()
        || !candidate
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        || !candidate.is_file()
    {
        return Err(BackendError::NotFound(format!(
            "Windows 启动应用需要合法的本地 .exe 绝对路径或已安装 AUMID：`{trimmed}`"
        )));
    }
    let canonical = std::fs::canonicalize(candidate).map_err(|e| {
        BackendError::NotFound(format!("无法解析 Windows 可执行路径 `{trimmed}`: {e}"))
    })?;
    let canon_str = canonical.to_string_lossy().into_owned();
    let (signature_verified, signature_tampered) = verify_authenticode_file(&canon_str);
    let original_filename = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned());
    let product_name = canonical
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned());
    let identity = AppIdentity::WindowsExe {
        publisher_name: None,
        product_name,
        original_filename,
        signature_verified,
        signature_tampered,
    };
    Ok((WindowsLaunchTarget::Exe(canonical), identity))
}

fn inspect_win32_process(pid: u32) -> (Option<String>, Option<String>, bool, bool) {
    // SAFETY: opens process with limited query rights and always closes handle.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return (None, None, false, false);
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

    let (authenticode_verified, signature_tampered) = exe_path
        .as_deref()
        .map(verify_authenticode_file)
        .unwrap_or((false, false));
    (exe_path, aumid, authenticode_verified, signature_tampered)
}

fn verify_authenticode_file(path: &str) -> (bool, bool) {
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
    // TRUST_E_BAD_DIGEST (0x80096010), TRUST_E_EXPLICIT_DISTRUST (0x800B0111),
    // TRUST_E_SUBJECT_NOT_TRUSTED (0x800B0004), CERT_E_REVOKED (0x800B010C),
    // CRYPT_E_SECURITY_SETTINGS (0x80092026) indicate tampered or explicitly distrusted binaries.
    let tampered = matches!(
        status as u32,
        0x8009_6010 | 0x800B_0111 | 0x800B_0004 | 0x800B_010C | 0x8009_2026
    );
    (status == 0, tampered)
}

fn capture_hwnd_print_window(hwnd: HWND, width: u32, height: u32) -> Result<Vec<u8>, BackendError> {
    // SAFETY: GDI handles are null-checked and deselected before `GetDIBits` per Win32 contract.
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return Err(BackendError::Execution("GetDC returned null".to_owned()));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(BackendError::Execution(
                "CreateCompatibleDC returned null".to_owned(),
            ));
        }
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(BackendError::Execution(
                "CreateCompatibleBitmap returned null".to_owned(),
            ));
        }
        let old = SelectObject(mem_dc, bmp);
        let ok = PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT) != 0;
        // Win32 contract: bitmap MUST NOT be selected into any DC when calling `GetDIBits`.
        SelectObject(mem_dc, old);
        let rgba = if ok {
            read_bitmap_rgba(screen_dc, bmp, width, height)
        } else {
            Err(BackendError::Execution(
                "PrintWindow(PW_RENDERFULLCONTENT) failed".to_owned(),
            ))
        };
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
    // SAFETY: GDI handles are null-checked and deselected before `GetDIBits` per Win32 contract.
    unsafe {
        let screen_dc = GetDC(ptr::null_mut());
        if screen_dc.is_null() {
            return Err(BackendError::Execution("GetDC returned null".to_owned()));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_null() {
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(BackendError::Execution(
                "CreateCompatibleDC returned null".to_owned(),
            ));
        }
        let bmp = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
        if bmp.is_null() {
            DeleteDC(mem_dc);
            ReleaseDC(ptr::null_mut(), screen_dc);
            return Err(BackendError::Execution(
                "CreateCompatibleBitmap returned null".to_owned(),
            ));
        }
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
        SelectObject(mem_dc, old);
        let rgba = if ok {
            read_bitmap_rgba(screen_dc, bmp, width, height)
        } else {
            Err(BackendError::Execution("BitBlt capture failed".to_owned()))
        };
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

    let byte_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| BackendError::Execution("bitmap dimensions overflow".to_owned()))?;
    let mut buf = vec![0u8; byte_len];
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

fn verify_pointer_window(window: &WindowInfo, [x, y]: [i32; 2]) -> Result<(), BackendError> {
    let hwnd = window
        .window_id
        .parse::<usize>()
        .map_err(|_| BackendError::NotFound("无效的 Windows 窗口 ID".to_owned()))?
        as HWND;
    // SAFETY: the point and window handles are queried from Win32 without dereferencing them.
    let hit = unsafe { WindowFromPhysicalPoint(POINT { x, y }) };
    if hit.is_null() || unsafe { GetAncestor(hit, GA_ROOT) } != hwnd {
        return Err(BackendError::NotFound(
            "操作坐标被其他 Windows 窗口覆盖".to_owned(),
        ));
    }
    Ok(())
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
                "ctrl" | "control" | "lctrl" | "rctrl" => VK_CONTROL,
                "shift" | "lshift" | "rshift" => VK_SHIFT,
                "alt" | "option" | "opt" | "lalt" | "ralt" => VK_MENU,
                "win" | "windows" | "super" | "meta" | "cmd" | "command" => VK_LWIN,
                other => {
                    return Err(BackendError::Execution(format!(
                        "unsupported Windows modifier `{other}`"
                    )));
                }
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
        "delete" | "forwarddelete" | "del" => VK_DELETE,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "escape" | "esc" => VK_ESCAPE,
        "left" | "arrowleft" => VK_LEFT,
        "right" | "arrowright" => VK_RIGHT,
        "up" | "arrowup" => VK_UP,
        "down" | "arrowdown" => VK_DOWN,
        "f1" => 0x70,
        "f2" => 0x71,
        "f3" => 0x72,
        "f4" => 0x73,
        "f5" => 0x74,
        "f6" => 0x75,
        "f7" => 0x76,
        "f8" => 0x77,
        "f9" => 0x78,
        "f10" => 0x79,
        "f11" => 0x7A,
        "f12" => 0x7B,
        "-" | "_" | "minus" => 0xBD,
        "=" | "+" | "equal" | "plus" => 0xBB,
        "[" | "{" | "bracketleft" => 0xDB,
        "]" | "}" | "bracketright" => 0xDD,
        "\\" | "|" | "backslash" => 0xDC,
        ";" | ":" | "semicolon" => 0xBA,
        "'" | "\"" | "quote" => 0xDE,
        "," | "<" | "comma" => 0xBC,
        "." | ">" | "period" => 0xBE,
        "/" | "?" | "slash" => 0xBF,
        "`" | "~" | "backquote" | "grave" => 0xC0,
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

fn send_vk_chord(mods: &[u16], vk: u16, extra: usize) -> Result<(), BackendError> {
    let pressed =
        send_vk_slice(mods, false, extra).and_then(|()| send_vk_slice(&[vk], false, extra));
    let released_key = send_vk_slice(&[vk], true, extra);
    let released_modifiers = send_vk_slice(mods, true, extra);
    pressed.and(released_key).and(released_modifiers)
}

fn send_vk_slice(vks: &[u16], key_up: bool, extra: usize) -> Result<(), BackendError> {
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
    send_keyboard_inputs(&inputs)
}

fn send_keyboard_inputs(inputs: &[INPUT]) -> Result<(), BackendError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let count = u32::try_from(inputs.len())
        .map_err(|_| BackendError::Execution("Windows 键盘事件过多".to_owned()))?;
    // SAFETY: valid contiguous INPUT slice with a checked length and element size.
    let accepted =
        unsafe { SendInput(count, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32) };
    if accepted != count {
        return Err(BackendError::Execution(format!(
            "Windows 仅接收了 {accepted}/{count} 个键盘事件，请重新观察后再操作"
        )));
    }
    Ok(())
}
