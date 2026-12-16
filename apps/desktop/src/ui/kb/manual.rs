//! A separate user-owned editing flow inside the existing distillation dialog.
//! No mutable Markdown is sent as part of a confirmation.
pub(crate) mod scene;
mod view;
use super::state::KbDistillModalState;
use crate::host_bridge::{
    BridgeCommand,
    kb_manual::{ManualCommand as Cmd, ManualFailure, ManualReply as Reply},
};
use crate::state::{DesktopState, PrimaryNav};
use pigcode_protocol::{HostId, kb::*, rpc::ErrorCode};
use rune::TextEdit;
use uuid::Uuid;
pub(super) use view::mount;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Notes,
    Sections,
    Edit,
    Diff,
    Saved,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct Panel {
    pub(super) open: bool,
    step: Step,
    query: TextEdit,
    filter: TextEdit,
    body: TextEdit,
    version: TextEdit,
    evidence: TextEdit,
    steps: TextEdit,
    initial: Option<String>,
    page: Option<KbManualTargetsResult>,
    outline: Option<KbManualOutline>,
    section: Option<KbManualSection>,
    replace: bool,
    confirmed: bool,
    suggestion: Option<String>,
    review: Option<KbManualReview>,
    saved: Option<KbManualReceipt>,
    recent: bool,
    ticket: Option<Uuid>,
    busy: &'static str,
    saving: bool,
    uncertain: bool,
    expected_note: Option<String>,
    expected_undo: Option<KbManualTarget>,
    // A postedited draft or a late IME commit invalidates a pending preview.
    requested: Option<Box<KbManualReviewParams>>,
    refiner_input: Option<String>,
    discard: bool,
    error: Option<String>,
}

impl Panel {
    fn action(&self) -> KbManualAction {
        if self.section.is_none() {
            KbManualAction::End
        } else if self.replace {
            KbManualAction::Replace
        } else {
            KbManualAction::Append
        }
    }
    fn composing(&self) -> bool {
        [
            &self.body,
            &self.query,
            &self.filter,
            &self.version,
            &self.evidence,
            &self.steps,
        ]
        .iter()
        .any(|edit| edit.preedit().is_some())
    }
    fn modified(&self) -> bool {
        self.initial.as_ref().is_some_and(|s| s != &self.body.text)
            || [&self.version, &self.evidence, &self.steps]
                .iter()
                .any(|t| !t.text.is_empty())
    }
    fn partial(&self, source: &KbNoteSource) -> bool {
        source.partial == Some(true)
            || self
                .page
                .as_ref()
                .is_some_and(|p| p.excerpts.iter().any(|e| e.truncated))
    }
    fn request(&self, source: &KbNoteSource) -> Option<KbManualReviewParams> {
        let field =
            |edit: &TextEdit| (!edit.text.trim().is_empty()).then(|| edit.text.trim().to_owned());
        Some(KbManualReviewParams {
            target: self.outline.as_ref()?.target.clone(),
            source: source.clone(),
            section_id: self.section.as_ref().map(|s| s.id.clone()),
            action: self.action(),
            body: self.body.text.clone(),
            version: field(&self.version),
            evidence: field(&self.evidence),
            verification: field(&self.steps),
            confirm_partial: self.confirmed,
        })
    }
}

impl DesktopState {
    fn manual_allowed(&self) -> bool {
        let d = &self.kb.distill;
        let Some(draft) = &d.draft else {
            return false;
        };
        d.host_id == draft.source.host_id
            && d.thread_id == draft.source.thread_id
            && d.kb_id.as_ref() == Some(&draft.kb_id)
            && self.kb.kbs.iter().any(|k| {
                k.id == draft.kb_id
                    && Some(&k.host_id) == d.host_id.as_ref()
                    && (k.global_enabled
                        || k.mounted_projects
                            .iter()
                            .any(|m| Some(&m.project_id) == draft.source.project_id.as_ref()))
            })
    }
    fn manual_dirty(&self, target: &KbManualTarget) -> bool {
        self.kb.tabs.iter().any(|tab| {
            tab.kb_id == target.kb_id
                && Some(&tab.host_id) == self.kb.distill.host_id.as_ref()
                && (tab.rel_path == target.rel_path || tab.note_key == target.note_key)
                && (tab.has_pending_changes() || tab.conflict.is_some())
        })
    }
    fn manual_send(&mut self, cmd: Cmd) {
        let Some(host_id) = self.kb.distill.host_id.clone() else {
            return;
        };
        if !self.manual_allowed() {
            self.kb.distill.manual.error = Some("请检查这台主机的项目挂载。".into());
            return;
        }
        let m = &mut self.kb.distill.manual;
        if !m.open || m.ticket.is_some() || m.composing() {
            return;
        }
        let ticket = Uuid::new_v4();
        m.ticket = Some(ticket);
        m.error = None;
        m.saving = matches!(cmd, Cmd::Commit(_));
        m.busy = match &cmd {
            Cmd::Targets(_) => "查找手册…",
            Cmd::Outline(_) => "核对原文…",
            Cmd::Refine(_) => "本机正在提炼…",
            Cmd::Review(_) => "生成差异…",
            Cmd::Revert(_) => "读取更新前的版本…",
            Cmd::Commit(_) => "正在核对并保存…",
            Cmd::Open(_) => "打开手册…",
            Cmd::Release(_) => "",
        };
        self.send_bridge(BridgeCommand::KbManual {
            host_id,
            ticket,
            request: Box::new(cmd),
        });
    }

