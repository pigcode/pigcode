//! Host-local review queue. Verify the file and its project on the host.
//! No write to the KB root is needed, even for a successful confirmation.
use super::{KbManagerError as Error, KnowledgeBaseManager, manual, map_engine_error};
use crate::storage::KbRecord;
use pigcode_kb::{
    KbEngine,
    review::{CaseInput, CaseKind, CaseNote, ReviewCount, ReviewLink, Verification},
};
use pigcode_protocol::{HostEvent, ProjectId, kb::*};
use std::path::{Path, PathBuf};

mod changes;

const PAGE_SIZE: u32 = 24;

fn deny() -> Error {
    Error::Forbidden("当前主机、项目或知识库不可用，请检查挂载并刷新。".into())
}
fn stale() -> Error {
    Error::Conflict {
        message: "原文或复核记录已变化，请刷新后再核对。".into(),
        detail: None,
    }
}
fn invalid() -> Error {
    Error::InvalidParams("请核对项目和目标，再明确确认本次操作。".into())
}

fn project(scope: &KbReviewScope) -> &str {
    scope.project_id.as_ref().map_or("", |p| p.0.as_str())
}

fn check_target(
    engine: &mut KbEngine,
    id: &KbId,
    t: &KbManualTarget,
) -> Result<pigcode_kb::NoteDetail, Error> {
    if &t.kb_id != id {
        return Err(invalid());
    }
    let note = manual::read(engine, &t.note_key).map_err(|_| stale())?;
    if manual::target(id, &note) != *t {
        return Err(stale());
    }
    Ok(note)
}

/// Only file identity is needed. Never open the code, follow a symlink, or
/// return an absolute host path (including in an error).
fn check_files(root: &Path, paths: &[String]) -> Result<(), Error> {
    let bad = || {
        Error::InvalidParams(
            "未找到项目文件。请核对相对路径和大小写，不能选择目录或符号链接。".into(),
        )
    };
    let base = root.canonicalize().map_err(|_| bad())?;
    for path in paths {
        let mut file = base.clone();
        for part in path.split('/') {
            file.push(part);
            let meta = file.symlink_metadata().map_err(|_| bad())?;
            if meta.is_symlink() {
                return Err(bad());
            }
        }
        if !file.is_file() || file.canonicalize().map_err(|_| bad())? != file {
            return Err(bad());
        }
    }
    Ok(())
}

impl KnowledgeBaseManager {
    pub(super) async fn visible_review_counts(
        &self,
        record: &KbRecord,
        mounts: &[KbProjectMount],
        counts: Vec<ReviewCount>,
    ) -> Result<Vec<KbReviewCount>, Error> {
        let mut out = Vec::new();
        for c in counts {
            let project_id = (!c.project.is_empty()).then_some(ProjectId(c.project));
            if !record.global_enabled
                && !mounts
                    .iter()
                    .any(|m| Some(&m.project_id) == project_id.as_ref())
            {
                continue;
            }
            if let Some(id) = &project_id
                && self
                    .storage()
                    .get_project(id.clone())
                    .await?
                    .is_none_or(|p| p.archived_at.is_some())
            {
                continue;
            }
            out.push(KbReviewCount {
                project_id,
                pending: c.pending,
                open_cases: c.open_cases,
            });
        }
        Ok(out)
    }
    async fn review_scope(&self, s: &KbReviewScope) -> Result<Option<PathBuf>, Error> {
        if s.host_id != self.host_id() {
            return Err(deny());
        }
        let root = if let Some(id) = &s.project_id {
            if id.0.is_empty() {
                return Err(deny());
            }
            self.storage()
                .get_project(id.clone())
                .await?
                .filter(|p| p.archived_at.is_none())
                .ok_or_else(deny)?
                .root_path
                .map(PathBuf::from)
        } else {
            None
        };
        if !self
            .storage()
            .list_visible_kbs_for_project(s.project_id.clone())
            .await?
            .iter()
            .any(|k| k.kb.id == s.kb_id.0)
        {
            return Err(deny());
        }
        Ok(root)
    }

