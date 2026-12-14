//! DocumentCoordinator & KbPocState for the Desktop Rune native Live Preview PoC.
//!
//! Coordinates:
//! - Active textual block `TextEdit` synchronization with `pigcode_kb::DocumentBuffer`
//! - Preedit-freeze guard during Chinese IME composition (LP-1)
//! - First-frame click activation on inactive blocks via `Tx::text_offset_at` + `DisplayMapper` (LP-2)
//! - 3-mode switcher (`LivePreview` / `Source` / `Reading`) preserving scroll anchor (LP-2)
//! - Cross-block `Up`/`Down` preserving visual X, cross-block drag/Shift selection, `⌘A`,
//!   lossless Markdown `⌘C`/`⌘X`, split/merge/delete, and unified `⌘Z`/`⇧⌘Z` Undo/Redo (LP-3)
//! - `[[` / `/` completion popup with IME guard, clickable task checkboxes, and `on_link_hover`
//!   preview card + `Tx::link_rect` navigation (LP-4)
//! - Inline GFM table cell editor + source toggle, collapsible Callouts, and Embed source/preview (LP-2)

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use pigcode_kb::{
    BlockId, BlockKind, BlockNode, BlockProjection, CalloutFold, CompletionKind, CompletionTrigger,
    DocPos, DocSelection, DocumentBuffer, ViewMode, clamp_to_char_boundary,
};
use rune::{Key, KeyEvent, PointerEvent, TextEdit, Tx};

use crate::kb_poc::catalog::{
    DEMO_SHOWCASE_MARKDOWN, KbPopupItem, filter_slash_candidates, filter_wikilink_candidates,
};
use crate::kb_poc::projection::to_rune_decorations;
use crate::kb_poc::style::KbTheme;
use crate::ui::theme::{AccentPreset, AppearanceConfig, PigcodeTheme, ThemeMode};

/// Active inline cell editor inside a GFM Table block.
#[derive(Debug, Clone)]
pub struct ActiveTableCell {
    pub block_id: BlockId,
    /// `None` = header row, `Some(r)` = body row `r`.
    pub row_index: Option<usize>,
    pub col_index: usize,
    pub edit: TextEdit,
}

/// Engine comparison mode for `--scene kb-10k-bench`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BenchEngineMode {
    /// Strategy D-1: `El::virtual_rows` + `memo` inactive blocks + active-only `text_input`.
    #[default]
    VirtualRowsD1,
    /// Baseline comparison: single monolithic 10,000-line `text_input`.
    SingleTextInput,
}

/// Collected benchmark telemetry shown in the `--scene kb-10k-bench` HUD and reports.
#[derive(Debug, Clone, Default)]
pub struct BenchMetrics {
    pub doc_lines: usize,
    pub doc_bytes: usize,
    pub block_count: usize,
    pub d1_first_frame_ms: f64,
    #[cfg(test)]
    pub d1_typing_p50_ms: f64,
    pub d1_typing_p99_ms: f64,
    pub d1_scroll_drop_pct: f64,
    pub d1_mounted_rows: usize,
    #[cfg(test)]
    pub single_first_frame_ms: f64,
    #[cfg(test)]
    pub single_typing_p50_ms: f64,
    #[cfg(test)]
    pub single_typing_p99_ms: f64,
}

/// Root state for the isolated Desktop KB Live Preview PoC (`--scene kb-live-preview` & `--scene kb-10k-bench`).
pub struct KbPocState {
    pub doc: DocumentBuffer,
    pub view_mode: ViewMode,
    pub theme_mode: ThemeMode,
    pub frontmatter_expanded: bool,

    // Active single-block editor state (Strategy D-1)
    pub active_block: Option<BlockId>,
    pub active_edit: TextEdit,
    pub selection: Option<DocSelection>,

    // LP-1 Preedit-freeze guard: snapshot captured before `Ime::Preedit` starts.
    pub frozen_block: Option<BlockId>,
    pub frozen_projection: Option<BlockProjection>,
    pub preedit_blocked_keys: usize,

    // LP-2 Rich block interaction state
    pub collapsed_callouts: HashSet<BlockId>,
    pub source_override_blocks: HashSet<BlockId>,
    pub active_table_cell: Option<ActiveTableCell>,

    // LP-3 Cross-block navigation & drag selection state
    pub preferred_visual_x: Option<f32>,
    pub preferred_visual_col: Option<usize>,
    pub drag_anchor: Option<DocPos>,
    pub drag_active: bool,
    pub block_rects: HashMap<BlockId, [f32; 4]>,
    pub last_copied_markdown: Option<String>,

    // LP-4 Completion popup & hover preview state
    pub popup_armed: bool,
    pub popup_active_idx: usize,
    pub popup_dismissed_at: Option<(BlockId, usize)>,
    pub completion_popup_rect: Option<[f32; 4]>,
    pub last_popup_filter_ms: f64,
    pub hovered_link: Option<(String, [f32; 4])>,
    pub last_clicked_link: Option<(String, Option<[f32; 4]>)>,
    pub status_message: Option<String>,

    // Scroll & viewport geometry (used for LP-2 scroll-anchor preservation & overlays)
    pub visible_block_range: Range<usize>,
    pub viewport_rect: [f32; 4],
    pub scroll_y_cell: Rc<Cell<f32>>,
    pub last_activation_ms: f64,
    pub last_mode_switch_anchor: Option<(BlockId, f32)>,
    pub layout_epoch: u64,
    /// Bumped ONLY when block count, block IDs, view mode, or collapsed rich layout changes
    /// (NOT on in-place single-block typing) so `El::virtual_rows` stays O(1) per keystroke.
    pub structure_version: u64,
    /// Precomputed per-block height estimates (px) for O(1) `El::virtual_row_heights` lookup.
    pub row_heights_cache: Vec<f32>,
    pub row_heights_width: f32,

    // LP-5 Benchmark scene state
    pub is_bench_scene: bool,
    pub bench_mode: BenchEngineMode,
    pub single_input_edit: TextEdit,
    pub bench_metrics: BenchMetrics,
}

impl Default for KbPocState {
    fn default() -> Self {
        Self::new_demo(ThemeMode::System)
    }
}

impl KbPocState {
    /// Creates the rich Gate 0 showcase scene (`--scene kb-live-preview`).
    #[must_use]
    pub fn new_demo(theme_mode: ThemeMode) -> Self {
        Self::from_markdown(DEMO_SHOWCASE_MARKDOWN, theme_mode, false)
    }

