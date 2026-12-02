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

#[cfg(all(target_os = "macos", not(test)))]
use std::process::Command;

use rune::{Anim, Color, El, Icon, ScrollSpec, Transition, Tx, col, el, hairline, icon, row, text};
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
        WorkbenchTabKind::Checkpoints => build_checkpoints_tab_body(state, t),
    }
}

fn looks_like_url(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("localhost:")
        || s.starts_with("127.0.0.1:")
        || s.starts_with("www.")
}

fn normalize_browser_url(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with("http://") || s.starts_with("https://") {
        s.to_owned()
    } else {
        format!("http://{s}")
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

    let mut inner = col()
        .w_full()
        .max_w(420.0)
        .gap(18.0)
        .child(search_bar);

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
            "预览本地开发页面",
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
    let mut title_row = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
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
            .child(
                text(label)
                    .font(t.ty_small)
                    .color(if active {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }),
            );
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
        .help(if is_wrapped { "取消自动换行" } else { "自动换行" })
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
        let mut col_text = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(1.0)
            .child(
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
    let raw_url = state.workbench.browser_url_edit.text.trim();
    let display_url = if raw_url.is_empty() {
        "http://localhost:3000".to_owned()
    } else {
        normalize_browser_url(raw_url)
    };
    let copy_url = display_url.clone();
    let open_url = display_url.clone();
    let probe = &state.workbench.browser_probe_snapshot;

    let url_bar = row()
        .key("wb-browser-toolbar")
        .w_full()
        .h(38.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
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
                            .label("本地开发预览地址")
                            .placeholder("http://localhost:3000")
                            .width(None)
                            .on_edit(|s: &mut DesktopState| &mut s.workbench.browser_url_edit)
                            .on_submit(|s: &mut DesktopState, _tx: &mut Tx| {
                                s.probe_local_preview_url();
                            })
                            .build(&t.kit)
                            .key("wb-browser-url-input"),
                    ),
                ),
        )
        .child(
            el().key("wb-browser-probe-btn")
                .role("button")
                .label("检测服务状态")
                .help("检测服务状态")
                .size(24.0, 24.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| s.probe_local_preview_url())
                .child(icon(&icons::REFRESH, 12.5).color(t.text_secondary)),
        )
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
                .px(8.0)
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
                    #[cfg(all(target_os = "macos", not(test)))]
                    {
                        drop(Command::new("open").arg(&open_url).spawn());
                    }
                    s.show_toast("已在系统浏览器打开预览地址");
                })
                .child(icon(&icons::EXTERNAL_LINK, 11.5).color(t.text_secondary))
                .child(
                    text("浏览器打开")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .single_line(),
                ),
        );

    let mut port_chips = row()
        .key("wb-browser-port-chips")
        .w_full()
        .px(12.0)
        .py(8.0)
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

    let status_card = match probe {
        LocalPreviewProbeStatus::Online {
            status_code,
            latency_ms,
            title,
        } => {
            let code_desc = status_code
                .map(|c| format!("HTTP {c}"))
                .unwrap_or_else(|| "TCP 已连通".into());
            let open_ext_url = display_url.clone();
            let mut card = col()
                .key("wb-browser-status-card")
                .w_full()
                .max_w(420.0)
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .border(0.5, t.hairline)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(el().size(7.0, 7.0).radius(3.5).fill(t.success))
                        .child(
                            text(format!("监听中 · {code_desc} · {latency_ms}ms"))
                                .font(t.ty_ui_medium)
                                .color(t.text_primary),
                        ),
                )
                .child(
                    text(display_url)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                );
            if let Some(page_title) = title {
                card = card.child(
                    text(page_title.clone())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .wrap(),
                );
            }
            card.child(
                row().gap(8.0).pt(4.0).child(
                    row()
                        .role("button")
                        .h(28.0)
                        .px(12.0)
                        .gap(6.0)
                        .center_y()
                        .radius(6.0)
                        .fill(t.text_primary)
                        .cursor(t.interactive_cursor())
                        .on_press(move |s: &mut DesktopState| {
                            if !crate::state_sync::is_safe_preview_url(&open_ext_url) {
                                s.show_toast("预览地址无效，仅支持 http:// 或 https://");
                                return;
                            }
                            #[cfg(all(target_os = "macos", not(test)))]
                            {
                                drop(Command::new("open").arg(&open_ext_url).spawn());
                            }
                            s.show_toast("已在系统浏览器打开预览地址");
                        })
                        .child(icon(&icons::EXTERNAL_LINK, 12.5).color(t.content_bg))
                        .child(
                            text("在系统浏览器中打开")
                                .font(t.ty_caption)
                                .color(t.content_bg),
                        ),
                ),
            )
        }
        LocalPreviewProbeStatus::Checking => col()
            .key("wb-browser-status-card")
            .w_full()
            .max_w(420.0)
            .padding(16.0)
            .gap(8.0)
            .radius(10.0)
            .border(0.5, t.hairline)
            .child(
                row()
                    .gap(8.0)
                    .center_y()
                    .child(icon(&icons::REFRESH, 14.0).color(t.text_muted))
                    .child(
                        text("正在检测本地服务…")
                            .font(t.ty_ui)
                            .color(t.text_secondary),
                    ),
            )
            .child(text(display_url).font(t.ty_caption).color(t.text_muted)),
        LocalPreviewProbeStatus::Idle | LocalPreviewProbeStatus::Offline { .. } => {
            let subtitle = match probe {
                LocalPreviewProbeStatus::Offline { reason } => reason.clone(),
                _ => "输入本地开发服务地址按回车检测，或点击上方常用端口快速探测".into(),
            };
            col()
                .key("wb-browser-status-card")
                .w_full()
                .max_w(420.0)
                .padding(16.0)
                .gap(10.0)
                .radius(10.0)
                .border(0.5, t.hairline)
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(icon(&icons::GLOBE, 15.0).color(t.text_muted))
                        .child(
                            text(if matches!(probe, LocalPreviewProbeStatus::Offline { .. }) {
                                "未检测到服务监听"
                            } else {
                                "本地开发预览"
                            })
                            .font(t.ty_ui_medium)
                            .color(t.text_primary),
                        ),
                )
                .child(
                    text(subtitle)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .wrap(),
                )
                .child(
                    row()
                        .gap(8.0)
                        .pt(4.0)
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
                )
        }
    };

    col()
        .key("wb-browser-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(url_bar)
        .child(hairline(t.hairline).w_full())
        .child(port_chips)
        .child(hairline(t.hairline).w_full())
        .child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .px(20.0)
                .py(24.0)
                .child(status_card),
        )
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
