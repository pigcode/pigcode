//! Native macOS Computer Use driver built on Apple system frameworks (`CoreGraphics`,
//! `ApplicationServices` / `AXUIElement`, `CoreFoundation`, and `AppKit` via `objc2-app-kit`).
//!
//! Capabilities:
//! - Real TCC readiness checks (`CGPreflightScreenCaptureAccess`, `AXIsProcessTrusted`,
//!   `CGPreflightListenEventAccess`).
//! - Multi-monitor Retina & negative-offset geometry (`CGGetActiveDisplayList`, `CGDisplayBounds`).
//! - Verified window enumeration with real `bundle_id` (`NSRunningApplication`) and Pigcode
//!   self-window exclusion (`ExcludedWindowRegistry`).
//! - ScreenCaptureKit window and display capture with a source timestamp check.
//! - Recursive `AXUIElement` tree capture (masking `AXSecureTextField`) and cursor-free semantic
//!   `AXPress` / `AXSetValue`.
//! - Synthesized `CGEvent` pointer, scroll, key-chord, and full Unicode/CJK input tagged with
//!   `kCGEventSourceUserData = synthetic_event_magic` for hardware kill-switch distinction.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_double, c_int, c_long, c_void};
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use objc2::rc::Retained;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSEvent, NSEventModifierFlags, NSEventType,
    NSRunningApplication, NSWorkspace,
};
use objc2_foundation::{NSBundle, NSPoint, NSString, NSURL};
use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::{
    ActionDelivery, ActionExecution, ActionVerification, AppIdentity, AxNode, BackendError,
    CaptureFreshness, ComputerAction, DesktopLeaseManager, DisplayInfo, ExecutionTier, KillSwitch,
    KillSwitchReason, LiveFrame, MouseButton, OcclusionProbe, PermissionState, PermissionStatus,
    PlatformBackend, PolicyEngine, RectI32, ScrollDirection, TargetContext, WindowInfo,
    WindowStreamHandle, resolve_text_selection_range,
};

use crate::{
    ExcludedWindowRegistry, HardwareKillSwitchGuard, OsPermissionKind, ZOrderWindowEntry,
    ax_snapshot_prefix, classify_occlusion_from_z_order, compute_sensitive_rects, input_window,
    verify_window,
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
const K_CF_NUMBER_FLOAT64_TYPE: c_long = 6;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_EVENT_SOURCE_USER_DATA: u32 = 42;
const K_CG_MOUSE_EVENT_BUTTON_NUMBER: u32 = 3;
const K_CG_MOUSE_EVENT_SUBTYPE: u32 = 7;
const K_CG_MOUSE_EVENT_WINDOW_UNDER_POINTER: u32 = 91;
const K_CG_MOUSE_EVENT_WINDOW_HANDLING_EVENT: u32 = 92;
const NX_MOUSE_TOUCH_SUBTYPE: i64 = 3;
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

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
const K_AX_VALUE_CFRANGE_TYPE: u32 = 4;
const K_AX_ERROR_SUCCESS: i32 = 0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFNumberGetTypeID() -> usize;
    fn CFEqual(left: CFTypeRef, right: CFTypeRef) -> u8;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> CFTypeRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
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
    fn CFMachPortInvalidate(port: CFMachPortRef);
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopAddSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRemoveSource(rl: CFRunLoopRef, source: CFRunLoopSourceRef, mode: CFStringRef);
    fn CFRunLoopRunInMode(
        mode: CFStringRef,
        seconds: c_double,
        return_after_source_handled: u8,
    ) -> i32;
    static kCFRunLoopDefaultMode: CFStringRef;
    static kCFRunLoopCommonModes: CFStringRef;
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn clock_gettime_nsec_np(clock: c_int) -> u64;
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
    fn CGDisplayCopyDisplayMode(display: CGDirectDisplayID) -> CFTypeRef;
    fn CGDisplayModeGetPixelWidth(mode: CFTypeRef) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: CFTypeRef) -> usize;
    fn CGDisplayPixelsWide(display: CGDirectDisplayID) -> usize;
    fn CGDisplayPixelsHigh(display: CGDirectDisplayID) -> usize;
    fn CGDisplayIsMain(display: CGDirectDisplayID) -> c_int;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: CGWindowID) -> CFArrayRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFDictionaryRef, rect: *mut CGRect) -> bool;
    fn CGEventCreate(source: CGEventSourceRef) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
    fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    fn CGEventCreateScrollWheelEvent2(
        source: CGEventSourceRef,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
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
    fn CGEventSourceCounterForEventType(state: i32, event_type: u32) -> u32;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    #[cfg(not(test))]
    fn CGEventPostToPid(pid: c_int, event: CGEventRef);
    fn CGEventSetLocation(event: CGEventRef, location: CGPoint);
    fn CGEventSetTimestamp(event: CGEventRef, nanoseconds: u64);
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
    static kAXTrustedCheckOptionPrompt: CFStringRef;
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementCreateApplication(pid: c_int) -> AXUIElementRef;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout_in_seconds: f32) -> i32;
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
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut u8,
    ) -> i32;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueCreate(kind: u32, value: *const c_void) -> AXValueRef;
    fn AXValueGetValue(value: AXValueRef, the_type: u32, value_ptr: *mut c_void) -> u8;
}

fn ax_is_trusted() -> bool {
    // SAFETY: pure Accessibility trust preflight returning 8-bit macOS `Boolean`.
    unsafe { AXIsProcessTrusted() != 0 }
}

fn set_system_ax_timeout_once() {
    static CONFIGURED: OnceLock<()> = OnceLock::new();
    CONFIGURED.get_or_init(|| {
        // SAFETY: sets global default AX IPC timeout on the system-wide element so every
        // subsequent AXUIElement query inherits a 500ms ceiling instead of hanging 6s+.
        if let Some(sys) = CfOwned::new(unsafe { AXUIElementCreateSystemWide() }) {
            unsafe {
                let _ = AXUIElementSetMessagingTimeout(sys.as_ptr(), 0.5);
            }
        }
    });
}

fn enable_manual_accessibility_once(pid: c_int, app: AXUIElementRef) {
    static ENABLED_PIDS: OnceLock<Mutex<std::collections::HashSet<c_int>>> = OnceLock::new();
    let set = ENABLED_PIDS.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    {
        let mut guard = set.lock().unwrap_or_else(|p| p.into_inner());
        if guard.len() > 256 {
            guard.clear();
        }
        if !guard.insert(pid) {
            return;
        }
    }
    // Best-effort opt-in for Chromium / Electron / WebKit apps without enabling
    // `AXEnhancedUserInterface` (which can degrade window animations / focus behavior).
    if let Some(attr) = cf_str("AXManualAccessibility") {
        // SAFETY: `app` is a retained AXUIElementRef with a 500ms timeout; `kCFBooleanTrue` is a static CFBoolean.
        unsafe {
            let _ = AXUIElementSetAttributeValue(app, attr.as_ptr(), kCFBooleanTrue);
        }
    }
}

fn ax_app_element(pid: c_int) -> Option<CfOwned> {
    set_system_ax_timeout_once();
    // SAFETY: creates a retained AXUIElementRef and caps IPC waits to 500ms so hung apps never stall.
    let app = CfOwned::new(unsafe { AXUIElementCreateApplication(pid) })?;
    unsafe {
        let _ = AXUIElementSetMessagingTimeout(app.as_ptr(), 0.5);
    }
    enable_manual_accessibility_once(pid, app.as_ptr());
    Some(app)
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

fn cf_dict_i64_key(dict: CFDictionaryRef, key: CFStringRef) -> Option<i64> {
    // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a live CFStringRef.
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: i64 = 0;
    // SAFETY: verified CFNumberRef; reads i64 into aligned stack slot.
    let ok =
        unsafe { CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) };
    (ok != 0).then_some(out)
}

fn cf_dict_i64(dict: CFDictionaryRef, key: &str) -> Option<i64> {
    let k = cf_str(key)?;
    cf_dict_i64_key(dict, k.as_ptr())
}

fn cf_dict_f64_key(dict: CFDictionaryRef, key: CFStringRef) -> Option<f64> {
    // SAFETY: `dict` is a valid CFDictionaryRef and `key` is a live CFStringRef.
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() || unsafe { CFGetTypeID(val) != CFNumberGetTypeID() } {
        return None;
    }
    let mut out: f64 = 0.0;
    // SAFETY: verified CFNumberRef; reads 64-bit IEEE 754 float into aligned stack slot.
    let ok = unsafe { CFNumberGetValue(val, K_CF_NUMBER_FLOAT64_TYPE, (&raw mut out).cast()) };
    (ok != 0).then_some(out)
}

fn cf_dict_string(dict: CFDictionaryRef, key: &str) -> Option<String> {
    let k = cf_str(key)?;
    // SAFETY: `dict` is a valid CFDictionaryRef and `k` is a live CFStringRef.
    let val = unsafe { CFDictionaryGetValue(dict, k.as_ptr()) };
    cf_to_string(val)
}

fn cf_dict_cg_rect_key(dict: CFDictionaryRef, key: CFStringRef) -> Option<CGRect> {
    // SAFETY: verifies value is CFDictionary before passing to CGRectMakeWithDictionaryRepresentation.
    unsafe {
        let val = CFDictionaryGetValue(dict, key);
        if val.is_null() || CFGetTypeID(val) != CFDictionaryGetTypeID() {
            return None;
        }
        let mut rect = CGRect::default();
        if !CGRectMakeWithDictionaryRepresentation(val, &mut rect) {
            return None;
        }
        Some(rect)
    }
}

fn cf_dict_rect(dict: CFDictionaryRef, key: &str) -> Option<RectI32> {
    let k = cf_str(key)?;
    let rect = cf_dict_cg_rect_key(dict, k.as_ptr())?;
    Some(RectI32::new(
        rect.origin.x.round() as i32,
        rect.origin.y.round() as i32,
        rect.size.width.round().max(0.0) as u32,
        rect.size.height.round().max(0.0) as u32,
    ))
}

/// Queries macOS WindowServer for the live top-left origin `[x, y]` (in global top-down display
/// points) of a single `CGWindowID`. Reflects real-time window coordinates even right after
/// AppKit's asynchronous `performWindowDragWithEvent:` finishes moving an `NSPanel`.
#[must_use]
pub fn window_origin_by_number(window_number: u32) -> Option<[f32; 2]> {
    if window_number == 0 {
        return None;
    }
    // SAFETY: CoreGraphics returns a retained `CFArrayRef` containing at most one window dict for
    // `window_number` (or null on failure).
    let arr = CfOwned::new(unsafe {
        CGWindowListCopyWindowInfo(K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW, window_number)
    })?;
    // SAFETY: verify runtime type ID before invoking `CFArray` APIs.
    if unsafe { CFGetTypeID(arr.as_ptr()) != CFArrayGetTypeID() } {
        return None;
    }
    // SAFETY: `arr` is a verified `CFArrayRef`.
    if unsafe { CFArrayGetCount(arr.as_ptr()) } <= 0 {
        return None;
    }
    let key_bounds = cf_str("kCGWindowBounds")?;
    // SAFETY: index 0 is in bounds of the verified non-empty `CFArrayRef`.
    let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), 0) };
    if dict.is_null() || unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
        return None;
    }
    let rect = cf_dict_cg_rect_key(dict, key_bounds.as_ptr())?;
    let x = rect.origin.x as f32;
    let y = rect.origin.y as f32;
    (x.is_finite() && y.is_finite()).then_some([x, y])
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

fn ax_state(elem: AXUIElementRef, role: &str, expanded: bool) -> Option<(&'static str, bool)> {
    let attrs: &[&str] = if expanded {
        &["AXExpanded", "AXDisclosing"]
    } else if matches!(role, "AXCheckBox" | "AXSwitch") {
        &["AXValue"]
    } else {
        return None;
    };
    for &attr in attrs {
        let Some(val) = ax_copy_attr(elem, attr) else {
            continue;
        };
        // SAFETY: check the CF type before reading the Boolean or numeric AX value.
        let boolean = unsafe {
            let ty = CFGetTypeID(val.as_ptr());
            if ty == CFBooleanGetTypeID() {
                Some(CFBooleanGetValue(val.as_ptr()) != 0)
            } else if ty == CFNumberGetTypeID() {
                let mut n = 0i64;
                (CFNumberGetValue(val.as_ptr(), K_CF_NUMBER_SINT64_TYPE, (&raw mut n).cast()) != 0
                    && (0..=1).contains(&n))
                .then_some(n == 1)
            } else {
                None
            }
        };
        if let Some(value) = boolean {
            return Some((attr, value));
        }
    }
    None
}

