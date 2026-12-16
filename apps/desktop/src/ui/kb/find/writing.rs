//! Find previews do not move the live TextEdit. Escape can therefore
//! resume the exact selection even when its virtual row was unmounted.
use super::super::state::KbNoteEditorState;
use super::*;
use pigcode_kb::DocPos;

#[derive(Clone, Copy, Debug)]
pub(super) struct Origin {
    pub(super) pos: DocPos,
    top: Option<f32>,
}

// A group replacement can give even unchanged interior paragraphs new
// block IDs. A version-checked undo restores the exact old block ordering.
#[derive(Clone, Copy)]
pub(super) struct SavedOrigin {
    origin: Origin,
    row: usize,
    selection: Option<(usize, usize)>,
}
impl SavedOrigin {
    pub(super) fn capture(ed: &KbNoteEditorState) -> Option<Self> {
        let origin = ed.find.origin?;
        Some(Self {
            row: ed.doc.block_index(origin.pos.block_id)?,
            selection: origin
                .resumable(ed)
                .then_some((ed.active_edit.anchor, ed.active_edit.focus)),
            origin,
        })
    }
    pub(super) fn restore(mut self, ed: &mut KbNoteEditorState) {
        let Some(id) = ed.doc.block_by_index(self.row).map(|b| b.id) else {
            return;
        };
        self.origin.pos.block_id = id;
        ed.find.origin = Some(self.origin);
        if let Some((anchor, focus)) = self.selection
            && ed.accepts_input(id)
        {
            ed.load_active_block_internal(id, anchor, focus);
        }
    }
}
impl Origin {
    pub(super) fn at(pos: DocPos) -> Self {
        Self { pos, top: None }
    }
    pub(super) fn capture(ed: &KbNoteEditorState) -> Option<Self> {
        if let Some(id) = ed.visible_input() {
            let pos = DocPos::new(id, ed.active_edit.anchor.min(ed.active_edit.focus));
            let top = ed
                .block_rects
                .get(&id)
                .map_or(0., |r| r[1] - ed.viewport_rect[1]);
            return Some(Self {
                pos,
                top: Some(top),
            });
        }
        let block = ed.doc.block_by_index(ed.first_visible_content())?;
        Some(Self {
            pos: DocPos::new(block.id, 0),
            top: None,
        })
    }

    fn resumable(&self, ed: &KbNoteEditorState) -> bool {
        self.top.is_some()
            && ed.active_block == Some(self.pos.block_id)
            && !ed.is_cross_block_selection()
            && ed.accepts_input(self.pos.block_id)
            && ed.active_table_cell.is_none()
    }
}

impl NoteFind {
    pub(super) fn choose_near_origin(&mut self, doc: &DocumentBuffer) {
        self.active = 0;
        let Some(origin) = self.origin else { return };
        let Some(row) = doc.block_index(origin.pos.block_id) else {
            return;
        };
        let offset = origin.pos.utf8_offset;
        // Search in document order, using a caret inside the match as a
        // zero-distance hit. Prefer the following hit in a tie.
        let at = self
            .matches
            .partition_point(|(i, r)| (*i, r.end) <= (row, offset));
        let distance = |(i, r): &(usize, Range<usize>)| {
            let bytes = if *i == row {
                offset.abs_diff(offset.clamp(r.start, r.end))
            } else {
                0
            };
            (i.abs_diff(row), bytes)
        };
        self.active = match (at.checked_sub(1), self.matches.get(at)) {
            (Some(prev), Some(next)) if distance(&self.matches[prev]) < distance(next) => prev,
            (Some(prev), None) => prev,
            _ => at,
        };
    }

    pub(super) fn edit_target(&self, tab: &KbTabState) -> Option<DocPos> {
        if !replace::allowed(tab)
            || self.composing()
            || self.jump.is_some()
            || tab.editor.active_edit.preedit().is_some()
            || tab.editor.active_table_cell.is_some()
            || self
                .replacement
                .as_ref()
                .is_some_and(|r| r.confirm.is_some())
        {
            return None;
        }
        let (row, hit) = self.matches.get(self.active)?;
        let block = tab.editor.doc.block_by_index(*row)?;
        tab.editor
            .accepts_input(block.id)
            .then_some(DocPos::new(block.id, hit.end))
    }

