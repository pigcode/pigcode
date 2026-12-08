//! Native Computer Use live preview, permissions diagnostics, Appshots, self-capture exclusion,
//! and emergency kill-switch pane state for `pigcode-desktop` (Rune).
//!
//! Architecture invariants:
//! - Maintains `unsafe_code = "forbid"` in `pigcode-desktop` by delegating all OS FFI to
//!   `pigcode-computer-use-native`.
//! - Uploads live screen/window previews through `rune::Pixels::update_rects` (steady-state zero
//!   GPU texture reallocation, zero `ImageCache` pollution) AFTER applying privacy black-box
//!   redaction (`pigcode_computer_use::redact_rgba_rects`).
//! - Calls Rune `WindowHandle::set_exclude_from_capture(bool)` and registers `window_number()` in
//!   `ExcludedWindowRegistry` to guarantee Pigcode never screenshots itself.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Maximum duration to keep background-polling TCC after clicking "去授权".
const PERMISSION_WATCH_TIMEOUT: Duration = Duration::from_secs(120);
/// Maximum trailing bytes read from `computer-use-audit.jsonl` for the UI inspector drawer.
const MAX_AUDIT_TAIL_BYTES: u64 = 64 * 1024;

struct AtomicFlagReset(Arc<AtomicBool>);
impl Drop for AtomicFlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

use pigcode_computer_use::{
    AxNode, BackendError, CaptureScope, DisplayInfo, ExecutionTier, KillSwitch, KillSwitchReason,
    PermissionState, PermissionStatus, PlatformBackend, WindowInfo,
    imaging::redact_rectangles_rgba,
};
use pigcode_computer_use_native::{
    ExcludedWindowRegistry, OsPermissionKind, OsPermissionTarget, default_native_backend,
    detect_os_permission_target, request_os_permission, reveal_os_permission_target,
};
use rune::Pixels;

struct PreviewFrame {
    size: (u32, u32),
    target_label: String,
    redacted_count: Option<usize>,
}

/// Independent live GPU pixel buffer and frame stats for a single floating Computer Use window.
pub struct CuWindowPreview {
    pub pixels: Pixels,
    pub frame_count: u64,
    pub last_frame_size: Option<(u32, u32)>,
    pub label: String,
}

impl Default for CuWindowPreview {
    fn default() -> Self {
        Self {
            pixels: Pixels::new(),
            frame_count: 0,
            last_frame_size: None,
            label: String::new(),
        }
    }
}

enum CuWorkerUpdate {
    Environment {
        permissions: PermissionStatus,
        displays: Vec<DisplayInfo>,
        windows: Vec<WindowInfo>,
    },
    PermissionsOnly(PermissionStatus),
    PreviewCaptured {
        frame: Result<PreviewFrame, String>,
        ax_nodes: Option<Result<Vec<AxNode>, BackendError>>,
    },
    AgentPreviewLoaded {
        thread_id: String,
        preview_key: Option<String>,
        size: (u32, u32),
        label: String,
        sig: Option<(PathBuf, std::time::SystemTime, u64)>,
        update_global: bool,
    },
    AuditTailLoaded(Vec<String>),
    Error(String),
}

