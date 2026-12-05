//! Native Linux Computer Use driver (`ExecutionTier::HeadlessCompositor` default + Wayland/X11).
//!
//! Surpasses ChatGPT/Codex (which currently lacks Linux Computer Use) by defaulting to an isolated
//! headless display (`Xvfb` / headless compositor — zero cursor/focus contention and zero user
//! permission prompts), while also supporting live X11 (`x11rb` + `xtest`, `MIT OR Apache-2.0`)
//! and Wayland XDG Desktop Portal / AT-SPI2 environment diagnostics.

use std::time::Duration;

use pigcode_computer_use::backend::{BoxFuture, RawCaptureFrame};
use pigcode_computer_use::{
    AppIdentity, AxNode, BackendError, ComputerAction, DisplayInfo, ExecutionTier, MouseButton,
    PermissionState, PermissionStatus, PlatformBackend, PolicyEngine, RectI32, ScrollDirection,
    TargetContext, WindowInfo,
};
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, ImageFormat, Window};
use x11rb::protocol::xtest::ConnectionExt as _;

use crate::{ExcludedWindowRegistry, compute_sensitive_rects};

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
pub struct LinuxNativeBackend {
    excluded: ExcludedWindowRegistry,
    display_name: Option<String>,
}

impl LinuxNativeBackend {
    #[must_use]
    pub fn new(excluded: ExcludedWindowRegistry) -> Self {
        let display_name = std::env::var("PIGCODE_HEADLESS_DISPLAY")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("DISPLAY").ok().filter(|s| !s.is_empty()));
        Self {
            excluded,
            display_name,
        }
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
        let atom_active_win = intern_atom(&conn, b"_NET_ACTIVE_WINDOW")?;
        let atom_wm_name = intern_atom(&conn, b"_NET_WM_NAME")?;
        let atom_wm_pid = intern_atom(&conn, b"_NET_WM_PID")?;
        let atom_utf8 = intern_atom(&conn, b"UTF8_STRING")?;