fn ax_attr_bounds(elem: AXUIElementRef) -> Option<RectI32> {
    let pos_val = ax_copy_attr(elem, "AXPosition")?;
    let size_val = ax_copy_attr(elem, "AXSize")?;
    let mut pt = CGPoint::default();
    let mut sz = CGSize::default();
    // SAFETY: verify AXValueRef type ID before calling AXValueGetValue on untrusted app IPC values.
    let ax_val_ty = unsafe { AXValueGetTypeID() };
    if unsafe {
        CFGetTypeID(pos_val.as_ptr()) != ax_val_ty || CFGetTypeID(size_val.as_ptr()) != ax_val_ty
    } {
        return None;
    }
    let ok_p = unsafe {
        AXValueGetValue(
            pos_val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut pt as *mut CGPoint).cast(),
        ) != 0
    };
    let ok_s = unsafe {
        AXValueGetValue(
            size_val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut sz as *mut CGSize).cast(),
        ) != 0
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

fn ax_name(elem: AXUIElementRef) -> Option<String> {
    ax_attr_string(elem, "AXTitle")
        .filter(|name| !name.is_empty())
        .or_else(|| ax_attr_string(elem, "AXDescription").filter(|name| !name.is_empty()))
}

fn ax_password_field(elem: AXUIElementRef) -> bool {
    ["AXRole", "AXSubrole"]
        .into_iter()
        .any(|attr| ax_attr_string(elem, attr).as_deref() == Some("AXSecureTextField"))
}

fn focused_or_hit_password(window: &WindowInfo, coordinate: Option<[i32; 2]>) -> bool {
    if !ax_is_trusted() {
        return false;
    }
    let Some(app) = ax_app_element(window.pid as i32) else {
        return false;
    };
    if let Some([x, y]) = coordinate {
        let mut element = ptr::null();
        let status = unsafe {
            AXUIElementCopyElementAtPosition(app.as_ptr(), x as f32, y as f32, &mut element)
        };
        if status == K_AX_ERROR_SUCCESS
            && let Some(element) = CfOwned::new(element)
        {
            let mut pid = 0;
            if unsafe { AXUIElementGetPid(element.as_ptr(), &mut pid) } == K_AX_ERROR_SUCCESS
                && pid as u32 == window.pid
            {
                return ax_password_field(element.as_ptr());
            }
        }
    }
    ax_copy_attr(app.as_ptr(), "AXFocusedUIElement").is_some_and(|element| {
        let is_ax = unsafe { CFGetTypeID(element.as_ptr()) == AXUIElementGetTypeID() };
        is_ax && ax_password_field(element.as_ptr())
    })
}

fn approved_point(target: &TargetContext) -> Result<CGPoint, BackendError> {
    let [x, y] = target
        .coordinate
        .ok_or_else(|| BackendError::NotFound("鼠标动作缺少已检查的坐标".to_owned()))?;
    Ok(CGPoint {
        x: f64::from(x),
        y: f64::from(y),
    })
}

fn ax_can_set_value(elem: AXUIElementRef) -> bool {
    ax_can_set(elem, "AXValue")
}

fn ax_action_names(elem: AXUIElementRef) -> Vec<String> {
    let mut names: CFArrayRef = ptr::null();
    // SAFETY: valid retained AXUIElementRef and out-pointer.
    let err = unsafe { AXUIElementCopyActionNames(elem, &mut names) };
    if err != K_AX_ERROR_SUCCESS {
        return Vec::new();
    }
    let Some(arr) = CfOwned::new(names) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: verifies CFArray type ID before iterating CFStringRefs.
    unsafe {
        if CFGetTypeID(arr.as_ptr()) == CFArrayGetTypeID() {
            let count = CFArrayGetCount(arr.as_ptr());
            for i in 0..count {
                let item = CFArrayGetValueAtIndex(arr.as_ptr(), i);
                if let Some(s) = cf_to_string(item)
                    && !s.is_empty()
                {
                    out.push(s);
                }
            }
        }
    }
    out
}

fn cf_dict_bool(dict: CFDictionaryRef, key: &str) -> Option<bool> {
    let k = cf_str(key)?;
    // SAFETY: valid CFDictionaryRef and CFStringRef key.
    let val = unsafe { CFDictionaryGetValue(dict, k.as_ptr()) };
    if val.is_null() {
        return None;
    }
    // SAFETY: type-checked before reading CFBoolean or CFNumber.
    unsafe {
        let ty = CFGetTypeID(val);
        if ty == CFBooleanGetTypeID() {
            Some(CFBooleanGetValue(val) != 0)
        } else if ty == CFNumberGetTypeID() {
            let mut n = 0i64;
            (CFNumberGetValue(val, K_CF_NUMBER_SINT64_TYPE, (&raw mut n).cast()) != 0)
                .then_some(n != 0)
        } else {
            None
        }
    }
}

fn ax_window_metadata_preview(win: &WindowInfo) -> (Option<String>, Option<String>, bool) {
    if win.is_sensitive_excluded {
        return (None, None, win.is_focused);
    }
    let Ok(root) = ax_window_for(win) else {
        return (None, None, win.is_focused);
    };
    let subrole = ax_attr_string(root.as_ptr(), "AXSubrole").filter(|s| !s.is_empty());
    let is_main = ax_attr_bool(root.as_ptr(), "AXMain") || win.is_focused;
    let preview = ax_attr_string(root.as_ptr(), "AXValue")
        .filter(|s| !s.trim().is_empty())
        .or_else(|| ax_attr_string(root.as_ptr(), "AXDocument").filter(|s| !s.trim().is_empty()))
        .map(|s| s.chars().take(120).collect());
    (subrole, preview, is_main)
}

fn ax_can_set(elem: AXUIElementRef, name: &str) -> bool {
    let Some(attr) = cf_str(name) else {
        return false;
    };
    let mut settable = 0;
    // SAFETY: the live element, attribute name and output remain valid for this call.
    (unsafe { AXUIElementIsAttributeSettable(elem, attr.as_ptr(), &mut settable) })
        == K_AX_ERROR_SUCCESS
        && settable != 0
}

fn ax_equal(left: AXUIElementRef, right: AXUIElementRef) -> bool {
    // SAFETY: the callers keep both elements retained while comparing.
    !left.is_null() && !right.is_null() && unsafe { CFEqual(left, right) != 0 }
}

fn ax_belongs_to_window(element: AXUIElementRef, window: AXUIElementRef) -> bool {
    if ax_equal(element, window) {
        return true;
    }
    let ax_ty = unsafe { AXUIElementGetTypeID() };
    if let Some(root) = ax_copy_attr(element, "AXWindow")
        && unsafe { CFGetTypeID(root.as_ptr()) == ax_ty }
    {
        return ax_equal(root.as_ptr(), window);
    }
    let mut parent = ax_copy_attr(element, "AXParent");
    for _ in 0..24 {
        let Some(node) = parent else { break };
        if unsafe { CFGetTypeID(node.as_ptr()) != ax_ty } {
            break;
        }
        if ax_equal(node.as_ptr(), window) {
            return true;
        }
        parent = ax_copy_attr(node.as_ptr(), "AXParent");
    }
    false
}

type AxUiElementGetWindow = unsafe extern "C" fn(AXUIElementRef, *mut CGWindowID) -> i32;

fn ax_element_window_id(element: AXUIElementRef) -> Option<CGWindowID> {
    static GET_WINDOW: OnceLock<Option<AxUiElementGetWindow>> = OnceLock::new();
    let func = (*GET_WINDOW.get_or_init(|| {
        // ApplicationServices exports `_AXUIElementGetWindow` to map an AX window element directly
        // to its exact `CGWindowID`. Probe dynamically so systems without it cleanly fall back to
        // bounds + title matching.
        // SAFETY: -2 is Darwin's RTLD_DEFAULT; symbol name and ABI are fixed.
        let address = unsafe { dlsym(-2_isize as *mut c_void, c"_AXUIElementGetWindow".as_ptr()) };
        if address.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<*mut c_void, AxUiElementGetWindow>(address) })
        }
    }))?;
    let mut wid: CGWindowID = 0;
    // SAFETY: `element` is a verified AXUIElementRef and `wid` is a valid out-pointer.
    if unsafe { func(element, &mut wid) } == K_AX_ERROR_SUCCESS && wid != 0 {
        Some(wid)
    } else {
        None
    }
}

fn ax_window_for(window: &WindowInfo) -> Result<CfOwned, BackendError> {
    if !ax_is_trusted() {
        return Err(BackendError::PermissionDenied(
            "需要 macOS 辅助功能权限".to_owned(),
        ));
    }
    let app = ax_app_element(window.pid as i32)
        .ok_or_else(|| BackendError::NotFound("目标应用已退出".to_owned()))?;
    let not_found = || BackendError::NotFound("无法唯一匹配目标窗口的辅助功能对象".to_owned());
    let list = ax_copy_attr(app.as_ptr(), "AXWindows").ok_or_else(not_found)?;
    // SAFETY: verify the CoreFoundation type before treating it as an AX window array.
    if unsafe { CFGetTypeID(list.as_ptr()) != CFArrayGetTypeID() } {
        return Err(not_found());
    }
    let ax_elem_ty = unsafe { AXUIElementGetTypeID() };
    let target_cg_wid = window.window_id.parse::<CGWindowID>().ok();
    let mut candidates = Vec::new();
    for index in 0..unsafe { CFArrayGetCount(list.as_ptr()) } {
        let element = unsafe { CFArrayGetValueAtIndex(list.as_ptr(), index) };
        if element.is_null() || unsafe { CFGetTypeID(element) != ax_elem_ty } {
            continue;
        }
        // Prefer exact CGWindowID match via `_AXUIElementGetWindow` when available; if the SPI
        // reports a different CGWindowID, skip this element rather than falling back to bounds.
        if let Some(expected_wid) = target_cg_wid
            && let Some(actual_wid) = ax_element_window_id(element)
        {
            if actual_wid == expected_wid
                && let Some(owned) = CfOwned::new(unsafe { CFRetain(element) })
            {
                return Ok(owned);
            }
            continue;
        }
        if ax_attr_bounds(element).is_some_and(|bounds| {
            bounds.x.abs_diff(window.bounds.x) <= 2
                && bounds.y.abs_diff(window.bounds.y) <= 2
                && bounds.width.abs_diff(window.bounds.width) <= 2
                && bounds.height.abs_diff(window.bounds.height) <= 2
        }) {
            let title_matches =
                ax_attr_string(element, "AXTitle").as_deref() == Some(&window.title);
            if let Some(owned) = CfOwned::new(unsafe { CFRetain(element) }) {
                candidates.push((title_matches, owned));
            }
        }
    }
    candidates.sort_by_key(|(title_matches, _)| !title_matches);
    match &candidates[..] {
        [_] | [(true, _), (false, _), ..] => Ok(candidates.swap_remove(0).1),
        _ => Err(not_found()),
    }
}

fn bundle_id_for_pid(pid: i32) -> String {
    objc2::rc::autoreleasepool(|_| {
        // SAFETY: NSRunningApplication::runningApplicationWithProcessIdentifier is thread-safe.
        if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            && let Some(bid) = app.bundleIdentifier()
        {
            return bid.to_string();
        }
        String::new()
    })
}

