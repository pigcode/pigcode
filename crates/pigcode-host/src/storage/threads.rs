//! Persistence operations for the `threads` table, `read_seq` unread tracking, and summary hydration.

use std::collections::{HashMap, HashSet};

use pigcode_protocol::{
    AttachmentId, CheckpointId, CheckpointPhase, HostId, PendingRequestKind, PermissionMode,
    ProjectId, RequestId, RunId, ThreadEventPayload, ThreadId, ThreadStatus, ThreadSummary,
    WorktreeId,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::events::{NewThreadEvent, append_event_in_tx};
use super::items::ItemAttribution;
use super::sessions::supersede_pending_handoffs_conn;
use super::{
    StorageError, StorageHandle, bool_to_i64, decode_cursor, encode_cursor, i64_to_bool,
    i64_to_u64, map_sqlite_err, now_utc_iso8601, pending_request_kind_from_str,
    permission_mode_from_str, permission_mode_to_str, run_status_from_str, u64_to_i64,
};

/// Default page size for [`StorageHandle::list_threads`].
pub const DEFAULT_THREAD_LIST_LIMIT: u32 = 100;

/// Maximum page size for [`StorageHandle::list_threads`].
pub const MAX_THREAD_LIST_LIMIT: u32 = 500;

/// Full hydrated thread record backed by `threads` + live `latest_seq`, `status`, and `pending_kind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRecord {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub parent_thread_id: Option<ThreadId>,
    /// Populated ONLY when this thread is a host-delegated subagent child recorded in
    /// `delegated_tasks` (never set for `thread.fork` branches or Bot child threads).
    pub delegated_parent_thread_id: Option<ThreadId>,
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub last_agent_id: Option<String>,
    pub last_instance_id: Option<String>,
    pub last_model_id: Option<String>,
    pub observed_model_id: Option<String>,
    pub observed_model_run_id: Option<RunId>,
    pub permission_mode: PermissionMode,
    pub plan_mode: bool,
    pub pinned: bool,
    pub last_run_id: Option<RunId>,
    pub read_seq: u64,
    pub read_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    pub latest_seq: u64,
    pub status: ThreadStatus,
    pub pending_kind: Option<PendingRequestKind>,
}

impl ThreadRecord {
    /// Returns whether the thread currently has unread events (`latest_seq > read_seq`).
    #[must_use]
    pub const fn is_unread(&self) -> bool {
        self.latest_seq > self.read_seq
    }

    /// Returns whether the thread is archived.
    #[must_use]
    pub const fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    /// Projects this database record into the canonical wire [`ThreadSummary`].
    #[must_use]
    pub fn into_summary(self, host_id: HostId) -> ThreadSummary {
        let unread = self.is_unread();
        let archived = self.is_archived();
        ThreadSummary {
            id: self.id,
            host_id,
            project_id: self.project_id,
            parent_thread_id: self.delegated_parent_thread_id,
            title: self.title,
            status: self.status,
            pinned: self.pinned,
            archived,
            unread,
            read_seq: self.read_seq,
            latest_seq: self.latest_seq,
            default_agent_id: self.default_agent_id,
            default_instance_id: self.default_instance_id,
            last_agent_id: self.last_agent_id,
            last_model_id: self.last_model_id,
            observed_model_id: self.observed_model_id,
            observed_model_run_id: self.observed_model_run_id,
            permission_mode: self.permission_mode,
            plan_mode: self.plan_mode,
            last_run_id: self.last_run_id,
            worktree_id: self.worktree_id,
            pending_kind: self.pending_kind,
            updated_at: self.updated_at,
        }
    }
}

/// Input payload for creating a new thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    pub id: Option<ThreadId>,
    pub project_id: ProjectId,
    pub parent_thread_id: Option<ThreadId>,
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub permission_mode: PermissionMode,
    pub plan_mode: bool,
    pub pinned: bool,
    pub created_at: Option<String>,
}

/// Partial update patch for an existing thread (`threads`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadPatch {
    pub title: Option<String>,
    pub worktree_id: Option<Option<WorktreeId>>,
    pub default_agent_id: Option<String>,
    pub default_instance_id: Option<Option<String>>,
    pub last_agent_id: Option<Option<String>>,
    pub last_instance_id: Option<Option<String>>,
    pub last_model_id: Option<Option<String>>,
    pub observed_model_id: Option<Option<String>>,
    pub observed_model_run_id: Option<Option<RunId>>,
    pub permission_mode: Option<PermissionMode>,
    pub plan_mode: Option<bool>,
    pub pinned: Option<bool>,
    pub archived: Option<bool>,
    /// Explicit read watermark update (clamped to `[0, latest_seq]`).
    pub read_seq: Option<u64>,
}

/// Filter and pagination options for [`StorageHandle::list_threads`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadListQuery {
    pub host_id: HostId,
    pub project_id: Option<ProjectId>,
    pub include_archived: bool,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

impl Default for ThreadListQuery {
    fn default() -> Self {
        Self {
            host_id: HostId("local".to_owned()),
            project_id: None,
            include_archived: false,
            cursor: None,
            limit: None,
        }
    }
}

