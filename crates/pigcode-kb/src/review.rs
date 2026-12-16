//! Verification metadata is private to one library's index. Neither recording
//! a check nor matching a change can edit a note or create a history entry.
use crate::{
    EngineError, KbEngine, NoteDetail,
    ulid::{generate_ulid, normalize_rel_path},
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

mod cases;
pub use cases::*;

pub struct ReviewPage {
    pub items: Vec<ReviewLink>,
    pub total: u64,
    pub pending: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verification {
    pub version: String,
    pub evidence: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLink {
    pub note_key: String,
    pub rel_path: String,
    pub verification: Verification,
    pub verified_at: String,
    pub verified_sha256: String,
    pub token: String,
    pub changed_paths: Vec<String>,
    pub changed_at: Option<String>,
    pub change_count: u64,
}

fn invalid(s: &str) -> EngineError {
    EngineError::InvalidQuery(s.into())
}
fn stale() -> EngineError {
    EngineError::ReviewConflict("复核记录或原文已变化，请刷新后重新核对。")
}

pub fn project_file(path: &str) -> Result<String, EngineError> {
    if path.len() > 1024
        || path.trim() != path
        || path.contains(['*', '?', '[', ']', ':'])
        || path.chars().any(char::is_control)
        || crate::is_reserved_internal_path(path)
    {
        return Err(invalid(
            "请填写具体的项目相对文件路径，不能使用通配符、绝对路径或内部目录。",
        ));
    }
    normalize_rel_path(path).map_err(|_| invalid("请使用以 / 分隔的项目相对文件路径。"))
}

impl Verification {
    pub fn validated(self) -> Result<Self, EngineError> {
        let version = self.version.trim();
        let evidence = self.evidence.trim();
        if version.is_empty()
            || version.chars().count() > 96
            || version.chars().any(char::is_control)
        {
            return Err(invalid("请填写 1 至 96 字的已验证版本或提交号。"));
        }
        if evidence.chars().count() > 512 || evidence.contains('\0') {
            return Err(invalid("验证依据请控制在 512 字以内。"));
        }
        let paths = self
            .paths
            .iter()
            .map(|s| project_file(s))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if paths.is_empty()
            || paths.len() > 32
            || paths.iter().map(String::len).sum::<usize>() > 8192
        {
            return Err(invalid(
                "请选择 1 至 32 个项目文件，路径总长度不超过 8 KB。",
            ));
        }
        Ok(Self {
            version: version.to_owned(),
            evidence: evidence.to_owned(),
            paths: paths.into_iter().collect(),
        })
    }
}

impl KbEngine {
    pub fn review_link(&self, project: &str, key: &str) -> Result<Option<ReviewLink>, EngineError> {
        let data = self
            .index()
            .conn()
            .query_row(
                "SELECT data FROM review_links WHERE project=?1 AND note_key=?2",
                params![project, key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(data.as_deref().map(serde_json::from_str).transpose()?)
    }

    pub fn review_links(&self, project: &str) -> Result<Vec<ReviewLink>, EngineError> {
        Ok(self.review_page(project, None, 0, u32::MAX)?.items)
    }

    pub fn review_page(
        &self,
        project: &str,
        key: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<ReviewPage, EngineError> {
        let total = self.index().conn().query_row(
            "SELECT COUNT(*) FROM review_links WHERE project=?1",
            [project],
            |row| row.get::<_, u32>(0),
        )?;
        let pending = self.pending_reviews(project)?;
        // A direct lookup works even if the selected note isn't in page one.
        let items = if let Some(key) = key {
            self.review_link(project, key)?.into_iter().collect()
        } else {
            let mut query = self.index().conn().prepare_cached(
                "SELECT data FROM review_links WHERE project=?1
                 ORDER BY pending DESC,note_key LIMIT ?2 OFFSET ?3",
            )?;
            let rows =
                query.query_map(params![project, limit, offset], |r| r.get::<_, String>(0))?;
            rows.map(|r| Ok(serde_json::from_str(&r?)?))
                .collect::<Result<Vec<_>, EngineError>>()?
        };
        Ok(ReviewPage {
            items,
            total: total.into(),
            pending,
        })
    }

    /// A token represents exactly the changes that the user saw. Even a
    /// confirmation with identical fields cannot consume a later notification.
    pub fn verify_note(
        &mut self,
        project: &str,
        note: &NoteDetail,
        expected: Option<&str>,
        input: Verification,
    ) -> Result<ReviewLink, EngineError> {
        if project.is_empty() {
            return Err(invalid("请先选择项目。"));
        }
        let verification = input.validated()?;
        let current = self.read_note(&note.rel_path)?;
        if current.note_key != note.note_key
            || current.revision != note.revision
            || current.content_sha256 != note.content_sha256
            || current.rel_path != note.rel_path
        {
            return Err(stale());
        }
        let link = ReviewLink {
            note_key: note.note_key.clone(),
            rel_path: note.rel_path.clone(),
            verified_at: Utc::now().to_rfc3339(),
            verified_sha256: note.content_sha256.clone(),
            token: generate_ulid(),
            verification,
            changed_paths: vec![],
            changed_at: None,
            change_count: 0,
        };
        let data = serde_json::to_string(&link)?;
        let tx = self.index().conn().unchecked_transaction()?;
        let rows = if let Some(token) = expected {
            tx.execute(
                "UPDATE review_links SET token=?3,data=?4,pending=0
                 WHERE project=?1 AND note_key=?2 AND token=?5",
                params![project, link.note_key, link.token, data, token],
            )?
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO review_links(project,note_key,token,data) VALUES(?1,?2,?3,?4)",
                params![project,link.note_key,link.token,data],
            )?
        };
        if rows == 0 {
            return Err(stale());
        }
        tx.execute(
            "DELETE FROM review_files WHERE project=?1 AND note_key=?2",
            params![project, link.note_key],
        )?;
        tx.execute(
            "INSERT INTO review_files(project,note_key,path)
             SELECT ?1,?2,value FROM json_each(?3,'$.verification.paths')",
            params![project, link.note_key, data],
        )?;
        tx.commit()?;
        Ok(link)
    }
}

impl KbEngine {
    /// Only immutable, attributable run reports enter here. Multiple paths or
    /// repeated deliveries still yield one pending item for the same note.
    pub fn record_run_changes(
        &mut self,
        project: &str,
        run_id: &str,
        paths: &[String],
    ) -> Result<usize, EngineError> {
        if project.is_empty() || run_id.is_empty() || paths.is_empty() {
            return Ok(0);
        }
        let db = self.index().conn();
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_links WHERE project=?1)",
            [project],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(0);
        }
        let marker = crate::index::sha256_hex(run_id.as_bytes());
        let tx = db.unchecked_transaction()?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM review_seen WHERE project=?1 AND run_digest=?2)",
            params![project, marker],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(0);
        }
        // Match by the full, case-sensitive project-relative name. SQL returns
        // each note once even if the same commit touched several of its files.
        // Collect before updating so the cursor cannot revisit a changed row.
        let links = {
            let mut query = tx.prepare_cached(
                "SELECT data FROM review_links WHERE project=?1 AND note_key IN (
                   SELECT note_key FROM review_files WHERE project=?1
                     AND path IN (SELECT value FROM json_each(?2)))",
            )?;
            let rows = query.query_map(params![project, serde_json::to_string(paths)?], |r| {
                r.get::<_, String>(0)
            })?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        if links.is_empty() {
            return Ok(0);
        }
        let changed = paths.iter().map(String::as_str).collect::<BTreeSet<_>>();
        let mut updated = 0;
        let now = Utc::now().to_rfc3339();
        for data in links {
            let mut link: ReviewLink = serde_json::from_str(&data)?;
            let matches: Vec<_> = link
                .verification
                .paths
                .iter()
                .filter(|s| changed.contains(s.as_str()))
                .cloned()
                .collect();
            if matches.is_empty() {
                continue;
            }
            link.changed_paths.extend(matches);
            link.changed_paths.sort_unstable();
            link.changed_paths.dedup();
            link.changed_at = Some(now.clone());
            link.change_count += 1;
            link.token = generate_ulid();
            updated += tx.execute(
                "UPDATE review_links SET token=?3,data=?4,pending=1 WHERE project=?1 AND note_key=?2",
                params![project, link.note_key, link.token, serde_json::to_string(&link)?],
            )?;
        }
        if updated > 0 {
            tx.execute(
                "INSERT INTO review_seen(project,run_digest) VALUES(?1,?2)",
                params![project, marker],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn pending_reviews(&self, project: &str) -> Result<u64, EngineError> {
        Ok(self.index().conn().query_row(
            "SELECT COUNT(*) FROM review_links WHERE pending=1 AND project=?1",
            [project],
            |r| r.get::<_, i64>(0),
        )? as u64)
    }

    pub fn remove_review(
        &mut self,
        project: &str,
        key: &str,
        token: &str,
    ) -> Result<(), EngineError> {
        if self.index().conn().execute(
            "DELETE FROM review_links WHERE project=?1 AND note_key=?2 AND token=?3",
            params![project, key, token],
        )? == 0
        {
            return Err(stale());
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReviewCount {
    pub project: String,
    pub pending: u64,
    pub open_cases: u64,
}

impl KbEngine {
    /// Badges are cheap even with a long history. No labels or file names
    /// are loaded for a library listing.
    pub fn review_counts(&self) -> Result<Vec<ReviewCount>, EngineError> {
        let mut q = self.index().conn().prepare_cached(
            "SELECT project,SUM(pending),SUM(open_cases) FROM (
            SELECT project,count(*) AS pending,0 AS open_cases FROM review_links WHERE pending=1 GROUP BY project
            UNION ALL
            SELECT project,0,count(*) FROM review_cases WHERE resolved=0 GROUP BY project)
            GROUP BY project ORDER BY project")?;
        let rows = q.query_map([], |row| {
            Ok(ReviewCount {
                project: row.get(0)?,
                pending: row.get::<_, i64>(1)? as u64,
                open_cases: row.get::<_, i64>(2)? as u64,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

impl KbEngine {
    /// Unscoped questions may need a generic caution. The caller must exclude
    /// archived projects and withhold all project-specific details.
    pub fn unscoped_review_warnings(
        &self,
        key: &str,
        digest: &str,
    ) -> Result<Vec<(String, String, bool, bool)>, EngineError> {
        let mut q = self.index().conn().prepare_cached(
            "SELECT project,token,pending,json_extract(data,'$.verified_sha256')<>?2 AS changed
             FROM review_links WHERE note_key=?1 AND (pending OR changed) ORDER BY project",
        )?;
        let rows = q.query_map(params![key, digest], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}
