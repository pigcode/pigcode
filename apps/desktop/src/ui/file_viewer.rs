//! Rich multi-format workspace file manager & viewer for the right workbench (`ui/file_viewer.rs`).
//!
//! Aligned with `anomalyco/opencode-rune` (`crates/opencode-code-view/src/file/view.rs`,
//! `features/files/src/{viewer.rs, markdown.rs, image.rs}`) and Pigcode RFC 04 monochrome design:
//! - Resizable inner file explorer (`wb-files-explorer-splitter`) with distinct thin-stroke
//!   file-type icons (`FOLDER`/`FOLDER_OPEN`, `FILE_CODE`, `FILE_TEXT`, `FILE_IMAGE`, `FILE`),
//!   quiet right-aligned Git status indicators (`M`/`A`/`D`/`R`/`C`), and instant `t.surface_active`
//!   selection (zero font-weight jump).
//! - Flat monochrome `24×24 r=5` toolbar with breadcrumbs, line-selection badge (`L12–L28`),
//!   language/line/dimension metadata, `预览 / 源码` toggle, Find (`⌘F`), Word Wrap, Copy
//!   Content/Selection, Copy Path, Reveal in Finder, and Open in Standalone Tab.
//! - Virtualized (`virtual_rows`) syntax-highlighted code viewer (`t.syntax_theme()`, `ty_cv_mono`,
//!   sticky tabular line-number gutter, Shift-click line range selection, cross-line drag-select &
//!   `⌘C`, and inline find bar with `TextHighlight` match painting and `scroll_key_to` navigation).
//! - Multi-format previews: full `opencode-rune` Markdown preview (+ YAML frontmatter summary strip),
//!   interactive `rune_kit::image_zoom::Stage` raster/SVG viewer, and scrollable hairline CSV/TSV table.

use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(all(target_os = "macos", not(test)))]
use std::process::Command;
use std::rc::Rc;

use rune::{
    Anim, Color, Cursor, Drag, El, GrowthSpec, Icon, Phase, ScrollSpec, TextHighlight, TextStyle,
    Transition, Tx, col, el, hairline, icon, rich, row, text,
};
use rune_kit::diff::FileStatus;
use rune_kit::syntax::highlight as syntax_highlight;
use rune_kit::{Menu, MenuItem, Stage, TextArea, TextAreaMetrics, TextInput};

use crate::state::{DesktopState, SplitterId};
use crate::ui::icons;
use crate::ui::theme::PigcodeTheme;
use crate::ui::transcript;
use crate::ui::workbench::effective_workbench_width;
use crate::workspace_fs::{
    DirEntryInfo, FILE_EXPLORER_DEFAULT_W, FileKind, FindMatch, LoadedFile, format_byte_size,
    is_code_path, is_image_path, is_text_doc_path,
};

// Leave room for a file name and a usable source or table pane. Below
// this width selecting a file replaces the directory until it is reopened.
const FILES_SPLIT_BREAKPOINT: f32 = 390.0;

#[must_use]
fn is_showing_code_source(file: &LoadedFile, preview_enabled: bool) -> bool {
    if file.error.is_some() {
        return false;
    }
    match file.kind {
        FileKind::Code => !file.is_binary,
        FileKind::Markdown | FileKind::Svg | FileKind::Csv | FileKind::Tsv => !preview_enabled,
        FileKind::Image | FileKind::Binary => false,
    }
}

#[must_use]
fn is_html_file_path(path: &str) -> bool {
    path.rsplit('.')
        .next()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"))
}

pub(crate) fn build_files_tab_body(
    state: &DesktopState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> El {
    let files = &state.current_workbench().files;
    let selected_path = files.selected_path.as_deref();
    let loaded = selected_path.and_then(|p| files.loaded_file(p));
    let effective_w = effective_workbench_width(state);
    let narrow = effective_w < FILES_SPLIT_BREAKPOINT;

    let toolbar = build_file_toolbar(selected_path, loaded, true, state, t);

    let viewer_w = if narrow || !files.explorer_open {
        effective_w
    } else {
        (effective_w - files.clamped_explorer_width(effective_w) - 1.0).max(220.0)
    };

    let body = if narrow {
        if files.explorer_open {
            build_file_explorer(state, t, true)
        } else {
            build_viewer_with_find(selected_path, loaded, viewer_w, state, t)
        }
    } else if files.explorer_open {
        let explorer_w = files.clamped_explorer_width(effective_w);
        let active = state.active_splitter == Some(SplitterId::FileExplorer);
        let hovered = state.hovered_splitter == Some(SplitterId::FileExplorer);
        let div_color = if active {
            t.focus_border.alpha(0.55)
        } else if hovered {
            t.focus_border.alpha(0.32)
        } else {
            t.hairline
        };

        let panes = row()
            .w_full()
            .h_full()
            .min_w(0.0)
            .min_h(0.0)
            .child(
                el().key("wb-file-explorer-col")
                    .w(explorer_w)
                    .h_full()
                    .min_w(0.0)
                    .child(build_file_explorer(state, t, false)),
            )
            .child(
                el().key("wb-files-explorer-divider")
                    .w(1.0)
                    .min_w(1.0)
                    .h_full()
                    .fill(div_color)
                    .a11y_hidden()
                    .transition(Transition::none()),
            )
            .child(build_viewer_with_find(
                selected_path,
                loaded,
                viewer_w,
                state,
                t,
            ));

        let drag_handle = el()
            .key("wb-files-explorer-splitter")
            .role("separator")
            .label("调整文件树宽度")
            .absolute((explorer_w - 4.0).max(0.0), 0.0)
            .w(9.0)
            .h_full()
            .hit()
            .fill(Color::TRANSPARENT)
            .cursor(Cursor::ResizeEw)
            .transition(Transition::none())
            .on_hover_change(|s: &mut DesktopState, inside, _tx: &mut Tx| {
                if inside {
                    s.hovered_splitter = Some(SplitterId::FileExplorer);
                } else if s.hovered_splitter == Some(SplitterId::FileExplorer) {
                    s.hovered_splitter = None;
                }
            })
            .on_drag(
                move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| match d.phase {
                    Phase::Down => {
                        s.active_splitter = Some(SplitterId::FileExplorer);
                        s.current_workbench_mut().files.explorer_drag_origin_w = Some(explorer_w);
                    }
                    Phase::Move => {
                        let origin = s
                            .current_workbench_mut()
                            .files
                            .explorer_drag_origin_w
                            .unwrap_or(explorer_w);
                        let container_w = effective_workbench_width(s);
                        s.current_workbench_mut()
                            .files
                            .set_explorer_width(origin + d.dx, container_w);
                        tx.instant();
                    }
                    Phase::Up => {
                        if s.active_splitter == Some(SplitterId::FileExplorer) {
                            s.active_splitter = None;
                        }
                        s.current_workbench_mut().files.explorer_drag_origin_w = None;
                    }
                },
            )
            .on_double_press(|s: &mut DesktopState| {
                let container_w = effective_workbench_width(s);
                s.current_workbench_mut()
                    .files
                    .set_explorer_width(FILE_EXPLORER_DEFAULT_W, container_w);
            });

        el().key("wb-files-split")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .child(panes)
            .child(drag_handle)
    } else {
        build_viewer_with_find(selected_path, loaded, viewer_w, state, t)
    };

    mount_file_tree_context_menu(state, t, layer);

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

pub(crate) fn build_standalone_file_tab_body(
    path: &str,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let files = &state.current_workbench().files;
    let loaded = files.loaded_file(path);
    let viewer_w = effective_workbench_width(state);
    let toolbar = build_file_toolbar(Some(path), loaded, false, state, t);

    col()
        .key(format!("wb-file-tab-{path}"))
        .w_full()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .child(toolbar)
        .child(hairline(t.hairline).w_full())
        .child(build_viewer_with_find(
            Some(path),
            loaded,
            viewer_w,
            state,
            t,
        ))
}

fn build_viewer_with_find(
    selected_path: Option<&str>,
    loaded: Option<&LoadedFile>,
    viewer_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let show_find = state.current_workbench().files.find_open
        && loaded.is_some_and(|f| {
            is_showing_code_source(f, state.current_workbench().files.markdown_preview)
        });

    let viewer = build_file_viewer(selected_path, loaded, viewer_w, state, t);
    if !show_find {
        return viewer;
    }

    let Some(rel_path) = selected_path else {
        return viewer;
    };
    let find_bar = build_find_bar(rel_path, state, t);
    col()
        .key("wb-file-viewer-column")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .child(find_bar)
        .child(hairline(t.hairline).w_full())
        .child(viewer)
}

// ============================================================================
// Toolbar (`opencode-rune` flat monochrome 24×24 r=5 controls)
// ============================================================================

fn toolbar_icon_btn(
    key: &'static str,
    glyph: &'static Icon,
    tooltip: &'static str,
    active: bool,
    icon_color: Option<Color>,
    t: &PigcodeTheme,
) -> El {
    let fg = icon_color.unwrap_or(if active {
        t.text_primary
    } else {
        t.text_secondary
    });
    let mut btn = el()
        .key(key)
        .role("button")
        .label(tooltip)
        .help(tooltip)
        .size(24.0, 24.0)
        .radius(5.0)
        .center()
        .cursor(t.interactive_cursor())
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .press_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_active
        } else {
            Color::TRANSPARENT
        })
        .child(icon(glyph, 13.0).color(fg));
    if !active {
        btn = btn.hover(t.hover).press(t.selected);
    }
    btn
}