/// Paginated thread list response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadPage {
    pub threads: Vec<ThreadSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ThreadCursor {
    pinned: bool,
    updated_at: String,
    id: String,
}

const THREAD_SELECT_COLUMNS: &str = "
    t.id,
    t.project_id,
    t.parent_thread_id,
    t.worktree_id,
    t.title,
    t.default_agent_id,
    t.default_instance_id,
    t.last_agent_id,
    t.last_instance_id,
    t.last_model_id,
    t.permission_mode,
    t.plan_mode,
    t.pinned,
    t.last_run_id,
    t.read_seq,
    t.read_at,
    t.created_at,
    t.updated_at,
    t.archived_at,
    COALESCE((SELECT MAX(e.seq) FROM thread_events e WHERE e.thread_id = t.id), 0) AS latest_seq,
    COALESCE(
        (SELECT r.status FROM runs r WHERE r.id = t.last_run_id),
        (SELECT r.status FROM runs r WHERE r.thread_id = t.id ORDER BY r.started_at DESC, r.rowid DESC LIMIT 1)
    ) AS latest_run_status,
    (SELECT p.kind FROM pending_requests p WHERE p.thread_id = t.id AND p.status = 'pending' ORDER BY p.created_at DESC, p.rowid DESC LIMIT 1) AS pending_kind,
    (SELECT dt.parent_thread_id FROM delegated_tasks dt WHERE dt.child_thread_id = t.id LIMIT 1) AS delegated_parent_thread_id,
    t.observed_model_id,
    t.observed_model_run_id
";

fn row_to_thread_record(row: &Row<'_>) -> Result<ThreadRecord, StorageError> {
    let permission_raw: String = row.get(10)?;
    let plan_mode_raw: i64 = row.get(11)?;
    let pinned_raw: i64 = row.get(12)?;
    let read_seq_raw: i64 = row.get(14)?;
    let latest_seq_raw: i64 = row.get(19)?;
    let latest_run_status_raw: Option<String> = row.get(20)?;
    let pending_kind_raw: Option<String> = row.get(21)?;
    let delegated_parent_thread_id = row.get::<_, Option<String>>(22)?.map(ThreadId);
    let observed_model_id: Option<String> = row.get(23)?;
    let observed_model_run_id = row.get::<_, Option<String>>(24)?.map(RunId);

    let status = match latest_run_status_raw {
        Some(raw) => run_status_from_str(&raw)?.to_thread_status(),
        None => ThreadStatus::Idle,
    };
    let pending_kind = pending_kind_raw
        .as_deref()
        .map(pending_request_kind_from_str)
        .transpose()?;

    Ok(ThreadRecord {
        id: ThreadId(row.get(0)?),
        project_id: ProjectId(row.get(1)?),
        parent_thread_id: row.get::<_, Option<String>>(2)?.map(ThreadId),
        delegated_parent_thread_id,
        worktree_id: row.get::<_, Option<String>>(3)?.map(WorktreeId),
        title: row.get(4)?,
        default_agent_id: row.get(5)?,
        default_instance_id: row.get(6)?,
        last_agent_id: row.get(7)?,
        last_instance_id: row.get(8)?,
        last_model_id: row.get(9)?,
        observed_model_id,
        observed_model_run_id,
        permission_mode: permission_mode_from_str(&permission_raw)?,
        plan_mode: i64_to_bool(plan_mode_raw, "threads.plan_mode")?,
        pinned: i64_to_bool(pinned_raw, "threads.pinned")?,
        last_run_id: row.get::<_, Option<String>>(13)?.map(RunId),
        read_seq: i64_to_u64(read_seq_raw, "threads.read_seq")?,
        read_at: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        archived_at: row.get(18)?,
        latest_seq: i64_to_u64(latest_seq_raw, "thread_events.latest_seq")?,
        status,
        pending_kind,
    })
}

pub(crate) fn get_thread_conn(
    conn: &Connection,
    id: &ThreadId,
) -> Result<Option<ThreadRecord>, StorageError> {
    let sql = format!("SELECT {THREAD_SELECT_COLUMNS} FROM threads t WHERE t.id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_thread_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn ensure_thread_exists_conn(
    conn: &Connection,
    id: &ThreadId,
) -> Result<(), StorageError> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM threads WHERE id = ?1",
            params![id.0],
            |row| row.get(0),
        )
        .ok();
    if exists.is_none() {
        return Err(StorageError::NotFound {
            entity: "thread",
            id: id.0.clone(),
        });
    }
    Ok(())
}