fn frontmost_pid() -> Option<i32> {
    // NSWorkspace's cached state can lag when queried by the headless Host.
    // SAFETY: the returned AX elements are retained and released by CfOwned.
    if ax_is_trusted()
        && let Some(system) = CfOwned::new(unsafe { AXUIElementCreateSystemWide() })
        && let Some(app) = ax_copy_attr(system.as_ptr(), "AXFocusedApplication")
        && unsafe { CFGetTypeID(app.as_ptr()) == AXUIElementGetTypeID() }
    {
        let mut pid = 0;
        if unsafe { AXUIElementGetPid(app.as_ptr(), &mut pid) } == K_AX_ERROR_SUCCESS {
            return Some(pid);
        }
    }
    objc2::rc::autoreleasepool(|_| {
        let ws = NSWorkspace::sharedWorkspace();
        ws.frontmostApplication().map(|app| app.processIdentifier())
    })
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

fn resolve_launch_app(query: &str) -> Result<(String, AppIdentity), BackendError> {
    let query = validate_app_query(query)?;
    objc2::rc::autoreleasepool(|_| {
        let selector = NSString::from_str(query);
        let workspace = NSWorkspace::sharedWorkspace();
        let url = workspace
            .URLForApplicationWithBundleIdentifier(&selector)
            .or_else(|| {
                // Launch Services' name lookup is the compatibility path for the existing app-name API.
                #[allow(deprecated)]
                workspace
                    .fullPathForApplication(&selector)
                    .map(|path| NSURL::fileURLWithPath(&path))
            })
            .ok_or_else(|| BackendError::NotFound(format!("找不到 macOS 应用 {query}")))?;
        let path = url
            .path()
            .map(|path| path.to_string())
            .ok_or_else(|| BackendError::NotFound("无法核实应用包路径".into()))?;
        let bundle_id = NSBundle::bundleWithURL(&url)
            .and_then(|bundle| bundle.bundleIdentifier())
            .ok_or_else(|| BackendError::NotFound("无法核实应用包标识".into()))?
            .to_string();
        let identity = AppIdentity::MacOs {
            bundle_id,
            team_id: None,
            code_signed: false,
        };
        if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
            return Err(BackendError::PermissionDenied(reason));
        }
        Ok((path, identity))
    })
}

fn launch_background_app(path: &str) -> Result<String, BackendError> {
    let status = std::process::Command::new("/usr/bin/open")
        .args(["-g", "-a", path])
        .status()
        .map_err(|e| BackendError::Execution(format!("macOS open failed: {e}")))?;
    if !status.success() {
        return Err(BackendError::NotFound("无法在后台打开应用".into()));
    }
    Ok("已请求在后台打开应用".into())
}

fn running_app(query: &str) -> Option<Retained<NSRunningApplication>> {
    let trimmed = query.trim();
    let query_stem = trimmed
        .strip_suffix(".app")
        .or_else(|| trimmed.strip_suffix(".APP"))
        .unwrap_or(trimmed);
    // Also resolve English / LaunchServices names (e.g. "Calculator" on Chinese macOS where
    // localizedName is "计算器") to their canonical bundle ID so `focus_app` works in any locale.
    let resolved_bundle_id =
        resolve_launch_app(trimmed)
            .ok()
            .and_then(|(_, identity)| match identity {
                AppIdentity::MacOs { bundle_id, .. } => Some(bundle_id),
                _ => None,
            });
    objc2::rc::autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .runningApplications()
            .iter()
            .find(|app| {
                if app.isTerminated() || app.processIdentifier() <= 0 {
                    return false;
                }
                app.bundleIdentifier().is_some_and(|id| {
                    let id_str = id.to_string();
                    id_str.eq_ignore_ascii_case(trimmed)
                        || resolved_bundle_id
                            .as_deref()
                            .is_some_and(|bid| id_str.eq_ignore_ascii_case(bid))
                }) || app.localizedName().is_some_and(|name| {
                    let name_str = name.to_string();
                    name_str.eq_ignore_ascii_case(trimmed)
                        || name_str.eq_ignore_ascii_case(query_stem)
                }) || app.bundleURL().and_then(|u| u.path()).is_some_and(|path| {
                    std::path::Path::new(&path.to_string())
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|stem| stem.eq_ignore_ascii_case(query_stem))
                })
            })
    })
}

#[path = "macos_foreground.rs"]
mod foreground;
use foreground::{ForegroundGuard, ProcessInstance};

#[path = "macos_window_input.rs"]
mod window_input;
use window_input::WindowInput;

#[cfg(test)]
#[path = "macos_input_tests.rs"]
mod input_tests;
#[cfg(test)]
use input_tests::capture_pid as CGEventPostToPid;

/// Concrete macOS [`PlatformBackend`].
pub struct MacOsNativeBackend {
    excluded: ExcludedWindowRegistry,
    /// Per-window bounded LRU cache (`window_id -> (last_access_tick, latest up to 3 snapshots)`, max 16 windows).
    ax_cache: Mutex<HashMap<String, (u64, std::collections::VecDeque<MacAxSnapshot>)>>,
    ax_cache_clock: std::sync::atomic::AtomicU64,
    directed_cursor: Mutex<Option<(ProcessInstance, WindowInfo, [i32; 2])>>,
}

struct MacAxSnapshot {
    window: WindowInfo,
    root: CfOwned,
    elements: HashMap<String, MacAxElement>,
}

struct MacAxElement {
    handle: CfOwned,
    role: String,
    name: Option<String>,
}

type SetWindowLocation = unsafe extern "C" fn(CGEventRef, CGPoint);

fn set_window_location() -> Option<SetWindowLocation> {
    static WINDOW_LOCATION: OnceLock<Option<SetWindowLocation>> = OnceLock::new();
    *WINDOW_LOCATION.get_or_init(|| {
        // CoreGraphics exposes this SPI at runtime on compatible macOS releases. Probe
        // it rather than linking it so inaccessible releases can still use AX actions.
        // SAFETY: -2 is Darwin's RTLD_DEFAULT; the name and expected ABI are fixed.
        let address = unsafe {
            dlsym(
                -2_isize as *mut c_void,
                c"CGEventSetWindowLocation".as_ptr(),
            )
        };
        if address.is_null() {
            None
        } else {
            Some(unsafe { std::mem::transmute::<*mut c_void, SetWindowLocation>(address) })
        }
    })
}

