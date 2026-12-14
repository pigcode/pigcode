//! Serialize table, select and board edits per tab. A refresh may arrive between
//! two keystrokes, so neither a query nor an earlier write may drop the new edit.
use std::collections::BTreeMap;

use pigcode_protocol::kb::{KbId, KbNoteDetail, KbNoteUpdateParams};
use serde_json::Value;

use super::properties::parse_value;
use super::state::{KbDataViewTabState, KbTabKind};
use crate::{host_bridge::BridgeCommand, state::DesktopState};

#[derive(Debug, Clone)]
pub(super) struct CellPatch {
    pub path: String,
    pub revision: u64,
    pub key: String,
    pub value: Value,
}

impl KbDataViewTabState {
    fn advance_revision(&mut self, path: &str, before: u64, after: u64) {
        if let Some(edit) = &mut self.editing_cell
            && edit.rel_path == path
            && edit.revision == before
        {
            edit.revision = after;
        }
        if let Some(menu) = &mut self.select_popover
            && menu.rel_path == path
            && menu.revision == before
        {
            menu.revision = after;
        }
        if let Some((rel, rev, _, _)) = &mut self.board_move_menu
            && rel == path
            && *rev == before
        {
            *rev = after;
        }
        for other in &mut self.patches {
            if other.path == path && other.revision == before {
                other.revision = after;
            }
        }
        if let Some(result) = &mut self.result {
            for row in result
                .rows
                .iter_mut()
                .chain(result.groups.iter_mut().flat_map(|group| &mut group.rows))
            {
                if row.note.rel_path == path && row.note.revision == before {
                    row.note.revision = after;
                }
            }
        }
    }
}

