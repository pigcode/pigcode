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
use std::path::{Component, Path, Prefix};
use std::ptr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::geometry::{VirtualDesktopBounds, global_to_windows_sendinput_abs};
use pigcode_computer_use::{
    ActionExecution, ActionVerification, AppIdentity, AxNode, BackendError, CaptureFreshness,
    ComputerAction, DisplayInfo, ExecutionTier, LiveFrame, MouseButton, OcclusionProbe,
    PermissionState, PermissionStatus, PlatformBackend, PolicyEngine, RectI32, ScrollDirection,
    TargetContext, WindowInfo, WindowStreamHandle,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, POINT, RECT,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetDIBits, GetMonitorInfoW,
    HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Security::Cryptography::Catalog::{
    CATALOG_INFO, CryptCATAdminAcquireContext2, CryptCATAdminCalcHashFromFileHandle2,
    CryptCATAdminEnumCatalogFromHash, CryptCATAdminReleaseCatalogContext,
    CryptCATAdminReleaseContext, CryptCATCatalogInfoFromContext,
};
use windows_sys::Win32::Security::Cryptography::{
    CERT_CONTEXT, CERT_FIND_SUBJECT_CERT, CERT_INFO, CERT_NAME_SIMPLE_DISPLAY_TYPE,
    CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED, CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
    CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_OBJECT_FILE, CMSG_SIGNER_INFO,
    CMSG_SIGNER_INFO_PARAM, CertCloseStore, CertFindCertificateInStore, CertFreeCertificateContext,
    CertGetNameStringW, CryptMsgClose, CryptMsgGetParam, CryptQueryObject, HCERTSTORE,
    PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows_sys::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_CATALOG_INFO, WINTRUST_DATA, WINTRUST_DATA_0,
    WINTRUST_FILE_INFO, WTD_CHOICE_CATALOG, WTD_CHOICE_FILE, WTD_REVOKE_NONE,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WinVerifyTrust,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetFileVersionInfoSizeW, GetFileVersionInfoW, OPEN_EXISTING, VerQueryValueW,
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
    EnumWindows, GA_ROOT, GW_HWNDNEXT, GWL_EXSTYLE, GetAncestor, GetCursorPos, GetForegroundWindow,
    GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WS_EX_TRANSPARENT, WindowFromPhysicalPoint,
};
use windows_sys::core::BOOL;

use crate::windows_accessibility::{self as uia, ElementRef};
use crate::{
    ExcludedWindowRegistry, compute_sensitive_rects, input_window, start_polling_window_stream,
    verify_window,
};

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
        if let ComputerAction::Drag { end, .. } = action {
            if !window.bounds.contains(end[0], end[1]) {
                return Err(BackendError::Execution(
                    "拖拽的起点和终点必须在同一个窗口内".to_owned(),
                ));
            }
            verify_pointer_window(&window, *end)?;
        }
        let is_password_field = matches!(
            action,
            ComputerAction::Type { .. }
                | ComputerAction::Paste { .. }
                | ComputerAction::Key { .. }
                | ComputerAction::HoldKey { .. }
        ) && uia::focused_is_password(&window);
        Ok(TargetContext {
            window: Some(window),
            coordinate,
            window_scoped: window_id.is_some(),
            is_password_field,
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
            let inspected = inspect_win32_process(pid);
            let identity_unverified =
                pid == 0 || (inspected.exe_path.is_none() && inspected.aumid.is_none());
            let fallback_filename = inspected
                .exe_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name())
                .map(|s| s.to_string_lossy().into_owned());
            let fallback_stem = inspected
                .exe_path
                .as_deref()
                .and_then(|p| Path::new(p).file_stem())
                .map(|s| s.to_string_lossy().into_owned());
            let app_name = inspected
                .binary_info
                .product_name
                .clone()
                .or(fallback_stem.clone())
                .unwrap_or_else(|| title.clone());
            let identity = if let Some(aumid_val) = inspected.aumid {
                AppIdentity::WindowsMsix { aumid: aumid_val }
            } else {
                AppIdentity::WindowsExe {
                    publisher_name: inspected.binary_info.publisher_name,
                    product_name: inspected.binary_info.product_name.or(fallback_stem),
                    original_filename: inspected
                        .binary_info
                        .original_filename
                        .or(fallback_filename),
                    signature_verified: inspected.binary_info.signature_verified,
                    signature_tampered: inspected.binary_info.signature_tampered,
                }
            };
            let wid_num = hwnd as usize as u64;
            let is_sensitive_excluded = identity_unverified
                || pid == ctx.my_pid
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
        let windows = self.list_windows_sync()?;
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
            let dwm_ok = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&mut rect as *mut RECT).cast(),
                    std::mem::size_of::<RECT>() as u32,
                )
            } == 0;
            // SAFETY: queries target window bounding rectangle and checks return code.
            if !dwm_ok && unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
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
                let expected_hwnd = target
                    .window
                    .as_ref()
                    .and_then(|w| w.window_id.parse::<usize>().ok())
                    .map(|raw| raw as HWND)
                    .ok_or_else(|| {
                        BackendError::NotFound("缺少已验证的前台 Windows 窗口".to_owned())
                            .before_delivery()
                    })?;
                let _guard = crate::ClipboardGuard::swap_for_paste(text, *format)
                    .map_err(BackendError::before_delivery)?;
                if unsafe { GetForegroundWindow() } != expected_hwnd {
                    return Err(BackendError::PermissionDenied(
                        "Windows 前台窗口已切换，已取消粘贴并恢复剪贴板".to_owned(),
                    )
                    .before_delivery());
                }
                if target.window.as_ref().is_some_and(uia::focused_is_password) {
                    return Err(BackendError::PermissionDenied(
                        "目标控件已切换为密码输入框，已取消粘贴并恢复剪贴板".to_owned(),
                    )
                    .before_delivery());
                }
                let (mods, vk) =
                    parse_windows_key_combo("Ctrl+V").map_err(BackendError::before_delivery)?;
                send_vk_chord(&mods, vk, extra)?;
                std::thread::sleep(Duration::from_millis(80));
                Ok(format!(
                    "pasted {} chars ({format:?})",
                    text.chars().count()
                ))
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
                let (launch, identity) =
                    resolve_windows_launch_target(app).map_err(BackendError::before_delivery)?;
                if target.app_identity.as_ref() != Some(&identity) {
                    return Err(BackendError::NotFound(
                        "Windows 启动目标已变化，请重新观察".to_owned(),
                    )
                    .before_delivery());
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
                input_monitoring: PermissionState::NotApplicable,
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
                let _dpi = PhysicalDpi::enter();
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

    fn ax_password_rects(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<RectI32>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        let backend = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _dpi = PhysicalDpi::enter();
                let window =
                    input_window(backend.list_windows_sync()?, window_id.as_deref(), None)?;
                let (nodes, _refs) = uia::snapshot(&window, 6)?;
                Ok(nodes
                    .into_iter()
                    .filter(|n| n.is_password)
                    .filter_map(|n| n.bounds)
                    .collect())
            })
            .await
            .map_err(|err| BackendError::Execution(format!("UI Automation worker: {err}")))?
        })
    }

    fn resolve_ax_elements<'a>(
        &'a self,
        window_id: Option<&'a str>,
        element_ids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<AxNode>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        let ids: Vec<String> = element_ids.iter().take(256).cloned().collect();
        let backend = self.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let _dpi = PhysicalDpi::enter();
                let mut out = Vec::with_capacity(ids.len());
                for id in &ids {
                    let reference = match backend.action_ref(id, window_id.as_deref()) {
                        Ok(reference) => reference,
                        Err(err @ BackendError::PermissionDenied(_)) => return Err(err),
                        Err(_) => continue,
                    };
                    match uia::resolve_node(id, &reference) {
                        Ok(node) => out.push(node),
                        Err(err @ BackendError::PermissionDenied(_)) => return Err(err),
                        Err(_) => {}
                    }
                }
                Ok(out)
            })
            .await
            .map_err(|err| BackendError::Execution(format!("UI Automation worker: {err}")))?
        })
    }

    fn ax_element_cache_contains(&self, element_id: &str) -> bool {
        self.ax_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(element_id)
    }

    fn resolve_app_identity(&self, app: &str) -> BoxFuture<'_, Option<AppIdentity>> {
        let query = app.to_owned();
        Box::pin(async move { resolve_windows_launch_target(&query).ok().map(|(_, id)| id) })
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

    fn release_held_inputs(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            drop(send_vk_slice(
                &[VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN],
                true,
                0,
            ));
        })
    }

    fn start_window_stream(
        &self,
        window_id: &str,
        max_dim: u32,
        fps: u32,
        on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    ) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
        let win = input_window(self.list_windows_sync()?, Some(window_id), None)?;
        let hwnd_num = win
            .window_id
            .parse::<u64>()
            .map_err(|_| BackendError::NotFound(format!("invalid HWND `{window_id}`")))?;
        let expected_pid = win.pid;
        let window_name = win.title;
        let excluded = self.excluded.clone();
        start_polling_window_stream("pigcode-cu-win-stream", max_dim, fps, on_frame, move || {
            capture_pinned_hwnd_frame(hwnd_num, expected_pid, &window_name, &excluded)
        })
    }

    fn probe_point_occlusion(&self, x: f32, y: f32, target_pid: u32) -> OcclusionProbe {
        if !x.is_finite() || !y.is_finite() || target_pid == 0 {
            return OcclusionProbe::Uncertain;
        }
        let rx = f64::from(x).round();
        let ry = f64::from(y).round();
        if !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rx)
            || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&ry)
        {
            return OcclusionProbe::Uncertain;
        }
        let _dpi = PhysicalDpi::enter();
        let pt = POINT {
            x: rx as i32,
            y: ry as i32,
        };
        // SAFETY: Win32 physical-coordinate hit-test returning an opaque HWND under `pt`
        // (matching `PhysicalDpi::enter()` and `verify_pointer_window`) without dereferencing it.
        let hit = unsafe { WindowFromPhysicalPoint(pt) };
        if hit.is_null() {
            return OcclusionProbe::Uncertain;
        }
        // SAFETY: resolves top-level ancestor HWND for non-null `hit`.
        let root = unsafe { GetAncestor(hit, GA_ROOT) };
        let mut candidate = if root.is_null() { hit } else { root };

        let overlay_ids = self.excluded.snapshot_overlays();
        let is_excluded_overlay_hwnd = |hwnd: HWND| overlay_ids.contains(&(hwnd as usize as u64));
        if !is_excluded_overlay_hwnd(candidate) && !is_excluded_overlay_hwnd(hit) {
            let mut pid: u32 = 0;
            // SAFETY: queries owning PID of top-level HWND into stack slot.
            unsafe {
                GetWindowThreadProcessId(candidate, &mut pid);
            }
            return if pid == 0 {
                OcclusionProbe::Uncertain
            } else if pid == target_pid {
                OcclusionProbe::Visible
            } else {
                OcclusionProbe::Occluded
            };
        }

        // Point landed on one of Pigcode's own click-through overlays; walk behind it in z-order.
        for _ in 0..4096 {
            // SAFETY: traverses next sibling top-level HWND in z-order.
            candidate = unsafe { GetWindow(candidate, GW_HWNDNEXT) };
            if candidate.is_null() {
                break;
            }
            if is_excluded_overlay_hwnd(candidate) {
                continue;
            }
            // SAFETY: read-only visibility and minimized checks on valid sibling HWND.
            if unsafe { IsWindowVisible(candidate) == 0 || IsIconic(candidate) != 0 } {
                continue;
            }
            let mut cloaked: u32 = 0;
            // SAFETY: queries DWM cloaking flag (UWP suspended / other virtual desktop windows).
            let is_cloaked = unsafe {
                DwmGetWindowAttribute(
                    candidate,
                    DWMWA_CLOAKED as u32,
                    (&raw mut cloaked).cast(),
                    std::mem::size_of::<u32>() as u32,
                ) == 0
                    && cloaked != 0
            };
            if is_cloaked {
                continue;
            }
            // SAFETY: read-only extended style query to skip click-through overlay HWNDs.
            let ex_style = unsafe { GetWindowLongW(candidate, GWL_EXSTYLE) } as u32;
            if (ex_style & WS_EX_TRANSPARENT) != 0 {
                continue;
            }
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            // SAFETY: queries top-level frame bounds (preferring DWM extended frame bounds).
            let got_rect = unsafe {
                DwmGetWindowAttribute(
                    candidate,
                    DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                    (&raw mut rect).cast(),
                    std::mem::size_of::<RECT>() as u32,
                ) == 0
                    || GetWindowRect(candidate, &mut rect) != 0
            };
            if !got_rect || rect.right <= rect.left || rect.bottom <= rect.top {
                continue;
            }
            if pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom {
                let mut pid: u32 = 0;
                // SAFETY: queries owning PID of the hit non-excluded top-level HWND.
                unsafe {
                    GetWindowThreadProcessId(candidate, &mut pid);
                }
                return if pid == 0 {
                    OcclusionProbe::Uncertain
                } else if pid == target_pid {
                    OcclusionProbe::Visible
                } else {
                    OcclusionProbe::Occluded
                };
            }
        }
        OcclusionProbe::Uncertain
    }
}

