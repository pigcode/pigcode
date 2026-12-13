//! Right multi-tab workbench matching legacy Pigcode Electron (`ui-workbench/src/right-panel.tsx`,
//! `files-surface.tsx`, `terminal-surface.tsx`, `checkpoint-panel.tsx`) and RFC 04 Rune tokens.
//!
//! Features:
//! - Compact single-line tab strip (`h=28`, `min_w=72`, `max_w=168`, never stretches single tabs)
//!   with `+` add-surface button directly adjacent to the last tab + empty right spacer.
//! - GPU-native hover icon <-> `×` close swap in the leading 20×20 icon slot (zero trailing `×`
//!   clutter, zero active-tab hover darkening, middle-click close, double-click preview promotion).
//! - Clean top-left `SurfaceLauncher` empty state when all tabs are closed.
//! - Real workspace Files tab: unified breadcrumb toolbar (`[◧]` toggle + breadcrumbs + size +
//!   Markdown `预览 / 源码` switch + pop-out tab) + collapsible live directory tree with search +
//!   line-numbered monospace code viewer / Markdown preview reading real files from disk.
//! - Real interactive GPU PTY Terminal tabs (`TerminalViewState` + live OS PTY per tab, edge-to-edge).
//! - Live Diff tab (`rune_kit::diff::DiffView` Unified/Split + git refresh) & Checkpoints with
//!   two-step restore confirmation.

#[cfg(not(test))]
use std::process::Command;

use pigcode_browser_engine::TabControlState;
use rune::{
    Align, Anim, Color, Cursor, Drag, El, Icon, Phase, ScrollSpec, SurfaceFit, Transition, Tx, col,
    el, hairline, icon, row, text,
};

use crate::browser_pane::{BROWSER_VIEWPORT_PRESETS, BrowserViewportZoom, ResponsiveResizeAxis};
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{
    CheckpointItem, CheckpointPhase, DesktopState, FullViewSurface, HomeView,
    LocalPreviewProbeStatus, PrimaryNav, SettingsSection, WorkbenchDiffScope, WorkbenchTab,
    WorkbenchTabKind, normalize_checkpoint_label,
};
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::file_viewer;
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;
use crate::ui::transcript::{
    compact_model_label, display_agent_name, format_duration_compact_ms,
    strip_subagent_brand_prefix,
};

pub(super) const TAB_BAR_HEIGHT: f32 = 36.0;

/// Use the visible span for overlays without changing the preferred split width.
pub(super) fn effective_workbench_width(state: &DesktopState) -> f32 {
    let panel = state.current_workbench();
    let split_width = state.workbench_split_width();
    if panel.maximized || state.workbench_uses_overlay() {
        state.workbench_full_avail()
    } else if panel.rendered_width > 60.0 && (panel.rendered_width - split_width).abs() <= 24.0 {
        panel.rendered_width
    } else {
        split_width
    }
}

fn conversation_tab_selected(state: &DesktopState) -> bool {
    state.nav != PrimaryNav::Bots
        && state.workbench.maximized
        && state.workbench.full_view_chat.surface == FullViewSurface::Conversation
}

pub fn build_workbench(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let tab_bar = build_workbench_tab_bar(state, t);
    let dirty_guard = build_dirty_close_guard(state, t);
    let home_maximized = state.nav != PrimaryNav::Bots && state.workbench.maximized;
    let content = if conversation_tab_selected(state) {
        crate::ui::thread::build_home_main(state, t, layer)
    } else {
        let pane_body = build_active_tab_content(state, t, layer);
        if home_maximized {
            let floating_chat = crate::ui::thread::build_full_view_floating_chat(state, t, layer);
            el().key("wb-fullview-content-slot")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .min_h(0.0)
                .clip_rounded(0.0)
                .on_layout(|s: &mut DesktopState, rect| {
                    if rect[2] > 60.0 && rect[3] > 60.0 {
                        s.workbench.full_view_chat.slot_size = [rect[2], rect[3]];
                    }
                })
                .child(pane_body)
                .child(floating_chat)
        } else {
            pane_body
        }
    };

    let mut root = col()
        .key("right-workbench")
        .w_full()
        .h_full()
        .min_w(0.0)
        .clip_rounded(0.0)
        .fill(if state.workbench_uses_overlay() {
            // The compact pane covers a live conversation, including selectable text.
            t.elevated_bg.alpha(1.0)
        } else {
            t.pane_bg
        })
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 60.0 {
                s.current_workbench_mut().rendered_width = rect[2];
            }
        })
        .child(tab_bar)
        .child(hairline(t.hairline).w_full());
    if let Some(guard) = dirty_guard {
        root = root.child(guard).child(hairline(t.hairline).w_full());
    }
    root.child(content)
}

fn build_dirty_close_guard(state: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let tab_id = state
        .current_workbench()
        .files
        .pending_close_dirty_tab
        .as_deref()?;
    let dirty_path = state.dirty_path_for_workbench_tab(tab_id)?;
    let title = dirty_path
        .rsplit('/')
        .next()
        .unwrap_or(&dirty_path)
        .to_owned();
    Some(
        row()
            .key("wb-dirty-close-guard")
            .w_full()
            .px(12.0)
            .py(7.0)
            .gap(8.0)
            .center_y()
            .fill(t.field_bg)
            .transition(Transition::none())
            .instant_changes()
            .child(
                text(format!("「{title}」有未保存的修改"))
                    .help(dirty_path)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                el().key("wb-dirty-save-close")
                    .role("button")
                    .h(24.0)
                    .px(9.0)
                    .radius(12.0)
                    .center()
                    .fill(t.primary_bg)
                    .cursor(t.interactive_cursor())
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| s.confirm_save_and_close_dirty_tab())
                    .child(text("保存并关闭").font(t.ty_small).color(t.primary_fg)),
            )
            .child(
                el().key("wb-dirty-discard-close")
                    .role("button")
                    .h(24.0)
                    .px(9.0)
                    .radius(12.0)
                    .center()
                    .border(0.5, t.control_border)
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| s.confirm_discard_and_close_dirty_tab())
                    .child(text("放弃并关闭").font(t.ty_small).color(t.danger)),
            )
            .child(
                el().key("wb-dirty-cancel-close")
                    .role("button")
                    .h(24.0)
                    .px(8.0)
                    .radius(12.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        s.current_workbench_mut().files.pending_close_dirty_tab = None;
                    })
                    .child(text("取消").font(t.ty_small).color(t.text_secondary)),
            ),
    )
}

fn build_workbench_tab_bar(state: &DesktopState, t: &PigcodeTheme) -> El {
    let workbench = state.current_workbench();
    let active_id = workbench.active_tab_id.as_deref();
    let maximized = workbench.maximized;
    let home_maximized = state.nav != PrimaryNav::Bots && maximized;
    let conv_surface_active = conversation_tab_selected(state);

    let mut tab_list = row().key("workbench-tab-list").h_full().gap(2.0).center_y();

    // Side Pane Full View: pinned unclosable `[💬 对话]` first tab when maximized on Home.
    if home_maximized {
        let conv_title = state
            .active_thread()
            .map(|th| th.title.as_str())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or("对话");
        let is_running = state.is_active_thread_running();
        let mut conv_tab = row()
            .key("wb-tab-fullview-conversation")
            .role("tab")
            .label(format!("对话：{conv_title}"))
            .help("切换到完整对话视图")
            .h(26.0)
            .min_w(72.0)
            .max_w(180.0)
            .px(8.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if conv_surface_active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                s.open_full_view_conversation_tab();
            })
            .child(panel_tab_icon(
                &icons::MESSAGE_SQUARE,
                conv_surface_active,
                t,
            ))
            .child(
                text(conv_title)
                    .font(t.ty_caption)
                    .color(if conv_surface_active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            );
        if is_running {
            conv_tab = conv_tab.child(el().size(6.0, 6.0).radius(3.0).fill(t.primary_bg));
        }
        if !conv_surface_active {
            conv_tab = conv_tab.hover(t.hover).press(t.selected);
        }
        tab_list = tab_list.child(conv_tab);
    }

    for tab in &workbench.tabs {
        let active = !conv_surface_active && active_id == Some(tab.id.as_str());
        let dirty = tab.closable && state.dirty_path_for_workbench_tab(&tab.id).is_some();
        tab_list = tab_list.child(build_panel_tab_pill(tab, active, dirty, t));
    }

    // `workbench-tab-strip` shrinks on overflow and scrolls horizontally, but NEVER grows to
    // stretch a single tab or push the `+` button away from the last tab.
    let strip = row()
        .key("workbench-tab-strip")
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y()
        .scroll_x()
        .scroll_edge_fade(12.0)
        .on_layout_tx(|s: &mut DesktopState, rect, tx| {
            if rect[2] > 0.0 && s.show_workbench() {
                reveal_workbench_tab(s, tx);
            }
        })
        .child(tab_list);

    // Direct zero-click `+` launcher opening a monochrome `"新标签页"` tab immediately.
    let add_btn = el()
        .key("workbench-add-tab-btn")
        .role("button")
        .label("新标签页")
        .help("新标签页")
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            s.current_workbench_mut().open_new_tab();
            s.current_workbench_mut().full_view_chat.surface = FullViewSurface::SidePane;
            s.current_workbench_mut().files.ensure_search_index();
        })
        .child(icon(&icons::PLUS, 13.5).color(t.text_secondary));

    let shortcut_hint = if cfg!(target_os = "macos") {
        "⇧⌘F"
    } else {
        "Ctrl+Shift+F"
    };
    let max_btn = if maximized {
        row()
            .key("workbench-maximize-btn")
            .role("button")
            .label("退出全视图")
            .help(format!("退出全视图 ({shortcut_hint})"))
            .h(26.0)
            .px(9.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.toggle_workbench_maximize();
            })
            .child(icon(&icons::FULL_VIEW_EXIT, 13.5).color(t.text_primary))
            .child(text("退出全视图").font(t.ty_small).color(t.text_primary))
    } else {
        el().key("workbench-maximize-btn")
            .role("button")
            .label("进入全视图")
            .help(format!("进入全视图 ({shortcut_hint})"))
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .cursor(t.interactive_cursor())
            .transition(Transition::none())
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(Color::TRANSPARENT)
            .on_press(|s: &mut DesktopState| {
                s.toggle_workbench_maximize();
            })
            .child(icon(&icons::FULL_VIEW_ENTER, 13.5).color(t.text_secondary))
    };

    let mut trailing_controls = row()
        .key("workbench-layout-controls")
        .gap(2.0)
        .center_y()
        .child(max_btn);

    if !maximized {
        let right_toggle_btn = el()
            .key("workbench-right-toggle")
            .role("button")
            .label("收起右侧工作台")
            .help("收起右侧工作台")
            .size(26.0, 26.0)
            .radius(6.0)
            .center()
            .cursor(t.interactive_cursor())
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(t.selected)
            .on_press(|s: &mut DesktopState| {
                s.toggle_workbench();
            })
            .child(icon(&icons::PANEL_RIGHT, 14.5).color(t.text_primary));
        trailing_controls = trailing_controls.child(right_toggle_btn);
    }

    row()
        .key("workbench-top-bar")
        .w_full()
        .h(TAB_BAR_HEIGHT)
        .px(8.0)
        .gap(2.0)
        .center_y()
        .child(strip)
        .children(
            (state.nav != PrimaryNav::Bots || state.bots.selected_channel.is_none())
                .then_some(add_btn),
        )
        .child(el().grow(1.0))
        .child(trailing_controls)
}

fn reveal_workbench_tab(state: &DesktopState, tx: &mut Tx) {
    if conversation_tab_selected(state) {
        tx.scroll_into_view_in("workbench-tab-strip", "wb-tab-fullview-conversation");
    } else if let Some(active) = &state.current_workbench().active_tab_id {
        tx.scroll_into_view_in("workbench-tab-strip", format!("wb-tab-{active}"));
    }
}

fn panel_tab_icon(glyph: &'static Icon, active: bool, t: &PigcodeTheme) -> El {
    if !active {
        return icon(glyph, 13.0).color(t.text_secondary);
    }
    // Remount only the selected icon, so a tab switch reveals it once without
    // fighting a user's subsequent horizontal scroll.
    icon(glyph, 13.0)
        .color(t.text_primary)
        .key("wb-selected-icon")
        .on_mount(|s: &mut DesktopState, tx| reveal_workbench_tab(s, tx))
}

fn build_panel_tab_pill(tab: &WorkbenchTab, active: bool, dirty: bool, t: &PigcodeTheme) -> El {
    let select_id = tab.id.clone();
    let pin_id = tab.id.clone();
    let mid_id = tab.id.clone();
    let close_id = tab.id.clone();

    let leading_icon = panel_tab_icon(tab_icon(&tab.kind), active, t);
    let display_title = tab.title.clone();
    let max_tab_w = 168.0;

    // Unified tab style matching the bottom terminal drawer:
    // leading icon stays fixed on the left; trailing `×` close sits on the right (always visible
    // on active tab, smoothly revealed on hover for inactive tabs; zero active hover darkening).
    let mut pill = row()
        .key(format!("wb-tab-{}", tab.id))
        .role("tab")
        .checked(active)
        .h(26.0)
        .min_w(64.0)
        .max_w(max_tab_w)
        .pl(8.0)
        .pr(if tab.closable { 4.0 } else { 8.0 })
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .hover_group_pointer()
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .hover_motion_within(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.instant();
            s.current_workbench_mut().select_tab(&select_id);
        })
        .on_double_press(move |s: &mut DesktopState| {
            s.current_workbench_mut().promote_preview(&pin_id);
        })
        .on_middle_press(move |s: &mut DesktopState, _tx: &mut Tx| {
            if s.nav != PrimaryNav::Bots {
                s.request_close_workbench_tab(&mid_id);
            }
        })
        .child(leading_icon)
        .child(
            text(display_title)
                .font(t.ty_ui)
                .color(if active {
                    t.text_primary
                } else if tab.preview {
                    t.text_muted
                } else {
                    t.text_secondary
                })
                .truncate()
                .shrink()
                .min_w(0.0),
        );

    if dirty {
        pill = pill.child(
            el().key(format!("wb-tab-dirty-{}", tab.id))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.text_primary)
                .a11y_hidden(),
        );
    }

    if let Some(badge) = &tab.badge {
        pill = pill.child(text(badge.clone()).font(t.ty_small).color(t.text_muted));
    }

    if tab.closable {
        let mut close_btn = el()
            .key(format!("wb-tab-close-{}", tab.id))
            .role("button")
            .label(format!("关闭 {}", tab.title))
            .cursor(t.interactive_cursor())
            .size(16.0, 16.0)
            .radius(4.0)
            .center()
            .hover(t.hover)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| s.request_close_workbench_tab(&close_id))
            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted));
        if !active {
            close_btn = close_btn.group_opacity(0.0, 1.0);
        }
        pill = pill.child(close_btn);
    }

    if !active {
        pill = pill.hover(t.hover).press(t.selected);
    }

    pill
}

fn tab_icon(kind: &WorkbenchTabKind) -> &'static Icon {
    match kind {
        WorkbenchTabKind::NewTab => &icons::PLUS,
        WorkbenchTabKind::Files => &icons::FOLDER,
        WorkbenchTabKind::Diff => &icons::DIFF_PM,
        WorkbenchTabKind::FilePreview(_) => &icons::FILE,
        WorkbenchTabKind::Terminal(_) => &icons::TERMINAL,
        WorkbenchTabKind::Browser => &icons::GLOBE,
        WorkbenchTabKind::Checkpoints => &icons::CLOCK,
        WorkbenchTabKind::BotTopics => &icons::MESSAGE_SQUARE,
        WorkbenchTabKind::BotSettings => &icons::SETTINGS,
    }
}

fn build_active_tab_content(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    if state.nav == PrimaryNav::Bots && state.bots.selected_channel.is_some() {
        return crate::ui::bots::channels::build_bot_channel_drawer(state, t);
    }
    let Some(active) = state.current_workbench().active_tab() else {
        return build_new_tab_home(state, t);
    };

    match &active.kind {
        WorkbenchTabKind::NewTab => build_new_tab_home(state, t),
        WorkbenchTabKind::Files if state.nav == PrimaryNav::Bots => {
            crate::ui::bots::workspace::build_files(state, t, layer)
        }
        WorkbenchTabKind::Files | WorkbenchTabKind::FilePreview(_)
            if state.remote_workspace_active() =>
        {
            remote_files_placeholder(state, t)
        }
        WorkbenchTabKind::Files => file_viewer::build_files_tab_body(state, t, layer),
        WorkbenchTabKind::Diff => build_diff_tab_body(state, t, layer),
        WorkbenchTabKind::FilePreview(path) => {
            file_viewer::build_standalone_file_tab_body(path, state, t)
        }
        WorkbenchTabKind::Terminal(seq) => build_terminal_tab_body(*seq, state, t),
        WorkbenchTabKind::Browser => build_browser_tab_body(state, t, layer),
        WorkbenchTabKind::Checkpoints => build_checkpoints_tab_body(state, t),
        WorkbenchTabKind::BotTopics => crate::ui::bots::workspace::build_topics(state, t),
        WorkbenchTabKind::BotSettings => {
            crate::ui::bots::workspace::build_settings(state, t, layer)
        }
    }
}

