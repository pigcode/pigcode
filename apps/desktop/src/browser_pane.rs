//! Built-in CEF OSR Browser pane state for `pigcode-desktop` (Rune).
//!
//! Architecture invariants:
//! - Connects to `pigcode-browser-engine` over local owner-only IPC (`AF_UNIX` / Named Pipe) —
//!   zero TCP debug ports, zero `unsafe` in `pigcode-desktop`.
//! - Renders software OSR dirty frames through `rune::Pixels::update_rects` (steady-state zero GPU
//!   texture reallocation) and reserves a `rune::NativeSurface` slot for zero-copy GPU delivery.
//! - Renders secondary `PET_POPUP` overlays (`<select>`, date pickers) via a dedicated `Pixels`
//!   layer positioned at `popup_rect`.
//! - Routes window-level `App::on_ime` events to Sidecar `ImePreedit` / `ImeCommit` / `ImeCancel`
//!   and positions Rune's `.ime_cursor()` anchor from `ImeCursorRectChanged`.
//! - Draws zero-DOM-pollution Agent target highlights and `Take over / Return control` banners
//!   strictly on the Rune GPU layer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pigcode_browser_engine::{
    BrowserCommand, BrowserEvent, BrowserProfileKind, ConsoleDiagnostic, FrameDelivery,
    ImeCursorRect, InputForwardEvent, NetworkFailureDiagnostic, RecordedAction, RecordingSession,
    SidecarClient, SkillDraft, TabControlState, compile_recording_to_skill_md,
    default_sidecar_socket_path, discover_cef_sidecar_executable, probe_cef_runtime,
    read_shm_frame, spawn_cef_sidecar_with_options,
};
use rune::{
    Cursor, Drag, Ime, Key, KeyEvent, Mods, NativeSurface, Phase, Pixels, PointerEvent, Tx,
    WheelEvent,
};

/// Maximum Console/Network diagnostic entries retained in the Workbench Browser drawer.
const MAX_UI_DIAGNOSTICS: usize = 64;
/// Maximum queued Sidecar events buffered before dropping oldest frames/notifications.
const MAX_PENDING_EVENTS: usize = 256;

/// Strict logical viewport bounds for the Responsive / Free-Size Browser Viewport.
pub const BROWSER_VIEWPORT_MIN_W: u32 = 320;
pub const BROWSER_VIEWPORT_MAX_W: u32 = 3840;
pub const BROWSER_VIEWPORT_MIN_H: u32 = 320;
pub const BROWSER_VIEWPORT_MAX_H: u32 = 2160;
/// Default Agent-created responsive desktop viewport (`1280 × 720`).
pub const AGENT_DEFAULT_VIEWPORT_W: u32 = 1280;
pub const AGENT_DEFAULT_VIEWPORT_H: u32 = 720;
/// Default human-toggled responsive mobile viewport (`393 × 852`, iPhone standard).
pub const HUMAN_DEFAULT_RESPONSIVE_W: u32 = 393;
pub const HUMAN_DEFAULT_RESPONSIVE_H: u32 = 852;

/// Preview zoom mode inside Responsive / Free-Size Browser Viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserViewportZoom {
    #[default]
    Fit,
    Percent(u16),
}

impl BrowserViewportZoom {
    pub const OPTIONS: [Self; 7] = [
        Self::Fit,
        Self::Percent(50),
        Self::Percent(75),
        Self::Percent(100),
        Self::Percent(125),
        Self::Percent(150),
        Self::Percent(200),
    ];

    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Fit => "适应窗口".to_owned(),
            Self::Percent(p) => format!("{p}%"),
        }
    }
}

/// Quick device/desktop viewport presets shown in the 32px responsive control bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BrowserViewportPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub width: u32,
    pub height: u32,
}

pub const BROWSER_VIEWPORT_PRESETS: &[BrowserViewportPreset] = &[
    BrowserViewportPreset {
        id: "desktop-hd",
        label: "桌面 1280×720",
        width: 1280,
        height: 720,
    },
    BrowserViewportPreset {
        id: "laptop",
        label: "笔记本 1440×900",
        width: 1440,
        height: 900,
    },
    BrowserViewportPreset {
        id: "tablet",
        label: "平板 768×1024",
        width: 768,
        height: 1024,
    },
    BrowserViewportPreset {
        id: "mobile",
        label: "手机 393×852",
        width: 393,
        height: 852,
    },
];

/// Edge/corner resize handle axis for the free-size browser viewport frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponsiveResizeAxis {
    Right,
    Bottom,
    Corner,
}

/// One webpage tab inside the Workbench built-in CEF Browser pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabEntry {
    pub agent_owned: bool,
    pub control_state: TabControlState,
    pub tab_id: String,
    pub title: String,
    pub url: String,
    pub responsive_mode: bool,
    pub responsive_w: u32,
    pub responsive_h: u32,
    pub viewport_zoom: BrowserViewportZoom,
}

impl BrowserTabEntry {
    fn new_human(tab_id: String, title: String, url: String) -> Self {
        Self {
            agent_owned: false,
            control_state: TabControlState::Idle,
            tab_id,
            title,
            url,
            responsive_mode: false,
            responsive_w: HUMAN_DEFAULT_RESPONSIVE_W,
            responsive_h: HUMAN_DEFAULT_RESPONSIVE_H,
            viewport_zoom: BrowserViewportZoom::Fit,
        }
    }

    fn new_agent(
        tab_id: String,
        title: String,
        url: String,
        control_state: TabControlState,
    ) -> Self {
        Self {
            agent_owned: true,
            control_state,
            tab_id,
            title,
            url,
            // Agent-created tabs launch in free-size desktop `1280×720` + Fit.
            responsive_mode: true,
            responsive_w: AGENT_DEFAULT_VIEWPORT_W,
            responsive_h: AGENT_DEFAULT_VIEWPORT_H,
            viewport_zoom: BrowserViewportZoom::Fit,
        }
    }
}

/// Live state for the Workbench `Browser` tab backed by `pigcode-browser-engine`.
pub struct BrowserPaneState {
    pub dialogs: std::collections::HashMap<String, pigcode_browser_engine::ipc::BrowserDialog>,
    pub dialog_input: rune::TextEdit,
    editing_dialog: Option<u64>,
    pub tab_id: String,
    pub open_tabs: Vec<BrowserTabEntry>,
    desktop_owned_tabs: HashSet<String>,
    next_tab_seq: u32,
    active_tab_shared: Arc<Mutex<String>>,
    pub rendered_tab_id: Option<String>,
    rendered_tab_shared: Arc<Mutex<Option<String>>>,
    pub url: String,
    pub default_homepage: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub focused: bool,
    pub shared_profile: bool,
    bot_profile: Option<String>,
    bot_thread: Option<String>,
    pub ignore_certificate_errors: bool,
    pub control_state: TabControlState,
    pub pixels: Pixels,
    tab_pixels: Arc<Mutex<HashMap<String, (Pixels, u64)>>>,
    pub popup_pixels: Pixels,
    pub native_surface: NativeSurface,
    pub use_native_surface: bool,
    pub popup_visible: bool,
    pub popup_rect: [i32; 4],
    pub ime_cursor: ImeCursorRect,
    pub ime_preedit: Option<String>,
    pub cursor_name: String,
    pub viewport_w: u32,
    pub viewport_h: u32,
    pub scale_factor: f32,
    layout_w: f32,
    layout_h: f32,
    pub stage_w: f32,
    pub stage_h: f32,
    pub responsive_mode: bool,
    pub responsive_w: u32,
    pub responsive_h: u32,
    pub viewport_zoom: BrowserViewportZoom,
    pub responsive_w_edit: rune::TextEdit,
    pub responsive_h_edit: rune::TextEdit,
    pub responsive_preset_menu_open: bool,
    pub responsive_zoom_menu_open: bool,
    responsive_drag_origin: Option<(u32, u32, f32)>,
    pub last_mouse_x: f32,
    pub last_mouse_y: f32,
    pub frame_count: u64,
    pub connected: bool,
    pub cef_runtime_linked: bool,
    pub cef_dynamic_lib_present: bool,
    pub status_message: String,
    pub url_sync_pending: Option<String>,
    pub diagnostics_open: bool,
    pub console_errors: VecDeque<ConsoleDiagnostic>,
    pub network_failures: VecDeque<NetworkFailureDiagnostic>,
    pub target_highlight: Option<([f32; 4], Option<String>)>,
    pub recording: bool,
    pub recorded_start_url: Option<String>,
    pub recorded_steps: Vec<RecordedAction>,
    pending_typed_text: String,
    pub compiled_skill: Option<SkillDraft>,
    pub skill_drawer_open: bool,
    pub last_saved_skill_path: Option<PathBuf>,
    cmd_tx: Option<tokio::sync::mpsc::UnboundedSender<BrowserCommand>>,
    pending_events: Arc<Mutex<VecDeque<BrowserEvent>>>,
    frame_dir: Arc<Mutex<Option<PathBuf>>>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    profile_dir: Option<PathBuf>,
}

impl Default for BrowserPaneState {
    fn default() -> Self {
        let probe = probe_cef_runtime();
        let initial_tab_id = "workbench-browser".to_owned();
        Self {
            tab_id: initial_tab_id.clone(),
            dialogs: Default::default(),
            dialog_input: rune::TextEdit::new(""),
            editing_dialog: None,
            open_tabs: vec![BrowserTabEntry::new_human(
                initial_tab_id.clone(),
                "内置浏览器".to_owned(),
                "http://localhost:3000".to_owned(),
            )],
            desktop_owned_tabs: HashSet::new(),
            next_tab_seq: 2,
            active_tab_shared: Arc::new(Mutex::new(initial_tab_id)),
            rendered_tab_id: None,
            rendered_tab_shared: Arc::new(Mutex::new(None)),
            url: "http://localhost:3000".to_owned(),
            default_homepage: "https://www.baidu.com".to_owned(),
            title: "内置浏览器".to_owned(),
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            focused: false,
            shared_profile: true,
            bot_profile: None,
            bot_thread: None,
            ignore_certificate_errors: false,
            control_state: TabControlState::Idle,
            pixels: Pixels::new(),
            tab_pixels: Arc::new(Mutex::new(HashMap::new())),
            popup_pixels: Pixels::new(),
            native_surface: NativeSurface::new(),
            use_native_surface: false,
            popup_visible: false,
            popup_rect: [0, 0, 0, 0],
            ime_cursor: ImeCursorRect {
                x: 24,
                y: 68,
                width: 2,
                height: 22,
            },
            ime_preedit: None,
            cursor_name: "default".to_owned(),
            viewport_w: 800,
            viewport_h: 520,
            scale_factor: if cfg!(target_os = "macos") { 2.0 } else { 1.0 },
            layout_w: 800.0,
            layout_h: 520.0,
            stage_w: 800.0,
            stage_h: 520.0,
            responsive_mode: false,
            responsive_w: HUMAN_DEFAULT_RESPONSIVE_W,
            responsive_h: HUMAN_DEFAULT_RESPONSIVE_H,
            viewport_zoom: BrowserViewportZoom::Fit,
            responsive_w_edit: rune::TextEdit::new(HUMAN_DEFAULT_RESPONSIVE_W.to_string()),
            responsive_h_edit: rune::TextEdit::new(HUMAN_DEFAULT_RESPONSIVE_H.to_string()),
            responsive_preset_menu_open: false,
            responsive_zoom_menu_open: false,
            responsive_drag_origin: None,
            last_mouse_x: 100.0,
            last_mouse_y: 100.0,
            frame_count: 0,
            connected: false,
            cef_runtime_linked: probe.cef_feature_compiled,
            cef_dynamic_lib_present: probe.dynamic_library_present,
            status_message: if probe.dynamic_library_present && probe.cef_feature_compiled {
                "Chromium (CEF 156 OSR) 已就绪".to_owned()
            } else {
                "未找到配套 CEF 引擎，请安装 Pigcode 完整发布包".to_owned()
            },
            url_sync_pending: None,
            diagnostics_open: false,
            console_errors: VecDeque::new(),
            network_failures: VecDeque::new(),
            target_highlight: None,
            recording: false,
            recorded_start_url: None,
            recorded_steps: Vec::new(),
            pending_typed_text: String::new(),
            compiled_skill: None,
            skill_drawer_open: false,
            last_saved_skill_path: None,
            cmd_tx: None,
            pending_events: Arc::new(Mutex::new(VecDeque::new())),
            frame_dir: Arc::new(Mutex::new(None)),
            wake_cb: None,
            profile_dir: None,
        }
    }
}