fn capture_pinned_hwnd_frame(
    hwnd_num: u64,
    expected_pid: u32,
    window_name: &str,
    excluded: &ExcludedWindowRegistry,
) -> Result<RawCaptureFrame, BackendError> {
    if excluded.contains(hwnd_num) {
        return Err(BackendError::PermissionDenied(
            "目标 Windows 窗口已加入桌面操作保护名单".to_owned(),
        ));
    }
    let _dpi = PhysicalDpi::enter();
    let hwnd = hwnd_num as usize as HWND;
    // SAFETY: read-only Win32 liveness check on opaque HWND without dereferencing it.
    if unsafe { IsWindow(hwnd) } == 0 {
        return Err(BackendError::NotFound("目标 Windows 窗口已关闭".to_owned()));
    }
    let mut pid: u32 = 0;
    // SAFETY: queries owning PID of live HWND into stack slot to guard against HWND recycling.
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
    }
    if pid != expected_pid {
        return Err(BackendError::NotFound(
            "目标 Windows 窗口句柄已变更或进程已退出".to_owned(),
        ));
    }
    // SAFETY: read-only visibility and minimized checks on verified live HWND.
    if unsafe { IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 } {
        return Err(BackendError::Execution(
            "目标 Windows 窗口当前不可见或已最小化".to_owned(),
        ));
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: queries window frame bounds (preferring DWM extended frame bounds).
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&raw mut rect).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    } == 0;
    if !dwm_ok && unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return Err(BackendError::Execution(
            "无法读取目标 Windows 窗口几何边界".to_owned(),
        ));
    }
    let w = rect.right.saturating_sub(rect.left).max(0) as u32;
    let h = rect.bottom.saturating_sub(rect.top).max(0) as u32;
    if w == 0 || h == 0 {
        return Err(BackendError::Execution(
            "目标 Windows 窗口尺寸为零".to_owned(),
        ));
    }
    let rgba = capture_hwnd_print_window(hwnd, w, h)?;
    Ok(RawCaptureFrame {
        width: w,
        height: h,
        rgba,
        freshness: CaptureFreshness::Unverified,
        scope: pigcode_computer_use::CaptureScope::Window,
        display: DisplayInfo {
            id: format!("hwnd_{hwnd_num}"),
            name: window_name.to_owned(),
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
    })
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
        || trimmed.starts_with(r"\/")
        || trimmed.starts_with(r"/\")
        || trimmed.chars().any(|c| {
            matches!(
                c,
                '\0' | '\n'
                    | '\r'
                    | '&'
                    | '|'
                    | ';'
                    | '^'
                    | '%'
                    | '>'
                    | '<'
                    | '('
                    | ')'
                    | '"'
                    | '`'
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
        if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
            return Err(BackendError::PermissionDenied(reason));
        }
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
    let is_local_disk = matches!(
        canonical.components().next(),
        Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    if !is_local_disk {
        return Err(BackendError::PermissionDenied(format!(
            "Windows 仅允许启动本地磁盘 .exe（拒绝网络 UNC/设备路径）：`{trimmed}`"
        )));
    }
    let canon_str = canonical.to_string_lossy().into_owned();
    let binary_info = verify_authenticode_and_metadata(&canon_str);
    let fallback_filename = canonical
        .file_name()
        .map(|s| s.to_string_lossy().into_owned());
    let fallback_stem = canonical
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned());
    let identity = AppIdentity::WindowsExe {
        publisher_name: binary_info.publisher_name,
        product_name: binary_info.product_name.or(fallback_stem),
        original_filename: binary_info.original_filename.or(fallback_filename),
        signature_verified: binary_info.signature_verified,
        signature_tampered: binary_info.signature_tampered,
    };
    if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
        return Err(BackendError::PermissionDenied(reason));
    }
    Ok((WindowsLaunchTarget::Exe(canonical), identity))
}

#[derive(Debug, Clone, Default)]
struct VerifiedBinaryInfo {
    publisher_name: Option<String>,
    product_name: Option<String>,
    original_filename: Option<String>,
    signature_verified: bool,
    signature_tampered: bool,
}

struct InspectedWin32Process {
    exe_path: Option<String>,
    aumid: Option<String>,
    binary_info: VerifiedBinaryInfo,
}

fn inspect_win32_process(pid: u32) -> InspectedWin32Process {
    if pid == 0 {
        return InspectedWin32Process {
            exe_path: None,
            aumid: None,
            binary_info: VerifiedBinaryInfo::default(),
        };
    }
    // SAFETY: opens process with limited query rights and always closes handle.
    let proc_handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if proc_handle.is_null() {
        return InspectedWin32Process {
            exe_path: None,
            aumid: None,
            binary_info: VerifiedBinaryInfo::default(),
        };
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

    let binary_info = exe_path
        .as_deref()
        .map(verify_authenticode_and_metadata)
        .unwrap_or_default();
    InspectedWin32Process {
        exe_path,
        aumid,
        binary_info,
    }
}

type BinaryCacheKey = (String, u64, Option<SystemTime>);

fn verify_authenticode_and_metadata(path: &str) -> VerifiedBinaryInfo {
    static CACHE: OnceLock<Mutex<HashMap<BinaryCacheKey, VerifiedBinaryInfo>>> = OnceLock::new();
    let cache_key = std::fs::metadata(path)
        .ok()
        .map(|meta| (path.to_owned(), meta.len(), meta.modified().ok()));
    if let Some(key) = &cache_key {
        let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(cached) = map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .cloned()
        {
            return cached;
        }
    }

    let mut wide: Vec<u16> = Path::new(path).as_os_str().encode_wide().collect();
    wide.push(0);

    let (signature_verified, signature_tampered, signer_source_wide) =
        verify_embedded_or_catalog_signature(&wide);
    let publisher_name = if signature_verified {
        extract_signer_publisher_name(signer_source_wide.as_deref().unwrap_or(&wide))
    } else {
        None
    };
    let (product_name, original_filename) = extract_pe_version_strings(&wide);

    let info = VerifiedBinaryInfo {
        publisher_name,
        product_name,
        original_filename,
        signature_verified,
        signature_tampered,
    };

    if let Some(key) = cache_key {
        let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
        if guard.len() >= 256 {
            guard.clear();
        }
        guard.insert(key, info.clone());
    }
    info
}

const TRUST_E_NOSIGNATURE: u32 = 0x800B_0100;

fn verify_embedded_or_catalog_signature(wide_path: &[u16]) -> (bool, bool, Option<Vec<u16>>) {
    let mut file_info: WINTRUST_FILE_INFO = unsafe { std::mem::zeroed() };
    file_info.cbStruct = std::mem::size_of::<WINTRUST_FILE_INFO>() as u32;
    file_info.pcwszFilePath = wide_path.as_ptr();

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
    // SAFETY: verifies Authenticode signature without UI (`INVALID_HANDLE_VALUE` per MSDN)
    // and closes verification state handle.
    let status = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    if status == 0 {
        return (true, false, None);
    }
    if status as u32 == TRUST_E_NOSIGNATURE
        && let Some((cat_status, cat_wide)) = verify_catalog_signature(wide_path)
    {
        let verified = cat_status == 0;
        let tampered = !verified && (cat_status as u32) != TRUST_E_NOSIGNATURE;
        return (verified, tampered, verified.then_some(cat_wide));
    }
    let tampered = (status as u32) != TRUST_E_NOSIGNATURE;
    (false, tampered, None)
}

struct OwnedWinHandle(HANDLE);
impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

struct OwnedCatAdmin(isize);
impl Drop for OwnedCatAdmin {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                CryptCATAdminReleaseContext(self.0, 0);
            }
        }
    }
}

