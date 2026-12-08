//! Native Linux Computer Use driver (`ExecutionTier::HeadlessCompositor` default + Wayland/X11).
//!
//! Surpasses ChatGPT/Codex (which currently lacks Linux Computer Use) by defaulting to an isolated
//! headless display (`Xvfb` / headless compositor — zero cursor/focus contention and zero user
//! permission prompts), while also supporting live X11 (`x11rb` + `xtest`, `MIT OR Apache-2.0`)
//! and Wayland XDG Desktop Portal / AT-SPI2 environment diagnostics.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::{
    ActionExecution, ActionVerification, AppIdentity, AxNode, BackendError, CaptureFreshness,
    CaptureScope, ComputerAction, DisplayInfo, ExecutionTier, LiveFrame, MouseButton,
    OcclusionProbe, PermissionState, PermissionStatus, PlatformBackend, PolicyEngine, RectI32,
    ScrollDirection, TargetContext, WindowInfo, WindowStreamHandle,
};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, ConnectionExt as _, ImageFormat,
    MOTION_NOTIFY_EVENT, Window,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

use crate::linux_accessibility::{self as atspi, ElementRef, X11SnapshotTarget};
use crate::{
    ExcludedWindowRegistry, compute_sensitive_rects, input_window, start_polling_window_stream,
    verify_window,
};

/// RAII isolated headless display guard (`Xvfb :<n> -screen 0 WxHx24 -nolisten tcp`).
/// Enables zero-focus-contention Computer Use on Linux (including pure Wayland hosts).
pub struct HeadlessDisplayGuard {
    pub display: String,
    child: std::process::Child,
}

impl HeadlessDisplayGuard {
    /// Spawns an isolated `Xvfb` instance on the first free display number in `:90..:120`.
    pub fn spawn(width: u32, height: u32) -> Result<Self, BackendError> {
        for num in 90..120u32 {
            let lock_path = format!("/tmp/.X{num}-lock");
            if std::path::Path::new(&lock_path).exists() {
                continue;
            }
            let display = format!(":{num}");
            let screen = format!("{width}x{height}x24");
            let mut child = std::process::Command::new("Xvfb")
                .args([&display, "-screen", "0", &screen, "-nolisten", "tcp"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| {
                    BackendError::Execution(format!(
                        "无法启动 Xvfb 无头合成器（请安装 xorg-server-xvfb / xvfb）：{e}"
                    ))
                })?;

            // Wait up to 1.5s for the X11 Unix socket `/tmp/.X11-unix/X<num>` to become ready.
            let sock = format!("/tmp/.X11-unix/X{num}");
            for _ in 0..30 {
                if std::path::Path::new(&sock).exists() {
                    return Ok(Self { display, child });
                }
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            drop(child.kill());
            drop(child.wait());
        }
        Err(BackendError::Execution(
            "未能在 :90..:120 范围内分配空闲 Xvfb 无头显示号".to_owned(),
        ))
    }
}

impl Drop for HeadlessDisplayGuard {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

/// Concrete Linux [`PlatformBackend`].
#[derive(Clone)]
pub struct LinuxNativeBackend {
    excluded: ExcludedWindowRegistry,
    display_name: Option<String>,
    headless_display: bool,
    ax_cache: Arc<Mutex<HashMap<String, ElementRef>>>,
}

impl LinuxNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        let isolated_display = std::env::var("PIGCODE_HEADLESS_DISPLAY")
            .ok()
            .filter(|s| !s.is_empty());
        let headless_display = isolated_display.is_some();
        let display_name =
            isolated_display.or_else(|| std::env::var("DISPLAY").ok().filter(|s| !s.is_empty()));
        Self {
            excluded,
            display_name,
            headless_display,
            ax_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn element_ref(&self, id: &str, window_id: Option<&str>) -> Result<ElementRef, BackendError> {
        self.check_accessibility_window(window_id)?;
        let element = self
            .ax_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| {
                BackendError::NotFound("AT-SPI 元素引用已过期，请重新观察".to_owned())
            })?;
        if window_id.is_some_and(|id| id != element.window.window_id) {
            return Err(BackendError::NotFound(
                "AT-SPI 元素不属于指定窗口".to_owned(),
            ));
        }
        if !element.window.window_id.starts_with("atspi:") {
            let live = input_window(
                self.list_windows_sync()?,
                Some(&element.window.window_id),
                None,
            )?;
            verify_window(Some(&element.window), &live)?;
        }
        Ok(element)
    }

    fn check_accessibility_window(&self, window_id: Option<&str>) -> Result<(), BackendError> {
        if self.headless_display && window_id.is_some_and(|id| id.starts_with("atspi:")) {
            return Err(BackendError::PermissionDenied(
                "独立 X11 显示只能访问该显示中已枚举的窗口".to_owned(),
            ));
        }
        Ok(())
    }

    fn cursor_position_sync(&self) -> Result<[i32; 2], BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;
        let ptr = conn
            .query_pointer(root)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .map_err(|e| BackendError::Execution(e.to_string()))?;
        Ok([i32::from(ptr.root_x), i32::from(ptr.root_y)])
    }

    fn inspect_physical_target(
        &self,
        action: &ComputerAction,
        window_id: Option<&str>,
    ) -> Result<TargetContext, BackendError> {
        if window_id.is_some_and(|id| id.starts_with("atspi:")) {
            return Err(BackendError::NotConnected {
                os: "linux",
                detail: "该窗口可用 AT-SPI 元素动作，物理输入需要同一 X11 会话".to_owned(),
            });
        }
        if window_id.is_some() && matches!(action, ComputerAction::OpenApp { .. }) {
            return Err(BackendError::Execution(
                "请在窗口绑定批次之外打开应用".to_owned(),
            ));
        }
        if let ComputerAction::OpenApp { app } = action {
            let (_launch, identity) = resolve_linux_launch_target(app)?;
            if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
                return Err(BackendError::PermissionDenied(reason));
            }
            return Ok(TargetContext {
                app_identity: Some(identity),
                ..Default::default()
            });
        }
        let coordinate = if action.uses_cursor_position() {
            Some(self.cursor_position_sync()?)
        } else {
            action.target_coordinate()
        };
        let windows = self.list_windows_sync()?;
        if let ComputerAction::FocusApp { app } = action {
            let query = app.trim().to_lowercase();
            let window = windows
                .into_iter()
                .find(|window| {
                    window_id.is_none_or(|id| id == window.window_id)
                        && (window.app_name.to_lowercase().contains(&query)
                            || window.title.to_lowercase().contains(&query))
                })
                .ok_or_else(|| BackendError::NotFound("找不到与请求匹配的 X11 窗口".to_owned()))?;
            if window.is_sensitive_excluded {
                return Err(BackendError::PermissionDenied(
                    "目标窗口受桌面操作保护".to_owned(),
                ));
            }
            return Ok(TargetContext {
                window: Some(window),
                window_scoped: window_id.is_some(),
                ..Default::default()
            });
        }
        let window = input_window(windows, window_id, coordinate)?;
        if let Some(point) = coordinate {
            self.verify_pointer_window(&window, point)?;
        }
        if let ComputerAction::Drag { end, .. } = action {
            if !window.bounds.contains(end[0], end[1]) {
                return Err(BackendError::Execution(
                    "拖拽的起点和终点必须在同一个窗口内".to_owned(),
                ));
            }
            self.verify_pointer_window(&window, *end)?;
        }
        Ok(TargetContext {
            window: Some(window),
            coordinate,
            window_scoped: window_id.is_some(),
            ..Default::default()
        })
    }