/// Live UI state for `WorkbenchTabKind::ComputerUse`.
pub struct ComputerUsePaneState {
    pub pixels: Pixels,
    pub window_previews: HashMap<String, CuWindowPreview>,
    renamed_preview_keys: HashMap<String, String>,
    /// Optional floating preview cache key (`thread_id::cua:<app>`) currently pinned into the
    /// right Workbench `ComputerUse` tab so opening one app in Workbench yields only that card.
    pub active_preview_key: Option<String>,
    pub excluded_windows: ExcludedWindowRegistry,
    pub exclude_self_from_capture: bool,
    pub own_window_number: Option<u32>,
    pub kill_switch: KillSwitch,
    pub human_taken_over: bool,
    pub execution_tier: ExecutionTier,
    pub permissions: Option<PermissionStatus>,
    pub permission_target: OsPermissionTarget,
    pub awaiting_permission: Option<OsPermissionKind>,
    awaiting_permission_since: Option<Instant>,
    pub newly_granted_toast: Option<String>,
    last_perm_watch_poll: Option<Instant>,
    settings_perm_watch_since: Option<Instant>,
    perm_poll_in_flight: Arc<AtomicBool>,
    perm_worker_tx: Option<std::sync::mpsc::SyncSender<()>>,
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
    pub selected_window_id: Option<String>,
    pub frame_count: u64,
    pub rendered_thread_id: Option<String>,
    pub last_frame_size: Option<(u32, u32)>,
    pub last_capture_label: String,
    last_agent_preview_sig: Option<(PathBuf, std::time::SystemTime, u64)>,
    last_agent_preview_check: Option<Instant>,
    preview_load_in_flight: Arc<AtomicBool>,
    audit_load_in_flight: Arc<AtomicBool>,
    pub last_redacted_regions: Option<usize>,
    pub last_appshot_ax_nodes: Option<usize>,
    pub last_appshot_nodes: Vec<AxNode>,
    pub inspector_drawer_open: bool,
    pub audit_lines: Vec<String>,
    pub live_stream_enabled: bool,
    live_stream_stop: Arc<AtomicBool>,
    pub busy: bool,
    pub last_error: Option<String>,
    backend: Arc<dyn PlatformBackend>,
    updates: Arc<Mutex<VecDeque<CuWorkerUpdate>>>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    set_exclude_cb: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

impl Default for ComputerUsePaneState {
    fn default() -> Self {
        let excluded_windows = ExcludedWindowRegistry::new();
        let backend = default_native_backend(excluded_windows.clone());
        let execution_tier = backend.execution_tier();
        Self {
            pixels: Pixels::new(),
            window_previews: HashMap::new(),
            renamed_preview_keys: HashMap::new(),
            active_preview_key: None,
            excluded_windows,
            exclude_self_from_capture: true,
            own_window_number: None,
            kill_switch: KillSwitch::new("Ctrl+Shift+Esc"),
            human_taken_over: false,
            execution_tier,
            permissions: None,
            permission_target: detect_os_permission_target(),
            awaiting_permission: None,
            awaiting_permission_since: None,
            newly_granted_toast: None,
            last_perm_watch_poll: None,
            settings_perm_watch_since: None,
            perm_poll_in_flight: Arc::new(AtomicBool::new(false)),
            perm_worker_tx: None,
            displays: Vec::new(),
            windows: Vec::new(),
            selected_window_id: None,
            frame_count: 0,
            rendered_thread_id: None,
            last_frame_size: None,
            last_capture_label: "尚未抓取桌面画面".to_owned(),
            last_agent_preview_sig: None,
            last_agent_preview_check: None,
            preview_load_in_flight: Arc::new(AtomicBool::new(false)),
            audit_load_in_flight: Arc::new(AtomicBool::new(false)),
            last_redacted_regions: None,
            last_appshot_ax_nodes: None,
            last_appshot_nodes: Vec::new(),
            inspector_drawer_open: false,
            audit_lines: Vec::new(),
            live_stream_enabled: false,
            live_stream_stop: Arc::new(AtomicBool::new(true)),
            busy: false,
            last_error: None,
            backend,
            updates: Arc::new(Mutex::new(VecDeque::new())),
            wake_cb: None,
            set_exclude_cb: None,
        }
    }
}

impl Drop for ComputerUsePaneState {
    fn drop(&mut self) {
        self.live_stream_stop.store(true, Ordering::SeqCst);
    }
}

impl ComputerUsePaneState {
    /// Connects Rune's window handle callbacks (`wake`, `set_exclude_from_capture`, `window_number`).
    pub fn attach_window_context(
        &mut self,
        wake_cb: Arc<dyn Fn() + Send + Sync>,
        set_exclude_cb: Arc<dyn Fn(bool) + Send + Sync>,
        window_number: Option<u32>,
    ) {
        let wake_for_ks = Arc::clone(&wake_cb);
        self.kill_switch
            .register_on_change(Arc::new(move |_tripped| wake_for_ks()));
        self.wake_cb = Some(wake_cb);
        if let Some(wn) = window_number {
            self.own_window_number = Some(wn);
            if self.exclude_self_from_capture {
                self.excluded_windows.add(u64::from(wn));
            }
        }
        // On macOS, `SCContentFilter(display:excludingWindows:)` already excludes Pigcode's window
        // from Pigcode's own Computer Use captures without setting `NSWindowSharingNone` (which
        // would black out user screenshots and screen-sharing).
        #[cfg(not(target_os = "macos"))]
        set_exclude_cb(self.exclude_self_from_capture);
        self.set_exclude_cb = Some(set_exclude_cb);
    }

    /// Returns `true` only when `self.pixels` currently holds a preview frame rendered for
    /// `thread_id`, preventing cross-thread pixel leakage inside the floating PiP card.
    #[must_use]
    pub fn has_rendered_thread(&self, thread_id: &str) -> bool {
        self.rendered_thread_id.as_deref() == Some(thread_id) && self.frame_count > 0
    }

    #[must_use]
    pub fn window_preview(&self, preview_key: &str) -> Option<&CuWindowPreview> {
        self.window_previews.get(preview_key)
    }

    fn resolve_preview_key<'a>(&'a self, mut key: &'a str) -> &'a str {
        for _ in 0..8 {
            let Some(next) = self.renamed_preview_keys.get(key) else {
                break;
            };
            key = next.as_str();
        }
        key
    }

