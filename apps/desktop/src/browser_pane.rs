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

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pigcode_browser_engine::{
    BrowserCommand, BrowserEvent, BrowserProfileKind, ConsoleDiagnostic, FrameDelivery,
    ImeCursorRect, InputForwardEvent, NetworkFailureDiagnostic, RecordedAction, RecordingSession,
    SidecarClient, SkillDraft, TabControlState, compile_recording_to_skill_md,
    default_sidecar_socket_path, discover_cef_sidecar_executable, probe_cef_runtime,
    read_shm_frame, spawn_cef_sidecar,
};
use rune::{
    Cursor, Drag, Ime, Key, KeyEvent, NativeSurface, Phase, Pixels, PointerEvent, Tx, WheelEvent,
};

/// Maximum Console/Network diagnostic entries retained in the Workbench Browser drawer.
const MAX_UI_DIAGNOSTICS: usize = 64;

/// One webpage tab inside the Workbench built-in CEF Browser pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserTabEntry {
    pub agent_owned: bool,
    pub control_state: TabControlState,
    pub tab_id: String,
    pub title: String,
    pub url: String,
}

/// Live state for the Workbench `Browser` tab backed by `pigcode-browser-engine`.
pub struct BrowserPaneState {
    pub dialogs: std::collections::HashMap<String, pigcode_browser_engine::ipc::BrowserDialog>,
    pub dialog_input: rune::TextEdit,
    editing_dialog: Option<u64>,
    pub tab_id: String,
    pub open_tabs: Vec<BrowserTabEntry>,
    next_tab_seq: u32,
    active_tab_shared: Arc<Mutex<String>>,
    pub url: String,
    pub default_homepage: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub focused: bool,
    pub shared_profile: bool,
    pub control_state: TabControlState,
    pub pixels: Pixels,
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
            open_tabs: vec![BrowserTabEntry {
                agent_owned: false,
                control_state: TabControlState::Idle,
                tab_id: initial_tab_id.clone(),
                title: "内置浏览器".to_owned(),
                url: "http://localhost:3000".to_owned(),
            }],
            next_tab_seq: 2,
            active_tab_shared: Arc::new(Mutex::new(initial_tab_id)),
            url: "http://localhost:3000".to_owned(),
            default_homepage: "https://www.baidu.com".to_owned(),
            title: "内置浏览器".to_owned(),
            can_go_back: false,
            can_go_forward: false,
            is_loading: false,
            focused: false,
            shared_profile: false,
            control_state: TabControlState::Idle,
            pixels: Pixels::new(),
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

impl BrowserPaneState {
    pub fn attach_runtime_context(
        &mut self,
        profile_dir: PathBuf,
        wake_cb: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.profile_dir = Some(profile_dir);
        self.wake_cb = Some(wake_cb);
    }

    /// Lazily connects to `<profile_dir>/run/browser-engine.sock` (or starts the local Sidecar
    /// server bound to that profile socket) on a dedicated background Tokio worker thread.
    pub fn ensure_connected(&mut self, initial_url: &str) {
        self.ensure_connected_with_owner(initial_url, None);
    }

    fn ensure_connected_with_owner(&mut self, initial_url: &str, owner_thread: Option<String>) {
        if self.cmd_tx.is_some() {
            return;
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
        let wake = self.wake_cb.clone();
        let pixels = self.pixels.clone();
        let popup_pixels = self.popup_pixels.clone();
        let tab_id = self.tab_id.clone();
        let start_url = initial_url.to_owned();
        let profile = self.profile_kind();
        let width = self.viewport_w;
        let height = self.viewport_h;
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
                                let mut child = match spawn_cef_sidecar(&cef_exe, &socket_path, &root_cache_path, false) {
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
                                    scale_factor: 2.0,
                                    visible: true,
                                    preserve_if_exists: true,
                                    remote_proxy: None,
                                })
                                .await,
                        );

