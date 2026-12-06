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

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    Error(String),
}

/// Live UI state for `WorkbenchTabKind::ComputerUse`.
pub struct ComputerUsePaneState {
    pub pixels: Pixels,
    pub excluded_windows: ExcludedWindowRegistry,
    pub exclude_self_from_capture: bool,
    pub own_window_number: Option<u32>,
    pub kill_switch: KillSwitch,
    pub human_taken_over: bool,
    pub execution_tier: ExecutionTier,
    pub permissions: Option<PermissionStatus>,
    pub permission_target: OsPermissionTarget,
    pub awaiting_permission: Option<OsPermissionKind>,
    pub newly_granted_toast: Option<String>,
    last_perm_watch_poll: Option<Instant>,
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
    pub selected_window_id: Option<String>,
    pub frame_count: u64,
    pub last_frame_size: Option<(u32, u32)>,
    pub last_capture_label: String,
    last_agent_preview_sig: Option<(PathBuf, std::time::SystemTime, u64)>,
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
            excluded_windows,
            exclude_self_from_capture: true,
            own_window_number: None,
            kill_switch: KillSwitch::new("Ctrl+Shift+Esc"),
            human_taken_over: false,
            execution_tier,
            permissions: None,
            permission_target: detect_os_permission_target(),
            awaiting_permission: None,
            newly_granted_toast: None,
            last_perm_watch_poll: None,
            displays: Vec::new(),
            windows: Vec::new(),
            selected_window_id: None,
            frame_count: 0,
            last_frame_size: None,
            last_capture_label: "尚未抓取桌面画面".to_owned(),
            last_agent_preview_sig: None,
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

    /// Loads the latest Host-persisted redacted PNG preview captured by an Agent Computer Use tool
    /// into `self.pixels` so both the inline chat preview card and Workbench live pane update live.
    pub fn load_agent_preview_png(&mut self, path: &std::path::Path, label: &str) -> bool {
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let sig = (path.to_path_buf(), modified, meta.len());
        if self.last_agent_preview_sig.as_ref() == Some(&sig) {
            return false;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        let Ok((w, h, rgba)) = pigcode_computer_use::imaging::decode_png_to_rgba(&bytes) else {
            return false;
        };
        self.pixels.update_rects(w, h, &rgba, &[[0, 0, w, h]]);
        self.frame_count = self.frame_count.saturating_add(1);
        self.last_frame_size = Some((w, h));
        if !label.trim().is_empty() {
            self.last_capture_label = label.to_owned();
        }
        self.last_agent_preview_sig = Some(sig);
        true
    }

    /// Triggers native OS permission prompt / opens System Settings privacy pane for `kind`,
    /// and enables automatic background watching so the UI flips green the moment the user toggles it.
    pub fn request_permission(&mut self, kind: OsPermissionKind) -> String {
        match request_os_permission(kind) {
            Ok(msg) => {
                self.last_error = None;
                if !msg.contains("已授予") {
                    self.awaiting_permission = Some(kind);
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

    /// Lightweight background refresh of OS permission flags only (no window enumeration).
    pub fn refresh_permissions_only(&mut self) {
        self.last_perm_watch_poll = Some(Instant::now());
        let backend = Arc::clone(&self.backend);
        let updates = Arc::clone(&self.updates);
        let wake = self.wake_cb.clone();
        drop(
            std::thread::Builder::new()
                .name("pigcode-cu-perm-poll".to_owned())
                .spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };
                    rt.block_on(async move {
                        if let Ok(perms) = backend.check_permissions().await {
                            push_update(
                                &updates,
                                CuWorkerUpdate::PermissionsOnly(perms),
                                wake.as_ref(),
                            );
                        }
                    });
                }),
        );
    }

    /// Gently polls OS TCC status every ~1.2s while the Computer Control settings page is open
    /// (or while awaiting a grant) and core permissions are not yet granted, stopping automatically
    /// once both switches turn green.
    pub fn poll_permissions_if_needed(&mut self, active_on_settings_page: bool) {
        if self.has_core_permissions() {
            self.awaiting_permission = None;
            return;
        }
        if !active_on_settings_page && self.awaiting_permission.is_none() {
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
                                    push_update(
                                        &updates,
                                        CuWorkerUpdate::PreviewCaptured {
                                            frame: Ok(PreviewFrame {
                                                size: (frame.width, frame.height),
                                                target_label: frame.display.name,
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

    /// Loads the latest redacted lines from `<profileDir>/logs/computer-use-audit.jsonl`.
    pub fn refresh_audit_tail(&mut self) {
        let path = resolve_audit_log_path();
        let Ok(raw) = std::fs::read_to_string(&path) else {
            self.audit_lines.clear();
            return;
        };
        let lines: Vec<String> = raw.lines().rev().take(24).map(str::to_owned).collect();
        self.audit_lines = lines;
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
        let mut drained = Vec::new();
        {
            let mut guard = self.updates.lock().unwrap_or_else(|p| p.into_inner());
            while let Some(u) = guard.pop_front() {
                drained.push(u);
            }
        }
        if drained.is_empty() {
            return false;
        }
        let mut changed = false;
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
                    changed = true;
                    self.last_error = None;
                    match frame {
                        Ok(frame) => {
                            self.frame_count = self.frame_count.saturating_add(1);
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
        let now_ax = matches!(
            permissions.accessibility,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let now_scr = matches!(
            permissions.screen_capture,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let now_inp = matches!(
            permissions.input_injection,
            PermissionState::Granted | PermissionState::NotApplicable
        );

        if self.permissions.is_some() {
            if !was_ax && now_ax {
                self.newly_granted_toast = Some("「辅助功能」权限已授权生效".to_owned());
            } else if !was_scr && now_scr {
                self.newly_granted_toast = Some("「屏幕录制」权限已授权生效".to_owned());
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
            }
        }

        self.execution_tier = permissions.recommended_tier;
        self.permissions = Some(permissions);
    }

    #[must_use]
    pub fn tier_label(&self) -> &'static str {
        match self.execution_tier {
            ExecutionTier::DirectHost => "直控模式 (DirectHost)",
            ExecutionTier::HeadlessCompositor => "无头合成器 (Headless)",
            ExecutionTier::IsolatedSandbox => "隔离沙箱 (Sandbox)",
        }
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

fn resolve_audit_log_path() -> PathBuf {
    let profile_dir = std::env::var_os("PIGCODE_PROFILE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| pigcode_host::HostConfig::local_default().profile_dir);
    profile_dir.join("logs").join("computer-use-audit.jsonl")
}