    pub fn remove_window_preview(&mut self, preview_key: &str) {
        self.window_previews.remove(preview_key);
        self.renamed_preview_keys
            .retain(|k, v| k != preview_key && v != preview_key);
        if self.active_preview_key.as_deref() == Some(preview_key) {
            self.active_preview_key = None;
        }
    }

    pub fn rename_window_preview(&mut self, old_key: &str, new_key: &str) {
        if old_key == new_key {
            return;
        }
        if let Some(entry) = self.window_previews.remove(old_key) {
            match self.window_previews.get_mut(new_key) {
                Some(existing) if existing.frame_count >= entry.frame_count => {}
                _ => {
                    self.window_previews.insert(new_key.to_owned(), entry);
                }
            }
        }
        for target in self.renamed_preview_keys.values_mut() {
            if target == old_key {
                *target = new_key.to_owned();
            }
        }
        if self.renamed_preview_keys.len() >= 64 {
            self.renamed_preview_keys.clear();
        }
        self.renamed_preview_keys
            .insert(old_key.to_owned(), new_key.to_owned());
        if self.active_preview_key.as_deref() == Some(old_key) {
            self.active_preview_key = Some(new_key.to_owned());
        }
    }

    /// Schedules an off-UI-thread stat, load, and PNG decode of the latest Host-persisted redacted
    /// preview for `thread_id`, uploading directly into `self.pixels` (when `update_global`) and
    /// optionally a specific floating preview window's independent `Pixels` handle.
    pub fn load_agent_preview_png_for_window(
        &mut self,
        thread_id: &str,
        preview_key: Option<&str>,
        path: &std::path::Path,
        label: &str,
        update_global: bool,
    ) -> bool {
        let same_thread = self.rendered_thread_id.as_deref() == Some(thread_id);
        let same_path = self
            .last_agent_preview_sig
            .as_ref()
            .is_some_and(|(p, _, _)| p == path);
        if same_thread
            && same_path
            && self
                .last_agent_preview_check
                .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
        {
            return false;
        }
        if self.preview_load_in_flight.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.last_agent_preview_check = Some(Instant::now());
        // Always compare against `last_agent_preview_sig` within the same thread so switching to
        // a newly opened second app never accidentally paints the first app's stale PNG.
        let prev_sig = same_thread
            .then(|| self.last_agent_preview_sig.clone())
            .flatten();
        // Pre-insert the per-window `Pixels` handle on the UI thread before spawning so racing
        // disk-poll and attachment decodes always upload into the exact same GPU handle.
        let win_pixels = preview_key.map(|pk| {
            self.window_previews
                .entry(pk.to_owned())
                .or_default()
                .pixels
                .clone()
        });
        let in_flight = Arc::clone(&self.preview_load_in_flight);
        let pixels = self.pixels.clone();
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        let path_owned = path.to_path_buf();
        let thread_owned = thread_id.to_owned();
        let key_owned = preview_key.map(ToOwned::to_owned);
        let label_owned = label.to_owned();
        let spawned = std::thread::Builder::new()
            .name("pigcode-cu-preview".to_owned())
            .spawn(move || {
                let _reset = AtomicFlagReset(in_flight);
                let Ok(meta) = std::fs::metadata(&path_owned) else {
                    return;
                };
                let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                let sig = (path_owned.clone(), modified, meta.len());
                if prev_sig.as_ref() == Some(&sig) {
                    return;
                }
                let Ok(bytes) = std::fs::read(&path_owned) else {
                    return;
                };
                let Ok((w, h, rgba)) = pigcode_computer_use::imaging::decode_png_to_rgba(&bytes)
                else {
                    return;
                };
                let expected = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|n| n.checked_mul(4));
                if expected != Some(rgba.len()) || rgba.is_empty() {
                    return;
                }
                if update_global {
                    pixels.update_rects(w, h, &rgba, &[[0, 0, w, h]]);
                }
                if let Some(handle) = win_pixels {
                    handle.update_rects(w, h, &rgba, &[[0, 0, w, h]]);
                }
                push_update(
                    &updates,
                    CuWorkerUpdate::AgentPreviewLoaded {
                        thread_id: thread_owned,
                        preview_key: key_owned,
                        size: (w, h),
                        label: label_owned,
                        sig: Some(sig),
                        update_global,
                    },
                    wake.as_ref(),
                );
            });
        if spawned.is_err() {
            self.preview_load_in_flight.store(false, Ordering::Release);
        }
        false
    }