                        drop(client.send_command(BrowserCommand::ListTabs).await);
                        let mut clean_shutdown = false;
                        loop {
                            tokio::select! {
                                Some(cmd) = rx.recv() => {
                                    let shutdown = matches!(cmd, BrowserCommand::Shutdown);
                                    if shutdown {
                                        clean_shutdown = true;
                                    }
                                    if client.send_command(cmd).await.is_err() || shutdown {
                                        break;
                                    }
                                }
                                Ok(evt) = ev_rx.recv() => {
                                    // Upload RGBA dirty rects straight onto `rune::Pixels` on the
                                    // worker thread (zero UI rebuild needed for steady-state frames!).
                                    match &evt {
                                        BrowserEvent::FrameReady {
                                            tab_id: evt_tab,
                                            frame: FrameDelivery::SoftwareDirtyRects {
                                                width,
                                                height,
                                                dirty_rects,
                                                shm_key,
                                                ..
                                            },
                                        } => {
                                            let is_active = active_tab_shared
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner())
                                                .as_str()
                                                == evt_tab.as_str();
                                            if is_active
                                                && let Ok(rgba) = read_shm_frame(&fdir, shm_key)
                                            {
                                                pixels.update_rects(*width, *height, &rgba, dirty_rects);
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
                                            if is_active
                                                && popup.visible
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
                                                popup_pixels.update_rects(
                                                    pw,
                                                    ph,
                                                    &rgba,
                                                    &[[0, 0, pw, ph]],
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                    push_event(&pending, evt, wake.as_ref());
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
                        if let Some(mut ch) = owned_child.take() {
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
        if self.shared_profile {
            BrowserProfileKind::UserShared
        } else {
            BrowserProfileKind::IsolatedMemory
        }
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

    /// Gracefully shuts down the active CEF sidecar connection so on-disk browser data can be cleared cleanly.
    pub fn disconnect_sidecar(&mut self) {
        if self.cmd_tx.is_some() {
            self.send(BrowserCommand::Shutdown);
        }
        self.cmd_tx = None;
        self.connected = false;
        self.is_loading = false;
        self.recording = false;
        self.control_state = TabControlState::Idle;
        self.open_tabs.clear();
        self.dialogs.clear();
        self.popup_visible = false;
        self.status_message = "内置浏览器已断开连接".to_owned();
    }

    /// Opens a fresh webpage tab inside the built-in CEF browser and switches focus to it.
    pub fn open_new_webpage_tab(&mut self, initial_url: &str) {
        let prev = self.tab_id.clone();
        let next_id = format!("workbench-browser-{}", self.next_tab_seq);
        self.next_tab_seq = self.next_tab_seq.saturating_add(1);
        self.open_tabs.push(BrowserTabEntry {
            agent_owned: false,
            control_state: TabControlState::Idle,
            tab_id: next_id.clone(),
            title: "新标签页".to_owned(),
            url: initial_url.to_owned(),
        });
        self.send(BrowserCommand::SetVisibility {
            tab_id: prev,
            visible: false,
        });
        self.control_state = TabControlState::Idle;
        self.tab_id = next_id.clone();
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
                owner_thread: None,
                tab_id: next_id,
                url: initial_url.to_owned(),
                profile: self.profile_kind(),
                width: self.viewport_w,
                height: self.viewport_h,
                scale_factor: 2.0,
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
        if target_tab.is_empty() {
            return;
        }
        let clean_url = url_hint
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(ToOwned::to_owned);
        let prev = self.tab_id.clone();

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
            self.open_tabs.push(BrowserTabEntry {
                agent_owned: true,
                control_state: TabControlState::Idle,
                tab_id: target_tab.to_owned(),
                title: "Agent 浏览器".to_owned(),
                url: clean_url.clone().unwrap_or_else(|| "about:blank".to_owned()),
            });
        }

        self.tab_id = target_tab.to_owned();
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

        if prev != target_tab {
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
            scale_factor: 2.0,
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
        self.send(BrowserCommand::SetVisibility {
            tab_id: prev,
            visible: false,
        });
        self.control_state = entry.control_state.clone();
        self.tab_id = entry.tab_id.clone();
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
            scale_factor: 2.0,
        });
        self.send(BrowserCommand::SetVisibility {
            tab_id: entry.tab_id,
            visible: true,
        });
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
        self.shared_profile = !self.shared_profile;
        let url = self.url.clone();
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
            scale_factor: 2.0,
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

    pub fn handle_layout(&mut self, rect: [f32; 4]) {
        if rect[2] < 120.0 || rect[3] < 80.0 {
            return;
        }
        let next_w = (rect[2].round() as u32).clamp(320, 1920);
        let next_h = (rect[3].round() as u32).clamp(200, 1280);
        if (next_w, next_h) == (self.viewport_w, self.viewport_h) {
            return;
        }
        self.viewport_w = next_w;
        self.viewport_h = next_h;
        self.send(BrowserCommand::ResizeTab {
            tab_id: self.tab_id.clone(),
            width: next_w,
            height: next_h,
            scale_factor: 2.0,
        });
    }

    pub fn handle_pointer_move(&mut self, ev: PointerEvent) {
        self.last_mouse_x = ev.x;
        self.last_mouse_y = ev.y;
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseMove {
                x: ev.x,
                y: ev.y,
                mouse_leave: false,
                modifiers: 0,
            },
        });
    }

    pub fn handle_drag(&mut self, drag: &Drag) {
        match drag.phase {
            Phase::Down => {
                self.focused = true;
                self.last_mouse_x = drag.start_x;
                self.last_mouse_y = drag.start_y;
                if self.recording {
                    self.flush_recorded_typing();
                    self.recorded_steps.push(RecordedAction::ClickElement {
                        role: "interactive".to_owned(),
                        name: format!(
                            "元素({:.0},{:.0})",
                            drag.start_x.round(),
                            drag.start_y.round()
                        ),
                        selector_hint: Some(format!(
                            "viewport_pt:{:.0},{:.0}",
                            drag.start_x.round(),
                            drag.start_y.round()
                        )),
                    });
                }
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseClick {
                        x: drag.start_x,
                        y: drag.start_y,
                        button: "left".to_owned(),
                        pressed: true,
                        click_count: drag.clicks.clamp(1, 3) as u8,
                        modifiers: 0,
                    },
                });
            }
            Phase::Move => {
                self.last_mouse_x = drag.x;
                self.last_mouse_y = drag.y;
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseMove {
                        x: drag.x,
                        y: drag.y,
                        mouse_leave: false,
                        modifiers: 0,
                    },
                });
            }
            Phase::Up => {
                self.last_mouse_x = drag.x;
                self.last_mouse_y = drag.y;
                self.send(BrowserCommand::ForwardInput {
                    tab_id: self.tab_id.clone(),
                    event: InputForwardEvent::MouseClick {
                        x: drag.x,
                        y: drag.y,
                        button: "left".to_owned(),
                        pressed: false,
                        click_count: 1,
                        modifiers: 0,
                    },
                });
            }
        }
    }