/// This protocol currently offers project PTYs and checkpoint diffs, but
/// does not expose a remote filesystem browser for regular conversations.
fn remote_files_placeholder(state: &DesktopState, t: &PigcodeTheme) -> El {
    let host = state.host_meta(&state.selected_host_id);
    let online = host.is_some_and(|h| h.online);
    let name = host.map_or("远程主机", |h| h.name.as_str());
    let title = format!("{} · {}", name, state.selected_project_name);
    let mut body = col()
        .w_full()
        .max_w(328.0)
        .gap(8.0)
        .items_center()
        .child(
            el().size(42.0, 42.0)
                .radius(12.0)
                .center()
                .fill(t.field_bg)
                .child(icon(&icons::HOST_NODE, 21.0).color(t.text_secondary)),
        )
        .child(
            text(title.clone())
                .font(t.ty_ui_medium)
                .color(t.text_primary)
                .max_w(240.0)
                .truncate()
                .help(title),
        )
        .child(
            text(if online {
                "此主机暂不支持文件树预览，可在远程终端查看项目文件。"
            } else {
                "主机已离线。重新连接后可使用远程终端。"
            })
            .font(t.ty_caption)
            .color(t.text_secondary)
            .wrap(),
        )
        .child(el().h(4.0));
    if online {
        body = body.child(launch_row(
            "remote-files-terminal",
            &icons::TERMINAL,
            "打开远程终端",
            None,
            t,
            |s| {
                s.open_new_workbench_terminal();
            },
        ));
        if matches!(state.home_view, HomeView::Thread(_)) {
            body = body.child(launch_row(
                "remote-files-diff",
                &icons::DIFF_PM,
                "查看会话改动",
                None,
                t,
                |s| s.open_diff_for_turn_or_session(None),
            ));
        }
    } else {
        body = body.child(launch_row(
            "remote-files-reconnect",
            &icons::REFRESH,
            "重新连接",
            None,
            t,
            |s| s.reconnect_remote_host(&s.selected_host_id.clone()),
        ));
    }
    el().key("wb-remote-files")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .px(24.0)
        .py(18.0)
        .center()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(body)
}

pub(crate) fn looks_like_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    if s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("localhost:")
        || s.starts_with("127.0.0.1:")
        || s.starts_with("www.")
        || s == "localhost"
    {
        return true;
    }
    // Match bare domains like `baidu.com`, `github.com/pigcode`, `docs.rs` while excluding
    // common workspace code filenames (`main.rs`, `Cargo.toml`, `README.md`, `index.ts`).
    let host_part = s.split('/').next().unwrap_or("");
    let host_no_port = host_part.split(':').next().unwrap_or("");
    if let Some((left, tld)) = host_no_port.rsplit_once('.')
        && !left.is_empty()
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
    {
        let tld_lower = tld.to_ascii_lowercase();
        let is_code_ext = matches!(
            tld_lower.as_str(),
            "rs" | "ts"
                | "tsx"
                | "js"
                | "jsx"
                | "py"
                | "go"
                | "md"
                | "toml"
                | "json"
                | "yaml"
                | "yml"
                | "css"
                | "scss"
                | "html"
                | "sh"
                | "dart"
                | "swift"
                | "kt"
                | "java"
                | "c"
                | "h"
                | "cpp"
                | "txt"
                | "lock"
                | "sql"
                | "xml"
        );
        return !is_code_ext;
    }
    false
}

pub(crate) fn normalize_browser_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "https://www.baidu.com".to_owned();
    }
    if s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("file://")
        || s == "about:blank"
    {
        return s.to_owned();
    }
    let lower = s.to_ascii_lowercase();
    if lower == "localhost"
        || lower.starts_with("localhost:")
        || lower.starts_with("localhost/")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
        || lower.starts_with("192.168.")
        || lower.starts_with("10.")
    {
        format!("http://{s}")
    } else {
        format!("https://{s}")
    }
}

fn matching_workspace_files(state: &DesktopState, query: &str, limit: usize) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for path in &state.current_workbench().files.all_files_index {
        if path.to_ascii_lowercase().contains(&q) {
            out.push(path.clone());
            if out.len() >= limit {
                break;
            }
        }
    }
    if out.is_empty() {
        for (entry, _) in state.current_workbench().files.visible_tree_rows() {
            if !entry.is_dir && entry.rel_path.to_ascii_lowercase().contains(&q) {
                out.push(entry.rel_path);
                if out.len() >= limit {
                    break;
                }
            }
        }
    }
    out
}

fn submit_new_tab_query(s: &mut DesktopState) {
    let query = s.current_workbench().new_tab_query.text.trim().to_owned();
    if query.is_empty() {
        return;
    }
    if looks_like_url(&query) {
        let url = normalize_browser_url(&query);
        s.open_workbench_browser(Some(&url));
        return;
    }
    s.current_workbench_mut().files.ensure_search_index();
    if let Some(first) = matching_workspace_files(s, &query, 1).into_iter().next() {
        s.current_workbench_mut().open_file_preview(&first, true);
    }
}