impl DesktopState {
    pub(super) fn kb_commit_view_cell(&mut self, id: &str) -> bool {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return true;
        };
        let Some(dv) = tab.data_view.as_mut() else {
            return true;
        };
        if tab.save_error.is_some() {
            self.show_toast("上一次修改尚未保存，请先重试或放弃该项修改");
            return false;
        }
        let Some(cell) = dv.editing_cell.as_ref() else {
            return true;
        };
        if cell.edit.preedit().is_some() {
            self.show_toast("请先完成输入法选词");
            return false;
        }
        let value = match parse_value(
            &cell.col_key,
            &cell.edit.text,
            cell.original.as_ref(),
            cell.field.as_ref(),
        ) {
            Ok(value) => value,
            Err(error) => {
                self.show_toast(error);
                return false;
            }
        };
        let changed = cell.original.as_ref().unwrap_or(&Value::Null) != &value;
        let Some(cell) = dv.editing_cell.take() else {
            return false;
        };
        if changed {
            self.kb_enqueue_view_patch(
                id,
                CellPatch {
                    path: cell.rel_path,
                    revision: cell.revision,
                    key: cell.col_key,
                    value,
                },
            );
        } else {
            self.kb_finish_view_edits(id);
        }
        true
    }

    pub(super) fn kb_cancel_view_cell(&mut self, id: &str) {
        if let Some(dv) = self.kb.tab_by_id_mut(id).and_then(|t| t.data_view.as_mut()) {
            dv.editing_cell = None;
        }
        self.kb_finish_view_edits(id);
    }

    pub(super) fn kb_data_view_patch_property(
        &mut self,
        id: &str,
        kb_id: &KbId,
        path: String,
        revision: u64,
        key: String,
        value: Value,
    ) {
        if !self.kb.tab_by_id(id).is_some_and(|t| &t.kb_id == kb_id)
            || !self.kb_commit_view_cell(id)
        {
            return;
        }
        self.kb_enqueue_view_patch(
            id,
            CellPatch {
                path,
                revision,
                key,
                value,
            },
        );
    }

    fn kb_enqueue_view_patch(&mut self, id: &str, patch: CellPatch) {
        let Some(dv) = self.kb.tab_by_id_mut(id).and_then(|t| t.data_view.as_mut()) else {
            return;
        };
        dv.select_popover = None;
        if let Some(result) = dv.result.as_mut() {
            for row in result
                .rows
                .iter_mut()
                .chain(result.groups.iter_mut().flat_map(|g| &mut g.rows))
            {
                if row.note.rel_path == patch.path {
                    row.values.insert(patch.key.clone(), patch.value.clone());
                }
            }
        }
        // Invalidate any older page request. The next query waits for the last write.
        dv.query_generation = dv.query_generation.wrapping_add(1);
        dv.loading = false;
        if !self.live_mode {
            self.kb_data_view_recompute_offline_groups(id);
            return;
        }
        dv.patches.push_back(patch);
        dv.refresh_after_edit = true;
        self.kb_send_next_patch(id);
    }

    fn kb_send_next_patch(&mut self, id: &str) {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        if tab.save_in_flight_seq.is_some() || tab.save_error.is_some() {
            return;
        }
        let Some(patch) = tab.data_view.as_ref().and_then(|dv| dv.patches.front()) else {
            self.kb_finish_view_edits(id);
            return;
        };
        let seq = tab.next_save_seq;
        tab.next_save_seq = seq.wrapping_add(1);
        tab.save_in_flight_seq = Some(seq);
        let cmd = BridgeCommand::KbNotePatchProperties {
            host_id: tab.host_id.clone(),
            tab_id: id.into(),
            seq,
            params: KbNoteUpdateParams {
                kb_id: tab.kb_id.clone(),
                rel_path: patch.path.clone(),
                base_revision: patch.revision,
                raw_content: None,
                body: None,
                properties: Some(BTreeMap::from([(patch.key.clone(), patch.value.clone())])),
                note_type: None,
                expected_sha256: None,
                snapshot_reason: None,
            },
        };
        self.send_bridge(cmd);
    }

    pub(super) fn kb_view_patch_result(
        &mut self,
        id: &str,
        seq: u64,
        result: Result<Box<KbNoteDetail>, String>,
    ) {
        let Some(tab) = self
            .kb
            .tab_by_id_mut(id)
            .filter(|t| t.save_in_flight_seq == Some(seq))
        else {
            return;
        };
        let Some(dv) = tab.data_view.as_mut() else {
            return;
        };
        let Some(patch) = dv.patches.front() else {
            return;
        };
        tab.save_in_flight_seq = None;
        let detail = match result {
            Ok(detail) if detail.summary.rel_path == patch.path => *detail,
            response => {
                tab.close_after_ack = None;
                tab.save_error = Some(
                    response
                        .err()
                        .unwrap_or_else(|| "写入回执与编辑的笔记不一致".into()),
                );
                self.show_toast("表格或看板修改未保存，已保留输入");
                return;
            }
        };
        let kb = tab.kb_id.clone();
        let before = patch.revision;
        dv.patches.pop_front();
        dv.advance_revision(&detail.summary.rel_path, before, detail.summary.revision);
        for note in &mut self.kb.tabs {
            if note.kb_id == kb
                && note.kind == KbTabKind::Note
                && note.rel_path == detail.summary.rel_path
                && !note.has_pending_changes()
                && note.revision < detail.summary.revision
            {
                note.apply_saved_detail(detail.clone(), true);
            }
        }
        self.kb_send_next_patch(id);
        self.kb_refresh_kb_contents(&kb);
    }

    pub(super) fn kb_resolve_view_error(&mut self, id: &str, discard: bool) {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(dv) = tab.data_view.as_mut() else {
            return;
        };
        if tab.save_error.take().is_none() {
            return;
        }
        if discard {
            dv.patches.pop_front();
        }
        self.kb_send_next_patch(id);
    }

    pub(super) fn kb_finish_view_edits(&mut self, id: &str) {
        let Some(tab) = self.kb.tab_by_id_mut(id) else {
            return;
        };
        let Some(view) = tab.data_view.as_ref() else {
            return;
        };
        if !view.patches.is_empty() || view.editing_cell.is_some() {
            return;
        }
        if let Some(pane) = tab.close_after_ack.take() {
            self.kb_close_tab(pane, id);
        } else if view.refresh_after_edit
            && view.select_popover.is_none()
            && view.board_move_menu.is_none()
        {
            self.kb_data_view_requery(id);
        }
    }
}