pub(crate) fn create_thread_conn(
    conn: &Connection,
    input: NewThread,
) -> Result<ThreadRecord, StorageError> {
    if input.default_agent_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "thread default_agent_id must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| ThreadId(format!("th_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);

    conn.execute(
        "INSERT INTO threads (
            id, project_id, parent_thread_id, worktree_id, title,
            default_agent_id, default_instance_id, last_agent_id, last_instance_id, last_model_id,
            permission_mode, plan_mode, pinned, last_run_id, read_seq, read_at,
            created_at, updated_at, archived_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, NULL, NULL, NULL,
            ?8, ?9, ?10, NULL, 0, NULL,
            ?11, ?11, NULL
         )",
        params![
            id.0,
            input.project_id.0,
            input.parent_thread_id.as_ref().map(|p| p.0.as_str()),
            input.worktree_id.as_ref().map(|w| w.0.as_str()),
            input.title,
            input.default_agent_id,
            input.default_instance_id,
            permission_mode_to_str(input.permission_mode),
            bool_to_i64(input.plan_mode),
            bool_to_i64(input.pinned),
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    get_thread_conn(conn, &id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: id.0,
    })
}

pub(crate) fn list_threads_conn(
    conn: &Connection,
    query: ThreadListQuery,
) -> Result<ThreadPage, StorageError> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_THREAD_LIST_LIMIT)
        .clamp(1, MAX_THREAD_LIST_LIMIT) as usize;
    let fetch_limit = (limit + 1) as i64;
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_cursor::<ThreadCursor>)
        .transpose()?;

    let mut sql =
        format!("SELECT {THREAD_SELECT_COLUMNS} FROM threads t WHERE t.thread_kind = 'user'");
    let mut param_values: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(project_id) = &query.project_id {
        sql.push_str(" AND t.project_id = ?");
        param_values.push(rusqlite::types::Value::Text(project_id.0.clone()));
    }
    if !query.include_archived {
        sql.push_str(" AND t.archived_at IS NULL");
    }
    if let Some(cur) = cursor {
        let pinned_int = bool_to_i64(cur.pinned);
        sql.push_str(
            " AND (t.pinned < ? \
             OR (t.pinned = ? AND t.updated_at < ?) \
             OR (t.pinned = ? AND t.updated_at = ? AND t.id < ?))",
        );
        param_values.push(rusqlite::types::Value::Integer(pinned_int));
        param_values.push(rusqlite::types::Value::Integer(pinned_int));
        param_values.push(rusqlite::types::Value::Text(cur.updated_at.clone()));
        param_values.push(rusqlite::types::Value::Integer(pinned_int));
        param_values.push(rusqlite::types::Value::Text(cur.updated_at));
        param_values.push(rusqlite::types::Value::Text(cur.id));
    }

    sql.push_str(" ORDER BY t.pinned DESC, t.updated_at DESC, t.id DESC LIMIT ?");
    param_values.push(rusqlite::types::Value::Integer(fetch_limit));

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(param_values))?;
    let mut records = Vec::with_capacity(limit + 1);
    while let Some(row) = rows.next()? {
        records.push(row_to_thread_record(row)?);
    }

    let has_more = records.len() > limit;
    if has_more {
        records.truncate(limit);
    }

    let next_cursor = if has_more {
        records
            .last()
            .map(|last| {
                encode_cursor(&ThreadCursor {
                    pinned: last.pinned,
                    updated_at: last.updated_at.clone(),
                    id: last.id.0.clone(),
                })
            })
            .transpose()?
    } else {
        None
    };

    let host_id = query.host_id;
    let threads = records
        .into_iter()
        .map(|rec| rec.into_summary(host_id.clone()))
        .collect();

    Ok(ThreadPage {
        threads,
        next_cursor,
    })
}

