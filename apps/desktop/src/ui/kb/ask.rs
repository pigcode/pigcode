//! Private, in-memory question panel. The normal conversation composer,
//! provider settings and previous transcript never enter the request.
mod view;
use super::state::KbTabKind;
use crate::host_bridge::{
    BridgeCommand, KbPassageTarget, KbReveal,
    kb_ask::{AskCommand as Command, AskReply as Reply},
};
use crate::state::{DesktopState, PrimaryNav};
use pigcode_protocol::{HostId, ProjectId, kb::*};
use rune::{TextEdit, Tx};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;
pub(crate) use view::{entry, mount};

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) enum Range {
    #[default]
    Library,
    Project,
    Folder(String),
    Note {
        title: String,
        key: String,
        hash: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Menu {
    Project,
    Range,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub open: bool,
    pub(crate) menu: Option<Menu>,
    minimized: bool,
    host: Option<HostId>,
    library: Option<KbId>,
    project: Option<ProjectId>,
    range: Range,
    question: TextEdit,
    source_pane: usize,
    model: Option<KbAskModel>,
    status_ticket: Option<Uuid>,
    status_due: Option<Instant>,
    confirm_install: bool,
    ticket: Option<Uuid>,
    busy: &'static str,
    preview: Option<KbAskPreview>,
    expires: Option<Instant>,
    answer: Option<KbAskResult>,
    excluded: HashSet<String>,
    expanded: HashSet<String>,
    review: Option<KbAskOpenResult>,
    error: Option<String>,
}

impl Panel {
    fn selected(&self) -> Vec<String> {
        self.preview
            .iter()
            .flat_map(|p| p.sources.iter())
            .filter(|e| !e.truncated && !self.excluded.contains(&e.source_id))
            .map(|e| e.source_id.clone())
            .collect()
    }
    fn has_access(&self, kb: &KbSummary) -> bool {
        self.host.as_ref() == Some(&kb.host_id)
            && (kb.global_enabled
                || kb
                    .mounted_projects
                    .iter()
                    .any(|m| self.project.as_ref() == Some(&m.project_id)))
    }
    fn active<'a>(&self, s: &'a DesktopState) -> Option<&'a KbSummary> {
        s.kb.kbs.iter().find(|k| {
            self.host.as_ref() == Some(&k.host_id) && self.library.as_ref() == Some(&k.id)
        })
    }
    fn scope(&self, s: &DesktopState) -> Result<KbAskScope, &'static str> {
        let kb = self.active(s).ok_or("原知识库当前不可用。")?;
        let mut scope = KbAskScope {
            host_id: kb.host_id.clone(),
            project_id: self.project.clone(),
            thread_id: None,
            kb_ids: vec![kb.id.clone()],
            folder_prefix: None,
            note_key: None,
            content_sha256: None,
        };
        if self.range == Range::Project {
            if self.project.is_none() {
                return Err("请先选择项目。");
            }
            scope.kb_ids =
                s.kb.kbs
                    .iter()
                    .filter(|k| self.has_access(k))
                    .map(|k| k.id.clone())
                    .collect();
            if scope.kb_ids.is_empty() {
                return Err("此项目还没有可用的知识库。");
            }
        } else if !self.has_access(kb) {
            return Err("此库对所选项目不可用。请选择已关联的项目，或在知识库设置中管理关联。");
        }
        match &self.range {
            Range::Folder(f) => scope.folder_prefix = Some(f.clone()),
            Range::Note { key, hash, .. } => {
                scope.note_key = Some(key.clone());
                scope.content_sha256 = Some(hash.clone());
            }
            _ => {}
        }
        Ok(scope)
    }
}

impl DesktopState {
    pub(crate) fn kb_open_ask(&mut self, question: String) {
        let Some(kb) = self.kb.active_kb().cloned() else {
            return;
        };
        self.kb_close_quick_switcher();
        self.kb_close_ask();
        let project = self
            .active_composer_project_id()
            .filter(|id| {
                self.projects
                    .iter()
                    .any(|p| p.id == *id && p.host_id == kb.host_id.0)
            })
            .map(ProjectId)
            .or_else(|| {
                (!kb.global_enabled && kb.mounted_projects.len() == 1)
                    .then(|| kb.mounted_projects[0].project_id.clone())
            });
        self.kb.ask = Panel {
            open: true,
            host: Some(kb.host_id),
            library: Some(kb.id),
            project,
            source_pane: self.kb.active_pane,
            ..Default::default()
        };
        self.kb.ask.question.replace_text(question);
        self.kb_ask_request(Command::Status);
    }

