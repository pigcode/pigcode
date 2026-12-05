//! Native macOS Computer Use driver built on Apple system frameworks (`CoreGraphics`,
//! `ApplicationServices` / `AXUIElement`, `CoreFoundation`, and `AppKit` via `objc2-app-kit`).
//!
//! Capabilities:
//! - Real TCC readiness checks (`CGPreflightScreenCaptureAccess`, `AXIsProcessTrusted`,
//!   `CGPreflightListenEventAccess`).
//! - Multi-monitor Retina & negative-offset geometry (`CGGetActiveDisplayList`, `CGDisplayBounds`).
//! - Verified window enumeration with real `bundle_id` (`NSRunningApplication`) and Pigcode
//!   self-window exclusion (`ExcludedWindowRegistry`).
//! - Per-window background capture (`kCGWindowListOptionIncludingWindow`) & display capture into
//!   straight RGBA8, plus automatic sensitive-window redaction rect calculation.
//! - Recursive `AXUIElement` tree capture (masking `AXSecureTextField`) and cursor-free semantic
//!   `AXPress` / `AXSetValue`.
//! - Synthesized `CGEvent` pointer, scroll, key-chord, and full Unicode/CJK input tagged with
//!   `kCGEventSourceUserData = synthetic_event_magic` for hardware kill-switch distinction.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_double, c_int, c_long, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use objc2::rc::Retained;
use objc2_app_kit::{NSApplicationActivationOptions, NSRunningApplication, NSWorkspace};
use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::{
    AppIdentity, AxNode, BackendError, ComputerAction, DesktopLeaseManager, DisplayInfo,
    ExecutionTier, KillSwitch, KillSwitchReason, MouseButton, PermissionState, PermissionStatus,
    PlatformBackend, PolicyEngine, RectI32, ScrollDirection, TargetContext, WindowInfo,
};

use crate::{
    ExcludedWindowRegistry, HardwareKillSwitchGuard, OsPermissionKind, compute_sensitive_rects,
};

// ---------------------------------------------------------------------------
// Minimal audited Apple CoreFoundation / CoreGraphics / ApplicationServices FFI
// ---------------------------------------------------------------------------

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFArrayRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNumberRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFIndex = c_long;
type CGDirectDisplayID = u32;
type CGWindowID = u32;
type CGError = i32;
type CGImageRef = *const c_void;
type CGColorSpaceRef = *const c_void;
type CGContextRef = *const c_void;
type CGEventRef = *mut c_void;
type CGEventSourceRef = *const c_void;
type CGEventTapProxy = *mut c_void;
type CFMachPortRef = *mut c_void;
type CFRunLoopSourceRef = *mut c_void;
type CFRunLoopRef = *mut c_void;
type AXUIElementRef = *const c_void;
type AXValueRef = *const c_void;

type CGEventTapCallBack = unsafe extern "C" fn(
    proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGPoint {
    x: c_double,
    y: c_double,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGSize {
    width: c_double,
    height: c_double,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT64_TYPE: c_long = 4;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
const K_CG_WINDOW_IMAGE_BEST_RESOLUTION: u32 = 1 << 3;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
const K_CG_BITMAP_BYTE_ORDER_32_BIG: u32 = 4 << 12;
const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;

const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_KEY_DOWN: u32 = 10;
const K_CG_SESSION_EVENT_TAP: u32 = 1;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const K_CG_EVENT_FLAG_MASK_SHIFT: u64 = 0x0002_0000;
const K_CG_EVENT_FLAG_MASK_CONTROL: u64 = 0x0004_0000;
const K_CG_KEYBOARD_EVENT_KEYCODE: u32 = 9;
const MACOS_KEYCODE_ESCAPE: i64 = 53;

const K_CG_MOUSE_EVENT_CLICK_STATE: u32 = 1;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
const K_AX_ERROR_SUCCESS: i32 = 0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFStringCreateWithBytes(
        alloc: CFAllocatorRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: u32,
    ) -> u8;
    fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: u32) -> CFIndex;
    fn CFNumberGetValue(number: CFNumberRef, the_type: c_long, value_ptr: *mut c_void) -> u8;
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFArrayGetTypeID() -> usize;
    fn CFDictionaryGetTypeID() -> usize;
    fn CFMachPortCreateRunLoopSource(
        allocator: CFAllocatorRef,
        port: CFMachPortRef,
        order: CFIndex,
    ) -> CFRunLoopSourceRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: c_double,
        return_after_source_handled: u8,
    ) -> i32;
    static kCFRunLoopDefaultMode: CFStringRef;
    static kCFRunLoopCommonModes: CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> CGError;
    fn CGDisplayBounds(display: CGDirectDisplayID) -> CGRect;
    fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
    fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
    fn CGDisplayIsMain(display: CGDirectDisplayID) -> bool;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: CGWindowID) -> CFArrayRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
    fn CGWindowListCreateImage(
        screen_bounds: CGRect,
        list_option: u32,
        window_id: CGWindowID,
        image_option: u32,
    ) -> CGImageRef;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageRelease(image: CGImageRef);
    fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    fn CGColorSpaceRelease(space: CGColorSpaceRef);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    fn CGContextDrawImage(c: CGContextRef, rect: CGRect, image: CGImageRef);
    fn CGContextRelease(c: CGContextRef);
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateScrollWheelEvent(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: c_long,
        unicode_string: *const u16,
    );
    fn CGEventSetFlags(event: CGEventRef, flags: u64);
    fn CGEventGetFlags(event: CGEventRef) -> u64;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: CGEventTapCallBack,
        user_info: *mut c_void,
    ) -> CFMachPortRef;
    fn CGEventTapEnable(tap: CFMachPortRef, enable: bool);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: c_int) -> AXUIElementRef;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut c_int) -> i32;
    fn AXUIElementCopyElementAtPosition(
        application: AXUIElementRef,
        x: f32,
        y: f32,
        element: *mut AXUIElementRef,
    ) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    fn AXValueGetValue(value: AXValueRef, the_type: u32, value_ptr: *mut c_void) -> bool;
}

/// Owned wrapper over a retained `CFTypeRef` releasing cleanly on `Drop`.
struct CfOwned(CFTypeRef);

// SAFETY: CoreFoundation immutable values / AXUIElementRef handles are safe to transfer across threads
// when access is synchronized by Mutex and released via CFRelease.
unsafe impl Send for CfOwned {}

