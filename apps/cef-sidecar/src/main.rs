//! Real Chromium Embedded Framework (CEF 156, `proprietary_codecs=false`) OSR Sidecar binary
//! for Pigcode.
//!
//! Speaks Pigcode's `pigcode-browser-engine` framed IPC protocol (`BrowserCommand` / `BrowserEvent`)
//! over an owner-only Unix Domain Socket (or Windows Named Pipe), serving both `pigcode-desktop`
//! (Rune `Pixels::update_rects` viewport) and `pigcode-host` (`builtin:browser-use` zero-port CDP).

#![cfg_attr(windows, windows_subsystem = "windows")]

mod handlers;
#[cfg(target_os = "macos")]
mod mac_app;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use cef::{
    Browser, BrowserHost, BrowserSettings, CefString, ImplBrowser, ImplBrowserHost, ImplFrame,
    KeyEvent, KeyEventType, MouseButtonType, MouseEvent, PaintElementType, Range, Registration,
    RequestContextSettings, Settings, WindowInfo, sys,
};
use clap::Parser;
use pigcode_browser_engine::ipc::{decode_ipc_frame, encode_ipc_frame};
use pigcode_browser_engine::{
    BrowserCommand, BrowserEvent, BrowserProfileKind, DiagnosticsBuffer, InputForwardEvent,
    MAX_IPC_FRAME_BYTES, TabControlState, TabState, frame_buffer_dir, resolve_profile_cache_dir,
};

use crate::handlers::{
    EventSink, PigcodeBrowserProcessHandler, PigcodeCdpObserver, PigcodeCefApp,
    PigcodeContextMenuHandler, PigcodeDisplayHandler, PigcodeLifeSpanHandler, PigcodeLoadHandler,
    PigcodeRenderHandler, PigcodeTabClient, TabShared,
};

const INVALID_CEF_RANGE: Range = Range {
    from: u32::MAX,
    to: u32::MAX,
};

#[derive(Debug, Parser)]
#[command(
    name = "pigcode-cef-engine",
    about = "Pigcode real CEF 156 OSR browser sidecar"
)]
struct Cli {
    /// Local IPC socket path.
    #[arg(long)]
    socket: Option<PathBuf>,

    /// CEF M128+ `root_cache_path` directory.
    #[arg(long)]
    root_cache_path: Option<PathBuf>,

    /// Run headless (no GPU required).
    #[arg(long, default_value_t = false)]
    headless: bool,

    /// Print the compile-time CEF framework directory and exit.
    #[arg(long, default_value_t = false)]
    print_cef_dir: bool,

    /// Print capabilities JSON and exit.
    #[arg(long, default_value_t = false)]
    probe: bool,
}

struct ManagedTab {
    browser: Browser,
    host: BrowserHost,
    shared: Arc<Mutex<TabShared>>,
    diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
    awake: Arc<AtomicBool>,
    profile: BrowserProfileKind,
    control_state: TabControlState,
    _cdp_registration: Option<Registration>,
}

