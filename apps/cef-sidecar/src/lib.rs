//! Real Chromium Embedded Framework (CEF 156, `proprietary_codecs=false`) OSR Sidecar binary
//! for Pigcode.
//!
//! Speaks Pigcode's `pigcode-browser-engine` framed IPC protocol (`BrowserCommand` / `BrowserEvent`)
//! over an owner-only Unix Domain Socket (or Windows Named Pipe), serving both `pigcode-desktop`
//! (Rune `Pixels::update_rects` viewport) and `pigcode-host` (`builtin:browser-use` zero-port CDP).

mod dialogs;
mod handlers;
#[cfg(target_os = "macos")]
mod mac_app;

use std::collections::HashMap;
use std::ffi::c_void;
#[cfg(unix)]
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use cef::{
    Browser, BrowserHost, BrowserSettings, CefString, ImplBrowser, ImplBrowserHost, ImplFrame,
    KeyEvent, KeyEventType, MouseButtonType, MouseEvent, PaintElementType, Range, Registration,
    RequestContext, RequestContextSettings, Settings, WindowInfo, sys,
};
use clap::Parser;
use pigcode_browser_engine::ipc::{decode_ipc_frame, encode_ipc_frame};
use pigcode_browser_engine::{
    BrowserCommand, BrowserEvent, BrowserProfileKind, DiagnosticsBuffer, InputForwardEvent,
    MAX_IPC_FRAME_BYTES, TabControlState, TabState, frame_buffer_dir, prepare_sidecar_runtime_dir,
    resolve_profile_cache_dir,
};

use crate::handlers::{
    EventSink, FIRST_DIAGNOSTIC_CDP_ID, PigcodeBrowserProcessHandler, PigcodeCdpObserver,
    PigcodeCefApp, PigcodeContextMenuHandler, PigcodeDisplayHandler, PigcodeDownloadHandler,
    PigcodeFileDialogHandler, PigcodeLifeSpanHandler, PigcodeLoadHandler, PigcodePermissionHandler,
    PigcodeRenderHandler, PigcodeTabClient, RequestContextReady, TabHandlers, TabShared,
};

#[cfg(unix)]
static SHUTDOWN_SIGNALED: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_termination_signal(_sig: std::os::raw::c_int) {
    SHUTDOWN_SIGNALED.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_unix_signal_handlers() {
    unsafe extern "C" {
        fn signal(
            sig: std::os::raw::c_int,
            handler: extern "C" fn(std::os::raw::c_int),
        ) -> usize;
    }
    const SIGINT: std::os::raw::c_int = 2;
    const SIGTERM: std::os::raw::c_int = 15;
    // SAFETY: `handle_termination_signal` only performs an async-signal-safe atomic store.
    unsafe {
        let _ = signal(SIGINT, handle_termination_signal);
        let _ = signal(SIGTERM, handle_termination_signal);
    }
}

#[cfg(unix)]
fn current_parent_pid() -> u32 {
    unsafe extern "C" {
        fn getppid() -> u32;
    }
    // SAFETY: `getppid` is a standard POSIX syscall with no preconditions.
    unsafe { getppid() }
}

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
    // Dropped before `host`/`browser` to avoid CEF DevTools observer teardown races (`cef#4353`).
    _cdp_registration: Option<Registration>,
    dialog: dialogs::DialogSlot,
    agent_guard: pigcode_browser_engine::ipc::AgentTabGuard,
    browser: Browser,
    host: BrowserHost,
    shared: Arc<Mutex<TabShared>>,
    diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
    awake: Arc<AtomicBool>,
    profile: BrowserProfileKind,
    control_state: TabControlState,
}

fn close_managed_tab(mut tab: ManagedTab) {
    tab._cdp_registration = None;
    tab.dialog.reset();
    tab.host.close_browser(1);
}

struct TabRequest {
    agent_guard: pigcode_browser_engine::ipc::AgentTabGuard,
    tab_id: String,
    url: String,
    profile: BrowserProfileKind,
    width: u32,
    height: u32,
    scale_factor: f32,
    visible: bool,
}

struct PendingTab {
    request: TabRequest,
    context: RequestContext,
    ready: Arc<AtomicBool>,
    deadline: Instant,
}

