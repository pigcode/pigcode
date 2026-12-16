//! Reference hits never make their reader writable. Navigation goes back
//! through the visible pair and revalidates the row before moving a caret.
use super::*;
use crate::ui::kb::state::{KbWorkspaceState, Reference};
use pigcode_kb::{BlockId, BlockKind};

/// Host hashes identify saved data, not the smaller parse windows of a
/// live editor. During a jump the author may still be typing in a different
/// paragraph. Allow that one difference, never a change to the target.
pub(super) fn same_rows(
    writer: &DocumentBuffer,
    reader: &DocumentBuffer,
    editing: Option<BlockId>,
) -> bool {
    writer.block_count() == reader.block_count()
        && writer.heading_indices() == reader.heading_indices()
        && writer.blocks().iter().zip(reader.blocks()).all(|(a, b)| {
            a.raw == b.raw
                || (Some(a.id) == editing
                    && matches!(a.kind, BlockKind::Paragraph)
                    && matches!(b.kind, BlockKind::Paragraph))
        })
}

impl KbWorkspaceState {
    pub(in crate::ui::kb) fn find_original(&self, reader: usize) -> Option<usize> {
        let tab = self.pane_active_tab(reader)?;
        if !matches!(tab.reference, Some(Reference::Search))
            || !tab.editor.find.is_live()
            || tab.editor.find.composing()
            || tab.editor.find.matches.is_empty()
            || self.split.zoomed
        {
            return None;
        }
        let (side, writer) = self.preview_pair()?;
        let source = self.pane_active_tab(writer)?;
        (side == reader
            && replace::allowed(source)
            && !source.editor.find.open
            && !source.source_missing
            && source.close_after_ack.is_none())
        .then_some(writer)
    }
}

impl DesktopState {
    pub(super) fn kb_edit_original(&mut self, reader: usize, tx: &mut Tx) -> bool {
        let Some(writer) = self.kb.find_original(reader) else {
            return false;
        };
        if self.kb.has_open_overlay() {
            return false;
        }
        let Some(tab) = self.kb.pane_active_tab(reader) else {
            return false;
        };
        let find = &tab.editor.find;
        let Some((row, hit)) = find.matches.get(find.active) else {
            return false;
        };
        let Some(source) = self.kb.pane_active_tab(writer) else {
            return false;
        };
        let ed = &source.editor;
        if source.inline_title_focused
            || ed.active_table_cell.is_some()
            || ed.active_edit.preedit().is_some()
            || ed.is_cross_block_selection()
            || ed
                .active_block
                .and_then(|bid| ed.doc.block(bid))
                .is_some_and(|b| b.raw != ed.active_edit.text)
        {
            self.show_toast("请先完成原稿中的输入");
            return true;
        }
        let target = ed.doc.block_by_index(*row);
        let editing = ed
            .active_block
            .filter(|&bid| source.dirty && target.is_none_or(|b| b.id != bid));
        let Some(block) = target.filter(|b| {
            b.raw.get(hit.clone()).is_some() && same_rows(&ed.doc, &tab.editor.doc, editing)
        }) else {
            if self.kb.active_pane == writer {
                self.kb_refocus_writer(tx);
            }
            self.show_toast("原稿内容已变更，请等对照更新后再定位");
            return true;
        };
        if !ed.accepts_input(block.id) {
            self.show_toast("这处内容需要在原稿的源码模式下编辑");
            return true;
        }
        let (id, bid, offset) = (source.id.clone(), block.id, hit.end);
        self.kb.remember_position(writer);
        self.kb_focus_pane(writer);
        self.kb_editor_activate_block_at(writer, &id, bid, offset, tx);
        tx.scroll_center_in_instant(
            format!("kb-p{writer}-{id}-viewport"),
            block_row_key(writer, &id, bid),
        );
        tx.focus_when_shown(active_input_key(writer, &id, bid), false);
        tx.instant();
        true
    }
}

pub(super) fn button(pane: usize, narrow: bool, t: &PigcodeTheme) -> El {
    let key = format!("kb-find-original-{pane}");
    let label = "在原稿中编辑这处文字，可后退回原位置";
    let button = if narrow {
        // The tab bar's pencil changes the reader to edit mode. Give
        // this action its own name even at the minimum pane width.
        chip(key, "改原稿", label, false, t).px(3.)
    } else {
        chip(key, "原稿编辑", label, false, t)
    };
    button.on_press_tx(move |s: &mut DesktopState, tx| {
        s.kb_edit_original(pane, tx);
    })
}
