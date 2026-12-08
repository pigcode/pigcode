//! Live out-of-process `pigcode-browser-engine` Sidecar IPC server.
//!
//! Serves concurrent Desktop (`pigcode-desktop` Rune OSR viewport) and Host (`builtin:browser-use`
//! MCP zero-port CDP) clients over a single owner-only local IPC socket.
//!
//! When built without `--features cef-runtime` (or when no local CEF bundle is installed), runs
//! the built-in pure-Rust HTTP + DOM-lite + software RGBA8 OSR rasterizer so full Sidecar IPC,
//! `Pixels::update_rects`, CJK IME cursor anchoring, `PET_POPUP` overlays, zero-port CDP,
//! Console/Network diagnostics, and `BrowserRunner` batch flows work deterministically end-to-end.

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify, broadcast};
use tokio::time::timeout;
use tracing::{debug, info, warn};

use crate::cdp::{CdpEvent, DiagnosticsBuffer};
use crate::cef_runtime::CefOsrConfig;
use crate::ipc::{
    BrowserCommand, BrowserEvent, FrameDelivery, ImeCursorRect, InputForwardEvent,
    PopupOverlayFrame,
};
use crate::profile::{
    BrowserProfileKind, SiteAccessDecision, SitePolicy, TabControlState, TabState,
    resolve_profile_cache_dir,
};
use crate::transport::{
    constant_time_eq, frame_buffer_dir, prepare_sidecar_runtime_dir, read_ipc_frame,
    remove_ipc_auth_token, write_ipc_auth_token, write_ipc_frame, write_shm_frame,
};

#[derive(Debug, Clone)]
struct ParsedDomControl {
    backend_node_id: i64,
    role: String,
    name: String,
    value: String,
    is_password: bool,
    href: Option<String>,
    /// Logical viewport rectangle `[x, y, w, h]`.
    rect: [i32; 4],
}

#[derive(Debug)]
struct TabRuntime {
    state: TabState,
    width: u32,
    height: u32,
    scale_factor: f32,
    frame_id: u64,
    document_id: u64,
    scroll_y: f32,
    history: Vec<String>,
    history_index: usize,
    focused_node_id: Option<i64>,
    ime_preedit: Option<String>,
    popup_visible: bool,
    popup_rect: [i32; 4],
    controls: Vec<ParsedDomControl>,
    status_line: String,
    http_status: Option<u16>,
    last_rgba: Vec<u8>,
    diagnostics: DiagnosticsBuffer,
    shm_key: String,
    popup_shm_key: String,
}

impl TabRuntime {
    fn new(
        tab_id: String,
        url: String,
        profile: BrowserProfileKind,
        width: u32,
        height: u32,
        scale_factor: f32,
        visible: bool,
    ) -> Self {
        let safe_id: String = tab_id
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let w = width.clamp(320, 3840);
        let h = height.clamp(200, 2160);
        Self {
            state: TabState {
                owner_thread: None,
                tab_id: tab_id.clone(),
                url: url.clone(),
                title: url.clone(),
                profile,
                visible,
                control_state: TabControlState::Idle,
                bound_host_id: None,
            },
            width: w,
            height: h,
            scale_factor: scale_factor.clamp(1.0, 3.0),
            frame_id: 0,
            document_id: 0,
            scroll_y: 0.0,
            history: vec![url],
            history_index: 0,
            focused_node_id: None,
            ime_preedit: None,
            popup_visible: false,
            popup_rect: [24, 168, 220, 92],
            controls: default_controls_for_page("Pigcode Browser", "about:blank", None),
            status_line: "已就绪".to_owned(),
            http_status: None,
            last_rgba: Vec::new(),
            diagnostics: DiagnosticsBuffer::new(128),
            shm_key: format!("tab_{safe_id}"),
            popup_shm_key: format!("tab_{safe_id}_popup"),
        }
    }

    fn render_rgba(&mut self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut buf = vec![0u8; w * h * 4];
        let mut canvas = Canvas {
            buf: &mut buf,
            w,
            h,
        };
        // Clean light canvas (#FAFAFA)
        canvas.fill([0, 0, w, h], [250, 250, 250, 255]);

        // Top page header band (#F2F3F5)
        let header_h = 44.min(h);
        canvas.fill([0, 0, w, header_h], [242, 243, 245, 255]);
        canvas.fill([0, header_h.saturating_sub(1), w, 1], [224, 226, 230, 255]);

        // Status indicator dot (green for 2xx/3xx, amber for takeover, blue for Agent)
        let dot_color = match (&self.state.control_state, self.http_status) {
            (TabControlState::AgentControlled { .. }, _) => [37, 99, 235, 255],
            (
                TabControlState::AwaitingHumanTakeover { .. }
                | TabControlState::HumanTakenOver { .. },
                _,
            ) => [217, 119, 6, 255],
            (_, Some(code)) if (200..400).contains(&code) => [22, 163, 74, 255],
            (_, Some(_)) => [220, 38, 38, 255],
            _ => [100, 116, 139, 255],
        };
        canvas.fill([16, 17, 10, 10], dot_color);

        // Subtle URL bar visual track inside rendered viewport
        let bar_w = w.saturating_sub(56).min(520);
        canvas.fill([36, 12, bar_w, 20], [255, 255, 255, 255]);
        canvas.stroke([36, 12, bar_w, 20], [212, 216, 222, 255]);

        // Interactive DOM controls rendered cleanly at their exact `rect` coordinates
        let scroll = self.scroll_y as i32;
        for ctrl in &self.controls {
            let x = ctrl.rect[0].max(0) as usize;
            let y = (ctrl.rect[1] - scroll).max(header_h as i32) as usize;
            let cw = ctrl.rect[2].max(0) as usize;
            let ch = ctrl.rect[3].max(0) as usize;
            if y >= h || x >= w {
                continue;
            }
            let focused = self.focused_node_id == Some(ctrl.backend_node_id);
            let (bg, border) = match ctrl.role.as_str() {
                "button" => {
                    if focused {
                        ([24, 24, 27, 255], [24, 24, 27, 255])
                    } else {
                        ([39, 39, 42, 255], [24, 24, 27, 255])
                    }
                }
                "textbox" => {
                    if focused {
                        ([255, 255, 255, 255], [37, 99, 235, 255])
                    } else {
                        ([255, 255, 255, 255], [203, 213, 225, 255])
                    }
                }
                "combobox" => ([248, 250, 252, 255], [148, 163, 184, 255]),
                _ => ([241, 245, 249, 255], [203, 213, 225, 255]),
            };
            canvas.fill([x, y, cw, ch], bg);
            canvas.stroke([x, y, cw, ch], border);

            // Render crisp synthetic text bar representation inside control
            let text_len = if ctrl.role == "textbox" && !ctrl.value.is_empty() {
                ctrl.value.chars().count()
            } else {
                ctrl.name.chars().count()
            };
            let bar_len = (text_len * 7).min(cw.saturating_sub(24)).max(18);
            let fg = if ctrl.role == "button" {
                [244, 244, 245, 255]
            } else {
                [51, 65, 85, 255]
            };
            canvas.fill([x + 10, y + (ch / 2).saturating_sub(2), bar_len, 4], fg);

            // Caret indicator on focused input
            if focused && ctrl.role == "textbox" {
                let caret_x = (x + 12 + bar_len).min(x + cw.saturating_sub(4));
                canvas.fill(
                    [caret_x, y + 6, 2, ch.saturating_sub(12)],
                    [37, 99, 235, 255],
                );
            }
        }

        // Subtle IME preedit highlight indicator if active
        if self.ime_preedit.as_deref().is_some_and(|s| !s.is_empty()) {
            let py = header_h + 12;
            canvas.fill([24, py, 140, 6], [37, 99, 235, 255]);
        }

        // Scrollbar track on right edge
        if w > 12 && h > header_h + 24 {
            let track_h = h - header_h - 16;
            let thumb_y = header_h
                + 8
                + ((self.scroll_y.clamp(0.0, 400.0) / 400.0) * (track_h.saturating_sub(48) as f32))
                    as usize;
            canvas.fill([w - 6, thumb_y, 3, 40.min(track_h)], [203, 213, 225, 255]);
        }

        self.last_rgba = buf.clone();
        buf
    }