fn build_file_toolbar(
    path: Option<&str>,
    loaded: Option<&LoadedFile>,
    show_explorer_toggle: bool,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let files = &state.current_workbench().files;
    let explorer_open = files.explorer_open;
    let preview_mode = files.markdown_preview;
    let archived =
        state.nav == crate::state::PrimaryNav::Bots && state.is_active_bot_thread_archived();
    let is_editing = !archived && path.is_some_and(|p| files.is_editing(p));
    let is_dirty = path.is_some_and(|p| files.is_dirty(p));
    let is_editable = path.is_some_and(|p| files.is_editable_file(p));
    let showing_source =
        !is_editing && loaded.is_some_and(|f| is_showing_code_source(f, preview_mode));

    let mut info_row = None;
    let mut bar = row()
        .w_full()
        .h(34.0)
        .px(8.0)
        .gap(4.0)
        .center_y()
        .instant_changes();

    if show_explorer_toggle {
        let toggle = toolbar_icon_btn(
            "wb-files-toggle-tree",
            &icons::SIDEBAR_LEFT,
            if explorer_open {
                "收起文件目录"
            } else {
                "展开文件目录"
            },
            explorer_open,
            None,
            t,
        )
        .on_press(|s: &mut DesktopState| {
            s.current_workbench_mut().files.explorer_open =
                !s.current_workbench_mut().files.explorer_open;
        });
        bar = bar.child(toggle);
    }

    // Collapse the middle of long paths before shrinking the filename.
    // Every compact segment can still reveal the containing directory.
    let width = effective_workbench_width(state);
    let closing = files
        .pending_close_dirty_tab
        .as_deref()
        .and_then(|tab| state.dirty_path_for_workbench_tab(tab))
        .is_some_and(|dirty| Some(dirty.as_str()) == path);
    let split_toolbar = width < 520.0 || (width < 600.0 && is_dirty);
    let compact = width < 450.0 || (!split_toolbar && width < 600.0);
    let mut crumbs = row()
        .key("wb-files-breadcrumbs")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .center_y();
    let part = |key: String, name: &str, dir: String| {
        let help = if dir.is_empty() {
            files.root_name.clone()
        } else {
            dir.clone()
        };
        el().key(key)
            .role("button")
            .help(help)
            .px(4.0)
            .py(2.0)
            .radius(4.0)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .transition(Transition::none())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| s.current_workbench_mut().files.reveal_dir(&dir))
            .child(
                text(name.to_owned())
                    .font(t.ty_caption)
                    .color(t.text_muted)
                    .max_w(108.0)
                    .truncate(),
            )
    };
    let separator = || text("›").font(t.ty_small).color(t.text_muted);
    if !compact || path.is_none() {
        crumbs = crumbs.child(part(
            "wb-crumb-root".into(),
            &files.root_name,
            String::new(),
        ));
    }
    if let Some(rel) = path {
        let (parent, filename) = rel.rsplit_once('/').unwrap_or(("", rel));
        if !parent.is_empty() {
            let segments = parent.split('/').count();
            if compact || segments > 3 || (segments > 1 && width < 900.0) {
                if !compact {
                    crumbs = crumbs.child(separator());
                }
                crumbs = crumbs.child(part(format!("wb-crumb-{parent}"), "…", parent.to_owned()));
            } else {
                let mut directory = String::new();
                for name in parent.split('/') {
                    if !directory.is_empty() {
                        directory.push('/');
                    }
                    directory.push_str(name);
                    crumbs = crumbs.child(separator()).child(part(
                        format!("wb-crumb-{directory}"),
                        name,
                        directory.clone(),
                    ));
                }
            }
        }
        if !compact || !parent.is_empty() {
            crumbs = crumbs.child(separator());
        }
        crumbs = crumbs.child(
            text(filename.to_owned())
                .key("wb-files-basename")
                .font(t.ty_caption)
                .color(t.text_primary)
                .help(rel.to_owned())
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    }
    bar = bar.child(crumbs);

    // Line-selection badge (`L12` / `L12–L28`) when lines are selected in source view.
    if showing_source && let Some(badge) = files.selected_line_badge() {
        let badge_font = TextStyle {
            features: "'tnum' 1",
            ..t.ty_cv_mono_sm
        };
        bar = bar.child(
            el().key("wb-files-line-badge")
                .role("button")
                .label(format!("已选行 {badge}，点击清除"))
                .help("清除行选择")
                .h(20.0)
                .px(6.0)
                .radius(5.0)
                .center()
                .fill(t.surface_active)
                .border(0.5, t.hairline)
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| {
                    s.current_workbench_mut().files.clear_line_selection()
                })
                .child(
                    text(badge)
                        .font(badge_font)
                        .color(t.text_primary)
                        .single_line(),
                ),
        );
    }

    // Compact metadata summary (`JSON · 14 行 · 317 B` or `1200 × 520 · 23.4 KB`).
    if let Some(file) = loaded {
        let meta_text = format_file_metadata(path, file, files);
        bar = bar.child(
            text(meta_text.clone())
                .help(meta_text)
                .key("wb-files-meta")
                .font(TextStyle {
                    features: "'tnum' 1",
                    ..t.ty_small
                })
                .color(t.text_muted)
                .shrink()
                .truncate(),
        );

        // Keep a readable path and put file actions below it when the two groups
        // cannot share one row (especially with a selected line range or edit controls).
        if split_toolbar {
            info_row = Some(bar);
            bar = row()
                .w_full()
                .min_h(30.0)
                .px(8.0)
                .pb(4.0)
                .gap(4.0)
                .center_y()
                .flex_wrap()
                .justify_end()
                .instant_changes();
        }

        // `预览 / 源码` toggle for Markdown, SVG, and CSV/TSV (hidden while editing raw text).
        if !is_editing && file.kind.supports_preview_toggle() && file.error.is_none() {
            let preview_icon = match file.kind {
                FileKind::Csv | FileKind::Tsv => &icons::TABLE,
                _ => &icons::EYE,
            };
            let tip = if preview_mode {
                "切换到源码视图"
            } else {
                "切换到预览视图"
            };
            bar = bar.child(
                row()
                    .key("wb-files-md-mode")
                    .role("button")
                    .label(tip)
                    .help(tip)
                    .h(24.0)
                    .px(7.0)
                    .gap(4.0)
                    .center_y()
                    .radius(5.0)
                    .border(0.5, t.control_border)
                    .cursor(t.interactive_cursor())
                    .transition(Transition::none())
                    .hover(t.hover)
                    .press(t.selected)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .press_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press(|s: &mut DesktopState| {
                        s.current_workbench_mut().files.markdown_preview =
                            !s.current_workbench_mut().files.markdown_preview;
                    })
                    .child(
                        icon(
                            if preview_mode {
                                &icons::CODE
                            } else {
                                preview_icon
                            },
                            12.0,
                        )
                        .color(t.text_secondary),
                    )
                    .child(
                        text(if preview_mode { "源码" } else { "预览" })
                            .font(t.ty_small)
                            .color(t.text_secondary)
                            .single_line(),
                    ),
            );
        }

        // Inline edit controls (`编辑`/`完成`, plus `保存` & `放弃` when dirty).
        if !archived
            && is_editable
            && let Some(rel) = path
        {
            let edit_rel = rel.to_owned();
            let mut edit_btn = row()
                .key("wb-files-edit-btn")
                .role("button")
                .label(if is_editing {
                    "退出编辑"
                } else {
                    "编辑文件"
                })
                .help(if is_editing {
                    "完成编辑"
                } else {
                    "编辑文件"
                })
                .h(24.0)
                .px(7.0)
                .gap(4.0)
                .center_y()
                .radius(5.0)
                .border(0.5, t.control_border)
                .fill(if is_editing {
                    t.surface_active
                } else {
                    Color::TRANSPARENT
                })
                .cursor(t.interactive_cursor())
                .transition(Transition::none())
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    if s.current_workbench_mut().files.is_editing(&edit_rel) {
                        s.current_workbench_mut().files.stop_editing(&edit_rel);
                    } else if s.current_workbench_mut().files.start_editing(&edit_rel) {
                        tx.focus_when_shown("wb_file_editor_input", false);
                    }
                })
                .child(
                    icon(
                        if is_editing {
                            &icons::CHECK
                        } else {
                            &icons::PENCIL
                        },
                        11.5,
                    )
                    .color(if is_editing {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }),
                )
                .child(
                    text(if is_editing { "完成" } else { "编辑" })
                        .font(t.ty_small)
                        .color(if is_editing {
                            t.text_primary
                        } else {
                            t.text_secondary
                        })
                        .single_line(),
                );
            if !is_editing {
                edit_btn = edit_btn.hover(t.hover).press(t.selected);
            }
            bar = bar.child(edit_btn);

            if is_dirty {
                let save_rel = rel.to_owned();
                let discard_rel = rel.to_owned();
                bar = bar
                    .child(
                        el().key("wb-files-save-btn")
                            .role("button")
                            .label("保存文件")
                            .help("保存修改 (⌘S)")
                            .h(24.0)
                            .px(8.0)
                            .radius(5.0)
                            .center()
                            .fill(if closing {
                                t.surface_active
                            } else {
                                t.primary_bg
                            })
                            .cursor(t.interactive_cursor())
                            .transition(Transition::none())
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .press_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(move |s: &mut DesktopState| {
                                let _ = s.save_file_draft(&save_rel);
                            })
                            .child(
                                text("保存")
                                    .font(t.ty_small)
                                    .color(if closing {
                                        t.text_primary
                                    } else {
                                        t.primary_fg
                                    })
                                    .single_line(),
                            ),
                    )
                    .child(
                        el().key("wb-files-discard-btn")
                            .role("button")
                            .label("放弃修改")
                            .help("放弃未保存修改")
                            .h(24.0)
                            .px(7.0)
                            .radius(5.0)
                            .center()
                            .border(0.5, t.control_border)
                            .cursor(t.interactive_cursor())
                            .transition(Transition::none())
                            .hover(t.hover)
                            .press(t.selected)
                            .hover_motion(Anim::INSTANT, Anim::INSTANT)
                            .press_motion(Anim::INSTANT, Anim::INSTANT)
                            .on_press(move |s: &mut DesktopState| {
                                s.current_workbench_mut().files.discard_draft(&discard_rel);
                                s.show_toast("已放弃未保存修改");
                            })
                            .child(
                                text("放弃")
                                    .font(t.ty_small)
                                    .color(t.text_secondary)
                                    .single_line(),
                            ),
                    );
            }
        }

        // Source-mode actions: Find (`⌘F`) and Word Wrap (`自动换行`).
        if showing_source {
            let find_btn = toolbar_icon_btn(
                "wb-files-find-btn",
                &icons::SEARCH,
                "页内查找 (⌘F)",
                files.find_open,
                None,
                t,
            )
            .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                if s.current_workbench_mut().files.find_open {
                    s.current_workbench_mut().files.close_find();
                } else {
                    s.current_workbench_mut().files.open_find(tx);
                }
            });
            bar = bar.child(find_btn);

            let wrapped = files.effective_wrap(file);
            let wrap_path = path.map(ToOwned::to_owned);
            let wrap_btn = toolbar_icon_btn(
                "wb-files-wrap-btn",
                &icons::WRAP_TEXT,
                if wrapped {
                    "取消自动换行"
                } else {
                    "自动换行"
                },
                wrapped,
                None,
                t,
            )
            .on_press(move |s: &mut DesktopState| {
                if let Some(ref rel) = wrap_path {
                    s.current_workbench_mut().files.toggle_wrap(rel);
                } else {
                    let cur = s.current_workbench_mut().files.wrap_lines.unwrap_or(false);
                    s.current_workbench_mut().files.wrap_lines = Some(!cur);
                }
            });
            bar = bar.child(wrap_btn);
        }

        // Copy Content / Selection (for any text-backed file including Markdown, CSV, SVG).
        if (is_editing || ((!file.is_binary || file.kind == FileKind::Svg) && file.error.is_none()))
            && let Some(rel) = path
        {
            let copy_rel = rel.to_owned();
            let has_line_sel = showing_source && files.selected_line_range().is_some();
            let is_copied = state.copied_feedback_key.as_deref() == Some("wb-file-copy");
            let copy_tip = if is_editing {
                "复制当前草稿"
            } else if has_line_sel {
                "复制选中行"
            } else {
                "复制内容"
            };
            let copy_btn = toolbar_icon_btn(
                "wb-files-copy-btn",
                if is_copied {
                    &icons::CHECK
                } else {
                    &icons::COPY
                },
                copy_tip,
                false,
                is_copied.then_some(t.cv_added),
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                if let Some(payload) = s
                    .current_workbench_mut()
                    .files
                    .copy_text_for_file(&copy_rel)
                {
                    let msg = if let Some(badge) =
                        s.current_workbench_mut().files.selected_line_badge()
                    {
                        format!("已复制 {badge}")
                    } else {
                        "已复制文件内容".into()
                    };
                    tx.copy(&payload);
                    s.mark_copied("wb-file-copy", msg);
                }
            });
            bar = bar.child(copy_btn);
        }
    }

    if let Some(rel) = path {
        let copy_path = rel.to_owned();
        let is_path_copied = state.copied_feedback_key.as_deref() == Some("wb-file-path");
        let path_btn = toolbar_icon_btn(
            "wb-files-copy-path-btn",
            if is_path_copied {
                &icons::CHECK
            } else {
                &icons::LINK
            },
            "复制路径",
            false,
            is_path_copied.then_some(t.cv_added),
            t,
        )
        .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
            tx.copy(&copy_path);
            s.mark_copied("wb-file-path", "已复制文件路径");
        });
        bar = bar.child(path_btn);

        let reveal_rel = rel.to_owned();
        let reveal_btn = toolbar_icon_btn(
            "wb-files-reveal-btn",
            &icons::FOLDER_OPEN,
            "在访达中显示",
            false,
            None,
            t,
        )
        .on_press(move |s: &mut DesktopState| {
            let full = s.current_workbench_mut().files.root.join(&reveal_rel);
            #[cfg(all(target_os = "macos", not(test)))]
            {
                if full.exists() {
                    drop(Command::new("open").args(["-R"]).arg(&full).spawn());
                }
            }
            let _ = full;
            s.show_toast("已在访达中定位文件");
        });
        bar = bar.child(reveal_btn);
    }

    if show_explorer_toggle && let Some(rel) = path {
        let open_path = rel.to_owned();
        let open_tab_btn = toolbar_icon_btn(
            "wb-files-open-tab",
            &icons::EXTERNAL_TAB,
            "在独立标签页打开",
            false,
            None,
            t,
        )
        .on_press(move |s: &mut DesktopState| {
            s.current_workbench_mut()
                .open_file_preview(&open_path, true);
        });
        bar = bar.child(open_tab_btn);
    }

    let mut toolbar = col()
        .key("wb-files-toolbar")
        .w_full()
        .instant_changes()
        .children(info_row)
        .child(bar);
    if let Some(rel) = path
        && let Some(error) = files.drafts.get(rel).and_then(|d| d.save_error.as_ref())
    {
        let mut warning = row()
            .key("wb-file-save-error")
            .w_full()
            .px(12.0)
            .py(8.0)
            .gap(8.0)
            .center_y()
            .fill(t.warning.alpha(0.10))
            .child(icon(&icons::FILE, 14.0).color(t.warning))
            .child(
                text(&error.message)
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .wrap(),
            );
        if let Some(link) = error.linked_file {
            let path = rel.to_owned();
            warning = warning.child(
                el().key("wb-file-save-independent")
                    .role("button")
                    .label("仅保存此处")
                    .h(24.0)
                    .px(8.0)
                    .radius(5.0)
                    .center()
                    .cursor(t.interactive_cursor())
                    .border(0.5, t.control_border)
                    .hover(t.hover)
                    .press(t.selected)
                    .instant_changes()
                    .on_press(move |s: &mut DesktopState| {
                        if s.active_workbench_file_path().as_deref() == Some(&path) {
                            let _ = s.write_file_draft(&path, Some(link));
                        }
                    })
                    .child(
                        text("仅保存此处")
                            .font(t.ty_small)
                            .color(t.text_primary)
                            .single_line(),
                    ),
            );
        }
        toolbar = toolbar.child(warning);
    }
    toolbar
}

