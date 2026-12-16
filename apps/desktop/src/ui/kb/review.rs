//! A library's host-private verification records. The editable fields always
//! belong to one selected project, note revision and observed change token.
pub(crate) mod scene;
mod view;
use crate::host_bridge::{
    BridgeCommand,
    kb_review::{ReviewCommand as Cmd, ReviewReply as Reply},
};
use crate::state::{DesktopState, PrimaryNav};
use pigcode_protocol::{HostId, ProjectId, kb::*};
use rune::TextEdit;
use uuid::Uuid;
pub(crate) use view::{entry, mount, title};

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Queue,
    Pick,
    Detail,
    Cases,
    Report,
}
#[derive(Clone)]
enum Confirm {
    Remove,
    Delete(KbReviewCase),
    Clear,
}
#[derive(Clone, Copy)]
enum Action {
    Read,
    Background,
    Refresh,
    Verify,
    Remove,
    Case,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub open: bool,
    minimized: bool,
    scope: Option<KbReviewScope>,
    mode: Mode,
    menu: bool,
    ticket: Option<(Uuid, Action)>,
    confirm: Option<Confirm>,
    notice: Option<String>,
    error: Option<String>,
    stale: bool,
    page: Option<KbReviewResult>,
    focus: Option<String>,
    query: TextEdit,
    hits: Option<KbSearchResult>,
    file: TextEdit,
    found: Option<KbReviewFilesResult>,
    version: TextEdit,
    evidence: TextEdit,
    paths: TextEdit,
    kind: Option<KbReviewCategory>,
    label: TextEdit,
    attach: bool,
    case_id: Option<String>,
    case_target: Option<KbManualTarget>,
    direct: bool,
}
impl Panel {
    // A live list refresh never disables an action on the currently displayed
    // record. The next explicit request supersedes its ticket.
    fn busy(&self) -> bool {
        self.ticket
            .is_some_and(|(_, action)| !matches!(action, Action::Background))
    }
    pub(super) fn prefill(&mut self, version: &str, evidence: &str) {
        self.version.replace_text(version.to_owned());
        self.evidence.replace_text(evidence.to_owned());
    }
    fn composing(&self) -> bool {
        [
            &self.query,
            &self.version,
            &self.evidence,
            &self.paths,
            &self.label,
            &self.file,
        ]
        .iter()
        .any(|e| e.preedit().is_some())
    }
    fn library<'a>(&self, s: &'a DesktopState) -> Option<&'a KbSummary> {
        let scope = self.scope.as_ref()?;
        s.kb.kbs
            .iter()
            .find(|k| k.host_id == scope.host_id && k.id == scope.kb_id)
    }
    fn allowed(&self, s: &DesktopState) -> bool {
        self.library(s).is_some_and(|k| {
            k.global_enabled
                || k.mounted_projects
                    .iter()
                    .any(|m| self.project() == Some(&m.project_id))
        })
    }
    fn project(&self) -> Option<&ProjectId> {
        self.scope.as_ref()?.project_id.as_ref()
    }
    fn link(&self) -> Option<&KbReviewLink> {
        self.page
            .as_ref()?
            .links
            .iter()
            .find(|r| Some(&r.note_key) == self.focus.as_ref())
    }
    fn target(&self) -> Option<&KbManualTarget> {
        self.page
            .as_ref()?
            .target
            .as_ref()
            .filter(|t| Some(&t.note_key) == self.focus.as_ref())
    }
    fn begin_report(&mut self, kind: KbReviewCategory, target: Option<KbManualTarget>) {
        self.mode = Mode::Report;
        self.case_id = Some(Uuid::new_v4().to_string());
        self.kind = Some(kind);
        self.attach = false;
        self.case_target = target;
        self.label = TextEdit::default();
        self.error = None;
        self.notice = None;
    }
}
fn projects(s: &DesktopState, kb: &KbSummary) -> Vec<(ProjectId, String)> {
    let mut items = s
        .projects
        .iter()
        .filter(|p| {
            p.host_id == kb.host_id.0
                && (kb.global_enabled || kb.mounted_projects.iter().any(|m| m.project_id.0 == p.id))
        })
        .map(|p| (ProjectId(p.id.clone()), p.name.clone()))
        .collect::<Vec<_>>();
    for id in kb.mounted_projects.iter().map(|m| &m.project_id).chain(
        kb.review_counts
            .iter()
            .filter_map(|c| c.project_id.as_ref()),
    ) {
        if !items.iter().any(|(pid, _)| pid == id) {
            items.push((id.clone(), id.0.clone()))
        }
    }
    items
}
impl DesktopState {
    pub(super) fn kb_open_review(&mut self) {
        if let Some(kb) = self.kb.active_kb() {
            self.kb_review_start(kb.id.clone(), None, None);
        }
    }
    pub(super) fn kb_review_start(
        &mut self,
        id: KbId,
        project: Option<ProjectId>,
        key: Option<String>,
    ) {
        let Some(kb) = self.kb.kb_by_id(&id) else {
            return;
        };
        let options = projects(self, kb);
        let pending = kb.review_counts.iter().find(|c| c.pending > 0);
        let cases = kb.review_counts.iter().find(|c| c.open_cases > 0);
        let show_cases = key.is_none() && project.is_none() && pending.is_none() && cases.is_some();
        let selected = if show_cases {
            cases.and_then(|c| c.project_id.clone())
        } else if key.is_some() && project.is_none() && options.len() > 1 {
            // Badges refer to the entire library. Do not silently choose a
            // project's verification just because another note is pending.
            None
        } else {
            project
                .or_else(|| pending.and_then(|c| c.project_id.clone()))
                .or_else(|| {
                    self.active_composer_project_id()
                        .filter(|id| options.iter().any(|(p, _)| p.0 == *id))
                        .map(ProjectId)
                })
                .or_else(|| (options.len() == 1).then(|| options[0].0.clone()))
        };
        let scope = KbReviewScope {
            host_id: kb.host_id.clone(),
            kb_id: id,
            project_id: selected,
        };
        let mode = if key.is_some() {
            Mode::Detail
        } else if show_cases {
            Mode::Cases
        } else {
            Mode::Queue
        };
        *self.kb.review = Panel {
            open: true,
            scope: Some(scope),
            mode,
            focus: key,
            direct: mode == Mode::Detail,
            ..Default::default()
        };
        self.review_load(false, None);
    }
    pub(super) fn kb_report_case(
        &mut self,
        scope: KbReviewScope,
        kind: KbReviewCategory,
        target: Option<KbManualTarget>,
    ) {
        *self.kb.review = Panel {
            open: true,
            scope: Some(scope),
            direct: true,
            ..Default::default()
        };
        self.kb.review.begin_report(kind, target);
    }
    pub(super) fn kb_report_miss(&mut self) {
        let Some(kb) = self.kb.active_kb() else {
            return;
        };
        let scope = KbReviewScope {
            host_id: kb.host_id.clone(),
            kb_id: kb.id.clone(),
            project_id: (!kb.global_enabled && kb.mounted_projects.len() == 1)
                .then(|| kb.mounted_projects[0].project_id.clone()),
        };
        self.kb_close_quick_switcher();
        self.kb_report_case(scope, KbReviewCategory::NoResult, None);
    }
    pub(crate) fn kb_review_back(&mut self) {
        let p = &mut self.kb.review;
        if p.menu {
            p.menu = false;
            return;
        }
        if p.confirm.take().is_some() {
            return;
        }
        if p.direct || matches!(p.mode, Mode::Queue | Mode::Cases) {
            *self.kb.review = Default::default();
        } else {
            let mode = if p.mode == Mode::Report {
                Mode::Cases
            } else {
                Mode::Queue
            };
            self.review_go(mode, None);
        }
    }
    pub(super) fn kb_refresh_review_queue(&mut self, host: &HostId, id: &KbId) {
        let p = &self.kb.review;
        if p.open
            && !p.busy()
            && p.confirm.is_none()
            && !p.menu
            && matches!(p.mode, Mode::Queue | Mode::Cases)
            && p.scope
                .as_ref()
                .is_some_and(|scope| &scope.host_id == host && &scope.kb_id == id)
        {
            self.review_page(Action::Background, None);
        }
    }
    pub(super) fn kb_poll_review(&mut self) {
        let p = &self.kb.review;
        if !p.open && !p.minimized {
            return;
        }
        if !self.kb_feature_enabled()
            || self.nav != PrimaryNav::KnowledgeBase && !self.kb.distill.open
        {
            *self.kb.review = Default::default();
        }
    }
    fn review_go(&mut self, mode: Mode, focus: Option<String>) {
        let p = &mut self.kb.review;
        if p.busy() || p.composing() {
            return;
        }
        let scope = p.scope.clone();
        **p = Panel {
            open: true,
            mode,
            focus,
            scope,
            ..Default::default()
        };
        match mode {
            Mode::Report => p.begin_report(KbReviewCategory::Incorrect, None),
            Mode::Pick => self.review_search(None),
            _ => self.review_load(false, None),
        }
    }
    fn review_project(&mut self, id: Option<ProjectId>) {
        let p = &mut self.kb.review;
        if let Some(s) = &mut p.scope {
            s.project_id = id;
        }
        p.menu = false;
        p.page = None;
        p.error = None;
        p.notice = None;
        if p.mode != Mode::Report {
            self.review_load(false, None)
        }
    }
    fn review_request(&mut self, cmd: Cmd, action: Action) {
        let Some(scope) = self.kb.review.scope.clone() else {
            return;
        };
        if !self.kb.review.allowed(self) {
            self.kb.review.error = Some("请检查当前主机、项目与知识库挂载。".into());
            return;
        }
        let p = &mut self.kb.review;
        if !p.open || p.busy() || p.composing() {
            return;
        }
        let ticket = Uuid::new_v4();
        if !matches!(action, Action::Background) {
            p.error = None;
            p.notice = None;
        }
        p.menu = false;
        p.confirm = None;
        p.ticket = Some((ticket, action));
        self.send_bridge(BridgeCommand::KbReview {
            host_id: scope.host_id,
            ticket,
            request: Box::new(cmd),
        });
    }
    fn review_load(&mut self, retain: bool, next: Option<u32>) {
        self.review_page(
            if retain {
                Action::Refresh
            } else {
                Action::Read
            },
            next,
        );
    }
    fn review_page(&mut self, action: Action, next: Option<u32>) {
        let p = &self.kb.review;
        let Some(scope) = p.scope.clone() else { return };
        if !p.allowed(self) || p.mode == Mode::Detail && scope.project_id.is_none() {
            return;
        }
        let more_cases = p.mode == Mode::Cases;
        self.review_request(
            Cmd::List(KbReviewListParams {
                scope,
                note_key: p.focus.clone(),
                offset: if more_cases { None } else { next },
                case_offset: if more_cases { next } else { None },
            }),
            action,
        );
    }
    fn review_search(&mut self, cursor: Option<String>) {
        let p = &self.kb.review;
        let Some(scope) = p.scope.clone() else { return };
        self.review_request(
            Cmd::Search(KbSearchParams {
                kb_id: None,
                kb_ids: vec![scope.kb_id],
                query: KbSearchQuery {
                    text: Some(p.query.text.trim().to_owned()),
                    limit: Some(18),
                    match_all: Some(false),
                    cursor,
                    mention_scope: Some(KbMentionScope {
                        host_id: scope.host_id,
                        project_id: scope.project_id,
                    }),
                    ..Default::default()
                },
            }),
            Action::Read,
        );
    }
    fn review_files(&mut self) {
        let p = &self.kb.review;
        let Some(scope) = p.scope.clone() else { return };
        self.review_request(
            Cmd::Files(KbReviewFilesParams {
                scope,
                query: p.file.text.trim().to_owned(),
            }),
            Action::Read,
        );
    }
    fn review_add_file(&mut self, name: &str) {
        let p = &mut self.kb.review;
        if !p.paths.text.lines().any(|line| line.trim() == name) {
            let mut paths = p.paths.text.trim().to_owned();
            if !paths.is_empty() {
                paths.push('\n')
            }
            paths.push_str(name);
            p.paths.replace_text(paths);
        }
        p.found = None;
        p.file = Default::default();
    }