    fn render_popup_rgba(&self) -> Vec<u8> {
        let w = self.popup_rect[2].max(16) as usize;
        let h = self.popup_rect[3].max(16) as usize;
        let mut buf = vec![0u8; w * h * 4];
        let mut canvas = Canvas {
            buf: &mut buf,
            w,
            h,
        };
        canvas.fill([0, 0, w, h], [255, 255, 255, 255]);
        canvas.stroke([0, 0, w, h], [148, 163, 184, 255]);
        canvas.fill([4, 6, w.saturating_sub(8), 24], [239, 246, 255, 255]);
        canvas.fill([12, 16, (w / 2).max(20), 4], [37, 99, 235, 255]);
        canvas.fill([12, 44, (w / 3).max(20), 4], [71, 85, 105, 255]);
        canvas.fill([12, 70, (w / 2).max(20), 4], [71, 85, 105, 255]);
        buf
    }

    fn encode_screenshot_png_base64(&mut self) -> Result<String, String> {
        if self.last_rgba.len() != (self.width as usize) * (self.height as usize) * 4 {
            drop(self.render_rgba());
        }
        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, self.width, self.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder
                .write_header()
                .map_err(|e| format!("png header error: {e}"))?;
            writer
                .write_image_data(&self.last_rgba)
                .map_err(|e| format!("png encode error: {e}"))?;
        }
        Ok(BASE64_STANDARD.encode(png_bytes))
    }

    fn ax_tree_json(&self) -> Value {
        let mut nodes = vec![json!({
            "nodeId": "root",
            "role": { "value": "RootWebArea" },
            "name": { "value": self.state.title },
            "backendDOMNodeId": 1,
        })];
        for (idx, ctrl) in self.controls.iter().enumerate() {
            let mut props = Vec::new();
            if ctrl.is_password {
                props.push(json!({ "name": "inputType", "value": { "value": "password" } }));
            }
            if self.focused_node_id == Some(ctrl.backend_node_id) {
                props.push(json!({ "name": "focused", "value": { "value": true } }));
            }
            nodes.push(json!({
                "nodeId": format!("n{}", idx + 2),
                "role": { "value": ctrl.role },
                "name": { "value": ctrl.name },
                "value": { "value": ctrl.value },
                "backendDOMNodeId": ctrl.backend_node_id,
                "properties": props,
            }));
        }
        json!({ "nodes": nodes })
    }
}

struct ServerState {
    config: CefOsrConfig,
    frame_dir: PathBuf,
    policy: SitePolicy,
    auth_token: String,
    active_clients: AtomicUsize,
    tabs: Mutex<HashMap<String, TabRuntime>>,
    events_tx: broadcast::Sender<BrowserEvent>,
    shutdown: Notify,
}

/// Running handle for an embedded or standalone [`BrowserEngineServer`].
pub struct BrowserEngineServerHandle {
    socket_path: PathBuf,
    frame_dir: PathBuf,
    state: Arc<ServerState>,
    task: tokio::task::JoinHandle<()>,
}

impl BrowserEngineServerHandle {
    #[must_use]
    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    #[must_use]
    pub fn frame_dir(&self) -> &PathBuf {
        &self.frame_dir
    }

    /// Triggers graceful server shutdown and waits for the accept loop to finish.
    pub async fn shutdown(self) {
        self.state.shutdown.notify_waiters();
        drop(self.task.await);
        remove_ipc_auth_token(&self.socket_path);
        #[cfg(unix)]
        {
            drop(std::fs::remove_file(&self.socket_path));
        }
    }
}