    pub(super) fn kb_open_manual(&mut self) {
        let d = &self.kb.distill;
        if !d.open || d.manual.open || d.loading || d.committing || d.has_preedit() {
            return;
        }
        if !self.manual_allowed() {
            self.kb.distill.error = Some("请选择此会话所属项目可用的知识库。".into());
            return;
        }
        let d = &mut self.kb.distill;
        d.picker = None;
        let mut m = Panel {
            open: true,
            ..Default::default()
        };
        if d.draft.as_ref().is_some_and(|p| p.body != d.body_edit.text) {
            m.body.replace_text(d.body_edit.text.clone());
            m.initial = Some(m.body.text.clone());
        }
        *d.manual = m;
        self.manual_search(None);
    }

    fn manual_search(&mut self, cursor: Option<String>) {
        let d = &self.kb.distill;
        let Some(draft) = &d.draft else {
            return;
        };
        let query = d.manual.query.text.trim().to_owned();
        self.manual_send(Cmd::Targets(KbManualTargetsParams {
            kb_id: draft.kb_id.clone(),
            source: draft.source.clone(),
            query: Some(query),
            cursor,
        }));
    }

    fn manual_outline(&mut self, key: String) {
        let d = &mut self.kb.distill;
        let Some(draft) = &d.draft else {
            return;
        };
        if d.manual.ticket.is_some() {
            return;
        }
        d.manual.expected_note = Some(key.clone());
        let params = KbManualOutlineParams {
            kb_id: draft.kb_id.clone(),
            source: draft.source.clone(),
            note_key: key,
        };
        self.manual_send(Cmd::Outline(params));
    }
    fn manual_select(&mut self, index: Option<usize>) {
        let m = &mut self.kb.distill.manual;
        if m.ticket.is_some() || m.composing() {
            return;
        }
        m.section = match index {
            Some(i) => {
                let Some(s) = m.outline.as_ref().and_then(|o| o.sections.get(i)) else {
                    return;
                };
                Some(s.clone())
            }
            None => None,
        };
        m.replace = false;
        m.error = None;
        m.step = Step::Edit;
    }
    fn manual_refine(&mut self) {
        let d = &mut self.kb.distill;
        let Some(draft) = &d.draft else {
            return;
        };
        if d.manual.ticket.is_some() || d.manual.composing() {
            return;
        }
        let body = d.manual.body.text.clone();
        d.manual.refiner_input = Some(body.clone());
        let params = KbManualRefineParams {
            kb_id: draft.kb_id.clone(),
            source: draft.source.clone(),
            body,
        };
        self.manual_send(Cmd::Refine(params));
    }
    fn manual_preview(&mut self) {
        let d = &self.kb.distill;
        let Some(draft) = &d.draft else {
            return;
        };
        let m = &d.manual;
        if m.ticket.is_some() || m.composing() || m.step != Step::Edit {
            return;
        }
        if m.partial(&draft.source) && !m.confirmed {
            self.kb.distill.manual.error = Some("请先核对省略的摘录。".into());
            return;
        }
        let Some(request) = m.request(&draft.source) else {
            return;
        };
        if self.manual_dirty(&request.target) {
            self.kb.distill.manual.error = Some("手册有未保存的编辑，请先处理草稿。".into());
            return;
        }
        let m = &mut self.kb.distill.manual;
        m.requested = Some(Box::new(request.clone()));
        m.expected_undo = None;
        self.manual_send(Cmd::Review(Box::new(request)));
    }
    fn manual_revert(&mut self) {
        let d = &self.kb.distill;
        let Some(draft) = &d.draft else {
            return;
        };
        let Some(item) = &d.manual.saved else {
            return;
        };
        if d.manual.ticket.is_some() || !item.current || self.manual_dirty(&item.target) {
            self.kb.distill.manual.error = Some("手册已有修改，请在历史中核对。".into());
            return;
        }
        let p = KbManualRevertParams {
            kb_id: draft.kb_id.clone(),
            source: draft.source.clone(),
            review_id: item.review_id.clone(),
        };
        self.kb.distill.manual.expected_undo = Some(item.target.clone());
        self.manual_send(Cmd::Revert(p));
    }
    fn manual_commit(&mut self) {
        let m = &self.kb.distill.manual;
        if m.ticket.is_some() || m.composing() || m.step != Step::Diff {
            return;
        }
        let Some(review) = &m.review else {
            return;
        };
        if self.manual_dirty(&review.target) {
            self.kb.distill.manual.error = Some("手册有未保存的修改，请先处理草稿。".into());
            return;
        }
        self.manual_send(Cmd::Commit(KbManualCommitParams {
            key: review.key.clone(),
            confirm: true,
        }));
    }