impl MacOsNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        set_system_ax_timeout_once();
        Self {
            excluded,
            ax_cache: Mutex::new(HashMap::new()),
            ax_cache_clock: std::sync::atomic::AtomicU64::new(1),
            directed_cursor: Mutex::new(None),
        }
    }

    fn focus_app(app: &str, target: &TargetContext) -> Result<ActionExecution, BackendError> {
        let app = validate_app_query(app).map_err(BackendError::before_delivery)?;
        let running = running_app(app).ok_or_else(|| {
            BackendError::NotFound(format!("目标应用 `{app}` 尚未运行")).before_delivery()
        })?;
        let pid = running.processIdentifier();
        if !target
            .window
            .as_ref()
            .is_some_and(|w| w.pid as i32 == pid && !w.is_sensitive_excluded)
        {
            return Err(
                BackendError::PermissionDenied("无法核实目标应用窗口权限".into()).before_delivery(),
            );
        }
        if frontmost_pid() == Some(pid) {
            return Ok(ActionExecution::unchanged(
                format!("{app} 已在前台"),
                Some(ActionVerification::ForegroundApplication),
            ));
        }
        #[allow(deprecated)]
        let options = NSApplicationActivationOptions::ActivateIgnoringOtherApps;
        let activated = objc2::rc::autoreleasepool(|_| running.activateWithOptions(options));
        if !activated {
            return Err(BackendError::Execution(format!(
                "无法将 `{app}` 切换至前台"
            )));
        }
        for _ in 0..12 {
            if frontmost_pid() == Some(pid) {
                return Ok(ActionExecution::verified(
                    format!("已将 {app} 切换至前台"),
                    ActionVerification::ForegroundApplication,
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(ActionExecution::submitted(format!(
            "已请求将 {app} 切换至前台"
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
                let mode = CGDisplayCopyDisplayMode(did);
                let (width, height) = if mode.is_null() {
                    (CGDisplayPixelsWide(did), CGDisplayPixelsHigh(did))
                } else {
                    let size = (
                        CGDisplayModeGetPixelWidth(mode),
                        CGDisplayModeGetPixelHeight(mode),
                    );
                    CFRelease(mode);
                    size
                };
                (
                    CGDisplayBounds(did),
                    width as u32,
                    height as u32,
                    CGDisplayIsMain(did) != 0,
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
        self.window_info(K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0, false)
    }

    fn redaction_windows_sync(&self) -> Result<Vec<WindowInfo>, BackendError> {
        self.window_info(K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0, true)
    }

    fn target_window(&self, id: &str) -> Result<WindowInfo, BackendError> {
        let number = id
            .parse()
            .map_err(|_| BackendError::NotFound("无效的 macOS 窗口 ID".to_owned()))?;
        input_window(
            self.window_info(K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW, number, false)?,
            Some(id),
            None,
        )
    }

    fn window_info(
        &self,
        options: u32,
        relative: u32,
        include_overlay_sensitive: bool,
    ) -> Result<Vec<WindowInfo>, BackendError> {
        self.window_info_with_preview(
            options,
            relative,
            include_overlay_sensitive,
            !include_overlay_sensitive,
        )
    }

    fn window_info_with_preview(
        &self,
        options: u32,
        relative: u32,
        include_overlay_sensitive: bool,
        include_ax_preview: bool,
    ) -> Result<Vec<WindowInfo>, BackendError> {
        // SAFETY: CoreGraphics returns retained CFArrayRef of CFDictionaryRef window entries.
        let Some(arr) = CfOwned::new(unsafe {
            CGWindowListCopyWindowInfo(
                options | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                relative,
            )
        }) else {
            return Ok(Vec::new());
        };
        if unsafe { CFGetTypeID(arr.as_ptr()) != CFArrayGetTypeID() } {
            return Ok(Vec::new());
        }
        let active_pid = frontmost_pid();
        let my_pid = std::process::id();
        let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
        let dict_ty = unsafe { CFDictionaryGetTypeID() };
        let mut out = Vec::new();
        let mut bundle_cache: HashMap<i32, String> = HashMap::new();

        for i in 0..count {
            // SAFETY: index is within `[0, count)` of verified CFArrayRef.
            let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
            if dict.is_null() || unsafe { CFGetTypeID(dict) != dict_ty } {
                continue;
            }
            let layer = cf_dict_i64(dict, "kCGWindowLayer").unwrap_or(-1);
            if layer != 0 && (!include_overlay_sensitive || layer < 0) {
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
            if layer != 0 && !is_sensitive_excluded {
                continue;
            }
            let onscreen = cf_dict_bool(dict, "kCGWindowIsOnscreen")
                .unwrap_or((options & K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY) != 0);
            let is_focused = active_pid.is_some_and(|fp| fp as u32 == pid);

            let mut info = WindowInfo {
                window_id: wid.to_string(),
                pid,
                title,
                app_name,
                identity,
                bounds,
                is_focused,
                is_minimized: false,
                is_sensitive_excluded,
                subrole: None,
                text_preview: None,
                is_main: is_focused,
                onscreen,
            };
            if include_ax_preview && out.len() < 12 && !is_sensitive_excluded {
                let (subrole, text_preview, is_main) = ax_window_metadata_preview(&info);
                info.subrole = subrole;
                info.text_preview = text_preview;
                info.is_main = is_main;
            }
            out.push(info);
        }
        Ok(out)
    }

    fn probe_point_occlusion_sync(&self, x: f32, y: f32, target_pid: u32) -> OcclusionProbe {
        if !x.is_finite() || !y.is_finite() || target_pid == 0 {
            return OcclusionProbe::Uncertain;
        }
        // SAFETY: CoreGraphics returns a retained CFArrayRef of front-to-back onscreen window dicts.
        let Some(arr) = CfOwned::new(unsafe {
            CGWindowListCopyWindowInfo(
                K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
                0,
            )
        }) else {
            return OcclusionProbe::Uncertain;
        };
        // SAFETY: verify runtime type ID before calling CFArray APIs.
        if unsafe { CFGetTypeID(arr.as_ptr()) != CFArrayGetTypeID() } {
            return OcclusionProbe::Uncertain;
        }
        let (Some(key_number), Some(key_pid), Some(key_layer), Some(key_alpha), Some(key_bounds)) = (
            cf_str("kCGWindowNumber"),
            cf_str("kCGWindowOwnerPID"),
            cf_str("kCGWindowLayer"),
            cf_str("kCGWindowAlpha"),
            cf_str("kCGWindowBounds"),
        ) else {
            return OcclusionProbe::Uncertain;
        };

        // SAFETY: `arr` is a verified CFArrayRef; count and type ID queries are pure reads.
        let count = unsafe { CFArrayGetCount(arr.as_ptr()) };
        let dict_ty = unsafe { CFDictionaryGetTypeID() };
        let mut entries = Vec::with_capacity(count.max(0) as usize);

        for i in 0..count {
            // SAFETY: index is within `[0, count)` of verified CFArrayRef.
            let dict = unsafe { CFArrayGetValueAtIndex(arr.as_ptr(), i) };
            if dict.is_null() || unsafe { CFGetTypeID(dict) != dict_ty } {
                continue;
            }
            let Some(rect) = cf_dict_cg_rect_key(dict, key_bounds.as_ptr()) else {
                continue;
            };
            let window_id = cf_dict_i64_key(dict, key_number.as_ptr())
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(0);
            let owner_pid = cf_dict_i64_key(dict, key_pid.as_ptr())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let layer = cf_dict_i64_key(dict, key_layer.as_ptr()).unwrap_or(-1);
            let alpha = cf_dict_f64_key(dict, key_alpha.as_ptr()).unwrap_or(1.0);
            entries.push(ZOrderWindowEntry {
                window_id,
                owner_pid,
                layer,
                alpha,
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.width,
                height: rect.size.height,
            });
        }

        classify_occlusion_from_z_order(x, y, target_pid, &self.excluded, &entries)
    }

    fn start_window_stream_sync(
        &self,
        window_id: &str,
        max_dim: u32,
        fps: u32,
        on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    ) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
        // SAFETY: pure preflight boolean query.
        if !unsafe { CGPreflightScreenCaptureAccess() } {
            return Err(BackendError::PermissionDenied(
                "尚未授予 macOS「录屏与系统录音」权限，请在系统设置开启后重试".to_owned(),
            ));
        }
        let cg_window_id = window_id
            .parse::<u32>()
            .map_err(|_| BackendError::NotFound("无效的 macOS 窗口 ID".to_owned()))?;
        let windows = self.window_info_with_preview(
            K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
            cg_window_id,
            false,
            false,
        )?;
        let win = input_window(windows, Some(window_id), None)?;
        if !win.onscreen {
            return Err(BackendError::NotFound(
                "目标窗口当前未在屏幕上显示".to_owned(),
            ));
        }
        crate::macos_capture::start_window_live_stream(
            cg_window_id,
            win.pid,
            max_dim,
            fps,
            on_frame,
        )
    }

    async fn capture_fresh_frame(
        &self,
        window_id: Option<&str>,
        display_id: Option<&str>,
    ) -> Result<RawCaptureFrame, BackendError> {
        // SAFETY: pure preflight boolean query.
        if !unsafe { CGPreflightScreenCaptureAccess() } {
            return Err(BackendError::PermissionDenied(
                "尚未授予 macOS「录屏与系统录音」权限，请在系统设置开启后重试".to_owned(),
            ));
        }

        let displays = self.list_displays_sync()?;
        let window = window_id.map(|id| self.target_window(id)).transpose()?;
        let display_for_capture = if let Some(id) = display_id {
            displays.iter().find(|d| d.id == id)
        } else if let Some(window) = &window {
            displays.iter().max_by_key(|d| {
                let w = window.bounds;
                let dx = (i64::from(w.x) + i64::from(w.width))
                    .min(i64::from(d.origin_x) + i64::from(d.logical_width))
                    - i64::from(w.x.max(d.origin_x));
                let dy = (i64::from(w.y) + i64::from(w.height))
                    .min(i64::from(d.origin_y) + i64::from(d.logical_height))
                    - i64::from(w.y.max(d.origin_y));
                dx.max(0) * dy.max(0)
            })
        } else {
            displays
                .iter()
                .find(|d| d.is_primary)
                .or_else(|| displays.first())
        }
        .ok_or_else(|| BackendError::NotFound("目标显示器不可用".into()))?;
        let (target, mut display) = if let Some(window) = &window {
            let id = window
                .window_id
                .parse()
                .map_err(|_| BackendError::NotFound("无效的 macOS 截图窗口 ID".to_owned()))?;
            let display = DisplayInfo {
                id: format!("window_{id}"),
                name: window.title.clone(),
                origin_x: window.bounds.x,
                origin_y: window.bounds.y,
                logical_width: window.bounds.width,
                logical_height: window.bounds.height,
                physical_width: window.bounds.width,
                physical_height: window.bounds.height,
                scale_factor: display_for_capture.scale_factor,
                is_primary: false,
            };
            (
                crate::macos_capture::CaptureTarget::Window {
                    id,
                    pid: window.pid,
                },
                display,
            )
        } else {
            let id = display_for_capture
                .id
                .strip_prefix("display_")
                .and_then(|id| id.parse().ok())
                .ok_or_else(|| BackendError::NotFound("无效的 macOS 显示器 ID".to_owned()))?;
            (
                crate::macos_capture::CaptureTarget::Display(id),
                display_for_capture.clone(),
            )
        };

        let excluded_ids: Vec<u32> = self
            .excluded
            .snapshot()
            .into_iter()
            .filter_map(|id| u32::try_from(id).ok())
            .collect();
        let redaction_before = if window.is_none() {
            self.redaction_windows_sync()?
                .into_iter()
                .filter(|w| {
                    !w.window_id
                        .parse::<u32>()
                        .is_ok_and(|wid| excluded_ids.contains(&wid))
                })
                .collect()
        } else {
            Vec::new()
        };
        let frame = crate::macos_capture::capture(
            target,
            display.logical_width,
            display.logical_height,
            display.scale_factor,
            excluded_ids.clone(),
        )
        .await?;

        if let Some(before) = &window {
            let after = self.target_window(&before.window_id)?;
            verify_window(Some(before), &after)?;
            if before.bounds != after.bounds {
                return Err(BackendError::NotFound(
                    "截图期间 macOS 窗口位置或尺寸已变化，请重新观察".to_owned(),
                ));
            }
        }
        display.physical_width = frame.width;
        display.physical_height = frame.height;
        display.scale_factor = f64::from(frame.width) / f64::from(display.logical_width.max(1));

        let mut sensitive_rects =
            compute_sensitive_rects(&redaction_before, &display, frame.width, frame.height);
        if window.is_none() {
            let after: Vec<WindowInfo> = self
                .redaction_windows_sync()?
                .into_iter()
                .filter(|w| {
                    !w.window_id
                        .parse::<u32>()
                        .is_ok_and(|wid| excluded_ids.contains(&wid))
                })
                .collect();
            for rect in compute_sensitive_rects(&after, &display, frame.width, frame.height) {
                if !sensitive_rects.contains(&rect) {
                    sensitive_rects.push(rect);
                }
            }
        }
        Ok(RawCaptureFrame {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
            display,
            freshness: CaptureFreshness::Verified,
            scope: if window_id.is_some() {
                pigcode_computer_use::CaptureScope::Window
            } else {
                pigcode_computer_use::CaptureScope::Display
            },
            sensitive_rects,
        })
    }

    fn ax_snapshot_sync(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> Result<Vec<AxNode>, BackendError> {
        let window = match window_id {
            Some(id) => self.target_window(id)?,
            None => input_window(self.list_windows_sync()?, None, None)?,
        };
        let root = ax_window_for(&window)?;
        let mut nodes = Vec::new();
        let mut elements = HashMap::new();
        walk_ax_tree(
            root.as_ptr(),
            0,
            max_depth.min(16),
            &ax_snapshot_prefix(),
            &mut nodes,
            &mut elements,
        );
        {
            let tick = self
                .ax_cache_clock
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut cache = self.ax_cache.lock().unwrap_or_else(|p| p.into_inner());
            if cache.len() >= 16
                && !cache.contains_key(&window.window_id)
                && let Some(evict_key) = cache
                    .iter()
                    .min_by_key(|(_, (t, _))| *t)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&evict_key);
            }
            let (entry_tick, entry) = cache
                .entry(window.window_id.clone())
                .or_insert_with(|| (tick, std::collections::VecDeque::new()));
            *entry_tick = tick;
            entry.push_front(MacAxSnapshot {
                window,
                root,
                elements,
            });
            while entry.len() > 3 {
                entry.pop_back();
            }
        }
        Ok(nodes)
    }

    fn ax_password_rects_sync(
        &self,
        window_id: Option<&str>,
    ) -> Result<Vec<RectI32>, BackendError> {
        let window = match window_id {
            Some(id) => self.target_window(id)?,
            None => input_window(self.list_windows_sync()?, None, None)?,
        };
        let root = ax_window_for(&window)?;
        let mut rects = Vec::new();
        let mut visited = 0usize;
        let mut total_visited = 0usize;
        collect_ax_password_rects(
            root.as_ptr(),
            0,
            12,
            &mut visited,
            &mut total_visited,
            &mut rects,
        );
        Ok(rects)
    }

    fn resolve_ax_elements_sync(
        &self,
        window_id: Option<&str>,
        element_ids: &[String],
    ) -> Result<Vec<AxNode>, BackendError> {
        let capped = &element_ids[..element_ids.len().min(256)];
        let mut out = Vec::with_capacity(capped.len());
        for id in capped {
            let resolved = self.with_ax_element(id, false, |window, element| {
                if window_id.is_some_and(|wid| wid != window.window_id) {
                    return Err(BackendError::NotFound("元素不属于指定窗口".into()));
                }
                Ok(ax_node_from_element(id, element.handle.as_ptr()))
            });
            match resolved {
                Ok(node) => out.push(node),
                Err(err @ BackendError::PermissionDenied(_)) => return Err(err),
                Err(_) => {}
            }
        }
        Ok(out)
    }

    fn ax_cache_has_element(&self, id: &str) -> bool {
        let guard = self.ax_cache.lock().unwrap_or_else(|p| p.into_inner());
        guard
            .values()
            .flat_map(|(_, dq)| dq.iter())
            .any(|snap| snap.elements.contains_key(id))
    }

    fn with_ax_element<T>(
        &self,
        id: &str,
        check_name: bool,
        operation: impl FnOnce(&WindowInfo, &MacAxElement) -> Result<T, BackendError>,
    ) -> Result<T, BackendError> {
        // Clone metadata & retain CF handles under the lock, then release the mutex before
        // running blocking AX/WindowServer IPC or sleeps.
        let (snap_window, snap_root, cloned_elem) = {
            let tick = self
                .ax_cache_clock
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let mut guard = self.ax_cache.lock().unwrap_or_else(|p| p.into_inner());
            let mut found = None;
            for (entry_tick, dq) in guard.values_mut() {
                if let Some((snap, elem)) =
                    dq.iter().find_map(|s| s.elements.get(id).map(|e| (s, e)))
                {
                    *entry_tick = tick;
                    // SAFETY: both `snap.root` and `elem.handle` are live retained CF objects.
                    let root_copy = CfOwned::new(unsafe { CFRetain(snap.root.as_ptr()) });
                    let elem_copy = CfOwned::new(unsafe { CFRetain(elem.handle.as_ptr()) });
                    if let (Some(root_owned), Some(elem_owned)) = (root_copy, elem_copy) {
                        found = Some((
                            snap.window.clone(),
                            root_owned,
                            MacAxElement {
                                handle: elem_owned,
                                role: elem.role.clone(),
                                name: elem.name.clone(),
                            },
                        ));
                    }
                    break;
                }
            }
            found.ok_or_else(|| {
                BackendError::NotFound("元素引用已过期，请重新获取无障碍快照".to_owned())
            })?
        };
        let window = self.target_window(&snap_window.window_id)?;
        verify_window(Some(&snap_window), &window)?;
        let root = ax_window_for(&window)?;
        let name_mismatch = check_name && ax_name(cloned_elem.handle.as_ptr()) != cloned_elem.name;
        if !ax_equal(root.as_ptr(), snap_root.as_ptr())
            || !ax_belongs_to_window(cloned_elem.handle.as_ptr(), root.as_ptr())
            || ax_attr_string(cloned_elem.handle.as_ptr(), "AXRole").as_deref()
                != Some(&cloned_elem.role)
            || name_mismatch
        {
            return Err(BackendError::NotFound(
                "无障碍元素已变更，请重新获取快照".to_owned(),
            ));
        }
        operation(&window, &cloned_elem)
    }

    fn inspect_action_sync(
        &self,
        action: &ComputerAction,
        window_id: Option<&str>,
    ) -> Result<TargetContext, BackendError> {
        require_input_window(action, window_id)?;
        if let Some(element_id) = action.element_id() {
            return self.with_ax_element(element_id, true, |window, element| {
                if window_id.is_some_and(|id| id != window.window_id) {
                    return Err(BackendError::NotFound("元素不属于指定窗口".into()));
                }
                Ok(TargetContext {
                    window: Some(window.clone()),
                    window_scoped: true,
                    is_password_field: ax_password_field(element.handle.as_ptr()),
                    ..Default::default()
                })
            });
        }
        if let ComputerAction::OpenApp { app } = action {
            let app = validate_app_query(app)?;
            if window_id.is_some() {
                return Err(BackendError::Execution(
                    "请在窗口绑定批次之外打开应用".into(),
                ));
            }
            let (_, identity) = resolve_launch_app(app)?;
            return Ok(TargetContext {
                app_identity: Some(identity),
                ..Default::default()
            });
        }
        if let ComputerAction::FocusApp { app } = action {
            let app = running_app(validate_app_query(app)?)
                .ok_or_else(|| BackendError::NotFound("目标应用尚未运行".into()))?;
            let pid = app.processIdentifier();
            let window = match window_id {
                Some(id) => self.target_window(id)?,
                None => self.wait_for_app_window(pid as u32)?,
            };
            if window.pid != pid as u32 || window.is_sensitive_excluded {
                return Err(BackendError::PermissionDenied(
                    "目标窗口属于隐私排除或安全硬阻断目标，无法聚焦".into(),
                ));
            }
            return Ok(TargetContext {
                window: Some(window),
                ..Default::default()
            });
        }
        let id = window_id.ok_or_else(missing_input_window)?;
        let live = self.target_window(id)?;
        let coordinate = if action.uses_cursor_position() {
            let stored = self
                .directed_cursor
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            Some(stored.as_ref()
                .filter(|(process, window, _)| {
                    window.same_window(&live) && window.bounds == live.bounds && process.is_current()
                })
                .map(|(_, _, point)| *point)
                .ok_or_else(|| BackendError::NotFound(
                    "目标窗口没有可用的定向指针位置，请传 coordinate 或先在该窗口内执行 mouse_move".into()
                ))?)
        } else {
            action.target_coordinate()
        };
        let window = input_window(vec![live], Some(id), coordinate)?;
        if let ComputerAction::Drag { end: [x, y], .. } = action
            && !window.bounds.contains(*x, *y)
        {
            return Err(BackendError::Execution(
                "窗口定向拖拽的起点和终点必须在同一个窗口内".into(),
            ));
        }
        let is_password_field = focused_or_hit_password(&window, coordinate);
        Ok(TargetContext {
            window: Some(window),
            coordinate,
            window_scoped: true,
            is_password_field,
            ..Default::default()
        })
    }

    fn execute_window_input(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
        magic: u64,
    ) -> Result<ActionExecution, BackendError> {
        let window = target
            .window
            .as_ref()
            .filter(|_| target.window_scoped)
            .ok_or_else(missing_input_window)?;
        let current = self
            .inspect_action_sync(action, Some(&window.window_id))
            .map_err(BackendError::before_delivery)?;
        if !target.same_target(&current) {
            return Err(
                BackendError::NotFound("输入目标已变化，请重新观察".into()).before_delivery()
            );
        }
        let pid = window.pid as i32;
        let process = process_instance(pid)?;
        let guard = ForegroundGuard::begin(Some(pid))?;
        let root = ax_window_for(window).map_err(BackendError::before_delivery)?;
        let app = ax_app_element(pid)
            .ok_or_else(|| BackendError::NotFound("目标应用已退出".into()).before_delivery())?;
        let verify = || {
            guard.verify_before_dispatch()?;
            let live = self.target_window(&window.window_id)?;
            if !window.same_window(&live)
                || (target.coordinate.is_some() && window.bounds != live.bounds)
            {
                return Err(BackendError::NotFound(
                    "目标窗口身份或位置已变化，请重新观察".into(),
                ));
            }
            let receiver = ax_copy_attr(app.as_ptr(), "AXFocusedWindow")
                .or_else(|| ax_copy_attr(app.as_ptr(), "AXMainWindow"));
            if !receiver.is_some_and(|receiver| ax_equal(receiver.as_ptr(), root.as_ptr())) {
                return Err(BackendError::NotFound(
                    "无法核实目标为应用当前接收输入的窗口，请使用 AX 元素操作".into(),
                ));
            }
            if matches!(
                action,
                ComputerAction::Type { .. }
                    | ComputerAction::Paste { .. }
                    | ComputerAction::Key { .. }
                    | ComputerAction::HoldKey { .. }
            ) && target.is_password_field != focused_or_hit_password(window, None)
            {
                return Err(BackendError::PermissionDenied(
                    "目标输入控件的敏感状态已变化，请重新观察".into(),
                ));
            }
            guard.verify_before_dispatch()
        };
        let mut input = WindowInput {
            pid,
            number: window
                .window_id
                .parse()
                .map_err(|_| missing_input_window())?,
            origin: [window.bounds.x, window.bounds.y],
            magic,
            verify: &verify,
            receiver_is_alive: &|| process.is_current(),
            dispatched: false,
        };
        let result = input.execute(action, target);
        if !input.dispatched {
            return result
                .map(|text| ActionExecution::unchanged(text, None))
                .map_err(BackendError::before_delivery);
        }
        guard.finish(Some(process))?;
        let text = result.map_err(|err| BackendError::Execution(err.to_string()))?;
        if let Some(point) = match action {
            ComputerAction::Drag { end, .. } => Some(*end),
            _ => target.coordinate,
        } {
            *self
                .directed_cursor
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some((process, window.clone(), point));
        }
        Ok(ActionExecution::submitted(text))
    }

    fn wait_for_app_window(&self, pid: u32) -> Result<WindowInfo, BackendError> {
        for _ in 0..25 {
            if let Some(window) = self
                .window_info(0, 0, false)?
                .into_iter()
                .find(|window| window.pid == pid)
            {
                return Ok(window);
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        Err(BackendError::NotFound(
            "目标应用没有可验证的窗口".to_owned(),
        ))
    }

    fn execute_action_sync(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
        magic: u64,
    ) -> Result<ActionExecution, BackendError> {
        match action {
            ComputerAction::OpenApp { app } => {
                let (path, identity) =
                    resolve_launch_app(app).map_err(BackendError::before_delivery)?;
                if target.app_identity.as_ref() != Some(&identity) {
                    return Err(BackendError::NotFound("启动目标已变化，请重新观察".into())
                        .before_delivery());
                }
                let AppIdentity::MacOs { bundle_id, .. } = identity else {
                    unreachable!("launch resolver only returns a macOS identity")
                };
                if running_app(&bundle_id).is_some() {
                    return Ok(ActionExecution::unchanged(format!("{app} 已运行"), None));
                }
                let guard = ForegroundGuard::begin(None)?;
                guard
                    .verify_before_dispatch()
                    .map_err(BackendError::before_delivery)?;
                let result = launch_background_app(&path);
                let launched = running_app(&bundle_id)
                    .and_then(|app| ProcessInstance::read(app.processIdentifier()));
                guard.finish(launched)?;
                return result.map(ActionExecution::submitted);
            }
            ComputerAction::FocusApp { app } => return Self::focus_app(app, target),
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                return Ok(ActionExecution::unchanged("已完成等待", None));
            }
            ComputerAction::Paste { .. } if target.is_password_field => {
                return Err(BackendError::PermissionDenied(
                    "目标控件为密码输入框，禁止通过剪贴板粘贴内容".to_owned(),
                )
                .before_delivery());
            }
            _ if is_window_input(action) => {
                return self.execute_window_input(action, target, magic);
            }
            _ => {}
        }

        let pid = target
            .window
            .as_ref()
            .filter(|_| target.window_scoped)
            .ok_or_else(missing_input_window)?
            .pid as i32;
        let receiver = process_instance(pid)?;
        let guard = ForegroundGuard::begin(Some(pid))?;
        let verify = || {
            if !receiver.is_current() {
                return Err(
                    BackendError::NotFound("目标应用已重新启动，请重新观察".into())
                        .before_delivery(),
                );
            }
            guard
                .verify_before_dispatch()
                .map_err(BackendError::before_delivery)
        };
        let result = self.execute_ax_action(action, target, &verify);
        let could_have_changed_ui = match &result {
            Ok(execution) => matches!(
                execution.receipt.delivery,
                ActionDelivery::DeliveredVerified | ActionDelivery::DeliveredUnverified
            ),
            Err(error) => !matches!(
                error,
                BackendError::ActionNotDelivered(_)
                    | BackendError::PermissionDenied(_)
                    | BackendError::NotConnected { .. }
                    | BackendError::Unsupported(_)
            ),
        };
        if could_have_changed_ui {
            guard.finish(Some(receiver))?;
        }
        result
    }

    fn execute_ax_action(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
        verify: &impl Fn() -> Result<(), BackendError>,
    ) -> Result<ActionExecution, BackendError> {
        let mut verification = None;
        let result = match action {
            ComputerAction::AxSetChecked {
                element_id,
                checked: requested,
            }
            | ComputerAction::AxSetExpanded {
                element_id,
                expanded: requested,
            } => {
                return self.with_ax_element(element_id, true, |window, elem| {
                    verify_window(target.window.as_ref(), window)
                        .map_err(BackendError::before_delivery)?;
                    let handle = elem.handle.as_ptr();
                    let expanded = matches!(action, ComputerAction::AxSetExpanded { .. });
                    let (attr, before) =
                        ax_state(handle, &elem.role, expanded).ok_or_else(|| {
                            BackendError::NotFound("控件没有可确认的目标状态".into())
                                .before_delivery()
                        })?;
                    if before == *requested {
                        return Ok(ActionExecution::unchanged_state(*requested));
                    }
                    {
                        // SAFETY: target and role are revalidated above; all CF handles live through the call.
                        let err = if ax_can_set(handle, attr) {
                            let name = cf_str(attr).unwrap();
                            verify()?;
                            unsafe {
                                AXUIElementSetAttributeValue(
                                    handle,
                                    name.as_ptr(),
                                    if *requested {
                                        kCFBooleanTrue
                                    } else {
                                        kCFBooleanFalse
                                    },
                                )
                            }
                        } else if !expanded || elem.role == "AXDisclosureTriangle" {
                            let press = cf_str("AXPress").unwrap();
                            verify()?;
                            unsafe { AXUIElementPerformAction(handle, press.as_ptr()) }
                        } else {
                            return Err(BackendError::NotFound(
                                "控件没有可用的展开或折叠动作".into(),
                            )
                            .before_delivery());
                        };
                        if err != K_AX_ERROR_SUCCESS {
                            return Err(BackendError::Execution(format!(
                                "AX 状态设置失败（{err}）"
                            )));
                        }
                    }
                    for _ in 0..8 {
                        if ax_state(handle, &elem.role, expanded)
                            .is_some_and(|(_, v)| v == *requested)
                        {
                            return Ok(ActionExecution::verified(
                                format!("已核实控件状态 {requested}"),
                                ActionVerification::ControlStateReadBack,
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    Err(BackendError::Execution(
                        "已投递控件动作，未能核实目标状态，请重新观察".into(),
                    ))
                });
            }
            ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. } => {
                let window = target
                    .window
                    .as_ref()
                    .filter(|_| target.window_scoped)
                    .ok_or_else(|| {
                        BackendError::NotFound("缺少目标窗口".into()).before_delivery()
                    })?;
                let live = self
                    .target_window(&window.window_id)
                    .map_err(BackendError::before_delivery)?;
                verify_window(Some(window), &live).map_err(BackendError::before_delivery)?;
                let root = ax_window_for(&live).map_err(BackendError::before_delivery)?;
                // SAFETY: AXValueCreate copies the correctly typed point or size synchronously.
                let (attr, value) = match action {
                    ComputerAction::MoveWindow { x, y } => {
                        let pt = CGPoint {
                            x: f64::from(*x),
                            y: f64::from(*y),
                        };
                        ("AXPosition", unsafe {
                            AXValueCreate(K_AX_VALUE_CGPOINT_TYPE, (&raw const pt).cast())
                        })
                    }
                    ComputerAction::ResizeWindow { width, height } => {
                        let size = CGSize {
                            width: f64::from(*width),
                            height: f64::from(*height),
                        };
                        ("AXSize", unsafe {
                            AXValueCreate(K_AX_VALUE_CGSIZE_TYPE, (&raw const size).cast())
                        })
                    }
                    _ => unreachable!(),
                };
                let value = CfOwned::new(value).ok_or_else(|| {
                    BackendError::Execution("无法编码窗口几何".into()).before_delivery()
                })?;
                if !ax_can_set(root.as_ptr(), attr) {
                    return Err(
                        BackendError::PermissionDenied("窗口不支持此几何操作".into())
                            .before_delivery(),
                    );
                }
                verify()?;
                let attr = cf_str(attr).unwrap();
                if unsafe {
                    AXUIElementSetAttributeValue(root.as_ptr(), attr.as_ptr(), value.as_ptr())
                } != K_AX_ERROR_SUCCESS
                {
                    return Err(BackendError::Execution("窗口未接受新几何".into()));
                }
                for _ in 0..10 {
                    if self.target_window(&window.window_id).is_ok_and(|live| {
                        window.same_window(&live) && action.matches_window_bounds(live.bounds)
                    }) {
                        verification = Some(ActionVerification::WindowBoundsReadBack);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                if verification.is_none() {
                    return Err(BackendError::Execution(
                        "窗口未达到请求的位置或尺寸，请重新观察".into(),
                    ));
                }
                Ok("已核实窗口几何".into())
            }
            ComputerAction::AxPress { element_id } => {
                self.with_ax_element(element_id, true, |window, elem| {
                    verify_window(target.window.as_ref(), window)
                        .map_err(BackendError::before_delivery)?;
                    let act = cf_str("AXPress").ok_or_else(|| {
                        BackendError::Execution("failed to allocate AXPress CFString".to_owned())
                            .before_delivery()
                    })?;
                    let before = if matches!(elem.role.as_str(), "AXCheckBox" | "AXSwitch") {
                        ax_copy_attr(elem.handle.as_ptr(), "AXValue")
                    } else {
                        None
                    };
                    verify()?;
                    // SAFETY: the snapshot retains the verified element and its Window.
                    let err =
                        unsafe { AXUIElementPerformAction(elem.handle.as_ptr(), act.as_ptr()) };
                    if err != K_AX_ERROR_SUCCESS {
                        return Err(BackendError::Execution(format!(
                            "AXUIElementPerformAction(AXPress) failed with AXError {err}"
                        )));
                    }
                    if let Some(before) = before
                        && let Some(after) = ax_copy_attr(elem.handle.as_ptr(), "AXValue")
                        && !ax_equal(before.as_ptr(), after.as_ptr())
                    {
                        verification = Some(ActionVerification::ToggleStateChanged);
                    }
                    Ok(format!("ax_press({element_id})"))
                })
            }
            ComputerAction::AxSetValue { element_id, value } => {
                self.with_ax_element(element_id, true, |window, elem| {
                    verify_window(target.window.as_ref(), window)
                        .map_err(BackendError::before_delivery)?;
                    if ax_password_field(elem.handle.as_ptr()) {
                        return Err(BackendError::PermissionDenied(
                            "请手动输入密码字段".to_owned(),
                        )
                        .before_delivery());
                    }
                    let attr = cf_str("AXValue").ok_or_else(|| {
                        BackendError::Execution("failed to allocate AXValue CFString".to_owned())
                            .before_delivery()
                    })?;
                    let val = cf_str(value).ok_or_else(|| {
                        BackendError::Execution("failed to allocate value CFString".to_owned())
                            .before_delivery()
                    })?;
                    verify()?;
                    // SAFETY: valid, retained AXUIElementRef and CFStringRef values.
                    let err = unsafe {
                        AXUIElementSetAttributeValue(
                            elem.handle.as_ptr(),
                            attr.as_ptr(),
                            val.as_ptr(),
                        )
                    };
                    if err != K_AX_ERROR_SUCCESS {
                        return Err(BackendError::Execution(format!(
                            "AXUIElementSetAttributeValue(AXValue) failed with AXError {err}"
                        )));
                    }
                    if ax_copy_attr(elem.handle.as_ptr(), "AXValue")
                        .is_some_and(|after| ax_equal(after.as_ptr(), val.as_ptr()))
                    {
                        verification = Some(ActionVerification::ValueReadBack);
                    }
                    Ok(format!("ax_set_value({element_id})"))
                })
            }
            ComputerAction::AxPerformAction {
                element_id,
                ax_action,
            } => self.with_ax_element(element_id, true, |window, elem| {
                verify_window(target.window.as_ref(), window)
                    .map_err(BackendError::before_delivery)?;
                let trimmed = ax_action.trim();
                if trimmed.is_empty() {
                    return Err(
                        BackendError::Execution("AX action 名称不能为空".to_owned())
                            .before_delivery(),
                    );
                }
                let available = ax_action_names(elem.handle.as_ptr());
                if !available.is_empty() && !available.iter().any(|a| a == trimmed) {
                    return Err(BackendError::NotFound(format!(
                        "控件不支持 AX 动作 `{trimmed}`（支持: {}）",
                        available.join(", ")
                    ))
                    .before_delivery());
                }
                let act = cf_str(trimmed).ok_or_else(|| {
                    BackendError::Execution("failed to allocate AX action CFString".to_owned())
                        .before_delivery()
                })?;
                verify()?;
                // SAFETY: retained and verified AXUIElementRef and CFStringRef action name.
                let err = unsafe { AXUIElementPerformAction(elem.handle.as_ptr(), act.as_ptr()) };
                if err != K_AX_ERROR_SUCCESS {
                    return Err(BackendError::Execution(format!(
                        "AXUIElementPerformAction({trimmed}) failed with AXError {err}"
                    )));
                }
                Ok(format!("ax_perform_action({element_id}, {trimmed})"))
            }),
            ComputerAction::AxSelectText {
                element_id,
                text,
                prefix,
                suffix,
                selection_type,
            } => self.with_ax_element(element_id, true, |window, elem| {
                verify_window(target.window.as_ref(), window)
                    .map_err(BackendError::before_delivery)?;
                if ax_password_field(elem.handle.as_ptr()) {
                    return Err(BackendError::PermissionDenied(
                        "拒绝选中密码字段中的文本".to_owned(),
                    )
                    .before_delivery());
                }
                let haystack = ax_attr_string(elem.handle.as_ptr(), "AXValue").ok_or_else(|| {
                    BackendError::NotFound("控件没有可读的 AXValue 文本".to_owned())
                        .before_delivery()
                })?;
                // `resolve_text_selection_range` already returns UTF-16 code-unit offsets/lengths
                // matching macOS `AXSelectedTextRange`.
                let (utf16_loc, utf16_len) = resolve_text_selection_range(
                    &haystack,
                    text,
                    prefix.as_deref(),
                    suffix.as_deref(),
                    *selection_type,
                )
                .map_err(|msg| BackendError::NotFound(msg).before_delivery())?;
                let range = CFRange {
                    location: utf16_loc as CFIndex,
                    length: utf16_len as CFIndex,
                };
                // SAFETY: AXValueCreate copies `CFRange` synchronously.
                let ax_range = CfOwned::new(unsafe {
                    AXValueCreate(K_AX_VALUE_CFRANGE_TYPE, (&raw const range).cast())
                })
                .ok_or_else(|| {
                    BackendError::Execution("无法构造 AXSelectedTextRange".to_owned())
                        .before_delivery()
                })?;
                let attr = cf_str("AXSelectedTextRange").ok_or_else(|| {
                    BackendError::Execution("failed to allocate AXSelectedTextRange".to_owned())
                        .before_delivery()
                })?;
                verify()?;
                // SAFETY: valid retained AXUIElementRef and AXValueRef.
                let err = unsafe {
                    AXUIElementSetAttributeValue(
                        elem.handle.as_ptr(),
                        attr.as_ptr(),
                        ax_range.as_ptr(),
                    )
                };
                if err != K_AX_ERROR_SUCCESS {
                    return Err(BackendError::Execution(format!(
                        "AXUIElementSetAttributeValue(AXSelectedTextRange) failed with AXError {err}"
                    )));
                }
                if let Some(after) = ax_copy_attr(elem.handle.as_ptr(), "AXSelectedTextRange") {
                    let mut readback = CFRange::default();
                    // SAFETY: verify AXValueRef type ID before calling AXValueGetValue.
                    if unsafe {
                        CFGetTypeID(after.as_ptr()) == AXValueGetTypeID()
                            && AXValueGetValue(
                                after.as_ptr(),
                                K_AX_VALUE_CFRANGE_TYPE,
                                (&raw mut readback).cast(),
                            ) != 0
                    } && readback.location == range.location
                        && readback.length == range.length
                    {
                        verification = Some(ActionVerification::ValueReadBack);
                    }
                }
                Ok(format!(
                    "ax_select_text({element_id}, loc={utf16_loc}, len={utf16_len})"
                ))
            }),
            other => Err(BackendError::Execution(format!(
                "macOS 不支持执行 {}",
                other.kind_name()
            ))
            .before_delivery()),
        };
        Ok(ActionExecution::new(result?, verification))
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
                    AXIsProcessTrusted() != 0,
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
                    "如需监听 macOS 急停快捷键，请在「系统设置 → 隐私与安全性 → 输入监控」授予权限。"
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
                input_monitoring: if input_ok {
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

    fn inspect_target<'a>(
        &'a self,
        action: &'a ComputerAction,
        window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        Box::pin(async move { self.inspect_action_sync(action, window_id) })
    }

    fn capture_display(&self, id: &str) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let id = id.to_owned();
        Box::pin(async move { self.capture_fresh_frame(None, Some(&id)).await })
    }

    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.capture_fresh_frame(wid.as_deref(), None).await })
    }

    fn ax_snapshot(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.ax_snapshot_sync(wid.as_deref(), max_depth) })
    }

    fn ax_password_rects(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<RectI32>, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.ax_password_rects_sync(wid.as_deref()) })
    }

    fn resolve_ax_elements<'a>(
        &'a self,
        window_id: Option<&'a str>,
        element_ids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async move { self.resolve_ax_elements_sync(window_id, element_ids) })
    }

    fn ax_element_cache_contains(&self, element_id: &str) -> bool {
        self.ax_cache_has_element(element_id)
    }

    fn resolve_app_identity<'a>(
        &'a self,
        app_query: &'a str,
    ) -> BoxFuture<'a, Option<AppIdentity>> {
        Box::pin(async move { resolve_launch_app(app_query).ok().map(|(_, id)| id) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            let pt = current_cursor_point()?;
            Ok([pt.x.round() as i32, pt.y.round() as i32])
        })
    }

    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        target: &'a TargetContext,
        synthetic_event_magic: u64,
    ) -> BoxFuture<'a, Result<ActionExecution, BackendError>> {
        Box::pin(async move { self.execute_action_sync(action, target, synthetic_event_magic) })
    }

    fn start_window_stream(
        &self,
        window_id: &str,
        max_dim: u32,
        fps: u32,
        on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    ) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
        self.start_window_stream_sync(window_id, max_dim, fps, on_frame)
    }

    fn probe_point_occlusion(&self, x: f32, y: f32, target_pid: u32) -> OcclusionProbe {
        self.probe_point_occlusion_sync(x, y, target_pid)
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
    modifier_flags_checked(modifiers).unwrap_or(0)
}