/// Starts a live `pigcode-browser-engine` IPC server bound to `socket_path`.
pub async fn start_browser_engine_server(
    socket_path: PathBuf,
    config: CefOsrConfig,
) -> io::Result<BrowserEngineServerHandle> {
    config
        .validate()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    prepare_sidecar_runtime_dir(&socket_path)?;
    let frame_dir = frame_buffer_dir(&socket_path);
    std::fs::create_dir_all(&frame_dir)?;
    let auth_token = write_ipc_auth_token(&socket_path)?;

    let (events_tx, _) = broadcast::channel::<BrowserEvent>(512);
    let state = Arc::new(ServerState {
        config,
        frame_dir: frame_dir.clone(),
        policy: SitePolicy::default(),
        auth_token,
        active_clients: AtomicUsize::new(0),
        tabs: Mutex::new(HashMap::new()),
        events_tx,
        shutdown: Notify::new(),
    });

    #[cfg(unix)]
    let listener = {
        if socket_path.exists() {
            drop(std::fs::remove_file(&socket_path));
        }
        let listener = tokio::net::UnixListener::bind(&socket_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        }
        listener
    };

    #[cfg(windows)]
    let (pipe_name, mut next_server) = {
        use tokio::net::windows::named_pipe::ServerOptions;
        let pipe_name = crate::transport::windows_pipe_name(&socket_path);
        let server = ServerOptions::new()
            .reject_remote_clients(true)
            .first_pipe_instance(true)
            .create(&pipe_name)?;
        (pipe_name, server)
    };

    let state_loop = Arc::clone(&state);
    let sock_clone = socket_path.clone();

    let task = tokio::spawn(async move {
        info!(
            socket = %sock_clone.display(),
            headless = state_loop.config.headless,
            cef_runtime = cfg!(feature = "cef-runtime"),
            "pigcode-browser-engine IPC server listening"
        );

        #[cfg(unix)]
        loop {
            tokio::select! {
                () = state_loop.shutdown.notified() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _)) => {
                            let st = Arc::clone(&state_loop);
                            tokio::spawn(async move {
                                let (reader, writer) = stream.into_split();
                                handle_client_connection(st, reader, writer).await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "browser engine accept error");
                            break;
                        }
                    }
                }
            }
        }

        #[cfg(windows)]
        {
            use tokio::net::windows::named_pipe::ServerOptions;
            loop {
                tokio::select! {
                    () = state_loop.shutdown.notified() => break,
                    res = next_server.connect() => {
                        let connected = next_server;
                        let mut opts = ServerOptions::new();
                        opts.reject_remote_clients(true);
                        match opts.create(&pipe_name) {
                            Ok(replacement) => next_server = replacement,
                            Err(err) => {
                                warn!(error = %err, "browser engine named pipe create error");
                                if res.is_ok() {
                                    let st = Arc::clone(&state_loop);
                                    tokio::spawn(async move {
                                        let (reader, writer) = tokio::io::split(connected);
                                        handle_client_connection(st, reader, writer).await;
                                    });
                                }
                                break;
                            }
                        }
                        if res.is_ok() {
                            let st = Arc::clone(&state_loop);
                            tokio::spawn(async move {
                                let (reader, writer) = tokio::io::split(connected);
                                handle_client_connection(st, reader, writer).await;
                            });
                        }
                    }
                }
            }
        }
    });

    Ok(BrowserEngineServerHandle {
        socket_path,
        frame_dir,
        state,
        task,
    })
}

struct ActiveClientGuard(Arc<ServerState>);
impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.active_clients.fetch_sub(1, Ordering::AcqRel);
    }
}