impl CfOwned {
    fn new(ptr: CFTypeRef) -> Option<Self> {
        (!ptr.is_null()).then_some(Self(ptr))
    }

    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was retained/created by CF/AX and owned uniquely by this wrapper.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_str(s: &str) -> Option<CfOwned> {
    // SAFETY: valid UTF-8 slice pointer and byte length passed to CFStringCreateWithBytes.
    let ptr = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            s.as_ptr(),
            s.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfOwned::new(ptr)
}

fn cf_to_string(cf: CFTypeRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: verifies runtime type ID is CFString before calling CFString APIs.
    unsafe {
        if CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let len = CFStringGetLength(cf);
        let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        let mut buf = vec![0u8; max_bytes.max(1) as usize];
        if CFStringGetCString(
            cf,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        let cstr = CStr::from_ptr(buf.as_ptr().cast::<c_char>());
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn cf_dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let k = cf_str(key)?;
    // SAFETY: `dict` is a valid CFDictionaryRef and `k` is a live CFStringRef.
    let val = unsafe { CFDictionaryGetValue(dict, k.as_ptr()) };
    if val.is_null() {
        return None;
    }
    let mut out: i64 = 0;
    // SAFETY: reads i64 into aligned stack slot.
    let ok =
        unsafe { CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) };
    (ok != 0).then_some(out)
}

fn cf_dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let k = cf_str(key)?;
    // SAFETY: `dict` is a valid CFDictionaryRef and `k` is a live CFStringRef.
    let val = unsafe { CFDictionaryGetValue(dict, k.as_ptr()) };
    cf_to_string(val)
}

fn cf_dict_rect(dict: CFDictionaryRef, key: &str) -> Option<RectI32> {
    let k = cf_str(key)?;
    // SAFETY: verifies value is CFDictionary before passing to CGRectMakeWithDictionaryRepresentation.
    unsafe {
        let val = CFDictionaryGetValue(dict, k.as_ptr());
        if val.is_null() || CFGetTypeID(val) != CFDictionaryGetTypeID() {
            return None;
        }
        let mut rect = CGRect::default();
        if !CGRectMakeWithDictionaryRepresentation(val, &mut rect) {
            return None;
        }
        Some(RectI32::new(
            rect.origin.x.round() as i32,
            rect.origin.y.round() as i32,
            rect.size.width.round().max(0.0) as u32,
            rect.size.height.round().max(0.0) as u32,
        ))
    }
}

fn ax_copy_attr(elem: AXUIElementRef, attr: &str) -> Option<CfOwned> {
    let k = cf_str(attr)?;
    let mut out: CFTypeRef = ptr::null();
    // SAFETY: valid AXUIElementRef and CFStringRef attribute name.
    let status = unsafe { AXUIElementCopyAttributeValue(elem, k.as_ptr(), &mut out) };
    if status == K_AX_ERROR_SUCCESS {
        CfOwned::new(out)
    } else {
        None
    }
}

fn ax_attr_string(elem: AXUIElementRef, attr: &str) -> Option<String> {
    let val = ax_copy_attr(elem, attr)?;
    cf_to_string(val.as_ptr())
}

fn ax_attr_bool(elem: AXUIElementRef, attr: &str) -> bool {
    let Some(val) = ax_copy_attr(elem, attr) else {
        return false;
    };
    // SAFETY: verifies CFBoolean type ID before dereferencing boolean value.
    unsafe {
        CFGetTypeID(val.as_ptr()) == CFBooleanGetTypeID() && CFBooleanGetValue(val.as_ptr()) != 0
    }
}

fn ax_attr_bounds(elem: AXUIElementRef) -> Option<RectI32> {
    let pos_val = ax_copy_attr(elem, "AXPosition")?;
    let size_val = ax_copy_attr(elem, "AXSize")?;
    let mut pt = CGPoint::default();
    let mut sz = CGSize::default();
    // SAFETY: AXValueGetValue writes CGPoint / CGSize when type tag matches.
    let ok_p = unsafe {
        AXValueGetValue(
            pos_val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut pt as *mut CGPoint).cast(),
        )
    };
    let ok_s = unsafe {
        AXValueGetValue(
            size_val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut sz as *mut CGSize).cast(),
        )
    };
    (ok_p && ok_s).then(|| {
        RectI32::new(
            pt.x.round() as i32,
            pt.y.round() as i32,
            sz.width.round().max(0.0) as u32,
            sz.height.round().max(0.0) as u32,
        )
    })
}

fn bundle_id_for_pid(pid: i32) -> String {
    // SAFETY: NSRunningApplication::runningApplicationWithProcessIdentifier is thread-safe.
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        && let Some(bid) = app.bundleIdentifier()
    {
        return bid.to_string();
    }
    String::new()
}

fn frontmost_pid() -> Option<i32> {
    // NSWorkspace's cached state can lag when queried by the headless Host.
    // SAFETY: the returned AX elements are retained and released by CfOwned.
    if unsafe { AXIsProcessTrusted() }
        && let Some(system) = CfOwned::new(unsafe { AXUIElementCreateSystemWide() })
        && let Some(app) = ax_copy_attr(system.as_ptr(), "AXFocusedApplication")
    {
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.as_ptr(), &mut pid) } == K_AX_ERROR_SUCCESS {
            return Some(pid);
        }
    }
    let ws = NSWorkspace::sharedWorkspace();
    ws.frontmostApplication().map(|app| app.processIdentifier())
}

fn validate_app_query(app: &str) -> Result<&str, BackendError> {
    let app = app.trim();
    if let Some(reason) = PolicyEngine::hard_block_app_query(app) {
        return Err(BackendError::PermissionDenied(reason));
    }
    if app
        .chars()
        .any(|c| matches!(c, '\0' | '\n' | '\r' | ';' | '`' | '$'))
    {
        return Err(BackendError::Execution(format!(
            "invalid macOS app identifier `{app}`"
        )));
    }
    Ok(app)
}

fn open_app(app: &str) -> Result<String, BackendError> {
    let app = validate_app_query(app)?;
    let is_bundle_id = app.contains('.') && !app.contains(' ');
    let status = std::process::Command::new("/usr/bin/open")
        .args([if is_bundle_id { "-b" } else { "-a" }, app])
        .status()
        .map_err(|e| BackendError::Execution(format!("macOS open failed: {e}")))?;
    if !status.success() {
        return Err(BackendError::NotFound(format!(
            "未找到或无法打开 macOS 应用 `{app}`"
        )));
    }
    Ok(format!("opened `{app}`"))
}

fn running_app(query: &str) -> Option<Retained<NSRunningApplication>> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .find(|app| {
            app.bundleIdentifier()
                .is_some_and(|id| id.to_string().eq_ignore_ascii_case(query))
                || app
                    .localizedName()
                    .is_some_and(|name| name.to_string().eq_ignore_ascii_case(query))
        })
}

fn raise_accessible_app(pid: i32) {
    // AppKit activation may be deferred by macOS. AX can raise an existing window
    // when the user has already granted Accessibility permission.
    // SAFETY: all attributes and the AX application are retained for these calls.
    if unsafe { AXIsProcessTrusted() }
        && let Some(app) = CfOwned::new(unsafe { AXUIElementCreateApplication(pid) })
    {
        if let Some(frontmost) = cf_str("AXFrontmost") {
            unsafe {
                AXUIElementSetAttributeValue(app.as_ptr(), frontmost.as_ptr(), kCFBooleanTrue)
            };
        }
        if let Some(window) = ax_copy_attr(app.as_ptr(), "AXFocusedWindow")
            .or_else(|| ax_copy_attr(app.as_ptr(), "AXMainWindow"))
            && let Some(raise) = cf_str("AXRaise")
        {
            unsafe { AXUIElementPerformAction(window.as_ptr(), raise.as_ptr()) };
        }
    }
}

