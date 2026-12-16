//! Compare the selected match without transferring edit state or serializing
//! search terms. The host read can race another query, a change of scope,
//! an edit or cancellation. In that case the new intent wins.
use super::*;
use crate::ui::kb::state::Reference;
use pigcode_kb::{BlockId, DocPos};

#[derive(PartialEq, Eq)]
pub(in crate::ui::kb) struct FindTarget {
    version: u64,
    row: usize,
    bytes: Range<usize>,
    query: String,
    match_case: bool,
    headings_only: bool,
    section: Option<usize>,
}

impl FindTarget {
    pub(in crate::ui::kb) fn at(tab: &KbTabState) -> Option<Self> {
        let ed = &tab.editor;
        let find = &ed.find;
        if !find.can_compare(tab) {
            return None;
        }
        let (row, range) = find.matches.get(find.active)?;
        Some(Self {
            version: ed.doc.version(),
            row: *row,
            bytes: range.clone(),
            query: find.query.text.clone(),
            match_case: find.match_case,
            headings_only: find.headings_only,
            section: find.section.as_ref().map(|s| s.start_row()),
        })
    }

    pub(in crate::ui::kb) fn reader(
        &self,
        tab: &KbTabState,
        owner: &KbTabState,
    ) -> Option<(BlockId, NoteFind)> {
        let doc = &tab.editor.doc;
        let bid = doc.block_by_index(self.row)?.id;
        if !original::same_rows(&owner.editor.doc, doc, None) {
            return None;
        }
        // Recreate only the section binding in the receiving document.
        let scope = if let Some(row) = self.section {
            Some(section::Section::starting_at(doc, row)?)
        } else {
            None
        };
        let mut find = NoteFind {
            open: true,
            reader_compact: true,
            match_case: self.match_case,
            headings_only: self.headings_only,
            section: scope,
            return_writer: Some(owner.id.clone()),
            ..Default::default()
        };
        find.query.replace_text(&self.query);
        Some((bid, find))
    }
}

impl NoteFind {
    pub(in crate::ui::kb) fn summary(&self, tab: &KbTabState) -> bool {
        self.open
            && self.jump.is_none()
            && self.reader_compact
            && !self.query.focused
            && matches!(tab.reference, Some(Reference::Search))
    }

    pub(super) fn can_compare(&self, tab: &KbTabState) -> bool {
        self.is_live()
            && !self.matches.is_empty()
            && !self.composing()
            && self.replacement.is_none()
            && tab.reference.is_none()
            && tab.editor.active_edit.preedit().is_none()
            && tab.editor.active_table_cell.is_none()
    }

    pub(in crate::ui::kb) fn active_line(&self, doc: &DocumentBuffer) -> Option<usize> {
        if !self.is_live() {
            return None;
        }
        let (row, range) = self.matches.get(self.active)?;
        doc.source_line(DocPos::new(doc.block_by_index(*row)?.id, range.start))
    }
}

impl DesktopState {
    // Keep ⌘G local whenever a find bar is open. Only forward from the
    // original writer to its visible search reader, never to a pinned tab.
    pub(super) fn kb_find_destination(&self, pane: usize) -> usize {
        if self.kb.active_pane == pane
            && !self.kb.split.zoomed
            && !self.kb.has_open_overlay()
            && let Some(tab) = self.kb.focused_tab()
            && !tab.editor.find.open
            && !tab.editor.outline_query.focused
            && !self.kb.tag_query.focused
            && self.kb.inline_rename.is_none()
            && !tab.inline_title_focused
            && tab.editor.active_edit.preedit().is_none()
            && tab.editor.active_table_cell.is_none()
            && let Some((reader, writer)) = self.kb.preview_pair()
            && writer == pane
            && self.kb.pane_active_tab(reader).is_some_and(|t| {
                matches!(t.reference, Some(Reference::Search)) && t.editor.find.is_live()
            })
        {
            return reader;
        }
        pane
    }

    pub(super) fn kb_compare_hit(&mut self, pane: usize, tx: &mut Tx) -> bool {
        if self.kb.active_pane != pane {
            return false;
        }
        let Some(target) = self.kb.pane_active_tab(pane).and_then(FindTarget::at) else {
            return false;
        };
        let accepted = self.kb_request_match(target);
        // A failed read leaves the current query and caret available.
        tx.focus(input_key(pane), false);
        tx.instant();
        accepted
    }

    pub(in crate::ui::kb) fn kb_match_mounted(&mut self, reader: usize, owner: &str, tx: &mut Tx) {
        let writer = 1 - reader;

        if self.kb.active_pane == writer
            && !self.kb.has_open_overlay()
            && let Some(tab) = self
                .kb
                .pane_active_tab_mut(writer)
                .filter(|t| t.id == owner)
        {
            // A new split already consumed the resume position at mount.
            // An existing split only remounts the destination row.
            let ed = &mut tab.editor;
            if let Some((bid, top)) = ed.resume_row.take() {
                tx.scroll_key_to(block_row_key(writer, owner, bid), top);
            }
            if std::mem::take(&mut ed.resume_typing)
                && let Some(bid) = ed.active_block
            {
                tx.focus_when_shown(active_input_key(writer, owner, bid), false);
            }
            tx.instant();
        }
        self.kb_reveal_find(reader, tx);
    }

