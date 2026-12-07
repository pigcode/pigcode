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
    Align, Anim, Color, El, Icon, ScrollSpec, SurfaceFit, Transition, Tx, col, el, hairline, icon,
    row, text,
};

use crate::computer_use_pane::permission_state_label;
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{Placement, TextInput, popover, scrim};

use crate::state::{
    CheckpointItem, CheckpointPhase, DesktopState, LocalPreviewProbeStatus, WorkbenchDiffScope,
    WorkbenchTab, WorkbenchTabKind, normalize_checkpoint_label,
};
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::file_viewer;
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;

pub fn build_workbench(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let tab_bar = build_workbench_tab_bar(state, t);
    let dirty_guard = build_dirty_close_guard(state, t);
    let content = build_active_tab_content(state, t, layer);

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

    let mut tab_list = row().key("workbench-tab-list").h_full().gap(2.0).center_y();

    for tab in &state.workbench.tabs {
        let active = active_id == Some(tab.id.as_str());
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
            s.workbench.files.ensure_search_index();
        })
        .child(icon(&icons::PLUS, 13.5).color(t.text_secondary));

    let maximized = state.workbench.maximized;
    let mut max_btn = el()
        .key("workbench-maximize-btn")
        .role("button")
        .label(if maximized {
            "还原右侧工作台"
        } else {
            "最大化右侧工作台"
        })
        .help(if maximized {
            "还原右侧工作台"
        } else {
            "最大化右侧工作台"
        })
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .cursor(t.interactive_cursor())
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if maximized {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.toggle_workbench_maximize();
        })
        .child(
            icon(
                if maximized {
                    &icons::MINIMIZE_2
                } else {
                    &icons::MAXIMIZE_2
                },
                13.5,
            )
            .color(if maximized {
                t.text_primary
            } else {
                t.text_secondary
            }),
        );
    if !maximized {
        max_btn = max_btn.hover(t.hover).press(t.selected);
    }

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

    let trailing_controls = row()
        .key("workbench-layout-controls")
        .gap(2.0)
        .center_y()
        .child(max_btn)
        .child(right_toggle_btn);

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
        WorkbenchTabKind::Browser => build_browser_tab_body(state, t),
        WorkbenchTabKind::ComputerUse => build_computer_use_tab_body(state, t),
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
        s.workbench.browser_url_edit.replace_text(&url);
        s.workbench.open_or_replace_new_tab(WorkbenchTab {
            id: "tab:browser".into(),
            kind: WorkbenchTabKind::Browser,
            title: "浏览器".into(),
            badge: None,
            closable: true,
            preview: false,
        });
        s.workbench.browser_pane.navigate(&url);
        s.probe_local_preview_url();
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
                    s.workbench.browser_url_edit.replace_text(&url_for_click);
                    s.workbench.open_or_replace_new_tab(WorkbenchTab {
                        id: "tab:browser".into(),
                        kind: WorkbenchTabKind::Browser,
                        title: "浏览器".into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                    s.workbench.browser_pane.navigate(&url_for_click);
                    s.probe_local_preview_url();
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
                s.workbench.open_or_replace_new_tab(WorkbenchTab {
                    id: "tab:browser".into(),
                    kind: WorkbenchTabKind::Browser,
                    title: "浏览器".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
                s.probe_local_preview_url();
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
                s.workbench.open_or_replace_new_tab(WorkbenchTab {
                    id: "tab:computer-use".into(),
                    kind: WorkbenchTabKind::ComputerUse,
                    title: "桌面接管".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
                s.workbench.computer_use_pane.refresh_environment();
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

fn build_browser_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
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

    let nav_back = el()
        .key("wb-browser-back-btn")
        .role("button")
        .label("后退")
        .help("后退")
        .size(24.0, 24.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.workbench.browser_url_edit.focused {
                tx.blur();
            }
            s.workbench.browser_pane.go_back();
        })
        .child(icon(&icons::CHEVRON_LEFT, 12.5).color(if bp.can_go_back {
            t.text_primary
        } else {
            t.text_muted
        }));

    let nav_forward = el()
        .key("wb-browser-forward-btn")
        .role("button")
        .label("前进")
        .help("前进")
        .size(24.0, 24.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .hover(t.hover)
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
            if s.workbench.browser_url_edit.focused {
                tx.blur();
            }
            s.workbench.browser_pane.go_forward();
        })
        .child(
            icon(&icons::CHEVRON_RIGHT, 12.5).color(if bp.can_go_forward {
                t.text_primary
            } else {
                t.text_muted
            }),
        );

    let url_bar = row()
        .key("wb-browser-toolbar")
        .w_full()
        .h(38.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .child(nav_back)
        .child(nav_forward)
        .child(
            el().key("wb-browser-probe-btn")
                .role("button")
                .label("刷新页面并检测服务状态")
                .help("刷新页面")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    if s.workbench.browser_url_edit.focused {
                        tx.blur();
                    }
                    let target = normalize_browser_url(s.workbench.browser_url_edit.text.trim());
                    if s.workbench.browser_pane.connected && s.workbench.browser_pane.url == target
                    {
                        s.workbench.browser_pane.reload();
                    } else {
                        s.workbench.browser_pane.navigate(&target);
                    }
                    s.probe_local_preview_url();
                })
                .child(icon(&icons::REFRESH, 12.5).color(t.text_secondary)),
        )
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(26.0)
                .px(8.0)
                .gap(6.0)
                .center_y()
                .radius(6.0)
                .fill(t.field_bg)
                .border(0.5, t.control_border)
                .child(icon(&icons::GLOBE, 13.0).color(t.text_muted))
                .child(
                    el().grow(1.0).shrink().min_w(0.0).child(
                        TextInput::new(&state.workbench.browser_url_edit)
                            .plain()
                            .label("内置浏览器地址栏")
                            .placeholder("输入网址（如 baidu.com 或 localhost:3000）按回车打开")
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
                ),
        )
        .child(
            el().key("wb-browser-new-tab-btn")
                .role("button")
                .label("新建网页标签")
                .help("在内置浏览器中打开新网页标签 (Cmd+T)")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    let home = s.workbench.browser_pane.effective_homepage();
                    s.workbench.browser_pane.open_new_webpage_tab(&home);
                })
                .child(icon(&icons::PLUS, 12.5).color(t.text_secondary)),
        )
        .child({
            let mut btn = row()
                .key("wb-browser-profile-btn")
                .role("button")
                .label("切换隔离/共享浏览器 Profile")
                .help("隔离 Profile（纯内存无痕）与共享 Profile（登录态复用）切换")
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if bp.shared_profile {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.browser_pane.toggle_profile();
                    let label = if s.workbench.browser_pane.shared_profile {
                        "已切换至共享 Profile（支持登录态与人工接管）"
                    } else {
                        "已切换至隔离 Profile（纯内存无痕）"
                    };
                    s.show_toast(label);
                })
                .child(icon(&icons::SHIELD, 11.5).color(t.text_secondary))
                .child(
                    text(if bp.shared_profile {
                        "共享"
                    } else {
                        "隔离"
                    })
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .single_line(),
                );
            if !bp.shared_profile {
                btn = btn.hover(t.hover);
            }
            btn
        })
        .child({
            let rec_active = bp.recording || bp.skill_drawer_open;
            let mut btn = row()
                .key("wb-browser-record-btn")
                .role("button")
                .label(if bp.recording {
                    "停止录制并编译为 SKILL.md"
                } else {
                    "录制操作并生成可复用 SKILL.md"
                })
                .help("录制人工在内置浏览器中的点击与输入（敏感密码自动脱敏），一键编译为 SKILL.md")
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(
                    0.5,
                    if bp.recording {
                        t.danger
                    } else {
                        t.control_border
                    },
                )
                .fill(if bp.recording {
                    t.danger
                } else if bp.skill_drawer_open {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    if let Some(res) = s.workbench.browser_pane.toggle_recording() {
                        match res {
                            Ok(slug) => s.show_toast(format!("已编译录制流程为技能 `{slug}`")),
                            Err(err) => s.show_toast(format!("编译录制技能失败：{err}")),
                        }
                    } else {
                        s.show_toast("开始录制浏览器操作（登录/密码页自动脱敏）");
                    }
                })
                .child(el().size(6.0, 6.0).radius(3.0).fill(if bp.recording {
                    t.content_bg
                } else {
                    t.danger
                }))
                .child(
                    text(if bp.recording {
                        format!("停止 ({})", bp.recorded_steps.len())
                    } else {
                        "录制".to_owned()
                    })
                    .font(t.ty_small)
                    .color(if bp.recording {
                        t.content_bg
                    } else {
                        t.text_secondary
                    })
                    .single_line(),
                );
            if !rec_active {
                btn = btn.hover(t.hover);
            }
            btn
        })
        .child({
            let mut btn = row()
                .key("wb-browser-diag-btn")
                .role("button")
                .label("展开控制台与网络诊断")
                .help("Console / Network 报错诊断抽屉")
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if bp.diagnostics_open {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.browser_pane.diagnostics_open =
                        !s.workbench.browser_pane.diagnostics_open;
                })
                .child(icon(&icons::ALERT_CIRCLE, 11.5).color(if err_count > 0 {
                    t.danger
                } else {
                    t.text_secondary
                }))
                .child(
                    text(if err_count > 0 {
                        format!("{err_count}")
                    } else {
                        "诊断".to_owned()
                    })
                    .font(t.ty_small)
                    .color(if err_count > 0 {
                        t.danger
                    } else {
                        t.text_secondary
                    })
                    .single_line(),
                );
            if !bp.diagnostics_open {
                btn = btn.hover(t.hover);
            }
            btn
        })
        .child(
            el().key("wb-browser-copy-url-btn")
                .role("button")
                .label("复制地址")
                .help("复制地址")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    tx.copy(&copy_url);
                    s.mark_copied("wb-browser-url", "已复制预览地址");
                })
                .child(icon(&icons::COPY, 12.5).color(t.text_secondary)),
        )
        .child(
            row()
                .key("wb-browser-open-external")
                .role("button")
                .label("在系统浏览器中打开")
                .help("在系统浏览器中打开")
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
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
                })
                .child(icon(&icons::EXTERNAL_LINK, 11.5).color(t.text_secondary)),
        );

    let mut port_chips = row()
        .key("wb-browser-port-chips")
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .scroll_x();
    for port in [3000u16, 5173, 8080, 4000] {
        let chip_url = format!("http://localhost:{port}");
        let active = display_url.trim_end_matches('/') == chip_url;
        let click_url = chip_url.clone();
        let mut chip = el()
            .key(format!("wb-browser-port-{port}"))
            .role("button")
            .h(22.0)
            .px(8.0)
            .radius(5.0)
            .center()
            .border(0.5, t.hairline)
            .fill(if active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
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
        port_chips = port_chips.child(chip);
    }
    port_chips = port_chips.child(el().grow(1.0)).child(
        text(bp.status_message.clone())
            .font(t.ty_small)
            .color(t.text_muted)
            .single_line(),
    );

    // Ownership banner (`Take over` / `Return control`) for Agent-driven tabs.
    let takeover_bar = match &bp.control_state {
        TabControlState::Idle
            if !bp
                .open_tabs
                .iter()
                .any(|tab| tab.tab_id == bp.tab_id && tab.agent_owned) =>
        {
            None
        }
        TabControlState::Idle | TabControlState::AgentControlled { .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(t.field_bg)
                .child(icon(&icons::BOT, 13.0).color(t.text_primary))
                .child(
                    text(if matches!(bp.control_state, TabControlState::Idle) {
                        "Agent 可操作此标签页"
                    } else {
                        "Agent 正在使用此标签页"
                    })
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0)
                    .truncate(),
                )
                .child(
                    el().key("wb-browser-takeover-btn")
                        .role("button")
                        .h(24.0)
                        .px(10.0)
                        .radius(5.0)
                        .center()
                        .fill(t.text_primary)
                        .cursor(t.interactive_cursor())
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.take_over())
                        .child(
                            text("接管 (Take over)")
                                .font(t.ty_small)
                                .color(t.content_bg),
                        ),
                ),
        ),
        TabControlState::AwaitingHumanTakeover { reason, .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(t.field_bg)
                .child(icon(&icons::HAND, 13.0).color(t.danger))
                .child(
                    text(format!("需要人工接管：{reason}"))
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    el().key("wb-browser-return-btn")
                        .role("button")
                        .h(24.0)
                        .px(10.0)
                        .radius(5.0)
                        .center()
                        .fill(t.text_primary)
                        .cursor(t.interactive_cursor())
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.return_control())
                        .child(
                            text("完成并交还 Agent")
                                .font(t.ty_small)
                                .color(t.content_bg),
                        ),
                ),
        ),
        TabControlState::HumanTakenOver { .. } => Some(
            row()
                .key("wb-browser-takeover-bar")
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .fill(t.field_bg)
                .child(icon(&icons::HAND, 13.0).color(t.text_primary))
                .child(
                    text("当前由人工接管中，操作完成后可交还给 Agent")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0)
                        .truncate(),
                )
                .child(
                    el().key("wb-browser-return-btn")
                        .role("button")
                        .h(24.0)
                        .px(10.0)
                        .radius(5.0)
                        .center()
                        .border(0.5, t.control_border)
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .on_press(|s: &mut DesktopState| s.workbench.browser_pane.return_control())
                        .child(text("交还控制权").font(t.ty_small).color(t.text_primary)),
                ),
        ),
    };

    // Main viewport: live Rune `Pixels::update_rects` / `NativeSurface` canvas when connected,
    // or crisp status/loading card before first paint. Always measure outer viewport layout so
    // CEF initializes and resizes to exact Workbench dimensions.
    let viewport_body = if bp.connected && bp.frame_count > 0 {
        let surface_node = if bp.use_native_surface {
            el().key("wb-browser-surface")
                .w_full()
                .h_full()
                .native_surface(&bp.native_surface, SurfaceFit::Fill)
                .surface_anchor(Align::Start, Align::Start)
        } else {
            el().key("wb-browser-surface")
                .w_full()
                .h_full()
                .pixels(&bp.pixels)
        };

        let mut ime_anchor = el()
            .key("wb-browser-ime-anchor")
            .absolute(bp.ime_cursor.x as f32, bp.ime_cursor.y as f32)
            .size(
                bp.ime_cursor.width.max(2) as f32,
                bp.ime_cursor.height.max(18) as f32,
            );
        if bp.focused {
            ime_anchor = ime_anchor.ime_cursor();
        }

        let mut canvas = col()
            .key("wb-browser-osr-canvas")
            .focusable(true)
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .clip_soft(0.0)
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
            .on_key(|s: &mut DesktopState, ev, tx| s.workbench.browser_pane.handle_key(ev, tx))
            .child(surface_node)
            .child(ime_anchor);

        // Secondary `PET_POPUP` overlay (`<select>` / date picker) rendered above main frame.
        if bp.popup_visible && bp.popup_rect[2] > 0 && bp.popup_rect[3] > 0 {
            canvas = canvas.child(
                el().key("wb-browser-popup-overlay")
                    .absolute(bp.popup_rect[0] as f32, bp.popup_rect[1] as f32)
                    .size(bp.popup_rect[2] as f32, bp.popup_rect[3] as f32)
                    .radius(4.0)
                    .pixels(&bp.popup_pixels),
            );
        }

        // Zero-DOM-pollution Rune GPU target highlight overlay when Agent acts on an element.
        if let Some(([hx, hy, hw, hh], label)) = &bp.target_highlight {
            let mut hl = el()
                .key("wb-browser-agent-highlight")
                .absolute(*hx, *hy)
                .size(hw.max(4.0), hh.max(4.0))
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
                    .absolute(bp.ime_cursor.x as f32, bp.ime_cursor.y as f32)
                    .px(5.0)
                    .py(2.0)
                    .radius(3.0)
                    .fill(t.text_primary)
                    .child(text(preedit.clone()).font(t.ty_small).color(t.content_bg)),
            );
        }
        canvas
    } else {
        let subtitle = if bp.is_loading {
            format!("正在启动 Chromium (CEF 156) 并加载 {}…", bp.url)
        } else {
            match probe {
                LocalPreviewProbeStatus::Online {
                    status_code,
                    latency_ms,
                    title,
                } => format!(
                    "服务监听中（HTTP {} · {}ms）{}",
                    status_code.map_or_else(|| "TCP".into(), |c| c.to_string()),
                    latency_ms,
                    title
                        .as_deref()
                        .map(|tt| format!(" · {tt}"))
                        .unwrap_or_default()
                ),
                LocalPreviewProbeStatus::Checking => "正在检测服务状态…".to_owned(),
                LocalPreviewProbeStatus::Offline { reason } => reason.clone(),
                LocalPreviewProbeStatus::Idle => {
                    if bp.cef_dynamic_lib_present && bp.cef_runtime_linked {
                        "已就绪 Chromium (CEF 156 OSR) 引擎；在上方地址栏输入网址（如 baidu.com 或 localhost:3000）按回车打开"
                            .to_owned()
                    } else {
                        "未找到配套 CEF 引擎，请安装 Pigcode 完整发布包".to_owned()
                    }
                }
            }
        };

        col().w_full().grow(1.0).center().px(20.0).py(24.0).child(
            col()
                .key("wb-browser-status-card")
                .w_full()
                .max_w(440.0)
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .border(0.5, t.hairline)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::GLOBE, 15.0).color(t.text_primary))
                        .child(
                            text("Pigcode 内置浏览器（Chromium CEF 156）")
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        ),
                )
                .child(text(subtitle).font(t.ty_caption).color(t.text_muted).wrap())
                .child(
                    row()
                        .gap(8.0)
                        .pt(4.0)
                        .child(
                            row()
                                .key("wb-browser-launch-osr")
                                .role("button")
                                .h(28.0)
                                .px(12.0)
                                .gap(6.0)
                                .center_y()
                                .radius(6.0)
                                .fill(t.text_primary)
                                .cursor(t.interactive_cursor())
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
                        )
                        .child(
                            row()
                                .key("wb-browser-start-terminal")
                                .role("button")
                                .h(28.0)
                                .px(11.0)
                                .gap(6.0)
                                .center_y()
                                .radius(6.0)
                                .border(0.5, t.control_border)
                                .cursor(t.interactive_cursor())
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
                        ),
                ),
        )
    };

    let viewport = col()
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

    let mut root = col()
        .key("wb-browser-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0);

    if bp.open_tabs.len() > 1 {
        let mut web_tab_strip = row()
            .key("wb-browser-web-tabs")
            .w_full()
            .h(30.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .scroll_x();
        for tab in &bp.open_tabs {
            let tid = tab.tab_id.clone();
            let close_tid = tab.tab_id.clone();
            let active = bp.tab_id == tab.tab_id;
            let label = if tab.title.trim().is_empty() {
                tab.url.clone()
            } else {
                tab.title.clone()
            };
            let mut tab_pill = row()
                .key(format!("wb-browser-wtab-{}", tab.tab_id))
                .role("button")
                .h(22.0)
                .max_w(160.0)
                .px(7.0)
                .gap(5.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.hairline)
                .fill(if active {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.browser_pane.switch_webpage_tab(&tid);
                })
                .child(
                    text(label)
                        .font(t.ty_small)
                        .color(if active {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    el().key(format!("wb-browser-wtab-close-{}", tab.tab_id))
                        .role("button")
                        .size(14.0, 14.0)
                        .radius(3.0)
                        .center()
                        .cursor(t.interactive_cursor())
                        .hover(t.hover)
                        .transition(Transition::none())
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.workbench.browser_pane.close_webpage_tab(&close_tid);
                        })
                        .child(icon(&icons::CLOSE, 9.0).color(t.text_muted)),
                );
            if !active {
                tab_pill = tab_pill.hover(t.hover);
            }
            web_tab_strip = web_tab_strip.child(tab_pill);
        }
        root = root
            .child(web_tab_strip)
            .child(hairline(t.hairline).w_full());
    }

    root = root
        .child(url_bar)
        .child(hairline(t.hairline).w_full())
        .child(port_chips)
        .child(hairline(t.hairline).w_full());

    if let Some(bar) = takeover_bar {
        root = root.child(bar).child(hairline(t.hairline).w_full());
    }
    if let Some(dialog) = bp.dialogs.get(&bp.tab_id) {
        let id = dialog.id;
        let origin = url::Url::parse(&dialog.url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        let mut panel = col()
            .key("wb-js-dialog")
            .w_full()
            .px(10.0)
            .py(6.0)
            .gap(5.0)
            .fill(t.field_bg)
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
                TextInput::new(&bp.dialog_input)
                    .plain()
                    .label("网页提示框回复")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.workbench.browser_pane.dialog_input)
                    .build(&t.kit),
            );
        }
        let choice = |accept, label: &'static str| {
            el().role("button")
                .label(label)
                .px(9.0)
                .h(24.0)
                .radius(4.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.browser_pane.reply_to_dialog(id, accept)
                })
                .child(text(label).font(t.ty_small).color(t.text_primary))
        };
        let mut buttons = row().gap(6.0).child(choice(true, "确定"));
        if dialog.kind != "alert" {
            buttons = buttons.child(choice(false, "取消"));
        }
        root = root
            .child(panel.child(buttons))
            .child(hairline(t.hairline).w_full());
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
                            .cursor(t.interactive_cursor())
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
                            .cursor(t.interactive_cursor())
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
                            .cursor(t.interactive_cursor())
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