fn modifier_flags_checked(modifiers: &[String]) -> Result<u64, BackendError> {
    let mut flags = 0u64;
    for m in modifiers {
        match m.trim().to_ascii_lowercase().as_str() {
            "shift" | "lshift" | "rshift" | "shift_l" | "shift_r" => flags |= 1 << 17,
            "ctrl" | "control" | "lctrl" | "rctrl" | "control_l" | "control_r" | "ctrl_l"
            | "ctrl_r" => flags |= 1 << 18,
            "alt" | "opt" | "option" | "lalt" | "ralt" | "alt_l" | "alt_r" | "option_l"
            | "option_r" => flags |= 1 << 19,
            "cmd" | "command" | "super" | "meta" | "win" | "windows" | "super_l" | "super_r"
            | "command_l" | "command_r" | "meta_l" | "meta_r" => flags |= 1 << 20,
            other => {
                return Err(BackendError::Execution(format!(
                    "unsupported macOS modifier `{other}`"
                )));
            }
        }
    }
    Ok(flags)
}

fn missing_input_window() -> BackendError {
    BackendError::NotFound("macOS 窗口输入需要从 computer_windows 取得目标 windowId".into())
        .before_delivery()
}

fn is_window_input(action: &ComputerAction) -> bool {
    matches!(
        action,
        ComputerAction::MouseMove { .. }
            | ComputerAction::Click { .. }
            | ComputerAction::ClickImage { .. }
            | ComputerAction::MouseDown { .. }
            | ComputerAction::MouseUp { .. }
            | ComputerAction::Drag { .. }
            | ComputerAction::Scroll { .. }
            | ComputerAction::Type { .. }
            | ComputerAction::Paste { .. }
            | ComputerAction::Key { .. }
            | ComputerAction::HoldKey { .. }
    )
}