    fn verify_pointer_window(
        &self,
        window: &WindowInfo,
        [x, y]: [i32; 2],
    ) -> Result<(), BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;
        let x = i16::try_from(x).map_err(x11_error)?;
        let y = i16::try_from(y).map_err(x11_error)?;
        let hit = conn
            .translate_coordinates(root, root, x, y)
            .map_err(x11_error)?
            .reply()
            .map_err(x11_error)?
            .child;
        let mut client = window.window_id.parse::<Window>().map_err(x11_error)?;
        // A reparenting WM may put the client inside a frame directly below the root.
        for _ in 0..16 {
            let parent = conn
                .query_tree(client)
                .map_err(x11_error)?
                .reply()
                .map_err(x11_error)?
                .parent;
            if parent == root {
                if hit == client {
                    return Ok(());
                }
                break;
            }
            if parent == 0 || parent == client {
                break;
            }
            client = parent;
        }
        Err(BackendError::NotFound(
            "操作坐标被其他 X11 窗口覆盖".to_owned(),
        ))
    }

    fn snapshot_target(
        &self,
        windows: Vec<WindowInfo>,
        window_id: Option<&str>,
    ) -> Result<X11SnapshotTarget, BackendError> {
        let window = input_window(windows.clone(), window_id, None)?;
        let unique_title = windows
            .iter()
            .filter(|other| other.pid == window.pid && other.title == window.title)
            .take(2)
            .count()
            == 1;
        let frame_bounds = (!unique_title)
            .then(|| self.x11_frame_bounds(&window))
            .flatten();
        Ok(X11SnapshotTarget {
            window,
            frame_bounds,
            unique_title,
        })
    }

    fn x11_frame_bounds(&self, window: &WindowInfo) -> Option<RectI32> {
        let (conn, _) = self.connect_x11().ok()?;
        let client = window.window_id.parse::<Window>().ok()?;
        let extents = intern_atom(&conn, b"_NET_FRAME_EXTENTS").ok()?;
        let reply = conn
            .get_property(false, client, extents, AtomEnum::CARDINAL, 0, 4)
            .ok()?
            .reply()
            .ok()?;
        let mut extents = reply.value32()?;
        let left = extents.next()?;
        let right = extents.next()?;
        let top = extents.next()?;
        let bottom = extents.next()?;
        let bounds = window.bounds;
        Some(RectI32::new(
            bounds.x.checked_sub(i32::try_from(left).ok()?)?,
            bounds.y.checked_sub(i32::try_from(top).ok()?)?,
            bounds.width.checked_add(left)?.checked_add(right)?,
            bounds.height.checked_add(top)?.checked_add(bottom)?,
        ))
    }

    fn connect_x11(&self) -> Result<(x11rb::rust_connection::RustConnection, usize), BackendError> {
        x11rb::connect(self.display_name.as_deref()).map_err(|err| {
            let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
            if wayland {
                BackendError::PermissionDenied(format!(
                    "当前为纯 Wayland 会话且未检测到 X11/Xvfb 隔离显示（{err}）；推荐启动独立无头合成器（如 `Xvfb :99 -screen 0 1280x800x24` 并设 `PIGCODE_HEADLESS_DISPLAY=:99`）或通过 XDG Desktop Portal 协作模式授权。"
                ))
            } else {
                BackendError::NotConnected {
                    os: "linux",
                    detail: format!("无法连接 X11/Xvfb 显示器：{err}"),
                }
            }
        })
    }

    fn list_displays_sync(&self) -> Result<Vec<DisplayInfo>, BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let screen = &conn.setup().roots[screen_num];
        use x11rb::protocol::randr::ConnectionExt as _;
        if let Some(reply) = conn
            .randr_get_monitors(screen.root, true)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            && !reply.monitors.is_empty()
        {
            return Ok(reply
                .monitors
                .into_iter()
                .map(|m| {
                    let name = conn
                        .get_atom_name(m.name)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .and_then(|r| String::from_utf8(r.name).ok())
                        .unwrap_or_else(|| format!("Monitor {}", m.name));
                    DisplayInfo {
                        id: format!("x11_monitor_{}_{}", screen.root, m.name),
                        name,
                        origin_x: i32::from(m.x),
                        origin_y: i32::from(m.y),
                        logical_width: u32::from(m.width),
                        logical_height: u32::from(m.height),
                        physical_width: u32::from(m.width),
                        physical_height: u32::from(m.height),
                        scale_factor: 1.0,
                        is_primary: m.primary,
                    }
                })
                .collect());
        }
        let w = u32::from(screen.width_in_pixels);
        let h = u32::from(screen.height_in_pixels);
        Ok(vec![DisplayInfo {
            id: format!("x11_screen_{screen_num}"),
            name: self
                .display_name
                .clone()
                .unwrap_or_else(|| "Linux Display".to_owned()),
            origin_x: 0,
            origin_y: 0,
            logical_width: w,
            logical_height: h,
            physical_width: w,
            physical_height: h,
            scale_factor: 1.0,
            is_primary: true,
        }])
    }

    fn list_windows_sync(&self) -> Result<Vec<WindowInfo>, BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;
        let my_pid = std::process::id();

        let atom_client_list = intern_atom(&conn, b"_NET_CLIENT_LIST")?;
        let atom_stacking = intern_atom(&conn, b"_NET_CLIENT_LIST_STACKING")?;
        let atom_active_win = intern_atom(&conn, b"_NET_ACTIVE_WINDOW")?;
        let atom_wm_name = intern_atom(&conn, b"_NET_WM_NAME")?;
        let atom_wm_pid = intern_atom(&conn, b"_NET_WM_PID")?;
        let atom_gtk_app_id = intern_atom(&conn, b"_GTK_APPLICATION_ID")?;
        let atom_utf8 = intern_atom(&conn, b"UTF8_STRING")?;

        let mut active_wid = conn
            .get_property(false, root, atom_active_win, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next())
            .filter(|&w| w != 0);

        let read_windows = |atom| -> Option<Vec<Window>> {
            let reply = conn
                .get_property(false, root, atom, AtomEnum::WINDOW, 0, 256)
                .ok()?
                .reply()
                .ok()?;
            Some(reply.value32()?.collect())
        };
        // EWMH reports the stacking list bottom-to-top. Hit matching needs the frontmost window first.
        let mut client_wids =
            if let Some(mut stacking) = read_windows(atom_stacking).filter(|w| !w.is_empty()) {
                stacking.reverse();
                stacking
            } else {
                read_windows(atom_client_list).unwrap_or_default()
            };

        // Bare Xvfb (no EWMH window manager) leaves `_NET_CLIENT_LIST*` empty; fall back to
        // querying viewable top-level windows directly from the root tree.
        if client_wids.is_empty()
            && let Ok(Ok(tree)) = conn.query_tree(root).map(|c| c.reply())
        {
            use x11rb::protocol::xproto::MapState;
            let mut viewable = Vec::new();
            for wid in tree.children.into_iter().rev() {
                if let Ok(Ok(attrs)) = conn.get_window_attributes(wid).map(|c| c.reply())
                    && attrs.map_state == MapState::VIEWABLE
                    && !attrs.override_redirect
                {
                    viewable.push(wid);
                }
            }
            client_wids = viewable;
        }
        if active_wid.is_none()
            && let Ok(Ok(focus)) = conn.get_input_focus().map(|c| c.reply())
            && focus.focus > 1
        {
            let mut cur = focus.focus;
            for _ in 0..16 {
                if client_wids.contains(&cur) {
                    active_wid = Some(cur);
                    break;
                }
                let Ok(Ok(tree)) = conn.query_tree(cur).map(|c| c.reply()) else {
                    break;
                };
                if tree.parent == 0 || tree.parent == root || tree.parent == cur {
                    break;
                }
                cur = tree.parent;
            }
        }

        let mut out = Vec::new();
        for wid in client_wids {
            let Some(geom) = conn.get_geometry(wid).ok().and_then(|c| c.reply().ok()) else {
                continue;
            };
            if geom.width < 10 || geom.height < 10 {
                continue;
            }
            let coords = conn
                .translate_coordinates(wid, root, 0, 0)
                .ok()
                .and_then(|c| c.reply().ok());
            let (x, y) = coords.map_or((i32::from(geom.x), i32::from(geom.y)), |c| {
                (i32::from(c.dst_x), i32::from(c.dst_y))
            });
            let title = read_x11_string(&conn, wid, atom_wm_name, atom_utf8)
                .or_else(|| {
                    read_x11_string(
                        &conn,
                        wid,
                        AtomEnum::WM_NAME.into(),
                        AtomEnum::STRING.into(),
                    )
                })
                .unwrap_or_default();
            let wm_class = read_x11_string(
                &conn,
                wid,
                AtomEnum::WM_CLASS.into(),
                AtomEnum::STRING.into(),
            )
            .unwrap_or_default();
            let pid = conn
                .get_property(false, wid, atom_wm_pid, AtomEnum::CARDINAL, 0, 1)
                .ok()
                .and_then(|c| c.reply().ok())
                .and_then(|r| r.value32()?.next())
                .unwrap_or(0);
            let verified_exe = if pid != 0 {
                std::fs::read_link(format!("/proc/{pid}/exe"))
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            } else {
                None
            };
            let identity_unverified = verified_exe.is_none();
            let exe_name = verified_exe.unwrap_or_else(|| "unknown".to_owned());
            let gtk_app_id = read_x11_string(&conn, wid, atom_gtk_app_id, atom_utf8)
                .map(|s| s.trim_matches('\0').trim().to_owned())
                .filter(|s| !s.is_empty());
            let desktop_id = gtk_app_id
                .map(|id| {
                    if id.ends_with(".desktop") {
                        id
                    } else {
                        format!("{id}.desktop")
                    }
                })
                .or_else(|| {
                    wm_class
                        .split('\0')
                        .rfind(|s| !s.is_empty())
                        .map(|s| format!("{}.desktop", s.to_ascii_lowercase()))
                });
            let flatpak_id = atspi::read_linux_flatpak_id(pid);

            let identity = AppIdentity::Linux {
                desktop_id,
                flatpak_id,
                exe_name,
            };
            let is_sensitive_excluded = identity_unverified
                || pid == my_pid
                || self.excluded.contains(u64::from(wid))
                || PolicyEngine::hard_block_reason(&identity).is_some();

            let is_focused = active_wid == Some(wid);
            out.push(WindowInfo {
                window_id: wid.to_string(),
                pid,
                title: if title.is_empty() {
                    wm_class.replace('\0', " ")
                } else {
                    title
                },
                app_name: wm_class
                    .split('\0')
                    .find(|s| !s.is_empty())
                    .unwrap_or("linux-app")
                    .to_owned(),
                identity,
                bounds: RectI32::new(x, y, u32::from(geom.width), u32::from(geom.height)),
                is_focused,
                is_minimized: false,
                is_sensitive_excluded,
                subrole: None,
                text_preview: None,
                is_main: is_focused,
                onscreen: true,
            });
        }
        Ok(out)
    }

    fn capture_rgba_sync(&self, window_id: Option<&str>) -> Result<RawCaptureFrame, BackendError> {
        self.capture_x11_region(window_id, None)
    }

    fn capture_x11_region(
        &self,
        window_id: Option<&str>,
        monitor: Option<DisplayInfo>,
    ) -> Result<RawCaptureFrame, BackendError> {
        if window_id.is_some_and(|id| id.starts_with("atspi:")) {
            self.check_accessibility_window(window_id)?;
            return Err(BackendError::NotConnected {
                os: "linux",
                detail: "当前 Wayland 窗口支持 AT-SPI 观察。需要截图时，请单独请求 Portal 并在系统界面确认范围。".to_owned(),
            });
        }
        if window_id.is_none() && self.screenshot_consent(None).is_some() {
            return Err(BackendError::NotConnected {
                os: "linux",
                detail: "Wayland 截图需要单次 Portal 授权。".to_owned(),
            });
        }
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;
        let target_win = if let Some(wid_str) = window_id {
            let win = input_window(self.list_windows_sync()?, Some(wid_str), None)?;
            win.window_id
                .parse::<u32>()
                .map_err(|_| BackendError::NotFound(format!("invalid X11 window ID `{wid_str}`")))?
        } else {
            root
        };

        let geom = conn
            .get_geometry(target_win)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .map_err(|e| BackendError::Execution(format!("X11 GetGeometry failed: {e}")))?;
        let (x, y, width, height) = if let Some(d) = &monitor {
            let invalid = || BackendError::NotFound("显示布局已变化，请重新观察".into());
            let x = i16::try_from(d.origin_x).map_err(|_| invalid())?;
            let y = i16::try_from(d.origin_y).map_err(|_| invalid())?;
            let w = u16::try_from(d.physical_width).map_err(|_| invalid())?;
            let h = u16::try_from(d.physical_height).map_err(|_| invalid())?;
            if x < 0
                || y < 0
                || u32::from(x as u16) + u32::from(w) > u32::from(geom.width)
                || u32::from(y as u16) + u32::from(h) > u32::from(geom.height)
            {
                return Err(invalid());
            }
            (x, y, w, h)
        } else {
            (0, 0, geom.width, geom.height)
        };
        let (w, h) = (u32::from(width), u32::from(height));
        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                target_win,
                x,
                y,
                width,
                height,
                u32::MAX,
            )
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .map_err(|e| BackendError::Execution(format!("X11 GetImage failed: {e}")))?;

        let mut rgba = reply.data;
        if rgba.len() == (w as usize) * (h as usize) * 4 {
            let (chunks, _) = rgba.as_chunks_mut::<4>();
            for px in chunks {
                px.swap(0, 2); // BGRX -> RGBA
                px[3] = 255;
            }
        } else {
            return Err(BackendError::Execution(format!(
                "unexpected X11 ZPixmap byte length {} for {}x{}",
                rgba.len(),
                w,
                h
            )));
        }

        let origin = conn
            .translate_coordinates(target_win, root, 0, 0)
            .map_err(|e| BackendError::Execution(e.to_string()))?
            .reply()
            .map_err(|e| BackendError::Execution(e.to_string()))?;
        let display = monitor.unwrap_or_else(|| DisplayInfo {
            id: format!("x11_{target_win}"),
            name: "Linux Display".to_owned(),
            origin_x: i32::from(origin.dst_x),
            origin_y: i32::from(origin.dst_y),
            logical_width: w,
            logical_height: h,
            physical_width: w,
            physical_height: h,
            scale_factor: 1.0,
            is_primary: target_win == root,
        });
        let sensitive_rects = if window_id.is_some() {
            Vec::new()
        } else {
            let wins = self.list_windows_sync()?;
            compute_sensitive_rects(&wins, &display, w, h)
        };

        Ok(RawCaptureFrame {
            width: w,
            height: h,
            rgba,
            freshness: CaptureFreshness::Unverified,
            scope: if window_id.is_some() {
                CaptureScope::Window
            } else {
                CaptureScope::Display
            },
            display,
            sensitive_rects,
        })
    }

    fn execute_action_sync(
        &self,
        action: &ComputerAction,
        target: &TargetContext,
    ) -> Result<String, BackendError> {
        if let ComputerAction::OpenApp { app } = action {
            let (launch, identity) =
                resolve_linux_launch_target(app).map_err(BackendError::before_delivery)?;
            if target.app_identity.as_ref() != Some(&identity) {
                return Err(
                    BackendError::NotFound("Linux 启动目标已变化，请重新观察".to_owned())
                        .before_delivery(),
                );
            }
            let mut cmd = match launch {
                LinuxLaunchTarget::DesktopId(id) => {
                    let mut c = std::process::Command::new("gtk-launch");
                    c.args(["--", &id]);
                    c
                }
                LinuxLaunchTarget::FlatpakId(id) => {
                    let mut c = std::process::Command::new("flatpak");
                    c.args(["run", "--", &id]);
                    c
                }
            };
            if let Some(disp) = &self.display_name {
                cmd.env("DISPLAY", disp);
            }
            cmd.spawn()
                .map_err(|e| BackendError::Execution(format!("启动 Linux 应用失败: {e}")))?;
            return Ok(format!("launched `{}`", app.trim()));
        }
        if !action.is_read_only() {
            let window_id = target
                .window
                .as_ref()
                .filter(|_| target.window_scoped)
                .map(|w| w.window_id.as_str());
            let live = self
                .inspect_physical_target(action, window_id)
                .map_err(BackendError::before_delivery)?;
            if !target.same_target(&live) {
                return Err(
                    BackendError::NotFound("X11 输入目标已变化，请重新观察".to_owned())
                        .before_delivery(),
                );
            }
            if matches!(
                action,
                ComputerAction::Type { .. }
                    | ComputerAction::Paste { .. }
                    | ComputerAction::Key { .. }
                    | ComputerAction::HoldKey { .. }
            ) && !live.window.as_ref().is_some_and(|w| w.is_focused)
            {
                return Err(BackendError::PermissionDenied(
                    "Linux X11 全局键盘/粘贴需要目标窗口位于前台".to_owned(),
                )
                .before_delivery());
            }
        }
        let (conn, screen_num) = self.connect_x11().map_err(BackendError::before_delivery)?;
        let root = conn.setup().roots[screen_num].root;

        match action {
            ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. } => {
                use x11rb::protocol::xproto::{ClientMessageEvent, EventMask};
                let w = target
                    .window
                    .as_ref()
                    .filter(|_| target.window_scoped)
                    .ok_or_else(|| {
                        BackendError::NotFound("缺少目标窗口".into()).before_delivery()
                    })?;
                let wid = w.window_id.parse::<u32>().map_err(|_| {
                    BackendError::NotFound("无效 X11 窗口".into()).before_delivery()
                })?;
                let data = match action {
                    ComputerAction::MoveWindow { x, y } => {
                        [10 | (3 << 8) | (2 << 12), *x as u32, *y as u32, 0, 0]
                    }
                    ComputerAction::ResizeWindow { width, height } => {
                        [10 | (12 << 8) | (2 << 12), 0, 0, *width, *height]
                    }
                    _ => unreachable!(),
                };
                let atom = intern_atom(&conn, b"_NET_MOVERESIZE_WINDOW")?;
                conn.send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ClientMessageEvent::new(32, wid, atom, data),
                )
                .map_err(x11_error)?
                .check()
                .map_err(x11_error)?;
                for _ in 0..15 {
                    if self.list_windows_sync()?.iter().any(|live| {
                        w.same_window(live) && action.matches_window_bounds(live.bounds)
                    }) {
                        return Ok("已核实窗口几何".into());
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(BackendError::Execution(
                    "窗口管理器未确认请求的位置或尺寸，请重新观察".into(),
                ))
            }
            ComputerAction::MouseMove { coordinate } => {
                send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, *coordinate)?;
                Ok(format!("moved to ({}, {})", coordinate[0], coordinate[1]))
            }
            ComputerAction::Click { button, clicks, .. } => {
                if let Some(point) = target.coordinate {
                    send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, point)?;
                }
                let btn = match button {
                    MouseButton::Left => 1u8,
                    MouseButton::Middle => 2u8,
                    MouseButton::Right => 3u8,
                };
                for _ in 0..(*clicks).clamp(1, 3) {
                    send_pointer_event(&conn, root, BUTTON_PRESS_EVENT, btn, [0, 0])?;
                    send_pointer_event(&conn, root, BUTTON_RELEASE_EVENT, btn, [0, 0])?;
                }
                Ok(format!("clicked {button:?}"))
            }
            ComputerAction::Scroll {
                direction, amount, ..
            } => {
                let btn = match direction {
                    ScrollDirection::Up => 4u8,
                    ScrollDirection::Down => 5u8,
                    ScrollDirection::Left => 6u8,
                    ScrollDirection::Right => 7u8,
                };
                if let Some(point) = target.coordinate {
                    send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, point)?;
                }
                for _ in 0..amount.saturating_abs().clamp(1, 12) {
                    send_pointer_event(&conn, root, BUTTON_PRESS_EVENT, btn, [0, 0])?;
                    send_pointer_event(&conn, root, BUTTON_RELEASE_EVENT, btn, [0, 0])?;
                }
                Ok(format!("scrolled {direction:?} {amount}"))
            }
            ComputerAction::FocusApp { .. } => {
                let win = target
                    .window
                    .as_ref()
                    .ok_or_else(|| BackendError::NotFound("没有已确认的 X11 窗口".to_owned()))?;
                let wid = win
                    .window_id
                    .parse::<u32>()
                    .map_err(|_| BackendError::Execution("invalid X11 window id".to_owned()))?;
                let atom_active = intern_atom(&conn, b"_NET_ACTIVE_WINDOW")?;
                let ev = x11rb::protocol::xproto::ClientMessageEvent::new(
                    32,
                    wid,
                    atom_active,
                    [1u32, 0, 0, 0, 0],
                );
                conn.send_event(
                    false,
                    root,
                    x11rb::protocol::xproto::EventMask::SUBSTRUCTURE_REDIRECT
                        | x11rb::protocol::xproto::EventMask::SUBSTRUCTURE_NOTIFY,
                    ev,
                )
                .map_err(|e| BackendError::Execution(e.to_string()))?;
                conn.flush()
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                for _ in 0..15 {
                    let active = conn
                        .get_property(false, root, atom_active, AtomEnum::WINDOW, 0, 1)
                        .ok()
                        .and_then(|cookie| cookie.reply().ok())
                        .and_then(|reply| reply.value32()?.next());
                    if active == Some(wid) {
                        return Ok(format!("focused {}", win.title));
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(BackendError::Execution(
                    "X11 窗口管理器未将目标切换到前台".to_owned(),
                ))
            }
            ComputerAction::Drag { start, end, .. } => {
                send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, *start)?;
                send_pointer_event(&conn, root, BUTTON_PRESS_EVENT, 1, [0, 0])?;
                let steps = 8i32;
                for i in 1..=steps {
                    let x = start[0] + (end[0] - start[0]) * i / steps;
                    let y = start[1] + (end[1] - start[1]) * i / steps;
                    send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, [x, y])?;
                    std::thread::sleep(Duration::from_millis(8));
                }
                send_pointer_event(&conn, root, BUTTON_RELEASE_EVENT, 1, [0, 0])?;
                Ok(format!(
                    "dragged ({}, {}) -> ({}, {})",
                    start[0], start[1], end[0], end[1]
                ))
            }
            ComputerAction::MouseDown { button } => {
                if let Some(point) = target.coordinate {
                    send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, point)?;
                }
                let btn = match button {
                    MouseButton::Left => 1u8,
                    MouseButton::Middle => 2u8,
                    MouseButton::Right => 3u8,
                };
                send_pointer_event(&conn, root, BUTTON_PRESS_EVENT, btn, [0, 0])?;
                Ok(format!("mouse_down {button:?}"))
            }
            ComputerAction::MouseUp { button } => {
                if let Some(point) = target.coordinate {
                    send_pointer_event(&conn, root, MOTION_NOTIFY_EVENT, 0, point)?;
                }
                let btn = match button {
                    MouseButton::Left => 1u8,
                    MouseButton::Middle => 2u8,
                    MouseButton::Right => 3u8,
                };
                send_pointer_event(&conn, root, BUTTON_RELEASE_EVENT, btn, [0, 0])?;
                Ok(format!("mouse_up {button:?}"))
            }
            ComputerAction::Type { text } => {
                // Prefer xdotool on X11 for full Unicode typing; fall back to XTest ASCII keycodes.
                let mut xdo = std::process::Command::new("xdotool");
                if let Some(disp) = &self.display_name {
                    xdo.env("DISPLAY", disp);
                }
                if xdo
                    .args(["type", "--delay", "8", "--", text])
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    return Ok(format!("typed {} chars", text.chars().count()));
                }
                send_x11_text_fallback(&conn, root, text)?;
                Ok(format!("typed {} chars", text.chars().count()))
            }
            ComputerAction::Paste { text, format } => {
                if target.is_password_field {
                    return Err(BackendError::PermissionDenied(
                        "目标控件为密码输入框，禁止通过剪贴板粘贴内容".to_owned(),
                    )
                    .before_delivery());
                }
                let _guard = crate::ClipboardGuard::swap_for_paste_for_display(
                    text,
                    *format,
                    self.display_name.as_deref(),
                )
                .map_err(BackendError::before_delivery)?;
                let mut xdo = std::process::Command::new("xdotool");
                if let Some(disp) = &self.display_name {
                    xdo.env("DISPLAY", disp);
                }
                if !xdo
                    .args(["key", "--", "ctrl+v"])
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    send_x11_key_combo_fallback(&conn, root, "Ctrl+V", 1)?;
                }
                std::thread::sleep(Duration::from_millis(80));
                Ok(format!(
                    "pasted {} chars ({format:?})",
                    text.chars().count()
                ))
            }
            ComputerAction::Key { combo, repeat } => {
                let times = (*repeat).clamp(1, 100);
                let mut xdo = std::process::Command::new("xdotool");
                if let Some(disp) = &self.display_name {
                    xdo.env("DISPLAY", disp);
                }
                xdo.args(["key", "--repeat", &times.to_string(), "--", combo]);
                if xdo.status().is_ok_and(|s| s.success()) {
                    return Ok(format!("pressed `{combo}` x{times}"));
                }
                send_x11_key_combo_fallback(&conn, root, combo, u32::from(times))?;
                Ok(format!("pressed `{combo}` x{times}"))
            }
            ComputerAction::HoldKey { combo, duration_ms } => {
                let ms = (*duration_ms).min(30_000);
                let mut down = std::process::Command::new("xdotool");
                if let Some(disp) = &self.display_name {
                    down.env("DISPLAY", disp);
                }
                if down
                    .args(["keydown", "--", combo])
                    .status()
                    .is_ok_and(|s| s.success())
                {
                    std::thread::sleep(Duration::from_millis(ms));
                    let mut up = std::process::Command::new("xdotool");
                    if let Some(disp) = &self.display_name {
                        up.env("DISPLAY", disp);
                    }
                    drop(up.args(["keyup", "--", combo]).status());
                    return Ok(format!("held `{combo}` for {ms}ms"));
                }
                send_x11_hold_key_fallback(&conn, root, combo, ms)?;
                Ok(format!("held `{combo}` for {ms}ms"))
            }
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                Ok(format!("waited {duration_ms}ms"))
            }
            other => Err(BackendError::Execution(format!(
                "Linux 不支持直接执行 {}，可使用 AT-SPI 元素动作",
                other.kind_name()
            ))
            .before_delivery()),
        }
    }
}

