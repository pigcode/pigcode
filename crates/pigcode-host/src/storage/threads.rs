//! Persistence operations for the `threads` table, `read_seq` unread tracking, and summary hydration.

use pigcode_protocol::{
    HostId, PendingRequestKind, PermissionMode, ProjectId, RunId, ThreadId, ThreadStatus,
    ThreadSummary, WorktreeId,
};
use rusqlite::{Connection, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub last_agent_id: Option<String>,
    pub last_instance_id: Option<String>,
    pub last_model_id: Option<String>,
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
    (SELECT p.kind FROM pending_requests p WHERE p.thread_id = t.id AND p.status = 'pending' ORDER BY p.created_at DESC, p.rowid DESC LIMIT 1) AS pending_kind
";

fn row_to_thread_record(row: &Row<'_>) -> Result<ThreadRecord, StorageError> {
    let permission_raw: String = row.get(10)?;
    let plan_mode_raw: i64 = row.get(11)?;
    let pinned_raw: i64 = row.get(12)?;
    let read_seq_raw: i64 = row.get(14)?;
    let latest_seq_raw: i64 = row.get(19)?;
    let latest_run_status_raw: Option<String> = row.get(20)?;
    let pending_kind_raw: Option<String> = row.get(21)?;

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
        worktree_id: row.get::<_, Option<String>>(3)?.map(WorktreeId),
        title: row.get(4)?,
        default_agent_id: row.get(5)?,
        default_instance_id: row.get(6)?,
        last_agent_id: row.get(7)?,
        last_instance_id: row.get(8)?,
        last_model_id: row.get(9)?,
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

    let mut sql = format!("SELECT {THREAD_SELECT_COLUMNS} FROM threads t WHERE 1 = 1");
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
             permission_mode = ?8,
             plan_mode = ?9,
             pinned = ?10,
             read_seq = ?11,
             read_at = ?12,
             updated_at = ?13,
             archived_at = ?14
         WHERE id = ?15",
        params![
            title,
            worktree_id.as_ref().map(|w| w.0.as_str()),
            default_agent_id,
            default_instance_id,
            last_agent_id,
            last_instance_id,
            last_model_id,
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

pub(crate) fn delete_thread_conn(conn: &Connection, id: &ThreadId) -> Result<bool, StorageError> {
    let affected = conn
        .execute("DELETE FROM threads WHERE id = ?1", params![id.0])
        .map_err(|err| map_sqlite_err(err, "thread"))?;
    Ok(affected > 0)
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
}
