//! Pigcode native GPU desktop shell (Rust + Rune).
//!
//! Integrates M0 Gates (Chinese IME Composer + Embedded GPU PTY Terminal) with the M2 Desktop UI
//! design system specified in RFC 04 (`docs/rfcs/04-m2-desktop-ui-design-system.md`):
//! - Frosted outer ring (40px topbar + drag-resizable 48px<->176px icon rail + 6px right/bottom)
//!   backed by native macOS `NSVisualEffectView(.sidebar)` (`WindowOptions { transparent: true }`)
//!   and Windows 11 Mica.
//! - Single unified rounded-12, 0.5px hairline, zero-shadow content container with draggable
//!   splitters (sidebar, right workbench, bottom terminal) and synchronized panel collapse motion.
//! - Primary left rail: Home + Settings (bottom).
//! - Mixed local/remote projects & flat thread sidebar, New Thread & Active Thread views,
//!   `anomalyco/opencode-rune`-inspired dynamic multi-tab right workbench, collapsible PTY drawer,
//!   Settings pages (with live Light/Dark/System & Accent switching), and `⌘K` Command Palette.

mod composer;
mod host_bridge;
mod state;
mod state_sync;
mod terminal_view;
mod ui;
mod workspace_fs;

use std::sync::Arc;

use rune::{App, AppSpec, ColorScheme, Ime, Titlebar, WindowBackdrop, WindowOptions};

use crate::host_bridge::HostBridge;
use crate::state::{DesktopState, HomeView, SettingsSection};
use crate::ui::theme::ThemeMode;
use crate::ui::view;

