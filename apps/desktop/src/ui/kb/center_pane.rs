//! Center workspace for Desktop 「知识库」:
//! - Multi-tab bar (pinned tabs + cross-KB badges + dirty/conflict indicators)
//! - Horizontal & Vertical split panes (2 independent side-by-side / top-bottom Live Preview panes)
//! - Per-pane note toolbar (3-mode switcher `实时预览`/`源码`/`阅读`, save status, `⌘S` save,
//!   bookmark toggle, rename, delete, `⌘O` quick switcher, inspector toggle)
//! - Inline Optimistic Concurrency Conflict Resolution banner (`保留本地` / `采用远端` / `另存为冲突副本`)
//! - Collapsible strong-typed YAML Frontmatter property bar with inline editing & soft
//!   `KbPropertyDiagnostic` quick-fix actions (`kb.note.update` with `properties`).

use pigcode_kb::ViewMode;
use pigcode_protocol::kb::KbPropertyDiagnostic;
use rune::{
    Color, El, Family, Key, TextStyle, Tx, col, edit_access, el, hairline, icon, row, text,
    text_input,
};
use rune_kit::{Placement, popover, scrim};
use serde_json::Value;

use crate::kb_poc::style::KbTheme;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::data_view::build_data_view_center;
use crate::ui::kb::editor::build_live_editor_body;
use crate::ui::kb::graph_view::build_global_graph_center_view;
use crate::ui::kb::inspector::build_unified_diff_block;
use crate::ui::kb::state::{
    KbInspectorTab, KbSplitMode, KbTabKind, KbTabState, filename_stem_from_rel_path,
    is_internal_kb_property,
};
use crate::ui::kb::{ICON_MORE_HORIZONTAL, ICON_SPLIT_H, ICON_SPLIT_V, ICON_TRASH};
use crate::ui::settings::{instant_interactive, pill_primary_btn, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;

pub(super) fn build_kb_center_workspace(
    state: &DesktopState,
    t: &PigcodeTheme,
    kb_t: &KbTheme,
    layer: &mut Vec<El>,
    size: &super::WorkspaceLayout,
) -> El {
    match size.split {
        KbSplitMode::Single => build_editor_pane(state, 0, t, kb_t, layer, size.pane),
        KbSplitMode::Horizontal => row()
            .key("kb-split-horizontal")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .child(build_editor_pane(state, 0, t, kb_t, layer, size.pane))
            .child(hairline(t.hairline).h_full().a11y_hidden())
            .child(build_editor_pane(state, 1, t, kb_t, layer, size.pane)),
        KbSplitMode::Vertical => col()
            .key("kb-split-vertical")
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .child(build_editor_pane(state, 0, t, kb_t, layer, size.pane))
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(build_editor_pane(state, 1, t, kb_t, layer, size.pane)),
    }
}

fn build_editor_pane(
    state: &DesktopState,
    pane_idx: usize,
    t: &PigcodeTheme,
    kb_t: &KbTheme,
    layer: &mut Vec<El>,
    pane_width: f32,
) -> El {
    let tab_bar = build_pane_tab_bar(state, pane_idx, t, layer, pane_width);
    let active_tab = state.kb.pane_active_tab(pane_idx);

    let body = if let Some(tab) = active_tab {
        match &tab.kind {
            KbTabKind::GlobalGraph => {
                build_global_graph_center_view(state, pane_idx, tab, t, layer)
            }
            KbTabKind::DataView { .. } => build_data_view_center(state, pane_idx, tab, t, layer),
            KbTabKind::Note => {
                let conflict_banner = tab
                    .conflict
                    .as_ref()
                    .map(|c| build_conflict_resolution_banner(&tab.id, c, t));
                let prop_bar = build_frontmatter_property_bar(state, pane_idx, tab, t, layer);
                let inline_title =
                    build_inline_title_header(pane_idx, tab, kb_t, t, prop_bar.is_some());
                let mut doc_header = col().key(format!("kb-doc-header-p{pane_idx}")).w_full();
                doc_header = doc_header.child(inline_title);
                if let Some(pb) = prop_bar {
                    doc_header = doc_header.child(pb);
                }
                let editor = build_live_editor_body(
                    state,
                    (pane_idx, pane_width),
                    tab,
                    kb_t,
                    t,
                    Some(doc_header),
                    layer,
                );

                let mut pane_col = col().grow(1.0).shrink().min_w(0.0).min_h(0.0).w_full();
                if tab.editor.find.open {
                    pane_col = pane_col.child(super::find::bar(pane_idx, tab, t));
                }
                if let Some(banner) = conflict_banner {
                    pane_col = pane_col
                        .child(banner)
                        .child(hairline(t.hairline).w_full().a11y_hidden());
                }
                if let Some(error) = &tab.save_error
                    && tab.conflict.is_none()
                    && tab.dirty
                    && tab.dirty_since.is_none()
                    && tab.save_in_flight_seq.is_none()
                {
                    let id = tab.id.clone();
                    pane_col = pane_col.child(
                        row()
                            .w_full()
                            .px(14.0)
                            .py(6.0)
                            .gap(8.0)
                            .center_y()
                            .role("alert")
                            .label("笔记未保存")
                            .child(
                                icon(&icons::ALERT_CIRCLE, 14.0)
                                    .color(t.danger)
                                    .a11y_hidden(),
                            )
                            .child(
                                text(format!("未保存 · {error}"))
                                    .font(t.ty_caption)
                                    .color(t.text_primary)
                                    .grow(1.0)
                                    .shrink()
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .child(pill_secondary_btn(
                                format!("kb-retry-save-{id}"),
                                "重试保存",
                                None,
                                false,
                                t,
                                move |s| s.kb_save_tab_now(&id),
                            )),
                    );
                }
                pane_col.child(editor)
            }
        }
    } else {
        super::home::welcome(state, pane_idx, t)
    };

    col()
        .key(format!("kb-center-pane-{pane_idx}"))
        .grow(1.0)
        .shrink()
        .min_w(280.0)
        .h_full()
        .min_h(0.0)
        .fill(t.content_bg)
        .child(tab_bar)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(body)
}

// ============================================================================
// Borderless 34px Obsidian Top Strip (1-Tab Breadcrumb / Borderless Multi-Tabs + 4 Icons)
// ============================================================================

fn build_pane_tab_bar(
    state: &DesktopState,
    pane_idx: usize,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    pane_width: f32,
) -> El {
    let cursor = t.interactive_cursor();
    let pane = &state.kb.panes[pane_idx];
    let is_focused_pane = state.kb.active_pane == pane_idx;
    let active_tab = state.kb.pane_active_tab(pane_idx);
    let ty_strip = TextStyle::new(12.5, 420.0).family(Family::Sans).lh(18.0);

    let mut tabs_row = row()
        .key(format!("kb-tab-strip-{pane_idx}"))
        .role("tablist")
        .label(format!("分屏 {} 笔记路径与标签栏", pane_idx + 1))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .h_full()
        .center_y();
    if pane.tab_ids.len() > 1 {
        tabs_row = tabs_row.scroll_x();
    }

    if pane.tab_ids.len() == 1 {
        // Single tab open: Obsidian-style flush muted breadcrumb (ZERO grey pill box!).
        if let Some(tid) = pane.tab_ids.first()
            && let Some(tab) = state.kb.tab_by_id(tid)
        {
            let is_cross_kb = state.kb.active_kb_id.as_ref() != Some(&tab.kb_id);
            let cross_kb_name = if is_cross_kb {
                state.kb.kb_by_id(&tab.kb_id).map(|k| k.name.clone())
            } else {
                None
            };
            let status_dot = tab_status_dot(tab, t);
            let stem = match tab.kind {
                KbTabKind::Note => filename_stem_from_rel_path(&tab.rel_path),
                KbTabKind::GlobalGraph | KbTabKind::DataView { .. } => tab.title.clone(),
            };
            let folder_part = if tab.kind == KbTabKind::Note {
                tab.rel_path
                    .rsplit_once('/')
                    .map(|(dir, _)| dir.replace('/', " / "))
                    .filter(|d| !d.is_empty())
            } else {
                None
            };

            let tid_sel = tid.clone();
            let mut crumb = row()
                .key(format!("kb-crumb-p{pane_idx}-{tid}"))
                .role("tab")
                .checked(true)
                .help(tab.rel_path.clone())
                .label(format!("当前笔记 {stem}"))
                .cursor(cursor)
                .h_full()
                .px(4.0)
                .gap(5.0)
                .center_y()
                .shrink()
                .min_w(0.0)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_select_tab(pane_idx, &tid_sel);
                });

            if let Some(kb_name) = cross_kb_name {
                crumb = crumb
                    .child(
                        text(kb_name)
                            .font(ty_strip)
                            .color(t.text_muted)
                            .max_w(110.0)
                            .truncate(),
                    )
                    .child(text("/").font(ty_strip).color(t.text_muted.alpha(0.55)));
            }
            if let Some(folder) = folder_part {
                crumb = crumb
                    .child(
                        text(folder)
                            .font(ty_strip)
                            .color(t.text_muted)
                            .max_w(160.0)
                            .truncate(),
                    )
                    .child(text("/").font(ty_strip).color(t.text_muted.alpha(0.55)));
            }
            crumb = crumb
                .child(
                    text(stem)
                        .font(ty_strip)
                        .color(t.text_secondary)
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .children(
                    status_dot
                        .map(|col_dot| el().size(5.0, 5.0).radius(2.5).fill(col_dot).a11y_hidden()),
                );
            tabs_row = tabs_row.child(crumb);
        }
    } else {
        // 2+ tabs open: clean borderless text tabs separated by thin 0.5px hairlines (ZERO grey pills!).
        for (idx, tid) in pane.tab_ids.iter().enumerate() {
            let Some(tab) = state.kb.tab_by_id(tid) else {
                continue;
            };
            if idx > 0 {
                tabs_row = tabs_row.child(el().h(14.0).w(0.5).fill(t.hairline).a11y_hidden());
            }
            let active = pane.active_tab_id.as_deref() == Some(tid.as_str());
            let is_cross_kb = state.kb.active_kb_id.as_ref() != Some(&tab.kb_id);
            let cross_kb_name = if is_cross_kb {
                state.kb.kb_by_id(&tab.kb_id).map(|k| k.name.clone())
            } else {
                None
            };
            let stem = match tab.kind {
                KbTabKind::Note => filename_stem_from_rel_path(&tab.rel_path),
                KbTabKind::GlobalGraph | KbTabKind::DataView { .. } => tab.title.clone(),
            };
            let status_dot = tab_status_dot(tab, t);

            let tid_sel = tid.clone();
            let tid_pin = tid.clone();
            let tid_close = tid.clone();

            let label_row = row()
                .grow(1.0)
                .px(10.0)
                .gap(5.0)
                .center_y()
                .min_w(0.0)
                .children(tab.pinned.then(|| {
                    instant_interactive(
                        el().key(format!("kb-tab-pin-p{pane_idx}-{tid}"))
                            .role("button")
                            .label(format!("取消钉选 {stem}"))
                            .help("取消钉选")
                            .cursor(cursor)
                            .size(15.0, 15.0)
                            .radius(4.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.kb_toggle_pin_tab(pane_idx, &tid_pin);
                            })
                            .child(icon(&icons::PIN, 10.0).color(t.text_muted).a11y_hidden()),
                    )
                }))
                .children(cross_kb_name.map(|kb_name| {
                    text(format!("{kb_name} /"))
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .max_w(64.0)
                        .truncate()
                }))
                .child(
                    text(stem.clone())
                        .font(ty_strip)
                        .color(if active { t.text_primary } else { t.text_muted })
                        .truncate()
                        .shrink()
                        .min_w(0.0),
                )
                .children(
                    status_dot
                        .map(|col_dot| el().size(5.0, 5.0).radius(2.5).fill(col_dot).a11y_hidden()),
                )
                .children((!tab.pinned).then(|| {
                    instant_interactive(
                        el().key(format!("kb-tab-close-p{pane_idx}-{tid}"))
                            .role("button")
                            .label(format!("关闭标签页 {stem}"))
                            .cursor(cursor)
                            .size(15.0, 15.0)
                            .radius(4.0)
                            .center()
                            .hover(t.hover)
                            .on_press(move |s: &mut DesktopState| {
                                s.kb_close_tab(pane_idx, &tid_close);
                            })
                            .child(icon(&icons::CLOSE, 9.5).color(t.text_muted).a11y_hidden()),
                    )
                }));

            let indicator = el()
                .w_full()
                .h(1.5)
                .fill(if active {
                    t.text_primary
                        .alpha(if is_focused_pane { 0.85 } else { 0.35 })
                } else {
                    Color::TRANSPARENT
                })
                .a11y_hidden();

            let mut tab_el = instant_interactive(
                col()
                    .key(format!("kb-tab-p{pane_idx}-{tid}"))
                    .role("tab")
                    .checked(active)
                    .label(format!("标签页 {stem}"))
                    .cursor(cursor)
                    .h_full()
                    .max_w(208.0)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.pane_more_menu_open = None;
                        s.kb_select_tab(pane_idx, &tid_sel);
                    })
                    .child(label_row)
                    .child(indicator),
            );
            if !active {
                tab_el = tab_el.hover(t.hover.alpha(0.55));
            }
            tabs_row = tabs_row.child(tab_el);
        }
    }

    // ONLY 4 whisper-quiet 22×22 muted icons on primary pane 0 (3 on secondary pane 1)
    let mut actions = row().gap(2.0).center_y();

    // 1. Reading / Live-Preview 1-click toggle icon (only on Markdown note tabs)
    if let Some(tab) = active_tab
        && tab.kind == KbTabKind::Note
    {
        if state.kb.split_mode == KbSplitMode::Single && pane_width >= 500. {
            let (status, color) = if tab.conflict.is_some() {
                ("有冲突", t.danger)
            } else if tab.save_error.is_some() && tab.dirty {
                ("未保存", t.danger)
            } else if tab.renaming() {
                ("改名中…", t.text_secondary)
            } else if tab.save_in_flight_seq.is_some() {
                ("保存中…", t.text_secondary)
            } else if tab.dirty {
                ("待保存", t.text_secondary)
            } else {
                ("已保存", t.text_muted)
            };
            actions = actions
                .child(
                    text(status)
                        .key(format!("kb-save-status-{pane_idx}"))
                        .font(t.ty_small)
                        .color(color)
                        .mr(7.),
                )
                .child(instant_interactive(
                    el().key(format!("kb-btn-find-p{pane_idx}"))
                        .role("button")
                        .label("在笔记内查找")
                        .help(if cfg!(target_os = "macos") {
                            "在笔记内查找 (⌘F)"
                        } else {
                            "在笔记内查找 (Ctrl+F)"
                        })
                        .cursor(cursor)
                        .size(26., 26.)
                        .radius(6.)
                        .center()
                        .fill(if tab.editor.find.open {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(if tab.editor.find.open {
                            t.selected
                        } else {
                            t.hover
                        })
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            s.kb_open_find(pane_idx, tx);
                        })
                        .child(
                            icon(&icons::SEARCH, 14.)
                                .color(t.text_secondary)
                                .a11y_hidden(),
                        ),
                ));
        }
        let is_reading = tab.editor.view_mode == ViewMode::Reading;
        let tid_mode = tab.id.clone();
        let mode_label = if is_reading {
            "返回实时预览编辑"
        } else {
            "切换阅读模式"
        };
        let mut mode_btn = instant_interactive(
            el().key(format!("kb-btn-mode-toggle-p{pane_idx}"))
                .role("button")
                .label(mode_label)
                .help(mode_label)
                .cursor(cursor)
                .size(26.0, 26.0)
                .radius(5.0)
                .center()
                .fill(if is_reading {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    let next = if is_reading {
                        ViewMode::LivePreview
                    } else {
                        ViewMode::Reading
                    };
                    s.kb_editor_set_view_mode(pane_idx, &tid_mode, next, tx);
                })
                .child(
                    icon(
                        if is_reading {
                            &icons::PENCIL
                        } else {
                            &icons::EYE
                        },
                        13.0,
                    )
                    .color(if is_reading {
                        t.text_primary
                    } else {
                        t.text_muted
                    })
                    .a11y_hidden(),
                ),
        );
        if !is_reading {
            mode_btn = mode_btn.hover(t.hover).press(t.selected);
        }
        actions = actions.child(mode_btn);
    }

    // 2. Split pane toggle & 3. Right inspector toggle (on primary pane 0)
    if pane_idx == 0 {
        let is_split = state.kb.split_mode != KbSplitMode::Single;
        actions = actions
            .child(pane_icon_btn(
                "kb-btn-split-toggle",
                if is_split {
                    "关闭分屏"
                } else {
                    "左右分屏"
                },
                if state.kb.split_mode == KbSplitMode::Vertical {
                    &ICON_SPLIT_V
                } else {
                    &ICON_SPLIT_H
                },
                is_split,
                t,
                |s| {
                    let next = if s.kb.split_mode == KbSplitMode::Single {
                        KbSplitMode::Horizontal
                    } else {
                        KbSplitMode::Single
                    };
                    s.kb_set_split_mode(next);
                },
            ))
            .child(pane_icon_btn(
                "kb-btn-toggle-inspector",
                if state.kb.inspector.open {
                    "收起右侧检查器"
                } else {
                    "展开右侧检查器"
                },
                &icons::PANEL_RIGHT,
                state.kb.inspector.open,
                t,
                |s| {
                    s.kb.inspector.open = !s.kb.inspector.open;
                    if s.kb.inspector.open {
                        s.kb_refresh_inspector_for_focused();
                    }
                },
            ));
    }

    // 4. Quiet `⋯` More menu popover (Add Property, Source mode, Bookmark, Pin, Rename, History, Quick Switch, Save, Trash)
    let more_open = state.kb.pane_more_menu_open == Some(pane_idx);
    let more_trigger_key = format!("kb-btn-more-p{pane_idx}");
    let mut more_btn = instant_interactive(
        el().key(more_trigger_key.clone())
            .role("button")
            .label("更多笔记操作")
            .help("添加属性、源码模式、书签、重命名、版本历史与更多")
            .cursor(cursor)
            .size(26.0, 26.0)
            .radius(5.0)
            .center()
            .fill(if more_open {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(move |s: &mut DesktopState| {
                s.kb.kb_switcher_open = false;
                s.kb.left_more_menu_open = false;
                s.kb.tree_context_menu = None;
                s.kb.pane_more_menu_open = if s.kb.pane_more_menu_open == Some(pane_idx) {
                    None
                } else {
                    Some(pane_idx)
                };
            })
            .child(
                icon(&ICON_MORE_HORIZONTAL, 13.5)
                    .color(if more_open {
                        t.text_primary
                    } else {
                        t.text_muted
                    })
                    .a11y_hidden(),
            ),
    );
    if !more_open {
        more_btn = more_btn.hover(t.hover).press(t.selected);
    }
    actions = actions.child(more_btn);

    if pane_idx == 1 {
        actions = actions.child(instant_interactive(
            el().key("kb-btn-close-split-pane")
                .role("button")
                .label("关闭分屏窗格")
                .help("关闭分屏")
                .cursor(cursor)
                .size(26.0, 26.0)
                .radius(5.0)
                .center()
                .hover(t.hover)
                .on_press(|s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_set_split_mode(KbSplitMode::Single);
                })
                .child(icon(&icons::CLOSE, 11.5).color(t.text_muted).a11y_hidden()),
        ));
    }

    if more_open {
        mount_pane_more_popover(state, pane_idx, &more_trigger_key, active_tab, t, layer);
    }

    row()
        .key(format!("kb-pane-tabbar-{pane_idx}"))
        .w_full()
        .h(40.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .child(tabs_row)
        .child(actions)
}

fn tab_status_dot(tab: &KbTabState, t: &PigcodeTheme) -> Option<Color> {
    if tab.conflict.is_some() || (tab.save_error.is_some() && tab.dirty_since.is_none()) {
        Some(t.danger)
    } else if tab.save_in_flight_seq.is_some() {
        Some(t.text_muted)
    } else if tab.dirty {
        Some(t.warning)
    } else {
        None
    }
}

fn pane_icon_btn(
    key: &'static str,
    label: &'static str,
    glyph: &'static rune::Icon,
    active: bool,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    let mut b = instant_interactive(
        el().key(key)
            .role("button")
            .label(label)
            .help(label)
            .cursor(t.interactive_cursor())
            .size(26.0, 26.0)
            .radius(5.0)
            .center()
            .fill(if active {
                t.selected
            } else {
                Color::TRANSPARENT
            })
            .on_press(on_press)
            .child(
                icon(glyph, 13.0)
                    .color(if active { t.text_primary } else { t.text_muted })
                    .a11y_hidden(),
            ),
    );
    if !active {
        b = b.hover(t.hover).press(t.selected);
    }
    b
}

fn mount_pane_more_popover(
    state: &DesktopState,
    pane_idx: usize,
    trigger_key: &str,
    active_tab: Option<&KbTabState>,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    let cursor = t.interactive_cursor();
    let mut menu_col = col()
        .key(format!("kb-pane-more-popover-p{pane_idx}"))
        .w(208.0)
        .padding(6.0)
        .gap(2.0);

    if let Some(tab) = active_tab
        && tab.kind == KbTabKind::Note
    {
        let is_source = tab.editor.view_mode == ViewMode::Source;
        let is_bookmarked = state
            .kb
            .caches
            .get(&tab.kb_id)
            .is_some_and(|c| c.bookmarks.iter().any(|b| b.target == tab.rel_path));
        let is_pinned = tab.pinned;

        let tid_src = tab.id.clone();
        let tid_pin = tab.id.clone();
        let tid_save = tab.id.clone();
        let tid_send = tab.id.clone();
        let kid_bm = tab.kb_id.clone();
        let rel_bm = tab.rel_path.clone();
        let title_bm = tab.title.clone();
        let tid_ren = tab.id.clone();
        let kid_del = tab.kb_id.clone();
        let rel_del = tab.rel_path.clone();

        // Add Property (lets users add YAML properties on plain notes where the bar is 0px invisible)
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-add-prop-p{pane_idx}"))
                .role("menuitem")
                .label("添加属性")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb_start_add_property(pane_idx);
                })
                .child(
                    icon(&icons::PLUS, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("添加属性")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        ));

        // Source mode toggle
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-source-p{pane_idx}"))
                .role("menuitem")
                .label("切换源码模式")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.kb.pane_more_menu_open = None;
                    let next = if is_source {
                        ViewMode::LivePreview
                    } else {
                        ViewMode::Source
                    };
                    s.kb_editor_set_view_mode(pane_idx, &tid_src, next, tx);
                })
                .child(
                    icon(&icons::CODE, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("源码模式")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(is_source.then(|| {
                    icon(&icons::CHECK, 12.0)
                        .color(t.text_primary)
                        .a11y_hidden()
                })),
        ));

        // Bookmark toggle
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-bookmark-p{pane_idx}"))
                .role("menuitem")
                .label(if is_bookmarked {
                    "取消书签"
                } else {
                    "切换书签"
                })
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_toggle_bookmark(kid_bm.clone(), rel_bm.clone(), title_bm.clone());
                })
                .child(
                    icon(
                        if is_bookmarked {
                            &icons::BOOKMARK_FILLED
                        } else {
                            &icons::BOOKMARK
                        },
                        13.0,
                    )
                    .color(t.text_secondary)
                    .a11y_hidden(),
                )
                .child(
                    text(if is_bookmarked {
                        "取消书签"
                    } else {
                        "切换书签"
                    })
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
                ),
        ));

        // Pin / unpin tab
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-pin-p{pane_idx}"))
                .role("menuitem")
                .label(if is_pinned {
                    "取消钉选标签页"
                } else {
                    "钉选标签页"
                })
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_toggle_pin_tab(pane_idx, &tid_pin);
                })
                .child(
                    icon(&icons::PIN, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(if is_pinned {
                        "取消钉选标签页"
                    } else {
                        "钉选标签页"
                    })
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
                ),
        ));

        // Vertical split option
        let is_vsplit = state.kb.split_mode == KbSplitMode::Vertical;
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-vsplit-p{pane_idx}"))
                .role("menuitem")
                .label(if is_vsplit {
                    "关闭上下分屏"
                } else {
                    "上下分屏"
                })
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    let next = if s.kb.split_mode == KbSplitMode::Vertical {
                        KbSplitMode::Single
                    } else {
                        KbSplitMode::Vertical
                    };
                    s.kb_set_split_mode(next);
                })
                .child(
                    icon(&ICON_SPLIT_V, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(if is_vsplit {
                        "关闭上下分屏"
                    } else {
                        "上下分屏"
                    })
                    .font(t.ty_caption)
                    .color(t.text_primary)
                    .grow(1.0),
                ),
        ));

        menu_col = menu_col.child(
            el().py(3.0)
                .child(hairline(t.hairline).w_full().a11y_hidden()),
        );

        // Send to Thread (Slice 6: opens Home Composer with @note:<title> chip attached)
        menu_col = menu_col.child(instant_interactive(
            row()
                .key("kb-menu-send-to-thread")
                .role("menuitem")
                .label("发送到会话")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_send_tab_to_thread(&tid_send, tx);
                })
                .child(
                    icon(&icons::ARROW_UP, 12.5)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("发送到会话")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        ));

        // Rename (focuses Editable Inline Title directly in place!)
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-rename-p{pane_idx}"))
                .role("menuitem")
                .label("重命名")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx: &mut Tx| {
                    s.kb.pane_more_menu_open = None;
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid_ren) {
                        if tb.editor.view_mode == ViewMode::Reading {
                            tb.editor.view_mode = ViewMode::LivePreview;
                        }
                        let len = tb.inline_title_edit.text.len();
                        tb.inline_title_edit.anchor = 0;
                        tb.inline_title_edit.focus = len;
                        tb.inline_title_edit.focused = true;
                    }
                    tx.focus(format!("kb-inline-title-p{pane_idx}"), false);
                })
                .child(
                    icon(&icons::PENCIL, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("重命名")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        ));

        // Version History
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-history-p{pane_idx}"))
                .role("menuitem")
                .label("版本历史")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb.active_pane = pane_idx;
                    s.kb.inspector.open = true;
                    s.kb.inspector.tab = KbInspectorTab::History;
                    s.kb_refresh_inspector_for_focused();
                })
                .child(
                    icon(&icons::CLOCK, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("版本历史")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                ),
        ));

        // Quick Switcher (⌘O)
        let qo_shortcut = if cfg!(target_os = "macos") {
            "⌘O"
        } else {
            "Ctrl+O"
        };
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-quick-switch-p{pane_idx}"))
                .role("menuitem")
                .label("快速切换 (⌘O)")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_open_quick_switcher(tx);
                })
                .child(
                    icon(&icons::SEARCH, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("快速切换")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(text(qo_shortcut).font(t.ty_small).color(t.text_muted)),
        ));

        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-find-p{pane_idx}"))
                .role("menuitem")
                .label("在当前笔记中查找")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_open_find(pane_idx, tx);
                })
                .child(
                    icon(&icons::SEARCH, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("在笔记中查找")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(
                    text(if cfg!(target_os = "macos") {
                        "⌘F"
                    } else {
                        "Ctrl+F"
                    })
                    .font(t.ty_small)
                    .color(t.text_muted),
                ),
        ));

        // Immediate save (⌘S)
        let save_shortcut = if cfg!(target_os = "macos") {
            "⌘S"
        } else {
            "Ctrl+S"
        };
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-save-p{pane_idx}"))
                .role("menuitem")
                .label("立即保存 (⌘S)")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_save_tab_now(&tid_save);
                })
                .child(
                    icon(&icons::CHECK, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("立即保存")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(text(save_shortcut).font(t.ty_small).color(t.text_muted)),
        ));

        menu_col = menu_col.child(
            el().py(3.0)
                .child(hairline(t.hairline).w_full().a11y_hidden()),
        );

        // Move to Trash
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-delete-p{pane_idx}"))
                .role("menuitem")
                .label("移入回收站")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_delete_note(kid_del.clone(), rel_del.clone());
                })
                .child(icon(&ICON_TRASH, 13.0).color(t.danger).a11y_hidden())
                .child(
                    text("移入回收站")
                        .font(t.ty_caption)
                        .color(t.danger)
                        .grow(1.0),
                ),
        ));
    } else {
        let qo_shortcut = if cfg!(target_os = "macos") {
            "⌘O"
        } else {
            "Ctrl+O"
        };
        menu_col = menu_col.child(instant_interactive(
            row()
                .key(format!("kb-menu-quick-switch-p{pane_idx}"))
                .role("menuitem")
                .label("快速切换 (⌘O)")
                .cursor(cursor)
                .w_full()
                .h(30.0)
                .px(8.0)
                .gap(8.0)
                .center_y()
                .radius(6.0)
                .hover(t.hover)
                .press(t.selected)
                .on_press_tx(|s: &mut DesktopState, tx: &mut Tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_open_quick_switcher(tx);
                })
                .child(
                    icon(&icons::SEARCH, 13.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text("快速切换")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .child(text(qo_shortcut).font(t.ty_small).color(t.text_muted)),
        ));
    }

    layer.push(
        scrim::<DesktopState>("kb-pane-more-scrim", |s| {
            s.kb.pane_more_menu_open = None;
        })
        .fill(Color::TRANSPARENT),
    );
    let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
    layer.push(popover::anchored(
        &t.kit,
        surface,
        trigger_key,
        Placement::BottomEnd,
        4.0,
    ));
}