    fn manual_release(&self, key: KbManualKey) {
        self.send_bridge(BridgeCommand::KbManual {
            host_id: key.host_id.clone(),
            ticket: Uuid::new_v4(),
            request: Box::new(Cmd::Release(key)),
        });
    }
    fn manual_open(&mut self) {
        let Some(item) = &self.kb.distill.manual.saved else {
            return;
        };
        if self.manual_dirty(&item.target) {
            self.kb.distill.manual.error = Some("手册有未保存的修改，请先处理草稿。".into());
            return;
        }
        self.manual_send(Cmd::Open(KbNoteReadParams {
            kb_id: item.target.kb_id.clone(),
            note_key: Some(item.target.note_key.clone()),
            rel_path: None,
            anchor: None,
        }));
    }

    pub(super) fn kb_manual_back(&mut self) {
        let m = &mut self.kb.distill.manual;
        if m.saving || m.composing() {
            return;
        }
        if m.discard {
            m.discard = false;
            return;
        }
        if (m.step == Step::Notes && m.modified()) || m.uncertain {
            m.discard = true;
            return;
        }
        m.ticket = None;
        m.error = None;
        m.suggestion = None;
        m.refiner_input = None;
        match m.step {
            Step::Diff => {
                let Some(r) = m.review.take() else {
                    return;
                };
                m.step = if r.action == KbManualAction::Revert {
                    Step::Saved
                } else {
                    Step::Edit
                };
                self.manual_release(r.key);
            }
            Step::Edit => m.step = Step::Sections,
            Step::Sections => m.step = Step::Notes,
            Step::Notes => **m = Panel::default(),
            Step::Saved if m.recent => {
                m.step = Step::Notes;
                m.saved = None;
                m.recent = false;
            }
            Step::Saved => self.kb.distill = KbDistillModalState::default(),
        }
    }
}