struct OwnedCatInfo {
    admin: isize,
    info: isize,
}
impl Drop for OwnedCatInfo {
    fn drop(&mut self) {
        if self.admin != 0 && self.info != 0 {
            unsafe {
                CryptCATAdminReleaseCatalogContext(self.admin, self.info, 0);
            }
        }
    }
}

fn verify_catalog_signature(wide_path: &[u16]) -> Option<(i32, Vec<u16>)> {
    // SAFETY: opens read-only file handle and verifies system catalog signatures via WinTrust.
    let file_handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if file_handle.is_null() || file_handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let file_guard = OwnedWinHandle(file_handle);

    let sha256_wide: Vec<u16> = "SHA256\0".encode_utf16().collect();
    let mut cat_admin: isize = 0;
    let acquired = unsafe {
        CryptCATAdminAcquireContext2(
            &mut cat_admin,
            ptr::null(),
            sha256_wide.as_ptr(),
            ptr::null(),
            0,
        ) != 0
            || CryptCATAdminAcquireContext2(
                &mut cat_admin,
                ptr::null(),
                ptr::null(),
                ptr::null(),
                0,
            ) != 0
    };
    if !acquired || cat_admin == 0 {
        return None;
    }
    let admin_guard = OwnedCatAdmin(cat_admin);

    let mut hash_len: u32 = 0;
    let _ = unsafe {
        CryptCATAdminCalcHashFromFileHandle2(
            admin_guard.0,
            file_guard.0,
            &mut hash_len,
            ptr::null_mut(),
            0,
        )
    };
    if hash_len == 0 || hash_len > 256 {
        return None;
    }
    let mut hash = vec![0u8; hash_len as usize];
    if unsafe {
        CryptCATAdminCalcHashFromFileHandle2(
            admin_guard.0,
            file_guard.0,
            &mut hash_len,
            hash.as_mut_ptr(),
            0,
        )
    } == 0
    {
        return None;
    }
    hash.truncate(hash_len as usize);

    let mut prev_cat: isize = 0;
    let cat_info = unsafe {
        CryptCATAdminEnumCatalogFromHash(
            admin_guard.0,
            hash.as_ptr(),
            hash.len() as u32,
            0,
            &mut prev_cat,
        )
    };
    if cat_info == 0 {
        return None;
    }
    let cat_info_guard = OwnedCatInfo {
        admin: admin_guard.0,
        info: cat_info,
    };

    let mut ci: CATALOG_INFO = unsafe { std::mem::zeroed() };
    ci.cbStruct = std::mem::size_of::<CATALOG_INFO>() as u32;
    if unsafe { CryptCATCatalogInfoFromContext(cat_info_guard.info, &mut ci, 0) } == 0 {
        return None;
    }
    let cat_len = ci
        .wszCatalogFile
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(ci.wszCatalogFile.len());
    let mut cat_wide = ci.wszCatalogFile[..cat_len].to_vec();
    cat_wide.push(0);

    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut tag_str = String::with_capacity(hash.len() * 2);
    for &b in &hash {
        tag_str.push(HEX[(b >> 4) as usize] as char);
        tag_str.push(HEX[(b & 0x0F) as usize] as char);
    }
    let mut tag_wide: Vec<u16> = tag_str.encode_utf16().collect();
    tag_wide.push(0);

    let mut wci: WINTRUST_CATALOG_INFO = unsafe { std::mem::zeroed() };
    wci.cbStruct = std::mem::size_of::<WINTRUST_CATALOG_INFO>() as u32;
    wci.pcwszCatalogFilePath = cat_wide.as_ptr();
    wci.pcwszMemberTag = tag_wide.as_ptr();
    wci.pcwszMemberFilePath = wide_path.as_ptr();
    wci.hMemberFile = file_guard.0;
    wci.pbCalculatedFileHash = hash.as_mut_ptr();
    wci.cbCalculatedFileHash = hash.len() as u32;
    wci.hCatAdmin = admin_guard.0;

    let mut data: WINTRUST_DATA = unsafe { std::mem::zeroed() };
    data.cbStruct = std::mem::size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_CATALOG;
    data.Anonymous = WINTRUST_DATA_0 { pCatalog: &mut wci };
    data.dwStateAction = WTD_STATEACTION_VERIFY;

    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let status = unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe {
        WinVerifyTrust(
            INVALID_HANDLE_VALUE,
            &mut action,
            (&mut data as *mut WINTRUST_DATA).cast(),
        );
    }
    Some((status, cat_wide))
}