fn main() {
    let cli = Cli::parse();
    if cli.print_cef_dir {
        println!("{}", option_env!("PIGCODE_CEF_DIR").unwrap_or(""));
        return;
    }
    if cli.probe {
        let payload = serde_json::json!({
            "engine": "pigcode-cef-engine",
            "version": env!("CARGO_PKG_VERSION"),
            "cefRuntimeLinked": true,
            "zeroPortCdp": true,
            "osrAlloyStyle": true,
            "proprietaryCodecs": false,
            "headlessSupported": true,
        });
        println!("{payload}");
        return;
    }

    let socket_path = cli
        .socket
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-browser-engine.sock"));
    let root_cache_path = cli
        .root_cache_path
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-cef-cache"));
    let default_cache_path = root_cache_path.join("default");
    std::fs::create_dir_all(&default_cache_path).expect("create CEF root/default cache dir");
    let frame_dir = frame_buffer_dir(&socket_path);
    std::fs::create_dir_all(&frame_dir).expect("create browser frame dir");

    #[cfg(target_os = "macos")]
    mac_app::ensure_ns_application();

    #[cfg(target_os = "macos")]
    let _loader = {
        let exe = std::env::current_exe().expect("current_exe");
        let loader = cef::library_loader::LibraryLoader::new(&exe, false);
        assert!(
            loader.load(),
            "failed to load Chromium Embedded Framework.framework from app bundle"
        );
        loader
    };

    let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);

    #[cfg(unix)]
    let exe_cstr = {
        let s = std::env::current_exe()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "pigcode-cef-engine".to_owned());
        std::ffi::CString::new(s).expect("CString exe")
    };
    #[cfg(unix)]
    let argv = [exe_cstr.as_ptr()];
    #[cfg(unix)]
    let main_args = cef::MainArgs {
        argc: 1,
        argv: argv.as_ptr() as *mut *mut _,
    };
    #[cfg(windows)]
    let main_args_owned = cef::args::Args::new();
    #[cfg(windows)]
    let main_args = main_args_owned.as_main_args().clone();

    #[cfg(target_os = "linux")]
    let browser_subprocess_path = std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("pigcode-cef-engine-helper"))
        .map(|helper| CefString::from(helper.to_string_lossy().as_ref()))
        .unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let browser_subprocess_path = CefString::default();

    let (pump_tx, pump_rx) = mpsc::channel::<i64>();
    let bp_handler = PigcodeBrowserProcessHandler::new(pump_tx);
    let mut app = PigcodeCefApp::new(cli.headless, bp_handler);

    let settings = Settings {
        browser_subprocess_path,
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        no_sandbox: if cfg!(target_os = "linux") { 1 } else { 0 },
        root_cache_path: CefString::from(root_cache_path.to_string_lossy().as_ref()),
        cache_path: CefString::from(default_cache_path.to_string_lossy().as_ref()),
        persist_session_cookies: 1,
        log_severity: sys::cef_log_severity_t::LOGSEVERITY_WARNING.into(),
        log_file: CefString::from(
            root_cache_path
                .join("cef-debug.log")
                .to_string_lossy()
                .as_ref(),
        ),
        locale: CefString::from("zh-CN"),
        accept_language_list: CefString::from("zh-CN,zh,en-US,en"),
        ..Default::default()
    };

    let init_ok = cef::initialize(
        Some(&main_args),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    assert_eq!(init_ok, 1, "cef::initialize failed");

    // Start local multi-client IPC server thread.
    let (cmd_tx, cmd_rx) = mpsc::channel::<BrowserCommand>();
    let clients: Arc<Mutex<Vec<mpsc::Sender<Vec<u8>>>>> = Arc::new(Mutex::new(Vec::new()));
    let sink: EventSink = {
        let clients = Arc::clone(&clients);
        Arc::new(move |evt: BrowserEvent| {
            let Ok(encoded) = encode_ipc_frame(&evt) else {
                return;
            };
            let mut guard = clients.lock().unwrap_or_else(|p| p.into_inner());
            guard.retain(|tx| tx.send(encoded.clone()).is_ok());
        })
    };

    start_ipc_listener(&socket_path, cmd_tx, Arc::clone(&clients));

    // Main CEF OSR event & message pump loop.
    let mut tabs: HashMap<String, ManagedTab> = HashMap::new();
    let diag_seq = Arc::new(AtomicU64::new(0));
    let mut last_pump = Instant::now();
    let mut pump_at: Option<Instant> = Some(Instant::now());
    let mut running = true;

    while running {
        while let Ok(delay_ms) = pump_rx.try_recv() {
            let target = Instant::now() + Duration::from_millis(delay_ms.max(0) as u64);
            pump_at = Some(match pump_at {
                Some(existing) => existing.min(target),
                None => target,
            });
        }

        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                BrowserCommand::Shutdown => {
                    running = false;
                    break;
                }
                other => {
                    handle_command(
                        other,
                        &mut tabs,
                        &root_cache_path,
                        &frame_dir,
                        &diag_seq,
                        &sink,
                    );
                    pump_at = Some(Instant::now());
                }
            }
        }

        let now = Instant::now();
        let has_awake = tabs.values().any(|t| t.awake.load(Ordering::Acquire));
        let cadence = if has_awake {
            Duration::from_millis(4)
        } else {
            Duration::from_millis(40)
        };
        if pump_at.is_some_and(|at| at <= now)
            || now.saturating_duration_since(last_pump) >= cadence
        {
            pump_at = None;
            last_pump = now;
            cef::do_message_loop_work();
        } else {
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    for (_, tab) in tabs.drain() {
        tab.host.close_browser(1);
    }
    for _ in 0..20 {
        cef::do_message_loop_work();
        std::thread::sleep(Duration::from_millis(5));
    }
    cef::shutdown();

    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&socket_path);
    }
}

