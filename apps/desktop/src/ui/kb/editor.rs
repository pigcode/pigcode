//! Live multi-pane Strategy D-1 Rune native Live Preview editor for Knowledge Base notes.
//!
//! Directly reuses Gate 0 primitives (`kb_poc::projection::to_rune_decorations`,
//! `kb_poc::style::KbTheme`, `kb_poc::display_map::DisplayMapper`, `kb_poc::chrome::*`) and wires
//! every interaction to live `DesktopState` + `pigcode-host` `kb.*` RPCs:
//! - Multi-pane isolated Rune keys (`kb-p{pane}-...`) for simultaneous side-by-side editing
//! - Live `[[` completion backed by KB note index + live `kb.search`
//! - `/` slash templates combining built-in block templates + live `kb.template.list`
//! - Clickable task checkboxes, collapsible Callouts, inline GFM table editing
//! - Real image asset loading via `kb.asset.readChunk` (local memory cache + `rune::Image`)
//! - Live note embed transclusion previews + `on_link_hover` preview cards
//! - Click navigation (opening existing notes OR creating ghost notes on click!)
//! - Every user edit marks the owning tab dirty (`dirty_since = Some(Instant::now())`) for 500ms autosave.

mod burst;
pub(super) use burst::TextFrame;

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

use pigcode_kb::{
    BlockId, BlockKind, BlockNode, ColumnAlign, CompletionKind, CompletionTrigger, DocPos,
    DocSelection, EmbedKind, GfmTable, ViewMode, clamp_to_char_boundary,
};
use pigcode_protocol::kb::KbId;
use rune::{
    Anim, Cursor, Drag, El, GrowthSpec, Key, KeyEvent, Phase, PointerEvent, ScrollSpec, TextEdit,
    TextHighlight, Transition, Tx, col, edit_access, el, hairline, icon, row, text, text_input,
};

use crate::kb_poc::catalog::{KbPopupItem, SLASH_TEMPLATES};
use crate::kb_poc::chrome::{
    CompletionPopupProps, POPUP_CHROME_H, POPUP_ROW_GAP, POPUP_ROW_H, build_completion_popup,
    build_math_preview_card, build_mermaid_preview_card, completion_popup_height,
};
use crate::kb_poc::projection::to_rune_decorations;
use crate::kb_poc::style::KbTheme;
use crate::state::DesktopState;
use crate::ui::icons;
use crate::ui::kb::state::{KbActiveTableCell, KbNoteEditorState, KbTabState};
use crate::ui::theme::PigcodeTheme;

// ============================================================================
// Scoped Rune Element Keys (zero collision across split panes & tabs)
// ============================================================================

#[must_use]
pub fn active_input_key(pane: usize, tab_id: &str, bid: BlockId) -> String {
    format!("kb-p{pane}-{tab_id}-input-{}", bid.0)
}

#[must_use]
pub fn block_row_key(pane: usize, tab_id: &str, bid: BlockId) -> String {
    format!("kb-p{pane}-{tab_id}-row-{}", bid.0)
}

#[must_use]
pub fn block_text_key(pane: usize, tab_id: &str, bid: BlockId) -> String {
    format!("kb-p{pane}-{tab_id}-text-{}", bid.0)
}

#[must_use]
pub fn table_cell_key(
    pane: usize,
    tab_id: &str,
    bid: BlockId,
    row_idx: Option<usize>,
    col_idx: usize,
) -> String {
    let r = row_idx.map_or_else(|| "h".to_owned(), |i| i.to_string());
    format!("kb-p{pane}-{tab_id}-cell-{}-{r}-{col_idx}", bid.0)
}

// ============================================================================
// Live Completion Candidates (`[[` from live KB + `/` built-in & KB templates)
// ============================================================================

/// Detects active `[[` or `/` completion trigger on `ed` (strictly suppressed during IME Preedit).
#[must_use]
pub fn active_completion_trigger(ed: &KbNoteEditorState) -> Option<(BlockId, CompletionTrigger)> {
    if !ed.popup_armed || ed.view_mode == ViewMode::Reading || ed.active_edit.preedit().is_some() {
        return None;
    }
    let bid = ed.active_block?;
    if ed.active_edit.anchor != ed.active_edit.focus {
        return None;
    }
    let pos = DocPos::new(bid, ed.active_edit.focus);
    let trigger = ed.doc.completion_trigger_at(pos)?;
    if ed.popup_dismissed_at == Some((bid, trigger.replace_range.start)) {
        return None;
    }
    Some((bid, trigger))
}

/// Computes live completion popup items for `tab_id` backed by real KB notes & templates.
#[must_use]
pub fn completion_candidates_for_tab(state: &DesktopState, tab_id: &str) -> Vec<KbPopupItem> {
    let Some(tab) = state.kb.tab_by_id(tab_id) else {
        return Vec::new();
    };
    let Some((_, trigger)) = active_completion_trigger(&tab.editor) else {
        return Vec::new();
    };
    let q = trigger.query.trim().to_lowercase();
    match trigger.kind {
        CompletionKind::Wikilink => {
            let mut out: Vec<KbPopupItem> = Vec::new();
            let mut seen_paths: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            // 1. Live `kb.search` hits first (ranked by Host FTS5 + graph proximity).
            for hit in &tab.editor.live_wiki_hits {
                if hit.kb_id != tab.kb_id {
                    continue;
                }
                if seen_paths.insert(hit.note.rel_path.clone()) {
                    let target = strip_md_ext(&hit.note.rel_path);
                    out.push(KbPopupItem {
                        id: format!("wiki:{}", hit.note.rel_path),
                        title: hit.note.title.clone(),
                        subtitle: hit.note.rel_path.clone(),
                        badge: "笔记",
                        insert_text: format!("[[{target}|{}]]", hit.note.title),
                        is_wikilink: true,
                    });
                }
            }

            // 2. Supplement from cached KB note summaries so `[[` responds in < 1ms before RPC arrives.
            if let Some(cache) = state.kb.caches.get(&tab.kb_id) {
                for note in &cache.note_summaries {
                    if seen_paths.contains(&note.rel_path) {
                        continue;
                    }
                    let matches = q.is_empty()
                        || note.title.to_lowercase().contains(&q)
                        || note.rel_path.to_lowercase().contains(&q)
                        || note.aliases.iter().any(|a| a.to_lowercase().contains(&q))
                        || note.tags.iter().any(|t| t.to_lowercase().contains(&q));
                    if matches && seen_paths.insert(note.rel_path.clone()) {
                        let target = strip_md_ext(&note.rel_path);
                        out.push(KbPopupItem {
                            id: format!("wiki:{}", note.rel_path),
                            title: note.title.clone(),
                            subtitle: note.rel_path.clone(),
                            badge: "笔记",
                            insert_text: format!("[[{target}|{}]]", note.title),
                            is_wikilink: true,
                        });
                    }
                }
            }

            // 3. Offer creating a new/ghost wikilink when user typed a non-empty name not matching exact path.
            if !q.is_empty()
                && !out
                    .iter()
                    .any(|it| it.title.eq_ignore_ascii_case(trigger.query.trim()))
            {
                let raw = trigger.query.trim();
                out.push(KbPopupItem {
                    id: format!("wiki-new:{raw}"),
                    title: format!("链接到「{raw}」（新建双链）"),
                    subtitle: format!("[[{raw}]] · 点击跳转时可自动创建笔记"),
                    badge: "幽灵链",
                    insert_text: format!("[[{raw}]]"),
                    is_wikilink: true,
                });
            }

            out.truncate(12);
            out
        }
        CompletionKind::Slash => {
            let mut out: Vec<KbPopupItem> = Vec::new();
            // 1. Live KB templates from `.pigcode-kb/templates/` (`kb.template.list`).
            if let Some(cache) = state.kb.caches.get(&tab.kb_id) {
                let query = q.strip_prefix("tpl:").unwrap_or(&q);
                for tpl in &cache.templates {
                    if query.is_empty()
                        || tpl.slug.to_lowercase().contains(query)
                        || tpl.name.to_lowercase().contains(query)
                    {
                        out.push(KbPopupItem {
                            id: format!("kb-tpl:{}", tpl.slug),
                            title: format!("/tpl:{} · {}", tpl.slug, tpl.name),
                            subtitle: format!("知识库模板 · {}", tpl.rel_path),
                            badge: "库模板",
                            insert_text: String::new(),
                            is_wikilink: false,
                        });
                    }
                }
            }
            // 2. Built-in Markdown block templates.
            for cmd in SLASH_TEMPLATES {
                if q.is_empty()
                    || cmd.command.trim_start_matches('/').contains(&q)
                    || cmd.title.to_lowercase().contains(&q)
                    || cmd.description.to_lowercase().contains(&q)
                {
                    out.push(KbPopupItem {
                        id: format!("slash:{}", cmd.command),
                        title: format!("{} · {}", cmd.command, cmd.title),
                        subtitle: cmd.description.to_owned(),
                        badge: "块模板",
                        insert_text: cmd.insert_markdown.to_owned(),
                        is_wikilink: false,
                    });
                }
            }
            out
        }
    }
}

#[must_use]
pub fn strip_md_ext(rel_path: &str) -> &str {
    rel_path.strip_suffix(".md").unwrap_or(rel_path)
}

// ============================================================================
// Live Editor View Builder (called per split pane in center_pane.rs)
// ============================================================================

