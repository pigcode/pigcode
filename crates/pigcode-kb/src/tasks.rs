//! A task is a Markdown checkbox, never a second copy of a note. Locations
//! are valid only for the source revision and content digest they came from.
use crate::ulid::{normalize_note_path, resolve_path_within_root};
use crate::{EngineError, KbEngine, NoteDetail, SnapshotReason, UpdateNoteRequest};
use rusqlite::{OptionalExtension, params, params_from_iter};

#[derive(Default, Debug, Clone)]
pub struct TaskQuery {
    pub query: String,
    /// Local date supplied by the viewing device. Never infer it from the host.
    pub today: Option<String>,
    pub due: Option<String>,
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
    pub due_date: Option<String>,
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
    pub due_today: u64,
    pub overdue: u64,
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
        if query.query.len() > 4096 {
            return Err(EngineError::InvalidQuery("搜索词过长，请缩短后重试".into()));
        }
        let (filter, terms) = task_filter(&query.query)?;
        let today = query.today.as_deref().unwrap_or_default();
        if (query.today.is_some() || query.due.is_some()) && !valid_task_date(today) {
            return Err(EngineError::InvalidQuery("请提供有效的本地日期".into()));
        }
        let counts = format!(
            "SELECT COUNT(*),COUNT(*) FILTER (WHERE t.checked=0),
                    COUNT(*) FILTER (WHERE t.checked=0 AND t.due_date=?),
                    COUNT(*) FILTER (WHERE t.checked=0 AND t.due_date<?)
             FROM note_tasks t WHERE 1{filter}"
        );
        let args = [today, today]
            .into_iter()
            .chain(terms.iter().map(String::as_str));
        let (total, remaining, due_today, overdue) =
            conn.prepare_cached(&counts)?
                .query_row(params_from_iter(args), |row| {
                    Ok((
                        row.get::<_, i64>(0)? as u64,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)? as u64,
                        row.get::<_, i64>(3)? as u64,
                    ))
                })?;
        let mut terms = terms;
        let status = match query.due.as_deref() {
            Some("today") => {
                terms.push(today.to_owned());
                " AND t.checked=0 AND t.due_date=?"
            }
            Some("overdue") => {
                terms.push(today.to_owned());
                " AND t.checked=0 AND t.due_date<?"
            }
            Some(_) => return Err(EngineError::InvalidQuery("未知的到期筛选条件".into())),
            None => match query.checked {
                None => "",
                Some(false) => " AND t.checked=0",
                Some(true) => " AND t.checked=1",
            },
        };
        let sql=format!("SELECT n.rel_path,n.revision,n.content_sha256,substr(t.label,1,320),t.checked,t.block_index,t.line,t.due_date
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
                    due_date: row.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(TaskPage {
            items,
            total,
            remaining,
            due_today,
            overdue,
        })
    }

    /// Verify the indexed block and source bytes before changing the one
    /// marker byte. The standard save path takes a snapshot and rechecks the
    /// original immediately before replacing it, preserving CRLF and YAML.
    pub fn set_task_checked(&mut self, change: TaskEdit<'_>) -> Result<NoteDetail, EngineError> {
        self.edit_task(change, TaskOperation::Toggle)
    }
    /// For a due-date edit, checked is the expected original state.
    pub fn set_task_due(
        &mut self,
        change: TaskEdit<'_>,
        due: Option<&str>,
    ) -> Result<NoteDetail, EngineError> {
        if due.is_some_and(|d| !valid_task_date(d)) {
            return Err(EngineError::InvalidQuery(
                "请使用有效日期，如 2026-12-15".into(),
            ));
        }
        self.edit_task(change, TaskOperation::Deadline(due))
    }

    fn edit_task(
        &mut self,
        change: TaskEdit<'_>,
        operation: TaskOperation<'_>,
    ) -> Result<NoteDetail, EngineError> {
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
        match operation {
            TaskOperation::Toggle => {
                if checked == change.checked {
                    return self.read_note(&rel);
                }
                raw.replace_range(start + 1..start + 2, if change.checked { "x" } else { " " });
            }
            TaskOperation::Deadline(date) => {
                if checked != change.checked {
                    return Err(stale());
                }
                let from = start + 3;
                let end = raw[from..]
                    .find(['\r', '\n'])
                    .map_or(raw.len(), |n| from + n);
                let line = &raw[from..end];
                let replacement = with_task_date(line, date);
                if replacement == line {
                    return self.read_note(&rel);
                }
                raw.replace_range(from..end, &replacement);
            }
        }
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

/// search_text starts with the normalized source path, a newline, then
/// the checkbox text. A path prefix must never match text in the checkbox.
fn task_filter(query: &str) -> Result<(String, Vec<String>), EngineError> {
    let mut clauses = String::new();
    let mut terms = Vec::new();
    let mut rest = query.trim();
    while !rest.is_empty() {
        if terms.len() >= 32 {
            return Err(EngineError::InvalidQuery("搜索词过多，请缩短后重试".into()));
        }
        let source = rest.strip_prefix("path:");
        let (token, next) = if let Some(quoted) = source.and_then(|s| s.strip_prefix('"')) {
            quoted.split_once('"').unwrap_or((quoted, ""))
        } else {
            let value = source.unwrap_or(rest);
            value.split_once(char::is_whitespace).unwrap_or((value, ""))
        };
        rest = next.trim_start();
        if token.is_empty() {
            continue;
        }
        clauses.push_str(if source.is_some() {
            " AND instr(t.search_text,?)=1"
        } else {
            " AND instr(t.search_text,?)>0"
        });
        terms.push(token.to_lowercase());
    }
    Ok((clauses, terms))
}

enum TaskOperation<'a> {
    Toggle,
    Deadline(Option<&'a str>),
}

pub fn valid_task_date(s: &str) -> bool {
    s.len() == 10
        && s.is_ascii()
        && !s.starts_with("0000")
        && s.bytes().enumerate().all(|(i, c)| match i {
            4 | 7 => c == b'-',
            _ => c.is_ascii_digit(),
        })
        && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// Only a complete date marker at the end of a task is metadata.
pub fn split_deadline(text: &str) -> (&str, Option<&str>) {
    if let Some((label, date)) = text.rsplit_once("📅 ")
        && (label.is_empty() || label.ends_with(char::is_whitespace))
        && valid_task_date(date)
    {
        (label.trim_end(), Some(date))
    } else {
        (text, None)
    }
}

/// Rewrite just the deadline. Keep Markdown hard breaks, anchors, indentation,
/// links, comments and any other text byte-for-byte intact.
pub fn with_task_date(line: &str, date: Option<&str>) -> String {
    let body =
        crate::parser::split_trailing_block_id(line).map_or(line.trim_end(), |(text, _)| text);
    let (_, old) = split_deadline(body);
    if old == date {
        return line.to_owned();
    }
    let mut output = line.to_owned();
    if let Some(previous) = old {
        let start = body.len() - previous.len();
        if let Some(next) = date {
            output.replace_range(start..body.len(), next);
        } else {
            let marker = start - "📅 ".len();
            let prefix = usize::from(body[..marker].ends_with(' '));
            output.replace_range(marker - prefix..body.len(), "");
        }
    } else if let Some(next) = date {
        output.insert_str(body.len(), &format!(" 📅 {next}"));
    }
    output
}