/// Concrete macOS [`PlatformBackend`].
pub struct MacOsNativeBackend {
    excluded: ExcludedWindowRegistry,
    ax_cache: Arc<Mutex<HashMap<String, CfOwned>>>,
}

impl MacOsNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        Self {
            excluded,
            ax_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn focus_app(query: &str) -> Result<String, BackendError> {
        let query = validate_app_query(query)?;
        let target = running_app(query)
            .ok_or_else(|| BackendError::NotFound(format!("macOS 应用 `{query}` 尚未运行")))?;

        let pid = target.processIdentifier();
        let identity = AppIdentity::MacOs {
            bundle_id: target
                .bundleIdentifier()
                .map_or_else(String::new, |id| id.to_string()),
            team_id: None,
            code_signed: false,
        };
        if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
            return Err(BackendError::PermissionDenied(reason));
        }

        target.unhide();
        target.activateWithOptions(NSApplicationActivationOptions::empty());
        raise_accessible_app(pid);
        for _ in 0..30 {
            if frontmost_pid() == Some(pid) {
                return Ok(format!("focused `{query}`"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(BackendError::Execution(format!(
            "macOS 未将应用 `{query}` 切换到前台"
        )))
    }

    fn list_displays_sync(&self) -> Result<Vec<DisplayInfo>, BackendError> {
        let mut ids = [0 as CGDirectDisplayID; 16];
        let mut count: u32 = 0;
        // SAFETY: passes valid mutable buffer and count out-pointer to CGGetActiveDisplayList.
        let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
        if err != 0 {
            return Err(BackendError::Execution(format!(
                "CGGetActiveDisplayList failed with CGError {err}"
            )));
        }

        let mut out = Vec::with_capacity(count as usize);
        for (idx, &did) in ids.iter().take(count as usize).enumerate() {
            // SAFETY: `did` is an active CGDirectDisplayID returned by CGGetActiveDisplayList.
            let (bounds, pw, ph, is_main) = unsafe {
                (
                    CGDisplayBounds(did),
                    CGDisplayPixelsWide(did) as u32,
                    CGDisplayPixelsHigh(did) as u32,
                    CGDisplayIsMain(did),
                )
            };
            let lw = bounds.size.width.round().max(1.0) as u32;
            let lh = bounds.size.height.round().max(1.0) as u32;
            let scale = if lw > 0 {
                (f64::from(pw) / f64::from(lw)).max(1.0)
            } else {
                1.0
            };
            out.push(DisplayInfo {
                id: format!("display_{did}"),
                name: if is_main {
                    "主显示器".to_owned()
                } else {
                    format!("显示器 {}", idx + 1)
                },
                origin_x: bounds.origin.x.round() as i32,
                origin_y: bounds.origin.y.round() as i32,
                logical_width: lw,
                logical_height: lh,
                physical_width: pw.max(lw),
                physical_height: ph.max(lh),
                scale_factor: scale,
                is_primary: is_main,
            });
        }
        Ok(out)
    }

    fn list_windows_sync(&self) -> Result<Vec<WindowInfo>, BackendError> {
        let options =
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
        // SAFETY: CoreGraphics returns retained CFArrayRef of CFDictionaryRef window entries.
        let Some(arr) = CfOwned::new(unsafe { CGWindowListCopyWindowInfo(options, 0) }) else {
            return Ok(Vec::new());
        };
        let active_pid = frontmost_pid();
        let my_pid = std::process::id();
        let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
        let mut out = Vec::new();
        let mut bundle_cache: HashMap<i32, String> = HashMap::new();

        for i in 0..count {
            // SAFETY: index is within `[0, count)` of valid CFArrayRef.
            let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
            if dict.is_null() {
                continue;
            }
            let layer = cf_dict_i64(dict, "kCGWindowLayer").unwrap_or(-1);
            if layer != 0 {
                continue;
            }
            let Some(wid) =
                cf_dict_i64(dict, "kCGWindowNumber").and_then(|v| u64::try_from(v).ok())
            else {
                continue;
            };
            let pid = cf_dict_i64(dict, "kCGWindowOwnerPID").unwrap_or(0) as u32;
            let bounds = cf_dict_rect(dict, "kCGWindowBounds").unwrap_or(RectI32::new(0, 0, 0, 0));
            if bounds.width < 10 || bounds.height < 10 {
                continue;
            }
            let app_name = cf_dict_string(dict, "kCGWindowOwnerName").unwrap_or_default();
            let title = cf_dict_string(dict, "kCGWindowName").unwrap_or_else(|| app_name.clone());
            let bundle_id = bundle_cache
                .entry(pid as i32)
                .or_insert_with(|| bundle_id_for_pid(pid as i32))
                .clone();

            let identity = AppIdentity::MacOs {
                bundle_id: if bundle_id.is_empty() {
                    app_name.clone()
                } else {
                    bundle_id
                },
                team_id: None,
                code_signed: true,
            };
            let is_sensitive_excluded = pid == my_pid
                || self.excluded.contains(wid)
                || PolicyEngine::hard_block_reason(&identity).is_some();

            out.push(WindowInfo {
                window_id: wid.to_string(),
                pid,
                title,
                app_name,
                identity,
                bounds,
                is_focused: active_pid.is_some_and(|fp| fp as u32 == pid),
                is_minimized: false,
                is_sensitive_excluded,
            });
        }
        Ok(out)
    }

    fn capture_rgba_sync(&self, window_id: Option<&str>) -> Result<RawCaptureFrame, BackendError> {
        // SAFETY: pure preflight boolean query.
        if !unsafe { CGPreflightScreenCaptureAccess() } {
            return Err(BackendError::PermissionDenied(
                "尚未授予 macOS「录屏与系统录音」权限，请在系统设置开启后重试".to_owned(),
            ));
        }

        let displays = self.list_displays_sync()?;
        let primary_display = displays
            .iter()
            .find(|d| d.is_primary)
            .or_else(|| displays.first())
            .cloned()
            .unwrap_or(DisplayInfo {
                id: "display_main".to_owned(),
                name: "主显示器".to_owned(),
                origin_x: 0,
                origin_y: 0,
                logical_width: 1440,
                logical_height: 900,
                physical_width: 1440,
                physical_height: 900,
                scale_factor: 1.0,
                is_primary: true,
            });

        let windows = self.list_windows_sync().unwrap_or_default();
        let target_wid: Option<u32> = window_id.and_then(|s| s.parse::<u32>().ok());
        if let Some(wid) = target_wid
            && self.excluded.contains(u64::from(wid))
        {
            return Err(BackendError::PermissionDenied(
                "拒绝截取 Pigcode 自身窗口（防自拍递归保护）".to_owned(),
            ));
        }

        let null_rect = CGRect {
            origin: CGPoint {
                x: f64::INFINITY,
                y: f64::INFINITY,
            },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };

        let (cg_img, capture_display) = if let Some(wid) = target_wid {
            // SAFETY: captures single independent window even when occluded.
            let img = unsafe {
                CGWindowListCreateImage(
                    null_rect,
                    K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
                    wid,
                    K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING | K_CG_WINDOW_IMAGE_BEST_RESOLUTION,
                )
            };
            let win_disp = windows
                .iter()
                .find(|w| w.window_id == wid.to_string())
                .map(|w| DisplayInfo {
                    id: format!("window_{wid}"),
                    name: w.title.clone(),
                    origin_x: w.bounds.x,
                    origin_y: w.bounds.y,
                    logical_width: w.bounds.width.max(1),
                    logical_height: w.bounds.height.max(1),
                    physical_width: w.bounds.width.max(1),
                    physical_height: w.bounds.height.max(1),
                    scale_factor: primary_display.scale_factor,
                    is_primary: false,
                })
                .unwrap_or_else(|| primary_display.clone());
            (img, win_disp)
        } else {
            let bounds = CGRect {
                origin: CGPoint {
                    x: f64::from(primary_display.origin_x),
                    y: f64::from(primary_display.origin_y),
                },
                size: CGSize {
                    width: f64::from(primary_display.logical_width),
                    height: f64::from(primary_display.logical_height),
                },
            };
            // SAFETY: captures on-screen display pixels excluding desktop elements.
            let img = unsafe {
                CGWindowListCreateImage(
                    bounds,
                    K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
                    0,
                    K_CG_WINDOW_IMAGE_BEST_RESOLUTION,
                )
            };
            (img, primary_display.clone())
        };

        let (width, height, rgba) = if !cg_img.is_null() {
            let res = cg_image_to_rgba(cg_img);
            // SAFETY: `cg_img` is non-null and owned by us.
            unsafe { CGImageRelease(cg_img) };
            res?
        } else {
            // Fallback for macOS 15+ environments where CGWindowListCreateImage is gated:
            // invoke Apple's built-in `/usr/sbin/screencapture -x -o` silently to temp PNG.
            capture_via_screencapture_cli(target_wid)?
        };

        let sensitive_rects = if target_wid.is_some() {
            Vec::new()
        } else {
            compute_sensitive_rects(&windows, &capture_display, width, height)
        };

        Ok(RawCaptureFrame {
            width,
            height,
            rgba,
            display: capture_display,
            sensitive_rects,
        })
    }

    fn ax_snapshot_sync(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> Result<Vec<AxNode>, BackendError> {
        // SAFETY: pure boolean accessibility trust check.
        if !unsafe { AXIsProcessTrusted() } {
            return Err(BackendError::PermissionDenied(
                "尚未授予 macOS「辅助功能」权限，无法读取语义无障碍树".to_owned(),
            ));
        }

        let windows = self.list_windows_sync()?;
        let target_pid = if let Some(wid) = window_id {
            windows
                .iter()
                .find(|w| w.window_id == wid)
                .map(|w| w.pid as i32)
        } else {
            windows
                .iter()
                .find(|w| w.is_focused && !w.is_sensitive_excluded)
                .map(|w| w.pid as i32)
        }
        .or_else(frontmost_pid)
        .ok_or_else(|| BackendError::NotFound("未找到可检查的目标应用窗口".to_owned()))?;

        // SAFETY: creates retained AXUIElementRef for `target_pid`.
        let Some(app_el) = CfOwned::new(unsafe { AXUIElementCreateApplication(target_pid) }) else {
            return Err(BackendError::Execution(
                "AXUIElementCreateApplication returned null".to_owned(),
            ));
        };

        let mut nodes = Vec::new();
        let mut next_id = 1usize;
        let mut cache_map: HashMap<String, CfOwned> = HashMap::new();
        let max_nodes = 150usize;

        if let Some(focused_win) = ax_copy_attr(app_el.as_ptr(), "AXFocusedWindow")
            .or_else(|| ax_copy_attr(app_el.as_ptr(), "AXMainWindow"))
        {
            walk_ax_tree(
                focused_win.as_ptr(),
                0,
                max_depth.min(16),
                max_nodes,
                &mut next_id,
                &mut nodes,
                &mut cache_map,
            );
        } else {
            walk_ax_tree(
                app_el.as_ptr(),
                0,
                max_depth.min(8),
                max_nodes,
                &mut next_id,
                &mut nodes,
                &mut cache_map,
            );
        }

        *self.ax_cache.lock().unwrap_or_else(|p| p.into_inner()) = cache_map;
        Ok(nodes)
    }

    fn execute_action_sync(
        &self,
        action: &ComputerAction,
        magic: u64,
    ) -> Result<String, BackendError> {
        match action {
            ComputerAction::AxPress { element_id } => {
                let guard = self.ax_cache.lock().unwrap_or_else(|p| p.into_inner());
                let elem = guard.get(element_id).ok_or_else(|| {
                    BackendError::NotFound(format!(
                        "未在最新 AX 快照中找到元素 `{element_id}`，请先执行 ax_snapshot"
                    ))
                })?;
                let act = cf_str("AXPress").ok_or_else(|| {
                    BackendError::Execution("failed to allocate AXPress CFString".to_owned())
                })?;
                // SAFETY: `elem` is retained in `ax_cache` for the duration of this guard.
                let err = unsafe { AXUIElementPerformAction(elem.as_ptr(), act.as_ptr()) };
                if err != K_AX_ERROR_SUCCESS {
                    return Err(BackendError::Execution(format!(
                        "AXUIElementPerformAction(AXPress) failed with AXError {err}"
                    )));
                }
                Ok(format!("ax_press({element_id})"))
            }
            ComputerAction::AxSetValue { element_id, value } => {
                let guard = self.ax_cache.lock().unwrap_or_else(|p| p.into_inner());
                let elem = guard.get(element_id).ok_or_else(|| {
                    BackendError::NotFound(format!("未在最新 AX 快照中找到元素 `{element_id}`"))
                })?;
                let attr = cf_str("AXValue").ok_or_else(|| {
                    BackendError::Execution("failed to allocate AXValue CFString".to_owned())
                })?;
                let val = cf_str(value).ok_or_else(|| {
                    BackendError::Execution("failed to allocate value CFString".to_owned())
                })?;
                // SAFETY: valid retained AXUIElementRef and CFStringRef values.
                let err = unsafe {
                    AXUIElementSetAttributeValue(elem.as_ptr(), attr.as_ptr(), val.as_ptr())
                };
                if err != K_AX_ERROR_SUCCESS {
                    return Err(BackendError::Execution(format!(
                        "AXUIElementSetAttributeValue(AXValue) failed with AXError {err}"
                    )));
                }
                Ok(format!("ax_set_value({element_id})"))
            }
            ComputerAction::MouseMove { coordinate } => {
                post_mouse_event(
                    K_CG_EVENT_MOUSE_MOVED,
                    CGPoint {
                        x: f64::from(coordinate[0]),
                        y: f64::from(coordinate[1]),
                    },
                    0,
                    1,
                    0,
                    magic,
                )?;
                Ok(format!("moved to ({}, {})", coordinate[0], coordinate[1]))
            }
            ComputerAction::Click {
                button,
                coordinate,
                clicks,
                modifiers,
            } => {
                let pt = match coordinate {
                    Some([x, y]) => CGPoint {
                        x: f64::from(*x),
                        y: f64::from(*y),
                    },
                    None => current_cursor_point()?,
                };
                let (down_ty, up_ty, btn_id) = mouse_button_codes(*button);
                let flags = modifier_flags(modifiers);
                let count = (*clicks).clamp(1, 3);
                for c in 1..=count {
                    post_mouse_event(down_ty, pt, btn_id, i64::from(c), flags, magic)?;
                    post_mouse_event(up_ty, pt, btn_id, i64::from(c), flags, magic)?;
                }
                Ok(format!(
                    "clicked {button:?} x{count} at ({:.0}, {:.0})",
                    pt.x, pt.y
                ))
            }
            ComputerAction::MouseDown { button } => {
                let pt = current_cursor_point()?;
                let (down_ty, _, btn_id) = mouse_button_codes(*button);
                post_mouse_event(down_ty, pt, btn_id, 1, 0, magic)?;
                Ok(format!("mouse_down {button:?}"))
            }
            ComputerAction::MouseUp { button } => {
                let pt = current_cursor_point()?;
                let (_, up_ty, btn_id) = mouse_button_codes(*button);
                post_mouse_event(up_ty, pt, btn_id, 1, 0, magic)?;
                Ok(format!("mouse_up {button:?}"))
            }
            ComputerAction::Drag {
                start,
                end,
                modifiers,
            } => {
                let flags = modifier_flags(modifiers);
                let p0 = CGPoint {
                    x: f64::from(start[0]),
                    y: f64::from(start[1]),
                };
                let p1 = CGPoint {
                    x: f64::from(end[0]),
                    y: f64::from(end[1]),
                };
                post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DOWN, p0, 0, 1, flags, magic)?;
                post_mouse_event(K_CG_EVENT_LEFT_MOUSE_DRAGGED, p1, 0, 1, flags, magic)?;
                post_mouse_event(K_CG_EVENT_LEFT_MOUSE_UP, p1, 0, 1, flags, magic)?;
                Ok(format!(
                    "dragged ({}, {}) -> ({}, {})",
                    start[0], start[1], end[0], end[1]
                ))
            }
            ComputerAction::Scroll {
                direction,
                amount,
                coordinate,
                modifiers,
            } => {
                if let Some([x, y]) = coordinate {
                    post_mouse_event(
                        K_CG_EVENT_MOUSE_MOVED,
                        CGPoint {
                            x: f64::from(*x),
                            y: f64::from(*y),
                        },
                        0,
                        1,
                        0,
                        magic,
                    )?;
                }
                let step = (*amount).abs().max(1) * 40;
                let (dy, dx) = match direction {
                    ScrollDirection::Up => (step, 0),
                    ScrollDirection::Down => (-step, 0),
                    ScrollDirection::Left => (0, step),
                    ScrollDirection::Right => (0, -step),
                };
                // SAFETY: creates and posts a tagged CoreGraphics scroll wheel event.
                unsafe {
                    let ev = CGEventCreateScrollWheelEvent(
                        ptr::null(),
                        K_CG_SCROLL_EVENT_UNIT_PIXEL,
                        2,
                        dy,
                        dx,
                    );
                    if ev.is_null() {
                        return Err(BackendError::Execution(
                            "CGEventCreateScrollWheelEvent returned null".to_owned(),
                        ));
                    }
                    let flags = modifier_flags(modifiers);
                    if flags != 0 {
                        CGEventSetFlags(ev, flags);
                    }
                    CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, magic as i64);
                    CGEventPost(K_CG_HID_EVENT_TAP, ev);
                    CFRelease(ev.cast());
                }
                Ok(format!("scrolled {direction:?} {amount}"))
            }
            ComputerAction::Type { text } => {
                let utf16: Vec<u16> = text.encode_utf16().collect();
                for chunk in utf16.chunks(20) {
                    // SAFETY: posts keyDown/keyUp carrying exact UTF-16 slice (full CJK support).
                    unsafe {
                        let down = CGEventCreateKeyboardEvent(ptr::null(), 0, true);
                        let up = CGEventCreateKeyboardEvent(ptr::null(), 0, false);
                        if down.is_null() || up.is_null() {
                            if !down.is_null() {
                                CFRelease(down.cast());
                            }
                            if !up.is_null() {
                                CFRelease(up.cast());
                            }
                            return Err(BackendError::Execution(
                                "CGEventCreateKeyboardEvent returned null".to_owned(),
                            ));
                        }
                        CGEventKeyboardSetUnicodeString(
                            down,
                            chunk.len() as c_long,
                            chunk.as_ptr(),
                        );
                        CGEventKeyboardSetUnicodeString(up, chunk.len() as c_long, chunk.as_ptr());
                        CGEventSetIntegerValueField(
                            down,
                            K_CG_EVENT_SOURCE_USER_DATA,
                            magic as i64,
                        );
                        CGEventSetIntegerValueField(up, K_CG_EVENT_SOURCE_USER_DATA, magic as i64);
                        CGEventPost(K_CG_HID_EVENT_TAP, down);
                        CGEventPost(K_CG_HID_EVENT_TAP, up);
                        CFRelease(down.cast());
                        CFRelease(up.cast());
                    }
                }
                Ok(format!("typed {} chars", text.chars().count()))
            }
            ComputerAction::Key { combo, repeat } => {
                let (keycode, flags) = parse_macos_key_combo(combo)?;
                let times = (*repeat).clamp(1, 20);
                for _ in 0..times {
                    post_key_event(keycode, flags, true, magic)?;
                    post_key_event(keycode, flags, false, magic)?;
                }
                Ok(format!("pressed `{combo}` x{times}"))
            }
            ComputerAction::HoldKey { combo, duration_ms } => {
                let (keycode, flags) = parse_macos_key_combo(combo)?;
                post_key_event(keycode, flags, true, magic)?;
                std::thread::sleep(Duration::from_millis((*duration_ms).min(5_000)));
                post_key_event(keycode, flags, false, magic)?;
                Ok(format!("held `{combo}` for {duration_ms}ms"))
            }
            ComputerAction::OpenApp { app } => open_app(app),
            ComputerAction::FocusApp { app } => Self::focus_app(app),
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                Ok(format!("waited {duration_ms}ms"))
            }
            other => Ok(format!("handled {}", other.kind_name())),
        }
    }
}

impl PlatformBackend for MacOsNativeBackend {
    fn execution_tier(&self) -> ExecutionTier {
        ExecutionTier::DirectHost
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            // SAFETY: CoreGraphics / ApplicationServices preflight permission queries.
            let (screen_ok, ax_ok, input_ok) = unsafe {
                (
                    CGPreflightScreenCaptureAccess(),
                    AXIsProcessTrusted(),
                    CGPreflightListenEventAccess(),
                )
            };
            let mut guidance = Vec::new();
            if !screen_ok {
                guidance.push(
                    "请在「系统设置 → 隐私与安全性 → 录屏与系统录音」授予 Pigcode 权限。"
                        .to_owned(),
                );
            }
            if !ax_ok {
                guidance.push(
                    "请在「系统设置 → 隐私与安全性 → 辅助功能」授予 Pigcode 权限。".to_owned(),
                );
            }
            if !input_ok {
                guidance.push(
                    "如需物理键鼠急停接管监听，请在「系统设置 → 隐私与安全性 → 输入监控」授予权限。"
                        .to_owned(),
                );
            }
            Ok(PermissionStatus {
                os: "macos".to_owned(),
                screen_capture: if screen_ok {
                    PermissionState::Granted
                } else {
                    PermissionState::Denied
                },
                accessibility: if ax_ok {
                    PermissionState::Granted
                } else {
                    PermissionState::Denied
                },
                input_injection: if ax_ok {
                    PermissionState::Granted
                } else {
                    PermissionState::Denied
                },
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

            let mut is_password_field = false;
            if let Some([x, y]) = coordinate
                && unsafe { AXIsProcessTrusted() }
                && let Some(sys) = CfOwned::new(unsafe { AXUIElementCreateSystemWide() })
            {
                let mut hit: AXUIElementRef = ptr::null();
                let status = unsafe {
                    AXUIElementCopyElementAtPosition(sys.as_ptr(), x as f32, y as f32, &mut hit)
                };
                if status == K_AX_ERROR_SUCCESS
                    && let Some(el) = CfOwned::new(hit)
                {
                    let role = ax_attr_string(el.as_ptr(), "AXRole").unwrap_or_default();
                    let subrole = ax_attr_string(el.as_ptr(), "AXSubrole").unwrap_or_default();
                    is_password_field =
                        role == "AXSecureTextField" || subrole == "AXSecureTextField";
                }
            }

            Ok(TargetContext {
                window,
                is_password_field,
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
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.ax_snapshot_sync(wid.as_deref(), max_depth) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            let pt = current_cursor_point()?;
            Ok([pt.x.round() as i32, pt.y.round() as i32])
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

fn current_cursor_point() -> Result<CGPoint, BackendError> {
    // SAFETY: CGEventCreate(NULL) returns a retained dummy event carrying current global cursor location.
    unsafe {
        let ev = CGEventCreate(ptr::null());
        if ev.is_null() {
            return Err(BackendError::Execution(
                "CGEventCreate returned null".to_owned(),
            ));
        }
        let pt = CGEventGetLocation(ev);
        CFRelease(ev.cast());
        Ok(pt)
    }
}

fn mouse_button_codes(button: MouseButton) -> (u32, u32, u32) {
    match button {
        MouseButton::Left => (K_CG_EVENT_LEFT_MOUSE_DOWN, K_CG_EVENT_LEFT_MOUSE_UP, 0),
        MouseButton::Right => (K_CG_EVENT_RIGHT_MOUSE_DOWN, K_CG_EVENT_RIGHT_MOUSE_UP, 1),
        MouseButton::Middle => (K_CG_EVENT_OTHER_MOUSE_DOWN, K_CG_EVENT_OTHER_MOUSE_UP, 2),
    }
}

fn modifier_flags(modifiers: &[String]) -> u64 {
    let mut flags = 0u64;
    for m in modifiers {
        match m.trim().to_ascii_lowercase().as_str() {
            "shift" => flags |= 1 << 17,
            "ctrl" | "control" => flags |= 1 << 18,
            "alt" | "opt" | "option" => flags |= 1 << 19,
            "cmd" | "command" | "super" | "meta" => flags |= 1 << 20,
            _ => {}
        }
    }
    flags
}

fn post_mouse_event(
    mouse_type: u32,
    pt: CGPoint,
    button: u32,
    click_state: i64,
    flags: u64,
    magic: u64,
) -> Result<(), BackendError> {
    // SAFETY: creates, tags, posts, and releases a CoreGraphics mouse event.
    unsafe {
        let ev = CGEventCreateMouseEvent(ptr::null(), mouse_type, pt, button);
        if ev.is_null() {
            return Err(BackendError::Execution(
                "CGEventCreateMouseEvent returned null".to_owned(),
            ));
        }
        if flags != 0 {
            CGEventSetFlags(ev, flags);
        }
        CGEventSetIntegerValueField(ev, K_CG_MOUSE_EVENT_CLICK_STATE, click_state);
        CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, magic as i64);
        CGEventPost(K_CG_HID_EVENT_TAP, ev);
        CFRelease(ev.cast());
    }
    Ok(())
}

fn post_key_event(keycode: u16, flags: u64, down: bool, magic: u64) -> Result<(), BackendError> {
    // SAFETY: creates, tags, posts, and releases a CoreGraphics keyboard event.
    unsafe {
        let ev = CGEventCreateKeyboardEvent(ptr::null(), keycode, down);
        if ev.is_null() {
            return Err(BackendError::Execution(
                "CGEventCreateKeyboardEvent returned null".to_owned(),
            ));
        }
        if flags != 0 {
            CGEventSetFlags(ev, flags);
        }
        CGEventSetIntegerValueField(ev, K_CG_EVENT_SOURCE_USER_DATA, magic as i64);
        CGEventPost(K_CG_HID_EVENT_TAP, ev);
        CFRelease(ev.cast());
    }
    Ok(())
}

fn parse_macos_key_combo(combo: &str) -> Result<(u16, u64), BackendError> {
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
            mods.push((*p).to_owned());
        }
        parts[parts.len() - 1]
    } else {
        parts[0]
    };
    let flags = modifier_flags(&mods);
    let keycode = match key_part.to_ascii_lowercase().as_str() {
        "return" | "enter" => 36,
        "tab" => 48,
        "space" => 49,
        "backspace" | "delete" => 51,
        "escape" | "esc" => 53,
        "left" | "arrowleft" => 123,
        "right" | "arrowright" => 124,
        "down" | "arrowdown" => 125,
        "up" | "arrowup" => 126,
        "a" => 0,
        "s" => 1,
        "d" => 2,
        "f" => 3,
        "h" => 4,
        "g" => 5,
        "z" => 6,
        "x" => 7,
        "c" => 8,
        "v" => 9,
        "b" => 11,
        "q" => 12,
        "w" => 13,
        "e" => 14,
        "r" => 15,
        "y" => 16,
        "t" => 17,
        "o" => 31,
        "u" => 32,
        "i" => 34,
        "p" => 35,
        "l" => 37,
        "j" => 38,
        "k" => 40,
        "n" => 45,
        "m" => 46,
        other => {
            return Err(BackendError::Execution(format!(
                "unsupported macOS key name `{other}`"
            )));
        }
    };
    Ok((keycode, flags))
}

fn cg_image_to_rgba(img: CGImageRef) -> Result<(u32, u32, Vec<u8>), BackendError> {
    // SAFETY: `img` is a valid non-null CGImageRef.
    let (w, h) = unsafe { (CGImageGetWidth(img), CGImageGetHeight(img)) };
    if w == 0 || h == 0 {
        return Err(BackendError::Execution(
            "captured CGImage has zero dimensions".to_owned(),
        ));
    }
    let mut rgba = vec![0u8; w * h * 4];
    // SAFETY: draws CGImage into RGBA8 CGBitmapContext backed by `rgba`, then releases context & colorspace.
    unsafe {
        let cs = CGColorSpaceCreateDeviceRGB();
        if cs.is_null() {
            return Err(BackendError::Execution(
                "CGColorSpaceCreateDeviceRGB returned null".to_owned(),
            ));
        }
        let ctx = CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            w,
            h,
            8,
            w * 4,
            cs,
            K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CG_BITMAP_BYTE_ORDER_32_BIG,
        );
        CGColorSpaceRelease(cs);
        if ctx.is_null() {
            return Err(BackendError::Execution(
                "CGBitmapContextCreate returned null".to_owned(),
            ));
        }
        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: w as f64,
                height: h as f64,
            },
        };
        CGContextDrawImage(ctx, rect, img);
        CGContextRelease(ctx);
    }
    Ok((w as u32, h as u32, rgba))
}

fn capture_via_screencapture_cli(
    window_id: Option<u32>,
) -> Result<(u32, u32, Vec<u8>), BackendError> {
    let tmp_path = std::env::temp_dir().join(format!(
        "pigcode-cu-{}-{}.png",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    ));
    let mut cmd = std::process::Command::new("/usr/sbin/screencapture");
    cmd.arg("-x").arg("-o");
    if let Some(wid) = window_id {
        cmd.arg("-l").arg(wid.to_string());
    }
    cmd.arg(&tmp_path);
    let status = cmd
        .status()
        .map_err(|e| BackendError::Execution(format!("screencapture fallback failed: {e}")))?;
    if !status.success() {
        drop(std::fs::remove_file(&tmp_path));
        return Err(BackendError::PermissionDenied(
            "macOS 屏幕截图失败，请确认「录屏与系统录音」权限已授予".to_owned(),
        ));
    }
    let bytes = std::fs::read(&tmp_path).map_err(|e| {
        drop(std::fs::remove_file(&tmp_path));
        BackendError::Execution(format!("read screencapture PNG: {e}"))
    })?;
    drop(std::fs::remove_file(&tmp_path));

    let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    let mut reader = decoder
        .read_info()
        .map_err(|e| BackendError::Execution(format!("decode PNG header: {e}")))?;
    let mut raw = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
    let info = reader
        .next_frame(&mut raw)
        .map_err(|e| BackendError::Execution(format!("decode PNG frame: {e}")))?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((info.width * info.height * 4) as usize);
            for rgb in raw[..info.buffer_size()].as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        other => {
            return Err(BackendError::Execution(format!(
                "unsupported PNG color type {other:?}"
            )));
        }
    };
    Ok((info.width, info.height, rgba))
}

