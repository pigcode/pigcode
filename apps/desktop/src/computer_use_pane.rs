//! Native Computer Use floating preview buffers, permissions diagnostics, self-capture
//! exclusion, target app focus, and emergency kill-switch runtime state for `pigcode-desktop`
//! (Rune).
//!
//! Architecture invariants:
//! - Maintains `unsafe_code = "forbid"` in `pigcode-desktop` by delegating all OS FFI to
//!   `pigcode-computer-use-native`.
//! - Uploads live screen/window previews through `rune::Pixels::update_rects` (steady-state zero
//!   GPU texture reallocation, zero `ImageCache` pollution).
//! - Calls Rune `WindowHandle::set_exclude_from_capture(bool)` and registers `window_number()` in
//!   `ExcludedWindowRegistry` to guarantee Pigcode never screenshots itself.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Maximum duration to keep background-polling TCC after clicking "去授权".
const PERMISSION_WATCH_TIMEOUT: Duration = Duration::from_secs(120);

struct AtomicFlagReset(Arc<AtomicBool>);
impl Drop for AtomicFlagReset {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

use pigcode_computer_use::{
    KillSwitch, KillSwitchReason, LiveFrame, PermissionState, PermissionStatus, PlatformBackend,
    WindowInfo, WindowStreamHandle,
};
use pigcode_computer_use_native::{
    ExcludedWindowRegistry, OsPermissionKind, OsPermissionTarget, default_native_backend,
    detect_os_permission_target, request_os_permission, reveal_os_permission_target,
};
use rune::Pixels;
use tracing::debug;

const LIVE_STREAM_MAX_DIM: u32 = 960;
const LIVE_STREAM_FPS: u32 = 10;

/// Independent live GPU pixel buffer and frame stats for a single floating Computer Use window.
pub struct CuWindowPreview {
    pub pixels: Pixels,
    pub frame_count: u64,
    pub live_frame_count: u64,
    pub last_frame_size: Option<(u32, u32)>,
    pub label: String,
    pub updated_at: Option<Instant>,
}

impl Default for CuWindowPreview {
    fn default() -> Self {
        Self {
            pixels: Pixels::new(),
            frame_count: 0,
            live_frame_count: 0,
            last_frame_size: None,
            label: String::new(),
            updated_at: None,
        }
    }
}

struct ActiveWindowLiveStream {
    thread_id: String,
    window_id: String,
    label: String,
    handle: Box<dyn WindowStreamHandle>,
}

struct PendingLiveStreamFrame {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    label: String,
}

enum CuWorkerUpdate {
    Environment {
        permissions: PermissionStatus,
        windows: Vec<WindowInfo>,
    },
    PermissionsOnly(PermissionStatus),
    AgentPreviewLoaded {
        thread_id: String,
        preview_key: Option<String>,
        size: (u32, u32),
        label: String,
        sig: Option<(PathBuf, std::time::SystemTime, u64)>,
        update_global: bool,
    },
}

/// Background Computer Use runtime state (permissions, kill switch, self-capture exclusion,
/// target window focus, and per-window floating preview buffers).
pub struct ComputerUsePaneState {
    pub pixels: Pixels,
    pub window_previews: HashMap<String, CuWindowPreview>,
    renamed_preview_keys: HashMap<String, String>,
    live_streams: HashMap<String, ActiveWindowLiveStream>,
    pending_live_frames: Arc<Mutex<HashMap<String, PendingLiveStreamFrame>>>,
    pub excluded_windows: ExcludedWindowRegistry,
    pub exclude_self_from_capture: bool,
    pub own_window_number: Option<u32>,
    pub kill_switch: KillSwitch,
    last_kill_switch_tripped: bool,
    pub permissions: Option<PermissionStatus>,
    pub permission_target: OsPermissionTarget,
    pub awaiting_permission: Option<OsPermissionKind>,
    awaiting_permission_since: Option<Instant>,
    pub newly_granted_toast: Option<String>,
    last_perm_watch_poll: Option<Instant>,
    settings_perm_watch_since: Option<Instant>,
    perm_poll_in_flight: Arc<AtomicBool>,
    perm_worker_tx: Option<std::sync::mpsc::SyncSender<()>>,
    pub windows: Vec<WindowInfo>,
    pub frame_count: u64,
    pub rendered_thread_id: Option<String>,
    pub last_frame_size: Option<(u32, u32)>,
    pub last_capture_label: String,
    last_agent_preview_sig: Option<(PathBuf, std::time::SystemTime, u64)>,
    last_agent_preview_check: Option<Instant>,
    preview_load_in_flight: Arc<AtomicBool>,
    backend: Arc<dyn PlatformBackend>,
    updates: Arc<Mutex<VecDeque<CuWorkerUpdate>>>,
    wake_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    set_exclude_cb: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    #[cfg(test)]
    last_focused_app: Arc<Mutex<Option<String>>>,
}

impl Default for ComputerUsePaneState {
    fn default() -> Self {
        let excluded_windows = ExcludedWindowRegistry::new();
        let backend = default_native_backend(excluded_windows.clone());
        Self {
            pixels: Pixels::new(),
            window_previews: HashMap::new(),
            renamed_preview_keys: HashMap::new(),
            live_streams: HashMap::new(),
            pending_live_frames: Arc::new(Mutex::new(HashMap::new())),
            excluded_windows,
            exclude_self_from_capture: true,
            own_window_number: None,
            kill_switch: KillSwitch::new("Ctrl+Shift+Esc"),
            last_kill_switch_tripped: false,
            permissions: None,
            permission_target: detect_os_permission_target(),
            awaiting_permission: None,
            awaiting_permission_since: None,
            newly_granted_toast: None,
            last_perm_watch_poll: None,
            settings_perm_watch_since: None,
            perm_poll_in_flight: Arc::new(AtomicBool::new(false)),
            perm_worker_tx: None,
            windows: Vec::new(),
            frame_count: 0,
            rendered_thread_id: None,
            last_frame_size: None,
            last_capture_label: "尚未抓取桌面画面".to_owned(),
            last_agent_preview_sig: None,
            last_agent_preview_check: None,
            preview_load_in_flight: Arc::new(AtomicBool::new(false)),
            backend,
            updates: Arc::new(Mutex::new(VecDeque::new())),
            wake_cb: None,
            set_exclude_cb: None,
            #[cfg(test)]
            last_focused_app: Arc::new(Mutex::new(None)),
        }
    }
}

impl Drop for ComputerUsePaneState {
    fn drop(&mut self) {
        self.stop_all_live_streams();
    }
}

impl ComputerUsePaneState {
    /// Returns the shared native/mock [`PlatformBackend`] used for live window streams and point
    /// occlusion checks.
    #[must_use]
    pub fn backend(&self) -> &Arc<dyn PlatformBackend> {
        &self.backend
    }