fn handle_command(
    cmd: BrowserCommand,
    tabs: &mut HashMap<String, ManagedTab>,
    root_cache_path: &std::path::Path,
    frame_dir: &std::path::Path,
    diag_seq: &Arc<AtomicU64>,
    sink: &EventSink,
) {
    match cmd {
        BrowserCommand::CreateTab {
            tab_id,
            url,
            profile,
            width,
            height,
            scale_factor,
            visible,
            preserve_if_exists,
            remote_proxy: _,
        } => {
            if preserve_if_exists && let Some(existing) = tabs.get(&tab_id) {
                {
                    let mut s = existing.shared.lock().unwrap_or_else(|p| p.into_inner());
                    s.width_pt = width.clamp(320, 1920) as f32;
                    s.height_pt = height.clamp(200, 1280) as f32;
                    s.scale = scale_factor.clamp(1.0, 3.0);
                    s.emit_nav(sink);
                }
                existing.awake.store(visible, Ordering::Release);
                existing.host.notify_screen_info_changed();
                existing.host.was_resized();
                existing.host.was_hidden(i32::from(!visible));
                if visible {
                    existing.host.invalidate(PaintElementType::default());
                }
                sink(BrowserEvent::ControlStateChanged {
                    tab_id,
                    state: existing.control_state.clone(),
                });
                return;
            }
            if let Some(old) = tabs.remove(&tab_id) {
                old.host.close_browser(1);
            }
            let cache_dir = match resolve_profile_cache_dir(root_cache_path, &profile) {
                Ok(dir) => dir,
                Err(err) => {
                    sink(BrowserEvent::Error {
                        tab_id: Some(tab_id),
                        message: err.to_string(),
                    });
                    return;
                }
            };
            let safe_id: String = tab_id
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            let shared = Arc::new(Mutex::new(TabShared {
                tab_id: tab_id.clone(),
                width_pt: width.clamp(320, 1920) as f32,
                height_pt: height.clamp(200, 1280) as f32,
                scale: scale_factor.clamp(1.0, 3.0),
                url: url.clone(),
                title: url.clone(),
                can_go_back: false,
                can_go_forward: false,
                is_loading: true,
                popup_visible: false,
                popup_rect: [0, 0, 0, 0],
                shm_key: format!("cef_{safe_id}"),
                popup_shm_key: format!("cef_{safe_id}_popup"),
                frame_dir: frame_dir.to_path_buf(),
            }));
            let awake = Arc::new(AtomicBool::new(visible));
            let render = PigcodeRenderHandler::new(
                Arc::clone(&shared),
                Arc::new(AtomicU64::new(0)),
                Arc::clone(&awake),
                Arc::clone(sink),
            );
            let display = PigcodeDisplayHandler::new(
                Arc::clone(&shared),
                Arc::clone(diag_seq),
                Arc::clone(sink),
            );
            let load = PigcodeLoadHandler::new(
                Arc::clone(&shared),
                Arc::clone(diag_seq),
                Arc::clone(sink),
            );
            let life_span = PigcodeLifeSpanHandler::new(Arc::clone(&shared));
            let context_menu = PigcodeContextMenuHandler::new();
            let mut client = PigcodeTabClient::new(render, display, load, life_span, context_menu);

            let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
            win_info.shared_texture_enabled = 0; // Software OnPaint -> Pixels::update_rects (works on all GPUs)
            win_info.external_begin_frame_enabled = 0;

            let browser_settings = BrowserSettings {
                windowless_frame_rate: 60,
                background_color: 0xFFFF_FFFF,
                ..Default::default()
            };

            // Dual CefRequestContext: Shared default vs isolated in-memory / per-thread child dir.
            let mut req_ctx = match (&profile, cache_dir) {
                (BrowserProfileKind::UserShared, _) => cef::request_context_get_global_context(),
                (_, None) => {
                    let rc_settings = RequestContextSettings {
                        cache_path: CefString::default(),
                        persist_session_cookies: 0,
                        ..Default::default()
                    };
                    cef::request_context_create_context(Some(&rc_settings), None)
                }
                (_, Some(dir)) => {
                    let _ = std::fs::create_dir_all(&dir);
                    let rc_settings = RequestContextSettings {
                        cache_path: CefString::from(dir.to_string_lossy().as_ref()),
                        persist_session_cookies: 1,
                        ..Default::default()
                    };
                    cef::request_context_create_context(Some(&rc_settings), None)
                }
            };

            let Some(browser) = cef::browser_host_create_browser_sync(
                Some(&win_info),
                Some(&mut client),
                Some(&CefString::from(url.as_str())),
                Some(&browser_settings),
                None,
                req_ctx.as_mut(),
            ) else {
                sink(BrowserEvent::Error {
                    tab_id: Some(tab_id),
                    message: "CEF browser_host_create_browser_sync failed".to_owned(),
                });
                return;
            };

            let Some(host) = browser.host() else {
                sink(BrowserEvent::Error {
                    tab_id: Some(tab_id),
                    message: "CEF browser.host() returned None".to_owned(),
                });
                return;
            };

            host.was_resized();
            host.was_hidden(i32::from(!visible));
            let diagnostics = Arc::new(Mutex::new(DiagnosticsBuffer::new(128)));
            let mut observer =
                PigcodeCdpObserver::new(tab_id.clone(), Arc::clone(&diagnostics), Arc::clone(sink));
            let cdp_reg = host.add_dev_tools_message_observer(Some(&mut observer));
            // Enable live JS exception & HTTP 4xx/5xx diagnostics via zero-port CDP.
            for (cid, method) in [(-1001, "Runtime.enable"), (-1002, "Network.enable")] {
                if let Ok(raw) = serde_json::to_vec(&serde_json::json!({
                    "id": cid,
                    "method": method,
                    "params": {},
                })) {
                    host.send_dev_tools_message(Some(raw.as_slice()));
                }
            }

            tabs.insert(
                tab_id,
                ManagedTab {
                    browser,
                    host,
                    shared,
                    diagnostics,
                    awake,
                    profile,
                    control_state: TabControlState::Idle,
                    _cdp_registration: cdp_reg,
                },
            );
        }
        BrowserCommand::CloseTab { tab_id } => {
            if let Some(tab) = tabs.remove(&tab_id) {
                tab.host.close_browser(1);
            }
        }
        BrowserCommand::ResizeTab {
            tab_id,
            width,
            height,
            scale_factor,
        } => {
            if let Some(tab) = tabs.get(&tab_id) {
                {
                    let mut s = tab.shared.lock().unwrap_or_else(|p| p.into_inner());
                    s.width_pt = width.clamp(320, 1920) as f32;
                    s.height_pt = height.clamp(200, 1280) as f32;
                    s.scale = scale_factor.clamp(1.0, 3.0);
                }
                tab.host.notify_screen_info_changed();
                tab.host.was_resized();
            }
        }
        BrowserCommand::SetVisibility { tab_id, visible } => {
            if let Some(tab) = tabs.get(&tab_id) {
                tab.awake.store(visible, Ordering::Release);
                tab.host.was_hidden(i32::from(!visible));
                if visible {
                    tab.host.invalidate(PaintElementType::default());
                }
            }
        }
        BrowserCommand::Navigate { tab_id, url } => {
            if let Some(tab) = tabs.get(&tab_id)
                && let Some(frame) = tab.browser.main_frame()
            {
                frame.load_url(Some(&CefString::from(url.as_str())));
            }
        }
        BrowserCommand::GoBack { tab_id } => {
            if let Some(tab) = tabs.get(&tab_id) {
                tab.browser.go_back();
            }
        }
        BrowserCommand::GoForward { tab_id } => {
            if let Some(tab) = tabs.get(&tab_id) {
                tab.browser.go_forward();
            }
        }
        BrowserCommand::Reload { tab_id } => {
            if let Some(tab) = tabs.get(&tab_id) {
                tab.browser.reload();
            }
        }
        BrowserCommand::SetControlState { tab_id, state } => {
            if let Some(tab) = tabs.get_mut(&tab_id) {
                tab.control_state = state.clone();
                sink(BrowserEvent::ControlStateChanged { tab_id, state });
            }
        }
        BrowserCommand::ForwardInput { tab_id, event } => {
            if let Some(tab) = tabs.get(&tab_id) {
                dispatch_input(&tab.browser, &tab.host, event);
            }
        }
        BrowserCommand::CdpCall {
            tab_id,
            call_id,
            method,
            params,
        } => {
            if let Some(tab) = tabs.get(&tab_id) {
                let envelope = serde_json::json!({
                    "id": call_id,
                    "method": method,
                    "params": params,
                });
                if let Ok(raw) = serde_json::to_vec(&envelope) {
                    tab.host.send_dev_tools_message(Some(raw.as_slice()));
                }
            } else {
                sink(BrowserEvent::CdpResult {
                    tab_id,
                    call_id,
                    ok: false,
                    result: serde_json::json!({ "message": "tab not found" }),
                });
            }
        }
        BrowserCommand::ListTabs => {
            let list: Vec<TabState> = tabs
                .values()
                .map(|t| {
                    let s = t.shared.lock().unwrap_or_else(|p| p.into_inner());
                    TabState {
                        tab_id: s.tab_id.clone(),
                        url: s.url.clone(),
                        title: s.title.clone(),
                        profile: t.profile.clone(),
                        visible: t.awake.load(Ordering::Acquire),
                        control_state: t.control_state.clone(),
                        bound_host_id: None,
                    }
                })
                .collect();
            sink(BrowserEvent::TabList { tabs: list });
        }
        BrowserCommand::DrainDiagnostics { tab_id } => {
            let delta = tabs
                .get(&tab_id)
                .map(|t| {
                    let mut buf = t.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
                    buf.drain_delta()
                })
                .unwrap_or_default();
            sink(BrowserEvent::DiagnosticsUpdated { tab_id, delta });
        }
        BrowserCommand::SetTargetHighlight {
            tab_id,
            rect,
            label,
        } => {
            sink(BrowserEvent::TargetHighlightChanged {
                tab_id,
                rect,
                label,
            });
        }
        BrowserCommand::Shutdown => {}
    }
}