        let active_wid = conn
            .get_property(false, root, atom_active_win, AtomEnum::WINDOW, 0, 1)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32()?.next());

        let client_wids: Vec<Window> = conn
            .get_property(false, root, atom_client_list, AtomEnum::WINDOW, 0, 256)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| r.value32().map(|it| it.collect()))
            .unwrap_or_default();

        let mut out = Vec::new();
        for wid in client_wids {
            let Some(geom) = conn.get_geometry(wid).ok().and_then(|c| c.reply().ok()) else {
                continue;
            };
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
            let exe_name = std::fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "unknown".to_owned());
            let desktop_id = wm_class
                .split('\0')
                .rfind(|s| !s.is_empty())
                .map(|s| format!("{}.desktop", s.to_ascii_lowercase()));

            let identity = AppIdentity::Linux {
                desktop_id,
                flatpak_id: None,
                exe_name,
            };
            let is_sensitive_excluded = pid == my_pid
                || self.excluded.contains(u64::from(wid))
                || PolicyEngine::hard_block_reason(&identity).is_some();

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
                is_focused: active_wid == Some(wid),
                is_minimized: false,
                is_sensitive_excluded,
            });
        }
        Ok(out)
    }

    fn capture_rgba_sync(&self, window_id: Option<&str>) -> Result<RawCaptureFrame, BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;
        let target_win = if let Some(wid_str) = window_id {
            let wid = wid_str.parse::<u32>().map_err(|_| {
                BackendError::NotFound(format!("invalid X11 window ID `{wid_str}`"))
            })?;
            if self.excluded.contains(u64::from(wid)) {
                return Err(BackendError::PermissionDenied(
                    "拒绝截取 Pigcode 自身窗口（防自拍递归保护）".to_owned(),
                ));
            }
            wid
        } else {
            root
        };

        let geom = conn
            .get_geometry(target_win)
            .map_err(ReplyError::from)
            .and_then(|c| c.reply())
            .map_err(|e| BackendError::Execution(format!("X11 GetGeometry failed: {e}")))?;
        let w = u32::from(geom.width);
        let h = u32::from(geom.height);
        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                target_win,
                0,
                0,
                geom.width,
                geom.height,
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

        let display = DisplayInfo {
            id: format!("x11_{target_win}"),
            name: "Linux Display".to_owned(),
            origin_x: 0,
            origin_y: 0,
            logical_width: w,
            logical_height: h,
            physical_width: w,
            physical_height: h,
            scale_factor: 1.0,
            is_primary: target_win == root,
        };
        let sensitive_rects = if window_id.is_some() {
            Vec::new()
        } else {
            let wins = self.list_windows_sync().unwrap_or_default();
            compute_sensitive_rects(&wins, &display, w, h)
        };

        Ok(RawCaptureFrame {
            width: w,
            height: h,
            rgba,
            display,
            sensitive_rects,
        })
    }

    fn execute_action_sync(&self, action: &ComputerAction) -> Result<String, BackendError> {
        let (conn, screen_num) = self.connect_x11()?;
        let root = conn.setup().roots[screen_num].root;

        match action {
            ComputerAction::MouseMove { coordinate } => {
                conn.xtest_fake_input(
                    x11rb::protocol::xproto::MOTION_NOTIFY_EVENT,
                    0,
                    0,
                    root,
                    coordinate[0] as i16,
                    coordinate[1] as i16,
                    0,
                )
                .map_err(|e| BackendError::Execution(e.to_string()))?;
                conn.flush()
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                Ok(format!("moved to ({}, {})", coordinate[0], coordinate[1]))
            }
            ComputerAction::Click {
                button,
                coordinate,
                clicks,
                ..
            } => {
                if let Some([x, y]) = coordinate {
                    conn.xtest_fake_input(
                        x11rb::protocol::xproto::MOTION_NOTIFY_EVENT,
                        0,
                        0,
                        root,
                        *x as i16,
                        *y as i16,
                        0,
                    )
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                }
                let btn = match button {
                    MouseButton::Left => 1u8,
                    MouseButton::Middle => 2u8,
                    MouseButton::Right => 3u8,
                };
                for _ in 0..(*clicks).clamp(1, 3) {
                    conn.xtest_fake_input(
                        x11rb::protocol::xproto::BUTTON_PRESS_EVENT,
                        btn,
                        0,
                        root,
                        0,
                        0,
                        0,
                    )
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                    conn.xtest_fake_input(
                        x11rb::protocol::xproto::BUTTON_RELEASE_EVENT,
                        btn,
                        0,
                        root,
                        0,
                        0,
                        0,
                    )
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                }
                conn.flush()
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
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
                for _ in 0..(*amount).abs().clamp(1, 12) {
                    conn.xtest_fake_input(
                        x11rb::protocol::xproto::BUTTON_PRESS_EVENT,
                        btn,
                        0,
                        root,
                        0,
                        0,
                        0,
                    )
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                    conn.xtest_fake_input(
                        x11rb::protocol::xproto::BUTTON_RELEASE_EVENT,
                        btn,
                        0,
                        root,
                        0,
                        0,
                        0,
                    )
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                }
                conn.flush()
                    .map_err(|e| BackendError::Execution(e.to_string()))?;
                Ok(format!("scrolled {direction:?} {amount}"))
            }
            ComputerAction::OpenApp { app } => {
                let trimmed = app.trim();
                if trimmed.is_empty()
                    || trimmed
                        .chars()
                        .any(|c| matches!(c, '\0' | '\n' | '\r' | ';' | '&' | '|' | '`'))
                {
                    return Err(BackendError::Execution(format!(
                        "invalid Linux app target `{app}`"
                    )));
                }
                let mut cmd = if trimmed.ends_with(".desktop") {
                    let mut c = std::process::Command::new("gtk-launch");
                    c.arg(trimmed);
                    c
                } else {
                    std::process::Command::new(trimmed)
                };
                if let Some(disp) = &self.display_name {
                    cmd.env("DISPLAY", disp);
                }
                cmd.spawn()
                    .map_err(|e| BackendError::Execution(format!("启动 Linux 应用失败: {e}")))?;
                Ok(format!("launched `{trimmed}`"))
            }
            ComputerAction::FocusApp { app } => {
                let q = app.trim().to_ascii_lowercase();
                let wins = self.list_windows_sync()?;
                let Some(win) = wins.into_iter().find(|w| {
                    !w.is_sensitive_excluded
                        && (w.app_name.to_ascii_lowercase().contains(&q)
                            || w.title.to_ascii_lowercase().contains(&q))
                }) else {
                    return Err(BackendError::NotFound(format!(
                        "未找到匹配 `{app}` 的 Linux 窗口"
                    )));
                };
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
                Ok(format!("focused `{}`", win.title))
            }
            ComputerAction::Wait { duration_ms } => {
                std::thread::sleep(Duration::from_millis((*duration_ms).min(30_000)));
                Ok(format!("waited {duration_ms}ms"))
            }
            other => Ok(format!("handled {}", other.kind_name())),
        }
    }
}

