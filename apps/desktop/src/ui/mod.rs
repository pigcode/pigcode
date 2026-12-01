//! Root desktop view assembly:
//! Frosted outer ring (40px topbar + drag-resizable 48px<->176px primary rail + 6px right/bottom)
//! + single unified rounded-12, 0.5px hairline, zero-shadow content container with draggable
//!   splitters (sidebar | main | right workbench) and synchronized panel collapse motion
//! + floating overlays (`Menu`, `Tooltip`, `PopupList`, `⌘K` Command Palette, toast).

pub mod command_palette;
pub mod icons;
pub mod settings;
pub mod shell;
pub mod sidebar;
pub mod theme;
pub mod thread;
pub mod workbench;

use rune::{
    Color, Cursor, Cx, Drag, El, Key, KeyEvent, Phase, SystemMaterial, Transition, Tx, col, el,
    row, text,
};

use crate::state::{
    DesktopState, PrimaryNav, SIDEBAR_DEFAULT_W, SettingsSection, SplitterId, WORKBENCH_DEFAULT_W,
};
use crate::ui::shell::RING_MARGIN;
use crate::ui::theme::PigcodeTheme;
use crate::ui::thread::PANEL_SPRING;

pub fn view(state: &DesktopState, cx: &mut Cx<DesktopState>) -> El {
    let dark = state.theme_mode.resolve_dark(cx.system_dark());
    let t = PigcodeTheme::build_with_appearance(dark, state.accent, &state.appearance);
    let mut layer: Vec<El> = Vec::new();

    let topbar = shell::build_topbar(state, &t, cx, &mut layer);
    let icon_rail = shell::build_icon_rail(state, &t, &mut layer);

    // Animated sidebar container (stays mounted so collapse/expand glides in sync with main pane).
    let sidebar_shell = el()
        .key("sidebar-shell")
        .w(if state.sidebar_open {
            state.sidebar_width
        } else {
            0.0
        })
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .opacity(if state.sidebar_open { 1.0 } else { 0.0 })
        .child(sidebar::build_sidebar(state, &t, &mut layer));

    let sidebar_divider =
        build_vertical_divider(SplitterId::Sidebar, state.sidebar_open, state, &t);

    let main_pane = match state.nav {
        PrimaryNav::Home => thread::build_home_main(state, &t, &mut layer),
        PrimaryNav::Settings => settings::build_settings_main(state, &t, &mut layer),
    };

    let show_workbench = state.nav == PrimaryNav::Home && state.workbench.open;
    let maximized = show_workbench && state.workbench.maximized;
    let show_wb_splitter = show_workbench && !maximized;
    let workbench_divider =
        build_vertical_divider(SplitterId::Workbench, show_wb_splitter, state, &t);

    let mut workbench_shell = el()
        .key("workbench-shell")
        .min_w(0.0)
        .h_full()
        .clip_rounded(0.0)
        .opacity(if show_workbench { 1.0 } else { 0.0 })
        .child(workbench::build_workbench(state, &t, &mut layer));
    workbench_shell = if maximized {
        workbench_shell.grow(1.0).shrink()
    } else if show_workbench {
        workbench_shell.w(state.workbench.width)
    } else {
        workbench_shell.w(0.0)
    };

    let mut panes_row = row()
        .key("content-panes-row")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(sidebar_shell)
        .child(sidebar_divider);
    if !maximized {
        panes_row = panes_row.child(main_pane).child(workbench_divider);
    }
    panes_row = panes_row.child(workbench_shell);

    // Paint splitter handles in an unoccluded overlay track AFTER all panes (matching `rune_kit::SplitPane`)
    // so adjacent panes never steal hover or cursor hits from the 9px resize grip.
    let mut splitter_track = row()
        .key("content-splitter-track")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(
            el().key("splitter-spacer-sidebar")
                .w(if state.sidebar_open {
                    state.sidebar_width
                } else {
                    0.0
                })
                .min_w(0.0)
                .h_full()
                .a11y_hidden(),
        )
        .child(build_vertical_splitter_anchor(
            SplitterId::Sidebar,
            state.sidebar_open,
        ));
    if maximized {
        splitter_track = splitter_track.child(
            el().key("splitter-spacer-workbench-max")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h_full()
                .a11y_hidden(),
        );
    } else {
        splitter_track = splitter_track
            .child(
                el().key("splitter-spacer-main")
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .h_full()
                    .a11y_hidden(),
            )
            .child(build_vertical_splitter_anchor(
                SplitterId::Workbench,
                show_wb_splitter,
            ))
            .child(
                el().key("splitter-spacer-workbench")
                    .w(if show_workbench {
                        state.workbench.width
                    } else {
                        0.0
                    })
                    .min_w(0.0)
                    .h_full()
                    .a11y_hidden(),
            );
    }

    let mut content_container = el()
        .key("unified-content-container")
        .w_full()
        .h_full()
        .radius(12.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .clip_rounded(12.0)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 320.0 {
                s.content_width = rect[2];
            }
        })
        .child(panes_row)
        .child(splitter_track);
    if !t.reduce_motion {
        content_container = content_container.motion(PANEL_SPRING);
    }

    if matches!(
        state.active_splitter,
        Some(SplitterId::Sidebar | SplitterId::Workbench)
    ) {
        content_container = content_container.child(
            el().key("content-splitter-drag-shield")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .hit()
                .cursor(Cursor::ResizeEw)
                .fill(Color::TRANSPARENT)
                .a11y_hidden()
                .transition(Transition::none()),
        );
    }

    let content_frame = el()
        .key("content-ring-frame")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .pr(RING_MARGIN)
        .pb(RING_MARGIN)
        .child(content_container);

    let lower = row()
        .key("window-lower-row")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(icon_rail)
        .child(content_frame);

    let frost_surface = col()
        .key("frosted-veil-layer")
        .w_full()
        .h_full()
        .fill(if state.frosted_chrome && cfg!(target_os = "macos") {
            t.frost_veil
        } else {
            Color::TRANSPARENT
        })
        .child(topbar)
        .child(lower);

    let mut window_root = col()
        .key("pigcode-window-root")
        .w_full()
        .h_full()
        .on_key_preview(handle_global_shortcut)
        .child(frost_surface);

    if state.frosted_chrome {
        if cfg!(target_os = "macos") {
            // In transparent macOS windows (`WindowOptions { transparent: true }`), `Popover`
            // provides lighter, crisper behind-window vibrancy than `Sidebar`, topped with a soft
            // translucent veil (`t.frost_veil`) so light mode stays bright over dark wallpapers.
            window_root = window_root
                .system_material(SystemMaterial::Popover)
                .fill(t.ring_bg);
        } else if cx.window_backdrop().is_active() && state.window_focused {
            window_root = window_root.fill(Color::TRANSPARENT);
        } else {
            window_root = window_root.fill(t.ring_bg);
        }
    } else {
        window_root = window_root.fill(t.ring_bg);
    }

    command_palette::mount_command_palette(state, &t, &mut layer);

    if let Some(msg) = &state.toast_message {
        let toast = el()
            .key("desktop-toast-wrap")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pb(18.0)
            .pr(18.0)
            .justify_end()
            .items_end()
            .child(
                el().key("desktop-toast")
                    .role("status")
                    .px(12.0)
                    .py(7.0)
                    .radius(8.0)
                    .fill(t.tooltip_bg)
                    .box_shadow(t.overlay_shadow_key)
                    .on_press(|s: &mut DesktopState| {
                        s.toast_message = None;
                        s.toast_expires_at = None;
                    })
                    .child(text(msg.clone()).font(t.ty_caption).color(t.tooltip_fg)),
            );
        layer.push(toast);
    }

    rune_kit::root(window_root, layer)
}