/// Pigcode monochrome graphite `"新标签页"` home launcher:
/// Shared scoped workspace search and tool list for conversations and assistants.
fn build_new_tab_home(state: &DesktopState, t: &PigcodeTheme) -> El {
    let assistant = state.nav == PrimaryNav::Bots;
    let remote = state.remote_workspace_active();
    let panel = state.current_workbench();
    let query = panel.new_tab_query.text.trim();
    let is_url = looks_like_url(query);
    let matches = if query.is_empty() || is_url {
        Vec::new()
    } else {
        matching_workspace_files(state, query, 6)
    };

    let search_bar = row()
        .key("wb-new-tab-search-wrap")
        .w_full()
        .h(36.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .child(icon(&icons::SEARCH, 14.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&panel.new_tab_query)
                    .plain()
                    .label(if remote {
                        "输入网址"
                    } else {
                        "搜索文件或输入 URL"
                    })
                    .placeholder(if remote {
                        "输入网址"
                    } else {
                        "搜索文件或输入网址"
                    })
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.current_workbench_mut().new_tab_query)
                    .on_change(|s: &mut DesktopState, _tx| {
                        s.current_workbench_mut().files.ensure_search_index();
                    })
                    .on_submit(|s: &mut DesktopState, _tx| {
                        submit_new_tab_query(s);
                    })
                    .build(&t.kit)
                    .key("wb_new_tab_query_input"),
            ),
        );

    let mut inner = col().w_full().max_w(396.0).gap(14.0).child(search_bar);

    if is_url {
        let target_url = normalize_browser_url(query);
        let url_for_click = target_url.clone();
        inner = inner.child(
            row()
                .key("wb-new-tab-open-url")
                .role("button")
                .w_full()
                .h(34.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .border(0.5, t.hairline)
                .fill(t.content_bg)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.open_workbench_browser(Some(&url_for_click));
                })
                .child(icon(&icons::GLOBE, 14.0).color(t.text_secondary))
                .child(
                    text(format!("在浏览器中打开 {target_url}"))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    } else if !matches.is_empty() {
        let mut results = col()
            .key("wb-new-tab-results")
            .w_full()
            .radius(10.0)
            .border(0.5, t.hairline)
            .fill(t.content_bg)
            .clip_rounded(10.0);
        for (idx, path) in matches.into_iter().enumerate() {
            if idx > 0 {
                results = results.child(hairline(t.hairline).w_full());
            }
            let file_name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            let dir = path.rsplit_once('/').map(|(d, _)| d.to_owned());
            let open_path = path.clone();
            let mut r = row()
                .key(format!("wb-new-tab-match-{idx}"))
                .role("button")
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.current_workbench_mut()
                        .open_file_preview(&open_path, true);
                })
                .child(icon(&icons::FILE, 13.0).color(t.text_muted))
                .child(
                    text(file_name)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate(),
                );
            if let Some(parent) = dir {
                r = r.child(
                    text(parent)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                );
            }
            results = results.child(r);
        }
        inner = inner.child(results);
    }

    use super::theme::hex_rgb;
    let shortcuts = row().w_full().gap(8.0).children([
        launch_shortcut(
            if assistant {
                "bot-wb-launch-files"
            } else {
                "wb-launch-files"
            },
            icon(&icons::LAUNCH_FILES, 31.0).color(if t.dark {
                hex_rgb(108, 183, 255)
            } else {
                hex_rgb(60, 147, 235)
            }),
            "文件",
            t,
            |s| {
                if s.nav == PrimaryNav::Bots {
                    s.open_bot_workbench_tool(WorkbenchTabKind::Files);
                } else {
                    s.workbench.open_or_replace_new_tab(WorkbenchTab {
                        id: "tab:files".into(),
                        kind: WorkbenchTabKind::Files,
                        title: "文件".into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                }
            },
        ),
        launch_shortcut(
            if assistant {
                "bot-wb-launch-browser"
            } else {
                "wb-launch-browser"
            },
            icon(&icons::LAUNCH_BROWSER, 31.0).color(browser_ink(t)),
            "浏览器",
            t,
            |s| s.open_workbench_browser(None),
        ),
        launch_shortcut(
            if assistant {
                "bot-wb-launch-terminal"
            } else {
                "wb-launch-terminal"
            },
            el().size(31.0, 31.0).center().child(
                el().size(28.0, 23.0)
                    .radius(5.0)
                    .center()
                    .fill(if t.dark {
                        hex_rgb(90, 94, 118)
                    } else {
                        hex_rgb(58, 60, 78)
                    })
                    .child(icon(&icons::TERMINAL, 21.0).color(hex_rgb(255, 255, 255))),
            ),
            if remote { "远程终端" } else { "终端" },
            t,
            |s| {
                s.open_new_workbench_terminal();
            },
        ),
    ]);
    let mut tools = col().w_full().gap(2.0);
    if assistant {
        tools = tools.child(launch_row(
            "bot-wb-launch-topics",
            &icons::MESSAGE_SQUARE,
            "话题",
            None,
            t,
            |s| s.open_bot_workbench_tool(WorkbenchTabKind::BotTopics),
        ));
        tools = tools.child(launch_row(
            "bot-wb-launch-settings",
            &icons::SETTINGS,
            "助手设置",
            None,
            t,
            |s| s.open_bot_drawer_page(crate::state::BotDrawerPage::Root),
        ));
    } else {
        let diff_badge = (panel.diff_file_count > 0).then(|| panel.diff_file_count.to_string());
        tools = tools.child(launch_row(
            "wb-launch-diff",
            &icons::DIFF_PM,
            "改动",
            diff_badge.as_deref(),
            t,
            |s| s.open_diff_for_turn_or_session(None),
        ));
        tools = tools.child(launch_row(
            "wb-launch-checkpoints",
            &icons::CLOCK,
            "检查点",
            None,
            t,
            |s| {
                s.workbench.open_or_replace_new_tab(WorkbenchTab {
                    id: "tab:checkpoints".into(),
                    kind: WorkbenchTabKind::Checkpoints,
                    title: "检查点".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            },
        ));
    }
    inner = inner.child(shortcuts).child(tools);
    if let Some(last) = panel.recently_closed.last() {
        inner = inner.child(
            col()
                .w_full()
                .gap(6.0)
                .child(hairline(t.hairline).w_full())
                .child(launch_row(
                    "wb-launch-reopen",
                    &icons::REFRESH,
                    &format!("重新打开「{}」", last.title),
                    None,
                    t,
                    |s| s.reopen_last_closed_workbench_tab(),
                )),
        );
    }

    col()
        .key(if assistant {
            "bot-workbench-launcher"
        } else {
            "wb-new-tab-home"
        })
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .items_center()
        .px(16.0)
        .py(20.0)
        .child(inner)
}

fn browser_ink(t: &PigcodeTheme) -> Color {
    use super::theme::hex_rgb;
    if t.dark {
        hex_rgb(77, 207, 194)
    } else {
        hex_rgb(18, 139, 138)
    }
}

fn launch_shortcut(
    key: &'static str,
    glyph: El,
    title: &'static str,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    col()
        .key(key)
        .role("button")
        .label(title)
        .w(0.0)
        .grow(1.0)
        .min_w(0.0)
        .h(82.0)
        .gap(7.0)
        .center()
        .radius(12.0)
        .fill(t.settings_card_bg)
        .border(0.5, t.hairline)
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(on_press)
        .child(glyph)
        .child(text(title).font(t.ty_caption).color(t.text_primary))
}

fn launch_row(
    key: &'static str,
    glyph: &'static Icon,
    title: &str,
    badge: Option<&str>,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    row()
        .key(key)
        .role("button")
        .label(title.to_owned())
        .w_full()
        .min_w(0.0)
        .h(36.0)
        .px(10.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .hover_group_pointer()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(on_press)
        .child(icon(glyph, 16.0).color(t.text_secondary))
        .child(
            text(title.to_owned())
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .children(badge.map(|n| text(n.to_owned()).font(t.ty_caption).color(t.text_muted)))
        .child(
            icon(&icons::CHEVRON_RIGHT, 12.0)
                .color(t.text_muted)
                .group_opacity(0.45, 1.0),
        )
}

fn build_diff_tab_body(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let workbench = state.current_workbench();
    let is_split = workbench.diff_state.mode() == DiffMode::Split;
    let is_wrapped = workbench.diff_state.wrap();
    let file_count = workbench.diff_file_count;
    let scope = workbench.diff_scope;
    let has_checkpoints = !workbench.checkpoints.is_empty();
    let base_cp_id = workbench.diff_base_checkpoint_id.as_deref();

    let scope_btn = |key: &'static str, label: &'static str, target: WorkbenchDiffScope| {
        let active = scope == target && base_cp_id.is_none();
        let mut btn = el()
            .key(key)
            .role("button")
            .h(20.0)
            .px(7.0)
            .radius(5.0)
            .center()
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| s.set_workbench_diff_scope(target))
            .child(text(label).font(t.ty_small).color(if active {
                t.text_primary
            } else {
                t.text_secondary
            }));
        if !active {
            btn = btn.hover(t.hover).press(t.selected);
        }
        btn
    };

    let scope_toggle = row()
        .key("wb-diff-scope-toggle")
        .padding(1.5)
        .gap(1.0)
        .center_y()
        .radius(6.5)
        .fill(t.field_bg)
        .border(0.5, t.hairline)
        .child(scope_btn(
            "wb-diff-scope-session",
            "当前会话",
            WorkbenchDiffScope::Session,
        ))
        .child(scope_btn(
            "wb-diff-scope-workspace",
            "工作区",
            WorkbenchDiffScope::Workspace,
        ));

    let mut scope_bar = row().gap(6.0).center_y().child(scope_toggle);

    if has_checkpoints {
        let picker_open = workbench.diff_base_picker_open;
        let active_label = if let Some(cp_id) = base_cp_id {
            workbench
                .checkpoints
                .iter()
                .find(|c| c.id == cp_id)
                .map(|c| {
                    let lbl = normalize_checkpoint_label(c.phase, c.label.as_deref())
                        .unwrap_or_else(|| c.phase.label().to_owned());
                    format!("基线：{lbl}")
                })
                .unwrap_or_else(|| "基线：检查点".into())
        } else if scope == WorkbenchDiffScope::Workspace {
            "工作区 (HEAD)".into()
        } else {
            "默认基线".into()
        };
        let mut picker_btn = row()
            .key("wb-diff-base-picker")
            .role("button")
            .label("选择 Diff 对比基线")
            .help("选择 Diff 对比基线")
            .h(22.0)
            .max_w(160.0)
            .px(7.0)
            .gap(4.0)
            .center_y()
            .radius(5.0)
            .border(0.5, t.control_border)
            .fill(if picker_open || base_cp_id.is_some() {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut DesktopState| {
                let workbench = s.current_workbench_mut();
                workbench.diff_base_picker_open = !workbench.diff_base_picker_open;
            })
            .child(
                text(active_label)
                    .font(t.ty_small)
                    .color(t.text_primary)
                    .truncate()
                    .shrink()
                    .min_w(0.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !picker_open && base_cp_id.is_none() {
            picker_btn = picker_btn.hover(t.hover);
        }
        scope_bar = scope_bar.child(picker_btn.shrink().min_w(0.0));

        if picker_open {
            mount_diff_baseline_popover(state, t, layer);
        }
    }

    let mut wrap_btn = el()
        .key("wb-diff-wrap-toggle")
        .role("button")
        .label(if is_wrapped {
            "取消 Diff 自动换行"
        } else {
            "开启 Diff 自动换行"
        })
        .help(if is_wrapped {
            "取消自动换行"
        } else {
            "自动换行"
        })
        .size(22.0, 22.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if is_wrapped {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            let diff = &mut s.current_workbench_mut().diff_state;
            diff.set_wrap(!diff.wrap());
        })
        .child(icon(&icons::WRAP_TEXT, 12.0).color(if is_wrapped {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !is_wrapped {
        wrap_btn = wrap_btn.hover(t.hover);
    }

    let action_bar = row()
        .min_w(0.0)
        .shrink()
        .gap(6.0)
        .center_y()
        .child(
            text(format!("{file_count} 文件"))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(format!("+{}", workbench.diff_added))
                .font(t.ty_caption)
                .color(t.success),
        )
        .child(
            text(format!("-{}", workbench.diff_removed))
                .font(t.ty_caption)
                .color(t.danger),
        )
        .child(
            el().key("wb-diff-prev-hunk")
                .role("button")
                .label("上一处改动")
                .help("上一处改动")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    let _ = s.current_workbench_mut().diff_state.next_hunk(false, tx);
                })
                .child(icon(&icons::ARROW_UP, 11.5).color(t.text_muted)),
        )
        .child(
            el().key("wb-diff-next-hunk")
                .role("button")
                .label("下一处改动")
                .help("下一处改动")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    let _ = s.current_workbench_mut().diff_state.next_hunk(true, tx);
                })
                .child(icon(&icons::ARROW_DOWN, 11.5).color(t.text_muted)),
        )
        .child(wrap_btn)
        .child(
            el().key("wb-diff-refresh")
                .role("button")
                .label("刷新改动")
                .help("刷新改动")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| s.refresh_active_diff())
                .child(icon(&icons::REFRESH, 12.0).color(t.text_muted)),
        )
        .child(
            el().key("wb-diff-mode-toggle")
                .role("button")
                .h(22.0)
                .px(8.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .border(0.5, t.control_border)
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    let diff = &mut s.current_workbench_mut().diff_state;
                    let next = if diff.mode() == DiffMode::Unified {
                        DiffMode::Split
                    } else {
                        DiffMode::Unified
                    };
                    diff.set_mode(next);
                })
                .child(
                    text(if is_split { "分栏" } else { "统一" })
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );

    let single_row_width = if has_checkpoints { 530.0 } else { 380.0 };
    let summary_bar = if effective_workbench_width(state) < single_row_width {
        col()
            .w_full()
            .px(10.0)
            .py(3.0)
            .gap(2.0)
            .child(scope_bar.w_full().h(26.0))
            .child(action_bar.w_full().h(26.0))
    } else {
        row()
            .w_full()
            .h(34.0)
            .px(10.0)
            .gap(6.0)
            .center_y()
            .child(scope_bar)
            .child(action_bar.grow(1.0))
    }
    .key("wb-diff-summary")
    .instant_changes();

    let bot_status = state
        .bot_workbench
        .as_ref()
        .filter(|_| state.nav == PrimaryNav::Bots)
        .and_then(|workbench| {
            if workbench.diff_request_id.is_some() {
                Some(("正在加载 Worktree 改动…", None))
            } else {
                workbench
                    .diff_error
                    .as_deref()
                    .map(|error| ("无法加载 Worktree 改动", Some(error)))
            }
        });
    let body = if file_count == 0
        && workbench.workspace_git_request.is_some()
        && workbench.diff_base_checkpoint_id.is_none()
        && !matches!(state.home_view, HomeView::Thread(_))
    {
        el().w_full().grow(1.0).center().child(
            text("正在读取工作区改动…")
                .font(t.ty_caption)
                .color(t.text_muted),
        )
    } else if file_count == 0
        && let Some(message) = &workbench.diff_notice
    {
        el().w_full().grow(1.0).px(20.0).center().child(
            text(message.clone())
                .font(t.ty_caption)
                .color(t.warning)
                .wrap(),
        )
    } else if let Some((title, detail)) = bot_status {
        col()
            .w_full()
            .grow(1.0)
            .center()
            .px(20.0)
            .gap(6.0)
            .child(text(title).font(t.ty_ui).color(t.text_secondary))
            .children(detail.map(|message| {
                text(message.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap()
            }))
    } else if file_count == 0 && workbench.diff_is_live_git {
        let empty_title = if scope == WorkbenchDiffScope::Session {
            "当前会话暂无文件改动"
        } else {
            "工作区暂无未提交改动"
        };
        let empty_hint = if scope == WorkbenchDiffScope::Session {
            "Agent 在当前会话编辑文件后将在此显示增量 Diff，也可切换查看整个工作区"
        } else {
            "编辑文件或让 Agent 改动代码后将在此实时显示 Diff"
        };
        col()
            .w_full()
            .grow(1.0)
            .center()
            .px(20.0)
            .gap(6.0)
            .child(icon(&icons::CHECK, 20.0).color(t.text_muted))
            .child(text(empty_title).font(t.ty_ui).color(t.text_secondary))
            .child(
                text(empty_hint)
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            )
    } else {
        let mut diff_kit = t.kit.clone();
        if state.appearance.diff_marker_style == crate::ui::theme::DiffMarkerStyle::PlusMinus {
            // Muted neutral row tint in `+/-` mode so changes rely primarily on structural markers.
            diff_kit.c.success.icon = t.text_secondary;
            diff_kit.c.danger.icon = t.text_muted;
        }
        let diff_view = DiffView::<DesktopState>::new(
            |s| &s.current_workbench().diff_state,
            |s| &mut s.current_workbench_mut().diff_state,
        )
        .key("wb-diff-view")
        .code_font(t.ty_cv_mono)
        .syntax_theme(t.syntax_theme())
        .build(state, &diff_kit);
        el().w_full().grow(1.0).shrink().min_h(0.0).child(diff_view)
    };

    col()
        .key("wb-diff-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(summary_bar)
        .child(hairline(t.hairline).w_full())
        .children(
            workbench
                .diff_notice
                .as_ref()
                .filter(|_| file_count > 0)
                .map(|message| {
                    el().w_full().px(12.0).py(6.0).child(
                        text(message.clone())
                            .font(t.ty_caption)
                            .color(t.warning)
                            .wrap(),
                    )
                }),
        )
        .child(body)
}

fn mount_diff_baseline_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let workbench = state.current_workbench();
    let base_cp_id = workbench.diff_base_checkpoint_id.as_deref();
    let scope = workbench.diff_scope;

    let option_row = |key: String, title: String, subtitle: Option<String>, selected: bool| {
        let mut r = row()
            .key(key)
            .role("menuitem")
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if selected {
                t.surface_active
            } else {
                Color::TRANSPARENT
            });
        if !selected {
            r = r.hover(t.hover);
        }
        let mut col_text = col().grow(1.0).shrink().min_w(0.0).gap(1.0).child(
            text(title)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate(),
        );
        if let Some(sub) = subtitle {
            col_text = col_text.child(text(sub).font(t.ty_small).color(t.text_muted).truncate());
        }
        r = r.child(col_text);
        if selected {
            r = r.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
        }
        r
    };

    let mut list = col()
        .w_full()
        .max_h(260.0)
        .gap(2.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            option_row(
                "wb-diff-base-opt-session".into(),
                "默认（当前会话）".into(),
                Some("对比当前会话基线到最新改动".into()),
                base_cp_id.is_none() && scope == WorkbenchDiffScope::Session,
            )
            .on_press(|s: &mut DesktopState| {
                s.select_diff_baseline_checkpoint(None, WorkbenchDiffScope::Session);
            }),
        )
        .child(
            option_row(
                "wb-diff-base-opt-workspace".into(),
                "工作区 (HEAD)".into(),
                Some("对比 Git HEAD 与当前工作树".into()),
                base_cp_id.is_none() && scope == WorkbenchDiffScope::Workspace,
            )
            .on_press(|s: &mut DesktopState| {
                s.select_diff_baseline_checkpoint(None, WorkbenchDiffScope::Workspace);
            }),
        );

    if !workbench.checkpoints.is_empty() {
        list = list.child(el().py(3.0).child(hairline(t.hairline).w_full()));
        for cp in &workbench.checkpoints {
            let cp_id = cp.id.clone();
            let display = normalize_checkpoint_label(cp.phase, cp.label.as_deref())
                .unwrap_or_else(|| cp.phase.label().to_owned());
            let title = format!("[{}] {}", cp.phase.label(), display);
            let selected = base_cp_id == Some(cp.id.as_str());
            list = list.child(
                option_row(
                    format!("wb-diff-base-opt-{}", cp.id),
                    title,
                    Some(cp.created_at.clone()),
                    selected,
                )
                .on_press(move |s: &mut DesktopState| {
                    s.select_diff_baseline_checkpoint(
                        Some(cp_id.clone()),
                        WorkbenchDiffScope::Session,
                    );
                }),
            );
        }
    }

    let card = col()
        .key("wb-diff-base-popover")
        .w(272.0)
        .padding(6.0)
        .radius(10.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border)
        .box_shadow(t.overlay_shadow_key)
        .child(list);

    layer.push(scrim("wb-diff-base-scrim", |s: &mut DesktopState| {
        s.current_workbench_mut().diff_base_picker_open = false;
    }));
    layer.push(popover::anchored(
        &t.kit,
        card,
        "wb-diff-base-picker",
        Placement::BottomStart,
        6.0,
    ));
}

// ============================================================================
// Real Interactive Terminal Tab (edge-to-edge GPU PTY)
// ============================================================================

fn build_terminal_tab_body(seq: usize, state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(term_state) = state.current_workbench().terminals.get(&seq) else {
        return col()
            .key(format!("wb-terminal-tab-empty-{seq}"))
            .w_full()
            .grow(1.0)
            .center()
            .gap(8.0)
            .child(icon(&icons::TERMINAL, 20.0).color(t.text_muted))
            .child(
                text("终端会话已关闭")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    };

    let surface = build_terminal_surface_with_keys::<DesktopState, _, _>(
        &t.kit,
        term_state,
        TerminalSurfaceKeys::workbench(seq),
        Some(t.content_bg),
        move |s| s.current_workbench_mut().terminals.get_mut(&seq),
        move |s, tx| s.focus_workbench_terminal(seq, tx),
    );

    col()
        .key(format!("wb-terminal-tab-{seq}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.pane_bg)
        .child(surface)
}

// ============================================================================
// Browser & Checkpoints Tabs
// ============================================================================

fn browser_start_page(
    state: &DesktopState,
    t: &PigcodeTheme,
    display_url: &str,
    probe: &LocalPreviewProbeStatus,
) -> El {
    let panel = state.current_workbench();
    let bp = &panel.browser_pane;
    let offline = matches!(probe, LocalPreviewProbeStatus::Offline { .. });
    let status = if bp.is_loading {
        Some(format!("正在加载 {}…", bp.url))
    } else {
        match probe {
            LocalPreviewProbeStatus::Online {
                status_code,
                latency_ms,
                title,
            } => Some(format!(
                "{} · {} · {latency_ms} ms",
                title.as_deref().unwrap_or("服务已就绪"),
                status_code.map_or_else(|| "TCP".into(), |code| format!("HTTP {code}"))
            )),
            LocalPreviewProbeStatus::Checking => Some("正在检测页面状态…".to_owned()),
            LocalPreviewProbeStatus::Offline { reason } => Some(reason.clone()),
            LocalPreviewProbeStatus::Idle
                if !(bp.cef_dynamic_lib_present && bp.cef_runtime_linked) =>
            {
                Some("未检测到内置浏览器运行时，请安装完整发布包".to_owned())
            }
            LocalPreviewProbeStatus::Idle => None,
        }
    };
    let mut content = col()
        .key("wb-browser-status-card")
        .w_full()
        .max_w(304.0)
        .items_center()
        .gap(10.0)
        .child(icon(&icons::BROWSER_COMPASS, 62.0).color(browser_ink(t)))
        .child(
            text(if offline {
                "暂时无法连接"
            } else {
                "打开网页"
            })
            .font(t.ty_heading)
            .color(t.text_primary),
        );
    if let Some(message) = status {
        content = content.child(
            text(message)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .wrap(),
        );
    }
    let launch_url = display_url.to_owned();
    let active_input = !panel.browser_url_edit.text.trim().is_empty();
    content = content.child(
        row()
            .key("wb-browser-launch-osr")
            .role("button")
            .label(format!("打开 {display_url}"))
            .help(display_url.to_owned())
            .max_w(260.0)
            .h(30.0)
            .px(11.0)
            .gap(6.0)
            .center_y()
            .radius(9.0)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                let panel = s.current_workbench_mut();
                panel.browser_url_edit.replace_text(&launch_url);
                panel.browser_pane.navigate(&launch_url);
                s.probe_local_preview_url();
            })
            .child(
                icon(
                    if active_input {
                        &icons::GLOBE
                    } else {
                        &icons::HOME
                    },
                    14.0,
                )
                .color(t.text_secondary),
            )
            .child(
                text(if active_input {
                    display_url.to_owned()
                } else {
                    "访问主页".into()
                })
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .shrink()
                .min_w(0.0),
            )
            .child(icon(&icons::CHEVRON_RIGHT, 11.0).color(t.text_muted)),
    );
    let mut ports = col().w_full().gap(8.0).pt(16.0).child(
        row()
            .w_full()
            .center_y()
            .gap(8.0)
            .pb(2.0)
            .child(text("本地预览").font(t.ty_caption).color(t.text_secondary))
            .child(hairline(t.hairline).grow(1.0))
            .child(text("localhost").font(t.ty_cv_mono_sm).color(t.text_muted)),
    );
    for pair in [[3000, 5173], [8080, 4000]] {
        let mut line = row().w_full().gap(8.0);
        for port in pair {
            let url = format!("http://localhost:{port}");
            let active = display_url.trim_end_matches('/') == url;
            let mut tile = row()
                .key(format!("wb-browser-port-{port}"))
                .role("button")
                .label(format!("localhost:{port}"))
                .help(url.clone())
                .w(0.0)
                .grow(1.0)
                .min_w(0.0)
                .h(40.0)
                .px(12.0)
                .gap(5.0)
                .center_y()
                .radius(10.0)
                .fill(if active {
                    t.selected
                } else {
                    t.settings_card_bg
                })
                .border(0.5, t.hairline)
                .cursor(t.interactive_cursor())
                .hover_group_pointer()
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    let panel = s.current_workbench_mut();
                    panel.browser_url_edit.replace_text(&url);
                    panel.browser_pane.navigate(&url);
                    s.probe_local_preview_url();
                })
                .child(
                    text(format!(":{port}"))
                        .font(t.ty_mono)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    icon(&icons::CHEVRON_RIGHT, 12.0)
                        .color(t.text_muted)
                        .group_opacity(0.5, 1.0),
                );
            if !active {
                tile = tile.hover(t.hover).press(t.selected);
            }
            line = line.child(tile);
        }
        ports = ports.child(line);
    }
    content = content.child(ports);
    if offline {
        content = content.child(launch_row(
            "wb-browser-start-terminal",
            &icons::TERMINAL,
            "在终端启动开发服务",
            None,
            t,
            |s| {
                s.open_new_workbench_terminal();
            },
        ));
    }
    col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .shrink()
        .px(20.0)
        .py(16.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .items_center()
        .child(el().grow(1.0))
        .child(content)
        .child(el().grow(1.0))
}

fn build_browser_tab_body(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    if state.nav == PrimaryNav::Bots
        && let Some(pane) = &state.bot_workbench
        && state.local_host_id.as_ref() != Some(&pane.host_id)
    {
        return col()
            .key("bot-remote-browser-status")
            .w_full()
            .grow(1.0)
            .center()
            .padding(20.0)
            .child(
                text("此助手的浏览器在绑定主机上运行。可从绑定主机的桌面打开页面。")
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .wrap(),
            );
    }

    let bp = &state.current_workbench().browser_pane;
    let raw_url = state.current_workbench().browser_url_edit.text.trim();
    let panel = state.current_workbench();
    let compact_bar = !panel.maximized && panel.width < 400.0;
    let button_size = if compact_bar { 24.0 } else { 28.0 };
    let display_url = if raw_url.is_empty() && (bp.url.is_empty() || bp.url == "about:blank") {
        bp.effective_homepage()
    } else if raw_url.is_empty() {
        bp.url.clone()
    } else {
        normalize_browser_url(raw_url)
    };
    let copy_url = display_url.clone();
    let open_url = display_url.clone();
    let reload_url = display_url.clone();
    let submit_url = display_url.clone();
    let probe = &state.current_workbench().browser_probe_snapshot;
    let err_count = bp.diagnostic_error_count();
    let more_open = state.current_workbench().browser_more_menu_open;
    let cursor = t.interactive_cursor();

    let icon_btn = |key: &'static str, label: &'static str, tip: &'static str| {
        el().key(key)
            .role("button")
            .label(label)
            .help(tip)
            .size(button_size, button_size)
            .radius(6.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
    };

    let nav_back = icon_btn("wb-browser-back-btn", "后退", "后退")
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.current_workbench_mut().browser_url_edit.focused {
                tx.blur();
            }
            s.current_workbench_mut().browser_pane.go_back();
        })
        .child(icon(&icons::CHEVRON_LEFT, 13.5).color(if bp.can_go_back {
            t.text_primary
        } else {
            t.text_muted
        }));

    let nav_forward = icon_btn("wb-browser-forward-btn", "前进", "前进")
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.current_workbench_mut().browser_url_edit.focused {
                tx.blur();
            }
            s.current_workbench_mut().browser_pane.go_forward();
        })
        .child(
            icon(&icons::CHEVRON_RIGHT, 13.5).color(if bp.can_go_forward {
                t.text_primary
            } else {
                t.text_muted
            }),
        );

    let refresh_btn = icon_btn("wb-browser-probe-btn", "刷新页面并检测服务状态", "刷新页面")
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            if s.current_workbench_mut().browser_url_edit.focused {
                tx.blur();
            }
            let target = reload_url.clone();
            s.current_workbench_mut()
                .browser_url_edit
                .replace_text(&target);
            if s.current_workbench_mut().browser_pane.connected
                && s.current_workbench_mut().browser_pane.url == target
            {
                s.current_workbench_mut().browser_pane.reload();
            } else {
                s.current_workbench_mut().browser_pane.navigate(&target);
            }
            s.probe_local_preview_url();
        })
        .child(icon(&icons::REFRESH, 13.0).color(t.text_secondary));

    let url_pill = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h(30.0)
        .px(9.0)
        .gap(5.0)
        .center_y()
        .radius(9.0)
        .fill(t.settings_input_bg)
        .border(0.5, t.control_border)
        .children((!compact_bar).then(|| icon(&icons::GLOBE, 13.0).color(t.text_muted)))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.current_workbench().browser_url_edit)
                    .plain()
                    .label("内置浏览器地址栏")
                    .placeholder("输入网址")
                    .text_style(t.ty_caption)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.current_workbench_mut().browser_url_edit)
                    .on_submit(move |s: &mut DesktopState, tx: &mut Tx| {
                        let raw = s.current_workbench().browser_url_edit.text.trim();
                        let target = if raw.is_empty() {
                            submit_url.clone()
                        } else {
                            normalize_browser_url(raw)
                        };
                        s.current_workbench_mut()
                            .browser_url_edit
                            .replace_text(&target);
                        tx.blur();
                        s.current_workbench_mut().browser_pane.navigate(&target);
                        s.probe_local_preview_url();
                    })
                    .build(&t.kit)
                    .key("wb-browser-url-input"),
            ),
        );

    let responsive_active = bp.responsive_mode;
    let mut responsive_btn = el()
        .key("wb-browser-responsive-btn")
        .role("button")
        .label(if responsive_active {
            "退出自由尺寸视口"
        } else {
            "自由尺寸视口"
        })
        .help(if responsive_active {
            "自由尺寸视口（点击恢复铺满）"
        } else {
            "自由尺寸视口（1280×720 / 手机预设 / 适应窗口）"
        })
        .size(button_size, button_size)
        .radius(6.0)
        .center()
        .fill(if responsive_active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .cursor(cursor)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.current_workbench_mut()
                .browser_pane
                .toggle_responsive_mode();
        })
        .child(
            icon(&icons::MONITOR_SMARTPHONE, 14.0).color(if responsive_active {
                t.text_primary
            } else {
                t.text_secondary
            }),
        );
    if !responsive_active {
        responsive_btn = responsive_btn.hover(t.hover).press(t.selected);
    }

    let new_tab_tooltip = if cfg!(target_os = "macos") {
        "打开新网页标签 (Cmd+T)"
    } else {
        "打开新网页标签 (Ctrl+T)"
    };
    let new_tab_btn = icon_btn("wb-browser-new-tab-btn", "新建网页标签", new_tab_tooltip)
        .on_press(|s: &mut DesktopState| {
            s.open_new_workbench_browser_tab();
        })
        .child(icon(&icons::PLUS, 13.5).color(t.text_secondary));

    let mut more_btn = el()
        .key("wb-browser-more-btn")
        .role("button")
        .label("更多浏览器操作")
        .help("更多操作（复制地址、系统浏览器打开、Profile、录制、诊断）")
        .size(button_size, button_size)
        .radius(6.0)
        .center()
        .fill(if more_open {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .cursor(cursor)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.current_workbench_mut().browser_more_menu_open =
                !s.current_workbench_mut().browser_more_menu_open;
        })
        .child(icon(&icons::MORE_HORIZONTAL, 14.0).color(t.text_secondary));
    if !more_open {
        more_btn = more_btn.hover(t.hover).press(t.selected);
    }
    if err_count > 0 || bp.recording {
        more_btn = more_btn.child(
            el().absolute(19.0, 5.0)
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.danger)
                .a11y_hidden(),
        );
    }

    if more_open {
        let menu_row = |key: &'static str,
                        glyph: &'static Icon,
                        label: String,
                        badge: Option<(String, Color)>| {
            let mut r = row()
                .key(key)
                .role("button")
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .child(icon(glyph, 13.0).color(t.text_secondary))
                .child(
                    text(label)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                );
            if let Some((b_text, b_color)) = badge {
                r = r.child(text(b_text).font(t.ty_small).color(b_color).single_line());
            }
            r
        };

        let card = col()
            .key("wb-browser-more-popover")
            .w(232.0)
            .padding(5.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .child(
                menu_row(
                    "wb-browser-copy-url-btn",
                    &icons::COPY,
                    "复制当前网址".into(),
                    None,
                )
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&copy_url);
                    s.current_workbench_mut().browser_more_menu_open = false;
                    s.mark_copied("wb-browser-url", "已复制预览地址");
                }),
            )
            .child(
                menu_row(
                    "wb-browser-open-external",
                    &icons::EXTERNAL_LINK,
                    "在系统浏览器中打开".into(),
                    None,
                )
                .on_press(move |s: &mut DesktopState| {
                    s.current_workbench_mut().browser_more_menu_open = false;
                    if !crate::state_sync::is_safe_preview_url(&open_url) {
                        s.show_toast("预览地址无效，仅支持 http:// 或 https://");
                        return;
                    }
                    #[cfg(not(test))]
                    {
                        #[cfg(target_os = "macos")]
                        let spawned = Command::new("open").arg(&open_url).spawn();
                        #[cfg(target_os = "windows")]
                        let spawned = Command::new("rundll32")
                            .args(["url.dll,FileProtocolHandler", &open_url])
                            .spawn();
                        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
                        let spawned = Command::new("xdg-open").arg(&open_url).spawn();
                        match spawned {
                            Ok(_) => s.show_toast("已在系统浏览器打开预览地址"),
                            Err(err) => s.show_toast(format!("打开系统浏览器失败：{err}")),
                        }
                    }
                    #[cfg(test)]
                    s.show_toast("已在系统浏览器打开预览地址");
                }),
            )
            .child(el().py(2.0).child(hairline(t.hairline).w_full()))
            .children((state.nav != PrimaryNav::Bots).then(|| {
                menu_row(
                    "wb-browser-profile-btn",
                    &icons::SHIELD,
                    "浏览环境 Profile".into(),
                    Some((
                        if bp.shared_profile {
                            "共享登录态".into()
                        } else {
                            "隔离无痕".into()
                        },
                        t.text_muted,
                    )),
                )
                .on_press(|s: &mut DesktopState| {
                    s.current_workbench_mut().browser_more_menu_open = false;
                    s.current_workbench_mut().browser_pane.toggle_profile();
                    let label = if s.current_workbench_mut().browser_pane.shared_profile {
                        "已切换至共享 Profile（支持登录态与人工接管）"
                    } else {
                        "已切换至隔离 Profile（纯内存无痕）"
                    };
                    s.show_toast(label);
                })
            }))
            .child(
                menu_row(
                    "wb-browser-record-btn",
                    &icons::SPARK,
                    if bp.recording {
                        format!("停止录制并编译技能 ({})", bp.recorded_steps.len())
                    } else {
                        "录制操作为 SKILL.md".into()
                    },
                    if bp.recording {
                        Some(("录制中".into(), t.danger))
                    } else {
                        None
                    },
                )
                .on_press(|s: &mut DesktopState| {
                    s.current_workbench_mut().browser_more_menu_open = false;
                    if let Some(res) = s.current_workbench_mut().browser_pane.toggle_recording() {
                        match res {
                            Ok(slug) => s.show_toast(format!("已编译录制流程为技能 `{slug}`")),
                            Err(err) => s.show_toast(format!("编译录制技能失败：{err}")),
                        }
                    } else {
                        s.show_toast("开始录制浏览器操作（登录/密码页自动脱敏）");
                    }
                }),
            )
            .child(
                menu_row(
                    "wb-browser-diag-btn",
                    &icons::ALERT_CIRCLE,
                    "控制台与网络诊断".into(),
                    if err_count > 0 {
                        Some((format!("{err_count} 项报错"), t.danger))
                    } else if bp.diagnostics_open {
                        Some(("已展开".into(), t.text_muted))
                    } else {
                        None
                    },
                )
                .on_press(|s: &mut DesktopState| {
                    s.current_workbench_mut().browser_more_menu_open = false;
                    s.current_workbench_mut().browser_pane.diagnostics_open =
                        !s.current_workbench_mut().browser_pane.diagnostics_open;
                }),
            );

        layer.push(scrim("wb-browser-more-scrim", |s: &mut DesktopState| {
            s.current_workbench_mut().browser_more_menu_open = false;
        }));
        layer.push(popover::anchored(
            &t.kit,
            card,
            "wb-browser-more-btn",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let url_bar = row()
        .key("wb-browser-toolbar")
        .w_full()
        .h(42.0)
        .px(6.0)
        .gap(if compact_bar { 1.0 } else { 3.0 })
        .center_y()
        .child(nav_back)
        .child(nav_forward)
        .child(refresh_btn)
        .child(url_pill)
        .child(responsive_btn)
        .child(new_tab_btn)
        .child(more_btn);

    // Lightweight 32px responsive viewport control bar (shown ONLY in free-size mode).
    let responsive_bar = if bp.responsive_mode {
        let preset_label = bp.active_viewport_preset_label();
        let preset_open = bp.responsive_preset_menu_open;
        let zoom_label = bp.viewport_zoom.label();
        let zoom_open = bp.responsive_zoom_menu_open;
        let scale_pct = (bp.effective_visual_scale() * 100.0).round() as u32;

        let mut preset_btn = row()
            .key("wb-browser-preset-btn")
            .role("button")
            .label("切换视口预设")
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .fill(if preset_open {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(cursor)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut DesktopState| {
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_zoom_menu_open = false;
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_preset_menu_open = !s
                    .current_workbench_mut()
                    .browser_pane
                    .responsive_preset_menu_open;
            })
            .child(
                text(preset_label)
                    .font(t.ty_small)
                    .color(t.text_primary)
                    .single_line(),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !preset_open {
            preset_btn = preset_btn.hover(t.hover).press(t.selected);
        }

        if preset_open {
            let mut card = col()
                .key("wb-browser-preset-popover")
                .w(188.0)
                .padding(5.0)
                .gap(2.0)
                .radius(10.0)
                .fill(t.elevated_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key);
            for preset in BROWSER_VIEWPORT_PRESETS {
                let selected = bp.responsive_w == preset.width && bp.responsive_h == preset.height;
                let pw = preset.width;
                let ph = preset.height;
                let mut item = row()
                    .key(format!("wb-browser-preset-{}", preset.id))
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if selected {
                        t.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .cursor(cursor)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.current_workbench_mut()
                            .browser_pane
                            .set_responsive_viewport(pw, ph);
                    })
                    .child(
                        text(preset.label)
                            .font(t.ty_small)
                            .color(t.text_primary)
                            .grow(1.0)
                            .single_line(),
                    );
                if selected {
                    item = item.child(icon(&icons::CHECK, 11.5).color(t.text_primary));
                } else {
                    item = item.hover(t.hover).press(t.selected);
                }
                card = card.child(item);
            }
            layer.push(scrim("wb-browser-preset-scrim", |s: &mut DesktopState| {
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_preset_menu_open = false;
            }));
            layer.push(popover::anchored(
                &t.kit,
                card,
                "wb-browser-preset-btn",
                Placement::BottomStart,
                6.0,
            ));
        }

        let w_input = el()
            .w(62.0)
            .h(22.0)
            .px(5.0)
            .radius(5.0)
            .center_y()
            .fill(if bp.responsive_w_edit.focused {
                t.content_bg
            } else {
                Color::TRANSPARENT
            })
            .border(
                0.5,
                if bp.responsive_w_edit.focused {
                    t.control_border
                } else {
                    Color::TRANSPARENT
                },
            )
            .hover(t.hover)
            .child(
                TextInput::new(&bp.responsive_w_edit)
                    .plain()
                    .label("视口宽度")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        &mut s.current_workbench_mut().browser_pane.responsive_w_edit
                    })
                    .on_submit(|s: &mut DesktopState, tx: &mut Tx| {
                        tx.blur();
                        s.current_workbench_mut()
                            .browser_pane
                            .commit_responsive_dimension_edits();
                    })
                    .build(&t.kit)
                    .key("wb-browser-vp-w-input"),
            );

        let h_input = el()
            .w(62.0)
            .h(22.0)
            .px(5.0)
            .radius(5.0)
            .center_y()
            .fill(if bp.responsive_h_edit.focused {
                t.content_bg
            } else {
                Color::TRANSPARENT
            })
            .border(
                0.5,
                if bp.responsive_h_edit.focused {
                    t.control_border
                } else {
                    Color::TRANSPARENT
                },
            )
            .hover(t.hover)
            .child(
                TextInput::new(&bp.responsive_h_edit)
                    .plain()
                    .label("视口高度")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        &mut s.current_workbench_mut().browser_pane.responsive_h_edit
                    })
                    .on_submit(|s: &mut DesktopState, tx: &mut Tx| {
                        tx.blur();
                        s.current_workbench_mut()
                            .browser_pane
                            .commit_responsive_dimension_edits();
                    })
                    .build(&t.kit)
                    .key("wb-browser-vp-h-input"),
            );

        let zoom_text = if bp.viewport_zoom == BrowserViewportZoom::Fit {
            format!("{zoom_label} ({scale_pct}%)")
        } else {
            zoom_label
        };
        let mut zoom_btn = row()
            .key("wb-browser-zoom-btn")
            .role("button")
            .label("预览缩放比例")
            .h(24.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(6.0)
            .fill(if zoom_open {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(cursor)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut DesktopState| {
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_preset_menu_open = false;
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_zoom_menu_open = !s
                    .current_workbench_mut()
                    .browser_pane
                    .responsive_zoom_menu_open;
            })
            .child(
                text(zoom_text)
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .single_line(),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !zoom_open {
            zoom_btn = zoom_btn.hover(t.hover).press(t.selected);
        }

        if zoom_open {
            let mut card = col()
                .key("wb-browser-zoom-popover")
                .w(148.0)
                .padding(5.0)
                .gap(2.0)
                .radius(10.0)
                .fill(t.elevated_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key);
            for opt in BrowserViewportZoom::OPTIONS {
                let selected = bp.viewport_zoom == opt;
                let mut item = row()
                    .key(format!("wb-browser-zoom-{}", opt.label()))
                    .role("button")
                    .w_full()
                    .h(26.0)
                    .px(8.0)
                    .gap(6.0)
                    .center_y()
                    .radius(6.0)
                    .fill(if selected {
                        t.surface_active
                    } else {
                        Color::TRANSPARENT
                    })
                    .cursor(cursor)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.current_workbench_mut()
                            .browser_pane
                            .set_viewport_zoom(opt);
                    })
                    .child(
                        text(opt.label())
                            .font(t.ty_small)
                            .color(t.text_primary)
                            .grow(1.0)
                            .single_line(),
                    );
                if selected {
                    item = item.child(icon(&icons::CHECK, 11.5).color(t.text_primary));
                } else {
                    item = item.hover(t.hover).press(t.selected);
                }
                card = card.child(item);
            }
            layer.push(scrim("wb-browser-zoom-scrim", |s: &mut DesktopState| {
                s.current_workbench_mut()
                    .browser_pane
                    .responsive_zoom_menu_open = false;
            }));
            layer.push(popover::anchored(
                &t.kit,
                card,
                "wb-browser-zoom-btn",
                Placement::BottomEnd,
                6.0,
            ));
        }

        let fill_exit_btn = el()
            .key("wb-browser-exit-responsive")
            .role("button")
            .label("恢复铺满面板")
            .h(22.0)
            .px(7.0)
            .radius(5.0)
            .center()
            .cursor(cursor)
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(|s: &mut DesktopState| {
                if s.current_workbench_mut().browser_pane.responsive_mode {
                    s.current_workbench_mut()
                        .browser_pane
                        .toggle_responsive_mode();
                }
            })
            .child(
                text("铺满")
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .single_line(),
            );

        Some(
            row()
                .key("wb-browser-responsive-bar")
                .w_full()
                .h(32.0)
                .px(10.0)
                .gap(4.0)
                .center_y()
                .fill(t.field_bg.alpha(if t.dark { 0.45 } else { 0.55 }))
                .scroll_x()
                .child(preset_btn)
                .child(w_input)
                .child(text("×").font(t.ty_small).color(t.text_muted))
                .child(h_input)
                .child(el().grow(1.0))
                .child(zoom_btn)
                .child(fill_exit_btn),
        )
    } else {
        None
    };

    // Subtle floating takeover pill ONLY while actively Agent-controlled, awaiting human, or taken
    // over — zero permanent banner when Idle.
    let takeover_pill = match &bp.control_state {
        TabControlState::Idle => None,
        TabControlState::AgentControlled { .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .h(32.0)
                .pl(12.0)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(16.0)
                .fill(t.elevated_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key)
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.success))
                .child(
                    text("Agent 正在操作页面")
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .single_line(),
                )
                .child(
                    el().key("wb-browser-takeover-btn")
                        .role("button")
                        .h(22.0)
                        .px(9.0)
                        .radius(11.0)
                        .center()
                        .fill(t.text_primary)
                        .cursor(cursor)
                        .on_press(|s: &mut DesktopState| {
                            s.current_workbench_mut().browser_pane.take_over()
                        })
                        .child(text("人工接管").font(t.ty_small).color(t.content_bg)),
                ),
        ),
        TabControlState::AwaitingHumanTakeover { reason, .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .h(32.0)
                .pl(12.0)
                .pr(6.0)
                .gap(8.0)
                .max_w(380.0)
                .center_y()
                .radius(16.0)
                .fill(t.elevated_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key)
                .child(icon(&icons::HAND, 12.5).color(t.warning))
                .child(
                    text(format!("需要人工接管：{reason}"))
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    el().key("wb-browser-return-btn")
                        .role("button")
                        .h(22.0)
                        .px(10.0)
                        .radius(11.0)
                        .center()
                        .fill(t.text_primary)
                        .cursor(cursor)
                        .on_press(|s: &mut DesktopState| {
                            s.current_workbench_mut().browser_pane.return_control()
                        })
                        .child(text("完成并交还").font(t.ty_small).color(t.content_bg)),
                ),
        ),
        TabControlState::HumanTakenOver { .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .h(32.0)
                .pl(12.0)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(16.0)
                .fill(t.elevated_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key)
                .child(icon(&icons::HAND, 12.5).color(t.text_primary))
                .child(
                    text("人工接管中")
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .single_line(),
                )
                .child(
                    el().key("wb-browser-return-btn")
                        .role("button")
                        .h(22.0)
                        .px(9.0)
                        .radius(11.0)
                        .center()
                        .border(0.5, t.control_border)
                        .cursor(cursor)
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| {
                            s.current_workbench_mut().browser_pane.return_control()
                        })
                        .child(text("交还 Agent").font(t.ty_small).color(t.text_primary)),
                ),
        ),
    };

    // Main viewport: live Rune `Pixels::update_rects` / `NativeSurface` canvas when connected,
    // or clean borderless empty state before first paint.
    let viewport_body = if bp.connected && bp.frame_count > 0 {
        let (display_w, display_h) = bp.effective_display_size();
        let overlay_sx = if bp.responsive_mode && bp.viewport_w > 0 {
            display_w / bp.viewport_w as f32
        } else {
            1.0
        };
        let overlay_sy = if bp.responsive_mode && bp.viewport_h > 0 {
            display_h / bp.viewport_h as f32
        } else {
            1.0
        };

        let active_tab_pixels = bp.tab_pixels_for(&bp.tab_id);
        let surface_node = if bp.use_native_surface {
            el().key("wb-browser-surface")
                .w_full()
                .h_full()
                .native_surface(&bp.native_surface, SurfaceFit::Fill)
                .surface_anchor(Align::Start, Align::Start)
        } else {
            let px = active_tab_pixels.as_ref().unwrap_or(&bp.pixels);
            el().key("wb-browser-surface")
                .w_full()
                .h_full()
                .pixels_fit(px, SurfaceFit::Fill)
        };

        let mut ime_anchor = el()
            .key("wb-browser-ime-anchor")
            .absolute(
                bp.ime_cursor.x as f32 * overlay_sx,
                bp.ime_cursor.y as f32 * overlay_sy,
            )
            .size(
                (bp.ime_cursor.width.max(2) as f32 * overlay_sx).max(2.0),
                (bp.ime_cursor.height.max(18) as f32 * overlay_sy).max(14.0),
            );
        if bp.focused {
            ime_anchor = ime_anchor.ime_cursor();
        }

        let mut canvas = col()
            .key("wb-browser-osr-canvas")
            .focusable(true)
            .clip_soft(if bp.responsive_mode { 8.0 } else { 0.0 })
            .cursor(bp.rune_cursor())
            .on_focus_change(|s: &mut DesktopState, focused, _tx| {
                s.current_workbench_mut()
                    .browser_pane
                    .handle_focus_change(focused);
            })
            .on_pointer_move_local(|s: &mut DesktopState, ev, tx| {
                s.current_workbench_mut()
                    .browser_pane
                    .handle_pointer_move(ev, tx.mods());
            })
            .on_drag(|s: &mut DesktopState, drag, tx| {
                tx.focus("wb-browser-osr-canvas", false);
                s.current_workbench_mut()
                    .browser_pane
                    .handle_drag(drag, tx.mods());
            })
            .on_secondary_press(|s: &mut DesktopState, _point, tx| {
                tx.focus("wb-browser-osr-canvas", false);
                s.current_workbench_mut()
                    .browser_pane
                    .handle_secondary_click(tx.mods());
            })
            .on_wheel(|s: &mut DesktopState, wheel, tx| {
                s.current_workbench_mut()
                    .browser_pane
                    .handle_wheel(wheel, tx.mods())
            })
            .on_key(|s: &mut DesktopState, ev, tx| {
                #[cfg(target_os = "macos")]
                let primary_mod = ev.mods.cmd && !ev.mods.ctrl;
                #[cfg(not(target_os = "macos"))]
                let primary_mod = ev.mods.ctrl && !ev.mods.cmd;
                let is_new_tab_shortcut = !ev.mods.alt
                    && !ev.mods.shift
                    && match &ev.key {
                        rune::Key::Command(ch) => ch.eq_ignore_ascii_case(&'t'),
                        rune::Key::Text(txt) if primary_mod => txt.eq_ignore_ascii_case("t"),
                        _ => false,
                    };
                if is_new_tab_shortcut && s.current_workbench_mut().browser_pane.focused {
                    s.open_new_workbench_browser_tab();
                    return true;
                }
                s.current_workbench_mut().browser_pane.handle_key(ev, tx)
            })
            .child(surface_node)
            .child(ime_anchor);

        canvas = if bp.responsive_mode {
            canvas.size(display_w, display_h)
        } else {
            canvas.w_full().grow(1.0).shrink().min_w(0.0).min_h(0.0)
        };

        // Secondary `PET_POPUP` overlay (`<select>` / date picker) rendered above main frame.
        if bp.popup_visible && bp.popup_rect[2] > 0 && bp.popup_rect[3] > 0 {
            canvas = canvas.child(
                el().key("wb-browser-popup-overlay")
                    .absolute(
                        bp.popup_rect[0] as f32 * overlay_sx,
                        bp.popup_rect[1] as f32 * overlay_sy,
                    )
                    .size(
                        (bp.popup_rect[2] as f32 * overlay_sx).max(16.0),
                        (bp.popup_rect[3] as f32 * overlay_sy).max(16.0),
                    )
                    .radius(4.0)
                    .pixels_fit(&bp.popup_pixels, SurfaceFit::Fill),
            );
        }

        // Zero-DOM-pollution Rune GPU target highlight overlay when Agent acts on an element.
        if let Some(([hx, hy, hw, hh], label)) = &bp.target_highlight {
            let mut hl = el()
                .key("wb-browser-agent-highlight")
                .absolute(*hx * overlay_sx, *hy * overlay_sy)
                .size((hw * overlay_sx).max(4.0), (hh * overlay_sy).max(4.0))
                .radius(4.0)
                .border(1.5, t.text_primary);
            if let Some(lbl) = label {
                hl = hl.child(
                    el().absolute(0.0, -20.0)
                        .px(6.0)
                        .py(2.0)
                        .radius(3.0)
                        .fill(t.text_primary)
                        .child(text(lbl.clone()).font(t.ty_small).color(t.content_bg)),
                );
            }
            canvas = canvas.child(hl);
        }

        // Active CJK IME preedit pill anchored at the web input caret.
        if let Some(preedit) = &bp.ime_preedit {
            canvas = canvas.child(
                el().key("wb-browser-ime-preedit")
                    .absolute(
                        bp.ime_cursor.x as f32 * overlay_sx,
                        bp.ime_cursor.y as f32 * overlay_sy,
                    )
                    .px(5.0)
                    .py(2.0)
                    .radius(3.0)
                    .fill(t.text_primary)
                    .child(text(preedit.clone()).font(t.ty_small).color(t.content_bg)),
            );
        }

        if bp.responsive_mode {
            // Recessed neutral stage (`field_bg` + 16px margin) framing the
            // scaled `1280×720` (or custom) viewport card with subtle edge/corner resize handles.
            let right_handle = el()
                .key("wb-browser-resize-right")
                .pin(None, Some(0.0), Some(-8.0), Some(0.0))
                .w(8.0)
                .center()
                .cursor(Cursor::ResizeEw)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.current_workbench_mut()
                        .browser_pane
                        .drag_responsive_handle(ResponsiveResizeAxis::Right, d.dx, d.dy, d.phase);
                    if matches!(d.phase, Phase::Move) {
                        tx.instant();
                    }
                })
                .child(el().size(3.0, 28.0).radius(1.5).fill(t.control_border));
            let bottom_handle = el()
                .key("wb-browser-resize-bottom")
                .pin(Some(0.0), None, Some(0.0), Some(-8.0))
                .h(8.0)
                .center()
                .cursor(Cursor::ResizeNs)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.current_workbench_mut()
                        .browser_pane
                        .drag_responsive_handle(ResponsiveResizeAxis::Bottom, d.dx, d.dy, d.phase);
                    if matches!(d.phase, Phase::Move) {
                        tx.instant();
                    }
                })
                .child(el().size(28.0, 3.0).radius(1.5).fill(t.control_border));
            let corner_handle = el()
                .key("wb-browser-resize-corner")
                .pin(None, None, Some(-10.0), Some(-10.0))
                .size(12.0, 12.0)
                .cursor(Cursor::ResizeNwse)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.current_workbench_mut()
                        .browser_pane
                        .drag_responsive_handle(ResponsiveResizeAxis::Corner, d.dx, d.dy, d.phase);
                    if matches!(d.phase, Phase::Move) {
                        tx.instant();
                    }
                });

            let framed_card = el()
                .key("wb-browser-responsive-frame")
                .size(display_w, display_h)
                .radius(8.0)
                .fill(t.content_bg)
                .border(0.5, t.control_border)
                .box_shadow(t.overlay_shadow_key)
                .child(canvas)
                .child(right_handle)
                .child(bottom_handle)
                .child(corner_handle);

            let mut stage = col()
                .key("wb-browser-responsive-stage")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .min_h(0.0)
                .padding(16.0)
                .center()
                .fill(t.field_bg)
                .child(framed_card);
            if bp.viewport_zoom != BrowserViewportZoom::Fit {
                stage = stage.scroll_xy();
            }
            stage
        } else {
            canvas
        }
    } else {
        browser_start_page(state, t, &display_url, probe)
    };

    let mut viewport = col()
        .key("wb-browser-viewport-box")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .on_layout(|s: &mut DesktopState, rect| {
            s.current_workbench_mut().browser_pane.handle_layout(rect);
        })
        .child(viewport_body);

    // Floating centered bottom takeover pill inside viewport (zero height shift!).
    if let Some(pill) = takeover_pill {
        viewport = viewport.child(
            row()
                .pin(Some(0.0), None, Some(0.0), Some(14.0))
                .justify_center()
                .child(pill),
        );
    }

    // Centered overlay JS dialog modal inside viewport (never shifts CEF layout!).
    if let Some(dialog) = bp.dialogs.get(&bp.tab_id) {
        let id = dialog.id;
        let origin = url::Url::parse(&dialog.url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        let mut panel = col()
            .key("wb-js-dialog")
            .w_full()
            .max_w(340.0)
            .padding(14.0)
            .gap(8.0)
            .radius(12.0)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .child(
                text(format!("网页弹窗 · {origin}"))
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
            .child(
                text(dialog.message.clone())
                    .font(t.ty_small)
                    .color(t.text_primary)
                    .wrap(),
            );
        if dialog.kind == "prompt" {
            panel = panel.child(
                el().px(8.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(t.field_bg)
                    .border(0.5, t.control_border)
                    .child(
                        TextInput::new(&bp.dialog_input)
                            .plain()
                            .label("网页提示框回复")
                            .width(None)
                            .on_edit(|s: &mut DesktopState| {
                                &mut s.current_workbench_mut().browser_pane.dialog_input
                            })
                            .build(&t.kit),
                    ),
            );
        }
        let mut buttons = row().w_full().justify_end().gap(6.0).pt(4.0);
        if dialog.kind != "alert" {
            buttons = buttons.child(
                el().role("button")
                    .label("取消")
                    .px(12.0)
                    .h(26.0)
                    .radius(13.0)
                    .center()
                    .border(0.5, t.control_border)
                    .cursor(cursor)
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.current_workbench_mut()
                            .browser_pane
                            .reply_to_dialog(id, false)
                    })
                    .child(text("取消").font(t.ty_small).color(t.text_primary)),
            );
        }
        buttons = buttons.child(
            el().role("button")
                .label("确定")
                .px(14.0)
                .h(26.0)
                .radius(13.0)
                .center()
                .fill(t.text_primary)
                .cursor(cursor)
                .on_press(move |s: &mut DesktopState| {
                    s.current_workbench_mut()
                        .browser_pane
                        .reply_to_dialog(id, true)
                })
                .child(text("确定").font(t.ty_small).color(t.content_bg)),
        );
        viewport = viewport.child(
            col()
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .center()
                .px(16.0)
                .fill(Color::p3a(0.0, 0.0, 0.0, 0.22))
                .child(panel.child(buttons)),
        );
    }

    let mut root = col()
        .key("wb-browser-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(url_bar)
        .child(hairline(t.hairline).w_full());

    if let Some(resp_bar) = responsive_bar {
        root = root.child(resp_bar).child(hairline(t.hairline).w_full());
    }
    root = root.child(viewport);

    if bp.skill_drawer_open
        && let Some(draft) = &bp.compiled_skill
    {
        let copy_md = draft.markdown.clone();
        let slug = draft.slug.clone();
        let saved_hint = bp
            .last_saved_skill_path
            .as_ref()
            .map(|p| format!("已保存：{}", p.display()));
        let drawer = col()
            .key("wb-browser-skill-drawer")
            .w_full()
            .h(168.0)
            .px(10.0)
            .py(8.0)
            .gap(6.0)
            .fill(t.field_bg)
            .child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(icon(&icons::SPARK, 12.5).color(t.text_primary))
                    .child(
                        text(format!("已编译录制技能：${slug}（SKILL.md）"))
                            .font(t.ty_small)
                            .color(t.text_primary)
                            .grow(1.0)
                            .truncate(),
                    )
                    .child(
                        el().key("wb-browser-skill-copy")
                            .role("button")
                            .h(22.0)
                            .px(8.0)
                            .radius(5.0)
                            .center()
                            .border(0.5, t.control_border)
                            .cursor(cursor)
                            .hover(t.hover)
                            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                tx.copy(&copy_md);
                                s.show_toast("已复制 SKILL.md 内容");
                            })
                            .child(text("复制").font(t.ty_small).color(t.text_secondary)),
                    )
                    .child(
                        el().key("wb-browser-skill-save")
                            .role("button")
                            .h(22.0)
                            .px(8.0)
                            .radius(5.0)
                            .center()
                            .fill(t.text_primary)
                            .cursor(cursor)
                            .on_press(|s: &mut DesktopState| {
                                match s
                                    .current_workbench_mut()
                                    .browser_pane
                                    .save_compiled_skill_to_profile()
                                {
                                    Ok(path) => {
                                        s.show_toast(format!("已保存技能至 {}", path.display()))
                                    }
                                    Err(err) => s.show_toast(err),
                                }
                            })
                            .child(text("保存到技能库").font(t.ty_small).color(t.content_bg)),
                    )
                    .child(
                        el().key("wb-browser-skill-close")
                            .role("button")
                            .h(22.0)
                            .px(6.0)
                            .radius(5.0)
                            .center()
                            .cursor(cursor)
                            .hover(t.hover)
                            .on_press(|s: &mut DesktopState| {
                                s.current_workbench_mut().browser_pane.skill_drawer_open = false;
                            })
                            .child(icon(&icons::CLOSE, 11.0).color(t.text_muted)),
                    ),
            )
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(
                        text(
                            saved_hint
                                .map(|h| format!("{h}\n\n{}", draft.markdown))
                                .unwrap_or_else(|| draft.markdown.clone()),
                        )
                        .font(t.ty_cv_mono)
                        .color(t.text_secondary)
                        .wrap(),
                    ),
            );
        root = root.child(hairline(t.hairline).w_full()).child(drawer);
    }

    if bp.diagnostics_open {
        let mut diag_list = col()
            .key("wb-browser-diagnostics")
            .w_full()
            .h(132.0)
            .px(10.0)
            .py(6.0)
            .gap(4.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .fill(t.field_bg);
        if bp.console_errors.is_empty() && bp.network_failures.is_empty() {
            diag_list = diag_list.child(
                text("暂无 Console 报错或 Network 4xx/5xx 失败请求")
                    .font(t.ty_small)
                    .color(t.text_muted),
            );
        } else {
            for e in &bp.console_errors {
                diag_list = diag_list.child(
                    text(format!("[console.{}] {}", e.level, e.message))
                        .font(t.ty_small)
                        .color(t.danger)
                        .truncate(),
                );
            }
            for n in &bp.network_failures {
                diag_list = diag_list.child(
                    text(format!(
                        "[network {}] {} — {}",
                        n.status.map_or_else(|| "ERR".into(), |s| s.to_string()),
                        n.url,
                        n.reason
                    ))
                    .font(t.ty_small)
                    .color(t.danger)
                    .truncate(),
                );
            }
        }
        root = root.child(hairline(t.hairline).w_full()).child(diag_list);
    }

    root
}