fn format_file_metadata(
    path: Option<&str>,
    file: &LoadedFile,
    files: &crate::workspace_fs::WorkspaceFilesState,
) -> String {
    let size = format_byte_size(file.byte_size);
    if file.invalid_utf8 {
        return format!("只读 · 非 UTF-8 · {size}");
    }
    if file.truncated {
        return format!("部分预览 · {size}");
    }
    if file.kind.is_image_like()
        && let Some(rel) = path
        && let Some(img) = files.image_handle(rel)
    {
        if let Some([w, h]) = img.intrinsic_size() {
            return format!("{} × {} · {size}", w.round() as u32, h.round() as u32);
        }
        if let Some([w, h]) = img.size() {
            return format!("{w} × {h} · {size}");
        }
    }
    if file.is_binary {
        return format!("{} · {size}", file.language_label);
    }
    format!("{} · {} 行 · {size}", file.language_label, file.total_lines)
}

// ============================================================================
// In-File Find Bar (`wb-files-find-bar`)
// ============================================================================

fn build_find_bar(rel_path: &str, state: &DesktopState, t: &PigcodeTheme) -> El {
    let files = &state.current_workbench().files;
    let query_empty = files.find_query.text.trim().is_empty();
    let matches = files.find_matches(rel_path);
    let total = matches.len();
    let active_display = if total == 0 {
        0
    } else {
        files.find_active_idx.min(total - 1) + 1
    };

    let count_text = if query_empty {
        String::new()
    } else {
        format!("{active_display}/{total}")
    };
    let count_color = if !query_empty && total == 0 {
        t.danger
    } else {
        t.text_muted
    };

    let path_change = rel_path.to_owned();
    let path_submit = rel_path.to_owned();
    let path_prev = rel_path.to_owned();
    let path_next = rel_path.to_owned();

    let input_box = row()
        .w(230.0)
        .max_w(260.0)
        .shrink()
        .h(24.0)
        .px(7.0)
        .gap(5.0)
        .center_y()
        .radius(6.0)
        .fill(t.field_bg)
        .border(0.5, t.control_border)
        .child(icon(&icons::SEARCH, 12.0).color(t.text_muted))
        .child(
            el().grow(1.0).shrink().min_w(0.0).child(
                TextInput::new(&files.find_query)
                    .plain()
                    .label("在文件中查找")
                    .placeholder("查找关键词…")
                    .width(None)
                    .on_edit(|s: &mut DesktopState| &mut s.current_workbench_mut().files.find_query)
                    .on_change(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.current_workbench_mut().files.find_active_idx = 0;
                        s.current_workbench_mut()
                            .files
                            .jump_to_active_find(&path_change, tx);
                    })
                    .on_submit(move |s: &mut DesktopState, tx: &mut Tx| {
                        s.current_workbench_mut()
                            .files
                            .step_find(&path_submit, 1, tx);
                    })
                    .build(&t.kit)
                    .key("wb_files_find_input"),
            ),
        );

    let prev_btn = toolbar_icon_btn(
        "wb-files-find-prev",
        &icons::ARROW_UP,
        "上一处",
        false,
        None,
        t,
    )
    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
        s.current_workbench_mut()
            .files
            .step_find(&path_prev, -1, tx);
    });
    let next_btn = toolbar_icon_btn(
        "wb-files-find-next",
        &icons::ARROW_DOWN,
        "下一处",
        false,
        None,
        t,
    )
    .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
        s.current_workbench_mut().files.step_find(&path_next, 1, tx);
    });
    let close_btn = toolbar_icon_btn(
        "wb-files-find-close",
        &icons::CLOSE,
        "关闭查找 (Esc)",
        false,
        None,
        t,
    )
    .on_press(|s: &mut DesktopState| {
        s.current_workbench_mut().files.close_find();
    });

    row()
        .key("wb-files-find-bar")
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .center_y()
        .fill(t.content_bg)
        .child(input_box)
        .child(
            text(count_text)
                .key("wb-files-find-count")
                .font(TextStyle {
                    features: "'tnum' 1",
                    ..t.ty_small
                })
                .color(count_color)
                .single_line(),
        )
        .child(prev_btn)
        .child(next_btn)
        .child(el().grow(1.0))
        .child(close_btn)
}