    /// Creates a `KbPocState` initialized from arbitrary Markdown.
    #[must_use]
    pub fn from_markdown(markdown: &str, theme_mode: ThemeMode, is_bench_scene: bool) -> Self {
        let doc = DocumentBuffer::from_markdown(markdown);
        let mut collapsed_callouts = HashSet::new();
        for b in doc.blocks() {
            if let BlockKind::Callout {
                fold: CalloutFold::Collapsed,
                ..
            } = &b.kind
            {
                collapsed_callouts.insert(b.id);
            }
        }
        let doc_lines = markdown.lines().count();
        let doc_bytes = markdown.len();
        let block_count = doc.block_count();
        let initial_content_w = 748.0_f32;
        let row_heights_cache = doc
            .blocks()
            .iter()
            .map(|b| {
                if collapsed_callouts.contains(&b.id) {
                    40.0
                } else {
                    DocumentBuffer::estimate_block_height_px(b, initial_content_w)
                }
            })
            .collect();

        let mut s = Self {
            doc,
            view_mode: ViewMode::LivePreview,
            theme_mode,
            frontmatter_expanded: false,
            active_block: None,
            active_edit: TextEdit::default(),
            selection: None,
            frozen_block: None,
            frozen_projection: None,
            preedit_blocked_keys: 0,
            collapsed_callouts,
            source_override_blocks: HashSet::new(),
            active_table_cell: None,
            preferred_visual_x: None,
            preferred_visual_col: None,
            drag_anchor: None,
            drag_active: false,
            block_rects: HashMap::new(),
            last_copied_markdown: None,
            popup_armed: false,
            popup_active_idx: 0,
            popup_dismissed_at: None,
            completion_popup_rect: None,
            last_popup_filter_ms: 0.0,
            hovered_link: None,
            last_clicked_link: None,
            status_message: None,
            visible_block_range: 0..0,
            viewport_rect: [0.0, 44.0, 1360.0, 816.0],
            scroll_y_cell: Rc::new(Cell::new(0.0)),
            last_activation_ms: 0.0,
            last_mode_switch_anchor: None,
            layout_epoch: 1,
            structure_version: 1,
            row_heights_cache,
            row_heights_width: initial_content_w,
            is_bench_scene,
            bench_mode: BenchEngineMode::VirtualRowsD1,
            single_input_edit: TextEdit::default(),
            bench_metrics: BenchMetrics {
                doc_lines,
                doc_bytes,
                block_count,
                ..BenchMetrics::default()
            },
        };
        // Pre-focus the first paragraph in demo mode so the initial screenshot displays both
        // rendered inactive blocks AND live inline reveal on the focused block.
        if !is_bench_scene
            && let Some(first_para) = s
                .doc
                .blocks()
                .iter()
                .find(|b| matches!(b.kind, BlockKind::Paragraph) && !b.raw.trim().is_empty())
        {
            let id = first_para.id;
            let caret = first_para
                .raw
                .find("**")
                .map_or(0, |idx| (idx + 3).min(first_para.raw.len()));
            let caret = clamp_to_char_boundary(&first_para.raw, caret);
            s.load_active_block_internal(id, caret, caret);
        }
        s
    }

    /// Resolves whether dark mode is currently active for the given system preference.
    #[must_use]
    pub fn is_dark(&self, system_dark: bool) -> bool {
        self.theme_mode.resolve_dark(system_dark)
    }

    /// Builds `PigcodeTheme` and `KbTheme` matching RFC 04 monochrome graphite tokens.
    #[must_use]
    pub fn themes(&self, system_dark: bool) -> (PigcodeTheme, KbTheme) {
        let dark = self.is_dark(system_dark);
        let pt = PigcodeTheme::build_with_appearance(
            dark,
            AccentPreset::Graphite,
            &AppearanceConfig::default(),
        );
        let kb = KbTheme::from_pigcode(&pt);
        (pt, kb)
    }

    /// Returns true if the active `TextEdit` is currently composing an IME preedit string.
    #[must_use]
    pub fn is_composing(&self) -> bool {
        self.active_edit.preedit().is_some()
    }

    /// Returns true when `selection` spans across at least two distinct blocks.
    #[must_use]
    pub fn is_cross_block_selection(&self) -> bool {
        self.selection
            .is_some_and(|sel| sel.anchor.block_id != sel.focus.block_id)
    }

    /// Returns the Rune key of the active block's `text_input`.
    #[must_use]
    pub fn active_input_key(id: BlockId) -> String {
        format!("kb-active-input-{}", id.0)
    }

    /// Returns the Rune key of a block's virtual row container.
    #[must_use]
    pub fn block_row_key(id: BlockId) -> String {
        format!("kb-row-{}", id.0)
    }

    /// Returns the Rune key of an inactive block's static text element.
    #[must_use]
    pub fn block_text_key(id: BlockId) -> String {
        format!("kb-blk-text-{}", id.0)
    }

    /// Returns the effective `BlockProjection` for `block`, honoring the LP-1 Preedit-freeze
    /// guard whenever `active_edit.preedit().is_some()`.
    #[must_use]
    pub fn effective_projection(&self, block: &BlockNode) -> BlockProjection {
        if self.active_block == Some(block.id)
            && self.active_edit.preedit().is_some()
            && self.frozen_block == Some(block.id)
            && let Some(frozen) = &self.frozen_projection
        {
            return frozen.clone();
        }
        let active_sel = if self.view_mode == ViewMode::Reading {
            None
        } else {
            self.doc.selection_in_block(block.id, self.selection)
        };
        pigcode_kb::project_block(block, active_sel, self.view_mode)
    }

    /// Updates the preedit-freeze snapshot whenever not currently composing.
    pub fn refresh_frozen_projection(&mut self) {
        if self.active_edit.preedit().is_some() {
            return;
        }
        if let Some(bid) = self.active_block
            && let Some(block) = self.doc.block(bid)
        {
            let active_sel = self.doc.selection_in_block(bid, self.selection);
            self.frozen_block = Some(bid);
            self.frozen_projection =
                Some(pigcode_kb::project_block(block, active_sel, self.view_mode));
        } else {
            self.frozen_block = None;
            self.frozen_projection = None;
        }
    }

    /// Loads `block_id` into `active_edit` without requesting Rune focus yet (used in init & sync).
    fn load_active_block_internal(&mut self, block_id: BlockId, anchor: usize, focus: usize) {
        let Some(block) = self.doc.block(block_id) else {
            return;
        };
        let a = clamp_to_char_boundary(&block.raw, anchor);
        let f = clamp_to_char_boundary(&block.raw, focus);
        self.active_block = Some(block_id);
        self.active_edit.replace_text(block.raw.clone());
        self.active_edit.anchor = a;
        self.active_edit.focus = f;
        self.active_edit.focused = self.view_mode != ViewMode::Reading;
        self.selection = Some(DocSelection::new(
            DocPos::new(block_id, a),
            DocPos::new(block_id, f),
        ));
        self.active_table_cell = None;
        self.popup_armed = false;
        self.refresh_frozen_projection();
    }

    /// Recomputes cached height estimates when block structure or viewport width changes.
    pub fn rebuild_row_heights_cache(&mut self, content_w: f32) {
        let w = content_w.clamp(320.0, 900.0);
        self.row_heights_width = w;
        self.row_heights_cache.clear();
        self.row_heights_cache.reserve(self.doc.block_count());
        for b in self.doc.blocks() {
            let h = if self.collapsed_callouts.contains(&b.id) {
                40.0
            } else {
                DocumentBuffer::estimate_block_height_px(b, w)
            };
            self.row_heights_cache.push(h);
        }
    }

    /// Updates a single block's cached height estimate in O(1) without touching other rows.
    pub fn update_row_height_for_block(&mut self, block_id: BlockId) {
        if self.row_heights_cache.len() != self.doc.block_count() {
            self.rebuild_row_heights_cache(self.row_heights_width);
            return;
        }
        if let Some(idx) = self.doc.block_index(block_id) {
            let b = &self.doc.blocks()[idx];
            let h = if self.collapsed_callouts.contains(&b.id) {
                40.0
            } else {
                DocumentBuffer::estimate_block_height_px(b, self.row_heights_width)
            };
            self.row_heights_cache[idx] = h;
        }
    }

    /// Marks structural block-list changes (split/merge/delete/mode-switch/collapse) and refreshes
    /// the cached row height table.
    pub fn bump_structure(&mut self) {
        self.layout_epoch = self.layout_epoch.saturating_add(1);
        self.structure_version = self.structure_version.saturating_add(1);
        self.rebuild_row_heights_cache(self.row_heights_width);
    }