fn build_computer_use_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let cu = &state.workbench.computer_use_pane;
    let tripped = cu.kill_switch.is_tripped();

    let mut top_bar = row()
        .key("wb-cu-toolbar")
        .w_full()
        .h(38.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .child(icon(&icons::LAPTOP, 13.5).color(t.text_primary))
        .child(
            text(cu.tier_label())
                .font(t.ty_caption)
                .color(t.text_primary)
                .single_line(),
        )
        .child(el().grow(1.0))
        .child({
            let mut btn = row()
                .key("wb-cu-exclude-self")
                .role("button")
                .label("防自拍隐藏 Pigcode 窗口")
                .help("调用系统窗口采集排除 API，避免截到 Pigcode 自身画面")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if cu.exclude_self_from_capture {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench
                        .computer_use_pane
                        .toggle_exclude_self_from_capture();
                })
                .child(icon(&icons::SHIELD_CHECK, 11.5).color(t.text_secondary))
                .child(
                    text(if cu.exclude_self_from_capture {
                        "防自拍: 开"
                    } else {
                        "防自拍: 关"
                    })
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .single_line(),
                );
            if !cu.exclude_self_from_capture {
                btn = btn.hover(t.hover);
            }
            btn
        })
        .child(
            row()
                .key("wb-cu-takeover-toggle")
                .role("button")
                .label("人工接管或交还桌面控制权")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.toggle_human_takeover();
                })
                .child(icon(&icons::HAND, 11.5).color(t.text_primary))
                .child(
                    text(if cu.human_taken_over {
                        "恢复自动"
                    } else {
                        "人工接管"
                    })
                    .font(t.ty_small)
                    .color(t.text_primary)
                    .single_line(),
                ),
        );

    top_bar = top_bar.child(
        row()
            .key("wb-cu-kill-switch")
            .role("button")
            .label("Computer Use 紧急停止开关")
            .help("立即中断所有正在运行的桌面动作")
            .h(24.0)
            .px(9.0)
            .gap(4.0)
            .center_y()
            .radius(5.0)
            .fill(if tripped { t.danger } else { t.field_bg })
            .border(0.5, if tripped { t.danger } else { t.control_border })
            .cursor(t.interactive_cursor())
            .on_press(|s: &mut DesktopState| {
                s.workbench.computer_use_pane.trip_or_reset_kill_switch();
            })
            .child(icon(&icons::STOP_CIRCLE, 11.5).color(if tripped {
                t.content_bg
            } else {
                t.danger
            }))
            .child(
                text(if tripped {
                    "已急停 · 复位"
                } else {
                    "紧急停止"
                })
                .font(t.ty_small)
                .color(if tripped { t.content_bg } else { t.danger })
                .single_line(),
            ),
    );

    // Permissions + capture controls row
    let (scr_st, ax_st, inp_st) = match &cu.permissions {
        Some(p) => (p.screen_capture, p.accessibility, p.input_monitoring),
        None => (
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
            PermissionState::NotDetermined,
        ),
    };
    let perm_badge = |key: &'static str,
                      label: &'static str,
                      st: PermissionState,
                      kind: pigcode_computer_use_native::OsPermissionKind| {
        let dot_color = match st {
            PermissionState::Granted | PermissionState::NotApplicable => t.success,
            PermissionState::Denied => t.danger,
            PermissionState::NotDetermined => t.text_muted,
        };
        let needs_grant = !matches!(
            st,
            PermissionState::Granted | PermissionState::NotApplicable
        );
        let mut b = row()
            .key(key)
            .help(if needs_grant {
                "点击申请系统权限或打开系统隐私设置"
            } else {
                "该权限已就绪"
            })
            .h(22.0)
            .px(7.0)
            .gap(5.0)
            .center_y()
            .radius(5.0)
            .border(
                0.5,
                if needs_grant {
                    t.control_border
                } else {
                    t.hairline
                },
            )
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .child(el().size(6.0, 6.0).radius(3.0).fill(dot_color))
            .child(
                text(format!("{label}: {}", permission_state_label(st)))
                    .font(t.ty_small)
                    .color(if needs_grant {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .single_line(),
            );
        if needs_grant {
            b = b
                .role("button")
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    let msg = s.workbench.computer_use_pane.request_permission(kind);
                    s.show_toast(msg);
                    s.workbench.computer_use_pane.refresh_environment();
                })
                .child(icon(&icons::EXTERNAL_LINK, 10.0).color(t.text_muted));
        }
        b
    };

    let controls_bar = row()
        .key("wb-cu-controls")
        .w_full()
        .px(10.0)
        .py(6.0)
        .gap(6.0)
        .center_y()
        .scroll_x()
        .child(perm_badge(
            "wb-cu-perm-screen",
            "录屏",
            scr_st,
            pigcode_computer_use_native::OsPermissionKind::ScreenCapture,
        ))
        .child(perm_badge(
            "wb-cu-perm-ax",
            "辅助功能",
            ax_st,
            pigcode_computer_use_native::OsPermissionKind::Accessibility,
        ))
        .child(perm_badge(
            "wb-cu-perm-input",
            "输入",
            inp_st,
            pigcode_computer_use_native::OsPermissionKind::InputMonitoring,
        ))
        .child(el().grow(1.0))
        .child(
            row()
                .key("wb-cu-refresh-env")
                .role("button")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.refresh_environment();
                })
                .child(icon(&icons::REFRESH, 11.5).color(t.text_secondary))
                .child(text("检测环境").font(t.ty_small).color(t.text_secondary)),
        )
        .child({
            let mut btn = row()
                .key("wb-cu-live-stream-btn")
                .role("button")
                .help("开启/关闭 2 fps 实时脱敏桌面画面流")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if cu.live_stream_enabled {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.toggle_live_stream();
                })
                .child(
                    el().size(6.0, 6.0)
                        .radius(3.0)
                        .fill(if cu.live_stream_enabled {
                            t.success
                        } else {
                            t.text_muted
                        }),
                )
                .child(
                    text(if cu.live_stream_enabled {
                        "实时流: 开"
                    } else {
                        "实时流"
                    })
                    .font(t.ty_small)
                    .color(t.text_primary),
                );
            if !cu.live_stream_enabled {
                btn = btn.hover(t.hover);
            }
            btn
        })
        .child(
            row()
                .key("wb-cu-capture-once")
                .role("button")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.capture_preview(false);
                })
                .child(icon(&icons::EYE, 11.5).color(t.text_primary))
                .child(text("抓取预览").font(t.ty_small).color(t.text_primary)),
        )
        .child(
            row()
                .key("wb-cu-appshot-btn")
                .role("button")
                .h(24.0)
                .px(9.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .fill(t.text_primary)
                .cursor(t.interactive_cursor())
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.capture_preview(true);
                })
                .child(icon(&icons::SPARK, 11.5).color(t.content_bg))
                .child(text("Appshot").font(t.ty_small).color(t.content_bg)),
        )
        .child({
            let mut btn = row()
                .key("wb-cu-inspector-btn")
                .role("button")
                .help("展开 Appshot AX 语义树与脱敏审计日志")
                .h(24.0)
                .px(8.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if cu.inspector_drawer_open {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.workbench.computer_use_pane.inspector_drawer_open =
                        !s.workbench.computer_use_pane.inspector_drawer_open;
                    if s.workbench.computer_use_pane.inspector_drawer_open {
                        s.workbench.computer_use_pane.refresh_audit_tail();
                    }
                })
                .child(icon(&icons::FILE, 11.5).color(t.text_secondary))
                .child(text("AX / 审计").font(t.ty_small).color(t.text_secondary));
            if !cu.inspector_drawer_open {
                btn = btn.hover(t.hover);
            }
            btn
        });

    // Selectable target windows strip (filtered to non-sensitive windows + "整个主屏")
    let mut win_strip = row()
        .key("wb-cu-window-strip")
        .w_full()
        .px(10.0)
        .py(5.0)
        .gap(5.0)
        .center_y()
        .scroll_x();

    let whole_active = cu.selected_window_id.is_none();
    let mut whole_chip = el()
        .key("wb-cu-win-all")
        .role("button")
        .h(22.0)
        .px(8.0)
        .radius(5.0)
        .center()
        .border(0.5, t.hairline)
        .fill(if whole_active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .cursor(t.interactive_cursor())
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .on_press(|s: &mut DesktopState| {
            s.workbench.computer_use_pane.selected_window_id = None;
        })
        .child(
            text("主显示器")
                .font(t.ty_small)
                .color(if whole_active {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .single_line(),
        );
    if !whole_active {
        whole_chip = whole_chip.hover(t.hover).press(t.selected);
    }
    win_strip = win_strip.child(whole_chip);
    for win in cu
        .windows
        .iter()
        .filter(|w| !w.is_sensitive_excluded)
        .take(12)
    {
        let wid = win.window_id.clone();
        let active = cu.selected_window_id.as_deref() == Some(wid.as_str());
        let label = if win.app_name.is_empty() {
            win.title.clone()
        } else {
            win.app_name.clone()
        };
        let mut chip = el()
            .key(format!("wb-cu-win-{wid}"))
            .role("button")
            .h(22.0)
            .px(8.0)
            .max_w(140.0)
            .radius(5.0)
            .center()
            .border(0.5, t.hairline)
            .fill(if active {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .cursor(t.interactive_cursor())
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.workbench.computer_use_pane.selected_window_id = Some(wid.clone());
            })
            .child(
                text(label)
                    .font(t.ty_small)
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    })
                    .truncate(),
            );
        if !active {
            chip = chip.hover(t.hover).press(t.selected);
        }
        win_strip = win_strip.child(chip);
    }

    // Preview canvas or onboarding / guidance card
    let body = if let Some((width, height)) = cu.last_frame_size {
        let meta = format!(
            "{} · {width}×{height}{}{}",
            cu.last_capture_label,
            cu.last_redacted_regions
                .map(|n| format!(" · 已脱敏 {n} 处敏感窗口"))
                .unwrap_or_else(|| " · 按系统授权范围显示".to_owned()),
            cu.last_appshot_ax_nodes
                .map(|n| format!(" · AX 节点 {n}"))
                .unwrap_or_default()
        );
        col()
            .key("wb-cu-preview-wrap")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                el().key("wb-cu-preview-pixels")
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .min_h(0.0)
                    .fill(t.field_bg)
                    .pixels_fit(&cu.pixels, SurfaceFit::Fit),
            )
            .child(hairline(t.hairline).w_full())
            .child(
                row()
                    .w_full()
                    .h(28.0)
                    .px(10.0)
                    .center_y()
                    .child(text(meta).font(t.ty_small).color(t.text_muted).truncate()),
            )
    } else {
        let mut card = col()
            .key("wb-cu-empty-card")
            .w_full()
            .max_w(440.0)
            .padding(16.0)
            .gap(8.0)
            .radius(10.0)
            .border(0.5, t.hairline)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(icon(&icons::LAPTOP, 15.0).color(t.text_primary))
                    .child(
                        text("原生桌面接管与 Appshots 预览")
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                    ),
            )
            .child(
                text(format!(
                    "已识别 {} 块显示器、{} 个可见窗口；默认自动屏蔽密码管理器/终端/安全弹窗并启用防自拍排除。",
                    cu.displays.len(),
                    cu.windows.len()
                ))
                .font(t.ty_caption)
                .color(t.text_muted)
                .wrap(),
            );
        if let Some(err) = &cu.last_error {
            card = card.child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
        }
        if let Some(perms) = &cu.permissions {
            for tip in &perms.guidance {
                card = card.child(
                    text(format!("• {tip}"))
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .wrap(),
                );
            }
        }
        col()
            .w_full()
            .grow(1.0)
            .center()
            .px(20.0)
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
        .child(controls_bar)
        .child(hairline(t.hairline).w_full())
        .child(win_strip)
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
                text("点击上方「Appshot」即可抓取当前窗口的 AX 语义树，Agent 执行动作后会在此显示脱敏审计记录")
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