    /// Replaces the shared [`ExcludedWindowRegistry`] and rebuilds the native backend against it
    /// so main window, indicator, and ghost cursor overlays share one exclusion set.
    pub fn replace_excluded_windows(&mut self, excluded_windows: ExcludedWindowRegistry) {
        self.excluded_windows = excluded_windows.clone();
        self.backend = default_native_backend(excluded_windows);
    }

    #[cfg(test)]
    pub fn set_backend_for_test(&mut self, backend: Arc<dyn PlatformBackend>) {
        self.stop_all_live_streams();
        self.backend = backend;
    }

    #[must_use]
    pub fn kill_switch_tripped(&self) -> bool {
        self.kill_switch.is_tripped()
    }

    #[must_use]
    pub fn active_live_stream_count(&self) -> usize {
        self.live_streams.len()
    }

    #[must_use]
    pub fn is_streaming_preview(&self, preview_key: &str) -> bool {
        let resolved = self.resolve_preview_key(preview_key);
        self.live_streams.contains_key(resolved)
    }

    #[must_use]
    pub fn has_live_stream_frames(&self, preview_key: &str) -> bool {
        let resolved = self.resolve_preview_key(preview_key);
        self.window_previews
            .get(resolved)
            .is_some_and(|w| w.live_frame_count > 0)
    }