// ============================================================================
// Inline Optimistic Concurrency Conflict Resolution Banner
// ============================================================================

fn build_conflict_resolution_banner(
    tab_id: &str,
    conflict: &crate::ui::kb::state::KbConflictState,
    t: &PigcodeTheme,
) -> El {
    let tid_keep = tab_id.to_owned();
    let tid_remote = tab_id.to_owned();
    let tid_copy = tab_id.to_owned();

    col()
        .key(format!("kb-conflict-banner-{tab_id}"))
        .role("alert")
        .label("笔记版本冲突")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .fill(t.danger.alpha(if t.dark { 0.14 } else { 0.08 }))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(
                    icon(&icons::ALERT_CIRCLE, 15.0)
                        .color(t.danger)
                        .a11y_hidden(),
                )
                .child(
                    text(format!(
                        "远端已更新到版本 {}，本地修改基于版本 {}。请选择要保留的内容。",
                        conflict.detail.current_revision, conflict.detail.expected_revision
                    ))
                    .font(t.ty_ui_medium)
                    .color(t.text_primary)
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .wrap(),
                ),
        )
        .child(build_unified_diff_block(&conflict.unified_diff, t))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap(8.0)
                .center_y()
                .child(pill_primary_btn(
                    format!("kb-conflict-keep-local-{tab_id}"),
                    "保留本地",
                    t,
                    move |s| s.kb_resolve_conflict_keep_local(&tid_keep),
                ))
                .child(pill_secondary_btn(
                    format!("kb-conflict-use-remote-{tab_id}"),
                    "采用远端",
                    None,
                    false,
                    t,
                    move |s| s.kb_resolve_conflict_use_remote(&tid_remote),
                ))
                .child(pill_secondary_btn(
                    format!("kb-conflict-save-copy-{tab_id}"),
                    "另存副本",
                    None,
                    false,
                    t,
                    move |s| s.kb_resolve_conflict_save_copy(&tid_copy),
                )),
        )
}