fn build_checkpoints_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let workbench = state.current_workbench();
    let can_modify = state.nav != PrimaryNav::Bots || !state.is_active_bot_thread_archived();
    let toolbar = row()
        .key("wb-checkpoints-toolbar")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(
            text(format!("{} 个检查点", workbench.checkpoints.len()))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.0),
        )
        .children(can_modify.then(|| {
            row()
                .key("wb-checkpoint-create-btn")
                .role("button")
                .h(22.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .cursor(t.interactive_cursor())
                .border(0.5, t.control_border)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.create_manual_checkpoint())
                .child(icon(&icons::PLUS, 11.0).color(t.text_secondary))
                .child(text("创建检查点").font(t.ty_small).color(t.text_secondary))
        }));

    let mut list = col()
        .key("wb-checkpoints-list")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if workbench.checkpoints.is_empty() {
        list = list.center().child(
            col()
                .center()
                .gap(6.0)
                .child(icon(&icons::CLOCK, 20.0).color(t.text_muted))
                .child(
                    text("暂无工作区检查点")
                        .font(t.ty_ui)
                        .color(t.text_secondary),
                )
                .child(
                    text("运行代码改动时会自动创建基线与结束检查点")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
        );
    } else {
        for cp in &workbench.checkpoints {
            let confirming = workbench.confirming_checkpoint_id.as_deref() == Some(cp.id.as_str());
            list = list.child(checkpoint_card(cp, confirming, can_modify, t));
        }
    }

    col()
        .key("wb-checkpoints-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .child(toolbar)
        .child(hairline(t.hairline).w_full())
        .child(list)
}

fn checkpoint_card(
    cp: &CheckpointItem,
    confirming: bool,
    can_modify: bool,
    t: &PigcodeTheme,
) -> El {
    let phase_color = match cp.phase {
        CheckpointPhase::Baseline => t.text_secondary,
        CheckpointPhase::Final => t.success,
        CheckpointPhase::Manual => t.text_primary,
    };

    let display_label = crate::state::normalize_checkpoint_label(cp.phase, cp.label.as_deref());
    let mut meta = row().w_full().gap(6.0).center_y().child(
        el().px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(t.field_bg)
            .child(text(cp.phase.label()).font(t.ty_small).color(phase_color)),
    );
    if let Some(label) = &display_label {
        meta = meta.child(
            text(label.clone())
                .font(t.ty_ui)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    } else {
        meta = meta.child(el().grow(1.0));
    }
    meta = meta.child(
        text(cp.created_at.clone())
            .font(t.ty_small)
            .color(t.text_muted),
    );

    let cp_id = cp.id.clone();
    let diff_cp_id = cp.id.clone();
    let confirm_id = cp.id.clone();
    let label_desc = display_label.unwrap_or_else(|| cp.phase.label().to_owned());

    let actions = if can_modify && confirming {
        row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                text("确认恢复到此检查点？")
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .grow(1.0),
            )
            .child(
                el().key(format!("cp-cancel-{confirm_id}"))
                    .role("button")
                    .h(24.0)
                    .px(8.0)
                    .radius(5.0)
                    .center()
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| {
                        s.current_workbench_mut().confirming_checkpoint_id = None;
                    })
                    .child(text("取消").font(t.ty_small).color(t.text_secondary)),
            )
            .child(
                el().key(format!("cp-confirm-{confirm_id}"))
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(5.0)
                    .center()
                    .fill(t.danger)
                    .on_press(move |s: &mut DesktopState| {
                        s.restore_checkpoint(&confirm_id, &label_desc);
                    })
                    .child(text("确认恢复").font(t.ty_small).color(Color::WHITE)),
            )
    } else {
        row()
            .w_full()
            .gap(6.0)
            .justify_end()
            .child(
                el().key(format!("cp-diff-{diff_cp_id}"))
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(5.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .border(0.5, t.hairline)
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.open_diff_from_checkpoint(&diff_cp_id);
                    })
                    .child(text("查看改动").font(t.ty_small).color(t.text_secondary)),
            )
            .children(can_modify.then(|| {
                el().key(format!("cp-restore-{cp_id}"))
                    .role("button")
                    .h(24.0)
                    .px(10.0)
                    .radius(5.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.current_workbench_mut().confirming_checkpoint_id = Some(cp_id.clone());
                    })
                    .child(text("恢复").font(t.ty_small).color(t.text_body))
            }))
    };

    col()
        .key(format!("cp-card-{}", cp.id))
        .w_full()
        .padding(10.0)
        .gap(8.0)
        .radius(8.0)
        .border(0.5, t.hairline)
        .child(meta)
        .child(actions)
}

