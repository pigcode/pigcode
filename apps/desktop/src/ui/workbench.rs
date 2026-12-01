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

use rune::{Color, El, Icon, ScrollSpec, Tx, col, el, hairline, icon, row, text};
use rune_kit::diff::{DiffMode, DiffView};
use rune_kit::{Markdown, Menu, MenuItem, Placement, TextInput};

use crate::state::{
    CheckpointItem, CheckpointPhase, DesktopState, WorkbenchTab, WorkbenchTabKind,
};
use crate::terminal_view::{TerminalSurfaceKeys, build_terminal_surface_with_keys};
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;
use crate::workspace_fs::{DirEntryInfo, LoadedFile, format_byte_size};

const FILES_SPLIT_BREAKPOINT: f32 = 390.0;

pub fn build_workbench(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let tab_bar = build_workbench_tab_bar(state, t, layer);
    let content = build_active_tab_content(state, t);

    col()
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
        .child(hairline(t.hairline).w_full())
        .child(content)
}

fn build_workbench_tab_bar(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) -> El {
    let active_id = state.workbench.active_tab_id.as_deref();

    let mut tab_list = row()
        .key("workbench-tab-list")
        .h_full()
        .gap(2.0)
        .center_y();

    for tab in &state.workbench.tabs {
        let active = active_id == Some(tab.id.as_str());
        tab_list = tab_list.child(build_panel_tab_pill(tab, active, t));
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

    let add_open = state.workbench.add_menu_open;
    let mut add_trigger = el()
        .key("workbench-add-tab-btn")
        .role("button")
        .label("添加工作台标签页")
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .fill(if add_open {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(|s: &mut DesktopState| {
            s.workbench.add_menu_open = !s.workbench.add_menu_open;
        })
        .child(icon(&icons::PLUS, 13.5).color(t.text_secondary));
    if !add_open {
        add_trigger = add_trigger.hover(t.hover).press(t.selected);
    }

    let diff_badge = (state.workbench.diff_file_count > 0)
        .then(|| state.workbench.diff_file_count.to_string());

    let mut diff_item = MenuItem::new("改动（Diff）")
        .icon(&icons::DIFF_PM)
        .on_select(|s: &mut DesktopState| {
            s.workbench.add_menu_open = false;
            let badge = (s.workbench.diff_file_count > 0)
                .then(|| s.workbench.diff_file_count.to_string());
            s.workbench.open_or_focus(WorkbenchTab {
                id: "tab:diff".into(),
                kind: WorkbenchTabKind::Diff,
                title: "改动".into(),
                badge,
                closable: true,
                preview: false,
            });
        });
    if let Some(badge) = diff_badge {
        diff_item = diff_item.badge(badge);
    }

    let mut add_menu = Menu::new("workbench-add-menu")
        .trigger(add_trigger)
        .placement(Placement::BottomStart)
        .gutter(6.0)
        .min_width(204.0)
        .open(add_open)
        .group_label("打开面板")
        .item(
            MenuItem::new("文件")
                .icon(&icons::FOLDER)
                .on_select(|s: &mut DesktopState| {
                    s.workbench.add_menu_open = false;
                    s.workbench.open_or_focus(WorkbenchTab {
                        id: "tab:files".into(),
                        kind: WorkbenchTabKind::Files,
                        title: "文件".into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                }),
        )
        .item(diff_item)
        .item(
            MenuItem::new("终端")
                .icon(&icons::TERMINAL)
                .on_select(|s: &mut DesktopState| {
                    s.workbench.add_menu_open = false;
                    let _ = s.open_new_workbench_terminal();
                }),
        )
        .item(
            MenuItem::new("检查点")
                .icon(&icons::CLOCK)
                .on_select(|s: &mut DesktopState| {
                    s.workbench.add_menu_open = false;
                    s.workbench.open_or_focus(WorkbenchTab {
                        id: "tab:checkpoints".into(),
                        kind: WorkbenchTabKind::Checkpoints,
                        title: "检查点".into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                }),
        )
        .item(
            MenuItem::new("浏览器")
                .icon(&icons::GLOBE)
                .on_select(|s: &mut DesktopState| {
                    s.workbench.add_menu_open = false;
                    s.workbench.open_or_focus(WorkbenchTab {
                        id: "tab:browser".into(),
                        kind: WorkbenchTabKind::Browser,
                        title: "浏览器".into(),
                        badge: None,
                        closable: true,
                        preview: false,
                    });
                }),
        );

    if let Some(last) = state.workbench.recently_closed.last() {
        let reopen_title = format!("重新打开「{}」", last.title);
        add_menu = add_menu.separator().item(
            MenuItem::new(reopen_title).on_select(|s: &mut DesktopState| {
                s.workbench.add_menu_open = false;
                s.reopen_last_closed_workbench_tab();
            }),
        );
    }

    let add_btn = add_menu
        .on_close(|s: &mut DesktopState| {
            s.workbench.add_menu_open = false;
        })
        .build(&t.kit, layer);

    let maximized = state.workbench.maximized;
    let mut max_btn = el()
        .key("workbench-maximize-btn")
        .role("button")
        .label(if maximized {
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

fn build_panel_tab_pill(tab: &WorkbenchTab, active: bool, t: &PigcodeTheme) -> El {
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
        .fill(if active {
            t.selected
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut DesktopState| s.workbench.select_tab(&select_id))
        .on_double_press(move |s: &mut DesktopState| s.workbench.promote_preview(&pin_id))
        .on_middle_press(move |s: &mut DesktopState, _tx: &mut Tx| {
            s.workbench.close_tab(&mid_id);
        })
        .child(icon(glyph, 13.0).color(icon_color))
        .child(
            text(tab.title.clone())
                .font(if active { t.ty_ui_medium } else { t.ty_ui })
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

    if let Some(badge) = &tab.badge {
        pill = pill.child(
            text(badge.clone())
                .font(t.ty_small)
                .color(t.text_muted),
        );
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
            .on_press(move |s: &mut DesktopState| s.workbench.close_tab(&close_id))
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
        WorkbenchTabKind::Files => &icons::FOLDER,
        WorkbenchTabKind::Diff => &icons::DIFF_PM,
        WorkbenchTabKind::FilePreview(_) => &icons::FILE,
        WorkbenchTabKind::Terminal(_) => &icons::TERMINAL,
        WorkbenchTabKind::Browser => &icons::GLOBE,
        WorkbenchTabKind::Checkpoints => &icons::CLOCK,
    }
}

fn build_active_tab_content(state: &DesktopState, t: &PigcodeTheme) -> El {
    let Some(active) = state.workbench.active_tab() else {
        return build_surface_launcher(state, t);
    };

    match &active.kind {
        WorkbenchTabKind::Files => build_files_tab_body(state, t),
        WorkbenchTabKind::Diff => build_diff_tab_body(state, t),
        WorkbenchTabKind::FilePreview(path) => build_standalone_file_tab_body(path, state, t),
        WorkbenchTabKind::Terminal(seq) => build_terminal_tab_body(*seq, state, t),
        WorkbenchTabKind::Browser => build_browser_tab_body(t),
        WorkbenchTabKind::Checkpoints => build_checkpoints_tab_body(state, t),
    }
}

/// Top-left empty workbench launcher matching legacy `right-panel.tsx` / `surface-launcher.css`.
fn build_surface_launcher(state: &DesktopState, t: &PigcodeTheme) -> El {
    let mut items = col()
        .w_full()
        .max_w(320.0)
        .gap(6.0)
        .child(
            text("打开面板")
                .font(t.ty_caption)
                .color(t.text_muted),
        )
        .child(launcher_row(
            "wb-launch-files",
            &icons::FOLDER,
            "文件",
            "浏览项目目录、搜索并预览文件",
            t,
            |s| {
                s.workbench.open_or_focus(WorkbenchTab {
                    id: "tab:files".into(),
                    kind: WorkbenchTabKind::Files,
                    title: "文件".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            },
        ))
        .child(launcher_row(
            "wb-launch-diff",
            &icons::DIFF_PM,
            "改动",
            "以统一或分栏视图检查工作区变更",
            t,
            |s| {
                let badge = (s.workbench.diff_file_count > 0)
                    .then(|| s.workbench.diff_file_count.to_string());
                s.workbench.open_or_focus(WorkbenchTab {
                    id: "tab:diff".into(),
                    kind: WorkbenchTabKind::Diff,
                    title: "改动".into(),
                    badge,
                    closable: true,
                    preview: false,
                });
            },
        ))
        .child(launcher_row(
            "wb-launch-terminal",
            &icons::TERMINAL,
            "终端",
            "启动独立嵌入式实时 PTY 终端会话",
            t,
            |s| {
                let _ = s.open_new_workbench_terminal();
            },
        ))
        .child(launcher_row(
            "wb-launch-checkpoints",
            &icons::CLOCK,
            "检查点",
            "查看历史快照并在需要时回退工作区",
            t,
            |s| {
                s.workbench.open_or_focus(WorkbenchTab {
                    id: "tab:checkpoints".into(),
                    kind: WorkbenchTabKind::Checkpoints,
                    title: "检查点".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            },
        ))
        .child(launcher_row(
            "wb-launch-browser",
            &icons::GLOBE,
            "浏览器",
            "预览本地开发服务页面",
            t,
            |s| {
                s.workbench.open_or_focus(WorkbenchTab {
                    id: "tab:browser".into(),
                    kind: WorkbenchTabKind::Browser,
                    title: "浏览器".into(),
                    badge: None,
                    closable: true,
                    preview: false,
                });
            },
        ));

    if let Some(last) = state.workbench.recently_closed.last() {
        let title = last.title.clone();
        items = items.child(
            row()
                .key("wb-launch-reopen")
                .role("button")
                .w_full()
                .h(32.0)
                .mt(4.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.reopen_last_closed_workbench_tab())
                .child(icon(&icons::REFRESH, 13.0).color(t.text_muted))
                .child(
                    text(format!("重新打开「{title}」"))
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        );
    }

    col()
        .key("wb-empty-launcher")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .px(20.0)
        .py(22.0)
        .child(items)
}

fn launcher_row(
    key: &'static str,
    glyph: &'static Icon,
    title: &'static str,
    desc: &'static str,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    row()
        .key(key)
        .role("button")
        .w_full()
        .px(10.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .border(0.5, t.hairline)
        .hover(t.hover)
        .press(t.selected)
        .on_press(on_press)
        .child(icon(glyph, 15.0).color(t.text_secondary))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(text(title).font(t.ty_ui_medium).color(t.text_primary))
                .child(
                    text(desc)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .truncate(),
                ),
        )
}

// ============================================================================
// Real Files Tab (`files-surface.tsx` + `file-explorer.tsx` + `file-viewer.tsx`)
// ============================================================================

fn build_files_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let files = &state.workbench.files;
    let selected_path = files.selected_path.as_deref();
    let loaded = selected_path.and_then(|p| files.loaded_file(p));
    let effective_w = if state.workbench.maximized {
        state.workbench.rendered_width.max(state.workbench.width)
    } else {
        state.workbench.width
    };
    let narrow = effective_w < FILES_SPLIT_BREAKPOINT;

    let toolbar = build_file_toolbar(
        selected_path,
        loaded,
        true,
        files.explorer_open,
        files.markdown_preview,
        &files.root_name,
        t,
    );

    let body = if narrow {
        if files.explorer_open {
            build_file_explorer(state, t, true)
        } else {
            build_file_viewer(selected_path, loaded, files.markdown_preview, t)
        }
    } else if files.explorer_open {
        let explorer_w = (effective_w * 0.38).clamp(152.0, 240.0);
        row()
            .key("wb-files-split")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                el().key("wb-file-explorer-col")
                    .w(explorer_w)
                    .h_full()
                    .min_w(0.0)
                    .child(build_file_explorer(state, t, false)),
            )
            .child(el().w(1.0).h_full().fill(t.hairline))
            .child(build_file_viewer(
                selected_path,
                loaded,
                files.markdown_preview,
                t,
            ))
    } else {
        build_file_viewer(selected_path, loaded, files.markdown_preview, t)
    };

    col()
        .key("wb-files-pane")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(toolbar)
        .child(hairline(t.hairline).w_full())
        .child(body)
}

fn build_standalone_file_tab_body(path: &str, state: &DesktopState, t: &PigcodeTheme) -> El {
    let files = &state.workbench.files;
    let loaded = files.loaded_file(path);
    let toolbar = build_file_toolbar(
        Some(path),
        loaded,
        false,
        false,
        files.markdown_preview,
        &files.root_name,
        t,
    );

    col()
        .key(format!("wb-file-tab-{path}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(toolbar)
        .child(hairline(t.hairline).w_full())
        .child(build_file_viewer(
            Some(path),
            loaded,
            files.markdown_preview,
            t,
        ))
}

#[allow(clippy::too_many_arguments)]
fn build_file_toolbar(
    path: Option<&str>,
    loaded: Option<&LoadedFile>,
    show_explorer_toggle: bool,
    explorer_open: bool,
    markdown_preview: bool,
    root_name: &str,
    t: &PigcodeTheme,
) -> El {
    let mut bar = row()
        .key("wb-files-toolbar")
        .w_full()
        .h(34.0)
        .px(8.0)
        .gap(6.0)
        .center_y();

    if show_explorer_toggle {
        let mut toggle = el()
            .key("wb-files-toggle-tree")
            .role("button")
            .label(if explorer_open {
                "收起文件目录"
            } else {
                "展开文件目录"
            })
            .size(24.0, 24.0)
            .radius(5.0)
            .center()
            .fill(if explorer_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(|s: &mut DesktopState| {
                s.workbench.files.explorer_open = !s.workbench.files.explorer_open;
            })
            .child(icon(&icons::SIDEBAR_LEFT, 13.5).color(if explorer_open {
                t.text_primary
            } else {
                t.text_muted
            }));
        if !explorer_open {
            toggle = toggle.hover(t.hover).press(t.selected);
        }
        bar = bar.child(toggle);
    }

    // Breadcrumbs: root › dir › file
    let mut crumbs = row()
        .key("wb-files-breadcrumbs")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .center_y()
        .scroll_x();

    crumbs = crumbs.child(
        el().key("wb-crumb-root")
            .role("button")
            .px(4.0)
            .py(2.0)
            .radius(4.0)
            .hover(t.hover)
            .on_press(|s: &mut DesktopState| s.workbench.files.reveal_dir(""))
            .child(
                text(root_name.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_muted),
            ),
    );

    if let Some(rel) = path {
        let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
        let mut accum = String::new();
        for (idx, seg) in parts.iter().enumerate() {
            let is_last = idx + 1 == parts.len();
            if !accum.is_empty() {
                accum.push('/');
            }
            accum.push_str(seg);
            crumbs = crumbs.child(text("›").font(t.ty_small).color(t.text_muted));
            if is_last {
                crumbs = crumbs.child(
                    text((*seg).to_owned())
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate(),
                );
            } else {
                let target_dir = accum.clone();
                crumbs = crumbs.child(
                    el().key(format!("wb-crumb-{target_dir}"))
                        .role("button")
                        .px(4.0)
                        .py(2.0)
                        .radius(4.0)
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            s.workbench.files.reveal_dir(&target_dir);
                        })
                        .child(
                            text((*seg).to_owned())
                                .font(t.ty_caption)
                                .color(t.text_muted),
                        ),
                );
            }
        }
    }

    bar = bar.child(crumbs);

    if let Some(file) = loaded {
        bar = bar.child(
            text(format_byte_size(file.byte_size))
                .font(t.ty_small)
                .color(t.text_muted),
        );
        if file.is_markdown && !file.is_binary {
            bar = bar.child(
                row()
                    .key("wb-files-md-mode")
                    .role("button")
                    .label(if markdown_preview {
                        "切换到源码视图"
                    } else {
                        "切换到 Markdown 预览"
                    })
                    .h(22.0)
                    .px(7.0)
                    .gap(4.0)
                    .center_y()
                    .radius(5.0)
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .on_press(|s: &mut DesktopState| {
                        s.workbench.files.markdown_preview = !s.workbench.files.markdown_preview;
                    })
                    .child(
                        icon(
                            if markdown_preview {
                                &icons::CODE
                            } else {
                                &icons::EYE
                            },
                            11.5,
                        )
                        .color(t.text_secondary),
                    )
                    .child(
                        text(if markdown_preview { "源码" } else { "预览" })
                            .font(t.ty_small)
                            .color(t.text_secondary),
                    ),
            );
        }
    }

    if show_explorer_toggle && let Some(rel) = path {
        let open_path = rel.to_owned();
        bar = bar.child(
            el().key("wb-files-open-tab")
                .role("button")
                .label("在独立标签页打开")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.workbench.open_file_preview(&open_path, true);
                })
                .child(icon(&icons::EXTERNAL_TAB, 12.0).color(t.text_muted)),
        );
    }

    bar
}

fn build_file_explorer(state: &DesktopState, t: &PigcodeTheme, collapse_on_select: bool) -> El {
    let files = &state.workbench.files;
    let visible = files.visible_tree_rows();
    let searching = !files.search_edit.text.trim().is_empty();

    let header = row()
        .key("wb-file-explorer-head")
        .w_full()
        .h(30.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .child(
            text(files.root_name.clone())
                .font(t.ty_caption)
                .color(t.text_secondary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            el().key("wb-files-refresh")
                .role("button")
                .label("刷新文件树")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.workbench.files.refresh())
                .child(icon(&icons::REFRESH, 12.0).color(t.text_muted)),
        );

    let search_box = el()
        .key("wb-files-search-wrap")
        .w_full()
        .px(8.0)
        .pb(6.0)
        .child(
            el().w_full()
                .h(26.0)
                .radius(6.0)
                .fill(t.field_bg)
                .child(
                    TextInput::new(&files.search_edit)
                        .plain()
                        .label("搜索文件")
                        .placeholder("搜索文件…")
                        .leading_icon(&icons::SEARCH)
                        .width(None)
                        .on_edit(|s: &mut DesktopState| &mut s.workbench.files.search_edit)
                        .on_change(|s: &mut DesktopState, _tx| {
                            s.workbench.files.ensure_search_index();
                        })
                        .build(&t.kit)
                        .key("wb_files_search_input"),
                ),
        );

    let mut tree = col()
        .key("wb-file-tree")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .px(6.0)
        .pb(8.0)
        .gap(1.0)
        .scroll(ScrollSpec { stick_bottom: false });

    if visible.is_empty() {
        tree = tree.child(
            el().w_full()
                .py(20.0)
                .center()
                .child(
                    text(if searching {
                        "未找到匹配文件"
                    } else {
                        "目录为空"
                    })
                    .font(t.ty_caption)
                    .color(t.text_muted),
                ),
        );
    } else {
        for (entry, depth) in visible {
            tree = tree.child(build_explorer_row(
                &entry,
                depth,
                searching,
                collapse_on_select,
                state,
                t,
            ));
        }
    }

    col()
        .key("wb-file-explorer")
        .w_full()
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(header)
        .child(search_box)
        .child(tree)
}

fn build_explorer_row(
    entry: &DirEntryInfo,
    depth: usize,
    searching: bool,
    collapse_on_select: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let indent = 6.0 + depth as f32 * 12.0;
    if entry.is_dir {
        let expanded = state.workbench.files.expanded_dirs.contains(&entry.rel_path);
        let dir_path = entry.rel_path.clone();
        row()
            .key(format!("tree-dir-{}", entry.rel_path))
            .role("button")
            .w_full()
            .h(26.0)
            .pl(indent)
            .pr(6.0)
            .gap(5.0)
            .center_y()
            .radius(6.0)
            .hover(t.hover)
            .on_press(move |s: &mut DesktopState| {
                s.workbench.files.toggle_dir(&dir_path);
            })
            .child(
                icon(
                    if expanded {
                        &icons::CHEVRON_DOWN
                    } else {
                        &icons::CHEVRON_RIGHT
                    },
                    11.0,
                )
                .color(t.text_muted),
            )
            .child(icon(&icons::FOLDER, 13.0).color(t.text_secondary))
            .child(
                text(entry.name.clone())
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
    } else {
        let selected = state.workbench.files.selected_path.as_deref() == Some(entry.rel_path.as_str());
        let click_path = entry.rel_path.clone();
        let dbl_path = entry.rel_path.clone();
        let label = if searching {
            entry.rel_path.clone()
        } else {
            entry.name.clone()
        };

        let mut item = row()
            .key(format!("tree-file-{}", entry.rel_path))
            .role("button")
            .w_full()
            .h(26.0)
            .pl(indent + if searching { 4.0 } else { 14.0 })
            .pr(6.0)
            .gap(6.0)
            .center_y()
            .radius(6.0)
            .fill(if selected {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.workbench.files.select_file(&click_path);
                if collapse_on_select {
                    s.workbench.files.explorer_open = false;
                }
            })
            .on_double_press(move |s: &mut DesktopState| {
                s.workbench.open_file_preview(&dbl_path, true);
            })
            .child(icon(&icons::FILE, 13.0).color(if selected {
                t.text_primary
            } else {
                t.text_muted
            }))
            .child(
                text(label)
                    .font(if selected { t.ty_ui_medium } else { t.ty_ui })
                    .color(if selected {
                        t.text_primary
                    } else {
                        t.text_body
                    })
                    .truncate()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            );
        if !selected {
            item = item.hover(t.hover);
        }
        item
    }
}

fn build_file_viewer(
    selected_path: Option<&str>,
    loaded: Option<&LoadedFile>,
    markdown_preview: bool,
    t: &PigcodeTheme,
) -> El {
    let Some(path) = selected_path else {
        return col()
            .key("wb-file-viewer-empty")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .gap(8.0)
            .child(icon(&icons::FILE, 20.0).color(t.text_muted))
            .child(text("选择一个文件查看").font(t.ty_caption).color(t.text_muted));
    };

    let Some(file) = loaded else {
        return col()
            .key("wb-file-viewer-loading")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .child(
                text(format!("正在加载 {path}…"))
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    };

    if let Some(err) = &file.error {
        return col()
            .key("wb-file-viewer-error")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .px(16.0)
            .child(text(err.clone()).font(t.ty_caption).color(t.danger).wrap());
    }

    if file.is_binary {
        return col()
            .key("wb-file-viewer-binary")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .gap(6.0)
            .child(icon(&icons::FILE, 20.0).color(t.text_muted))
            .child(text("二进制文件，不支持文本预览").font(t.ty_ui).color(t.text_secondary))
            .child(
                text(format_byte_size(file.byte_size))
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
    }

    if file.is_markdown && markdown_preview {
        return col()
            .key(format!("wb-file-viewer-md-{path}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .px(16.0)
            .py(14.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(Markdown::new(&file.content).build(&t.kit));
    }

    // Line-numbered monospace code viewer (horizontal + vertical scroll, no mid-token wrapping).
    let mut inner_lines = col().py(8.0);

    if file.lines.is_empty() {
        inner_lines = inner_lines.child(
            el().px(14.0)
                .py(8.0)
                .child(text("（空文件）").font(t.ty_caption).color(t.text_muted)),
        );
    } else {
        for (idx, line) in file.lines.iter().enumerate() {
            let line_no = idx + 1;
            inner_lines = inner_lines.child(
                row()
                    .h(19.0)
                    .pr(16.0)
                    .gap(10.0)
                    .center_y()
                    .child(
                        el().w(38.0)
                            .pr(4.0)
                            .justify_end()
                            .child(
                                text(line_no.to_string())
                                    .font(t.ty_small)
                                    .color(t.text_muted.alpha(0.75)),
                            ),
                    )
                    .child(
                        text(if line.is_empty() {
                            " ".to_owned()
                        } else {
                            line.clone()
                        })
                        .font(t.ty_mono)
                        .color(t.text_primary),
                    ),
            );
        }
    }

    if file.truncated {
        inner_lines = inner_lines.child(
            el().px(14.0)
                .pt(10.0)
                .pb(6.0)
                .child(
                    text(format!(
                        "仅展示前 {} 行（共 {} 行，{}）",
                        file.lines.len(),
                        file.total_lines,
                        format_byte_size(file.byte_size)
                    ))
                    .font(t.ty_small)
                    .color(t.text_muted),
                ),
        );
    }

    el().key(format!("wb-file-viewer-code-{path}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .scroll_xy()
        .child(inner_lines)
}

// ============================================================================
// Diff Tab
// ============================================================================

fn build_diff_tab_body(state: &DesktopState, t: &PigcodeTheme) -> El {
    let is_split = state.workbench.diff_state.mode() == DiffMode::Split;
    let file_count = state.workbench.diff_file_count;

    let summary_bar = row()
        .key("wb-diff-summary")
        .w_full()
        .h(34.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .child(
            text(format!("{file_count} 个文件变更"))
                .font(t.ty_caption)
                .color(t.text_secondary),
        )
        .child(
            text(if state.workbench.diff_is_live_git {
                "· Git"
            } else {
                "· 示例"
            })
            .font(t.ty_small)
            .color(t.text_muted)
            .grow(1.0),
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
            el().key("wb-diff-refresh")
                .role("button")
                .label("刷新工作区改动")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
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
                .border(0.5, t.control_border)
                .hover(t.hover)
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
        col()
            .w_full()
            .grow(1.0)
            .center()
            .gap(6.0)
            .child(icon(&icons::CHECK, 20.0).color(t.text_muted))
            .child(text("工作区暂无未提交改动").font(t.ty_ui).color(t.text_secondary))
            .child(
                text("编辑文件或让 Agent 改动代码后将在此实时显示 Diff")
                    .font(t.ty_caption)
                    .color(t.text_muted),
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
        .code_font(t.ty_mono)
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
            .child(text("终端会话已关闭").font(t.ty_caption).color(t.text_muted));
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

fn build_browser_tab_body(t: &PigcodeTheme) -> El {
    col()
        .key("wb-browser-pane")
        .w_full()
        .grow(1.0)
        .padding(14.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .h(28.0)
                .px(10.0)
                .gap(8.0)
                .center_y()
                .radius(8.0)
                .fill(t.field_bg)
                .border(0.5, t.hairline)
                .child(icon(&icons::GLOBE, 13.0).color(t.text_muted))
                .child(
                    text("http://localhost:5173")
                        .font(t.ty_caption)
                        .color(t.text_secondary),
                ),
        )
        .child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .gap(6.0)
                .radius(10.0)
                .border(0.5, t.hairline)
                .child(icon(&icons::GLOBE, 22.0).color(t.text_muted))
                .child(text("本地预览标签页").font(t.ty_ui_medium).color(t.text_primary))
                .child(
                    text("开发服务启动后可在此直接预览页面")
                        .font(t.ty_caption)
                        .color(t.text_muted),
                ),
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
                .border(0.5, t.control_border)
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| s.create_manual_checkpoint())
                .child(icon(&icons::PLUS, 11.0).color(t.text_secondary))
                .child(text("创建快照").font(t.ty_small).color(t.text_secondary)),
        );

    let mut list = col()
        .key("wb-checkpoints-list")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .padding(12.0)
        .gap(8.0)
        .scroll(ScrollSpec { stick_bottom: false });

    if state.workbench.checkpoints.is_empty() {
        list = list.center().child(
            col()
                .center()
                .gap(6.0)
                .child(icon(&icons::CLOCK, 20.0).color(t.text_muted))
                .child(text("暂无工作区检查点").font(t.ty_ui).color(t.text_secondary))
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

    let mut meta = row().w_full().gap(6.0).center_y().child(
        el().px(6.0)
            .py(2.0)
            .radius(4.0)
            .fill(t.field_bg)
            .child(
                text(cp.phase.label())
                    .font(t.ty_small)
                    .color(phase_color),
            ),
    );
    if let Some(label) = &cp.label {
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
    let confirm_id = cp.id.clone();
    let label_desc = cp
        .label
        .clone()
        .unwrap_or_else(|| cp.phase.label().to_owned());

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
        row().w_full().justify_end().child(
            el().key(format!("cp-restore-{cp_id}"))
                .role("button")
                .h(24.0)
                .px(10.0)
                .radius(5.0)
                .center()
                .border(0.5, t.control_border)
                .hover(t.hover)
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
