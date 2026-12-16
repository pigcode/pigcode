//! A deliberate report. There is no question, excerpt, or answer field.
use super::{invalid, stale};
use crate::{EngineError, KbEngine, ulid::generate_ulid};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CaseKind {
    NoResult,
    WrongCitation,
    Incorrect,
    Outdated,
    WriteFailure,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseNote {
    pub note_key: String,
    pub rel_path: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseInput {
    pub id: String,
    pub kind: CaseKind,
    pub label: String,
    pub note: Option<CaseNote>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCase {
    pub input: CaseInput,
    pub token: String,
    pub created_at: String,
    pub resolved_at: Option<String>,
}
pub struct CaseList {
    pub items: Vec<ReviewCase>,
    pub token: String,
    pub total: u64,
    pub open: u64,
}

impl KbEngine {
    pub fn review_cases(&self, project: &str) -> Result<CaseList, EngineError> {
        self.review_case_page(project, 0, u32::MAX)
    }

    pub fn review_case_page(
        &self,
        project: &str,
        offset: u32,
        limit: u32,
    ) -> Result<CaseList, EngineError> {
        // Clear requires the identity of the entire set, including later pages.
        // Only fixed-size change tokens are read for items outside the window.
        let db = self.index().conn();
        let mut signature = Sha256::new();
        let (mut total, mut open) = (0, 0);
        let mut q = db.prepare_cached(
            "SELECT token,resolved FROM review_cases WHERE project=?1 ORDER BY id",
        )?;
        let mut rows = q.query([project])?;
        while let Some(row) = rows.next()? {
            total += 1;
            if !row.get::<_, bool>(1)? {
                open += 1
            }
            signature.update(row.get::<_, String>(0)?);
        }
        let mut query = db.prepare_cached(
            "SELECT data FROM review_cases WHERE project=?1
             ORDER BY resolved,rowid DESC LIMIT ?2 OFFSET ?3",
        )?;
        let rows = query.query_map(params![project, limit, offset], |r| r.get::<_, String>(0))?;
        let items = rows
            .map(|r| Ok(serde_json::from_str(&r?)?))
            .collect::<Result<Vec<_>, EngineError>>()?;
        Ok(CaseList {
            items,
            token: hex::encode(signature.finalize()),
            total,
            open,
        })
    }
    fn review_case(&self, project: &str, id: &str) -> Result<Option<ReviewCase>, EngineError> {
        let data = self
            .index()
            .conn()
            .query_row(
                "SELECT data FROM review_cases WHERE project=?1 AND id=?2",
                params![project, id],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(data.as_deref().map(serde_json::from_str).transpose()?)
    }

    /// Treat the same case id and payload as a retry, never as a second report.
    pub fn add_review_case(
        &mut self,
        project: &str,
        mut input: CaseInput,
    ) -> Result<ReviewCase, EngineError> {
        input.label = input.label.trim().to_owned();
        if input.label.chars().count() > 160 || input.label.chars().any(char::is_control) {
            return Err(invalid("请用 160 字以内的单行说明，或留空。"));
        }
        if input.id.is_empty() || input.id.len() > 64 {
            return Err(invalid("请重新提交案例。"));
        }
        let case = ReviewCase {
            input,
            token: generate_ulid(),
            created_at: Utc::now().to_rfc3339(),
            resolved_at: None,
        };
        let added = self.index().conn().execute(
            "INSERT OR IGNORE INTO review_cases(project,id,token,data) VALUES(?1,?2,?3,?4)",
            params![
                project,
                case.input.id,
                case.token,
                serde_json::to_string(&case)?
            ],
        )?;
        if added == 1 {
            return Ok(case);
        }
        self.review_case(project, &case.input.id)?
            .filter(|c| c.input == case.input)
            .ok_or_else(stale)
    }
    pub fn set_case_resolved(
        &mut self,
        project: &str,
        id: &str,
        token: &str,
        resolved: bool,
    ) -> Result<(), EngineError> {
        let mut case = self
            .review_case(project, id)?
            .filter(|c| c.token == token)
            .ok_or_else(stale)?;
        case.resolved_at = resolved.then(|| Utc::now().to_rfc3339());
        case.token = generate_ulid();
        if self.index().conn().execute(
            "UPDATE review_cases SET resolved=?4,token=?5,data=?6
             WHERE project=?1 AND id=?2 AND token=?3",
            params![
                project,
                id,
                token,
                resolved,
                case.token,
                serde_json::to_string(&case)?
            ],
        )? == 0
        {
            return Err(stale());
        }
        Ok(())
    }
    pub fn delete_review_case(
        &mut self,
        project: &str,
        id: &str,
        token: &str,
    ) -> Result<(), EngineError> {
        if self.index().conn().execute(
            "DELETE FROM review_cases WHERE project=?1 AND id=?2 AND token=?3",
            params![project, id, token],
        )? == 0
        {
            return Err(stale());
        }
        Ok(())
    }
    pub fn clear_review_cases(&mut self, project: &str, token: &str) -> Result<(), EngineError> {
        let tx = self.index().conn().unchecked_transaction()?;
        if self.review_case_page(project, 0, 0)?.token != token {
            return Err(EngineError::ReviewConflict("案例已变化，请刷新后再清空。"));
        }
        tx.execute("DELETE FROM review_cases WHERE project=?1", [project])?;
        tx.commit()?;
        Ok(())
    }
}