    /// Starts (or refreshes) a persistent per-window live preview stream (`SCStream` on macOS,
    /// throttled window worker on Windows/Linux). Uses a bounded Drop-Oldest inbox per
    /// `preview_key` and falls back silently to static tool PNGs if streaming is unsupported.
    pub fn ensure_live_stream_for_window(
        &mut self,
        thread_id: &str,
        preview_key: &str,
        window_id: &str,
        label: &str,
    ) -> bool {
        let clean_wid = window_id.trim();
        if clean_wid.is_empty() {
            return false;
        }
        let resolved = self.resolve_preview_key(preview_key).to_owned();
        if let Some(existing) = self.live_streams.get_mut(&resolved)
            && existing.window_id == clean_wid
        {
            existing.thread_id = thread_id.to_owned();
            if !label.trim().is_empty() {
                existing.label = label.to_owned();
            }
            return true;
        }

        self.stop_live_stream_for_window(&resolved);

        let pending = Arc::clone(&self.pending_live_frames);
        let wake = self.wake_cb.clone();
        let pk_owned = resolved.clone();
        let label_owned = label.to_owned();
        let on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync> = Arc::new(move |frame| {
            let expected = (frame.width as usize)
                .checked_mul(frame.height as usize)
                .and_then(|n| n.checked_mul(4));
            if expected != Some(frame.rgba.len()) || frame.rgba.is_empty() {
                return;
            }
            {
                let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
                // Drop-Oldest: keep only the latest unconsumed frame per active preview window.
                guard.insert(
                    pk_owned.clone(),
                    PendingLiveStreamFrame {
                        width: frame.width,
                        height: frame.height,
                        rgba: frame.rgba,
                        label: label_owned.clone(),
                    },
                );
            }
            if let Some(cb) = wake.as_ref() {
                cb();
            }
        });

        match self.backend.start_window_stream(
            clean_wid,
            LIVE_STREAM_MAX_DIM,
            LIVE_STREAM_FPS,
            on_frame,
        ) {
            Ok(handle) => {
                let preview = self.window_previews.entry(resolved.clone()).or_default();
                if preview.label.trim().is_empty() && !label.trim().is_empty() {
                    preview.label = label.to_owned();
                }
                self.live_streams.insert(
                    resolved,
                    ActiveWindowLiveStream {
                        thread_id: thread_id.to_owned(),
                        window_id: clean_wid.to_owned(),
                        label: label.to_owned(),
                        handle,
                    },
                );
                true
            }
            Err(err) => {
                debug!(
                    window_id = clean_wid,
                    preview_key = %resolved,
                    error = %err,
                    "live window stream unavailable; keeping static tool PNG fallback"
                );
                false
            }
        }
    }

    pub fn stop_live_stream_for_window(&mut self, preview_key: &str) {
        let resolved = self.resolve_preview_key(preview_key).to_owned();
        if let Some(stream) = self.live_streams.remove(&resolved) {
            stream.handle.stop();
        }
        if resolved != preview_key
            && let Some(stream) = self.live_streams.remove(preview_key)
        {
            stream.handle.stop();
        }
    }

    pub fn stop_live_streams_for_thread(&mut self, thread_id: &str) {
        let keys: Vec<String> = self
            .live_streams
            .iter()
            .filter(|(_, s)| s.thread_id == thread_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if let Some(stream) = self.live_streams.remove(&key) {
                stream.handle.stop();
            }
        }
    }

    pub fn stop_live_streams_except_thread(&mut self, keep_thread_id: &str) {
        let keys: Vec<String> = self
            .live_streams
            .iter()
            .filter(|(_, s)| s.thread_id != keep_thread_id)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            if let Some(stream) = self.live_streams.remove(&key) {
                stream.handle.stop();
            }
        }
    }