// ============================================================================
// Explorer Tree (distinct monochrome icons + Git status badges + surface_active)
// ============================================================================

fn build_git_status_map(state: &DesktopState) -> HashMap<String, FileStatus> {
    let mut map = HashMap::new();
    for diff in state.current_workbench().diff_state.files() {
        let raw = diff
            .new_path
            .as_deref()
            .or(diff.old_path.as_deref())
            .unwrap_or_default();
        let norm = raw.trim_start_matches("./");
        if !norm.is_empty() {
            map.insert(norm.to_owned(), diff.status);
        }
    }
    map
}

fn file_type_icon(rel_path: &str) -> &'static Icon {
    if is_image_path(rel_path) {
        &icons::FILE_IMAGE
    } else if is_text_doc_path(rel_path) {
        &icons::FILE_TEXT
    } else if is_code_path(rel_path) {
        &icons::FILE_CODE
    } else {
        &icons::FILE
    }
}

fn git_status_badge(status: FileStatus, t: &PigcodeTheme) -> (&'static str, Color) {
    match status {
        FileStatus::Modified => ("M", t.warning),
        FileStatus::Added => ("A", t.cv_added),
        FileStatus::Deleted => ("D", t.cv_removed),
        FileStatus::Renamed => ("R", t.cv_subtle),
        FileStatus::Copied => ("C", t.cv_subtle),
    }
}