impl PlatformBackend for LinuxNativeBackend {
    fn execution_tier(&self) -> ExecutionTier {
        if self.headless_display {
            ExecutionTier::HeadlessCompositor
        } else {
            ExecutionTier::DirectHost
        }
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            let has_x11 = self.connect_x11().is_ok();
            let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
            let has_atspi = tokio::time::timeout(atspi::OBSERVATION_TIMEOUT, atspi::available())
                .await
                .unwrap_or(false);
            let mut guidance = Vec::new();
            if !has_x11 {
                guidance.push(
                    "推荐启动独立无头显示（`Xvfb :99 -screen 0 1280x800x24` 并设置 `PIGCODE_HEADLESS_DISPLAY=:99`）实现零光标冲突真后台模式。"
                        .to_owned(),
                );
            }
            if has_wayland {
                guidance.push(
                    "Wayland 支持 AT-SPI 应用观察。单次桌面截图需要通过 XDG Desktop Portal 确认授权范围。"
                        .to_owned(),
                );
            }
            Ok(PermissionStatus {
                os: "linux".to_owned(),
                screen_capture: if has_x11 && self.screenshot_consent(None).is_none() {
                    PermissionState::Granted
                } else {
                    PermissionState::NotDetermined
                },
                accessibility: if has_atspi {
                    PermissionState::Granted
                } else {
                    PermissionState::NotDetermined
                },
                input_injection: if has_x11 {
                    PermissionState::Granted
                } else {
                    PermissionState::NotDetermined
                },
                input_monitoring: PermissionState::NotApplicable,
                recommended_tier: ExecutionTier::HeadlessCompositor,
                guidance,
            })
        })
    }

    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
        Box::pin(async { self.list_displays_sync() })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
        Box::pin(async {
            if self.headless_display {
                return self.list_windows_sync();
            }
            let mut windows = self.list_windows_sync().unwrap_or_default();
            if windows.is_empty() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
                match with_atspi_deadline(atspi::list_windows()).await {
                    Ok(accessible) => {
                        let x11_count = windows.len();
                        for window in accessible {
                            if !windows[..x11_count].iter().any(|native| {
                                native.pid == window.pid
                                    && native.title == window.title
                                    && (native.bounds == window.bounds
                                        || self.x11_frame_bounds(native) == Some(window.bounds))
                            }) {
                                windows.push(window);
                            }
                        }
                    }
                    Err(err) if windows.is_empty() => return Err(err),
                    Err(_) => {}
                }
            }
            Ok(windows)
        })
    }

    fn inspect_target<'a>(
        &'a self,
        action: &'a ComputerAction,
        window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        Box::pin(async move {
            if let Some(element_id) = action.element_id() {
                let element = self.element_ref(element_id, window_id)?;
                with_atspi_deadline(atspi::verify(&element)).await?;
                return Ok(TargetContext {
                    window: Some(element.window),
                    window_scoped: true,
                    is_password_field: element.password,
                    ..Default::default()
                });
            }
            let mut ctx = self.inspect_physical_target(action, window_id)?;
            if matches!(
                action,
                ComputerAction::Type { .. }
                    | ComputerAction::Paste { .. }
                    | ComputerAction::Key { .. }
                    | ComputerAction::HoldKey { .. }
            ) && let Some(win) = &ctx.window
                && tokio::time::timeout(
                    Duration::from_millis(400),
                    atspi::focused_is_password(win.pid),
                )
                .await
                .unwrap_or(false)
            {
                ctx.is_password_field = true;
            }
            Ok(ctx)
        })
    }

    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.capture_rgba_sync(wid.as_deref()) })
    }

    fn capture_display(&self, id: &str) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let id = id.to_owned();
        Box::pin(async move {
            let display = self
                .list_displays_sync()?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| BackendError::NotFound("目标显示器不可用".into()))?;
            self.capture_x11_region(None, Some(display))
        })
    }

    fn capture_screenshot(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        if self.screenshot_consent(window_id).is_some() {
            Box::pin(crate::linux_portal::screenshot())
        } else {
            self.capture_rgba(window_id)
        }
    }

    fn screenshot_consent(&self, window_id: Option<&str>) -> Option<&'static str> {
        (window_id.is_none() && !self.headless_display && std::env::var_os("WAYLAND_DISPLAY").is_some())
            .then_some("允许本次 Wayland 截图请求。Portal 会按桌面设置处理截图范围，截图无法自动匹配敏感窗口脱敏规则。")
    }

    fn ax_snapshot(
        &self,
        window_id: Option<&str>,
        max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        Box::pin(async move {
            self.check_accessibility_window(window_id.as_deref())?;
            let x11_window = match window_id.as_deref() {
                Some(id) if !id.starts_with("atspi:") => {
                    Some(self.snapshot_target(self.list_windows_sync()?, Some(id))?)
                }
                None => {
                    let windows = self.list_windows_sync().unwrap_or_default();
                    if self.headless_display || windows.iter().any(|window| window.is_focused) {
                        Some(self.snapshot_target(windows, None)?)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let (nodes, refs) = with_atspi_deadline(atspi::snapshot(
                window_id.as_deref(),
                x11_window.as_ref(),
                max_depth,
            ))
            .await?;
            *self.ax_cache.lock().unwrap_or_else(|p| p.into_inner()) = refs;
            Ok(nodes)
        })
    }

    fn ax_password_rects(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<Vec<RectI32>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        Box::pin(async move {
            self.check_accessibility_window(window_id.as_deref())?;
            let x11_window = match window_id.as_deref() {
                Some(id) if !id.starts_with("atspi:") => {
                    Some(self.snapshot_target(self.list_windows_sync()?, Some(id))?)
                }
                None => {
                    let windows = self.list_windows_sync().unwrap_or_default();
                    if self.headless_display || windows.iter().any(|window| window.is_focused) {
                        Some(self.snapshot_target(windows, None)?)
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let (nodes, _refs) = with_atspi_deadline(atspi::snapshot(
                window_id.as_deref(),
                x11_window.as_ref(),
                6,
            ))
            .await?;
            Ok(nodes
                .into_iter()
                .filter(|n| n.is_password)
                .filter_map(|n| n.bounds)
                .collect())
        })
    }

    fn resolve_ax_elements<'a>(
        &'a self,
        window_id: Option<&'a str>,
        element_ids: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<AxNode>, BackendError>> {
        let window_id = window_id.map(str::to_owned);
        let ids: Vec<String> = element_ids.iter().take(256).cloned().collect();
        Box::pin(async move {
            let mut out = Vec::with_capacity(ids.len());
            let started = std::time::Instant::now();
            for id in &ids {
                if started.elapsed() >= std::time::Duration::from_secs(10) {
                    break;
                }
                let element = match self.element_ref(id, window_id.as_deref()) {
                    Ok(element) => element,
                    Err(err @ BackendError::PermissionDenied(_)) => return Err(err),
                    Err(_) => continue,
                };
                match with_atspi_deadline(atspi::resolve_node(id, &element)).await {
                    Ok(node) => out.push(node),
                    Err(err @ BackendError::PermissionDenied(_)) => return Err(err),
                    Err(_) => {}
                }
            }
            Ok(out)
        })
    }

    fn ax_element_cache_contains(&self, element_id: &str) -> bool {
        self.ax_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(element_id)
    }

    fn resolve_app_identity(&self, app: &str) -> BoxFuture<'_, Option<AppIdentity>> {
        let query = app.to_owned();
        Box::pin(async move { resolve_linux_launch_target(&query).ok().map(|(_, id)| id) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async { self.cursor_position_sync() })
    }

    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        target: &'a TargetContext,
        _synthetic_event_magic: u64,
    ) -> BoxFuture<'a, Result<ActionExecution, BackendError>> {
        Box::pin(async move {
            if let Some(element_id) = action.element_id() {
                let element = self
                    .element_ref(element_id, None)
                    .map_err(BackendError::before_delivery)?;
                verify_window(target.window.as_ref(), &element.window)
                    .map_err(BackendError::before_delivery)?;
                return with_atspi_deadline(atspi::execute(&element, action)).await;
            }
            let message = self.execute_action_sync(action, target)?;
            let verification = match action {
                ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. } => {
                    Some(ActionVerification::WindowBoundsReadBack)
                }
                ComputerAction::FocusApp { .. } => Some(ActionVerification::ForegroundWindow),
                _ => None,
            };
            Ok(ActionExecution::new(message, verification))
        })
    }

    fn release_held_inputs(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {
            if let Ok((conn, screen_num)) = self.connect_x11() {
                let root = conn.setup().roots[screen_num].root;
                for code in [50u8, 37u8, 64u8, 133u8] {
                    drop(send_x11_key_event(&conn, root, KEY_RELEASE_EVENT, code));
                }
            }
        })
    }

    fn start_window_stream(
        &self,
        window_id: &str,
        max_dim: u32,
        fps: u32,
        on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    ) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
        if window_id.starts_with("atspi:") {
            return Err(BackendError::Unsupported(
                "Wayland AT-SPI 窗口不支持持久化实时预览流".to_owned(),
            ));
        }
        let win = input_window(self.list_windows_sync()?, Some(window_id), None)?;
        let xid = win
            .window_id
            .parse::<Window>()
            .map_err(|_| BackendError::NotFound(format!("invalid X11 window ID `{window_id}`")))?;
        let mut session = PinnedX11StreamSession::new(
            self.display_name.clone(),
            self.excluded.clone(),
            xid,
            win.pid,
        );
        start_polling_window_stream(
            "pigcode-cu-linux-stream",
            max_dim,
            fps,
            on_frame,
            move || session.capture_once(),
        )
    }

    fn probe_point_occlusion(&self, _x: f32, _y: f32, _target_pid: u32) -> OcclusionProbe {
        // Wayland compositors intentionally withhold cross-client global z-order stacking from
        // unprivileged clients, and headless Xvfb sessions run isolated from the user's desktop;
        // fail open to `Visible` so ghost cursor overlays remain functional.
        OcclusionProbe::Visible
    }
}