/// Builds the full Strategy D-1 virtualized Live Preview document canvas for `pane_idx` & `tab_id`.
pub fn build_live_editor_body(
    state: &DesktopState,
    (pane_idx, pane_width): (usize, f32),
    tab: &KbTabState,
    t: &KbTheme,
    pt: &PigcodeTheme,
    header_extra: Option<El>,
    layer: &mut Vec<El>,
) -> El {
    let tab_id = tab.id.clone();
    let ed = &tab.editor;
    let block_count = ed.doc.block_count();
    let scroll_y_cell = ed.scroll_y_cell.clone();

    let mut page = col()
        .key(format!("kb-p{pane_idx}-{tab_id}-page"))
        .w_full()
        .max_w(if state.appearance.full_width_page {
            1440.0
        } else {
            700.0
        })
        .px(if pane_width < 480. { 20. } else { 36. })
        .pt(
            if pane_width < 480.
                || (state.kb.split_mode == super::state::KbSplitMode::Horizontal
                    && !state.kb.split.zoomed)
            {
                24.
            } else {
                36.
            },
        )
        .pb(96.0);

    if let Some(extra) = header_extra {
        page = page.child(extra);
    }

    let list_version = ed.structure_version;
    // A paragraph's height, inline marks and handlers still depend on
    // the entire style, but that part of the key is shared by all rows.
    let mut row_style = DefaultHasher::new();
    (
        t.dark,
        pt.pointer_cursor,
        pt.warning,
        t.text_body,
        t.text_primary,
        t.text_secondary,
        t.text_muted,
        t.selection_bg,
        t.hairline,
        t.control_border,
        t.code_bg,
        t.quote_bar,
    )
        .hash(&mut row_style);
    (
        t.ty_body,
        t.ty_source,
        t.ty_code,
        t.ty_ui_medium,
        t.ty_caption,
        t.ty_small,
        t.wikilink_fg,
        t.external_link_fg,
    )
        .hash(&mut row_style);
    let t_for_rows = t.clone();
    let pt_for_rows = pt.clone();
    let tid_for_key = tab_id.clone();
    let tid_for_build = tab_id.clone();
    let tid_for_h = tab_id.clone();
    let tid_for_vis = tab_id.clone();

    let blocks_list = col()
        .key(format!("kb-p{pane_idx}-{tab_id}-block-list"))
        .role("document")
        .label(format!("笔记正文 {}", tab.title))
        .w_full()
        .gap(2.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            block_count,
            ed.typical_height(),
            move |s: &DesktopState, i| {
                let id =
                    s.kb.tab_by_id(&tid_for_key)
                        .and_then(|tb| tb.editor.doc.blocks().get(i))
                        .map_or(i as u64, |b| b.id.0);
                Cow::Owned(format!("kb-p{pane_idx}-{tid_for_key}-row-{id}"))
            },
            move |s: &DesktopState, i| {
                build_block_row(
                    s,
                    (pane_idx, pane_width),
                    &tid_for_build,
                    i,
                    &row_style,
                    &t_for_rows,
                    &pt_for_rows,
                )
            },
        );
    // Rune consults the known-height callback for *every* row on each
    // layout pass. On long notes use a steady document estimate and let
    // the virtualizer refine it as it measures each visible row.
    // Keep the same small offscreen margin while finding, typing and
    // saving. Changing the margin on focus moves the virtual scroll anchor.
    let (overscan, edge) = if block_count > KbNoteEditorState::HEIGHT_HINT_LIMIT {
        (0.18, 0.08)
    } else {
        (1., 0.5)
    };
    let blocks_list = if block_count > KbNoteEditorState::HEIGHT_HINT_LIMIT {
        blocks_list
    } else {
        blocks_list.virtual_row_heights(move |s: &DesktopState, i| {
            s.kb.tab_by_id(&tid_for_h)
                .and_then(|tb| tb.editor.row_heights_cache.get(i).copied())
        })
    }
    .virtual_rows_version(list_version)
    .virtual_overscan(overscan, edge)
    .on_visible_rows(move |s: &mut DesktopState, range| {
        let track = s.kb.inspector.open
            && s.kb.inspector.tab == super::state::KbInspectorTab::Outline
            && s.kb.focused_tab().is_some_and(|tab| tab.id == tid_for_vis);
        let Some(tb) = s.kb.tab_by_id_mut(&tid_for_vis) else {
            return false;
        };
        let old = if track {
            tb.editor.outline_position()
        } else {
            0
        };
        tb.editor.visible_block_range = range;
        let new = if track {
            tb.editor.outline_position()
        } else {
            0
        };
        // Visiting a distant section must not walk through every block.
        if !track || old == new {
            return false;
        }
        let headings = tb.editor.doc.heading_indices();
        headings.partition_point(|&i| i <= old) != headings.partition_point(|&i| i <= new)
    });

    page = page.child(blocks_list);

    // Floating `[[` / `/` completion popup (mounted onto overlay layer for active pane only).
    if state.kb.active_pane == pane_idx
        && let Some((bid, trigger)) = active_completion_trigger(ed)
    {
        let items = completion_candidates_for_tab(state, &tab_id);
        let title = match trigger.kind {
            CompletionKind::Wikilink => "双链笔记补全 [[",
            CompletionKind::Slash => "插入块级模板 /",
        };
        let (anchor, max_rows) = popup_layout_for_block(ed, bid, items.len());
        let tid_pick = tab_id.clone();
        let tid_layout = tab_id.clone();
        layer.push(
            build_completion_popup(
                CompletionPopupProps {
                    title,
                    query: &trigger.query,
                    items: &items,
                    active_idx: ed.popup_active_idx,
                    anchor,
                    max_rows,
                },
                t,
                pt,
                move |s: &mut DesktopState, idx, tx| {
                    s.kb_accept_completion_candidate(pane_idx, &tid_pick, idx, tx);
                },
            )
            .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_layout) {
                    tb.editor.completion_popup_rect = Some(rect);
                }
                tx.live_only();
            }),
        );
    }

    // Floating wikilink hover preview card backed by real KB notes!
    if let Some((target, rect)) = &ed.hovered_link
        && active_completion_trigger(ed).is_none()
    {
        layer.push(build_live_link_hover_card(
            state,
            tab,
            target,
            *rect,
            ed.viewport_rect[2].max(800.0),
            (ed.viewport_rect[1] + ed.viewport_rect[3]).max(600.0),
            t,
            pt,
        ));
    }

    let tid_layout = tab_id.clone();
    let tid_move = tab_id.clone();
    let tid_gesture = tab_id.clone();
    let tid_drop = tab_id.clone();
    let tid_click_bg = tab_id.clone();
    let viewport = format!("kb-p{pane_idx}-{tab_id}-viewport");
    let resume_id = tab_id.clone();
    let restore_y = ed.scroll_y_cell.get();
    let restoring = ed.pending_anchor.is_none() && restore_y > 0.;
    let place = ed.resume_row.or_else(|| ed.reading_anchor());
    let hit = ed.find.reflow_target(tab);
    let preview = tab.preview_target();

    col()
        .key(viewport.clone())
        // A removed text field would otherwise focus the next input in
        // traversal order, which can be the opposite note's editable title.
        .focus_return("kb-workspace-root")
        .on_mount(move |s: &mut DesktopState, tx| {
            let active = s.kb.focused_tab().is_some_and(|tab| tab.id == resume_id);
            let Some(tab) = s.kb.tab_by_id_mut(&resume_id) else {
                return;
            };
            let anchor = tab.editor.resume_row.take().or(place);
            if std::mem::take(&mut tab.editor.resume_typing) && active {
                if tab.editor.view_mode != ViewMode::Reading
                    && let Some(bid) = tab.editor.active_block
                {
                    tx.focus_when_shown(active_input_key(pane_idx, &resume_id, bid), false);
                } else {
                    tx.focus("kb-workspace-root", false);
                }
            }
            if let Some(bid) = preview {
                tx.scroll_center_in_instant(
                    viewport.clone(),
                    block_row_key(pane_idx, &resume_id, bid),
                );
            } else if restoring {
                if let Some((bid, top)) = anchor {
                    tx.scroll_key_to(block_row_key(pane_idx, &resume_id, bid), top);
                } else {
                    tx.scroll_to_instant(viewport.clone(), 0., restore_y);
                }
            }
        })
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .items_center()
        .fill(t.page_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_drop_files(move |s: &mut DesktopState, paths, tx| {
            s.kb_focus_pane(pane_idx);
            let files = paths
                .iter()
                .filter(|p| crate::composer::path_looks_like_image(p))
                .map(rune::FileHandle::from_path)
                .collect();
            s.kb_insert_images(&tid_drop, files, tx);
        })
        .on_scroll_offset(move |pos| {
            scroll_y_cell.set(pos.offset[1]);
        })
        .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_layout)
                && ((tb.editor.viewport_rect[0] - rect[0]).abs() > 0.5
                    || (tb.editor.viewport_rect[1] - rect[1]).abs() > 0.5
                    || (tb.editor.viewport_rect[2] - rect[2]).abs() > 0.5
                    || (tb.editor.viewport_rect[3] - rect[3]).abs() > 0.5)
            {
                let rewrap = (tb.editor.viewport_rect[2] - rect[2]).abs() > 0.5;
                if (rewrap || rect[3] < tb.editor.viewport_rect[3] - 0.5)
                    && let Some(id) = hit
                {
                    tx.scroll_center_highlight_unless_visible_in_instant(
                        format!("kb-p{pane_idx}-{tid_layout}-viewport"),
                        block_row_key(pane_idx, &tid_layout, id),
                        super::find::ACTIVE_HIT,
                    );
                } else if let Some(id) = preview
                    && (rewrap || rect[3] < tb.editor.viewport_rect[3] - 0.5)
                {
                    tx.scroll_center_unless_visible_in_instant(
                        format!("kb-p{pane_idx}-{tid_layout}-viewport"),
                        block_row_key(pane_idx, &tid_layout, id),
                    );
                } else if rewrap
                    && let Some((id, top)) = place
                    && tb.editor.pending_anchor.is_none()
                {
                    tx.scroll_key_to(block_row_key(pane_idx, &tid_layout, id), top);
                }
                tb.editor.viewport_rect = rect;
            }
            tx.live_only();
        })
        .on_any_press(move |s: &mut DesktopState, button, p, tx| {
            // PointerEvent::pressing is true even for a divider dragged in
            // from another panel. Only start text selection inside this
            // editor. Inactive text rows install their own anchor on Down.
            let eligible = button == rune::PointerButton::Primary
                && p.x >= 0.
                && p.x < p.w
                && p.y >= 0.
                && p.y < p.h
                && !s.kb.has_open_overlay();
            if let Some(tab) = s.kb.tab_by_id_mut(&tid_gesture) {
                let ed = &mut tab.editor;
                ed.drag_anchor = None;
                ed.drag_active = eligible
                    && ed
                        .active_block
                        .and_then(|id| ed.block_rects.get(&id))
                        .is_some_and(|r| {
                            p.window_x >= r[0]
                                && p.window_x < r[0] + r[2]
                                && p.window_y >= r[1]
                                && p.window_y < r[1] + r[3]
                        });
            }
            tx.live_only();
        })
        .on_pointer_move_local(move |s: &mut DesktopState, p: PointerEvent, tx: &mut Tx| {
            let needs_drag =
                s.kb.tab_by_id(&tid_move)
                    .is_some_and(|tb| tb.editor.drag_active);
            if !needs_drag {
                tx.live_only();
                return;
            }
            s.kb_editor_pointer_move(pane_idx, &tid_move, p, tx);
        })
        .on_press(move |s: &mut DesktopState| {
            s.kb.active_pane = pane_idx;
            let _ = &tid_click_bg;
        })
        .children(ed.pending_anchor.map(|bid| {
            let id = tab_id.clone();
            el().key(format!("kb-reveal-{pane_idx}-{id}-{}", bid.0))
                .size(0.0, 0.0)
                .a11y_hidden()
                .on_mount(move |s: &mut DesktopState, tx| {
                    if let Some(tab) = s.kb.tab_by_id_mut(&id)
                        && tab.editor.pending_anchor == Some(bid)
                    {
                        tab.editor.pending_anchor = None;
                        if let Some(owner) = tab.editor.find.return_writer.take() {
                            s.kb_match_mounted(pane_idx, &owner, tx);
                            return;
                        }
                        let duration = std::time::Duration::from_millis(1700);
                        tab.editor.reveal_mark = Some((bid, std::time::Instant::now() + duration));
                        tx.wake_after(duration);
                        if s.kb.active_pane == pane_idx && !s.kb.has_open_overlay() {
                            tx.focus("kb-workspace-root", false);
                        }
                        tx.scroll_center_in_instant(
                            format!("kb-p{pane_idx}-{id}-viewport"),
                            block_row_key(pane_idx, &id, bid),
                        );
                    }
                })
        }))
        .child(page)
}

fn popup_layout_for_block(
    ed: &KbNoteEditorState,
    bid: BlockId,
    item_count: usize,
) -> ([f32; 2], usize) {
    let vw = (ed.viewport_rect[0] + ed.viewport_rect[2]).max(640.0);
    let top_bound = (ed.viewport_rect[1] + 8.0).max(52.0);
    let bottom_bound = (ed.viewport_rect[1] + ed.viewport_rect[3] - 8.0).max(top_bound + 140.0);
    let gap = 6.0_f32;
    let desired_rows = item_count.min(6);
    let full_h = completion_popup_height(desired_rows);

    let Some(r) = ed.block_rects.get(&bid) else {
        return ([ed.viewport_rect[0] + 48.0, top_bound + 32.0], 6);
    };
    let x = (r[0] + 16.0).clamp(20.0, (vw - 360.0).max(20.0));
    let block_top = r[1];
    let block_bottom = r[1] + r[3];
    let space_below = (bottom_bound - (block_bottom + gap)).max(0.0);
    let space_above = ((block_top - gap) - top_bound).max(0.0);

    if space_below >= full_h {
        return ([x, block_bottom + gap], 6);
    }
    if space_above >= full_h {
        return ([x, (block_top - gap - full_h).max(top_bound)], 6);
    }

    let fit_rows = |avail: f32| -> usize {
        if item_count == 0 {
            return 1;
        }
        let usable = (avail - POPUP_CHROME_H).max(0.0);
        let step = POPUP_ROW_H + POPUP_ROW_GAP;
        ((usable / step).floor() as usize)
            .clamp(1, 6)
            .min(item_count)
    };

    if space_below >= space_above {
        let rows = fit_rows(space_below);
        ([x, block_bottom + gap], rows)
    } else {
        let rows = fit_rows(space_above);
        let actual_h = completion_popup_height(if item_count == 0 { 0 } else { rows });
        ([x, (block_top - gap - actual_h).max(top_bound)], rows)
    }
}

// ============================================================================
// Block Row Dispatch (Active vs Memoized Inactive vs Rich Blocks)
// ============================================================================

fn build_block_row(
    state: &DesktopState,
    (pane_idx, pane_width): (usize, f32),
    tab_id: &str,
    idx: usize,
    row_style: &DefaultHasher,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let Some(tab) = state.kb.tab_by_id(tab_id) else {
        return el().w_full().h(24.0);
    };
    let Some(block) = tab.editor.doc.blocks().get(idx) else {
        return el().w_full().h(24.0);
    };
    let ed = &tab.editor;
    let bid = block.id;
    let is_active = state.kb.active_pane == pane_idx
        && ed.active_block == Some(bid)
        && ed.view_mode != ViewMode::Reading;
    let cross_sel_range = if ed.is_cross_block_selection() {
        ed.doc.selection_in_block(bid, ed.selection)
    } else {
        None
    };

    let reference = tab.reference_heading(idx);
    let marked = !reference && ed.reveal_mark.is_some_and(|(marked, _)| marked == bid);
    let row = |content: El, flat: bool| {
        let id = tab.id.clone();
        let line = if marked {
            col()
                .radius(4.)
                .fill(pt.warning.alpha(if pt.dark { 0.17 } else { 0.13 }))
                .child(content)
        } else if flat {
            content
        } else {
            col().child(content)
        };
        line.w_full()
            .on_layout_tx(move |s: &mut DesktopState, rect, tx| {
                if let Some(tab) = s.kb.tab_by_id_mut(&id) {
                    tab.editor.block_rects.insert(bid, rect);
                }
                tx.live_only();
            })
    };
    let textual = || {
        let render = || {
            let content =
                build_textual_block(pane_idx, tab, block, is_active, cross_sel_range, t, pt);
            row(content, !is_active)
        };
        if is_active {
            return render();
        }
        let index = idx;
        // A save acknowledgement advances tab.revision for the whole note.
        // Only the changed paragraph needs to rebuild. A structural reload
        // bumps structure_version even when the parser reuses all block IDs.
        let key = block_row_key(pane_idx, tab_id, bid);
        let mut hasher = row_style.clone();
        ed.structure_version.hash(&mut hasher);
        block.revision.hash(&mut hasher);
        block.raw.hash(&mut hasher);
        ed.view_mode.hash(&mut hasher);
        (marked, reference).hash(&mut hasher);
        cross_sel_range.hash(&mut hasher);
        for hit in ed.find.ranges(index) {
            hit.hash(&mut hasher);
        }
        let memo_rev = hasher.finish();

        // Memoize the complete virtual row, including its geometry callback.
        // A live text input retains a separate, focusable key.
        rune::memo::memo_with_hash(key, memo_rev, render)
    };

    // A rich table or callout may hide its Markdown. Show the matching
    // block as searchable text while find is open, without changing modes.
    let inner = if ed.view_mode != ViewMode::Source && ed.find.ranges(idx).next().is_none() {
        match &block.kind {
            BlockKind::Table { table } if !ed.source_override_blocks.contains(&bid) => {
                build_gfm_table_block(pane_idx, tab, block, table, cross_sel_range.is_some(), t)
            }
            BlockKind::Callout {
                callout_type,
                title,
                lines,
                ..
            } if !is_active => build_callout_card(
                pane_idx,
                tab,
                block,
                callout_type,
                title,
                lines.len(),
                cross_sel_range.is_some(),
                t,
            ),
            BlockKind::EmbedBlock {
                target,
                alias,
                embed_kind,
                ..
            } => build_live_embed_block(
                state,
                (pane_idx, pane_width),
                tab,
                block,
                target,
                alias.as_deref(),
                *embed_kind,
                is_active,
                t,
                pt,
            ),
            BlockKind::MathBlock { content_range, .. } => {
                let formula = block
                    .raw
                    .get(content_range.start..content_range.end)
                    .unwrap_or(&block.raw);
                build_dual_source_and_preview_block(
                    pane_idx,
                    tab,
                    block,
                    is_active,
                    build_math_preview_card(formula, t),
                    cross_sel_range.is_some(),
                    t,
                    pt,
                )
            }
            BlockKind::MermaidBlock {
                opening_line_range,
                closing_line_range,
                ..
            } => {
                let start = (opening_line_range.end + 1).min(block.raw.len());
                let end = closing_line_range
                    .map_or(block.raw.len(), |r| r.start)
                    .min(block.raw.len());
                let diagram = block.raw.get(start..end).unwrap_or("");
                build_dual_source_and_preview_block(
                    pane_idx,
                    tab,
                    block,
                    is_active,
                    build_mermaid_preview_card(diagram, t),
                    cross_sel_range.is_some(),
                    t,
                    pt,
                )
            }
            BlockKind::ThematicBreak if !is_active => {
                let tid = tab.id.clone();
                el().w_full()
                    .py(10.0)
                    .cursor(Cursor::Text)
                    .on_press_tx(move |s: &mut DesktopState, tx| {
                        s.kb_editor_activate_block_at(pane_idx, &tid, bid, 0, tx);
                    })
                    .child(hairline(t.hairline).w_full().a11y_hidden())
            }
            _ => return textual(),
        }
    } else {
        return textual();
    };
    row(inner, false)
}

