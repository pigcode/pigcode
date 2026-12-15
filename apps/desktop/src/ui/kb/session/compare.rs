//! A chapter reference is a private read. Keep the source pane active,
//! and do not create a split until the exact saved version is available.
use super::{
    BridgeCommand, DesktopState, KbPageContent, KbPageRead, KbTabKind, KbTabState, PrimaryNav,
};
use pigcode_kb::ViewMode;

#[derive(PartialEq, Eq)]
enum Waiting {
    Save(u64),
    Read { ticket: u64, sha256: String },
}

pub(super) struct Comparison {
    waiting: Waiting,
    source: usize,
    owner: String,
    peer: Option<String>,
    ordinal: usize,
    heading: String,
}

impl Comparison {
    fn current(&self, s: &DesktopState) -> bool {
        s.nav == PrimaryNav::KnowledgeBase
            && !s.kb.settings_open
            && !s.kb.has_open_overlay()
            && s.kb.active_pane == self.source
            && s.kb
                .focused_tab()
                .is_some_and(|t| t.id == self.owner && t.close_after_ack.is_none())
            && s.kb.panes[1 - self.source].active_tab_id == self.peer
    }

    pub(super) fn receives(&self, ticket: u64) -> bool {
        matches!(self.waiting, Waiting::Read {ticket: expected, ..} if ticket == expected)
    }
}

impl DesktopState {
    pub(in crate::ui::kb) fn kb_compare_chapter(&mut self, ordinal: usize) -> bool {
        self.kb.session.comparison = None;
        let Some(tab) = self.kb.focused_tab() else {
            return false;
        };
        if !self.live_mode
            || self.kb.has_open_overlay()
            || tab.close_after_ack.is_some()
            || tab.kind != KbTabKind::Note
            || tab.editor.outline_query.preedit().is_some()
        {
            return false;
        }
        if tab.conflict.is_some()
            || tab.source_missing
            || tab.upload.is_some()
            || tab.pending_rename.is_some()
        {
            self.show_toast("请先处理当前笔记的未完成操作，再打开对照");
            return false;
        }
        let Some(&i) = tab.editor.doc.heading_indices().get(ordinal) else {
            return false;
        };
        let heading = tab.editor.doc.blocks()[i].raw.clone();
        let source = self.kb.active_pane;
        let owner = tab.id.clone();
        let peer = self.kb.panes[1 - source].active_tab_id.clone();
        if self
            .kb_chapter_peer(tab, 1 - source)
            .is_some_and(KbTabState::has_pending_changes)
        {
            self.show_toast("另一侧有未完成的编辑，已保留原位置");
            return false;
        }
        if tab.has_pending_changes() {
            self.kb_save_tab_now(&owner);
        }
        let Some(tab) = self.kb.tab_by_id(&owner) else {
            return false;
        };
        let waiting = if let Some(seq) = tab.save_in_flight_seq {
            Waiting::Save(seq)
        } else if tab.has_pending_changes() {
            return false;
        } else {
            Waiting::Read {
                sha256: tab.content_sha256.clone(),
                ticket: self.kb.session.ticket(),
            }
        };
        let request = Comparison {
            waiting,
            source,
            owner,
            peer,
            ordinal,
            heading,
        };
        self.kb_request_chapter(request)
    }

    fn kb_chapter_peer(&self, src: &KbTabState, other: usize) -> Option<&KbTabState> {
        self.kb.panes[other].tab_ids.iter().find_map(|id| {
            self.kb.tab_by_id(id).filter(|tab| {
                tab.kind == KbTabKind::Note
                    && tab.host_id == src.host_id
                    && tab.kb_id == src.kb_id
                    && tab.rel_path == src.rel_path
            })
        })
    }

    fn kb_request_chapter(&mut self, request: Comparison) -> bool {
        if !request.current(self) {
            return false;
        }
        if let Waiting::Read { ticket, .. } = request.waiting {
            let Some(tab) = self.kb.focused_tab() else {
                return false;
            };
            self.send_bridge(BridgeCommand::KbReadPage {
                ticket,
                host_id: tab.host_id.clone(),
                kb_id: tab.kb_id.clone(),
                target: KbPageRead::Note {
                    path: tab.rel_path.clone(),
                    key: Some(tab.note_key.clone()),
                },
            });
        }
        self.kb.session.comparison = Some(request);
        true
    }