struct PinnedX11StreamSession {
    display_name: Option<String>,
    excluded: ExcludedWindowRegistry,
    xid: Window,
    expected_pid: u32,
    conn: Option<(RustConnection, usize, u32)>,
}

enum PinnedX11Error {
    ConnectionBroken(String),
    Fatal(BackendError),
    Transient(BackendError),
}

impl PinnedX11StreamSession {
    fn new(
        display_name: Option<String>,
        excluded: ExcludedWindowRegistry,
        xid: Window,
        expected_pid: u32,
    ) -> Self {
        Self {
            display_name,
            excluded,
            xid,
            expected_pid,
            conn: None,
        }
    }

    fn ensure_connected(&mut self) -> Result<&(RustConnection, usize, u32), BackendError> {
        if self.conn.is_none() {
            let (conn, screen_num) = x11rb::connect(self.display_name.as_deref())
                .map_err(|err| BackendError::Execution(format!("X11 实时流连接失败：{err}")))?;
            let atom_wm_pid = intern_atom(&conn, b"_NET_WM_PID")?;
            self.conn = Some((conn, screen_num, atom_wm_pid));
        }
        Ok(self
            .conn
            .as_ref()
            .expect("X11 live stream connection initialized"))
    }

    fn capture_once(&mut self) -> Result<RawCaptureFrame, BackendError> {
        let xid = self.xid;
        let expected_pid = self.expected_pid;
        if self.excluded.contains(u64::from(xid)) {
            return Err(BackendError::PermissionDenied(
                "目标 X11 窗口已加入桌面操作保护名单".to_owned(),
            ));
        }
        for attempt in 0..2 {
            let result = {
                let (conn, screen_num, atom_wm_pid) = self.ensure_connected()?;
                capture_pinned_x11_window(conn, *screen_num, *atom_wm_pid, xid, expected_pid)
            };
            match result {
                Ok(frame) => return Ok(frame),
                Err(PinnedX11Error::ConnectionBroken(msg)) if attempt == 0 => {
                    self.conn = None;
                    tracing::debug!(
                        error = %msg,
                        "X11 live stream connection dropped; reconnecting once"
                    );
                }
                Err(PinnedX11Error::ConnectionBroken(msg)) => {
                    self.conn = None;
                    return Err(BackendError::Execution(format!("X11 连接中断：{msg}")));
                }
                Err(PinnedX11Error::Fatal(err)) | Err(PinnedX11Error::Transient(err)) => {
                    return Err(err);
                }
            }
        }
        Err(BackendError::Execution("X11 实时流采集失败".to_owned()))
    }
}