#[allow(clippy::too_many_arguments)]
fn build_textual_block(
    pane_idx: usize,
    tab: &KbTabState,
    block: &BlockNode,
    is_active: bool,
    cross_sel_range: Option<pigcode_kb::ByteRange>,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let ed = &tab.editor;
    let bid = block.id;
    let tab_id = tab.id.clone();
    let index = ed.doc.block_index(bid).unwrap_or_default();
    let is_code_fence = matches!(block.kind, BlockKind::CodeFence { .. });
    let list_indent_px = match &block.kind {
        BlockKind::ListItem { depth, .. } if ed.view_mode != ViewMode::Source => {
            f32::from(*depth) * 18.0
        }
        _ => 0.0,
    };

    if is_active {
        let proj = ed.effective_projection(block);
        let dec = to_rune_decorations(block, &proj, ed.view_mode, t, pt);
        let tid_edit = tab_id.clone();
        let tid_key = tab_id.clone();
        let tid_chg = tab_id.clone();
        let tid_sel = tab_id.clone();
        let tid_copy = tab_id.clone();

        let mut inp = text_input(&ed.active_edit, dec.base_style)
            .wrap_anywhere()
            .key(active_input_key(pane_idx, &tab_id, bid))
            .label(block_a11y_label(&block.kind))
            .w_full()
            .color(dec.base_color)
            .caret(t.caret, t.selection_bg)
            .spans(dec.spans)
            .conceal(dec.concealed)
            .replace_ranges(dec.replacements)
            .strikes(dec.strikes)
            .line_fills(dec.line_fills)
            .on_edit(edit_access(move |s: &mut DesktopState| {
                if let Some(pos) = s.kb.tabs.iter().position(|tb| tb.id == tid_edit) {
                    &mut s.kb.tabs[pos].editor.active_edit
                } else {
                    &mut s.kb.fallback_edit
                }
            }))
            .on_input_key(move |s: &mut DesktopState, ev, tx| {
                s.kb_prepare_text_key(pane_idx, &tid_key, ev, dec.base_style, tx)
                    || s.kb_handle_active_input_key(pane_idx, &tid_key, ev, tx)
            })
            .on_input_change(move |s: &mut DesktopState, tx| {
                s.kb_editor_on_input_change(pane_idx, &tid_chg, tx);
                s.kb_finish_append(pane_idx, &tid_chg, tx);
            })
            .on_input_selection(move |s: &mut DesktopState, tx| {
                s.kb_editor_on_input_selection(pane_idx, &tid_sel, tx);
            })
            .on_input_paste(|s: &mut DesktopState, content, tx| s.kb_paste_images(content, tx))
            .on_input_copy(move |s: &mut DesktopState, _cut, _tx| {
                if let Some(tb) = s.kb.tab_by_id_mut(&tid_copy) {
                    let selected = tb.editor.active_edit.selected().to_owned();
                    if !selected.is_empty() {
                        tb.editor.last_copied_markdown = Some(selected);
                    }
                }
                None
            });
        inp = super::links::bind_links(inp, pane_idx, tab, bid, proj.links, dec.links);
        inp = ed.find.decorate(inp, index, pt);

        let content = if let Some(cb) = dec.task_checkbox {
            wrap_with_task_checkbox(
                pane_idx,
                &tab_id,
                bid,
                cb.checked,
                cb.depth,
                inp,
                ed.view_mode,
                pt,
            )
        } else {
            if list_indent_px > 0. {
                col().w_full().pl(list_indent_px).child(inp)
            } else {
                inp
            }
        };

        return wrap_block_chrome(block, is_code_fence, true, false, content, t);
    }

    let view_mode = ed.view_mode;
    let tid_down = tab_id.clone();
    let clickable = col()
        .w_full()
        .cursor(if view_mode == ViewMode::Reading {
            Cursor::Default
        } else {
            Cursor::Text
        })
        .on_drag(move |s: &mut DesktopState, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down {
                let wp = d.window_point();
                let mods = d.press_mods();
                s.kb_editor_inactive_pointer_down(
                    pane_idx,
                    &tid_down,
                    bid,
                    wp[0],
                    wp[1],
                    mods.shift,
                    mods.cmd || mods.ctrl,
                    tx,
                );
            // Activating a paragraph replaces this preview with an input.
            // Rune cancels the old row's gesture during that remount. The
            // original press still belongs to the document until release.
            } else if d.phase == Phase::Up
                && !d.cancelled()
                && let Some(tb) = s.kb.tab_by_id_mut(&tid_down)
            {
                tb.editor.drag_active = false;
                tb.editor.drag_anchor = None;
            }
        });

    // The common blank row has a real hit target but no glyphs to
    // shape. Source view still uses its regular monospace line height.
    let plain = matches!(block.kind, BlockKind::Paragraph);
    if plain && block.raw.is_empty() && view_mode != ViewMode::Source {
        let gap = el()
            .key(block_text_key(pane_idx, &tab_id, bid))
            .w_full()
            .h(10.);
        let mut blank = clickable.py(1.5);
        if cross_sel_range.is_some() {
            blank = blank
                .radius(4.)
                .fill(t.selection_bg.alpha(t.selection_bg.a * 0.35));
        }
        return blank.child(gap);
    }
    let proj = ed.projection_for_row(block, false);
    let dec = to_rune_decorations(block, &proj, view_mode, t, pt);
    let mut txt = text(if block.raw.is_empty() {
        " ".to_string()
    } else {
        block.raw.clone()
    })
    .key(block_text_key(pane_idx, &tab_id, bid))
    .w_full()
    .wrap_anywhere()
    .font(dec.base_style)
    .color(dec.base_color)
    .spans(dec.spans)
    .conceal(dec.concealed)
    .replace_ranges(dec.replacements)
    .strikes(dec.strikes)
    .line_fills(dec.line_fills);
    // Keep short tag chips whole in rendered paragraphs. The narrowest
    // split has 240 pt of body space. Long paths still wrap normally.
    // Never insert invisible characters into the note or its selection.
    if plain && view_mode != ViewMode::Source {
        for span in &proj.links {
            if span.kind == pigcode_kb::LinkKind::Tag
                && let Some(tag) = block.raw.get(span.range.start..span.range.end)
                && tag.len() <= 48
                && tag.chars().count() as f32 * dec.base_style.size <= 192.
            {
                txt = txt.no_wrap_range(span.range.start..span.range.end);
            }
        }
    }
    txt = super::links::bind_links(txt, pane_idx, tab, bid, proj.links, dec.links);
    txt = ed.find.decorate(txt, index, pt);
    // Flashing the entire row only helps for the first moment. Keep a
    // restrained mark on just the referenced heading as the author writes.
    if cross_sel_range.is_none()
        && let BlockKind::Heading { marker_range, .. } = &block.kind
        && tab.reference_heading(index)
        && marker_range.end < block.raw.len()
    {
        txt = txt.text_highlight(
            TextHighlight::new(
                marker_range.end..block.raw.len(),
                t.external_link_fg.alpha(if t.dark { 0.24 } else { 0.12 }),
            )
            .radius(4.)
            .pad(2.),
        );
    }

    if let Some(sel_r) = cross_sel_range
        && sel_r.start < sel_r.end
        && !block.raw.is_empty()
    {
        txt = txt.text_highlight(TextHighlight::new(sel_r.start..sel_r.end, t.selection_bg));
    }

    if cross_sel_range.is_none() {
        if plain {
            return clickable.py(1.5).child(txt);
        }
        if let BlockKind::Heading { level, .. } = &block.kind {
            return clickable.pt(heading_padding(*level)).pb(2.).child(txt);
        }
    }
    let clickable_txt = clickable.child(txt);

    let content = if let Some(cb) = dec.task_checkbox {
        wrap_with_task_checkbox(
            pane_idx,
            &tab_id,
            bid,
            cb.checked,
            cb.depth,
            clickable_txt,
            view_mode,
            pt,
        )
    } else {
        clickable_txt.pl(list_indent_px)
    };

    wrap_block_chrome(
        block,
        is_code_fence,
        false,
        cross_sel_range.is_some(),
        content,
        t,
    )
}

#[allow(clippy::too_many_arguments)]
fn wrap_with_task_checkbox(
    pane_idx: usize,
    tab_id: &str,
    bid: BlockId,
    checked: bool,
    depth: u8,
    body_el: El,
    view_mode: ViewMode,
    t: &PigcodeTheme,
) -> El {
    let tid = tab_id.to_owned();
    let indent = f32::from(depth) * 18.0;
    let mut box_el = el()
        .key(format!("kb-p{pane_idx}-{tab_id}-task-cb-{}", bid.0))
        .role("checkbox")
        .label(match (view_mode == ViewMode::Reading, checked) {
            (true, true) => "任务已完成（只读）",
            (true, false) => "任务未完成（只读）",
            (false, true) => "取消勾选任务",
            (false, false) => "勾选任务完成",
        })
        .aria_disabled(view_mode == ViewMode::Reading)
        .checked(checked)
        .size(24., 24.)
        .center()
        .child(super::chrome::task_mark(checked, t))
        .cursor(if view_mode == ViewMode::Reading {
            Cursor::Default
        } else {
            t.interactive_cursor()
        })
        .transition(Transition::none());
    if view_mode == ViewMode::Reading {
        box_el = box_el.help("切回编辑模式后可勾选任务");
    } else {
        box_el = box_el.on_press_tx(move |s: &mut DesktopState, tx| {
            s.kb_editor_toggle_task(pane_idx, &tid, bid, tx);
        });
    }

    row()
        .w_full()
        .pl(indent)
        .gap(0.0)
        .items_start()
        .child(box_el)
        .child(el().grow(1.0).shrink().min_w(0.0).child(body_el))
}

fn heading_padding(level: u8) -> f32 {
    match level {
        1 => 14.,
        2 => 10.,
        _ => 6.,
    }
}

fn wrap_block_chrome(
    block: &BlockNode,
    is_code_fence: bool,
    is_active: bool,
    cross_selected: bool,
    content: El,
    t: &KbTheme,
) -> El {
    let mut wrapper = col().w_full();
    match &block.kind {
        BlockKind::Heading { level, .. } => {
            wrapper = wrapper.pt(heading_padding(*level)).pb(2.0);
        }
        BlockKind::CodeFence { language, .. } if is_code_fence => {
            let lang_label = if language.is_empty() {
                "code".to_owned()
            } else {
                language.clone()
            };
            let header = row()
                .w_full()
                .px(12.0)
                .pt(6.0)
                .pb(2.0)
                .center_y()
                .child(
                    text(lang_label)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                )
                .child(el().grow(1.0))
                .child(
                    text(if is_active { "编辑中" } else { "代码块" })
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                );
            return col()
                .w_full()
                .my(4.0)
                .radius(8.0)
                .fill(t.code_bg)
                .border(
                    0.5,
                    if is_active {
                        t.control_border
                    } else {
                        t.hairline
                    },
                )
                .child(header)
                .child(el().w_full().px(12.0).pb(10.0).child(content));
        }
        BlockKind::Blockquote { .. } => {
            return row()
                .w_full()
                .my(2.0)
                .gap(10.0)
                .items_stretch()
                .child(el().w(3.0).radius(2.0).fill(t.quote_bar).a11y_hidden())
                .child(el().grow(1.0).shrink().min_w(0.0).py(2.0).child(content));
        }
        _ => {
            wrapper = wrapper.py(1.5);
        }
    }
    if cross_selected {
        wrapper = wrapper
            .radius(4.0)
            .fill(t.selection_bg.alpha(t.selection_bg.a * 0.35));
    }
    wrapper.child(content)
}

// ============================================================================
// Rich Widget Blocks: Callout, GFM Table, Live Image & Note Embeds
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn build_callout_card(
    pane_idx: usize,
    tab: &KbTabState,
    block: &BlockNode,
    callout_type: &str,
    title: &str,
    line_count: usize,
    cross_selected: bool,
    t: &KbTheme,
) -> El {
    let bid = block.id;
    let tab_id = tab.id.clone();
    let collapsed = tab.editor.collapsed_callouts.contains(&bid);
    let (bar_color, bg_color, title_fg) = t.callout_colors(callout_type);
    let display_title = if title.trim().is_empty() {
        callout_type.to_uppercase()
    } else {
        title.to_owned()
    };

    let body_text: String = block
        .raw
        .lines()
        .skip(1)
        .map(|l| l.trim_start().strip_prefix('>').unwrap_or(l).trim_start())
        .collect::<Vec<_>>()
        .join("\n");

    let tid_fold = tab_id.clone();
    let tid_edit = tab_id.clone();

    let header = row()
        .key(format!("kb-p{pane_idx}-{tab_id}-callout-head-{}", bid.0))
        .role("button")
        .label(format!(
            "{}提示块 {}",
            if collapsed { "展开" } else { "折叠" },
            display_title
        ))
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(7.0)
        .center_y()
        .cursor(t.interactive_cursor)
        .on_press(move |s: &mut DesktopState| {
            if let Some(tb) = s.kb.tab_by_id_mut(&tid_fold) {
                if !tb.editor.collapsed_callouts.remove(&bid) {
                    tb.editor.collapsed_callouts.insert(bid);
                }
                tb.editor.bump_structure();
            }
        })
        .child(
            icon(
                if collapsed {
                    &icons::CHEVRON_RIGHT
                } else {
                    &icons::CHEVRON_DOWN
                },
                12.0,
            )
            .color(title_fg)
            .a11y_hidden(),
        )
        .child(
            text(display_title)
                .font(t.ty_ui_medium)
                .color(title_fg)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(format!("{} 行", line_count.saturating_sub(1)))
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line(),
        );

    let mut card_inner = col().grow(1.0).shrink().min_w(0.0).child(header);
    if !collapsed {
        let tid_body = tid_edit;
        card_inner = card_inner.child(
            col()
                .w_full()
                .px(12.0)
                .pb(10.0)
                .cursor(if tab.editor.view_mode == ViewMode::Reading {
                    Cursor::Default
                } else {
                    Cursor::Text
                })
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    if let Some(tb) = s.kb.tab_by_id(&tid_body)
                        && let Some(b) = tb.editor.doc.block(bid)
                    {
                        let off = b.raw.find('\n').map_or(b.raw.len(), |i| i + 1);
                        s.kb_editor_activate_block_at(pane_idx, &tid_body, bid, off, tx);
                    }
                })
                .child(
                    text(if body_text.is_empty() {
                        "（点击编辑提示块内容）".to_owned()
                    } else {
                        body_text
                    })
                    .font(t.ty_body)
                    .color(t.text_body)
                    .w_full()
                    .wrap_anywhere(),
                ),
        );
    }

    row()
        .w_full()
        .my(4.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(if cross_selected {
            t.selection_bg.alpha(t.selection_bg.a * 0.35)
        } else {
            bg_color
        })
        .border(0.5, t.hairline)
        .items_stretch()
        .child(el().w(3.0).fill(bar_color).a11y_hidden())
        .child(card_inner)
}