const TAB_CONTEXT_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CLIENT_EVENT_QUEUE: usize = 512;

#[cfg(unix)]
type EventSender = mpsc::SyncSender<Vec<u8>>;
#[cfg(windows)]
type EventSender = tokio::sync::mpsc::Sender<Vec<u8>>;
type Clients = Arc<Mutex<Vec<EventSender>>>;

struct ActiveClientGuard(Arc<AtomicUsize>);

impl ActiveClientGuard {
    fn enter(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}

impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        let mut current = self.0.load(Ordering::Acquire);
        while current > 0 {
            match self.0.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }
}

fn print_metadata(cli: &Cli) -> bool {
    if cli.print_cef_dir {
        println!("{}", option_env!("PIGCODE_CEF_DIR").unwrap_or(""));
        return true;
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
        return true;
    }
    false
}

pub fn main_cli() -> ExitCode {
    let cli = Cli::parse();
    if print_metadata(&cli) {
        return ExitCode::SUCCESS;
    }
    #[cfg(windows)]
    {
        eprintln!(
            "Run the installed Windows CEF bootstrap. Use scripts/install-windows.ps1 to package it."
        );
        ExitCode::FAILURE
    }
    #[cfg(unix)]
    {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.into_os_string().into_string().ok())
            .unwrap_or_else(|| "pigcode-cef-engine".to_owned());
        let exe = std::ffi::CString::new(exe).expect("CString exe");
        let argv = [exe.as_ptr()];
        let main_args = cef::MainArgs {
            argc: 1,
            argv: argv.as_ptr() as *mut *mut _,
        };
        run_browser(cli, &main_args, std::ptr::null_mut());
        ExitCode::SUCCESS
    }
}

/// Entry point of the client DLL loaded by the CEF Windows bootstrap.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "C" fn RunWinMain(
    instance: sys::HINSTANCE,
    _command_line: *mut u16,
    _show: i32,
    sandbox_info: *mut c_void,
    _version_info: *mut c_void,
) -> i32 {
    if sandbox_info.is_null() {
        eprintln!("The CEF Windows bootstrap did not provide sandbox information.");
        return 1;
    }
    let main_args = cef::MainArgs { instance };
    let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);
    let exit_code = cef::execute_process(Some(&main_args), None, sandbox_info.cast());
    if exit_code >= 0 {
        return exit_code;
    }
    let cli = Cli::parse();
    if !print_metadata(&cli) {
        run_browser(cli, &main_args, sandbox_info);
    }
    0
}