    fn review_dirty(&self, scope: &KbReviewScope, key: &str, path: &str) -> bool {
        self.kb.tabs.iter().any(|tab| {
            tab.kb_id == scope.kb_id
                && tab.host_id == scope.host_id
                && (tab.rel_path == path || tab.note_key == key)
                && (tab.has_pending_changes() || tab.conflict.is_some())
        })
    }
    fn review_verify(&mut self) {
        let p = &self.kb.review;
        let (Some(scope), Some(target)) = (p.scope.clone(), p.target().cloned()) else {
            return;
        };
        if scope.project_id.is_none() || p.stale {
            return;
        }
        if self.review_dirty(&scope, &target.note_key, &target.rel_path) {
            self.kb.review.error = Some("请先保存笔记，处理冲突后再刷新。".into());
            return;
        }
        let paths = p
            .paths
            .text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if p.version.text.trim().is_empty() || paths.is_empty() {
            self.kb.review.error = Some("请填写验证版本，至少选择一个项目文件。".into());
            return;
        }
        self.review_request(
            Cmd::Verify(KbReviewVerifyParams {
                scope,
                target,
                expected_token: p.link().map(|l| l.token.clone()),
                version: p.version.text.trim().into(),
                evidence: p.evidence.text.trim().into(),
                paths,
                confirm: true,
            }),
            Action::Verify,
        );
    }
    fn review_case(&mut self, action: KbReviewCaseAction, item: Option<&KbReviewCase>) {
        let p = &self.kb.review;
        let Some(scope) = p.scope.clone() else { return };
        let create = action == KbReviewCaseAction::Create;
        let token = if action == KbReviewCaseAction::Clear {
            p.page.as_ref().map(|p| p.case_token.clone())
        } else {
            item.map(|i| i.token.clone())
        };
        self.review_request(
            Cmd::Case(KbReviewCaseParams {
                scope,
                action,
                confirm: true,
                id: if create {
                    p.case_id.clone()
                } else {
                    item.map(|i| i.id.clone())
                },
                token,
                kind: if create { p.kind } else { None },
                label: create.then(|| p.label.text.trim().to_owned()),
                target: if create && p.attach {
                    p.case_target.clone()
                } else {
                    None
                },
            }),
            Action::Case,
        );
    }
    fn review_confirm(&mut self) {
        let p = &self.kb.review;
        match p.confirm.clone() {
            Some(Confirm::Remove) => {
                let (Some(scope), Some(link)) = (p.scope.clone(), p.link()) else {
                    return;
                };
                self.review_request(
                    Cmd::Remove(KbReviewRemoveParams {
                        scope,
                        note_key: link.note_key.clone(),
                        token: link.token.clone(),
                        confirm: true,
                    }),
                    Action::Remove,
                )
            }
            Some(Confirm::Delete(c)) => self.review_case(KbReviewCaseAction::Delete, Some(&c)),
            Some(Confirm::Clear) => self.review_case(KbReviewCaseAction::Clear, None),
            None => {}
        }
    }
    fn review_original(&mut self, key: String) {
        if self.kb.distill.open && self.kb.review.mode == Mode::Cases {
            self.kb.review.error = Some("请先返回完成手册编辑，再从知识复核打开案例原文。".into());
            return;
        }
        let Some(scope) = self.kb.review.scope.clone() else {
            return;
        };
        self.review_request(
            Cmd::Open(KbReviewListParams {
                scope,
                note_key: Some(key),
                offset: None,
                case_offset: None,
            }),
            Action::Read,
        )
    }