fn build_gfm_table_block(
    pane_idx: usize,
    tab: &KbTabState,
    block: &BlockNode,
    table: &GfmTable,
    cross_selected: bool,
    t: &KbTheme,
) -> El {
    let bid = block.id;
    let tab_id = tab.id.clone();
    let editable = tab.editor.view_mode != ViewMode::Reading;
    let col_count = table.header.len().max(1);

    let tid_src = tab_id.clone();
    let toolbar = row()
        .w_full()
        .px(10.0)
        .py(5.0)
        .gap(8.0)
        .center_y()
        .fill(t.table_header_bg)
        .child(icon(&icons::TABLE, 12.0).color(t.text_muted).a11y_hidden())
        .child(
            text(format!(
                "表格 · {} 行 × {} 列",
                table.rows.len() + 1,
                col_count
            ))
            .font(t.ty_small)
            .color(t.text_muted)
            .single_line(),
        )
        .child(el().grow(1.0))
        .child(if editable {
            el().key(format!("kb-p{pane_idx}-{tab_id}-table-src-{}", bid.0))
                .role("button")
                .label("切换表格 Markdown 源码")
                .px(7.0)
                .py(2.0)
                .radius(4.0)
                .cursor(t.interactive_cursor)
                .hover(t.surface_active)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb_editor_toggle_table_source(pane_idx, &tid_src, bid, tx);
                })
                .child(
                    text("编辑源码")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .single_line(),
                )
        } else {
            el().a11y_hidden()
        });

    let mut rows_col = col().w_full().child(toolbar);
    rows_col = rows_col.child(hairline(t.hairline).w_full().a11y_hidden());

    // Header row
    let mut head_row = row().w_full().fill(t.table_header_bg);
    for (c_idx, cell) in table.header.iter().enumerate() {
        let align = table
            .alignments
            .get(c_idx)
            .copied()
            .unwrap_or(ColumnAlign::None);
        if c_idx > 0 {
            head_row = head_row.child(hairline(t.hairline).h_full().a11y_hidden());
        }
        head_row = head_row.child(build_table_cell(
            pane_idx, tab, bid, None, c_idx, &cell.text, true, align, editable, t,
        ));
    }
    rows_col = rows_col.child(head_row);

    // Body rows
    for (r_idx, body_row) in table.rows.iter().enumerate() {
        rows_col = rows_col.child(hairline(t.hairline).w_full().a11y_hidden());
        let mut r_el = row().w_full();
        for c_idx in 0..col_count {
            let align = table
                .alignments
                .get(c_idx)
                .copied()
                .unwrap_or(ColumnAlign::None);
            let raw = body_row.get(c_idx).map_or("", |c| c.text.as_str());
            if c_idx > 0 {
                r_el = r_el.child(hairline(t.hairline).h_full().a11y_hidden());
            }
            r_el = r_el.child(build_table_cell(
                pane_idx,
                tab,
                bid,
                Some(r_idx),
                c_idx,
                raw,
                false,
                align,
                editable,
                t,
            ));
        }
        rows_col = rows_col.child(r_el);
    }

    col()
        .w_full()
        .my(6.0)
        .radius(8.0)
        .clip_rounded(8.0)
        .fill(if cross_selected {
            t.selection_bg.alpha(t.selection_bg.a * 0.35)
        } else {
            t.page_bg
        })
        .border(0.5, t.hairline)
        .child(rows_col)
}

#[allow(clippy::too_many_arguments)]
fn build_table_cell(
    pane_idx: usize,
    tab: &KbTabState,
    bid: BlockId,
    row_idx: Option<usize>,
    col_idx: usize,
    cell_raw: &str,
    is_header: bool,
    align: ColumnAlign,
    editable: bool,
    t: &KbTheme,
) -> El {
    let tab_id = tab.id.clone();
    let is_editing =
        tab.editor.active_table_cell.as_ref().is_some_and(|ac| {
            ac.block_id == bid && ac.row_index == row_idx && ac.col_index == col_idx
        });
    let key = table_cell_key(pane_idx, &tab_id, bid, row_idx, col_idx);
    let ty = if is_header { t.ty_ui_medium } else { t.ty_body };

    if is_editing && let Some(ac) = &tab.editor.active_table_cell {
        let tid_edit = tab_id.clone();
        let tid_key = tab_id.clone();
        let tid_chg = tab_id.clone();
        return col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .px(10.0)
            .py(6.0)
            .fill(t.surface_active)
            .child(
                text_input(&ac.edit, ty)
                    .wrap_anywhere()
                    .key(key)
                    .label("编辑表格单元格")
                    .w_full()
                    .color(t.text_primary)
                    .caret(t.caret, t.selection_bg)
                    .on_edit(edit_access(move |s: &mut DesktopState| {
                        if let Some(pos) = s.kb.tabs.iter().position(|tb| {
                            tb.id == tid_edit && tb.editor.active_table_cell.is_some()
                        }) {
                            &mut s.kb.tabs[pos]
                                .editor
                                .active_table_cell
                                .as_mut()
                                .expect("checked is_some")
                                .edit
                        } else {
                            &mut s.kb.fallback_edit
                        }
                    }))
                    .on_input_change(move |s: &mut DesktopState, _tx| {
                        s.kb_editor_flush_table_cell(&tid_chg);
                    })
                    .on_input_key(move |s: &mut DesktopState, ev, tx| match ev.key {
                        Key::Tab => {
                            s.kb_editor_advance_table_cell(pane_idx, &tid_key, !ev.mods.shift, tx);
                            true
                        }
                        Key::Enter | Key::Escape => {
                            s.kb_editor_flush_table_cell(&tid_key);
                            if let Some(tb) = s.kb.tab_by_id_mut(&tid_key) {
                                tb.editor.active_table_cell = None;
                            }
                            tx.blur();
                            true
                        }
                        _ => false,
                    }),
            );
    }

    let mut cell_box = col()
        .key(key)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(10.0)
        .py(7.0);
    cell_box = match align {
        ColumnAlign::Center => cell_box.items_center(),
        ColumnAlign::Right => cell_box.items_end(),
        ColumnAlign::Left | ColumnAlign::None => cell_box,
    };
    if editable {
        let tid_click = tab_id;
        cell_box = cell_box
            .cursor(Cursor::Text)
            .hover(t.surface_subtle)
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_editor_begin_table_cell(pane_idx, &tid_click, bid, row_idx, col_idx, tx);
            });
    }
    cell_box.child(
        text(if cell_raw.is_empty() {
            " ".to_owned()
        } else {
            cell_raw.to_owned()
        })
        .font(ty)
        .color(if is_header {
            t.text_primary
        } else {
            t.text_body
        })
        .w_full()
        .wrap_anywhere(),
    )
}

#[allow(clippy::too_many_arguments)]
fn build_live_embed_block(
    state: &DesktopState,
    (pane_idx, pane_width): (usize, f32),
    tab: &KbTabState,
    block: &BlockNode,
    target: &str,
    alias: Option<&str>,
    embed_kind: EmbedKind,
    is_active: bool,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let preview = match embed_kind {
        EmbedKind::Image => build_live_image_embed(
            state,
            &tab.kb_id,
            target,
            alias,
            t,
            pane_width,
            format!("kb-image-p{pane_idx}-{}-{}", tab.id, block.id.0),
        ),
        EmbedKind::Note => build_live_note_embed(state, pane_idx, &tab.kb_id, target, alias, t),
    };
    build_dual_source_and_preview_block(pane_idx, tab, block, is_active, preview, false, t, pt)
}

fn build_live_image_embed(
    state: &DesktopState,
    kb_id: &KbId,
    target: &str,
    alias: Option<&str>,
    t: &KbTheme,
    pane_width: f32,
    key: String,
) -> El {
    let caption = alias.filter(|a| !a.is_empty()).unwrap_or(target);
    let clean_rel = target.trim().trim_start_matches("./");
    let cache_key = (kb_id.clone(), clean_rel.to_owned());

    let image = state
        .kb
        .asset_cache
        .get(&cache_key)
        .and_then(|entry| entry.image.as_ref());
    let graphic = if let Some(img) = image.filter(|img| img.is_ready() && img.error().is_none()) {
        let natural = img
            .intrinsic_size()
            .or_else(|| img.size().map(|[w, h]| [w as f32, h as f32]))
            .unwrap_or([480., 240.]);
        let gutter = if pane_width < 480. { 40. } else { 72. };
        let max_width = (pane_width - gutter - 26.).clamp(24., 600.);
        let scale = (max_width / natural[0].max(1.))
            .min(340. / natural[1].max(1.))
            .min(1.);
        let title = caption.to_owned();
        let photo = img.clone();
        el().w_full().padding(12.).center().child(
            el().key(key)
                .role("button")
                .label(format!("放大图片 {caption}"))
                .help("点击放大图片")
                .cursor(t.interactive_cursor)
                .size((natural[0] * scale).max(1.), (natural[1] * scale).max(1.))
                .radius(6.)
                .clip_rounded(6.)
                .pixels(img.pixels())
                .on_press(move |s: &mut DesktopState| {
                    s.open_image_lightbox(title.clone(), photo.clone())
                }),
        )
    } else if state.kb.loading_assets.contains(&cache_key)
        || image.is_some_and(|img| !img.is_ready())
    {
        row()
            .w_full()
            .h(76.)
            .px(12.)
            .center()
            .gap(7.)
            .child(
                icon(&icons::FILE_IMAGE, 16.)
                    .color(t.text_muted)
                    .a11y_hidden(),
            )
            .child(
                text("正在加载图片…")
                    .font(t.ty_caption)
                    .color(t.text_secondary),
            )
    } else {
        let id = kb_id.clone();
        let path = clean_rel.to_owned();
        let error = state.kb.failed_assets.get(&cache_key);
        let failed = error.is_some() || image.is_some();
        let action = if failed { "重试" } else { "加载预览" };
        let status = if image.is_some() {
            "无法解码这张图片"
        } else if failed {
            "未能加载图片"
        } else {
            "图片预览"
        };
        row()
            .w_full()
            .min_h(72.)
            .px(14.)
            .center()
            .gap(8.)
            .child(
                icon(
                    if failed {
                        &icons::ALERT_CIRCLE
                    } else {
                        &icons::FILE_IMAGE
                    },
                    15.,
                )
                .color(t.text_muted)
                .a11y_hidden(),
            )
            .child(
                text(status)
                    .font(t.ty_caption)
                    .color(t.text_secondary)
                    .min_w(0.)
                    .shrink()
                    .truncate()
                    .help(error.cloned().unwrap_or_else(|| clean_rel.to_string())),
            )
            .child(
                el().key(format!("{key}-retry"))
                    .role("button")
                    .label(format!("{action} {clean_rel}"))
                    .px(10.)
                    .h(26.)
                    .center()
                    .radius(13.)
                    .border(0.5, t.control_border)
                    .cursor(t.interactive_cursor)
                    .hover(t.surface_active)
                    .on_press(move |s: &mut DesktopState| s.kb_request_asset_load(&id, &path))
                    .child(text(action).font(t.ty_small).color(t.text_primary)),
            )
    };

    let size_hint = state
        .kb
        .asset_cache
        .get(&cache_key)
        .map(|c| format!("{:.1} KB", c.byte_size as f64 / 1024.0))
        .unwrap_or_else(|| "资源预览".into());

    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.surface_subtle)
        .child(graphic)
        .child(hairline(t.hairline).w_full().a11y_hidden())
        .child(
            row()
                .w_full()
                .px(10.0)
                .py(6.0)
                .gap(6.0)
                .center_y()
                .child(
                    icon(&icons::FILE_IMAGE, 12.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(caption.to_owned())
                        .font(t.ty_caption)
                        .color(t.text_secondary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    text(size_hint)
                        .font(t.ty_small)
                        .color(t.text_muted)
                        .single_line(),
                ),
        )
}

fn build_live_note_embed(
    state: &DesktopState,
    pane_idx: usize,
    kb_id: &KbId,
    target: &str,
    alias: Option<&str>,
    t: &KbTheme,
) -> El {
    let resolved = resolve_kb_note_preview(state, kb_id, target);
    let title = alias
        .filter(|a| !a.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| resolved.as_ref().map(|r| r.title.clone()))
        .unwrap_or_else(|| target.to_owned());
    let excerpt = resolved
        .as_ref()
        .map(|r| r.excerpt.clone())
        .unwrap_or_else(|| "（未找到该嵌入笔记，点击「打开」可立即创建）".to_owned());

    let kb_open = kb_id.clone();
    let target_open = target.to_owned();

    col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(t.surface_subtle.alpha(0.7))
        .px(12.0)
        .py(9.0)
        .gap(5.0)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    icon(&icons::FILE_TEXT, 12.0)
                        .color(t.text_muted)
                        .a11y_hidden(),
                )
                .child(
                    text(title.clone())
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(
                    el().key(format!("kb-embed-open-p{pane_idx}-{target}"))
                        .role("button")
                        .label(format!("打开嵌入笔记 {title}"))
                        .px(6.0)
                        .py(2.0)
                        .radius(4.0)
                        .cursor(t.interactive_cursor)
                        .hover(t.surface_active)
                        .hover_motion(Anim::INSTANT, Anim::INSTANT)
                        .on_press(move |s: &mut DesktopState| {
                            s.kb_navigate_wikilink(&kb_open, &target_open, pane_idx, false);
                        })
                        .child(
                            text("打开")
                                .font(t.ty_small)
                                .color(t.text_secondary)
                                .single_line(),
                        ),
                ),
        )
        .child(
            text(excerpt)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w_full()
                .wrap_anywhere(),
        )
}

