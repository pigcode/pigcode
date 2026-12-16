//! A display-paced window may deliver several text keys in one turn.
//! Rune normally rebuilds the view before routing each subsequent key.
//! Let the native field handle every key (including its caret following).
//! After each confirmed plain append, publish the layout at the follow-up
//! poll of this same frame. Save and undo always see the current document.
use super::{BlockId, BlockKind, DesktopState, KbNoteEditorState, Key, KeyEvent, Tx, ViewMode};

#[derive(Default)]
pub(in crate::ui::kb) struct TextFrame {
    polling: bool,
    field: Option<(String, BlockId)>,
    expecting_text: bool,
    redraw: bool,
    // One lazily created shaper for the whole workspace, not one per tab.
    motion: Option<Box<rune::text::TextSystem>>,
}

impl TextFrame {
    pub(in crate::ui::kb) fn poll(&mut self, tx: &mut Tx) -> bool {
        // Runtimes without a same-frame poll keep Rune's default path.
        self.polling = tx.input_waiting();
        self.field = None;
        self.expecting_text = false;
        if std::mem::take(&mut self.redraw) {
            tx.instant();
            return true;
        }
        false
    }
}

/// Check before and after native input. A space can turn plain text into
/// a heading or list, and composition or completion can take over the field.
fn plain_tail(ed: &KbNoteEditorState, id: BlockId) -> bool {
    let edit = &ed.active_edit;
    ed.active_block == Some(id)
        && ed.view_mode != ViewMode::Reading
        && ed.active_table_cell.is_none()
        && !ed.popup_armed
        && edit.focused
        && edit.preedit().is_none()
        && !edit.has_extra_carets()
        && edit.anchor == edit.focus
        && edit.focus == edit.text.len()
        && ed.doc.block(id).is_some_and(|b| {
            matches!(b.kind, BlockKind::Paragraph) && b.inline.is_empty() && b.raw == edit.text
        })
}

impl DesktopState {
    pub(super) fn kb_prepare_text_key(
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
        frame.expecting_text = false;
        let previous = frame.field.take();
        let text = matches!(&ev.key, Key::Text(s) if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || " ,.!?，。！？、；：".contains(c)))
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt;
        let page = matches!(ev.key, Key::PageUp | Key::PageDown)
            && !ev.mods.cmd
            && !ev.mods.ctrl
            && !ev.mods.alt;
        let motion = frame.redraw
            && (page
                || matches!(
                    ev.key,
                    Key::Up | Key::Home | Key::End | Key::Left | Key::Right
                ));
        if !(text || motion) || self.kb.active_pane != pane || !tx.text_focused() {
            return false;
        }
        if self
            .kb
            .panes
            .get(pane)
            .and_then(|p| p.active_tab_id.as_deref())
            != Some(tab_id)
        {
            return false;
        }
        let Some(tab) = self.kb.tabs.iter_mut().find(|t| t.id == tab_id) else {
            return false;
        };
        let ed = &mut tab.editor;
        let Some(id) = ed.active_block else {
            return false;
        };
        if !plain_tail(ed, id) {
            return false;
        }
        if text {
            // A change event immediately follows a key accepted by the
            // field. A paste or IME update does not arm this path.
            frame.field = Some(
                previous
                    .filter(|(owner, bid)| owner == tab_id && *bid == id)
                    .unwrap_or_else(|| (tab_id.to_owned(), id)),
            );
            frame.expecting_text = true;
            return false;
        }
        if !previous.is_some_and(|(owner, bid)| owner == tab_id && bid == id) {
            return false;
        }
        // Immediate paging would run before this frame follows the new
        // caret. Target the editor after layout, once caret reveal is done.
        if page {
            let delta = if ev.key == Key::PageUp { -1 } else { 1 };
            tx.scroll_page(format!("kb-p{pane}-{tab_id}-viewport"), delta);
            tx.instant();
            return true;
        }
        // A visual move can directly precede a paste or an IME commit.
        // Resolve it synchronously with the updated row, never replay it
        // later into a different selection or field.
        let Some(rect) = ed.block_rects.get(&id) else {
            return false;
        };
        let edit = &mut ed.active_edit;
        let scale = tx.scale();
        let fonts = crate::ui::theme::BUNDLED_FONTS;
        let families = (
            crate::ui::theme::BUNDLED_FONT_FAMILIES.0,
            self.applied_mono_slot,
        );
        let _scope = rune::text::with_fonts(fonts, families);
        let measure = frame
            .motion
            .get_or_insert_with(|| Box::new(rune::text::TextSystem::new(fonts, families)));
        measure.set_families(families.0, families.1);
        measure.begin_frame();
        let layout = measure.layout_rich_with(
            &edit.text,
            &[],
            style,
            scale,
            Some(rect[2] * scale),
            rune::text::RichLayoutOptions::new().wrap_anywhere(),
        );
        // Keep the font context warm but release the previous paragraphs.
        measure.end_commit();
        measure.rest();
        if ev.key == Key::Up && layout.len() <= 1 {
            return false;
        }
        let _ = edit.key(ev, Some(&layout));
        self.kb_editor_on_input_selection(pane, tab_id, tx);
        tx.instant();
        true
    }

    pub(super) fn kb_finish_append(&mut self, pane: usize, tab_id: &str, tx: &mut Tx) {
        let frame = &mut self.kb.text_frame;
        if !std::mem::take(&mut frame.expecting_text) {
            frame.field = None;
            return;
        }
        let Some((owner, id)) = frame.field.take() else {
            return;
        };
        if owner != tab_id || self.kb.active_pane != pane {
            return;
        }
        let Some(tab) = self.kb.pane_active_tab(pane).filter(|tab| tab.id == owner) else {
            return;
        };
        if !plain_tail(&tab.editor, id) {
            return;
        }
        self.kb.text_frame.field = Some((owner, id));
        self.kb.text_frame.redraw = true;
        tx.request_poll();
        tx.live_only();
    }
}