async fn handle_client_connection<R, W>(state: Arc<ServerState>, mut reader: R, mut writer: W)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let auth = timeout(
        Duration::from_secs(3),
        read_ipc_frame::<_, BrowserCommand>(&mut reader),
    )
    .await;
    match auth {
        Ok(Ok(Some(BrowserCommand::Authenticate { token })))
            if constant_time_eq(&token, &state.auth_token) => {}
        _ => return,
    }

    state.active_clients.fetch_add(1, Ordering::AcqRel);
    let _client_guard = ActiveClientGuard(Arc::clone(&state));

    let ready = BrowserEvent::EngineReady {
        run_scoped_control: false,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        cef_runtime_linked: false,
        zero_port_cdp: true,
    };
    if write_ipc_frame(&mut writer, &ready).await.is_err() {
        return;
    }

    let mut events_rx = state.events_tx.subscribe();
    let writer_task = tokio::spawn(async move {
        loop {
            match events_rx.recv().await {
                Ok(evt) => {
                    if write_ipc_frame(&mut writer, &evt).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    while let Ok(Some(cmd)) = read_ipc_frame::<_, BrowserCommand>(&mut reader).await {
        debug!(?cmd, "browser sidecar received command");
        let is_shutdown = matches!(cmd, BrowserCommand::Shutdown);
        handle_command(&state, cmd).await;
        if is_shutdown {
            if state.active_clients.load(Ordering::Acquire) <= 1 {
                state.shutdown.notify_waiters();
            }
            break;
        }
    }

    writer_task.abort();
}

async fn handle_command(state: &Arc<ServerState>, cmd: BrowserCommand) {
    match cmd {
        BrowserCommand::AgentControl { request_id, .. } => {
            drop(state.events_tx.send(BrowserEvent::AgentControlResult {
                request_id,
                error: Some("需要真实 CEF 引擎".into()),
            }));
        }
        BrowserCommand::AgentCdpCall {
            tab_id, call_id, ..
        } => {
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id,
                call_id,
                ok: false,
                result: json!({"message":"需要真实 CEF 引擎"}),
            }));
        }
        BrowserCommand::CreateTab {
            owner_thread: _,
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
            if preserve_if_exists {
                let attached = {
                    let mut tabs = state.tabs.lock().await;
                    if let Some(existing) = tabs.get_mut(&tab_id) {
                        existing.width = width.clamp(320, 3840);
                        existing.height = height.clamp(200, 2160);
                        existing.scale_factor = scale_factor.clamp(1.0, 3.0);
                        existing.state.visible = visible;
                        let nav_evt = BrowserEvent::NavigationStateChanged {
                            tab_id: tab_id.clone(),
                            url: existing.state.url.clone(),
                            title: existing.state.title.clone(),
                            can_go_back: existing.history_index > 0,
                            can_go_forward: existing.history_index + 1 < existing.history.len(),
                            is_loading: false,
                        };
                        let ctrl_evt = BrowserEvent::ControlStateChanged {
                            tab_id: tab_id.clone(),
                            state: existing.state.control_state.clone(),
                        };
                        let frame_evt = render_and_publish_frame(existing, &state.frame_dir);
                        Some((nav_evt, ctrl_evt, frame_evt))
                    } else {
                        None
                    }
                };
                if let Some((nav_evt, ctrl_evt, frame_evt)) = attached {
                    drop(state.events_tx.send(nav_evt));
                    drop(state.events_tx.send(ctrl_evt));
                    if let Some(fe) = frame_evt {
                        drop(state.events_tx.send(fe));
                    }
                    return;
                }
            }
            if let Err(err) = resolve_profile_cache_dir(&state.config.root_cache_path, &profile) {
                drop(state.events_tx.send(BrowserEvent::Error {
                    tab_id: Some(tab_id),
                    message: err.to_string(),
                }));
                return;
            }
            let tab = TabRuntime::new(
                tab_id.clone(),
                url.clone(),
                profile,
                width,
                height,
                scale_factor,
                visible,
            );
            state.tabs.lock().await.insert(tab_id.clone(), tab);
            navigate_tab(state, &tab_id, &url, false).await;
        }
        BrowserCommand::CloseTab { tab_id } => {
            state.tabs.lock().await.remove(&tab_id);
            publish_tab_list(state).await;
        }
        BrowserCommand::ResizeTab {
            tab_id,
            width,
            height,
            scale_factor,
        } => {
            let frame_evt = {
                let mut tabs = state.tabs.lock().await;
                if let Some(tab) = tabs.get_mut(&tab_id) {
                    tab.width = width.clamp(320, 3840);
                    tab.height = height.clamp(200, 2160);
                    tab.scale_factor = scale_factor.clamp(1.0, 3.0);
                    render_and_publish_frame(tab, &state.frame_dir)
                } else {
                    None
                }
            };
            if let Some(evt) = frame_evt {
                drop(state.events_tx.send(evt));
            }
        }
        BrowserCommand::SetVisibility { tab_id, visible } => {
            if let Some(tab) = state.tabs.lock().await.get_mut(&tab_id) {
                tab.state.visible = visible;
            }
        }
        BrowserCommand::Navigate { tab_id, url } => {
            navigate_tab(state, &tab_id, &url, true).await;
        }
        BrowserCommand::GoBack { tab_id } => {
            let target = {
                let mut tabs = state.tabs.lock().await;
                tabs.get_mut(&tab_id).and_then(|tab| {
                    if tab.history_index > 0 {
                        tab.history_index -= 1;
                        Some(tab.history[tab.history_index].clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(url) = target {
                navigate_tab(state, &tab_id, &url, false).await;
            }
        }
        BrowserCommand::GoForward { tab_id } => {
            let target = {
                let mut tabs = state.tabs.lock().await;
                tabs.get_mut(&tab_id).and_then(|tab| {
                    if tab.history_index + 1 < tab.history.len() {
                        tab.history_index += 1;
                        Some(tab.history[tab.history_index].clone())
                    } else {
                        None
                    }
                })
            };
            if let Some(url) = target {
                navigate_tab(state, &tab_id, &url, false).await;
            }
        }
        BrowserCommand::Reload { tab_id } => {
            let current = state
                .tabs
                .lock()
                .await
                .get(&tab_id)
                .map(|t| t.state.url.clone());
            if let Some(url) = current {
                navigate_tab(state, &tab_id, &url, false).await;
            }
        }
        BrowserCommand::ReturnToAgent { tab_id } => {
            if let Some(tab) = state.tabs.lock().await.get_mut(&tab_id) {
                tab.state.control_state = TabControlState::Idle;
            }
            drop(state.events_tx.send(BrowserEvent::ControlStateChanged {
                tab_id,
                state: TabControlState::Idle,
            }));
        }
        BrowserCommand::SetControlState {
            tab_id,
            state: next_state,
        } => {
            let frame_evt = {
                let mut tabs = state.tabs.lock().await;
                if let Some(tab) = tabs.get_mut(&tab_id) {
                    tab.state.control_state = next_state.clone();
                    render_and_publish_frame(tab, &state.frame_dir)
                } else {
                    None
                }
            };
            drop(state.events_tx.send(BrowserEvent::ControlStateChanged {
                tab_id,
                state: next_state,
            }));
            if let Some(evt) = frame_evt {
                drop(state.events_tx.send(evt));
            }
        }
        BrowserCommand::ForwardInput { tab_id, event } => {
            handle_input_event(state, &tab_id, event).await;
        }
        BrowserCommand::CdpCall {
            tab_id,
            call_id,
            method,
            params,
        } => {
            handle_cdp_call(state, &tab_id, call_id, &method, params).await;
        }
        BrowserCommand::ListTabs => {
            publish_tab_list(state).await;
        }
        BrowserCommand::DrainDiagnostics { tab_id, request_id } => {
            let delta = {
                let mut tabs = state.tabs.lock().await;
                tabs.get_mut(&tab_id)
                    .map(|t| t.diagnostics.drain_delta())
                    .unwrap_or_default()
            };
            drop(state.events_tx.send(BrowserEvent::DiagnosticsUpdated {
                tab_id,
                delta,
                request_id,
            }));
        }
        BrowserCommand::SetTargetHighlight {
            tab_id,
            rect,
            label,
        } => {
            drop(state.events_tx.send(BrowserEvent::TargetHighlightChanged {
                tab_id,
                rect,
                label,
            }));
        }
        BrowserCommand::Authenticate { .. }
        | BrowserCommand::ReplyToDialog { .. }
        | BrowserCommand::Shutdown => {}
    }
}

async fn publish_tab_list(state: &Arc<ServerState>) {
    let tabs: Vec<TabState> = state
        .tabs
        .lock()
        .await
        .values()
        .map(|t| t.state.clone())
        .collect();
    drop(state.events_tx.send(BrowserEvent::TabList { tabs }));
}

async fn navigate_tab(state: &Arc<ServerState>, tab_id: &str, url: &str, push_history: bool) {
    if let Ok(SiteAccessDecision::Deny { reason }) = state.policy.evaluate_url(url) {
        drop(state.events_tx.send(BrowserEvent::Error {
            tab_id: Some(tab_id.to_owned()),
            message: reason,
        }));
        return;
    }

    let fetched = fetch_page_summary(url).await;
    let events_to_emit = {
        let mut tabs = state.tabs.lock().await;
        let Some(tab) = tabs.get_mut(tab_id) else {
            return;
        };
        if push_history {
            tab.history.truncate(tab.history_index + 1);
            if tab.history.last().map(String::as_str) != Some(url) {
                tab.history.push(url.to_owned());
                tab.history_index = tab.history.len().saturating_sub(1);
            }
        }
        tab.state.url = url.to_owned();
        tab.document_id = tab.document_id.wrapping_add(1);
        tab.state.title = fetched.title.clone();
        let can_go_back = tab.history_index > 0;
        let can_go_forward = tab.history_index + 1 < tab.history.len();
        tab.scroll_y = 0.0;
        tab.popup_visible = false;
        tab.http_status = fetched.status_code;
        tab.status_line = fetched.status_line;
        tab.controls = fetched.controls;

        let previous_diagnostics = tab.diagnostics.sequence();
        if let Some(err_msg) = fetched.network_error {
            if let Some(code) = fetched.status_code {
                tab.diagnostics.ingest_cdp_event(&CdpEvent {
                    method: "Network.responseReceived".to_owned(),
                    params: json!({
                        "response": {
                            "url": url,
                            "status": code,
                            "statusText": err_msg,
                        }
                    }),
                });
            } else {
                tab.diagnostics.ingest_cdp_event(&CdpEvent {
                    method: "Network.loadingFailed".to_owned(),
                    params: json!({
                        "requestId": url,
                        "errorText": err_msg,
                    }),
                });
            }
        }
        if let Some(console_err) = fetched.console_error {
            tab.diagnostics.ingest_cdp_event(&CdpEvent {
                method: "Log.entryAdded".to_owned(),
                params: json!({
                    "entry": {
                        "level": "error",
                        "text": console_err,
                        "url": url,
                    }
                }),
            });
        }

        let nav_evt = BrowserEvent::NavigationStateChanged {
            tab_id: tab_id.to_owned(),
            url: tab.state.url.clone(),
            title: tab.state.title.clone(),
            can_go_back,
            can_go_forward,
            is_loading: false,
        };
        let frame_evt = render_and_publish_frame(tab, &state.frame_dir);
        let delta = tab.diagnostics.delta_since(previous_diagnostics);
        let diag_evt = (!delta.is_empty()).then(|| BrowserEvent::DiagnosticsUpdated {
            tab_id: tab_id.to_owned(),
            delta,
            request_id: None,
        });
        (nav_evt, frame_evt, diag_evt)
    };

    drop(state.events_tx.send(events_to_emit.0));
    if let Some(fe) = events_to_emit.1 {
        drop(state.events_tx.send(fe));
    }
    if let Some(de) = events_to_emit.2 {
        drop(state.events_tx.send(de));
    }
    publish_tab_list(state).await;
}

async fn handle_input_event(state: &Arc<ServerState>, tab_id: &str, event: InputForwardEvent) {
    let mut follow_url: Option<String> = None;
    let mut out_events: Vec<BrowserEvent> = Vec::new();

    {
        let mut tabs = state.tabs.lock().await;
        let Some(tab) = tabs.get_mut(tab_id) else {
            return;
        };
        let mut dirty = false;

        match event {
            InputForwardEvent::MouseMove { x, y, .. } => {
                let hit = hit_test_control(tab, x, y);
                let cursor_name = match hit.map(|c| c.role.as_str()) {
                    Some("textbox") => "text",
                    Some("button" | "link" | "combobox") => "pointer",
                    _ => "default",
                };
                out_events.push(BrowserEvent::CursorChanged {
                    tab_id: tab_id.to_owned(),
                    cursor_name: cursor_name.to_owned(),
                });
            }
            InputForwardEvent::MouseClick { x, y, pressed, .. } => {
                if pressed {
                    if let Some(ctrl) = hit_test_control(tab, x, y).cloned() {
                        tab.focused_node_id = Some(ctrl.backend_node_id);
                        dirty = true;
                        if ctrl.role == "textbox" {
                            out_events.push(BrowserEvent::ImeCursorRectChanged {
                                tab_id: tab_id.to_owned(),
                                rect: ImeCursorRect {
                                    x: ctrl.rect[0] + 12,
                                    y: (ctrl.rect[1] - tab.scroll_y as i32).max(44),
                                    width: 2,
                                    height: ctrl.rect[3].max(18) as u32,
                                },
                            });
                            tab.popup_visible = false;
                        } else if ctrl.role == "combobox" {
                            tab.popup_visible = !tab.popup_visible;
                            tab.popup_rect = [
                                ctrl.rect[0],
                                ctrl.rect[1] + ctrl.rect[3] + 2,
                                ctrl.rect[2].max(180),
                                92,
                            ];
                            let popup_shm = if tab.popup_visible {
                                let rgba = tab.render_popup_rgba();
                                write_shm_frame(&state.frame_dir, &tab.popup_shm_key, &rgba)
                                    .ok()
                                    .map(|_| tab.popup_shm_key.clone())
                            } else {
                                None
                            };
                            out_events.push(BrowserEvent::PopupUpdated {
                                tab_id: tab_id.to_owned(),
                                popup: PopupOverlayFrame {
                                    visible: tab.popup_visible,
                                    rect: tab.popup_rect,
                                    pixel_width: tab.popup_rect[2].max(1) as u32,
                                    pixel_height: tab.popup_rect[3].max(1) as u32,
                                    shm_key: popup_shm,
                                },
                            });
                        } else if let Some(href) = ctrl.href {
                            follow_url = Some(href);
                        }
                    } else if tab.popup_visible {
                        tab.popup_visible = false;
                        out_events.push(BrowserEvent::PopupUpdated {
                            tab_id: tab_id.to_owned(),
                            popup: PopupOverlayFrame {
                                visible: false,
                                rect: tab.popup_rect,
                                pixel_width: 0,
                                pixel_height: 0,
                                shm_key: None,
                            },
                        });
                    }
                }
            }
            InputForwardEvent::MouseWheel { delta_y, .. } => {
                tab.scroll_y = (tab.scroll_y - delta_y).clamp(0.0, 400.0);
                dirty = true;
            }
            InputForwardEvent::PhysicalKey {
                dom_code,
                pressed,
                text,
                ..
            } => {
                if pressed
                    && let Some(focused_id) = tab.focused_node_id
                    && let Some(ctrl) = tab
                        .controls
                        .iter_mut()
                        .find(|c| c.backend_node_id == focused_id && c.role == "textbox")
                {
                    if dom_code == "Backspace" {
                        ctrl.value.pop();
                        dirty = true;
                    } else if let Some(txt) = text.filter(|t| !t.is_empty()) {
                        ctrl.value.push_str(&txt);
                        dirty = true;
                    }
                }
            }
            InputForwardEvent::ImePreedit { text, .. } => {
                tab.ime_preedit = (!text.is_empty()).then_some(text);
                dirty = true;
            }
            InputForwardEvent::ImeCommit { text } => {
                tab.ime_preedit = None;
                if let Some(focused_id) = tab.focused_node_id
                    && let Some(ctrl) = tab
                        .controls
                        .iter_mut()
                        .find(|c| c.backend_node_id == focused_id && c.role == "textbox")
                {
                    ctrl.value.push_str(&text);
                }
                dirty = true;
            }
            InputForwardEvent::ImeCancel => {
                tab.ime_preedit = None;
                dirty = true;
            }
            InputForwardEvent::Focus { focused } => {
                if !focused {
                    tab.ime_preedit = None;
                }
            }
        }

        if dirty && let Some(fe) = render_and_publish_frame(tab, &state.frame_dir) {
            out_events.push(fe);
        }
    }

    for evt in out_events {
        drop(state.events_tx.send(evt));
    }
    if let Some(next_url) = follow_url {
        navigate_tab(state, tab_id, &next_url, true).await;
    }
}

async fn handle_cdp_call(
    state: &Arc<ServerState>,
    tab_id: &str,
    call_id: i32,
    method: &str,
    params: Value,
) {
    match method {
        "Page.getFrameTree" | "Page.getLayoutMetrics" | "DOM.getNodeForLocation" => {
            let tabs = state.tabs.lock().await;
            let frame = format!("frame_{tab_id}");
            let result = tabs.get(tab_id).and_then(|tab| match method {
                "Page.getFrameTree" => Some(json!({ "frameTree": { "frame": {
                    "id": frame, "loaderId": tab.document_id.to_string(), "url": tab.state.url,
                }}})),
                "Page.getLayoutMetrics" => Some(json!({ "cssVisualViewport": {
                    "pageX": 0, "pageY": tab.scroll_y,
                    "clientWidth": tab.width, "clientHeight": tab.height,
                }})),
                _ => {
                    let x = params["x"].as_i64()?;
                    let y = params["y"].as_i64()?;
                    let control = tab.controls.iter().find(|control| {
                        let [left, top, w, h] = control.rect.map(i64::from);
                        (left..left + w).contains(&x) && (top..top + h).contains(&y)
                    })?;
                    Some(json!({ "backendNodeId": control.backend_node_id, "frameId": frame }))
                }
            });
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: result.is_some(),
                result:
                    result.unwrap_or_else(
                        || json!({ "message": "document or hit point unavailable" }),
                    ),
            }));
        }
        "Page.navigate" => {
            let url = params
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank");
            navigate_tab(state, tab_id, url, true).await;
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({ "frameId": format!("frame_{tab_id}") }),
            }));
        }
        "Accessibility.getFullAXTree" => {
            let payload = state
                .tabs
                .lock()
                .await
                .get(tab_id)
                .map(TabRuntime::ax_tree_json);
            let (ok, result) = match payload {
                Some(v) => (true, v),
                None => (
                    false,
                    json!({ "message": format!("unknown tab `{tab_id}`") }),
                ),
            };
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok,
                result,
            }));
        }
        "DOM.scrollIntoViewIfNeeded" => {
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
        "DOM.getBoxModel" => {
            let node_id = params
                .get("backendNodeId")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            let rect = {
                let tabs = state.tabs.lock().await;
                tabs.get(tab_id).and_then(|t| {
                    t.controls
                        .iter()
                        .find(|c| c.backend_node_id == node_id)
                        .map(|c| {
                            let mut rect = c.rect;
                            rect[1] -= t.scroll_y as i32;
                            rect
                        })
                })
            };
            let (ok, result) = match rect {
                Some([x, y, w, h]) => {
                    let (x1, y1, x2, y2) = (
                        f64::from(x),
                        f64::from(y),
                        f64::from(x + w),
                        f64::from(y + h),
                    );
                    (
                        true,
                        json!({
                            "model": {
                                "content": [x1, y1, x2, y1, x2, y2, x1, y2]
                            }
                        }),
                    )
                }
                None => (
                    false,
                    json!({ "message": format!("backendNodeId {node_id} not found") }),
                ),
            };
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok,
                result,
            }));
        }
        "DOM.focus" => {
            let node_id = params
                .get("backendNodeId")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            if let Some(tab) = state.tabs.lock().await.get_mut(tab_id) {
                tab.focused_node_id = Some(node_id);
            }
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
        "Input.dispatchMouseEvent" => {
            let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
            let x = params.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = params.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            if kind == "mousePressed" {
                handle_input_event(
                    state,
                    tab_id,
                    InputForwardEvent::MouseClick {
                        x,
                        y,
                        button: "left".to_owned(),
                        pressed: true,
                        click_count: 1,
                        modifiers: 0,
                    },
                )
                .await;
            } else if kind == "mouseWheel" {
                let dy = params.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                handle_input_event(
                    state,
                    tab_id,
                    InputForwardEvent::MouseWheel {
                        x,
                        y,
                        delta_x: 0.0,
                        delta_y: dy,
                        modifiers: 0,
                    },
                )
                .await;
            }
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
        "Input.insertText" => {
            let text = params
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            handle_input_event(state, tab_id, InputForwardEvent::ImeCommit { text }).await;
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
        "Input.dispatchKeyEvent" => {
            let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
            let key = params
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            handle_input_event(
                state,
                tab_id,
                InputForwardEvent::PhysicalKey {
                    dom_code: key.clone(),
                    pressed: kind == "keyDown",
                    repeat: false,
                    modifiers: 0,
                    text: (key.chars().count() == 1).then_some(key),
                },
            )
            .await;
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
        "Page.captureScreenshot" => {
            let encoded = {
                let mut tabs = state.tabs.lock().await;
                match tabs.get_mut(tab_id) {
                    Some(tab) => tab.encode_screenshot_png_base64(),
                    None => Err(format!("unknown tab `{tab_id}`")),
                }
            };
            let (ok, result) = match encoded {
                Ok(b64) => (true, json!({ "data": b64 })),
                Err(msg) => (false, json!({ "message": msg })),
            };
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok,
                result,
            }));
        }
        "Page.createIsolatedWorld" => {
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({ "executionContextId": 1 }),
            }));
        }
        "Runtime.evaluate" => {
            let expr = params
                .get("expression")
                .and_then(Value::as_str)
                .unwrap_or("");
            let val = {
                let tabs = state.tabs.lock().await;
                match tabs.get(tab_id) {
                    Some(tab) if expr.trim() == "document.title" => json!(tab.state.title),
                    Some(tab) if expr.trim() == "location.href" => json!(tab.state.url),
                    Some(tab) => json!({
                        "url": tab.state.url,
                        "title": tab.state.title,
                        "controls": tab.controls.len(),
                        "expression": expr,
                    }),
                    None => Value::Null,
                }
            };
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({ "result": { "value": val } }),
            }));
        }
        _ => {
            drop(state.events_tx.send(BrowserEvent::CdpResult {
                tab_id: tab_id.to_owned(),
                call_id,
                ok: true,
                result: json!({}),
            }));
        }
    }
}