fn dispatch_input(browser: &cef::Browser, host: &BrowserHost, event: InputForwardEvent) {
    match event {
        InputForwardEvent::MouseMove {
            x,
            y,
            mouse_leave,
            modifiers,
        } => {
            let ev = MouseEvent {
                x: x.round() as i32,
                y: y.round() as i32,
                modifiers,
            };
            host.send_mouse_move_event(Some(&ev), i32::from(mouse_leave));
        }
        InputForwardEvent::MouseClick {
            x,
            y,
            button,
            pressed,
            click_count,
            modifiers,
        } => {
            if pressed {
                host.set_focus(1);
            }
            let btn = match button.as_str() {
                "right" => MouseButtonType::from(sys::cef_mouse_button_type_t::MBT_RIGHT),
                "middle" => MouseButtonType::from(sys::cef_mouse_button_type_t::MBT_MIDDLE),
                _ => MouseButtonType::from(sys::cef_mouse_button_type_t::MBT_LEFT),
            };
            let ev = MouseEvent {
                x: x.round() as i32,
                y: y.round() as i32,
                modifiers,
            };
            host.send_mouse_click_event(
                Some(&ev),
                btn,
                i32::from(!pressed),
                i32::from(click_count.max(1)),
            );
        }
        InputForwardEvent::MouseWheel {
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        } => {
            let ev = MouseEvent {
                x: x.round() as i32,
                y: y.round() as i32,
                modifiers,
            };
            host.send_mouse_wheel_event(Some(&ev), delta_x.round() as i32, delta_y.round() as i32);
        }
        InputForwardEvent::PhysicalKey {
            dom_code,
            pressed,
            modifiers,
            text,
            ..
        } => {
            // Native edit shortcuts (Cmd on macOS = 1<<7, Ctrl on Win/Linux = 1<<2) routed
            // straight to the focused frame so copy/paste/select-all work in OSR without a menu bar.
            let accel = if cfg!(target_os = "macos") {
                (modifiers & (1 << 7)) != 0
            } else {
                (modifiers & (1 << 2)) != 0
            };
            if pressed
                && accel
                && let Some(frame) = browser.focused_frame().or_else(|| browser.main_frame())
            {
                match dom_code.to_ascii_lowercase().as_str() {
                    "a" => {
                        frame.select_all();
                        return;
                    }
                    "c" => {
                        frame.copy();
                        return;
                    }
                    "v" => {
                        frame.paste();
                        return;
                    }
                    "x" => {
                        frame.cut();
                        return;
                    }
                    "z" => {
                        if (modifiers & (1 << 1)) != 0 {
                            frame.redo();
                        } else {
                            frame.undo();
                        }
                        return;
                    }
                    _ => {}
                }
            }
            if let Some(txt) = text.filter(|t| !t.is_empty()) {
                for ch in txt.chars() {
                    let mut u16buf = [0u16; 2];
                    let units: &[u16] = ch.encode_utf16(&mut u16buf);
                    let vk = if ch.is_ascii_alphanumeric() {
                        ch.to_ascii_uppercase() as i32
                    } else {
                        0
                    };
                    if pressed {
                        let down = KeyEvent {
                            type_: KeyEventType::from(
                                sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN,
                            ),
                            modifiers,
                            windows_key_code: vk,
                            character: units[0],
                            unmodified_character: units[0],
                            ..Default::default()
                        };
                        host.send_key_event(Some(&down));
                        for &u in units {
                            let chr = KeyEvent {
                                type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
                                modifiers,
                                windows_key_code: if cfg!(windows) { i32::from(u) } else { vk },
                                character: u,
                                unmodified_character: u,
                                ..Default::default()
                            };
                            host.send_key_event(Some(&chr));
                        }
                        let up = KeyEvent {
                            type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_KEYUP),
                            modifiers,
                            windows_key_code: vk,
                            character: units[0],
                            unmodified_character: units[0],
                            ..Default::default()
                        };
                        host.send_key_event(Some(&up));
                    }
                }
                return;
            }
            let (vk, ch_opt) = match dom_code.as_str() {
                "Enter" => (0x0D, Some('\r' as u16)),
                "Backspace" => (0x08, None),
                "Delete" => (0x2E, None),
                "Tab" => (0x09, None),
                "Escape" => (0x1B, None),
                "ArrowLeft" => (0x25, None),
                "ArrowUp" => (0x26, None),
                "ArrowRight" => (0x27, None),
                "ArrowDown" => (0x28, None),
                _ => return,
            };
            let down = KeyEvent {
                type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN),
                modifiers,
                windows_key_code: vk,
                character: ch_opt.unwrap_or(0),
                unmodified_character: ch_opt.unwrap_or(0),
                ..Default::default()
            };
            host.send_key_event(Some(&down));
            if let Some(ch_u16) = ch_opt {
                let chr = KeyEvent {
                    type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
                    modifiers,
                    windows_key_code: vk,
                    character: ch_u16,
                    unmodified_character: ch_u16,
                    ..Default::default()
                };
                host.send_key_event(Some(&chr));
            }
            let up = KeyEvent {
                type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_KEYUP),
                modifiers,
                windows_key_code: vk,
                character: ch_opt.unwrap_or(0),
                unmodified_character: ch_opt.unwrap_or(0),
                ..Default::default()
            };
            host.send_key_event(Some(&up));
        }
        InputForwardEvent::ImePreedit { text, .. } => {
            if text.is_empty() {
                host.ime_cancel_composition();
            } else {
                let end = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
                let sel = Range { from: end, to: end };
                host.ime_set_composition(
                    Some(&CefString::from(text.as_str())),
                    None,
                    Some(&INVALID_CEF_RANGE),
                    Some(&sel),
                );
            }
        }
        InputForwardEvent::ImeCommit { text } => {
            host.ime_commit_text(
                Some(&CefString::from(text.as_str())),
                Some(&INVALID_CEF_RANGE),
                0,
            );
        }
        InputForwardEvent::ImeCancel => {
            host.ime_cancel_composition();
        }
        InputForwardEvent::Focus { focused } => {
            host.set_focus(i32::from(focused));
        }
    }
}

