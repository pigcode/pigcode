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
use pigcode_computer_use::PermissionState;
use rune::{
    Align, Anim, Color, Cursor, Drag, El, Icon, Phase, ScrollSpec, SurfaceFit, Transition, Tx, col,
    el, hairline, icon, row, text,
};

use crate::browser_pane::{BROWSER_VIEWPORT_PRESETS, BrowserViewportZoom, ResponsiveResizeAxis};
use crate::computer_use_pane::permission_state_label;
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{
    CheckpointItem, CheckpointPhase, DesktopState, FullViewSurface, LocalPreviewProbeStatus,
    WorkbenchDiffScope, WorkbenchTab, WorkbenchTabKind, normalize_checkpoint_label,
};
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::file_viewer;
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;

pub fn build_workbench(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let tab_bar = build_workbench_tab_bar(state, t);
    let dirty_guard = build_dirty_close_guard(state, t);
    let full_view_conversation = state.workbench.maximized
        && state.workbench.full_view_chat.surface == FullViewSurface::Conversation;
    let content = if full_view_conversation {
        crate::ui::thread::build_home_main(state, t, layer)
    } else {
        let pane_body = build_active_tab_content(state, t, layer);
        if state.workbench.maximized {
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
        .fill(t.content_bg)
        .on_layout(|s: &mut DesktopState, rect| {
            if rect[2] > 60.0 {
                s.workbench.rendered_width = rect[2];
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
    let tab_id = state.workbench.files.pending_close_dirty_tab.as_deref()?;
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
                text(format!("「{title}」有未保存修改"))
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
                    .radius(5.0)
                    .center()
                    .fill(t.text_primary)
                    .cursor(t.interactive_cursor())
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| s.confirm_save_and_close_dirty_tab())
                    .child(text("保存并关闭").font(t.ty_small).color(t.content_bg)),
            )
            .child(
                el().key("wb-dirty-discard-close")
                    .role("button")
                    .h(24.0)
                    .px(9.0)
                    .radius(5.0)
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
                    .radius(5.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        s.workbench.files.pending_close_dirty_tab = None;
                    })
                    .child(text("取消").font(t.ty_small).color(t.text_secondary)),
            ),
    )
}

fn build_workbench_tab_bar(state: &DesktopState, t: &PigcodeTheme) -> El {
    let active_id = state.workbench.active_tab_id.as_deref();
    let maximized = state.workbench.maximized;
    let conv_surface_active =
        maximized && state.workbench.full_view_chat.surface == FullViewSurface::Conversation;

    let mut tab_list = row().key("workbench-tab-list").h_full().gap(2.0).center_y();

    // Side Pane Full View: pinned unclosable `[💬 对话]` first tab when maximized.
    if maximized {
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
            .child(
                icon(&icons::MESSAGE_SQUARE, 13.0).color(if conv_surface_active {
                    t.text_primary
                } else {
                    t.text_secondary
                }),
            )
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

    for tab in &state.workbench.tabs {
        let active = !conv_surface_active && active_id == Some(tab.id.as_str());
        let dirty = state.dirty_path_for_workbench_tab(&tab.id).is_some();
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
            s.workbench.open_new_tab();
            s.workbench.full_view_chat.surface = FullViewSurface::SidePane;
            s.workbench.files.ensure_search_index();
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
        .h(36.0)
        .px(8.0)
        .gap(2.0)
        .center_y()
        .child(strip)
        .child(add_btn)
        .child(el().grow(1.0))
        .child(trailing_controls)
}

fn build_panel_tab_pill(tab: &WorkbenchTab, active: bool, dirty: bool, t: &PigcodeTheme) -> El {
    let glyph = tab_icon(&tab.kind);
    let select_id = tab.id.clone();
    let pin_id = tab.id.clone();
    let mid_id = tab.id.clone();
    let close_id = tab.id.clone();

    let icon_color = if active {
        t.text_primary
    } else {
        t.text_secondary
    };

    // Unified tab style matching the bottom terminal drawer:
    // leading icon stays fixed on the left; trailing `×` close sits on the right (always visible
    // on active tab, smoothly revealed on hover for inactive tabs; zero active hover darkening).
    let mut pill = row()
        .key(format!("wb-tab-{}", tab.id))
        .role("tab")
        .h(26.0)
        .min_w(64.0)
        .max_w(168.0)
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
            s.workbench.select_tab(&select_id);
        })
        .on_double_press(move |s: &mut DesktopState| s.workbench.promote_preview(&pin_id))
        .on_middle_press(move |s: &mut DesktopState, _tx: &mut Tx| {
            s.request_close_workbench_tab(&mid_id);
        })
        .child(icon(glyph, 13.0).color(icon_color))
        .child(
            text(tab.title.clone())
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
        WorkbenchTabKind::ComputerUse => &icons::LAPTOP,
        WorkbenchTabKind::Checkpoints => &icons::CLOCK,
    }
}

fn build_active_tab_content(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let Some(active) = state.workbench.active_tab() else {
        return build_new_tab_home(state, t);
    };

    match &active.kind {
        WorkbenchTabKind::NewTab => build_new_tab_home(state, t),
        WorkbenchTabKind::Files => file_viewer::build_files_tab_body(state, t),
        WorkbenchTabKind::Diff => build_diff_tab_body(state, t, layer),
        WorkbenchTabKind::FilePreview(path) => {
            file_viewer::build_standalone_file_tab_body(path, state, t)
        }
        WorkbenchTabKind::Terminal(seq) => build_terminal_tab_body(*seq, state, t),
        WorkbenchTabKind::Browser => build_browser_tab_body(state, t, layer),
        WorkbenchTabKind::ComputerUse => build_computer_use_tab_body(state, t, layer),
        WorkbenchTabKind::Checkpoints => build_checkpoints_tab_body(state, t),
    }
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
    if s.starts_with("http://") || s.starts_with("https://") || s == "about:blank" {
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
    for path in &state.workbench.files.all_files_index {
        if path.to_ascii_lowercase().contains(&q) {
            out.push(path.clone());
            if out.len() >= limit {
                break;
            }
        }
    }
    if out.is_empty() {
        for (entry, _) in state.workbench.files.visible_tree_rows() {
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
    let query = s.workbench.new_tab_query.text.trim().to_owned();
    if query.is_empty() {
        return;
    }
    if looks_like_url(&query) {
        let url = normalize_browser_url(&query);
        s.open_workbench_browser(Some(&url));
        return;
    }
    s.workbench.files.ensure_search_index();
    if let Some(first) = matching_workspace_files(s, &query, 1).into_iter().next() {
        s.workbench.open_file_preview(&first, true);
    }
}

/// Pigcode monochrome graphite `"新标签页"` home launcher:
/// top search/URL jump input + responsive 2-column (1-column `< 340px`) flat hairline surface
/// grid replacing the active `"新标签页"` slot in-place + subtle `"最近关闭"` row when non-empty.
fn build_new_tab_home(state: &DesktopState, t: &PigcodeTheme) -> El {
    let effective_w = if state.workbench.maximized {
        state.workbench.rendered_width.max(state.workbench.width)
    } else if state.workbench.rendered_width > 60.0 {
        state.workbench.rendered_width
    } else {
        state.workbench.width
    };
    let single_col = effective_w < 340.0;
    let query = state.workbench.new_tab_query.text.trim();
    let is_url = looks_like_url(query);
    let matches = if query.is_empty() || is_url {
        Vec::new()
    } else {
        matching_workspace_files(state, query, 6)
    };

    let search_bar = row()
        .key("wb-new-tab-search-wrap")
        .w_full()
        .h(38.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(10.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(icon(&icons::SEARCH, 14.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.workbench.new_tab_query)
                    .plain()
                    .label("搜索文件或输入 URL")
                    .placeholder("搜索文件或输入 URL…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.workbench.new_tab_query)
                    .on_change(|s: &mut DesktopState, _tx| {
                        s.workbench.files.ensure_search_index();
                    })
                    .on_submit(|s: &mut DesktopState, _tx| {
                        submit_new_tab_query(s);
                    })
                    .build(&t.kit)
                    .key("wb_new_tab_query_input"),
            ),
        );

    let mut inner = col().w_full().max_w(420.0).gap(18.0).child(search_bar);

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
                    s.workbench.open_file_preview(&open_path, true);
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

    let diff_badge =
        (state.workbench.diff_file_count > 0).then(|| state.workbench.diff_file_count.to_string());

    let cards = vec![
        new_tab_surface_card(
            "wb-launch-files",
            &icons::FOLDER,
            "文件",
            "浏览项目目录与代码",
            None,
            t,
            |s| {
                s.workbench.open_or_replace_new_tab(WorkbenchTab {
                    id: "tab:files".into(),
                    kind: WorkbenchTabKind::Files,
                    title: "文件".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            },
        ),
        new_tab_surface_card(
            "wb-launch-diff",
            &icons::DIFF_PM,
            "改动",
            "审查当前会话或工作区变更",
            diff_badge.as_deref(),
            t,
            |s| {
                s.open_diff_for_turn_or_session(None);
            },
        ),
        new_tab_surface_card(
            "wb-launch-terminal",
            &icons::TERMINAL,
            "终端",
            "嵌入式实时 PTY 终端",
            None,
            t,
            |s| {
                let _ = s.open_new_workbench_terminal();
            },
        ),
        new_tab_surface_card(
            "wb-launch-checkpoints",
            &icons::CLOCK,
            "检查点",
            "查看并恢复历史快照",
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
        ),
        new_tab_surface_card(
            "wb-launch-browser",
            &icons::GLOBE,
            "浏览器",
            "内置 Chromium (CEF 156) 与零端口 CDP",
            None,
            t,
            |s| {
                s.open_workbench_browser(None);
            },
        ),
        new_tab_surface_card(
            "wb-launch-computer-use",
            &icons::LAPTOP,
            "桌面接管",
            "实时预览、Appshots 与急停保护",
            None,
            t,
            |s| {
                s.workbench.computer_use_pane.active_preview_key = None;
                s.open_workbench_computer_use();
            },
        ),
    ];

    let mut grid = col().w_full().gap(8.0);
    if single_col {
        for card in cards {
            grid = grid.child(card);
        }
    } else {
        let mut iter = cards.into_iter();
        while let Some(left) = iter.next() {
            let mut r = row()
                .w_full()
                .gap(8.0)
                .child(el().grow(1.0).shrink().min_w(0.0).child(left));
            if let Some(right) = iter.next() {
                r = r.child(el().grow(1.0).shrink().min_w(0.0).child(right));
            } else {
                r = r.child(el().grow(1.0).shrink().min_w(0.0));
            }
            grid = grid.child(r);
        }
    }

    inner = inner.child(
        col()
            .w_full()
            .gap(8.0)
            .child(text("打开").font(t.ty_small).color(t.text_muted))
            .child(grid),
    );

    if let Some(last) = state.workbench.recently_closed.last() {
        let title = last.title.clone();
        inner = inner.child(
            col()
                .w_full()
                .gap(8.0)
                .child(hairline(t.hairline).w_full())
                .child(text("最近关闭").font(t.ty_small).color(t.text_muted))
                .child(
                    row()
                        .key("wb-launch-reopen")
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
                        .on_press(|s: &mut DesktopState| s.reopen_last_closed_workbench_tab())
                        .child(icon(&icons::REFRESH, 13.0).color(t.text_muted))
                        .child(
                            text(format!("重新打开「{title}」"))
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        ),
                ),
        );
    }

    col()
        .key("wb-new-tab-home")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .items_center()
        .px(24.0)
        .py(28.0)
        .child(inner)
}

fn new_tab_surface_card(
    key: &'static str,
    glyph: &'static Icon,
    title: &'static str,
    desc: &'static str,
    badge: Option<&str>,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    let mut title_row = row().w_full().min_w(0.0).gap(6.0).center_y().child(
        text(title)
            .font(t.ty_ui_medium)
            .color(t.text_primary)
            .truncate(),
    );
    if let Some(b) = badge {
        title_row = title_row.child(
            el().px(5.0)
                .py(1.0)
                .radius(4.0)
                .fill(t.field_bg)
                .child(text(b.to_owned()).font(t.ty_small).color(t.text_muted)),
        );
    }

    row()
        .key(key)
        .role("button")
        .w_full()
        .min_w(0.0)
        .px(11.0)
        .py(10.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(t.content_bg)
        .border(0.5, t.hairline)
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .press(t.selected)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(on_press)
        .child(
            el().size(28.0, 28.0)
                .radius(7.0)
                .fill(t.field_bg)
                .center()
                .child(icon(glyph, 14.0).color(t.text_secondary)),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(title_row)
                .child(text(desc).font(t.ty_small).color(t.text_muted).truncate()),
        )
}

// ============================================================================
// Diff Tab
// ============================================================================

fn build_diff_tab_body(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let is_split = state.workbench.diff_state.mode() == DiffMode::Split;
    let is_wrapped = state.workbench.diff_state.wrap();
    let file_count = state.workbench.diff_file_count;
    let scope = state.workbench.diff_scope;
    let has_checkpoints = !state.workbench.checkpoints.is_empty();
    let base_cp_id = state.workbench.diff_base_checkpoint_id.as_deref();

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

    let mut summary_bar = row()
        .key("wb-diff-summary")
        .w_full()
        .h(34.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .instant_changes()
        .child(scope_toggle);

    if has_checkpoints {
        let picker_open = state.workbench.diff_base_picker_open;
        let active_label = if let Some(cp_id) = base_cp_id {
            state
                .workbench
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
                s.workbench.diff_base_picker_open = !s.workbench.diff_base_picker_open;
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
        summary_bar = summary_bar.child(picker_btn);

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
            let next = !s.workbench.diff_state.wrap();
            s.workbench.diff_state.set_wrap(next);
        })
        .child(icon(&icons::WRAP_TEXT, 12.0).color(if is_wrapped {
            t.text_primary
        } else {
            t.text_muted
        }));
    if !is_wrapped {
        wrap_btn = wrap_btn.hover(t.hover);
    }

    summary_bar = summary_bar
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
            text(format!("+{}", state.workbench.diff_added))
                .font(t.ty_caption)
                .color(t.success),
        )
        .child(
            text(format!("-{}", state.workbench.diff_removed))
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
                    let _ = s.workbench.diff_state.next_hunk(false, tx);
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
                    let _ = s.workbench.diff_state.next_hunk(true, tx);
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
                    let next = if s.workbench.diff_state.mode() == DiffMode::Unified {
                        DiffMode::Split
                    } else {
                        DiffMode::Unified
                    };
                    s.workbench.diff_state.set_mode(next);
                })
                .child(
                    text(if is_split { "分栏" } else { "统一" })
                        .font(t.ty_small)
                        .color(t.text_secondary),
                ),
        );

    let body = if file_count == 0 && state.workbench.diff_is_live_git {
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
            |s| &s.workbench.diff_state,
            |s| &mut s.workbench.diff_state,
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
        .child(body)
}

fn mount_diff_baseline_popover(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let base_cp_id = state.workbench.diff_base_checkpoint_id.as_deref();
    let scope = state.workbench.diff_scope;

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

    if !state.workbench.checkpoints.is_empty() {
        list = list.child(el().py(3.0).child(hairline(t.hairline).w_full()));
        for cp in &state.workbench.checkpoints {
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
        s.workbench.diff_base_picker_open = false;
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
    let Some(term_state) = state.workbench.terminals.get(&seq) else {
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
        move |s| s.workbench.terminals.get_mut(&seq),
        move |s, tx| s.focus_workbench_terminal(seq, tx),
    );

    col()
        .key(format!("wb-terminal-tab-{seq}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .fill(t.content_bg)
        .child(surface)
}

// ============================================================================
// Browser & Checkpoints Tabs
// ============================================================================

fn build_browser_tab_body(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let bp = &state.workbench.browser_pane;
    let raw_url = state.workbench.browser_url_edit.text.trim();
    let display_url = if raw_url.is_empty() {
        bp.url.clone()
    } else {
        normalize_browser_url(raw_url)
    };
    let copy_url = display_url.clone();
    let open_url = display_url.clone();
    let launch_url = display_url.clone();
    let probe = &state.workbench.browser_probe_snapshot;
    let err_count = bp.diagnostic_error_count();
    let more_open = state.workbench.browser_more_menu_open;
    let cursor = t.interactive_cursor();

    let icon_btn = |key: &'static str, label: &'static str, tip: &'static str| {
        el().key(key)
            .role("button")
            .label(label)
            .help(tip)
            .size(28.0, 28.0)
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
            if s.workbench.browser_url_edit.focused {
                tx.blur();
            }
            s.workbench.browser_pane.go_back();
        })
        .child(icon(&icons::CHEVRON_LEFT, 13.5).color(if bp.can_go_back {
            t.text_primary
        } else {
            t.text_muted
        }));

    let nav_forward = icon_btn("wb-browser-forward-btn", "前进", "前进")
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.workbench.browser_url_edit.focused {
                tx.blur();
            }
            s.workbench.browser_pane.go_forward();
        })
        .child(
            icon(&icons::CHEVRON_RIGHT, 13.5).color(if bp.can_go_forward {
                t.text_primary
            } else {
                t.text_muted
            }),
        );

    let refresh_btn = icon_btn("wb-browser-probe-btn", "刷新页面并检测服务状态", "刷新页面")
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.workbench.browser_url_edit.focused {
                tx.blur();
            }
            let target = normalize_browser_url(s.workbench.browser_url_edit.text.trim());
            if s.workbench.browser_pane.connected && s.workbench.browser_pane.url == target {
                s.workbench.browser_pane.reload();
            } else {
                s.workbench.browser_pane.navigate(&target);
            }
            s.probe_local_preview_url();
        })
        .child(icon(&icons::REFRESH, 13.0).color(t.text_secondary));

    let url_pill = row()
        .grow(1.0)
        .shrink()
        .min_w(120.0)
        .h(30.0)
        .px(11.0)
        .gap(7.0)
        .center_y()
        .radius(15.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(icon(&icons::GLOBE, 13.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&state.workbench.browser_url_edit)
                    .plain()
                    .label("内置浏览器地址栏")
                    .placeholder("输入网址（如 localhost:3000）按回车打开")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.workbench.browser_url_edit)
                    .on_submit(|s: &mut DesktopState, tx: &mut Tx| {
                        let target =
                            normalize_browser_url(s.workbench.browser_url_edit.text.trim());
                        s.workbench.browser_url_edit.replace_text(&target);
                        tx.blur();
                        s.workbench.browser_pane.navigate(&target);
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
        .size(28.0, 28.0)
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
            s.workbench.browser_pane.toggle_responsive_mode();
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
        .size(28.0, 28.0)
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
            s.workbench.browser_more_menu_open = !s.workbench.browser_more_menu_open;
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
                    s.workbench.browser_more_menu_open = false;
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
                    s.workbench.browser_more_menu_open = false;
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
            .child(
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
                    s.workbench.browser_more_menu_open = false;
                    s.workbench.browser_pane.toggle_profile();
                    let label = if s.workbench.browser_pane.shared_profile {
                        "已切换至共享 Profile（支持登录态与人工接管）"
                    } else {
                        "已切换至隔离 Profile（纯内存无痕）"
                    };
                    s.show_toast(label);
                }),
            )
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
                    s.workbench.browser_more_menu_open = false;
                    if let Some(res) = s.workbench.browser_pane.toggle_recording() {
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
                    s.workbench.browser_more_menu_open = false;
                    s.workbench.browser_pane.diagnostics_open =
                        !s.workbench.browser_pane.diagnostics_open;
                }),
            );

        layer.push(scrim("wb-browser-more-scrim", |s: &mut DesktopState| {
            s.workbench.browser_more_menu_open = false;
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
        .px(10.0)
        .gap(5.0)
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
                s.workbench.browser_pane.responsive_zoom_menu_open = false;
                s.workbench.browser_pane.responsive_preset_menu_open =
                    !s.workbench.browser_pane.responsive_preset_menu_open;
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
                        s.workbench.browser_pane.set_responsive_viewport(pw, ph);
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
                s.workbench.browser_pane.responsive_preset_menu_open = false;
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
                    .on_edit(|s: &mut DesktopState| &mut s.workbench.browser_pane.responsive_w_edit)
                    .on_submit(|s: &mut DesktopState, tx: &mut Tx| {
                        tx.blur();
                        s.workbench.browser_pane.commit_responsive_dimension_edits();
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
                    .on_edit(|s: &mut DesktopState| &mut s.workbench.browser_pane.responsive_h_edit)
                    .on_submit(|s: &mut DesktopState, tx: &mut Tx| {
                        tx.blur();
                        s.workbench.browser_pane.commit_responsive_dimension_edits();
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
                s.workbench.browser_pane.responsive_preset_menu_open = false;
                s.workbench.browser_pane.responsive_zoom_menu_open =
                    !s.workbench.browser_pane.responsive_zoom_menu_open;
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
                        s.workbench.browser_pane.set_viewport_zoom(opt);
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
                s.workbench.browser_pane.responsive_zoom_menu_open = false;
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
                if s.workbench.browser_pane.responsive_mode {
                    s.workbench.browser_pane.toggle_responsive_mode();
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
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.take_over())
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
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.return_control())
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
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.return_control())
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
                s.workbench.browser_pane.handle_focus_change(focused);
            })
            .on_pointer_move_local(|s: &mut DesktopState, ev, tx| {
                s.workbench.browser_pane.handle_pointer_move(ev, tx.mods());
            })
            .on_drag(|s: &mut DesktopState, drag, tx| {
                tx.focus("wb-browser-osr-canvas", false);
                s.workbench.browser_pane.handle_drag(drag, tx.mods());
            })
            .on_secondary_press(|s: &mut DesktopState, _point, tx| {
                tx.focus("wb-browser-osr-canvas", false);
                s.workbench.browser_pane.handle_secondary_click(tx.mods());
            })
            .on_wheel(|s: &mut DesktopState, wheel, tx| {
                s.workbench.browser_pane.handle_wheel(wheel, tx.mods())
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
                if is_new_tab_shortcut && s.workbench.browser_pane.focused {
                    s.open_new_workbench_browser_tab();
                    return true;
                }
                s.workbench.browser_pane.handle_key(ev, tx)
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
                .pin(Some(0.0), Some(-8.0), Some(0.0), None)
                .w(8.0)
                .center()
                .cursor(Cursor::ResizeEw)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.workbench.browser_pane.drag_responsive_handle(
                        ResponsiveResizeAxis::Right,
                        d.dx,
                        d.dy,
                        d.phase,
                    );
                    if matches!(d.phase, Phase::Move) {
                        tx.instant();
                    }
                })
                .child(el().size(3.0, 28.0).radius(1.5).fill(t.control_border));
            let bottom_handle = el()
                .key("wb-browser-resize-bottom")
                .pin(None, Some(0.0), Some(-8.0), Some(0.0))
                .h(8.0)
                .center()
                .cursor(Cursor::ResizeNs)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.workbench.browser_pane.drag_responsive_handle(
                        ResponsiveResizeAxis::Bottom,
                        d.dx,
                        d.dy,
                        d.phase,
                    );
                    if matches!(d.phase, Phase::Move) {
                        tx.instant();
                    }
                })
                .child(el().size(28.0, 3.0).radius(1.5).fill(t.control_border));
            let corner_handle = el()
                .key("wb-browser-resize-corner")
                .pin(None, Some(-10.0), Some(-10.0), None)
                .size(12.0, 12.0)
                .cursor(Cursor::ResizeNwse)
                .on_drag(|s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
                    s.workbench.browser_pane.drag_responsive_handle(
                        ResponsiveResizeAxis::Corner,
                        d.dx,
                        d.dy,
                        d.phase,
                    );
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
        let is_offline = matches!(probe, LocalPreviewProbeStatus::Offline { .. });
        let subtitle = if bp.is_loading {
            format!("正在加载 {}…", bp.url)
        } else {
            match probe {
                LocalPreviewProbeStatus::Online {
                    status_code,
                    latency_ms,
                    title,
                } => format!(
                    "本地服务已就绪（HTTP {} · {}ms）{}",
                    status_code.map_or_else(|| "TCP".into(), |c| c.to_string()),
                    latency_ms,
                    title
                        .as_deref()
                        .map(|tt| format!(" · {tt}"))
                        .unwrap_or_default()
                ),
                LocalPreviewProbeStatus::Checking => "正在检测页面状态…".to_owned(),
                LocalPreviewProbeStatus::Offline { reason } => reason.clone(),
                LocalPreviewProbeStatus::Idle => {
                    if bp.cef_dynamic_lib_present && bp.cef_runtime_linked {
                        "在上方地址栏输入网址，或选择常用本地开发端口".to_owned()
                    } else {
                        "未检测到内置浏览器运行时，请安装完整发布包".to_owned()
                    }
                }
            }
        };

        let mut quick_ports = row().gap(6.0).center_y().wrap();
        for port in [3000u16, 5173, 8080, 4000] {
            let chip_url = format!("http://localhost:{port}");
            let active = display_url.trim_end_matches('/') == chip_url;
            let click_url = chip_url.clone();
            let mut chip = el()
                .key(format!("wb-browser-port-{port}"))
                .role("button")
                .h(26.0)
                .px(10.0)
                .radius(13.0)
                .center()
                .border(0.5, t.hairline)
                .fill(if active { t.surface_active } else { t.field_bg })
                .cursor(cursor)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.browser_url_edit.replace_text(&click_url);
                    s.workbench.browser_pane.navigate(&click_url);
                    s.probe_local_preview_url();
                })
                .child(
                    text(format!("localhost:{port}"))
                        .font(t.ty_small)
                        .color(if active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .single_line(),
                );
            if !active {
                chip = chip.hover(t.hover);
            }
            quick_ports = quick_ports.child(chip);
        }

        let mut actions = row().gap(8.0).pt(4.0).center_y().child(
            row()
                .key("wb-browser-launch-osr")
                .role("button")
                .h(30.0)
                .px(14.0)
                .gap(6.0)
                .center_y()
                .radius(15.0)
                .fill(t.text_primary)
                .cursor(cursor)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.browser_url_edit.replace_text(&launch_url);
                    s.workbench.browser_pane.navigate(&launch_url);
                    s.probe_local_preview_url();
                })
                .child(icon(&icons::GLOBE, 12.5).color(t.content_bg))
                .child(
                    text(if bp.is_loading {
                        "加载中…"
                    } else {
                        "打开当前网址"
                    })
                    .font(t.ty_caption)
                    .color(t.content_bg),
                ),
        );
        if is_offline {
            actions = actions.child(
                row()
                    .key("wb-browser-start-terminal")
                    .role("button")
                    .h(30.0)
                    .px(12.0)
                    .gap(6.0)
                    .center_y()
                    .radius(15.0)
                    .border(0.5, t.control_border)
                    .cursor(cursor)
                    .hover(t.hover)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        let _ = s.open_new_workbench_terminal();
                    })
                    .child(icon(&icons::TERMINAL, 12.5).color(t.text_secondary))
                    .child(
                        text("在终端启动开发服务")
                            .font(t.ty_caption)
                            .color(t.text_primary),
                    ),
            );
        }

        col().w_full().grow(1.0).center().px(24.0).py(24.0).child(
            col()
                .key("wb-browser-status-card")
                .w_full()
                .max_w(380.0)
                .items_center()
                .gap(12.0)
                .child(
                    el().size(40.0, 40.0)
                        .radius(20.0)
                        .center()
                        .fill(t.field_bg)
                        .child(icon(&icons::GLOBE, 18.0).color(t.text_secondary)),
                )
                .child(
                    text("内置浏览器")
                        .font(t.ty_ui_medium)
                        .color(t.text_primary),
                )
                .child(text(subtitle).font(t.ty_caption).color(t.text_muted).wrap())
                .child(quick_ports)
                .child(actions),
        )
    };

    let mut viewport = col()
        .key("wb-browser-viewport-box")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .on_layout(|s: &mut DesktopState, rect| {
            s.workbench.browser_pane.handle_layout(rect);
        })
        .child(viewport_body);

    // Floating centered bottom takeover pill inside viewport (zero height shift!).
    if let Some(pill) = takeover_pill {
        viewport = viewport.child(
            row()
                .pin(None, Some(0.0), Some(14.0), Some(0.0))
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
                                &mut s.workbench.browser_pane.dialog_input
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
                        s.workbench.browser_pane.reply_to_dialog(id, false)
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
                    s.workbench.browser_pane.reply_to_dialog(id, true)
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
                                match s.workbench.browser_pane.save_compiled_skill_to_profile() {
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
                                s.workbench.browser_pane.skill_drawer_open = false;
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

fn build_computer_use_tab_body(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let cu = &state.workbench.computer_use_pane;
    let tripped = cu.kill_switch.is_tripped();
    let cursor = t.interactive_cursor();
    let picker_open = state.workbench.cu_window_picker_open;
    let more_open = state.workbench.cu_more_menu_open;

    let (scr_st, ax_st, inp_st) = match &cu.permissions {
        Some(p) => (p.screen_capture, p.accessibility, p.input_monitoring),
        None => (
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
        ),
    };
    let missing_core_perm =
        matches!(scr_st, PermissionState::Denied) || matches!(ax_st, PermissionState::Denied);

    // Compact window / display dropdown capsule (`主显示器` or selected window's app name).
    let mut win_picker = row()
        .key("wb-cu-window-picker")
        .role("button")
        .label("选择目标窗口或显示器")
        .help("切换预览与操作目标窗口")
        .h(28.0)
        .max_w(188.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .radius(14.0)
        .fill(if picker_open {
            t.surface_active
        } else {
            t.field_bg
        })
        .border(0.5, t.control_border)
        .cursor(cursor)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.workbench.cu_more_menu_open = false;
            s.workbench.cu_window_picker_open = !s.workbench.cu_window_picker_open;
            if s.workbench.cu_window_picker_open && s.workbench.computer_use_pane.windows.is_empty()
            {
                s.workbench.computer_use_pane.refresh_environment();
            }
        })
        .child(icon(&icons::LAPTOP, 13.0).color(t.text_secondary))
        .child(
            text(cu.active_target_label())
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(icon(&icons::CHEVRON_DOWN, 10.5).color(t.text_muted));
    if !picker_open {
        win_picker = win_picker.hover(t.hover).press(t.selected);
    }

    if picker_open {
        let mut list = col().w_full().max_h(260.0).gap(2.0).scroll(ScrollSpec {
            stick_bottom: false,
        });
        let whole_active = cu.selected_window_id.is_none();
        let mut whole_row = row()
            .key("wb-cu-win-all")
            .role("button")
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .fill(if whole_active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(cursor)
            .on_press(|s: &mut DesktopState| {
                s.workbench.computer_use_pane.selected_window_id = None;
                s.workbench.cu_window_picker_open = false;
            })
            .child(
                text("主显示器")
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
            );
        if !whole_active {
            whole_row = whole_row.hover(t.hover);
        } else {
            whole_row = whole_row.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
        }
        list = list.child(whole_row);

        for win in cu
            .windows
            .iter()
            .filter(|w| !w.is_sensitive_excluded)
            .take(16)
        {
            let wid = win.window_id.clone();
            let active = cu.selected_window_id.as_deref() == Some(wid.as_str());
            let label = if win.app_name.is_empty() {
                win.title.clone()
            } else {
                win.app_name.clone()
            };
            let mut wrow = row()
                .key(format!("wb-cu-win-{wid}"))
                .role("button")
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .fill(if active {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(cursor)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.computer_use_pane.selected_window_id = Some(wid.clone());
                    s.workbench.cu_window_picker_open = false;
                })
                .child(
                    text(label)
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                );
            if !active {
                wrow = wrow.hover(t.hover);
            } else {
                wrow = wrow.child(icon(&icons::CHECK, 12.0).color(t.text_primary));
            }
            list = list.child(wrow);
        }

        let card = col()
            .key("wb-cu-window-popover")
            .w(232.0)
            .padding(5.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .child(list)
            .child(el().py(2.0).child(hairline(t.hairline).w_full()))
            .child(
                row()
                    .key("wb-cu-refresh-env-quick")
                    .role("button")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .radius(6.0)
                    .cursor(cursor)
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| {
                        s.workbench.computer_use_pane.refresh_environment();
                    })
                    .child(icon(&icons::REFRESH, 12.0).color(t.text_secondary))
                    .child(
                        text("刷新窗口与权限状态")
                            .font(t.ty_small)
                            .color(t.text_secondary),
                    ),
            );

        layer.push(scrim("wb-cu-window-scrim", |s: &mut DesktopState| {
            s.workbench.cu_window_picker_open = false;
        }));
        layer.push(popover::anchored(
            &t.kit,
            card,
            "wb-cu-window-picker",
            Placement::BottomStart,
            6.0,
        ));
    }

    let capture_btn = el()
        .key("wb-cu-capture-once")
        .role("button")
        .label("抓取单帧预览")
        .help("抓取当前目标预览")
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .cursor(cursor)
        .hover(t.hover)
        .press(t.selected)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.workbench.computer_use_pane.capture_preview(false);
        })
        .child(icon(&icons::EYE, 14.0).color(t.text_secondary));

    let mut stream_btn = el()
        .key("wb-cu-live-stream-btn")
        .role("button")
        .label("开启/关闭实时脱敏画面流")
        .help(if cu.live_stream_enabled {
            "关闭实时画面流"
        } else {
            "开启 2 fps 实时脱敏画面流"
        })
        .size(28.0, 28.0)
        .radius(6.0)
        .center()
        .fill(if cu.live_stream_enabled {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .cursor(cursor)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.workbench.computer_use_pane.toggle_live_stream();
        })
        .child(
            icon(&icons::ACTIVITY, 13.5).color(if cu.live_stream_enabled {
                t.text_primary
            } else {
                t.text_secondary
            }),
        );
    if !cu.live_stream_enabled {
        stream_btn = stream_btn.hover(t.hover).press(t.selected);
    } else {
        stream_btn = stream_btn.child(
            el().absolute(19.0, 5.0)
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(t.success)
                .a11y_hidden(),
        );
    }

    let kill_btn = row()
        .key("wb-cu-kill-switch")
        .role("button")
        .label("Computer Use 紧急停止开关")
        .help("立即中断所有正在运行的桌面动作")
        .h(26.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(13.0)
        .fill(if tripped { t.danger } else { t.field_bg })
        .border(0.5, if tripped { t.danger } else { t.control_border })
        .cursor(cursor)
        .on_press(|s: &mut DesktopState| {
            s.workbench.computer_use_pane.trip_or_reset_kill_switch();
        })
        .child(icon(&icons::STOP_CIRCLE, 12.0).color(if tripped { t.content_bg } else { t.danger }))
        .child(
            text(if tripped {
                "已急停 · 复位"
            } else {
                "急停"
            })
            .font(t.ty_small)
            .color(if tripped { t.content_bg } else { t.danger })
            .single_line(),
        );

    let mut more_btn = el()
        .key("wb-cu-more-btn")
        .role("button")
        .label("更多桌面控制选项")
        .help("Appshot、AX/审计、人工接管、防自拍与权限状态")
        .size(28.0, 28.0)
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
            s.workbench.cu_window_picker_open = false;
            s.workbench.cu_more_menu_open = !s.workbench.cu_more_menu_open;
        })
        .child(icon(&icons::MORE_HORIZONTAL, 14.0).color(t.text_secondary));
    if !more_open {
        more_btn = more_btn.hover(t.hover).press(t.selected);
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

        let perm_row =
            |key: &'static str,
             label: &'static str,
             st: PermissionState,
             kind: pigcode_computer_use_native::OsPermissionKind| {
                let needs_grant = !matches!(
                    st,
                    PermissionState::Granted | PermissionState::NotApplicable
                );
                let dot_color = match st {
                    PermissionState::Granted | PermissionState::NotApplicable => t.success,
                    PermissionState::Denied => t.danger,
                    PermissionState::NotDetermined => t.text_muted,
                };
                let mut r = row()
                    .key(key)
                    .w_full()
                    .h(26.0)
                    .px(8.0)
                    .gap(7.0)
                    .center_y()
                    .radius(6.0)
                    .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
                    .child(
                        text(label)
                            .font(t.ty_small)
                            .color(t.text_secondary)
                            .grow(1.0),
                    )
                    .child(
                        text(permission_state_label(st))
                            .font(t.ty_small)
                            .color(if needs_grant { t.danger } else { t.text_muted })
                            .single_line(),
                    );
                if needs_grant {
                    r = r.role("button").cursor(cursor).hover(t.hover).on_press(
                        move |s: &mut DesktopState| {
                            let msg = s.workbench.computer_use_pane.request_permission(kind);
                            s.show_toast(msg);
                            s.workbench.computer_use_pane.refresh_environment();
                        },
                    );
                }
                r
            };

        let card = col()
            .key("wb-cu-more-popover")
            .w(248.0)
            .padding(5.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.elevated_bg)
            .border(0.5, t.control_border)
            .box_shadow(t.overlay_shadow_key)
            .child(
                menu_row(
                    "wb-cu-appshot-btn",
                    &icons::SPARK,
                    "Appshot（截图 + 控件树）".into(),
                    None,
                )
                .on_press(|s: &mut DesktopState| {
                    s.workbench.cu_more_menu_open = false;
                    s.workbench.computer_use_pane.capture_preview(true);
                }),
            )
            .child(
                menu_row(
                    "wb-cu-inspector-btn",
                    &icons::FILE,
                    "AX 控件树与审计日志".into(),
                    if cu.inspector_drawer_open {
                        Some(("已展开".into(), t.text_muted))
                    } else {
                        None
                    },
                )
                .on_press(|s: &mut DesktopState| {
                    s.workbench.cu_more_menu_open = false;
                    s.workbench.computer_use_pane.inspector_drawer_open =
                        !s.workbench.computer_use_pane.inspector_drawer_open;
                    if s.workbench.computer_use_pane.inspector_drawer_open {
                        s.workbench.computer_use_pane.refresh_audit_tail();
                    }
                }),
            )
            .child(
                menu_row(
                    "wb-cu-takeover-toggle",
                    &icons::HAND,
                    if cu.human_taken_over {
                        "恢复自动控制".into()
                    } else {
                        "人工接管桌面".into()
                    },
                    if cu.human_taken_over {
                        Some(("人工中".into(), t.warning))
                    } else {
                        None
                    },
                )
                .on_press(|s: &mut DesktopState| {
                    s.workbench.cu_more_menu_open = false;
                    s.workbench.computer_use_pane.toggle_human_takeover();
                }),
            )
            .child(
                menu_row(
                    "wb-cu-exclude-self",
                    &icons::SHIELD_CHECK,
                    "防自拍隐藏 Pigcode".into(),
                    Some((
                        if cu.exclude_self_from_capture {
                            "已开启".into()
                        } else {
                            "已关闭".into()
                        },
                        t.text_muted,
                    )),
                )
                .on_press(|s: &mut DesktopState| {
                    s.workbench
                        .computer_use_pane
                        .toggle_exclude_self_from_capture();
                }),
            )
            .child(el().py(2.0).child(hairline(t.hairline).w_full()))
            .child(
                row().w_full().px(8.0).py(2.0).center_y().child(
                    text(format!("系统权限 · {}", cu.tier_label()))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .grow(1.0),
                ),
            )
            .child(perm_row(
                "wb-cu-perm-screen",
                "屏幕录制",
                scr_st,
                pigcode_computer_use_native::OsPermissionKind::ScreenCapture,
            ))
            .child(perm_row(
                "wb-cu-perm-ax",
                "辅助功能",
                ax_st,
                pigcode_computer_use_native::OsPermissionKind::Accessibility,
            ))
            .child(perm_row(
                "wb-cu-perm-input",
                "输入监控",
                inp_st,
                pigcode_computer_use_native::OsPermissionKind::InputMonitoring,
            ))
            .child(
                menu_row(
                    "wb-cu-refresh-env",
                    &icons::REFRESH,
                    "重新检测环境与权限".into(),
                    None,
                )
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.refresh_environment();
                }),
            );

        layer.push(scrim("wb-cu-more-scrim", |s: &mut DesktopState| {
            s.workbench.cu_more_menu_open = false;
        }));
        layer.push(popover::anchored(
            &t.kit,
            card,
            "wb-cu-more-btn",
            Placement::BottomEnd,
            6.0,
        ));
    }

    let mut top_bar = row()
        .key("wb-cu-toolbar")
        .w_full()
        .h(42.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(win_picker);

    if missing_core_perm {
        top_bar = top_bar.child(
            row()
                .key("wb-cu-perm-warn")
                .role("button")
                .h(26.0)
                .px(9.0)
                .gap(5.0)
                .center_y()
                .radius(13.0)
                .border(0.5, t.danger)
                .cursor(cursor)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.cu_more_menu_open = true;
                })
                .child(el().size(6.0, 6.0).radius(3.0).fill(t.danger))
                .child(
                    text("需系统授权")
                        .font(t.ty_small)
                        .color(t.danger)
                        .single_line(),
                ),
        );
    }

    top_bar = top_bar
        .child(el().grow(1.0))
        .child(capture_btn)
        .child(stream_btn)
        .child(kill_btn)
        .child(more_btn);

    // Recessed neutral stage framing captured windows cleanly (avoiding giant stretched 1.8x
    // black bricks for compact portrait windows like macOS Calculator).
    let active_thread_prefix = match &state.home_view {
        crate::state::HomeView::Thread(tid) => Some(format!("{tid}::")),
        _ => None,
    };
    let active_win_preview = cu
        .active_preview_key
        .as_deref()
        .filter(|k| {
            active_thread_prefix
                .as_deref()
                .is_some_and(|prefix| k.starts_with(prefix))
        })
        .and_then(|k| cu.window_preview(k))
        .filter(|wp| wp.frame_count > 0);
    let display_frame_size = active_win_preview
        .and_then(|wp| wp.last_frame_size)
        .or(cu.last_frame_size);
    let body = if let Some((width, height)) = display_frame_size {
        let cap_label = active_win_preview
            .map(|wp| wp.label.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| cu.display_capture_label());
        let meta = format!(
            "{cap_label} · {width}×{height}{}{}",
            cu.last_redacted_regions
                .filter(|&n| n > 0)
                .map(|n| format!(" · 已脱敏 {n} 处敏感区域"))
                .unwrap_or_else(|| " · 隐私区域已保护".to_owned()),
            cu.last_appshot_ax_nodes
                .map(|n| format!(" · {n} 个控件"))
                .unwrap_or_default()
        );
        // Frame near logical size (assuming ~2x Retina capture on compact windows, capped smoothly).
        let cap_w = ((width as f32) * 0.62).clamp(240.0, 960.0);
        let cap_h = ((height as f32) * 0.62).clamp(180.0, 760.0);

        col()
            .key("wb-cu-preview-wrap")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                col()
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .min_h(0.0)
                    .fill(t.field_bg)
                    .padding(16.0)
                    .center()
                    .child(
                        el().key("wb-cu-preview-pixels")
                            .w_full()
                            .h_full()
                            .max_w(cap_w)
                            .max_h(cap_h)
                            .radius(10.0)
                            .clip_rounded(10.0)
                            .fill(t.content_bg)
                            .border(0.5, t.control_border)
                            .box_shadow(t.overlay_shadow_key)
                            .pixels_fit(
                                active_win_preview
                                    .map(|wp| &wp.pixels)
                                    .unwrap_or(&cu.pixels),
                                SurfaceFit::Fit,
                            ),
                    ),
            )
            .child(hairline(t.hairline).w_full())
            .child(
                row()
                    .w_full()
                    .h(26.0)
                    .px(12.0)
                    .center_y()
                    .child(text(meta).font(t.ty_small).color(t.text_muted).truncate()),
            )
    } else {
        let mut card = col()
            .key("wb-cu-empty-card")
            .w_full()
            .max_w(380.0)
            .items_center()
            .gap(10.0)
            .child(
                el().size(40.0, 40.0)
                    .radius(20.0)
                    .center()
                    .fill(t.field_bg)
                    .child(icon(&icons::LAPTOP, 18.0).color(t.text_secondary)),
            )
            .child(
                text("桌面实时画面")
                    .font(t.ty_ui_medium)
                    .color(t.text_primary),
            )
            .child(
                text(format!(
                    "已识别 {} 块显示器、{} 个可见窗口；密码管理器、终端与系统安全弹窗默认受保护。",
                    cu.displays.len(),
                    cu.windows.len()
                ))
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
            )
            .child(
                row().gap(8.0).pt(4.0).child(
                    row()
                        .role("button")
                        .h(30.0)
                        .px(14.0)
                        .gap(6.0)
                        .center_y()
                        .radius(15.0)
                        .fill(t.text_primary)
                        .cursor(cursor)
                        .on_press(|s: &mut DesktopState| {
                            s.workbench.computer_use_pane.capture_preview(true);
                        })
                        .child(icon(&icons::SPARK, 12.5).color(t.content_bg))
                        .child(text("立即采集预览").font(t.ty_caption).color(t.content_bg)),
                ),
            );
        if let Some(err) = &cu.last_error {
            card = card.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
        }
        col()
            .w_full()
            .grow(1.0)
            .center()
            .px(24.0)
            .py(24.0)
            .child(card)
    };

    let mut root = col()
        .key("wb-cu-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(top_bar)
        .child(hairline(t.hairline).w_full())
        .child(body);

    if cu.inspector_drawer_open {
        let mut drawer = col()
            .key("wb-cu-inspector-drawer")
            .w_full()
            .h(160.0)
            .px(10.0)
            .py(6.0)
            .gap(4.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .fill(t.field_bg)
            .child(
                text(format!(
                    "Appshot AX 语义节点（{}）· 审计日志（{}）",
                    cu.last_appshot_nodes.len(),
                    cu.audit_lines.len()
                ))
                .font(t.ty_small)
                .color(t.text_primary),
            );
        if cu.last_appshot_nodes.is_empty() && cu.audit_lines.is_empty() {
            drawer = drawer.child(
                text("在「⋯」菜单点击 Appshot 即可抓取当前窗口控件树，Agent 执行动作后会在此显示脱敏审计记录")
                    .font(t.ty_small)
                    .color(t.text_muted)
                    .wrap(),
            );
        } else {
            for node in cu.last_appshot_nodes.iter().take(20) {
                let name = node.name.as_deref().unwrap_or("");
                let val = node
                    .value
                    .as_deref()
                    .map(|v| format!(" = {v}"))
                    .unwrap_or_default();
                drawer = drawer.child(
                    text(format!("[{}] {} 「{name}」{val}", node.id, node.role))
                        .font(t.ty_cv_mono)
                        .color(t.text_secondary)
                        .truncate(),
                );
            }
            for line in cu.audit_lines.iter().take(10) {
                drawer = drawer.child(
                    text(line.clone())
                        .font(t.ty_cv_mono)
                        .color(t.text_muted)
                        .truncate(),
                );
            }
        }
        root = root.child(hairline(t.hairline).w_full()).child(drawer);
    }

    root
}

fn build_checkpoints_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let toolbar = row()
        .key("wb-checkpoints-toolbar")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(
            text(format!("{} 个检查点", state.workbench.checkpoints.len()))
                .font(t.ty_caption)
                .color(t.text_secondary)
                .grow(1.0),
        )
        .child(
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
                .child(text("创建检查点").font(t.ty_small).color(t.text_secondary)),
        );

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

    if state.workbench.checkpoints.is_empty() {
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
        for cp in &state.workbench.checkpoints {
            let confirming =
                state.workbench.confirming_checkpoint_id.as_deref() == Some(cp.id.as_str());
            list = list.child(checkpoint_card(cp, confirming, t));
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

fn checkpoint_card(cp: &CheckpointItem, confirming: bool, t: &PigcodeTheme) -> El {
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

    let actions = if confirming {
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
                        s.workbench.confirming_checkpoint_id = None;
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
            .child(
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
                        s.workbench.confirming_checkpoint_id = Some(cp_id.clone());
                    })
                    .child(text("恢复").font(t.ty_small).color(t.text_body)),
            )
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

#[cfg(test)]
mod tests {
    use super::{looks_like_url, normalize_browser_url};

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
}