struct OwnedCertStore(HCERTSTORE);
impl Drop for OwnedCertStore {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CertCloseStore(self.0, 0);
            }
        }
    }
}

struct OwnedCryptMsg(*mut core::ffi::c_void);
impl Drop for OwnedCryptMsg {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CryptMsgClose(self.0);
            }
        }
    }
}

struct OwnedCertContext(*const CERT_CONTEXT);
impl Drop for OwnedCertContext {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CertFreeCertificateContext(self.0);
            }
        }
    }
}

fn extract_signer_publisher_name(wide_path: &[u16]) -> Option<String> {
    let mut encoding: u32 = 0;
    let mut content_type: u32 = 0;
    let mut format_type: u32 = 0;
    let mut store: HCERTSTORE = ptr::null_mut();
    let mut msg: *mut core::ffi::c_void = ptr::null_mut();

    // SAFETY: queries PKCS#7 embedded or catalog signature object and wraps handles in RAII guards.
    let ok = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide_path.as_ptr().cast(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED | CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            &mut encoding,
            &mut content_type,
            &mut format_type,
            &mut store,
            &mut msg,
            ptr::null_mut(),
        )
    };
    if ok == 0 || store.is_null() || msg.is_null() {
        if !msg.is_null() {
            unsafe {
                CryptMsgClose(msg);
            }
        }
        if !store.is_null() {
            unsafe {
                CertCloseStore(store, 0);
            }
        }
        return None;
    }
    let _store_guard = OwnedCertStore(store);
    let _msg_guard = OwnedCryptMsg(msg);

    let mut signer_size: u32 = 0;
    if unsafe {
        CryptMsgGetParam(
            msg,
            CMSG_SIGNER_INFO_PARAM,
            0,
            ptr::null_mut(),
            &mut signer_size,
        )
    } == 0
        || (signer_size as usize) < std::mem::size_of::<CMSG_SIGNER_INFO>()
    {
        return None;
    }
    // Allocate 8-byte aligned storage so casting to `*const CMSG_SIGNER_INFO` satisfies alignment.
    let words = (signer_size as usize).div_ceil(std::mem::size_of::<u64>());
    let mut signer_buf = vec![0u64; words];
    if unsafe {
        CryptMsgGetParam(
            msg,
            CMSG_SIGNER_INFO_PARAM,
            0,
            signer_buf.as_mut_ptr().cast(),
            &mut signer_size,
        )
    } == 0
    {
        return None;
    }
    let signer = unsafe { &*(signer_buf.as_ptr().cast::<CMSG_SIGNER_INFO>()) };
    let mut cert_info: CERT_INFO = unsafe { std::mem::zeroed() };
    cert_info.Issuer = signer.Issuer;
    cert_info.SerialNumber = signer.SerialNumber;

    let cert_ctx = unsafe {
        CertFindCertificateInStore(
            store,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            0,
            CERT_FIND_SUBJECT_CERT,
            (&cert_info as *const CERT_INFO).cast(),
            ptr::null(),
        )
    };
    if cert_ctx.is_null() {
        return None;
    }
    let _cert_guard = OwnedCertContext(cert_ctx);

    let len = unsafe {
        CertGetNameStringW(
            cert_ctx,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            ptr::null(),
            ptr::null_mut(),
            0,
        )
    };
    if len <= 1 || len > 1024 {
        return None;
    }
    let mut name_buf = vec![0u16; len as usize];
    let written = unsafe {
        CertGetNameStringW(
            cert_ctx,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            ptr::null(),
            name_buf.as_mut_ptr(),
            len,
        )
    };
    if written <= 1 {
        return None;
    }
    let text = OsString::from_wide(&name_buf[..(written - 1) as usize])
        .to_string_lossy()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

