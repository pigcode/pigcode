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
use rune::{Color, El, Key, Tx, col, edit_access, el, hairline, icon, row, text, text_input};
use rune_kit::{Placement, popover, scrim};
use serde_json::Value;

use super::chrome::{BAR_HEIGHT, toolbar_button};
use crate::kb_poc::style::KbTheme;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::data_view::build_data_view_center;
use crate::ui::kb::editor::build_live_editor_body;
use crate::ui::kb::graph_view::build_global_graph_center_view;
use crate::ui::kb::state::{
    KbInspectorTab, KbSplitMode, KbTabKind, KbTabState, filename_stem_from_rel_path,
    is_internal_kb_property,
};
use crate::ui::kb::{ICON_MORE_HORIZONTAL, ICON_SPLIT_H, ICON_SPLIT_V, ICON_TRASH};
use crate::ui::settings::{instant_interactive, pill_secondary_btn};
use crate::ui::theme::PigcodeTheme;

pub(super) fn build_kb_center_workspace(
    state: &DesktopState,
    t: &PigcodeTheme,
    kb_t: &KbTheme,
    layer: &mut Vec<El>,
    size: &super::WorkspaceLayout,
) -> El {
    let height = state.content_height;
    let mut pane =
        |index, width, height| build_editor_pane(state, index, t, kb_t, layer, (width, height));
    if size.split == KbSplitMode::Single {
        return pane(0, size.center, height);
    }
    if state.kb.split.zoomed {
        return pane(state.kb.active_pane, size.center, height);
    }
    let track = super::split::Track::new(state, size);
    let (first, second) = track.sizes(&state.kb.split);
    let divider = track.divider(state, t);
    let pair = if size.split == KbSplitMode::Horizontal {
        row()
            .key("kb-split-horizontal")
            .child(pane(0, first, height).grow(first))
            .child(divider)
            .child(pane(1, second, height).grow(second))
    } else {
        col()
            .key("kb-split-vertical")
            .child(pane(0, size.center, first).w_full().grow(first))
            .child(divider)
            .child(pane(1, size.center, second).w_full().grow(second))
    };
    pair.grow(1.)
        .shrink()
        .min_w(0.)
        .h_full()
        .min_h(0.)
        .child(track.grip(first))
}

