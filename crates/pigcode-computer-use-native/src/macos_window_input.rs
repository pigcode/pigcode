//! Quartz event delivery for one verified background window.

use super::*;
use std::sync::atomic::AtomicIsize;

// Quartz stores the destination window for wheel events separately from mouse events.
pub(super) const SCROLL_WINDOW_FIELD: u32 = 51;
pub(super) const K_CG_EVENT_FLAG_MASK_NON_COALESCED: u64 = 0x0000_0100;
const COMBINED_SESSION_STATE: i32 = 0;

static MOUSE_EVENT_NUMBER: AtomicIsize = AtomicIsize::new(1);
const DRAG_STEP_INTERVAL: Duration = Duration::from_millis(35);

pub(super) struct WindowInput<'a> {
    pub(super) pid: i32,
    pub(super) number: i64,
    pub(super) origin: [i32; 2],
    pub(super) magic: u64,
    pub(super) verify: &'a dyn Fn() -> Result<(), BackendError>,
    pub(super) receiver_is_alive: &'a dyn Fn() -> bool,
    pub(super) dispatched: bool,
}

impl WindowInput<'_> {
    pub(super) fn execute(
        &mut self,
        action: &ComputerAction,
        target: &TargetContext,
    ) -> Result<String, BackendError> {
        match action {
            ComputerAction::MouseMove { coordinate } => {
                let point = approved_point(target)?;
                let number = MOUSE_EVENT_NUMBER.fetch_add(1, Ordering::Relaxed);
                let event = self.mouse(K_CG_EVENT_MOUSE_MOVED, point, 0, number, 0, 0)?;
                self.send(&[event])?;
                Ok(format!(
                    "窗口内指针移动至 ({}, {})",
                    coordinate[0], coordinate[1]
                ))
            }
            ComputerAction::Click {
                button,
                clicks,
                modifiers,
                ..
            } => {
                let point = approved_point(target)?;
                let (down, up, button_id) = mouse_button_codes(*button);
                let flags = modifier_flags(modifiers);
                let count = (*clicks).clamp(1, 3);
                for click in 1..=count {
                    let number = MOUSE_EVENT_NUMBER.fetch_add(1, Ordering::Relaxed);
                    let down =
                        self.mouse(down, point, button_id, number, i64::from(click), flags)?;
                    let up = self.mouse(up, point, button_id, number, i64::from(click), flags)?;
                    self.send(&[down, up])?;
                }
                Ok(format!("窗口定向点击 {button:?} ×{count}"))
            }
            ComputerAction::Drag {
                start,
                end,
                modifiers,
            } => {
                let flags = modifier_flags(modifiers);
                let start = CGPoint {
                    x: f64::from(start[0]),
                    y: f64::from(start[1]),
                };
                let end = CGPoint {
                    x: f64::from(end[0]),
                    y: f64::from(end[1]),
                };
                let midpoint = CGPoint {
                    x: (start.x + end.x) / 2.0,
                    y: (start.y + end.y) / 2.0,
                };
                let gesture = MOUSE_EVENT_NUMBER.fetch_add(1, Ordering::Relaxed);
                let motion = MOUSE_EVENT_NUMBER.fetch_add(1, Ordering::Relaxed);
                // Dispatch the whole gesture to one window. Motion must cross
                // the drag threshold and reach controls along the path.
                let motion_flags = flags | K_CG_EVENT_FLAG_MASK_NON_COALESCED;
                let down = self.mouse(K_CG_EVENT_LEFT_MOUSE_DOWN, start, 0, gesture, 1, flags)?;
                let entered = self.mouse(
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    start,
                    0,
                    motion,
                    0,
                    motion_flags,
                )?;
                let moved = self.mouse(
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    midpoint,
                    0,
                    motion,
                    0,
                    motion_flags,
                )?;
                let arrived = self.mouse(
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    end,
                    0,
                    motion,
                    0,
                    motion_flags,
                )?;
                let up = self.mouse(K_CG_EVENT_LEFT_MOUSE_UP, end, 0, gesture, 1, flags)?;
                let release_at_start =
                    self.mouse(K_CG_EVENT_LEFT_MOUSE_UP, start, 0, gesture, 1, flags)?;
                let release_at_midpoint =
                    self.mouse(K_CG_EVENT_LEFT_MOUSE_UP, midpoint, 0, gesture, 1, flags)?;
                self.send(&[down, entered])?;
                self.continue_drag(&[moved], &release_at_start)?;
                self.continue_drag(&[arrived, up], &release_at_midpoint)?;
                Ok("已向目标窗口发送拖拽".into())
            }
            ComputerAction::Scroll {
                direction,
                amount,
                modifiers,
                ..
            } => {
                let point = approved_point(target)?;
                let step = amount.saturating_abs().clamp(1, 100) * 40;
                let (dy, dx) = match direction {
                    ScrollDirection::Up => (step, 0),
                    ScrollDirection::Down => (-step, 0),
                    ScrollDirection::Left => (0, step),
                    ScrollDirection::Right => (0, -step),
                };
                // SAFETY: Quartz returns an owned event source for this session.
                let source =
                    CfOwned::new(unsafe { CGEventSourceCreate(COMBINED_SESSION_STATE) })
                        .ok_or_else(|| BackendError::Execution("无法构造窗口滚轮事件源".into()))?;
                // SAFETY: Use the fixed-arity API. The variadic version passes
                // wheel deltas differently on Apple Silicon.
                let event = CfOwned::new(unsafe {
                    CGEventCreateScrollWheelEvent2(
                        source.as_ptr(),
                        K_CG_SCROLL_EVENT_UNIT_PIXEL,
                        2,
                        dy,
                        dx,
                        0,
                    )
                    .cast_const()
                })
                .ok_or_else(|| BackendError::Execution("无法构造窗口滚轮事件".into()))?;
                // SAFETY: the wheel event is live and has not been posted.
                unsafe {
                    CGEventSetIntegerValueField(
                        event.as_ptr().cast_mut(),
                        SCROLL_WINDOW_FIELD,
                        self.number,
                    )
                };
                self.configure_pointer(&event, point, modifier_flags(modifiers))?;
                self.send(&[event])?;
                Ok(format!("窗口定向滚动 {direction:?} {amount}"))
            }
            ComputerAction::Type { text } => {
                // Split on CR/LF and Tab so multi-line or tabular strings dispatch real Return/Tab
                // keystrokes while single-line Unicode bursts remain identical.
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                let mut seg_start = 0usize;
                for (idx, ch) in normalized.char_indices() {
                    if ch == '\n' || ch == '\t' {
                        let segment = &normalized[seg_start..idx];
                        self.send_unicode_burst(segment)?;
                        let code = if ch == '\n' { 36 } else { 48 };
                        let down = self.key(code, 0, true, &[])?;
                        let up = self.key(code, 0, false, &[])?;
                        self.send(&[down, up])?;
                        seg_start = idx + ch.len_utf8();
                    }
                }
                if seg_start < normalized.len() {
                    self.send_unicode_burst(&normalized[seg_start..])?;
                }
                Ok(format!("向目标窗口发送 {} 个字符", text.chars().count()))
            }
            ComputerAction::Paste { text, format } => {
                // Verify target window and foreground guard BEFORE touching the host clipboard.
                (self.verify)()?;
                let _clipboard_guard = crate::ClipboardGuard::swap_for_paste(text, *format)?;
                let (code, flags) = parse_background_key_combo("Cmd+V")?;
                let down = self.key(code, flags, true, &[])?;
                let up = self.key(code, flags, false, &[])?;
                self.send(&[down, up])?;
                std::thread::sleep(Duration::from_millis(80));
                Ok(format!(
                    "已向目标窗口粘贴 {} 个字符（{format:?}）并恢复原剪贴板",
                    text.chars().count()
                ))
            }
            ComputerAction::Key { combo, repeat } => {
                let (code, flags) = parse_background_key_combo(combo)?;
                for _ in 0..(*repeat).clamp(1, 100) {
                    let down = self.key(code, flags, true, &[])?;
                    let up = self.key(code, flags, false, &[])?;
                    self.send(&[down, up])?;
                }
                Ok(format!("向目标窗口发送按键 {combo}"))
            }
            ComputerAction::HoldKey { combo, duration_ms } => {
                let (code, flags) = parse_background_key_combo(combo)?;
                let down = self.key(code, flags, true, &[])?;
                let up = self.key(code, flags, false, &[])?;
                self.send(&[down])?;
                let duration = Duration::from_millis((*duration_ms).min(30_000));
                let deadline = std::time::Instant::now() + duration;
                let held = loop {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        break Ok(());
                    }
                    std::thread::sleep(remaining.min(Duration::from_millis(25)));
                    if let Err(error) = (self.verify)() {
                        break Err(error);
                    }
                };
                // Release a key already sent even when the user changes focus. A restarted
                // receiver has no held key and must never receive the old process's release.
                self.post(&up)?;
                held?;
                Ok(format!(
                    "向目标窗口发送长按 {combo}，{} 毫秒",
                    duration.as_millis()
                ))
            }
            _ => Err(BackendError::Execution("该动作不属于窗口定向输入".into())),
        }
    }

    fn send_unicode_burst(&mut self, segment: &str) -> Result<(), BackendError> {
        if segment.is_empty() {
            return Ok(());
        }
        let utf16: Vec<u16> = segment.encode_utf16().collect();
        let mut remaining = utf16.as_slice();
        while !remaining.is_empty() {
            let mut end = remaining.len().min(20);
            if end < remaining.len() {
                if (0xd800..=0xdbff).contains(&remaining[end - 1]) {
                    end -= 1; // A surrogate pair belongs to a single Quartz event.
                }
                // Avoid splitting across a Zero-Width Joiner (`\u{200D}`) sequence when possible.
                if end > 1 && (remaining[end - 1] == 0x200d || remaining[end] == 0x200d) {
                    let mut back = end - 1;
                    while back > 0
                        && (remaining[back] == 0x200d
                            || (0xd800..=0xdfff).contains(&remaining[back]))
                    {
                        back -= 1;
                    }
                    if back > 0 {
                        end = back;
                    }
                }
            }
            let (chunk, rest) = remaining.split_at(end);
            let down = self.key(0, 0, true, chunk)?;
            let up = self.key(0, 0, false, chunk)?;
            self.send(&[down, up])?;
            remaining = rest;
        }
        Ok(())
    }

    fn continue_drag(
        &mut self,
        events: &[CfOwned],
        release_on_abort: &CfOwned,
    ) -> Result<(), BackendError> {
        // AppKit may coalesce a burst even when Quartz events carry the
        // non-coalesced flag. Give the receiver time to handle each position.
        std::thread::sleep(DRAG_STEP_INTERVAL);
        let result = self.send(events);
        if result.is_err() {
            // Release at the last posted position when the target loses its
            // lease. post() still requires the original process lifetime.
            self.post(release_on_abort)?;
        }
        result
    }

    fn send(&mut self, events: &[CfOwned]) -> Result<(), BackendError> {
        (self.verify)()?;
        for event in events {
            self.post(event)?;
            self.dispatched = true;
        }
        Ok(())
    }

    fn post(&self, event: &CfOwned) -> Result<(), BackendError> {
        if !(self.receiver_is_alive)() {
            return Err(BackendError::NotFound("目标应用已退出或重新启动".into()));
        }
        const CLOCK_UPTIME_RAW: c_int = 8;
        let raw = event.as_ptr().cast_mut();
        // SAFETY: event is retained and the PID was just revalidated. Use the dispatch
        // timestamp so a preallocated release event is current even after a hold.
        unsafe {
            CGEventSetTimestamp(raw, clock_gettime_nsec_np(CLOCK_UPTIME_RAW));
            CGEventPostToPid(self.pid, raw);
        }
        Ok(())
    }

    fn configure_pointer(
        &self,
        event: &CfOwned,
        point: CGPoint,
        flags: u64,
    ) -> Result<(), BackendError> {
        let set_window_location =
            set_window_location().ok_or_else(|| BackendError::NotConnected {
                os: "macos",
                detail: "当前系统无法写入窗口内坐标，请使用 AX 元素点击".into(),
            })?;
        let raw = event.as_ptr().cast_mut();
        // SAFETY: writes routing metadata to an owned, not-yet-posted event.
        unsafe {
            CGEventSetLocation(raw, point);
            CGEventSetFlags(raw, flags);
            CGEventSetIntegerValueField(raw, K_CG_MOUSE_EVENT_WINDOW_UNDER_POINTER, self.number);
            CGEventSetIntegerValueField(raw, K_CG_MOUSE_EVENT_WINDOW_HANDLING_EVENT, self.number);
            CGEventSetIntegerValueField(raw, K_CG_EVENT_SOURCE_USER_DATA, self.magic as i64);
            set_window_location(
                raw,
                CGPoint {
                    x: point.x - f64::from(self.origin[0]),
                    y: point.y - f64::from(self.origin[1]),
                },
            );
        }
        Ok(())
    }

    fn mouse(
        &self,
        kind: u32,
        point: CGPoint,
        button: u32,
        number: isize,
        click_state: i64,
        flags: u64,
    ) -> Result<CfOwned, BackendError> {
        let owned = objc2::rc::autoreleasepool(|_| {
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                NSEventType(kind as usize),
                NSPoint { x: point.x, y: point.y },
                NSEventModifierFlags::empty(),
                0.0,
                self.number as isize,
                None,
                number,
                click_state as isize,
                1.0,
            )
            .and_then(|event| event.CGEvent())
            .ok_or_else(|| BackendError::Execution("无法构造窗口鼠标事件".into()))?;
            let raw = Retained::as_ptr(&event).cast_mut().cast();
            // SAFETY: the retained CGEvent is live and the extra reference is owned by CfOwned.
            Ok::<CfOwned, BackendError>(CfOwned(unsafe {
                CGEventSetIntegerValueField(raw, K_CG_MOUSE_EVENT_BUTTON_NUMBER, i64::from(button));
                CGEventSetIntegerValueField(raw, K_CG_MOUSE_EVENT_SUBTYPE, NX_MOUSE_TOUCH_SUBTYPE);
                CFRetain(raw.cast_const())
            }))
        })?;
        self.configure_pointer(&owned, point, flags)?;
        Ok(owned)
    }

    fn key(
        &self,
        code: u16,
        flags: u64,
        down: bool,
        text: &[u16],
    ) -> Result<CfOwned, BackendError> {
        // SAFETY: creates a Quartz event owned exclusively by this call.
        let event = CfOwned::new(unsafe {
            CGEventCreateKeyboardEvent(ptr::null(), code, down).cast_const()
        })
        .ok_or_else(|| BackendError::Execution("无法构造窗口键盘事件".into()))?;
        let raw = event.as_ptr().cast_mut();
        // SAFETY: setters copy data into the live owned event.
        unsafe {
            if !text.is_empty() {
                CGEventKeyboardSetUnicodeString(raw, text.len() as c_long, text.as_ptr());
            }
            CGEventSetFlags(raw, flags);
            CGEventSetIntegerValueField(raw, K_CG_EVENT_SOURCE_USER_DATA, self.magic as i64);
        }
        Ok(event)
    }
}