    async fn notify_review(&self, id: &KbId) {
        if let Ok(record) = self.get_record_or_err(id).await
            && let Ok(summary) = self.build_summary(&record).await
        {
            self.emit_event(HostEvent::KbChanged {
                kb_id: id.clone(),
                kind: KbChangeKind::Updated,
                kb: Some(summary),
                indexed_notes: None,
                total_notes: None,
            });
        }
    }
    async fn review_change(
        &self,
        scope: KbReviewScope,
        confirm: bool,
        change: impl FnOnce(&mut KbEngine, &KbReviewScope, Option<PathBuf>) -> Result<(), Error>
        + Send
        + 'static,
    ) -> Result<KbReviewResult, Error> {
        if !confirm {
            return Err(invalid());
        }
        let root = self.review_scope(&scope).await?;
        let s = scope.clone();
        let page = self
            .with_book(&scope.kb_id, move |e| {
                change(e, &s, root)?;
                list(
                    e,
                    KbReviewListParams {
                        scope: s,
                        note_key: None,
                        offset: None,
                        case_offset: None,
                    },
                )
            })
            .await?;
        self.review_scope(&scope).await?;
        self.notify_review(&scope.kb_id).await;
        Ok(page)
    }
    pub(crate) async fn review_list(&self, p: KbReviewListParams) -> Result<KbReviewResult, Error> {
        self.review_scope(&p.scope).await?;
        let page = self
            .with_book(&p.scope.kb_id.clone(), move |e| list(e, p))
            .await?;
        self.review_scope(&page.scope).await?;
        Ok(page)
    }
    pub(crate) async fn review_verify(
        &self,
        p: KbReviewVerifyParams,
    ) -> Result<KbReviewResult, Error> {
        self.review_change(p.scope, p.confirm, move |e, s, root| {
            let v = Verification {
                version: p.version,
                evidence: p.evidence,
                paths: p.paths,
            }
            .validated()
            .map_err(|err| map_engine_error(&s.kb_id, None, err))?;
            check_files(&root.ok_or_else(invalid)?, &v.paths)?;
            let note = check_target(e, &s.kb_id, &p.target)?;
            e.verify_note(project(s), &note, p.expected_token.as_deref(), v)
                .map_err(|err| map_engine_error(&s.kb_id, None, err))?;
            Ok(())
        })
        .await
    }
    pub(crate) async fn review_remove(
        &self,
        p: KbReviewRemoveParams,
    ) -> Result<KbReviewResult, Error> {
        self.review_change(p.scope, p.confirm, move |e, s, _| {
            e.remove_review(project(s), &p.note_key, &p.token)
                .map_err(|err| map_engine_error(&s.kb_id, None, err))
        })
        .await
    }
    pub(crate) async fn review_case(&self, p: KbReviewCaseParams) -> Result<KbReviewResult, Error> {
        use KbReviewCaseAction::*;
        self.review_change(p.scope, p.confirm, move |e, s, _| {
            let project = project(s);
            let id = p.id.as_deref().unwrap_or_default();
            let token = p.token.as_deref().unwrap_or_default();
            let err = |err| map_engine_error(&s.kb_id, None, err);
            match p.action {
                Create => {
                    let id = uuid::Uuid::parse_str(id)
                        .map_err(|_| invalid())?
                        .to_string();
                    let note = if let Some(t) = p.target {
                        check_target(e, &s.kb_id, &t)?;
                        Some(CaseNote {
                            note_key: t.note_key,
                            rel_path: t.rel_path,
                        })
                    } else {
                        None
                    };
                    let kind = match p.kind.ok_or_else(invalid)? {
                        KbReviewCategory::NoResult => CaseKind::NoResult,
                        KbReviewCategory::WrongCitation => CaseKind::WrongCitation,
                        KbReviewCategory::Incorrect => CaseKind::Incorrect,
                        KbReviewCategory::Outdated => CaseKind::Outdated,
                        KbReviewCategory::WriteFailure => CaseKind::WriteFailure,
                    };
                    e.add_review_case(
                        project,
                        CaseInput {
                            id,
                            kind,
                            label: p.label.unwrap_or_default(),
                            note,
                        },
                    )
                    .map_err(err)?;
                }
                Resolve | Reopen => e
                    .set_case_resolved(project, id, token, p.action == Resolve)
                    .map_err(err)?,
                Delete => e.delete_review_case(project, id, token).map_err(err)?,
                Clear => e.clear_review_cases(project, token).map_err(err)?,
            }
            Ok(())
        })
        .await
    }
}

fn current(engine: &KbEngine, id: &KbId, key: &str) -> Option<KbManualTarget> {
    let n = engine.index().get_note_summary_by_key(key).ok()??;
    (n.note_key == key).then(|| KbManualTarget {
        kb_id: id.clone(),
        note_key: n.note_key,
        rel_path: n.rel_path,
        revision: n.revision as u64,
        content_sha256: n.content_sha256,
    })
}

fn link(r: ReviewLink, target: Option<KbManualTarget>) -> KbReviewLink {
    let source_changed = target
        .as_ref()
        .is_none_or(|t| t.content_sha256 != r.verified_sha256);
    KbReviewLink {
        note_key: r.note_key,
        rel_path: target.as_ref().map_or(r.rel_path, |t| t.rel_path.clone()),
        target,
        token: r.token,
        version: r.verification.version,
        verified_at: r.verified_at,
        evidence: r.verification.evidence,
        paths: r.verification.paths,
        changed_paths: r.changed_paths,
        change_count: r.change_count,
        changed_at: r.changed_at,
        source_changed,
    }
}