pub(crate) fn update_thread_in_tx(
    tx: &Transaction<'_>,
    id: &ThreadId,
    patch: ThreadPatch,
) -> Result<ThreadRecord, StorageError> {
    let existing = get_thread_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: id.0.clone(),
    })?;

    let now = now_utc_iso8601();
    if patch.title.is_some() || patch.archived == Some(true) {
        let permanent: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bots WHERE home_thread_id=?1)",
            [&id.0],
            |row| row.get(0),
        )?;
        if permanent {
            return Err(StorageError::InvalidInput(
                "助手主对话常驻，名称跟随助手。".into(),
            ));
        }
        if patch.title.is_some() {
            tx.execute("UPDATE threads SET bot_title_source='user' WHERE id=?1 AND thread_kind='bot-side-task'", [&id.0])?;
        }
    }
    let title = patch.title.unwrap_or_else(|| existing.title.clone());
    let worktree_id = patch
        .worktree_id
        .unwrap_or_else(|| existing.worktree_id.clone());
    let default_agent_id = patch
        .default_agent_id
        .unwrap_or_else(|| existing.default_agent_id.clone());
    let default_instance_id = patch
        .default_instance_id
        .unwrap_or_else(|| existing.default_instance_id.clone());
    let last_agent_id = patch
        .last_agent_id
        .unwrap_or_else(|| existing.last_agent_id.clone());
    let last_instance_id = patch
        .last_instance_id
        .unwrap_or_else(|| existing.last_instance_id.clone());
    let last_model_id = patch
        .last_model_id
        .unwrap_or_else(|| existing.last_model_id.clone());
    let observed_model_id = patch
        .observed_model_id
        .unwrap_or_else(|| existing.observed_model_id.clone());
    let observed_model_run_id = patch
        .observed_model_run_id
        .unwrap_or_else(|| existing.observed_model_run_id.clone());
    let permission_mode = patch.permission_mode.unwrap_or(existing.permission_mode);
    let plan_mode = patch.plan_mode.unwrap_or(existing.plan_mode);
    let pinned = patch.pinned.unwrap_or(existing.pinned);
    let archived_at = match patch.archived {
        Some(true) => existing.archived_at.clone().or_else(|| Some(now.clone())),
        Some(false) => None,
        None => existing.archived_at.clone(),
    };

    // Clamp requested read_seq into [0, latest_seq] so future events are never pre-marked read.
    let (read_seq, read_at) = match patch.read_seq {
        Some(requested) => {
            let effective = requested.min(existing.latest_seq);
            (effective, Some(now.clone()))
        }
        None => (existing.read_seq, existing.read_at.clone()),
    };

    // Pure read-watermark updates do not bump updated_at ordering unless another metadata field changed.
    let metadata_changed = title != existing.title
        || worktree_id != existing.worktree_id
        || default_agent_id != existing.default_agent_id
        || default_instance_id != existing.default_instance_id
        || last_agent_id != existing.last_agent_id
        || last_instance_id != existing.last_instance_id
        || last_model_id != existing.last_model_id
        || observed_model_id != existing.observed_model_id
        || observed_model_run_id != existing.observed_model_run_id
        || permission_mode != existing.permission_mode
        || plan_mode != existing.plan_mode
        || pinned != existing.pinned
        || archived_at != existing.archived_at;
    let updated_at = if metadata_changed {
        now
    } else {
        existing.updated_at.clone()
    };

    tx.execute(
        "UPDATE threads
         SET title = ?1,
             worktree_id = ?2,
             default_agent_id = ?3,
             default_instance_id = ?4,
             last_agent_id = ?5,
             last_instance_id = ?6,
             last_model_id = ?7,
             observed_model_id = ?8,
             observed_model_run_id = ?9,
             permission_mode = ?10,
             plan_mode = ?11,
             pinned = ?12,
             read_seq = ?13,
             read_at = ?14,
             updated_at = ?15,
             archived_at = ?16
         WHERE id = ?17",
        params![
            title,
            worktree_id.as_ref().map(|w| w.0.as_str()),
            default_agent_id,
            default_instance_id,
            last_agent_id,
            last_instance_id,
            last_model_id,
            observed_model_id,
            observed_model_run_id.as_ref().map(|r| r.0.as_str()),
            permission_mode_to_str(permission_mode),
            bool_to_i64(plan_mode),
            bool_to_i64(pinned),
            u64_to_i64(read_seq, "threads.read_seq")?,
            read_at,
            updated_at,
            archived_at,
            id.0,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    get_thread_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: id.0.clone(),
    })
}

pub(crate) fn advance_read_seq_in_tx(
    tx: &Transaction<'_>,
    id: &ThreadId,
    read_seq: u64,
) -> Result<ThreadRecord, StorageError> {
    let existing = get_thread_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: id.0.clone(),
    })?;
    let clamped = read_seq.min(existing.latest_seq);
    let next_seq = existing.read_seq.max(clamped);
    let now = now_utc_iso8601();

    tx.execute(
        "UPDATE threads SET read_seq = ?1, read_at = ?2 WHERE id = ?3",
        params![u64_to_i64(next_seq, "threads.read_seq")?, now, id.0],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    get_thread_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: id.0.clone(),
    })
}

pub(crate) fn unread_event_count_conn(
    conn: &Connection,
    id: &ThreadId,
) -> Result<u64, StorageError> {
    ensure_thread_exists_conn(conn, id)?;
    let count: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM thread_events e
         JOIN threads t ON t.id = e.thread_id
         WHERE e.thread_id = ?1 AND e.seq > t.read_seq",
        params![id.0],
        |row| row.get(0),
    )?;
    i64_to_u64(count, "unread_event_count")
}

pub(crate) fn list_child_threads_conn(
    conn: &Connection,
    parent_thread_id: &ThreadId,
) -> Result<Vec<ThreadRecord>, StorageError> {
    let sql = format!(
        "SELECT {THREAD_SELECT_COLUMNS}
         FROM threads t
         WHERE t.parent_thread_id = ?1
         ORDER BY t.created_at ASC, t.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![parent_thread_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_thread_record(row)?);
    }
    Ok(out)
}

/// Summary of an atomic `thread.rewind` database truncation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindThreadOutcome {
    pub removed_events: u64,
    pub latest_seq: u64,
    /// `(agent_id, host_session_id)` pairs that were transitioned to `stopped` and should be
    /// best-effort disposed on live adapters.
    pub stopped_sessions: Vec<(String, String)>,
    pub remaining_event_count: u64,
}