    pub fn handle_secondary_click(&mut self) {
        self.focused = true;
        let x = self.last_mouse_x;
        let y = self.last_mouse_y;
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseClick {
                x,
                y,
                button: "right".to_owned(),
                pressed: true,
                click_count: 1,
                modifiers: 0,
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
                modifiers: 0,
            },
        });
    }

    pub fn handle_wheel(&self, wheel: WheelEvent) -> bool {
        self.send(BrowserCommand::ForwardInput {
            tab_id: self.tab_id.clone(),
            event: InputForwardEvent::MouseWheel {
                x: self.last_mouse_x,
                y: self.last_mouse_y,
                delta_x: wheel.dx * 2.0,
                delta_y: wheel.dy * 2.0,
                modifiers: 0,
            },
        });
        true
    }

    pub fn handle_key(&mut self, ev: &KeyEvent, _tx: &mut Tx) -> bool {
        if !self.focused {
            return false;
        }
        // While CJK IME preedit is active, avoid forwarding duplicate character keys.
        if self.ime_preedit.is_some() && matches!(ev.key, Key::Text(_)) {
            return true;
        }
        let mut cef_mods: u32 = 0;
        if ev.mods.shift {
            cef_mods |= 1 << 1; // EVENTFLAG_SHIFT_DOWN
        }
        if ev.mods.ctrl {
            cef_mods |= 1 << 2; // EVENTFLAG_CONTROL_DOWN
        }
        if ev.mods.alt {
            cef_mods |= 1 << 3; // EVENTFLAG_ALT_DOWN
        }
        if ev.mods.cmd {
            cef_mods |= 1 << 7; // EVENTFLAG_COMMAND_DOWN
        }

        if let Key::Text(s) = &ev.key
            && ev.mods.cmd
        {
            match s.to_ascii_lowercase().as_str() {
                "r" => {
                    self.reload();
                    return true;
                }
                "l" => {
                    self.focused = false;
                    _tx.focus("wb-browser-url-input", true);
                    return true;
                }
                "[" => {
                    self.go_back();
                    return true;
                }
                "]" => {
                    self.go_forward();
                    return true;
                }
                "t" => {
                    let home = self.effective_homepage();
                    self.open_new_webpage_tab(&home);
                    return true;
                }
                "a" | "c" | "v" | "x" | "z" => {
                    self.send(BrowserCommand::ForwardInput {
                        tab_id: self.tab_id.clone(),
                        event: InputForwardEvent::PhysicalKey {
                            dom_code: s.to_ascii_lowercase(),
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
            Key::Text(s) if !ev.mods.cmd => (s.clone(), Some(s.clone())),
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
                // On macOS, ignore empty Preedit("") transitions immediately preceding Commit.
                if text.is_empty() && self.ime_preedit.is_none() {
                    return true;
                }
                self.ime_preedit = (!text.is_empty()).then(|| text.clone());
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
        for evt in drained {
            match evt {
                BrowserEvent::JavascriptDialog { tab_id, dialog } => {
                    if let Some(dialog) = dialog {
                        self.dialogs.insert(tab_id, dialog);
                    } else {
                        self.dialogs.remove(&tab_id);
                    }
                    self.sync_dialog_input();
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
                }
                BrowserEvent::FrameReady { frame, .. } => {
                    self.connected = true;
                    if self.status_message == "正在连接内置浏览器引擎…" {
                        self.status_message = "Chromium (CEF 156) 已就绪".to_owned();
                    }
                    self.frame_count = self.frame_count.saturating_add(1);
                    self.use_native_surface =
                        !matches!(frame, FrameDelivery::SoftwareDirtyRects { .. });
                }
                BrowserEvent::PopupUpdated { popup, .. } => {
                    self.popup_visible = popup.visible;
                    self.popup_rect = popup.rect;
                }
                BrowserEvent::CursorChanged { cursor_name, .. } => {
                    self.cursor_name = cursor_name;
                }
                BrowserEvent::ImeCursorRectChanged { rect, .. } => {
                    self.ime_cursor = rect;
                }
                BrowserEvent::NavigationStateChanged {
                    tab_id,
                    url,
                    title,
                    can_go_back,
                    can_go_forward,
                    is_loading,
                } => {
                    if !self.open_tabs.iter().any(|entry| entry.tab_id == tab_id) {
                        self.open_tabs.push(BrowserTabEntry {
                            agent_owned: false,
                            tab_id: tab_id.clone(),
                            title: title.clone(),
                            url: url.clone(),
                            control_state: TabControlState::Idle,
                        });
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
                }
                BrowserEvent::DiagnosticsUpdated {
                    delta,
                    request_id: None,
                    ..
                } => {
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
                }
                BrowserEvent::TargetHighlightChanged { rect, label, .. } => {
                    self.target_highlight = rect.map(|r| (r, label));
                }
                BrowserEvent::Error { tab_id, message } => {
                    self.is_loading = false;
                    if tab_id.is_none() {
                        self.connected = false;
                        self.cmd_tx = None;
                    }
                    self.status_message = message;
                }
                BrowserEvent::TabList { tabs } => {
                    for tab in tabs {
                        if tab.owner_thread.is_none() {
                            continue;
                        }
                        if let Some(entry) =
                            self.open_tabs.iter_mut().find(|e| e.tab_id == tab.tab_id)
                        {
                            entry.agent_owned = true;
                            entry.control_state = tab.control_state.clone();
                        } else {
                            self.open_tabs.push(BrowserTabEntry {
                                agent_owned: true,
                                tab_id: tab.tab_id.clone(),
                                title: tab.title,
                                url: tab.url,
                                control_state: tab.control_state.clone(),
                            });
                        }
                        if self.tab_id == tab.tab_id {
                            self.control_state = tab.control_state;
                        }
                    }
                }
                BrowserEvent::DownloadUpdated { tab_id, download } => {
                    if tab_id == self.tab_id {
                        if download.state == "completed" {
                            self.status_message =
                                format!("已下载：{}", download.suggested_filename);
                        } else if download.state == "in_progress" {
                            self.status_message =
                                format!("正在下载：{}", download.suggested_filename);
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
        true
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
        if let Some(tx) = self.cmd_tx.take() {
            drop(tx.send(BrowserCommand::Shutdown));
        }
    }
}

fn push_event(
    pending: &Arc<Mutex<VecDeque<BrowserEvent>>>,
    evt: BrowserEvent,
    wake: Option<&Arc<dyn Fn() + Send + Sync>>,
) {
    {
        let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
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
}