fn browser_tab_in_pane(bot_thread: Option<&str>, tab: &str) -> bool {
    match bot_thread {
        Some(thread) => pigcode_protocol::bots::is_assistant_browser_tab_for(thread, tab),
        None => !tab.starts_with(pigcode_protocol::bots::ASSISTANT_BROWSER_TAB_PREFIX),
    }
}

impl BrowserPaneState {
    pub fn attach_runtime_context(
        &mut self,
        profile_dir: PathBuf,
        wake_cb: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.profile_dir = Some(profile_dir);
        self.wake_cb = Some(wake_cb);
    }

    /// Updates the physical HiDPI scale factor from the active Rune window and resizes the
    /// active CEF tab when the monitor DPI changes.
    pub fn set_scale_factor(&mut self, scale: f32) {
        if !scale.is_finite() {
            return;
        }
        let clamped = scale.clamp(0.5, 4.0);
        if (clamped - self.scale_factor).abs() <= 0.01 {
            return;
        }
        self.scale_factor = clamped;
        if self.cmd_tx.is_some() {
            self.send(BrowserCommand::ResizeTab {
                tab_id: self.tab_id.clone(),
                width: self.viewport_w,
                height: self.viewport_h,
                scale_factor: self.scale_factor,
            });
        }
    }

    fn clear_rendered_tab(&mut self) {
        self.rendered_tab_id = None;
        *self
            .rendered_tab_shared
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn map_pointer_coords(&self, x: f32, y: f32) -> (f32, f32) {
        let sx = if self.layout_w > 1.0 {
            self.viewport_w as f32 / self.layout_w
        } else {
            1.0
        };
        let sy = if self.layout_h > 1.0 {
            self.viewport_h as f32 / self.layout_h
        } else {
            1.0
        };
        (
            (x * sx).clamp(0.0, self.viewport_w as f32),
            (y * sy).clamp(0.0, self.viewport_h as f32),
        )
    }

    /// Lazily connects to `<profile_dir>/run/browser-engine.sock` (or starts the local Sidecar
    /// server bound to that profile socket) on a dedicated background Tokio worker thread.
    pub fn ensure_connected(&mut self, initial_url: &str) {
        self.ensure_connected_with_owner(initial_url, self.bot_thread.clone());
    }

    fn ensure_connected_with_owner(&mut self, initial_url: &str, owner_thread: Option<String>) {
        if self.cmd_tx.is_some() {
            return;
        }
        if owner_thread.is_none() || owner_thread == self.bot_thread {
            self.desktop_owned_tabs.insert(self.tab_id.clone());
        }
        let profile_dir = self
            .profile_dir
            .clone()
            .unwrap_or_else(resolve_active_profile_dir);
        let socket_path = default_sidecar_socket_path(&profile_dir);
        let root_cache_path = profile_dir.join("browser-cache");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BrowserCommand>();
        self.cmd_tx = Some(tx);

        let pending = Arc::clone(&self.pending_events);
        let frame_dir_slot = Arc::clone(&self.frame_dir);
        let active_tab_shared = Arc::clone(&self.active_tab_shared);
        let rendered_tab_shared = Arc::clone(&self.rendered_tab_shared);
        let wake = self.wake_cb.clone();
        let pixels = self.pixels.clone();
        let tab_pixels = Arc::clone(&self.tab_pixels);
        let popup_pixels = self.popup_pixels.clone();
        let tab_id = self.tab_id.clone();
        let start_url = initial_url.to_owned();
        let profile = self.profile_kind();
        let bot_thread = self.bot_thread.clone();
        let ignore_cert = self.ignore_certificate_errors;
        let width = self.viewport_w;
        let height = self.viewport_h;
        let scale_factor = self.scale_factor;
        self.status_message = "正在连接内置浏览器引擎…".to_owned();

        drop(
            std::thread::Builder::new()
                .name("pigcode-browser-ipc".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        let mut owned_child: Option<std::process::Child> = None;
                        let client = match SidecarClient::connect(socket_path.clone()).await {
                            Ok(c) => c,
                            Err(_) => {
                                let Some(cef_exe) = discover_cef_sidecar_executable() else {
                                    push_event(
                                        &pending,
                                        BrowserEvent::Error {
                                            tab_id: None,
                                            message: "未找到配套 CEF 引擎，请安装 Pigcode 完整发布包"
                                                .to_owned(),
                                        },
                                        wake.as_ref(),
                                    );
                                    return;
                                };
                                let mut child = match spawn_cef_sidecar_with_options(
                                    &cef_exe,
                                    &socket_path,
                                    &root_cache_path,
                                    false,
                                    ignore_cert,
                                ) {
                                    Ok(child) => child,
                                    Err(err) => {
                                        push_event(&pending, BrowserEvent::Error {
                                            tab_id: None,
                                            message: format!("CEF 引擎启动失败：{err}"),
                                        }, wake.as_ref());
                                        return;
                                    }
                                };
                                match SidecarClient::connect_starting(&socket_path, &mut child).await {
                                    Ok(client) => {
                                        owned_child = Some(child);
                                        client
                                    }
                                    Err(message) => {
                                        drop(child.kill());
                                        drop(child.wait());
                                        push_event(&pending, BrowserEvent::Error {
                                            tab_id: None, message,
                                        }, wake.as_ref());
                                        return;
                                    }
                                }
                            }
                        };

                        let fdir = client.frame_dir().to_path_buf();
                        *frame_dir_slot
                            .lock()
                            .unwrap_or_else(|p| p.into_inner()) = Some(fdir.clone());

                        if let Err(message) = client.require_real_engine().await {
                            push_event(&pending, BrowserEvent::Error { tab_id: None, message }, wake.as_ref());
                            if let Some(mut child) = owned_child.take() { drop(child.kill()); drop(child.wait()); }
                            return;
                        }
                        let mut ev_rx = client.subscribe_events();
                        drop(
                            client
                                .send_command(BrowserCommand::CreateTab {
                                    owner_thread,
                                    tab_id: tab_id.clone(),
                                    url: start_url,
                                    profile,
                                    width,
                                    height,
                                    scale_factor,
                                    visible: true,
                                    preserve_if_exists: true,
                                    remote_proxy: None,
                                })
                                .await,
                        );
                        if ignore_cert {
                            drop(
                                client
                                    .send_command(BrowserCommand::CdpCall {
                                        tab_id: tab_id.clone(),
                                        call_id: 9_001,
                                        method: "Security.setIgnoreCertificateErrors".to_owned(),
                                        params: serde_json::json!({ "ignore": true }),
                                    })
                                    .await,
                            );
                        }

                        drop(client.send_command(BrowserCommand::ListTabs).await);
                        let mut clean_shutdown = false;
                        let mut explicit_shutdown = false;
                        let mut last_notified_use_native: Option<bool> = None;
                        let mut last_popup_layout: Option<(String, bool, [i32; 4])> = None;
                        loop {
                            tokio::select! {
                                cmd = rx.recv() => {
                                    let Some(cmd) = cmd else {
                                        // UI dropped `BrowserPaneState`: exit cleanly without leaking
                                        // this worker thread or killing a shared CEF sidecar.
                                        clean_shutdown = true;
                                        break;
                                    };
                                    let shutdown = matches!(cmd, BrowserCommand::Shutdown);
                                    if shutdown {
                                        clean_shutdown = true;
                                        explicit_shutdown = true;
                                    }
                                    if client.send_command(cmd).await.is_err() || shutdown {
                                        break;
                                    }
                                }
                                res = ev_rx.recv() => {
                                    let evt = match res {
                                        Ok(evt) => evt,
                                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                                            continue;
                                        }
                                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                            break;
                                        }
                                    };
                                    // Upload RGBA dirty rects straight onto `rune::Pixels` on the
                                    // worker thread; `Pixels::update_rects` notifies Rune's GPU
                                    // compositor directly so steady-state 60 FPS frames never
                                    // trigger a full UI tree rebuild.
                                    let mut should_push_to_ui = true;
                                    match &evt {
                                        BrowserEvent::FrameReady {
                                            tab_id: evt_tab,
                                            frame,
                                        } => {
                                            if !browser_tab_in_pane(bot_thread.as_deref(), evt_tab) {
                                                continue;
                                            }
                                            let is_active = active_tab_shared
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner())
                                                .as_str()
                                                == evt_tab.as_str();
                                            let mut uploaded = true;
                                            let mut first_tab_frame = false;
                                            if let FrameDelivery::SoftwareDirtyRects {
                                                width,
                                                height,
                                                dirty_rects,
                                                shm_key,
                                                ..
                                            } = frame
                                            {
                                                let expected_len = (*width as usize)
                                                    .checked_mul(*height as usize)
                                                    .and_then(|n| n.checked_mul(4));
                                                if let Some(need) = expected_len
                                                    && need > 0
                                                    && let Ok(rgba) =
                                                        read_shm_frame(&fdir, shm_key)
                                                    && rgba.len() == need
                                                {
                                                    let tab_px = {
                                                        let mut guard = tab_pixels
                                                            .lock()
                                                            .unwrap_or_else(|p| p.into_inner());
                                                        let entry = guard
                                                            .entry(evt_tab.clone())
                                                            .or_insert_with(|| (Pixels::new(), 0));
                                                        entry.1 = entry.1.saturating_add(1);
                                                        if entry.1 == 1 {
                                                            first_tab_frame = true;
                                                        }
                                                        entry.0.clone()
                                                    };
                                                    tab_px.update_rects(
                                                        *width,
                                                        *height,
                                                        &rgba,
                                                        dirty_rects,
                                                    );
                                                    if is_active {
                                                        pixels.update_rects(
                                                            *width,
                                                            *height,
                                                            &rgba,
                                                            dirty_rects,
                                                        );
                                                    }
                                                } else {
                                                    uploaded = false;
                                                }
                                            }
                                            if !uploaded {
                                                should_push_to_ui = false;
                                            } else if !is_active {
                                                should_push_to_ui = first_tab_frame;
                                            } else {
                                                let is_native = !matches!(
                                                    frame,
                                                    FrameDelivery::SoftwareDirtyRects { .. }
                                                );
                                                let mut rendered_guard = rendered_tab_shared
                                                    .lock()
                                                    .unwrap_or_else(|p| p.into_inner());
                                                let same_tab = rendered_guard.as_deref()
                                                    == Some(evt_tab.as_str());
                                                let same_mode =
                                                    last_notified_use_native == Some(is_native);
                                                if same_tab && same_mode && !first_tab_frame {
                                                    should_push_to_ui = false;
                                                } else {
                                                    *rendered_guard = Some(evt_tab.clone());
                                                    last_notified_use_native = Some(is_native);
                                                }
                                            }
                                        }
                                        BrowserEvent::PopupUpdated {
                                            tab_id: evt_tab,
                                            popup,
                                        } => {
                                            let is_active = active_tab_shared
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner())
                                                .as_str()
                                                == evt_tab.as_str();
                                            if !is_active {
                                                should_push_to_ui = false;
                                            } else {
                                                if popup.visible
                                                    && let Some(key) = popup.shm_key.as_deref()
                                                    && let Ok(rgba) = read_shm_frame(&fdir, key)
                                                {
                                                    let pw = if popup.pixel_width > 0 {
                                                        popup.pixel_width
                                                    } else {
                                                        popup.rect[2].max(1) as u32
                                                    };
                                                    let ph = if popup.pixel_height > 0 {
                                                        popup.pixel_height
                                                    } else {
                                                        popup.rect[3].max(1) as u32
                                                    };
                                                    let expected_len = (pw as usize)
                                                        .checked_mul(ph as usize)
                                                        .and_then(|n| n.checked_mul(4));
                                                    if expected_len == Some(rgba.len())
                                                        && !rgba.is_empty()
                                                    {
                                                        popup_pixels.update_rects(
                                                            pw,
                                                            ph,
                                                            &rgba,
                                                            &[[0, 0, pw, ph]],
                                                        );
                                                    }
                                                }
                                                let layout_sig = (
                                                    evt_tab.clone(),
                                                    popup.visible,
                                                    popup.rect,
                                                );
                                                if popup.visible
                                                    && last_popup_layout.as_ref()
                                                        == Some(&layout_sig)
                                                {
                                                    should_push_to_ui = false;
                                                } else {
                                                    last_popup_layout = Some(layout_sig);
                                                }
                                            }
                                        }
                                        BrowserEvent::CdpEvent { .. }
                                        | BrowserEvent::CdpResult { .. }
                                        | BrowserEvent::AgentControlResult { .. }
                                        | BrowserEvent::WorkbenchReturned { .. }
                                        | BrowserEvent::DiagnosticsUpdated {
                                            request_id: Some(_),
                                            ..
                                        } => {
                                            should_push_to_ui = false;
                                        }
                                        BrowserEvent::CursorChanged { tab_id: evt_tab, .. }
                                        | BrowserEvent::ImeCursorRectChanged {
                                            tab_id: evt_tab,
                                            ..
                                        }
                                        | BrowserEvent::TargetHighlightChanged {
                                            tab_id: evt_tab,
                                            ..
                                        }
                                        | BrowserEvent::DiagnosticsUpdated {
                                            tab_id: evt_tab,
                                            request_id: None,
                                            ..
                                        }
                                        | BrowserEvent::DownloadUpdated {
                                            tab_id: evt_tab,
                                            ..
                                        } => {
                                            let is_active = active_tab_shared
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner())
                                                .as_str()
                                                == evt_tab.as_str();
                                            if !is_active {
                                                should_push_to_ui = false;
                                            }
                                        }
                                        _ => {}
                                    }
                                    if should_push_to_ui {
                                        push_event(&pending, evt, wake.as_ref());
                                    }
                                }
                                else => break,
                            }
                        }

                        if !clean_shutdown {
                            push_event(
                                &pending,
                                BrowserEvent::Error {
                                    tab_id: None,
                                    message: "内置浏览器引擎连接已断开".to_owned(),
                                },
                                wake.as_ref(),
                            );
                        }
                        if (explicit_shutdown || !clean_shutdown)
                            && let Some(mut ch) = owned_child.take()
                        {
                            drop(ch.kill());
                            drop(ch.wait());
                        }
                    });
                }),
        );
    }

    #[must_use]
    pub fn effective_homepage(&self) -> String {
        let trimmed = self.default_homepage.trim();
        if trimmed.is_empty() {
            "https://www.baidu.com".to_owned()
        } else {
            crate::ui::workbench::normalize_browser_url(trimmed)
        }
    }

    #[must_use]
    pub fn profile_kind(&self) -> BrowserProfileKind {
        if let Some(thread_slug) = &self.bot_profile {
            return BrowserProfileKind::IsolatedThread {
                thread_slug: thread_slug.clone(),
            };
        }
        if self.shared_profile {
            BrowserProfileKind::UserShared
        } else {
            BrowserProfileKind::IsolatedMemory
        }
    }

    pub fn use_bot_profile(
        &mut self,
        bot: &pigcode_protocol::BotId,
        thread: &pigcode_protocol::ThreadId,
    ) {
        self.bot_profile = Some(pigcode_protocol::bots::bot_browser_profile(bot));
        self.bot_thread = Some(thread.0.clone());
        self.shared_profile = false;
        self.tab_id = pigcode_protocol::bots::assistant_browser_tab(&thread.0);
        self.open_tabs.clear();
        *self
            .active_tab_shared
            .lock()
            .unwrap_or_else(|err| err.into_inner()) = self.tab_id.clone();
    }

    pub fn send(&self, cmd: BrowserCommand) {
        if let Some(tx) = &self.cmd_tx {
            drop(tx.send(cmd));
        }
    }

    pub fn navigate(&mut self, url: &str) {
        self.url = url.to_owned();
        self.is_loading = true;
        if self.recording {
            self.flush_recorded_typing();
            self.recorded_steps.push(RecordedAction::Navigate {
                url: url.to_owned(),
            });
        }
        if self.cmd_tx.is_none() {
            self.ensure_connected(url);
        } else {
            self.send(BrowserCommand::Navigate {
                tab_id: self.tab_id.clone(),
                url: url.to_owned(),
            });
        }
    }

    /// Toggles Record & Replay mode; stopping compiles captured actions into an RFC 05 `SKILL.md`.
    pub fn toggle_recording(&mut self) -> Option<Result<String, String>> {
        if !self.recording {
            self.recording = true;
            self.recorded_start_url = Some(self.url.clone());
            self.recorded_steps.clear();
            self.pending_typed_text.clear();
            self.compiled_skill = None;
            self.skill_drawer_open = false;
            self.last_saved_skill_path = None;
            return None;
        }

        self.flush_recorded_typing();
        self.recording = false;
        let host_slug = extract_host_slug(&self.url);
        let title = if self.title.trim().is_empty() || self.title == "内置浏览器" {
            format!("Browser Workflow ({host_slug})")
        } else {
            self.title.clone()
        };
        let session = RecordingSession {
            slug: format!("browser-{host_slug}"),
            display_name: title,
            description: format!("在 Pigcode 内置浏览器中录制的自动化流程（{}）", self.url),
            start_url: self.recorded_start_url.clone(),
            steps: self.recorded_steps.clone(),
        };
        match compile_recording_to_skill_md(&session) {
            Ok(draft) => {
                let slug = draft.slug.clone();
                self.compiled_skill = Some(draft);
                self.skill_drawer_open = true;
                Some(Ok(slug))
            }
            Err(err) => Some(Err(err)),
        }
    }

    /// Saves the compiled `SKILL.md` into `<profile_dir>/skills/<slug>/SKILL.md`.
    pub fn save_compiled_skill_to_profile(&mut self) -> Result<PathBuf, String> {
        let Some(draft) = self.compiled_skill.as_ref() else {
            return Err("暂无可保存的录制 Skill".to_owned());
        };
        let profile_dir = self
            .profile_dir
            .clone()
            .unwrap_or_else(resolve_active_profile_dir);
        let dir = profile_dir.join("skills").join(&draft.slug);
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建技能目录失败: {e}"))?;
        let path = dir.join("SKILL.md");
        std::fs::write(&path, &draft.markdown).map_err(|e| format!("写入 SKILL.md 失败: {e}"))?;
        self.last_saved_skill_path = Some(path.clone());
        Ok(path)
    }

    fn flush_recorded_typing(&mut self) {
        if !self.recording || self.pending_typed_text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending_typed_text);
        let lower_url = self.url.to_ascii_lowercase();
        let lower_title = self.title.to_ascii_lowercase();
        let is_sensitive = [
            "login", "signin", "sign-in", "auth", "password", "oauth", "account", "登录", "密码",
        ]
        .iter()
        .any(|kw| lower_url.contains(kw) || lower_title.contains(kw));
        self.recorded_steps.push(RecordedAction::InputText {
            field_name: "页面输入框".to_owned(),
            value: text,
            is_sensitive,
            parameter_name: (!is_sensitive).then(|| "query".to_owned()),
        });
    }

    pub fn go_back(&self) {
        self.send(BrowserCommand::GoBack {
            tab_id: self.tab_id.clone(),
        });
    }

    pub fn go_forward(&self) {
        self.send(BrowserCommand::GoForward {
            tab_id: self.tab_id.clone(),
        });
    }

    pub fn reload(&mut self) {
        self.is_loading = true;
        self.send(BrowserCommand::Reload {
            tab_id: self.tab_id.clone(),
        });
    }

    fn cancel_ime_on(&mut self, tab_id: &str) {
        if self.ime_preedit.take().is_some() {
            self.send(BrowserCommand::ForwardInput {
                tab_id: tab_id.to_owned(),
                event: InputForwardEvent::ImeCancel,
            });
        }
    }

    #[must_use]
    pub fn tab_pixels_for(&self, tab_id: &str) -> Option<Pixels> {
        {
            let guard = self.tab_pixels.lock().unwrap_or_else(|p| p.into_inner());
            if let Some((px, frames)) = guard.get(tab_id)
                && *frames > 0
            {
                return Some(px.clone());
            }
        }
        if self.tab_id == tab_id
            && self.frame_count > 0
            && self.rendered_tab_id.as_deref() == Some(tab_id)
        {
            return Some(self.pixels.clone());
        }
        None
    }

    #[must_use]
    pub fn tab_entry(&self, tab_id: &str) -> Option<&BrowserTabEntry> {
        self.open_tabs.iter().find(|t| t.tab_id == tab_id)
    }

    pub fn remove_tab_pixels(&self, tab_id: &str) {
        self.tab_pixels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(tab_id);
    }

    /// Gracefully shuts down the active CEF sidecar connection so on-disk browser data can be cleared cleanly.
    pub fn disconnect_sidecar(&mut self) {
        let active_tab = self.tab_id.clone();
        self.cancel_ime_on(&active_tab);
        if self.cmd_tx.is_some() {
            self.send(BrowserCommand::Shutdown);
        }
        self.cmd_tx = None;
        self.connected = false;
        self.is_loading = false;
        self.recording = false;
        self.focused = false;
        self.frame_count = 0;
        self.tab_pixels
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.ime_preedit = None;
        self.target_highlight = None;
        self.console_errors.clear();
        self.network_failures.clear();
        self.pending_events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        self.control_state = TabControlState::Idle;
        self.open_tabs.clear();
        self.desktop_owned_tabs.clear();
        self.clear_rendered_tab();
        self.dialogs.clear();
        self.popup_visible = false;
        self.status_message = "内置浏览器已断开连接".to_owned();
    }

    /// Opens a fresh webpage tab inside the built-in CEF browser and switches focus to it.
    pub fn open_new_webpage_tab(&mut self, initial_url: &str) {
        let prev = self.tab_id.clone();
        self.cancel_ime_on(&prev);
        let next_id = if let Some(thread) = &self.bot_thread {
            format!(
                "{}--{}",
                pigcode_protocol::bots::assistant_browser_tab(thread),
                self.next_tab_seq
            )
        } else {
            format!("workbench-browser-{}", self.next_tab_seq)
        };
        self.next_tab_seq = self.next_tab_seq.saturating_add(1);
        self.desktop_owned_tabs.insert(next_id.clone());
        self.open_tabs.push(BrowserTabEntry::new_human(
            next_id.clone(),
            "新标签页".to_owned(),
            initial_url.to_owned(),
        ));
        self.send(BrowserCommand::SetVisibility {
            tab_id: prev,
            visible: false,
        });
        self.control_state = TabControlState::Idle;
        self.tab_id = next_id.clone();
        self.responsive_mode = false;
        self.responsive_preset_menu_open = false;
        self.responsive_zoom_menu_open = false;
        self.clear_rendered_tab();
        self.sync_dialog_input();
        *self
            .active_tab_shared
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = next_id.clone();
        self.url = initial_url.to_owned();
        self.title = "新标签页".to_owned();
        self.url_sync_pending = Some(initial_url.to_owned());
        self.popup_visible = false;
        self.target_highlight = None;
        self.is_loading = true;

        if self.cmd_tx.is_none() {
            self.ensure_connected(initial_url);
        } else {
            self.send(BrowserCommand::CreateTab {
                owner_thread: self.bot_thread.clone(),
                tab_id: next_id,
                url: initial_url.to_owned(),
                profile: self.profile_kind(),
                width: self.viewport_w,
                height: self.viewport_h,
                scale_factor: self.scale_factor,
                visible: true,
                preserve_if_exists: false,
                remote_proxy: None,
            });
        }
    }

    /// Attaches (or switches focus) to an Agent-owned built-in CEF tab (`tab_id`) so both the
    /// inline chat preview card and the real Workbench Browser pane render live frames from the
    /// exact tab the Agent is driving — without reloading or clobbering the active page.
    pub fn attach_agent_tab(
        &mut self,
        tab_id: &str,
        owner_thread: Option<&str>,
        url_hint: Option<&str>,
    ) {
        let target_tab = tab_id.trim();
        if target_tab.is_empty()
            || target_tab.starts_with("local-chrome-")
            || target_tab.starts_with("managed-chrome-")
            || target_tab.starts_with("remote-cdp-")
        {
            return;
        }
        let clean_url = url_hint
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);
        let prev = self.tab_id.clone();

        let mut newly_created_agent_tab = false;
        if let Some(entry) = self
            .open_tabs
            .iter_mut()
            .find(|entry| entry.tab_id == target_tab)
        {
            entry.agent_owned = true;
            if let Some(ref u) = clean_url
                && (entry.url.is_empty() || entry.url == "about:blank")
            {
                entry.url = u.clone();
            }
        } else {
            let can_replace_placeholder = self.open_tabs.len() == 1
                && matches!(
                    self.open_tabs[0].tab_id.as_str(),
                    "workbench-browser" | "workbench-browser-main"
                )
                && !self.open_tabs[0].agent_owned
                && (self.frame_count == 0
                    || self.open_tabs[0].url == "about:blank"
                    || self.open_tabs[0].url == "http://localhost:3000");
            let new_entry = BrowserTabEntry::new_agent(
                target_tab.to_owned(),
                "Agent 浏览器".to_owned(),
                clean_url
                    .clone()
                    .unwrap_or_else(|| "about:blank".to_owned()),
                TabControlState::Idle,
            );
            if can_replace_placeholder {
                let old_id = self.open_tabs[0].tab_id.clone();
                if old_id != target_tab {
                    self.remove_tab_pixels(&old_id);
                    if self.cmd_tx.is_some() {
                        self.send(BrowserCommand::CloseTab { tab_id: old_id });
                    }
                }
                self.open_tabs[0] = new_entry;
            } else {
                self.open_tabs.push(new_entry);
            }
            newly_created_agent_tab = true;
        }

        self.desktop_owned_tabs.remove(target_tab);
        if prev != target_tab {
            self.cancel_ime_on(&prev);
            self.clear_rendered_tab();
            self.target_highlight = None;
        }
        self.tab_id = target_tab.to_owned();
        if newly_created_agent_tab {
            self.control_state = TabControlState::Idle;
            self.responsive_mode = true;
            self.responsive_w = AGENT_DEFAULT_VIEWPORT_W;
            self.responsive_h = AGENT_DEFAULT_VIEWPORT_H;
            self.viewport_zoom = BrowserViewportZoom::Fit;
            self.viewport_w = AGENT_DEFAULT_VIEWPORT_W;
            self.viewport_h = AGENT_DEFAULT_VIEWPORT_H;
            self.sync_responsive_edits();
            self.refresh_responsive_layout_size();
        } else if let Some(entry) = self
            .open_tabs
            .iter()
            .find(|e| e.tab_id == target_tab)
            .cloned()
        {
            self.control_state = entry.control_state.clone();
            self.apply_entry_viewport_state(&entry);
        }
        self.sync_dialog_input();
        *self
            .active_tab_shared
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = target_tab.to_owned();
        if let Some(ref u) = clean_url
            && (prev != target_tab
                || self.url.is_empty()
                || self.url == "about:blank"
                || self.url == "http://localhost:3000")
        {
            self.url = u.clone();
            self.url_sync_pending = Some(u.clone());
        }
        self.popup_visible = false;

        if self.cmd_tx.is_none() {
            if !cfg!(test) {
                self.ensure_connected_with_owner(
                    clean_url.as_deref().unwrap_or("about:blank"),
                    owner_thread.map(ToOwned::to_owned),
                );
            }
            return;
        }

        if prev != target_tab
            && !self
                .open_tabs
                .iter()
                .any(|entry| entry.tab_id == prev && entry.agent_owned)
        {
            self.send(BrowserCommand::SetVisibility {
                tab_id: prev,
                visible: false,
            });
        }
        self.send(BrowserCommand::CreateTab {
            owner_thread: owner_thread.map(ToOwned::to_owned),
            tab_id: target_tab.to_owned(),
            url: clean_url.unwrap_or_else(|| "about:blank".to_owned()),
            profile: self.profile_kind(),
            width: self.viewport_w,
            height: self.viewport_h,
            scale_factor: self.scale_factor,
            visible: true,
            preserve_if_exists: true,
            remote_proxy: None,
        });
        self.send(BrowserCommand::SetVisibility {
            tab_id: target_tab.to_owned(),
            visible: true,
        });
        self.send(BrowserCommand::ListTabs);
    }

    /// Registers an Agent-owned CEF tab for live in-app floating preview frame updates without
    /// changing the currently focused Workbench Browser tab (`self.tab_id`), IME state, or
    /// visibility of the tab the user is inspecting in Workbench.
    pub fn observe_agent_tab(
        &mut self,
        tab_id: &str,
        owner_thread: Option<&str>,
        url_hint: Option<&str>,
    ) {
        let target_tab = tab_id.trim();
        if target_tab.is_empty()
            || target_tab.starts_with("local-chrome-")
            || target_tab.starts_with("managed-chrome-")
            || target_tab.starts_with("remote-cdp-")
        {
            return;
        }
        let clean_url = url_hint
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);
        if let Some(entry) = self
            .open_tabs
            .iter_mut()
            .find(|entry| entry.tab_id == target_tab)
        {
            entry.agent_owned = true;
            if let Some(ref u) = clean_url
                && (entry.url.is_empty() || entry.url == "about:blank")
            {
                entry.url = u.clone();
            }
        } else {
            self.open_tabs.push(BrowserTabEntry::new_agent(
                target_tab.to_owned(),
                "Agent 浏览器".to_owned(),
                clean_url
                    .clone()
                    .unwrap_or_else(|| "about:blank".to_owned()),
                TabControlState::Idle,
            ));
        }
        self.desktop_owned_tabs.remove(target_tab);

        if self.cmd_tx.is_none() && !cfg!(test) {
            let active_url = self.url.clone();
            self.ensure_connected(&active_url);
        }
        if self.cmd_tx.is_none() {
            return;
        }
        self.send(BrowserCommand::CreateTab {
            owner_thread: owner_thread.map(ToOwned::to_owned),
            tab_id: target_tab.to_owned(),
            url: clean_url.unwrap_or_else(|| "about:blank".to_owned()),
            profile: self.profile_kind(),
            width: AGENT_DEFAULT_VIEWPORT_W,
            height: AGENT_DEFAULT_VIEWPORT_H,
            scale_factor: self.scale_factor,
            visible: true,
            preserve_if_exists: true,
            remote_proxy: None,
        });
        self.send(BrowserCommand::SetVisibility {
            tab_id: target_tab.to_owned(),
            visible: true,
        });
        self.send(BrowserCommand::ListTabs);
    }

    /// Switches active view to another open webpage tab (`tab_id`) without reloading it.
    pub fn switch_webpage_tab(&mut self, target_id: &str) {
        if self.tab_id == target_id {
            return;
        }
        let Some(entry) = self
            .open_tabs
            .iter()
            .find(|t| t.tab_id == target_id)
            .cloned()
        else {
            return;
        };
        let prev = self.tab_id.clone();
        self.cancel_ime_on(&prev);
        self.send(BrowserCommand::SetVisibility {
            tab_id: prev,
            visible: false,
        });
        self.control_state = entry.control_state.clone();
        self.tab_id = entry.tab_id.clone();
        self.apply_entry_viewport_state(&entry);
        self.clear_rendered_tab();
        self.sync_dialog_input();
        *self
            .active_tab_shared
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = entry.tab_id.clone();
        self.url = entry.url.clone();
        self.title = entry.title;
        self.url_sync_pending = Some(entry.url);
        self.popup_visible = false;
        self.target_highlight = None;
        self.send(BrowserCommand::ResizeTab {
            tab_id: entry.tab_id.clone(),
            width: self.viewport_w,
            height: self.viewport_h,
            scale_factor: self.scale_factor,
        });
        self.send(BrowserCommand::SetVisibility {
            tab_id: entry.tab_id,
            visible: true,
        });
    }

    /// Closes a user-owned Workbench webpage tab, or detaches an Agent-owned tab back to its
    /// in-app floating preview without killing the live CEF tab or discarding its pixels.
    pub fn close_or_detach_workbench_tab(&mut self, target_id: &str) {
        let is_agent_owned = self
            .open_tabs
            .iter()
            .any(|t| t.tab_id == target_id && t.agent_owned)
            && !self.desktop_owned_tabs.contains(target_id);
        if is_agent_owned {
            if self.tab_id == target_id {
                self.cancel_ime_on(target_id);
            }
            self.send(BrowserCommand::SetVisibility {
                tab_id: target_id.to_owned(),
                visible: true,
            });
            return;
        }
        self.close_webpage_tab(target_id);
    }

    /// Closes an inner webpage tab and switches to a neighbor (always retaining at least one tab).
    pub fn close_webpage_tab(&mut self, target_id: &str) {
        self.dialogs.remove(target_id);
        if self.open_tabs.len() <= 1 {
            return;
        }
        let Some(idx) = self.open_tabs.iter().position(|t| t.tab_id == target_id) else {
            return;
        };
        self.desktop_owned_tabs.remove(target_id);
        self.remove_tab_pixels(target_id);
        if self.tab_id == target_id {
            self.cancel_ime_on(target_id);
        }
        self.send(BrowserCommand::CloseTab {
            tab_id: target_id.to_owned(),
        });
        self.open_tabs.remove(idx);
        if self.tab_id == target_id {
            let next_idx = idx.min(self.open_tabs.len().saturating_sub(1));
            let next_id = self.open_tabs[next_idx].tab_id.clone();
            self.switch_webpage_tab(&next_id);
        }
    }

    pub fn toggle_profile(&mut self) {
        if self.bot_profile.is_some() {
            return;
        }
        let active_tab = self.tab_id.clone();
        self.cancel_ime_on(&active_tab);
        self.shared_profile = !self.shared_profile;
        let url = self.url.clone();
        self.clear_rendered_tab();
        self.send(BrowserCommand::CloseTab {
            tab_id: self.tab_id.clone(),
        });
        self.send(BrowserCommand::CreateTab {
            owner_thread: None,
            tab_id: self.tab_id.clone(),
            url,
            profile: self.profile_kind(),
            width: self.viewport_w,
            height: self.viewport_h,
            scale_factor: self.scale_factor,
            visible: true,
            preserve_if_exists: false,
            remote_proxy: None,
        });
    }

    /// Switches ownership between `AgentControlled` / `AwaitingHumanTakeover` and `HumanTakenOver`
    /// (`Take over` / `Return control` bar).
    pub fn take_over(&mut self) {
        let tid = match &self.control_state {
            TabControlState::AgentControlled { thread_id, .. }
            | TabControlState::AwaitingHumanTakeover { thread_id, .. }
            | TabControlState::HumanTakenOver { thread_id } => thread_id.clone(),
            TabControlState::Idle => "manual".to_owned(),
        };
        let next = TabControlState::HumanTakenOver { thread_id: tid };
        self.send(BrowserCommand::SetControlState {
            tab_id: self.tab_id.clone(),
            state: next,
        });
    }

    fn sync_dialog_input(&mut self) {
        let active = self.dialogs.get(&self.tab_id);
        let id = active.map(|state| state.id);
        if self.editing_dialog != id {
            self.dialog_input
                .replace_text(active.map_or("", |s| s.default_prompt.as_str()));
            self.editing_dialog = id;
        }
    }
    pub fn reply_to_dialog(&self, id: u64, accept: bool) {
        if let Some(dialog) = self.dialogs.get(&self.tab_id).filter(|d| d.id == id) {
            self.send(BrowserCommand::ReplyToDialog {
                tab_id: self.tab_id.clone(),
                dialog_id: id,
                accept,
                prompt_text: (accept && dialog.kind == "prompt")
                    .then(|| self.dialog_input.text.clone()),
            });
        }
    }

    pub fn return_control(&mut self) {
        self.target_highlight = None;
        self.send(BrowserCommand::ReturnToAgent {
            tab_id: self.tab_id.clone(),
        });
    }

    pub fn return_control_for(&mut self, tab_id: &str) {
        if self.tab_id == tab_id {
            self.target_highlight = None;
        }
        self.send(BrowserCommand::ReturnToAgent {
            tab_id: tab_id.to_owned(),
        });
    }

    /// Computes the active preview scale inside the recessed stage (`Fit to window` never upscales
    /// past 100%, keeping the preview crisp when the stage is wider than the viewport).
    #[must_use]
    pub fn effective_visual_scale(&self) -> f32 {
        if !self.responsive_mode {
            return 1.0;
        }
        match self.viewport_zoom {
            BrowserViewportZoom::Percent(pct) => (f32::from(pct) / 100.0).clamp(0.25, 2.0),
            BrowserViewportZoom::Fit => {
                let avail_w = (self.stage_w - 32.0).max(160.0);
                let avail_h = (self.stage_h - 32.0).max(120.0);
                let sx = avail_w / (self.responsive_w.max(1) as f32);
                let sy = avail_h / (self.responsive_h.max(1) as f32);
                sx.min(sy).clamp(0.15, 1.0)
            }
        }
    }

    /// Displayed logical box `[width, height]` of the browser frame on screen.
    #[must_use]
    pub fn effective_display_size(&self) -> (f32, f32) {
        if !self.responsive_mode {
            return (self.stage_w.max(120.0), self.stage_h.max(80.0));
        }
        let scale = self.effective_visual_scale();
        (
            (self.responsive_w as f32 * scale).round().max(120.0),
            (self.responsive_h as f32 * scale).round().max(80.0),
        )
    }

    /// Matching preset label for the responsive viewport toolbar trigger.
    #[must_use]
    pub fn active_viewport_preset_label(&self) -> String {
        BROWSER_VIEWPORT_PRESETS
            .iter()
            .find(|p| p.width == self.responsive_w && p.height == self.responsive_h)
            .map(|p| p.label.to_owned())
            .unwrap_or_else(|| format!("自定义 {}×{}", self.responsive_w, self.responsive_h))
    }

    fn sync_responsive_edits(&mut self) {
        if !self.responsive_w_edit.focused {
            self.responsive_w_edit
                .replace_text(self.responsive_w.to_string());
        }
        if !self.responsive_h_edit.focused {
            self.responsive_h_edit
                .replace_text(self.responsive_h.to_string());
        }
    }

    fn persist_active_viewport_to_entry(&mut self) {
        if let Some(entry) = self.open_tabs.iter_mut().find(|e| e.tab_id == self.tab_id) {
            entry.responsive_mode = self.responsive_mode;
            entry.responsive_w = self.responsive_w;
            entry.responsive_h = self.responsive_h;
            entry.viewport_zoom = self.viewport_zoom;
        }
    }

    fn apply_entry_viewport_state(&mut self, entry: &BrowserTabEntry) {
        self.responsive_mode = entry.responsive_mode;
        self.responsive_w = entry
            .responsive_w
            .clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
        self.responsive_h = entry
            .responsive_h
            .clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
        self.viewport_zoom = entry.viewport_zoom;
        self.responsive_preset_menu_open = false;
        self.responsive_zoom_menu_open = false;
        self.sync_responsive_edits();
        if self.responsive_mode {
            self.viewport_w = self.responsive_w;
            self.viewport_h = self.responsive_h;
            self.refresh_responsive_layout_size();
        } else {
            self.layout_w = self.stage_w.max(120.0);
            self.layout_h = self.stage_h.max(80.0);
            self.viewport_w =
                (self.stage_w.round() as u32).clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
            self.viewport_h =
                (self.stage_h.round() as u32).clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
        }
    }

    fn refresh_responsive_layout_size(&mut self) {
        let (dw, dh) = self.effective_display_size();
        self.layout_w = dw;
        self.layout_h = dh;
    }

    /// Toggles Free-Size / Responsive Viewport mode on the active tab.
    pub fn toggle_responsive_mode(&mut self) {
        self.responsive_preset_menu_open = false;
        self.responsive_zoom_menu_open = false;
        if self.responsive_mode {
            self.responsive_mode = false;
            self.layout_w = self.stage_w.max(120.0);
            self.layout_h = self.stage_h.max(80.0);
            let next_w =
                (self.stage_w.round() as u32).clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
            let next_h =
                (self.stage_h.round() as u32).clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
            self.viewport_w = next_w;
            self.viewport_h = next_h;
            self.persist_active_viewport_to_entry();
            self.send(BrowserCommand::ResizeTab {
                tab_id: self.tab_id.clone(),
                width: next_w,
                height: next_h,
                scale_factor: self.scale_factor,
            });
        } else {
            self.responsive_mode = true;
            self.viewport_zoom = BrowserViewportZoom::Fit;
            self.responsive_w = self
                .responsive_w
                .clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
            self.responsive_h = self
                .responsive_h
                .clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
            self.viewport_w = self.responsive_w;
            self.viewport_h = self.responsive_h;
            self.sync_responsive_edits();
            self.refresh_responsive_layout_size();
            self.persist_active_viewport_to_entry();
            self.send(BrowserCommand::ResizeTab {
                tab_id: self.tab_id.clone(),
                width: self.responsive_w,
                height: self.responsive_h,
                scale_factor: self.scale_factor,
            });
        }
    }

    /// Applies an explicit logical CSS viewport (`320..3840 × 320..2160`) and enables responsive mode.
    pub fn set_responsive_viewport(&mut self, width: u32, height: u32) {
        let next_w = width.clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
        let next_h = height.clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
        self.responsive_mode = true;
        self.responsive_w = next_w;
        self.responsive_h = next_h;
        self.responsive_preset_menu_open = false;
        self.responsive_w_edit.replace_text(next_w.to_string());
        self.responsive_h_edit.replace_text(next_h.to_string());
        self.refresh_responsive_layout_size();
        self.persist_active_viewport_to_entry();
        if (self.viewport_w, self.viewport_h) != (next_w, next_h) {
            self.viewport_w = next_w;
            self.viewport_h = next_h;
            self.send(BrowserCommand::ResizeTab {
                tab_id: self.tab_id.clone(),
                width: next_w,
                height: next_h,
                scale_factor: self.scale_factor,
            });
        }
    }

    pub fn set_viewport_zoom(&mut self, zoom: BrowserViewportZoom) {
        self.viewport_zoom = zoom;
        self.responsive_zoom_menu_open = false;
        self.refresh_responsive_layout_size();
        self.persist_active_viewport_to_entry();
    }

    pub fn commit_responsive_dimension_edits(&mut self) {
        let parsed_w = self
            .responsive_w_edit
            .text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| (BROWSER_VIEWPORT_MIN_W..=BROWSER_VIEWPORT_MAX_W).contains(v));
        let parsed_h = self
            .responsive_h_edit
            .text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|v| (BROWSER_VIEWPORT_MIN_H..=BROWSER_VIEWPORT_MAX_H).contains(v));
        let w = parsed_w.unwrap_or(self.responsive_w);
        let h = parsed_h.unwrap_or(self.responsive_h);
        self.set_responsive_viewport(w, h);
    }

    /// Handles pointer drag on the right/bottom/corner responsive viewport resize handles.
    pub fn drag_responsive_handle(
        &mut self,
        axis: ResponsiveResizeAxis,
        dx: f32,
        dy: f32,
        phase: Phase,
    ) {
        if !self.responsive_mode {
            return;
        }
        match phase {
            Phase::Down => {
                let scale = self.effective_visual_scale().max(0.15);
                self.responsive_drag_origin = Some((self.responsive_w, self.responsive_h, scale));
            }
            Phase::Move | Phase::Up => {
                let (ow, oh, scale) = self.responsive_drag_origin.unwrap_or((
                    self.responsive_w,
                    self.responsive_h,
                    self.effective_visual_scale().max(0.15),
                ));
                let next_w = match axis {
                    ResponsiveResizeAxis::Right | ResponsiveResizeAxis::Corner => {
                        ((ow as f32 + dx / scale).round() as i32)
                            .clamp(BROWSER_VIEWPORT_MIN_W as i32, BROWSER_VIEWPORT_MAX_W as i32)
                            as u32
                    }
                    ResponsiveResizeAxis::Bottom => ow,
                };
                let next_h = match axis {
                    ResponsiveResizeAxis::Bottom | ResponsiveResizeAxis::Corner => {
                        ((oh as f32 + dy / scale).round() as i32)
                            .clamp(BROWSER_VIEWPORT_MIN_H as i32, BROWSER_VIEWPORT_MAX_H as i32)
                            as u32
                    }
                    ResponsiveResizeAxis::Right => oh,
                };
                if matches!(phase, Phase::Up) {
                    self.responsive_drag_origin = None;
                }
                self.set_responsive_viewport(next_w, next_h);
            }
        }
    }

    pub fn handle_layout(&mut self, rect: [f32; 4]) {
        if rect[2] < 120.0 || rect[3] < 80.0 {
            return;
        }
        self.stage_w = rect[2];
        self.stage_h = rect[3];
        if self.responsive_mode {
            // In free-size mode, CEF keeps its logical CSS viewport (`1280×720` etc.) while the
            // host stage scales the rendered surface smoothly via Fit/percentage zoom.
            self.refresh_responsive_layout_size();
            if (self.viewport_w, self.viewport_h) != (self.responsive_w, self.responsive_h) {
                self.viewport_w = self.responsive_w;
                self.viewport_h = self.responsive_h;
                self.send(BrowserCommand::ResizeTab {
                    tab_id: self.tab_id.clone(),
                    width: self.responsive_w,
                    height: self.responsive_h,
                    scale_factor: self.scale_factor,
                });
            }
            return;
        }
        self.layout_w = rect[2];
        self.layout_h = rect[3];
        let next_w = (rect[2].round() as u32).clamp(BROWSER_VIEWPORT_MIN_W, BROWSER_VIEWPORT_MAX_W);
        let next_h = (rect[3].round() as u32).clamp(BROWSER_VIEWPORT_MIN_H, BROWSER_VIEWPORT_MAX_H);
        if (next_w, next_h) == (self.viewport_w, self.viewport_h) {
            return;
        }
        self.viewport_w = next_w;
        self.viewport_h = next_h;
        self.send(BrowserCommand::ResizeTab {
            tab_id: self.tab_id.clone(),
            width: next_w,
            height: next_h,
            scale_factor: self.scale_factor,
        });
    }

    /// Synchronizes canvas focus with Rune focus transitions and cancels stale IME composition on blur.
    pub fn handle_focus_change(&mut self, focused: bool) {
        let changed = self.focused != focused;
        self.focused = focused;
        if !focused {
            let had_preedit = self.ime_preedit.take().is_some();
            if changed || had_preedit {
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::ImeCancel,
                });
            }
        }
        if changed {
            self.send(BrowserCommand::ForwardInput {
                tab_id: self.tab_id.clone(),
                event: InputForwardEvent::Focus { focused },
            });
        }
    }

    pub fn handle_pointer_move(&mut self, ev: PointerEvent, mods: Mods) {
        let (x, y) = self.map_pointer_coords(ev.x, ev.y);
        self.last_mouse_x = x;
        self.last_mouse_y = y;
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseMove {
                x,
                y,
                mouse_leave: false,
                modifiers: cef_modifiers(mods, false),
            },
        });
    }

    pub fn handle_drag(&mut self, drag: &Drag, mods: Mods) {
        match drag.phase {
            Phase::Down => {
                self.handle_focus_change(true);
                let (x, y) = self.map_pointer_coords(drag.start_x, drag.start_y);
                self.last_mouse_x = x;
                self.last_mouse_y = y;
                if self.recording {
                    self.flush_recorded_typing();
                    self.recorded_steps.push(RecordedAction::ClickElement {
                        role: "interactive".to_owned(),
                        name: format!("元素({:.0},{:.0})", x.round(), y.round()),
                        selector_hint: Some(format!(
                            "viewport_pt:{:.0},{:.0}",
                            x.round(),
                            y.round()
                        )),
                    });
                }
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseClick {
                        x,
                        y,
                        button: "left".to_owned(),
                        pressed: true,
                        click_count: drag.clicks.clamp(1, 3) as u8,
                        modifiers: cef_modifiers(mods, true),
                    },
                });
            }
            Phase::Move => {
                let (x, y) = self.map_pointer_coords(drag.x, drag.y);
                self.last_mouse_x = x;
                self.last_mouse_y = y;
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseMove {
                        x,
                        y,
                        mouse_leave: false,
                        modifiers: cef_modifiers(mods, true),
                    },
                });
            }
            Phase::Up => {
                let (x, y) = self.map_pointer_coords(drag.x, drag.y);
                self.last_mouse_x = x;
                self.last_mouse_y = y;
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseClick {
                        x,
                        y,
                        button: "left".to_owned(),
                        pressed: false,
                        click_count: 1,
                        modifiers: cef_modifiers(mods, false),
                    },
                });
            }
        }
    }

    pub fn handle_secondary_click(&mut self, mods: Mods) {
        self.handle_focus_change(true);
        let x = self.last_mouse_x;
        let y = self.last_mouse_y;
        let modifiers = cef_modifiers(mods, false);
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseClick {
                x,
                y,
                button: "right".to_owned(),
                pressed: true,
                click_count: 1,
                modifiers,
            },
        });
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseClick {
                x,
                y,
                button: "right".to_owned(),
                pressed: false,
                click_count: 1,
                modifiers,
            },
        });
    }

    pub fn handle_wheel(&self, wheel: WheelEvent, mods: Mods) -> bool {
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseWheel {
                x: self.last_mouse_x,
                y: self.last_mouse_y,
                delta_x: wheel.dx * 2.0,
                delta_y: wheel.dy * 2.0,
                modifiers: cef_modifiers(mods, false),
            },
        });
        true
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.focused {
            return false;
        }
        // While CJK IME preedit is active, suppress character and editing/navigation keys so
        // Backspace/arrows/Enter/Escape operate strictly on the IME candidate session rather than
        // leaking into the webpage DOM.
        if self.ime_preedit.is_some()
            && matches!(
                ev.key,
                Key::Text(_)
                    | Key::Backspace
                    | Key::Delete
                    | Key::Up
                    | Key::Down
                    | Key::Left
                    | Key::Right
                    | Key::Home
                    | Key::End
                    | Key::Tab
                    | Key::Enter
                    | Key::Escape
            )
        {
            return true;
        }
        let cef_mods = cef_modifiers(ev.mods, false);

        // Rune dispatches primary shortcuts (Cmd on macOS, Ctrl on Windows/Linux) as
        // `Key::Command(ch)` — also accept `Key::Text(s)` when `ev.mods.cmd` is set WITHOUT Alt
        // (so Windows `AltGr` = Ctrl+Alt international characters are never hijacked as shortcuts).
        let shortcut_char = if ev.mods.alt {
            None
        } else {
            match &ev.key {
                Key::Command(ch) => Some(ch.to_ascii_lowercase()),
                Key::Text(s) if ev.mods.cmd => {
                    let mut chars = s.chars();
                    match (chars.next(), chars.next()) {
                        (Some(ch), None) => Some(ch.to_ascii_lowercase()),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        if let Some(ch) = shortcut_char {
            match ch {
                'r' if !ev.mods.shift => {
                    self.reload();
                    return true;
                }
                'l' if !ev.mods.shift => {
                    self.handle_focus_change(false);
                    tx.focus("wb-browser-url-input", true);
                    return true;
                }
                '[' if !ev.mods.shift => {
                    self.go_back();
                    return true;
                }
                ']' if !ev.mods.shift => {
                    self.go_forward();
                    return true;
                }
                't' if !ev.mods.shift => {
                    let home = self.effective_homepage();
                    self.open_new_webpage_tab(&home);
                    return true;
                }
                'a' | 'c' | 'v' | 'x' if !ev.mods.shift => {
                    self.send(BrowserCommand::ForwardInput {
                        tab_id: self.tab_id.clone(),
                        event: InputForwardEvent::PhysicalKey {
                            dom_code: ch.to_string(),
                            pressed: true,
                            repeat: false,
                            modifiers: cef_mods,
                            text: None,
                        },
                    });
                    return true;
                }
                'z' => {
                    self.send(BrowserCommand::ForwardInput {
                        tab_id: self.tab_id.clone(),
                        event: InputForwardEvent::PhysicalKey {
                            dom_code: ch.to_string(),
                            pressed: true,
                            repeat: false,
                            modifiers: cef_mods,
                            text: None,
                        },
                    });
                    return true;
                }
                _ => return false,
            }
        }

        // Preserve printable text for macOS Option (`Alt` without `Cmd`/`Ctrl`) and Windows/Linux
        // AltGr (`Ctrl+Alt` without `Logo`), suppressing `text` only for non-AltGr control chords.
        let is_altgr = !cfg!(target_os = "macos") && ev.mods.ctrl && ev.mods.alt && !ev.mods.logo;
        let is_macos_option_char = cfg!(target_os = "macos")
            && ev.mods.alt
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.logo;
        let suppress_text = if is_altgr || is_macos_option_char {
            false
        } else {
            ev.mods.ctrl || ev.mods.alt || ev.mods.logo || ev.mods.cmd
        };
        let (dom_code, text) = match &ev.key {
            Key::Enter => ("Enter".to_owned(), None),
            Key::Backspace => ("Backspace".to_owned(), None),
            Key::Tab => ("Tab".to_owned(), None),
            Key::Escape => ("Escape".to_owned(), None),
            Key::Up => ("ArrowUp".to_owned(), None),
            Key::Down => ("ArrowDown".to_owned(), None),
            Key::Left => ("ArrowLeft".to_owned(), None),
            Key::Right => ("ArrowRight".to_owned(), None),
            Key::Delete => ("Delete".to_owned(), None),
            Key::Home => ("Home".to_owned(), None),
            Key::End => ("End".to_owned(), None),
            Key::PageUp => ("PageUp".to_owned(), None),
            Key::PageDown => ("PageDown".to_owned(), None),
            Key::Text(s) => (s.clone(), (!suppress_text).then(|| s.clone())),
            _ => return false,
        };
        if self.recording {
            if let Some(txt) = &text {
                self.pending_typed_text.push_str(txt);
            } else if matches!(dom_code.as_str(), "Enter" | "Tab" | "Escape") {
                self.flush_recorded_typing();
                self.recorded_steps.push(RecordedAction::PressKey {
                    key: dom_code.clone(),
                });
            }
        }
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::PhysicalKey {
                dom_code,
                pressed: true,
                repeat: false,
                modifiers: cef_mods,
                text,
            },
        });
        true
    }

    /// Routes window-level Rune `App::on_ime` events to Sidecar CEF IME handlers.
    pub fn handle_ime(&mut self, ime: &Ime) -> bool {
        if !self.focused {
            return false;
        }
        match ime {
            Ime::Preedit(text, range, _) => {
                if text.is_empty() {
                    if self.ime_preedit.take().is_some() {
                        self.send(BrowserCommand::ForwardInput {
                            tab_id: self.tab_id.clone(),
                            event: InputForwardEvent::ImeCancel,
                        });
                    }
                    return true;
                }
                self.ime_preedit = Some(text.clone());
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::ImePreedit {
                        text: text.clone(),
                        cursor_range: *range,
                    },
                });
                true
            }
            Ime::Commit(text) => {
                self.ime_preedit = None;
                if self.recording && !text.is_empty() {
                    self.pending_typed_text.push_str(text);
                }
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::ImeCommit { text: text.clone() },
                });
                true
            }
            Ime::Disabled => {
                self.ime_preedit = None;
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::ImeCancel,
                });
                true
            }
            _ => false,
        }
    }

    /// Drains queued Sidecar events on UI poll tick; returns `true` when UI state changed.
    pub fn poll_updates(&mut self) -> bool {
        let mut drained = Vec::new();
        {
            let mut guard = self
                .pending_events
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            while let Some(evt) = guard.pop_front() {
                drained.push(evt);
            }
        }
        if drained.is_empty() {
            return false;
        }
        let mut changed = false;
        for evt in drained {
            match evt {
                BrowserEvent::JavascriptDialog { tab_id, dialog } => {
                    if let Some(dialog) = dialog {
                        self.dialogs.insert(tab_id, dialog);
                    } else {
                        self.dialogs.remove(&tab_id);
                    }
                    self.sync_dialog_input();
                    changed = true;
                }
                BrowserEvent::EngineReady {
                    cef_runtime_linked, ..
                } => {
                    self.connected = true;
                    self.cef_runtime_linked = cef_runtime_linked;
                    self.status_message = if cef_runtime_linked {
                        "Chromium (CEF 156 OSR) 已连接（零端口 CDP）".to_owned()
                    } else {
                        "内置 OSR 浏览器已连接（零端口 CDP）".to_owned()
                    };
                    changed = true;
                }
                BrowserEvent::FrameReady { tab_id, frame } => {
                    self.connected = true;
                    if self.status_message == "正在连接内置浏览器引擎…" {
                        self.status_message = "Chromium (CEF 156) 已就绪".to_owned();
                    }
                    if tab_id == self.tab_id {
                        self.frame_count = self.frame_count.saturating_add(1);
                        self.rendered_tab_id = Some(tab_id);
                        self.use_native_surface =
                            !matches!(frame, FrameDelivery::SoftwareDirtyRects { .. });
                    }
                    changed = true;
                }
                BrowserEvent::PopupUpdated { tab_id, popup } => {
                    if tab_id == self.tab_id {
                        self.popup_visible = popup.visible;
                        self.popup_rect = popup.rect;
                        changed = true;
                    }
                }
                BrowserEvent::CursorChanged {
                    tab_id,
                    cursor_name,
                } => {
                    if tab_id == self.tab_id && self.cursor_name != cursor_name {
                        self.cursor_name = cursor_name;
                        changed = true;
                    }
                }
                BrowserEvent::ImeCursorRectChanged { tab_id, rect } => {
                    if tab_id == self.tab_id && self.ime_cursor != rect {
                        self.ime_cursor = rect;
                        changed = true;
                    }
                }
                BrowserEvent::NavigationStateChanged {
                    tab_id,
                    url,
                    title,
                    can_go_back,
                    can_go_forward,
                    is_loading,
                } => {
                    if !browser_tab_in_pane(self.bot_thread.as_deref(), &tab_id) {
                        continue;
                    }
                    if !self.open_tabs.iter().any(|entry| entry.tab_id == tab_id) {
                        // Auto-reuse the initial unused placeholder tab so opening an Agent
                        // page does not spawn a redundant second tab with a dead blank tab.
                        let can_replace_placeholder = self.open_tabs.len() == 1
                            && matches!(
                                self.open_tabs[0].tab_id.as_str(),
                                "workbench-browser" | "workbench-browser-main"
                            )
                            && !self.open_tabs[0].agent_owned
                            && (self.open_tabs[0].url == "about:blank"
                                || self.open_tabs[0].url == "http://localhost:3000"
                                || self.frame_count == 0);
                        if can_replace_placeholder {
                            let old_id = self.open_tabs[0].tab_id.clone();
                            self.open_tabs[0].tab_id = tab_id.clone();
                            self.open_tabs[0].title = title.clone();
                            self.open_tabs[0].url = url.clone();
                            if self.tab_id == old_id {
                                self.tab_id = tab_id.clone();
                            }
                        } else {
                            self.open_tabs.push(BrowserTabEntry::new_human(
                                tab_id.clone(),
                                title.clone(),
                                url.clone(),
                            ));
                        }
                    }
                    if let Some(entry) = self.open_tabs.iter_mut().find(|t| t.tab_id == tab_id) {
                        if !url.is_empty() {
                            entry.url = url.clone();
                        }
                        if !title.is_empty() {
                            entry.title = title.clone();
                        }
                    }
                    if tab_id == self.tab_id {
                        if !url.is_empty() && url != self.url {
                            self.url_sync_pending = Some(url.clone());
                        }
                        self.url = url;
                        self.title = title;
                        self.can_go_back = can_go_back;
                        self.can_go_forward = can_go_forward;
                        self.is_loading = is_loading;
                    }
                    changed = true;
                }
                BrowserEvent::ControlStateChanged { tab_id, state } => {
                    if let Some(entry) = self
                        .open_tabs
                        .iter_mut()
                        .find(|entry| entry.tab_id == tab_id)
                    {
                        entry.agent_owned |= matches!(
                            state,
                            TabControlState::AgentControlled { .. }
                                | TabControlState::AwaitingHumanTakeover { .. }
                        );
                        entry.control_state = state.clone();
                    }
                    if self.tab_id == tab_id {
                        self.control_state = state;
                    }
                    changed = true;
                }
                BrowserEvent::DiagnosticsUpdated {
                    tab_id,
                    delta,
                    request_id: None,
                } => {
                    if tab_id == self.tab_id && !delta.is_empty() {
                        for e in delta.console_errors {
                            if self.console_errors.len() >= MAX_UI_DIAGNOSTICS {
                                self.console_errors.pop_front();
                            }
                            self.console_errors.push_back(e);
                        }
                        for n in delta.network_failures {
                            if self.network_failures.len() >= MAX_UI_DIAGNOSTICS {
                                self.network_failures.pop_front();
                            }
                            self.network_failures.push_back(n);
                        }
                        changed = true;
                    }
                }
                BrowserEvent::TargetHighlightChanged {
                    tab_id,
                    rect,
                    label,
                } => {
                    if tab_id == self.tab_id {
                        self.target_highlight = rect.map(|r| (r, label));
                        changed = true;
                    }
                }
                BrowserEvent::Error { tab_id, message } => {
                    if tab_id.is_none() {
                        self.connected = false;
                        self.cmd_tx = None;
                        self.is_loading = false;
                        self.status_message = message;
                        changed = true;
                    } else if tab_id.as_deref() == Some(self.tab_id.as_str()) {
                        self.is_loading = false;
                        self.status_message = message;
                        changed = true;
                    }
                }
                BrowserEvent::TabList { tabs } => {
                    for tab in tabs {
                        if !browser_tab_in_pane(self.bot_thread.as_deref(), &tab.tab_id)
                            || self
                                .bot_thread
                                .as_ref()
                                .map_or(tab.owner_thread.is_none(), |thread| {
                                    tab.owner_thread.as_ref() != Some(thread)
                                })
                        {
                            continue;
                        }
                        if let Some(entry) =
                            self.open_tabs.iter_mut().find(|e| e.tab_id == tab.tab_id)
                        {
                            entry.agent_owned = true;
                            entry.control_state = tab.control_state.clone();
                        } else {
                            self.open_tabs.push(BrowserTabEntry::new_agent(
                                tab.tab_id.clone(),
                                tab.title,
                                tab.url,
                                tab.control_state.clone(),
                            ));
                        }
                        if self.tab_id == tab.tab_id {
                            self.control_state = tab.control_state;
                        }
                        changed = true;
                    }
                }
                BrowserEvent::DownloadUpdated { tab_id, download } => {
                    if tab_id == self.tab_id {
                        if download.state == "completed" {
                            self.status_message =
                                format!("已下载：{}", download.suggested_filename);
                            changed = true;
                        } else if download.state == "in_progress" {
                            self.status_message =
                                format!("正在下载：{}", download.suggested_filename);
                            changed = true;
                        }
                    }
                }
                BrowserEvent::DiagnosticsUpdated { .. }
                | BrowserEvent::CdpResult { .. }
                | BrowserEvent::WorkbenchReturned { .. }
                | BrowserEvent::AgentControlResult { .. }
                | BrowserEvent::CdpEvent { .. } => {}
            }
        }
        changed
    }

    #[must_use]
    pub fn rune_cursor(&self) -> Cursor {
        match self.cursor_name.as_str() {
            "pointer" => Cursor::Pointer,
            "text" => Cursor::Text,
            "grab" => Cursor::Grab,
            "grabbing" => Cursor::Grabbing,
            _ => Cursor::Default,
        }
    }

    #[must_use]
    pub fn diagnostic_error_count(&self) -> usize {
        self.console_errors.len() + self.network_failures.len()
    }
}

