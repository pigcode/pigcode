//! Thread -> one existing Markdown manual. A user selects the library,
//! concrete heading occurrence and a diff. Agent tools never get this API.
use super::{
    KbManagerError as Error, KnowledgeBaseManager, build_distill_preview, map_engine_error,
};
use crate::kb::path::resolve_confined_existing_path;
use pigcode_kb::{KbEngine, NoteDetail, manual::ManualSaved};
use pigcode_protocol::{HostId, ProjectId, ThreadId, kb::*};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
mod review;
pub(super) use review::Reviews;

#[derive(Clone, Serialize, Deserialize)]
struct Provenance {
    source: KbNoteSource,
    action: KbManualAction,
    headings: Vec<String>,
    line: u32,
    thread: ThreadId,
}

fn stale() -> Error {
    Error::Conflict {
        message: "原手册或章节已变化，请保留草稿，重新选择章节并核对差异。".into(),
        detail: None,
    }
}

fn bad_source() -> Error {
    Error::InvalidParams("来源或会话已变化，请保留草稿并回到原会话重新选择。".into())
}

pub(super) fn target(id: &KbId, note: &NoteDetail) -> KbManualTarget {
    KbManualTarget {
        kb_id: id.clone(),
        note_key: note.note_key.clone(),
        rel_path: note.rel_path.clone(),
        revision: note.revision as u64,
        content_sha256: note.content_sha256.clone(),
    }
}

pub(super) fn read(engine: &mut KbEngine, key: &str) -> Result<NoteDetail, Error> {
    let indexed = engine
        .index()
        .get_note_summary_by_key(key)
        .map_err(|_| stale())?
        .ok_or_else(stale)?;
    resolve_confined_existing_path(engine.kb_root(), &indexed.rel_path).map_err(|_| stale())?;
    let note = engine.read_note(&indexed.rel_path).map_err(|_| stale())?;
    if note.note_key != key || note.rel_path != indexed.rel_path {
        return Err(stale());
    }
    Ok(note)
}

fn receipt(id: &KbId, saved: ManualSaved) -> Result<KbManualReceipt, Error> {
    let r = saved.receipt;
    let meta: Provenance = serde_json::from_str(&r.metadata)
        .map_err(|_| Error::Internal("手册回执格式错误。".into()))?;
    Ok(KbManualReceipt {
        review_id: r.id,
        target: KbManualTarget {
            kb_id: id.clone(),
            note_key: r.note_key,
            rel_path: r.rel_path,
            revision: r.revision as u64,
            content_sha256: r.after,
        },
        snapshot_id: KbSnapshotId(r.snapshot_id),
        action: meta.action,
        headings: meta.headings,
        line: meta.line,
        source: meta.source,
        created_at: r.created_at,
        current: saved.current,
    })
}

impl KnowledgeBaseManager {
    async fn manual_scope(
        &self,
        host: &HostId,
        thread: &ThreadId,
        kb: &KbId,
    ) -> Result<ProjectId, Error> {
        if *host != self.host_id() {
            return Err(bad_source());
        }
        let project = self
            .storage()
            .get_thread(thread.clone())
            .await?
            .filter(|t| t.archived_at.is_none())
            .ok_or_else(bad_source)?
            .project_id;
        if self
            .storage()
            .get_project(project.clone())
            .await?
            .is_none_or(|p| p.archived_at.is_some())
        {
            return Err(bad_source());
        }
        self.require_kb_visible_for_thread(Some(thread), kb)
            .await
            .map_err(|_| Error::Forbidden("此手册对当前会话不可用，请检查项目挂载。".into()))?;
        Ok(project)
    }

    async fn checked_source(
        &self,
        kb: &KbId,
        source: &KbNoteSource,
    ) -> Result<(ThreadId, ProjectId), Error> {
        let thread = source.thread_id.as_ref().ok_or_else(bad_source)?;
        let project = self
            .manual_scope(source.host_id.as_ref().ok_or_else(bad_source)?, thread, kb)
            .await?;
        if source.project_id.as_ref() != Some(&project) || source.partial.is_none() {
            return Err(bad_source());
        }
        // Re-derive the excerpt scope from stored messages. Untrusted sequence
        // numbers, a foreign run, or a newer correction invalidate the preview.
        let params = KbDistillPreviewParams {
            kb_id: kb.clone(),
            thread_id: thread.clone(),
            run_id: source.run_id.clone(),
            note_type: None,
            template_slug: None,
            title: None,
            instructions: None,
            selected_seq: source.selected_seq,
            plain: true,
            full_text: source.partial == Some(false),
        };
        let expected = build_distill_preview(
            self.storage(),
            self.host_id(),
            &params,
            None,
            Default::default(),
            vec![],
        )
        .await?;
        if &expected.source != source {
            return Err(bad_source());
        }
        Ok((thread.clone(), project))
    }

