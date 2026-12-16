//! File operations that must wait until the editor and the host agree.
use std::time::{Duration, Instant};

use pigcode_protocol::{
    HostId,
    kb::{KbConflictDetail, KbId, KbNoteRenameParams},
};
use rune::Tx;

use super::state::{
    KB_AUTOSAVE_DEBOUNCE_MS, KbConflictState, KbTabKind, KbTabState, filename_stem_from_rel_path,
};
use crate::{
    host_bridge::BridgeCommand,
    state::{DesktopState, PrimaryNav},
};

pub(super) struct PendingRename {
    pub to: String,
    pub sent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitIntent {
    Close,
    Quit,
}

/// Autosave at the first of two deadlines. A continuing run keeps its
/// original start; a pause can still dispatch much sooner.
#[derive(Clone, Copy, Debug)]
pub(super) struct AutosaveWindow {
    first: Instant,
    last: Instant,
}

const SAVE_WHILE_TYPING: Duration = Duration::from_secs(10);

impl KbTabState {
    pub(super) fn schedule_autosave(&mut self, now: Instant) {
        let window = self.autosave.get_or_insert(AutosaveWindow {
            first: now,
            last: now,
        });
        window.last = now;
    }

    /// Edits made in flight already have a new window. Do not move the
    /// start of that window forward when an earlier save is acknowledged.
    pub(super) fn reconcile_autosave(&mut self) {
        if !self.dirty {
            self.autosave = None;
        } else if self.autosave.is_none() {
            self.schedule_autosave(Instant::now());
        }
    }

    pub(super) fn autosave_delay(&self, now: Instant) -> Option<Duration> {
        let window = self.autosave?;
        if self.kind != KbTabKind::Note
            || !self.dirty
            || self.conflict.is_some()
            || self.source_missing
            || self.save_in_flight_seq.is_some()
            || self.renaming()
            || self.editor.active_edit.preedit().is_some()
            || self
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|cell| cell.edit.preedit().is_some())
        {
            return None;
        }
        let quiet = window.last + Duration::from_millis(KB_AUTOSAVE_DEBOUNCE_MS);
        let due = quiet.min(window.first + SAVE_WHILE_TYPING);
        Some(due.saturating_duration_since(now))
    }

    pub(super) fn has_pending_changes(&self) -> bool {
        self.dirty
            || self.upload.is_some()
            || self.has_property_draft()
            || self
                .tasks
                .as_ref()
                .is_some_and(|list| list.pending.is_some())
            || self.data_view.as_ref().is_some_and(|dv| {
                !dv.patches.is_empty() || dv.editing_cell.is_some() || dv.saving_definition
            })
            || self.save_in_flight_seq.is_some()
            || self.conflict.is_some()
            || self.pending_rename.is_some()
            || !self.pending_properties.is_empty()
            || self.editor.active_edit.preedit().is_some()
            || self.inline_title_edit.preedit().is_some()
            || self
                .editor
                .active_table_cell
                .as_ref()
                .is_some_and(|c| c.edit.preedit().is_some())
    }

    pub(super) fn renaming(&self) -> bool {
        self.pending_rename.as_ref().is_some_and(|r| r.sent)
    }

    pub(super) fn cancel_pending_rename(&mut self) {
        if self.pending_rename.take().is_some() {
            let stem = filename_stem_from_rel_path(&self.rel_path);
            self.inline_title_edit.replace_text(stem.clone());
            self.title = stem;
            self.close_after_ack = None;
        }
    }

    pub(super) fn keep_conflict(&mut self, detail: KbConflictDetail) {
        self.cancel_pending_rename();
        self.close_after_ack = None;
        self.save_after_ack = false;
        self.conflict = Some(KbConflictState {
            notified_revision: detail.current_revision,
            detail,
        });
        self.save_error = None;
        self.dirty = true;
        self.autosave = None;
    }
}

impl DesktopState {
    pub(super) fn kb_record_input(&self) {
        if let Some(bridge) = &self.host_bridge {
            bridge.note_kb_input();
        }
    }