fn require_input_window(
    action: &ComputerAction,
    window_id: Option<&str>,
) -> Result<(), BackendError> {
    if is_window_input(action) && window_id.is_none_or(|id| id.trim().is_empty()) {
        return Err(missing_input_window());
    }
    if matches!(
        action,
        ComputerAction::MouseDown { .. } | ComputerAction::MouseUp { .. }
    ) {
        return Err(
            BackendError::Execution("macOS 后台鼠标请使用成对完成的 click 或 drag".into())
                .before_delivery(),
        );
    }
    if let ComputerAction::Key { combo, .. } | ComputerAction::HoldKey { combo, .. } = action {
        parse_background_key_combo(combo).map_err(BackendError::before_delivery)?;
    }
    Ok(())
}

fn process_instance(pid: i32) -> Result<ProcessInstance, BackendError> {
    ProcessInstance::read(pid).ok_or_else(|| {
        BackendError::NotFound("无法核实目标应用的进程身份，请重新观察".into()).before_delivery()
    })
}

fn parse_background_key_combo(combo: &str) -> Result<(u16, u64), BackendError> {
    let (code, flags) = parse_macos_key_combo(combo)?;
    const COMMAND: u64 = 1 << 20;
    const OPTION: u64 = 1 << 19;
    let system_switch =
        flags & COMMAND != 0 && (matches!(code, 48 | 49) || (flags & OPTION != 0 && code == 53));
    let mission_control = flags & K_CG_EVENT_FLAG_MASK_CONTROL != 0 && (123..=126).contains(&code);
    if system_switch || mission_control {
        return Err(BackendError::PermissionDenied(
            "这个快捷键可能切换系统前台，无法在后台发送".into(),
        ));
    }
    Ok((code, flags))
}