#[allow(clippy::too_many_arguments)]
fn build_dual_source_and_preview_block(
    pane_idx: usize,
    tab: &KbTabState,
    block: &BlockNode,
    is_active: bool,
    preview_card: El,
    cross_selected: bool,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let bid = block.id;
    let tab_id = tab.id.clone();
    let mut stack = col().w_full().my(4.0).gap(6.0);
    if is_active {
        stack = stack.child(
            col()
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(t.surface_subtle)
                .border(0.5, t.control_border)
                .child(build_textual_block(pane_idx, tab, block, true, None, t, pt)),
        );
    }
    let mut card_wrap = col().w_full();
    if cross_selected {
        card_wrap = card_wrap
            .radius(8.0)
            .fill(t.selection_bg.alpha(t.selection_bg.a * 0.35));
    }
    if !is_active && tab.editor.view_mode != ViewMode::Reading {
        card_wrap =
            card_wrap
                .cursor(t.interactive_cursor)
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    s.kb_editor_activate_block_at(pane_idx, &tab_id, bid, 0, tx);
                });
    }
    stack.child(card_wrap.child(preview_card))
}

// ============================================================================
// Live Wikilink Hover Preview Card
// ============================================================================

struct ResolvedPreview {
    title: String,
    rel_path: String,
    tags: Vec<String>,
    excerpt: String,
}