fn build_file_explorer(state: &DesktopState, t: &PigcodeTheme, collapse_on_select: bool) -> El {
    let files = &state.current_workbench().files;
    let visible = files.visible_tree_rows();
    let searching = !files.search_edit.text.trim().is_empty();
    let git_statuses = build_git_status_map(state);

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
                .help("刷新文件树")
                .size(22.0, 22.0)
                .radius(5.0)
                .center()
                .cursor(t.interactive_cursor())
                .hover(t.hover)
                .press(t.selected)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .press_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press(|s: &mut DesktopState| s.current_workbench_mut().files.refresh())
                .child(icon(&icons::REFRESH, 12.0).color(t.text_muted)),
        );

    let search_box = el()
        .key("wb-files-search-wrap")
        .w_full()
        .px(8.0)
        .pb(6.0)
        .child(
            el().w_full().h(26.0).radius(6.0).fill(t.field_bg).child(
                TextInput::new(&files.search_edit)
                    .plain()
                    .label("搜索文件")
                    .placeholder("搜索文件…")
                    .leading_icon(&icons::SEARCH)
                    .width(None)
                    .on_edit(|s: &mut DesktopState| {
                        &mut s.current_workbench_mut().files.search_edit
                    })
                    .on_change(|s: &mut DesktopState, _tx| {
                        s.current_workbench_mut().files.ensure_search_index();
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
        .scroll(ScrollSpec {
            stick_bottom: false,
        });

    if visible.is_empty() {
        tree = tree.child(
            el().w_full().py(20.0).center().child(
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
            let status = if entry.is_dir {
                None
            } else {
                git_statuses.get(&entry.rel_path).copied()
            };
            tree = tree.child(build_explorer_row(
                &entry,
                depth,
                searching,
                collapse_on_select,
                status,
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

#[allow(clippy::too_many_arguments)]
fn build_explorer_row(
    entry: &DirEntryInfo,
    depth: usize,
    searching: bool,
    collapse_on_select: bool,
    git_status: Option<FileStatus>,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let indent = 6.0 + depth as f32 * 12.0;
    if entry.is_dir {
        let expanded = state
            .current_workbench()
            .files
            .expanded_dirs
            .contains(&entry.rel_path);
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
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press(move |s: &mut DesktopState| {
                s.current_workbench_mut().files.toggle_dir(&dir_path);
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
            .child(
                icon(
                    if expanded {
                        &icons::FOLDER_OPEN
                    } else {
                        &icons::FOLDER
                    },
                    13.0,
                )
                .color(t.text_secondary),
            )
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
        let selected = state.current_workbench().files.selected_path.as_deref()
            == Some(entry.rel_path.as_str());
        let click_path = entry.rel_path.clone();
        let ctx_path = entry.rel_path.clone();
        let dbl_path = entry.rel_path.clone();
        let label = if searching {
            entry.rel_path.clone()
        } else {
            entry.name.clone()
        };
        let file_glyph = file_type_icon(&entry.rel_path);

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
            .cursor(t.interactive_cursor())
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .press_motion(Anim::INSTANT, Anim::INSTANT)
            .fill(if selected {
                t.surface_active
            } else {
                Color::TRANSPARENT
            })
            .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                tx.instant();
                if s.settings.browser_html_click_opens_browser && is_html_file_path(&click_path) {
                    s.open_local_html_in_builtin_browser(&click_path);
                } else {
                    s.current_workbench_mut().files.select_file(&click_path);
                }
                if collapse_on_select {
                    s.current_workbench_mut().files.explorer_open = false;
                }
            })
            .on_secondary_press(move |s: &mut DesktopState, point, _tx: &mut Tx| {
                s.file_tree_context_menu = Some((ctx_path.clone(), [point.x, point.y]));
            })
            .on_double_press(move |s: &mut DesktopState| {
                s.current_workbench_mut().open_file_preview(&dbl_path, true);
            })
            .child(icon(file_glyph, 13.0).color(if selected {
                t.text_primary
            } else {
                t.text_muted
            }))
            .child(
                text(label)
                    .font(t.ty_ui)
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
        if let Some(status) = git_status {
            let (badge, color) = git_status_badge(status, t);
            item = item.child(
                text(badge)
                    .key(format!("tree-git-{}", entry.rel_path))
                    .font(TextStyle {
                        weight: 530.0,
                        ..t.ty_small
                    })
                    .color(color),
            );
        }
        if !selected {
            item = item.hover(t.hover).press(t.selected);
        }
        item
    }
}

fn mount_file_tree_context_menu(state: &DesktopState, t: &PigcodeTheme, layer: &mut Vec<El>) {
    let Some((rel_path, point)) = &state.file_tree_context_menu else {
        return;
    };
    let open_src_path = rel_path.clone();
    let is_html = is_html_file_path(rel_path);
    let mut menu = Menu::new("file-tree-context-menu")
        .at(point[0], point[1])
        .open(true)
        .min_width(172.0)
        .item(MenuItem::new("打开").icon(&icons::FILE_CODE).on_select(
            move |s: &mut DesktopState| {
                s.file_tree_context_menu = None;
                s.current_workbench_mut().files.select_file(&open_src_path);
            },
        ));
    if is_html {
        let open_browser_path = rel_path.clone();
        menu = menu.item(
            MenuItem::new("在内置浏览器中打开")
                .icon(&icons::GLOBE)
                .on_select(move |s: &mut DesktopState| {
                    s.file_tree_context_menu = None;
                    s.open_local_html_in_builtin_browser(&open_browser_path);
                }),
        );
    }
    drop(
        menu.on_close(|s: &mut DesktopState| {
            s.file_tree_context_menu = None;
        })
        .build(&t.kit, layer),
    );
}

// ============================================================================
// Multi-Format File Viewer Dispatch
// ============================================================================

fn build_file_viewer(
    selected_path: Option<&str>,
    loaded: Option<&LoadedFile>,
    viewer_w: f32,
    state: &DesktopState,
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
            .child(
                text("选择一个文件查看")
                    .font(t.ty_caption)
                    .color(t.text_muted),
            );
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

    if (state.nav != crate::state::PrimaryNav::Bots || !state.is_active_bot_thread_archived())
        && state.current_workbench().files.is_editing(path)
        && state.current_workbench().files.drafts.contains_key(path)
    {
        return build_inline_code_editor(path, file, state, t);
    }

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

    let preview_mode = state.current_workbench().files.markdown_preview;
    match file.kind {
        FileKind::Image => return build_image_viewer(path, file, state, t),
        FileKind::Svg if preview_mode => return build_image_viewer(path, file, state, t),
        FileKind::Markdown if preview_mode => {
            return build_markdown_viewer(path, file, viewer_w, state, t);
        }
        FileKind::Csv | FileKind::Tsv if preview_mode && !file.csv_rows.is_empty() => {
            return build_csv_viewer(path, file, t);
        }
        FileKind::Binary => {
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
                .child(
                    text("二进制文件，不支持文本预览")
                        .font(t.ty_ui)
                        .color(t.text_secondary),
                )
                .child(
                    text(format_byte_size(file.byte_size))
                        .font(t.ty_caption)
                        .color(t.text_muted),
                );
        }
        _ => {}
    }

    build_code_viewer(path, file, viewer_w, state, t)
}

// ============================================================================
// Rich Markdown Preview (+ YAML Frontmatter Summary Strip)
// ============================================================================

fn build_markdown_viewer(
    path: &str,
    file: &LoadedFile,
    viewer_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let text_w = (viewer_w - 40.0).clamp(240.0, 720.0);
    let mut inner = col().w_full().max_w(720.0).min_w(0.0).gap(14.0);

    if !file.frontmatter.is_empty() {
        let mut fm = col()
            .key("wb-file-md-frontmatter")
            .w_full()
            .radius(8.0)
            .fill(t.field_bg)
            .border(0.5, t.hairline)
            .px(12.0)
            .py(8.0)
            .gap(4.0);
        for (k, v) in &file.frontmatter {
            fm = fm.child(
                row()
                    .w_full()
                    .gap(10.0)
                    .items_start()
                    .child(
                        text(k.clone())
                            .font(t.ty_small)
                            .color(t.cv_subtle)
                            .w(96.0)
                            .truncate(),
                    )
                    .child(
                        text(v.clone())
                            .font(t.ty_small)
                            .color(t.text_primary)
                            .selectable(true)
                            .selection_color(t.selection_bg)
                            .wrap()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            );
        }
        inner = inner.child(fm);
    }

    let body = if file.markdown_body.is_empty() && file.frontmatter.is_empty() {
        &file.content
    } else {
        &file.markdown_body
    };
    inner = inner.child(transcript::render_styled_markdown(
        format!("wb-md-body-{path}"),
        body,
        text_w,
        false,
        state,
        t,
    ));

    col()
        .key(format!("wb-file-viewer-md-{path}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .selection_group(true)
        .items_center()
        .px(20.0)
        .py(16.0)
        .child(inner)
}

// ============================================================================
// Interactive Image & SVG Preview (`rune_kit::image_zoom::Stage`)
// ============================================================================

fn build_image_viewer(path: &str, file: &LoadedFile, state: &DesktopState, t: &PigcodeTheme) -> El {
    let files = &state.current_workbench().files;
    let Some(img) = files.image_handle(path) else {
        return col()
            .key(format!("wb-file-viewer-image-{path}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .gap(6.0)
            .child(icon(&icons::FILE_IMAGE, 22.0).color(t.text_muted))
            .child(text("正在加载图片…").font(t.ty_caption).color(t.text_muted));
    };

    if let Some(err) = img.error() {
        return col()
            .key(format!("wb-file-viewer-image-err-{path}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .px(20.0)
            .gap(6.0)
            .child(icon(&icons::FILE_IMAGE, 22.0).color(t.danger))
            .child(
                text(format!("无法解码图片：{err}"))
                    .font(t.ty_caption)
                    .color(t.danger)
                    .wrap(),
            );
    }

    if !img.is_ready() {
        return col()
            .key(format!("wb-file-viewer-image-decoding-{path}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .center()
            .gap(6.0)
            .child(icon(&icons::FILE_IMAGE, 22.0).color(t.text_muted))
            .child(text("正在解码图片…").font(t.ty_caption).color(t.text_muted));
    }

    let natural = img
        .intrinsic_size()
        .or_else(|| img.size().map(|[w, h]| [w as f32, h as f32]))
        .unwrap_or([320.0, 240.0]);
    let image_el = el()
        .key(format!("wb-image-pixels-{path}"))
        .pixels(img.pixels());
    let stage = Stage::new(
        |s: &mut DesktopState| &mut s.current_workbench_mut().files.image_zoom,
        natural,
        image_el,
    )
    .grows(file.kind == FileKind::Svg)
    .icons(&icons::PLUS, &icons::MINUS, &icons::MAXIMIZE_2)
    .labels("放大", "缩小", "适配窗口", "图片缩放控制")
    .build(&files.image_zoom, &t.kit, files.image_stage_size);

    col()
        .key(format!("wb-file-viewer-image-{path}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .on_layout(|s: &mut DesktopState, r| {
            if r[2] > 40.0 && r[3] > 40.0 {
                s.current_workbench_mut().files.image_stage_size = [r[2], r[3]];
            }
        })
        .child(stage)
}

// ============================================================================
// CSV / TSV Hairline Table Preview
// ============================================================================

fn csv_cell(value: &str, width: f32, height: f32, header: bool, t: &PigcodeTheme) -> El {
    let font = TextStyle {
        features: "'tnum' 1",
        weight: if header { 530.0 } else { t.ty_cv_ui.weight },
        ..t.ty_cv_ui
    };
    let mut cell = el()
        .size(width, height)
        .px(10.0)
        .center_y()
        .fill(if header {
            t.code_inset_bg
        } else {
            t.content_bg
        })
        .border(0.25, t.hairline);
    if !value.is_empty() {
        cell = cell.child(
            text(value)
                .font(font)
                .color(if header { t.cv_subtle } else { t.text_primary })
                .selectable(true)
                .selection_color(t.selection_bg)
                .max_w((width - 20.0).max(0.0))
                .truncate()
                .help(value.to_owned()),
        );
    }
    cell
}

fn build_csv_viewer(path: &str, file: &LoadedFile, t: &PigcodeTheme) -> El {
    let col_count = file.csv_rows.iter().map(Vec::len).max().unwrap_or(0);
    let row_count = file.csv_rows.len();
    let height = (t.ty_cv_ui.line_height + 12.0).max(30.0);
    let theme = t.clone();
    let rel = path.to_owned();
    // Virtualize the larger axis. Ragged rows stay sparse in memory. A
    // one-off extra-wide record cannot allocate rows × columns UI elements.
    let table = if col_count > 32 {
        let width = 152.0;
        row()
            .key("wb-csv-table")
            .h(height * row_count as f32)
            .virtual_cols(
                col_count,
                width,
                |_: &DesktopState, i| format!("wb-csv-col-{i}").into(),
                move |state: &DesktopState, i| {
                    let Some(file) = state.current_workbench().files.loaded_file(&rel) else {
                        return el();
                    };
                    let mut column = col().w(width);
                    for (ri, row) in file.csv_rows.iter().enumerate() {
                        column = column.child(csv_cell(
                            row.get(i).map_or("", String::as_str),
                            width,
                            height,
                            ri == 0,
                            &theme,
                        ));
                    }
                    column
                },
            )
    } else {
        let mut widths = vec![56.0f32; col_count];
        for cells in file.csv_rows.iter().take(60) {
            for (width, cell) in widths.iter_mut().zip(cells) {
                let estimate = cell
                    .chars()
                    .take(32)
                    .map(|ch| if ch.is_ascii() { 0.62 } else { 1.0 })
                    .sum::<f32>()
                    * t.ty_cv_ui.size
                    + 24.0;
                *width = width.max(estimate.min(260.0));
            }
        }
        let width: f32 = widths.iter().sum();
        col()
            .key("wb-csv-table")
            .w(width)
            .growth(GrowthSpec::default())
            .virtual_rows(
                row_count,
                height,
                |_: &DesktopState, i| format!("wb-csv-row-{i}").into(),
                move |state: &DesktopState, i| {
                    let Some(values) = state
                        .current_workbench()
                        .files
                        .loaded_file(&rel)
                        .and_then(|file| file.csv_rows.get(i))
                    else {
                        return el();
                    };
                    let mut line = row().size(width, height);
                    for (ci, &w) in widths.iter().enumerate() {
                        line = line.child(csv_cell(
                            values.get(ci).map_or("", String::as_str),
                            w,
                            height,
                            i == 0,
                            &theme,
                        ));
                    }
                    line
                },
            )
    };

    let mut inner = col().px(10.0).py(10.0).gap(10.0).child(table);
    if file.csv_total_rows > file.csv_rows.len() {
        inner = inner.child(
            text(format!(
                "仅展示前 {} 行（共 {} 行）",
                file.csv_rows.len(),
                file.csv_total_rows
            ))
            .font(t.ty_small)
            .color(t.text_muted),
        );
    }

    el().key(format!("wb-file-viewer-csv-{path}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .scroll_xy()
        .selection_group(true)
        .child(inner)
}

// ============================================================================
// Virtualized Syntax-Highlighted Code Viewer
// ============================================================================

fn build_code_viewer(
    path: &str,
    file: &LoadedFile,
    viewer_w: f32,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let files = &state.current_workbench().files;
    if file.expanded_lines.is_empty() {
        return el()
            .key(format!("wb-file-viewer-code-{path}"))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .h_full()
            .px(16.0)
            .py(12.0)
            .child(text("（空文件）").font(t.ty_caption).color(t.text_muted));
    }

    let wrap = files.effective_wrap(file);
    let line_count = file.expanded_lines.len();
    let digits = file.total_lines.max(1).to_string().len().max(3);
    let gutter_w = (digits as f32 * 8.0 + 22.0).max(46.0);
    let selected_range = files.selected_line_range();
    let syntax_theme = t.syntax_theme();
    let code_font = t.ty_cv_mono;
    let line_h = code_font.line_height.max(20.0);
    let gutter_font = TextStyle {
        size: (code_font.size - 1.0).max(11.0),
        weight: code_font.weight,
        line_height: line_h,
        features: "'tnum' 1",
        ..code_font
    };
    let code_fg = if file.language.is_some() {
        t.code_syntax.parameter
    } else {
        t.text_primary
    };

    // Group in-file find matches by `line_idx` once so every virtual row paints O(matches_on_line).
    type LineFindMatches = HashMap<usize, Vec<(usize, usize, bool)>>;
    let find_active_idx = files.find_active_idx;
    let matches_by_line: Rc<LineFindMatches> = if files.find_open {
        let all: Vec<FindMatch> = files.find_matches(path);
        let active_clamped = if all.is_empty() {
            0
        } else {
            find_active_idx.min(all.len() - 1)
        };
        let mut map: LineFindMatches = HashMap::new();
        for (mi, m) in all.into_iter().enumerate() {
            map.entry(m.line_idx).or_default().push((
                m.byte_start,
                m.byte_end,
                mi == active_clamped,
            ));
        }
        Rc::new(map)
    } else {
        Rc::new(HashMap::new())
    };

    let rel_key = Rc::<str>::from(path);
    let rel_for_build = Rc::clone(&rel_key);
    let matches_for_build = Rc::clone(&matches_by_line);

    let bg_base = t.content_bg;
    let sel_row_bg = if t.dark {
        Color::WHITE.alpha(0.08)
    } else {
        Color::BLACK.alpha(0.055)
    };
    let sel_gutter_bg = bg_base.mix(
        if t.dark { Color::WHITE } else { Color::BLACK },
        if t.dark { 0.08 } else { 0.055 },
    );
    let sel_bar_color = t.focus_border.alpha(if t.dark { 0.55 } else { 0.45 });
    let selection_color = t.selection_bg;
    let gutter_fg = t.cv_subtlest;
    let gutter_fg_sel = t.text_primary;
    let hover_bg = t.hover.alpha(0.55);
    let active_find_bg = t.warning.alpha(if t.dark { 0.42 } else { 0.34 });
    let active_find_ring = t.warning.alpha(0.75);
    let other_find_bg = t.warning.alpha(if t.dark { 0.18 } else { 0.16 });
    let cursor = t.interactive_cursor();
    let truncated = file.truncated;
    let total_lines_all = file.total_lines;
    let byte_size = file.byte_size;
    let ty_small = t.ty_small;
    let text_muted = t.text_muted;
    let total_rows = line_count + usize::from(truncated);

    let version_key = (
        path.to_owned(),
        wrap,
        selected_range,
        files.find_open,
        if files.find_open {
            files.find_query.text.clone()
        } else {
            String::new()
        },
        find_active_idx,
        t.dark,
        byte_size,
        total_rows,
    );

    let mut list = col()
        .key(format!("wb-code-rows-{path}"))
        .w_full()
        .py(8.0)
        .growth(GrowthSpec::default())
        .selection_group(true)
        .role("list")
        .label("代码内容");
    if !wrap {
        let est_w = gutter_w + (file.max_line_chars as f32 * 8.0) + 48.0;
        list = list.min_w(est_w.max(viewer_w));
    }

    let list = list
        .virtual_rows(
            total_rows,
            line_h,
            move |_: &DesktopState, i| {
                if i < line_count {
                    Cow::Owned(format!("wb-code-line-{}", i + 1))
                } else {
                    Cow::Borrowed("wb-code-truncated-footer")
                }
            },
            move |s: &DesktopState, i| {
                if i >= line_count {
                    return el().w_full().px(14.0).pt(8.0).pb(10.0).child(
                        text(format!(
                            "仅展示前 {line_count} 行（共 {total_lines_all} 行，{}）",
                            format_byte_size(byte_size)
                        ))
                        .font(ty_small)
                        .color(text_muted),
                    );
                }
                let line_no = i + 1;
                let (line_text, spans) =
                    match s.current_workbench().files.loaded_file(&rel_for_build) {
                        Some(f) if i < f.expanded_lines.len() => {
                            let raw = &f.expanded_lines[i];
                            if raw.is_empty() {
                                (" ".to_owned(), Vec::new())
                            } else {
                                let sp = f
                                    .line_highlights
                                    .get(i)
                                    .map(|hl| syntax_theme.spans(hl, 0))
                                    .unwrap_or_default();
                                (raw.clone(), sp)
                            }
                        }
                        _ => (" ".to_owned(), Vec::new()),
                    };

                let is_selected =
                    selected_range.is_some_and(|(lo, hi)| line_no >= lo && line_no <= hi);

                let mut gutter = el()
                    .key(format!("wb-code-gutter-{line_no}"))
                    .role("button")
                    .label(format!("第 {line_no} 行"))
                    .w(gutter_w)
                    .min_w(gutter_w)
                    .pl(8.0)
                    .pr(10.0)
                    .self_stretch()
                    .justify_end()
                    .items_start()
                    .fill(if is_selected { sel_gutter_bg } else { bg_base })
                    .cursor(cursor)
                    .on_press_tx(move |st: &mut DesktopState, tx: &mut Tx| {
                        st.workbench
                            .files
                            .click_line_number(line_no, tx.mods().shift);
                    })
                    .child(
                        text(line_no.to_string())
                            .font(gutter_font)
                            .color(if is_selected {
                                gutter_fg_sel
                            } else {
                                gutter_fg
                            })
                            .single_line(),
                    );
                if is_selected {
                    gutter = gutter.child(
                        el().absolute(0.0, 0.0)
                            .w(2.0)
                            .h_full()
                            .fill(sel_bar_color)
                            .a11y_hidden(),
                    );
                }
                if !wrap {
                    gutter = gutter.sticky_left(0.0);
                }

                let mut code_el = rich(line_text, spans)
                    .font(code_font)
                    .color(code_fg)
                    .selectable(true)
                    .selection_color(selection_color);
                if let Some(row_matches) = matches_for_build.get(&i) {
                    let hls = row_matches.iter().map(|&(start, end, is_active)| {
                        let mut hl = TextHighlight::new(
                            start..end,
                            if is_active {
                                active_find_bg
                            } else {
                                other_find_bg
                            },
                        )
                        .radius(2.5)
                        .pad(1.0);
                        if is_active {
                            hl = hl.ring(active_find_ring, 1.0);
                        }
                        hl
                    });
                    code_el = code_el.text_highlights(hls);
                }
                if wrap {
                    code_el = code_el.wrap_anywhere().w_full().min_w(0.0);
                } else {
                    code_el = code_el.single_line();
                }

                let code_wrap = el()
                    .pl(8.0)
                    .pr(16.0)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .child(code_el);

                let mut row_el = row()
                    .w_full()
                    .min_h(line_h)
                    .items_start()
                    .fill(if is_selected { sel_row_bg } else { bg_base })
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .child(gutter)
                    .child(code_wrap);
                if !is_selected {
                    row_el = row_el.hover(hover_bg);
                }
                row_el
            },
        )
        .virtual_rows_version(version_key);

    let mut scroll = col()
        .key(format!("wb-file-viewer-code-{path}"))
        .dir(rune::Direction::Ltr)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.content_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list);

    if !wrap {
        scroll = scroll.scroll_xy();
    }
    scroll
}

// ============================================================================
// Inline Monospace Code Editor (`wb-file-editor-*`)
// ============================================================================

fn build_inline_code_editor(
    path: &str,
    file: &LoadedFile,
    state: &DesktopState,
    t: &PigcodeTheme,
) -> El {
    let Some(draft) = state.current_workbench().files.drafts.get(path) else {
        return build_code_viewer(path, file, effective_workbench_width(state), state, t);
    };

    let mut mono_kit = t.kit.clone();
    mono_kit.metrics.text_area = Some(TextAreaMetrics {
        style: t.ty_cv_mono,
        padding: 12.0,
    });
    mono_kit.c.text_base = if file.language.is_some() {
        t.code_syntax.parameter
    } else {
        t.text_primary
    };

    let live_spans = if let Some(lang) = file.language.as_deref() {
        let hl = syntax_highlight(Some(lang), &draft.edit.text);
        t.syntax_theme().spans(&hl, 0)
    } else {
        Vec::new()
    };

    let edit_path = path.to_owned();
    let edit_root = state.current_workbench().files.root.clone();
    let change_root = edit_root.clone();
    let change_path = path.to_owned();
    let editor = TextArea::new(&draft.edit)
        .plain()
        .label(format!("编辑 {path}"))
        .width(None)
        .rows(28)
        .line_home_end(true)
        .reveal_caret_on_focus(true)
        .spans(live_spans)
        .on_edit(move |s: &mut DesktopState| {
            let files = &mut s.current_workbench_mut().files;
            if files.root == edit_root
                && let Some(draft) = files.drafts.get_mut(&edit_path)
            {
                return &mut draft.edit;
            }
            &mut files.detached_editor
        })
        .on_change(move |s: &mut DesktopState, _tx: &mut Tx| {
            let panel = s.current_workbench_mut();
            if panel.files.root == change_root {
                panel.files.sync_draft_dirty(&change_path);
                if panel.files.is_dirty(&change_path) {
                    panel.promote_preview(&format!("tab:file:{change_path}"));
                }
            }
        })
        .build(&mono_kit)
        .key("wb_file_editor_input")
        .grow(1.0)
        .w_full();

    col()
        .key(format!("wb-file-editor-{path}"))
        .dir(rune::Direction::Ltr)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(t.content_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(editor)
}