fn classify_x11_reply_err(err: ReplyError, context: &str) -> PinnedX11Error {
    match err {
        ReplyError::ConnectionError(conn_err) => {
            PinnedX11Error::ConnectionBroken(format!("{context}: {conn_err}"))
        }
        ReplyError::X11Error(xerr)
            if matches!(
                xerr.error_kind,
                x11rb::protocol::ErrorKind::Window | x11rb::protocol::ErrorKind::Drawable
            ) =>
        {
            PinnedX11Error::Fatal(BackendError::NotFound(format!(
                "目标 X11 窗口已关闭（{context}）"
            )))
        }
        ReplyError::X11Error(xerr) => PinnedX11Error::Transient(BackendError::Execution(format!(
            "{context} failed: {xerr:?}"
        ))),
    }
}

fn capture_pinned_x11_window(
    conn: &RustConnection,
    screen_num: usize,
    atom_wm_pid: u32,
    xid: Window,
    expected_pid: u32,
) -> Result<RawCaptureFrame, PinnedX11Error> {
    use x11rb::protocol::xproto::MapState;

    let root = conn.setup().roots[screen_num].root;

    // 1. Verify window still exists and is viewable (not unmapped/minimized).
    let attrs = conn
        .get_window_attributes(xid)
        .map_err(|e| classify_x11_reply_err(ReplyError::from(e), "GetWindowAttributes"))?
        .reply()
        .map_err(|e| classify_x11_reply_err(e, "GetWindowAttributes"))?;
    if attrs.map_state != MapState::VIEWABLE {
        return Err(PinnedX11Error::Transient(BackendError::Execution(
            "目标 X11 窗口当前不可见或已最小化".to_owned(),
        )));
    }

    // 2. Verify `_NET_WM_PID` still matches `expected_pid` to guard against XID recycling.
    let pid_reply = conn
        .get_property(false, xid, atom_wm_pid, AtomEnum::CARDINAL, 0, 1)
        .map_err(|e| classify_x11_reply_err(ReplyError::from(e), "GetProperty(_NET_WM_PID)"))?
        .reply()
        .map_err(|e| classify_x11_reply_err(e, "GetProperty(_NET_WM_PID)"))?;
    let live_pid = pid_reply
        .value32()
        .and_then(|mut it| it.next())
        .unwrap_or(0);
    if live_pid != expected_pid {
        return Err(PinnedX11Error::Fatal(BackendError::NotFound(
            "目标 X11 窗口进程已变更或句柄已被复用".to_owned(),
        )));
    }

    // 3. Grab window geometry and pixels directly on the pinned XID.
    let geom = conn
        .get_geometry(xid)
        .map_err(|e| classify_x11_reply_err(ReplyError::from(e), "GetGeometry"))?
        .reply()
        .map_err(|e| classify_x11_reply_err(e, "GetGeometry"))?;
    let (w, h) = (u32::from(geom.width), u32::from(geom.height));
    if w == 0 || h == 0 {
        return Err(PinnedX11Error::Transient(BackendError::Execution(
            "目标 X11 窗口尺寸为零".to_owned(),
        )));
    }

    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            xid,
            0,
            0,
            geom.width,
            geom.height,
            u32::MAX,
        )
        .map_err(|e| classify_x11_reply_err(ReplyError::from(e), "GetImage"))?
        .reply()
        .map_err(|e| classify_x11_reply_err(e, "GetImage"))?;

    let mut rgba = reply.data;
    let expected_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|px| px.checked_mul(4));
    if expected_len != Some(rgba.len()) {
        return Err(PinnedX11Error::Transient(BackendError::Execution(format!(
            "unexpected X11 ZPixmap byte length {} for {}x{}",
            rgba.len(),
            w,
            h
        ))));
    }
    let (chunks, _) = rgba.as_chunks_mut::<4>();
    for px in chunks {
        px.swap(0, 2); // BGRX -> RGBA
        px[3] = 255;
    }

    let origin = conn
        .translate_coordinates(xid, root, 0, 0)
        .map_err(|e| classify_x11_reply_err(ReplyError::from(e), "TranslateCoordinates"))?
        .reply()
        .map_err(|e| classify_x11_reply_err(e, "TranslateCoordinates"))?;

    Ok(RawCaptureFrame {
        width: w,
        height: h,
        rgba,
        freshness: CaptureFreshness::Unverified,
        scope: CaptureScope::Window,
        display: DisplayInfo {
            id: format!("x11_{xid}"),
            name: "Linux Display".to_owned(),
            origin_x: i32::from(origin.dst_x),
            origin_y: i32::from(origin.dst_y),
            logical_width: w,
            logical_height: h,
            physical_width: w,
            physical_height: h,
            scale_factor: 1.0,
            is_primary: false,
        },
        sensitive_rects: Vec::new(),
    })
}