    pub(super) fn resume_line(&self, tab: &KbTabState) -> Option<usize> {
        let ed = &tab.editor;
        let origin = self.origin?;
        if self.pending_reveal
            || self
                .replacement
                .as_ref()
                .is_some_and(|r| r.confirm.is_some())
            || ed.active_edit.focused
            || !replace::allowed(tab)
            || !origin.resumable(ed)
        {
            return None;
        }
        let line = ed.doc.source_line(origin.pos)?;
        let Some((i, hit)) = self.matches.get(self.active) else {
            return ed.visible_input().is_none().then_some(line);
        };
        let block = ed.doc.block_by_index(*i)?;
        if block.id == origin.pos.block_id
            && ed.doc.source_line(DocPos::new(block.id, hit.start)) == Some(line)
        {
            return None;
        }
        Some(line)
    }

    pub(in crate::ui::kb) fn reload(&mut self, doc: &DocumentBuffer) {
        self.reset_targets();
        self.refresh(doc);
    }

    pub(in crate::ui::kb) fn reset_targets(&mut self) {
        self.return_writer = None;
        self.origin = None;
        self.remembered = false;
        self.pending_reveal = false;
        if let Some(section) = &mut self.section {
            section.invalidate();
        }
    }
}

impl DesktopState {
    // Before changing the split, remove the outgoing find highlight.
    // Otherwise the reflow pass would scroll the writer back to the hit.
    pub(in crate::ui::kb) fn kb_transfer_find(&mut self, pane: usize, reader: &mut NoteFind) {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return;
        };
        let writable = replace::allowed(tab);
        let ed = &mut tab.editor;
        let origin = if ed.active_edit.focused && ed.visible_input().is_some() {
            Origin::capture(ed)
        } else {
            ed.find.origin
        };
        // During a split reflow the old hit's rectangles still describe
        // the single pane. Do not let them supply a stale reading anchor
        // between mounting the source and measuring its new viewport.
        ed.viewport_rect = [0.; 4];
        ed.resume_typing = origin.is_some_and(|o| o.resumable(ed)) && writable;
        ed.resume_row = origin
            .filter(|o| ed.doc.block(o.pos.block_id).is_some())
            .map(|o| (o.pos.block_id, o.top.unwrap_or_default()));
        let remembered = ed.find.remembered;
        // Move the validated hit index only after a successful read. The
        // source no longer needs it and a dense query can have many hits.
        reader.matches = std::mem::take(&mut ed.find.matches);
        reader.active = ed.find.active;
        ed.find.close();
        if remembered {
            self.kb.finish_lookup(pane);
        }
    }

    pub(super) fn kb_edit_find_hit(&mut self, pane: usize, tx: &mut Tx) -> bool {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return false;
        };
        let Some(target) = tab.editor.find.edit_target(tab) else {
            return false;
        };
        let id = tab.id.clone();
        let ed = &mut tab.editor;
        ed.find.show_list = false;
        ed.find.origin = Some(Origin::at(target));
        ed.find.pending_reveal = false;
        self.kb_reveal_find(pane, tx);
        self.kb_editor_activate_block_at(pane, &id, target.block_id, target.utf8_offset, tx);
        tx.focus_when_shown(active_input_key(pane, &id, target.block_id), false);
        true
    }

    pub(super) fn kb_dismiss_find(&mut self, pane: usize, resume: bool, tx: &mut Tx) -> bool {
        let Some(tab) = self.kb.pane_active_tab_mut(pane) else {
            return false;
        };
        if !tab.editor.find.open
            || tab.editor.find.composing()
            || tab.editor.active_edit.preedit().is_some()
            || tab
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|c| c.edit.preedit().is_some())
        {
            return false;
        }
        let find = &mut tab.editor.find;
        if find.jump.take().is_some_and(|q| q.resume_find) {
            tx.focus_when_shown(input_key(pane), false);
            tx.instant();
            return true;
        }
        if let Some(rewrite) = find.replacement.as_mut()
            && rewrite.confirm.is_some()
        {
            rewrite.clear_feedback();
            tx.focus_when_shown(replace::input(pane), false);
            tx.instant();
            return true;
        }
        let origin = find.origin;
        let remembered = find.remembered;
        find.close();
        let ed = &tab.editor;
        if resume
            && replace::allowed(tab)
            && !ed.active_edit.focused
            && let Some(origin) = origin.filter(|o| o.resumable(ed))
            && let Some(top) = origin.top
        {
            let bid = origin.pos.block_id;
            tx.scroll_key_to(block_row_key(pane, &tab.id, bid), top);
            tx.focus_when_shown(active_input_key(pane, &tab.id, bid), false);
            if remembered {
                self.kb.finish_lookup(pane);
            }
        } else if let Some(bid) = ed.visible_input() {
            tx.focus(active_input_key(pane, &tab.id, bid), false);
        } else {
            tx.focus("kb-workspace-root", false);
        }
        tx.instant();
        true
    }
}