fn build_editor_pane(
    state: &DesktopState,
    pane_idx: usize,
    t: &PigcodeTheme,
    kb_t: &KbTheme,
    layer: &mut Vec<El>,
    (pane_width, pane_height): (f32, f32),
) -> El {
    let tab_bar = build_pane_tab_bar(state, pane_idx, t, layer, pane_width);
    let active_tab = state.kb.pane_active_tab(pane_idx);

    let body = if let Some(tab) = active_tab {
        match &tab.kind {
            KbTabKind::Tasks => super::tasks::build(state, tab, pane_idx, pane_width, t),
            KbTabKind::LinkCheck => super::link_check::build(tab, pane_idx, pane_width, t),
            KbTabKind::GlobalGraph => {
                build_global_graph_center_view(state, pane_idx, pane_width, tab, t, layer)
            }
            KbTabKind::DataView { .. } => {
                build_data_view_center(state, pane_idx, pane_width, tab, t, layer)
            }
            KbTabKind::Note => {
                let conflict_banner = tab
                    .conflict
                    .as_ref()
                    .map(|_| super::conflict::banner(tab, pane_idx, pane_width, t));
                let prop_bar =
                    build_frontmatter_property_bar(state, pane_idx, pane_width, tab, t, layer);
                let has_props = prop_bar.is_some();
                let title_state = (
                    &tab.id,
                    &tab.rel_path,
                    &tab.inline_title_edit,
                    tab.editor.view_mode,
                    has_props,
                    kb_t.ty_inline_title,
                    t.text_primary,
                    t.text_muted,
                    t.selection_bg,
                );
                let inline_title =
                    rune::memo(format!("kb-title-field-p{pane_idx}"), title_state, || {
                        build_inline_title_header(pane_idx, tab, kb_t, t, has_props)
                    });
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
                pane_col = pane_col.children(super::images::status(tab, pane_idx, t));
                if tab.editor.find.open {
                    pane_col = pane_col.child(super::find::bar(
                        pane_idx,
                        tab,
                        (pane_width, pane_height),
                        state.kb.find_original(pane_idx).is_some(),
                        t,
                    ));
                }
                if let Some(banner) = conflict_banner {
                    pane_col = pane_col
                        .child(banner)
                        .child(hairline(t.hairline).w_full().a11y_hidden());
                }
                if tab.conflict.is_none()
                    && tab.save_in_flight_seq.is_none()
                    && (tab.source_missing
                        || (tab.dirty && tab.save_error.is_some() && tab.autosave.is_none()))
                {
                    pane_col = pane_col.child(save_failure(tab, pane_width, t));
                }
                pane_col.child(if tab.editor.find.open {
                    editor.min_h(40.)
                } else {
                    editor
                })
            }
        }
    } else {
        super::home::welcome(state, pane_idx, pane_width, t)
    };

    let pane = col()
        .key(format!("kb-center-pane-{pane_idx}"))
        .grow(1.0)
        .shrink()
        .min_w(280.0)
        .h_full()
        .min_h(0.0)
        .fill(t.content_bg)
        .child(tab_bar)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(body);
    if state.kb.split_mode == KbSplitMode::Single {
        return pane;
    }
    let pane = pane.clip_rounded(0.);
    // Stepping through a compact reference is a toolbar action. Editing
    // its query and opening the list explicitly opt into reader focus.
    let body_start = BAR_HEIGHT
        + if active_tab.is_some_and(|t| t.editor.find.summary(t)) {
            super::find::CONTROLS_HEIGHT + 1.
        } else {
            0.
        };
    let targeted = state
        .kb
        .split
        .tab_drag
        .as_ref()
        .is_some_and(|drag| drag.target == Some(pane_idx));
    pane.children(targeted.then(|| {
        el().key(format!("kb-tab-drop-{pane_idx}"))
            .pin(Some(2.), Some(2.), Some(2.), Some(2.))
            .fill(t.hover)
            .border(1.5, t.focus_border.alpha(0.7))
            .radius(8.)
            .a11y_hidden()
            .inert()
    }))
    .on_any_press(move |s: &mut DesktopState, _, p, _| {
        // This is a passive window-wide observer. Toolbar actions (especially
        // "close split") must keep the previously focused side.
        let pad = crate::ui::divider::PAD;
        if p.x >= pad
            && p.x < p.w - pad
            && p.y >= body_start
            && p.y < p.h - pad
            && !s.kb.has_open_overlay()
        {
            s.kb_focus_pane(pane_idx);
        }
    })
}

fn save_failure(tab: &KbTabState, width: f32, t: &PigcodeTheme) -> El {
    let id = tab.id.clone();
    let retry = id.clone();
    let copy = id.clone();
    let rescue = id.clone();
    let message = if tab.source_missing {
        "原文件已被移动或删除".to_owned()
    } else {
        format!(
            "未保存 · {}",
            tab.save_error.as_deref().unwrap_or("写入失败")
        )
    };
    let warning = row()
        .center_y()
        .gap(7.)
        .min_w(0.)
        .shrink()
        .child(
            icon(&icons::ALERT_CIRCLE, 14.)
                .color(t.danger)
                .a11y_hidden(),
        )
        .child(
            text(message.clone())
                .font(t.ty_caption)
                .color(t.text_primary)
                .help_when_truncated(message)
                .shrink()
                .min_w(0.)
                .truncate(),
        );
    let actions = row()
        .center_y()
        .gap(6.)
        .flex_wrap()
        .child(
            toolbar_button(
                format!("kb-copy-raw-{id}"),
                "复制笔记 Markdown",
                &icons::COPY,
                false,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                if let Some(tab) = s.kb.tab_by_id(&copy) {
                    tx.copy(tab.editor.current_raw_markdown());
                    s.show_toast("已复制笔记正文和已有属性");
                }
            }),
        )
        .children(tab.dirty.then(|| {
            pill_secondary_btn(
                format!("kb-retry-save-{id}"),
                "重试",
                None,
                false,
                t,
                move |s| s.kb_save_tab_now(&retry),
            )
        }))
        .child(pill_secondary_btn(
            format!("kb-recover-copy-{id}"),
            "另存副本",
            None,
            false,
            t,
            move |s| s.kb_save_copy(&rescue),
        ));
    let root = if width < 510. {
        col()
            .gap(6.)
            .child(warning.w_full())
            .child(actions.w_full())
    } else {
        row()
            .gap(10.)
            .center_y()
            .child(warning.grow(1.))
            .child(actions)
    };
    root.key(format!("kb-save-error-{id}"))
        .w_full()
        .px(13.)
        .py(6.)
        .role("alert")
        .label("原文件不可用或写入失败")
        .fill(t.danger.alpha(0.05))
}