// ============================================================================
// Editable Obsidian Inline Title (`kb-inline-title-p{pane}`)
// ============================================================================

fn build_inline_title_header(
    pane_idx: usize,
    tab: &KbTabState,
    kb_t: &KbTheme,
    t: &PigcodeTheme,
    has_prop_bar: bool,
) -> El {
    let title_key = format!("kb-inline-title-p{pane_idx}");
    let bottom_gap = if has_prop_bar { 6.0 } else { 18.0 };

    if tab.editor.view_mode == ViewMode::Reading {
        return el().w_full().mb(bottom_gap).child(
            text(filename_stem_from_rel_path(&tab.rel_path))
                .key(title_key)
                .font(kb_t.ty_inline_title)
                .color(t.text_primary)
                .w_full()
                .wrap(),
        );
    }

    let tid_edit = tab.id.clone();
    let tid_change = tab.id.clone();
    let tid_focus = tab.id.clone();
    let tid_key = tab.id.clone();
    let tid_layout = tab.id.clone();
    let key_for_layout = title_key.clone();

    let inp = text_input(&tab.inline_title_edit, kb_t.ty_inline_title)
        .key(title_key)
        .label("笔记标题")
        .placeholder("未命名", t.text_muted)
        .wrap_anywhere()
        .w_full()
        .color(t.text_primary)
        .caret(t.text_primary, t.selection_bg)
        .on_edit(edit_access(move |s: &mut DesktopState| {
            if let Some(idx) = s.kb.tabs.iter().position(|tb| tb.id == tid_edit) {
                &mut s.kb.tabs[idx].inline_title_edit
            } else {
                &mut s.kb.fallback_edit
            }
        }))
        .on_input_change(move |s: &mut DesktopState, _tx: &mut Tx| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_change)
                && tb.inline_title_edit.text.contains(['\r', '\n'])
            {
                let flat = tb.inline_title_edit.text.replace(['\r', '\n'], " ");
                tb.inline_title_edit.replace_text(flat);
            }
        })
        .on_focus_change(move |s: &mut DesktopState, focused: bool, tx: &mut Tx| {
            if focused {
                s.kb.active_pane = pane_idx;
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_focus) {
                    tb.inline_title_focused = true;
                }
            } else {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_focus) {
                    tb.inline_title_focused = false;
                }
                s.kb_commit_inline_title(pane_idx, &tid_focus, false, tx);
            }
        })
        .on_input_key(move |s: &mut DesktopState, ev, tx: &mut Tx| match ev.key {
            _ if s
                .kb
                .tab_by_id(&tid_key)
                .is_some_and(|tab| tab.inline_title_edit.preedit().is_some()) =>
            {
                false
            }
            Key::Enter | Key::Down => {
                s.kb_commit_inline_title(pane_idx, &tid_key, true, tx);
                true
            }
            Key::Escape => {
                let first_bid = if let Some(tb) = s.kb.tab_by_id_mut(&tid_key) {
                    let stem = filename_stem_from_rel_path(&tb.rel_path);
                    tb.inline_title_edit.replace_text(stem);
                    tb.editor.doc.blocks().first().map(|b| b.id)
                } else {
                    None
                };
                if let Some(bid) = first_bid {
                    s.kb_editor_focus_block_from_doc(pane_idx, &tid_key, bid, 0, 0, tx);
                }
                true
            }
            _ => false,
        })
        .on_layout_tx(move |s: &mut DesktopState, _rect, tx: &mut Tx| {
            if s.kb
                .pending_focus_inline_title
                .as_ref()
                .is_some_and(|(p, t_id)| *p == pane_idx && t_id == &tid_layout)
            {
                s.kb.pending_focus_inline_title = None;
                tx.focus(key_for_layout.clone(), false);
            }
        });

    el().w_full().mb(bottom_gap).child(inp)
}

