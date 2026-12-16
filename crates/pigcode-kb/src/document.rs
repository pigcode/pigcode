//! `DocumentBuffer`: block-stream document model, incremental re-parsing, lossless Markdown
//! serialization, cross-block editing, and unified Undo/Redo command stack.

mod lookup;
mod move_section;
mod saved;
use lookup::{CHUNK, Lookup};
use std::collections::VecDeque;
use unicode_width::UnicodeWidthStr;

use crate::model::{
    BlockId, BlockKind, BlockNode, ByteRange, CompletionKind, CompletionTrigger, DocPos,
    DocSelection, Frontmatter, KbError, ViewMode, clamp_to_char_boundary,
};
use crate::parser::{
    ParsedBlock, contains_unescaped_pipe, escape_table_pipes, extract_frontmatter, is_quote_line,
    parse_body_blocks,
};
use crate::projection::{BlockProjection, project_block};

/// Atomic byte splice against the serialized document body (`blocks.join("\n")`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextSplice {
    pub body_start: usize,
    pub deleted: String,
    pub inserted: String,
}

/// An exact byte edit within one preserved block. Offsets and lengths
/// refer to UTF-8 bytes of the block, excluding inter-block separators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockSplice {
    pub index: usize,
    pub start: usize,
    pub removed: usize,
    pub inserted: usize,
}

/// A single undoable/redoable document transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoEntry {
    pub label: String,
    pub splices: Vec<TextSplice>,
    pub selection_before: Option<(usize, usize)>,
    pub selection_after: Option<(usize, usize)>,
}

/// Unified cross-block Undo/Redo command stack with optional batch transactions.
#[derive(Debug, Clone, Default)]
pub struct UndoStack {
    undo: VecDeque<UndoEntry>,
    redo: Vec<UndoEntry>,
    active_tx: Option<UndoEntry>,
    max_entries: usize,
}

impl UndoStack {
    pub fn new(max_entries: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            active_tx: None,
            max_entries: max_entries.max(1),
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    pub fn in_transaction(&self) -> bool {
        self.active_tx.is_some()
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.active_tx = None;
    }

    fn begin_transaction(&mut self, label: impl Into<String>) {
        if self.active_tx.is_none() {
            self.active_tx = Some(UndoEntry {
                label: label.into(),
                splices: Vec::new(),
                selection_before: None,
                selection_after: None,
            });
        }
    }

    fn commit_transaction(&mut self) {
        if let Some(entry) = self.active_tx.take()
            && !entry.splices.is_empty()
        {
            self.push_completed(entry);
        }
    }

    fn record(
        &mut self,
        label: &str,
        splice: TextSplice,
        selection_before: Option<(usize, usize)>,
        selection_after: Option<(usize, usize)>,
    ) {
        if let Some(tx) = self.active_tx.as_mut() {
            if tx.selection_before.is_none() {
                tx.selection_before = selection_before;
            }
            tx.splices.push(splice);
            tx.selection_after = selection_after;
        } else {
            self.push_completed(UndoEntry {
                label: label.to_string(),
                splices: vec![splice],
                selection_before,
                selection_after,
            });
        }
    }

    fn push_completed(&mut self, entry: UndoEntry) {
        self.redo.clear();
        // A full history should not shift thousands of entries per key.
        if self.max_entries == 0 {
            return;
        }
        if self.undo.len() == self.max_entries {
            self.undo.pop_front();
        }
        self.undo.push_back(entry);
    }
}

/// Core in-memory Live Preview document buffer.
///
/// Maintains isolated YAML frontmatter, a non-empty `Vec<BlockNode>` with stable `BlockId`s
/// and per-block `revision` counters, lossless Markdown serialization, incremental block
/// re-parsing, and a unified cross-block `UndoStack`.
#[derive(Debug, Clone)]
pub struct DocumentBuffer {
    frontmatter: Option<Frontmatter>,
    /// Exact newline / blank-line separator between `frontmatter.raw` and `blocks[0]`.
    frontmatter_separator: String,
    blocks: Vec<BlockNode>,
    lookup: Box<Lookup>,
    next_block_id: u64,
    version: u64,
    undo_stack: UndoStack,
}

impl Default for DocumentBuffer {
    fn default() -> Self {
        Self::from_markdown("")
    }
}

impl DocumentBuffer {
    /// Parses a Markdown document into a `DocumentBuffer` with lossless roundtrip guarantee.
    pub fn from_markdown(markdown: &str) -> Self {
        let (frontmatter, frontmatter_separator, body) =
            if let Some(extracted) = extract_frontmatter(markdown) {
                (
                    Some(extracted.frontmatter),
                    extracted.separator,
                    &markdown[extracted.body_start..],
                )
            } else {
                (None, String::new(), markdown)
            };

        let parsed = parse_body_blocks(body);
        let mut next_block_id = 1u64;
        let blocks: Vec<_> = parsed
            .into_iter()
            .map(|pb| {
                let id = BlockId(next_block_id);
                next_block_id += 1;
                BlockNode {
                    id,
                    revision: 1,
                    kind: pb.kind,
                    raw: pb.raw,
                    inline: pb.inline,
                }
            })
            .collect();

        Self {
            frontmatter,
            frontmatter_separator,
            lookup: Box::new(Lookup::build(&blocks)),
            blocks,
            next_block_id,
            version: 1,
            undo_stack: UndoStack::new(2048),
        }
    }

