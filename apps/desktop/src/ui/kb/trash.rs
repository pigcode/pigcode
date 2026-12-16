//! A soft delete belongs to one library, even with tabs open on other
//! hosts. Do not add a deleted page to the normal reopen stack.
use super::state::{KbSplitMode, KbTabKind, KbWorkspaceState};
use crate::state::{DesktopState, PrimaryNav};
use crate::ui::{settings::instant_interactive, theme::PigcodeTheme};
use pigcode_protocol::{
    HostId,
    kb::{KbId, KbNoteDetail, KbTrashId, KbTrashItem},
};
use rune::{El, row, text};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

impl KbWorkspaceState {
    /// A delete and its undo can straddle input from another pane or an
    /// IME. Reattach only the exact saved base. Never replace a draft with
    /// the restored file or let a different version become its save base.
    pub(super) fn reconnect_restored(
        &mut self,
        host: &HostId,
        library: &KbId,
        note: &KbNoteDetail,
    ) {
        for tab in &mut self.tabs {
            if tab.source_missing
                && tab.kind == KbTabKind::Note
                && &tab.host_id == host
                && &tab.kb_id == library
                && tab.rel_path == note.summary.rel_path
                && tab.note_key == note.summary.note_key
                && !tab.content_sha256.is_empty()
                && tab.content_sha256 == note.content_sha256
                && tab.conflict.is_none()
            {
                tab.revision = note.summary.revision;
                tab.last_saved_at = Some(note.summary.updated_at.clone());
                tab.source_missing = false;
                tab.save_error = None;
                if tab.dirty {
                    tab.autosave = None;
                    tab.schedule_autosave(Instant::now());
                }
            }
        }
    }

    pub(super) fn detach_deleted(&mut self, library: &KbId, path: &str) {
        let mut gone = HashSet::new();
        for tab in self.tabs.iter_mut().filter(|tab| {
            tab.kind == KbTabKind::Note && &tab.kb_id == library && tab.rel_path == path
        }) {
            // A keystroke can arrive after the delete was dispatched.
            if tab.has_pending_changes() {
                tab.source_missing = true;
                tab.save_error = Some("原文件已移入回收站，请另存当前内容".into());
            } else {
                gone.insert(tab.id.clone());
            }
        }
        if gone.is_empty() {
            return;
        }
        self.tabs.retain(|tab| !gone.contains(&tab.id));
        self.last_tab_by_library.retain(|_, id| !gone.contains(id));
        let local: HashSet<&str> = self
            .tabs
            .iter()
            .filter(|t| &t.kb_id == library)
            .map(|t| t.id.as_str())
            .collect();
        let had_secondary = !self.panes[1].tab_ids.is_empty();
        for pane in &mut self.panes {
            if let Some(active) = pane.active_tab_id.as_ref().filter(|id| gone.contains(*id)) {
                // Closest neighbour on this side, preferring the tab to
                // the right on ties. None opens the current library's home.
                let old = pane.tab_ids.iter().position(|id| id == active).unwrap_or(0);
                pane.active_tab_id = pane
                    .tab_ids
                    .iter()
                    .enumerate()
                    .filter(|(_, id)| local.contains(id.as_str()))
                    .min_by_key(|(i, _)| (i.abs_diff(old), *i < old))
                    .map(|(_, id)| id.clone());
            }
            pane.tab_ids.retain(|id| !gone.contains(id));
            for id in &gone {
                pane.trail.forget(id);
            }
            pane.trail.coalesce(pane.active_tab_id.as_deref());
        }
        if had_secondary
            && self.panes[1].tab_ids.is_empty()
            && (self.active_pane == 0
                || self.panes[0]
                    .active_tab_id
                    .as_deref()
                    .is_none_or(|id| local.contains(id)))
        {
            self.active_pane = 0;
            self.split_mode = KbSplitMode::Single;
            self.split.zoomed = false;
            self.split.tab_drag = None;
            self.tab_picker = None;
            self.pane_more_menu_open = None;
        }
    }
}

/// A notification may be replaced before a button press is delivered.
/// Check its lifetime and item ID both at display and on activation.
pub(super) struct TrashUndo {
    host: HostId,
    library: KbId,
    item: KbTrashId,
    expires: Instant,
}

impl DesktopState {
    pub(super) fn kb_deleted_notice(&mut self, library: KbId, trash: &KbTrashItem) {
        self.show_toast(format!("已移入回收站「{}」", trash.title));
        self.kb.trash_undo = None;
        if let Some(kb) = self.kb.kb_by_id(&library)
            && self.kb.active_kb_id.as_ref() == Some(&library)
        {
            let expires = Instant::now() + Duration::from_secs(6);
            self.toast_expires_at = Some(expires);
            self.kb.trash_undo = Some(TrashUndo {
                host: kb.host_id.clone(),
                library,
                item: trash.id.clone(),
                expires,
            });
        }
    }

    fn trash_action(&self) -> Option<&TrashUndo> {
        let undo = self.kb.trash_undo.as_ref()?;
        (self.nav == PrimaryNav::KnowledgeBase
            && !self.kb.settings_open
            && !self.kb.has_open_overlay()
            && self.toast_expires_at == Some(undo.expires)
            && Instant::now() < undo.expires
            && self.kb.active_kb_id.as_ref() == Some(&undo.library)
            && self.kb.active_host_id.as_ref() == Some(&undo.host)
            && self
                .kb
                .caches
                .get(&undo.library)?
                .trash
                .iter()
                .any(|item| item.id == undo.item))
        .then_some(undo)
    }
}

pub(in crate::ui) fn undo_button(s: &DesktopState, t: &PigcodeTheme) -> Option<El> {
    let undo = s.trash_action()?;
    let deadline = undo.expires;
    let item = undo.item.clone();
    Some(instant_interactive(
        t.kit.focus_ring(
            row()
                .key("kb-toast-undo-trash")
                .role("button")
                .label("撤销移入回收站")
                .focusable(true)
                .cursor(t.interactive_cursor())
                .center()
                .h(26.)
                .px(7.)
                .radius(6.)
                .hover(t.hover)
                .press(t.selected)
                .child(text("撤销").font(t.ty_ui_medium).color(t.text_primary))
                .on_press_tx(move |s: &mut DesktopState, tx| {
                    if s.trash_action()
                        .is_some_and(|u| u.item == item && u.expires == deadline)
                        && let Some(undo) = s.kb.trash_undo.take()
                    {
                        s.toast_message = None;
                        s.toast_expires_at = None;
                        s.kb_restore_trash_item(undo.library, undo.item);
                        tx.instant();
                    }
                }),
            1.,
            1.,
        ),
    ))
}