// ============================================================================
// Pane toolbar
// ============================================================================

fn build_pane_tab_bar(
    state: &DesktopState,
    pane_idx: usize,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
    pane_width: f32,
) -> El {
    let active_tab = state.kb.pane_active_tab(pane_idx);
    let zoomed = state.kb.split.zoomed;
    let compact_nav = pane_width < 400.;
    let arrows = (!compact_nav)
        .then(|| super::navigation::controls(state, pane_idx, t))
        .flatten();
    // Keep the tab picker breakpoint stable when the history controls appear.
    let tabs_row = super::tab_strip::build(state, pane_idx, pane_width, t, layer);
    let mut actions = row().gap(2.0).center_y();

    // 1. Reading / Live-Preview 1-click toggle icon (only on Markdown note tabs)
    if let Some(tab) = active_tab
        && tab.kind == KbTabKind::Note
    {
        // Decide per pane: two side-by-side notes may have different save
        // status. Narrow tabs retain their dirty marker and the More menu.
        if pane_width >= 500. {
            let (status, color) = if tab.conflict.is_some() {
                ("有冲突", t.danger)
            } else if tab.source_missing {
                ("原文件不可用", t.danger)
            } else if tab.save_error.is_some() && tab.dirty {
                ("未保存", t.danger)
            } else if tab.renaming() {
                ("改名中…", t.text_secondary)
            } else if tab.save_in_flight_seq.is_some() {
                ("保存中…", t.text_secondary)
            } else if tab.has_property_draft() || tab.dirty {
                ("待保存", t.text_secondary)
            } else {
                ("已保存", t.text_muted)
            };
            actions = actions.child(
                text(status)
                    .key(format!("kb-save-status-{pane_idx}"))
                    .font(t.ty_small)
                    .color(color)
                    .mr(7.),
            );
        }
        // Search stays one click away at the minimum split width, too.
        actions = actions.child(
            toolbar_button(
                format!("kb-btn-find-p{pane_idx}"),
                "在笔记内查找",
                &icons::SEARCH,
                tab.editor.find.open,
                t,
            )
            .help(if cfg!(target_os = "macos") {
                "在笔记内查找 (⌘F)"
            } else {
                "在笔记内查找 (Ctrl+F)"
            })
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_open_find(pane_idx, tx);
            }),
        );
        let reading = tab.editor.view_mode == ViewMode::Reading;
        let tid = tab.id.clone();
        let (label, glyph) = if reading {
            ("返回实时预览编辑", &icons::PENCIL)
        } else {
            ("切换阅读模式", &icons::EYE)
        };
        actions = actions.child(
            toolbar_button(
                format!("kb-btn-mode-toggle-p{pane_idx}"),
                label,
                glyph,
                reading,
                t,
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                let mode = if reading {
                    ViewMode::LivePreview
                } else {
                    ViewMode::Reading
                };
                s.kb_editor_set_view_mode(pane_idx, &tid, mode, tx);
            }),
        );
    }

    // 2. Split pane toggle & 3. Right inspector toggle (on primary pane 0)
    if pane_idx == 0 || zoomed {
        let is_split = state.kb.split_mode != KbSplitMode::Single;
        let stacked = super::layout(state, state.content_width).split == KbSplitMode::Vertical;
        let split_button = if zoomed {
            pane_icon_btn(
                "kb-btn-restore-split",
                "恢复分屏",
                &icons::MINIMIZE_2,
                true,
                t,
                |s| s.kb_zoom_pane(s.kb.active_pane),
            )
        } else {
            pane_icon_btn(
                "kb-btn-split-toggle",
                if is_split {
                    "关闭分屏"
                } else {
                    "左右分屏"
                },
                if stacked {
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
            )
        };
        actions = actions.child(split_button).child(pane_icon_btn(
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

    let more_open = state.kb.pane_more_menu_open == Some(pane_idx);
    let confirming = active_tab
        .and_then(|tab| tab.data_view.as_ref())
        .is_some_and(|dv| dv.confirming_deletion);
    let more_trigger_key = format!("kb-btn-more-p{pane_idx}");
    let more_label = match active_tab.map(|tab| &tab.kind) {
        Some(KbTabKind::Note) => "更多笔记操作",
        Some(KbTabKind::DataView { .. }) => "更多视图操作",
        Some(KbTabKind::GlobalGraph) => "更多图谱操作",
        Some(KbTabKind::LinkCheck) => "更多链接检查操作",
        Some(KbTabKind::Tasks) => "更多待办操作",
        None => "更多分屏操作",
    };
    actions = actions.child(
        toolbar_button(
            more_trigger_key.clone(),
            more_label,
            &ICON_MORE_HORIZONTAL,
            more_open || confirming,
            t,
        )
        .on_press_tx(move |s: &mut DesktopState, tx| {
            tx.instant();
            s.kb.kb_switcher_open = false;
            s.kb.left_more_menu_open = false;
            s.kb.tree_context_menu = None;
            s.kb.pane_more_menu_open = (!more_open).then_some(pane_idx);
        }),
    );
    if pane_idx == 1 && !zoomed {
        actions = actions.child(
            toolbar_button(
                "kb-btn-close-split-pane",
                "关闭分屏窗格",
                &icons::CLOSE,
                false,
                t,
            )
            .on_press_tx(|s: &mut DesktopState, tx| {
                tx.instant();
                s.kb.pane_more_menu_open = None;
                s.kb_set_split_mode(KbSplitMode::Single);
            }),
        );
    }

    if more_open {
        mount_pane_more_popover(
            state,
            pane_idx,
            &more_trigger_key,
            active_tab,
            compact_nav,
            t,
            layer,
        );
    }

    row()
        .key(format!("kb-pane-tabbar-{pane_idx}"))
        .w_full()
        .h(BAR_HEIGHT)
        .px(8.)
        .gap(8.)
        .center_y()
        .children(arrows)
        .child(tabs_row)
        .child(actions)
        .children(
            (state.kb.split_mode != KbSplitMode::Single
                && !zoomed
                && state.kb.active_pane == pane_idx)
                .then(|| {
                    el().key(format!("kb-pane-indicator-{pane_idx}"))
                        .absolute(3., 17.5)
                        .size(5., 5.)
                        .radius(2.5)
                        .fill(t.focus_border)
                        .a11y_hidden()
                        .inert()
                }),
        )
}

fn pane_icon_btn(
    key: &'static str,
    label: &'static str,
    glyph: &'static rune::Icon,
    active: bool,
    t: &PigcodeTheme,
    on_press: fn(&mut DesktopState),
) -> El {
    // Reflow the document once. A cross-fade overlays two sets of text.
    toolbar_button(key, label, glyph, active, t).on_press_tx(move |s: &mut DesktopState, tx| {
        tx.instant();
        on_press(s);
    })
}

fn mount_pane_more_popover(
    state: &DesktopState,
    pane_idx: usize,
    trigger_key: &str,
    active_tab: Option<&KbTabState>,
    compact_nav: bool,
    t: &PigcodeTheme,
    layer: &mut Vec<El>,
) {
    use super::chrome::menu_item;
    let item = |key: &str, label, glyph| {
        menu_item(format!("kb-menu-{key}-p{pane_idx}"), label, glyph, false, t)
    };
    let shortcut = |mac, other| {
        text(if cfg!(target_os = "macos") {
            mac
        } else {
            other
        })
        .font(t.ty_small)
        .color(t.text_muted)
    };
    let divider = || {
        el().py(3.)
            .child(hairline(t.hairline).w_full().a11y_hidden())
    };
    let mut menu_col = col()
        .key(format!("kb-pane-more-popover-p{pane_idx}"))
        .role("menu")
        .label("更多操作")
        .w(222.)
        .padding(6.)
        // Keep 30px targets and fit the last action in small split windows.
        .gap(if state.window_size[1] < 680. { 1. } else { 2. });
    if state.kb.session.can_reopen() {
        menu_col = menu_col.child(
            item("reopen", "重开关闭的标签页", &icons::CLOCK)
                .child(shortcut("⌘⇧T", "Ctrl+Shift+T"))
                .on_press_tx(|s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_reopen_closed();
                }),
        );
    }
    if compact_nav {
        for (forward, key, label, glyph, mac, other) in [
            (false, "back", "后退", &icons::CHEVRON_LEFT, "⌘[", "Ctrl+["),
            (
                true,
                "forward",
                "前进",
                &icons::CHEVRON_RIGHT,
                "⌘]",
                "Ctrl+]",
            ),
        ] {
            if state.kb.can_navigate(pane_idx, forward) {
                menu_col = menu_col.child(
                    item(key, label, glyph)
                        .child(shortcut(mac, other))
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            s.kb_navigate_history(pane_idx, forward, tx)
                        }),
                );
            }
        }
    }
    let note = active_tab.filter(|tab| tab.kind == KbTabKind::Note);
    if let Some(tab) = note {
        let is_source = tab.editor.view_mode == ViewMode::Source;
        let bookmarked = state
            .kb
            .caches
            .get(&tab.kb_id)
            .is_some_and(|cache| cache.bookmarks.iter().any(|b| b.target == tab.rel_path));
        let (kb, path, title) = (tab.kb_id.clone(), tab.rel_path.clone(), tab.title.clone());
        let rename = tab.id.clone();
        let save = tab.id.clone();
        let source = tab.id.clone();
        let send = tab.id.clone();
        let origin = tab
            .properties
            .get("source")
            .and_then(|v| serde_json::from_value::<pigcode_kb::NoteSource>(v.clone()).ok());
        let owner = tab.host_id.clone();
        let review = (tab.kb_id.clone(), tab.note_key.clone());
        menu_col = menu_col
            .child(item("rename", "重命名", &icons::PENCIL).on_press_tx(
                move |s: &mut DesktopState, tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb.active_pane = pane_idx;
                    if let Some(tb) = s.kb.tab_by_id_mut(&rename) {
                        if tb.editor.view_mode == ViewMode::Reading {
                            tb.editor.view_mode = ViewMode::LivePreview;
                        }
                        let len = tb.inline_title_edit.text.len();
                        tb.inline_title_edit.anchor = 0;
                        tb.inline_title_edit.focus = len;
                        tb.inline_title_edit.focused = true;
                    }
                    tx.focus(format!("kb-inline-title-p{pane_idx}"), false);
                },
            ))
            .children((tab.editor.view_mode != ViewMode::Reading).then(|| {
                item("image", "插入图片…", &icons::FILE_IMAGE)
                    .on_press_tx(move |s: &mut DesktopState, tx| s.kb_pick_images(pane_idx, tx))
            }))
            .child(item("add-prop", "添加属性", &icons::PLUS).on_press_tx(
                move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_start_add_property(pane_idx);
                    tx.focus_when_shown("kb-prop-add-key-input", false);
                },
            ))
            .child(
                item(
                    "bookmark",
                    if bookmarked {
                        "取消书签"
                    } else {
                        "添加书签"
                    },
                    if bookmarked {
                        &icons::BOOKMARK_FILLED
                    } else {
                        &icons::BOOKMARK
                    },
                )
                .on_press(move |s: &mut DesktopState| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_toggle_bookmark(kb.clone(), path.clone(), title.clone());
                }),
            )
            .child(
                menu_item(
                    "kb-menu-send-to-thread",
                    "发送到会话",
                    &icons::ARROW_UP,
                    false,
                    t,
                )
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb_send_tab_to_thread(&send, tx);
                }),
            )
            .child(
                item("review", "知识复核与关联文件", &icons::LIST_CHECKS).on_press(
                    move |s: &mut DesktopState| {
                        s.kb.pane_more_menu_open = None;
                        s.kb.active_pane = pane_idx;
                        s.kb_review_start(review.0.clone(), None, Some(review.1.clone()));
                    },
                ),
            )
            .children(origin.and_then(|origin| {
                let tid = pigcode_protocol::ThreadId(origin.thread_id?);
                Some(item("origin", "查看来源会话", &icons::LINK).on_press_tx(
                    move |s: &mut DesktopState, tx| {
                        s.kb.pane_more_menu_open = None;
                        if origin.host_id.as_ref() == Some(&owner.0)
                            && s.store.thread(&tid).is_some_and(|t| {
                                t.host_id == owner
                                    && origin.project_id.as_ref() == Some(&t.project_id.0)
                            })
                        {
                            s.open_thread_tx(&tid.0, tx);
                        } else {
                            s.show_toast("来源会话已不可用，请在原主机和项目中核对。");
                        }
                    },
                ))
            }))
            .child(divider())
            .child(
                item("source", "源码模式", &icons::CODE)
                    .checked(is_source)
                    .children(
                        is_source
                            .then(|| icon(&icons::CHECK, 12.).color(t.text_primary).a11y_hidden()),
                    )
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb.pane_more_menu_open = None;
                        let next = if is_source {
                            ViewMode::LivePreview
                        } else {
                            ViewMode::Source
                        };
                        s.kb_editor_set_view_mode(pane_idx, &source, next, tx);
                    }),
            )
            .child(
                item("find", "在笔记中查找", &icons::SEARCH)
                    .child(shortcut("⌘F", "Ctrl+F"))
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb.pane_more_menu_open = None;
                        s.kb_open_find(pane_idx, tx);
                    }),
            )
            .child(
                item("jump-line", "跳到行", &super::ICON_OUTLINE)
                    .child(shortcut("⌘L", "Ctrl+L"))
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb.pane_more_menu_open = None;
                        s.kb_open_line(pane_idx, tx);
                    }),
            )
            .child(
                item("save", "立即保存", &icons::CHECK)
                    .child(shortcut("⌘S", "Ctrl+S"))
                    .on_press(move |s: &mut DesktopState| {
                        s.kb.pane_more_menu_open = None;
                        s.kb_save_tab_now(&save);
                    }),
            )
            .child(item("history", "版本历史", &icons::CLOCK).on_press_tx(
                move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb.pane_more_menu_open = None;
                    s.kb.active_pane = pane_idx;
                    s.kb.inspector.open = true;
                    s.kb.inspector.tab = KbInspectorTab::History;
                    s.kb_refresh_inspector_for_focused();
                },
            ))
            .child(divider());
    }
    if let Some(tab) = active_tab {
        if let KbTabKind::DataView { .. } = &tab.kind {
            let refresh = tab.id.clone();
            menu_col = menu_col
                .child(item("refresh-view", "刷新视图", &icons::REFRESH).on_press(
                    move |s: &mut DesktopState| {
                        s.kb.pane_more_menu_open = None;
                        s.kb_data_view_requery(&refresh);
                    },
                ))
                .child(divider());
        }
        let pin = tab.id.clone();
        let label = if tab.pinned {
            "取消钉选标签页"
        } else {
            "钉选标签页"
        };
        menu_col = menu_col.child(item("pin", label, &icons::PIN).on_press_tx(
            move |s: &mut DesktopState, tx| {
                tx.instant();
                s.kb.pane_more_menu_open = None;
                s.kb_toggle_pin_tab(pane_idx, &pin);
                super::tab_strip::reveal(s, pane_idx, tx);
            },
        ));
    }
    if state.kb.split_mode != KbSplitMode::Single {
        let zoomed = state.kb.split.zoomed;
        menu_col = menu_col.child(
            item(
                "zoom",
                if zoomed {
                    "恢复分屏"
                } else {
                    "放大此窗格"
                },
                if zoomed {
                    &icons::MINIMIZE_2
                } else {
                    &icons::MAXIMIZE_2
                },
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                s.kb_zoom_pane(pane_idx);
            }),
        );
    }
    if state.kb.split_mode != KbSplitMode::Single && !state.kb.split.zoomed {
        if let Some(tab) = active_tab {
            let stacked = super::layout(state, state.content_width).split == KbSplitMode::Vertical;
            let merge = state.kb.panes[pane_idx].tab_ids.len() == 1;
            let (label, glyph) = match (stacked, pane_idx) {
                (true, 0) => (
                    if merge {
                        "合并到下方窗格"
                    } else {
                        "移到下方窗格"
                    },
                    &icons::CHEVRON_DOWN,
                ),
                (true, _) => (
                    if merge {
                        "合并到上方窗格"
                    } else {
                        "移到上方窗格"
                    },
                    &icons::CHEVRON_UP,
                ),
                (false, 0) => (
                    if merge {
                        "合并到右侧窗格"
                    } else {
                        "移到右侧窗格"
                    },
                    &icons::CHEVRON_RIGHT,
                ),
                (false, _) => (
                    if merge {
                        "合并到左侧窗格"
                    } else {
                        "移到左侧窗格"
                    },
                    &icons::CHEVRON_LEFT,
                ),
            };
            let id = tab.id.clone();
            menu_col = menu_col.child(item("move", label, glyph).on_press_tx(
                move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb_move_tab(pane_idx, &id);
                },
            ));
        }
        menu_col = menu_col.child(item("swap", "交换窗格", &icons::REPEAT).on_press_tx(
            |s: &mut DesktopState, tx| {
                tx.instant();
                s.kb_swap_panes();
            },
        ));
    }
    let vertical = state.kb.split_mode == KbSplitMode::Vertical;
    let narrow = super::layout(state, state.content_width).center < super::SIDE_BY_SIDE_MIN;
    let orientation_label = match (state.kb.split_mode, narrow) {
        (KbSplitMode::Single, _) => "上下分屏",
        (KbSplitMode::Vertical, true) => "宽屏时左右分屏",
        (KbSplitMode::Vertical, false) => "改为左右分屏",
        (KbSplitMode::Horizontal, true) => "固定上下分屏",
        (KbSplitMode::Horizontal, false) => "改为上下分屏",
    };
    menu_col = menu_col
        .child(
            item(
                "vsplit",
                orientation_label,
                if vertical {
                    &ICON_SPLIT_H
                } else {
                    &ICON_SPLIT_V
                },
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                tx.instant();
                s.kb.pane_more_menu_open = None;
                s.kb_set_split_mode(if vertical {
                    KbSplitMode::Horizontal
                } else {
                    KbSplitMode::Vertical
                });
            }),
        )
        .child(
            item("quick-switch", "快速切换", &icons::SEARCH)
                .child(shortcut("⌘O", "Ctrl+O"))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb.pane_more_menu_open = None;
                    s.kb.active_pane = pane_idx;
                    s.kb_open_quick_switcher(tx);
                }),
        );
    if let Some(tab) = note {
        let (kb, path) = (tab.kb_id.clone(), tab.rel_path.clone());
        menu_col = menu_col.child(divider()).child(
            menu_item(
                format!("kb-menu-delete-p{pane_idx}"),
                "移入回收站",
                &ICON_TRASH,
                true,
                t,
            )
            .on_press(move |s: &mut DesktopState| {
                s.kb.pane_more_menu_open = None;
                s.kb_delete_note(kb.clone(), path.clone());
            }),
        );
    } else if let Some(tab) = active_tab
        && matches!(tab.kind, KbTabKind::DataView { slug: Some(_) })
        && tab.data_view.is_some()
    {
        let id = tab.id.clone();
        menu_col = menu_col.child(divider()).child(
            menu_item("kb-dv-delete-view-btn", "删除此视图…", &ICON_TRASH, true, t).on_press_tx(
                move |s: &mut DesktopState, tx| {
                    tx.instant();
                    s.kb.pane_more_menu_open = None;
                    if let Some(dv) =
                        s.kb.tab_by_id_mut(&id)
                            .and_then(|tab| tab.data_view.as_mut())
                    {
                        dv.dismiss_menus();
                        dv.confirming_deletion = true;
                    }
                },
            ),
        );
    }

    layer.push(
        scrim::<DesktopState>("kb-pane-more-scrim", |s| {
            s.kb.pane_more_menu_open = None;
        })
        .fill(Color::TRANSPARENT),
    );
    // When the button is halfway down the window, neither above nor
    // below it can contain all note actions. Open beside the trigger.
    let stacked = pane_idx == 1
        && !state.kb.split.zoomed
        && super::layout(state, state.content_width).split == KbSplitMode::Vertical;
    let surface = super::chrome::menu(
        menu_col.scroll(rune::ScrollSpec {
            stick_bottom: false,
        }),
        t,
    );
    layer.push(popover::anchored(
        &t.kit,
        surface,
        trigger_key,
        if stacked {
            Placement::Left
        } else {
            Placement::BottomEnd
        },
        4.0,
    ));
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
    let bottom_gap = if has_prop_bar { 5.0 } else { 18.0 };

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
            s.kb_record_input();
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
    pane_width: f32,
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
    if !expanded {
        // Show only explicitly authored metadata, never body tags. The
        // disclosure remains the one entry point for editing all properties.
        let tags = display_props
            .iter()
            .find(|(key, _, _)| key.as_str() == "tags")
            .and_then(|(_, value, _)| value.as_array());
        let visible_tags = if pane_width >= 570. {
            2
        } else if pane_width >= 420. {
            1
        } else {
            0
        };
        let mut listed_tags = std::collections::HashSet::new();
        let previews = tags
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|tag| tag.trim().trim_start_matches('#').trim_start())
            .filter(|tag| !tag.is_empty() && listed_tags.insert(*tag))
            .take(visible_tags)
            .map(|tag| {
                let kb_id = tab.kb_id.clone();
                let label = format!("#{tag}");
                let tag = tag.to_owned();
                super::chrome::control(
                    el().key(format!("kb-prop-tag-p{pane_idx}-{tag}"))
                        .role("button")
                        .label(format!("搜索标签 {label}"))
                        .h(23.)
                        .px(6.)
                        .max_w(148.)
                        .min_w(0.)
                        .shrink()
                        .center()
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            s.kb.active_pane = pane_idx;
                            s.kb_follow_note_link(
                                &kb_id,
                                &tag,
                                pane_idx,
                                pigcode_kb::LinkKind::Tag,
                                super::links::Action::Preview,
                            );
                        })
                        .child(
                            text(label.clone())
                                .help_when_truncated(label)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .shrink()
                                .min_w(0.),
                        ),
                    false,
                    t,
                )
            });
        let trigger_text = if let Some(name) = collapsed_type {
            format!("{name} · {} 项属性", display_props.len())
        } else if display_props.is_empty()
            || (display_props.len() == 1 && visible_tags > 0 && tags.is_some_and(|v| !v.is_empty()))
        {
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
                .mb(10.)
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
                        .h(24.)
                        .shrink()
                        .min_w(0.)
                        .pr(7.)
                        .gap(5.)
                        .radius(6.0)
                        .center_y()
                        .hover(t.hover)
                        .on_press_tx(move |s: &mut DesktopState, tx| {
                            tx.instant();
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_toggle) {
                                tb.editor.frontmatter_expanded = true;
                            }
                        })
                        .child(
                            icon(&icons::CHEVRON_RIGHT, 10.5)
                                .color(t.text_muted)
                                .a11y_hidden(),
                        )
                        .child(
                            text(trigger_text)
                                .font(t.ty_caption)
                                .color(t.text_secondary)
                                .truncate()
                                .shrink()
                                .min_w(0.),
                        )
                        .children((diag_count > 0).then(|| {
                            el().size(5.5, 5.5)
                                .radius(3.0)
                                .fill(t.warning)
                                .a11y_hidden()
                        })),
                ))
                .children(previews),
        );
    }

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
        let surface = super::chrome::menu(menu_col, t);
        layer.push(popover::anchored(
            &t.kit,
            surface,
            &type_trigger_key,
            Placement::BottomEnd,
            4.0,
        ));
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
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    tx.instant();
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
                        .font(t.ty_caption)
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
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb.active_pane = pane_idx;
                        let Some(tab) = s.kb.pane_active_tab(pane_idx) else {
                            return;
                        };
                        let (id, was_open) = (tab.id.clone(), tab.prop_draft.adding_open);
                        if !s.kb_finish_property_inputs(&id) {
                            return;
                        }
                        if let Some(tb) = s.kb.tab_by_id_mut(&id) {
                            tb.prop_draft.adding_open = !was_open;
                            if tb.prop_draft.adding_open {
                                tx.focus_when_shown("kb-prop-add-key-input", false);
                            }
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
                .key(format!("kb-property-edit-p{pane_idx}-{key}"))
                .focus_return("kb-workspace-root")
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
                        let Some(id) = s.kb.pane_active_tab(pane_idx).map(|t| t.id.clone()) else {
                            return;
                        };
                        if !s.kb_finish_property_inputs(&id) {
                            return;
                        }
                        if let Some(tab) = s.kb.tab_by_id_mut(&id) {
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
                .focus_return("kb-workspace-root")
                .on_key_preview(move |s: &mut DesktopState, ev, tx| {
                    let Some(tab) = s.kb.pane_active_tab_mut(pane_idx) else {
                        return false;
                    };
                    let draft = &mut tab.prop_draft;
                    if !draft.adding_open
                        || draft.adding_key.preedit().is_some()
                        || draft.adding_val.preedit().is_some()
                    {
                        return false;
                    }
                    match ev.key {
                        Key::Escape => {
                            draft.adding_open = false;
                            draft.adding_key = Default::default();
                            draft.adding_val = Default::default();
                            tx.focus("kb-workspace-root", false);
                            true
                        }
                        Key::Enter if tx.focused() == Some("kb-prop-add-key-input") => {
                            tx.focus("kb-prop-add-val-input", false);
                            true
                        }
                        _ => false,
                    }
                })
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
