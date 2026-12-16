use super::*;
use pigcode_kb::{
    EngineError,
    manual::{ManualEdit, ManualPlan, ManualWrite},
};
use pigcode_protocol::domain::HostEvent;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(15 * 60);
const MEMORY: usize = 32 * 1024 * 1024;

struct Pending {
    key: KbManualKey,
    owner: String,
    at: Instant,
    meta: Provenance,
    plan: ManualPlan,
    // On rollback the current conversation can differ from the original.
    scope: KbNoteSource,
}

#[derive(Default)]
pub(in crate::kb::manager) struct Reviews(Arc<Mutex<VecDeque<Arc<Pending>>>>);

impl Reviews {
    fn keep(&self, p: Pending) {
        let mut q = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if q.iter().filter(|e| e.owner == p.owner).count() >= 6
            && let Some(i) = q.iter().position(|e| e.owner == p.owner)
        {
            q.remove(i);
        }
        while q.len() >= 48
            || q.iter().map(|e| e.plan.content().len()).sum::<usize>() + p.plan.content().len()
                > MEMORY
        {
            if q.pop_front().is_none() {
                break;
            }
        }
        let weak = Arc::downgrade(&self.0);
        let id = p.key.review_id.clone();
        q.push_back(Arc::new(p));
        drop(q);
        tokio::spawn(async move {
            tokio::time::sleep(TTL).await;
            if let Some(items) = weak.upgrade() {
                items
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|p| p.key.review_id != id);
            }
        });
    }

    fn get(&self, key: &KbManualKey, owner: &str) -> Result<Arc<Pending>, Error> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|e| e.owner == owner && e.key == *key && e.at.elapsed() < TTL)
            .cloned()
            .ok_or_else(|| {
                Error::NotFound("差异预览已关闭、已过期或属于其他设备，请重新核对。".into())
            })
    }
    fn remove(&self, key: &KbManualKey, owner: &str) -> bool {
        let mut q = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = q.len();
        q.retain(|e| e.key != *key || e.owner != owner);
        q.len() != old
    }
}

fn entry(p: &KbManualReviewParams) -> Result<String, Error> {
    if p.source.partial == Some(true) && !p.confirm_partial {
        return Err(Error::InvalidParams(
            "请先展开全部内容或确认只使用当前摘录。".into(),
        ));
    }
    let mut text = p.body.trim_matches(['\n', '\r']).to_owned();
    if text.trim().is_empty() {
        return Err(Error::InvalidParams("请先填写手册更新内容。".into()));
    }
    let mut details = vec![];
    for (label, field) in [
        ("适用版本", &p.version),
        ("依据", &p.evidence),
        ("复测步骤", &p.verification),
    ] {
        if let Some(value) = field.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            let value = value
                .replace("\r\n", "\n")
                .replace('\r', "\n")
                .replace('\n', "\n  ");
            details.push(format!("- {label}　{value}"));
        }
    }
    if !details.is_empty() {
        text.push_str("\n\n");
        text.push_str(&details.join("\n"));
    }
    if text.len() > 256 * 1024 {
        return Err(Error::PayloadTooLarge(
            "本次更新超过 256 KiB，请拆分后核对。".into(),
        ));
    }
    Ok(text)
}

fn from_engine(kb: &KbId, err: EngineError) -> Error {
    match err {
        EngineError::Conflict(_) | EngineError::NoteNotFound(_) => stale(),
        other => map_engine_error(kb, None, other),
    }
}

struct Prepared {
    target: KbManualTarget,
    plan: ManualPlan,
    diff: String,
    added: u32,
    removed: u32,
    meta: Provenance,
}

