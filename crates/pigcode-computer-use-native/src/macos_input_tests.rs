//! Read records at the Quartz posting boundary. The test binary cannot post to the system.
use super::*;
use std::cell::{Cell, RefCell};

const TEST_PID: i32 = 42123;
const WINDOW_NUMBER: i64 = 7;
const TAG: u64 = 0x51a7;
const MOUSE_EVENT_NUMBER_FIELD: u32 = 0;
const MOUSE_EVENT_CLICK_STATE_FIELD: u32 = 1;
const SCROLL_CONTINUOUS_FIELD: u32 = 88;
const SCROLL_POINT_DELTA_Y_FIELD: u32 = 96;
const SCROLL_POINT_DELTA_X_FIELD: u32 = 97;

#[derive(Debug)]
struct Posted {
    pid: i32,
    kind: u32,
    code: i64,
    flags: u64,
    tag: i64,
    text: Vec<u16>,
    window: i64,
    point: CGPoint,
    mouse_event_number: i64,
    click_state: i64,
    scroll: Option<(i64, i64, bool)>,
}

thread_local! {
    static POSTED: RefCell<Vec<Posted>> = const { RefCell::new(Vec::new()) };
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventGetType(event: CGEventRef) -> u32;
    fn CGEventKeyboardGetUnicodeString(
        event: CGEventRef,
        max: usize,
        actual: *mut usize,
        text: *mut u16,
    );
}

pub(super) unsafe fn capture_pid(pid: i32, event: CGEventRef) {
    let mut text = [0u16; 64];
    let mut actual = 0;
    // SAFETY: inspect only the live event owned by the recording test.
    let posted = unsafe {
        let kind = CGEventGetType(event);
        if matches!(kind, 10 | 11) {
            CGEventKeyboardGetUnicodeString(event, text.len(), &mut actual, text.as_mut_ptr());
        }
        Posted {
            pid,
            kind,
            code: CGEventGetIntegerValueField(event, K_CG_KEYBOARD_EVENT_KEYCODE),
            tag: CGEventGetIntegerValueField(event, K_CG_EVENT_SOURCE_USER_DATA),
            flags: CGEventGetFlags(event),
            text: text[..actual].to_vec(),
            window: CGEventGetIntegerValueField(
                event,
                if kind == 22 {
                    super::window_input::SCROLL_WINDOW_FIELD
                } else {
                    K_CG_MOUSE_EVENT_WINDOW_HANDLING_EVENT
                },
            ),
            point: CGEventGetLocation(event),
            mouse_event_number: CGEventGetIntegerValueField(event, MOUSE_EVENT_NUMBER_FIELD),
            click_state: CGEventGetIntegerValueField(event, MOUSE_EVENT_CLICK_STATE_FIELD),
            scroll: (kind == 22).then(|| {
                (
                    CGEventGetIntegerValueField(event, SCROLL_POINT_DELTA_X_FIELD),
                    CGEventGetIntegerValueField(event, SCROLL_POINT_DELTA_Y_FIELD),
                    CGEventGetIntegerValueField(event, SCROLL_CONTINUOUS_FIELD) != 0,
                )
            }),
        }
    };
    POSTED.with(|list| list.borrow_mut().push(posted));
}

fn input<'a>(
    verify: &'a dyn Fn() -> Result<(), BackendError>,
    alive: &'a dyn Fn() -> bool,
) -> WindowInput<'a> {
    WindowInput {
        pid: TEST_PID,
        number: WINDOW_NUMBER,
        origin: [40, 70],
        magic: TAG,
        verify,
        receiver_is_alive: alive,
        dispatched: false,
    }
}

#[test]
fn keyboard_bursts_preserve_unicode_and_send_to_one_process() {
    let mut input = input(&|| Ok(()), &|| true);
    let context = TargetContext::default();
    let text = format!("{}🙂好", "字".repeat(19));
    for action in [
        ComputerAction::Type { text: text.clone() },
        ComputerAction::Key {
            combo: "BackSpace".into(),
            repeat: 1,
        },
        ComputerAction::Key {
            combo: "Shift+ArrowLeft".into(),
            repeat: 1,
        },
    ] {
        input.execute(&action, &context).unwrap();
    }
    let events = POSTED.with(RefCell::take);
    assert_eq!(events.len(), 8);
    assert!(
        events
            .iter()
            .all(|e| e.pid == TEST_PID && e.tag == TAG as i64)
    );
    let delivered = events[0..4]
        .iter()
        .step_by(2)
        .flat_map(|e| e.text.iter().copied())
        .collect::<Vec<_>>();
    assert_eq!(String::from_utf16(&delivered).unwrap(), text);
    assert_eq!(
        String::from_utf16(&events[0].text).unwrap(),
        "字".repeat(19)
    );
    assert_eq!(String::from_utf16(&events[2].text).unwrap(), "🙂好");
    for pair in events.as_chunks::<2>().0 {
        assert_eq!((pair[0].kind, pair[1].kind), (10, 11));
        assert_eq!(pair[0].text, pair[1].text);
    }
    assert_eq!((events[4].code, events[5].code), (51, 51));
    assert_eq!((events[6].code, events[7].code), (123, 123));
    assert!(
        events[6..]
            .iter()
            .all(|e| e.flags & K_CG_EVENT_FLAG_MASK_SHIFT != 0)
    );
}