fn walk_ax_tree(
    elem: AXUIElementRef,
    depth: u8,
    max_depth: u8,
    max_nodes: usize,
    next_id: &mut usize,
    nodes: &mut Vec<AxNode>,
    cache: &mut HashMap<String, CfOwned>,
) {
    if depth > max_depth || nodes.len() >= max_nodes || elem.is_null() {
        return;
    }
    let role = ax_attr_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".to_owned());
    let subrole = ax_attr_string(elem, "AXSubrole").unwrap_or_default();
    let is_password = role == "AXSecureTextField" || subrole == "AXSecureTextField";
    let name = ax_attr_string(elem, "AXTitle")
        .or_else(|| ax_attr_string(elem, "AXDescription"))
        .filter(|s| !s.is_empty());
    let value = if is_password {
        Some("[REDACTED]".to_owned())
    } else {
        ax_attr_string(elem, "AXValue")
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect())
    };
    let bounds = ax_attr_bounds(elem);
    let enabled = ax_attr_bool(elem, "AXEnabled");
    let focused = ax_attr_bool(elem, "AXFocused");

    if !matches!(role.as_str(), "AXGroup" | "AXUnknown") || name.is_some() || value.is_some() {
        let id = format!("ax{}", *next_id);
        *next_id += 1;
        // SAFETY: retain element handle for subsequent `AxPress` / `AxSetValue`.
        if let Some(retained) = NonNull::new(unsafe { CFRetain(elem) }.cast_mut()) {
            cache.insert(id.clone(), CfOwned(retained.as_ptr().cast_const()));
        }
        let supports_press = matches!(
            role.as_str(),
            "AXButton" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXLink"
        );
        let supports_set_value = matches!(
            role.as_str(),
            "AXTextField" | "AXTextArea" | "AXComboBox" | "AXSearchField"
        ) && !is_password;
        nodes.push(AxNode {
            id,
            role,
            name,
            value,
            bounds,
            enabled,
            focused,
            is_password,
            supports_press,
            supports_set_value,
        });
    }

    if depth < max_depth
        && nodes.len() < max_nodes
        && let Some(children) = ax_copy_attr(elem, "AXChildren")
    {
        // SAFETY: verifies CFArray type ID before iterating child AXUIElementRefs.
        unsafe {
            if CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() {
                let count = CFArrayGetCount(children.as_ptr());
                for i in 0..count {
                    if nodes.len() >= max_nodes {
                        break;
                    }
                    let child = CFArrayGetValueAtIndex(children.as_ptr(), i);
                    walk_ax_tree(
                        child,
                        depth + 1,
                        max_depth,
                        max_nodes,
                        next_id,
                        nodes,
                        cache,
                    );
                }
            }
        }
    }
}