async fn with_atspi_deadline<T>(
    task: impl std::future::Future<Output = Result<T, BackendError>>,
) -> Result<T, BackendError> {
    tokio::time::timeout(atspi::OBSERVATION_TIMEOUT, task)
        .await
        .map_err(|_| {
            BackendError::Execution("Linux AT-SPI 响应超时，请先读取当前窗口状态".to_owned())
        })?
}

fn send_pointer_event(
    conn: &RustConnection,
    root: Window,
    event_type: u8,
    detail: u8,
    [x, y]: [i32; 2],
) -> Result<(), BackendError> {
    let x = i16::try_from(x).map_err(x11_error)?;
    let y = i16::try_from(y).map_err(x11_error)?;
    // Wait for the X server to process the request before the connection closes.
    conn.xtest_fake_input(event_type, detail, 0, root, x, y, 0)
        .map_err(x11_error)?
        .check()
        .map_err(x11_error)
}

const KEY_PRESS_EVENT: u8 = 2;
const KEY_RELEASE_EVENT: u8 = 3;

fn send_x11_key_event(
    conn: &RustConnection,
    root: Window,
    event_type: u8,
    keycode: u8,
) -> Result<(), BackendError> {
    conn.xtest_fake_input(event_type, keycode, 0, root, 0, 0, 0)
        .map_err(x11_error)?
        .check()
        .map_err(x11_error)
}

