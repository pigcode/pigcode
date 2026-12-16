use super::*;
use crate::kb::convert::{note_detail_to_wire, note_summary_to_wire};
use crate::kb::path::resolve_confined_existing_path;
use pigcode_kb::passage::{SearchPassage, compare_current_block};
use std::collections::BTreeMap;

fn stale() -> Error {
    Error::InvalidParams(STALE.into())
}

fn version(properties: &BTreeMap<String, serde_json::Value>) -> Option<String> {
    ["applicable_version", "version", "适用版本"]
        .iter()
        .find_map(|key| {
            let text = match properties.get(*key)? {
                serde_json::Value::String(v) => v.trim().to_owned(),
                serde_json::Value::Number(n) => n.to_string(),
                _ => return None,
            };
            (!text.is_empty()).then(|| text.chars().take(64).collect())
        })
}

fn position(p: SearchPassage) -> KbSearchPassage {
    KbSearchPassage {
        block_index: p.block_index,
        block_sha256: p.block_sha256,
        headings: p.headings,
        section_anchor: p.section_anchor,
    }
}

fn annotate(source: &mut KbAskSource, note: &KbNoteDetail) {
    source
        .hit
        .matched_fields
        .retain(|field| field != "manual_conclusion");
    source.version = version(&note.properties);
    if let Some(loc) = &source.hit.passage
        && let Some((conclusion, version)) =
            pigcode_kb::manual::passage_context(&note.body, loc.block_index)
    {
        if conclusion {
            source.hit.matched_fields.push("manual_conclusion".into());
        }
        if version.is_some() {
            source.version = version;
        }
    }
}

