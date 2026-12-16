//! Persistence operations and atomic event projection for the `thread_items` table.

use pigcode_protocol::{PlanStepStatus, RunId, ThreadEvent, ThreadEventPayload, ThreadId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{StorageError, StorageHandle, i64_to_u64, map_sqlite_err, u64_to_i64};

/// Canonical item categories allowed by `thread_items.kind` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadItemKind {
    UserMessage,
    AssistantMessage,
    Command,
    FileChange,
    Tool,
    Subagent,
    Plan,
    Error,
    Interrupt,
}

impl ThreadItemKind {
    /// Returns the exact SQL string representation stored in `thread_items.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserMessage => "user_message",
            Self::AssistantMessage => "assistant_message",
            Self::Command => "command",
            Self::FileChange => "file_change",
            Self::Tool => "tool",
            Self::Subagent => "subagent",
            Self::Plan => "plan",
            Self::Error => "error",
            Self::Interrupt => "interrupt",
        }
    }

    /// Parses a SQL `thread_items.kind` value.
    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "user_message" => Ok(Self::UserMessage),
            "assistant_message" => Ok(Self::AssistantMessage),
            "command" => Ok(Self::Command),
            "file_change" => Ok(Self::FileChange),
            "tool" => Ok(Self::Tool),
            "subagent" => Ok(Self::Subagent),
            "plan" => Ok(Self::Plan),
            "error" => Ok(Self::Error),
            "interrupt" => Ok(Self::Interrupt),
            other => Err(StorageError::DataCorruption(format!(
                "unknown thread_items.kind value: {other}"
            ))),
        }
    }

    /// Classifies an agent tool name into `command`, `file_change`, or generic `tool`.
    #[must_use]
    pub fn classify_tool(tool_name: &str) -> Self {
        match tool_name.trim().to_ascii_lowercase().as_str() {
            "bash" | "shell" | "command" | "run_command" => Self::Command,
            "edit" | "write" | "multiedit" | "notebookedit" | "edit_file" | "write_file"
            | "apply_patch" => Self::FileChange,
            _ => Self::Tool,
        }
    }
}

/// Projected timeline item stored in `thread_items`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadItem {
    pub id: String,
    pub thread_id: ThreadId,
    pub position: i64,
    pub kind: ThreadItemKind,
    pub run_id: Option<RunId>,
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub agent_session_id: Option<String>,
    pub parent_tool_use_id: Option<String>,
    pub status: String,
    pub text: String,
    pub payload: Value,
    pub updated_seq: u64,
}

/// Optional agent attribution metadata propagated onto projected `thread_items`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemAttribution {
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub agent_session_id: Option<String>,
}

/// Deterministic `thread_items.id` for a tool execution pair (`tool-started` / `tool-completed`).
#[must_use]
pub fn tool_item_id(thread_id: &ThreadId, tool_id: &str) -> String {
    format!("item_tool_{}_{}", thread_id.0, tool_id)
}

/// Deterministic `thread_items.id` for a subagent execution pair (`subagent-started` / `subagent-completed`).
#[must_use]
pub fn subagent_item_id(thread_id: &ThreadId, tool_id: &str) -> String {
    format!("item_subagent_{}_{}", thread_id.0, tool_id)
}

/// Deterministic `thread_items.id` for a plan projection scoped to a run (or thread).
#[must_use]
pub fn plan_item_id(thread_id: &ThreadId, run_id: Option<&RunId>) -> String {
    match run_id {
        Some(run) => format!("item_plan_{}_{}", thread_id.0, run.0),
        None => format!("item_plan_{}", thread_id.0),
    }
}

fn row_to_item(row: &Row<'_>) -> Result<ThreadItem, StorageError> {
    let kind_raw: String = row.get(3)?;
    let payload_raw: String = row.get(11)?;
    let updated_seq_raw: i64 = row.get(12)?;
    let payload: Value = serde_json::from_str(&payload_raw)?;

    Ok(ThreadItem {
        id: row.get(0)?,
        thread_id: ThreadId(row.get(1)?),
        position: row.get(2)?,
        kind: ThreadItemKind::parse(&kind_raw)?,
        run_id: row.get::<_, Option<String>>(4)?.map(RunId),
        agent_id: row.get(5)?,
        instance_id: row.get(6)?,
        agent_session_id: row.get(7)?,
        parent_tool_use_id: row.get(8)?,
        status: row.get(9)?,
        text: row.get(10)?,
        payload,
        updated_seq: i64_to_u64(updated_seq_raw, "thread_items.updated_seq")?,
    })
}

