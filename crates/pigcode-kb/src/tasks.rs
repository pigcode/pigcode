//! A task is a Markdown checkbox, never a second copy of a note. Locations
//! are valid only for the source revision and content digest they came from.
use crate::ulid::{normalize_note_path, resolve_path_within_root};
use crate::{EngineError, KbEngine, NoteDetail, SnapshotReason, UpdateNoteRequest};
use rusqlite::{OptionalExtension, params, params_from_iter};

#[derive(Default, Debug, Clone)]
pub struct TaskQuery {
    pub query: String,
    pub checked: Option<bool>,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem {
    pub rel_path: String,
    pub revision: i64,
    pub content_sha256: String,
    pub label: String,
    pub checked: bool,
    /// Zero-based index in the Markdown document model.
    pub block_index: u32,
    /// One-based file line including frontmatter.
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPage {
    pub items: Vec<TaskItem>,
    /// Counts are after text filtering but before state filtering.
    pub total: u64,
    pub remaining: u64,
}

pub struct TaskEdit<'a> {
    pub rel_path: &'a str,
    pub block_index: u32,
    pub base_revision: i64,
    pub expected_sha256: &'a str,
    pub checked: bool,
    pub actor: &'a str,
}

impl<'a> TaskEdit<'a> {
    pub fn for_item(item: &'a TaskItem, checked: bool, actor: &'a str) -> Self {
        Self {
            rel_path: &item.rel_path,
            block_index: item.block_index,
            base_revision: item.revision,
            expected_sha256: &item.content_sha256,
            checked,
            actor,
        }
    }
}

impl KbEngine {
    /// Paginate in a deterministic source order; never open the whole library
    /// or issue a per-task note read just to build a checklist.
    pub fn tasks(&self, query: &TaskQuery) -> Result<TaskPage, EngineError> {
        let conn = self.index().conn();
        let terms = query
            .query
            .split_whitespace()
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        if terms.len() > 32 || query.query.len() > 4096 {
            return Err(EngineError::InvalidQuery("搜索词过长，请缩短后重试".into()));
        }
        let filter = " AND instr(t.search_text,?)>0".repeat(terms.len());
        let counts = format!(
            "SELECT COUNT(*),COUNT(*) FILTER (WHERE t.checked=0) FROM note_tasks t WHERE 1{filter}"
        );
        let (total, remaining) = conn
            .prepare_cached(&counts)?
            .query_row(params_from_iter(&terms), |row| {
                Ok((row.get::<_, i64>(0)? as u64, row.get::<_, i64>(1)? as u64))
            })?;
        let status = match query.checked {
            None => "",
            Some(false) => " AND t.checked=0",
            Some(true) => " AND t.checked=1",
        };
        let sql=format!("SELECT n.rel_path,n.revision,n.content_sha256,substr(t.label,1,320),t.checked,t.block_index,t.line
            FROM note_tasks t JOIN notes n ON n.note_key=t.note_key
            WHERE 1{filter}{status} ORDER BY n.rel_path,t.block_index LIMIT ? OFFSET ?");
        let limit = if query.limit == 0 {
            40
        } else {
            query.limit.min(100)
        };
        let mut stmt = conn.prepare_cached(&sql)?;
        let args = terms
            .into_iter()
            .chain([limit.to_string(), query.offset.to_string()]);
        let items = stmt
            .query_map(params_from_iter(args), |row| {
                Ok(TaskItem {
                    rel_path: row.get(0)?,
                    revision: row.get(1)?,
                    content_sha256: row.get(2)?,
                    label: row.get(3)?,
                    checked: row.get(4)?,
                    block_index: row.get(5)?,
                    line: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TaskPage {
            items,
            total,
            remaining,
        })
    }

    /// Verify the indexed block and source bytes before changing the one
    /// marker byte. The standard save path takes a snapshot and rechecks the
    /// original immediately before replacing it, preserving CRLF and YAML.
    pub fn set_task_checked(&mut self, change: TaskEdit<'_>) -> Result<NoteDetail, EngineError> {
        let rel = normalize_note_path(change.rel_path)?;
        let path = resolve_path_within_root(self.kb_root(), &rel)?;
        let (version, mut raw) = self.checked_note(
            &path,
            &rel,
            Some(change.base_revision),
            Some(change.expected_sha256),
        )?;
        let position=self.index().conn().query_row(
            "SELECT line,checkbox_column,checked FROM note_tasks WHERE note_key=?1 AND block_index=?2",
            params![version.note_key,change.block_index],
            |r|Ok((r.get::<_,u32>(0)? as usize,r.get::<_,u32>(1)? as usize,r.get::<_,bool>(2)?))).optional()?;
        let stale = || EngineError::InvalidQuery("待办位置已变化，请刷新后重试".into());
        let (line, col, checked) = position.ok_or_else(stale)?;
        let line_start = if line == 1 {
            0
        } else {
            raw.match_indices('\n')
                .nth(line.checked_sub(2).ok_or_else(stale)?)
                .ok_or_else(stale)?
                .0
                + 1
        };
        let start = line_start.checked_add(col).ok_or_else(stale)?;
        let marker = raw.get(start..start.saturating_add(3)).ok_or_else(stale)?;
        if !matches!((marker, checked), ("[ ]", false) | ("[x]" | "[X]", true)) {
            return Err(stale());
        }
        if checked == change.checked {
            return self.read_note(&rel);
        }
        raw.replace_range(start + 1..start + 2, if change.checked { "x" } else { " " });
        self.update_note_if_match(
            UpdateNoteRequest {
                rel_path: rel,
                base_revision: Some(change.base_revision),
                content: Some(raw),
                actor: change.actor.to_owned(),
                reason: Some(SnapshotReason::Manual),
                ..Default::default()
            },
            Some(change.expected_sha256),
        )
    }
}