fn extract_pe_version_strings(wide_path: &[u16]) -> (Option<String>, Option<String>) {
    let mut dummy: u32 = 0;
    // SAFETY: queries PE version resource size and reads it into a heap buffer.
    let size = unsafe { GetFileVersionInfoSizeW(wide_path.as_ptr(), &mut dummy) };
    if size == 0 || size > 4 * 1024 * 1024 {
        return (None, None);
    }
    let mut block = vec![0u8; size as usize];
    if unsafe { GetFileVersionInfoW(wide_path.as_ptr(), 0, size, block.as_mut_ptr().cast()) } == 0 {
        return (None, None);
    }

    let mut translations: Vec<(u16, u16)> = Vec::new();
    let trans_key: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
    let mut trans_ptr: *mut core::ffi::c_void = ptr::null_mut();
    let mut trans_len: u32 = 0;
    if unsafe {
        VerQueryValueW(
            block.as_ptr().cast(),
            trans_key.as_ptr(),
            &mut trans_ptr,
            &mut trans_len,
        )
    } != 0
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let count = (trans_len as usize / 4).min(8);
        let pairs = unsafe { std::slice::from_raw_parts(trans_ptr.cast::<[u16; 2]>(), count) };
        for &[lang, cp] in pairs {
            translations.push((lang, cp));
        }
    }
    translations.push((0x0409, 0x04b0));
    translations.push((0x0409, 0x04e4));

    let query_field = |field: &str| -> Option<String> {
        for &(lang, cp) in &translations {
            let sub = format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{field}\0");
            let sub_wide: Vec<u16> = sub.encode_utf16().collect();
            let mut val_ptr: *mut core::ffi::c_void = ptr::null_mut();
            let mut val_len: u32 = 0;
            if unsafe {
                VerQueryValueW(
                    block.as_ptr().cast(),
                    sub_wide.as_ptr(),
                    &mut val_ptr,
                    &mut val_len,
                )
            } != 0
                && !val_ptr.is_null()
                && val_len > 0
            {
                let slice =
                    unsafe { std::slice::from_raw_parts(val_ptr.cast::<u16>(), val_len as usize) };
                let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let text = OsString::from_wide(&slice[..end])
                    .to_string_lossy()
                    .trim()
                    .to_owned();
                if !text.is_empty() {
                    return Some(text);
                }
            }
        }
        None
    };

    (query_field("ProductName"), query_field("OriginalFilename"))
}