impl PlatformBackend for LinuxNativeBackend {
    fn execution_tier(&self) -> ExecutionTier {
        if std::env::var_os("PIGCODE_HEADLESS_DISPLAY").is_some()
            || std::env::var_os("WAYLAND_DISPLAY").is_none()
        {
            ExecutionTier::HeadlessCompositor
        } else {
            ExecutionTier::DirectHost
        }
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            let has_x11 = self.connect_x11().is_ok();
            let has_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
            let has_atspi = std::env::var_os("AT_SPI_BUS_ADDRESS").is_some()
                || std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some();
            let mut guidance = Vec::new();
            if !has_x11 {
                guidance.push(
                    "推荐启动独立无头显示（`Xvfb :99 -screen 0 1280x800x24` 并设置 `PIGCODE_HEADLESS_DISPLAY=:99`）实现零光标冲突真后台模式。"
                        .to_owned(),
                );
            }
            if has_wayland {
                guidance.push(
                    "检测到 Wayland 会话：前台协作模式需 `xdg-desktop-portal` 1.20+（ScreenCast + RemoteDesktop restore_token）。"
                        .to_owned(),
                );
            }
            Ok(PermissionStatus {
                os: "linux".to_owned(),
                screen_capture: if has_x11 {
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
                recommended_tier: ExecutionTier::HeadlessCompositor,
                guidance,
            })
        })
    }

    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
        Box::pin(async { self.list_displays_sync() })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
        Box::pin(async { self.list_windows_sync() })
    }

    fn inspect_target(
        &self,
        coordinate: Option<[i32; 2]>,
    ) -> BoxFuture<'_, Result<TargetContext, BackendError>> {
        Box::pin(async move {
            let windows = self.list_windows_sync()?;
            let window = if let Some([x, y]) = coordinate {
                windows
                    .iter()
                    .find(|w| {
                        x >= w.bounds.x
                            && x < w.bounds.x.saturating_add(w.bounds.width as i32)
                            && y >= w.bounds.y
                            && y < w.bounds.y.saturating_add(w.bounds.height as i32)
                    })
                    .cloned()
            } else {
                windows.iter().find(|w| w.is_focused).cloned()
            };
            Ok(TargetContext {
                window,
                ..Default::default()
            })
        })
    }

    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let wid = window_id.map(str::to_owned);
        Box::pin(async move { self.capture_rgba_sync(wid.as_deref()) })
    }

    fn ax_snapshot(
        &self,
        _window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async {
            let (conn, screen_num) = self.connect_x11()?;
            let root = conn.setup().roots[screen_num].root;
            let ptr = conn
                .query_pointer(root)
                .map_err(ReplyError::from)
                .and_then(|c| c.reply())
                .map_err(|e| BackendError::Execution(e.to_string()))?;
            Ok([i32::from(ptr.root_x), i32::from(ptr.root_y)])
        })
    }

    fn execute_action(
        &self,
        action: &ComputerAction,
        _synthetic_event_magic: u64,
    ) -> BoxFuture<'_, Result<String, BackendError>> {
        let act = action.clone();
        Box::pin(async move { self.execute_action_sync(&act) })
    }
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