    /// Decodes exact PNG bytes (e.g. from a tool step's `attachmentId`) off the UI thread and
    /// uploads directly into the specific floating preview window's independent `Pixels` handle.
    pub fn load_agent_preview_png_bytes_for_window(
        &mut self,
        thread_id: &str,
        preview_key: &str,
        bytes: Arc<[u8]>,
        label: &str,
        update_global: bool,
    ) {
        let win_handle = self
            .window_previews
            .entry(preview_key.to_owned())
            .or_default()
            .pixels
            .clone();
        let pixels = self.pixels.clone();
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        let thread_owned = thread_id.to_owned();
        let key_owned = preview_key.to_owned();
        let label_owned = label.to_owned();
        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-preview-bytes".to_owned())
                .spawn(move || {
                    let Ok((w, h, rgba)) =
                        pigcode_computer_use::imaging::decode_png_to_rgba(&bytes)
                    else {
                        return;
                    };
                    let expected = (w as usize)
                        .checked_mul(h as usize)
                        .and_then(|n| n.checked_mul(4));
                    if expected != Some(rgba.len()) || rgba.is_empty() {
                        return;
                    }
                    if update_global {
                        pixels.update_rects(w, h, &rgba, &[[0, 0, w, h]]);
                    }
                    win_handle.update_rects(w, h, &rgba, &[[0, 0, w, h]]);
                    push_update(
                        &updates,
                        CuWorkerUpdate::AgentPreviewLoaded {
                            thread_id: thread_owned,
                            preview_key: Some(key_owned),
                            size: (w, h),
                            label: label_owned,
                            sig: None,
                            update_global,
                        },
                        wake.as_ref(),
                    );
                }),
        );
    }

    /// Triggers native OS permission prompt / opens System Settings privacy pane for `kind`,
    /// and enables automatic background watching so the UI flips green the moment the user toggles it.
    pub fn request_permission(&mut self, kind: OsPermissionKind) -> String {
        match request_os_permission(kind) {
            Ok(msg) => {
                self.last_error = None;
                if !msg.contains("已授予") {
                    self.awaiting_permission = Some(kind);
                    self.awaiting_permission_since = Some(Instant::now());
                    self.last_perm_watch_poll = None;
                }
                self.refresh_permissions_only();
                msg
            }
            Err(err) => {
                self.last_error = Some(err.clone());
                err
            }
        }
    }

    /// Reveals the concrete macOS TCC / OS authorization target app in Finder / Explorer.
    pub fn reveal_permission_target(&mut self) -> String {
        match reveal_os_permission_target(&self.permission_target) {
            Ok(msg) => msg,
            Err(err) => err,
        }
    }

    /// Returns `true` when both core OS permissions (`Accessibility` and `ScreenCapture`) are ready.
    #[must_use]
    pub fn has_core_permissions(&self) -> bool {
        self.permissions.as_ref().is_some_and(|p| {
            matches!(
                p.accessibility,
                PermissionState::Granted | PermissionState::NotApplicable
            ) && matches!(
                p.screen_capture,
                PermissionState::Granted | PermissionState::NotApplicable
            )
        })
    }

    fn is_permission_kind_granted(&self, kind: OsPermissionKind) -> bool {
        self.permissions.as_ref().is_some_and(|p| {
            let state = match kind {
                OsPermissionKind::Accessibility => p.accessibility,
                OsPermissionKind::ScreenCapture => p.screen_capture,
                OsPermissionKind::InputMonitoring => p.input_monitoring,
            };
            matches!(
                state,
                PermissionState::Granted | PermissionState::NotApplicable
            )
        })
    }

    /// Lightweight background refresh of OS permission flags using ONE reusable worker thread
    /// (avoiding spawning a fresh OS thread + Tokio runtime every 1.2s).
    pub fn refresh_permissions_only(&mut self) {
        if self.perm_poll_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        self.last_perm_watch_poll = Some(Instant::now());
        if self.perm_worker_tx.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
            let in_flight = Arc::clone(&self.perm_poll_in_flight);
            let backend = Arc::clone(&self.backend);
            let updates = Arc::clone(&self.updates);
            let wake = self.wake_cb.clone();
            let spawned = std::thread::Builder::new()
                .name("pigcode-cu-perm-poll".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        in_flight.store(false, Ordering::Release);
                        return;
                    };
                    while rx.recv().is_ok() {
                        let _reset = AtomicFlagReset(Arc::clone(&in_flight));
                        rt.block_on(async {
                            if let Ok(perms) = backend.check_permissions().await {
                                push_update(
                                    &updates,
                                    CuWorkerUpdate::PermissionsOnly(perms),
                                    wake.as_ref(),
                                );
                            }
                        });
                    }
                    in_flight.store(false, Ordering::Release);
                });
            if spawned.is_ok() {
                self.perm_worker_tx = Some(tx);
            } else {
                self.perm_poll_in_flight.store(false, Ordering::Release);
                return;
            }
        }
        if let Some(tx) = &self.perm_worker_tx {
            match tx.try_send(()) {
                Ok(()) => {}
                Err(std::sync::mpsc::TrySendError::Full(())) => {}
                Err(std::sync::mpsc::TrySendError::Disconnected(())) => {
                    self.perm_worker_tx = None;
                    self.perm_poll_in_flight.store(false, Ordering::Release);
                }
            }
        }
    }

    /// Gently polls OS TCC status every ~1.2s while the Desktop Control settings page is open
    /// (or while awaiting a specific grant, including `InputMonitoring`) with a bounded 120s
    /// watchdog timeout on both so background polling never runs indefinitely.
    pub fn poll_permissions_if_needed(&mut self, active_on_settings_page: bool) {
        if let Some(since) = self.awaiting_permission_since
            && since.elapsed() >= PERMISSION_WATCH_TIMEOUT
        {
            self.awaiting_permission = None;
            self.awaiting_permission_since = None;
        }
        if let Some(kind) = self.awaiting_permission
            && self.is_permission_kind_granted(kind)
        {
            self.awaiting_permission = None;
            self.awaiting_permission_since = None;
        }
        if active_on_settings_page && !self.has_core_permissions() {
            self.settings_perm_watch_since
                .get_or_insert_with(Instant::now);
        } else {
            self.settings_perm_watch_since = None;
        }
        let settings_watch_active = self
            .settings_perm_watch_since
            .is_some_and(|since| since.elapsed() < PERMISSION_WATCH_TIMEOUT);
        let need_poll = self.awaiting_permission.is_some() || settings_watch_active;
        if !need_poll {
            return;
        }
        let due = self
            .last_perm_watch_poll
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(1200));
        if due {
            self.refresh_permissions_only();
        }
    }

    /// Toggles low-overhead live redacted preview streaming (`~2 fps`) through `Pixels::update_rects`.
    pub fn toggle_live_stream(&mut self) {
        if self.live_stream_enabled {
            self.live_stream_enabled = false;
            self.live_stream_stop.store(true, Ordering::SeqCst);
            return;
        }
        self.live_stream_enabled = true;
        let stop = Arc::new(AtomicBool::new(false));
        self.live_stream_stop = Arc::clone(&stop);

        let backend = Arc::clone(&self.backend);
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        let pixels = self.pixels.clone();
        let window_id = self.selected_window_id.clone();

        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-stream".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        while !stop.load(Ordering::Acquire) {
                            match backend.capture_rgba(window_id.as_deref()).await {
                                Ok(mut frame) => {
                                    let redacted_count = frame.sensitive_rects.len();
                                    if !frame.sensitive_rects.is_empty() {
                                        drop(redact_rectangles_rgba(
                                            &mut frame.rgba,
                                            frame.width,
                                            frame.height,
                                            &frame.sensitive_rects,
                                        ));
                                    }
                                    pixels.update_rects(
                                        frame.width,
                                        frame.height,
                                        &frame.rgba,
                                        &[[0, 0, frame.width, frame.height]],
                                    );
                                    let target_label = if let Some(wid) = window_id.as_deref() {
                                        if frame.display.name.is_empty()
                                            || frame
                                                .display
                                                .name
                                                .chars()
                                                .all(|c| c.is_ascii_digit())
                                        {
                                            format!("窗口 {wid}")
                                        } else {
                                            frame.display.name
                                        }
                                    } else if frame.display.name.is_empty() {
                                        "主显示器".to_owned()
                                    } else {
                                        frame.display.name
                                    };
                                    push_update(
                                        &updates,
                                        CuWorkerUpdate::PreviewCaptured {
                                            frame: Ok(PreviewFrame {
                                                size: (frame.width, frame.height),
                                                target_label,
                                                redacted_count: Some(redacted_count),
                                            }),
                                            ax_nodes: None,
                                        },
                                        wake.as_ref(),
                                    );
                                }
                                Err(err) => {
                                    push_update(
                                        &updates,
                                        CuWorkerUpdate::Error(err.to_string()),
                                        wake.as_ref(),
                                    );
                                    break;
                                }
                            }
                            tokio::time::sleep(Duration::from_millis(500)).await;
                        }
                    });
                }),
        );
    }

    /// Loads the latest redacted lines (at most 64 KiB from EOF) from
    /// `<profileDir>/logs/computer-use-audit.jsonl` off the UI thread.
    pub fn refresh_audit_tail(&mut self) {
        if self.audit_load_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let in_flight = Arc::clone(&self.audit_load_in_flight);
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        let path = resolve_audit_log_path();
        let spawned = std::thread::Builder::new()
            .name("pigcode-cu-audit".to_owned())
            .spawn(move || {
                let _reset = AtomicFlagReset(in_flight);
                let lines = read_audit_tail_lines(&path, MAX_AUDIT_TAIL_BYTES, 24);
                push_update(
                    &updates,
                    CuWorkerUpdate::AuditTailLoaded(lines),
                    wake.as_ref(),
                );
            });
        if spawned.is_err() {
            self.audit_load_in_flight.store(false, Ordering::Release);
        }
    }

    pub fn toggle_exclude_self_from_capture(&mut self) {
        self.exclude_self_from_capture = !self.exclude_self_from_capture;
        #[cfg(not(target_os = "macos"))]
        if let Some(cb) = &self.set_exclude_cb {
            cb(self.exclude_self_from_capture);
        }
        #[cfg(target_os = "macos")]
        let _ = &self.set_exclude_cb;
        if let Some(wn) = self.own_window_number {
            if self.exclude_self_from_capture {
                self.excluded_windows.add(u64::from(wn));
            } else {
                self.excluded_windows.remove(u64::from(wn));
            }
        }
    }

    pub fn trip_or_reset_kill_switch(&mut self) {
        if self.kill_switch.is_tripped() {
            self.kill_switch.reset();
            self.human_taken_over = false;
        } else {
            self.kill_switch.trip(KillSwitchReason::UserHotkey);
            self.human_taken_over = true;
        }
    }

    pub fn toggle_human_takeover(&mut self) {
        self.human_taken_over = !self.human_taken_over;
        if self.human_taken_over {
            self.kill_switch
                .trip(KillSwitchReason::HardwareInputTakeover);
        } else {
            self.kill_switch.reset();
        }
    }

    /// Queries native OS permissions, connected displays, and visible top-level windows asynchronously.
    pub fn refresh_environment(&mut self) {
        self.busy = true;
        self.last_error = None;
        let backend = Arc::clone(&self.backend);
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();

        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-env".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        let permissions = match backend.check_permissions().await {
                            Ok(p) => p,
                            Err(err) => {
                                push_update(
                                    &updates,
                                    CuWorkerUpdate::Error(err.to_string()),
                                    wake.as_ref(),
                                );
                                return;
                            }
                        };
                        let displays = backend.list_displays().await.unwrap_or_default();
                        let windows = backend.list_windows().await.unwrap_or_default();
                        push_update(
                            &updates,
                            CuWorkerUpdate::Environment {
                                permissions,
                                displays,
                                windows,
                            },
                            wake.as_ref(),
                        );
                    });
                }),
        );
    }

    /// Captures a single privacy-redacted frame (and optional AX tree when `include_ax` is true
    /// for Appshots) and publishes straight to `rune::Pixels::update_rects`.
    pub fn capture_preview(&mut self, include_ax: bool) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.last_error = None;
        let backend = Arc::clone(&self.backend);
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        let pixels = self.pixels.clone();
        let window_id = self.selected_window_id.clone();

        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-capture".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        let window_id = if include_ax && window_id.is_none() {
                            let focused = backend.list_windows().await.and_then(|windows| {
                                windows
                                    .into_iter()
                                    .find(|window| {
                                        window.is_focused && !window.is_sensitive_excluded
                                    })
                                    .map(|window| window.window_id)
                                    .ok_or_else(|| {
                                        BackendError::NotFound(
                                            "没有可采集的前台窗口，请先选择窗口".to_owned(),
                                        )
                                    })
                            });
                            match focused {
                                Ok(id) => Some(id),
                                Err(err) => {
                                    push_update(
                                        &updates,
                                        CuWorkerUpdate::Error(err.to_string()),
                                        wake.as_ref(),
                                    );
                                    return;
                                }
                            }
                        } else {
                            window_id
                        };
                        let frame = backend
                            .capture_screenshot(window_id.as_deref())
                            .await
                            .map(|mut frame| {
                                let redacted_count = (frame.scope != CaptureScope::PortalSelection)
                                    .then_some(frame.sensitive_rects.len());
                                if !frame.sensitive_rects.is_empty() {
                                    drop(redact_rectangles_rgba(
                                        &mut frame.rgba,
                                        frame.width,
                                        frame.height,
                                        &frame.sensitive_rects,
                                    ));
                                }
                                pixels.update_rects(
                                    frame.width,
                                    frame.height,
                                    &frame.rgba,
                                    &[[0, 0, frame.width, frame.height]],
                                );
                                PreviewFrame {
                                    size: (frame.width, frame.height),
                                    target_label: frame.display.name,
                                    redacted_count,
                                }
                            })
                            .map_err(|err| err.to_string());
                        let ax_nodes = if include_ax {
                            Some(backend.ax_snapshot(window_id.as_deref(), 8).await)
                        } else {
                            None
                        };
                        if ax_nodes.is_none()
                            && let Err(err) = frame
                        {
                            push_update(&updates, CuWorkerUpdate::Error(err), wake.as_ref());
                            return;
                        }
                        push_update(
                            &updates,
                            CuWorkerUpdate::PreviewCaptured { frame, ax_nodes },
                            wake.as_ref(),
                        );
                    });
                }),
        );
    }

    pub fn poll_updates(&mut self) -> bool {
        let mut changed = false;
        let ks_tripped = self.kill_switch.is_tripped();
        if ks_tripped != self.human_taken_over {
            self.human_taken_over = ks_tripped;
            changed = true;
        }
        let mut drained = Vec::new();
        {
            let mut guard = self.updates.lock().unwrap_or_else(|p| p.into_inner());
            while let Some(u) = guard.pop_front() {
                drained.push(u);
            }
        }
        if drained.is_empty() {
            return changed;
        }
        for u in drained {
            match u {
                CuWorkerUpdate::Environment {
                    permissions,
                    displays,
                    windows,
                } => {
                    self.busy = false;
                    self.apply_permission_update(permissions);
                    self.displays = displays;
                    self.windows = windows;
                    self.last_error = None;
                    changed = true;
                }
                CuWorkerUpdate::PermissionsOnly(permissions) => {
                    let prev = self.permissions.clone();
                    self.apply_permission_update(permissions);
                    if self.permissions != prev {
                        changed = true;
                    }
                }
                CuWorkerUpdate::PreviewCaptured { frame, ax_nodes } => {
                    self.busy = false;
                    self.active_preview_key = None;
                    changed = true;
                    self.last_error = None;
                    match frame {
                        Ok(frame) => {
                            self.frame_count = self.frame_count.saturating_add(1);
                            self.rendered_thread_id = None;
                            self.last_frame_size = Some(frame.size);
                            self.last_capture_label = frame.target_label;
                            self.last_redacted_regions = frame.redacted_count;
                        }
                        Err(err) => {
                            self.last_frame_size = None;
                            self.last_error = Some(err);
                        }
                    }
                    if let Some(result) = ax_nodes {
                        self.last_appshot_ax_nodes = None;
                        self.last_appshot_nodes.clear();
                        match result {
                            Ok(nodes) => {
                                self.last_appshot_ax_nodes = Some(nodes.len());
                                self.last_appshot_nodes = nodes;
                                self.inspector_drawer_open = true;
                            }
                            Err(err) => {
                                self.last_error.get_or_insert_with(|| err.to_string());
                            }
                        }
                    }
                }
                CuWorkerUpdate::AgentPreviewLoaded {
                    thread_id,
                    preview_key,
                    size,
                    label,
                    sig,
                    update_global,
                } => {
                    if update_global {
                        self.frame_count = self.frame_count.saturating_add(1);
                        self.rendered_thread_id = Some(thread_id);
                        self.last_frame_size = Some(size);
                        if !label.trim().is_empty() {
                            self.last_capture_label = label.clone();
                        }
                        if let Some(sig) = sig {
                            self.last_agent_preview_sig = Some(sig);
                        }
                        changed = true;
                    }
                    if let Some(pk) = preview_key {
                        let resolved = self.resolve_preview_key(&pk).to_owned();
                        if let Some(entry) = self.window_previews.get_mut(&resolved) {
                            entry.frame_count = entry.frame_count.saturating_add(1);
                            entry.last_frame_size = Some(size);
                            if !label.trim().is_empty() {
                                entry.label = label;
                            }
                            changed = true;
                        }
                    }
                }
                CuWorkerUpdate::AuditTailLoaded(lines) => {
                    self.audit_lines = lines;
                    changed = true;
                }
                CuWorkerUpdate::Error(msg) => {
                    self.busy = false;
                    self.live_stream_enabled = false;
                    self.live_stream_stop.store(true, Ordering::SeqCst);
                    self.last_error = Some(msg);
                    changed = true;
                }
            }
        }
        changed
    }

    fn apply_permission_update(&mut self, permissions: PermissionStatus) {
        let was_ax = self.permissions.as_ref().is_some_and(|p| {
            matches!(
                p.accessibility,
                PermissionState::Granted | PermissionState::NotApplicable
            )
        });
        let was_scr = self.permissions.as_ref().is_some_and(|p| {
            matches!(
                p.screen_capture,
                PermissionState::Granted | PermissionState::NotApplicable
            )
        });
        let was_inp = self.permissions.as_ref().is_some_and(|p| {
            matches!(
                p.input_monitoring,
                PermissionState::Granted | PermissionState::NotApplicable
            )
        });
        let now_ax = matches!(
            permissions.accessibility,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let now_scr = matches!(
            permissions.screen_capture,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let now_inp = matches!(
            permissions.input_monitoring,
            PermissionState::Granted | PermissionState::NotApplicable
        );

        if self.permissions.is_some() {
            if !was_ax && now_ax {
                self.newly_granted_toast = Some("「辅助功能」权限已授权生效".to_owned());
            } else if !was_scr && now_scr {
                self.newly_granted_toast = Some("「屏幕录制」权限已授权生效".to_owned());
            } else if !was_inp && now_inp {
                self.newly_granted_toast = Some("「输入监控」权限已授权生效".to_owned());
            }
        }

        if let Some(awaiting) = self.awaiting_permission {
            let satisfied = match awaiting {
                OsPermissionKind::Accessibility => now_ax,
                OsPermissionKind::ScreenCapture => now_scr,
                OsPermissionKind::InputMonitoring => now_inp,
            };
            if satisfied {
                self.awaiting_permission = None;
                self.awaiting_permission_since = None;
            }
        }

        self.execution_tier = permissions.recommended_tier;
        self.permissions = Some(permissions);
    }

    #[must_use]
    pub fn tier_label(&self) -> &'static str {
        match self.execution_tier {
            ExecutionTier::DirectHost => "本机控制",
            ExecutionTier::HeadlessCompositor => "无头后台",
            ExecutionTier::IsolatedSandbox => "隔离沙箱",
        }
    }

    /// Returns a clean human-readable display label for the currently selected target or latest frame.
    #[must_use]
    pub fn active_target_label(&self) -> String {
        if let Some(wid) = self.selected_window_id.as_deref() {
            if let Some(win) = self.windows.iter().find(|w| w.window_id == wid) {
                if !win.app_name.trim().is_empty() {
                    return win.app_name.clone();
                }
                if !win.title.trim().is_empty() {
                    return win.title.clone();
                }
            }
            return "指定窗口".to_owned();
        }
        "主显示器".to_owned()
    }

    /// Brings a target application window to the foreground off the UI thread (used when
    /// double-clicking an in-app floating preview window).
    pub fn focus_target_app(&self, app_name: &str) {
        let app = app_name.trim().to_owned();
        if app.is_empty() {
            return;
        }
        let backend = Arc::clone(&self.backend);
        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-focus".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        let action = pigcode_computer_use::ComputerAction::FocusApp { app };
                        let target = backend
                            .inspect_target(&action, None)
                            .await
                            .unwrap_or_default();
                        drop(backend.execute_action(&action, &target, 0).await);
                    });
                }),
        );
    }

    /// Resolves a clean human-readable caption label for the latest captured frame (avoiding raw
    /// numeric `CGWindowID` strings).
    #[must_use]
    pub fn display_capture_label(&self) -> String {
        let raw = self.last_capture_label.trim();
        if raw.is_empty() || raw.chars().all(|c| c.is_ascii_digit()) {
            if let Some(win) = self.windows.iter().find(|w| w.window_id == raw)
                && !win.app_name.trim().is_empty()
            {
                return win.app_name.clone();
            }
            if let Some(wid) = self.selected_window_id.as_deref()
                && let Some(win) = self.windows.iter().find(|w| w.window_id == wid)
                && !win.app_name.trim().is_empty()
            {
                return win.app_name.clone();
            }
            return "桌面画面".to_owned();
        }
        raw.to_owned()
    }
}