#[cfg(unix)]
fn start_ipc_listener(
    socket_path: &std::path::Path,
    cmd_tx: mpsc::Sender<BrowserCommand>,
    clients: Arc<Mutex<Vec<mpsc::Sender<Vec<u8>>>>>,
) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    if let Some(parent) = socket_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path).expect("bind CEF IPC UnixListener");
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));

    std::thread::Builder::new()
        .name("pigcode-cef-ipc-accept".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { break };
                let Ok(mut write_stream) = stream.try_clone() else {
                    continue;
                };
                let (ev_tx, ev_rx) = mpsc::channel::<Vec<u8>>();

                // Send EngineReady immediately to the new client.
                if let Ok(ready) = encode_ipc_frame(&BrowserEvent::EngineReady {
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    cef_runtime_linked: true,
                    zero_port_cdp: true,
                }) {
                    let _ = ev_tx.send(ready);
                }

                clients
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(ev_tx);

                // Per-client writer thread
                std::thread::spawn(move || {
                    while let Ok(bytes) = ev_rx.recv() {
                        if write_stream.write_all(&bytes).is_err() || write_stream.flush().is_err()
                        {
                            break;
                        }
                    }
                });

                // Per-client reader thread
                let cmd_tx_c = cmd_tx.clone();
                std::thread::spawn(move || {
                    let mut read_stream = stream;
                    let mut header = [0u8; 4];
                    loop {
                        if read_stream.read_exact(&mut header).is_err() {
                            break;
                        }
                        let len = u32::from_be_bytes(header) as usize;
                        if len > MAX_IPC_FRAME_BYTES {
                            break;
                        }
                        let mut frame = vec![0u8; 4 + len];
                        frame[..4].copy_from_slice(&header);
                        if read_stream.read_exact(&mut frame[4..]).is_err() {
                            break;
                        }
                        match decode_ipc_frame::<BrowserCommand>(&frame, MAX_IPC_FRAME_BYTES) {
                            Ok(Some((cmd, _))) => {
                                let is_shut = matches!(cmd, BrowserCommand::Shutdown);
                                if cmd_tx_c.send(cmd).is_err() || is_shut {
                                    break;
                                }
                            }
                            Ok(None) => {}
                            Err(err) => {
                                eprintln!("[pigcode-cef-engine] IPC decode error: {err}");
                            }
                        }
                    }
                });
            }
        })
        .expect("spawn IPC accept thread");
}