    fn kb_ask_request(&mut self, request: Command) {
        let ticket = Uuid::new_v4();
        let p = &mut self.kb.ask;
        let Some(host_id) = p.host.clone() else {
            return;
        };
        if matches!(request, Command::Status | Command::Install) {
            p.status_ticket = Some(ticket);
            p.status_due = None;
        } else {
            p.ticket = Some(ticket);
            p.busy = match &request {
                Command::Prepare(_) => "正在查找原文…",
                Command::Answer(_) => "本机正在阅读所选片段…",
                Command::Open(_) => "正在核对原文…",
                _ => "",
            };
        }
        p.menu = None;
        p.error = None;
        self.send_bridge(BridgeCommand::KbAsk {
            host_id,
            ticket,
            request: Box::new(request),
        });
    }

    pub(crate) fn kb_close_ask(&mut self) {
        self.kb_ask_reset();
        self.kb.ask = Panel::default();
    }

    fn kb_ask_release(&self, host_id: HostId, ask_id: String) {
        self.send_bridge(BridgeCommand::KbAsk {
            host_id,
            ticket: Uuid::new_v4(),
            request: Box::new(Command::Release(ask_id)),
        });
    }

    fn kb_ask_reset(&mut self) {
        let p = &mut self.kb.ask;
        p.ticket = None;
        p.expires = None;
        p.error = None;
        p.answer = None;
        p.review = None;
        p.menu = None;
        p.excluded.clear();
        p.expanded.clear();
        if let Some(old) = p.preview.take() {
            self.kb_ask_release(old.scope.host_id, old.ask_id);
        }
    }

    pub(super) fn kb_poll_ask(&mut self, tx: &mut Tx) {
        let p = &self.kb.ask;
        if !p.open && !p.minimized {
            return;
        }
        if self.nav != PrimaryNav::KnowledgeBase || !self.kb_feature_enabled() {
            self.kb_close_ask();
            return;
        }
        if let Some(due) = p.expires {
            if due <= Instant::now() {
                self.kb_ask_reset();
                self.kb.ask.error = Some("问答资料已过期，问题已保留，请重新查找。".into());
                return;
            }
            tx.wake_after(due.saturating_duration_since(Instant::now()));
        }
        if p.preview.as_ref().is_some_and(|q| {
            q.scope
                .kb_ids
                .iter()
                .any(|id| !self.kb.kbs.iter().any(|k| k.id == *id && p.has_access(k)))
        }) {
            self.kb_ask_reset();
            self.kb.ask.error = Some("项目可见范围已变化，请重新查找资料。".into());
        }
        if let Some(due) = self.kb.ask.status_due {
            if due <= Instant::now() {
                self.kb_ask_request(Command::Status);
            } else {
                tx.wake_after(due.saturating_duration_since(Instant::now()));
            }
        }
    }

    fn kb_ask_prepare(&mut self) {
        let p = &self.kb.ask;
        if p.question.preedit().is_some() {
            return;
        }
        let question = p.question.text.trim().to_owned();
        if question.is_empty() || question.chars().count() > 240 {
            self.kb.ask.error = Some("请输入 1 至 240 字的问题。".into());
            return;
        }
        let scope = match p.scope(self) {
            Ok(s) => s,
            Err(e) => {
                self.kb.ask.error = Some(e.into());
                return;
            }
        };
        self.kb_ask_reset();
        self.kb_ask_request(Command::Prepare(KbAskPrepareParams { scope, question }));
    }

    fn kb_ask_generate(&mut self) {
        let p = &self.kb.ask;
        let Some(preview) = p.preview.as_ref() else {
            return;
        };
        if p.question.preedit().is_some()
            || p.ticket.is_some()
            || p.question.text.trim() != preview.question
        {
            return;
        }
        let ids = p.selected();
        if ids.is_empty()
            || p.model
                .as_ref()
                .is_none_or(|m| m.state != KbAskModelState::Ready)
        {
            return;
        }
        let ask_id = preview.ask_id.clone();
        self.kb.ask.answer = None;
        self.kb.ask.review = None;
        self.kb_ask_request(Command::Answer(KbAskAnswerParams {
            ask_id,
            source_ids: ids,
        }));
    }

    fn kb_ask_open_source(&mut self, id: String) {
        let p = &self.kb.ask;
        if p.ticket.is_some() {
            return;
        }
        if let Some(preview) = p.preview.as_ref() {
            self.kb_ask_request(Command::Open(KbAskOpenParams {
                ask_id: preview.ask_id.clone(),
                source_id: id,
            }));
        }
    }