fn render_and_publish_frame(
    tab: &mut TabRuntime,
    frame_dir: &std::path::Path,
) -> Option<BrowserEvent> {
    let rgba = tab.render_rgba();
    write_shm_frame(frame_dir, &tab.shm_key, &rgba).ok()?;
    tab.frame_id = tab.frame_id.saturating_add(1);
    Some(BrowserEvent::FrameReady {
        tab_id: tab.state.tab_id.clone(),
        frame: FrameDelivery::SoftwareDirtyRects {
            frame_id: tab.frame_id,
            width: tab.width,
            height: tab.height,
            dirty_rects: vec![[0, 0, tab.width, tab.height]],
            shm_key: tab.shm_key.clone(),
        },
    })
}

fn hit_test_control(tab: &TabRuntime, x: f32, y: f32) -> Option<&ParsedDomControl> {
    let px = x as i32;
    let py = (y + tab.scroll_y) as i32;
    tab.controls.iter().find(|c| {
        px >= c.rect[0]
            && px <= c.rect[0] + c.rect[2]
            && py >= c.rect[1]
            && py <= c.rect[1] + c.rect[3]
    })
}

struct FetchedPage {
    title: String,
    status_code: Option<u16>,
    status_line: String,
    controls: Vec<ParsedDomControl>,
    network_error: Option<String>,
    console_error: Option<String>,
}