#[cfg(windows)]
fn start_ipc_listener(
    socket_path: &std::path::Path,
    cmd_tx: mpsc::Sender<BrowserCommand>,
    clients: Arc<Mutex<Vec<mpsc::Sender<Vec<u8>>>>>,
) {
    use pigcode_browser_engine::windows_pipe_name;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ServerOptions;

    let pipe_name = windows_pipe_name(socket_path);
    std::thread::Builder::new()
        .name("pigcode-cef-pipe-accept".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async move {
                let mut first = true;
                loop {
                    let mut opts = ServerOptions::new();
                    if first {
                        opts.first_pipe_instance(true);
                        first = false;
                    }
                    let Ok(server) = opts.create(&pipe_name) else {
                        break;
                    };
                    if server.connect().await.is_err() {
                        continue;
                    }
                    let (mut reader, mut writer) = tokio::io::split(server);
                    let (ev_tx, ev_rx) = mpsc::channel::<Vec<u8>>();
                    if let Ok(ready) = encode_ipc_frame(&BrowserEvent::EngineReady {
                        version: env!("CARGO_PKG_VERSION").to_owned(),
                        cef_runtime_linked: true,
                        zero_port_cdp: true,
                    }) {
                        let _ = ev_tx.send(ready);
                    }
                    clients
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(ev_tx);

                    tokio::spawn(async move {
                        while let Ok(bytes) = ev_rx.recv() {
                            if writer.write_all(&bytes).await.is_err()
                                || writer.flush().await.is_err()
                            {
                                break;
                            }
                        }
                    });

                    let cmd_tx_c = cmd_tx.clone();
                    tokio::spawn(async move {
                        let mut header = [0u8; 4];
                        loop {
                            if reader.read_exact(&mut header).await.is_err() {
                                break;
                            }
                            let len = u32::from_be_bytes(header) as usize;
                            if len > MAX_IPC_FRAME_BYTES {
                                break;
                            }
                            let mut frame = vec![0u8; 4 + len];
                            frame[..4].copy_from_slice(&header);
                            if reader.read_exact(&mut frame[4..]).await.is_err() {
                                break;
                            }
                            match decode_ipc_frame::<BrowserCommand>(&frame, MAX_IPC_FRAME_BYTES) {
                                Ok(Some((cmd, _))) => {
                                    let is_shut = matches!(cmd, BrowserCommand::Shutdown);
                                    if cmd_tx_c.send(cmd).is_err() || is_shut {
                                        break;
                                    }
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    eprintln!("[pigcode-cef-engine] IPC decode error: {err}");
                                }
                            }
                        }
                    });
                }
            });
        })
        .expect("spawn Windows Named Pipe accept thread");
}