impl Drop for BrowserPaneState {
    fn drop(&mut self) {
        // Only close tabs owned by the Desktop UI; never broadcast a global `Shutdown` on drop
        // so background Host Agent tabs keep running on the shared CEF sidecar.
        if let Some(tx) = self.cmd_tx.take() {
            for tab_id in self.desktop_owned_tabs.drain() {
                drop(tx.send(BrowserCommand::CloseTab { tab_id }));
            }
        }
    }
}

fn cef_modifiers(mods: Mods, left_down: bool) -> u32 {
    let mut flags: u32 = 0;
    if mods.shift {
        flags |= 1 << 1; // EVENTFLAG_SHIFT_DOWN
    }
    if mods.ctrl || (!cfg!(target_os = "macos") && mods.cmd) {
        flags |= 1 << 2; // EVENTFLAG_CONTROL_DOWN
    }
    if mods.alt {
        flags |= 1 << 3; // EVENTFLAG_ALT_DOWN
    }
    if left_down {
        flags |= 1 << 4; // EVENTFLAG_LEFT_MOUSE_BUTTON
    }
    if mods.logo || (cfg!(target_os = "macos") && mods.cmd) {
        flags |= 1 << 7; // EVENTFLAG_COMMAND_DOWN
    }
    flags
}

fn push_event(
    pending: &Arc<Mutex<VecDeque<BrowserEvent>>>,
    evt: BrowserEvent,
    wake: Option<&Arc<dyn Fn() + Send + Sync>>,
) {
    {
        let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
        while guard.len() >= MAX_PENDING_EVENTS {
            guard.pop_front();
        }
        guard.push_back(evt);
    }
    if let Some(cb) = wake {
        cb();
    }
}