    /// Loads `block_id` from `self.doc` and focuses its `text_input` WITHOUT flushing stale
    /// `active_edit` back into `self.doc` (use immediately after direct `self.doc` mutations).
    pub fn focus_block_from_doc(
        &mut self,
        block_id: BlockId,
        anchor: usize,
        focus: usize,
        tx: &mut Tx,
    ) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        let t0 = Instant::now();
        self.load_active_block_internal(block_id, anchor, focus);
        self.popup_active_idx = 0;
        self.hovered_link = None;
        tx.focus(Self::active_input_key(block_id), false);
        tx.instant();
        self.last_activation_ms = t0.elapsed().as_secs_f64() * 1000.0;
    }

    /// Activates `block_id` at exact UTF-8 `(anchor, focus)` and focuses its `text_input`
    /// within the same frame (LP-2 first-frame click activation).
    pub fn activate_block_range(
        &mut self,
        block_id: BlockId,
        anchor: usize,
        focus: usize,
        tx: &mut Tx,
    ) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        let t0 = Instant::now();
        self.flush_active_table_cell();
        self.sync_active_edit_to_doc();
        self.load_active_block_internal(block_id, anchor, focus);
        self.popup_active_idx = 0;
        self.hovered_link = None;
        tx.focus(Self::active_input_key(block_id), false);
        tx.instant();
        self.last_activation_ms = t0.elapsed().as_secs_f64() * 1000.0;
    }

    /// Activates `block_id` at a collapsed caret offset `utf8_offset`.
    pub fn activate_block_at(&mut self, block_id: BlockId, utf8_offset: usize, tx: &mut Tx) {
        self.preferred_visual_x = None;
        self.preferred_visual_col = None;
        self.activate_block_range(block_id, utf8_offset, utf8_offset, tx);
    }

    /// Handles clicking an inactive static block at window point `(window_x, window_y)`:
    /// uses `Tx::text_offset_at` (which runs BEFORE the same frame's view commit!) plus
    /// `DisplayMapper` so the block transitions to a focused `text_input` at the exact clicked
    /// UTF-8 byte offset on frame 0 (`< 8ms`).
    pub fn handle_inactive_block_pointer_down(
        &mut self,
        block_id: BlockId,
        window_x: f32,
        window_y: f32,
        shift: bool,
        cmd: bool,
        tx: &mut Tx,
    ) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        let start_ts = Instant::now();
        let text_key = Self::block_text_key(block_id);
        tx.text_offset_at(
            text_key,
            window_x,
            window_y,
            move |s: &mut KbPocState, disp_off, tx| {
                let Some(block) = s.doc.block(block_id).cloned() else {
                    return;
                };
                let (pt, kb) = s.themes(false);
                let proj = pigcode_kb::project_block(&block, None, s.view_mode);
                let dec = to_rune_decorations(&block, &proj, s.view_mode, &kb, &pt);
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
                    s.navigate_to_link(&link.target, None);
                    return;
                }

                if shift && let Some(prev_sel) = s.selection {
                    let anchor = prev_sel.anchor;
                    let focus = DocPos::new(block_id, authored_off);
                    s.set_doc_selection(DocSelection::new(anchor, focus), tx);
                } else {
                    s.activate_block_at(block_id, authored_off, tx);
                    s.drag_anchor = Some(DocPos::new(block_id, authored_off));
                    s.drag_active = true;
                }
                s.last_activation_ms = start_ts.elapsed().as_secs_f64() * 1000.0;
            },
        );
    }

    /// Handles pointer motion over the editor viewport to escalate drags smoothly across block
    /// boundaries into unified document-level cross-block selection (LP-3 / Risk R2 mitigation).
    pub fn handle_viewport_pointer_move(&mut self, p: PointerEvent, tx: &mut Tx) {
        if !p.pressing {
            self.drag_active = false;
            self.drag_anchor = None;
            return;
        }

        // If user started dragging inside the active `text_input`, capture its anchor once.
        if self.drag_anchor.is_none()
            && let Some(bid) = self.active_block
        {
            self.drag_anchor = Some(DocPos::new(bid, self.active_edit.anchor));
            self.drag_active = true;
        }

        let Some(anchor) = self.drag_anchor else {
            return;
        };

        let wy = p.window_y;
        let wx = p.window_x;

        // Check if pointer has moved outside the anchor block's vertical band (or into another block).
        let target_block = self.find_block_at_y(wy);
        let Some(target_id) = target_block else {
            return;
        };

        if target_id == anchor.block_id && !self.is_cross_block_selection() {
            return;
        }

        // Escalate to cross-block selection and hit-test exact offset in `target_id`.
        let key = if self.active_block == Some(target_id) {
            Self::active_input_key(target_id)
        } else {
            Self::block_text_key(target_id)
        };
        let is_active_target = self.active_block == Some(target_id);
        tx.text_offset_at(key, wx, wy, move |s: &mut KbPocState, off, tx| {
            let Some(block) = s.doc.block(target_id).cloned() else {
                return;
            };
            let authored = match off {
                Some(raw_off) if is_active_target => clamp_to_char_boundary(&block.raw, raw_off),
                Some(disp_off) => {
                    let (pt, kb) = s.themes(false);
                    let proj = pigcode_kb::project_block(&block, None, s.view_mode);
                    let dec = to_rune_decorations(&block, &proj, s.view_mode, &kb, &pt);
                    dec.display_mapper.display_to_authored(&block.raw, disp_off)
                }
                None => {
                    // Rich atomic block (table/embed/callout) or margin: select to end if dragging down, start if up.
                    let a_idx = s.doc.block_index(anchor.block_id).unwrap_or(0);
                    let t_idx = s.doc.block_index(target_id).unwrap_or(0);
                    if t_idx >= a_idx { block.raw.len() } else { 0 }
                }
            };
            let focus = DocPos::new(target_id, authored);
            s.set_doc_selection(DocSelection::new(anchor, focus), tx);
        });
    }

    /// Resolves which mounted block covers window Y coordinate `wy` (clamping to nearest mounted block).
    #[must_use]
    pub fn find_block_at_y(&self, wy: f32) -> Option<BlockId> {
        let mut best_inside: Option<BlockId> = None;
        let mut best_nearest: Option<(BlockId, f32)> = None;
        for (&id, &r) in &self.block_rects {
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

    /// Sets a document-level `DocSelection` (single-block or cross-block) and keeps `active_edit` synchronized.
    pub fn set_doc_selection(&mut self, sel: DocSelection, tx: &mut Tx) {
        if sel.anchor.block_id == sel.focus.block_id {
            let bid = sel.focus.block_id;
            if self.active_block != Some(bid) {
                self.sync_active_edit_to_doc();
                self.load_active_block_internal(bid, sel.anchor.utf8_offset, sel.focus.utf8_offset);
            } else {
                let len = self.active_edit.text.len();
                self.active_edit.anchor =
                    clamp_to_char_boundary(&self.active_edit.text, sel.anchor.utf8_offset.min(len));
                self.active_edit.focus =
                    clamp_to_char_boundary(&self.active_edit.text, sel.focus.utf8_offset.min(len));
            }
            self.selection = Some(sel);
            if self.view_mode != ViewMode::Reading {
                tx.focus(Self::active_input_key(bid), false);
            }
        } else {
            // Cross-block selection: flush any pending edits in the previously active block FIRST
            // so `sync_active_edit_to_doc()` never clobbers the new cross-block `self.selection`,
            // then move focus to the root container for uniform Cmd+C/X/Backspace/Undo/Arrows.
            self.sync_active_edit_to_doc();
            self.selection = Some(sel);
            self.active_edit.focused = false;
            self.active_block = None;
            tx.focus("kb-poc-root", false);
        }
        self.refresh_frozen_projection();
    }

    /// Flushes `active_edit.text` back into `DocumentBuffer` (called on `on_input_change` when NOT composing).
    pub fn sync_active_edit_to_doc(&mut self) {
        if self.active_edit.preedit().is_some() {
            return;
        }
        let Some(bid) = self.active_block else {
            return;
        };
        let Some(curr_raw) = self.doc.block(bid).map(|b| b.raw.as_str()) else {
            return;
        };
        if curr_raw == self.active_edit.text {
            self.selection = Some(DocSelection::new(
                DocPos::new(bid, self.active_edit.anchor),
                DocPos::new(bid, self.active_edit.focus),
            ));
            self.refresh_frozen_projection();
            return;
        }
        let prev_count = self.doc.block_count();
        let new_raw = self.active_edit.text.clone();
        let caret = self.active_edit.focus;
        if let Ok(new_pos) = self.doc.replace_block_raw(bid, &new_raw, Some(caret)) {
            if self.doc.block_count() != prev_count {
                self.bump_structure();
            } else {
                self.update_row_height_for_block(new_pos.block_id);
            }
            if new_pos.block_id != bid
                || self
                    .doc
                    .block(new_pos.block_id)
                    .is_none_or(|b| b.raw != self.active_edit.text)
            {
                self.load_active_block_internal(
                    new_pos.block_id,
                    new_pos.utf8_offset,
                    new_pos.utf8_offset,
                );
            } else {
                self.selection = Some(DocSelection::new(
                    DocPos::new(bid, self.active_edit.anchor),
                    DocPos::new(bid, self.active_edit.focus),
                ));
                self.refresh_frozen_projection();
            }
        }
    }

    /// Called on `on_input_change` for the active block's `text_input`.
    pub fn on_active_input_change(&mut self, tx: &mut Tx) {
        if self.active_edit.preedit().is_some() {
            // LP-1 Preedit freeze: never reparse or pop completions mid-composition.
            return;
        }
        let prev_block = self.active_block;
        self.preferred_visual_x = None;
        self.preferred_visual_col = None;
        self.sync_active_edit_to_doc();
        self.popup_armed = true;
        self.sync_popup_after_change();
        if self.active_block != prev_block
            && let Some(new_bid) = self.active_block
        {
            tx.focus(Self::active_input_key(new_bid), false);
        }
    }

    /// Called on `on_input_selection` for the active block's `text_input`.
    pub fn on_active_input_selection(&mut self, _tx: &mut Tx) {
        let Some(bid) = self.active_block else {
            return;
        };
        self.selection = Some(DocSelection::new(
            DocPos::new(bid, self.active_edit.anchor),
            DocPos::new(bid, self.active_edit.focus),
        ));
        if self.active_edit.preedit().is_none() {
            self.refresh_frozen_projection();
            self.sync_popup_after_change();
        }
    }

    /// Switches between `LivePreview`, `Source`, and `Reading` while preserving the top visible
    /// block's scroll anchor within `< 24px` (LP-2).
    pub fn set_view_mode(&mut self, next: ViewMode, tx: &mut Tx) {
        if self.view_mode == next {
            return;
        }
        self.flush_active_table_cell();
        self.sync_active_edit_to_doc();

        // Capture top visible block anchor before mode transition.
        let anchor_idx = self
            .visible_block_range
            .start
            .min(self.doc.block_count().saturating_sub(1));
        let anchor_block_id = self
            .doc
            .block_by_index(anchor_idx)
            .map(|b| b.id)
            .unwrap_or(BlockId(1));
        let anchor_top_in_viewport = self
            .block_rects
            .get(&anchor_block_id)
            .map_or(0.0, |r| (r[1] - self.viewport_rect[1]).clamp(-200.0, 200.0));
        self.last_mode_switch_anchor = Some((anchor_block_id, anchor_top_in_viewport));

        self.view_mode = next;
        self.hovered_link = None;
        self.bump_structure();

        if next == ViewMode::Reading {
            self.active_edit.focused = false;
            self.active_block = None;
            tx.blur();
        } else if let Some(bid) = self.active_block {
            self.active_edit.focused = true;
            tx.focus(Self::active_input_key(bid), false);
        }
        self.refresh_frozen_projection();

        // Anchor the top visible block at its exact previous viewport offset.
        tx.scroll_key_to(
            Self::block_row_key(anchor_block_id),
            anchor_top_in_viewport.max(0.0),
        );
        tx.instant();
    }

    /// Selects the entire document across all blocks (`⌘A`).
    pub fn select_all_document(&mut self, tx: &mut Tx) {
        self.sync_active_edit_to_doc();
        let all = self.doc.select_all();
        self.set_doc_selection(all, tx);
        self.status_message = Some(format!("已全选 {} 个块", self.doc.block_count()));
    }

    /// Copies the current selection (single-block or cross-block) as 100% lossless Markdown (`⌘C`).
    pub fn copy_current_selection(&mut self, tx: &mut Tx) -> Option<String> {
        self.sync_active_edit_to_doc();
        let sel = self.selection?;
        if sel.is_collapsed() {
            return None;
        }
        let md = self.doc.extract_markdown(sel)?;
        tx.copy(md.clone());
        self.last_copied_markdown = Some(md.clone());
        self.status_message = Some(format!("已复制 {} 字节原始 Markdown", md.len()));
        Some(md)
    }

    /// Cuts the current selection as lossless Markdown and deletes it atomically (`⌘X`).
    pub fn cut_current_selection(&mut self, tx: &mut Tx) -> Option<String> {
        let copied = self.copy_current_selection(tx)?;
        if self.view_mode != ViewMode::Reading {
            self.replace_current_selection("", tx);
        }
        Some(copied)
    }

    /// Atomically replaces the current selection (single or cross-block) in `DocumentBuffer`
    /// as a single Undoable step and focuses the surviving block at the post-edit caret.
    pub fn replace_current_selection(&mut self, replacement: &str, tx: &mut Tx) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        self.sync_active_edit_to_doc();
        let Some(sel) = self.selection else {
            return;
        };
        if let Ok(new_pos) = self.doc.replace_selection(sel, replacement) {
            self.bump_structure();
            self.preferred_visual_x = None;
            self.preferred_visual_col = None;
            self.focus_block_from_doc(
                new_pos.block_id,
                new_pos.utf8_offset,
                new_pos.utf8_offset,
                tx,
            );
        }
    }

    /// Splits the active block at the current caret (or replaces selection with `\n`) as one Undo step.
    pub fn split_active_block(&mut self, tx: &mut Tx) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        self.sync_active_edit_to_doc();
        let Some(bid) = self.active_block else {
            return;
        };
        let sel = self
            .selection
            .unwrap_or_else(|| DocSelection::collapsed(DocPos::new(bid, self.active_edit.focus)));
        let res = if sel.is_collapsed() {
            self.doc.split_block(sel.focus)
        } else {
            self.doc.replace_selection(sel, "\n")
        };
        if let Ok(new_pos) = res {
            self.bump_structure();
            self.preferred_visual_x = None;
            self.preferred_visual_col = None;
            self.focus_block_from_doc(
                new_pos.block_id,
                new_pos.utf8_offset,
                new_pos.utf8_offset,
                tx,
            );
            tx.scroll_into_view(Self::block_row_key(new_pos.block_id));
        }
    }

    /// Merges the active block into the preceding block (Backspace at byte 0).
    pub fn merge_active_with_previous(&mut self, tx: &mut Tx) -> bool {
        if self.view_mode == ViewMode::Reading {
            return false;
        }
        self.sync_active_edit_to_doc();
        let Some(bid) = self.active_block else {
            return false;
        };
        match self.doc.merge_with_previous(bid) {
            Ok(Some(new_pos)) => {
                self.bump_structure();
                self.preferred_visual_x = None;
                self.preferred_visual_col = None;
                self.focus_block_from_doc(
                    new_pos.block_id,
                    new_pos.utf8_offset,
                    new_pos.utf8_offset,
                    tx,
                );
                tx.scroll_into_view(Self::block_row_key(new_pos.block_id));
                true
            }
            _ => false,
        }
    }

    /// Merges the next block into the active block (forward Delete at block end).
    pub fn merge_active_with_next(&mut self, tx: &mut Tx) -> bool {
        if self.view_mode == ViewMode::Reading {
            return false;
        }
        self.sync_active_edit_to_doc();
        let Some(bid) = self.active_block else {
            return false;
        };
        match self.doc.merge_with_next(bid) {
            Ok(Some(new_pos)) => {
                self.bump_structure();
                self.preferred_visual_x = None;
                self.preferred_visual_col = None;
                self.focus_block_from_doc(
                    new_pos.block_id,
                    new_pos.utf8_offset,
                    new_pos.utf8_offset,
                    tx,
                );
                true
            }
            _ => false,
        }
    }

    /// Unified document-level Undo (`⌘Z`) restoring exact block focus and cursor/selection.
    pub fn undo(&mut self, tx: &mut Tx) -> bool {
        self.flush_active_table_cell();
        self.sync_active_edit_to_doc();
        let Some(restored) = self.doc.undo() else {
            return false;
        };
        self.bump_structure();
        self.apply_restored_selection(restored, tx);
        true
    }

    /// Unified document-level Redo (`⇧⌘Z` / `⌘Y`) restoring exact block focus and cursor/selection.
    pub fn redo(&mut self, tx: &mut Tx) -> bool {
        self.flush_active_table_cell();
        self.sync_active_edit_to_doc();
        let Some(restored) = self.doc.redo() else {
            return false;
        };
        self.bump_structure();
        self.apply_restored_selection(restored, tx);
        true
    }

    fn apply_restored_selection(&mut self, restored: DocSelection, tx: &mut Tx) {
        if restored.anchor.block_id == restored.focus.block_id {
            self.load_active_block_internal(
                restored.focus.block_id,
                restored.anchor.utf8_offset,
                restored.focus.utf8_offset,
            );
            if self.view_mode != ViewMode::Reading {
                tx.focus(Self::active_input_key(restored.focus.block_id), false);
            }
            tx.scroll_into_view(Self::block_row_key(restored.focus.block_id));
        } else {
            // Never flush stale pre-undo `active_edit` back into the just-restored `self.doc`.
            self.selection = Some(restored);
            self.active_edit.focused = false;
            self.active_block = None;
            self.popup_armed = false;
            tx.focus("kb-poc-root", false);
            self.refresh_frozen_projection();
            tx.scroll_into_view(Self::block_row_key(restored.focus.block_id));
        }
    }

    /// Moves cursor vertically (`delta = -1` Up, `+1` Down) across blocks while preserving
    /// target visual X coordinate (including stepping smoothly across rich blocks like images/tables).
    pub fn move_across_blocks_vertical(
        &mut self,
        delta: isize,
        extend_selection: bool,
        tx: &mut Tx,
    ) -> bool {
        self.sync_active_edit_to_doc();
        let curr_pos = self
            .selection
            .map(|s| s.focus)
            .or_else(|| {
                self.active_block
                    .map(|id| DocPos::new(id, self.active_edit.focus))
            })
            .unwrap_or_else(|| self.doc.first_pos());

        let Some(curr_idx) = self.doc.block_index(curr_pos.block_id) else {
            return false;
        };
        let next_idx_i = curr_idx as isize + delta;
        if next_idx_i < 0 || next_idx_i >= self.doc.block_count() as isize {
            return false;
        }

        // Capture preferred visual column / X if this is the start of a vertical motion run.
        if self.preferred_visual_col.is_none()
            && let Some(curr_block) = self.doc.block(curr_pos.block_id)
        {
            let col = visual_col_on_line(&curr_block.raw, curr_pos.utf8_offset);
            self.preferred_visual_col = Some(col);
            self.preferred_visual_x = Some(col as f32 * 8.2);
        }
        let target_col = self.preferred_visual_col.unwrap_or(0);
        let target_x_rel = self.preferred_visual_x.unwrap_or(target_col as f32 * 8.2);

        // Step across non-textual atomic blocks (e.g., thematic break / image embed / table)
        // when navigating with plain Up/Down, preserving `preferred_visual_x` across the jump.
        let mut idx = next_idx_i as usize;
        if !extend_selection {
            while idx < self.doc.block_count() {
                if matches!(self.doc.blocks()[idx].kind, BlockKind::ThematicBreak) {
                    let cand = idx as isize + delta;
                    if cand < 0 || cand >= self.doc.block_count() as isize {
                        break;
                    }
                    idx = cand as usize;
                } else {
                    break;
                }
            }
        }

        let target_block = self.doc.blocks()[idx].clone();
        let target_id = target_block.id;
        let fallback_off = if delta > 0 {
            byte_offset_on_first_line_for_col(&target_block.raw, target_col)
        } else {
            byte_offset_on_last_line_for_col(&target_block.raw, target_col)
        };

        let anchor = if extend_selection {
            self.selection.map_or(curr_pos, |s| s.anchor)
        } else {
            DocPos::new(target_id, fallback_off)
        };

        // If target block is mounted and has a known layout rect, refine with Rune's exact hit-test
        // (for textual blocks that expose `kb-blk-text-{id}` when inactive).
        let is_plain_text_target = matches!(
            target_block.kind,
            BlockKind::Paragraph
                | BlockKind::Heading { .. }
                | BlockKind::ListItem { .. }
                | BlockKind::Blockquote { .. }
                | BlockKind::CodeFence { .. }
        );
        if let Some(&rect) = self.block_rects.get(&target_id)
            && is_plain_text_target
        {
            let sample_x = rect[0] + target_x_rel.clamp(2.0, (rect[2] - 4.0).max(2.0));
            let sample_y = if delta > 0 {
                rect[1] + 10.0_f32.min(rect[3] * 0.5)
            } else {
                (rect[1] + rect[3] - 10.0).max(rect[1] + rect[3] * 0.5)
            };
            let key = Self::block_text_key(target_id);
            let keep_x = self.preferred_visual_x;
            let keep_col = self.preferred_visual_col;
            tx.text_offset_at(
                key,
                sample_x,
                sample_y,
                move |s: &mut KbPocState, disp, tx| {
                    let Some(blk) = s.doc.block(target_id).cloned() else {
                        return;
                    };
                    let off = match disp {
                        Some(d) => {
                            let (pt, kb) = s.themes(false);
                            let proj = pigcode_kb::project_block(&blk, None, s.view_mode);
                            let dec = to_rune_decorations(&blk, &proj, s.view_mode, &kb, &pt);
                            dec.display_mapper.display_to_authored(&blk.raw, d)
                        }
                        None => fallback_off,
                    };
                    let next_focus = DocPos::new(target_id, off);
                    if extend_selection {
                        s.set_doc_selection(DocSelection::new(anchor, next_focus), tx);
                    } else {
                        s.activate_block_range(target_id, off, off, tx);
                    }
                    s.preferred_visual_x = keep_x;
                    s.preferred_visual_col = keep_col;
                    tx.scroll_into_view(Self::block_row_key(target_id));
                },
            );
            return true;
        }

        if extend_selection {
            self.set_doc_selection(
                DocSelection::new(anchor, DocPos::new(target_id, fallback_off)),
                tx,
            );
        } else {
            let keep_x = self.preferred_visual_x;
            let keep_col = self.preferred_visual_col;
            self.activate_block_range(target_id, fallback_off, fallback_off, tx);
            self.preferred_visual_x = keep_x;
            self.preferred_visual_col = keep_col;
        }
        tx.scroll_into_view(Self::block_row_key(target_id));
        true
    }

    /// Moves horizontally across block boundaries (`Left` at offset 0, `Right` at end).
    pub fn move_across_blocks_horizontal(
        &mut self,
        forward: bool,
        extend_selection: bool,
        tx: &mut Tx,
    ) -> bool {
        self.sync_active_edit_to_doc();
        let curr_pos = self
            .selection
            .map(|s| s.focus)
            .or_else(|| {
                self.active_block
                    .map(|id| DocPos::new(id, self.active_edit.focus))
            })
            .unwrap_or_else(|| self.doc.first_pos());
        let Some(curr_idx) = self.doc.block_index(curr_pos.block_id) else {
            return false;
        };
        let target_idx = if forward {
            if curr_idx + 1 >= self.doc.block_count() {
                return false;
            }
            curr_idx + 1
        } else {
            if curr_idx == 0 {
                return false;
            }
            curr_idx - 1
        };
        let target = &self.doc.blocks()[target_idx];
        let target_off = if forward { 0 } else { target.raw.len() };
        let target_pos = DocPos::new(target.id, target_off);
        self.preferred_visual_x = None;
        self.preferred_visual_col = None;
        if extend_selection {
            let anchor = self.selection.map_or(curr_pos, |s| s.anchor);
            self.set_doc_selection(DocSelection::new(anchor, target_pos), tx);
        } else {
            self.activate_block_at(target_pos.block_id, target_pos.utf8_offset, tx);
        }
        tx.scroll_into_view(Self::block_row_key(target_pos.block_id));
        true
    }

    /// Toggles a task list checkbox (`- [ ]` <-> `- [x]`) directly in `DocumentBuffer` with Undo (LP-4).
    pub fn toggle_task_checkbox(&mut self, block_id: BlockId, tx: &mut Tx) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        self.sync_active_edit_to_doc();
        if let Ok(checked) = self.doc.toggle_task_checkbox(block_id) {
            self.layout_epoch = self.layout_epoch.saturating_add(1);
            if self.active_block == Some(block_id)
                && let Some(block) = self.doc.block(block_id)
            {
                let caret = clamp_to_char_boundary(&block.raw, self.active_edit.focus);
                self.active_edit.replace_text(block.raw.clone());
                self.active_edit.set_caret(caret);
                self.refresh_frozen_projection();
            }
            self.status_message = Some(if checked {
                "任务已标记完成（可 ⌘Z 撤销）".into()
            } else {
                "任务已取消完成（可 ⌘Z 撤销）".into()
            });
            tx.instant();
        }
    }

    /// Toggles collapse state of a Callout block.
    pub fn toggle_callout_collapse(&mut self, block_id: BlockId) {
        if !self.collapsed_callouts.remove(&block_id) {
            self.collapsed_callouts.insert(block_id);
        }
        self.bump_structure();
    }

    /// Toggles a GFM table block between native grid editing and raw Markdown source editing.
    pub fn toggle_block_source_override(&mut self, block_id: BlockId, tx: &mut Tx) {
        self.flush_active_table_cell();
        if self.source_override_blocks.remove(&block_id) {
            self.sync_active_edit_to_doc();
            if self.active_block == Some(block_id) {
                self.active_block = None;
                self.active_edit.focused = false;
                tx.blur();
            }
        } else {
            self.source_override_blocks.insert(block_id);
            self.activate_block_at(block_id, 0, tx);
        }
        self.bump_structure();
    }

    /// Opens an inline cell editor inside a GFM Table block.
    pub fn begin_edit_table_cell(
        &mut self,
        block_id: BlockId,
        row_index: Option<usize>,
        col_index: usize,
        tx: &mut Tx,
    ) {
        if self.view_mode == ViewMode::Reading {
            return;
        }
        self.flush_active_table_cell();
        self.sync_active_edit_to_doc();
        self.active_block = None;
        self.active_edit.focused = false;

        let cell_text = self
            .doc
            .block(block_id)
            .and_then(|b| match &b.kind {
                BlockKind::Table { table } => match row_index {
                    None => table.header.get(col_index).map(|c| c.text.clone()),
                    Some(r) => table
                        .rows
                        .get(r)
                        .and_then(|row| row.get(col_index))
                        .map(|c| c.text.clone()),
                },
                _ => None,
            })
            .unwrap_or_default();

        let mut edit = TextEdit::new(cell_text);
        edit.set_caret(edit.text.len());
        edit.focused = true;
        self.active_table_cell = Some(ActiveTableCell {
            block_id,
            row_index,
            col_index,
            edit,
        });
        tx.focus(
            Self::table_cell_input_key(block_id, row_index, col_index),
            false,
        );
    }

    #[must_use]
    pub fn table_cell_input_key(
        block_id: BlockId,
        row_index: Option<usize>,
        col_index: usize,
    ) -> String {
        match row_index {
            None => format!("kb-tbl-{}-h-{col_index}", block_id.0),
            Some(r) => format!("kb-tbl-{}-r{r}-c{col_index}", block_id.0),
        }
    }

    /// Commits any pending inline GFM table cell edit back into `DocumentBuffer` (with Undo).
    pub fn flush_active_table_cell(&mut self) {
        let Some(cell) = self.active_table_cell.take() else {
            return;
        };
        if self
            .doc
            .update_table_cell(
                cell.block_id,
                cell.row_index,
                cell.col_index,
                &cell.edit.text,
            )
            .is_ok()
        {
            self.layout_epoch = self.layout_epoch.saturating_add(1);
        }
    }

    /// Advances to the next/previous table cell on `Tab` / `Shift+Tab` / `Enter`.
    pub fn advance_table_cell(&mut self, forward: bool, tx: &mut Tx) {
        let Some(curr) = self.active_table_cell.clone() else {
            return;
        };
        self.flush_active_table_cell();
        let Some(block) = self.doc.block(curr.block_id) else {
            return;
        };
        let BlockKind::Table { table } = &block.kind else {
            return;
        };
        let cols = table.header.len().max(1);
        let total_rows = 1 + table.rows.len();
        let linear_row = match curr.row_index {
            None => 0,
            Some(r) => r + 1,
        };
        let idx = linear_row * cols + curr.col_index;
        let total_cells = total_rows * cols;
        let next = if forward {
            idx + 1
        } else if idx > 0 {
            idx - 1
        } else {
            total_cells
        };
        if next >= total_cells {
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
        self.begin_edit_table_cell(curr.block_id, next_row_opt, next_col, tx);
    }

    /// Detects active `[[` or `/` completion trigger (strictly disabled during IME Preedit!).
    #[must_use]
    pub fn active_completion_trigger(&self) -> Option<(BlockId, CompletionTrigger)> {
        if !self.popup_armed
            || self.view_mode == ViewMode::Reading
            || self.active_edit.preedit().is_some()
        {
            return None;
        }
        let bid = self.active_block?;
        if self.active_edit.anchor != self.active_edit.focus {
            return None;
        }
        let pos = DocPos::new(bid, self.active_edit.focus);
        let trigger = self.doc.completion_trigger_at(pos)?;
        if self.popup_dismissed_at == Some((bid, trigger.replace_range.start)) {
            return None;
        }
        Some((bid, trigger))
    }

    /// Returns filtered completion popup items for the current `[[` or `/` trigger.
    #[must_use]
    pub fn completion_candidates(&self) -> Vec<KbPopupItem> {
        let Some((_, trigger)) = self.active_completion_trigger() else {
            return Vec::new();
        };
        match trigger.kind {
            CompletionKind::Wikilink => filter_wikilink_candidates(&trigger.query),
            CompletionKind::Slash => filter_slash_candidates(&trigger.query),
        }
    }

    fn sync_popup_after_change(&mut self) {
        let t0 = Instant::now();
        let Some((bid, trigger)) = self.active_completion_trigger() else {
            self.popup_armed = false;
            self.popup_active_idx = 0;
            if let Some((d_bid, d_start)) = self.popup_dismissed_at
                && (self.active_block != Some(d_bid) || self.active_edit.focus <= d_start)
            {
                self.popup_dismissed_at = None;
            }
            return;
        };
        let items = match trigger.kind {
            CompletionKind::Wikilink => filter_wikilink_candidates(&trigger.query),
            CompletionKind::Slash => filter_slash_candidates(&trigger.query),
        };
        self.last_popup_filter_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let _ = bid;
        if items.is_empty() {
            self.popup_active_idx = 0;
        } else if self.popup_active_idx >= items.len() {
            self.popup_active_idx = items.len() - 1;
        }
    }

    /// Accepts completion popup candidate `idx`, inserting the full wikilink or slash template
    /// and placing the caret past `]]` so Live Preview immediately collapses the syntax markers (LP-4).
    pub fn accept_completion_candidate(&mut self, idx: usize, tx: &mut Tx) -> bool {
        let Some((bid, trigger)) = self.active_completion_trigger() else {
            return false;
        };
        let items = self.completion_candidates();
        let Some(item) = items.get(idx) else {
            return false;
        };
        let insert = if item.is_wikilink {
            // Append a trailing space so caret sits strictly outside `[node.start, node.end]`,
            // causing `project_block` to immediately collapse `[[target|alias]]` into rendered form!
            format!("{} ", item.insert_text)
        } else {
            item.insert_text.clone()
        };

        let sel = DocSelection::new(
            DocPos::new(bid, trigger.replace_range.start),
            DocPos::new(bid, trigger.replace_range.end),
        );
        if let Ok(new_pos) = self.doc.replace_selection(sel, &insert) {
            self.popup_armed = false;
            self.popup_active_idx = 0;
            self.popup_dismissed_at = None;
            self.bump_structure();
            self.preferred_visual_x = None;
            self.preferred_visual_col = None;
            self.focus_block_from_doc(
                new_pos.block_id,
                new_pos.utf8_offset,
                new_pos.utf8_offset,
                tx,
            );
            self.status_message = Some(format!("已插入 {}", item.title));
            return true;
        }
        false
    }

    /// Handles clicking on a rendered wikilink / external link / tag inside either an inactive
    /// static block or an active `text_input`:
    /// - In `Reading` mode or with `⌘`/`Ctrl` held: navigates to `target`.
    /// - On plain click in `LivePreview` / `Source`: places the caret squarely inside the clicked
    ///   link's authored UTF-8 range so raw `[[target|alias]]` / `[label](url)` reveals on frame 0
    ///   (never snapping back to byte 0 when Rune's `on_link` reports `tx.press_point() == None`).
    pub fn activate_block_on_link_click(&mut self, block_id: BlockId, target: &str, tx: &mut Tx) {
        if self.view_mode == ViewMode::Reading || tx.mods().cmd || tx.mods().ctrl {
            self.navigate_to_link(target, tx.link_rect());
            return;
        }
        if let Some(p) = tx.press_point()
            && self.active_block != Some(block_id)
        {
            self.handle_inactive_block_pointer_down(
                block_id,
                p.window_x,
                p.window_y,
                tx.mods().shift,
                false,
                tx,
            );
            return;
        }

        // Resolve the clicked link's authored UTF-8 byte range in `block_id`.
        let resolved_offset = self.doc.block(block_id).and_then(|block| {
            let proj = pigcode_kb::project_block(block, None, self.view_mode);
            let link = proj.links.iter().find(|l| l.target == target)?;
            let raw_slice = block
                .raw
                .get(link.range.start..link.range.end)
                .unwrap_or("");
            let inner_delta = if raw_slice.starts_with("![[") {
                3
            } else if raw_slice.starts_with("[[") {
                2
            } else if raw_slice.starts_with('[') {
                1
            } else {
                0
            };
            let cand = (link.range.start + inner_delta).min(link.range.end);
            Some(clamp_to_char_boundary(&block.raw, cand))
        });

        if let Some(off) = resolved_offset {
            self.activate_block_at(block_id, off, tx);
        } else if let Some(lr) = tx.link_rect()
            && self.active_block != Some(block_id)
        {
            self.handle_inactive_block_pointer_down(
                block_id,
                lr[0] + lr[2] * 0.5,
                lr[1] + lr[3] * 0.5,
                tx.mods().shift,
                false,
                tx,
            );
        } else {
            self.activate_block_at(block_id, 0, tx);
        }
    }

    /// Handles navigating to a clicked wikilink or external link (`⌘+Click` in edit modes, direct click in Reading).
    pub fn navigate_to_link(&mut self, target: &str, link_rect: Option<[f32; 4]>) {
        self.last_clicked_link = Some((target.to_owned(), link_rect));
        self.hovered_link = None;
        self.status_message = Some(format!("已触发双链跳转 → {target}"));
    }
}