fn scene_ime_preedit(s: &mut DesktopState) {
    s.composer.edit.replace_text("请帮我重构 ");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer
        .edit
        .ime(&Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
}

fn scene_mention_popup(s: &mut DesktopState) {
    s.composer.edit.replace_text("请查看 @pig");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    s.composer.sync_after_change();
}

fn scene_terminal_50k(s: &mut DesktopState) {
    s.composer.edit.focused = false;
    s.terminal_drawer_open = true;
    if let Some(term) = s.active_bottom_terminal_mut() {
        term.focused = true;
        term.run_50k_stress();
    }
}

fn scene_new_thread(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.terminal_drawer_open = false;
    s.workbench.open = false;
}

fn scene_new_thread_narrow(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.sidebar_open = true;
    s.workbench.open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_workbench_terminal();
}

fn scene_single_tab_new_thread(s: &mut DesktopState) {
    s.home_view = HomeView::NewThread;
    s.sidebar_open = true;
    s.workbench.open = true;
    s.terminal_drawer_open = false;
    s.composer
        .edit
        .replace_text("为核心状态机补充单元与回归测试");
    s.composer.edit.set_caret(s.composer.edit.text.len());
    s.composer.edit.focused = true;
    // Leave ONLY the single Files tab open to verify compact non-stretched tab + adjacent `+`.
    let to_close: Vec<String> = s
        .workbench
        .tabs
        .iter()
        .filter(|t| t.id != "tab:files")
        .map(|t| t.id.clone())
        .collect();
    for id in to_close {
        s.workbench.close_tab(&id);
    }
    s.workbench.select_tab("tab:files");
}

fn scene_workbench_terminal(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_workbench_terminal();
}

fn scene_workbench_empty(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    let ids: Vec<String> = s.workbench.tabs.iter().map(|t| t.id.clone()).collect();
    for id in ids {
        s.workbench.close_tab(&id);
    }
}

fn scene_workbench_code_and_checkpoints(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.workbench.files.select_file("Cargo.toml");
    s.workbench.select_tab("tab:files");
}

fn scene_thread_details_and_bottom_tabs(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.thread_details_open = true;
    s.terminal_drawer_open = true;
    let _ = s.open_new_bottom_terminal();
}

fn scene_workbench_closed(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = false;
    s.workbench.maximized = false;
    s.terminal_drawer_open = false;
}

fn scene_workbench_maximized(s: &mut DesktopState) {
    s.home_view = HomeView::Thread("th_showcase".into());
    s.workbench.open = true;
    s.workbench.maximized = true;
    s.workbench.select_tab("tab:files");
}

fn scene_settings(s: &mut DesktopState) {
    s.open_settings(SettingsSection::Agents);
}

fn scene_dark_diff(s: &mut DesktopState) {
    s.theme_mode = ThemeMode::Dark;
    for tab in &mut s.bottom_terminals {
        tab.terminal.set_light_theme(false);
    }
    for term in s.workbench.terminals.values_mut() {
        term.set_light_theme(false);
    }
    s.workbench.open = true;
    s.workbench.select_tab("tab:diff");
}

fn scene_command_palette(s: &mut DesktopState) {
    s.palette.open = true;
    s.palette.query.focused = true;
}

fn main() {
    let is_snap_mode = std::env::args().any(|arg| arg == "--snap");

    let mut spec = AppSpec::<DesktopState>::new(
        "Pigcode",
        (1360.0, 860.0),
        if is_snap_mode {
            DesktopState::default
        } else {
            DesktopState::new_live
        },
        view,
    );
    spec.min_size = Some((960.0, 620.0));
    spec.scenes = &[
        ("ime-preedit", scene_ime_preedit),
        ("mention-popup", scene_mention_popup),
        ("terminal-50k", scene_terminal_50k),
        ("new-thread", scene_new_thread),
        ("new-thread-narrow", scene_new_thread_narrow),
        ("single-tab-new-thread", scene_single_tab_new_thread),
        ("workbench-terminal", scene_workbench_terminal),
        ("workbench-empty", scene_workbench_empty),
        ("workbench-code", scene_workbench_code_and_checkpoints),
        ("thread-details", scene_thread_details_and_bottom_tabs),
        ("workbench-closed", scene_workbench_closed),
        ("workbench-maximized", scene_workbench_maximized),
        ("settings", scene_settings),
        ("dark-diff", scene_dark_diff),
        ("command-palette", scene_command_palette),
    ];
    spec.poll = Some(|s: &mut DesktopState, _now, _tx| s.poll_runtime());
    spec.on_key = Some(ui::handle_global_shortcut);

    let mut app = App::new(spec)
        .titlebar(Titlebar::new(40.0).traffic_lights(14.0, 14.0))
        .color_scheme(ColorScheme::Light)
        .on_focus(|s: &mut DesktopState, focused, _tx| {
            s.window_focused = focused;
        })
        .on_ime(DesktopState::on_ime);

    // Enable native transparent window surface on macOS (for `NSVisualEffectView(.sidebar)`)
    // and Windows 11 (for `WindowBackdrop::Mica`).
    if cfg!(target_os = "macos") || cfg!(target_os = "windows") {
        app = app.window_options(WindowOptions {
            transparent: true,
            ..Default::default()
        });
    }
    if cfg!(target_os = "windows") {
        app = app.window_backdrop(WindowBackdrop::Mica);
    }

    let handle = app.handle();
    let wake_handle = handle.clone();

    app.on_ready(move |_| {
        let wh = wake_handle.clone();
        handle.update(move |s, _tx| {
            let wake_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wh.wake());
            s.wake_cb = Some(Arc::clone(&wake_cb));
            if !is_snap_mode {
                let bridge = HostBridge::start_default(Arc::clone(&wake_cb));
                s.attach_host_bridge(bridge);
            }
            let cwd = s.workbench.files.root.clone();
            let pty_cwd = (!cwd.as_os_str().is_empty() && cwd.is_dir()).then_some(cwd.as_path());
            if let Some(term) = s.active_bottom_terminal_mut() {
                match term.attach_live_pty(pty_cwd, wake_cb) {
                    Ok(()) => s.pty_status = "本机 PTY 已就绪".into(),
                    Err(err) => s.pty_status = format!("PTY 启动失败: {err}"),
                }
            }
        });
    })
    .run();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{
        MAIN_MIN_W, PaletteFilter, PrimaryNav, RAIL_COLLAPSED_W, RAIL_EXPANDED_W,
        SIDEBAR_DEFAULT_W, WORKBENCH_DEFAULT_W, WorkbenchTab, WorkbenchTabKind,
    };
    use crate::ui::command_palette::{filtered_entries, handle_palette_key};
    use rune::{Cursor, Env, Key, KeyEvent, Mods, Runtime, SystemMaterial};

    fn key(k: Key) -> KeyEvent {
        KeyEvent {
            key: k,
            mods: Mods::default(),
        }
    }

    #[test]
    fn gate1_chinese_ime_preedit_never_triggers_submit_or_popup_collision() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);

        // Type "@" to open the mention popup.
        rt.key(key(Key::Text("@".into())));
        rt.frame(0.0);
        assert!(rt.state.composer.active_trigger().is_some());
        assert!(!rt.state.composer.filtered_candidates().is_empty());

        // Start Chinese IME composition while popup trigger is active.
        rt.ime(Ime::Preedit("zhongwen".into(), Some((0, 8)), Vec::new()));
        rt.frame(0.0);
        assert!(rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.submit_count, 0);

        // Pressing Enter, Escape, or Down during Preedit must NEVER submit or change popup index.
        rt.key(key(Key::Enter));
        rt.key(key(Key::Escape));
        rt.key(key(Key::Down));
        rt.frame(0.0);
        assert_eq!(
            rt.state.composer.submit_count, 0,
            "Preedit Enter must never send message"
        );
        assert_eq!(
            rt.state.composer.popup_active, 0,
            "Preedit Down must not hijack popup selection"
        );

        // Commit Chinese text via IME.
        rt.ime(Ime::Commit("中文".into()));
        rt.frame(0.0);
        assert!(!rt.state.composer.is_composing());
        assert_eq!(rt.state.composer.edit.text, "@中文");

        // Clear and test @ mention insertion + Shift+Enter newline + Enter submit.
        rt.update(|s, _| {
            s.composer.edit.replace_text("检查 @ter");
            s.composer.edit.set_caret(s.composer.edit.text.len());
            s.composer.sync_after_change();
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.filtered_candidates().len(), 2);

        // Down selects second match, Enter inserts atomic pill.
        rt.key(key(Key::Down));
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(
            rt.state.composer.submit_count, 0,
            "Enter on popup chooses candidate, not submit"
        );
        assert_eq!(rt.state.composer.edit.pills().count(), 1);

        // Shift+Enter inserts newline without submitting.
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        });
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 0);
        assert!(rt.state.composer.edit.text.contains('\n'));

        // Plain Enter now submits the message with its pill preserved.
        rt.key(key(Key::Enter));
        rt.frame(0.0);
        assert_eq!(rt.state.composer.submit_count, 1);
        let last = rt
            .state
            .composer
            .messages
            .last()
            .expect("submitted message");
        assert_eq!(last.pills.len(), 1);
        assert!(rt.state.composer.edit.text.is_empty());
    }

    #[test]
    fn gate2_terminal_grid_renders_cjk_stress_resize_and_ctrl_c_headlessly() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        assert!(rt.find("terminal_surface").is_some());
        assert!(rt.find("terminal_grid").is_some());
        assert!(
            rt.state
                .active_bottom_terminal()
                .expect("bottom terminal")
                .resize_count
                >= 1,
            "on_layout should fit terminal to pane size"
        );
        let initial_size = rt
            .state
            .active_bottom_terminal()
            .expect("bottom terminal")
            .size;

        // Shrink window and confirm terminal cols/rows shrink cleanly without grid_el blocking flex shrink.
        rt.set_viewport((960.0, 600.0), 2.0);
        rt.frame(2.0 / 60.0);
        rt.frame(3.0 / 60.0);
        let shrunk_size = rt
            .state
            .active_bottom_terminal()
            .expect("bottom terminal")
            .size;
        assert!(
            shrunk_size.cols < initial_size.cols && shrunk_size.rows < initial_size.rows,
            "expected terminal to shrink from {:?}, got {:?}",
            initial_size,
            shrunk_size
        );

        // Trigger 50k throughput burst and verify grid renders cleanly with row-level reuse on next frame.
        rt.update(|s, _| {
            s.active_bottom_terminal_mut()
                .expect("term")
                .run_50k_stress()
        });
        rt.frame(4.0 / 60.0);
        assert!(
            rt.state
                .active_bottom_terminal()
                .expect("term")
                .snapshot
                .history_lines
                > 1000
        );
        let misses_after_burst = rt
            .state
            .active_bottom_terminal()
            .expect("term")
            .cache_misses;
        assert!(misses_after_burst > 0);

        // Rebuilding with no new bytes hits 100% of cached Rc<GridRow> rows.
        rt.update(|s, _| {
            s.active_bottom_terminal_mut()
                .expect("term")
                .rebuild_grid_rows()
        });
        let term = rt.state.active_bottom_terminal().expect("term");
        assert_eq!(term.cache_misses, 0);
        assert_eq!(term.cache_hits, term.snapshot.rows);

        // Focus terminal and send Ctrl+C and Escape.
        rt.update(|s, tx| s.focus_terminal(tx));
        rt.frame(5.0 / 60.0);
        rt.key(KeyEvent {
            key: Key::Text("c".into()),
            mods: Mods {
                ctrl: true,
                ..Mods::default()
            },
        });
        rt.key(key(Key::Escape));
        rt.frame(6.0 / 60.0);
        let term = rt.state.active_bottom_terminal().expect("term");
        assert!(term.sent_bytes_log.iter().any(|b| b == &[0x03]));
        assert!(term.sent_bytes_log.iter().any(|b| b == &[0x1b]));

        // Verify CJK selection extraction works cleanly on the rendered grid.
        rt.update(|s, _| {
            let t = s.active_bottom_terminal_mut().expect("term");
            if let terminal_view::TerminalBackend::InMemory(emu) = &mut t.backend {
                emu.feed("\x1b[2J\x1b[H你好世界 Rust\r\n".as_bytes());
            }
            t.refresh_snapshot();
            t.selection_anchor = Some((0, 0));
            t.selection_head = Some((0, 12));
            t.rebuild_grid_rows();
        });
        assert_eq!(
            rt.state
                .active_bottom_terminal()
                .expect("term")
                .selected_text()
                .as_deref(),
            Some("你好世界 Rust")
        );
    }

    #[test]
    fn m2_primary_rail_only_has_home_and_settings_and_snaps_cleanly() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        assert!(rt.find("rail-nav-home").is_some());
        assert!(rt.find("rail-nav-settings").is_some());
        assert!(rt.find("topbar-search-pill").is_some());
        assert!(rt.find("unified-content-container").is_some());

        rt.update(|s, _| {
            s.rail_width = 130.0;
            s.snap_rail_after_drag();
        });
        assert_eq!(rt.state.rail_width, RAIL_EXPANDED_W);
        assert!(rt.state.rail_is_expanded());

        rt.update(|s, _| {
            s.rail_width = 80.0;
            s.snap_rail_after_drag();
        });
        assert_eq!(rt.state.rail_width, RAIL_COLLAPSED_W);
        assert!(!rt.state.rail_is_expanded());
    }

    #[test]
    fn m2_new_thread_fits_inside_center_column_with_sidebar_and_workbench_open() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1280.0, 760.0), env);
        rt.frame(0.0);

        // Simulate clicking "新会话" in sidebar while BOTH sidebar & workbench & terminal are open.
        let (nx, ny) = rt
            .find("sidebar-new-thread")
            .expect("sidebar-new-thread button");
        rt.pointer_down(nx, ny);
        rt.pointer_up(nx, ny);
        rt.frame(0.0);
        assert_eq!(rt.state.home_view, HomeView::NewThread);

        let (main_rect, _) = rt.presented("home-main-column").expect("home-main-column");
        let (frame_rect, _) = rt
            .presented("new-thread-composer-frame")
            .expect("new-thread-composer-frame");
        let (send_rect, _) = rt
            .presented("composer-send-btn")
            .expect("composer-send-btn");

        assert!(
            frame_rect[0] >= main_rect[0] - 0.5,
            "composer left {} overflowed past main column left {}",
            frame_rect[0],
            main_rect[0]
        );
        assert!(
            frame_rect[0] + frame_rect[2] <= main_rect[0] + main_rect[2] + 0.5,
            "composer right {} overflowed past main column right {}",
            frame_rect[0] + frame_rect[2],
            main_rect[0] + main_rect[2]
        );
        assert!(
            send_rect[0] + send_rect[2] <= frame_rect[0] + frame_rect[2] + 0.5,
            "send button right {} clipped outside composer frame right {}",
            send_rect[0] + send_rect[2],
            frame_rect[0] + frame_rect[2]
        );
    }

    #[test]
    fn m2_splitters_drag_sidebar_workbench_and_terminal_within_bounds() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Drag sidebar splitter right by +60pt.
        let (sx, sy) = rt
            .find("sidebar-splitter-handle")
            .expect("sidebar-splitter-handle");
        rt.pointer_down(sx, sy);
        rt.frame(0.0);
        rt.pointer_move(sx + 60.0, sy);
        rt.frame(0.0);
        rt.pointer_up(sx + 60.0, sy);
        rt.frame(0.0);
        assert!(
            (rt.state.sidebar_width - (SIDEBAR_DEFAULT_W + 60.0)).abs() < 2.0,
            "expected sidebar_width ~{}, got {}",
            SIDEBAR_DEFAULT_W + 60.0,
            rt.state.sidebar_width
        );

        // Drag workbench splitter left by -70pt (widens right workbench by +70pt).
        let (wx, wy) = rt
            .find("workbench-splitter-handle")
            .expect("workbench-splitter-handle");
        rt.pointer_down(wx, wy);
        rt.frame(0.0);
        rt.pointer_move(wx - 70.0, wy);
        rt.frame(0.0);
        rt.pointer_up(wx - 70.0, wy);
        rt.frame(0.0);
        assert!(
            (rt.state.workbench.width - (WORKBENCH_DEFAULT_W + 70.0)).abs() < 2.0,
            "expected workbench.width ~{}, got {}",
            WORKBENCH_DEFAULT_W + 70.0,
            rt.state.workbench.width
        );

        // Extreme drag must still keep center pane >= MAIN_MIN_W.
        rt.update(|s, _| s.set_workbench_width(2000.0));
        rt.frame(0.0);
        let (main_rect, _) = rt.presented("home-main-column").expect("home-main-column");
        assert!(
            main_rect[2] >= MAIN_MIN_W - 2.0,
            "center pane crushed below MAIN_MIN_W: {}",
            main_rect[2]
        );

        // Drag bottom terminal splitter up by -80pt (increases drawer fraction).
        let before_frac = rt.state.terminal_drawer_frac;
        let (tx, ty) = rt
            .find("terminal-splitter-handle")
            .expect("terminal-splitter-handle");
        rt.pointer_down(tx, ty);
        rt.frame(0.0);
        rt.pointer_move(tx, ty - 80.0);
        rt.frame(0.0);
        rt.pointer_up(tx, ty - 80.0);
        rt.frame(0.0);
        assert!(
            rt.state.terminal_drawer_frac > before_frac + 0.05,
            "expected terminal_drawer_frac to increase from {before_frac}, got {}",
            rt.state.terminal_drawer_frac
        );
    }

    #[test]
    fn m2_terminal_collapse_and_expand_stays_locked_to_composer_every_frame() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Click the thread-header terminal toggle button to collapse.
        let (bx, by) = rt
            .find("panel-terminal-toggle")
            .expect("panel-terminal-toggle");
        let stack = rt.elements_at(bx, by);
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(
            !rt.state.terminal_drawer_open,
            "click at ({bx}, {by}) did not toggle terminal; stack={stack:?}"
        );

        let mut saw_mid_frame = false;
        for step in 0..40 {
            rt.frame(1.0 / 60.0);
            let (body_r, _) = rt
                .presented("active-thread-body")
                .expect("active-thread-body");
            let (dock_r, _) = rt
                .presented("thread-composer-dock")
                .expect("thread-composer-dock");
            let (term_r, _) = rt.presented("terminal-drawer").expect("terminal-drawer");
            if term_r[3] > 10.0 && term_r[3] < 160.0 {
                saw_mid_frame = true;
            }
            let body_bottom = body_r[1] + body_r[3];
            let dock_bottom = dock_r[1] + dock_r[3];
            assert!(
                (term_r[1] - body_bottom).abs() <= 2.0,
                "collapse frame {step}: body_bottom={body_bottom}, term_top={}",
                term_r[1]
            );
            assert!(
                (term_r[1] - dock_bottom).abs() <= 2.0,
                "collapse frame {step}: composer_dock_bottom={dock_bottom}, term_top={}",
                term_r[1]
            );
        }
        assert!(
            saw_mid_frame,
            "expected smooth intermediate collapse animation frames"
        );

        // Click the real topbar terminal toggle button again to expand.
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(1.0 / 60.0);
        assert!(rt.state.terminal_drawer_open);

        let mut saw_expand_mid = false;
        for step in 0..40 {
            rt.frame(1.0 / 60.0);
            let (body_r, _) = rt
                .presented("active-thread-body")
                .expect("active-thread-body");
            let (dock_r, _) = rt
                .presented("thread-composer-dock")
                .expect("thread-composer-dock");
            let (term_r, _) = rt.presented("terminal-drawer").expect("terminal-drawer");
            if term_r[3] > 10.0 && term_r[3] < 160.0 {
                saw_expand_mid = true;
            }
            let body_bottom = body_r[1] + body_r[3];
            let dock_bottom = dock_r[1] + dock_r[3];
            assert!(
                (term_r[1] - body_bottom).abs() <= 2.0,
                "expand frame {step}: body_bottom={body_bottom}, term_top={}",
                term_r[1]
            );
            assert!(
                (term_r[1] - dock_bottom).abs() <= 2.0,
                "expand frame {step}: composer_dock_bottom={dock_bottom}, term_top={}",
                term_r[1]
            );
        }
        assert!(
            saw_expand_mid,
            "expected smooth intermediate expand animation frames"
        );
    }

    #[test]
    fn m2_frosted_chrome_registers_light_popover_material_and_omits_sidebar_host_footer() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        if cfg!(target_os = "macos") {
            let mats = rt.system_materials();
            assert!(
                mats.iter().any(|m| m.material == SystemMaterial::Popover),
                "expected lighter SystemMaterial::Popover on frosted outer ring, got {mats:?}"
            );
        }

        // Duplicate collapse button inside workbench and host footer in sidebar must both be gone.
        assert!(rt.find("workbench-collapse-btn").is_none());
        assert!(rt.find("sidebar-host-footer").is_none());

        rt.update(|s, _| s.frosted_chrome = false);
        rt.frame(0.0);
        assert!(rt.system_materials().is_empty());
    }

    #[test]
    fn m2_bottom_terminal_drawer_multi_tab_new_close_and_reopen_matches_electron() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.bottom_terminals.len(), 1);
        assert_eq!(rt.state.workbench.tabs.len(), 3);

        // Clicking `+` inside the bottom terminal drawer creates a second tab IN the bottom drawer
        // (NOT in the right workbench), with deduplicated folder title `pigcode (2)`.
        let (px, py) = rt
            .find("terminal-drawer-new-tab")
            .expect("terminal-drawer-new-tab");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert_eq!(rt.state.bottom_terminals.len(), 2);
        assert_eq!(rt.state.workbench.tabs.len(), 3);
        let titles = rt.state.bottom_terminal_titles();
        assert_eq!(titles.len(), 2);
        assert!(
            titles[1].ends_with("(2)"),
            "expected deduplicated second title ending with (2), got {titles:?}"
        );

        // Closing all bottom terminal tabs collapses the drawer; reopening spawns a fresh tab.
        let seqs: Vec<usize> = rt.state.bottom_terminals.iter().map(|t| t.seq).collect();
        rt.update(|s, _| {
            for seq in seqs {
                s.close_bottom_terminal(seq);
            }
        });
        assert!(!rt.state.terminal_drawer_open);
        assert!(rt.state.bottom_terminals.is_empty());

        rt.update(|s, _| s.toggle_terminal_drawer());
        assert!(rt.state.terminal_drawer_open);
        assert_eq!(rt.state.bottom_terminals.len(), 1);
    }

    #[test]
    fn m2_sidebar_project_collapse_menu_and_thread_header_details_work() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Clicking a project row collapses and re-expands its thread list.
        assert!(rt.find("thread-row-th_showcase").is_some());
        let (px, py) = rt
            .find("proj-row-proj_pigcode")
            .expect("proj-row-proj_pigcode");
        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert!(!rt.state.expanded_projects.contains("proj_pigcode"));
        assert!(rt.find("thread-row-th_showcase").is_none());

        rt.pointer_down(px, py);
        rt.pointer_up(px, py);
        rt.frame(0.0);
        assert!(rt.state.expanded_projects.contains("proj_pigcode"));
        assert!(rt.find("thread-row-th_showcase").is_some());

        // Thread header has compact main tab + details toggle popover (no legacy "已就绪" status).
        assert!(rt.find("thread-tab-main").is_some());
        let (dx, dy) = rt
            .find("thread-details-toggle")
            .expect("thread-details-toggle");
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.0);
        assert!(rt.state.thread_details_open);
        assert!(rt.find("thread-details-card").is_some());
    }

    #[test]
    fn m2_panel_layout_controls_relocate_maximize_and_use_trailing_tab_close() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Panel toggles no longer live in the outer window titlebar.
        assert!(rt.find("topbar-terminal-toggle").is_none());
        assert!(rt.find("topbar-workbench-toggle").is_none());

        // When workbench is open: main header has terminal toggle only; workbench bar has maximize + right toggle.
        assert!(rt.find("panel-terminal-toggle").is_some());
        assert!(rt.find("panel-right-toggle").is_none());
        assert!(rt.find("workbench-maximize-btn").is_some());
        assert!(rt.find("workbench-right-toggle").is_some());

        // Right workbench active tab close button sits on the TRAILING (right) side, unified with bottom terminal.
        let (tab_r, _) = rt.presented("wb-tab-tab:files").expect("wb-tab-tab:files");
        let (close_r, _) = rt
            .presented("wb-tab-close-tab:files")
            .expect("wb-tab-close-tab:files");
        assert!(
            close_r[0] > tab_r[0] + tab_r[2] * 0.5,
            "close button ({close_r:?}) should sit at trailing right of tab ({tab_r:?})"
        );

        // Clicking maximize hides main pane & workbench splitter and expands workbench full width.
        let (before_wb, _) = rt.presented("right-workbench").expect("right-workbench");
        let (mx, my) = rt
            .find("workbench-maximize-btn")
            .expect("workbench-maximize-btn");
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        for _ in 0..35 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.workbench.maximized);
        assert!(rt.find("home-main-column").is_none());
        assert!(rt.find("workbench-splitter-handle").is_none());
        let (max_wb, _) = rt
            .presented("right-workbench")
            .expect("maximized workbench");
        assert!(
            max_wb[2] > before_wb[2] + 300.0,
            "expected maximized workbench width ({}) > docked width ({}) + 300",
            max_wb[2],
            before_wb[2]
        );

        // Clicking workbench-right-toggle closes workbench, resets maximize, and moves right toggle into main header.
        let (rx, ry) = rt
            .find("workbench-right-toggle")
            .expect("workbench-right-toggle");
        rt.pointer_down(rx, ry);
        rt.pointer_up(rx, ry);
        rt.frame(0.0);
        assert!(!rt.state.workbench.open);
        assert!(!rt.state.workbench.maximized);
        assert!(rt.find("home-main-column").is_some());
        assert!(rt.find("panel-right-toggle").is_some());

        // Clicking panel-right-toggle in main header re-opens workbench cleanly.
        let (ox, oy) = rt.find("panel-right-toggle").expect("panel-right-toggle");
        rt.pointer_down(ox, oy);
        rt.pointer_up(ox, oy);
        rt.frame(0.0);
        assert!(rt.state.workbench.open);
        assert!(rt.find("panel-right-toggle").is_none());
        assert!(rt.find("workbench-right-toggle").is_some());
    }

    #[test]
    fn m2_workbench_multi_tab_preview_close_and_reopen_stack() {
        let mut state = DesktopState::default();
        assert_eq!(state.workbench.tabs.len(), 3);

        // Preview tab replaces existing preview tab instead of accumulating duplicates.
        state.workbench.open_file_preview("Cargo.toml", false);
        assert_eq!(state.workbench.tabs.len(), 3);
        assert_eq!(
            state.workbench.active_tab_id.as_deref(),
            Some("tab:file:Cargo.toml")
        );

        // Promoting preview turns it into a pinned tab; next preview appends a new slot.
        state.workbench.promote_preview("tab:file:Cargo.toml");
        state.workbench.open_file_preview("src/index.ts", false);
        assert_eq!(state.workbench.tabs.len(), 4);

        // Closing pushes into recently_closed; reopen restores it cleanly.
        state.workbench.close_tab("tab:diff");
        assert_eq!(state.workbench.tabs.len(), 3);
        assert_eq!(state.workbench.recently_closed.len(), 1);

        state.reopen_last_closed_workbench_tab();
        assert_eq!(state.workbench.tabs.len(), 4);
        assert_eq!(state.workbench.active_tab_id.as_deref(), Some("tab:diff"));

        // Opening multiple terminal instances creates unique tab ids and real TerminalViewState entries.
        let seq1 = state.open_new_workbench_terminal();
        let seq2 = state.open_new_workbench_terminal();
        assert_ne!(seq1, seq2);
        assert!(state.workbench.terminals.contains_key(&seq1));
        assert!(state.workbench.terminals.contains_key(&seq2));
        assert!(
            state
                .workbench
                .tabs
                .iter()
                .filter(|t| matches!(t.kind, WorkbenchTabKind::Terminal(_)))
                .count()
                == 2
        );

        // Closing all tabs keeps workbench open on the empty SurfaceLauncher (matching Electron).
        let ids: Vec<String> = state.workbench.tabs.iter().map(|t| t.id.clone()).collect();
        for id in ids {
            state.workbench.close_tab(&id);
        }
        assert!(state.workbench.open);
        assert!(state.workbench.tabs.is_empty());
        assert!(state.workbench.terminals.is_empty());
        state.workbench.open_or_focus(WorkbenchTab {
            id: "tab:files".into(),
            kind: WorkbenchTabKind::Files,
            title: "文件".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        assert!(state.workbench.open);
        assert_eq!(state.workbench.tabs.len(), 1);
    }

    #[test]
    fn m2_splitter_hover_sets_resize_cursor_matching_left_rail() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        for (key, expected) in [
            ("icon-rail-resize-grip", Cursor::ResizeEw),
            ("sidebar-splitter-handle", Cursor::ResizeEw),
            ("workbench-splitter-handle", Cursor::ResizeEw),
            ("terminal-splitter-handle", Cursor::ResizeNs),
        ] {
            let (cx, cy) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
            rt.pointer_move(cx, cy);
            rt.frame(0.0);
            assert_eq!(
                rt.cursor(),
                expected,
                "hovering center of {key} at ({cx}, {cy}) should set {expected:?}"
            );
            // Also verify +/- 2.5pt offset inside the unoccluded 9px grip zone for splitters.
            if key != "icon-rail-resize-grip" {
                let (ox, oy) = if expected == Cursor::ResizeEw {
                    (cx + 2.5, cy)
                } else {
                    (cx, cy + 2.5)
                };
                rt.pointer_move(ox, oy);
                rt.frame(0.0);
                assert_eq!(
                    rt.cursor(),
                    expected,
                    "hovering offset of {key} at ({ox}, {oy}) should remain {expected:?}"
                );
            }
        }
    }

    #[test]
    fn m2_workbench_single_tab_stays_compact_with_adjacent_add_button() {
        let env = Env::new(false, 2.0);
        let mut state = DesktopState::default();
        scene_single_tab_new_thread(&mut state);
        let mut rt = Runtime::new(state, view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        let (tab_r, _) = rt.presented("wb-tab-tab:files").expect("wb-tab-tab:files");
        let (add_r, _) = rt
            .presented("workbench-add-tab-btn")
            .expect("workbench-add-tab-btn");
        let (bar_r, _) = rt
            .presented("workbench-top-bar")
            .expect("workbench-top-bar");

        assert!(
            tab_r[2] <= 172.0,
            "single tab must stay compact (<= 172pt), got width={}",
            tab_r[2]
        );
        let tab_right = tab_r[0] + tab_r[2];
        assert!(
            (add_r[0] - tab_right).abs() < 16.0,
            "+ button ({}) must sit immediately next to single tab right ({tab_right})",
            add_r[0]
        );
        assert!(
            add_r[0] + add_r[2] <= bar_r[0] + bar_r[2] + 0.5,
            "+ button must remain inside top bar"
        );

        // Open 6 more terminal tabs to force horizontal overflow; `+` must stay inside top bar.
        rt.update(|s, _| {
            for _ in 0..6 {
                let _ = s.open_new_workbench_terminal();
            }
        });
        rt.frame(0.0);
        let (add_r_many, _) = rt
            .presented("workbench-add-tab-btn")
            .expect("workbench-add-tab-btn after overflow");
        assert!(
            add_r_many[0] + add_r_many[2] <= bar_r[0] + bar_r[2] + 0.5,
            "+ button clipped past workbench top bar on tab overflow: {add_r_many:?} vs {bar_r:?}"
        );
    }

    #[test]
    fn m2_real_files_viewer_and_workbench_terminal_render_cleanly() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Real workspace directory entries are loaded from disk.
        let rows = rt.state.workbench.files.visible_tree_rows();
        assert!(
            rows.iter().any(|(e, _)| e.name == "Cargo.toml"),
            "expected real workspace Cargo.toml in tree, got {rows:?}"
        );
        assert!(rt.find("wb-files-toolbar").is_some());
        assert!(rt.find("wb-file-explorer").is_some());

        // Select Cargo.toml and confirm real file contents load into the code viewer.
        rt.update(|s, _| s.workbench.files.select_file("Cargo.toml"));
        rt.frame(0.0);
        let loaded = rt
            .state
            .workbench
            .files
            .loaded_file("Cargo.toml")
            .expect("Cargo.toml loaded");
        assert!(!loaded.lines.is_empty());
        assert!(loaded.content.contains("[workspace]"));
        assert!(rt.find("wb-file-viewer-code-Cargo.toml").is_some());

        // Open a real GPU terminal tab in the right workbench and verify its surface & grid mount.
        let mut seq = 0;
        rt.update(|s, _| {
            seq = s.open_new_workbench_terminal();
        });
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.find(&format!("wb_terminal_surface_{seq}")).is_some());
        assert!(rt.find(&format!("wb_terminal_grid_{seq}")).is_some());

        // Closing all tabs renders the empty SurfaceLauncher cleanly.
        rt.update(|s, _| {
            let ids: Vec<String> = s.workbench.tabs.iter().map(|t| t.id.clone()).collect();
            for id in ids {
                s.workbench.close_tab(&id);
            }
        });
        rt.frame(0.0);
        assert!(rt.find("wb-empty-launcher").is_some());
    }

    #[test]
    fn m2_views_and_command_palette_render_across_light_dark_and_settings() {
        let env = Env::new(false, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        // Switch to New Thread empty state.
        rt.update(|s, tx| s.open_new_thread(tx));
        rt.frame(0.1);
        assert!(rt.find("new-thread-composer-frame").is_some());
        assert!(rt.find("composer_box").is_some());

        // Switch to Settings -> Appearance & RemoteHosts & Agents.
        rt.update(|s, _| s.open_settings(SettingsSection::Appearance));
        rt.frame(0.2);
        assert_eq!(rt.state.nav, PrimaryNav::Settings);
        assert!(rt.find("settings-appearance-card").is_some());

        rt.update(|s, _| s.settings.section = SettingsSection::RemoteHosts);
        rt.frame(0.3);
        assert!(rt.find("settings-pairing-card").is_some());

        rt.update(|s, _| {
            s.settings.section = SettingsSection::Agents;
            s.theme_mode = ThemeMode::Dark;
        });
        rt.frame(0.4);
        assert!(rt.find("settings-agents-card").is_some());

        // Open Command Palette, filter via Tab + query, execute action.
        rt.update(|s, tx| s.open_command_palette(tx));
        rt.frame(0.5);
        assert!(rt.find("command-palette-card").is_some());
        assert!(!filtered_entries(&rt.state).is_empty());

        rt.update(|s, tx| {
            let _ = handle_palette_key(s, &key(Key::Tab), tx);
        });
        assert_eq!(rt.state.palette.filter, PaletteFilter::Threads);

        rt.update(|s, tx| {
            let _ = handle_palette_key(s, &key(Key::Escape), tx);
        });
        assert!(!rt.state.palette.open);
    }

    struct MockDesktopAgent;

    impl pigcode_host::agents::AgentAdapter for MockDesktopAgent {
        fn id(&self) -> &str {
            "mock-e2e"
        }

        fn display_name(&self) -> &str {
            "Mock E2E Agent"
        }

        fn features(&self) -> pigcode_host::agents::AgentFeatures {
            pigcode_host::agents::AgentFeatures::default()
        }

        fn detect<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::AgentDetection, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async {
                Ok(pigcode_host::agents::AgentDetection {
                    available: true,
                    version: Some("1.0.0".into()),
                    ..Default::default()
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<Vec<pigcode_protocol::AgentModelOption>, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async {
                Ok(vec![pigcode_protocol::AgentModelOption {
                    id: "mock-v1".into(),
                    display_name: "Mock V1".into(),
                    context_window: Some(128_000),
                }])
            })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a pigcode_host::agents::AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<Vec<pigcode_host::agents::AgentSlashCommand>, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: pigcode_host::agents::CreateSessionRequest,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::AdapterSessionHandle, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async move {
                Ok(pigcode_host::agents::AdapterSessionHandle {
                    session_id: format!("sess-{}", request.host_session_id),
                    native_session_id: Some("native-e2e-1".into()),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: pigcode_host::agents::SendTurnRequest,
            sink: Arc<dyn pigcode_host::agents::RunEventSink>,
        ) -> pigcode_host::agents::BoxFuture<
            'a,
            Result<pigcode_host::agents::TurnOutcome, pigcode_host::agents::AgentError>,
        > {
            Box::pin(async move {
                use pigcode_host::agents::{AgentEvent, ApprovalRequest};
                use pigcode_protocol::{ApprovalPayload, DeltaKind, PlanStep, PlanStepStatus};
                use serde_json::json;

                sink.emit(AgentEvent::PlanUpdated {
                    steps: vec![
                        PlanStep {
                            id: Some("1".into()),
                            title: "读取 README.md".into(),
                            status: PlanStepStatus::Completed,
                        },
                        PlanStep {
                            id: Some("2".into()),
                            title: "执行回归测试".into(),
                            status: PlanStepStatus::InProgress,
                        },
                    ],
                })
                .await?;
                sink.emit(AgentEvent::ToolStarted {
                    tool_id: "tool_read_1".into(),
                    tool_name: "Read".into(),
                    summary: Some("README.md".into()),
                    input: Some(json!({ "file_path": "README.md" })),
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::ToolCompleted {
                    tool_id: "tool_read_1".into(),
                    tool_name: "Read".into(),
                    is_error: false,
                    output: Some("# Demo Repo".into()),
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "正在验证测试命令…".into(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;

                let decision = request
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("mock-appr-1".into()),
                        payload: ApprovalPayload {
                            tool_name: "Bash".into(),
                            summary: Some("运行单元测试".into()),
                            command: Some("cargo test".into()),
                            input: Some(json!({ "command": "cargo test" })),
                            risk_level: Some("medium".into()),
                            allows_session_grant: true,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                    })
                    .await?;

                let reply = if decision.is_allowed() {
                    "## 验证完成\n\n已通过 `cargo test`，所有检查通过。"
                } else {
                    "已按用户要求跳过命令执行。"
                };
                sink.emit(AgentEvent::MessageAssistant {
                    text: reply.into(),
                    parent_tool_use_id: None,
                })
                .await?;

                Ok(pigcode_host::agents::TurnOutcome {
                    native_session_id: Some("native-e2e-1".into()),
                    final_text: Some(reply.into()),
                    stop_reason: Some("end_turn".into()),
                    dispose_after_turn: false,
                })
            })
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a pigcode_protocol::RunId,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), pigcode_host::agents::AgentError>>
        {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), pigcode_host::agents::AgentError>>
        {
            Box::pin(async { Ok(()) })
        }
    }

    fn poll_until(
        rt: &mut Runtime<DesktopState>,
        timeout: std::time::Duration,
        pred: impl Fn(&DesktopState) -> bool,
    ) -> bool {
        let start = std::time::Instant::now();
        let mut t = 0.0_f64;
        while start.elapsed() < timeout {
            rt.update(|s, _| {
                let _ = s.poll_runtime();
            });
            rt.frame(t);
            t += 1.0 / 60.0;
            if pred(&rt.state) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        false
    }

    fn init_temp_git_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp git repo");
        std::fs::write(dir.path().join("README.md"), "# Pigcode E2E Repo\n").expect("write readme");
        let run_git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&["init", "-b", "main"]);
        run_git(&["config", "user.email", "test@pigcode.local"]);
        run_git(&["config", "user.name", "Pigcode Test"]);
        run_git(&["add", "."]);
        run_git(&["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn m2_live_host_end_to_end_project_thread_stream_approval_and_checkpoint() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::{
            ApprovalDecision as ProtoApprovalDecision, PermissionMode, ThreadStatus,
        };

        let profile_dir = tempfile::tempdir().expect("temp profile dir");
        let repo_dir = init_temp_git_repo();

        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile_dir.path().to_path_buf();
        cfg.runtime = "desktop".into();
        cfg.display_name = "Test Mac".into();
        cfg.lan_port = None;

        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));
        rt.frame(0.0);

        // 1. Local host hydrates cleanly with our mock adapter available.
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host and mock adapter should hydrate"
        );

        // 2. Register real local git repo as project -> workbench switches to its root.
        let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(repo_path_str, Some("e2e-repo".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "e2e-repo")
            }),
            "newly added project should appear in sidebar"
        );
        assert_eq!(rt.state.selected_project_name, "e2e-repo");
        assert_eq!(rt.state.selected_branch, "main");
        assert!(!rt.state.composer.workspace_files.is_empty());

        // 3. Select mock-e2e agent with ApprovalRequired and submit New Thread prompt.
        rt.update(|s, _| {
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::ApprovalRequired;
            s.composer.edit.replace_text("请检查 README 并运行测试");
            s.submit_composer();
        });

        // 4. Thread is created, live timeline populates, and interactive Approval card renders!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(s.home_view, HomeView::Thread(_))
                    && s.active_timeline()
                        .and_then(|tl| tl.first_pending_request())
                        .is_some()
            }),
            "live agent turn should pause at real pending approval card"
        );
        rt.frame(1.0);
        assert!(
            rt.find("thread-approval-card").is_some(),
            "real Approval card must render above composer"
        );
        assert!(
            rt.find("composer-stop-btn").is_some(),
            "running turn must show Stop button"
        );

        // 5. Approve once -> agent finishes and renders final Markdown answer.
        rt.update(|s, _| s.respond_pending_approval(ProtoApprovalDecision::AllowOnce));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.active_thread()
                    .is_some_and(|th| th.status == ThreadStatus::Completed)
                    && s.active_timeline()
                        .is_some_and(|tl| tl.first_pending_request().is_none())
            }),
            "approved run should complete cleanly"
        );
        rt.frame(2.0);
        assert!(rt.find("thread-approval-card").is_none());
        let projected = rt
            .state
            .active_timeline()
            .expect("timeline")
            .projected_items();
        assert!(
            projected.iter().any(|item| matches!(
                item,
                pigcode_client::TimelineItem::AssistantMessage { text, streaming: false, .. }
                    if text.contains("验证完成")
            )),
            "final assistant Markdown message should be present in timeline"
        );

        // 6. Create manual zero-pollution Git checkpoint and confirm it loads into Checkpoints tab.
        rt.update(|s, _| s.create_manual_checkpoint());
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.workbench
                    .checkpoints
                    .iter()
                    .any(|cp| cp.phase == crate::state::CheckpointPhase::Manual)
            }),
            "manual checkpoint should appear in workbench checkpoints tab"
        );

        // 7. Graceful shutdown releases `host.lock`.
        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
        assert!(
            !profile_dir.path().join("host.lock").exists(),
            "host.lock must be released after graceful HostBridge shutdown"
        );
    }

    #[test]
    fn m2_remote_host_lan_noise_ik_pairing_and_mixed_sidebar() {
        use pigcode_host::transport::LanServerConfig;
        use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
        use pigcode_protocol::DeviceRole;
        use pigcode_protocol::methods::{
            PairingConfirmParams, PairingStartParams, PairingStartResult, ProjectAddParams,
            desktop_only,
        };
        use pigcode_protocol::rpc::{RpcMessage, RpcRequest};

        let remote_profile = tempfile::tempdir().expect("remote profile");
        let remote_repo = init_temp_git_repo();
        let local_profile = tempfile::tempdir().expect("local profile");

        // Boot real Remote Host B on ephemeral LAN port (loopback allowed for test).
        let remote_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("remote tokio rt");

        let (mut remote_host, pair_uri, remote_host_id) = remote_rt.block_on(async {
            let mut cfg = HostConfig::local_default();
            cfg.profile_dir = remote_profile.path().to_path_buf();
            cfg.runtime = "headless".into();
            cfg.display_name = "Remote Linux Build".into();
            cfg.lan_port = Some(0);

            let mut opts = HostStartOptions::new(cfg);
            opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
            opts.relay_connect_options.allow_insecure_loopback = true;

            let host = HostRuntime::start_with_options(opts)
                .await
                .expect("start remote host");
            let lan_local = host
                .transport()
                .and_then(|t| t.lan_local_addr())
                .expect("remote LAN local addr");
            let rpc = host.desktop_rpc().expect("remote desktop rpc").clone();

            // Register a project on Remote Host B.
            let add_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "add-1",
                    desktop_only::PROJECT_ADD,
                    Some(
                        serde_json::to_value(ProjectAddParams {
                            root_path: remote_repo.path().to_string_lossy().into_owned(),
                            name: Some("remote-svc".into()),
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            assert!(matches!(add_reply, RpcMessage::Success(_)));

            // Start Desktop pairing invitation on Remote Host B.
            let pair_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "pair-1",
                    desktop_only::PAIRING_START,
                    Some(
                        serde_json::to_value(PairingStartParams {
                            role: DeviceRole::Desktop,
                            ttl_seconds: Some(120),
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            let RpcMessage::Success(ok) = pair_reply else {
                panic!("expected pairing.start success: {pair_reply:?}");
            };
            let started: PairingStartResult =
                serde_json::from_value(ok.result).expect("decode pairing.start");
            let mut payload =
                pigcode_protocol::DesktopPairPayload::from_uri_or_json(&started.payload_json)
                    .expect("parse desktop pair payload");
            // Point the pairing payload directly at the loopback test socket.
            payload.lan_addresses = vec![format!("ws://{lan_local}/ws")];
            let uri = payload.to_uri().expect("encode pair uri");
            let hid = host.host_id();
            (host, uri, hid)
        });

        // Boot Local Desktop A with HostBridge and initiate pairing with Remote Host B.
        let mut local_cfg = HostConfig::local_default();
        local_cfg.profile_dir = local_profile.path().to_path_buf();
        local_cfg.runtime = "desktop".into();
        local_cfg.display_name = "Local Mac".into();
        local_cfg.lan_port = None;

        let mut local_opts = HostStartOptions::new(local_cfg);
        local_opts.lan_config_override = Some(None);
        local_opts.relay_connect_options.allow_insecure_loopback = true;

        let bridge = HostBridge::start_with_options(local_opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
            }),
            "local desktop host should boot"
        );

        // Open Orca-style Add Host modal, paste loopback pairing URI, verify loopback guard,
        // enable SSH tunnel override, and connect.
        rt.update(|s, _| {
            s.open_add_remote_host_dialog(None);
            s.settings.remote_pair_input.replace_text(&pair_uri);
            s.start_remote_host_pairing();
            assert!(
                matches!(
                    s.settings.remote_pairing_banner,
                    Some(crate::state::RemotePairingBanner::Failed(_))
                ),
                "loopback-only URI must require explicit SSH tunnel confirmation"
            );
            s.settings.remote_pair_allow_loopback = true;
            s.start_remote_host_pairing();
        });

        // Wait for Desktop A to reach Stage 3 approval and surface the 6-digit code.
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(
                    s.settings.remote_pairing_banner,
                    Some(crate::state::RemotePairingBanner::AwaitingApproval { .. })
                )
            }),
            "desktop should reach AwaitingApproval over LAN Noise IK"
        );
        let verification_code = match &rt.state.settings.remote_pairing_banner {
            Some(crate::state::RemotePairingBanner::AwaitingApproval {
                verification_code, ..
            }) => verification_code.clone(),
            other => panic!("unexpected banner state: {other:?}"),
        };
        assert_eq!(verification_code.len(), 6);

        // Confirm the 6-digit verification code on Remote Host B!
        remote_rt.block_on(async {
            let rpc = remote_host.desktop_rpc().expect("rpc").clone();
            let confirm_reply = rpc
                .dispatch_local(RpcRequest::new(
                    "confirm-1",
                    desktop_only::PAIRING_CONFIRM,
                    Some(
                        serde_json::to_value(PairingConfirmParams {
                            session_id: None,
                            verification_code,
                        })
                        .expect("json"),
                    ),
                ))
                .await;
            assert!(
                matches!(confirm_reply, RpcMessage::Success(_)),
                "pairing.confirm must succeed: {confirm_reply:?}"
            );
        });

        // Desktop A finishes handshake, hydrates Remote Host B, and mixes `remote-svc` into sidebar!
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.hosts
                    .iter()
                    .any(|h| h.id == remote_host_id.0 && !h.is_local && h.online)
                    && s.projects
                        .iter()
                        .any(|p| p.name == "remote-svc" && p.host_id == remote_host_id.0)
            }),
            "remote host and its project should appear live in mixed multi-host sidebar"
        );

        // Render Home sidebar & Settings -> Remote Hosts frames to ensure zero UI panics.
        rt.update(|s, _| s.nav = PrimaryNav::Home);
        rt.frame(1.0);
        assert!(rt.find("work-sidebar").is_some());

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
        remote_rt.block_on(async {
            remote_host.shutdown().await;
        });
    }

    #[test]
    fn m2_global_command_shortcuts_work_without_focus() {
        let mut s = DesktopState::new_live();
        let mut tx = rune::Tx::default();

        // Cmd+K toggles Command Palette
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('k'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert!(s.palette.open, "Cmd+K must open Command Palette");

        // Esc closes Command Palette
        assert!(ui::handle_global_shortcut(
            &mut s,
            &key(Key::Escape),
            &mut tx,
        ));
        assert!(!s.palette.open, "Escape must close Command Palette");

        // Cmd+J toggles bottom terminal drawer
        let before_term = s.terminal_drawer_open;
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('j'),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_ne!(
            s.terminal_drawer_open, before_term,
            "Cmd+J must toggle bottom terminal"
        );

        // Shift+Cmd+R toggles right workbench
        let before_wb = s.workbench.open;
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command('r'),
                mods: Mods {
                    cmd: true,
                    shift: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_ne!(
            s.workbench.open, before_wb,
            "Shift+Cmd+R must toggle right workbench"
        );

        // Cmd+, toggles Settings
        assert!(ui::handle_global_shortcut(
            &mut s,
            &KeyEvent {
                key: Key::Command(','),
                mods: Mods {
                    cmd: true,
                    ..Mods::default()
                },
            },
            &mut tx,
        ));
        assert_eq!(s.nav, PrimaryNav::Settings);
    }

    #[test]
    fn m2_new_thread_triggers_and_chatgpt_appearance_menus_work() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing `{key}`"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. New Thread view: Host, Workdir, and Branch triggers must all open interactive menus.
        rt.update(|s, _| {
            s.home_view = HomeView::NewThread;
            s.workbench.open = false;
            s.terminal_drawer_open = false;
        });
        rt.frame(0.0);

        assert!(rt.find("trig-project").is_some());
        assert!(rt.find("trig-host").is_some());
        assert!(rt.find("trig-workdir").is_some());
        assert!(rt.find("trig-branch").is_some());

        // Clicking Host trigger opens the host menu.
        tap(&mut rt, "trig-host");
        rt.frame(0.1);
        assert!(rt.state.host_picker_open, "trig-host must open host menu");
        assert!(rt.find("new-thread-host-menu-menu").is_some());

        // Clicking Workdir opens workdir popover.
        rt.update(|s, _| s.host_picker_open = false);
        rt.frame(0.2);
        tap(&mut rt, "trig-workdir");
        rt.frame(0.3);
        assert!(rt.state.workdir_picker_open);
        assert!(rt.find("draft-workdir-popover").is_some());

        // Clicking Branch trigger opens branch search + create popover.
        rt.update(|s, _| s.workdir_picker_open = false);
        rt.frame(0.4);
        tap(&mut rt, "trig-branch");
        rt.frame(0.5);
        assert!(rt.state.branch_picker_open);
        assert!(rt.find("draft-branch-popover").is_some());

        // When no project is selected, workdir and branch triggers must be hidden (legacy behavior).
        rt.update(|s, _| {
            s.branch_picker_open = false;
            s.selected_project_id = None;
        });
        rt.frame(0.6);
        assert!(rt.find("trig-workdir").is_none());
        assert!(rt.find("trig-branch").is_none());

        // 2. ChatGPT-style Appearance Studio: 3 color-mode cards, 8 presets, hex capsules,
        // JSON import/export, expandable Advanced controls, and Reset to Defaults.
        rt.update(|s, _| s.open_settings(SettingsSection::Appearance));
        rt.frame(0.7);
        assert!(rt.find("appearance-mode-card-System").is_some());
        assert!(rt.find("appearance-mode-card-Light").is_some());
        assert!(rt.find("appearance-mode-card-Dark").is_some());

        // Clicking Dark mini card switches to Dark mode and syncs hex input to dark slot.
        tap(&mut rt, "appearance-mode-card-Dark");
        rt.frame(0.8);
        assert_eq!(rt.state.theme_mode, ThemeMode::Dark);
        assert_eq!(rt.state.settings.appearance_bg_hex_edit.text, "#1D1D1D");

        // Switch back to Light and pick the ChatGPT preset from the Theme dropdown.
        tap(&mut rt, "appearance-mode-card-Light");
        rt.frame(0.9);
        assert_eq!(rt.state.theme_mode, ThemeMode::Light);

        tap(&mut rt, "appearance-preset-trigger");
        rt.frame(1.0);
        assert_eq!(
            rt.state.settings.appearance_open_menu,
            Some(crate::state::AppearanceMenuKind::ThemePreset)
        );
        assert!(rt.find("appearance-preset-popover").is_some());

        tap(&mut rt, "appearance-preset-opt-chatgpt");
        rt.frame(1.1);
        assert_eq!(rt.state.appearance.light.preset_id, "chatgpt");
        assert_eq!(rt.state.settings.appearance_accent_hex_edit.text, "#0169CC");
        assert!(rt.state.settings.appearance_open_menu.is_none());

        // Accent dropdown selects Rose preset.
        tap(&mut rt, "appearance-accent-trigger");
        rt.frame(1.2);
        assert_eq!(
            rt.state.settings.appearance_open_menu,
            Some(crate::state::AppearanceMenuKind::AccentPreset)
        );
        assert!(rt.find("appearance-accent-popover").is_some());

        tap(&mut rt, "appearance-accent-opt-Rose");
        rt.frame(1.3);
        assert_eq!(rt.state.accent, crate::ui::theme::AccentPreset::Rose);
        assert_eq!(rt.state.settings.appearance_accent_hex_edit.text, "#DB2777");
        assert!(rt.state.settings.appearance_open_menu.is_none());

        // Custom Hex override + JSON export/import round-trip.
        rt.update(|s, _| {
            s.settings.appearance_bg_hex_edit.replace_text("#FAF9F5");
            s.apply_appearance_hex_input(crate::state::AppearanceHexField::Background, false);
        });
        assert_eq!(rt.state.appearance.light.bg_hex.as_deref(), Some("#FAF9F5"));
        let exported = rt.state.export_appearance_theme_json();
        rt.update(|s, _| {
            s.select_theme_preset("nord", false);
            assert_eq!(s.appearance.light.preset_id, "nord");
            s.import_appearance_theme_json(&exported, false)
                .expect("exported theme JSON must import cleanly");
        });
        assert_eq!(rt.state.appearance.light.bg_hex.as_deref(), Some("#FAF9F5"));

        // Expand Advanced (`高级 >`) and verify advanced controls mount & mutate state.
        assert!(!rt.state.settings.appearance_advanced_open);
        assert!(rt.find("settings-appearance-advanced").is_none());
        tap(&mut rt, "appearance-advanced-toggle");
        rt.frame(1.4);
        assert!(rt.state.settings.appearance_advanced_open);
        assert!(rt.find("settings-appearance-advanced").is_some());
        assert!(rt.find("appearance-contrast-slider").is_some());

        // Toggle reduce motion (`开启`), diff markers (`+/-`), contrast (`75`), and font size.
        tap(&mut rt, "appearance-motion-pref-1");
        rt.frame(1.5);
        assert_eq!(
            rt.state.appearance.reduce_motion,
            crate::ui::theme::MotionPref::On
        );
        rt.update(|s, _| {
            s.set_appearance_contrast(75, true);
            s.set_appearance_diff_marker_style(crate::ui::theme::DiffMarkerStyle::PlusMinus);
            s.settings.appearance_ui_size_edit.replace_text("15");
            s.apply_appearance_font_size(crate::state::AppearanceFontSizeField::Ui);
        });
        assert_eq!(rt.state.appearance.contrast, 75);
        assert_eq!(rt.state.appearance.ui_font_size, 15);
        assert_eq!(
            rt.state.appearance.diff_marker_style,
            crate::ui::theme::DiffMarkerStyle::PlusMinus
        );

        // Reset to defaults restores everything cleanly.
        tap(&mut rt, "appearance-reset-btn");
        rt.frame(1.6);
        assert_eq!(rt.state.theme_mode, ThemeMode::Light);
        assert_eq!(rt.state.accent, crate::ui::theme::AccentPreset::Graphite);
        assert_eq!(
            rt.state.appearance,
            crate::ui::theme::AppearanceConfig::default()
        );
        assert_eq!(rt.state.settings.appearance_bg_hex_edit.text, "#FFFFFF");
    }

    #[test]
    fn m2_orca_style_add_and_share_remote_host_modals() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected key `{key}` to be rendered"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        rt.update(|s, _| s.open_settings(SettingsSection::RemoteHosts));
        rt.frame(0.0);
        assert!(rt.find("settings-add-host-btn").is_some());
        assert!(rt.find("settings-share-host-btn").is_some());
        assert!(rt.find("settings-default-host-trigger").is_some());
        assert!(rt.find("add-host-modal-dialog").is_none());

        // 1. Clicking `+ 添加主机` opens the Orca-style Add Server modal.
        tap(&mut rt, "settings-add-host-btn");
        rt.frame(0.1);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer)
        );
        assert!(rt.find("add-host-modal-dialog").is_some());

        // Clicking blank non-input, non-button area inside the modal MUST NOT close it!
        let (dx, dy) = rt.find("add-host-modal-dialog").expect("modal center");
        rt.pointer_down(dx - 160.0, dy - 120.0);
        rt.pointer_up(dx - 160.0, dy - 120.0);
        rt.frame(0.12);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "clicking blank padding inside modal must never dismiss the modal"
        );

        // Clicking outside on the dimmed backdrop closes a CLEAN modal.
        rt.pointer_down(16.0, 16.0);
        rt.pointer_up(16.0, 16.0);
        rt.frame(0.15);
        assert!(
            rt.state.settings.remote_host_dialog.is_none(),
            "clicking dimmed backdrop outside a clean modal should close it"
        );

        // Reopen modal for dirty-form + loopback verification.
        tap(&mut rt, "settings-add-host-btn");
        rt.frame(0.18);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer)
        );

        // 2. Live link parsing preview + loopback guard + dirty-form backdrop guard.
        let future_exp = chrono::Utc::now().timestamp_millis() + 180_000;
        let loopback_payload = pigcode_protocol::pairing::DesktopPairPayload {
            kind: pigcode_protocol::pairing::DESKTOP_PAIR_TYPE.into(),
            version: pigcode_protocol::pairing::PAIRING_PAYLOAD_VERSION,
            relay_url: None,
            relay_token: None,
            lan_addresses: vec!["ws://127.0.0.1:39871/ws".into()],
            host_key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            host_name: "gpu-box".into(),
            secret: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".into(),
            expires_at: future_exp,
        };
        let loopback_uri = loopback_payload.to_uri().expect("encode loopback uri");
        rt.update(|s, _| s.settings.remote_pair_input.replace_text(&loopback_uri));
        rt.frame(0.2);
        assert!(rt.find("add-host-link-preview").is_some());
        assert!(rt.find("add-host-loopback-warning").is_some());
        assert!(rt.find("add-host-loopback-toggle-row").is_some());

        // Dirty form ignores BOTH real outside pointer clicks and `close_remote_host_dialog(false)`.
        rt.pointer_down(16.0, 16.0);
        rt.pointer_up(16.0, 16.0);
        rt.frame(0.25);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "dirty Add Host form must ignore real pointer clicks outside the dialog"
        );
        rt.update(|s, _| s.close_remote_host_dialog(false));
        rt.frame(0.3);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::AddServer),
            "dirty Add Host form must ignore accidental backdrop clicks"
        );

        // Cancel button forces close and resets fields.
        tap(&mut rt, "add-host-cancel-btn");
        rt.frame(0.4);
        assert!(rt.state.settings.remote_host_dialog.is_none());
        assert!(rt.state.settings.remote_pair_input.text.is_empty());

        // 3. Clicking `共享` / `管理` opens the Share This Computer modal; blank inside click keeps it open.
        tap(&mut rt, "settings-share-host-btn");
        rt.frame(0.5);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ShareComputer)
        );
        assert!(rt.find("share-host-modal-dialog").is_some());
        let (sx, sy) = rt
            .find("share-host-modal-dialog")
            .expect("share modal center");
        rt.pointer_down(sx - 180.0, sy - 140.0);
        rt.pointer_up(sx - 180.0, sy - 140.0);
        rt.frame(0.55);
        assert_eq!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ShareComputer),
            "clicking blank area inside Share Computer modal must keep it open"
        );
        tap(&mut rt, "share-host-done-btn");
        rt.frame(0.6);
        assert!(rt.state.settings.remote_host_dialog.is_none());

        // 4. Removing a remote host prompts the safe confirmation modal first.
        let before_count = rt.state.hosts.len();
        tap(&mut rt, "host-remove-host_linux_build");
        rt.frame(0.7);
        assert!(matches!(
            rt.state.settings.remote_host_dialog,
            Some(crate::state::RemoteHostDialog::ConfirmRemove { ref host_id, .. })
                if host_id == "host_linux_build"
        ));
        assert!(rt.find("remove-host-modal-dialog").is_some());
        tap(&mut rt, "remove-host-confirm-btn");
        rt.frame(0.8);
        assert!(rt.state.settings.remote_host_dialog.is_none());
        assert_eq!(rt.state.hosts.len(), before_count - 1);
    }

    #[test]
    fn m2_new_thread_selected_worktree_persists_into_thread_create() {
        use pigcode_host::{HostConfig, HostStartOptions};
        use pigcode_protocol::PermissionMode;

        let profile_dir = tempfile::tempdir().expect("profile dir");
        let repo_dir = init_temp_git_repo();

        let mut cfg = HostConfig::local_default();
        cfg.profile_dir = profile_dir.path().to_path_buf();
        cfg.runtime = "desktop".into();
        cfg.display_name = "Local Worktree E2E".into();
        cfg.lan_port = None;

        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.extra_adapters = vec![Arc::new(MockDesktopAgent)];

        let bridge = HostBridge::start_with_options(opts, Arc::new(|| {}));
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.update(|s, _| s.attach_host_bridge(bridge));
        rt.frame(0.0);

        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.local_host_id.is_some()
                    && s.composer_agent_options()
                        .iter()
                        .any(|a| a.id == "mock-e2e" && a.available)
            }),
            "local host should hydrate"
        );

        let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
        rt.update(|s, _| s.add_project_path(repo_path_str, Some("wt-repo".into())));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.projects.iter().any(|p| p.name == "wt-repo")
            }),
            "project should appear"
        );

        // Create and auto-select a draft worktree in New Thread.
        rt.update(|s, _| s.create_draft_worktree("feat/e2e-wt-bind"));
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                s.selected_worktree_id.is_some()
            }),
            "newly created worktree should become selected draft worktree"
        );
        let expected_wt_id = rt
            .state
            .selected_worktree_id
            .clone()
            .expect("selected worktree id");

        // Submit New Thread -> resulting thread must bind `worktree_id` end-to-end.
        rt.update(|s, _| {
            s.select_composer_agent("mock-e2e", Some("mock-v1".into()));
            s.selected_permission_mode = PermissionMode::FullAccess;
            s.composer.edit.replace_text("在独立 worktree 中执行任务");
            s.submit_composer();
        });
        assert!(
            poll_until(&mut rt, std::time::Duration::from_secs(10), |s| {
                matches!(s.home_view, HomeView::Thread(_))
            }),
            "thread should open after creation"
        );
        let HomeView::Thread(tid) = rt.state.home_view.clone() else {
            unreachable!();
        };
        let created = rt
            .state
            .store
            .thread(&pigcode_protocol::ThreadId(tid))
            .expect("thread in store");
        assert_eq!(
            created.worktree_id.as_ref().map(|w| w.0.as_str()),
            Some(expected_wt_id.as_str()),
            "thread.create must persist the selected worktree_id"
        );

        if let Some(mut b) = rt.state.host_bridge.take() {
            b.shutdown();
        }
    }

    #[test]
    fn m2_offline_host_thread_renders_readonly_banner_and_mention_button_opens_popup() {
        let env = Env::new(true, 2.0);
        let mut rt = Runtime::new(DesktopState::default(), view, (1360.0, 860.0), env);
        rt.frame(0.0);

        let tap = |rt: &mut Runtime<DesktopState>, key: &str| {
            let (x, y) = rt
                .find(key)
                .unwrap_or_else(|| panic!("expected element `{key}` to be rendered"));
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
        };

        // 1. Clicking `+` in New Thread composer inserts `@` and opens the mention candidate list.
        rt.update(|s, _| {
            s.home_view = HomeView::NewThread;
            s.composer.edit.clear();
        });
        rt.frame(0.1);
        tap(&mut rt, "new-composer-attach");
        rt.frame(0.2);
        assert_eq!(rt.state.composer.edit.text, "@");
        assert!(rt.state.composer.active_trigger().is_some());
        assert!(!rt.state.composer.filtered_candidates().is_empty());

        // 2. Switching to a thread on an offline remote host displays the flat readonly banner
        //    and disables composer submission until reconnect.
        let offline_thread_id = rt
            .state
            .threads
            .iter()
            .find(|th| rt.state.host_meta(&th.host_id).is_some_and(|h| !h.is_local))
            .map(|th| (th.id.clone(), th.host_id.clone()))
            .expect("showcase remote thread");
        rt.update(|s, _| {
            if let Some(h) = s.hosts.iter_mut().find(|h| h.id == offline_thread_id.1) {
                h.online = false;
            }
            s.home_view = HomeView::Thread(offline_thread_id.0.clone());
        });
        rt.frame(0.3);
        assert!(rt.find("thread-offline-banner").is_some());
        assert!(rt.find("thread-offline-retry-btn").is_some());
        assert!(rt.find("composer_offline_readonly").is_some());
        assert!(rt.find("composer_input").is_none());

        // Clicking retry in showcase mode brings the host back online and restores composer input.
        tap(&mut rt, "thread-offline-retry-btn");
        rt.frame(0.4);
        assert!(rt.find("thread-offline-banner").is_none());
        assert!(rt.find("composer_input").is_some());
    }
}