#[test]
fn click_drag_move_and_scroll_are_bound_to_the_same_window() {
    let mut input = input(&|| Ok(()), &|| true);
    let context = TargetContext {
        coordinate: Some([60, 90]),
        ..Default::default()
    };
    for action in [
        ComputerAction::MouseMove {
            coordinate: [60, 90],
        },
        ComputerAction::Click {
            button: MouseButton::Left,
            coordinate: Some([60, 90]),
            clicks: 1,
            modifiers: vec![],
        },
        ComputerAction::Drag {
            start: [60, 90],
            end: [81, 103],
            modifiers: vec![],
        },
        ComputerAction::Scroll {
            direction: ScrollDirection::Down,
            amount: 1,
            coordinate: Some([60, 90]),
            modifiers: vec![],
        },
    ] {
        input.execute(&action, &context).unwrap();
    }
    let events = POSTED.with(RefCell::take);
    assert!(
        events
            .iter()
            .all(|e| e.pid == TEST_PID && e.window == WINDOW_NUMBER && e.tag == TAG as i64),
        "{events:?}"
    );
    assert_eq!(
        events.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [5, 1, 2, 1, 6, 6, 6, 2, 22]
    );
    assert_eq!((events[0].point.x, events[0].point.y), (60.0, 90.0));
    assert_eq!(
        events[3..=7]
            .iter()
            .map(|e| (e.point.x, e.point.y, e.click_state))
            .collect::<Vec<_>>(),
        [
            (60.0, 90.0, 1),
            (60.0, 90.0, 0),
            (70.5, 96.5, 0),
            (81.0, 103.0, 0),
            (81.0, 103.0, 1),
        ]
    );
    assert_eq!(events[1].mouse_event_number, events[2].mouse_event_number);
    assert_eq!(events[3].mouse_event_number, events[7].mouse_event_number);
    assert_ne!(events[1].mouse_event_number, events[3].mouse_event_number);
    assert_ne!(events[3].mouse_event_number, events[4].mouse_event_number);
    assert!(
        events[4..=6]
            .iter()
            .all(|e| e.mouse_event_number == events[4].mouse_event_number
                && e.flags & window_input::K_CG_EVENT_FLAG_MASK_NON_COALESCED != 0)
    );
}

#[test]
fn background_wheel_preserves_both_scroll_axes_in_pixel_units() {
    let mut input = input(&|| Ok(()), &|| true);
    let context = TargetContext {
        coordinate: Some([60, 90]),
        ..Default::default()
    };
    for (direction, amount) in [(ScrollDirection::Down, 1), (ScrollDirection::Right, 4)] {
        input
            .execute(
                &ComputerAction::Scroll {
                    direction,
                    amount,
                    coordinate: Some([60, 90]),
                    modifiers: vec![],
                },
                &context,
            )
            .unwrap();
    }
    let events = POSTED.with(RefCell::take);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.pid, e.window, e.scroll))
            .collect::<Vec<_>>(),
        [
            (TEST_PID, WINDOW_NUMBER, Some((0, -40, true))),
            (TEST_PID, WINDOW_NUMBER, Some((-160, 0, true))),
        ]
    );
}

#[test]
fn changed_foreground_releases_drag_at_the_last_position_in_the_original_window() {
    let checks = Cell::new(0);
    let verify = || {
        checks.set(checks.get() + 1);
        if checks.get() > 2 {
            return Err(BackendError::Execution("前台应用已变化".into()));
        }
        Ok(())
    };
    let mut input = input(&verify, &|| true);
    let result = input.execute(
        &ComputerAction::Drag {
            start: [60, 90],
            end: [80, 110],
            modifiers: vec![],
        },
        &TargetContext::default(),
    );
    assert!(result.is_err());
    assert!(input.dispatched);
    let events = POSTED.with(RefCell::take);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.pid, e.window, e.kind, e.point.x, e.point.y))
            .collect::<Vec<_>>(),
        [
            (TEST_PID, WINDOW_NUMBER, 1, 60.0, 90.0),
            (TEST_PID, WINDOW_NUMBER, 6, 60.0, 90.0),
            (TEST_PID, WINDOW_NUMBER, 6, 70.0, 100.0),
            (TEST_PID, WINDOW_NUMBER, 2, 70.0, 100.0),
        ]
    );
    assert_eq!(events[0].mouse_event_number, events[3].mouse_event_number);
}

#[test]
fn changed_foreground_releases_held_key_to_original_process() {
    let checks = Cell::new(0);
    let verify = || {
        checks.set(checks.get() + 1);
        if checks.get() > 1 {
            return Err(BackendError::Execution("前台应用已变化".into()));
        }
        Ok(())
    };
    let mut input = input(&verify, &|| true);
    let result = input.execute(
        &ComputerAction::HoldKey {
            combo: "ArrowLeft".into(),
            duration_ms: 1,
        },
        &TargetContext::default(),
    );
    assert!(result.is_err());
    assert!(input.dispatched);
    let events = POSTED.with(RefCell::take);
    assert_eq!(
        events
            .iter()
            .map(|e| (e.pid, e.kind, e.code))
            .collect::<Vec<_>>(),
        [(TEST_PID, 10, 123), (TEST_PID, 11, 123)]
    );
}