fn run_browser(cli: Cli, main_args: &cef::MainArgs, sandbox_info: *mut c_void) {
    #[cfg(unix)]
    install_unix_signal_handlers();
    #[cfg(unix)]
    let initial_ppid = current_parent_pid();

    let socket_path = cli
        .socket
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-browser-engine.sock"));
    let raw_root_cache_path = cli
        .root_cache_path
        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-cef-cache"));
    std::fs::create_dir_all(&raw_root_cache_path).expect("create CEF root cache dir");
    // CEF M128+ requires an absolute canonical `root_cache_path` (and `cache_path` inside it).
    let root_cache_path =
        std::fs::canonicalize(&raw_root_cache_path).unwrap_or(raw_root_cache_path);
    let default_cache_path = root_cache_path.join("default");
    std::fs::create_dir_all(&default_cache_path).expect("create CEF default cache dir");
    prepare_sidecar_runtime_dir(&socket_path).expect("prepare browser IPC directory");
    let frame_dir = frame_buffer_dir(&socket_path);
    std::fs::create_dir_all(&frame_dir).expect("create browser frame dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&frame_dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod browser frame dir 0700");
    }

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

    #[cfg(unix)]
    let _ = cef::api_hash(sys::CEF_API_VERSION_LAST, 0);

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

    #[cfg(target_os = "macos")]
    let bundle = std::env::current_exe()
        .expect("engine executable")
        .ancestors()
        .nth(3)
        .expect("CEF app bundle")
        .to_owned();
    let settings = Settings {
        #[cfg(target_os = "macos")]
        main_bundle_path: CefString::from(bundle.to_string_lossy().as_ref()),
        #[cfg(target_os = "macos")]
        framework_dir_path: CefString::from(
            bundle
                .join("Contents/Frameworks/Chromium Embedded Framework.framework")
                .to_string_lossy()
                .as_ref(),
        ),
        browser_subprocess_path,
        windowless_rendering_enabled: 1,
        external_message_pump: 1,
        no_sandbox: 0,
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
        Some(main_args),
        Some(&settings),
        Some(&mut app),
        sandbox_info.cast(),
    );
    assert_eq!(init_ok, 1, "cef::initialize failed");

    // Start local multi-client IPC server thread.
    let (cmd_tx, cmd_rx) = mpsc::channel::<BrowserCommand>();
    let clients: Clients = Arc::new(Mutex::new(Vec::new()));
    let active_clients = Arc::new(AtomicUsize::new(0));
    let open_browsers = Arc::new(AtomicUsize::new(0));
    let sink: EventSink = {
        let clients = Arc::clone(&clients);
        Arc::new(move |evt: BrowserEvent| {
            let Ok(encoded) = encode_ipc_frame(&evt) else {
                return;
            };
            let mut guard = clients.lock().unwrap_or_else(|p| p.into_inner());
            #[cfg(unix)]
            guard.retain(|tx| match tx.try_send(encoded.clone()) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => true,
                Err(mpsc::TrySendError::Disconnected(_)) => false,
            });
            #[cfg(windows)]
            guard.retain(|tx| match tx.try_send(encoded.clone()) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
            });
        })
    };

    start_ipc_listener(
        &socket_path,
        cmd_tx,
        Arc::clone(&clients),
        Arc::clone(&active_clients),
    );

    // Main CEF OSR event & message pump loop.
    let mut tabs: HashMap<String, ManagedTab> = HashMap::new();
    let mut pending_tabs: HashMap<String, PendingTab> = HashMap::new();
    let mut last_pump = Instant::now();
    let mut pump_at: Option<Instant> = Some(Instant::now());
    #[cfg(unix)]
    let mut orphan_since: Option<Instant> = None;
    let mut running = true;

    while running {
        #[cfg(unix)]
        if SHUTDOWN_SIGNALED.load(Ordering::Acquire) {
            break;
        }
        #[cfg(unix)]
        if initial_ppid > 1 {
            if current_parent_pid() != initial_ppid && active_clients.load(Ordering::Acquire) == 0 {
                let since = *orphan_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs(2) {
                    break;
                }
            } else {
                orphan_since = None;
            }
        }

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
                        &mut pending_tabs,
                        &root_cache_path,
                        &frame_dir,
                        &sink,
                        &active_clients,
                        &open_browsers,
                    );
                    pump_at = Some(Instant::now());
                }
            }
        }
        if !running {
            break;
        }

        let now = Instant::now();
        for (_, pending) in pending_tabs
            .extract_if(|_, tab| tab.ready.load(Ordering::Acquire) || now >= tab.deadline)
        {
            if pending.ready.load(Ordering::Acquire) {
                create_tab(
                    pending.request,
                    pending.context,
                    &mut tabs,
                    &root_cache_path,
                    &frame_dir,
                    &sink,
                    &active_clients,
                    &open_browsers,
                );
            } else {
                sink(BrowserEvent::Error {
                    tab_id: Some(pending.request.tab_id),
                    message: "CEF request context initialization timed out".to_owned(),
                });
            }
        }
        let has_awake =
            !pending_tabs.is_empty() || tabs.values().any(|t| t.awake.load(Ordering::Acquire));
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

    pending_tabs.clear();
    for (_, tab) in tabs.drain() {
        close_managed_tab(tab);
    }
    let close_deadline = Instant::now() + Duration::from_secs(2);
    while open_browsers.load(Ordering::Acquire) > 0 && Instant::now() < close_deadline {
        cef::do_message_loop_work();
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..10 {
        cef::do_message_loop_work();
        std::thread::sleep(Duration::from_millis(5));
    }
    cef::shutdown();

    #[cfg(unix)]
    {
        let _ = std::fs::remove_file(&socket_path);
    }
}