// ============================================================================
// Collapsible Strong-Typed YAML Frontmatter Property Bar (BELOW Inline Title; 0px on plain notes!)
// ============================================================================

fn build_frontmatter_property_bar(
    state: &DesktopState,
    pane_idx: usize,
    tab: &KbTabState,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) -> Option<El> {
    let cursor = t.interactive_cursor();
    let expanded = tab.editor.frontmatter_expanded;
    let tab_id = tab.id.clone();
    let diag_count = tab.diagnostics.len();

    let reading = tab.editor.view_mode == ViewMode::Reading;
    let schema = tab.note_type.as_ref().and_then(|slug| {
        state
            .kb
            .caches
            .get(&tab.kb_id)?
            .note_types
            .iter()
            .find(|nt| &nt.slug == slug)
    });
    let fields = schema.map_or(&[][..], |t| t.fields.as_slice());
    // Keep schema order, include unfilled fields and render the type once.
    let mut display_props = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for key in fields
        .iter()
        .map(|f| &f.key)
        .chain(tab.properties.keys())
        .chain(tab.pending_properties.keys())
    {
        if key == "type" || is_internal_kb_property(key) || !seen.insert(key) {
            continue;
        }
        let field = fields.iter().find(|f| &f.key == key);
        let value = tab
            .pending_properties
            .get(key)
            .or_else(|| tab.properties.get(key))
            .unwrap_or(&Value::Null);
        if value.is_null() && field.is_none() {
            continue;
        }
        display_props.push((key, value, field));
    }
    if display_props.is_empty() && tab.note_type.is_none() && diag_count == 0 && !expanded {
        return None;
    }
    let note_type_label = schema
        .map(|s| s.name.clone())
        .or_else(|| tab.note_type.clone())
        .unwrap_or_else(|| "自由笔记".into());
    let collapsed_type = tab.note_type.as_ref().map(|_| note_type_label.clone());

    let tid_toggle = tab_id.clone();
    let type_trigger_key = format!("kb-prop-type-trigger-p{pane_idx}");
    let type_menu_open =
        state.kb.type_menu_for.as_ref() == Some(&tab_id) && state.kb.active_pane == pane_idx;
    let tid_type = tab_id.clone();

    let type_pill = instant_interactive(
        row()
            .key(type_trigger_key.clone())
            .role("button")
            .label(format!("切换笔记类型：{note_type_label}"))
            .cursor(cursor)
            .h(22.0)
            .px(8.0)
            .gap(4.0)
            .center_y()
            .radius(11.0)
            .fill(if type_menu_open {
                t.selected
            } else {
                t.field_bg
            })
            .border(0.5, t.hairline)
            .on_press(move |s: &mut DesktopState| {
                s.kb.active_pane = pane_idx;
                s.kb.type_menu_for = (!type_menu_open).then(|| tid_type.clone());
            })
            .child(
                text(note_type_label)
                    .font(t.ty_small)
                    .color(t.text_secondary),
            )
            .child(
                icon(&icons::CHEVRON_DOWN, 10.0)
                    .color(t.text_muted)
                    .a11y_hidden(),
            ),
    );

    if type_menu_open {
        let mut menu_col = col()
            .key("kb-prop-type-popover")
            .w(180.0)
            .padding(6.0)
            .gap(2.0);
        let tid_free = tab_id.clone();
        let is_free = tab.note_type.is_none();
        let mut free_opt = instant_interactive(
            row()
                .key("kb-prop-type-opt-free")
                .role("menuitem")
                .label("自由笔记（无强类型约束）")
                .cursor(cursor)
                .w_full()
                .h(28.0)
                .px(8.0)
                .center_y()
                .radius(6.0)
                .fill(if is_free {
                    t.selected
                } else {
                    Color::TRANSPARENT
                })
                .on_press(move |s: &mut DesktopState| {
                    s.kb_set_note_type(&tid_free, None);
                })
                .child(
                    text("自由笔记")
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .grow(1.0),
                )
                .children(is_free.then(|| {
                    icon(&icons::CHECK, 12.0)
                        .color(t.text_primary)
                        .a11y_hidden()
                })),
        );
        if !is_free {
            free_opt = free_opt.hover(t.hover);
        }
        menu_col = menu_col.child(free_opt);

        if let Some(cache) = state.kb.caches.get(&tab.kb_id) {
            for nt in &cache.note_types {
                let selected = tab.note_type.as_deref() == Some(nt.slug.as_str());
                let tid_nt = tab_id.clone();
                let slug = nt.slug.clone();
                let mut opt = instant_interactive(
                    row()
                        .key(format!("kb-prop-type-opt-{}", nt.slug))
                        .role("menuitem")
                        .label(format!("设为笔记类型 {}", nt.name))
                        .cursor(cursor)
                        .w_full()
                        .h(28.0)
                        .px(8.0)
                        .center_y()
                        .radius(6.0)
                        .fill(if selected {
                            t.selected
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_press(move |s: &mut DesktopState| {
                            s.kb_set_note_type(&tid_nt, Some(slug.clone()));
                        })
                        .child(
                            text(nt.name.clone())
                                .font(t.ty_caption)
                                .color(t.text_primary)
                                .truncate()
                                .grow(1.0),
                        )
                        .children(selected.then(|| {
                            icon(&icons::CHECK, 12.0)
                                .color(t.text_primary)
                                .a11y_hidden()
                        })),
                );
                if !selected {
                    opt = opt.hover(t.hover);
                }
                menu_col = menu_col.child(opt);
            }
        }
        layer.push(
            scrim::<DesktopState>("kb-prop-type-scrim", |s| {
                s.kb.type_menu_for = None;
            })
            .fill(Color::TRANSPARENT),
        );
        let surface = popover::raised(&t.kit, menu_col, 10.0).on_press(|_: &mut DesktopState| {});
        layer.push(popover::anchored(
            &t.kit,
            surface,
            &type_trigger_key,
            Placement::BottomEnd,
            4.0,
        ));
    }

    if !expanded {
        // Whisper-quiet borderless inline disclosure line BELOW the Inline Title.
        let trigger_text = if let Some(name) = collapsed_type {
            format!("{name} · {} 项属性", display_props.len())
        } else if display_props.is_empty() {
            "属性".to_owned()
        } else {
            format!("属性 · {}", display_props.len())
        };
        return Some(
            row()
                .key(format!("kb-prop-bar-p{pane_idx}"))
                .role("region")
                .label("YAML Frontmatter 属性折叠栏")
                .w_full()
                .mb(14.0)
                .center_y()
                .child(instant_interactive(
                    row()
                        .key(format!("kb-prop-toggle-p{pane_idx}"))
                        .role("button")
                        .label(if diag_count > 0 {
                            format!("展开笔记属性栏（{diag_count} 项校验提示）")
                        } else {
                            "展开笔记属性栏".to_owned()
                        })
                        .help(if diag_count > 0 {
                            "展开笔记属性（有校验提示）"
                        } else {
                            "展开笔记属性"
                        })
                        .cursor(cursor)
                        .h(24.0)
                        .pr(6.0)
                        .gap(5.0)
                        .radius(6.0)
                        .center_y()
                        .hover(t.hover)
                        .on_press(move |s: &mut DesktopState| {
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_toggle) {
                                tb.editor.frontmatter_expanded = true;
                            }
                        })
                        .child(
                            icon(&icons::CHEVRON_RIGHT, 10.5)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        )
                        .child(text(trigger_text).font(t.ty_small).color(t.text_muted))
                        .children((diag_count > 0).then(|| {
                            el().size(5.5, 5.5)
                                .radius(3.0)
                                .fill(t.warning)
                                .a11y_hidden()
                        })),
                )),
        );
    }

    let header = row()
        .key(format!("kb-prop-bar-head-p{pane_idx}"))
        .w_full()
        .h(30.0)
        .px(4.0)
        .gap(8.0)
        .center_y()
        .child(instant_interactive(
            row()
                .key(format!("kb-prop-toggle-p{pane_idx}"))
                .role("button")
                .label("折叠笔记属性栏")
                .cursor(cursor)
                .h(24.0)
                .px(4.0)
                .gap(5.0)
                .radius(6.0)
                .center_y()
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid_toggle) {
                        tb.editor.frontmatter_expanded = false;
                    }
                })
                .child(
                    icon(&icons::CHEVRON_DOWN, 10.5)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(format!("属性 · {}", display_props.len()))
                        .font(t.ty_small)
                        .color(t.text_secondary),
                )
                .children((diag_count > 0).then(|| {
                    el().size(5.5, 5.5)
                        .radius(3.0)
                        .fill(t.warning)
                        .a11y_hidden()
                })),
        ))
        .child(el().grow(1.0))
        .children((!reading).then_some(type_pill))
        .children((!reading).then(|| {
            instant_interactive(
                el().key(format!("kb-prop-add-btn-p{pane_idx}"))
                    .role("button")
                    .label("添加 YAML 属性")
                    .cursor(cursor)
                    .h(22.0)
                    .px(7.0)
                    .radius(6.0)
                    .center()
                    .hover(t.hover)
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.active_pane = pane_idx;
                        if let Some(tb) = s.kb.pane_active_tab_mut(pane_idx) {
                            tb.prop_draft.adding_open = !tb.prop_draft.adding_open;
                            tb.editor.frontmatter_expanded = true;
                        }
                    })
                    .child(text("+ 属性").font(t.ty_caption).color(t.text_secondary)),
            )
        }));

    let mut container = col()
        .key(format!("kb-prop-bar-p{pane_idx}"))
        .role("region")
        .label("YAML Frontmatter 强类型属性栏")
        .w_full()
        .mb(16.0)
        .child(header)
        .child(hairline(t.hairline).w_full().a11y_hidden());

    let mut body = col().w_full().py(6.0).gap(4.0);

    // Soft validation diagnostics with 1-click quick-fix controls
    for (idx, diag) in tab.diagnostics.iter().enumerate() {
        body = body.child(build_diagnostic_row(pane_idx, &tab_id, idx, diag, t));
    }

    // Existing property rows (click value to inline-edit and commit via `kb.note.update`)
    for (key, val, field) in display_props {
        let label = super::properties::label(key, field).to_owned();
        let is_editing = state.kb.active_pane == pane_idx
            && tab.prop_draft.editing_key.as_deref() == Some(key.as_str());
        let val_str = super::properties::display_value(val);
        let key_owned = key.clone();
        let val_for_edit = val_str.clone();
        let tid_commit = tab_id.clone();
        let key_commit = key.clone();

        let value_control = if reading {
            let value = field
                .filter(|f| f.kind == pigcode_protocol::kb::KbFieldKind::Select)
                .map_or_else(
                    || val_str.clone(),
                    |f| super::properties::option_label(f, val).to_owned(),
                );
            text(value)
                .font(t.ty_ui)
                .color(t.text_primary)
                .grow(1.)
                .shrink()
                .min_w(0.)
                .truncate()
        } else if let Some(f) = field.filter(|f| {
            f.kind == pigcode_protocol::kb::KbFieldKind::Select
                && !f.multiple
                && !f.options.is_empty()
        }) {
            super::properties::option_picker(pane_idx, tab, f, val, t, layer)
        } else if field.is_some_and(|f| f.kind == pigcode_protocol::kb::KbFieldKind::Boolean)
            || val.is_boolean()
        {
            let checked = val.as_bool().unwrap_or(false);
            let id = tab.id.clone();
            rune_kit::Switch::new(checked)
                .flat()
                .label(label.clone())
                .hide_label()
                .on_toggle(move |s: &mut DesktopState| {
                    s.kb_patch_note_property(&id, key_owned.clone(), Value::Bool(!checked))
                })
                .build(&t.kit)
        } else if is_editing {
            let tid_enter = tab_id.clone();
            let key_enter = key.clone();
            let tid_edit = tab_id.clone();
            row()
                .grow(1.0)
                .gap(6.0)
                .center_y()
                .child(
                    el().grow(1.0)
                        .h(26.0)
                        .px(8.0)
                        .radius(6.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&tab.prop_draft.editing_val, t.ty_caption)
                                .key(format!("kb-prop-edit-input-{key}"))
                                .label(format!("编辑属性 {label} 的值"))
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(edit_access(move |s: &mut DesktopState| {
                                    if let Some(tb) =
                                        s.kb.tabs.iter_mut().find(|t| t.id == tid_edit)
                                    {
                                        &mut tb.prop_draft.editing_val
                                    } else {
                                        &mut s.kb.fallback_edit
                                    }
                                }))
                                .on_input_key(
                                    move |s: &mut DesktopState, ev, _tx: &mut Tx| match ev.key {
                                        Key::Enter => {
                                            s.kb_submit_property(&tid_enter, Some(&key_enter));
                                            true
                                        }
                                        Key::Escape => {
                                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_enter) {
                                                tb.prop_draft.editing_key = None;
                                            }
                                            true
                                        }
                                        _ => false,
                                    },
                                ),
                        ),
                )
                .child(instant_interactive(
                    el().key(format!("kb-prop-save-btn-{key}"))
                        .role("button")
                        .label(format!("保存属性 {key}"))
                        .cursor(cursor)
                        .h(24.0)
                        .px(8.0)
                        .radius(12.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press(move |s: &mut DesktopState| {
                            s.kb_submit_property(&tid_commit, Some(&key_commit));
                        })
                        .child(text("确定").font(t.ty_small).color(t.primary_fg)),
                ))
        } else {
            instant_interactive(
                row()
                    .key(format!("kb-prop-val-p{pane_idx}-{key}"))
                    .role("button")
                    .label(format!("编辑属性 {label}：当前值 {val_str}"))
                    .cursor(cursor)
                    .grow(1.0)
                    .min_h(24.0)
                    .px(6.0)
                    .radius(5.0)
                    .center_y()
                    .hover(t.hover)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb.active_pane = pane_idx;
                        if let Some(tab) = s.kb.pane_active_tab_mut(pane_idx) {
                            tab.prop_draft.editing_key = Some(key_owned.clone());
                            tab.prop_draft
                                .editing_val
                                .replace_text(val_for_edit.clone());
                            tab.prop_draft.editing_val.anchor = 0;
                            tab.prop_draft.editing_val.focus = val_for_edit.len();
                            tx.focus_when_shown(format!("kb-prop-edit-input-{key_owned}"), false);
                        }
                    })
                    .child(
                        text(if val_str.is_empty() {
                            "未设置".to_owned()
                        } else {
                            val_str
                        })
                        .font(t.ty_caption)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                    ),
            )
        };

        body = body.child(
            row()
                .w_full()
                .px(10.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(label)
                        .w(104.0)
                        .min_w(104.0)
                        .font(t.ty_caption)
                        .color(t.text_muted)
                        .truncate(),
                )
                .child(value_control),
        );
    }

    // Inline "+ 添加属性" row
    if !reading && tab.prop_draft.adding_open && state.kb.active_pane == pane_idx {
        let tid_name = tab_id.clone();
        let tid_value = tab_id.clone();
        let tid_enter = tab_id.clone();
        let tid_add = tab_id;
        body = body.child(
            row()
                .key(format!("kb-prop-add-row-p{pane_idx}"))
                .w_full()
                .px(10.0)
                .pt(4.0)
                .gap(6.0)
                .center_y()
                .child(
                    el().w(104.0)
                        .h(26.0)
                        .px(7.0)
                        .radius(6.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&tab.prop_draft.adding_key, t.ty_caption)
                                .key("kb-prop-add-key-input")
                                .label("新属性名称")
                                .placeholder("键名 (如 status)", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(edit_access(move |s: &mut DesktopState| {
                                    if let Some(tb) =
                                        s.kb.tabs.iter_mut().find(|t| t.id == tid_name)
                                    {
                                        &mut tb.prop_draft.adding_key
                                    } else {
                                        &mut s.kb.fallback_edit
                                    }
                                })),
                        ),
                )
                .child(
                    el().grow(1.0)
                        .h(26.0)
                        .px(7.0)
                        .radius(6.0)
                        .border(0.5, t.control_border)
                        .center_y()
                        .child(
                            text_input(&tab.prop_draft.adding_val, t.ty_caption)
                                .key("kb-prop-add-val-input")
                                .label("新属性值")
                                .placeholder("值 (如 accepted)", t.text_muted)
                                .single_line()
                                .w_full()
                                .color(t.text_primary)
                                .caret(t.text_primary, t.selection_bg)
                                .on_edit(edit_access(move |s: &mut DesktopState| {
                                    if let Some(tb) =
                                        s.kb.tabs.iter_mut().find(|t| t.id == tid_value)
                                    {
                                        &mut tb.prop_draft.adding_val
                                    } else {
                                        &mut s.kb.fallback_edit
                                    }
                                }))
                                .on_input_key(move |s: &mut DesktopState, ev, _| {
                                    if ev.key == Key::Enter {
                                        s.kb_submit_property(&tid_enter, None);
                                        true
                                    } else {
                                        false
                                    }
                                }),
                        ),
                )
                .child(instant_interactive(
                    el().key("kb-prop-add-commit")
                        .role("button")
                        .label("确认添加属性")
                        .cursor(cursor)
                        .h(24.0)
                        .px(9.0)
                        .radius(12.0)
                        .center()
                        .fill(t.primary_bg)
                        .on_press(move |s: &mut DesktopState| {
                            s.kb_submit_property(&tid_add, None);
                        })
                        .child(text("添加").font(t.ty_small).color(t.primary_fg)),
                )),
        );
    }

    container = container
        .child(body)
        .child(hairline(t.hairline).w_full().a11y_hidden());
    Some(container)
}