fn parse_evdev_x11_key(part: &str) -> Option<(u8, bool)> {
    // Standard X11 evdev keycodes (evdev + 8).
    match part {
        "return" | "enter" => Some((36, false)),
        "tab" => Some((23, false)),
        "space" => Some((65, false)),
        "backspace" => Some((22, false)),
        "delete" | "del" => Some((119, false)),
        "escape" | "esc" => Some((9, false)),
        "left" | "arrowleft" => Some((113, false)),
        "right" | "arrowright" => Some((114, false)),
        "up" | "arrowup" => Some((111, false)),
        "down" | "arrowdown" => Some((116, false)),
        "home" => Some((110, false)),
        "end" => Some((115, false)),
        "pageup" | "pgup" => Some((112, false)),
        "pagedown" | "pgdn" => Some((117, false)),
        "a" => Some((38, false)),
        "b" => Some((56, false)),
        "c" => Some((54, false)),
        "d" => Some((40, false)),
        "e" => Some((26, false)),
        "f" => Some((41, false)),
        "g" => Some((42, false)),
        "h" => Some((43, false)),
        "i" => Some((31, false)),
        "j" => Some((44, false)),
        "k" => Some((45, false)),
        "l" => Some((46, false)),
        "m" => Some((58, false)),
        "n" => Some((57, false)),
        "o" => Some((32, false)),
        "p" => Some((33, false)),
        "q" => Some((24, false)),
        "r" => Some((27, false)),
        "s" => Some((39, false)),
        "t" => Some((28, false)),
        "u" => Some((30, false)),
        "v" => Some((55, false)),
        "w" => Some((25, false)),
        "x" => Some((53, false)),
        "y" => Some((29, false)),
        "z" => Some((52, false)),
        "1" => Some((10, false)),
        "2" => Some((11, false)),
        "3" => Some((12, false)),
        "4" => Some((13, false)),
        "5" => Some((14, false)),
        "6" => Some((15, false)),
        "7" => Some((16, false)),
        "8" => Some((17, false)),
        "9" => Some((18, false)),
        "0" => Some((19, false)),
        "-" => Some((20, false)),
        "=" => Some((21, false)),
        "/" => Some((61, false)),
        "." => Some((60, false)),
        "," => Some((59, false)),
        ";" => Some((47, false)),
        "'" => Some((48, false)),
        "[" => Some((34, false)),
        "]" => Some((35, false)),
        "\\" => Some((51, false)),
        "`" => Some((49, false)),
        _ => None,
    }
}

fn parse_x11_combo(combo: &str) -> Result<(Vec<u8>, u8), BackendError> {
    let parts: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(BackendError::Execution("empty X11 key combo".into()));
    }
    let mut mods = Vec::new();
    for m in &parts[..parts.len() - 1] {
        let code = match m.to_ascii_lowercase().as_str() {
            "shift" | "lshift" | "rshift" => 50u8,
            "ctrl" | "control" | "lctrl" | "rctrl" => 37u8,
            "alt" | "option" | "opt" | "lalt" | "ralt" => 64u8,
            "super" | "meta" | "win" | "cmd" | "command" => 133u8,
            other => {
                return Err(BackendError::Execution(format!(
                    "unsupported Linux modifier `{other}`"
                )));
            }
        };
        mods.push(code);
    }
    let key_str = parts[parts.len() - 1].to_ascii_lowercase();
    let (key, need_shift) = parse_evdev_x11_key(&key_str).ok_or_else(|| {
        BackendError::Execution(format!(
            "unsupported Linux X11 key `{key_str}` (install xdotool for extended keys)"
        ))
    })?;
    if need_shift && !mods.contains(&50) {
        mods.push(50);
    }
    Ok((mods, key))
}

fn send_x11_key_combo_fallback(
    conn: &RustConnection,
    root: Window,
    combo: &str,
    times: u32,
) -> Result<(), BackendError> {
    let (mods, key) = parse_x11_combo(combo)?;
    for _ in 0..times {
        for &m in &mods {
            send_x11_key_event(conn, root, KEY_PRESS_EVENT, m)?;
        }
        send_x11_key_event(conn, root, KEY_PRESS_EVENT, key)?;
        send_x11_key_event(conn, root, KEY_RELEASE_EVENT, key)?;
        for &m in mods.iter().rev() {
            send_x11_key_event(conn, root, KEY_RELEASE_EVENT, m)?;
        }
    }
    Ok(())
}

fn send_x11_hold_key_fallback(
    conn: &RustConnection,
    root: Window,
    combo: &str,
    ms: u64,
) -> Result<(), BackendError> {
    let (mods, key) = parse_x11_combo(combo)?;
    for &m in &mods {
        send_x11_key_event(conn, root, KEY_PRESS_EVENT, m)?;
    }
    send_x11_key_event(conn, root, KEY_PRESS_EVENT, key)?;
    std::thread::sleep(Duration::from_millis(ms));
    drop(send_x11_key_event(conn, root, KEY_RELEASE_EVENT, key));
    for &m in mods.iter().rev() {
        drop(send_x11_key_event(conn, root, KEY_RELEASE_EVENT, m));
    }
    Ok(())
}