    pub(in crate::ui::kb) fn kb_return_to_reference(&mut self, pane: usize, id: &str, tx: &mut Tx) {
        let Some(tab) = self.kb.pane_active_tab_mut(pane).filter(|t| t.id == id) else {
            return;
        };
        if tab.editor.find.composing() {
            return;
        }
        if let Some(ordinal) = tab.preview_ordinal()
            && let Some(pos) = tab.editor.doc.heading_caret(ordinal)
        {
            tab.editor.find.close();
            tab.editor.pending_anchor = Some(pos.block_id);
        } else if matches!(tab.reference, Some(Reference::Search)) {
            self.kb_reveal_find(pane, tx);
        } else {
            return;
        }
        if self.kb.active_pane != pane {
            self.kb_refocus_writer(tx);
        }
        tx.instant();
    }
}

// Keep the full query and filter controls one click away while writing.
pub(super) fn reader_field(field: El, tab: &KbTabState, pane: usize, t: &PigcodeTheme) -> El {
    let ed = &tab.editor;
    let find = &ed.find;
    let mut limits = vec![];
    if find.match_case {
        limits.push("Aa");
    }
    if find.headings_only {
        limits.push("仅标题");
    }
    if let Some(scope) = &find.section {
        limits.push(if scope.title(&ed.doc).is_some() {
            "本节"
        } else {
            "范围失效"
        });
    }
    let scope = limits.join(" · ");
    let content = if scope.is_empty() {
        find.query.text.clone()
    } else {
        format!("{scope} · {}", find.query.text)
    };
    let hint = format!("更改对照查找词和范围，{content}");
    instant_interactive(
        field
            .key(format!("kb-find-summary-{pane}"))
            .role("button")
            .label(hint.clone())
            .help(hint)
            .cursor(t.interactive_cursor())
            .hover(t.hover)
            .press(t.selected)
            .child(
                text(content)
                    .font(t.ty_ui)
                    .color(t.text_primary)
                    .grow(1.)
                    .min_w(0.)
                    .shrink()
                    .truncate()
                    .a11y_hidden(),
            )
            .on_press_tx(move |s: &mut DesktopState, tx| {
                s.kb_focus_pane(pane);
                s.kb_open_find(pane, tx);
            }),
    )
}

pub(super) fn next_button(pane: usize, label: &'static str, t: &PigcodeTheme) -> El {
    let shortcut = if cfg!(target_os = "macos") {
        "⌘G"
    } else {
        "Ctrl+G"
    };
    crate::ui::kb::chrome::control(
        row()
            .key(format!("kb-find-next-{pane}"))
            .h(24.)
            .px(5.)
            .gap(3.)
            .center_y()
            .role("button")
            .label(label)
            .help(label)
            .child(
                icon(&icons::CHEVRON_DOWN, 13.)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            )
            .child(
                text(shortcut)
                    .font(t.ty_small)
                    .color(t.text_secondary)
                    .a11y_hidden(),
            ),
        false,
        t,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_verified_copy_takes_the_index_only_after_the_whole_note_matches() {
        let mut state = DesktopState::default();
        state.load_kb_workspace_scene_fixture(false);
        state.kb.active_pane = 0;
        let mut library = DesktopState::default();
        library.load_kb_workspace_scene_fixture(false);
        let reader = library.kb.pane_active_tab_mut(0).unwrap();
        let raw = "项目 RUNE 和 Rune\n".repeat(5000);
        let origin = state.kb.pane_active_tab_mut(0).unwrap();
        let ed = &mut origin.editor;
        ed.reload_markdown(&raw);
        ed.find.open = true;
        ed.find.query.replace_text("rune");
        ed.find.refresh(&ed.doc);
        ed.find.active = 7_011;
        let ptr = ed.find.matches.as_ptr();
        assert_eq!(ed.find.matches.len(), 10_000);
        let hit = FindTarget::at(origin).unwrap();
        reader.editor.reload_markdown(&format!("{raw}变化"));
        assert!(hit.reader(reader, origin).is_none());
        assert!(origin.editor.find.open);
        assert_eq!(origin.editor.find.matches.as_ptr(), ptr);
        reader.editor.reload_markdown(&raw);
        let (_, mut lookup) = hit.reader(reader, origin).unwrap();
        state.kb_transfer_find(0, &mut lookup);
        assert_eq!(lookup.active, 7_011);
        assert_eq!(lookup.matches.as_ptr(), ptr);
        assert_eq!(lookup.matches.len(), 10_000);
        assert!(!state.kb.focused_tab().unwrap().editor.find.open);
    }
}