/// Bound pages by encoded bytes as well as item count for paired phones.
fn page<T: serde::Serialize>(
    items: impl Iterator<Item = T>,
    offset: Option<u32>,
    budget: usize,
) -> (Vec<T>, Option<u32>) {
    let start = offset.unwrap_or(0);
    let mut left = budget;
    let mut result = Vec::new();
    for item in items {
        let size = serde_json::to_vec(&item).map_or(budget, |s| s.len());
        if !result.is_empty() && (size > left || result.len() >= PAGE_SIZE as usize) {
            let next = start + result.len() as u32;
            return (result, Some(next));
        }
        left = left.saturating_sub(size);
        result.push(item);
    }
    (result, None)
}

fn list(e: &mut KbEngine, p: KbReviewListParams) -> Result<KbReviewResult, Error> {
    let scope = p.scope;
    let id = &scope.kb_id;
    let err = |err| map_engine_error(id, None, err);
    let target = p
        .note_key
        .as_ref()
        .and_then(|k| manual::read(e, k).ok().map(|n| manual::target(id, &n)));
    let records = e
        .review_page(
            project(&scope),
            p.note_key.as_deref(),
            p.offset.unwrap_or_default(),
            PAGE_SIZE + 1,
        )
        .map_err(err)?;
    let pending = records.pending;
    let total_links = records.total;
    let rows = records.items.into_iter().map(|r| {
        let t = if p.note_key.is_some() {
            target.clone()
        } else {
            current(e, id, &r.note_key)
        };
        link(r, t)
    });
    let (links, next_offset) = page(rows, p.offset, 28_000);
    let history = e
        .review_case_page(
            project(&scope),
            p.case_offset.unwrap_or_default(),
            PAGE_SIZE + 1,
        )
        .map_err(err)?;
    let total_cases = history.total;
    let open_cases = history.open;
    let rows = history.items.into_iter().map(|c| {
        let kind = match c.input.kind {
            CaseKind::NoResult => KbReviewCategory::NoResult,
            CaseKind::WrongCitation => KbReviewCategory::WrongCitation,
            CaseKind::Incorrect => KbReviewCategory::Incorrect,
            CaseKind::Outdated => KbReviewCategory::Outdated,
            CaseKind::WriteFailure => KbReviewCategory::WriteFailure,
        };
        KbReviewCase {
            id: c.input.id,
            kind,
            label: c.input.label,
            note_key: c.input.note.as_ref().map(|n| n.note_key.clone()),
            rel_path: c.input.note.map(|n| n.rel_path),
            created_at: c.created_at,
            resolved_at: c.resolved_at,
            token: c.token,
        }
    });
    let (cases, next_case_offset) = page(rows, p.case_offset, 12_000);
    Ok(KbReviewResult {
        scope,
        target,
        links,
        pending,
        total_links,
        next_offset,
        cases,
        next_case_offset,
        total_cases,
        open_cases,
        case_token: history.token,
    })
}

impl KnowledgeBaseManager {
    pub(crate) async fn review_files(
        &self,
        p: KbReviewFilesParams,
    ) -> Result<KbReviewFilesResult, Error> {
        use crate::git::{GitCli, GitExecOptions};
        let root = self.review_scope(&p.scope).await?.ok_or_else(invalid)?;
        let query = p.query.trim().to_lowercase();
        if query.is_empty() || query.chars().count() > 128 || query.chars().any(char::is_control) {
            return Err(Error::InvalidParams(
                "请输入 1 至 128 字的文件名或路径片段。".into(),
            ));
        }
        // Search text is a literal substring, never a Git option or pathspec.
        let options = GitExecOptions::new(std::time::Duration::from_secs(5))
            .read_only()
            .with_literal_pathspecs();
        let out = GitCli::new()
            .run_checked(
                Some(&root),
                ["ls-files", "-z", "--cached", "--", "."],
                &options,
            )
            .await
            .map_err(|_| {
                Error::InvalidParams("无法读取 Git 文件清单，可直接填写项目相对路径。".into())
            })?;
        let (paths, more) = tokio::task::spawn_blocking(move || {
            let mut names = Vec::new();
            let mut left = 12_000;
            for path in out
                .stdout
                .split(|b| *b == 0)
                .filter_map(|b| std::str::from_utf8(b).ok())
            {
                if !path.to_lowercase().contains(&query) || names.last().is_some_and(|n| n == path)
                {
                    continue;
                }
                let Ok(file) = pigcode_kb::review::project_file(path) else {
                    continue;
                };
                if names.len() == 20 || file.len() > left {
                    return (names, true);
                }
                if check_files(&root, std::slice::from_ref(&file)).is_ok() {
                    left -= file.len();
                    names.push(file);
                }
            }
            (names, false)
        })
        .await
        .map_err(|_| invalid())?;
        self.review_scope(&p.scope).await?;
        Ok(KbReviewFilesResult {
            scope: p.scope,
            paths,
            more,
        })
    }
}