const HGDI_ERROR: HGDIOBJ = -1isize as HGDIOBJ;

struct OwnedScreenDc(HDC);
impl OwnedScreenDc {
    fn acquire() -> Result<Self, BackendError> {
        let dc = unsafe { GetDC(ptr::null_mut()) };
        if dc.is_null() {
            Err(BackendError::Execution("GetDC returned null".to_owned()))
        } else {
            Ok(Self(dc))
        }
    }
}
impl Drop for OwnedScreenDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(ptr::null_mut(), self.0);
        }
    }
}

struct OwnedMemDc(HDC);
impl OwnedMemDc {
    fn create(compat: HDC) -> Result<Self, BackendError> {
        let dc = unsafe { CreateCompatibleDC(compat) };
        if dc.is_null() {
            Err(BackendError::Execution(
                "CreateCompatibleDC returned null".to_owned(),
            ))
        } else {
            Ok(Self(dc))
        }
    }
}
impl Drop for OwnedMemDc {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.0);
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl OwnedBitmap {
    fn create(compat: HDC, width: u32, height: u32) -> Result<Self, BackendError> {
        let bmp = unsafe { CreateCompatibleBitmap(compat, width as i32, height as i32) };
        if bmp.is_null() {
            Err(BackendError::Execution(
                "CreateCompatibleBitmap returned null".to_owned(),
            ))
        } else {
            Ok(Self(bmp))
        }
    }
}
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}