fn resolve_kb_note_preview(
    state: &DesktopState,
    kb_id: &KbId,
    raw_target: &str,
) -> Option<ResolvedPreview> {
    let base = raw_target
        .split('|')
        .next()
        .unwrap_or(raw_target)
        .split('#')
        .next()
        .unwrap_or(raw_target)
        .trim();
    if base.is_empty() {
        return None;
    }
    let base_no_md = strip_md_ext(base);
    let lower = base_no_md.to_lowercase();

    // Check cached embed preview first (has full body excerpt).
    if let Some(ep) = state
        .kb
        .embed_previews
        .get(&(kb_id.clone(), base.to_owned()))
        .or_else(|| {
            state
                .kb
                .embed_previews
                .get(&(kb_id.clone(), format!("{base_no_md}.md")))
        })
    {
        return Some(ResolvedPreview {
            title: ep.title.clone(),
            rel_path: ep.rel_path.clone(),
            tags: ep.tags.clone(),
            excerpt: ep.excerpt.clone(),
        });
    }

    // Check open tabs in memory (live unsaved body!).
    if let Some(open_tab) = state.kb.tabs.iter().find(|tb| {
        tb.kb_id == *kb_id
            && (strip_md_ext(&tb.rel_path).eq_ignore_ascii_case(base_no_md)
                || tb.title.eq_ignore_ascii_case(base_no_md)
                || strip_md_ext(&tb.rel_path)
                    .rsplit('/')
                    .next()
                    .is_some_and(|leaf| leaf.eq_ignore_ascii_case(base_no_md)))
    }) {
        let excerpt: String = open_tab
            .editor
            .current_body_markdown()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");
        return Some(ResolvedPreview {
            title: open_tab.title.clone(),
            rel_path: open_tab.rel_path.clone(),
            tags: open_tab.tags.clone(),
            excerpt: if excerpt.is_empty() {
                "（当前已打开的笔记）".into()
            } else {
                excerpt
            },
        });
    }

    // Check cached note summaries for this KB.
    if let Some(cache) = state.kb.caches.get(kb_id)
        && let Some(note) = cache.note_summaries.iter().find(|n| {
            let no_md = strip_md_ext(&n.rel_path);
            no_md.eq_ignore_ascii_case(base_no_md)
                || n.title.to_lowercase() == lower
                || n.aliases.iter().any(|a| a.to_lowercase() == lower)
                || no_md
                    .rsplit('/')
                    .next()
                    .is_some_and(|leaf| leaf.eq_ignore_ascii_case(base_no_md))
        })
    {
        return Some(ResolvedPreview {
            title: note.title.clone(),
            rel_path: note.rel_path.clone(),
            tags: note.tags.clone(),
            excerpt: format!(
                "{} 字 · {} 反链 · {} 出链 · 更新于 {}",
                note.word_count, note.backlink_count, note.outlink_count, note.updated_at
            ),
        });
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn build_live_link_hover_card(
    state: &DesktopState,
    tab: &KbTabState,
    link: &pigcode_kb::LinkRange,
    anchor_rect: [f32; 4],
    viewport_w: f32,
    viewport_h: f32,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let card_w = 320.0_f32;
    let x = anchor_rect[0].clamp(16.0, (viewport_w - card_w - 16.0).max(16.0));
    let below_y = anchor_rect[1] + anchor_rect[3] + 6.0;
    let y = if below_y + 132.0 > viewport_h {
        (anchor_rect[1] - 134.0).max(48.0)
    } else {
        below_y
    };

    use pigcode_kb::LinkKind;
    let kb_id = &tab.kb_id;
    let target = link.target.trim();
    let path_part = target.split(['|', '#']).next().unwrap_or("").trim();
    let modifier = if cfg!(target_os = "macos") {
        "⌘"
    } else {
        "Ctrl"
    };
    let target_path = state
        .kb
        .caches
        .get(kb_id)
        .filter(|_| {
            link.kind != LinkKind::Tag && !path_part.is_empty() && url::Url::parse(target).is_err()
        })
        .map(|cache| {
            if link.kind == LinkKind::External {
                super::links::resolve_markdown(cache, &tab.rel_path, path_part)
            } else {
                super::links::resolve(cache, path_part)
            }
        });
    let (title, path_line, tags, excerpt, hint) = if link.kind == LinkKind::Tag {
        (
            format!("#{target}"),
            String::new(),
            Vec::new(),
            "查找带有这个标签及其子标签的笔记".to_owned(),
            "搜索标签".to_owned(),
        )
    } else if target.starts_with('#') {
        (
            "当前笔记".to_owned(),
            tab.rel_path.clone(),
            Vec::new(),
            target.to_owned(),
            "跳到标题或段落".to_owned(),
        )
    } else if url::Url::parse(target).is_ok() {
        (
            "外部链接".to_owned(),
            target.to_owned(),
            Vec::new(),
            if target.starts_with("https://") {
                format!("按住 {modifier} 点击打开网页")
            } else {
                "仅支持直接打开 HTTPS 网页".to_owned()
            },
            "外部链接".to_owned(),
        )
    } else if target_path == Some(super::links::Target::Ambiguous) {
        (
            path_part.to_owned(),
            String::new(),
            Vec::new(),
            "有多篇同名笔记，点击后可按路径选择。".to_owned(),
            "选择笔记".to_owned(),
        )
    } else if let Some(super::links::Target::Unique(path)) = target_path
        && let Some(resolved) = resolve_kb_note_preview(state, kb_id, &path)
    {
        (
            resolved.title,
            resolved.rel_path,
            resolved.tags,
            resolved.excerpt,
            format!("点击打开 · 编辑段落内用 {modifier} 点击"),
        )
    } else if link.kind == LinkKind::External {
        (
            target.to_owned(),
            String::new(),
            Vec::new(),
            "没有找到对应的 Markdown 笔记。".to_owned(),
            "本地链接".to_owned(),
        )
    } else {
        (
            path_part.to_owned(),
            format!("{}.md", strip_md_ext(path_part)),
            Vec::new(),
            format!("笔记尚未创建。按住 {modifier} 点击可新建。"),
            "未创建的笔记".to_owned(),
        )
    };

    let mut tag_row = row().gap(4.0).center_y();
    for tg in tags.iter().take(4) {
        tag_row = tag_row.child(
            el().px(5.0)
                .py(1.5)
                .radius(4.0)
                .fill(t.tag_bg)
                .child(text(format!("#{tg}")).font(t.ty_small).color(t.tag_fg)),
        );
    }

    col()
        .key("kb-live-link-hover-card")
        .role("tooltip")
        .label(format!("双链悬浮预览 {title}"))
        .absolute(x, y)
        .w(card_w)
        .px(12.0)
        .py(10.0)
        .gap(5.0)
        .radius(8.0)
        .fill(t.surface_elevated)
        .border(0.5, t.control_border)
        .box_shadow(pt.overlay_shadow_ambient)
        .box_shadow(pt.overlay_shadow_key)
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(icon(&icons::LINK, 12.0).color(t.text_muted).a11y_hidden())
                .child(
                    text(title)
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .truncate()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        )
        .child(
            text(path_line)
                .font(t.ty_small)
                .color(t.text_muted)
                .truncate(),
        )
        .children((!tags.is_empty()).then_some(tag_row))
        .child(
            text(excerpt)
                .font(t.ty_caption)
                .color(t.text_secondary)
                .w_full()
                .wrap_anywhere(),
        )
        .child(
            text(hint)
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line(),
        )
}

fn block_a11y_label(kind: &BlockKind) -> &'static str {
    match kind {
        BlockKind::Heading { .. } => "标题编辑块",
        BlockKind::ListItem { task: Some(_), .. } => "任务列表项编辑块",
        BlockKind::ListItem { .. } => "列表项编辑块",
        BlockKind::Blockquote { .. } => "引用编辑块",
        BlockKind::Callout { .. } => "提示块编辑区",
        BlockKind::CodeFence { .. } => "代码块编辑区",
        BlockKind::Table { .. } => "表格源码编辑区",
        BlockKind::MathBlock { .. } => "公式块编辑区",
        BlockKind::MermaidBlock { .. } => "图表块编辑区",
        BlockKind::EmbedBlock { .. } => "嵌入块编辑区",
        BlockKind::ThematicBreak => "分隔线编辑区",
        BlockKind::Paragraph => "正文段落编辑块",
    }
}

// ============================================================================
// Document Coordinator Operations on DesktopState
// ============================================================================

impl KbNoteEditorState {
    // The rich table delegates to cell inputs. Its raw row exists only
    // when its source has been explicitly requested.
    pub(super) fn accepts_input(&self, id: BlockId) -> bool {
        self.view_mode != ViewMode::Reading
            && self.doc.block(id).is_some_and(|b| {
                !matches!(b.kind, BlockKind::Table { .. })
                    || self.view_mode == ViewMode::Source
                    || self.source_override_blocks.contains(&id)
            })
    }

    pub(super) fn visible_input(&self) -> Option<BlockId> {
        let id = self.active_block?;
        let index = self.doc.block_index(id)?;
        (self.visible_block_range.contains(&index)
            && self.accepts_input(id)
            && !self.is_cross_block_selection()
            && self.active_table_cell.is_none())
        .then_some(id)
    }
}

impl DesktopState {
    /// Marks `tab_id` dirty after a user edit, updating `dirty_since` for 500ms autosave
    /// and ensuring any newly added image/note embeds start loading.
    pub fn kb_mark_tab_dirty(&mut self, tab_id: &str) {
        self.kb_record_input();
        self.kb.pending_exit = None;
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.dirty = true;
            tb.reference = None;
            tb.close_after_ack = None;
            tb.dirty_since = Some(std::time::Instant::now());
            tb.save_error = None;
            let ed = &mut tb.editor;
            let previous = ed.derived_version;
            ed.derived_version = ed.doc.version();
            ed.find.update(&ed.doc, previous);
            if let Some(index) = ed.doc.single_block_edit_since(previous) {
                ed.outline_cache.edited_block(&ed.doc, previous, index);
                return;
            }
            if ed.derived_version != previous {
                ed.outline_cache.structure_changed(&ed.doc, previous);
            }
        }
        self.kb_ensure_tab_embeds_loaded(tab_id);
    }

    pub fn kb_editor_sync_active_to_doc(&mut self, tab_id: &str) -> bool {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return false;
        };
        let ed = &mut tb.editor;
        if ed.active_edit.preedit().is_some() {
            return false;
        }
        let Some(bid) = ed.active_block else {
            return false;
        };
        let Some(curr_raw) = ed.doc.block(bid).map(|b| b.raw.as_str()) else {
            return false;
        };
        if curr_raw == ed.active_edit.text {
            ed.selection = Some(DocSelection::new(
                DocPos::new(bid, ed.active_edit.anchor),
                DocPos::new(bid, ed.active_edit.focus),
            ));
            ed.refresh_frozen_projection();
            return false;
        }
        let prev_count = ed.doc.block_count();
        let caret = ed.active_edit.focus;
        if let Ok(new_pos) = ed
            .doc
            .replace_block_raw(bid, &ed.active_edit.text, Some(caret))
        {
            if ed.doc.block_count() != prev_count {
                ed.bump_structure();
            } else {
                ed.update_row_height_for_block(new_pos.block_id);
            }
            if new_pos.block_id != bid
                || ed
                    .doc
                    .block(new_pos.block_id)
                    .is_none_or(|b| b.raw != ed.active_edit.text)
            {
                ed.load_active_block_internal(
                    new_pos.block_id,
                    new_pos.utf8_offset,
                    new_pos.utf8_offset,
                );
            } else {
                ed.selection = Some(DocSelection::new(
                    DocPos::new(bid, ed.active_edit.anchor),
                    DocPos::new(bid, ed.active_edit.focus),
                ));
                ed.refresh_frozen_projection();
            }
            return true;
        }
        false
    }

    pub fn kb_editor_focus_block_from_doc(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        anchor: usize,
        focus: usize,
        tx: &mut Tx,
    ) {
        self.kb.active_pane = pane_idx;
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.editor.view_mode == ViewMode::Reading {
            return;
        }
        tb.editor
            .load_active_block_internal(block_id, anchor, focus);
        tb.editor.popup_active_idx = 0;
        tb.editor.hovered_link = None;
        tx.focus(active_input_key(pane_idx, tab_id, block_id), false);
        tx.instant();
    }

    pub fn kb_editor_activate_block_range(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        anchor: usize,
        focus: usize,
        tx: &mut Tx,
    ) {
        self.kb.active_pane = pane_idx;
        if self
            .kb
            .tab_by_id(tab_id)
            .is_none_or(|tb| tb.editor.view_mode == ViewMode::Reading)
        {
            return;
        }
        self.kb_editor_flush_table_cell(tab_id);
        let changed = self.kb_editor_sync_active_to_doc(tab_id);
        if changed {
            self.kb_mark_tab_dirty(tab_id);
        }
        self.kb_editor_focus_block_from_doc(pane_idx, tab_id, block_id, anchor, focus, tx);
    }

    pub fn kb_editor_activate_block_at(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        utf8_offset: usize,
        tx: &mut Tx,
    ) {
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.editor.preferred_visual_x = None;
            tb.editor.preferred_visual_col = None;
        }
        self.kb_editor_activate_block_range(
            pane_idx,
            tab_id,
            block_id,
            utf8_offset,
            utf8_offset,
            tx,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn kb_editor_inactive_pointer_down(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        window_x: f32,
        window_y: f32,
        shift: bool,
        cmd: bool,
        tx: &mut Tx,
    ) {
        self.kb.active_pane = pane_idx;
        let Some(tb) = self.kb.tab_by_id(tab_id) else {
            return;
        };
        if tb.editor.view_mode == ViewMode::Reading {
            return;
        }
        let text_key = block_text_key(pane_idx, tab_id, block_id);
        let tid = tab_id.to_owned();
        tx.text_offset_at(
            text_key,
            window_x,
            window_y,
            move |s: &mut DesktopState, disp_off, tx| {
                let Some(tb) = s.kb.tab_by_id(&tid) else {
                    return;
                };
                let Some(block) = tb.editor.doc.block(block_id).cloned() else {
                    return;
                };
                let view_mode = tb.editor.view_mode;
                let kb_id = tb.kb_id.clone();
                let prev_sel = tb.editor.selection;
                let pt = PigcodeTheme::build_with_appearance(
                    s.theme_mode.resolve_dark(false),
                    s.accent,
                    &s.appearance,
                );
                let kb_t = KbTheme::from_pigcode(&pt);
                let proj = tb.editor.projection_for_row(&block, false);
                let dec = to_rune_decorations(&block, &proj, view_mode, &kb_t, &pt);
                let authored_off = match disp_off {
                    Some(d) => dec.display_mapper.display_to_authored(&block.raw, d),
                    None => block.raw.len(),
                };

                if cmd
                    && let Some(link) = proj
                        .links
                        .iter()
                        .find(|l| l.range.contains_closed(authored_off))
                {
                    let action = if shift {
                        super::links::Action::Beside
                    } else {
                        super::links::Action::Follow
                    };
                    s.kb_follow_note_link(&kb_id, &link.target, pane_idx, link.kind, action);
                    return;
                }

                if shift && let Some(ps) = prev_sel {
                    s.kb_editor_set_doc_selection(
                        pane_idx,
                        &tid,
                        DocSelection::new(ps.anchor, DocPos::new(block_id, authored_off)),
                        tx,
                    );
                } else {
                    s.kb_editor_activate_block_at(pane_idx, &tid, block_id, authored_off, tx);
                    if let Some(tb) = s.kb.tab_by_id_mut(&tid) {
                        tb.editor.drag_anchor = Some(DocPos::new(block_id, authored_off));
                        tb.editor.drag_active = true;
                    }
                }
            },
        );
    }

    pub fn kb_editor_pointer_move(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        p: PointerEvent,
        tx: &mut Tx,
    ) {
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if !p.pressing {
            tb.editor.drag_active = false;
            tb.editor.drag_anchor = None;
            return;
        }
        if tb.editor.drag_anchor.is_none()
            && let Some(bid) = tb.editor.active_block
        {
            tb.editor.drag_anchor = Some(DocPos::new(bid, tb.editor.active_edit.anchor));
            tb.editor.drag_active = true;
        }
        let Some(anchor) = tb.editor.drag_anchor else {
            return;
        };
        let wy = p.window_y;
        let wx = p.window_x;
        let target_id = find_block_at_y(&tb.editor, wy);
        let Some(target_id) = target_id else {
            return;
        };
        if target_id == anchor.block_id && !tb.editor.is_cross_block_selection() {
            return;
        }
        let is_active_target = tb.editor.active_block == Some(target_id);
        let key = if is_active_target {
            active_input_key(pane_idx, tab_id, target_id)
        } else {
            block_text_key(pane_idx, tab_id, target_id)
        };
        let tid = tab_id.to_owned();
        tx.text_offset_at(key, wx, wy, move |s: &mut DesktopState, off, tx| {
            let Some(tb) = s.kb.tab_by_id(&tid) else {
                return;
            };
            let Some(block) = tb.editor.doc.block(target_id).cloned() else {
                return;
            };
            let view_mode = tb.editor.view_mode;
            let authored = match off {
                Some(raw_off) if is_active_target => clamp_to_char_boundary(&block.raw, raw_off),
                Some(disp_off) => {
                    let pt = PigcodeTheme::build_with_appearance(
                        s.theme_mode.resolve_dark(false),
                        s.accent,
                        &s.appearance,
                    );
                    let kb_t = KbTheme::from_pigcode(&pt);
                    let proj = tb.editor.projection_for_row(&block, false);
                    let dec = to_rune_decorations(&block, &proj, view_mode, &kb_t, &pt);
                    dec.display_mapper.display_to_authored(&block.raw, disp_off)
                }
                None => {
                    let a_idx = tb.editor.doc.block_index(anchor.block_id).unwrap_or(0);
                    let t_idx = tb.editor.doc.block_index(target_id).unwrap_or(0);
                    if t_idx >= a_idx { block.raw.len() } else { 0 }
                }
            };
            s.kb_editor_set_doc_selection(
                pane_idx,
                &tid,
                DocSelection::new(anchor, DocPos::new(target_id, authored)),
                tx,
            );
        });
    }

    pub fn kb_editor_set_doc_selection(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        sel: DocSelection,
        tx: &mut Tx,
    ) {
        self.kb.active_pane = pane_idx;
        if sel.anchor.block_id == sel.focus.block_id {
            let bid = sel.focus.block_id;
            let need_load = self
                .kb
                .tab_by_id(tab_id)
                .is_some_and(|tb| tb.editor.active_block != Some(bid));
            if need_load {
                if self.kb_editor_sync_active_to_doc(tab_id) {
                    self.kb_mark_tab_dirty(tab_id);
                }
                if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                    tb.editor.load_active_block_internal(
                        bid,
                        sel.anchor.utf8_offset,
                        sel.focus.utf8_offset,
                    );
                }
            } else if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                let len = tb.editor.active_edit.text.len();
                tb.editor.active_edit.anchor = clamp_to_char_boundary(
                    &tb.editor.active_edit.text,
                    sel.anchor.utf8_offset.min(len),
                );
                tb.editor.active_edit.focus = clamp_to_char_boundary(
                    &tb.editor.active_edit.text,
                    sel.focus.utf8_offset.min(len),
                );
            }
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.selection = Some(sel);
                tb.editor.refresh_frozen_projection();
                if tb.editor.view_mode != ViewMode::Reading {
                    tx.focus(active_input_key(pane_idx, tab_id, bid), false);
                }
            }
        } else {
            if self.kb_editor_sync_active_to_doc(tab_id) {
                self.kb_mark_tab_dirty(tab_id);
            }
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.selection = Some(sel);
                tb.editor.active_edit.focused = false;
                tb.editor.active_block = None;
                tb.editor.refresh_frozen_projection();
            }
            tx.focus("kb-workspace-root", false);
        }
    }

    pub fn kb_editor_on_input_change(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) {
        self.kb.active_pane = pane_idx;
        let Some(tab) = self.kb.tab_by_id(tab_id) else {
            return;
        };
        if tab.editor.active_edit.preedit().is_some() {
            self.kb_record_input();
            return;
        }
        let prev_block = tab.editor.active_block;
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.editor.preferred_visual_x = None;
            tb.editor.preferred_visual_col = None;
        }
        let changed = self.kb_editor_sync_active_to_doc(tab_id);
        if changed {
            self.kb_mark_tab_dirty(tab_id);
        }
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            tb.editor.popup_armed = true;
        }
        self.kb_sync_completion_after_change(pane_idx, tab_id);
        let next_block = self
            .kb
            .tab_by_id(tab_id)
            .and_then(|tb| tb.editor.active_block);
        if next_block != prev_block
            && let Some(new_bid) = next_block
        {
            tx.focus(active_input_key(pane_idx, tab_id, new_bid), false);
        }
    }

    pub fn kb_editor_on_input_selection(&mut self, pane_idx: usize, tab_id: &str, _tx: &mut Tx) {
        self.kb.active_pane = pane_idx;
        let mut should_sync_popup = false;
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && let Some(bid) = tb.editor.active_block
        {
            let selection = DocSelection::new(
                DocPos::new(bid, tb.editor.active_edit.anchor),
                DocPos::new(bid, tb.editor.active_edit.focus),
            );
            // Rune reports a caret move immediately after the text change.
            // The preceding handler already synchronized this selection,
            // projection and completion menu. Standalone moves still run.
            if tb.editor.selection == Some(selection) {
                return;
            }
            tb.editor.selection = Some(selection);
            if tb.editor.active_edit.preedit().is_none() {
                tb.editor.refresh_frozen_projection();
                should_sync_popup = true;
            }
        }
        if should_sync_popup {
            self.kb_sync_completion_after_change(pane_idx, tab_id);
        }
    }

    fn kb_sync_completion_after_change(&mut self, pane_idx: usize, tab_id: &str) {
        let trigger_info = self.kb.tab_by_id(tab_id).and_then(|tb| {
            active_completion_trigger(&tb.editor)
                .map(|(_, tr)| (tb.host_id.clone(), tb.kb_id.clone(), tr))
        });

        let Some((host_id, kb_id, trigger)) = trigger_info else {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.popup_armed = false;
                tb.editor.popup_active_idx = 0;
                if let Some((d_bid, d_start)) = tb.editor.popup_dismissed_at
                    && (tb.editor.active_block != Some(d_bid)
                        || tb.editor.active_edit.focus <= d_start)
                {
                    tb.editor.popup_dismissed_at = None;
                }
            }
            return;
        };

        // Fire live `kb.search` when `[[` query changes so candidates come from live host FTS5!
        if trigger.kind == CompletionKind::Wikilink {
            let need_query = self
                .kb
                .tab_by_id(tab_id)
                .is_some_and(|tb| tb.editor.last_wiki_query != trigger.query);
            if need_query {
                let search_gen = if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                    tb.editor.last_wiki_query = trigger.query.clone();
                    tb.editor.wiki_search_gen = tb.editor.wiki_search_gen.saturating_add(1);
                    tb.editor.wiki_search_gen
                } else {
                    0
                };
                self.kb_dispatch_wikilink_search(
                    host_id,
                    kb_id,
                    trigger.query.clone(),
                    pane_idx,
                    search_gen,
                );
            }
        }

        let item_count = completion_candidates_for_tab(self, tab_id).len();
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            if item_count == 0 {
                tb.editor.popup_active_idx = 0;
            } else if tb.editor.popup_active_idx >= item_count {
                tb.editor.popup_active_idx = item_count - 1;
            }
        }
    }

    pub fn kb_accept_completion_candidate(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        idx: usize,
        tx: &mut Tx,
    ) -> bool {
        let Some((bid, trigger)) = self
            .kb
            .tab_by_id(tab_id)
            .and_then(|tb| active_completion_trigger(&tb.editor))
        else {
            return false;
        };
        let items = completion_candidates_for_tab(self, tab_id);
        let Some(item) = items.get(idx).cloned() else {
            return false;
        };

        // A template creates a new note. Remove its command through the
        // ordinary edit path so the active input and document stay in sync.
        let template = item.id.strip_prefix("kb-tpl:");
        let insert = if template.is_some() {
            String::new()
        } else if item.is_wikilink {
            format!("{} ", item.insert_text)
        } else {
            item.insert_text.clone()
        };

        let sel = DocSelection::new(
            DocPos::new(bid, trigger.replace_range.start),
            DocPos::new(bid, trigger.replace_range.end),
        );
        let new_pos = self
            .kb
            .tab_by_id_mut(tab_id)
            .and_then(|tb| tb.editor.doc.replace_selection(sel, &insert).ok());

        if let Some(pos) = new_pos {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.popup_armed = false;
                tb.editor.popup_active_idx = 0;
                tb.editor.popup_dismissed_at = None;
                tb.editor.bump_structure();
                tb.editor.preferred_visual_x = None;
                tb.editor.preferred_visual_col = None;
            }
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_focus_block_from_doc(
                pane_idx,
                tab_id,
                pos.block_id,
                pos.utf8_offset,
                pos.utf8_offset,
                tx,
            );
            if let Some(slug) = template {
                self.kb_apply_template_slug(slug, pane_idx);
            }
            return true;
        }
        false
    }

    pub fn kb_editor_set_view_mode(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        next: ViewMode,
        tx: &mut Tx,
    ) {
        if self
            .kb
            .tab_by_id(tab_id)
            .is_none_or(|tb| tb.editor.view_mode == next)
        {
            return;
        }
        if !self.kb_finish_property_inputs(tab_id) {
            return;
        }
        self.kb_editor_flush_table_cell(tab_id);
        if self.kb_editor_sync_active_to_doc(tab_id) {
            self.kb_mark_tab_dirty(tab_id);
        }
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let ed = &mut tb.editor;
        let anchor_idx = ed
            .visible_block_range
            .start
            .min(ed.doc.block_count().saturating_sub(1));
        let anchor_block_id = ed
            .doc
            .block_by_index(anchor_idx)
            .map(|b| b.id)
            .unwrap_or(BlockId(1));
        let anchor_top = ed
            .block_rects
            .get(&anchor_block_id)
            .map_or(0.0, |r| (r[1] - ed.viewport_rect[1]).clamp(-200.0, 200.0));

        tb.reference = None;
        ed.view_mode = next;
        ed.hovered_link = None;
        ed.bump_structure();

        if next == ViewMode::Reading {
            ed.active_edit.focused = false;
            ed.active_block = None;
            tx.blur();
        } else if let Some(bid) = ed.active_block {
            ed.active_edit.focused = true;
            tx.focus(active_input_key(pane_idx, tab_id, bid), false);
        }
        ed.refresh_frozen_projection();

        tx.scroll_key_to(
            block_row_key(pane_idx, tab_id, anchor_block_id),
            anchor_top.max(0.0),
        );
        tx.instant();
    }

    pub fn kb_editor_toggle_task(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        tx: &mut Tx,
    ) {
        self.kb_focus_pane(pane_idx);
        tx.focus("kb-workspace-root", false);
        self.kb_editor_flush_table_cell(tab_id);
        let synced = self.kb_editor_sync_active_to_doc(tab_id);
        let toggled = self
            .kb
            .tab_by_id_mut(tab_id)
            .is_some_and(|tb| tb.editor.doc.toggle_task_checkbox(block_id).is_ok());
        if toggled || synced {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                if tb.editor.active_block == Some(block_id)
                    && let Some(b) = tb.editor.doc.block(block_id)
                {
                    let len = b.raw.len();
                    tb.editor.active_edit.replace_text(b.raw.clone());
                    tb.editor.active_edit.anchor =
                        clamp_to_char_boundary(&b.raw, tb.editor.active_edit.anchor.min(len));
                    tb.editor.active_edit.focus =
                        clamp_to_char_boundary(&b.raw, tb.editor.active_edit.focus.min(len));
                }
                tb.editor.update_row_height_for_block(block_id);
                tb.editor.refresh_frozen_projection();
            }
            self.kb_mark_tab_dirty(tab_id);
            tx.instant();
        }
    }

    pub fn kb_editor_toggle_table_source(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        tx: &mut Tx,
    ) {
        self.kb_editor_flush_table_cell(tab_id);
        let entering_source = if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
            let entering = !tb.editor.source_override_blocks.remove(&block_id);
            if entering {
                tb.editor.source_override_blocks.insert(block_id);
            }
            tb.editor.bump_structure();
            entering
        } else {
            false
        };
        if entering_source {
            self.kb_editor_activate_block_at(pane_idx, tab_id, block_id, 0, tx);
        }
    }

    pub fn kb_editor_begin_table_cell(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        row_index: Option<usize>,
        col_index: usize,
        tx: &mut Tx,
    ) {
        self.kb.active_pane = pane_idx;
        self.kb_editor_flush_table_cell(tab_id);
        if self.kb_editor_sync_active_to_doc(tab_id) {
            self.kb_mark_tab_dirty(tab_id);
        }
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        if tb.editor.view_mode == ViewMode::Reading {
            return;
        }
        let cell_text = tb.editor.doc.block(block_id).and_then(|b| match &b.kind {
            BlockKind::Table { table } => match row_index {
                None => table.header.get(col_index).map(|c| c.text.clone()),
                Some(r) => table
                    .rows
                    .get(r)
                    .and_then(|row| row.get(col_index))
                    .map(|c| c.text.clone()),
            },
            _ => None,
        });
        let Some(text_val) = cell_text else {
            return;
        };
        let mut edit = TextEdit::default();
        edit.replace_text(text_val);
        edit.set_caret(edit.text.len());
        edit.focused = true;
        tb.editor.active_block = None;
        tb.editor.active_table_cell = Some(KbActiveTableCell {
            block_id,
            row_index,
            col_index,
            edit,
        });
        tx.focus(
            table_cell_key(pane_idx, tab_id, block_id, row_index, col_index),
            false,
        );
        tx.instant();
    }

    pub fn kb_editor_flush_table_cell(&mut self, tab_id: &str) {
        let updated = if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && let Some(cell) = tb.editor.active_table_cell.clone()
        {
            let prev = tb
                .editor
                .doc
                .block(cell.block_id)
                .and_then(|b| match &b.kind {
                    BlockKind::Table { table } => match cell.row_index {
                        None => table.header.get(cell.col_index).map(|c| c.text.clone()),
                        Some(r) => table
                            .rows
                            .get(r)
                            .and_then(|row| row.get(cell.col_index))
                            .map(|c| c.text.clone()),
                    },
                    _ => None,
                });
            if prev.as_deref() != Some(cell.edit.text.as_str())
                && tb
                    .editor
                    .doc
                    .update_table_cell(
                        cell.block_id,
                        cell.row_index,
                        cell.col_index,
                        &cell.edit.text,
                    )
                    .is_ok()
            {
                tb.editor.update_row_height_for_block(cell.block_id);
                true
            } else {
                false
            }
        } else {
            false
        };
        if updated {
            self.kb_mark_tab_dirty(tab_id);
        }
    }

    pub fn kb_editor_advance_table_cell(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        forward: bool,
        tx: &mut Tx,
    ) {
        let Some(curr) = self
            .kb
            .tab_by_id(tab_id)
            .and_then(|tb| tb.editor.active_table_cell.clone())
        else {
            return;
        };
        self.kb_editor_flush_table_cell(tab_id);
        let dims = self
            .kb
            .tab_by_id(tab_id)
            .and_then(|tb| tb.editor.doc.block(curr.block_id))
            .and_then(|b| match &b.kind {
                BlockKind::Table { table } => {
                    Some((table.header.len().max(1), 1 + table.rows.len()))
                }
                _ => None,
            });
        let Some((cols, total_rows)) = dims else {
            return;
        };
        let linear_row = curr.row_index.map_or(0, |r| r + 1);
        let idx = linear_row * cols + curr.col_index;
        let total = total_rows * cols;
        let next = if forward {
            idx + 1
        } else if idx > 0 {
            idx - 1
        } else {
            total
        };
        if next >= total {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.active_table_cell = None;
            }
            tx.blur();
            return;
        }
        let next_row = next / cols;
        let next_col = next % cols;
        let next_row_opt = if next_row == 0 {
            None
        } else {
            Some(next_row - 1)
        };
        self.kb_editor_begin_table_cell(
            pane_idx,
            tab_id,
            curr.block_id,
            next_row_opt,
            next_col,
            tx,
        );
    }

    pub fn kb_editor_on_link_click(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        block_id: BlockId,
        link: &pigcode_kb::LinkRange,
        tx: &mut Tx,
    ) {
        let Some((kb_id, view_mode, is_active)) = self.kb.tab_by_id(tab_id).map(|tb| {
            (
                tb.kb_id.clone(),
                tb.editor.view_mode,
                tb.editor.active_block == Some(block_id),
            )
        }) else {
            return;
        };
        let explicit = tx.mods().cmd || tx.mods().ctrl || view_mode == ViewMode::Reading;
        let preview =
            !is_active && view_mode == ViewMode::LivePreview && !tx.mods().shift && !tx.mods().alt;
        let action = if (tx.mods().cmd || tx.mods().ctrl) && tx.mods().shift {
            super::links::Action::Beside
        } else if explicit {
            super::links::Action::Follow
        } else {
            super::links::Action::Preview
        };
        if (explicit || preview)
            && self.kb_follow_note_link(&kb_id, &link.target, pane_idx, link.kind, action)
        {
            return;
        }
        if let Some(p) = tx.press_point()
            && !is_active
        {
            self.kb_editor_inactive_pointer_down(
                pane_idx,
                tab_id,
                block_id,
                p.window_x,
                p.window_y,
                tx.mods().shift,
                false,
                tx,
            );
            return;
        }
        let resolved_off = self.kb.tab_by_id(tab_id).and_then(|tb| {
            let block = tb.editor.doc.block(block_id)?;
            let raw_slice = block
                .raw
                .get(link.range.start..link.range.end)
                .unwrap_or("");
            let delta = if raw_slice.starts_with("![[") {
                3
            } else if raw_slice.starts_with("[[") {
                2
            } else if raw_slice.starts_with('[') {
                1
            } else {
                0
            };
            Some(clamp_to_char_boundary(
                &block.raw,
                (link.range.start + delta).min(link.range.end),
            ))
        });
        self.kb_editor_activate_block_at(pane_idx, tab_id, block_id, resolved_off.unwrap_or(0), tx);
    }

    pub fn kb_editor_undo(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) {
        self.kb_editor_history(pane_idx, tab_id, false, tx);
    }

    pub fn kb_editor_redo(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) {
        self.kb_editor_history(pane_idx, tab_id, true, tx);
    }

    fn kb_editor_history(&mut self, pane_idx: usize, tab_id: &str, redo: bool, tx: &mut Tx) {
        if self.kb.tab_by_id(tab_id).is_none_or(|tb| {
            tb.editor.view_mode == ViewMode::Reading
                || tb.editor.active_edit.preedit().is_some()
                || tb
                    .editor
                    .active_table_cell
                    .as_ref()
                    .is_some_and(|c| c.edit.preedit().is_some())
        }) {
            return;
        }
        self.kb_editor_flush_table_cell(tab_id);
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let Some(tb) = self.kb.tab_by_id_mut(tab_id) else {
            return;
        };
        let ed = &mut tb.editor;
        let restored = if redo { ed.doc.redo() } else { ed.doc.undo() };
        if let Some(sel) = restored {
            // Undo preserves block IDs. Drop the old TextEdit before routing
            // selection, otherwise the next save replays the removed bytes.
            ed.active_block = None;
            ed.active_edit = Default::default();
            ed.active_table_cell = None;
            ed.popup_armed = false;
            ed.bump_structure();
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_set_doc_selection(pane_idx, tab_id, sel, tx);
            // Undo can restore a paragraph thousands of rows from the current
            // viewport. Mount it before handing back focus. A missing input
            // otherwise falls through to the editable filename.
            if let Some(tab) = self.kb.tab_by_id(tab_id) {
                let ed = &tab.editor;
                let bid = sel.focus.block_id;
                if ed
                    .doc
                    .block_index(bid)
                    .is_some_and(|row| !ed.visible_block_range.contains(&row))
                {
                    tx.scroll_center_in_instant(
                        format!("kb-p{pane_idx}-{tab_id}-viewport"),
                        block_row_key(pane_idx, tab_id, bid),
                    );
                }
                if ed.active_block == Some(bid) && ed.accepts_input(bid) {
                    tx.focus_when_shown(active_input_key(pane_idx, tab_id, bid), false);
                } else {
                    tx.focus("kb-workspace-root", false);
                }
            }
            tx.instant();
        }
    }

    /// Rune routes a paste to the application root once a multi-block
    /// selection has transferred focus out of the inline text input.
    pub fn kb_paste_selection(&mut self, text: &str, tx: &mut Tx) -> bool {
        if text.is_empty()
            || tx.focused() != Some("kb-workspace-root")
            || self.kb.settings_open
            || self.kb.manage_modal.is_some()
        {
            return false;
        }
        let Some(tab) = self.kb.focused_tab().filter(|tab| {
            tab.editor.view_mode != ViewMode::Reading && tab.editor.is_cross_block_selection()
        }) else {
            return false;
        };
        let id = tab.id.clone();
        self.kb_editor_replace_selection(self.kb.active_pane, &id, text, tx);
        true
    }

    pub fn kb_editor_select_all(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) {
        if self.kb_editor_sync_active_to_doc(tab_id) {
            self.kb_mark_tab_dirty(tab_id);
        }
        if let Some(all) = self
            .kb
            .tab_by_id(tab_id)
            .map(|tb| tb.editor.doc.select_all())
        {
            self.kb_editor_set_doc_selection(pane_idx, tab_id, all, tx);
        }
    }

    pub fn kb_editor_copy_selection(&mut self, tab_id: &str, tx: &mut Tx) -> Option<String> {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let tb = self.kb.tab_by_id_mut(tab_id)?;
        let sel = tb.editor.selection?;
        if sel.is_collapsed() {
            return None;
        }
        let md = tb.editor.doc.extract_markdown(sel)?;
        tx.copy(md.clone());
        tb.editor.last_copied_markdown = Some(md.clone());
        Some(md)
    }

    pub fn kb_editor_replace_selection(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        replacement: &str,
        tx: &mut Tx,
    ) {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let res = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            if tb.editor.view_mode == ViewMode::Reading {
                return None;
            }
            let sel = tb.editor.selection?;
            tb.editor.doc.replace_selection(sel, replacement).ok()
        });
        if let Some(pos) = res {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.bump_structure();
                tb.editor.preferred_visual_x = None;
                tb.editor.preferred_visual_col = None;
            }
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_focus_block_from_doc(
                pane_idx,
                tab_id,
                pos.block_id,
                pos.utf8_offset,
                pos.utf8_offset,
                tx,
            );
        }
    }

    pub fn kb_editor_split_block(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let res = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            if tb.editor.view_mode == ViewMode::Reading {
                return None;
            }
            let bid = tb.editor.active_block?;
            let sel = tb.editor.selection.unwrap_or_else(|| {
                DocSelection::collapsed(DocPos::new(bid, tb.editor.active_edit.focus))
            });
            if sel.is_collapsed() {
                tb.editor.doc.split_block(sel.focus).ok()
            } else {
                tb.editor.doc.replace_selection(sel, "\n").ok()
            }
        });
        if let Some(pos) = res {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.bump_structure();
            }
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_focus_block_from_doc(
                pane_idx,
                tab_id,
                pos.block_id,
                pos.utf8_offset,
                pos.utf8_offset,
                tx,
            );
        }
    }

    pub fn kb_editor_merge_previous(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) -> bool {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let res = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            let bid = tb.editor.active_block?;
            tb.editor.doc.merge_with_previous(bid).ok().flatten()
        });
        if let Some(pos) = res {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.bump_structure();
            }
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_focus_block_from_doc(
                pane_idx,
                tab_id,
                pos.block_id,
                pos.utf8_offset,
                pos.utf8_offset,
                tx,
            );
            return true;
        }
        false
    }

    pub fn kb_editor_merge_next(&mut self, pane_idx: usize, tab_id: &str, tx: &mut Tx) -> bool {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let res = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            let bid = tb.editor.active_block?;
            let idx = tb.editor.doc.block_index(bid)?;
            let next_id = tb.editor.doc.block_by_index(idx + 1)?.id;
            tb.editor.doc.merge_with_previous(next_id).ok().flatten()
        });
        if let Some(pos) = res {
            if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                tb.editor.bump_structure();
            }
            self.kb_mark_tab_dirty(tab_id);
            self.kb_editor_focus_block_from_doc(
                pane_idx,
                tab_id,
                pos.block_id,
                pos.utf8_offset,
                pos.utf8_offset,
                tx,
            );
            return true;
        }
        false
    }

    pub fn kb_editor_move_vertical(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        dir: isize,
        extend_selection: bool,
        tx: &mut Tx,
    ) -> bool {
        let _ = self.kb_editor_sync_active_to_doc(tab_id);
        let next_sel = self.kb.tab_by_id_mut(tab_id).and_then(|tb| {
            let ed = &mut tb.editor;
            let focus_pos = ed.selection.map(|sel| sel.focus).or_else(|| {
                ed.active_block
                    .map(|bid| DocPos::new(bid, ed.active_edit.focus))
            })?;
            let cur_idx = ed.doc.block_index(focus_pos.block_id)?;
            let target_idx = cur_idx.checked_add_signed(dir)?;
            let target_block = ed.doc.block_by_index(target_idx)?;
            let cur_block = ed.doc.block(focus_pos.block_id)?;
            let target_col = ed
                .preferred_visual_col
                .unwrap_or_else(|| visual_col_on_line(&cur_block.raw, focus_pos.utf8_offset));
            ed.preferred_visual_col = Some(target_col);
            let target_off = if dir > 0 {
                byte_offset_on_first_line_for_col(&target_block.raw, target_col)
            } else {
                byte_offset_on_last_line_for_col(&target_block.raw, target_col)
            };
            let new_focus = DocPos::new(target_block.id, target_off);
            let anchor = if extend_selection {
                ed.selection.map_or(focus_pos, |sel| sel.anchor)
            } else {
                new_focus
            };
            Some(DocSelection::new(anchor, new_focus))
        });
        if let Some(sel) = next_sel {
            self.kb_editor_set_doc_selection(pane_idx, tab_id, sel, tx);
            return true;
        }
        false
    }

    pub fn kb_handle_active_input_key(
        &mut self,
        pane_idx: usize,
        tab_id: &str,
        ev: &KeyEvent,
        tx: &mut Tx,
    ) -> bool {
        // 1. LP-1 Preedit freeze guard
        if let Some(tb) = self.kb.tab_by_id_mut(tab_id)
            && tb.editor.active_edit.preedit().is_some()
        {
            if matches!(
                ev.key,
                Key::Enter | Key::Escape | Key::Up | Key::Down | Key::Tab
            ) {
                tb.editor.preedit_blocked_keys += 1;
                return true;
            }
            return false;
        }

        let primary = ev.mods.cmd || ev.mods.ctrl;

        // 2. Editor shortcuts (`⌘S`, `⌘1/2/3`, `⌘Z/⇧⌘Z`, `⌘A`)
        if primary && !ev.mods.alt {
            match ev.key {
                Key::Command('s') | Key::Command('S') => {
                    self.kb_save_tab_now(tab_id);
                    return true;
                }
                Key::Command('1') => {
                    self.kb_editor_set_view_mode(pane_idx, tab_id, ViewMode::LivePreview, tx);
                    return true;
                }
                Key::Command('2') => {
                    self.kb_editor_set_view_mode(pane_idx, tab_id, ViewMode::Source, tx);
                    return true;
                }
                Key::Command('3') => {
                    self.kb_editor_set_view_mode(pane_idx, tab_id, ViewMode::Reading, tx);
                    return true;
                }
                Key::Command('z') | Key::Command('Z') => {
                    if ev.mods.shift {
                        self.kb_editor_redo(pane_idx, tab_id, tx);
                    } else {
                        self.kb_editor_undo(pane_idx, tab_id, tx);
                    }
                    return true;
                }
                Key::Command('y') | Key::Command('Y') => {
                    self.kb_editor_redo(pane_idx, tab_id, tx);
                    return true;
                }
                Key::Command('a') | Key::Command('A') => {
                    self.kb_editor_select_all(pane_idx, tab_id, tx);
                    return true;
                }
                _ => {}
            }
        }

        // 3. Completion popup navigation
        let has_popup = self
            .kb
            .tab_by_id(tab_id)
            .and_then(|tb| active_completion_trigger(&tb.editor))
            .is_some();
        if has_popup {
            let items = completion_candidates_for_tab(self, tab_id);
            match ev.key {
                Key::Down if !items.is_empty() => {
                    if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                        tb.editor.popup_active_idx = (tb.editor.popup_active_idx + 1) % items.len();
                    }
                    return true;
                }
                Key::Up if !items.is_empty() => {
                    if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                        tb.editor.popup_active_idx = if tb.editor.popup_active_idx == 0 {
                            items.len() - 1
                        } else {
                            tb.editor.popup_active_idx - 1
                        };
                    }
                    return true;
                }
                Key::Enter | Key::Tab if !items.is_empty() => {
                    let active_idx = self
                        .kb
                        .tab_by_id(tab_id)
                        .map_or(0, |tb| tb.editor.popup_active_idx);
                    return self.kb_accept_completion_candidate(pane_idx, tab_id, active_idx, tx);
                }
                Key::Escape => {
                    if let Some(tb) = self.kb.tab_by_id_mut(tab_id) {
                        if let Some((bid, tr)) = active_completion_trigger(&tb.editor) {
                            tb.editor.popup_dismissed_at = Some((bid, tr.replace_range.start));
                        }
                        tb.editor.popup_armed = false;
                    }
                    return true;
                }
                _ => {}
            }
        }

        // 4. Block split / merge / vertical cross-block nav
        let Some((bid, is_multiline, anchor, focus, text_len, at_top_fallback, at_bot_fallback)) =
            self.kb.tab_by_id(tab_id).and_then(|tb| {
                let bid = tb.editor.active_block?;
                let multiline = tb.editor.doc.block(bid).is_some_and(|b| {
                    matches!(
                        b.kind,
                        BlockKind::CodeFence { .. }
                            | BlockKind::MermaidBlock { .. }
                            | BlockKind::MathBlock { .. }
                            | BlockKind::Callout { .. }
                            | BlockKind::Table { .. }
                    )
                });
                let f = tb
                    .editor
                    .active_edit
                    .focus
                    .min(tb.editor.active_edit.text.len());
                let top_fb = !tb.editor.active_edit.text[..f].contains('\n');
                let bot_fb = !tb.editor.active_edit.text[f..].contains('\n');
                Some((
                    bid,
                    multiline,
                    tb.editor.active_edit.anchor,
                    tb.editor.active_edit.focus,
                    tb.editor.active_edit.text.len(),
                    top_fb,
                    bot_fb,
                ))
            })
        else {
            return false;
        };

        let input_key = active_input_key(pane_idx, tab_id, bid);
        match ev.key {
            Key::Enter if !primary && !ev.mods.alt => {
                if !is_multiline && !ev.mods.shift {
                    self.kb_editor_split_block(pane_idx, tab_id, tx);
                    return true;
                }
            }
            Key::Backspace if !primary && !ev.mods.alt && anchor == 0 && focus == 0 => {
                return self.kb_editor_merge_previous(pane_idx, tab_id, tx);
            }
            Key::Delete if !primary && !ev.mods.alt && anchor == text_len && focus == text_len => {
                return self.kb_editor_merge_next(pane_idx, tab_id, tx);
            }
            Key::Up if !primary && !ev.mods.alt => {
                let at_top = tx
                    .input_at_visual_edge(&input_key, true)
                    .unwrap_or(at_top_fallback);
                if at_top {
                    return self.kb_editor_move_vertical(pane_idx, tab_id, -1, ev.mods.shift, tx);
                }
            }
            Key::Down if !primary && !ev.mods.alt => {
                let at_bottom = tx
                    .input_at_visual_edge(&input_key, false)
                    .unwrap_or(at_bot_fallback);
                if at_bottom {
                    return self.kb_editor_move_vertical(pane_idx, tab_id, 1, ev.mods.shift, tx);
                }
            }
            _ => {}
        }

        false
    }

    /// Handles document-level keyboard shortcuts when cross-block selection is active or no
    /// text input has focus inside the KB workspace.
    pub fn kb_handle_document_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if self.kb.settings_open || self.kb.manage_modal.is_some() || self.kb.quick_switcher.open {
            return false;
        }
        let pane_idx = self.kb.active_pane;
        let Some(tab_id) = self.kb.pane_active_tab(pane_idx).map(|tb| tb.id.clone()) else {
            return false;
        };

        let (is_note, composing, has_table_cell, is_cross) =
            self.kb
                .tab_by_id(&tab_id)
                .map_or((false, false, false, false), |tb| {
                    (
                        tb.kind == crate::ui::kb::state::KbTabKind::Note,
                        tb.editor.active_edit.preedit().is_some(),
                        tb.editor.active_table_cell.is_some(),
                        tb.editor.is_cross_block_selection(),
                    )
                });
        if !is_note || composing {
            return false;
        }
        let primary = ev.mods.cmd || ev.mods.ctrl;
        if has_table_cell {
            if primary && matches!(ev.key, Key::Command('s') | Key::Command('S')) {
                self.kb_editor_flush_table_cell(&tab_id);
                self.kb_save_tab_now(&tab_id);
                return true;
            }
            return false;
        }
        if tx.text_focused() {
            return false;
        }

        if primary && !ev.mods.alt {
            match ev.key {
                Key::Command('s') | Key::Command('S') => {
                    self.kb_save_tab_now(&tab_id);
                    return true;
                }
                Key::Command('1') => {
                    self.kb_editor_set_view_mode(pane_idx, &tab_id, ViewMode::LivePreview, tx);
                    return true;
                }
                Key::Command('2') => {
                    self.kb_editor_set_view_mode(pane_idx, &tab_id, ViewMode::Source, tx);
                    return true;
                }
                Key::Command('3') => {
                    self.kb_editor_set_view_mode(pane_idx, &tab_id, ViewMode::Reading, tx);
                    return true;
                }
                Key::Command('a') | Key::Command('A') => {
                    self.kb_editor_select_all(pane_idx, &tab_id, tx);
                    return true;
                }
                Key::Command('c') | Key::Command('C') => {
                    return self.kb_editor_copy_selection(&tab_id, tx).is_some();
                }
                Key::Command('x') | Key::Command('X') => {
                    if self.kb_editor_copy_selection(&tab_id, tx).is_some() {
                        self.kb_editor_replace_selection(pane_idx, &tab_id, "", tx);
                        return true;
                    }
                    return false;
                }
                Key::Command('z') | Key::Command('Z') => {
                    if ev.mods.shift {
                        self.kb_editor_redo(pane_idx, &tab_id, tx);
                    } else {
                        self.kb_editor_undo(pane_idx, &tab_id, tx);
                    }
                    return true;
                }
                _ => {}
            }
        }

        if is_cross {
            match &ev.key {
                Key::Backspace | Key::Delete => {
                    self.kb_editor_replace_selection(pane_idx, &tab_id, "", tx);
                    return true;
                }
                Key::Enter => {
                    self.kb_editor_replace_selection(pane_idx, &tab_id, "\n", tx);
                    return true;
                }
                Key::Text(txt) if !primary && !ev.mods.alt => {
                    let owned = txt.clone();
                    self.kb_editor_replace_selection(pane_idx, &tab_id, &owned, tx);
                    return true;
                }
                Key::Escape => {
                    if let Some(sel) = self
                        .kb
                        .tab_by_id(&tab_id)
                        .and_then(|tb| tb.editor.selection)
                    {
                        self.kb_editor_activate_block_at(
                            pane_idx,
                            &tab_id,
                            sel.focus.block_id,
                            sel.focus.utf8_offset,
                            tx,
                        );
                    }
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

fn find_block_at_y(ed: &KbNoteEditorState, wy: f32) -> Option<BlockId> {
    let mut best_inside: Option<BlockId> = None;
    let mut best_nearest: Option<(BlockId, f32)> = None;
    for index in ed.visible_block_range.clone() {
        let Some(id) = ed.doc.block_by_index(index).map(|b| b.id) else {
            continue;
        };
        let Some(&r) = ed.block_rects.get(&id) else {
            continue;
        };
        let top = r[1];
        let bot = r[1] + r[3];
        if wy >= top && wy <= bot {
            best_inside = Some(id);
            break;
        }
        let dist = if wy < top { top - wy } else { wy - bot };
        if best_nearest.is_none_or(|(_, d)| dist < d) {
            best_nearest = Some((id, dist));
        }
    }
    best_inside.or_else(|| best_nearest.map(|(id, _)| id))
}

fn visual_col_on_line(raw: &str, offset: usize) -> usize {
    let clamped = clamp_to_char_boundary(raw, offset);
    let line_start = raw[..clamped].rfind('\n').map_or(0, |i| i + 1);
    raw[line_start..clamped]
        .chars()
        .map(|c| if c.is_ascii() { 1 } else { 2 })
        .sum()
}

fn byte_offset_on_line_for_col(line: &str, target_col: usize) -> usize {
    let mut col = 0usize;
    for (idx, ch) in line.char_indices() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if col + w > target_col {
            return idx;
        }
        col += w;
    }
    line.len()
}

fn byte_offset_on_first_line_for_col(raw: &str, target_col: usize) -> usize {
    let first_end = raw.find('\n').unwrap_or(raw.len());
    byte_offset_on_line_for_col(&raw[..first_end], target_col)
}

fn byte_offset_on_last_line_for_col(raw: &str, target_col: usize) -> usize {
    let last_start = raw.rfind('\n').map_or(0, |i| i + 1);
    last_start + byte_offset_on_line_for_col(&raw[last_start..], target_col)
}
