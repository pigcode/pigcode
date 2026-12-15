//! A display-paced window may deliver several text keys in one turn.
//! Rune normally rebuilds the view before routing each subsequent key.
//! Retain native caret following on the first key and publish the rest of
//! a plain append at the same frame's follow-up poll. There is no input
//! queue here: save, undo and the next key always see the current document.
use super::{BlockId, BlockKind, DesktopState, Key, KeyEvent, Tx, ViewMode};

#[derive(Default)]
pub(in crate::ui::kb) struct TextFrame {
    polling: bool,
    field: Option<(String, BlockId)>,
    redraw: bool,
}

impl TextFrame {
    pub(in crate::ui::kb) fn poll(&mut self, tx: &mut Tx) -> bool {
        // Runtimes without a same-frame poll keep Rune's default path.
        self.polling = tx.input_waiting();
        self.field = None;
        if std::mem::take(&mut self.redraw) {
            tx.instant();
            return true;
        }
        false
    }
}

impl DesktopState {
    pub(super) fn kb_append_in_frame(
        &mut self,
        pane: usize,
        tab_id: &str,
        ev: &KeyEvent,
        style: rune::TextStyle,
        tx: &mut Tx,
    ) -> bool {
        if !self.kb.text_frame.polling {
            return false;
        }
        let frame = &mut self.kb.text_frame;
        let previous = frame.field.take();
        let text = matches!(&ev.key, Key::Text(s) if !s.is_empty() && s.chars().all(char::is_alphanumeric))
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt;
        let motion = frame.redraw
            && matches!(
                ev.key,
                Key::Up
                    | Key::Home
                    | Key::End
                    | Key::PageUp
                    | Key::PageDown
                    | Key::Left
                    | Key::Right
            );
        if !(text || motion) || self.kb.active_pane != pane || !tx.text_focused() {
            return false;
        }
        let Some(tab) = self.kb.pane_active_tab_mut(pane).filter(|t| t.id == tab_id) else {
            return false;
        };
        let ed = &mut tab.editor;
        let Some(id) = ed.active_block else {
            return false;
        };
        let edit = &mut ed.active_edit;
        if ed.view_mode == ViewMode::Reading
            || ed.active_table_cell.is_some()
            || ed.popup_armed
            || !edit.focused
            || edit.preedit().is_some()
            || edit.has_extra_carets()
            || edit.anchor != edit.focus
            || edit.focus != edit.text.len()
            || !ed.doc.block(id).is_some_and(|b| {
                matches!(b.kind, BlockKind::Paragraph) && b.inline.is_empty() && b.raw == edit.text
            })
        {
            return false;
        }
        if !previous
            .as_ref()
            .is_some_and(|(source, bid)| source == tab_id && *bid == id)
        {
            if text {
                self.kb.text_frame.field = Some((tab_id.to_owned(), id));
            }
            return false;
        }
        if motion {
            // A visual move can directly precede a paste or an IME commit.
            // Resolve it synchronously with the updated row, never replay it
            // later into a different selection or field.
            let Some(rect) = ed.block_rects.get(&id) else {
                return false;
            };
            let scale = tx.scale();
            let fonts = crate::ui::theme::BUNDLED_FONTS;
            let families = (
                crate::ui::theme::BUNDLED_FONT_FAMILIES.0,
                self.applied_mono_slot,
            );
            let _scope = rune::text::with_fonts(fonts, families);
            let mut measure = rune::text::TextSystem::new(fonts, families);
            let layout = measure.layout_rich_with(
                &edit.text,
                &[],
                style,
                scale,
                Some(rect[2] * scale),
                rune::text::RichLayoutOptions::new().wrap_anywhere(),
            );
            if ev.key == Key::Up && layout.len() <= 1 {
                return false;
            }
            let _ = edit.key(ev, Some(&layout));
            self.kb_editor_on_input_selection(pane, tab_id, tx);
            tx.instant();
            return true;
        }
        // Use the field's own editing rules and ordinary document sync for
        // each event. Never wait for a timer to apply input or mark it dirty.
        let _ = edit.key(ev, None);
        edit.mark_edited();
        self.kb_editor_on_input_change(pane, tab_id, tx);
        self.kb.text_frame.field = previous;
        self.kb.text_frame.redraw = true;
        tx.request_poll();
        tx.live_only();
        true
    }
}