async fn fetch_page_summary(raw_url: &str) -> FetchedPage {
    if raw_url == "about:blank" {
        return FetchedPage {
            title: "新标签页".to_owned(),
            status_code: Some(200),
            status_line: "about:blank".to_owned(),
            controls: default_controls_for_page("Pigcode Browser", raw_url, None),
            network_error: None,
            console_error: None,
        };
    }

    let Ok(parsed) = url::Url::parse(raw_url) else {
        return FetchedPage {
            title: raw_url.to_owned(),
            status_code: None,
            status_line: "无效地址".to_owned(),
            controls: default_controls_for_page("无效地址", raw_url, None),
            network_error: Some("invalid URL".to_owned()),
            console_error: None,
        };
    };

    // Perform fast local/HTTP fetch for `http://` targets (ideal for localhost dev servers & tests).
    if parsed.scheme() == "http"
        && let Some(host) = parsed.host_str()
    {
        let port = parsed.port().unwrap_or(80);
        let addr = format!("{host}:{port}");
        let path_q = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_owned(),
        };
        let req_bytes = format!(
            "GET {path_q} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: PigcodeBrowserEngine/0.1\r\nConnection: close\r\n\r\n"
        );
        if let Ok(Ok(mut stream)) =
            timeout(Duration::from_millis(1800), TcpStream::connect(&addr)).await
            && stream.write_all(req_bytes.as_bytes()).await.is_ok()
        {
            let mut raw = Vec::new();
            drop(timeout(Duration::from_millis(1800), stream.read_to_end(&mut raw)).await);
            let resp_text = String::from_utf8_lossy(&raw);
            let status_code = resp_text
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse::<u16>().ok());
            let body = resp_text
                .split_once("\r\n\r\n")
                .map(|(_, b)| b)
                .unwrap_or("");
            let title = extract_html_title(body).unwrap_or_else(|| format!("{host}:{port}"));
            let controls = extract_controls_from_html(body, raw_url, &title);
            let network_error = status_code
                .filter(|&c| c >= 400)
                .map(|c| format!("HTTP {c}"));
            return FetchedPage {
                title,
                status_code,
                status_line: status_code
                    .map(|c| format!("HTTP {c}"))
                    .unwrap_or_else(|| "TCP 已连通".to_owned()),
                controls,
                network_error,
                console_error: None,
            };
        }
        return FetchedPage {
            title: format!("{host}:{port}（离线）"),
            status_code: None,
            status_line: format!("无法连接到 {addr}"),
            controls: default_controls_for_page("连接失败", raw_url, None),
            network_error: Some(format!("ERR_CONNECTION_REFUSED ({addr})")),
            console_error: None,
        };
    }

    let host_label = parsed.host_str().unwrap_or(raw_url).to_owned();
    FetchedPage {
        title: host_label.clone(),
        status_code: Some(200),
        status_line: "HTTPS 预览就绪（安装 CEF 运行时以启用完整 Chromium 渲染）".to_owned(),
        controls: default_controls_for_page(&host_label, raw_url, None),
        network_error: None,
        console_error: None,
    }
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_open = lower[start..].find('>')? + start + 1;
    let end = lower[after_open..].find("</title>")? + after_open;
    let title = html[after_open..end].trim();
    (!title.is_empty()).then(|| title.to_owned())
}