impl Prepared {
    fn new(
        id: &KbId,
        note: &NoteDetail,
        plan: ManualPlan,
        meta: Provenance,
    ) -> Result<Self, Error> {
        let (diff, added, removed) = plan.diff(note).map_err(|_| stale())?;
        if plan.content().len() > MEMORY / 2
            || diff.len() > pigcode_protocol::MOBILE_MAX_MESSAGE_BYTES / 4
        {
            return Err(Error::PayloadTooLarge(
                "手册或差异过长，请拆分成更小的章节再试。".into(),
            ));
        }
        Ok(Self {
            target: target(id, note),
            plan,
            diff,
            added: added as u32,
            removed: removed as u32,
            meta,
        })
    }
}

impl KnowledgeBaseManager {
    async fn stage_manual(
        &self,
        owner: &str,
        scope: KbNoteSource,
        prep: Prepared,
    ) -> Result<KbManualReview, Error> {
        let (thread, _) = self.checked_source(&prep.target.kb_id, &scope).await?;
        let key = KbManualKey {
            kb_id: prep.target.kb_id.clone(),
            host_id: self.host_id(),
            thread_id: thread,
            review_id: uuid::Uuid::new_v4().to_string(),
        };
        let review = KbManualReview {
            key: key.clone(),
            target: prep.target,
            action: prep.meta.action,
            headings: prep.meta.headings.clone(),
            line: prep.meta.line,
            unified_diff: prep.diff,
            added_lines: prep.added,
            removed_lines: prep.removed,
        };
        self.inner.manual.keep(Pending {
            key,
            owner: owner.to_owned(),
            at: Instant::now(),
            meta: prep.meta,
            plan: prep.plan,
            scope,
        });
        Ok(review)
    }

    pub(crate) async fn manual_review(
        &self,
        owner: &str,
        p: KbManualReviewParams,
    ) -> Result<KbManualReview, Error> {
        let kb = p.target.kb_id.clone();
        let (thread, _) = self.checked_source(&kb, &p.source).await?;
        let text = entry(&p)?;
        let scope = p.source.clone();
        let prep = self
            .on_manual(&kb, move |e| {
                let note = read(e, &p.target.note_key)?;
                let id = &p.target.kb_id;
                if target(id, &note) != p.target {
                    return Err(stale());
                }
                let (edit, headings, line) = match (p.action, p.section_id.as_deref()) {
                    (KbManualAction::End, None) => (
                        ManualEdit::End,
                        vec![],
                        (1 + note.content.matches('\n').count()) as u32,
                    ),
                    (KbManualAction::Append | KbManualAction::Replace, Some(key)) => {
                        let section = note
                            .manual_sections()
                            .into_iter()
                            .find(|s| s.id == key)
                            .ok_or_else(stale)?;
                        let action = if p.action == KbManualAction::Replace {
                            ManualEdit::Replace(key)
                        } else {
                            ManualEdit::Append(key)
                        };
                        (action, section.headings, section.line)
                    }
                    _ => {
                        return Err(Error::InvalidParams(
                            "请选择已有章节或明确选择文末追加。".into(),
                        ));
                    }
                };
                let plan = note
                    .review_section(edit, &text)
                    .map_err(|er| from_engine(id, er))?;
                Prepared::new(
                    id,
                    &note,
                    plan,
                    Provenance {
                        source: p.source,
                        thread,
                        action: p.action,
                        headings,
                        line,
                    },
                )
            })
            .await?;
        self.stage_manual(owner, scope, prep).await
    }
}