fn within(scope: &KbAskScope, id: &KbId, note: &KbNoteSummary) -> bool {
    scope.kb_ids.contains(id)
        && scope
            .note_key
            .as_ref()
            .is_none_or(|key| key == &note.note_key)
        && scope.folder_prefix.as_ref().is_none_or(|folder| {
            note.rel_path
                .strip_prefix(folder.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        })
}

impl KnowledgeBaseManager {
    pub(super) async fn check_ask_scope(&self, scope: &KbAskScope) -> Result<(), Error> {
        let deny = || {
            Error::Forbidden(
                "此范围对当前主机或项目不可用。请重新选择已挂载或全局启用的知识库。".into(),
            )
        };
        if scope.host_id != self.host_id()
            || scope.kb_ids.is_empty()
            || scope.kb_ids.len() > 32
            || (scope.note_key.is_some() && scope.kb_ids.len() != 1)
            || (scope.note_key.is_some() && scope.folder_prefix.is_some())
            || scope.note_key.is_some() != scope.content_sha256.is_some()
        {
            return Err(deny());
        }
        if let Some(id) = &scope.thread_id {
            let thread = self
                .storage()
                .get_thread(id.clone())
                .await?
                .ok_or_else(deny)?;
            if Some(&thread.project_id) != scope.project_id.as_ref() {
                return Err(deny());
            }
        }
        if let Some(id) = &scope.project_id
            && self
                .storage()
                .get_project(id.clone())
                .await?
                .is_none_or(|p| p.archived_at.is_some())
        {
            return Err(deny());
        }
        let visible = self
            .storage()
            .list_visible_kbs_for_project(scope.project_id.clone())
            .await?;
        if scope
            .kb_ids
            .iter()
            .any(|id| !visible.iter().any(|v| v.kb.id == id.0))
        {
            return Err(deny());
        }
        Ok(())
    }

    pub(super) async fn ask_sources(
        &self,
        scope: &KbAskScope,
        question: &str,
    ) -> Result<Vec<KbAskSource>, Error> {
        let mut candidates = Vec::new();
        for kb_id in &scope.kb_ids {
            self.check_ask_scope(scope).await?;
            let (record, managed) = self.resolve_managed(kb_id).await?;
            let request = scope.clone();
            let text = question.to_owned();
            let kb_id = kb_id.clone();
            let hits = tokio::task::spawn_blocking(move || -> Result<_, Error> {
                let mut engine = managed
                    .engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(key) = &request.note_key {
                    let summary = engine
                        .index()
                        .get_note_summary_by_key(key)
                        .map_err(|_| stale())?
                        .ok_or_else(stale)?;
                    resolve_confined_existing_path(engine.kb_root(), &summary.rel_path)
                        .map_err(|_| stale())?;
                    let detail = engine.read_note(key).map_err(|_| stale())?;
                    if detail.note_key != *key
                        || request.content_sha256.as_ref() != Some(&detail.content_sha256)
                    {
                        return Err(stale());
                    }
                }
                let index = engine.index();
                let blocks = index
                    .answer_passages(
                        &text,
                        request.folder_prefix.as_deref(),
                        request.note_key.as_deref(),
                    )
                    .map_err(|_| stale())?;
                let mut hits = Vec::new();
                for b in blocks {
                    let summary = index
                        .get_note_summary_by_key(&b.note_key)
                        .map_err(|_| stale())?
                        .ok_or_else(stale)?;
                    if summary.content_sha256 != b.digest {
                        return Err(stale());
                    }
                    let note = note_summary_to_wire(index, &summary);
                    if !within(&request, &kb_id, &note) {
                        continue;
                    }
                    let hit = KbSearchHit {
                        kb_id: kb_id.clone(),
                        note,
                        score: b.score,
                        snippet: Some(b.position.snippet.clone()),
                        matched_fields: vec!["body".into()],
                        matched_terms: b.terms,
                        matched_anchor: Some(b.position.anchor.clone()),
                        passage: Some(position(b.position)),
                    };
                    hits.push(KbAskSource {
                        source_id: uuid::Uuid::now_v7().to_string(),
                        kb_name: record.name.clone(),
                        hit,
                        excerpt: b.excerpt,
                        truncated: b.truncated,
                        review: None,
                        version: None,
                    });
                }
                Ok(hits)
            })
            .await
            .map_err(|_| stale())??;
            candidates.extend(hits);
        }
        candidates.sort_by(|a, b| b.hit.score.total_cmp(&a.hit.score));
        let threshold = candidates.first().map_or(0., |s| s.hit.score * 0.4);
        let mut result = Vec::new();
        for mut source in candidates.into_iter().take(MAX_SOURCES) {
            if source.hit.score < threshold {
                break;
            }
            let (note, hint) = self.checked_ask_note(scope, &source).await?;
            source.review = hint;
            if !same_block(&note, &source) {
                return Err(stale());
            }
            annotate(&mut source, &note);
            result.push(source);
        }
        Ok(result)
    }

    async fn checked_ask_note(
        &self,
        scope: &KbAskScope,
        source: &KbAskSource,
    ) -> Result<(KbNoteDetail, Option<KbReviewHint>), Error> {
        self.check_ask_scope(scope).await?;
        let kb_id = &source.hit.kb_id;
        if !within(scope, kb_id, &source.hit.note) {
            return Err(stale());
        }
        let (_, managed) = self.resolve_managed(kb_id).await?;
        let key = source.hit.note.note_key.clone();
        let project = scope.project_id.clone();
        let (note, mut hint, warnings) =
            tokio::task::spawn_blocking(move || -> Result<_, Error> {
                let mut engine = managed
                    .engine
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let indexed = engine
                    .index()
                    .get_note_summary_by_key(&key)
                    .map_err(|_| stale())?
                    .ok_or_else(stale)?;
                resolve_confined_existing_path(engine.kb_root(), &indexed.rel_path)
                    .map_err(|_| stale())?;
                let detail = engine.read_note(&key).map_err(|_| stale())?;
                if detail.note_key != key {
                    return Err(stale());
                }
                let (hint, warnings) = if let Some(id) = project {
                    let hint = engine
                        .review_link(&id.0, &key)
                        .map_err(|_| stale())?
                        .map(|r| KbReviewHint {
                            pending: r.change_count > 0,
                            version: Some(r.verification.version),
                            verified_at: Some(r.verified_at),
                            token: r.token,
                            source_changed: r.verified_sha256 != detail.content_sha256,
                        });
                    (hint, vec![])
                } else {
                    (
                        None,
                        engine
                            .unscoped_review_warnings(&key, &detail.content_sha256)
                            .map_err(|_| stale())?,
                    )
                };
                Ok((note_detail_to_wire(engine.index(), detail), hint, warnings))
            })
            .await
            .map_err(|_| stale())??;
        self.check_ask_scope(scope).await?;
        if !within(scope, kb_id, &note.summary) {
            return Err(stale());
        }
        if !warnings.is_empty() {
            use sha2::{Digest, Sha256};
            let mut digest = Sha256::new();
            let (mut pending, mut source_changed) = (false, false);
            for (id, token, changed, edited) in warnings {
                if self
                    .storage()
                    .get_project(pigcode_protocol::ProjectId(id))
                    .await?
                    .is_some_and(|p| p.archived_at.is_none())
                {
                    digest.update(token);
                    pending |= changed;
                    source_changed |= edited;
                }
            }
            if pending || source_changed {
                hint = Some(KbReviewHint {
                    version: None,
                    verified_at: None,
                    pending,
                    source_changed,
                    token: format!("{:x}", digest.finalize()),
                });
            }
        }
        Ok((note, hint))
    }

    pub(super) async fn check_ask_sources(
        &self,
        scope: &KbAskScope,
        selected: &[&KbAskSource],
    ) -> Result<(), Error> {
        for source in selected {
            let (note, hint) = self.checked_ask_note(scope, source).await?;
            if source.review != hint || !same_block(&note, source) {
                return Err(stale());
            }
        }
        Ok(())
    }

    pub async fn ask_open(
        &self,
        owner: &str,
        p: KbAskOpenParams,
    ) -> Result<KbAskOpenResult, Error> {
        let session = self.inner.ask.get(&p.ask_id, owner)?;
        let preview = &session.preview;
        let original = preview
            .sources
            .iter()
            .find(|n| n.source_id == p.source_id)
            .ok_or_else(|| Error::NotFound(EXPIRED.into()))?;
        let mut result = KbAskOpenResult {
            ask_id: p.ask_id,
            source_id: p.source_id,
            state: KbAskSourceState::Unavailable,
            note: None,
            latest: None,
            notice: "原文不可用或已撤销访问，请重新选择范围。".into(),
        };
        let Ok((note, hint)) = self.checked_ask_note(&preview.scope, original).await else {
            return Ok(result);
        };
        self.inner.ask.get(&result.ask_id, owner)?;
        if same_block(&note, original) {
            result.state = KbAskSourceState::Current;
            result.note = Some(note);
            result.notice = if original.review != hint {
                "复核状态已有变化，请重新查找资料。".into()
            } else {
                String::new()
            };
        } else {
            result.state = KbAskSourceState::Changed;
            result.notice = "原文已更新，当前回答依据的是旧版。请重新查找资料。".into();
            if let (Some(anchor), Some(passage)) =
                (&original.hit.matched_anchor, &original.hit.passage)
                && let Some((pos, quote, truncated)) = compare_current_block(
                    &note.body,
                    &note.content_sha256,
                    anchor,
                    &passage.block_sha256,
                )
            {
                let mut newer = original.clone();
                newer.review = hint;
                newer.hit.note = note.summary.clone();
                newer.hit.matched_anchor = Some(pos.anchor.clone());
                newer.hit.passage = Some(position(pos));
                newer.hit.snippet = None;
                newer.hit.matched_terms.clear();
                newer.excerpt = quote;
                newer.truncated = truncated;
                annotate(&mut newer, &note);
                result.latest = Some(newer);
            }
        }
        Ok(result)
    }
}

fn same_block(note: &KbNoteDetail, source: &KbAskSource) -> bool {
    let Some(anchor) = &source.hit.matched_anchor else {
        return false;
    };
    let Some(position) = &source.hit.passage else {
        return false;
    };
    source.hit.note.content_sha256.as_ref() == Some(&note.content_sha256)
        && source.hit.note.revision == note.summary.revision
        && source.hit.note.rel_path == note.summary.rel_path
        && pigcode_kb::passage::excerpt(&note.body, &note.content_sha256, anchor).is_ok_and(
            |actual| {
                use sha2::{Digest, Sha256};
                (if source.truncated {
                    actual.contains(&source.excerpt)
                } else {
                    actual.trim() == source.excerpt
                }) && format!("{:x}", Sha256::digest(actual.as_bytes())) == position.block_sha256
            },
        )
}