fn extract_controls_from_html(html: &str, base_url: &str, title: &str) -> Vec<ParsedDomControl> {
    let mut controls = Vec::new();
    let mut y = 64i32;
    let mut next_id = 10i64;

    // Extract simple <button>...</button> and <input ...> tags deterministically.
    let lower = html.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel) = lower[cursor..].find("<button") {
        let pos = cursor + rel;
        let Some(gt) = lower[pos..].find('>') else {
            break;
        };
        let text_start = pos + gt + 1;
        let Some(close) = lower[text_start..].find("</button>") else {
            break;
        };
        let label = html[text_start..text_start + close].trim();
        if !label.is_empty() && controls.len() < 12 {
            controls.push(ParsedDomControl {
                backend_node_id: next_id,
                role: "button".to_owned(),
                name: label.to_owned(),
                value: String::new(),
                is_password: false,
                href: None,
                rect: [24, y, 180, 34],
            });
            next_id += 1;
            y += 44;
        }
        cursor = text_start + close + 9;
    }

    let mut in_cursor = 0usize;
    while let Some(rel) = lower[in_cursor..].find("<input") {
        let pos = in_cursor + rel;
        let Some(gt) = lower[pos..].find('>') else {
            break;
        };
        let tag = &lower[pos..pos + gt];
        let is_pw = tag.contains("type=\"password\"") || tag.contains("type='password'");
        if controls.len() < 16 {
            controls.push(ParsedDomControl {
                backend_node_id: next_id,
                role: "textbox".to_owned(),
                name: if is_pw {
                    "密码输入框".to_owned()
                } else {
                    format!("输入框 {}", controls.len() + 1)
                },
                value: String::new(),
                is_password: is_pw,
                href: None,
                rect: [24, y, 280, 34],
            });
            next_id += 1;
            y += 44;
        }
        in_cursor = pos + gt + 1;
    }

    if controls.is_empty() {
        return default_controls_for_page(title, base_url, None);
    }
    controls
}

fn default_controls_for_page(
    title: &str,
    url: &str,
    extra_href: Option<String>,
) -> Vec<ParsedDomControl> {
    vec![
        ParsedDomControl {
            backend_node_id: 10,
            role: "textbox".to_owned(),
            name: format!("{title} 搜索/输入"),
            value: String::new(),
            is_password: false,
            href: None,
            rect: [24, 68, 300, 34],
        },
        ParsedDomControl {
            backend_node_id: 11,
            role: "combobox".to_owned(),
            name: "环境选项".to_owned(),
            value: "default".to_owned(),
            is_password: false,
            href: None,
            rect: [24, 114, 220, 34],
        },
        ParsedDomControl {
            backend_node_id: 12,
            role: "button".to_owned(),
            name: "刷新页面".to_owned(),
            value: String::new(),
            is_password: false,
            href: extra_href.or_else(|| Some(url.to_owned())),
            rect: [24, 162, 136, 34],
        },
    ]
}

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: usize,
    h: usize,
}