#[allow(clippy::too_many_arguments)]
fn create_tab(
    request: TabRequest,
    mut context: RequestContext,
    tabs: &mut HashMap<String, ManagedTab>,
    root_cache_path: &std::path::Path,
    frame_dir: &std::path::Path,
    sink: &EventSink,
    active_clients: &Arc<AtomicUsize>,
    open_browsers: &Arc<AtomicUsize>,
) {
    let TabRequest {
        agent_guard,
        tab_id,
        url,
        profile,
        width,
        height,
        scale_factor,
        visible,
    } = request;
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
    let diagnostics = Arc::new(Mutex::new(DiagnosticsBuffer::new(128)));
    let display = PigcodeDisplayHandler::new(
        Arc::clone(&shared),
        Arc::clone(&diagnostics),
        Arc::clone(sink),
    );
    let load = PigcodeLoadHandler::new(
        Arc::clone(&shared),
        Arc::clone(&diagnostics),
        Arc::clone(sink),
    );
    let permission_profile_dir = root_cache_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| root_cache_path.to_path_buf());
    let life_span = PigcodeLifeSpanHandler::new(
        Arc::clone(&shared),
        permission_profile_dir.clone(),
        Arc::clone(open_browsers),
    );
    let context_menu = PigcodeContextMenuHandler::new();
    let dialog = dialogs::DialogSlot::new(
        tab_id.clone(),
        Arc::clone(sink),
        Arc::clone(active_clients),
    );
    let file_dialog = PigcodeFileDialogHandler::new();
    let download = PigcodeDownloadHandler::new(
        tab_id.clone(),
        frame_dir.join("downloads").join(&safe_id),
        Arc::clone(sink),
    );
    let permission = PigcodePermissionHandler::new(permission_profile_dir);
    let mut client = PigcodeTabClient::new(TabHandlers {
        render,
        display,
        load,
        life_span,
        context_menu,
        dialog: dialogs::DialogHandler::new(dialog.clone()),
        file_dialog,
        download,
        permission,
    });

    let mut win_info = WindowInfo::default().set_as_windowless(Default::default());
    win_info.shared_texture_enabled = 0; // Software OnPaint -> Pixels::update_rects (works on all GPUs)
    win_info.external_begin_frame_enabled = 0;

    let browser_settings = BrowserSettings {
        windowless_frame_rate: 60,
        background_color: 0xFFFF_FFFF,
        ..Default::default()
    };

    let Some(browser) = cef::browser_host_create_browser_sync(
        Some(&win_info),
        Some(&mut client),
        Some(&CefString::from(url.as_str())),
        Some(&browser_settings),
        None,
        Some(&mut context),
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
    let mut observer =
        PigcodeCdpObserver::new(tab_id.clone(), Arc::clone(&diagnostics), Arc::clone(sink));
    let cdp_reg = host.add_dev_tools_message_observer(Some(&mut observer));
    // Enable live JS exception, browser log & HTTP 4xx/5xx diagnostics via zero-port CDP.
    for (cid, method) in [
        (FIRST_DIAGNOSTIC_CDP_ID, "Runtime.enable"),
        (FIRST_DIAGNOSTIC_CDP_ID + 1, "Network.enable"),
        (FIRST_DIAGNOSTIC_CDP_ID + 2, "Log.enable"),
    ] {
        host.execute_dev_tools_method(cid, Some(&CefString::from(method)), None);
    }

    tabs.insert(
        tab_id,
        ManagedTab {
            _cdp_registration: cdp_reg,
            dialog,
            agent_guard,
            browser,
            host,
            shared: Arc::clone(&shared),
            diagnostics,
            awake,
            profile,
            control_state: TabControlState::Idle,
        },
    );
    shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .emit_nav(sink);
}