/// Builds the visible 1px hairline between panes without shifting width on hover (no layout jank).
fn build_vertical_divider(
    id: SplitterId,
    visible: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let active = state.active_splitter == Some(id);
    let hovered = state.hovered_splitter == Some(id);
    let wrap_key = match id {
        SplitterId::Sidebar => "sidebar-splitter-wrap",
        SplitterId::Workbench => "workbench-splitter-wrap",
        SplitterId::Terminal => "terminal-splitter-wrap",
    };

    let line_color = if !visible {
        Color::TRANSPARENT
    } else if active {
        t.focus_border.alpha(0.55)
    } else if hovered {
        t.focus_border.alpha(0.32)
    } else {
        t.hairline
    };

    el().key(wrap_key)
        .w(if visible { 1.0 } else { 0.0 })
        .min_w(if visible { 1.0 } else { 0.0 })
        .h_full()
        .fill(line_color)
        .a11y_hidden()
        .transition(Transition::none())
}

/// Builds the unoccluded 9px wide overlay drag handle anchored on top of a vertical divider.
fn build_vertical_splitter_anchor(id: SplitterId, visible: bool) -> El {
    let (anchor_key, handle_key, label) = match id {
        SplitterId::Sidebar => (
            "sidebar-splitter-anchor",
            "sidebar-splitter-handle",
            "调整侧栏宽度",
        ),
        SplitterId::Workbench => (
            "workbench-splitter-anchor",
            "workbench-splitter-handle",
            "调整右侧工作台宽度",
        ),
        SplitterId::Terminal => (
            "terminal-splitter-anchor",
            "terminal-splitter-handle",
            "调整底部终端高度",
        ),
    };

    let mut anchor = el()
        .key(anchor_key)
        .w(if visible { 1.0 } else { 0.0 })
        .min_w(if visible { 1.0 } else { 0.0 })
        .h_full();

    if visible {
        let hit = el()
            .key(handle_key)
            .role("separator")
            .label(label)
            .pin(Some(-4.0), Some(0.0), Some(-4.0), Some(0.0))
            .hit()
            .fill(Color::TRANSPARENT)
            .cursor(Cursor::ResizeEw)
            .transition(Transition::none())
            .on_hover_change(move |s: &mut DesktopState, inside, _tx: &mut Tx| {
                if inside {
                    s.hovered_splitter = Some(id);
                } else if s.hovered_splitter == Some(id) {
                    s.hovered_splitter = None;
                }
            })
            .on_drag(
                move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        s.active_splitter = Some(id);
                        match id {
                            SplitterId::Sidebar => s.sidebar_drag_origin_w = Some(s.sidebar_width),
                            SplitterId::Workbench => {
                                s.workbench_drag_origin_w = Some(s.workbench.width);
                            }
                            SplitterId::Terminal => {}
                        }
                    }
                    Phase::Move => {
                        match id {
                            SplitterId::Sidebar => {
                                let origin = s.sidebar_drag_origin_w.unwrap_or(s.sidebar_width);
                                s.set_sidebar_width(origin + d.dx);
                            }
                            SplitterId::Workbench => {
                                let origin = s.workbench_drag_origin_w.unwrap_or(s.workbench.width);
                                s.set_workbench_width(origin - d.dx);
                            }
                            SplitterId::Terminal => {}
                        }
                        tx.instant();
                    }
                    Phase::Up => {
                        s.active_splitter = None;
                        match id {
                            SplitterId::Sidebar => s.sidebar_drag_origin_w = None,
                            SplitterId::Workbench => s.workbench_drag_origin_w = None,
                            SplitterId::Terminal => {}
                        }
                    }
                },
            )
            .on_double_press(move |s: &mut DesktopState| match id {
                SplitterId::Sidebar => s.set_sidebar_width(SIDEBAR_DEFAULT_W),
                SplitterId::Workbench => s.set_workbench_width(WORKBENCH_DEFAULT_W),
                SplitterId::Terminal => {}
            });
        anchor = anchor.child(hit);
    }

    anchor
}