    /// Inline title, file tree and board moves all honour the same library
    /// preference. A stale editor must never overwrite a refactored file.
    pub(super) fn kb_request_rename(
        &mut self,
        host_id: HostId,
        kb_id: KbId,
        from: String,
        to: String,
        fallback_rev: Option<u64>,
    ) {
        if from == to {
            return;
        }
        let ids: Vec<_> = self
            .kb
            .tabs
            .iter()
            .filter(|t| t.host_id == host_id && t.kb_id == kb_id && t.rel_path == from)
            .map(|t| t.id.clone())
            .collect();
        let Some(first) = ids.first() else {
            self.send_bridge(BridgeCommand::KbNoteRename {
                host_id,
                params: KbNoteRenameParams {
                    kb_id,
                    from_rel_path: from,
                    to_rel_path: to,
                    base_revision: fallback_rev,
                    update_links: None,
                },
            });
            return;
        };
        let mut owner = None;
        for id in &ids {
            if !self.kb_prepare_note_save(id) {
                return;
            }
            let Some(tab) = self.kb.tab_by_id_mut(id) else {
                return;
            };
            if let Some(pending) = &tab.pending_rename {
                if pending.to != to {
                    tab.inline_title_edit
                        .replace_text(filename_stem_from_rel_path(&pending.to));
                    self.show_toast("正在重命名，请稍后再试");
                }
                return;
            }
            if tab.conflict.is_some() || (tab.has_pending_changes() && owner.is_some()) {
                for tab in &mut self.kb.tabs {
                    if ids.contains(&tab.id) {
                        tab.inline_title_edit
                            .replace_text(filename_stem_from_rel_path(&from));
                    }
                }
                self.show_toast("请先保存各分屏中的内容并解决冲突，再重命名");
                return;
            }
            if tab.has_pending_changes() {
                owner = Some(id);
            }
        }
        let id = owner.unwrap_or(first);
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        if !self.live_mode {
            tab.rel_path = to;
            tab.title = filename_stem_from_rel_path(&tab.rel_path);
            tab.inline_title_edit.replace_text(tab.title.clone());
            return;
        }
        tab.pending_rename = Some(PendingRename { to, sent: false });
        self.kb_continue_rename(id);
    }

    pub(super) fn kb_continue_rename(&mut self, id: &str) {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(request) = tab.pending_rename.as_mut() else {
            return;
        };
        if request.sent {
            return;
        }
        if tab.dirty || tab.save_in_flight_seq.is_some() {
            self.kb_save_tab_now(id);
            return;
        }
        request.sent = true;
        let cmd = BridgeCommand::KbNoteRename {
            host_id: tab.host_id.clone(),
            params: KbNoteRenameParams {
                kb_id: tab.kb_id.clone(),
                from_rel_path: tab.rel_path.clone(),
                to_rel_path: request.to.clone(),
                base_revision: Some(tab.revision),
                update_links: None,
            },
        };
        self.send_bridge(cmd);
    }