    pub(super) fn kb_ask_receive(
        &mut self,
        host: HostId,
        ticket: Uuid,
        result: Result<Box<Reply>, String>,
    ) {
        let expected = self.kb.ask.scope(self).ok();
        let p = &mut self.kb.ask;
        let model_request = p.status_ticket == Some(ticket);
        if p.host.as_ref() != Some(&host) || (!model_request && p.ticket != Some(ticket)) {
            if let Ok(reply) = result
                && let Reply::Preview(old) = *reply
            {
                self.kb_ask_release(host, old.ask_id);
            }
            return;
        }
        if model_request {
            p.status_ticket = None;
        } else {
            p.ticket = None;
        }
        let reply = match result {
            Ok(r) => *r,
            Err(err) => {
                p.error = Some(if model_request {
                    format!("当前主机无法准备问答。可继续搜索原文。{err}")
                } else {
                    err
                });
                return;
            }
        };
        match reply {
            Reply::Model(info) => {
                p.status_due = (info.state == KbAskModelState::Installing)
                    .then(|| Instant::now() + Duration::from_millis(1500));
                p.model = Some(info);
            }
            Reply::Preview(preview) => {
                if expected.as_ref() != Some(&preview.scope)
                    || preview.scope.host_id != host
                    || preview.question != p.question.text.trim()
                    || preview
                        .sources
                        .iter()
                        .any(|e| !preview.scope.kb_ids.contains(&e.hit.kb_id))
                {
                    p.error = Some("返回的资料与当前范围不一致，请重新查找。".into());
                    self.kb_ask_release(host, preview.ask_id);
                    return;
                }
                p.model = Some(preview.model.clone());
                p.preview = Some(*preview);
                p.expires = Some(Instant::now() + Duration::from_secs(15 * 60));
            }
            Reply::Answer(answer) => {
                if p.preview
                    .as_ref()
                    .is_some_and(|q| q.ask_id == answer.ask_id)
                    && (answer.status != KbAskStatus::Answered || !answer.claims.is_empty())
                    && answer.claims.iter().all(|c| {
                        p.preview.iter().flat_map(|q| &q.sources).any(|src| {
                            src.source_id == c.source_id
                                && !src.truncated
                                && !p.excluded.contains(&src.source_id)
                                && src.excerpt.contains(&c.text)
                        })
                    })
                {
                    p.answer = Some(answer);
                } else {
                    p.error = Some("回答与所选资料不一致，请重新查找。".into());
                }
            }
            Reply::Open(r) => self.kb_ask_show_source(*r),
        }
    }

    fn kb_ask_show_source(&mut self, mut r: KbAskOpenResult) {
        let p = &self.kb.ask;
        let Some(source) = p
            .preview
            .as_ref()
            .filter(|q| q.ask_id == r.ask_id)
            .and_then(|q| q.sources.iter().find(|s| s.source_id == r.source_id))
        else {
            return;
        };
        if r.state == KbAskSourceState::Unavailable {
            self.kb_ask_reset();
            self.kb.ask.error = Some("原文不可用或已撤销访问，请重新查找资料。".into());
            return;
        }
        if r.state != KbAskSourceState::Current {
            self.kb.ask.expanded.insert(r.source_id.clone());
            self.kb.ask.review = Some(r);
            return;
        }
        let Some(note) = r.note.take() else { return };
        let Some(host) = p.host.clone() else { return };
        let kb = source.hit.kb_id.clone();
        let Some(loc) = source.hit.passage.as_ref() else {
            return;
        };
        if source.hit.note.content_sha256.as_ref() != Some(&note.content_sha256)
            || note.summary.note_key != source.hit.note.note_key
            || note.summary.revision != source.hit.note.revision
            || note.summary.rel_path != source.hit.note.rel_path
            || !self.kb.kbs.iter().any(|k| k.id == kb && p.has_access(k))
        {
            self.kb.ask.error = Some("原文已更新或范围已变化，请重新提问。".into());
            return;
        }
        let reveal = KbReveal::Passage {
            note_key: note.summary.note_key.clone(),
            content_sha256: note.content_sha256.clone(),
            target: KbPassageTarget::Block {
                index: loc.block_index,
                sha256: loc.block_sha256.clone(),
            },
        };
        let pane = p.source_pane;
        self.kb.ask.open = false;
        self.kb.ask.minimized = true;
        self.kb.ask.review = None;
        if self.kb.active_kb_id.as_ref() != Some(&kb) {
            self.kb_switch_library(kb.clone());
        }
        let dest = self.kb_destination(pane, true);
        self.kb_mount_note_in_pane(host, kb, note, dest, true);
        self.kb_reveal(dest, reveal, false);
    }