fn capture_hwnd_print_window(hwnd: HWND, width: u32, height: u32) -> Result<Vec<u8>, BackendError> {
    let screen_dc = OwnedScreenDc::acquire()?;
    let mem_dc = OwnedMemDc::create(screen_dc.0)?;
    let bmp = OwnedBitmap::create(screen_dc.0, width, height)?;
    // SAFETY: GDI handles are RAII-owned and deselected before `GetDIBits` per Win32 contract.
    unsafe {
        let old = SelectObject(mem_dc.0, bmp.0);
        if old.is_null() || old == HGDI_ERROR {
            return Err(BackendError::Execution("SelectObject failed".to_owned()));
        }
        let ok = PrintWindow(hwnd, mem_dc.0, PW_RENDERFULLCONTENT) != 0;
        SelectObject(mem_dc.0, old);
        if ok {
            read_bitmap_rgba(screen_dc.0, bmp.0, width, height)
        } else {
            Err(BackendError::Execution(
                "PrintWindow(PW_RENDERFULLCONTENT) failed".to_owned(),
            ))
        }
    }
}

fn capture_virtual_desktop_bitblt(
    vx: i32,
    vy: i32,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, BackendError> {
    let screen_dc = OwnedScreenDc::acquire()?;
    let mem_dc = OwnedMemDc::create(screen_dc.0)?;
    let bmp = OwnedBitmap::create(screen_dc.0, width, height)?;
    // SAFETY: GDI handles are RAII-owned and deselected before `GetDIBits` per Win32 contract.
    unsafe {
        let old = SelectObject(mem_dc.0, bmp.0);
        if old.is_null() || old == HGDI_ERROR {
            return Err(BackendError::Execution("SelectObject failed".to_owned()));
        }
        let ok = BitBlt(
            mem_dc.0,
            0,
            0,
            width as i32,
            height as i32,
            screen_dc.0,
            vx,
            vy,
            SRCCOPY,
        ) != 0;
        SelectObject(mem_dc.0, old);
        if ok {
            read_bitmap_rgba(screen_dc.0, bmp.0, width, height)
        } else {
            Err(BackendError::Execution("BitBlt capture failed".to_owned()))
        }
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