fn build_diagnostic_row(
    pane_idx: usize,
    tab_id: &str,
    idx: usize,
    diag: &KbPropertyDiagnostic,
    t: &PigcodeTheme,
) -> El {
    let tid = tab_id.to_owned();
    let diag_clone = diag.clone();
    row()
        .key(format!("kb-diag-p{pane_idx}-{idx}"))
        .w_full()
        .px(10.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .radius(6.0)
        .fill(t.warning.alpha(if t.dark { 0.12 } else { 0.08 }))
        .child(
            icon(&icons::ALERT_CIRCLE, 13.0)
                .color(t.warning)
                .a11y_hidden(),
        )
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(diag.message.clone())
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .w_full()
                        .wrap(),
                )
                .children(
                    diag.suggested_fix
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|hint| {
                            text(format!("建议：{hint}"))
                                .font(t.ty_small)
                                .color(t.text_muted)
                                .w_full()
                                .wrap()
                        }),
                ),
        )
        .child(instant_interactive(
            el().key(format!("kb-diag-fix-p{pane_idx}-{idx}"))
                .role("button")
                .label(format!("快速修复字段 {}", diag.field_key))
                .cursor(t.interactive_cursor())
                .h(22.0)
                .px(8.0)
                .radius(11.0)
                .center()
                .border(0.5, t.control_border)
                .hover(t.hover)
                .on_press(move |s: &mut DesktopState| {
                    s.kb_quick_fix_diagnostic(&tid, diag_clone.clone());
                })
                .child(
                    text("快速修复")
                        .font(t.ty_small)
                        .color(t.text_primary)
                        .single_line(),
                ),
        ))
}