/// ZCode-aligned `子代理目录` tab body rendered inside the main conversation multi-tab strip:
/// groups the active thread's delegated subagents into `正在运行 · N` (with inline 停止 control)
/// and `已结束 · N` (with summary, model, duration/steps/tokens, and one-click jump to its
/// main-header subagent tab), plus a shortcut to `设置 → 子代理`.
pub(crate) fn build_subagent_directory_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cursor = t.interactive_cursor();
    let tasks: Vec<pigcode_protocol::DelegatedTaskView> =
        if let HomeView::Thread(tid) = &state.home_view {
            state.delegated_tasks_for_thread(tid).to_vec()
        } else {
            let mut all: Vec<pigcode_protocol::DelegatedTaskView> = state
                .delegated_tasks_by_thread
                .values()
                .flatten()
                .cloned()
                .collect();
            all.sort_by(|a, b| b.created_at.cmp(&a.created_at));
            all
        };

    let active_tasks: Vec<&pigcode_protocol::DelegatedTaskView> =
        tasks.iter().filter(|d| !d.status.is_terminal()).collect();
    let ended_tasks: Vec<&pigcode_protocol::DelegatedTaskView> =
        tasks.iter().filter(|d| d.status.is_terminal()).collect();

    let header = row()
        .key("wb-subagent-dir-header")
        .w_full()
        .h(40.0)
        .px(14.0)
        .gap(8.0)
        .center_y()
        .child(icon(&icons::FORK, 14.0).color(t.text_secondary))
        .child(
            text("子代理目录")
                .font(t.ty_ui_medium)
                .color(t.text_primary),
        )
        .child(
            text(format!(
                "正在运行 {} · 已结束 {}",
                active_tasks.len(),
                ended_tasks.len()
            ))
            .font(t.ty_small)
            .color(t.text_muted),
        )
        .child(el().grow(1.0))
        .child(
            row()
                .key("wb-subagent-dir-manage-btn")
                .role("button")
                .label("管理子代理预设")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(6.0)
                .border(0.5, t.control_border)
                .cursor(cursor)
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.open_settings(SettingsSection::Subagents);
                })
                .child(icon(&icons::SETTINGS, 12.0).color(t.text_secondary))
                .child(text("管理预设").font(t.ty_small).color(t.text_primary)),
        );

    let mut content = col().w_full().min_w(0.0).px(8.0).py(10.0).gap(14.0);

    if tasks.is_empty() {
        content = content.child(
            col()
                .key("wb-subagent-dir-empty")
                .w_full()
                .py(36.0)
                .gap(8.0)
                .items_center()
                .child(icon(&icons::FORK, 22.0).color(t.text_muted))
                .child(
                    text("当前会话暂无子代理任务")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(
                    text("在输入框输入 @ 或 / 可随时呼出内置或跨 Agent 子代理并行执行。")
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                ),
        );
    } else {
        if !active_tasks.is_empty() {
            let mut group = col().w_full().min_w(0.0).gap(2.0);
            for task in &active_tasks {
                let cid = task.child_thread_id.0.clone();
                let stop_cid = cid.clone();
                let clean_title = strip_subagent_brand_prefix(&task.title).to_owned();
                let open_title = clean_title.clone();
                let agent_label = display_agent_name(&task.target_agent_id);
                let depth_prefix = if task.depth > 1 { "↳ " } else { "" };

                let subtitle = if let Some(pending) = task.pending_kind {
                    match pending {
                        pigcode_protocol::PendingRequestKind::Approval => "等待审批".to_owned(),
                        pigcode_protocol::PendingRequestKind::Question => "等待回答".to_owned(),
                    }
                } else if let Some(ref act) = task.current_activity
                    && !act.trim().is_empty()
                {
                    act.trim().to_owned()
                } else {
                    let mut parts = vec![agent_label.to_owned()];
                    if let Some(ref model) = task.target_model_id
                        && !model.trim().is_empty()
                    {
                        parts.push(compact_model_label(model).to_owned());
                    }
                    if task.isolation == "worktree" {
                        parts.push("Worktree".to_owned());
                    }
                    parts.join(" · ")
                };

                let right_time = task
                    .duration_ms
                    .map(format_duration_compact_ms)
                    .unwrap_or_else(|| "运行中".to_owned());

                group = group.child(
                    row()
                        .key(format!("wb-subagent-dir-active-{}", task.id))
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(7.0)
                        .gap(8.0)
                        .center_y()
                        .radius(8.0)
                        .hover(t.hover)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .child(
                            row()
                                .role("button")
                                .label(format!("打开运行中的子代理 {clean_title}"))
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .gap(8.0)
                                .center_y()
                                .cursor(cursor)
                                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                                    tx.instant();
                                    s.open_subagent_tab(&cid, Some(&open_title));
                                })
                                .child(icons::agent_brand_icon(
                                    &task.target_agent_id,
                                    task.target_instance_id.as_deref(),
                                    agent_label,
                                    15.0,
                                    t,
                                ))
                                .child(
                                    col()
                                        .grow(1.0)
                                        .shrink()
                                        .min_w(0.0)
                                        .gap(2.0)
                                        .child(
                                            row()
                                                .w_full()
                                                .min_w(0.0)
                                                .gap(6.0)
                                                .center_y()
                                                .child(
                                                    text(format!("{depth_prefix}{clean_title}"))
                                                        .font(t.ty_ui_medium)
                                                        .color(t.text_primary)
                                                        .truncate()
                                                        .grow(1.0)
                                                        .shrink()
                                                        .min_w(0.0),
                                                )
                                                .child(
                                                    text(right_time)
                                                        .font(t.ty_small)
                                                        .color(t.warning),
                                                ),
                                        )
                                        .child(
                                            text(subtitle)
                                                .font(t.ty_small)
                                                .color(if task.pending_kind.is_some() {
                                                    t.warning
                                                } else {
                                                    t.text_muted
                                                })
                                                .truncate(),
                                        ),
                                ),
                        )
                        .child(
                            el().key(format!("wb-subagent-dir-stop-{}", task.id))
                                .role("button")
                                .label(format!("停止子代理 {clean_title}"))
                                .h(22.0)
                                .px(6.0)
                                .radius(6.0)
                                .center()
                                .cursor(cursor)
                                .hover(t.hover)
                                .press(t.selected)
                                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                                .press_motion(Anim::INSTANT, Anim::INSTANT)
                                .on_press(move |s: &mut DesktopState| {
                                    s.interrupt_subagent(&stop_cid);
                                })
                                .child(text("停止").font(t.ty_small).color(t.danger)),
                        ),
                );
            }
            content = content.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        el().px(8.0).child(
                            text(format!("正在运行 · {}", active_tasks.len()))
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                    )
                    .child(group),
            );
        }

        if !ended_tasks.is_empty() {
            let mut group = col().w_full().min_w(0.0).gap(2.0);
            for task in &ended_tasks {
                let cid = task.child_thread_id.0.clone();
                let clean_title = strip_subagent_brand_prefix(&task.title).to_owned();
                let open_title = clean_title.clone();
                let agent_label = display_agent_name(&task.target_agent_id);
                let depth_prefix = if task.depth > 1 { "↳ " } else { "" };
                let is_failed = task.status == pigcode_protocol::DelegatedTaskStatus::Failed;

                let right_meta = if is_failed {
                    "失败".to_owned()
                } else if let Some(ms) = task.duration_ms {
                    format_duration_compact_ms(ms)
                } else {
                    match task.status {
                        pigcode_protocol::DelegatedTaskStatus::Completed => "已完成",
                        pigcode_protocol::DelegatedTaskStatus::Interrupted => "已停止",
                        pigcode_protocol::DelegatedTaskStatus::Cancelled => "已取消",
                        _ => "已结束",
                    }
                    .to_owned()
                };

                let subtitle = task
                    .result_summary
                    .as_deref()
                    .or(task.error_message.as_deref())
                    .map(|s| s.trim().replace('\n', " "))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        let mut parts = vec![agent_label.to_owned()];
                        if let Some(ref model) = task.target_model_id
                            && !model.trim().is_empty()
                        {
                            parts.push(compact_model_label(model).to_owned());
                        }
                        if task.isolation == "worktree" {
                            parts.push("Worktree".to_owned());
                        }
                        parts.join(" · ")
                    });

                group = group.child(
                    row()
                        .key(format!("wb-subagent-dir-ended-{}", task.id))
                        .role("button")
                        .label(format!("查看子代理 {clean_title}"))
                        .w_full()
                        .min_w(0.0)
                        .px(8.0)
                        .py(7.0)
                        .gap(8.0)
                        .center_y()
                        .radius(8.0)
                        .cursor(cursor)
                        .hover(t.hover)
                        .press(t.selected)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                            tx.instant();
                            s.open_subagent_tab(&cid, Some(&open_title));
                        })
                        .child(icons::agent_brand_icon(
                            &task.target_agent_id,
                            task.target_instance_id.as_deref(),
                            agent_label,
                            15.0,
                            t,
                        ))
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0)
                                .gap(2.0)
                                .child(
                                    row()
                                        .w_full()
                                        .min_w(0.0)
                                        .gap(6.0)
                                        .center_y()
                                        .child(
                                            text(format!("{depth_prefix}{clean_title}"))
                                                .font(t.ty_ui_medium)
                                                .color(t.text_primary)
                                                .truncate()
                                                .grow(1.0)
                                                .shrink()
                                                .min_w(0.0),
                                        )
                                        .child(text(right_meta).font(t.ty_small).color(
                                            if is_failed { t.danger } else { t.text_muted },
                                        )),
                                )
                                .child(
                                    text(subtitle)
                                        .font(t.ty_small)
                                        .color(if is_failed { t.danger } else { t.text_muted })
                                        .truncate(),
                                ),
                        ),
                );
            }
            content = content.child(
                col()
                    .w_full()
                    .gap(4.0)
                    .child(
                        el().px(8.0).child(
                            text(format!("已结束 · {}", ended_tasks.len()))
                                .font(t.ty_small)
                                .color(t.text_muted),
                        ),
                    )
                    .child(group),
            );
        }
    }

    if !state.appearance.full_width_page {
        content = content.max_w(crate::ui::transcript::TRANSCRIPT_DOCK_W);
    }

    col()
        .key("wb-subagent-directory-root")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(header)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .key("wb-subagent-dir-scroll")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .child(content),
        )
}