fn parse_macos_key_combo(combo: &str) -> Result<(u16, u64), BackendError> {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return Err(BackendError::Execution("empty key combo".to_owned()));
    }
    // Preserve a literal `"+"` key (standalone `"+"`, `"cmd++"`, or spaced `"cmd + +"`).
    let (mods, key_part): (Vec<String>, &str) = if trimmed == "+" {
        (Vec::new(), "+")
    } else if let Some(before_last_plus) = trimmed.strip_suffix('+')
        && let Some(prefix) = before_last_plus.trim_end().strip_suffix('+')
    {
        let raw_mods: Vec<&str> = prefix.split('+').map(str::trim).collect();
        if raw_mods.is_empty() || raw_mods.iter().any(|s| s.is_empty()) {
            return Err(BackendError::Execution(format!(
                "invalid key combo `{trimmed}`"
            )));
        }
        let mods = raw_mods.into_iter().map(str::to_owned).collect();
        (mods, "+")
    } else if trimmed.ends_with('+') || trimmed.starts_with('+') {
        return Err(BackendError::Execution(format!(
            "invalid key combo `{trimmed}`"
        )));
    } else {
        let parts: Vec<&str> = trimmed.split('+').map(str::trim).collect();
        if parts.is_empty() || parts.iter().any(|s| s.is_empty()) {
            return Err(BackendError::Execution(format!(
                "invalid key combo `{trimmed}`"
            )));
        }
        if parts.len() > 1 {
            let mods = parts[..parts.len() - 1]
                .iter()
                .map(|p| (*p).to_owned())
                .collect();
            (mods, parts[parts.len() - 1])
        } else {
            (Vec::new(), parts[0])
        }
    };
    let mut flags = modifier_flags_checked(&mods)?;
    let (keycode, needs_shift) = match key_part.to_ascii_lowercase().as_str() {
        "return" | "enter" => (36, false),
        "tab" => (48, false),
        "space" => (49, false),
        "backspace" | "delete" => (51, false),
        "forwarddelete" | "del" => (117, false),
        "escape" | "esc" => (53, false),
        "home" => (115, false),
        "pageup" | "pgup" => (116, false),
        "end" => (119, false),
        "pagedown" | "pgdn" => (121, false),
        "left" | "arrowleft" => (123, false),
        "right" | "arrowright" => (124, false),
        "down" | "arrowdown" => (125, false),
        "up" | "arrowup" => (126, false),
        "f1" => (122, false),
        "f2" => (120, false),
        "f3" => (99, false),
        "f4" => (118, false),
        "f5" => (96, false),
        "f6" => (97, false),
        "f7" => (98, false),
        "f8" => (100, false),
        "f9" => (101, false),
        "f10" => (109, false),
        "f11" => (103, false),
        "f12" => (111, false),
        "a" => (0, false),
        "s" => (1, false),
        "d" => (2, false),
        "f" => (3, false),
        "h" => (4, false),
        "g" => (5, false),
        "z" => (6, false),
        "x" => (7, false),
        "c" => (8, false),
        "v" => (9, false),
        "b" => (11, false),
        "q" => (12, false),
        "w" => (13, false),
        "e" => (14, false),
        "r" => (15, false),
        "y" => (16, false),
        "t" => (17, false),
        "1" => (18, false),
        "!" => (18, true),
        "2" => (19, false),
        "@" => (19, true),
        "3" => (20, false),
        "#" => (20, true),
        "4" => (21, false),
        "$" => (21, true),
        "6" => (22, false),
        "^" => (22, true),
        "5" => (23, false),
        "%" => (23, true),
        "=" | "equal" => (24, false),
        "+" | "plus" => (24, true),
        "9" => (25, false),
        "(" => (25, true),
        "7" => (26, false),
        "&" => (26, true),
        "-" | "minus" => (27, false),
        "_" => (27, true),
        "8" => (28, false),
        "*" => (28, true),
        "0" => (29, false),
        ")" => (29, true),
        "]" | "bracketright" => (30, false),
        "}" => (30, true),
        "o" => (31, false),
        "u" => (32, false),
        "[" | "bracketleft" => (33, false),
        "{" => (33, true),
        "i" => (34, false),
        "p" => (35, false),
        "l" => (37, false),
        "j" => (38, false),
        "'" | "quote" => (39, false),
        "\"" => (39, true),
        "k" => (40, false),
        ";" | "semicolon" => (41, false),
        ":" => (41, true),
        "\\" | "backslash" => (42, false),
        "|" => (42, true),
        "," | "comma" => (43, false),
        "<" => (43, true),
        "/" | "slash" => (44, false),
        "?" => (44, true),
        "n" => (45, false),
        "m" => (46, false),
        "." | "period" => (47, false),
        ">" => (47, true),
        "`" | "backquote" | "grave" => (50, false),
        "~" => (50, true),
        other => {
            return Err(BackendError::Execution(format!(
                "unsupported macOS key name `{other}`"
            )));
        }
    };
    if needs_shift {
        flags |= 1 << 17; // kCGEventFlagMaskShift
    }
    Ok((keycode, flags))
}

fn ax_node_from_element(id: &str, elem: AXUIElementRef) -> AxNode {
    let role = ax_attr_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".to_owned());
    let is_password = ax_password_field(elem);
    let name = ax_name(elem);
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
    let actions = ax_action_names(elem);
    let supports_press = actions.iter().any(|a| a == "AXPress")
        || matches!(
            role.as_str(),
            "AXButton" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXLink"
        );
    let supports_set_value = !is_password && ax_can_set_value(elem);
    AxNode {
        checked: ax_state(elem, &role, false).map(|(_, v)| v),
        expanded: ax_state(elem, &role, true).map(|(_, v)| v),
        id: id.to_owned(),
        role,
        name,
        value,
        bounds,
        enabled,
        focused,
        is_password,
        supports_press,
        supports_set_value,
        actions,
    }
}

fn collect_ax_password_rects(
    elem: AXUIElementRef,
    depth: u8,
    max_depth: u8,
    visited: &mut usize,
    total_visited: &mut usize,
    rects: &mut Vec<RectI32>,
) {
    const MAX_VISITED: usize = 1000;
    const MAX_TOTAL_VISITED: usize = 2500;
    if depth > max_depth
        || *visited >= MAX_VISITED
        || *total_visited >= MAX_TOTAL_VISITED
        || elem.is_null()
    {
        return;
    }
    *total_visited += 1;
    let role = ax_attr_string(elem, "AXRole").unwrap_or_default();
    if !matches!(role.as_str(), "AXGroup" | "AXUnknown" | "AXScrollArea") {
        *visited += 1;
    }
    if ax_password_field(elem)
        && let Some(bounds) = ax_attr_bounds(elem)
    {
        rects.push(bounds);
    }
    if depth < max_depth
        && *visited < MAX_VISITED
        && *total_visited < MAX_TOTAL_VISITED
        && let Some(children) = ax_copy_attr(elem, "AXChildren")
    {
        // SAFETY: verifies CFArray type ID before iterating child AXUIElementRefs.
        unsafe {
            if CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() {
                let ax_ty = AXUIElementGetTypeID();
                let count = CFArrayGetCount(children.as_ptr());
                for i in 0..count {
                    if *visited >= MAX_VISITED || *total_visited >= MAX_TOTAL_VISITED {
                        break;
                    }
                    let child = CFArrayGetValueAtIndex(children.as_ptr(), i);
                    if !child.is_null() && CFGetTypeID(child) == ax_ty {
                        collect_ax_password_rects(
                            child,
                            depth + 1,
                            max_depth,
                            visited,
                            total_visited,
                            rects,
                        );
                    }
                }
            }
        }
    }
}

fn walk_ax_tree(
    elem: AXUIElementRef,
    depth: u8,
    max_depth: u8,
    prefix: &str,
    nodes: &mut Vec<AxNode>,
    cache: &mut HashMap<String, MacAxElement>,
) {
    const MAX_NODES: usize = 300;
    if depth > max_depth || nodes.len() >= MAX_NODES || elem.is_null() {
        return;
    }
    let role = ax_attr_string(elem, "AXRole").unwrap_or_else(|| "AXUnknown".to_owned());
    let is_password = ax_password_field(elem);
    let name = ax_name(elem);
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
        let id = format!("{prefix}:{}", nodes.len() + 1);
        // SAFETY: retain element handle for subsequent `AxPress` / `AxSetValue`.
        if let Some(retained) = NonNull::new(unsafe { CFRetain(elem) }.cast_mut()) {
            cache.insert(
                id.clone(),
                MacAxElement {
                    handle: CfOwned(retained.as_ptr().cast_const()),
                    role: role.clone(),
                    name: name.clone(),
                },
            );
        }
        let actions = ax_action_names(elem);
        let supports_press = actions.iter().any(|a| a == "AXPress")
            || matches!(
                role.as_str(),
                "AXButton" | "AXMenuItem" | "AXCheckBox" | "AXRadioButton" | "AXLink"
            );
        let supports_set_value = !is_password && ax_can_set_value(elem);
        nodes.push(AxNode {
            checked: ax_state(elem, &role, false).map(|(_, v)| v),
            expanded: ax_state(elem, &role, true).map(|(_, v)| v),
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
            actions,
        });
    }

    if depth < max_depth
        && nodes.len() < MAX_NODES
        && let Some(children) = ax_copy_attr(elem, "AXChildren")
    {
        // SAFETY: verifies CFArray type ID before iterating child AXUIElementRefs.
        unsafe {
            if CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() {
                let ax_ty = AXUIElementGetTypeID();
                let count = CFArrayGetCount(children.as_ptr());
                for i in 0..count {
                    if nodes.len() >= MAX_NODES {
                        break;
                    }
                    let child = CFArrayGetValueAtIndex(children.as_ptr(), i);
                    if !child.is_null() && CFGetTypeID(child) == ax_ty {
                        walk_ax_tree(child, depth + 1, max_depth, prefix, nodes, cache);
                    }
                }
            }
        }
    }
}