/// Triggers macOS TCC prompt and opens the exact System Settings Privacy pane for `kind`.
pub(crate) fn request_permission_macos(kind: OsPermissionKind) -> Result<String, String> {
    let (pane_url, label) = match kind {
        OsPermissionKind::ScreenCapture => {
            // SAFETY: macOS CoreGraphics TCC request API (no pointers passed).
            let granted = unsafe { CGRequestScreenCaptureAccess() };
            if granted {
                return Ok("「屏幕录制」权限已授予".to_owned());
            }
            (
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
                "屏幕录制",
            )
        }
        OsPermissionKind::Accessibility => {
            // SAFETY: checks current process Accessibility trust status.
            if unsafe { AXIsProcessTrusted() } {
                return Ok("「辅助功能」权限已授予".to_owned());
            }
            (
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                "辅助功能",
            )
        }
        OsPermissionKind::InputMonitoring => {
            // SAFETY: macOS CoreGraphics listen-event TCC request API.
            let granted = unsafe { CGRequestListenEventAccess() };
            if granted {
                return Ok("「输入监控」权限已授予".to_owned());
            }
            (
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent",
                "输入监控",
            )
        }
    };

    std::process::Command::new("/usr/bin/open")
        .arg(pane_url)
        .spawn()
        .map_err(|e| format!("无法打开 macOS 系统设置（{label}）：{e}"))?;
    Ok(format!(
        "已打开系统设置「隐私与安全性 → {label}」，勾选 Pigcode 后点击「检测环境」刷新"
    ))
}

