//! Rune native Live Preview UI (`view`) for `--scene kb-live-preview` and `--scene kb-10k-bench`.
//!
//! Architecture (Strategy D-1):
//! - Virtualized vertical block stream via `El::virtual_rows` + `El::virtual_row_heights` + `memo`
//! - Inactive textual blocks render via cached static `text` with `El::spans`, `El::conceal`,
//!   `El::replace_ranges`, `El::strikes`, `El::line_fills`, `El::link`, `El::on_link_hover`
//! - Active textual block mounts a single live `text_input` with identical Rune primitives +
//!   LP-1 Preedit freeze guard
//! - Rich widget blocks: GFM Table (inline cell editing + source toggle), collapsible Callout,
//!   Image/Note Embed (preview + raw source on focus), CodeFence (13-token syntax highlighting),
//!   Math & Mermaid blocks
//! - Floating `[[` / `/` completion popup and `on_link_hover` preview card

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use pigcode_kb::{
    BlockId, BlockKind, BlockNode, ColumnAlign, CompletionKind, EmbedKind, GfmTable, ViewMode,
};
use rune::{
    Anim, Color, Cursor, Cx, Drag, El, GrowthSpec, Key, KeyEvent, Phase, PointerEvent, ScrollSpec,
    TextHighlight, TextStyle, Transition, Tx, col, edit_access, el, hairline, icon, memo, row,
    text, text_input,
};

use crate::kb_poc::chrome::{
    CompletionPopupProps, POPUP_CHROME_H, POPUP_ROW_GAP, POPUP_ROW_H, build_completion_popup,
    build_frontmatter_strip, build_image_embed_preview, build_link_hover_card,
    build_math_preview_card, build_mermaid_preview_card, build_note_embed_preview,
    completion_popup_height,
};
use crate::kb_poc::coordinator::{
    BenchEngineMode, KbPocState, handle_active_input_key, handle_document_key,
};
use crate::kb_poc::projection::to_rune_decorations;
use crate::kb_poc::style::KbTheme;
use crate::ui::icons;
use crate::ui::theme::{PigcodeTheme, ThemeMode};

/// Top-level Rune view function for the isolated KB Live Preview PoC.
pub fn view_kb_poc(s: &KbPocState, cx: &mut Cx<KbPocState>) -> El {
    let (pt, kb) = s.themes(cx.system_dark());
    let topbar = build_topbar(s, &kb);
    let body = if s.is_bench_scene && s.bench_mode == BenchEngineMode::SingleTextInput {
        build_single_input_bench_body(s, &kb)
    } else {
        build_virtualized_editor_body(s, &kb, &pt)
    };
    let statusbar = build_statusbar(s, &kb);

    let mut root = col()
        .key("kb-poc-root")
        .role("main")
        .label("知识库行内实时预览编辑器")
        .focusable(true)
        .w_full()
        .h_full()
        .fill(kb.page_bg)
        .on_key_preview(handle_document_key)
        .on_key(handle_document_key)
        .child(topbar)
        .child(hairline(kb.hairline).w_full().a11y_hidden())
        .child(body)
        .child(hairline(kb.hairline).w_full().a11y_hidden())
        .child(statusbar);

    // Floating `[[` / `/` completion popup (strictly suppressed during IME Preedit).
    if let Some((bid, trigger)) = s.active_completion_trigger() {
        let items = s.completion_candidates();
        let title = match trigger.kind {
            CompletionKind::Wikilink => "双链笔记补全 [[",
            CompletionKind::Slash => "插入块级模板 /",
        };
        let (anchor, max_rows) = popup_layout_for_block(s, bid, items.len());
        root = root.child(
            build_completion_popup(
                CompletionPopupProps {
                    title,
                    query: &trigger.query,
                    items: &items,
                    active_idx: s.popup_active_idx,
                    anchor,
                    max_rows,
                },
                &kb,
                &pt,
                |state: &mut KbPocState, idx, tx| {
                    state.accept_completion_candidate(idx, tx);
                },
            )
            .on_layout_tx(|state: &mut KbPocState, rect, tx| {
                state.completion_popup_rect = Some(rect);
                tx.live_only();
            }),
        );
    }

    // Floating wikilink hover preview card anchored via `on_link_hover` rect.
    if let Some((target, rect)) = &s.hovered_link
        && s.active_completion_trigger().is_none()
    {
        root = root.child(build_link_hover_card(
            target,
            *rect,
            s.viewport_rect[2].max(800.0),
            (s.viewport_rect[1] + s.viewport_rect[3]).max(600.0),
            &kb,
            &pt,
        ));
    }

    root
}

