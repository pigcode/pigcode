//! Resolve user-facing names from metadata only. Explicit choices and queued
//! references always follow their original library and verified identity.
use super::{KbManagerError as Error, KnowledgeBaseManager, normalize_kb_rel_path};
use crate::kb::path::resolve_confined_existing_path;
use pigcode_kb::{EngineError, NoteSummary};
use pigcode_protocol::kb::{
    KbId, KbNoteReadParams, KbNoteReadResult, KbReferenceKind as Kind, KbTurnRef,
};
use pigcode_protocol::{RunId, ThreadId};
use std::collections::HashMap;
use std::sync::Arc;

type Key = (ThreadId, RunId);
pub(super) type Bindings = HashMap<Key, Vec<Arc<[KbTurnRef]>>>;

/// A failed/unsupported steer must not replace an earlier accepted guard.
/// An adapter can call a tool before it acknowledges the steer, so the
/// binding must already exist during the await.
pub(crate) struct PendingReferences {
    manager: KnowledgeBaseManager,
    key: Key,
    pending: Option<Arc<[KbTurnRef]>>,
}
impl PendingReferences {
    pub(crate) fn accept(mut self) {
        self.pending = None;
    }
}
impl Drop for PendingReferences {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take()
            && let Some(sets) = self
                .manager
                .inner
                .run_references
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(&self.key)
        {
            sets.retain(|r| !Arc::ptr_eq(r, &pending));
        }
    }
}

/// Only live turns need a guard against files being replaced between
/// prompt assembly and an MCP tool call. Drop also handles cancellation.
pub(crate) struct RunReferences {
    manager: KnowledgeBaseManager,
    key: Key,
}

impl Drop for RunReferences {
    fn drop(&mut self) {
        self.manager
            .inner
            .run_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.key);
    }
}

fn stale() -> Error {
    Error::InvalidParams("引用的笔记已变化、移走或被替换，请重新选择。".into())
}