fn next_position_in_tx(tx: &Transaction<'_>, thread_id: &ThreadId) -> Result<i64, StorageError> {
    let next: i64 = tx.query_row(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM thread_items WHERE thread_id = ?1",
        params![thread_id.0],
        |row| row.get(0),
    )?;
    Ok(next)
}

fn resolve_attribution_in_tx(
    tx: &Transaction<'_>,
    run_id: Option<&RunId>,
    explicit: &ItemAttribution,
) -> Result<ItemAttribution, StorageError> {
    if explicit.agent_id.is_some()
        && explicit.instance_id.is_some()
        && explicit.agent_session_id.is_some()
    {
        return Ok(explicit.clone());
    }
    let Some(run) = run_id else {
        return Ok(explicit.clone());
    };

    let row: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT r.agent_session_id, s.agent_id, s.instance_id
             FROM runs r
             LEFT JOIN agent_sessions s ON s.id = r.agent_session_id
             WHERE r.id = ?1",
            params![run.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let Some((session_id, agent_id, instance_id)) = row else {
        return Ok(explicit.clone());
    };

    Ok(ItemAttribution {
        agent_id: explicit.agent_id.clone().or(agent_id),
        instance_id: explicit.instance_id.clone().or(instance_id),
        agent_session_id: explicit.agent_session_id.clone().or(Some(session_id)),
    })
}

pub(crate) fn upsert_item_in_tx(
    tx: &Transaction<'_>,
    item: &ThreadItem,
) -> Result<ThreadItem, StorageError> {
    let payload_json = serde_json::to_string(&item.payload)?;
    let updated_seq = u64_to_i64(item.updated_seq, "thread_items.updated_seq")?;

    tx.execute(
        "INSERT INTO thread_items (
            id, thread_id, position, kind, run_id, agent_id, instance_id,
            agent_session_id, parent_tool_use_id, status, text, payload_json, updated_seq
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            run_id = COALESCE(excluded.run_id, thread_items.run_id),
            agent_id = COALESCE(excluded.agent_id, thread_items.agent_id),
            instance_id = COALESCE(excluded.instance_id, thread_items.instance_id),
            agent_session_id = COALESCE(excluded.agent_session_id, thread_items.agent_session_id),
            parent_tool_use_id = COALESCE(excluded.parent_tool_use_id, thread_items.parent_tool_use_id),
            status = excluded.status,
            text = excluded.text,
            payload_json = excluded.payload_json,
            updated_seq = excluded.updated_seq",
        params![
            item.id,
            item.thread_id.0,
            item.position,
            item.kind.as_str(),
            item.run_id.as_ref().map(|r| r.0.as_str()),
            item.agent_id,
            item.instance_id,
            item.agent_session_id,
            item.parent_tool_use_id,
            item.status,
            item.text,
            payload_json,
            updated_seq,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread_item"))?;

    get_item_conn(tx, &item.id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread_item",
        id: item.id.clone(),
    })
}

/// Atomically updates `thread_items` inside the same write transaction as `thread_events`.
pub(crate) fn project_event_in_tx(
    tx: &Transaction<'_>,
    event: &ThreadEvent,
    payload_value: &Value,
    attribution: &ItemAttribution,
) -> Result<Option<ThreadItem>, StorageError> {
    let resolved = resolve_attribution_in_tx(tx, event.run_id.as_ref(), attribution)?;

    match &event.payload {
        ThreadEventPayload::MessageUser {
            text, attachments, ..
        } => {
            let projected_text = if attachments.is_empty() {
                text.clone()
            } else {
                let tags = attachments
                    .iter()
                    .map(|att| format!("[Image: {}]", att.file_name))
                    .collect::<Vec<_>>()
                    .join(" ");
                if text.trim().is_empty() {
                    tags
                } else {
                    format!("{text}\n{tags}")
                }
            };
            let item = ThreadItem {
                id: format!("item_evt_{}", event.seq),
                thread_id: event.thread_id.clone(),
                position: next_position_in_tx(tx, &event.thread_id)?,
                kind: ThreadItemKind::UserMessage,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: "completed".to_owned(),
                text: projected_text,
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::MessageAssistant {
            text,
            parent_tool_use_id,
        } => {
            let item = ThreadItem {
                id: format!("item_evt_{}", event.seq),
                thread_id: event.thread_id.clone(),
                position: next_position_in_tx(tx, &event.thread_id)?,
                kind: ThreadItemKind::AssistantMessage,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: parent_tool_use_id.clone(),
                status: "completed".to_owned(),
                text: text.clone(),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::ToolStarted {
            tool_id,
            tool_name,
            summary,
            parent_tool_use_id,
            ..
        } => {
            let id = tool_item_id(&event.thread_id, tool_id);
            let existing = get_item_conn(tx, &id)?;
            let position = match existing {
                Some(ref prev) => prev.position,
                None => next_position_in_tx(tx, &event.thread_id)?,
            };
            let item = ThreadItem {
                id,
                thread_id: event.thread_id.clone(),
                position,
                kind: ThreadItemKind::classify_tool(tool_name),
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: parent_tool_use_id.clone(),
                status: "running".to_owned(),
                text: summary.clone().unwrap_or_else(|| tool_name.clone()),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::ToolCompleted {
            tool_id,
            tool_name,
            is_error,
            output,
            parent_tool_use_id,
        } => {
            let id = tool_item_id(&event.thread_id, tool_id);
            let existing = get_item_conn(tx, &id)?;
            let (position, fallback_text, kind) = match existing {
                Some(ref prev) => (prev.position, prev.text.clone(), prev.kind),
                None => (
                    next_position_in_tx(tx, &event.thread_id)?,
                    tool_name.clone(),
                    ThreadItemKind::classify_tool(tool_name),
                ),
            };
            let item = ThreadItem {
                id,
                thread_id: event.thread_id.clone(),
                position,
                kind,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: parent_tool_use_id.clone(),
                status: if *is_error {
                    "error".to_owned()
                } else {
                    "completed".to_owned()
                },
                text: output.clone().unwrap_or(fallback_text),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::SubagentStarted {
            tool_id,
            name,
            prompt,
            ..
        } => {
            let id = subagent_item_id(&event.thread_id, tool_id);
            let existing = get_item_conn(tx, &id)?;
            let position = match existing {
                Some(ref prev) => prev.position,
                None => next_position_in_tx(tx, &event.thread_id)?,
            };
            let text = name
                .clone()
                .or_else(|| prompt.clone())
                .unwrap_or_else(|| tool_id.clone());
            let item = ThreadItem {
                id,
                thread_id: event.thread_id.clone(),
                position,
                kind: ThreadItemKind::Subagent,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: "running".to_owned(),
                text,
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::SubagentCompleted {
            tool_id,
            is_error,
            summary,
            ..
        } => {
            let id = subagent_item_id(&event.thread_id, tool_id);
            let existing = get_item_conn(tx, &id)?;
            let (position, fallback_text) = match existing {
                Some(ref prev) => (prev.position, prev.text.clone()),
                None => (next_position_in_tx(tx, &event.thread_id)?, tool_id.clone()),
            };
            let item = ThreadItem {
                id,
                thread_id: event.thread_id.clone(),
                position,
                kind: ThreadItemKind::Subagent,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: if *is_error {
                    "error".to_owned()
                } else {
                    "completed".to_owned()
                },
                text: summary.clone().unwrap_or(fallback_text),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::PlanUpdated { steps } => {
            let id = plan_item_id(&event.thread_id, event.run_id.as_ref());
            let existing = get_item_conn(tx, &id)?;
            let position = match existing {
                Some(ref prev) => prev.position,
                None => next_position_in_tx(tx, &event.thread_id)?,
            };
            let all_finished = !steps.is_empty()
                && steps.iter().all(|step| {
                    matches!(
                        step.status,
                        PlanStepStatus::Completed | PlanStepStatus::Skipped
                    )
                });
            let text = steps
                .iter()
                .map(|step| {
                    let badge = match step.status {
                        PlanStepStatus::Pending => "pending",
                        PlanStepStatus::InProgress => "in-progress",
                        PlanStepStatus::Completed => "completed",
                        PlanStepStatus::Skipped => "skipped",
                    };
                    format!("[{badge}] {}", step.title)
                })
                .collect::<Vec<_>>()
                .join("\n");
            let item = ThreadItem {
                id,
                thread_id: event.thread_id.clone(),
                position,
                kind: ThreadItemKind::Plan,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: if all_finished {
                    "completed".to_owned()
                } else {
                    "in_progress".to_owned()
                },
                text,
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::RunFailed { message, .. } => {
            let item = ThreadItem {
                id: format!("item_evt_{}", event.seq),
                thread_id: event.thread_id.clone(),
                position: next_position_in_tx(tx, &event.thread_id)?,
                kind: ThreadItemKind::Error,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: "failed".to_owned(),
                text: message.clone(),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::RunInterrupted { reason } => {
            let item = ThreadItem {
                id: format!("item_evt_{}", event.seq),
                thread_id: event.thread_id.clone(),
                position: next_position_in_tx(tx, &event.thread_id)?,
                kind: ThreadItemKind::Interrupt,
                run_id: event.run_id.clone(),
                agent_id: resolved.agent_id,
                instance_id: resolved.instance_id,
                agent_session_id: resolved.agent_session_id,
                parent_tool_use_id: None,
                status: "interrupted".to_owned(),
                text: reason.clone().unwrap_or_else(|| "interrupted".to_owned()),
                payload: payload_value.clone(),
                updated_seq: event.seq,
            };
            Ok(Some(upsert_item_in_tx(tx, &item)?))
        }
        ThreadEventPayload::RunQueued { .. }
        | ThreadEventPayload::RunStarted { .. }
        | ThreadEventPayload::RunCompleted { .. }
        | ThreadEventPayload::Reasoning { .. }
        | ThreadEventPayload::ApprovalRequested { .. }
        | ThreadEventPayload::ApprovalResolved { .. }
        | ThreadEventPayload::QuestionRequested { .. }
        | ThreadEventPayload::QuestionAnswered { .. }
        | ThreadEventPayload::CheckpointCreated { .. }
        | ThreadEventPayload::Notice { .. }
        | ThreadEventPayload::Unknown => Ok(None),
    }
}

pub(crate) fn get_item_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<ThreadItem>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, position, kind, run_id, agent_id, instance_id,
                agent_session_id, parent_tool_use_id, status, text, payload_json, updated_seq
         FROM thread_items
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_item(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_items_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    from_position: Option<i64>,
    to_position: Option<i64>,
) -> Result<Vec<ThreadItem>, StorageError> {
    let mut sql = String::from(
        "SELECT id, thread_id, position, kind, run_id, agent_id, instance_id,
                agent_session_id, parent_tool_use_id, status, text, payload_json, updated_seq
         FROM thread_items
         WHERE thread_id = ?",
    );
    let mut bind_vals = vec![rusqlite::types::Value::Text(thread_id.0.clone())];
    if let Some(from) = from_position {
        sql.push_str(" AND position >= ?");
        bind_vals.push(rusqlite::types::Value::Integer(from));
    }
    if let Some(to) = to_position {
        sql.push_str(" AND position <= ?");
        bind_vals.push(rusqlite::types::Value::Integer(to));
    }
    sql.push_str(" ORDER BY position ASC, id ASC");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_vals))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_item(row)?);
    }
    Ok(out)
}

/// The subset of a timeline entry needed by the excerpt editor. Avoid
/// decoding arbitrary tool/attachment payloads for every template change.
pub(crate) struct ExcerptItem {
    pub position: i64,
    pub kind: ThreadItemKind,
    pub run_id: Option<RunId>,
    pub text: String,
    pub updated_seq: u64,
}

impl StorageHandle {
    pub(crate) async fn excerpt_items(
        &self,
        thread: ThreadId,
        run: Option<RunId>,
    ) -> Result<Vec<ExcerptItem>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT position,kind,run_id,text,updated_seq FROM thread_items
                 WHERE thread_id = ?1 AND (?2 IS NULL OR run_id = ?2)
                   AND parent_tool_use_id IS NULL
                   AND kind IN ('user_message','assistant_message','file_change')
                 ORDER BY position, id",
            )?;
            let mut rows = stmt.query(params![thread.0, run.map(|r| r.0)])?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                let text: String = row.get(3)?;
                if !text.trim().is_empty() {
                    items.push(ExcerptItem {
                        position: row.get(0)?,
                        kind: ThreadItemKind::parse(&row.get::<_, String>(1)?)?,
                        run_id: row.get::<_, Option<String>>(2)?.map(RunId),
                        text,
                        updated_seq: i64_to_u64(row.get(4)?, "thread_items.updated_seq")?,
                    });
                }
            }
            Ok(items)
        })
        .await
    }

    /// Fetches a single projected timeline item by ID.
    pub async fn get_thread_item(&self, id: String) -> Result<Option<ThreadItem>, StorageError> {
        self.run(move |conn| get_item_conn(conn, &id)).await
    }

    /// Lists all projected timeline items for a thread ordered by `position ASC`.
    pub async fn list_thread_items(
        &self,
        thread_id: ThreadId,
    ) -> Result<Vec<ThreadItem>, StorageError> {
        self.run(move |conn| list_items_conn(conn, &thread_id, None, None))
            .await
    }

    /// Lists projected timeline items for a thread within an inclusive `position` range.
    pub async fn list_thread_items_range(
        &self,
        thread_id: ThreadId,
        from_position: Option<i64>,
        to_position: Option<i64>,
    ) -> Result<Vec<ThreadItem>, StorageError> {
        self.run(move |conn| list_items_conn(conn, &thread_id, from_position, to_position))
            .await
    }

    /// Explicitly upserts a projected timeline item inside an `IMMEDIATE` transaction.
    pub async fn upsert_thread_item(&self, item: ThreadItem) -> Result<ThreadItem, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let saved = upsert_item_in_tx(&tx, &item)?;
            tx.commit()?;
            Ok(saved)
        })
        .await
    }
}