#[allow(clippy::too_many_arguments)]
fn handle_command(
    cmd: BrowserCommand,
    tabs: &mut HashMap<String, ManagedTab>,
    pending_tabs: &mut HashMap<String, PendingTab>,
    root_cache_path: &std::path::Path,
    frame_dir: &std::path::Path,
    sink: &EventSink,
    active_clients: &Arc<AtomicUsize>,
    open_browsers: &Arc<AtomicUsize>,
) {
    use pigcode_browser_engine::ipc::AgentControlOp;
    let cmd = match cmd {
        BrowserCommand::AgentControl {
            tab_id,
            thread_id,
            run_id,
            ticket,
            request_id,
            op,
        } => {
            let result = tabs.get_mut(&tab_id).ok_or("标签页已关闭").and_then(|tab| {
                tab.agent_guard.transition(
                    &mut tab.control_state,
                    op,
                    &thread_id,
                    &run_id,
                    &ticket,
                )?;
                sink(BrowserEvent::ControlStateChanged {
                    tab_id: tab_id.clone(),
                    state: tab.control_state.clone(),
                });
                Ok(())
            });
            sink(BrowserEvent::AgentControlResult {
                request_id: request_id.clone(),
                error: result.err().map(str::to_owned),
            });
            if result.is_err() {
                return;
            }
            if op == AgentControlOp::Begin
                && let Some(tab) = tabs.get(&tab_id)
            {
                tab.dialog.replay();
            }
            match op {
                AgentControlOp::Close => BrowserCommand::CloseTab { tab_id },
                AgentControlOp::Diagnostics => BrowserCommand::DrainDiagnostics {
                    tab_id,
                    request_id: Some(request_id),
                },
                _ => return,
            }
        }
        BrowserCommand::AgentCdpCall {
            tab_id,
            ticket,
            call_id,
            method,
            params,
        } => {
            if !tabs
                .get(&tab_id)
                .is_some_and(|t| t.agent_guard.permits(&ticket, &t.control_state))
            {
                sink(BrowserEvent::CdpResult {
                    tab_id,
                    call_id,
                    ok: false,
                    result: serde_json::json!({"message":"人工接管期间已停止 Agent 浏览器动作"}),
                });
                return;
            }
            BrowserCommand::CdpCall {
                tab_id,
                call_id,
                method,
                params,
            }
        }
        other => other,
    };
    match cmd {
        BrowserCommand::CreateTab {
            owner_thread,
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
            let mut agent_guard = pigcode_browser_engine::ipc::AgentTabGuard::default();
            if let Some(owner) = &owner_thread {
                let guard = if let Some(tab) = tabs.get_mut(&tab_id) {
                    &mut tab.agent_guard
                } else if let Some(tab) = pending_tabs.get_mut(&tab_id) {
                    &mut tab.request.agent_guard
                } else {
                    &mut agent_guard
                };
                if let Err(error) = guard.claim(owner) {
                    sink(BrowserEvent::Error {
                        tab_id: Some(tab_id),
                        message: error.to_owned(),
                    });
                    return;
                }
            }
            if preserve_if_exists && let Some(pending) = pending_tabs.get_mut(&tab_id) {
                pending.request.width = width;
                pending.request.height = height;
                pending.request.scale_factor = scale_factor;
                pending.request.visible = visible;
                return;
            }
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
            pending_tabs.remove(&tab_id);
            if let Some(old) = tabs.remove(&tab_id) {
                close_managed_tab(old);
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
            let request = TabRequest {
                agent_guard,
                tab_id: tab_id.clone(),
                url,
                profile,
                width,
                height,
                scale_factor,
                visible,
            };
            let context = match (&request.profile, cache_dir) {
                (BrowserProfileKind::UserShared, _) => cef::request_context_get_global_context(),
                (_, None) => cef::request_context_create_context(
                    Some(&RequestContextSettings::default()),
                    None,
                ),
                (_, Some(dir)) => {
                    if let Err(err) = std::fs::create_dir_all(&dir) {
                        sink(BrowserEvent::Error {
                            tab_id: Some(tab_id),
                            message: format!("CEF profile cache could not be created: {err}"),
                        });
                        return;
                    }
                    let settings = RequestContextSettings {
                        cache_path: CefString::from(dir.to_string_lossy().as_ref()),
                        persist_session_cookies: 1,
                        ..Default::default()
                    };
                    let ready = Arc::new(AtomicBool::new(false));
                    let mut handler = RequestContextReady::new(Arc::clone(&ready));
                    // Persistent contexts finish initialization on the CEF UI loop.
                    // Keep the tab pending so other tabs can continue to run.
                    if let Some(context) =
                        cef::request_context_create_context(Some(&settings), Some(&mut handler))
                    {
                        pending_tabs.insert(
                            tab_id,
                            PendingTab {
                                request,
                                context,
                                ready,
                                deadline: Instant::now() + TAB_CONTEXT_TIMEOUT,
                            },
                        );
                        return;
                    }
                    None
                }
            };
            if let Some(context) = context {
                create_tab(
                    request,
                    context,
                    tabs,
                    root_cache_path,
                    frame_dir,
                    sink,
                    active_clients,
                    open_browsers,
                );
            } else {
                sink(BrowserEvent::Error {
                    tab_id: Some(tab_id),
                    message: "CEF request context could not be created".to_owned(),
                });
            }
        }
        BrowserCommand::CloseTab { tab_id } => {
            if pending_tabs.remove(&tab_id).is_some() {
                sink(BrowserEvent::Error {
                    tab_id: Some(tab_id.clone()),
                    message: "CEF tab creation cancelled".to_owned(),
                });
            }
            if let Some(tab) = tabs.remove(&tab_id) {
                close_managed_tab(tab);
                let list: Vec<TabState> = tabs
                    .values()
                    .map(|t| {
                        let s = t.shared.lock().unwrap_or_else(|p| p.into_inner());
                        TabState {
                            owner_thread: t.agent_guard.owner(),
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
            } else if let Some(pending) = pending_tabs.get_mut(&tab_id) {
                pending.request.width = width;
                pending.request.height = height;
                pending.request.scale_factor = scale_factor;
            }
        }
        BrowserCommand::SetVisibility { tab_id, visible } => {
            if let Some(tab) = tabs.get(&tab_id) {
                tab.awake.store(visible, Ordering::Release);
                tab.host.was_hidden(i32::from(!visible));
                if visible {
                    tab.host.invalidate(PaintElementType::default());
                }
            } else if let Some(pending) = pending_tabs.get_mut(&tab_id) {
                pending.request.visible = visible;
            }
        }
        BrowserCommand::Navigate { tab_id, url } => {
            if let Some(tab) = tabs.get(&tab_id)
                && let Some(frame) = tab.browser.main_frame()
            {
                frame.load_url(Some(&CefString::from(url.as_str())));
            } else if let Some(pending) = pending_tabs.get_mut(&tab_id) {
                pending.request.url = url;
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
        BrowserCommand::ReturnToAgent { tab_id } => {
            if let Some(tab) = tabs.get_mut(&tab_id) {
                if let Some(question_ticket) = tab.agent_guard.pending_question(&tab.control_state)
                {
                    sink(BrowserEvent::WorkbenchReturned {
                        tab_id,
                        question_ticket: question_ticket.to_owned(),
                    });
                    return;
                }
                if !matches!(
                    tab.control_state,
                    TabControlState::AwaitingHumanTakeover { .. }
                        | TabControlState::HumanTakenOver { .. }
                ) {
                    return;
                }
                tab.agent_guard.user_changed_control();
                tab.control_state = TabControlState::Idle;
                sink(BrowserEvent::ControlStateChanged {
                    tab_id,
                    state: TabControlState::Idle,
                });
            }
        }
        BrowserCommand::SetControlState { tab_id, state } => {
            if let Some(tab) = tabs.get_mut(&tab_id) {
                if matches!(
                    tab.control_state,
                    TabControlState::HumanTakenOver { .. }
                        | TabControlState::AwaitingHumanTakeover { .. }
                ) && !matches!(
                    state,
                    TabControlState::HumanTakenOver { .. }
                        | TabControlState::AwaitingHumanTakeover { .. }
                ) {
                    return;
                }
                tab.agent_guard.user_changed_control();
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
                if matches!(
                    tab.control_state,
                    TabControlState::HumanTakenOver { .. }
                        | TabControlState::AwaitingHumanTakeover { .. }
                ) {
                    sink(BrowserEvent::CdpResult {
                        tab_id,
                        call_id,
                        ok: false,
                        result: serde_json::json!({"message":"标签页正在人工接管"}),
                    });
                    return;
                }
                if method == "Page.enable" {
                    tab.dialog.replay();
                }
                if method == "Page.handleJavaScriptDialog" {
                    let result =
                        params["accept"]
                            .as_bool()
                            .ok_or("缺少对话框决定")
                            .and_then(|accept| {
                                tab.dialog.reply(
                                    params["pigcodeDialogId"].as_u64(),
                                    accept,
                                    params["promptText"].as_str(),
                                )
                            });
                    sink(BrowserEvent::CdpResult {
                        tab_id,
                        call_id,
                        ok: result.is_ok(),
                        result: result.map_or_else(
                            |m| serde_json::json!({"message":m}),
                            |()| serde_json::json!({}),
                        ),
                    });
                    return;
                }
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
        BrowserCommand::ReplyToDialog {
            tab_id,
            dialog_id,
            accept,
            prompt_text,
        } => {
            if let Some(tab) = tabs.get(&tab_id)
                && let Err(msg) = tab
                    .dialog
                    .reply(Some(dialog_id), accept, prompt_text.as_deref())
            {
                sink(BrowserEvent::Error {
                    tab_id: Some(tab_id),
                    message: msg.into(),
                });
            }
        }
        BrowserCommand::ListTabs => {
            for tab in tabs.values() {
                tab.dialog.replay();
            }
            let list: Vec<TabState> = tabs
                .values()
                .map(|t| {
                    let s = t.shared.lock().unwrap_or_else(|p| p.into_inner());
                    TabState {
                        owner_thread: t.agent_guard.owner(),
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
        BrowserCommand::DrainDiagnostics { tab_id, request_id } => {
            let delta = tabs
                .get(&tab_id)
                .map(|t| {
                    let mut buf = t.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
                    buf.drain_delta()
                })
                .unwrap_or_default();
            sink(BrowserEvent::DiagnosticsUpdated {
                tab_id,
                delta,
                request_id,
            });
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
        BrowserCommand::AgentControl { .. }
        | BrowserCommand::AgentCdpCall { .. }
        | BrowserCommand::Shutdown => {}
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
            if pressed {
                host.set_focus(1);
                host.send_mouse_move_event(Some(&ev), 0);
            }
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
            if !pressed {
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
                "Home" => (0x24, None),
                "End" => (0x23, None),
                "PageUp" => (0x21, None),
                "PageDown" => (0x22, None),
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
    clients: Clients,
    active_clients: Arc<AtomicUsize>,
) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    if socket_path.exists() {
        let _ = std::fs::remove_file(socket_path);
    }
    let listener = UnixListener::bind(socket_path).expect("bind CEF IPC UnixListener");
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .expect("chmod CEF IPC socket 0600");

    std::thread::Builder::new()
        .name("pigcode-cef-ipc-accept".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { break };
                let Ok(mut write_stream) = stream.try_clone() else {
                    continue;
                };
                let (ev_tx, ev_rx) = mpsc::sync_channel::<Vec<u8>>(MAX_CLIENT_EVENT_QUEUE);

                // Send EngineReady immediately to the new client.
                if let Ok(ready) = encode_ipc_frame(&BrowserEvent::EngineReady {
                    run_scoped_control: true,
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                    cef_runtime_linked: true,
                    zero_port_cdp: true,
                }) {
                    let _ = ev_tx.try_send(ready);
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
                let client_guard = ActiveClientGuard::enter(Arc::clone(&active_clients));
                std::thread::spawn(move || {
                    let _guard = client_guard;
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
    clients: Clients,
    active_clients: Arc<AtomicUsize>,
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
                    let (ev_tx, mut ev_rx) =
                        tokio::sync::mpsc::channel::<Vec<u8>>(MAX_CLIENT_EVENT_QUEUE);
                    if let Ok(ready) = encode_ipc_frame(&BrowserEvent::EngineReady {
                        run_scoped_control: true,
                        version: env!("CARGO_PKG_VERSION").to_owned(),
                        cef_runtime_linked: true,
                        zero_port_cdp: true,
                    }) {
                        let _ = ev_tx.try_send(ready);
                    }
                    clients
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(ev_tx);

                    tokio::spawn(async move {
                        while let Some(bytes) = ev_rx.recv().await {
                            if writer.write_all(&bytes).await.is_err()
                                || writer.flush().await.is_err()
                            {
                                break;
                            }
                        }
                    });

                    let cmd_tx_c = cmd_tx.clone();
                    let client_guard = ActiveClientGuard::enter(Arc::clone(&active_clients));
                    tokio::spawn(async move {
                        let _guard = client_guard;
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