impl DesktopState {
    pub(super) fn kb_manual_receive(
        &mut self,
        host: HostId,
        ticket: Uuid,
        result: Result<Reply, ManualFailure>,
    ) {
        let d = &self.kb.distill;
        if !d.open
            || !d.manual.open
            || d.host_id.as_ref() != Some(&host)
            || d.manual.ticket != Some(ticket)
        {
            if let Ok(Reply::Review(r)) = result {
                self.manual_release(r.key)
            }
            return;
        }
        let allowed = self.manual_allowed();
        let d = &mut self.kb.distill;
        let Some(draft) = &d.draft else { return };
        let id = draft.kb_id.clone();
        let m = &mut d.manual;
        m.ticket = None;
        let writing = std::mem::take(&mut m.saving);
        if !allowed {
            if let Ok(Reply::Review(r)) = result {
                self.manual_release(r.key)
            }
            return;
        }
        let reply = match result {
            Ok(r) => r,
            Err(ManualFailure { code, message }) => {
                m.uncertain = writing && matches!(code, None | Some(ErrorCode::InternalError));
                m.error = Some(if m.uncertain {
                    "未收到保存结果。重试同一提交只会写入一次。".to_owned()
                } else if code == Some(ErrorCode::MethodNotFound) {
                    "请升级主机以更新手册。返回后仍可新建笔记。".into()
                } else if code == Some(ErrorCode::Conflict)
                    && m.outline.is_some()
                    && m.expected_undo.is_none()
                {
                    m.step = Step::Edit;
                    "原手册已经变化，草稿已保留。请重新选择章节并核对差异。".into()
                } else {
                    message
                });
                if m.step == Step::Edit
                    && let Some(old) = m.review.take()
                {
                    self.manual_release(old.key)
                }
                return;
            }
        };
        match reply {
            Reply::Targets(page) => {
                if page.kb_id != id
                    || page.page.hits.iter().any(|h| h.kb_id != id)
                    || page.recent.iter().any(|r| r.target.kb_id != id)
                {
                    m.error = Some("返回资料与所选知识库不符。".into());
                    return;
                }
                if m.initial.is_none() {
                    if let Some(item) = page.excerpts.first() {
                        m.body.replace_text(item.text.clone());
                    }
                    m.initial = Some(m.body.text.clone());
                }
                m.page = Some(*page);
            }
            Reply::Outline(outline) => {
                if outline.target.kb_id != id
                    || Some(&outline.target.note_key) != m.expected_note.as_ref()
                {
                    m.error = Some("手册已移动或替换，请重新查找。".into());
                    return;
                }
                m.filter.replace_text(String::new());
                m.outline = Some(*outline);
                m.section = None;
                m.step = Step::Sections;
            }
            Reply::Refined(r) => {
                if m.refiner_input.take().as_ref() != Some(&m.body.text)
                    || m.composing()
                    || r.excerpt.trim().is_empty()
                    || !m.body.text.contains(&r.excerpt)
                {
                    m.error = Some("无法核对结论，已保留手工编辑。".into());
                    return;
                }
                m.suggestion = Some(r.excerpt);
            }
            Reply::Review(r) => {
                let expected = if let Some(t) = &m.expected_undo {
                    &r.target == t && r.action == KbManualAction::Revert
                } else {
                    m.requested.as_deref().is_some_and(|req| {
                        req.target == r.target
                            && req.action == r.action
                            && m.request(&draft.source).as_ref() == Some(req)
                    }) && m
                        .section
                        .as_ref()
                        .is_none_or(|s| s.line == r.line && s.headings == r.headings)
                };
                if !expected
                    || m.composing()
                    || r.key.kb_id != id
                    || r.key.host_id != host
                    || Some(&r.key.thread_id) != d.thread_id.as_ref()
                    || r.unified_diff.trim().is_empty()
                {
                    m.error = Some("差异与当前草稿或目标不符，请重新预览。".into());
                    self.manual_release(r.key);
                    return;
                }
                m.review = Some(*r);
                m.step = Step::Diff;
                m.uncertain = false;
            }
            Reply::Saved(done) => {
                let receipt = done.receipt;
                if !writing
                    || !m.review.as_ref().is_some_and(|r| {
                        r.key.review_id == receipt.review_id
                            && receipt.target.kb_id == id
                            && r.target.note_key == receipt.target.note_key
                            && r.target.rel_path == receipt.target.rel_path
                            && receipt.target.revision == r.target.revision.saturating_add(1)
                            && r.action == receipt.action
                    })
                {
                    m.uncertain = true;
                    m.error = Some("回执与差异不符，请重试同一提交。".into());
                    return;
                }
                m.step = Step::Saved;
                m.saved = Some(receipt);
                m.review = None;
                m.uncertain = false;
                m.recent = false;
                self.kb_refresh_kb_contents(&id);
            }
            Reply::Open(r) => {
                let Some(saved) = m.saved.as_ref() else {
                    return;
                };
                let t = saved.target.clone();
                let note = r.note;
                if t.note_key != note.summary.note_key
                    || t.rel_path != note.summary.rel_path
                    || t.revision != note.summary.revision
                    || t.content_sha256 != note.content_sha256
                    || self.manual_dirty(&t)
                {
                    self.kb.distill.manual.error =
                        Some("手册已有后续修改，请从历史中核对。".into());
                    return;
                }
                self.kb.distill = KbDistillModalState::default();
                self.nav = PrimaryNav::KnowledgeBase;
                self.kb_switch_library(id.clone());
                self.kb_mount_note_in_pane(host, id, note, self.kb.active_pane, true);
            }
        }
    }
}