impl KnowledgeBaseManager {
    pub(crate) fn hold_references(
        &self,
        thread: &ThreadId,
        run: &RunId,
        refs: &[KbTurnRef],
    ) -> RunReferences {
        let key = (thread.clone(), run.clone());
        self.inner
            .run_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone(), vec![Arc::from(refs)]);
        RunReferences {
            manager: self.clone(),
            key,
        }
    }

    pub(crate) fn stage_references(
        &self,
        thread: &ThreadId,
        run: &RunId,
        refs: &[KbTurnRef],
    ) -> Option<PendingReferences> {
        let key = (thread.clone(), run.clone());
        let pending = Arc::<[KbTurnRef]>::from(refs);
        self.inner
            .run_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&key)?
            .push(Arc::clone(&pending));
        Some(PendingReferences {
            manager: self.clone(),
            key,
            pending: Some(pending),
        })
    }

    pub(crate) async fn read_for_run(
        &self,
        thread: &ThreadId,
        run: &RunId,
        mut request: KbNoteReadParams,
        explicit_full: bool,
    ) -> Result<KbNoteReadResult, Error> {
        let pin = self
            .inner
            .run_references
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(thread.clone(), run.clone()))
            .and_then(|items| {
                items.iter().rev().find_map(|set| {
                    let mut matches = set.iter().filter(|r| {
                        r.kind == Kind::Note
                            && r.kb_id == request.kb_id
                            && (request.rel_path.as_ref() == Some(&r.value)
                                || request.note_key.as_ref().is_some_and(|k| {
                                    r.note_key.as_ref() == Some(k) || k == &r.value
                                }))
                    });
                    let first = matches.next()?;
                    if let Some(anchor) = &request.anchor {
                        return Some(Ok(matches
                            .find(|r| r.anchor.as_ref() == Some(anchor))
                            .unwrap_or(first)));
                    }
                    if !explicit_full && matches.any(|r| r.anchor != first.anchor) {
                        return Some(Err(Error::InvalidParams(
                            "这篇笔记有多处引用，请指定段落或明确读取全文。".into(),
                        )));
                    }
                    Some(Ok(first))
                })
            })
            .transpose()?
            .cloned();
        if let Some(r) = &pin {
            if request
                .note_key
                .as_ref()
                .is_some_and(|k| r.note_key.as_ref() != Some(k) && k != &r.value)
            {
                return Err(stale());
            }
            let bound = self.check_reference(r).await?;
            // Omitting an optional argument must not silently widen an
            // explicitly selected passage into a full-document read.
            if !explicit_full && request.anchor.is_none() {
                request.anchor = bound.anchor;
            }
            request.rel_path = Some(bound.value);
            request.note_key = None;
        }
        let kb_id = request.kb_id.clone();
        let result = self.read_note(request).await?;
        if let Some(r) = pin {
            let key = &result.note.summary.note_key;
            if Some(key) != r.note_key.as_ref()
                || ((key.starts_with("path:") || r.anchor.is_some())
                    && r.content_sha256.as_ref() != Some(&result.note.content_sha256))
            {
                return Err(stale());
            }
        }
        // Visibility may have changed while the read waited for the per-library lock.
        self.require_kb_visible_for_thread(Some(thread), &kb_id)
            .await?;
        Ok(result)
    }

    /// Each library contributes at most eight visible candidates, enough to
    /// detect ambiguity and give the author a useful set of paths to choose.
    pub(crate) async fn reference_candidates(
        &self,
        id: &KbId,
        kind: Kind,
        target: &str,
    ) -> Result<Vec<KbTurnRef>, Error> {
        let (record, managed) = self.resolve_managed(id).await?;
        let (value, anchor) = if kind == Kind::Note {
            target
                .split_once('#')
                .map_or((target, None), |(v, a)| (v, Some(a.to_owned())))
        } else {
            (target, None)
        };
        let base = KbTurnRef {
            host_id: self.host_id(),
            kb_id: id.clone(),
            kind,
            value: value.into(),
            note_key: None,
            content_sha256: None,
            anchor,
        };
        tokio::task::spawn_blocking(move || -> Result<_, EngineError> {
            let kb = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let value = &base.value;
            let found = match kind {
                Kind::Kb => record.id == *value || record.name.eq_ignore_ascii_case(value),
                Kind::Folder => !kb.index().list_notes(Some(value))?.is_empty(),
                Kind::Tag => kb.index().contains_tag(value)?,
                Kind::Type => kb.list_types()?.iter().any(|t| t.slug == *value),
                Kind::Note => {
                    return Ok(kb
                        .index()
                        .exact_note_matches(value)?
                        .into_iter()
                        .map(|n| from_summary(base.clone(), n))
                        .collect::<Vec<_>>());
                }
            };
            Ok(if found { vec![base] } else { Vec::new() })
        })
        .await
        .map_err(|_| stale())?
        .map_err(|_| stale())
    }

    /// Called only after checking the thread's current visibility set.
    pub(crate) async fn check_reference(&self, r: &KbTurnRef) -> Result<KbTurnRef, Error> {
        if r.host_id != self.host_id() || r.value.trim().is_empty() {
            return Err(Error::InvalidParams(
                "引用不属于当前主机，请重新选择。".into(),
            ));
        }
        if r.kind != Kind::Note {
            if r.note_key.is_some() || r.content_sha256.is_some() || r.anchor.is_some() {
                return Err(Error::InvalidParams("知识库引用类型与目标不匹配。".into()));
            }
            return self
                .reference_candidates(&r.kb_id, r.kind, &r.value)
                .await?
                .pop()
                .ok_or_else(|| Error::InvalidParams("引用的目标已失效，请重新选择。".into()));
        }
        normalize_kb_rel_path(&r.value).map_err(|_| stale())?;
        let (_, managed) = self.resolve_managed(&r.kb_id).await?;
        let mut bound = r.clone();
        tokio::task::spawn_blocking(move || {
            let mut kb = managed
                .engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = bound.note_key.as_deref().ok_or_else(stale)?;
            let path_only = key.starts_with("path:");
            if path_only
                && (key.strip_prefix("path:") != Some(&bound.value)
                    || bound.content_sha256.is_none())
            {
                return Err(stale());
            }
            let indexed = kb
                .index()
                .get_note_summary_by_key(key)
                .map_err(|_| stale())?
                .filter(|n| n.note_key == key)
                .ok_or_else(stale)?;
            resolve_confined_existing_path(kb.kb_root(), &indexed.rel_path).map_err(|_| stale())?;
            // Reconcile disk changes even before a watcher notification has arrived.
            let note = kb.read_note(key).map_err(|_| stale())?;
            if note.note_key != key
                || (path_only && bound.content_sha256.as_ref() != Some(&note.content_sha256))
            {
                return Err(stale());
            }
            if let Some(anchor) = &bound.anchor {
                if anchor.trim().is_empty()
                    || bound
                        .content_sha256
                        .as_ref()
                        .is_some_and(|d| d != &note.content_sha256)
                {
                    return Err(stale());
                }
                pigcode_kb::passage::excerpt(&note.body, &note.content_sha256, anchor)
                    .map_err(|_| stale())?;
            }
            bound.value = note.rel_path;
            bound.content_sha256 =
                (path_only || bound.anchor.is_some()).then_some(note.content_sha256);
            Ok(bound)
        })
        .await
        .map_err(|_| stale())?
    }
}

fn from_summary(mut r: KbTurnRef, n: NoteSummary) -> KbTurnRef {
    r.value = n.rel_path;
    r.content_sha256 = n.note_key.starts_with("path:").then_some(n.content_sha256);
    r.note_key = Some(n.note_key);
    r
}
