//! Collapsing a split keeps the user's reading position. A second copy
//! with local edits, history or a different view is an independent tab.
use crate::ui::kb::{
    state::{KbTabKind, KbTabState, KbWorkspaceState},
    tasks::Filter,
};
use pigcode_kb::ViewMode;
use std::collections::HashMap;

#[derive(PartialEq, Eq, Hash)]
enum Page<'a> {
    Note(&'a str, &'a str, u64, &'a str, ViewMode),
    Tasks(Filter, String, u32),
}

fn replaceable(tab: &KbTabState) -> Option<Page<'_>> {
    if tab.has_pending_changes()
        || tab.save_error.is_some()
        || tab.close_after_ack.is_some()
        || tab.source_missing
    {
        return None;
    }
    match tab.kind {
        KbTabKind::Note => {
            let editor = &tab.editor;
            if tab.inline_title_focused
                || editor.find.open
                || editor.active_table_cell.is_some()
                || editor.doc.can_undo()
                || editor.doc.can_redo()
                || tab.content_sha256.is_empty()
            {
                return None;
            }
            Some(Page::Note(
                &tab.note_key,
                &tab.rel_path,
                tab.revision,
                &tab.content_sha256,
                editor.view_mode,
            ))
        }
        KbTabKind::Tasks => {
            let (filter, query, offset) = tab.tasks.as_ref()?.merge_key()?;
            Some(Page::Tasks(filter, query, offset))
        }
        _ => None,
    }
}

impl KbWorkspaceState {
    pub(in crate::ui::kb) fn merge_duplicate_tabs(&mut self, pane: usize) {
        let group = &self.panes[pane];
        if group.tab_ids.len() < 2 {
            return;
        }
        let mut keep = HashMap::new();
        let mut remove = HashMap::new();
        let current = group.active_tab_id.as_ref();
        // Visit the active document first. Its live editor, caret and
        // highlight win even if its old pane was on the right.
        for id in current
            .into_iter()
            .chain(group.tab_ids.iter().filter(|id| Some(*id) != current))
        {
            let Some(tab) = self.tab_by_id(id) else {
                continue;
            };
            let Some(page) = replaceable(tab) else {
                continue;
            };
            let retained = keep.entry((&tab.host_id, &tab.kb_id, page)).or_insert(id);
            if *retained != id {
                remove.insert(id.clone(), ((*retained).clone(), tab.pinned));
            }
        }
        if remove.is_empty() {
            return;
        }
        for (dropped, (id, pinned)) in &remove {
            if *pinned && let Some(tab) = self.tab_by_id_mut(id) {
                tab.pinned = true;
            }
            self.panes[pane].trail.redirect(dropped, id);
        }
        let group = &mut self.panes[pane];
        group.tab_ids.retain(|id| !remove.contains_key(id));
        group.trail.coalesce(group.active_tab_id.as_deref());
        self.tabs.retain(|t| {
            !remove.contains_key(&t.id) || self.panes[1 - pane].tab_ids.contains(&t.id)
        });
    }
}

// A temporary reader is created by the outline, never inferred from
// matching file names or modes. A normal split still keeps both editors.
impl KbWorkspaceState {
    pub(in crate::ui::kb) fn preview_pair(&self) -> Option<(usize, usize)> {
        (0..2).find_map(|reader| {
            let tab = self.pane_active_tab(reader)?;
            if tab.chapter_preview.is_none()
                || tab.pinned
                || tab.editor.view_mode != ViewMode::Reading
                || replaceable(tab).is_none()
            {
                return None;
            }
            let writer = 1 - reader;
            let source = self.pane_active_tab(writer)?;
            (source.kind == KbTabKind::Note
                && source.chapter_preview.is_none()
                && source.id != tab.id
                && source.host_id == tab.host_id
                && source.kb_id == tab.kb_id
                && source.note_key == tab.note_key
                && source.rel_path == tab.rel_path
                && !source.source_missing
                && source.conflict.is_none())
            .then_some((reader, writer))
        })
    }

    pub(in crate::ui::kb) fn finish_comparison(&mut self) {
        if let Some((reader, writer)) = self.preview_pair()
            && let Some(id) = self.panes[reader].active_tab_id.clone()
        {
            self.panes[reader].detach(&id);
            self.tabs.retain(|t| t.id != id);
            self.active_pane = writer;
            if let Some(source) = self.pane_active_tab_mut(writer) {
                let ed = &mut source.editor;
                ed.resume_typing = ed.visible_input().is_some();
            }
        }
        // Keep inactive references and independent tabs when the user
        // has already moved on. They now belong to the merged group.
        for tab in &mut self.tabs {
            tab.chapter_preview = None;
        }
    }
}