fn resolve_active_profile_dir() -> PathBuf {
    if let Some(env_dir) = std::env::var_os("PIGCODE_PROFILE_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    pigcode_host::HostConfig::local_default().profile_dir
}

fn extract_host_slug(url: &str) -> String {
    let trimmed = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = trimmed.split('/').next().unwrap_or("site");
    let host = host.split(':').next().unwrap_or(host);
    let slug: String = host
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed_slug = slug.trim_matches('-');
    if trimmed_slug.is_empty() {
        "workflow".to_owned()
    } else {
        trimmed_slug.chars().take(32).collect()
    }
}

#[cfg(test)]
mod dialog_tests {
    use super::*;
    use pigcode_browser_engine::ipc::BrowserDialog;

    #[test]
    fn workbench_replies_only_to_the_current_prompt_and_preserves_edits_on_replay() {
        let mut pane = BrowserPaneState::default();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        pane.cmd_tx = Some(tx);
        let dialog = BrowserDialog {
            id: 7,
            kind: "prompt".into(),
            url: "https://example.test".into(),
            message: "Question".into(),
            default_prompt: "default".into(),
        };
        let event = BrowserEvent::JavascriptDialog {
            tab_id: pane.tab_id.clone(),
            dialog: Some(dialog),
        };
        pane.pending_events.lock().unwrap().push_back(event.clone());
        pane.poll_updates();
        assert_eq!(pane.dialog_input.text, "default");
        pane.dialog_input.replace_text("edited");
        pane.pending_events.lock().unwrap().push_back(event);
        pane.poll_updates();
        pane.reply_to_dialog(6, true);
        assert!(rx.try_recv().is_err());
        pane.reply_to_dialog(7, true);
        assert!(
            matches!(rx.try_recv(),Ok(BrowserCommand::ReplyToDialog{dialog_id:7,accept:true,prompt_text:Some(s),..}) if s=="edited")
        );
        pane.pending_events
            .lock()
            .unwrap()
            .push_back(BrowserEvent::JavascriptDialog {
                tab_id: pane.tab_id.clone(),
                dialog: None,
            });
        pane.poll_updates();
        pane.reply_to_dialog(7, false);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn tab_scoped_error_preserves_sidecar_connection_while_global_error_disconnects() {
        let mut pane = BrowserPaneState::default();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        pane.cmd_tx = Some(tx);
        pane.connected = true;
        pane.is_loading = true;

        pane.pending_events
            .lock()
            .unwrap()
            .push_back(BrowserEvent::Error {
                tab_id: Some(pane.tab_id.clone()),
                message: "没有这个弹窗".into(),
            });
        pane.poll_updates();
        assert!(pane.connected);
        assert!(pane.cmd_tx.is_some());
        assert!(!pane.is_loading);
        assert_eq!(pane.status_message, "没有这个弹窗");

        pane.pending_events
            .lock()
            .unwrap()
            .push_back(BrowserEvent::Error {
                tab_id: None,
                message: "内置浏览器引擎连接已断开".into(),
            });
        pane.poll_updates();
        assert!(!pane.connected);
        assert!(pane.cmd_tx.is_none());
    }

    #[test]
    fn audit_p0_10_command_shortcuts_ime_blur_and_drop_tab_isolation() {
        let mut pane = BrowserPaneState::default();
        let (tx_cmd, mut rx_cmd) = tokio::sync::mpsc::unbounded_channel();
        pane.cmd_tx = Some(tx_cmd);
        pane.focused = true;
        pane.desktop_owned_tabs.insert(pane.tab_id.clone());

        let mut tx = Tx::default();
        let cmd_mods = rune::Mods {
            cmd: true,
            logo: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        };

        // 1. Key::Command('r') reloads; Key::Command('c') forwards PhysicalKey with text=None.
        assert!(pane.handle_key(
            &KeyEvent {
                key: Key::Command('r'),
                mods: cmd_mods,
            },
            &mut tx
        ));
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::Reload { .. })
        ));

        assert!(pane.handle_key(
            &KeyEvent {
                key: Key::Command('c'),
                mods: cmd_mods,
            },
            &mut tx
        ));
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::PhysicalKey {
                    dom_code,
                    text: None,
                    modifiers,
                    ..
                },
                ..
            }) if dom_code == "c" && modifiers != 0
        ));

        // 2. Navigation keys Home/End/PageUp/PageDown forward properly.
        for (key, expected) in [
            (Key::Home, "Home"),
            (Key::End, "End"),
            (Key::PageUp, "PageUp"),
            (Key::PageDown, "PageDown"),
        ] {
            assert!(pane.handle_key(
                &KeyEvent {
                    key,
                    mods: rune::Mods::default(),
                },
                &mut tx
            ));
            assert!(matches!(
                rx_cmd.try_recv(),
                Ok(BrowserCommand::ForwardInput {
                    event: InputForwardEvent::PhysicalKey { dom_code, .. },
                    ..
                }) if dom_code == expected
            ));
        }

        // 3. Empty Preedit("") cancels active CEF composition so Backspace/Esc cancel never leaves
        //    ghost preedit stuck in CEF, while Backspace during preedit is suppressed from the DOM.
        assert!(pane.handle_ime(&Ime::Preedit("ni".to_owned(), Some((0, 2)), Vec::new())));
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::ImePreedit { text, .. },
                ..
            }) if text == "ni"
        ));
        assert!(pane.handle_key(
            &KeyEvent {
                key: Key::Backspace,
                mods: rune::Mods::default(),
            },
            &mut tx
        ));
        assert!(
            rx_cmd.try_recv().is_err(),
            "Backspace during IME preedit must not leak into DOM"
        );
        assert!(pane.handle_ime(&Ime::Preedit(String::new(), None, Vec::new())));
        assert!(pane.ime_preedit.is_none());
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::ImeCancel,
                ..
            })
        ));

        // 4. Focus loss cancels IME, notifies CEF Focus(false), and stops intercepting future IME.
        pane.handle_focus_change(false);
        assert!(!pane.focused);
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::ImeCancel,
                ..
            })
        ));
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::Focus { focused: false },
                ..
            })
        ));
        assert!(!pane.handle_ime(&Ime::Commit("你".to_owned())));

        // 5. Dropping BrowserPaneState closes ONLY desktop-owned tabs, never broadcasts Shutdown.
        pane.attach_agent_tab(
            "agent-tab-99",
            Some("th_agent"),
            Some("https://example.com"),
        );
        while rx_cmd.try_recv().is_ok() {}
        drop(pane);
        let mut cmds = Vec::new();
        while let Ok(cmd) = rx_cmd.try_recv() {
            cmds.push(cmd);
        }
        assert!(
            cmds.iter().all(|c| !matches!(c, BrowserCommand::Shutdown)),
            "Drop must never broadcast Shutdown to shared sidecar: {cmds:?}"
        );
        assert!(
            cmds.iter()
                .any(|c| matches!(c, BrowserCommand::CloseTab { tab_id } if tab_id == "workbench-browser")),
            "Drop should close desktop-owned tab: {cmds:?}"
        );
        assert!(
            cmds.iter().all(
                |c| !matches!(c, BrowserCommand::CloseTab { tab_id } if tab_id == "agent-tab-99")
            ),
            "Drop must NOT close agent-owned tabs: {cmds:?}"
        );
    }

    #[test]
    fn audit_round3_altgr_option_mouse_modifiers_tab_ime_cancel_and_inactive_error_isolation() {
        let mut pane = BrowserPaneState::default();
        let (tx_cmd, mut rx_cmd) = tokio::sync::mpsc::unbounded_channel();
        pane.cmd_tx = Some(tx_cmd);
        pane.connected = true;
        pane.focused = true;
        pane.is_loading = true;
        pane.status_message = "加载中".to_owned();
        let mut tx = Tx::default();

        // 1. AltGr / Option printable characters must preserve `text: Some(...)` and never trigger shortcuts.
        let intl_mods = if cfg!(target_os = "macos") {
            rune::Mods {
                alt: true,
                ..Default::default()
            }
        } else {
            rune::Mods {
                ctrl: true,
                alt: true,
                cmd: true,
                ..Default::default()
            }
        };
        assert!(pane.handle_key(
            &KeyEvent {
                key: Key::Text("[".to_owned()),
                mods: intl_mods,
            },
            &mut tx
        ));
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::PhysicalKey {
                    text: Some(ref s),
                    ..
                },
                ..
            }) if s == "["
        ));

        // 2. Mouse events forward non-zero CEF modifier flags.
        let shift_mods = rune::Mods {
            shift: true,
            ..Default::default()
        };
        pane.handle_secondary_click(shift_mods);
        assert!(matches!(
            rx_cmd.try_recv(),
            Ok(BrowserCommand::ForwardInput {
                event: InputForwardEvent::MouseClick { modifiers, .. },
                ..
            }) if (modifiers & (1 << 1)) != 0
        ));
        while rx_cmd.try_recv().is_ok() {}

        // 3. Switching tabs while IME preedit is active sends ImeCancel to the previous tab.
        assert!(pane.handle_ime(&Ime::Preedit("zhong".to_owned(), Some((0, 5)), Vec::new())));
        while rx_cmd.try_recv().is_ok() {}
        pane.open_new_webpage_tab("https://example.org");
        let mut switched_cmds = Vec::new();
        while let Ok(c) = rx_cmd.try_recv() {
            switched_cmds.push(c);
        }
        assert!(pane.ime_preedit.is_none());
        assert!(switched_cmds.iter().any(|c| matches!(
            c,
            BrowserCommand::ForwardInput {
                tab_id,
                event: InputForwardEvent::ImeCancel
            } if tab_id == "workbench-browser"
        )));

        // 4. Error for an inactive tab must not clobber the active tab's loading/status state.
        pane.is_loading = true;
        pane.status_message = "正在加载当前标签".to_owned();
        pane.pending_events
            .lock()
            .unwrap()
            .push_back(BrowserEvent::Error {
                tab_id: Some("other-inactive-tab".to_owned()),
                message: "其他标签报错".to_owned(),
            });
        assert!(!pane.poll_updates());
        assert!(pane.is_loading);
        assert_eq!(pane.status_message, "正在加载当前标签");
    }
}