impl KnowledgeBaseManager {
    pub(crate) async fn manual_commit(
        &self,
        owner: &str,
        actor: &str,
        p: KbManualCommitParams,
    ) -> Result<KbManualCommitResult, Error> {
        if !p.confirm {
            return Err(Error::InvalidParams("请核对差异并明确确认写入。".into()));
        }
        let key = p.key;
        let project = self
            .manual_scope(&key.host_id, &key.thread_id, &key.kb_id)
            .await?;
        let mgr = self.clone();
        let who = owner.to_owned();
        let editor = actor.to_owned();
        let handle = tokio::runtime::Handle::current();
        let request = key.clone();
        let result = self
            .on_manual(&key.kb_id, move |engine| {
                let key = &request;
                let kb = &key.kb_id;
                // Serialise replay detection with the write. The caller may be
                // retrying after losing the response or restarting the host.
                if let Some(prior) = engine
                    .manual_receipt(&key.review_id, &who, &project.0)
                    .map_err(|er| from_engine(kb, er))?
                {
                    let meta: Provenance =
                        serde_json::from_str(&prior.receipt.metadata).map_err(|_| bad_source())?;
                    if meta.thread != key.thread_id
                        || meta.source.host_id.as_ref() != Some(&key.host_id)
                    {
                        return Err(bad_source());
                    }
                    return Ok(KbManualCommitResult {
                        receipt: receipt(kb, prior)?,
                        replayed: true,
                    });
                }
                let pending = mgr.inner.manual.get(key, &who)?;
                let metadata = serde_json::to_string(&pending.meta).map_err(|_| bad_source())?;
                // The engine may have been busy. Check the storage actor *after*
                // acquiring the lock. This reads only thread, run and mount records.
                let (thread, current) = handle.block_on(mgr.checked_source(kb, &pending.scope))?;
                if thread != key.thread_id || current != project {
                    return Err(bad_source());
                }
                let write = ManualWrite {
                    id: &key.review_id,
                    owner: &who,
                    project: &project.0,
                    actor: &editor,
                    metadata: &metadata,
                };
                let saved = engine
                    .apply_manual(&pending.plan, write)
                    .map_err(|er| from_engine(kb, er))?;
                let replayed = saved.replayed;
                let r = receipt(kb, saved)?;
                if !replayed {
                    let note = &r.target;
                    mgr.suppress_write_sha(kb, &note.rel_path, &note.content_sha256);
                    mgr.emit_event(HostEvent::KbNoteChanged {
                        kb_id: kb.clone(),
                        note_key: note.note_key.clone(),
                        rel_path: note.rel_path.clone(),
                        previous_rel_path: None,
                        revision: note.revision,
                        kind: if r.action == KbManualAction::Revert {
                            KbNoteChangeKind::Restored
                        } else {
                            KbNoteChangeKind::Updated
                        },
                        actor: editor,
                        batch_group_id: None,
                    });
                }
                Ok(KbManualCommitResult {
                    receipt: r,
                    replayed,
                })
            })
            .await?;
        self.inner.manual.remove(&key, owner);
        Ok(result)
    }
}

impl KnowledgeBaseManager {
    pub(crate) async fn manual_release(
        &self,
        owner: &str,
        key: KbManualKey,
    ) -> Result<KbManualReleaseResult, Error> {
        Ok(KbManualReleaseResult {
            released: self.inner.manual.remove(&key, owner),
        })
    }
}

impl KnowledgeBaseManager {
    pub(crate) async fn manual_revert(
        &self,
        owner: &str,
        p: KbManualRevertParams,
    ) -> Result<KbManualReview, Error> {
        let (thread, project) = self.checked_source(&p.kb_id, &p.source).await?;
        let who = owner.to_owned();
        let id = p.kb_id.clone();
        let prep = self
            .on_manual(&p.kb_id, move |engine| {
                let (plan, r) = engine
                    .review_manual_undo(&p.review_id, &who, &project.0)
                    .map_err(|err| from_engine(&id, err))?;
                let prior: Provenance =
                    serde_json::from_str(&r.metadata).map_err(|_| bad_source())?;
                let note = read(engine, &r.note_key)?;
                Prepared::new(
                    &id,
                    &note,
                    plan,
                    Provenance {
                        thread,
                        source: prior.source,
                        action: KbManualAction::Revert,
                        headings: prior.headings,
                        line: prior.line,
                    },
                )
            })
            .await?;
        self.stage_manual(owner, p.source, prep).await
    }
}