pub(crate) fn delete_thread_conn(conn: &Connection, id: &ThreadId) -> Result<bool, StorageError> {
    conn.execute(
        "DELETE FROM bot_items
         WHERE thread_id = ?1
           AND EXISTS (SELECT 1 FROM threads t WHERE t.id = ?1 AND t.thread_kind = 'bot-channel')",
        params![id.0],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item"))?;
    let affected = conn
        .execute("DELETE FROM threads WHERE id = ?1", params![id.0])
        .map_err(|err| map_sqlite_err(err, "thread"))?;
    Ok(affected > 0)
}

pub(crate) fn find_first_baseline_checkpoint_from_seq_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    before_seq: u64,
) -> Result<Option<CheckpointId>, StorageError> {
    ensure_thread_exists_conn(conn, thread_id)?;
    let before_i64 = u64_to_i64(before_seq, "before_seq")?;
    let mut stmt = conn.prepare(
        "SELECT payload_json
         FROM thread_events
         WHERE thread_id = ?1 AND seq >= ?2 AND kind = 'checkpoint-created'
         ORDER BY seq ASC",
    )?;
    let mut rows = stmt.query(params![thread_id.0, before_i64])?;
    while let Some(row) = rows.next()? {
        let payload_json: String = row.get(0)?;
        if let Ok(ThreadEventPayload::CheckpointCreated {
            checkpoint_id,
            phase: CheckpointPhase::Baseline,
            ..
        }) = serde_json::from_str::<ThreadEventPayload>(&payload_json)
        {
            return Ok(Some(checkpoint_id));
        }
    }
    Ok(None)
}

pub(crate) fn stop_all_agent_sessions_in_tx(
    tx: &Transaction<'_>,
    thread_id: &ThreadId,
) -> Result<Vec<(String, String)>, StorageError> {
    let mut stopped = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT agent_id, id
             FROM agent_sessions
             WHERE thread_id = ?1 AND status <> 'stopped'",
        )?;
        let mut rows = stmt.query(params![thread_id.0])?;
        while let Some(row) = rows.next()? {
            stopped.push((row.get::<_, String>(0)?, row.get::<_, String>(1)?));
        }
    }
    if !stopped.is_empty() {
        let now = now_utc_iso8601();
        tx.execute(
            "UPDATE agent_sessions
             SET status = 'stopped', stopped_at = ?1
             WHERE thread_id = ?2 AND status <> 'stopped'",
            params![now, thread_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "agent_session"))?;
    }
    Ok(stopped)
}

pub(crate) fn rewind_thread_before_seq_in_tx(
    tx: &Transaction<'_>,
    thread_id: &ThreadId,
    before_seq: u64,
) -> Result<RewindThreadOutcome, StorageError> {
    ensure_thread_exists_conn(tx, thread_id)?;
    let before_i64 = u64_to_i64(before_seq, "before_seq")?;

    let mut affected_run_ids: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT DISTINCT run_id
             FROM thread_events
             WHERE thread_id = ?1 AND seq >= ?2 AND run_id IS NOT NULL",
        )?;
        let mut rows = stmt.query(params![thread_id.0, before_i64])?;
        while let Some(row) = rows.next()? {
            affected_run_ids.push(row.get(0)?);
        }
    }

    let removed_events = tx
        .execute(
            "DELETE FROM thread_events WHERE thread_id = ?1 AND seq >= ?2",
            params![thread_id.0, before_i64],
        )
        .map_err(|err| map_sqlite_err(err, "thread_event"))? as u64;

    tx.execute(
        "DELETE FROM thread_items WHERE thread_id = ?1 AND updated_seq >= ?2",
        params![thread_id.0, before_i64],
    )
    .map_err(|err| map_sqlite_err(err, "thread_item"))?;

    // Only delete a run row if it has zero remaining earlier events on this thread.
    for run_id in &affected_run_ids {
        let remaining_for_run: i64 = tx.query_row(
            "SELECT COUNT(*) FROM thread_events WHERE thread_id = ?1 AND run_id = ?2",
            params![thread_id.0, run_id],
            |row| row.get(0),
        )?;
        if remaining_for_run == 0 {
            tx.execute(
                "DELETE FROM pending_requests WHERE thread_id = ?1 AND run_id = ?2",
                params![thread_id.0, run_id],
            )
            .map_err(|err| map_sqlite_err(err, "pending_request"))?;
            tx.execute(
                "DELETE FROM checkpoints WHERE thread_id = ?1 AND run_id = ?2",
                params![thread_id.0, run_id],
            )
            .map_err(|err| map_sqlite_err(err, "checkpoint"))?;
            tx.execute(
                "DELETE FROM run_usage WHERE thread_id = ?1 AND run_id = ?2",
                params![thread_id.0, run_id],
            )
            .map_err(|err| map_sqlite_err(err, "run_usage"))?;
            tx.execute(
                "DELETE FROM runs WHERE thread_id = ?1 AND id = ?2",
                params![thread_id.0, run_id],
            )
            .map_err(|err| map_sqlite_err(err, "run"))?;
        }
    }

    let _ = supersede_pending_handoffs_conn(tx, thread_id)?;
    let stopped_sessions = stop_all_agent_sessions_in_tx(tx, thread_id)?;

    let (latest_seq_i64, remaining_count_i64): (i64, i64) = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0), COUNT(*) FROM thread_events WHERE thread_id = ?1",
        params![thread_id.0],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let latest_seq = i64_to_u64(latest_seq_i64, "thread_events.latest_seq")?;
    let remaining_event_count = i64_to_u64(remaining_count_i64, "thread_events.count")?;

    let remaining_last_run_id: Option<String> = tx
        .query_row(
            "SELECT id FROM runs WHERE thread_id = ?1 ORDER BY started_at DESC, rowid DESC LIMIT 1",
            params![thread_id.0],
            |row| row.get(0),
        )
        .ok();

    let now = now_utc_iso8601();
    tx.execute(
        "UPDATE threads
         SET read_seq = MIN(read_seq, ?1),
             last_run_id = ?2,
             updated_at = ?3
         WHERE id = ?4",
        params![latest_seq_i64, remaining_last_run_id, now, thread_id.0],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    // Clamp Bot learning review cursors so future reflections re-scan newly created events
    // instead of skipping events whose seq <= the pre-rewind watermark.
    let has_learning_cursors: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'bot_learning_cursors')",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    if has_learning_cursors {
        tx.execute(
            "UPDATE bot_learning_cursors
             SET last_reviewed_seq = MIN(last_reviewed_seq, ?1)
             WHERE thread_id = ?2",
            params![latest_seq_i64, thread_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_learning_cursor"))?;
    }

    Ok(RewindThreadOutcome {
        removed_events,
        latest_seq,
        stopped_sessions,
        remaining_event_count,
    })
}