/// Main conversation subagent tab showing a delegated cross-agent child thread live:
/// straight from the top multi-tab bar into the centered scrolling transcript + human-only
/// approval/question card + failed retry bar + floating r=20 follow-up composer.
pub(crate) fn build_subagent_tab_body(
    child_thread_id: &str,
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let tid = pigcode_protocol::ThreadId(child_thread_id.to_owned());
    let summary = state.store.thread(&tid);
    let delegated_meta = state
        .delegated_tasks_by_thread
        .values()
        .flatten()
        .find(|task| task.child_thread_id.0 == child_thread_id);

    let raw_agent = delegated_meta
        .map(|d| d.target_agent_id.as_str())
        .or_else(|| summary.map(|s| s.default_agent_id.as_str()))
        .unwrap_or("agent");
    let target_instance_id = delegated_meta
        .and_then(|d| d.target_instance_id.as_deref())
        .or_else(|| summary.and_then(|s| s.default_instance_id.as_deref()));
    let agent_display = display_agent_name(raw_agent);

    let override_model = state
        .workbench_subagent_model_overrides
        .get(child_thread_id)
        .map(String::as_str);
    let model_label = override_model
        .or_else(|| delegated_meta.and_then(|d| d.target_model_id.as_deref()))
        .or_else(|| summary.and_then(|s| s.last_model_id.as_deref()));

    let status = summary
        .map(|s| s.status)
        .unwrap_or(pigcode_protocol::ThreadStatus::Idle);
    let is_running = matches!(
        status,
        pigcode_protocol::ThreadStatus::Running
            | pigcode_protocol::ThreadStatus::Queued
            | pigcode_protocol::ThreadStatus::WaitingApproval
    ) || delegated_meta.is_some_and(|d| !d.status.is_terminal());
    let is_failed = status == pigcode_protocol::ThreadStatus::Failed
        || delegated_meta
            .is_some_and(|d| d.status == pigcode_protocol::DelegatedTaskStatus::Failed);
    let has_worktree =
        delegated_meta.is_some_and(|d| d.isolation == "worktree" || d.worktree_id.is_some());

    let transcript = col()
        .key(format!("wb-subagent-scroll-{child_thread_id}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .items_center()
        .scroll(ScrollSpec { stick_bottom: true })
        .child(crate::ui::transcript::build_subagent_workbench_transcript(
            child_thread_id,
            state,
            t,
        ));

    // Pending human approval / question card for this child thread (human-only approval boundary!).
    let pending_banner = state
        .store
        .timeline(&tid)
        .and_then(|tl| tl.pending_requests.first())
        .map(|req| build_subagent_pending_request_card(child_thread_id, req, state, t));

    // Quick failure retry bar when the child failed (e.g. rate-limit / quota), pairing cleanly
    // with the inline model selector below so users can switch model and retry in 1 click.
    let retry_banner = if is_failed && !is_running {
        let retry_cid = child_thread_id.to_owned();
        Some(
            row()
                .key(format!("wb-subagent-retry-bar-{child_thread_id}"))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .radius(12.0)
                .fill(t.danger.alpha(0.08))
                .border(0.5, t.danger.alpha(0.28))
                .child(icon(&icons::INFO_CIRCLE, 13.0).color(t.danger))
                .child(
                    text("运行失败，可切换下方模型后一键重试")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    row()
                        .key(format!("wb-subagent-retry-btn-{child_thread_id}"))
                        .role("button")
                        .label("重试子代理任务")
                        .px(10.0)
                        .h(24.0)
                        .gap(4.0)
                        .center_y()
                        .radius(999.0)
                        .fill(t.primary_bg)
                        .cursor(t.interactive_cursor())
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| s.retry_subagent_task(&retry_cid))
                        .child(icon(&icons::REFRESH, 11.0).color(t.primary_fg))
                        .child(text("重试").font(t.ty_small).color(t.primary_fg)),
                ),
        )
    } else {
        None
    };

    // Available models for this child Agent's instance so the user can override model directly
    // from the Workbench composer.
    let host_id = summary
        .map(|s| s.host_id.clone())
        .unwrap_or_else(|| state.active_thread_host_id());
    let agent_models: Vec<String> = state
        .store
        .host_slot(&host_id)
        .and_then(|slot| {
            slot.agents
                .iter()
                .find(|a| {
                    target_instance_id.is_some_and(|id| a.id == id)
                        || a.agent_id.eq_ignore_ascii_case(raw_agent)
                })
                .map(|a| a.models.iter().map(|m| m.id.clone()).collect())
        })
        .unwrap_or_default();

    let model_picker_anchor = format!("wb-subagent-model-btn-{child_thread_id}");
    let picker_open =
        state.workbench_subagent_model_picker_open.as_deref() == Some(child_thread_id);
    if picker_open && !agent_models.is_empty() {
        let mut menu = col()
            .key(format!("wb-subagent-model-menu-{child_thread_id}"))
            .w(240.0)
            .max_h(220.0)
            .padding(4.0)
            .gap(1.0)
            .radius(10.0)
            .fill(t.elevated_bg)
            .border(1.0, t.hairline)
            .scroll(ScrollSpec {
                stick_bottom: false,
            });
        for m_id in &agent_models {
            let selected = model_label == Some(m_id.as_str());
            let set_cid = child_thread_id.to_owned();
            let set_model = m_id.clone();
            let mut item = row()
                .key(format!("wb-subagent-model-opt-{m_id}"))
                .role("option")
                .w_full()
                .h(28.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .cursor(t.interactive_cursor())
                .fill(if selected {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench_subagent_model_overrides
                        .insert(set_cid.clone(), set_model.clone());
                    s.workbench_subagent_model_picker_open = None;
                })
                .child(
                    text(compact_model_label(m_id).to_owned())
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                );
            if selected {
                item = item.child(icon(&icons::CHECK, 11.5).color(t.text_primary));
            } else {
                item = item.hover(t.hover).press(t.selected);
            }
            menu = menu.child(item);
        }
        layer.push(scrim("wb-subagent-model-scrim", |s: &mut DesktopState| {
            s.workbench_subagent_model_picker_open = None;
        }));
        layer.push(popover::anchored(
            &t.kit,
            menu,
            &model_picker_anchor,
            Placement::TopEnd,
            6.0,
        ));
    }

    // Unified r=20 floating capsule composer matching the main conversation composer 1:1
    // (`t.composer_bg`, `0.5px t.control_border`, borderless inline text input on the left,
    // quiet Agent+Model selector pill + 24px circular Send/Stop action on the right).
    let fallback_edit = rune::TextEdit::new("");
    let draft_ref = state
        .workbench_subagent_drafts
        .get(child_thread_id)
        .unwrap_or(&fallback_edit);
    let can_send = !draft_ref.text.trim().is_empty();
    let edit_cid = child_thread_id.to_owned();
    let submit_cid = child_thread_id.to_owned();
    let btn_cid = child_thread_id.to_owned();
    let stop_btn_cid = child_thread_id.to_owned();
    let toggle_picker_cid = child_thread_id.to_owned();

    let mut right_cluster = row().gap(6.0).center_y();
    if has_worktree {
        let diff_cid = child_thread_id.to_owned();
        right_cluster = right_cluster.child(
            row()
                .key(format!("wb-subagent-diff-{child_thread_id}"))
                .role("button")
                .label("查看 Worktree 改动")
                .help("在右侧工作台查看 Worktree 改动")
                .help_above()
                .h(26.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(13.0)
                .fill(Color::TRANSPARENT)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| s.open_subagent_worktree_diff(&diff_cid))
                .child(icon(&icons::DIFF_PM, 12.5).color(t.text_secondary))
                .child(text("改动").font(t.ty_small).color(t.text_secondary)),
        );
    }
    if !agent_models.is_empty() {
        let active_model_short = model_label
            .map(compact_model_label)
            .filter(|m| !m.is_empty())
            .unwrap_or(agent_display);
        let mut model_pill = row()
            .key(model_picker_anchor)
            .role("button")
            .label("切换子代理模型")
            .help("切换子代理模型")
            .help_above()
            .h(26.0)
            .px(8.0)
            .gap(5.0)
            .center_y()
            .radius(13.0)
            .fill(if picker_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                if s.workbench_subagent_model_picker_open.as_deref()
                    == Some(toggle_picker_cid.as_str())
                {
                    s.workbench_subagent_model_picker_open = None;
                } else {
                    s.workbench_subagent_model_picker_open = Some(toggle_picker_cid.clone());
                }
            })
            .child(icons::agent_brand_icon(
                raw_agent,
                target_instance_id,
                agent_display,
                14.0,
                t,
            ))
            .child(
                text(active_model_short.to_owned())
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .truncate()
                    .max_w(168.0),
            )
            .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
        if !picker_open {
            model_pill = model_pill.hover(t.hover).press(t.selected);
        }
        right_cluster = right_cluster.child(model_pill);
    }

    let action_btn = if is_running && !can_send {
        el().key(format!("wb-subagent-send-{child_thread_id}"))
            .role("button")
            .label("停止子代理")
            .help("停止子代理")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.primary_bg)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.interrupt_subagent(&stop_btn_cid);
            })
            .child(el().size(8.0, 8.0).radius(1.5).fill(t.primary_fg))
    } else if can_send {
        el().key(format!("wb-subagent-send-{child_thread_id}"))
            .role("button")
            .label("发送给子代理")
            .help("发送")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.primary_bg)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.send_message_to_subagent(&btn_cid);
            })
            .child(icon(&icons::ARROW_UP, 13.0).color(t.primary_fg))
    } else {
        el().key(format!("wb-subagent-send-{child_thread_id}"))
            .role("button")
            .label("发送给子代理")
            .help("发送")
            .help_above()
            .size(24.0, 24.0)
            .radius(12.0)
            .center()
            .fill(t.selected)
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.send_message_to_subagent(&btn_cid);
            })
            .child(icon(&icons::ARROW_UP, 13.0).color(t.text_muted))
    };
    right_cluster = right_cluster.child(action_btn);

    let composer_card = row()
        .key(format!("wb-subagent-composer-{child_thread_id}"))
        .w_full()
        .min_w(0.0)
        .min_h(42.0)
        .pl(14.0)
        .pr(10.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(20.0)
        .fill(t.composer_bg)
        .border(0.5, t.control_border)
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(draft_ref)
                    .plain()
                    .label("向子代理发送消息")
                    .placeholder("向此子代理发送补充指令…")
                    .width(None)
                    .on_edit(move |s: &mut DesktopState| {
                        s.workbench_subagent_drafts
                            .entry(edit_cid.clone())
                            .or_insert_with(|| rune::TextEdit::new(""))
                    })
                    .on_submit(move |s: &mut DesktopState, _tx: &mut Tx| {
                        s.send_message_to_subagent(&submit_cid);
                    })
                    .build(&t.kit)
                    .key(format!("wb-subagent-input-{child_thread_id}")),
            ),
        )
        .child(right_cluster);

    let mut dock_inner = col()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .children(pending_banner)
        .children(retry_banner)
        .child(composer_card);
    if !state.appearance.full_width_page {
        dock_inner = dock_inner.max_w(crate::ui::transcript::TRANSCRIPT_DOCK_W);
    }

    let bottom_dock = col()
        .w_full()
        .px(24.0)
        .pt(8.0)
        .pb(12.0)
        .items_center()
        .child(dock_inner);

    col()
        .key(format!("wb-subagent-root-{child_thread_id}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(transcript)
        .child(bottom_dock)
}

fn build_subagent_pending_request_card(
    child_thread_id: &str,
    req: &pigcode_protocol::PendingRequestView,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let mut card = col()
        .key(format!("wb-subagent-req-{}", req.id.0))
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(11.0)
        .gap(8.0)
        .radius(14.0)
        .fill(t.elevated_bg)
        .border(0.5, t.control_border);

    match req.kind {
        pigcode_protocol::PendingRequestKind::Approval => {
            let tool_name = req
                .approval
                .as_ref()
                .map(|a| a.tool_name.as_str())
                .unwrap_or("工具调用");
            let detail = req
                .approval
                .as_ref()
                .and_then(|a| a.command.as_deref().or(a.summary.as_deref()))
                .unwrap_or("");
            let cid_once = child_thread_id.to_owned();
            let rid_once = req.id.clone();
            let cid_sess = child_thread_id.to_owned();
            let rid_sess = req.id.clone();
            let cid_deny = child_thread_id.to_owned();
            let rid_deny = req.id.clone();

            card = card.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(t.warning))
                    .child(
                        text(format!("子代理请求人工审批：{tool_name}"))
                            .font(t.ty_caption)
                            .color(t.text_primary)
                            .truncate(),
                    ),
            );
            if !detail.is_empty() {
                card = card.child(
                    text(detail.to_owned())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap(),
                );
            }
            let mut btns = row().gap(6.0).center_y().child(
                el().key(format!("wb-sub-allow-once-{}", req.id.0))
                    .role("button")
                    .h(24.0)
                    .px(9.0)
                    .radius(5.0)
                    .center()
                    .fill(t.text_primary)
                    .cursor(t.interactive_cursor())
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.respond_subagent_approval(
                            &cid_once,
                            rid_once.clone(),
                            pigcode_protocol::ApprovalDecision::AllowOnce,
                        );
                    })
                    .child(text("允许一次").font(t.ty_small).color(t.content_bg)),
            );
            if req
                .approval
                .as_ref()
                .is_some_and(|a| a.allows_session_grant)
            {
                btns = btns.child(
                    el().key(format!("wb-sub-allow-sess-{}", req.id.0))
                        .role("button")
                        .h(24.0)
                        .px(9.0)
                        .radius(5.0)
                        .center()
                        .border(0.5, t.control_border)
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .press_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.respond_subagent_approval(
                                &cid_sess,
                                rid_sess.clone(),
                                pigcode_protocol::ApprovalDecision::AllowForSession,
                            );
                        })
                        .child(text("本会话允许").font(t.ty_small).color(t.text_primary)),
                );
            }
            btns = btns.child(
                el().key(format!("wb-sub-deny-{}", req.id.0))
                    .role("button")
                    .h(24.0)
                    .px(9.0)
                    .radius(5.0)
                    .center()
                    .border(0.5, t.control_border)
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(move |s: &mut DesktopState| {
                        s.respond_subagent_approval(
                            &cid_deny,
                            rid_deny.clone(),
                            pigcode_protocol::ApprovalDecision::Deny,
                        );
                    })
                    .child(text("拒绝").font(t.ty_small).color(t.danger)),
            );
            card.child(btns)
        }
        pigcode_protocol::PendingRequestKind::Question => {
            card = card.child(
                row()
                    .w_full()
                    .gap(6.0)
                    .center_y()
                    .child(el().size(6.0, 6.0).radius(3.0).fill(t.warning))
                    .child(
                        text("子代理等待确认问题")
                            .font(t.ty_caption)
                            .color(t.text_primary),
                    ),
            );
            if let Some(q) = req.questions.as_ref().and_then(|list| list.first()) {
                card = card.child(
                    text(q.question.clone())
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap(),
                );
                if !q.options.is_empty() {
                    let mut opts_row = row().gap(6.0).wrap();
                    for opt in &q.options {
                        let cid_q = child_thread_id.to_owned();
                        let rid_q = req.id.clone();
                        let qid = q.id.clone();
                        let label = opt.label.clone();
                        let btn_label = opt.label.clone();
                        opts_row = opts_row.child(
                            el().key(format!("wb-sub-qopt-{}-{}", req.id.0, label))
                                .role("button")
                                .h(24.0)
                                .px(9.0)
                                .radius(5.0)
                                .center()
                                .border(0.5, t.control_border)
                                .cursor(t.interactive_cursor())
                                .hover(t.hover)
                                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                                .press_motion(Anim::INSTANT, Anim::INSTANT)
                                .on_press(move |s: &mut DesktopState| {
                                    s.answer_subagent_question(
                                        &cid_q,
                                        rid_q.clone(),
                                        qid.clone(),
                                        label.clone(),
                                    );
                                })
                                .child(text(btn_label).font(t.ty_small).color(t.text_primary)),
                        );
                    }
                    card = card.child(opts_row);
                } else {
                    let draft_key = format!("sub:{}:{}", req.id.0, q.id);
                    let draft_key_edit = draft_key.clone();
                    let draft_key_submit = draft_key.clone();
                    let draft_key_btn = draft_key.clone();
                    let cid_submit = child_thread_id.to_owned();
                    let cid_btn = child_thread_id.to_owned();
                    let rid_submit = req.id.clone();
                    let rid_btn = req.id.clone();
                    let qid_submit = q.id.clone();
                    let qid_btn = q.id.clone();
                    let fallback_edit = rune::TextEdit::new("");
                    let edit_ref = state
                        .question_draft_custom
                        .get(&draft_key)
                        .unwrap_or(&fallback_edit);
                    card = card.child(
                        row()
                            .w_full()
                            .min_w(0.0)
                            .gap(6.0)
                            .center_y()
                            .child(
                                el().grow(1.0)
                                    .min_w(0.0)
                                    .radius(8.0)
                                    .fill(t.content_bg)
                                    .border(0.5, t.control_border)
                                    .child(
                                        TextInput::new(edit_ref)
                                            .plain()
                                            .label("回复子代理问题")
                                            .placeholder("输入回答…")
                                            .width(None)
                                            .on_edit(move |s: &mut DesktopState| {
                                                s.question_draft_custom
                                                    .entry(draft_key_edit.clone())
                                                    .or_insert_with(|| rune::TextEdit::new(""))
                                            })
                                            .on_submit(move |s: &mut DesktopState, _tx: &mut Tx| {
                                                s.answer_subagent_question_custom(
                                                    &cid_submit,
                                                    rid_submit.clone(),
                                                    qid_submit.clone(),
                                                    &draft_key_submit,
                                                );
                                            })
                                            .build(&t.kit),
                                    ),
                            )
                            .child(
                                el().key(format!("wb-sub-qsubmit-{}", req.id.0))
                                    .role("button")
                                    .h(26.0)
                                    .px(10.0)
                                    .radius(6.0)
                                    .center()
                                    .fill(t.text_primary)
                                    .cursor(t.interactive_cursor())
                                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                                    .on_press(move |s: &mut DesktopState| {
                                        s.answer_subagent_question_custom(
                                            &cid_btn,
                                            rid_btn.clone(),
                                            qid_btn.clone(),
                                            &draft_key_btn,
                                        );
                                    })
                                    .child(text("提交").font(t.ty_small).color(t.content_bg)),
                            ),
                    );
                }
            }
            card
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{looks_like_url, normalize_browser_url};
    use crate::state::DesktopState;
    use pigcode_protocol::{
        DelegatedTaskStatus, DelegatedTaskView, DelegatedTaskWorkState, HostId, ThreadId,
    };

    fn escape(state: &mut DesktopState) {
        let key = rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::default(),
        };
        assert!(crate::ui::handle_global_shortcut(
            state,
            &key,
            &mut rune::Tx::default()
        ));
    }

    #[test]
    fn escape_in_settings_leaves_the_hidden_editor_confirmation_intact() {
        let mut s = DesktopState::new_live();
        s.workbench.open = true;
        s.workbench.files.pending_close_dirty_tab = Some("tab:file:note.txt".into());
        s.nav = crate::state::PrimaryNav::Settings;
        s.settings.agent_version_picker_open = true;
        escape(&mut s);
        assert!(!s.settings.agent_version_picker_open);
        assert_eq!(
            s.workbench.files.pending_close_dirty_tab.as_deref(),
            Some("tab:file:note.txt")
        );
    }

    #[test]
    fn escape_closes_the_topmost_visible_workbench_control_before_the_panel() {
        let mut s = DesktopState::new_live();
        s.nav = crate::state::PrimaryNav::Bots;
        s.bots.selected_channel = Some((
            HostId("test".into()),
            pigcode_protocol::BotChannelId("room".into()),
        ));
        s.workbench.open = true;
        s.workbench.files.find_open = true;
        s.channel_workbench.open = true;
        s.channel_workbench.browser_more_menu_open = true;
        s.bots.side_task_draft.open = true;
        escape(&mut s);
        assert!(!s.bots.side_task_draft.open);
        assert!(s.channel_workbench.browser_more_menu_open);
        escape(&mut s);
        assert!(!s.channel_workbench.browser_more_menu_open);
        assert!(s.channel_workbench.open);
        s.channel_workbench.files.find_open = true;
        escape(&mut s);
        assert!(!s.channel_workbench.files.find_open);
        assert!(s.channel_workbench.open);
        escape(&mut s);
        assert!(!s.channel_workbench.open);
        assert!(s.workbench.open && s.workbench.files.find_open);
    }

    fn check_compact_toolbar(mut state: DesktopState, keys: &[&str]) {
        use rune::{Env, Runtime};
        state.workbench.width = 350.0;
        let mut rt = Runtime::new(state, crate::view, (1005.0, 620.0), Env::new(false, 1.0));
        for (width, pane) in [
            (1005.0, 350.0),
            (1152.0, 300.0),
            (1360.0, 580.0),
            (960.0, 350.0),
        ] {
            rt.set_viewport((width, 620.0), 1.0);
            rt.update(|s, _| s.workbench.width = pane);
            for _ in 0..3 {
                rt.frame(0.1);
            }
            rt.settle_all();
            rt.frame(0.0);
            let (panel, _) = rt.presented("right-workbench").unwrap();
            for &key in keys {
                let (item, _) = rt.presented(key).unwrap_or_else(|| panic!("missing {key}"));
                assert!(
                    item[0] >= panel[0] - 0.5
                        && item[0] + item[2] <= panel[0] + panel[2] + 0.5
                        && item[2] >= 16.0,
                    "{key} {item:?} outside {panel:?} at {width}"
                );
            }
        }
    }

    #[test]
    fn compact_toolbar_keeps_diff_actions_inside_the_workbench() {
        let mut state = DesktopState::default();
        crate::scene_active_thread_light(&mut state);
        state.workbench.diff_added = 12345;
        state.workbench.diff_removed = 12345;
        check_compact_toolbar(
            state,
            &[
                "wb-diff-scope-toggle",
                "wb-diff-wrap-toggle",
                "wb-diff-prev-hunk",
                "wb-diff-next-hunk",
                "wb-diff-refresh",
                "wb-diff-mode-toggle",
            ],
        );
    }

    #[test]
    fn compact_toolbar_keeps_file_actions_and_paths_inside_the_workbench() {
        let mut state = DesktopState::default();
        crate::scene_workbench_code_and_checkpoints(&mut state);
        state.workbench.files.selected_lines = Some((12, 125));
        check_compact_toolbar(
            state,
            &[
                "wb-files-breadcrumbs",
                "wb-files-line-badge",
                "wb-files-edit-btn",
                "wb-files-find-btn",
                "wb-files-wrap-btn",
                "wb-files-reveal-btn",
                "wb-files-open-tab",
            ],
        );
    }

    #[test]
    fn compact_toolbar_reveals_the_selected_tab_without_losing_the_close_button() {
        use rune::{Env, Runtime};
        let mut state = DesktopState::default();
        crate::scene_workbench_terminal(&mut state);
        let active = state.workbench.active_tab_id.clone().unwrap();
        let mut rt = Runtime::new(state, crate::view, (1005.0, 620.0), Env::new(false, 1.0));
        for id in [&active[..], "tab:files", &active[..]] {
            rt.update(|s, _| s.workbench.select_tab(id));
            for _ in 0..4 {
                rt.frame(0.1);
            }
            rt.settle_all();
            rt.frame(0.0);
            let (strip, _) = rt.presented("workbench-tab-strip").unwrap();
            let (tab, _) = rt.presented(&format!("wb-tab-{id}")).unwrap();
            assert!(
                tab[0] >= strip[0] - 0.5 && tab[0] + tab[2] <= strip[0] + strip[2] + 0.5,
                "{tab:?} outside {strip:?}"
            );
        }
    }

    #[test]
    fn compact_toolbar_reveals_the_pinned_conversation_from_an_overflowing_strip() {
        use rune::{Env, Runtime};
        let mut state = DesktopState::default();
        crate::scene_workbench_maximized(&mut state);
        for _ in 0..12 {
            state.workbench.open_new_tab();
        }
        let mut rt = Runtime::new(state, crate::view, (1005.0, 620.0), Env::new(false, 1.0));
        for _ in 0..5 {
            rt.frame(0.1);
        }
        rt.settle_all();
        rt.frame(0.0);
        let (strip, _) = rt.presented("workbench-tab-strip").unwrap();
        let (before, _) = rt.presented("wb-tab-fullview-conversation").unwrap();
        assert!(before[0] < strip[0], "expected the last tab to be selected");
        rt.update(|s, _| s.open_full_view_conversation_tab());
        for _ in 0..5 {
            rt.frame(0.1);
        }
        rt.settle_all();
        rt.frame(0.0);
        let (after, _) = rt.presented("wb-tab-fullview-conversation").unwrap();
        assert!(after[0] >= strip[0] - 0.5, "{after:?} outside {strip:?}");
    }

    #[test]
    fn bare_domains_normalize_to_https_while_code_paths_stay_file_queries() {
        assert!(looks_like_url("baidu.com"));
        assert!(looks_like_url("www.baidu.com/s?wd=rust"));
        assert!(looks_like_url("localhost:5173"));
        assert!(looks_like_url("https://github.com/pigcode"));
        assert!(!looks_like_url("src/main.rs"));
        assert!(!looks_like_url("Cargo.toml"));
        assert!(!looks_like_url("README.md"));

        assert_eq!(normalize_browser_url("baidu.com"), "https://baidu.com");
        assert_eq!(
            normalize_browser_url("localhost:3000"),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_browser_url("127.0.0.1:8080/api"),
            "http://127.0.0.1:8080/api"
        );
        assert_eq!(
            normalize_browser_url("https://www.baidu.com/"),
            "https://www.baidu.com/"
        );
    }

    #[test]
    fn subagent_workbench_tab_opens_counts_active_and_renders_cleanly() {
        use pigcode_protocol::{RunId, WorktreeId};

        let mut state = DesktopState::default();
        let parent_id = state
            .active_thread()
            .map(|t| t.id.clone())
            .unwrap_or_else(|| "parent-thread".to_owned());
        let child_id = "sub-child-1".to_owned();

        state.delegated_tasks_by_thread.insert(
            parent_id.clone(),
            vec![
                DelegatedTaskView {
                    id: "task-1".to_owned(),
                    parent_thread_id: ThreadId(parent_id.clone()),
                    parent_run_id: RunId("run-parent-1".to_owned()),
                    child_thread_id: ThreadId(child_id.clone()),
                    child_run_id: Some(RunId("run-child-1".to_owned())),
                    tool_call_id: "call-1".to_owned(),
                    title: "审查代码".to_owned(),
                    role: Some("reviewer".to_owned()),
                    target_agent_id: "claude".to_owned(),
                    target_instance_id: Some("claude:default".to_owned()),
                    target_model_id: Some("claude-sonnet-4-5".to_owned()),
                    isolation: "worktree".to_owned(),
                    worktree_id: Some(WorktreeId("wt-demo".to_owned())),
                    worktree_branch: Some("pigcode/subagent-review".to_owned()),
                    parent_task_id: None,
                    depth: 1,
                    status: DelegatedTaskStatus::Running,
                    work_state: DelegatedTaskWorkState::Working,
                    pending_kind: None,
                    current_activity: Some("Read src/lib.rs".to_owned()),
                    step_count: Some(3),
                    duration_ms: Some(12_000),
                    total_tokens: Some(4_200),
                    result_summary: None,
                    error_message: None,
                    created_at: "2026-12-09T10:00:00Z".to_owned(),
                    updated_at: "2026-12-09T10:00:10Z".to_owned(),
                    completed_at: None,
                },
                DelegatedTaskView {
                    id: "task-2".to_owned(),
                    parent_thread_id: ThreadId(parent_id.clone()),
                    parent_run_id: RunId("run-parent-1".to_owned()),
                    child_thread_id: ThreadId("sub-child-2".to_owned()),
                    child_run_id: Some(RunId("run-child-2".to_owned())),
                    tool_call_id: "call-2".to_owned(),
                    title: "已完成子任务".to_owned(),
                    role: None,
                    target_agent_id: "codex".to_owned(),
                    target_instance_id: None,
                    target_model_id: None,
                    isolation: "shared".to_owned(),
                    worktree_id: None,
                    worktree_branch: None,
                    parent_task_id: None,
                    depth: 1,
                    status: DelegatedTaskStatus::Completed,
                    work_state: DelegatedTaskWorkState::ResultAvailable,
                    pending_kind: None,
                    current_activity: None,
                    step_count: Some(2),
                    duration_ms: Some(4_500),
                    total_tokens: Some(1_100),
                    result_summary: Some("全部通过".to_owned()),
                    error_message: None,
                    created_at: "2026-12-09T09:50:00Z".to_owned(),
                    updated_at: "2026-12-09T09:55:00Z".to_owned(),
                    completed_at: Some("2026-12-09T09:55:00Z".to_owned()),
                },
            ],
        );

        assert_eq!(state.active_delegated_subagent_count(&parent_id), 1);
        assert!(state.is_delegated_child_thread(&child_id));
        assert!(!state.is_delegated_child_thread(&parent_id));

        state.local_host_id = Some(HostId("local".to_owned()));
        state.open_subagent_tab(&child_id, Some("Claude Code · 审查代码"));

        assert_eq!(state.active_thread_tab, format!("subagent:{child_id}"));
        assert!(state.workbench_subagent_drafts.contains_key(&child_id));

        let env = rune::Env::new(true, 2.0);
        let mut rt = rune::Runtime::new(state, crate::view, (1360.0, 820.0), env);
        rt.state.thread_details_open = true;
        rt.frame(0.0);
        assert!(
            rt.find("thread-tab-main").is_some(),
            "main conversation tab must stay visible in thread header"
        );
        assert!(
            rt.find(&format!("thread-tab-subagent-{child_id}"))
                .is_some(),
            "active subagent must render as a tab directly in the main conversation header"
        );
        assert!(
            rt.find(&format!("wb-subagent-diff-{child_id}")).is_some(),
            "worktree-isolated subagent header must expose 查看改动 button"
        );

        // Switch back to main conversation tab to verify ZCode Status Capsule + Activity Popover.
        rt.click("thread-tab-main");
        rt.frame(0.0);
        assert_eq!(rt.state.active_thread_tab, "main");
        assert!(
            rt.find("composer-subagent-status-bar").is_some(),
            "active thread with delegated tasks must render ZCode status capsule above composer"
        );
        assert!(
            rt.find("composer-subagent-capsule-btn").is_some(),
            "status bar must render compact ZCode Status Capsule button"
        );

        // Clicking the ZCode Status Capsule opens the anchored Activity Popover with Directory link.
        rt.click("composer-subagent-capsule-btn");
        rt.frame(0.0);
        assert!(
            rt.state.composer_subagent_popover_open,
            "clicking ZCode Status Capsule must open Activity Popover"
        );
        assert!(
            rt.find("composer-subagent-activity-popover").is_some(),
            "opening capsule must mount ZCode Activity Popover"
        );
        assert!(
            rt.find("composer-subagent-dir-btn").is_some(),
            "Activity Popover must expose bottom Subagent Directory button"
        );

        // Clicking the bottom Subagent Directory entry opens the Directory tab in the main header.
        rt.click("composer-subagent-dir-btn");
        rt.frame(0.0);
        assert!(
            !rt.state.composer_subagent_popover_open,
            "opening Subagent Directory must dismiss the activity popover"
        );
        assert_eq!(rt.state.active_thread_tab, "subagent-directory");
        assert!(
            rt.find("thread-tab-subagent-directory").is_some(),
            "Subagent Directory must render as a tab in the main conversation header"
        );
        assert!(
            rt.find("wb-subagent-directory-root").is_some(),
            "main pane must render ZCode Subagent Directory tab body"
        );
        assert!(rt.find("wb-subagent-dir-active-task-1").is_some());
        assert!(rt.find("wb-subagent-dir-ended-task-2").is_some());

        // Switch back to main conversation tab and verify pending child approval surfaces above
        // the main composer.
        rt.click("thread-tab-main");
        rt.frame(0.0);
        let req_id = pigcode_protocol::RequestId("req-sub-approval-1".to_owned());
        rt.state.store.apply_event_for_host(
            &HostId("local".to_owned()),
            pigcode_protocol::HostEvent::RequestPending {
                request: pigcode_protocol::PendingRequestView {
                    id: req_id.clone(),
                    thread_id: ThreadId(child_id.clone()),
                    run_id: RunId("run-child".to_owned()),
                    kind: pigcode_protocol::PendingRequestKind::Approval,
                    approval: Some(pigcode_protocol::ApprovalPayload {
                        tool_name: "Bash".to_owned(),
                        summary: Some("运行单元测试".to_owned()),
                        command: Some("cargo test".to_owned()),
                        input: None,
                        risk_level: None,
                        allows_session_grant: true,
                    }),
                    questions: None,
                    created_at: "2026-12-10T01:00:00Z".to_owned(),
                },
            },
        );
        rt.invalidate();
        rt.frame(0.0);
        assert!(
            rt.find(&format!("main-subagent-pending-card-{}", req_id.0))
                .is_some(),
            "child pending approval must surface directly above the main chat composer"
        );
        assert!(
            rt.find(&format!("main-subagent-allow-once-{}", req_id.0))
                .is_some()
        );
        assert!(
            rt.find(&format!("main-subagent-deny-{}", req_id.0))
                .is_some()
        );
    }

    #[test]
    fn subagent_mention_and_slash_triggers_handle_cjk_delimiters_and_routing_suffix() {
        let mut state = DesktopState::default();
        // Verify Chinese punctuation before `@` (`1）@Rev`) opens MentionPanel cleanly.
        state.composer.edit.replace_text("1）@Rev");
        state
            .composer
            .edit
            .set_caret(state.composer.edit.text.len());
        state.composer.sync_after_change();

        let cands = state.composer.filtered_candidates();
        let reviewer = cands
            .iter()
            .find(|c| c.section_id == "subagents" && c.label == "@Reviewer")
            .expect("@Reviewer subagent candidate must appear after CJK punctuation delimiter");

        state
            .composer
            .apply_candidate_detail(&reviewer.id)
            .expect("apply @Reviewer pill");
        state.composer.edit.insert("审查 src/lib.rs");
        let payload = state
            .composer
            .build_submission_payload()
            .expect("submission payload");
        assert_eq!(payload.subagent_refs.len(), 1);
        assert_eq!(payload.subagent_refs[0].name, "Reviewer");
        assert!(
            payload
                .body
                .contains(crate::composer::SUBAGENT_ROUTING_MARKER),
            "outgoing prompt must include machine-actionable routing hint"
        );
        assert!(payload.body.contains("profile=\"Reviewer\""));
        assert_eq!(
            crate::composer::strip_subagent_routing_suffix(&payload.body),
            "1）@Reviewer 审查 src/lib.rs"
        );

        // Verify `/` slash trigger also surfaces Subagents (ZCode parity) and inserts atomic pill.
        state.composer.edit.replace_text("/Exp");
        state
            .composer
            .edit
            .set_caret(state.composer.edit.text.len());
        state.composer.sync_after_change();
        let slash_cands = state.composer.filtered_candidates();
        let explore_slash = slash_cands
            .iter()
            .find(|c| c.section_id == "subagents" && c.label == "@Explore")
            .expect("@Explore subagent candidate must appear under slash subagents section");
        state
            .composer
            .apply_candidate_detail(&explore_slash.id)
            .expect("apply /Explore pill");
        state.composer.edit.insert("梳理代码结构");
        let slash_payload = state
            .composer
            .build_submission_payload()
            .expect("slash subagent payload");
        assert_eq!(slash_payload.subagent_refs.len(), 1);
        assert_eq!(slash_payload.subagent_refs[0].name, "Explore");
        assert_eq!(
            crate::composer::strip_subagent_routing_suffix(&slash_payload.body),
            "@Explore 梳理代码结构"
        );
    }

    #[test]
    fn settings_subagents_page_crud_permissions_and_light_dark_headless_render() {
        use crate::state::SettingsSection;

        for dark in [false, true] {
            let mut state = DesktopState::default();
            state.open_settings(SettingsSection::Subagents);
            let env = rune::Env::new(dark, 2.0);
            let mut rt = rune::Runtime::new(state, crate::view, (1280.0, 820.0), env);
            rt.frame(0.0);
            assert!(rt.find("settings-subagents-page").is_some());
            assert!(rt.find("settings-subagent-row-builtin:explore").is_some());
            assert!(rt.find("settings-subagent-row-builtin:reviewer").is_some());
            assert!(rt.find("settings-subagent-row-builtin:general").is_some());
        }

        // Open simplified single-screen editor: advanced tool grid is collapsed by default,
        // and expands cleanly on clicking `高级选项`.
        let mut state = DesktopState::default();
        state.open_settings(SettingsSection::Subagents);
        state.open_subagent_editor_new();
        let env = rune::Env::new(false, 2.0);
        let mut rt = rune::Runtime::new(state, crate::view, (1280.0, 820.0), env);
        rt.frame(0.0);
        assert!(rt.find("settings-subagents-editor").is_some());
        assert!(rt.find("settings-subagent-editor-back").is_some());
        assert!(rt.find("settings-subagent-model-picker-btn").is_some());
        assert!(rt.find("settings-subagent-perm-dd").is_some());
        assert!(
            rt.find("settings-subagent-tools-grid").is_none(),
            "advanced 9-tool allowlist must be collapsed by default to keep editor concise"
        );

        // Open the unified two-column Model Picker popover and verify `自动继承` option renders.
        rt.click("settings-subagent-model-picker-btn");
        rt.frame(0.0);
        assert!(
            rt.find("settings-subagent-model-picker-popover").is_some(),
            "clicking 模型 trigger must open the two-column subagent model picker popover"
        );
        assert!(
            rt.find("settings-subagent-mp-auto").is_some(),
            "subagent model picker popover must include one-click 自动继承"
        );
        rt.click("settings-subagent-mp-auto");
        rt.frame(0.0);
        assert!(
            rt.find("settings-subagent-model-picker-popover").is_none(),
            "selecting 自动继承 must close the model picker popover"
        );

        rt.click("settings-subagent-advanced-toggle");
        rt.state.subagent_editor.tools_mode_custom = true;
        rt.state.subagent_editor.allowed_tools = vec!["Read".into(), "Grep".into(), "Glob".into()];
        rt.invalidate();
        rt.frame(0.0);
        assert!(
            rt.find("settings-subagent-tools-grid").is_some(),
            "expanding 高级选项 with custom tools must render the 9-tool allowlist grid"
        );

        rt.state.subagent_editor.name.replace_text("Security");
        rt.state
            .subagent_editor
            .description
            .replace_text("专注安全审计与权限检查");
        rt.state.subagent_editor.target_agent_id = "claude".to_owned();
        rt.state
            .subagent_editor
            .target_model_id
            .replace_text("opencode-go/deepseek-v4.1-flash");
        rt.state.subagent_editor.isolation = "worktree".to_owned();
        rt.state.subagent_editor.permission_mode = "plan".to_owned();
        rt.state.subagent_editor.read_only = true;
        rt.state.toggle_subagent_editor_tool("WebSearch");
        rt.state
            .subagent_editor
            .system_prompt
            .replace_text("Audit auth boundaries and SQL injection.");
        rt.state.save_subagent_editor();

        assert!(rt.state.subagent_editor.editing_id.is_none());
        let created = rt
            .state
            .subagent_profiles
            .iter()
            .find(|p| p.name == "Security")
            .expect("custom Security profile saved");
        let created_id = created.id.clone();
        assert_eq!(created.target_agent_id.as_deref(), Some("claude"));
        assert_eq!(
            created.target_model_id.as_deref(),
            Some("opencode-go/deepseek-v4.1-flash")
        );
        assert!(created.read_only);
        assert_eq!(created.permission_mode.as_deref(), Some("plan"));
        assert_eq!(
            created.allowed_tools,
            vec!["Read", "Grep", "Glob", "WebSearch"]
        );
        assert!(
            rt.state
                .composer
                .available_subagents
                .iter()
                .any(|c| c.name == "Security"),
            "saved custom subagent must immediately sync to @Subagent composer candidates"
        );

        // Verify search query filtering activates cleanly when non-empty.
        rt.state.subagent_search.replace_text("Security");
        rt.invalidate();
        rt.frame(0.0);
        assert!(
            rt.find(&format!("settings-subagent-row-{created_id}"))
                .is_some()
        );
        assert!(rt.find("settings-subagent-row-builtin:explore").is_none());

        rt.state.delete_or_reset_subagent_profile(&created_id);
        assert!(
            !rt.state
                .subagent_profiles
                .iter()
                .any(|p| p.id == created_id)
        );
    }
}