pub(crate) fn handle_global_shortcut(state: &mut DesktopState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let primary = if cfg!(target_os = "macos") {
        ev.mods.cmd
    } else {
        ev.mods.ctrl
    };

    if ev.key == Key::Escape {
        if state.palette.open {
            state.close_command_palette();
            return true;
        }
        if state.app_menu.open {
            state.app_menu.open = false;
            state.app_menu.submenu = None;
            return true;
        }
        if state.workbench.add_menu_open {
            state.workbench.add_menu_open = false;
            return true;
        }
        if state.sidebar_menu_open {
            state.sidebar_menu_open = false;
            return true;
        }
        if state.sidebar_context_menu.is_some() {
            state.sidebar_context_menu = None;
            return true;
        }
        if state.thread_details_open {
            state.thread_details_open = false;
            return true;
        }
        if state.settings.remote_host_dialog.is_some() {
            state.close_remote_host_dialog(true);
            return true;
        }
        if state.project_picker_open
            || state.host_picker_open
            || state.workdir_picker_open
            || state.branch_picker_open
            || state.agent_picker_open
            || state.settings.appearance_open_menu.is_some()
            || state.settings.add_agent_menu_open
            || state.settings.default_host_menu_open
        {
            state.project_picker_open = false;
            state.host_picker_open = false;
            state.workdir_picker_open = false;
            state.branch_picker_open = false;
            state.agent_picker_open = false;
            state.settings.appearance_open_menu = None;
            state.settings.add_agent_menu_open = false;
            state.settings.default_host_menu_open = false;
            return true;
        }
        return false;
    }

    let cmd_char = match &ev.key {
        Key::Command(ch) => Some(ch.to_ascii_lowercase()),
        Key::Text(s) if primary => s.chars().next().map(|c| c.to_ascii_lowercase()),
        _ => None,
    };

    if let Some(ch) = cmd_char {
        match (ch, ev.mods.shift) {
            ('k', false) => {
                if state.palette.open {
                    state.close_command_palette();
                } else {
                    state.open_command_palette(tx);
                }
                return true;
            }
            ('n', false) => {
                state.open_new_thread(tx);
                return true;
            }
            ('b', true) => {
                state.sidebar_open = !state.sidebar_open;
                return true;
            }
            ('r', true) => {
                state.toggle_workbench();
                return true;
            }
            ('j', false) => {
                state.toggle_terminal_drawer();
                return true;
            }
            (',', false) => {
                if state.nav == PrimaryNav::Settings {
                    state.nav = PrimaryNav::Home;
                } else {
                    state.open_settings(SettingsSection::Agents);
                }
                return true;
            }
            _ => {}
        }
    }

    false
}