pub(crate) fn fork_thread_in_tx(
    tx: &Transaction<'_>,
    source_thread_id: &ThreadId,
    through_seq: Option<u64>,
    title_override: Option<String>,
    host_id: HostId,
) -> Result<(ThreadSummary, u64), StorageError> {
    let source = get_thread_conn(tx, source_thread_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread",
        id: source_thread_id.0.clone(),
    })?;

    let (source_bot_id, source_thread_kind): (Option<String>, String) = tx
        .query_row(
            "SELECT bot_id, COALESCE(thread_kind, 'user') FROM threads WHERE id = ?1",
            params![source.id.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|err| map_sqlite_err(err, "thread"))?;

    let bot_channel_kind =
        super::bots::bot_thread_kind_to_str(pigcode_protocol::BotThreadKind::BotChannel);
    let bot_routine_kind =
        super::bots::bot_thread_kind_to_str(pigcode_protocol::BotThreadKind::BotRoutine);
    let user_kind = super::bots::bot_thread_kind_to_str(pigcode_protocol::BotThreadKind::User);
    if source_thread_kind == bot_channel_kind || source_thread_kind == bot_routine_kind {
        return Err(StorageError::Conflict {
            entity: "thread",
            message: format!(
                "cannot fork internal `{source_thread_kind}` thread `{}`",
                source.id.0
            ),
        });
    }
    if let Some(ref bot_id_str) = source_bot_id {
        let archived: Option<Option<String>> = tx
            .query_row(
                "SELECT archived_at FROM bots WHERE id = ?1",
                params![bot_id_str],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err(err, "bot"))?;
        if archived.is_none_or(|a| a.is_some()) {
            return Err(StorageError::Conflict {
                entity: "thread",
                message: format!(
                    "cannot fork thread `{}` belonging to an archived or missing Bot",
                    source.id.0
                ),
            });
        }
    }
    let (fork_bot_id, fork_thread_kind, fork_task_state) =
        if source_bot_id.is_some() || source_thread_kind != user_kind {
            (
                source_bot_id,
                super::bots::bot_thread_kind_to_str(pigcode_protocol::BotThreadKind::BotSideTask),
                Some(super::bots::bot_task_state_to_str(
                    pigcode_protocol::BotTaskState::Idle,
                )),
            )
        } else {
            (None, user_kind, None)
        };
    // Never share a Bot side task's isolated Git worktree with a forked child thread.
    let fork_worktree_id = if fork_bot_id.is_some() {
        None
    } else {
        source.worktree_id.as_ref().map(|w| w.0.as_str())
    };

    let title = title_override
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            if source.title.ends_with(" (分支)") {
                source.title.clone()
            } else {
                format!("{} (分支)", source.title)
            }
        });

    let new_id = ThreadId(format!("th_{}", Uuid::new_v4()));
    let short_fork = new_id
        .0
        .strip_prefix("th_")
        .unwrap_or(&new_id.0)
        .chars()
        .take(8)
        .collect::<String>();
    let now = now_utc_iso8601();

    tx.execute(
        "INSERT INTO threads (
            id, project_id, parent_thread_id, worktree_id, title,
            default_agent_id, default_instance_id, last_agent_id, last_instance_id, last_model_id,
            permission_mode, plan_mode, pinned, last_run_id, read_seq, read_at,
            created_at, updated_at, archived_at, bot_id, thread_kind, task_state
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9, ?10,
            ?11, ?12, 0, NULL, 0, NULL,
            ?13, ?13, NULL, ?14, ?15, ?16
         )",
        params![
            new_id.0,
            source.project_id.0,
            source.id.0,
            fork_worktree_id,
            title,
            source.default_agent_id,
            source.default_instance_id,
            source.last_agent_id,
            source.last_instance_id,
            source.last_model_id,
            permission_mode_to_str(source.permission_mode),
            bool_to_i64(source.plan_mode),
            now,
            fork_bot_id,
            fork_thread_kind,
            fork_task_state,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    let mut raw_events: Vec<(Option<String>, ThreadEventPayload, String)> = Vec::new();
    {
        if let Some(max_seq) = through_seq {
            let max_i64 = u64_to_i64(max_seq, "through_seq")?;
            let mut stmt = tx.prepare(
                "SELECT run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq <= ?2
                 ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query(params![source.id.0, max_i64])?;
            while let Some(row) = rows.next()? {
                let run_id: Option<String> = row.get(0)?;
                let payload_json: String = row.get(1)?;
                let created_at: String = row.get(2)?;
                let payload: ThreadEventPayload = serde_json::from_str(&payload_json)?;
                raw_events.push((run_id, payload, created_at));
            }
        } else {
            let mut stmt = tx.prepare(
                "SELECT run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1
                 ORDER BY seq ASC",
            )?;
            let mut rows = stmt.query(params![source.id.0])?;
            while let Some(row) = rows.next()? {
                let run_id: Option<String> = row.get(0)?;
                let payload_json: String = row.get(1)?;
                let created_at: String = row.get(2)?;
                let payload: ThreadEventPayload = serde_json::from_str(&payload_json)?;
                raw_events.push((run_id, payload, created_at));
            }
        }
    }

    let mut resolved_requests: HashSet<RequestId> = HashSet::new();
    for (_, payload, _) in &raw_events {
        match payload {
            ThreadEventPayload::ApprovalResolved { request_id, .. }
            | ThreadEventPayload::QuestionAnswered { request_id, .. } => {
                resolved_requests.insert(request_id.clone());
            }
            _ => {}
        }
    }

    let attribution = ItemAttribution {
        agent_id: source
            .last_agent_id
            .clone()
            .or_else(|| Some(source.default_agent_id.clone())),
        instance_id: source
            .last_instance_id
            .clone()
            .or_else(|| source.default_instance_id.clone()),
        agent_session_id: None,
    };

    let mut copied_events = 0u64;
    let mut latest_copied_seq = 0u64;
    let mut cloned_attachments: HashMap<String, AttachmentId> = HashMap::new();
    for (orig_run_id, mut payload, created_at) in raw_events {
        match &payload {
            // Avoid copying parent-owned checkpoints or unresolved approval/question prompts.
            ThreadEventPayload::CheckpointCreated { .. } | ThreadEventPayload::Unknown => continue,
            ThreadEventPayload::ApprovalRequested { request_id, .. }
            | ThreadEventPayload::QuestionRequested { request_id, .. }
                if !resolved_requests.contains(request_id) =>
            {
                continue;
            }
            _ => {}
        }
        if let ThreadEventPayload::MessageUser { attachments, .. } = &mut payload {
            for att in attachments.iter_mut() {
                if let Some(existing) = cloned_attachments.get(&att.id.0) {
                    att.id = existing.clone();
                    continue;
                }
                let new_att_id = AttachmentId(format!("att_{}", Uuid::new_v4()));
                let inserted = tx
                    .execute(
                        "INSERT INTO attachments (
                            id, thread_id, storage_name, mime_type, file_name,
                            size_bytes, width, height, sha256, created_at
                         )
                         SELECT ?1, ?2, storage_name, mime_type, file_name,
                                size_bytes, width, height, sha256, created_at
                         FROM attachments
                         WHERE id = ?3 AND thread_id = ?4",
                        params![new_att_id.0, new_id.0, att.id.0, source.id.0],
                    )
                    .map_err(|err| map_sqlite_err(err, "attachment"))?;
                if inserted > 0 {
                    cloned_attachments.insert(att.id.0.clone(), new_att_id.clone());
                    att.id = new_att_id;
                }
            }
        }
        let remapped_run_id = orig_run_id.map(|r| RunId(format!("fork_{short_fork}_{r}")));
        let appended = append_event_in_tx(
            tx,
            &NewThreadEvent::new(new_id.clone(), remapped_run_id, payload)
                .with_created_at(created_at)
                .with_attribution(attribution.clone()),
        )?;
        copied_events = copied_events.saturating_add(1);
        latest_copied_seq = appended.event.seq;
    }

    // Keep forked thread clean and immediately ready (read_seq = latest, last_run_id = NULL so
    // `status` hydrates cleanly as `Idle` rather than pointing at a parent run).
    let latest_i64 = u64_to_i64(latest_copied_seq, "latest_copied_seq")?;
    tx.execute(
        "UPDATE threads
         SET read_seq = ?1,
             read_at = ?2,
             last_run_id = NULL,
             updated_at = ?2
         WHERE id = ?3",
        params![latest_i64, now, new_id.0],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    let summary = get_thread_conn(tx, &new_id)?
        .ok_or_else(|| StorageError::NotFound {
            entity: "thread",
            id: new_id.0.clone(),
        })?
        .into_summary(host_id);
    Ok((summary, copied_events))
}

impl StorageHandle {
    /// Creates a new thread bound to an existing project (and optional parent thread / worktree).
    pub async fn create_thread(&self, input: NewThread) -> Result<ThreadRecord, StorageError> {
        self.run(move |conn| create_thread_conn(conn, input)).await
    }

    /// Fetches a full hydrated [`ThreadRecord`] by ID.
    pub async fn get_thread(&self, id: ThreadId) -> Result<Option<ThreadRecord>, StorageError> {
        self.run(move |conn| get_thread_conn(conn, &id)).await
    }

    /// Fetches a thread directly projected into wire [`ThreadSummary`] with `host_id`.
    pub async fn get_thread_summary(
        &self,
        id: ThreadId,
        host_id: HostId,
    ) -> Result<Option<ThreadSummary>, StorageError> {
        self.run(move |conn| {
            Ok(get_thread_conn(conn, &id)?.map(|record| record.into_summary(host_id)))
        })
        .await
    }

    /// Lists threads ordered by `pinned DESC, updated_at DESC, id DESC` with keyset pagination.
    pub async fn list_threads(&self, query: ThreadListQuery) -> Result<ThreadPage, StorageError> {
        self.run(move |conn| list_threads_conn(conn, query)).await
    }

    /// Applies a partial metadata / read watermark update to a thread inside an `IMMEDIATE` transaction.
    pub async fn update_thread(
        &self,
        id: ThreadId,
        patch: ThreadPatch,
    ) -> Result<ThreadRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = update_thread_in_tx(&tx, &id, patch)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Sets `read_seq` explicitly (clamped to `[0, latest_seq]`), supporting both marking read
    /// and resetting to a lower sequence number to mark unread.
    pub async fn mark_thread_read(
        &self,
        id: ThreadId,
        read_seq: u64,
    ) -> Result<ThreadRecord, StorageError> {
        self.update_thread(
            id,
            ThreadPatch {
                read_seq: Some(read_seq),
                ..ThreadPatch::default()
            },
        )
        .await
    }

    /// Monotonically advances `read_seq` without regressing if a smaller sequence arrives out of order.
    pub async fn advance_thread_read_seq(
        &self,
        id: ThreadId,
        read_seq: u64,
    ) -> Result<ThreadRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = advance_read_seq_in_tx(&tx, &id, read_seq)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Counts unread events (`seq > read_seq`) for a thread.
    pub async fn unread_event_count(&self, id: ThreadId) -> Result<u64, StorageError> {
        self.run(move |conn| unread_event_count_conn(conn, &id))
            .await
    }

    /// Lists direct child threads spawned from `parent_thread_id`.
    pub async fn list_child_threads(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<Vec<ThreadRecord>, StorageError> {
        self.run(move |conn| list_child_threads_conn(conn, &parent_thread_id))
            .await
    }

    /// Deletes a thread by ID (subject to foreign key constraints; sets `worktrees.thread_id = NULL`).
    pub async fn delete_thread(&self, id: ThreadId) -> Result<bool, StorageError> {
        self.run(move |conn| delete_thread_conn(conn, &id)).await
    }

    /// Finds the first `baseline` checkpoint recorded at or after `before_seq` on `thread_id`.
    pub async fn find_first_baseline_checkpoint_from_seq(
        &self,
        thread_id: ThreadId,
        before_seq: u64,
    ) -> Result<Option<CheckpointId>, StorageError> {
        self.run(move |conn| {
            find_first_baseline_checkpoint_from_seq_conn(conn, &thread_id, before_seq)
        })
        .await
    }

    /// Atomically truncates `thread_events`, `thread_items`, affected runs/checkpoints/usage at
    /// `seq >= before_seq` and stops all active agent sessions on `thread_id`.
    pub async fn rewind_thread_before_seq(
        &self,
        thread_id: ThreadId,
        before_seq: u64,
    ) -> Result<RewindThreadOutcome, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome = rewind_thread_before_seq_in_tx(&tx, &thread_id, before_seq)?;
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// Atomically stops all non-stopped `agent_sessions` on `thread_id` (used by `thread.compact`).
    pub async fn stop_all_agent_sessions(
        &self,
        thread_id: ThreadId,
    ) -> Result<Vec<(String, String)>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let stopped = stop_all_agent_sessions_in_tx(&tx, &thread_id)?;
            tx.commit()?;
            Ok(stopped)
        })
        .await
    }

    /// Atomically clones `source_thread_id` up through `through_seq` into a brand-new child thread.
    pub async fn fork_thread(
        &self,
        source_thread_id: ThreadId,
        through_seq: Option<u64>,
        title_override: Option<String>,
        host_id: HostId,
    ) -> Result<(ThreadSummary, u64), StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let res =
                fork_thread_in_tx(&tx, &source_thread_id, through_seq, title_override, host_id)?;
            tx.commit()?;
            Ok(res)
        })
        .await
    }
}