#[test]
fn foreground_change_before_dispatch_posts_no_events() {
    let verify = || Err(BackendError::Execution("用户已将目标切到前台".into()));
    let mut input = input(&verify, &|| true);
    assert!(
        input
            .execute(
                &ComputerAction::Type {
                    text: "fixture".into()
                },
                &TargetContext::default()
            )
            .is_err()
    );
    assert!(!input.dispatched && POSTED.with(|records| records.borrow().is_empty()));
}

#[test]
fn unbound_input_is_rejected_even_with_an_inspected_foreground_window() {
    let backend = MacOsNativeBackend::new(ExcludedWindowRegistry::new());
    let target = TargetContext {
        window: Some(WindowInfo {
            window_id: WINDOW_NUMBER.to_string(),
            pid: TEST_PID as u32,
            title: "Fixture".into(),
            app_name: "Fixture".into(),
            identity: AppIdentity::MacOs {
                bundle_id: "dev.local.background-test".into(),
                team_id: None,
                code_signed: false,
            },
            bounds: RectI32::new(40, 70, 400, 200),
            is_focused: true,
            is_minimized: false,
            is_sensitive_excluded: false,
            subrole: None,
            text_preview: None,
            is_main: true,
            onscreen: true,
        }),
        ..Default::default()
    };
    for action in [
        ComputerAction::Type {
            text: "fixture".into(),
        },
        ComputerAction::Click {
            button: MouseButton::Left,
            coordinate: Some([60, 90]),
            clicks: 1,
            modifiers: vec![],
        },
    ] {
        let err = backend.inspect_action_sync(&action, None).unwrap_err();
        assert!(
            matches!(err, BackendError::ActionNotDelivered(ref text) if text.contains("windowId"))
        );
        assert!(matches!(
            backend.execute_action_sync(&action, &target, TAG),
            Err(BackendError::ActionNotDelivered(_))
        ));
    }
    assert!(POSTED.with(|records| records.borrow().is_empty()));
}

#[test]
fn standalone_buttons_and_desktop_switches_are_rejected_before_window_lookup() {
    for action in [
        ComputerAction::MouseDown {
            button: MouseButton::Left,
        },
        ComputerAction::MouseUp {
            button: MouseButton::Left,
        },
        ComputerAction::Key {
            combo: "Cmd+Tab".into(),
            repeat: 1,
        },
        ComputerAction::HoldKey {
            combo: "Ctrl+ArrowRight".into(),
            duration_ms: 1,
        },
    ] {
        assert!(matches!(
            require_input_window(&action, Some("7")),
            Err(BackendError::ActionNotDelivered(_) | BackendError::PermissionDenied(_))
        ));
    }
}

#[test]
fn ordinary_user_typing_and_pointer_activity_do_not_trip_background_actions() {
    let switch = KillSwitch::new("Ctrl+Shift+Esc");
    let mut context = TapContext {
        kill_switch: switch.clone(),
        tap: std::sync::atomic::AtomicPtr::new(ptr::null_mut()),
    };
    let event =
        CfOwned::new(unsafe { CGEventCreateKeyboardEvent(ptr::null(), 0, true).cast_const() })
            .unwrap();
    let raw = event.as_ptr().cast_mut();
    let context_ptr = (&raw mut context).cast();
    for kind in [
        K_CG_EVENT_MOUSE_MOVED,
        K_CG_EVENT_LEFT_MOUSE_DOWN,
        K_CG_EVENT_KEY_DOWN,
    ] {
        // SAFETY: callback reads only the test-allocated CoreGraphics event and context.
        unsafe {
            hardware_kill_switch_tap_cb(ptr::null_mut(), kind, raw, context_ptr);
        }
        assert!(!switch.is_tripped());
    }
    // Bare Esc (e.g., exiting insert mode in Vim or dismissing a menu in Figma) must NOT trip.
    unsafe {
        CGEventSetIntegerValueField(raw, K_CG_KEYBOARD_EVENT_KEYCODE, MACOS_KEYCODE_ESCAPE);
        CGEventSetFlags(raw, 0);
        hardware_kill_switch_tap_cb(ptr::null_mut(), K_CG_EVENT_KEY_DOWN, raw, context_ptr);
    }
    assert!(!switch.is_tripped());
    // Explicit Ctrl+Shift+Esc emergency stop hotkey MUST trip immediately.
    unsafe {
        CGEventSetFlags(
            raw,
            K_CG_EVENT_FLAG_MASK_CONTROL | K_CG_EVENT_FLAG_MASK_SHIFT,
        );
        hardware_kill_switch_tap_cb(ptr::null_mut(), K_CG_EVENT_KEY_DOWN, raw, context_ptr);
    }
    assert!(switch.is_tripped());
    assert_eq!(switch.snapshot().reason, Some(KillSwitchReason::UserHotkey));
}