    pub(super) async fn with_book<T: Send + 'static>(
        &self,
        id: &KbId,
        operation: impl FnOnce(&mut KbEngine) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let (_, managed) = self.resolve_managed(id).await?;
        let engine = Arc::clone(&managed.engine);
        tokio::task::spawn_blocking(move || {
            let mut e = engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            operation(&mut e)
        })
        .await
        .map_err(|_| Error::Internal("手册操作没有完成，请重新检查当前版本。".into()))?
    }

    pub(crate) async fn manual_targets(
        &self,
        owner: &str,
        p: KbManualTargetsParams,
    ) -> Result<KbManualTargetsResult, Error> {
        let (thread, project) = self.checked_source(&p.kb_id, &p.source).await?;
        if p.query.as_ref().is_some_and(|q| q.chars().count() > 512) {
            return Err(Error::InvalidParams("请缩短手册搜索词。".into()));
        }
        let page = self
            .search_in_kbs(
                std::slice::from_ref(&p.kb_id),
                &KbSearchQuery {
                    text: p.query,
                    limit: Some(20),
                    cursor: p.cursor,
                    match_all: Some(false),
                    mention_scope: Some(KbMentionScope {
                        host_id: self.host_id(),
                        project_id: Some(project.clone()),
                    }),
                    ..Default::default()
                },
            )
            .await?;
        let mut excerpts = vec![];
        if p.source.final_seq.is_some() || p.source.selected_seq.is_some() {
            let items = self
                .storage()
                .excerpt_items(thread.clone(), p.source.run_id.clone())
                .await?;
            for seq in [p.source.final_seq, p.source.selected_seq]
                .into_iter()
                .flatten()
            {
                if excerpts.iter().any(|s: &KbManualExcerpt| s.seq == seq) {
                    continue;
                }
                let item = items
                    .iter()
                    .find(|i| i.updated_seq == seq)
                    .ok_or_else(bad_source)?;
                let limit = if p.source.partial == Some(true) {
                    2000
                } else {
                    32000
                };
                let raw = item.text.trim();
                let text: String = if raw.chars().nth(limit).is_some() {
                    let head: String = raw.chars().take(limit / 2).collect();
                    let tail = raw
                        .char_indices()
                        .rev()
                        .nth(limit / 2 - 1)
                        .map_or("", |(i, _)| &raw[i..]);
                    format!("{head}\n\n…（中间内容已省略）…\n\n{tail}")
                } else {
                    raw.to_owned()
                };
                excerpts.push(KbManualExcerpt {
                    seq,
                    truncated: text != raw,
                    text,
                });
            }
        }
        let id = p.kb_id.clone();
        let who = owner.to_owned();
        let scope = project.clone();
        let recent = self
            .with_book(&p.kb_id, move |e| {
                e.manual_recent(&who, &scope.0, 6)
                    .map_err(|err| map_engine_error(&id, None, err))?
                    .into_iter()
                    .map(|s| receipt(&id, s))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        let model = self.ask_status().await;
        if self
            .manual_scope(&self.host_id(), &thread, &p.kb_id)
            .await?
            != project
        {
            return Err(bad_source());
        }
        Ok(KbManualTargetsResult {
            kb_id: p.kb_id,
            page,
            excerpts,
            recent,
            model,
        })
    }

    pub(crate) async fn manual_outline(
        &self,
        _owner: &str,
        p: KbManualOutlineParams,
    ) -> Result<KbManualOutline, Error> {
        let (thread, project) = self.checked_source(&p.kb_id, &p.source).await?;
        let id = p.kb_id.clone();
        let outline = self
            .with_book(&p.kb_id, move |engine| {
                let note = read(engine, &p.note_key)?;
                let sections = note
                    .manual_sections()
                    .into_iter()
                    .map(|s| KbManualSection {
                        id: s.id,
                        headings: s.headings,
                        line: s.line,
                        context: s.context,
                    })
                    .collect();
                Ok(KbManualOutline {
                    target: target(&id, &note),
                    sections,
                })
            })
            .await?;
        if self
            .manual_scope(&self.host_id(), &thread, &p.kb_id)
            .await?
            != project
        {
            return Err(bad_source());
        }
        Ok(outline)
    }
}

impl KnowledgeBaseManager {
    pub(crate) async fn manual_refine(
        &self,
        _owner: &str,
        p: KbManualRefineParams,
    ) -> Result<KbManualRefineResult, Error> {
        self.checked_source(&p.kb_id, &p.source).await?;
        let excerpt = self.inner.ask.extract_conclusion(&p.body).await?;
        self.checked_source(&p.kb_id, &p.source).await?;
        Ok(KbManualRefineResult { excerpt })
    }
}