/// Active `text_input` pre-editor key interceptor (LP-1, LP-3, LP-4).
pub fn handle_active_input_key(s: &mut KbPocState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // 1. LP-1 Preedit-freeze guard: NEVER split blocks, merge blocks, move across blocks,
    //    or hijack completion popups while Chinese IME composition is active!
    //    Matches `composer.rs`: consume Enter/Escape/Up/Down/Tab during Preedit so Rune's
    //    editor never cancels preedit, splits blocks, or submits prematurely.
    if s.active_edit.preedit().is_some() {
        if matches!(
            ev.key,
            Key::Enter | Key::Escape | Key::Up | Key::Down | Key::Tab
        ) {
            s.preedit_blocked_keys += 1;
            return true;
        }
        return false;
    }

    let primary = ev.mods.cmd || ev.mods.ctrl;

    // 2. Mode switching shortcuts (`⌘1` / `⌘2` / `⌘3`)
    if primary && !ev.mods.alt {
        match ev.key {
            Key::Command('1') => {
                s.set_view_mode(ViewMode::LivePreview, tx);
                return true;
            }
            Key::Command('2') => {
                s.set_view_mode(ViewMode::Source, tx);
                return true;
            }
            Key::Command('3') => {
                s.set_view_mode(ViewMode::Reading, tx);
                return true;
            }
            Key::Command('z') | Key::Command('Z') => {
                if ev.mods.shift {
                    s.redo(tx);
                } else {
                    s.undo(tx);
                }
                return true;
            }
            Key::Command('y') | Key::Command('Y') => {
                s.redo(tx);
                return true;
            }
            Key::Command('a') | Key::Command('A') => {
                s.select_all_document(tx);
                return true;
            }
            _ => {}
        }
    }

    // 3. Completion popup keyboard navigation (LP-4)
    if s.active_completion_trigger().is_some() {
        let items = s.completion_candidates();
        match ev.key {
            Key::Down if !items.is_empty() => {
                s.popup_active_idx = (s.popup_active_idx + 1) % items.len();
                return true;
            }
            Key::Up if !items.is_empty() => {
                s.popup_active_idx = if s.popup_active_idx == 0 {
                    items.len() - 1
                } else {
                    s.popup_active_idx - 1
                };
                return true;
            }
            Key::Enter | Key::Tab if !items.is_empty() => {
                return s.accept_completion_candidate(s.popup_active_idx, tx);
            }
            Key::Escape => {
                if let Some((bid, tr)) = s.active_completion_trigger() {
                    s.popup_dismissed_at = Some((bid, tr.replace_range.start));
                }
                s.popup_armed = false;
                return true;
            }
            _ => {}
        }
    }

    let Some(bid) = s.active_block else {
        return false;
    };
    let input_key = KbPocState::active_input_key(bid);

    // 4. Block split (`Enter`) and block merge (`Backspace` at 0 / `Delete` at end)
    match ev.key {
        Key::Enter if !primary && !ev.mods.alt => {
            let is_multiline_kind = s.doc.block(bid).is_some_and(|b| {
                matches!(
                    b.kind,
                    BlockKind::CodeFence { .. }
                        | BlockKind::MermaidBlock { .. }
                        | BlockKind::MathBlock { .. }
                        | BlockKind::Callout { .. }
                        | BlockKind::Table { .. }
                )
            });
            // Inside multi-line code/math/callout/table blocks, plain Enter stays inside the block;
            // Shift+Enter or plain Enter on single-line blocks splits into a new block.
            if !is_multiline_kind && !ev.mods.shift {
                s.split_active_block(tx);
                return true;
            }
            return false;
        }
        Key::Backspace if !primary && !ev.mods.alt => {
            if s.active_edit.anchor == 0 && s.active_edit.focus == 0 {
                return s.merge_active_with_previous(tx);
            }
        }
        Key::Delete if !primary && !ev.mods.alt => {
            let end = s.active_edit.text.len();
            if s.active_edit.anchor == end && s.active_edit.focus == end {
                return s.merge_active_with_next(tx);
            }
        }
        Key::Up if !primary && !ev.mods.alt => {
            let at_top = tx
                .input_at_visual_edge(&input_key, true)
                .unwrap_or_else(|| {
                    !s.active_edit.text[..s.active_edit.focus.min(s.active_edit.text.len())]
                        .contains('\n')
                });
            if at_top {
                return s.move_across_blocks_vertical(-1, ev.mods.shift, tx);
            }
        }
        Key::Down if !primary && !ev.mods.alt => {
            let at_bottom = tx
                .input_at_visual_edge(&input_key, false)
                .unwrap_or_else(|| {
                    !s.active_edit.text[s.active_edit.focus.min(s.active_edit.text.len())..]
                        .contains('\n')
                });
            if at_bottom {
                return s.move_across_blocks_vertical(1, ev.mods.shift, tx);
            }
        }
        Key::Left if !primary && !ev.mods.alt => {
            if s.active_edit.focus == 0 && (ev.mods.shift || s.active_edit.anchor == 0) {
                return s.move_across_blocks_horizontal(false, ev.mods.shift, tx);
            }
            s.preferred_visual_x = None;
            s.preferred_visual_col = None;
        }
        Key::Right if !primary && !ev.mods.alt => {
            let end = s.active_edit.text.len();
            if s.active_edit.focus == end && (ev.mods.shift || s.active_edit.anchor == end) {
                return s.move_across_blocks_horizontal(true, ev.mods.shift, tx);
            }
            s.preferred_visual_x = None;
            s.preferred_visual_col = None;
        }
        _ => {}
    }

    false
}