    pub fn stop_all_live_streams(&mut self) {
        let streams: Vec<ActiveWindowLiveStream> =
            self.live_streams.drain().map(|(_, s)| s).collect();
        for stream in streams {
            stream.handle.stop();
        }
    }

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
        self.stop_live_stream_for_window(preview_key);
        {
            let mut pending = self
                .pending_live_frames
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            pending.remove(preview_key);
        }
        self.window_previews.remove(preview_key);
        self.renamed_preview_keys
            .retain(|k, v| k != preview_key && v != preview_key);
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
        if let Some(stream) = self.live_streams.remove(old_key) {
            if self.live_streams.contains_key(new_key) {
                stream.handle.stop();
            } else {
                self.live_streams.insert(new_key.to_owned(), stream);
            }
        }
        {
            let mut pending = self
                .pending_live_frames
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(frame) = pending.remove(old_key) {
                pending.entry(new_key.to_owned()).or_insert(frame);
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
        if let Some(pk) = preview_key
            && self.is_streaming_preview(pk)
            && self.has_live_stream_frames(pk)
        {
            return false;
        }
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
        if self.is_streaming_preview(preview_key) && self.has_live_stream_frames(preview_key) {
            return;
        }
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
                if !msg.contains("已授予") {
                    self.awaiting_permission = Some(kind);
                    self.awaiting_permission_since = Some(Instant::now());
                    self.last_perm_watch_poll = None;
                }
                self.refresh_permissions_only();
                msg
            }
            Err(err) => err,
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
            self.last_kill_switch_tripped = false;
        } else {
            self.kill_switch.trip(KillSwitchReason::UserHotkey);
            self.last_kill_switch_tripped = true;
            self.stop_all_live_streams();
        }
    }

    /// Queries native OS permissions and visible top-level windows asynchronously.
    pub fn refresh_environment(&mut self) {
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
                        let Ok(permissions) = backend.check_permissions().await else {
                            return;
                        };
                        let windows = backend.list_windows().await.unwrap_or_default();
                        push_update(
                            &updates,
                            CuWorkerUpdate::Environment {
                                permissions,
                                windows,
                            },
                            wake.as_ref(),
                        );
                    });
                }),
        );
    }

    pub fn poll_updates(&mut self) -> bool {
        let mut changed = false;
        let ks_tripped = self.kill_switch.is_tripped();
        if ks_tripped != self.last_kill_switch_tripped {
            self.last_kill_switch_tripped = ks_tripped;
            if ks_tripped {
                self.stop_all_live_streams();
            }
            changed = true;
        }

        // Drain Drop-Oldest live window stream frames directly into GPU `Pixels` (zero disk I/O).
        let live_frames: Vec<(String, PendingLiveStreamFrame)> = {
            let mut guard = self
                .pending_live_frames
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.drain().collect()
        };
        for (raw_key, frame) in live_frames {
            let resolved = self.resolve_preview_key(&raw_key).to_owned();
            if !self.window_previews.contains_key(&resolved)
                && !self.live_streams.contains_key(&resolved)
            {
                continue;
            }
            let entry = self.window_previews.entry(resolved.clone()).or_default();
            if entry.last_frame_size == Some((frame.width, frame.height)) {
                entry.pixels.update_rects(
                    frame.width,
                    frame.height,
                    &frame.rgba,
                    &[[0, 0, frame.width, frame.height]],
                );
            } else {
                entry.pixels = Pixels::from_rgba(frame.width, frame.height, frame.rgba);
            }
            entry.frame_count = entry.frame_count.saturating_add(1);
            entry.live_frame_count = entry.live_frame_count.saturating_add(1);
            entry.last_frame_size = Some((frame.width, frame.height));
            entry.updated_at = Some(Instant::now());
            if !frame.label.trim().is_empty() {
                entry.label = frame.label;
            } else if let Some(stream) = self.live_streams.get(&resolved)
                && !stream.label.trim().is_empty()
            {
                entry.label = stream.label.clone();
            }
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
                    windows,
                } => {
                    self.apply_permission_update(permissions);
                    self.windows = windows;
                    changed = true;
                }
                CuWorkerUpdate::PermissionsOnly(permissions) => {
                    let prev = self.permissions.clone();
                    self.apply_permission_update(permissions);
                    if self.permissions != prev {
                        changed = true;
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
                        let live_owns = self.live_streams.contains_key(&resolved);
                        if let Some(entry) = self.window_previews.get_mut(&resolved)
                            && !(live_owns && entry.live_frame_count > 0)
                        {
                            entry.frame_count = entry.frame_count.saturating_add(1);
                            entry.last_frame_size = Some(size);
                            entry.updated_at = Some(Instant::now());
                            if !label.trim().is_empty() {
                                entry.label = label;
                            }
                            changed = true;
                        }
                    }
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

        self.permissions = Some(permissions);
    }

    /// Brings a target application window to the foreground off the UI thread (used when
    /// double-clicking an in-app floating preview window).
    pub fn focus_target_app(&self, app_name: &str) {
        let app = app_name.trim().to_owned();
        if app.is_empty() {
            return;
        }
        #[cfg(test)]
        {
            *self
                .last_focused_app
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(app);
        }
        #[cfg(not(test))]
        {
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
    }

    #[cfg(test)]
    #[must_use]
    pub fn last_focused_app(&self) -> Option<String> {
        self.last_focused_app
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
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