/// Computes exact `([x, y], max_rows)` for the completion popup so it clears `[block_top,
/// block_bottom]` by `6px` on either side without ever overlapping the active typing line.
fn popup_layout_for_block(s: &KbPocState, bid: BlockId, item_count: usize) -> ([f32; 2], usize) {
    let vw = s.viewport_rect[2].max(640.0);
    let top_bound = (s.viewport_rect[1] + 8.0).max(52.0);
    let bottom_bound = (s.viewport_rect[1] + s.viewport_rect[3] - 8.0).max(top_bound + 140.0);
    let gap = 6.0_f32;
    let desired_rows = item_count.min(6);
    let full_h = completion_popup_height(desired_rows);

    let Some(r) = s.block_rects.get(&bid) else {
        return ([80.0, top_bound + 24.0], 6);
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

    // Neither side fits all 6 rows: pick the taller side and cap visible rows to exact clearance.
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
// Topbar & 3-Mode Switcher
// ============================================================================

fn build_topbar(s: &KbPocState, t: &KbTheme) -> El {
    let title = if s.is_bench_scene {
        "KB Gate 0 · 10,000 行压测基准"
    } else {
        "Pigcode 知识库 · 原生 Live Preview"
    };

    let mode_switcher = row()
        .key("kb-mode-switcher")
        .role("tablist")
        .label("编辑器视图模式")
        .padding(2.0)
        .gap(2.0)
        .radius(7.0)
        .fill(t.surface_subtle)
        .border(0.5, t.hairline)
        .child(mode_tab(
            "kb-mode-live",
            "实时预览",
            ViewMode::LivePreview,
            s.view_mode,
            t,
        ))
        .child(mode_tab(
            "kb-mode-source",
            "源码",
            ViewMode::Source,
            s.view_mode,
            t,
        ))
        .child(mode_tab(
            "kb-mode-reading",
            "阅读",
            ViewMode::Reading,
            s.view_mode,
            t,
        ));

    let undo_enabled = s.doc.can_undo();
    let redo_enabled = s.doc.can_redo();

    let mut right = row().gap(4.0).center_y();

    if s.is_bench_scene {
        let d1_active = s.bench_mode == BenchEngineMode::VirtualRowsD1;
        right = right.child(
            row()
                .key("kb-bench-engine-toggle")
                .role("tablist")
                .label("压测引擎模式")
                .padding(2.0)
                .gap(2.0)
                .radius(7.0)
                .fill(t.surface_subtle)
                .border(0.5, t.hairline)
                .child(bench_mode_pill(
                    "kb-engine-d1",
                    "策略 D-1 虚拟化",
                    BenchEngineMode::VirtualRowsD1,
                    d1_active,
                    t,
                ))
                .child(bench_mode_pill(
                    "kb-engine-single",
                    "单 TextInput 对照",
                    BenchEngineMode::SingleTextInput,
                    !d1_active,
                    t,
                )),
        );
    }

    right = right
        .child(
            toolbar_btn(
                "kb-btn-undo",
                "撤销 (⌘Z)",
                undo_enabled,
                t,
                icon(&icons::UNDO, 13.0)
                    .color(if undo_enabled {
                        t.text_primary
                    } else {
                        t.text_muted.alpha(0.45)
                    })
                    .a11y_hidden(),
            )
            .on_press_tx(|state: &mut KbPocState, tx| {
                state.undo(tx);
            }),
        )
        .child(
            toolbar_btn(
                "kb-btn-redo",
                "重做 (⇧⌘Z)",
                redo_enabled,
                t,
                text("↻").font(t.ty_caption).color(if redo_enabled {
                    t.text_primary
                } else {
                    t.text_muted.alpha(0.45)
                }),
            )
            .on_press_tx(|state: &mut KbPocState, tx| {
                state.redo(tx);
            }),
        )
        .child(
            toolbar_btn(
                "kb-btn-theme",
                if t.dark {
                    "切换浅色主题"
                } else {
                    "切换深色主题"
                },
                true,
                t,
                icon(&icons::PALETTE, 13.0)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .on_press(|state: &mut KbPocState| {
                state.theme_mode = match state.theme_mode {
                    ThemeMode::Dark => ThemeMode::Light,
                    ThemeMode::Light | ThemeMode::System => ThemeMode::Dark,
                };
                state.layout_epoch = state.layout_epoch.saturating_add(1);
            }),
        );

    row()
        .key("kb-topbar")
        .role("toolbar")
        .label("知识库工具栏")
        .w_full()
        .h(44.0)
        .pl(82.0) // clear macOS traffic lights cleanly
        .pr(14.0)
        .gap(12.0)
        .center_y()
        .fill(t.page_bg)
        .child(
            row()
                .gap(7.0)
                .center_y()
                .child(
                    icon(&icons::FILE_TEXT, 14.0)
                        .color(t.text_secondary)
                        .a11y_hidden(),
                )
                .child(
                    text(title)
                        .font(t.ty_ui_medium)
                        .color(t.text_primary)
                        .single_line(),
                ),
        )
        .child(el().grow(1.0))
        .child(mode_switcher)
        .child(el().grow(1.0))
        .child(right)
}

fn mode_tab(
    key: &'static str,
    label: &'static str,
    mode: ViewMode,
    current: ViewMode,
    t: &KbTheme,
) -> El {
    let active = mode == current;
    el().key(key)
        .role("tab")
        .label(label)
        .px(10.0)
        .h(24.0)
        .center()
        .radius(5.0)
        .cursor(t.interactive_cursor)
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .fill(if active {
            t.surface_elevated
        } else {
            Color::TRANSPARENT
        })
        .border(
            if active { 0.5 } else { 0.0 },
            if active {
                t.hairline
            } else {
                Color::TRANSPARENT
            },
        )
        .on_press_tx(move |s: &mut KbPocState, tx: &mut Tx| {
            s.set_view_mode(mode, tx);
        })
        .child(
            text(label)
                .font(if active { t.ty_ui_medium } else { t.ty_caption })
                .color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .single_line(),
        )
}

fn bench_mode_pill(
    key: &'static str,
    label: &'static str,
    mode: BenchEngineMode,
    active: bool,
    t: &KbTheme,
) -> El {
    el().key(key)
        .role("tab")
        .label(label)
        .px(8.0)
        .h(22.0)
        .center()
        .radius(5.0)
        .cursor(t.interactive_cursor)
        .transition(Transition::none())
        .fill(if active {
            t.surface_elevated
        } else {
            Color::TRANSPARENT
        })
        .on_press(move |s: &mut KbPocState| {
            s.bench_mode = mode;
            if mode == BenchEngineMode::SingleTextInput && s.single_input_edit.text.is_empty() {
                s.single_input_edit.replace_text(s.doc.to_markdown());
            }
            s.layout_epoch = s.layout_epoch.saturating_add(1);
        })
        .child(
            text(label)
                .font(t.ty_small)
                .color(if active {
                    t.text_primary
                } else {
                    t.text_secondary
                })
                .single_line(),
        )
}

fn toolbar_btn(
    key: &'static str,
    label: &'static str,
    enabled: bool,
    t: &KbTheme,
    child: El,
) -> El {
    let mut b = el()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .size(26.0, 26.0)
        .radius(6.0)
        .center()
        .transition(Transition::none())
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        .child(child);
    if enabled {
        b = b.cursor(t.interactive_cursor).hover(t.surface_subtle);
    }
    b
}

// ============================================================================
// Strategy D-1 Virtualized Block Stream (`El::virtual_rows` + `memo`)
// ============================================================================

fn kb_row_height(state: &KbPocState, i: usize) -> Option<f32> {
    state.row_heights_cache.get(i).copied()
}

fn build_virtualized_editor_body(s: &KbPocState, t: &KbTheme, pt: &PigcodeTheme) -> El {
    let block_count = s.doc.block_count();
    let scroll_y_cell = s.scroll_y_cell.clone();

    let mut page = col()
        .key("kb-editor-page")
        .w_full()
        .max_w(820.0)
        .px(36.0)
        .pt(14.0)
        .pb(96.0);

    if s.is_bench_scene {
        page = page.child(build_bench_hud_strip(s, t));
    }

    if let Some(fm) = s.doc.frontmatter() {
        page = page.child(build_frontmatter_strip(
            &fm.yaml,
            s.frontmatter_expanded,
            t,
            |state: &mut KbPocState| {
                state.frontmatter_expanded = !state.frontmatter_expanded;
            },
        ));
    }

    let list_version = s.structure_version;
    let t_for_rows = t.clone();
    let pt_for_rows = pt.clone();

    let blocks_list = col()
        .key("kb-block-list")
        .role("document")
        .label("笔记正文块列表")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_rows(
            block_count,
            34.0,
            |state: &KbPocState, i| {
                let id = state.doc.blocks()[i].id.0;
                Cow::Owned(format!("kb-row-{id}"))
            },
            move |state: &KbPocState, i| build_block_row(state, i, &t_for_rows, &pt_for_rows),
        )
        .virtual_row_heights(kb_row_height)
        .virtual_rows_version(list_version)
        .virtual_overscan(1.0, 0.5)
        .on_visible_rows(|state: &mut KbPocState, range| {
            let initial_populate = state.is_bench_scene
                && state.bench_metrics.d1_mounted_rows == 0
                && !range.is_empty();
            state.bench_metrics.d1_mounted_rows = range.len();
            state.visible_block_range = range;
            initial_populate
        });

    page = page.child(blocks_list);

    col()
        .key("kb-doc-viewport")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .items_center()
        .fill(t.page_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(move |pos| {
            scroll_y_cell.set(pos.offset[1]);
        })
        .on_layout_tx(|state: &mut KbPocState, rect, tx| {
            if (state.viewport_rect[0] - rect[0]).abs() > 0.5
                || (state.viewport_rect[1] - rect[1]).abs() > 0.5
                || (state.viewport_rect[2] - rect[2]).abs() > 0.5
                || (state.viewport_rect[3] - rect[3]).abs() > 0.5
            {
                state.viewport_rect = rect;
            }
            tx.live_only();
        })
        .on_pointer_move_local(|state: &mut KbPocState, p: PointerEvent, tx: &mut Tx| {
            if !p.pressing && !state.drag_active {
                tx.live_only();
                return;
            }
            state.handle_viewport_pointer_move(p, tx);
        })
        .child(page)
}

fn build_bench_hud_strip(s: &KbPocState, t: &KbTheme) -> El {
    let m = &s.bench_metrics;
    let typing_str = if m.d1_typing_p99_ms > 0.0 {
        format!("键入 p99 {:.2}ms", m.d1_typing_p99_ms)
    } else {
        "交互就绪（实时测量）".to_owned()
    };
    let summary = format!(
        "万行文档：{} 行 · {:.1} KB · {} 块 · 已挂载视口行 {} · 解析 {:.1}ms · {} · 掉帧 {:.1}%",
        m.doc_lines,
        m.doc_bytes as f64 / 1024.0,
        m.block_count,
        m.d1_mounted_rows,
        m.d1_first_frame_ms,
        typing_str,
        m.d1_scroll_drop_pct
    );
    row()
        .key("kb-bench-hud")
        .role("status")
        .label("万行压测性能指标")
        .w_full()
        .mb(12.0)
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .radius(7.0)
        .fill(t.surface_subtle)
        .border(0.5, t.hairline)
        .child(
            icon(&icons::ACTIVITY, 13.0)
                .color(t.text_secondary)
                .a11y_hidden(),
        )
        .child(
            text(summary)
                .font(t.ty_caption)
                .color(t.text_primary)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

/// Baseline monolithic single-`text_input` view used strictly for the LP-5 head-to-head comparison.
fn build_single_input_bench_body(s: &KbPocState, t: &KbTheme) -> El {
    col()
        .key("kb-single-input-viewport")
        .w_full()
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .items_center()
        .fill(t.page_bg)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(
            col()
                .w_full()
                .max_w(820.0)
                .px(36.0)
                .py(20.0)
                .child(build_bench_hud_strip(s, t))
                .child(
                    text_input(&s.single_input_edit, t.ty_body)
                        .key("kb-single-monolith-input")
                        .label("单 TextInput 万行对照编辑器")
                        .w_full()
                        .color(t.text_body)
                        .caret(t.caret, t.selection_bg)
                        .on_edit(|state: &mut KbPocState| &mut state.single_input_edit),
                ),
        )
}

// ============================================================================
// Block Row Builder (Active vs Memoized Inactive vs Rich Widget)
// ============================================================================

fn build_block_row(s: &KbPocState, idx: usize, t: &KbTheme, pt: &PigcodeTheme) -> El {
    let block = &s.doc.blocks()[idx];
    let bid = block.id;
    let is_active = s.active_block == Some(bid) && s.view_mode != ViewMode::Reading;
    let cross_sel_range = if s.is_cross_block_selection() {
        s.doc.selection_in_block(bid, s.selection)
    } else {
        None
    };

    // Rich widget dispatch in LivePreview / Reading (Source mode edits all blocks as raw text).
    let inner = if s.view_mode != ViewMode::Source {
        match &block.kind {
            BlockKind::Table { table } if !s.source_override_blocks.contains(&bid) => {
                build_gfm_table_block(s, block, table, cross_sel_range.is_some(), t)
            }
            BlockKind::Callout {
                callout_type,
                title,
                lines,
                ..
            } if !is_active => build_callout_card(
                s,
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
            } => build_embed_block(
                s,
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
                    s,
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
                    s,
                    block,
                    is_active,
                    build_mermaid_preview_card(diagram, t),
                    cross_sel_range.is_some(),
                    t,
                    pt,
                )
            }
            BlockKind::ThematicBreak if !is_active => el()
                .w_full()
                .py(10.0)
                .cursor(Cursor::Text)
                .on_press_tx(move |state: &mut KbPocState, tx| {
                    state.activate_block_at(bid, 0, tx);
                })
                .child(hairline(t.hairline).w_full().a11y_hidden()),
            _ => build_textual_block(s, block, is_active, cross_sel_range, t, pt),
        }
    } else {
        build_textual_block(s, block, is_active, cross_sel_range, t, pt)
    };

    col()
        .w_full()
        .on_layout_tx(move |state: &mut KbPocState, rect, tx| {
            state.block_rects.insert(bid, rect);
            tx.live_only();
        })
        .child(inner)
}

fn build_textual_block(
    s: &KbPocState,
    block: &BlockNode,
    is_active: bool,
    cross_sel_range: Option<pigcode_kb::ByteRange>,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let bid = block.id;
    let is_code_fence = matches!(block.kind, BlockKind::CodeFence { .. });
    let list_indent_px = match &block.kind {
        BlockKind::ListItem { depth, .. } if s.view_mode != ViewMode::Source => {
            f32::from(*depth) * 18.0
        }
        _ => 0.0,
    };

    if is_active {
        let proj = s.effective_projection(block);
        let dec = to_rune_decorations(block, &proj, s.view_mode, t, pt);
        let mut inp = text_input(&s.active_edit, dec.base_style)
            .key(KbPocState::active_input_key(bid))
            .label(block_a11y_label(&block.kind))
            .w_full()
            .color(dec.base_color)
            .caret(t.caret, t.selection_bg)
            .spans(dec.spans)
            .conceal(dec.concealed)
            .replace_ranges(dec.replacements)
            .strikes(dec.strikes)
            .line_fills(dec.line_fills)
            .on_edit(|state: &mut KbPocState| &mut state.active_edit)
            .on_input_key(handle_active_input_key)
            .on_input_change(|state: &mut KbPocState, tx| state.on_active_input_change(tx))
            .on_input_selection(|state: &mut KbPocState, tx| state.on_active_input_selection(tx))
            .on_input_copy(|state: &mut KbPocState, _cut, _tx| {
                let selected = state.active_edit.selected().to_owned();
                if !selected.is_empty() {
                    state.last_copied_markdown = Some(selected);
                }
                None
            })
            .on_link(move |state: &mut KbPocState, target, tx| {
                state.activate_block_on_link_click(bid, target, tx);
            })
            .on_link_hover(|state: &mut KbPocState, target, rect, tx| {
                if tx.pressing() {
                    state.hovered_link = None;
                } else {
                    state.hovered_link = target.zip(rect).map(|(u, r)| (u.to_owned(), r));
                }
            });

        for link in dec.links {
            inp = inp.link(link);
        }

        let content = if let Some(cb) = dec.task_checkbox {
            wrap_with_task_checkbox(bid, cb.checked, cb.depth, inp, s.view_mode, t)
        } else {
            col().w_full().pl(list_indent_px).child(inp)
        };

        return wrap_block_chrome(block, is_code_fence, true, false, content, t);
    }

    // Strategy D-1: Inactive textual blocks are cached via `memo` — projection, syntax
    // highlighting, and El construction ONLY run on a cache miss (`memo_rev` change)!
    let memo_key = format!("kb-memo-blk-{}", bid.0);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    block.revision.hash(&mut hasher);
    s.view_mode.hash(&mut hasher);
    t.dark.hash(&mut hasher);
    cross_sel_range.hash(&mut hasher);
    let memo_rev = hasher.finish();

    let view_mode = s.view_mode;

    memo(&memo_key, memo_rev, || {
        let proj = s.effective_projection(block);
        let dec = to_rune_decorations(block, &proj, view_mode, t, pt);
        let display_source = if block.raw.is_empty() {
            " ".to_owned()
        } else {
            block.raw.clone()
        };

        let mut txt = text(display_source)
            .key(KbPocState::block_text_key(bid))
            .w_full()
            .wrap()
            .font(dec.base_style)
            .color(dec.base_color)
            .spans(dec.spans)
            .conceal(dec.concealed)
            .replace_ranges(dec.replacements)
            .strikes(dec.strikes)
            .line_fills(dec.line_fills)
            .on_link(move |state: &mut KbPocState, target, tx| {
                state.activate_block_on_link_click(bid, target, tx);
            })
            .on_link_hover(|state: &mut KbPocState, target, rect, tx| {
                if tx.pressing() {
                    state.hovered_link = None;
                } else {
                    state.hovered_link = target.zip(rect).map(|(u, r)| (u.to_owned(), r));
                }
            });

        for link in dec.links {
            txt = txt.link(link);
        }

        if let Some(sel_r) = cross_sel_range
            && sel_r.start < sel_r.end
            && !block.raw.is_empty()
        {
            txt = txt.text_highlight(TextHighlight::new(sel_r.start..sel_r.end, t.selection_bg));
        }

        let row_clickable = col()
            .w_full()
            .cursor(if view_mode == ViewMode::Reading {
                Cursor::Default
            } else {
                Cursor::Text
            })
            .on_drag(move |state: &mut KbPocState, d: &mut Drag, tx: &mut Tx| {
                if d.phase == Phase::Down {
                    let wp = d.window_point();
                    let mods = d.press_mods();
                    state.handle_inactive_block_pointer_down(
                        bid,
                        wp[0],
                        wp[1],
                        mods.shift,
                        mods.cmd || mods.ctrl,
                        tx,
                    );
                } else if d.phase == Phase::Up {
                    state.drag_active = false;
                    state.drag_anchor = None;
                }
            })
            .child(txt);

        let content = if let Some(cb) = dec.task_checkbox {
            wrap_with_task_checkbox(bid, cb.checked, cb.depth, row_clickable, view_mode, t)
        } else {
            col().w_full().pl(list_indent_px).child(row_clickable)
        };

        let is_selected_empty = cross_sel_range.is_some() && block.raw.is_empty();
        wrap_block_chrome_from_kind(
            &block.kind,
            is_code_fence,
            false,
            is_selected_empty,
            content,
            t,
        )
    })
}

fn wrap_with_task_checkbox(
    bid: BlockId,
    checked: bool,
    depth: u8,
    content: El,
    mode: ViewMode,
    t: &KbTheme,
) -> El {
    let indent = f32::from(depth) * 18.0;
    let mut cb = el()
        .key(format!("kb-task-cb-{}", bid.0))
        .role("checkbox")
        .label(if checked {
            "取消完成任务"
        } else {
            "标记任务完成"
        })
        .size(15.0, 15.0)
        .min_w(15.0)
        .mt(4.5)
        .radius(4.0)
        .center()
        .transition(Transition::none())
        .fill(if checked {
            t.checkbox_checked_bg
        } else {
            t.checkbox_unchecked_bg
        })
        .border(
            1.0,
            if checked {
                t.checkbox_checked_bg
            } else {
                t.checkbox_border
            },
        );
    if checked {
        cb = cb.child(
            icon(&icons::CHECK, 10.0)
                .color(t.checkbox_mark)
                .a11y_hidden(),
        );
    }
    if mode != ViewMode::Reading {
        cb = cb
            .cursor(t.interactive_cursor)
            .preserve_focus_on_press(true)
            .on_press_tx(move |s: &mut KbPocState, tx| {
                s.toggle_task_checkbox(bid, tx);
            });
    }

    row()
        .w_full()
        .pl(indent)
        .gap(8.0)
        .items_start()
        .child(cb)
        .child(col().grow(1.0).shrink().min_w(0.0).child(content))
}

fn wrap_block_chrome(
    block: &BlockNode,
    is_code_fence: bool,
    is_active: bool,
    selected_fill: bool,
    content: El,
    t: &KbTheme,
) -> El {
    wrap_block_chrome_from_kind(
        &block.kind,
        is_code_fence,
        is_active,
        selected_fill,
        content,
        t,
    )
}

fn wrap_block_chrome_from_kind(
    kind: &BlockKind,
    is_code_fence: bool,
    is_active: bool,
    selected_fill: bool,
    content: El,
    t: &KbTheme,
) -> El {
    if is_code_fence {
        let lang = match kind {
            BlockKind::CodeFence { language, .. } if !language.is_empty() => language.as_str(),
            _ => "code",
        };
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
            .px(12.0)
            .py(9.0)
            .gap(4.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .child(
                        text(lang.to_owned())
                            .font(t.ty_small)
                            .color(t.text_muted)
                            .single_line(),
                    )
                    .child(el().grow(1.0)),
            )
            .child(content);
    }

    if matches!(kind, BlockKind::Blockquote { .. }) {
        let mut q = row()
            .w_full()
            .my(2.0)
            .px(4.0)
            .py(3.0)
            .gap(10.0)
            .radius(4.0)
            .child(
                el().w(2.5)
                    .min_w(2.5)
                    .self_stretch()
                    .radius(1.5)
                    .fill(t.quote_bar)
                    .a11y_hidden(),
            )
            .child(col().grow(1.0).shrink().min_w(0.0).child(content));
        if selected_fill {
            q = q.fill(t.selection_bg);
        }
        return q;
    }

    let (pt_pad, pb_pad) = match kind {
        BlockKind::Heading { level: 1, .. } => (6.0, 2.0),
        BlockKind::Heading { level: 2, .. } => (6.0, 2.0),
        BlockKind::Heading { .. } => (4.0, 1.5),
        _ => (1.0, 1.0),
    };

    let mut wrap = col()
        .w_full()
        .pt(pt_pad)
        .pb(pb_pad)
        .px(4.0)
        .radius(4.0)
        .child(content);

    if selected_fill {
        wrap = wrap.fill(t.selection_bg);
    }
    wrap
}

// ============================================================================
// Rich Widget Blocks: Callout, GFM Table, Embed, Math/Mermaid
// ============================================================================

fn build_callout_card(
    s: &KbPocState,
    block: &BlockNode,
    callout_type: &str,
    title: &str,
    line_count: usize,
    selected: bool,
    t: &KbTheme,
) -> El {
    let bid = block.id;
    let collapsed = s.collapsed_callouts.contains(&bid);
    let (bar_color, bg_color, title_fg) = t.callout_colors(callout_type);
    let heading_label = if title.trim().is_empty() {
        callout_type.to_uppercase()
    } else {
        title.to_owned()
    };

    let header = row()
        .key(format!("kb-callout-hdr-{}", bid.0))
        .role("button")
        .label(if collapsed {
            format!("展开提示块 {heading_label}")
        } else {
            format!("折叠提示块 {heading_label}")
        })
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(6.0)
        .center_y()
        .cursor(t.interactive_cursor)
        .on_press(move |state: &mut KbPocState| {
            state.toggle_callout_collapse(bid);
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
            icon(&icons::INFO_CIRCLE, 13.0)
                .color(title_fg)
                .a11y_hidden(),
        )
        .child(
            text(heading_label)
                .font(t.ty_ui_medium)
                .color(title_fg)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(format!(
                "{} · {} 行",
                callout_type.to_uppercase(),
                line_count
            ))
            .font(t.ty_small)
            .color(t.text_muted)
            .single_line(),
        );

    let mut card_inner = col().grow(1.0).shrink().min_w(0.0).child(header);
    if !collapsed {
        let body_lines: Vec<&str> = block
            .raw
            .lines()
            .skip(1)
            .map(|l| {
                l.trim_start()
                    .strip_prefix("> ")
                    .or_else(|| l.trim_start().strip_prefix('>'))
                    .unwrap_or(l)
            })
            .collect();
        let body_text = body_lines.join("\n");
        card_inner = card_inner.child(
            el().key(KbPocState::block_text_key(bid))
                .w_full()
                .px(10.0)
                .pb(9.0)
                .cursor(if s.view_mode == ViewMode::Reading {
                    Cursor::Default
                } else {
                    Cursor::Text
                })
                .on_press_tx(move |state: &mut KbPocState, tx| {
                    if state.view_mode != ViewMode::Reading {
                        state.activate_block_at(
                            bid,
                            state.doc.block(bid).map_or(0, |b| b.raw.len()),
                            tx,
                        );
                    }
                })
                .child(
                    text(body_text)
                        .font(t.ty_body)
                        .color(t.text_body)
                        .w_full()
                        .wrap(),
                ),
        );
    }

    row()
        .w_full()
        .my(5.0)
        .radius(8.0)
        .fill(if selected { t.selection_bg } else { bg_color })
        .border(0.5, t.hairline)
        .child(
            el().w(3.0)
                .min_w(3.0)
                .self_stretch()
                .fill(bar_color)
                .a11y_hidden(),
        )
        .child(card_inner)
}

fn build_gfm_table_block(
    s: &KbPocState,
    block: &BlockNode,
    table: &GfmTable,
    selected: bool,
    t: &KbTheme,
) -> El {
    let bid = block.id;
    let col_count = table.header.len().max(1);

    let mut tbl = col()
        .w_full()
        .radius(8.0)
        .border(0.5, t.hairline)
        .fill(if selected { t.selection_bg } else { t.page_bg });

    // Subtle header bar with "源码" toggle button
    let bar = row()
        .w_full()
        .h(26.0)
        .px(10.0)
        .center_y()
        .fill(t.table_header_bg)
        .child(icon(&icons::TABLE, 11.0).color(t.text_muted).a11y_hidden())
        .child(
            text(format!(
                "GFM 表格 · {} 列 × {} 行",
                col_count,
                table.rows.len()
            ))
            .ml(5.0)
            .font(t.ty_small)
            .color(t.text_muted)
            .single_line(),
        )
        .child(el().grow(1.0))
        .child(
            el().key(format!("kb-tbl-src-toggle-{}", bid.0))
                .role("button")
                .label("切换表格源码编辑")
                .px(6.0)
                .py(1.5)
                .radius(4.0)
                .cursor(t.interactive_cursor)
                .hover(t.surface_active)
                .hover_motion(Anim::INSTANT, Anim::INSTANT)
                .on_press_tx(move |state: &mut KbPocState, tx| {
                    state.toggle_block_source_override(bid, tx);
                })
                .child(
                    text("源码")
                        .font(t.ty_small)
                        .color(t.text_secondary)
                        .single_line(),
                ),
        );
    tbl = tbl
        .child(bar)
        .child(hairline(t.hairline).w_full().a11y_hidden());

    // Header row
    tbl = tbl.child(build_table_row_el(
        s,
        bid,
        None,
        &table.header,
        &table.alignments,
        true,
        t,
    ));

    // Body rows
    for (r_idx, body_row) in table.rows.iter().enumerate() {
        tbl = tbl
            .child(hairline(t.hairline).w_full().a11y_hidden())
            .child(build_table_row_el(
                s,
                bid,
                Some(r_idx),
                body_row,
                &table.alignments,
                false,
                t,
            ));
    }

    el().w_full().my(6.0).child(tbl)
}

fn build_table_row_el(
    s: &KbPocState,
    bid: BlockId,
    row_index: Option<usize>,
    cells: &[pigcode_kb::TableCell],
    alignments: &[ColumnAlign],
    is_header: bool,
    t: &KbTheme,
) -> El {
    let mut r = row().w_full().fill(if is_header {
        t.table_header_bg
    } else {
        Color::TRANSPARENT
    });

    for (c_idx, cell) in cells.iter().enumerate() {
        if c_idx > 0 {
            r = r.child(el().w(0.5).self_stretch().fill(t.hairline).a11y_hidden());
        }
        let editing_this = s.active_table_cell.as_ref().is_some_and(|ac| {
            ac.block_id == bid && ac.row_index == row_index && ac.col_index == c_idx
        });
        let _align = alignments.get(c_idx).copied().unwrap_or(ColumnAlign::None);

        let cell_el = if editing_this {
            let ac = s.active_table_cell.as_ref().expect("checked");
            let cell_key = KbPocState::table_cell_input_key(bid, row_index, c_idx);
            el().grow(1.0)
                .shrink()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .fill(t.surface_active)
                .child(
                    text_input(
                        &ac.edit,
                        if is_header {
                            t.ty_ui_medium
                        } else {
                            t.ty_caption
                        },
                    )
                    .key(cell_key)
                    .label(format!("表格单元格 列 {}", c_idx + 1))
                    .single_line()
                    .w_full()
                    .color(t.text_primary)
                    .caret(t.caret, t.selection_bg)
                    .on_edit(edit_access(|state: &mut KbPocState| {
                        &mut state
                            .active_table_cell
                            .as_mut()
                            .expect("active table cell")
                            .edit
                    }))
                    .on_input_key(
                        |state: &mut KbPocState, ev: &KeyEvent, tx: &mut Tx| {
                            if state
                                .active_table_cell
                                .as_ref()
                                .is_some_and(|c| c.edit.preedit().is_some())
                            {
                                return false;
                            }
                            match ev.key {
                                Key::Tab => {
                                    state.advance_table_cell(!ev.mods.shift, tx);
                                    true
                                }
                                Key::Enter => {
                                    state.advance_table_cell(true, tx);
                                    true
                                }
                                Key::Escape => {
                                    state.flush_active_table_cell();
                                    tx.blur();
                                    true
                                }
                                _ => false,
                            }
                        },
                    ),
                )
        } else {
            let cell_display = if cell.text.is_empty() {
                " ".to_owned()
            } else {
                cell.text.clone()
            };
            let mut box_el = el()
                .key(format!(
                    "kb-tbl-cell-{}-{}-{}",
                    bid.0,
                    row_index.map_or_else(|| "h".to_owned(), |r| r.to_string()),
                    c_idx
                ))
                .role("gridcell")
                .label(cell.text.clone())
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .px(10.0)
                .py(7.0)
                .child(
                    text(cell_display)
                        .w_full()
                        .wrap()
                        .font(if is_header {
                            t.ty_ui_medium
                        } else {
                            t.ty_caption
                        })
                        .color(if is_header {
                            t.text_primary
                        } else {
                            t.text_body
                        }),
                );
            if s.view_mode != ViewMode::Reading {
                box_el = box_el
                    .cursor(Cursor::Text)
                    .hover(t.surface_subtle)
                    .hover_motion(Anim::INSTANT, Anim::INSTANT)
                    .on_press_tx(move |state: &mut KbPocState, tx| {
                        state.begin_edit_table_cell(bid, row_index, c_idx, tx);
                    });
            }
            box_el
        };

        r = r.child(cell_el);
    }
    r
}

#[allow(clippy::too_many_arguments)]
fn build_embed_block(
    s: &KbPocState,
    block: &BlockNode,
    target: &str,
    alias: Option<&str>,
    kind: EmbedKind,
    is_active: bool,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let bid = block.id;
    let target_owned = target.to_owned();
    let preview = match kind {
        EmbedKind::Image => build_image_embed_preview(target, alias, t),
        EmbedKind::Note => {
            build_note_embed_preview(target, alias, t, move |state: &mut KbPocState, _tx| {
                state.navigate_to_link(&target_owned, None);
            })
        }
    };
    let selected =
        s.is_cross_block_selection() && s.doc.selection_in_block(bid, s.selection).is_some();
    build_dual_source_and_preview_block(s, block, is_active, preview, selected, t, pt)
}

fn build_dual_source_and_preview_block(
    s: &KbPocState,
    block: &BlockNode,
    is_active: bool,
    preview_card: El,
    selected: bool,
    t: &KbTheme,
    pt: &PigcodeTheme,
) -> El {
    let bid = block.id;
    let mut stack = col()
        .key(format!("kb-dual-stack-{}", bid.0))
        .w_full()
        .my(5.0)
        .gap(6.0);
    if selected {
        stack = stack.padding(3.0).radius(8.0).fill(t.selection_bg);
    }
    if is_active && s.view_mode != ViewMode::Reading {
        let source_editor = build_textual_block(s, block, true, None, t, pt);
        stack = stack
            .child(
                el().key(format!("kb-dual-src-{}", bid.0))
                    .w_full()
                    .px(8.0)
                    .py(5.0)
                    .radius(6.0)
                    .fill(t.surface_subtle)
                    .border(0.5, t.control_border)
                    .child(source_editor),
            )
            .child(
                el().key(format!("kb-dual-prev-{}", bid.0))
                    .w_full()
                    .child(preview_card),
            );
    } else {
        let mut clickable = el()
            .key(format!("kb-dual-prev-{}", bid.0))
            .w_full()
            .child(preview_card);
        if s.view_mode != ViewMode::Reading {
            clickable = clickable.cursor(t.interactive_cursor).on_press_tx(
                move |state: &mut KbPocState, tx| {
                    let end = state.doc.block(bid).map_or(0, |b| b.raw.len());
                    state.activate_block_at(bid, end, tx);
                },
            );
        }
        stack = stack.child(clickable);
    }
    stack
}

// ============================================================================
// Statusbar & Helpers
// ============================================================================

fn build_statusbar(s: &KbPocState, t: &KbTheme) -> El {
    let mode_label = match s.view_mode {
        ViewMode::LivePreview => "实时预览",
        ViewMode::Source => "源码",
        ViewMode::Reading => "阅读",
    };
    let active_info = if s.is_composing() {
        "中文 IME 组合中（投影冻结）".to_owned()
    } else if s.is_cross_block_selection() {
        "跨块选区已激活".to_owned()
    } else if let Some(bid) = s.active_block {
        let idx = s.doc.block_index(bid).map_or(0, |i| i + 1);
        format!(
            "块 {idx}/{} · 字节 {}",
            s.doc.block_count(),
            s.active_edit.focus
        )
    } else {
        format!("共 {} 块", s.doc.block_count())
    };
    let status_right = s.status_message.clone().unwrap_or_else(|| {
        format!(
            "激活 {:.1}ms · Undo {} / Redo {}",
            s.last_activation_ms,
            s.doc.undo_len(),
            s.doc.redo_len()
        )
    });

    row()
        .key("kb-statusbar")
        .role("status")
        .label("编辑器状态栏")
        .w_full()
        .h(28.0)
        .px(14.0)
        .gap(10.0)
        .center_y()
        .fill(t.page_bg)
        .child(
            text(format!("{mode_label} · {active_info}"))
                .font(t.ty_small)
                .color(t.text_muted)
                .single_line(),
        )
        .child(el().grow(1.0))
        .child(
            text(status_right)
                .font(TextStyle {
                    features: "'tnum' 1",
                    ..t.ty_small
                })
                .color(t.text_secondary)
                .single_line(),
        )
}

const fn block_a11y_label(kind: &BlockKind) -> &'static str {
    match kind {
        BlockKind::Heading { .. } => "标题编辑",
        BlockKind::ListItem { .. } => "列表项编辑",
        BlockKind::Blockquote { .. } => "引用块编辑",
        BlockKind::Callout { .. } => "提示块编辑",
        BlockKind::CodeFence { .. } => "代码块编辑",
        BlockKind::MermaidBlock { .. } => "Mermaid 图表源码编辑",
        BlockKind::MathBlock { .. } => "公式源码编辑",
        BlockKind::Table { .. } => "表格源码编辑",
        BlockKind::EmbedBlock { .. } => "嵌入语法编辑",
        BlockKind::ThematicBreak => "分隔线编辑",
        BlockKind::Paragraph => "段落编辑",
    }
}