/// Root-level key handler (`on_key_preview` + `App::on_key_capture` / `spec.on_key`) handling
/// document-wide shortcuts when cross-block selection is active or no `text_input` is focused.
pub fn handle_document_key(s: &mut KbPocState, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if s.active_edit.preedit().is_some() {
        return false;
    }

    let primary = ev.mods.cmd || ev.mods.ctrl;

    // If a table cell editor is focused, let its own key handler run (except global Undo/Redo).
    if s.active_table_cell.is_some() {
        if primary && matches!(ev.key, Key::Command('z') | Key::Command('Z')) {
            if ev.mods.shift {
                s.redo(tx);
            } else {
                s.undo(tx);
            }
            return true;
        }
        return false;
    }

    // If single-block text_input has focus and NOT in cross-block selection, `on_input_key` owns it.
    if tx.text_focused() && !s.is_cross_block_selection() {
        return false;
    }

    if primary && !ev.mods.alt {
        match ev.key {
            Key::Command('1') => {
                s.set_view_mode(ViewMode::LivePreview, tx);
                return true;
            }
            Key::Command('2') => {
                s.set_view_mode(ViewMode::Source, tx);
                return true;
            }
            Key::Command('3') => {
                s.set_view_mode(ViewMode::Reading, tx);
                return true;
            }
            Key::Command('a') | Key::Command('A') => {
                s.select_all_document(tx);
                return true;
            }
            Key::Command('c') | Key::Command('C') => {
                return s.copy_current_selection(tx).is_some();
            }
            Key::Command('x') | Key::Command('X') => {
                return s.cut_current_selection(tx).is_some();
            }
            Key::Command('z') | Key::Command('Z') => {
                if ev.mods.shift {
                    s.redo(tx);
                } else {
                    s.undo(tx);
                }
                return true;
            }
            Key::Command('y') | Key::Command('Y') => {
                s.redo(tx);
                return true;
            }
            _ => {}
        }
    }

    // Cross-block selection editing & navigation when document selection spans multiple blocks.
    if s.is_cross_block_selection() {
        match &ev.key {
            Key::Backspace | Key::Delete => {
                s.replace_current_selection("", tx);
                return true;
            }
            Key::Enter => {
                s.replace_current_selection("\n", tx);
                return true;
            }
            Key::Text(txt) if !primary && !ev.mods.alt => {
                let text_owned = txt.clone();
                s.replace_current_selection(&text_owned, tx);
                return true;
            }
            Key::Escape => {
                if let Some(sel) = s.selection {
                    s.activate_block_at(sel.focus.block_id, sel.focus.utf8_offset, tx);
                }
                return true;
            }
            Key::Up => {
                return s.move_across_blocks_vertical(-1, ev.mods.shift, tx);
            }
            Key::Down => {
                return s.move_across_blocks_vertical(1, ev.mods.shift, tx);
            }
            Key::Left => {
                if !ev.mods.shift
                    && let Some(sel) = s.selection
                    && let Some((start, _)) = s.doc.normalize_selection(sel)
                {
                    s.activate_block_at(start.block_id, start.utf8_offset, tx);
                    return true;
                }
                return s.move_across_blocks_horizontal(false, ev.mods.shift, tx);
            }
            Key::Right => {
                if !ev.mods.shift
                    && let Some(sel) = s.selection
                    && let Some((_, end)) = s.doc.normalize_selection(sel)
                {
                    s.activate_block_at(end.block_id, end.utf8_offset, tx);
                    return true;
                }
                return s.move_across_blocks_horizontal(true, ev.mods.shift, tx);
            }
            _ => {}
        }
    }

    false
}

/// Computes display-column offset on the current line of `raw` at UTF-8 byte `offset`.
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