struct TapContext {
    kill_switch: KillSwitch,
    leases: Option<DesktopLeaseManager>,
}

unsafe extern "C" fn hardware_kill_switch_tap_cb(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if event.is_null() || user_info.is_null() {
        return event;
    }
    // SAFETY: `user_info` stays valid for the lifetime of the CFRunLoop in `start_hardware_kill_switch_macos`.
    let ctx = unsafe { &*(user_info as *const TapContext) };
    // SAFETY: CoreGraphics guarantees `event` is a valid `CGEventRef` during callback execution.
    let user_data =
        unsafe { CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA) } as u64;
    if user_data == ctx.kill_switch.synthetic_event_magic() {
        return event;
    }

    if event_type == K_CG_EVENT_KEY_DOWN {
        // SAFETY: valid key-down CGEventRef.
        let keycode = unsafe { CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE) };
        let flags = unsafe { CGEventGetFlags(event) };
        let ctrl_shift = (flags & K_CG_EVENT_FLAG_MASK_CONTROL) != 0
            && (flags & K_CG_EVENT_FLAG_MASK_SHIFT) != 0;
        if keycode == MACOS_KEYCODE_ESCAPE && ctrl_shift {
            ctx.kill_switch.trip(KillSwitchReason::UserHotkey);
            return event;
        }
        if keycode == MACOS_KEYCODE_ESCAPE
            && ctx
                .leases
                .as_ref()
                .is_some_and(DesktopLeaseManager::has_any_active_lease)
        {
            ctx.kill_switch.observe_os_input(user_data, false);
            return event;
        }
    } else if matches!(
        event_type,
        K_CG_EVENT_LEFT_MOUSE_DOWN | K_CG_EVENT_RIGHT_MOUSE_DOWN | K_CG_EVENT_MOUSE_MOVED
    ) && ctx
        .leases
        .as_ref()
        .is_some_and(DesktopLeaseManager::has_any_active_lease)
    {
        ctx.kill_switch.observe_os_input(user_data, false);
    }

    event
}