    /// Do not depend on pointer movement or a blinking caret to wake the
    /// rendering loop for the last (debounced) write.
    pub(crate) fn kb_poll_write_deadlines(&mut self, tx: &mut Tx) -> bool {
        self.kb_schedule_workspace(tx);
        self.kb_poll_ask(tx);
        self.kb_poll_review();
        self.kb_poll_tasks(tx);
        self.kb_wake_library_refresh(tx);
        self.kb_poll_graph_views(tx);
        let mut redraw = self.kb_poll_images(tx);
        redraw |= self.kb_poll_mentions(tx, Instant::now());
        redraw |= self.kb.text_frame.poll(tx);
        let now = Instant::now();
        for tab in &mut self.kb.tabs {
            if let Some((_, until)) = tab.editor.reveal_mark {
                if until <= now {
                    tab.editor.reveal_mark = None;
                    tab.editor.find.line_mark = None;
                    redraw = true;
                } else {
                    tx.wake_after(until - now);
                }
            }
        }
        if let Some(delay) = self
            .kb
            .tabs
            .iter()
            .filter_map(|t| t.autosave_delay(now))
            .min()
        {
            tx.wake_after(delay.max(Duration::from_millis(1)));
        }
        let Some((intent, started)) = self.kb.pending_exit else {
            return redraw;
        };
        if self.kb_blocked_capture_exit(tx) {
            self.kb.pending_exit = None;
            return true;
        }
        let failed = self
            .kb
            .tabs
            .iter()
            .find(|t| {
                t.conflict.is_some()
                    || ((t.dirty || t.data_view.is_some())
                        && t.save_error.is_some()
                        && t.save_in_flight_seq.is_none())
            })
            .map(|t| t.id.clone());
        if failed.is_some() || started.elapsed() >= Duration::from_secs(15) {
            self.kb.pending_exit = None;
            if let Some(id) = failed {
                self.kb_reveal_unsaved(&id);
            }
            self.show_toast("尚有笔记未保存，已取消退出。请检查连接或处理版本冲突。");
            return true;
        }
        if self.kb.local.saving()
            || self.kb.tabs.iter().any(KbTabState::has_pending_changes)
            || self.kb.caches.values().any(|c| c.settings_pending != 0)
        {
            tx.wake_after(Duration::from_millis(150));
            return false;
        }
        if self.kb_await_layout(tx) {
            return false;
        }
        self.kb.pending_exit = None;
        match intent {
            ExitIntent::Quit => tx.quit(),
            ExitIntent::Close => tx.close_window(),
        }
        true
    }

    fn kb_reveal_unsaved(&mut self, id: &str) {
        if let Some(pane) = self
            .kb
            .panes
            .iter()
            .position(|p| p.tab_ids.iter().any(|k| k == id))
        {
            self.nav = PrimaryNav::KnowledgeBase;
            self.kb.settings_open = false;
            self.kb_select_tab(pane, id);
        }
    }

    pub(crate) fn kb_request_exit(&mut self, intent: ExitIntent, tx: &mut Tx) -> bool {
        self.kb.pending_exit = None;
        if self.kb.template_apply_draft.pending.is_some() {
            self.show_toast("正在创建模板笔记，请稍后再退出");
            return false;
        }
        if self.kb_blocked_capture_exit(tx) {
            return false;
        }
        if let Some(id) = self
            .kb
            .tabs
            .iter()
            .find(|t| t.upload.is_some())
            .map(|t| t.id.clone())
        {
            self.kb_reveal_unsaved(&id);
            self.show_toast("请先完成图片插入，再退出");
            return false;
        }
        if self.kb.settings_open {
            self.kb_commit_registry_text_if_changed();
            self.kb_commit_manifest_text_if_changed();
        }
        let tabs: Vec<_> = self
            .kb
            .tabs
            .iter()
            .map(|t| (t.id.clone(), t.kind.clone()))
            .collect();
        for (id, kind) in &tabs {
            if *kind != KbTabKind::Note {
                if !self.kb_commit_view_cell(id) {
                    self.kb_reveal_unsaved(id);
                    return false;
                }
                continue;
            }
            if !self.kb_prepare_note_save(id)
                || self.kb.tab_by_id(id).is_some_and(|t| {
                    t.conflict.is_some() || t.inline_title_edit.preedit().is_some()
                })
            {
                self.kb_reveal_unsaved(id);
                self.show_toast("请先完成输入或处理版本冲突，再关闭窗口");
                return false;
            }
            if self.kb.tab_by_id(id).is_some_and(|t| {
                t.inline_title_focused
                    && t.pending_rename.is_none()
                    && t.inline_title_edit.text.trim() != t.title
            }) {
                self.kb_commit_inline_title(self.kb.active_pane, id, false, tx);
            }
            if self.kb.tab_by_id(id).is_some_and(|t| t.dirty) {
                self.kb_save_tab_now(id);
            }
        }
        if self.kb.local.saving()
            || self.kb.tabs.iter().any(KbTabState::has_pending_changes)
            || self.kb.caches.values().any(|c| c.settings_pending != 0)
            || self.kb_await_layout(tx)
        {
            self.kb.pending_exit = Some((intent, Instant::now()));
            tx.wake_after(Duration::from_millis(50));
            return false;
        }
        true
    }
}