/// Triggers macOS TCC prompt and opens the exact System Settings Privacy pane for `kind`.
/// Checks macOS Accessibility trust and optionally prompts macOS to register the responsible app
/// inside `Privacy & Security -> Accessibility` and display the native system trust alert.
pub(crate) fn ax_check_trusted_with_prompt(prompt: bool) -> bool {
    // SAFETY: Builds a 1-entry CoreFoundation dictionary `{ kAXTrustedCheckOptionPrompt: prompt }`,
    // passes it to ApplicationServices `AXIsProcessTrustedWithOptions`, and releases it immediately.
    unsafe {
        let key: CFTypeRef = kAXTrustedCheckOptionPrompt.cast();
        let val: CFTypeRef = if prompt {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        };
        let keys = [key];
        let values = [val];
        let dict = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast::<c_void>(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast::<c_void>(),
        );
        if dict.is_null() {
            return AXIsProcessTrusted() != 0;
        }
        let trusted = AXIsProcessTrustedWithOptions(dict) != 0;
        CFRelease(dict);
        trusted
    }
}

/// Extracts the outermost `*.app` bundle path from an executable path (collapsing nested helper
/// bundles such as `Cursor.app/Contents/Frameworks/Cursor Helper.app/...` back to `Cursor.app`).
pub(crate) fn extract_outermost_app_bundle(path: &std::path::Path) -> Option<std::path::PathBuf> {
    let mut acc = std::path::PathBuf::new();
    let components: Vec<_> = path.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        acc.push(comp.as_os_str());
        let name = comp.as_os_str().to_string_lossy();
        if name.to_ascii_lowercase().ends_with(".app") {
            let followed_by_contents = components
                .get(idx + 1)
                .is_some_and(|next| next.as_os_str().eq_ignore_ascii_case("Contents"));
            if followed_by_contents || idx + 1 == components.len() {
                return Some(acc);
            }
        }
    }
    None
}

fn format_macos_bundle_display_name(bundle: &std::path::Path) -> String {
    let stem = bundle
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Pigcode");
    if stem.eq_ignore_ascii_case("Terminal") {
        "终端 (Terminal)".to_owned()
    } else {
        stem.to_owned()
    }
}

/// Resolves the macOS TCC Responsible Application: `Pigcode.app` when packaged, or the enclosing
/// terminal / IDE `.app` bundle (e.g. Ghostty / Terminal / iTerm / Cursor) when run via `cargo run`.
pub(crate) fn detect_permission_target_macos() -> crate::OsPermissionTarget {
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("Pigcode"));
    if let Some(bundle) = extract_outermost_app_bundle(&exe) {
        return crate::OsPermissionTarget {
            display_name: format_macos_bundle_display_name(&bundle),
            app_path: bundle,
            is_dev_host_app: false,
        };
    }

    // Bare dev binary (`cargo run`): walk ancestor PIDs to locate the enclosing GUI `.app` bundle
    // that macOS TCC actually attributes Screen Recording & Accessibility grants to.
    let mut pid = std::process::id();
    for _ in 0..16 {
        let Ok(out) = std::process::Command::new("/bin/ps")
            .args(["-o", "ppid=,comm=", "-p", &pid.to_string()])
            .output()
        else {
            break;
        };
        if !out.status.success() {
            break;
        }
        let line = String::from_utf8_lossy(&out.stdout);
        let trimmed = line.trim();
        let Some((ppid_str, comm)) = trimmed.split_once(char::is_whitespace) else {
            break;
        };
        let comm = comm.trim();
        if let Some(bundle) = extract_outermost_app_bundle(std::path::Path::new(comm)) {
            return crate::OsPermissionTarget {
                display_name: format_macos_bundle_display_name(&bundle),
                app_path: bundle,
                is_dev_host_app: true,
            };
        }
        let Ok(next_pid) = ppid_str.trim().parse::<u32>() else {
            break;
        };
        if next_pid <= 1 || next_pid == pid {
            break;
        }
        pid = next_pid;
    }

    let fallback_name = exe
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Pigcode")
        .to_owned();
    crate::OsPermissionTarget {
        display_name: fallback_name,
        app_path: exe,
        is_dev_host_app: true,
    }
}

pub(crate) fn request_permission_macos(kind: OsPermissionKind) -> Result<String, String> {
    let target = detect_permission_target_macos();
    let app_label = &target.display_name;
    let (pane_url, label, extra_hint) = match kind {
        OsPermissionKind::ScreenCapture => {
            // SAFETY: macOS CoreGraphics TCC request API — registers the responsible app into
            // Privacy & Security -> Screen & System Audio Recording and shows the native dialog.
            let granted = unsafe { CGRequestScreenCaptureAccess() };
            if granted {
                return Ok("「屏幕录制」权限已授予".to_owned());
            }
            (
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
                "屏幕录制",
                "（首次开启后若系统提示重启，请重启应用以生效）",
            )
        }
        OsPermissionKind::Accessibility => {
            // Prompt = true registers the responsible app directly in macOS Accessibility list
            // AND raises the native macOS trust alert so the user only needs to toggle the switch.
            if ax_check_trusted_with_prompt(true) {
                return Ok("「辅助功能」权限已授予".to_owned());
            }
            (
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
                "辅助功能",
                "（开启后本页将自动变绿，无需重启）",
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
                "",
            )
        }
    };

    std::process::Command::new("/usr/bin/open")
        .arg(pane_url)
        .spawn()
        .map_err(|e| format!("无法打开 macOS 系统设置（{label}）：{e}"))?;
    Ok(format!(
        "已打开「隐私与安全性 → {label}」，请开启「{app_label}」开关{extra_hint}"
    ))
}

struct TapContext {
    kill_switch: KillSwitch,
    tap: std::sync::atomic::AtomicPtr<c_void>,
}

const K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;

unsafe extern "C" fn hardware_kill_switch_tap_cb(
    _proxy: CGEventTapProxy,
    event_type: u32,
    event: CGEventRef,
    user_info: *mut c_void,
) -> CGEventRef {
    if user_info.is_null() {
        return event;
    }
    // SAFETY: `user_info` stays valid for the lifetime of the CFRunLoop in `start_hardware_kill_switch_macos`.
    let ctx = unsafe { &*(user_info as *const TapContext) };
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_TIMEOUT {
        let tap = ctx.tap.load(Ordering::Acquire);
        if !tap.is_null() {
            // SAFETY: re-enables our own listen-only CGEventTap after macOS timeout disable.
            // Intentionally does NOT fight `K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT` (e.g. Secure Input).
            unsafe { CGEventTapEnable(tap, true) };
        }
        return event;
    }
    if event_type == K_CG_EVENT_TAP_DISABLED_BY_USER_INPUT {
        return event;
    }
    if event.is_null() {
        return event;
    }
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
        let configured_match = parse_macos_key_combo(&ctx.kill_switch.hotkey()).is_ok_and(
            |(want_code, want_flags)| {
                want_flags != 0
                    && keycode == i64::from(want_code)
                    && (flags & want_flags) == want_flags
            },
        );
        if (keycode == MACOS_KEYCODE_ESCAPE && ctrl_shift) || configured_match {
            ctx.kill_switch.trip(KillSwitchReason::UserHotkey);
            return event;
        }
    }

    event
}

/// Installs a listen-only macOS `CGEventTap` that trips `kill_switch` immediately on physical
/// `Ctrl+Shift+Esc` or the configured emergency-stop hotkey. Ordinary user input (including bare
/// `Esc` in foreground editors like Vim/Figma) stays independent.
pub(crate) fn start_hardware_kill_switch_macos(
    kill_switch: KillSwitch,
    _leases: Option<DesktopLeaseManager>,
) -> Option<HardwareKillSwitchGuard> {
    // Avoid blocking or failing in environments without ListenEvent / Accessibility permissions.
    // SAFETY: pure preflight boolean query.
    let can_listen = unsafe { CGPreflightListenEventAccess() || AXIsProcessTrusted() != 0 };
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
                tap: std::sync::atomic::AtomicPtr::new(ptr::null_mut()),
            });
            let ctx_ptr = Box::into_raw(ctx);
            let mask: u64 = 1u64 << K_CG_EVENT_KEY_DOWN;

            // SAFETY: listen-only tap created on this thread's own CFRunLoop; `ctx_ptr` is freed
            // strictly after the run loop exits and tap is invalidated & released.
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
            // SAFETY: `ctx_ptr` is live on this thread until after `CFMachPortInvalidate`.
            unsafe { (*ctx_ptr).tap.store(tap, Ordering::Release) };

            // SAFETY: valid CFMachPortRef; attach to this thread's CFRunLoop.
            let source = unsafe { CFMachPortCreateRunLoopSource(ptr::null(), tap, 0) };
            if source.is_null() {
                ready_tx.send(false).ok();
                unsafe {
                    CFMachPortInvalidate(tap);
                    CFRelease(tap.cast());
                    drop(Box::from_raw(ctx_ptr));
                }
                return;
            }

            let rl = unsafe { CFRunLoopGetCurrent() };
            unsafe {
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

            // SAFETY: disable, detach from run loop, and invalidate mach port before releasing context.
            unsafe {
                CGEventTapEnable(tap, false);
                CFRunLoopRemoveSource(rl, source, kCFRunLoopCommonModes);
                CFMachPortInvalidate(tap);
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

    #[test]
    fn extract_outermost_app_bundle_collapses_nested_helpers_and_ignores_plain_binaries() {
        assert_eq!(
            extract_outermost_app_bundle(std::path::Path::new(
                "/Applications/Pigcode.app/Contents/MacOS/pigcode-desktop"
            )),
            Some(std::path::PathBuf::from("/Applications/Pigcode.app"))
        );
        assert_eq!(
            extract_outermost_app_bundle(std::path::Path::new(
                "/Applications/Cursor.app/Contents/Frameworks/Cursor Helper.app/Contents/MacOS/Cursor Helper"
            )),
            Some(std::path::PathBuf::from("/Applications/Cursor.app"))
        );
        assert_eq!(
            extract_outermost_app_bundle(std::path::Path::new(
                "/Users/dev/pigcode/target/debug/pigcode-desktop"
            )),
            None
        );
        assert_eq!(
            format_macos_bundle_display_name(std::path::Path::new(
                "/System/Applications/Utilities/Terminal.app"
            )),
            "终端 (Terminal)"
        );
        assert_eq!(
            format_macos_bundle_display_name(std::path::Path::new("/Applications/Ghostty.app")),
            "Ghostty"
        );
    }

    #[test]
    fn ax_check_trusted_with_prompt_false_matches_read_only_api() {
        let with_opts = ax_check_trusted_with_prompt(false);
        // SAFETY: read-only Accessibility trust check.
        let direct = unsafe { AXIsProcessTrusted() != 0 };
        assert_eq!(with_opts, direct);
        let target = detect_permission_target_macos();
        assert!(!target.display_name.is_empty());
    }

    #[test]
    fn macos_probe_point_occlusion_guards_invalid_inputs_and_runs_safely() {
        let backend = MacOsNativeBackend::new(ExcludedWindowRegistry::new());
        assert_eq!(
            backend.probe_point_occlusion(f32::NAN, 100.0, 123),
            OcclusionProbe::Uncertain
        );
        assert_eq!(
            backend.probe_point_occlusion(100.0, f32::INFINITY, 123),
            OcclusionProbe::Uncertain
        );
        assert_eq!(
            backend.probe_point_occlusion(100.0, 100.0, 0),
            OcclusionProbe::Uncertain
        );
        // Live CoreGraphics query must never crash even with an arbitrary coordinate/PID.
        let _probe = backend.probe_point_occlusion(10.0, 10.0, u32::MAX);
    }

    #[test]
    fn macos_start_window_stream_rejects_unknown_window_id() {
        let backend = MacOsNativeBackend::new(ExcludedWindowRegistry::new());
        let res = backend.start_window_stream("not-a-valid-window-id", 640, 4, Arc::new(|_| {}));
        assert!(matches!(
            res,
            Err(BackendError::NotFound(_) | BackendError::PermissionDenied(_))
        ));
    }
}