    pub(super) fn kb_review_receive(
        &mut self,
        host: HostId,
        ticket: Uuid,
        result: Result<Box<Reply>, crate::host_bridge::kb_review::ReviewFailure>,
    ) {
        let p = &self.kb.review;
        let (Some(scope), Some((expected, action))) = (p.scope.clone(), p.ticket) else {
            return;
        };
        if !p.open || ticket != expected || host != scope.host_id {
            return;
        }
        let allowed = p.allowed(self);
        let p = &mut self.kb.review;
        p.ticket = None;
        if matches!(action, Action::Background) && (p.menu || p.confirm.is_some()) {
            return;
        }
        if !allowed {
            p.error = Some("项目挂载已变化，请重新选择范围。".into());
            p.page = None;
            return;
        }
        let reply = match result {
            Ok(r) => *r,
            Err(error) => {
                p.stale |= error.conflict && p.mode == Mode::Detail;
                p.error = Some(error.message);
                return;
            }
        };
        let changed = "主机、项目或原文不一致，请重新选择。";
        match reply {
            Reply::Page(page) => {
                let focus = matches!(action, Action::Read | Action::Refresh)
                    .then_some(&p.focus)
                    .and_then(Option::as_ref);
                if page.scope != scope
                    || page
                        .target
                        .as_ref()
                        .is_some_and(|t| t.kb_id != scope.kb_id || Some(&t.note_key) != focus)
                    || page.links.iter().any(|l| {
                        focus.is_some_and(|key| key != &l.note_key)
                            || l.target
                                .as_ref()
                                .is_some_and(|t| t.kb_id != scope.kb_id || t.note_key != l.note_key)
                    })
                {
                    p.error = Some(changed.into());
                    return;
                }
                p.page = Some(page);
                p.stale = false;
                match action {
                    Action::Background => {}
                    Action::Read => {
                        if p.mode == Mode::Detail
                            && let Some(l) = p.link().cloned()
                        {
                            p.version.replace_text(l.version);
                            p.evidence.replace_text(l.evidence);
                            p.paths.replace_text(l.paths.join("\n"));
                        }
                    }
                    Action::Refresh => {
                        p.notice =
                            Some("已刷新原文和提醒，保留你的输入。请核对最新变化后再确认。".into())
                    }
                    Action::Remove | Action::Case | Action::Verify => {
                        p.focus = None;
                        p.direct = false;
                        p.mode = if matches!(action, Action::Case) {
                            Mode::Cases
                        } else {
                            Mode::Queue
                        };
                        p.notice = Some(
                            match action {
                                Action::Case => "已更新当前主机的案例记录。",
                                Action::Remove => "已解除关联，原文保持不变。",
                                _ => "已记录验证结果，原文保持不变。",
                            }
                            .into(),
                        );
                        self.kb_refresh_all_hosts();
                    }
                }
            }
            Reply::Files(files) => {
                if files.scope != scope {
                    p.error = Some(changed.into());
                    return;
                }
                p.found = Some(files);
            }
            Reply::Notes(hits) => {
                if hits.hits.iter().any(|h| h.kb_id != scope.kb_id) {
                    p.error = Some(changed.into());
                    return;
                }
                p.hits = Some(hits);
            }
            Reply::Original(note) => {
                if self.review_dirty(&scope, &note.summary.note_key, &note.summary.rel_path) {
                    self.kb.review.error = Some("请先回编辑器处理未保存的原文。".into());
                    return;
                }
                let p = &mut self.kb.review;
                p.open = false;
                p.minimized = true;
                if self.kb.distill.open {
                    self.kb_close_distill_modal();
                }
                self.nav = PrimaryNav::KnowledgeBase;
                if self.kb.active_kb_id.as_ref() != Some(&scope.kb_id) {
                    self.kb_switch_library(scope.kb_id.clone());
                }
                let pane = self.kb_destination(self.kb.active_pane, true);
                self.kb_mount_note_in_pane(host, scope.kb_id, *note, pane, true);
            }
        }
    }
    fn review_return(&mut self) {
        let p = &mut self.kb.review;
        p.minimized = false;
        p.open = true;
        if let Some(t) = p.target()
            && self.kb.tabs.iter().any(|tab| {
                tab.kb_id == t.kb_id
                    && tab.note_key == t.note_key
                    && (tab.revision != t.revision
                        || tab.has_pending_changes()
                        || tab.conflict.is_some())
            })
        {
            p.error = Some("原文已变化，请先保存后再刷新。".into());
            p.stale = true;
        }
    }
}