/// Installs a listen-only macOS `CGEventTap` that trips `kill_switch` immediately on physical
/// `Ctrl+Shift+Esc` (always) or physical Escape/mouse takeover during an active Agent desktop lease.
pub(crate) fn start_hardware_kill_switch_macos(
    kill_switch: KillSwitch,
    leases: Option<DesktopLeaseManager>,
) -> Option<HardwareKillSwitchGuard> {
    // Avoid blocking or failing in environments without ListenEvent / Accessibility permissions.
    // SAFETY: pure preflight boolean query.
    let can_listen = unsafe { CGPreflightListenEventAccess() || AXIsProcessTrusted() };
    if !can_listen {
        return None;
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();

    let join_handle = std::thread::Builder::new()
        .name("pigcode-cu-killswitch".to_owned())
        .spawn(move || {
            let ctx = Box::new(TapContext {
                kill_switch,
                leases,
            });
            let ctx_ptr = Box::into_raw(ctx);
            let mask: u64 = (1u64 << K_CG_EVENT_KEY_DOWN)
                | (1u64 << K_CG_EVENT_LEFT_MOUSE_DOWN)
                | (1u64 << K_CG_EVENT_RIGHT_MOUSE_DOWN)
                | (1u64 << K_CG_EVENT_MOUSE_MOVED);

            // SAFETY: listen-only tap created on this thread's own CFRunLoop; `ctx_ptr` is freed
            // strictly after the run loop exits and tap is disabled & released.
            let tap = unsafe {
                CGEventTapCreate(
                    K_CG_SESSION_EVENT_TAP,
                    K_CG_HEAD_INSERT_EVENT_TAP,
                    K_CG_EVENT_TAP_OPTION_LISTEN_ONLY,
                    mask,
                    hardware_kill_switch_tap_cb,
                    ctx_ptr.cast(),
                )
            };
            if tap.is_null() {
                ready_tx.send(false).ok();
                // SAFETY: tap was never registered, safe to reclaim box immediately.
                drop(unsafe { Box::from_raw(ctx_ptr) });
                return;
            }

            // SAFETY: valid CFMachPortRef; attach to this thread's CFRunLoop.
            let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
            if source.is_null() {
                ready_tx.send(false).ok();
                unsafe {
                    CFRelease(tap.cast());
                    drop(Box::from_raw(ctx_ptr));
                }
                return;
            }

            unsafe {
                let rl = CFRunLoopGetCurrent();
                CFRunLoopAddSource(rl, source, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
            }
            ready_tx.send(true).ok();

            while !stop_worker.load(Ordering::Acquire) {
                // SAFETY: poll current thread's CFRunLoop in 100ms slices so Drop joins promptly.
                unsafe {
                    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0);
                }
            }

            // SAFETY: disable tap before releasing run-loop source, mach port, and TapContext.
            unsafe {
                CGEventTapEnable(tap, false);
                CFRelease(source.cast());
                CFRelease(tap.cast());
                drop(Box::from_raw(ctx_ptr));
            }
        })
        .ok()?;

    match ready_rx.recv_timeout(Duration::from_millis(500)) {
        Ok(true) => Some(HardwareKillSwitchGuard {
            stop_flag,
            join_handle: Some(join_handle),
        }),
        _ => {
            stop_flag.store(true, Ordering::SeqCst);
            drop(join_handle.join());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn macos_native_backend_reports_permissions_displays_and_windows_safely() {
        let backend = MacOsNativeBackend::new(ExcludedWindowRegistry::new());
        assert_eq!(backend.execution_tier(), ExecutionTier::DirectHost);

        let perms = backend
            .check_permissions()
            .await
            .expect("check_permissions");
        assert_eq!(perms.os, "macos");

        let displays = backend.list_displays().await.expect("list_displays");
        // Even in headless CI runners without a display, this must never panic or crash.
        for d in &displays {
            assert!(d.logical_width > 0);
            assert!(d.logical_height > 0);
            assert!(d.scale_factor >= 1.0);
        }

        let _windows = backend.list_windows().await.expect("list_windows");
        let _cursor = backend.cursor_position().await.expect("cursor_position");
    }
}