    fn kb_ask_ranges(&self) -> Vec<(String, Range)> {
        let p = &self.kb.ask;
        let mut all = vec![("当前知识库".to_owned(), Range::Library)];
        if p.project.is_some() {
            all.push(("项目可见的全部知识库".into(), Range::Project));
        }
        if let Some(note) = self.kb.pane_active_tab(p.source_pane)
            && note.kind == KbTabKind::Note
            && Some(&note.kb_id) == p.library.as_ref()
            && Some(&note.host_id) == p.host.as_ref()
            && !note.has_pending_changes()
            && !note.content_sha256.is_empty()
        {
            all.push((
                format!("当前笔记 · {}", note.title),
                Range::Note {
                    title: note.title.clone(),
                    key: note.note_key.clone(),
                    hash: note.content_sha256.clone(),
                },
            ));
        }
        if let Some(cache) = p.library.as_ref().and_then(|id| self.kb.caches.get(id)) {
            let mut folders = std::collections::BTreeSet::new();
            // The summary index can still be paging in. Include collapsed
            // and nested directories directly from the library tree.
            let mut pending: Vec<_> = cache.tree.iter().collect();
            while let Some(node) = pending.pop() {
                if node.kind == KbTreeNodeKind::Folder {
                    folders.insert(node.rel_path.clone());
                    pending.extend(&node.children);
                }
            }
            if !cache.tree_loaded {
                for n in &cache.note_summaries {
                    for (offset, _) in n.rel_path.match_indices('/') {
                        folders.insert(n.rel_path[..offset].to_owned());
                    }
                }
            }
            all.extend(
                folders
                    .into_iter()
                    .map(|f| (format!("目录 · {f}"), Range::Folder(f))),
            );
        }
        all
    }
}

/// Standalone Rune screenshot fixtures. Live panels are populated only by the host.
pub(crate) fn scene(s: &mut DesktopState, conflict: bool) {
    let Some(kb) = s.kb.active_kb().cloned() else {
        return;
    };
    let Some(sample) =
        s.kb.caches
            .get(&kb.id)
            .and_then(|c| c.note_summaries.first())
            .cloned()
    else {
        return;
    };
    let question = if conflict {
        "离线草稿能保留多久？"
    } else {
        "两台设备都改了同一条便签，重连后怎么验收？"
    };
    let examples = if conflict {
        [
            ("离线同步手册", "离线草稿只保留七天。"),
            ("新版验收标准", "离线草稿可以保留三十天。"),
        ]
    } else {
        [
            (
                "发布检查清单",
                "如果其他设备也改了同一条便签，两份内容都应该能找回来。",
            ),
            (
                "验证离线恢复",
                "在另一台设备上改动同一条便签，然后让第一台设备联网。",
            ),
        ]
    };
    s.kb.kbs
        .iter_mut()
        .find(|k| k.id == kb.id)
        .unwrap()
        .global_enabled = true;
    s.kb_open_ask(question.into());
    let scope = s.kb.ask.scope(s).unwrap();
    let model = KbAskModel {
        name: "Qwen3 4B Instruct · Q4_K_M".into(),
        state: KbAskModelState::Ready,
        message: String::new(),
        total_bytes: 1,
        downloaded_bytes: 1,
    };
    let sources = examples
        .iter()
        .enumerate()
        .map(|(i, (title, body))| {
            let mut note = sample.clone();
            note.title = (*title).into();
            note.rel_path = format!("手册/{title}.md");
            note.revision = (i as u64) + 2;
            KbAskSource {
                source_id: format!("evidence-{i}"),
                kb_name: kb.name.clone(),
                excerpt: (*body).into(),
                truncated: false,
                review: None,
                version: Some(format!("v{}.0", i + 1)),
                hit: KbSearchHit {
                    kb_id: kb.id.clone(),
                    note,
                    score: 1.,
                    snippet: Some((*body).into()),
                    matched_fields: vec!["body".into()],
                    matched_terms: vec![],
                    matched_anchor: Some("^restore".into()),
                    passage: Some(KbSearchPassage {
                        block_index: 3,
                        block_sha256: String::new(),
                        headings: vec!["离线编辑".into()],
                        section_anchor: None,
                    }),
                },
            }
        })
        .collect::<Vec<_>>();
    let ask_id = "demo".to_string();
    let answer = KbAskResult {
        ask_id: ask_id.clone(),
        model_used: !conflict,
        status: if conflict {
            KbAskStatus::Conflict
        } else {
            KbAskStatus::Answered
        },
        notice: if conflict {
            "资料中的说法不一致，先核对适用版本和原文，暂不确定结论。"
        } else {
            "已核对引用原文。"
        }
        .into(),
        claims: sources
            .iter()
            .take(if conflict { 2 } else { 1 })
            .map(|e| KbAskClaim {
                source_id: e.source_id.clone(),
                text: e.excerpt.clone(),
            })
            .collect(),
    };
    let p = &mut s.kb.ask;
    p.status_ticket = None;
    p.model = Some(model.clone());
    p.answer = Some(answer);
    p.preview = Some(KbAskPreview {
        ask_id,
        scope,
        question: question.into(),
        model,
        sources,
        notice: "仅使用勾选的原文片段。关闭面板或 15 分钟后清除本次资料。".into(),
    });
}