fn send_x11_text_fallback(
    conn: &RustConnection,
    root: Window,
    text: &str,
) -> Result<(), BackendError> {
    for ch in text.replace("\r\n", "\n").replace('\r', "\n").chars() {
        let (token, shifted) = match ch {
            '\n' => ("return".to_owned(), false),
            '\t' => ("tab".to_owned(), false),
            ' ' => ("space".to_owned(), false),
            c if c.is_ascii_uppercase() => (c.to_ascii_lowercase().to_string(), true),
            '!' => ("1".to_owned(), true),
            '@' => ("2".to_owned(), true),
            '#' => ("3".to_owned(), true),
            '$' => ("4".to_owned(), true),
            '%' => ("5".to_owned(), true),
            '^' => ("6".to_owned(), true),
            '&' => ("7".to_owned(), true),
            '*' => ("8".to_owned(), true),
            '(' => ("9".to_owned(), true),
            ')' => ("0".to_owned(), true),
            '_' => ("-".to_owned(), true),
            '+' => ("=".to_owned(), true),
            ':' => (";".to_owned(), true),
            '"' => ("'".to_owned(), true),
            '<' => (",".to_owned(), true),
            '>' => (".".to_owned(), true),
            '?' => ("/".to_owned(), true),
            '{' => ("[".to_owned(), true),
            '}' => ("]".to_owned(), true),
            '|' => ("\\".to_owned(), true),
            '~' => ("`".to_owned(), true),
            c => (c.to_string(), false),
        };
        let (code, _) = parse_evdev_x11_key(&token).ok_or_else(|| {
            BackendError::Execution(
                "X11 非 ASCII 文本输入需要安装 xdotool，或改用 AT-SPI ax_set_value".into(),
            )
        })?;
        if shifted {
            send_x11_key_event(conn, root, KEY_PRESS_EVENT, 50)?;
        }
        send_x11_key_event(conn, root, KEY_PRESS_EVENT, code)?;
        send_x11_key_event(conn, root, KEY_RELEASE_EVENT, code)?;
        if shifted {
            send_x11_key_event(conn, root, KEY_RELEASE_EVENT, 50)?;
        }
    }
    Ok(())
}

fn x11_error(err: impl std::fmt::Display) -> BackendError {
    BackendError::Execution(err.to_string())
}

fn intern_atom(
    conn: &x11rb::rust_connection::RustConnection,
    name: &[u8],
) -> Result<u32, BackendError> {
    conn.intern_atom(false, name)
        .map_err(ReplyError::from)
        .and_then(|c| c.reply())
        .map(|r| r.atom)
        .map_err(|e| BackendError::Execution(format!("X11 InternAtom failed: {e}")))
}

enum LinuxLaunchTarget {
    DesktopId(String),
    FlatpakId(String),
}

fn locate_desktop_file(desktop_id: &str) -> Option<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home_data) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        dirs.push(std::path::PathBuf::from(home_data).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        let h = std::path::PathBuf::from(home);
        dirs.push(h.join(".local/share/applications"));
        dirs.push(h.join(".local/share/flatpak/exports/share/applications"));
    }
    if let Some(xdg_dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|s| !s.is_empty()) {
        for dir in std::env::split_paths(&xdg_dirs) {
            dirs.push(dir.join("applications"));
        }
    } else {
        dirs.push(std::path::PathBuf::from("/usr/local/share/applications"));
        dirs.push(std::path::PathBuf::from("/usr/share/applications"));
    }
    dirs.push(std::path::PathBuf::from(
        "/var/lib/flatpak/exports/share/applications",
    ));
    for dir in dirs {
        let candidate = dir.join(desktop_id);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn extract_desktop_exec_token(raw_exec: &str) -> Option<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in raw_exec.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for tok in tokens {
        let base = std::path::Path::new(&tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(&tok);
        if base.eq_ignore_ascii_case("env")
            || (tok.contains('=') && !tok.starts_with('/') && !tok.starts_with('.'))
        {
            continue;
        }
        if !base.is_empty() {
            return Some(base.to_owned());
        }
    }
    None
}

fn inspect_desktop_entry(path: &std::path::Path) -> Result<String, BackendError> {
    let content = std::fs::read_to_string(path)
        .map_err(|e| BackendError::NotFound(format!("无法读取 .desktop 文件: {e}")))?;
    let mut in_entry = false;
    let mut exec_val: Option<String> = None;
    let mut try_exec_val: Option<String> = None;
    let mut terminal = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(v) = line.strip_prefix("Terminal=") {
            terminal = v.trim().eq_ignore_ascii_case("true");
        } else if let Some(v) = line.strip_prefix("Exec=") {
            exec_val = Some(v.trim().to_owned());
        } else if let Some(v) = line.strip_prefix("TryExec=") {
            try_exec_val = Some(v.trim().to_owned());
        }
    }
    if terminal {
        return Err(BackendError::PermissionDenied(
            "拒绝启动 `Terminal=true` 的 .desktop 应用（终端应用受桌面操作保护）".to_owned(),
        ));
    }
    for candidate in [try_exec_val.as_deref(), exec_val.as_deref()]
        .into_iter()
        .flatten()
    {
        if let Some(reason) = PolicyEngine::hard_block_app_query(candidate) {
            return Err(BackendError::PermissionDenied(reason));
        }
        if let Some(tok) = extract_desktop_exec_token(candidate)
            && let Some(reason) = PolicyEngine::hard_block_app_query(&tok)
        {
            return Err(BackendError::PermissionDenied(reason));
        }
    }
    let exe_name = exec_val
        .as_deref()
        .and_then(extract_desktop_exec_token)
        .or_else(|| try_exec_val.as_deref().and_then(extract_desktop_exec_token))
        .ok_or_else(|| {
            BackendError::PermissionDenied("目标 .desktop 文件缺少可验证的 Exec= 定义".to_owned())
        })?;
    Ok(exe_name)
}

fn resolve_linux_launch_target(
    raw: &str,
) -> Result<(LinuxLaunchTarget, AppIdentity), BackendError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(BackendError::PermissionDenied(format!(
            "Linux 启动应用仅支持合法 .desktop ID 或 Flatpak ID，已拒绝 `{raw}`"
        )));
    }
    if let Some(reason) = PolicyEngine::hard_block_app_query(trimmed) {
        return Err(BackendError::PermissionDenied(reason));
    }
    if let Some(stem) = trimmed.strip_suffix(".desktop") {
        if stem.is_empty() || stem.starts_with('.') {
            return Err(BackendError::PermissionDenied(format!(
                "非法的 .desktop 标识 `{raw}`"
            )));
        }
        let desktop_path = locate_desktop_file(trimmed).ok_or_else(|| {
            BackendError::NotFound(format!("未找到已安装的桌面入口文件 `{trimmed}`"))
        })?;
        let exe_name = inspect_desktop_entry(&desktop_path)?;
        let identity = AppIdentity::Linux {
            desktop_id: Some(trimmed.to_owned()),
            flatpak_id: None,
            exe_name,
        };
        if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
            return Err(BackendError::PermissionDenied(reason));
        }
        return Ok((LinuxLaunchTarget::DesktopId(trimmed.to_owned()), identity));
    }
    // Reverse-DNS Flatpak ID (e.g. `org.mozilla.firefox`) requires at least 3 dot-separated segments.
    let segments: Vec<&str> = trimmed.split('.').collect();
    if segments.len() >= 3 && segments.iter().all(|s| !s.is_empty()) {
        let mut exe_name = segments.last().copied().unwrap_or(trimmed).to_owned();
        if let Some(desktop_path) = locate_desktop_file(&format!("{trimmed}.desktop")) {
            exe_name = inspect_desktop_entry(&desktop_path)?;
        }
        let identity = AppIdentity::Linux {
            desktop_id: None,
            flatpak_id: Some(trimmed.to_owned()),
            exe_name,
        };
        if let Some(reason) = PolicyEngine::hard_block_reason(&identity) {
            return Err(BackendError::PermissionDenied(reason));
        }
        return Ok((LinuxLaunchTarget::FlatpakId(trimmed.to_owned()), identity));
    }
    Err(BackendError::PermissionDenied(format!(
        "Linux 禁止通过 open_app 直接执行裸二进制 `{raw}`，请传入 .desktop ID 或 Flatpak ID"
    )))
}

fn read_x11_string(
    conn: &x11rb::rust_connection::RustConnection,
    win: Window,
    prop: u32,
    ty: u32,
) -> Option<String> {
    let reply = conn
        .get_property(false, win, prop, ty, 0, 256)
        .ok()?
        .reply()
        .ok()?;
    if reply.value.is_empty() {
        return None;
    }
    Some(String::from_utf8_lossy(&reply.value).into_owned())
}