    /// Serializes the full document (including YAML frontmatter) back to exact Markdown.
    pub fn to_markdown(&self) -> String {
        let body_len = self.body_byte_len();
        // A property-only file need not end in a newline. A separator
        // becomes necessary while it has a body, and disappears on undo.
        let separator = if self.frontmatter_separator.is_empty() && body_len > 0 {
            "\n"
        } else {
            &self.frontmatter_separator
        };
        let fm_len = self
            .frontmatter
            .as_ref()
            .map_or(0, |fm| fm.raw.len() + separator.len());
        let mut out = String::with_capacity(fm_len + body_len);
        if let Some(fm) = &self.frontmatter {
            out.push_str(&fm.raw);
            out.push_str(separator);
        }
        for (idx, block) in self.blocks.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&block.raw);
        }
        out
    }

    /// Serializes only the body blocks (excluding frontmatter) joined by `'\n'`.
    pub fn body_markdown(&self) -> String {
        let mut out = String::with_capacity(self.body_byte_len());
        for (idx, block) in self.blocks.iter().enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            out.push_str(&block.raw);
        }
        out
    }

    /// Total UTF-8 byte length of the serialized body (`blocks.join("\n")`).
    pub fn body_byte_len(&self) -> usize {
        self.lookup.len
    }
    pub fn heading_indices(&self) -> &[usize] {
        &self.lookup.headings
    }
    pub fn embed_indices(&self) -> &[usize] {
        &self.lookup.embeds
    }

    /// First editable Markdown line (one-based). The YAML header is not a body block.
    pub fn first_body_line(&self) -> usize {
        self.frontmatter.as_ref().map_or(1, |m| m.line_count + 1)
    }

    pub fn source_line_count(&self) -> usize {
        if self.frontmatter.is_some()
            && self.frontmatter_separator.is_empty()
            && self.lookup.len == 0
        {
            return self.first_body_line() - 1;
        }
        self.first_body_line() - 1 + self.lookup.last_line
    }

    /// Markdown source line at a byte position, independent of visual wrapping.
    pub fn source_line(&self, pos: DocPos) -> Option<usize> {
        let index = self.block_index(pos.block_id)?;
        let line = self.first_body_line() - 1 + self.lookup.lines[index];
        let raw = &self.blocks[index].raw;
        let end = clamp_to_char_boundary(raw, pos.utf8_offset);
        Some(line + raw[..end].matches('\n').count())
    }

    /// The line starts of tables and fenced code can fall inside a block.
    pub fn source_line_start(&self, line: usize) -> Option<DocPos> {
        if line < self.first_body_line() || line > self.source_line_count() {
            return None;
        }
        let relative = line - self.first_body_line() + 1;
        let index = self
            .lookup
            .lines
            .partition_point(|&s| s <= relative)
            .checked_sub(1)?;
        let block = &self.blocks[index];
        let inside = relative - self.lookup.lines[index];
        let offset = if inside == 0 {
            0
        } else {
            block.raw.match_indices('\n').nth(inside - 1)?.0 + 1
        };
        Some(DocPos::new(block.id, offset))
    }

    /// Old and new block ranges of exactly one change. Readers that missed
    /// multiple edits must refresh from the current document.
    pub fn changed_blocks_since(
        &self,
        version: u64,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
        if self.version.checked_sub(version) != Some(1) {
            return None;
        }
        let (first, before, after) = self.lookup.change?;
        Some((first..first + before, first..first + after))
    }

    /// Only report an exact, consecutive edit. If the reader skipped a
    /// version or the edit changed document structure, recompute the view.
    pub fn single_block_edit_since(&self, version: u64) -> Option<usize> {
        if self.version.checked_sub(version) == Some(1) {
            self.lookup.edited
        } else {
            None
        }
    }

    /// A consecutive edit that both starts and ends within the same block.
    /// Window reparses that change block boundaries have no byte shortcut.
    pub fn single_block_splice_since(&self, version: u64) -> Option<BlockSplice> {
        self.single_block_edit_since(version)?;
        self.lookup.splice
    }

    /// Refresh metadata acknowledged by the host while keeping the body,
    /// selection offsets, block IDs, and both undo stacks intact.
    pub fn sync_frontmatter(&mut self, markdown: &str) {
        if let Some(header) = extract_frontmatter(markdown) {
            let ack_of_first_write = self.frontmatter_separator.is_empty()
                && header.body_start < markdown.len()
                && self.frontmatter.as_ref() == Some(&header.frontmatter);
            self.frontmatter = Some(header.frontmatter);
            if !ack_of_first_write {
                self.frontmatter_separator = header.separator;
            }
        } else {
            self.frontmatter = None;
            self.frontmatter_separator.clear();
        }
    }

    pub fn frontmatter(&self) -> Option<&Frontmatter> {
        self.frontmatter.as_ref()
    }

    pub fn blocks(&self) -> &[BlockNode] {
        &self.blocks
    }

    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn block(&self, id: BlockId) -> Option<&BlockNode> {
        self.block_index(id).map(|i| &self.blocks[i])
    }

    pub fn block_index(&self, id: BlockId) -> Option<usize> {
        self.lookup.positions.get(&id).copied()
    }

    pub fn block_by_index(&self, index: usize) -> Option<&BlockNode> {
        self.blocks.get(index)
    }

    pub fn first_pos(&self) -> DocPos {
        DocPos::new(self.blocks[0].id, 0)
    }

    pub fn last_pos(&self) -> DocPos {
        let last = self.blocks.last().expect("blocks is always non-empty");
        DocPos::new(last.id, last.raw.len())
    }

    /// Returns a `DocSelection` covering the entire document body (`⌘A`).
    pub fn select_all(&self) -> DocSelection {
        DocSelection::new(self.first_pos(), self.last_pos())
    }

    /// Normalizes a `DocSelection` into `(start, end)` ordered in document order with offsets
    /// clamped to valid UTF-8 char boundaries.
    pub fn normalize_selection(&self, selection: DocSelection) -> Option<(DocPos, DocPos)> {
        let a_idx = self.block_index(selection.anchor.block_id)?;
        let f_idx = self.block_index(selection.focus.block_id)?;
        let a_off = clamp_to_char_boundary(&self.blocks[a_idx].raw, selection.anchor.utf8_offset);
        let f_off = clamp_to_char_boundary(&self.blocks[f_idx].raw, selection.focus.utf8_offset);
        let a = DocPos::new(self.blocks[a_idx].id, a_off);
        let f = DocPos::new(self.blocks[f_idx].id, f_off);
        if (a_idx, a_off) <= (f_idx, f_off) {
            Some((a, f))
        } else {
            Some((f, a))
        }
    }

    /// Converts a logical `DocPos` into a body UTF-8 byte offset.
    pub fn doc_pos_to_body_offset(&self, pos: DocPos) -> Option<usize> {
        let idx = self.block_index(pos.block_id)?;
        Some(
            self.block_body_start(idx)
                + clamp_to_char_boundary(&self.blocks[idx].raw, pos.utf8_offset),
        )
    }

    /// Converts a body UTF-8 byte offset back into a valid `DocPos`.
    pub fn body_offset_to_doc_pos(&self, body_offset: usize) -> DocPos {
        let (idx, off) = self.body_offset_to_block_loc(body_offset);
        DocPos::new(self.blocks[idx].id, off)
    }

    fn body_offset_to_block_loc(&self, body_offset: usize) -> (usize, usize) {
        let group = self
            .lookup
            .starts
            .partition_point(|&start| start <= body_offset)
            .saturating_sub(1);
        let mut acc = self.lookup.starts[group];
        let last_idx = self.blocks.len() - 1;
        for (idx, block) in self.blocks.iter().enumerate().skip(group * CHUNK) {
            let block_end = acc + block.raw.len();
            if body_offset <= block_end || idx == last_idx {
                let rel = body_offset.saturating_sub(acc).min(block.raw.len());
                let clamped = clamp_to_char_boundary(&block.raw, rel);
                return (idx, clamped);
            }
            acc = block_end + 1;
        }
        let last = &self.blocks[last_idx];
        (last_idx, last.raw.len())
    }

    /// Computes the active UTF-8 `ByteRange` of `selection` intersected with `block_id`,
    /// or `None` if `selection` does not intersect that block.
    pub fn selection_in_block(
        &self,
        block_id: BlockId,
        selection: Option<DocSelection>,
    ) -> Option<ByteRange> {
        let sel = selection?;
        let target_idx = self.block_index(block_id)?;
        let (start, end) = self.normalize_selection(sel)?;
        let start_idx = self.block_index(start.block_id)?;
        let end_idx = self.block_index(end.block_id)?;
        if target_idx < start_idx || target_idx > end_idx {
            return None;
        }
        let block_len = self.blocks[target_idx].raw.len();
        let range = if start_idx == end_idx {
            ByteRange::new(start.utf8_offset, end.utf8_offset)
        } else if target_idx == start_idx {
            ByteRange::new(start.utf8_offset, block_len)
        } else if target_idx == end_idx {
            ByteRange::new(0, end.utf8_offset)
        } else {
            ByteRange::new(0, block_len)
        };
        Some(range)
    }

    /// Projects a block by `BlockId` against an optional document-level `DocSelection` and `ViewMode`.
    pub fn project_block(
        &self,
        block_id: BlockId,
        selection: Option<DocSelection>,
        mode: ViewMode,
    ) -> Option<BlockProjection> {
        let block = self.block(block_id)?;
        let active_sel = self.selection_in_block(block_id, selection);
        Some(project_block(block, active_sel, mode))
    }

    /// Extracts the exact lossless raw Markdown string covered by `selection` (`⌘C` / `⌘X`).
    pub fn extract_markdown(&self, selection: DocSelection) -> Option<String> {
        let (start, end) = self.normalize_selection(selection)?;
        let start_idx = self.block_index(start.block_id)?;
        let end_idx = self.block_index(end.block_id)?;
        if start_idx == end_idx {
            return Some(
                self.blocks[start_idx].raw[start.utf8_offset..end.utf8_offset].to_string(),
            );
        }
        let mut out = String::new();
        out.push_str(&self.blocks[start_idx].raw[start.utf8_offset..]);
        for block in &self.blocks[start_idx + 1..end_idx] {
            out.push('\n');
            out.push_str(&block.raw);
        }
        out.push('\n');
        out.push_str(&self.blocks[end_idx].raw[..end.utf8_offset]);
        Some(out)
    }

    /// Replaces `selection` (single-block or cross-block) with `replacement`, incrementally
    /// re-parsing only the affected block window and recording an undoable command.
    pub fn replace_selection(
        &mut self,
        selection: DocSelection,
        replacement: &str,
    ) -> Result<DocPos, KbError> {
        self.replace_with_history(selection, replacement, false)
    }

    /// Apply a find operation as one edit. Undo returns the caret to the
    /// first match instead of selecting the whole intervening document.
    pub fn replace_found_range(
        &mut self,
        range: DocSelection,
        replacement: &str,
    ) -> Result<DocPos, KbError> {
        self.replace_with_history(range, replacement, true)
    }

    fn replace_with_history(
        &mut self,
        selection: DocSelection,
        replacement: &str,
        collapse_undo: bool,
    ) -> Result<DocPos, KbError> {
        let anchor_off = self
            .doc_pos_to_body_offset(selection.anchor)
            .ok_or(KbError::BlockNotFound(selection.anchor.block_id))?;
        let focus_off = self
            .doc_pos_to_body_offset(selection.focus)
            .ok_or(KbError::BlockNotFound(selection.focus.block_id))?;
        let body_start = anchor_off.min(focus_off);

        let deleted = self
            .extract_markdown(selection)
            .ok_or(KbError::BlockNotFound(selection.anchor.block_id))?;
        if deleted == replacement {
            return Ok(self.body_offset_to_doc_pos(body_start + replacement.len()));
        }

        let splice = TextSplice {
            body_start,
            deleted,
            inserted: replacement.to_string(),
        };
        self.apply_splice(&splice);
        let new_body_pos = body_start + replacement.len();
        self.undo_stack.record(
            "replace",
            splice,
            Some(if collapse_undo {
                (body_start, body_start)
            } else {
                (anchor_off, focus_off)
            }),
            Some((new_body_pos, new_body_pos)),
        );
        Ok(self.body_offset_to_doc_pos(new_body_pos))
    }

    /// Deletes the text covered by `selection` (intra-block or cross-block).
    pub fn delete_selection(&mut self, selection: DocSelection) -> Result<DocPos, KbError> {
        self.replace_selection(selection, "")
    }

    /// Replaces a single block's full `raw` string (e.g., syncing edits from an active Rune
    /// `text_input`), computing a minimal byte splice for compact Undo history.
    pub fn replace_block_raw(
        &mut self,
        block_id: BlockId,
        new_raw: &str,
        caret_utf8: Option<usize>,
    ) -> Result<DocPos, KbError> {
        let idx = self
            .block_index(block_id)
            .ok_or(KbError::BlockNotFound(block_id))?;
        let old_raw = &self.blocks[idx].raw;
        if old_raw == new_raw {
            let off = clamp_to_char_boundary(old_raw, caret_utf8.unwrap_or(old_raw.len()));
            return Ok(DocPos::new(block_id, off));
        }

        // Compute minimal UTF-8 char-boundary diff between `old_raw` and `new_raw`.
        let (prefix_bytes, old_mid_end, new_mid_end) = diff_utf8_bounds(old_raw, new_raw);
        let block_body_start = self.block_body_start(idx);
        let splice = TextSplice {
            body_start: block_body_start + prefix_bytes,
            deleted: old_raw[prefix_bytes..old_mid_end].to_string(),
            inserted: new_raw[prefix_bytes..new_mid_end].to_string(),
        };
        let sel_before_off = block_body_start + old_mid_end;
        let sel_after_off =
            block_body_start + clamp_to_char_boundary(new_raw, caret_utf8.unwrap_or(new_mid_end));

        self.apply_splice(&splice);
        self.undo_stack.record(
            "edit_block",
            splice,
            Some((sel_before_off, sel_before_off)),
            Some((sel_after_off, sel_after_off)),
        );
        Ok(self.body_offset_to_doc_pos(sel_after_off))
    }

    /// Splits a block at `pos` by inserting `'\n'` (or inserts a newline inside multi-line blocks
    /// such as fenced code / math blocks).
    pub fn split_block(&mut self, pos: DocPos) -> Result<DocPos, KbError> {
        self.replace_selection(DocSelection::collapsed(pos), "\n")
    }

    /// Merges `block_id` into the immediately preceding block by deleting the separating `'\n'`
    /// (Backspace at column 0). Returns `Ok(None)` if `block_id` is already the first block.
    pub fn merge_with_previous(&mut self, block_id: BlockId) -> Result<Option<DocPos>, KbError> {
        let idx = self
            .block_index(block_id)
            .ok_or(KbError::BlockNotFound(block_id))?;
        if idx == 0 {
            return Ok(None);
        }
        let prev = &self.blocks[idx - 1];
        let sel = DocSelection::new(
            DocPos::new(prev.id, prev.raw.len()),
            DocPos::new(block_id, 0),
        );
        let pos = self.delete_selection(sel)?;
        Ok(Some(pos))
    }

    /// Merges the block immediately following `block_id` into `block_id` (forward Delete at EOL).
    /// Returns `Ok(None)` if `block_id` is already the last block.
    pub fn merge_with_next(&mut self, block_id: BlockId) -> Result<Option<DocPos>, KbError> {
        let idx = self
            .block_index(block_id)
            .ok_or(KbError::BlockNotFound(block_id))?;
        if idx + 1 >= self.blocks.len() {
            return Ok(None);
        }
        let curr_end = self.blocks[idx].raw.len();
        let next_id = self.blocks[idx + 1].id;
        let sel = DocSelection::new(DocPos::new(block_id, curr_end), DocPos::new(next_id, 0));
        let pos = self.delete_selection(sel)?;
        Ok(Some(pos))
    }

    /// Toggles `[ ]` <-> `[x]` on a task list item block, recording an undoable command.
    /// Returns the new `checked` state.
    pub fn toggle_task_checkbox(&mut self, block_id: BlockId) -> Result<bool, KbError> {
        let block = self
            .block(block_id)
            .ok_or(KbError::BlockNotFound(block_id))?;
        let task = match &block.kind {
            BlockKind::ListItem {
                task: Some(task), ..
            } => *task,
            _ => return Err(KbError::NotATaskListItem(block_id)),
        };
        let next_checked = !task.checked;
        let replacement = if next_checked { "[x]" } else { "[ ]" };
        let sel = DocSelection::new(
            DocPos::new(block_id, task.checkbox_range.start),
            DocPos::new(block_id, task.checkbox_range.end),
        );
        self.replace_selection(sel, replacement)?;
        Ok(next_checked)
    }

    /// Updates a single cell in a GFM table block (`row_index = None` edits the header row;
    /// `row_index = Some(r)` edits body row `r`), escaping any unescaped `|` automatically.
    pub fn update_table_cell(
        &mut self,
        block_id: BlockId,
        row_index: Option<usize>,
        col_index: usize,
        new_text: &str,
    ) -> Result<(), KbError> {
        let block = self
            .block(block_id)
            .ok_or(KbError::BlockNotFound(block_id))?;
        let table = match &block.kind {
            BlockKind::Table { table } => table,
            _ => return Err(KbError::NotATable(block_id)),
        };
        let cell = match row_index {
            None => table.header.get(col_index),
            Some(r) => table.rows.get(r).and_then(|row| row.get(col_index)),
        }
        .ok_or(KbError::TableCellOutOfBounds {
            block_id,
            row: row_index,
            col: col_index,
        })?;

        let range = if !cell.raw_range.is_empty() {
            cell.raw_range
        } else {
            cell.outer_range
        };
        let escaped = escape_table_pipes(new_text.trim());
        let replacement = if cell.raw_range.is_empty() && !cell.outer_range.is_empty() {
            format!(" {escaped} ")
        } else {
            escaped
        };
        let sel = DocSelection::new(
            DocPos::new(block_id, range.start),
            DocPos::new(block_id, range.end),
        );
        self.replace_selection(sel, &replacement)?;
        Ok(())
    }

    /// Starts a grouped Undo transaction. All subsequent edits until `commit_transaction`
    /// are undone/redone atomically in a single step.
    pub fn begin_transaction(&mut self, label: impl Into<String>) {
        self.undo_stack.begin_transaction(label);
    }

    /// Commits an active Undo transaction.
    pub fn commit_transaction(&mut self) {
        self.undo_stack.commit_transaction();
    }

    /// Aborts an active Undo transaction and reverts all splices recorded within it.
    pub fn abort_transaction(&mut self) {
        if let Some(tx) = self.undo_stack.active_tx.take() {
            for splice in tx.splices.iter().rev() {
                let inverse = TextSplice {
                    body_start: splice.body_start,
                    deleted: splice.inserted.clone(),
                    inserted: splice.deleted.clone(),
                };
                self.apply_splice(&inverse);
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        self.undo_stack.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.undo_stack.can_redo()
    }

    pub fn undo_len(&self) -> usize {
        self.undo_stack.undo_len()
    }

    pub fn redo_len(&self) -> usize {
        self.undo_stack.redo_len()
    }

    /// Undoes the latest command or transaction and returns the restored `DocSelection`.
    pub fn undo(&mut self) -> Option<DocSelection> {
        // Flush any open transaction before undoing.
        if self.undo_stack.in_transaction() {
            self.undo_stack.commit_transaction();
        }
        let entry = self.undo_stack.undo.pop_back()?;
        for splice in entry.splices.iter().rev() {
            let inverse = TextSplice {
                body_start: splice.body_start,
                deleted: splice.inserted.clone(),
                inserted: splice.deleted.clone(),
            };
            self.apply_splice(&inverse);
        }
        let restored = entry.selection_before.map(|(a, f)| {
            DocSelection::new(
                self.body_offset_to_doc_pos(a),
                self.body_offset_to_doc_pos(f),
            )
        });
        self.undo_stack.redo.push(entry);
        restored
    }

    /// Redoes the latest undone command or transaction and returns the restored `DocSelection`.
    pub fn redo(&mut self) -> Option<DocSelection> {
        let entry = self.undo_stack.redo.pop()?;
        for splice in &entry.splices {
            self.apply_splice(splice);
        }
        let restored = entry.selection_after.map(|(a, f)| {
            DocSelection::new(
                self.body_offset_to_doc_pos(a),
                self.body_offset_to_doc_pos(f),
            )
        });
        self.undo_stack.undo.push_back(entry);
        restored
    }

    /// Detects an active `[[` wikilink or line-start `/` slash completion trigger at `pos`.
    pub fn completion_trigger_at(&self, pos: DocPos) -> Option<CompletionTrigger> {
        let block = self.block(pos.block_id)?;
        // Never trigger completions inside code fences, mermaid, or math blocks.
        if matches!(
            block.kind,
            BlockKind::CodeFence { .. }
                | BlockKind::MermaidBlock { .. }
                | BlockKind::MathBlock { .. }
        ) {
            return None;
        }
        let caret = clamp_to_char_boundary(&block.raw, pos.utf8_offset);
        let prefix = &block.raw[..caret];
        let line_start = prefix.rfind('\n').map_or(0, |i| i + 1);
        let line_prefix = &prefix[line_start..];

        // 1. Unclosed `[[query`
        if let Some(rel_open) = line_prefix.rfind("[[") {
            let after_open = &line_prefix[rel_open + 2..];
            if !after_open.contains("]]") && !after_open.contains('[') && !after_open.contains(']')
            {
                let start = line_start + rel_open;
                return Some(CompletionTrigger {
                    kind: CompletionKind::Wikilink,
                    replace_range: ByteRange::new(start, caret),
                    query: after_open.to_string(),
                });
            }
        }

        // 2. Line-start `/command` (ignoring leading whitespace)
        let trimmed_lead = line_prefix.len() - line_prefix.trim_start_matches([' ', '\t']).len();
        let after_lead = &line_prefix[trimmed_lead..];
        if let Some(query) = after_lead.strip_prefix('/')
            && !query.contains(char::is_whitespace)
        {
            let start = line_start + trimmed_lead;
            return Some(CompletionTrigger {
                kind: CompletionKind::Slash,
                replace_range: ByteRange::new(start, caret),
                query: query.to_string(),
            });
        }

        None
    }

    /// Lightweight virtualized height estimate in logical pixels for a single block (R4 mitigation).
    pub fn estimate_block_height_px(block: &BlockNode, viewport_width_px: f32) -> f32 {
        let width = viewport_width_px.max(240.0);
        match &block.kind {
            BlockKind::Heading { level, .. } => {
                let (font_px, line_h, pad) = match level {
                    1 => (28.0, 38.0, 14.0),
                    2 => (22.0, 30.0, 12.0),
                    3 => (18.0, 26.0, 10.0),
                    _ => (16.0, 24.0, 8.0),
                };
                let cols = (width / (font_px * 0.56)).max(12.0);
                let visual_lines = ((block.raw.width() as f32) / cols).ceil().max(1.0);
                visual_lines * line_h + pad
            }
            BlockKind::Table { table } => {
                let rows = 1 + table.rows.len();
                (rows as f32) * 34.0 + 18.0
            }
            BlockKind::EmbedBlock { .. } => 220.0,
            BlockKind::MermaidBlock { .. } => {
                let lines = block.raw.lines().count().max(3);
                ((lines as f32) * 22.0 + 48.0).clamp(140.0, 360.0)
            }
            BlockKind::MathBlock { .. } => {
                let lines = block.raw.lines().count().max(1);
                ((lines as f32) * 24.0 + 28.0).max(52.0)
            }
            BlockKind::CodeFence { .. } => {
                let lines = block.raw.lines().count().max(1);
                (lines as f32) * 20.0 + 24.0
            }
            BlockKind::Callout { lines, .. } => (lines.len().max(1) as f32) * 24.0 + 26.0,
            BlockKind::Blockquote { lines } => (lines.len().max(1) as f32) * 24.0 + 12.0,
            BlockKind::ThematicBreak => 24.0,
            BlockKind::ListItem { .. } | BlockKind::Paragraph => {
                if block.raw.is_empty() {
                    return 24.0;
                }
                let cols = (width / 8.5).max(20.0);
                let visual_lines = ((block.raw.width() as f32) / cols).ceil().max(1.0);
                visual_lines * 24.0 + 6.0
            }
        }
    }

    fn block_body_start(&self, target_idx: usize) -> usize {
        let group = target_idx / CHUNK;
        self.lookup.starts[group]
            + self.blocks[group * CHUNK..target_idx]
                .iter()
                .map(|b| b.raw.len() + 1)
                .sum::<usize>()
    }

    fn apply_splice(&mut self, splice: &TextSplice) {
        let (start_idx, start_off) = self.body_offset_to_block_loc(splice.body_start);
        if splice.deleted.is_empty()
            && self.lookup.append_prose(
                start_idx,
                &mut self.blocks[start_idx],
                start_off,
                &splice.inserted,
            )
        {
            self.version += 1;
            return;
        }
        let (end_idx, end_off) =
            self.body_offset_to_block_loc(splice.body_start + splice.deleted.len());

        // An unchanged paragraph cannot acquire a table delimiter more
        // than one block ahead. Quotes and tables already store all their
        // lines in the same block. Keep a guard on each side, not an entire
        // run of paragraphs containing the "|" in [[target|label]].
        let mut first = start_idx;
        if first > 0 && block_is_local_multiline_neighbor(&self.blocks[first - 1]) {
            first -= 1;
        }
        let mut last = end_idx;
        if self
            .blocks
            .get(last + 1)
            .is_some_and(block_is_local_multiline_neighbor)
        {
            last += 1;
        }

        let prefix = &self.blocks[start_idx].raw[..start_off];
        let suffix = &self.blocks[end_idx].raw[end_off..];
        let mut window = String::with_capacity(prefix.len() + splice.inserted.len() + suffix.len());
        if first < start_idx {
            window.push_str(&self.blocks[first].raw);
            window.push('\n');
        }
        window.push_str(prefix);
        window.push_str(&splice.inserted);
        window.push_str(suffix);
        if last > end_idx {
            window.push('\n');
            window.push_str(&self.blocks[last].raw);
        }

        let mut parsed = parse_body_blocks(&window);
        // Extending a table or merging quotes can absorb the right-hand
        // guard. Only in that case can the next contiguous run join in.
        if last > end_idx
            && parsed
                .last()
                .is_none_or(|b| b.raw != self.blocks[last].raw || b.kind != self.blocks[last].kind)
        {
            let guard = last;
            while self
                .blocks
                .get(last + 1)
                .is_some_and(block_is_local_multiline_neighbor)
            {
                last += 1;
                window.push('\n');
                window.push_str(&self.blocks[last].raw);
            }
            if last != guard {
                parsed = parse_body_blocks(&window);
            }
        }
        // A closed code, Mermaid or math block cannot change any following
        // block. Removing its closing marker (or adding a new unmatched
        // opener) can, so reparse to EOF only for an actual open fence.
        if last + 1 < self.blocks.len() && parsed.last().is_some_and(|b| unclosed(&b.kind)) {
            for block in &self.blocks[last + 1..] {
                window.push('\n');
                window.push_str(&block.raw);
            }
            last = self.blocks.len() - 1;
            parsed = parse_body_blocks(&window);
        }
        self.splice_reparse_window(first, last, parsed);
        self.lookup.splice = (start_idx == end_idx && self.lookup.edited == Some(start_idx))
            .then_some(BlockSplice {
                index: start_idx,
                start: start_off,
                removed: splice.deleted.len(),
                inserted: splice.inserted.len(),
            });
        self.version += 1;
    }

    fn splice_reparse_window(
        &mut self,
        reparse_start: usize,
        reparse_end: usize,
        new_parsed: Vec<ParsedBlock>,
    ) {
        let old_slice = &self.blocks[reparse_start..=reparse_end];
        let old_len = old_slice.len();
        let new_len = new_parsed.len();

        // Trim identical prefix blocks to preserve exact BlockId and revision.
        let mut prefix = 0usize;
        while prefix < old_len
            && prefix < new_len
            && old_slice[prefix].raw == new_parsed[prefix].raw
            && old_slice[prefix].kind == new_parsed[prefix].kind
        {
            prefix += 1;
        }

        // Trim identical suffix blocks to preserve exact BlockId and revision.
        let mut suffix = 0usize;
        while suffix < (old_len - prefix)
            && suffix < (new_len - prefix)
            && old_slice[old_len - 1 - suffix].raw == new_parsed[new_len - 1 - suffix].raw
            && old_slice[old_len - 1 - suffix].kind == new_parsed[new_len - 1 - suffix].kind
        {
            suffix += 1;
        }

        let replace_start = reparse_start + prefix;
        let replace_end_excl = reparse_end + 1 - suffix;
        let old_mid_count = replace_end_excl - replace_start;

        // Preserve the first replaced block's BlockId (bumping its revision) for smooth editing/splits.
        let preserved_first = if old_mid_count > 0 {
            let b = &self.blocks[replace_start];
            Some((b.id, b.revision + 1))
        } else {
            None
        };

        let mid_new = new_parsed
            .into_iter()
            .skip(prefix)
            .take(new_len - prefix - suffix);

        let mut replacement_nodes = Vec::new();
        for (i, pb) in mid_new.enumerate() {
            let (id, revision) = if i == 0
                && let Some((pid, prev)) = preserved_first
            {
                (pid, prev)
            } else {
                let id = BlockId(self.next_block_id);
                self.next_block_id += 1;
                (id, 1)
            };
            replacement_nodes.push(BlockNode {
                id,
                revision,
                kind: pb.kind,
                raw: pb.raw,
                inline: pb.inline,
            });
        }

        if old_mid_count == 1
            && replacement_nodes.len() == 1
            && self.lookup.update_one(
                replace_start,
                &self.blocks[replace_start],
                &replacement_nodes[0],
            )
        {
            self.blocks[replace_start] = replacement_nodes.pop().expect("one replacement");
            return;
        }
        let count = replacement_nodes.len();
        self.blocks
            .splice(replace_start..replace_end_excl, replacement_nodes);
        *self.lookup = Lookup::build(&self.blocks);
        self.lookup.change = Some((replace_start, old_mid_count, count));
    }
}

fn unclosed(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::CodeFence { closed: false, .. }
            | BlockKind::MermaidBlock { closed: false, .. }
            | BlockKind::MathBlock { closed: false, .. }
    )
}

fn block_is_local_multiline_neighbor(block: &BlockNode) -> bool {
    matches!(
        block.kind,
        BlockKind::Table { .. } | BlockKind::Blockquote { .. } | BlockKind::Callout { .. }
    ) || contains_unescaped_pipe(&block.raw)
        || is_quote_line(&block.raw)
}

/// Computes `(prefix_bytes, old_mid_end, new_mid_end)` on valid UTF-8 char boundaries.
fn diff_utf8_bounds(old: &str, new: &str) -> (usize, usize, usize) {
    // An entire UTF-8 string is already a valid boundary. Appending
    // and backspacing at the end need no scalar-by-scalar walk.
    if new.starts_with(old) || old.starts_with(new) {
        return (old.len().min(new.len()), old.len(), new.len());
    }
    let mut prefix = 0usize;
    for (oc, nc) in old.chars().zip(new.chars()) {
        if oc == nc {
            prefix += oc.len_utf8();
        } else {
            break;
        }
    }

    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let mut suffix = 0usize;
    for (oc, nc) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if oc == nc {
            suffix += oc.len_utf8();
        } else {
            break;
        }
    }

    (prefix, old.len() - suffix, new.len() - suffix)
}