impl Canvas<'_> {
    fn fill(&mut self, rect: [usize; 4], rgba: [u8; 4]) {
        let [x, y, w, h] = rect;
        let x_end = x.saturating_add(w).min(self.w);
        let y_end = y.saturating_add(h).min(self.h);
        for row in y..y_end {
            let row_start = (row * self.w + x) * 4;
            let row_end = (row * self.w + x_end) * 4;
            let (chunks, _) = self.buf[row_start..row_end].as_chunks_mut::<4>();
            for px in chunks {
                *px = rgba;
            }
        }
    }

    fn stroke(&mut self, rect: [usize; 4], rgba: [u8; 4]) {
        let [x, y, w, h] = rect;
        if w == 0 || h == 0 {
            return;
        }
        self.fill([x, y, w, 1], rgba);
        self.fill([x, y + h.saturating_sub(1), w, 1], rgba);
        self.fill([x, y, 1, h], rgba);
        self.fill([x + w.saturating_sub(1), y, 1, h], rgba);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{
        BrowserAction, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
        BrowserBatchRequest, BrowserRunner,
    };
    use crate::transport::SidecarClient;
    use tokio::net::TcpListener;

    struct AllowAll;
    impl BrowserApprovalGate for AllowAll {
        fn request_approval<'a>(
            &'a self,
            _prompt: BrowserApprovalPrompt,
        ) -> crate::runner::BoxFuture<'a, Result<BrowserApprovalOutcome, String>> {
            Box::pin(async { Ok(BrowserApprovalOutcome::Allow) })
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn sidecar_connects_for_a_profile_with_a_long_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let profile = dir.path().join("long-profile".repeat(14));
        std::fs::create_dir(&profile).expect("create profile");
        let socket = crate::default_sidecar_socket_path(&profile);
        let runtime_dir = socket.parent().expect("runtime directory");
        assert_eq!(runtime_dir.parent(), Some(std::path::Path::new("/tmp")));
        let config = CefOsrConfig::compliant(profile.join("browser-cache"), true);
        let server = start_browser_engine_server(socket.clone(), config)
            .await
            .expect("start sidecar with a short socket path");
        let client = SidecarClient::connect(socket.clone())
            .await
            .expect("connect client");
        let mut events = client.subscribe_events();
        client
            .send_command(BrowserCommand::ListTabs)
            .await
            .expect("list tabs");
        timeout(Duration::from_secs(3), async {
            loop {
                if matches!(
                    events.recv().await.expect("receive event"),
                    BrowserEvent::TabList { .. }
                ) {
                    break;
                }
            }
        })
        .await
        .expect("receive response over the short socket path");
        let mode = std::fs::metadata(runtime_dir)
            .expect("runtime metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        drop(client);
        server.shutdown().await;
        std::fs::remove_dir_all(runtime_dir).expect("clean test runtime directory");
    }

    #[tokio::test]
    async fn sidecar_server_and_client_drive_real_http_page_cdp_and_shm_frames() {
        // Start tiny local HTTP server serving real HTML with <button> and <input type="password">.
        let http_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind http");
        let http_addr = http_listener.local_addr().expect("http addr");
        let http_task = tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = http_listener.accept().await else {
                    break;
                };
                let mut req_buf = [0u8; 512];
                let len = s.read(&mut req_buf).await.unwrap_or_default();
                let status = if req_buf[..len].starts_with(b"GET /missing ") {
                    "404 Not Found"
                } else {
                    "200 OK"
                };
                let body = "<html><head><title>Pigcode Demo</title></head><body><button>Deploy</button><input type=\"password\" /></body></html>";
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                drop(s.write_all(resp.as_bytes()).await);
            }
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("browser-engine.sock");
        let root_cache = dir.path().join("cef-root");
        let cfg = CefOsrConfig::compliant(root_cache, true);
        let server = start_browser_engine_server(sock.clone(), cfg)
            .await
            .expect("start sidecar server");

        let client = SidecarClient::connect(sock.clone())
            .await
            .expect("connect sidecar client");
        let mut events = client.subscribe_events();

        client
            .send_command(BrowserCommand::CreateTab {
                owner_thread: None,
                tab_id: "tab_live".to_owned(),
                url: format!("http://{http_addr}/"),
                profile: BrowserProfileKind::IsolatedMemory,
                width: 640,
                height: 400,
                scale_factor: 2.0,
                visible: true,
                preserve_if_exists: false,
                remote_proxy: None,
            })
            .await
            .expect("create tab");

        // Wait for real rendered SHM frame.
        let shm_key = timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(BrowserEvent::FrameReady {
                    frame:
                        FrameDelivery::SoftwareDirtyRects {
                            shm_key,
                            width,
                            height,
                            ..
                        },
                    ..
                }) = events.recv().await
                {
                    assert_eq!(width, 640);
                    assert_eq!(height, 400);
                    break shm_key;
                }
            }
        })
        .await
        .expect("receive FrameReady");

        let rgba = client.read_frame(&shm_key).expect("read shm frame");
        assert_eq!(rgba.len(), 640 * 400 * 4);

        // Drive the live Sidecar tab through BrowserRunner + zero-port IPC CDP!
        let cdp = client.cdp_session("tab_live");
        let runner = BrowserRunner::new(cdp, SitePolicy::default(), Arc::new(AllowAll));
        let report = runner
            .run_batch(BrowserBatchRequest {
                stop_on_navigation: false,
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                tab_id: "tab_live".to_owned(),
                workspace_root: None,
                actions: vec![
                    BrowserAction::Snapshot {
                        max_bytes: 10_240,
                        interactive_only: false,
                        max_depth: None,
                    },
                    BrowserAction::Screenshot {
                        full_page: false,
                        clip: None,
                        ref_id: None,
                    },
                ],
            })
            .await;

        assert!(report.completed);
        let snap = report.steps[0].snapshot.as_ref().expect("snapshot");
        assert!(
            snap.nodes
                .iter()
                .any(|n| n.name.as_deref() == Some("Deploy"))
        );
        let png_b64 = report.steps[1]
            .screenshot_base64
            .as_deref()
            .expect("png base64");
        let decoded = BASE64_STANDARD.decode(png_b64).expect("decode png");
        assert_eq!(&decoded[..8], b"\x89PNG\r\n\x1a\n");

        client
            .send_command(BrowserCommand::Navigate {
                tab_id: "tab_live".to_owned(),
                url: format!("http://{http_addr}/missing"),
            })
            .await
            .expect("navigate to fixture 404");
        let live_failure = timeout(Duration::from_secs(3), async {
            loop {
                if let BrowserEvent::DiagnosticsUpdated {
                    delta,
                    request_id: None,
                    ..
                } = events.recv().await.expect("receive live diagnostics")
                {
                    break delta;
                }
            }
        })
        .await
        .expect("live diagnostics event");
        assert_eq!(live_failure.network_failures[0].status, Some(404));

        for (id, empty) in [("first", false), ("second", true)] {
            client
                .send_command(BrowserCommand::DrainDiagnostics {
                    tab_id: "tab_live".to_owned(),
                    request_id: Some(id.to_owned()),
                })
                .await
                .expect("request diagnostic drain");
            let result = timeout(Duration::from_secs(3), async {
                loop {
                    if let BrowserEvent::DiagnosticsUpdated {
                        delta,
                        request_id: Some(reply),
                        ..
                    } = events.recv().await.expect("receive diagnostic drain")
                        && reply == id
                    {
                        break delta;
                    }
                }
            })
            .await
            .expect("matching diagnostic response");
            assert_eq!(result.is_empty(), empty);
            if !empty {
                assert_eq!(result, live_failure);
            }
        }

        http_task.abort();
        server.shutdown().await;
    }
}