    pub(in crate::ui::kb) fn kb_chapter_save_finished(
        &mut self,
        id: &str,
        seq: u64,
        success: bool,
    ) {
        let pending = &mut self.kb.session.comparison;
        if !pending
            .as_ref()
            .is_some_and(|r| r.owner == id && r.waiting == Waiting::Save(seq))
        {
            return;
        }
        let Some(mut request) = pending.take() else {
            return;
        };
        if !success || !request.current(self) {
            return;
        }
        let Some(tab) = self.kb.tab_by_id(id) else {
            return;
        };
        if let Some(next) = tab.save_in_flight_seq {
            request.waiting = Waiting::Save(next);
        } else if tab.has_pending_changes() {
            self.show_toast("笔记仍在修改，保存后可以重新打开对照");
            return;
        } else {
            request.waiting = Waiting::Read {
                sha256: tab.content_sha256.clone(),
                ticket: self.kb.session.ticket(),
            };
        }
        self.kb_request_chapter(request);
    }

    pub(super) fn kb_chapter_loaded(&mut self, content: Option<KbPageContent>) {
        let Some(req) = self
            .kb
            .session
            .comparison
            .take()
            .filter(|r| r.current(self))
        else {
            return;
        };
        let Some(KbPageContent::Note(detail)) = content else {
            self.show_toast("无法读取对照笔记，请检查主机连接后重试");
            return;
        };
        let Some(src) = self.kb.focused_tab() else {
            return;
        };
        let Waiting::Read { ref sha256, .. } = req.waiting else {
            return;
        };
        if *sha256 != detail.content_sha256
            || src.content_sha256 != detail.content_sha256
            || src.conflict.is_some()
            || src.source_missing
            || src.pending_rename.is_some()
            || src.note_key != detail.summary.note_key
            || src.rel_path != detail.summary.rel_path
        {
            self.show_toast("笔记版本已变更，请重新选择章节");
            return;
        }
        let other = 1 - req.source;
        let existing = self.kb_chapter_peer(src, other);
        let target = |tab: &KbTabState| {
            let doc = &tab.editor.doc;
            let index = *doc.heading_indices().get(req.ordinal)?;
            let block = doc.block_by_index(index)?;
            (block.raw == req.heading).then_some(block.id)
        };
        let temporary = existing.is_none_or(|peer| peer.chapter_preview.is_some());
        let (id, bid) = if let Some(peer) = existing {
            if peer.has_pending_changes()
                || peer.source_missing
                || peer.note_key != src.note_key
                || peer.content_sha256 != detail.content_sha256
            {
                self.show_toast("另一侧有不同版本，已保留那里的修改");
                return;
            }
            let Some(bid) = target(peer) else { return };
            (peer.id.clone(), bid)
        } else {
            let id = format!("kbtab-{}", self.kb.next_tab_seq);
            let mut tab = KbTabState::from_detail(
                id.clone(),
                src.host_id.clone(),
                src.kb_id.clone(),
                *detail,
            );
            let Some(bid) = target(&tab) else {
                self.show_toast("原章节已变更，请重新定位");
                return;
            };
            tab.editor.view_mode = ViewMode::Reading;
            self.kb.next_tab_seq = self.kb.next_tab_seq.saturating_add(1);
            self.kb.tabs.push(tab);
            self.kb.panes[other].tab_ids.push(id.clone());
            (id, bid)
        };
        // Changing from a single or maximised pane remounts the source
        // viewport. Restore only a live body caret, never another input.
        if (self.kb.split_mode == super::KbSplitMode::Single || self.kb.split.zoomed)
            && let Some(tab) = self.kb.tab_by_id_mut(&req.owner)
        {
            let ed = &mut tab.editor;
            ed.resume_typing = ed.active_edit.focused && ed.visible_input().is_some();
        }
        self.kb_other_pane(req.source);
        if req.peer.as_ref() == Some(&id) {
            self.kb.remember_position(other);
        }
        self.kb.activate(other, &id);
        if let Some(tab) = self.kb.tab_by_id_mut(&id) {
            if temporary {
                tab.mark_chapter(req.ordinal, None);
            }
            tab.editor.pending_anchor = Some(bid);
        }
        self.kb_ensure_tab_embeds_loaded(&id);
    }
}