#[must_use]
pub fn permission_state_label(state: PermissionState) -> &'static str {
    match state {
        PermissionState::Granted => "已授权",
        PermissionState::Denied => "未授权",
        PermissionState::NotDetermined => "待检测",
        PermissionState::NotApplicable => "免授权",
    }
}

fn push_update(
    updates: &Arc<Mutex<VecDeque<CuWorkerUpdate>>>,
    item: CuWorkerUpdate,
    wake: Option<&Arc<dyn Fn() + Send + Sync>>,
) {
    {
        let mut guard = updates.lock().unwrap_or_else(|p| p.into_inner());
        guard.push_back(item);
    }
    if let Some(cb) = wake {
        cb();
    }
}

fn read_audit_tail_lines(path: &std::path::Path, max_bytes: u64, limit: usize) -> Vec<String> {
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let start = len.saturating_sub(max_bytes);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let raw = String::from_utf8_lossy(&buf);
    // Drop a potentially split leading UTF-8 line when reading from a mid-file offset.
    let slice = if start > 0 {
        raw.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        raw.as_ref()
    };
    slice.lines().rev().take(limit).map(str::to_owned).collect()
}

fn resolve_audit_log_path() -> PathBuf {
    let profile_dir = std::env::var_os("PIGCODE_PROFILE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| pigcode_host::HostConfig::local_default().profile_dir);
    profile_dir.join("logs").join("computer-use-audit.jsonl")
}
