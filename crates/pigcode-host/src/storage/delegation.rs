//! Persistence operations for the additive `delegated_tasks` table tracking host-orchestrated
//! cross-agent subagent lifecycles, cohort wakeups, idempotent retries, and nesting depth.

use pigcode_protocol::{
    DelegatedTaskStatus, DelegatedTaskView, DelegatedTaskWorkState, PendingRequestKind, RunId,
    ThreadId, WorktreeId,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, map_sqlite_err, now_utc_iso8601, pending_request_kind_from_str,
};

/// Additive idempotent DDL ensuring existing v1 databases automatically gain the
/// `delegated_tasks` table and indexes without changing `CURRENT_SCHEMA_VERSION`.
pub const DELEGATED_TASKS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS delegated_tasks (
    id                 TEXT PRIMARY KEY,
    parent_thread_id   TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    parent_run_id      TEXT NOT NULL,
    child_thread_id    TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    child_run_id       TEXT,
    tool_call_id       TEXT NOT NULL,
    command_id         TEXT,
    title              TEXT NOT NULL,
    role               TEXT,
    target_agent_id    TEXT NOT NULL,
    target_instance_id TEXT,
    target_model_id    TEXT,
    isolation          TEXT NOT NULL DEFAULT 'shared',
    worktree_id        TEXT REFERENCES worktrees(id) ON DELETE SET NULL,
    depth              INTEGER NOT NULL DEFAULT 1,
    status             TEXT NOT NULL DEFAULT 'queued',
    completion_wake    TEXT NOT NULL DEFAULT 'always',
    delivery_state     TEXT NOT NULL DEFAULT 'pending',
    result_summary     TEXT,
    error_message      TEXT,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    completed_at       TEXT
);
CREATE INDEX IF NOT EXISTS idx_delegated_tasks_parent
    ON delegated_tasks(parent_thread_id, created_at);
CREATE UNIQUE INDEX IF NOT EXISTS idx_delegated_tasks_child
    ON delegated_tasks(child_thread_id);
CREATE INDEX IF NOT EXISTS idx_delegated_tasks_parent_delivery
    ON delegated_tasks(parent_thread_id, delivery_state, status);
CREATE UNIQUE INDEX IF NOT EXISTS idx_delegated_tasks_command_id
    ON delegated_tasks(parent_thread_id, command_id) WHERE command_id IS NOT NULL;
"#;

/// Controls whether settling a delegated task wakes its parent thread automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionWakePolicy {
    /// Always wake the parent thread once settled (default for `async` and upgraded `wait`).
    Always,
    /// Suppress wakeup only if an inline `wait` caller actually receives the terminal outcome.
    SettledOnly,
}

impl CompletionWakePolicy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::SettledOnly => "settled_only",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "always" => Ok(Self::Always),
            "settled_only" => Ok(Self::SettledOnly),
            other => Err(StorageError::DataCorruption(format!(
                "invalid delegated_tasks.completion_wake `{other}`"
            ))),
        }
    }
}

/// Parent notification / acknowledgment state machine for a delegated task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationDeliveryState {
    /// Not yet delivered to the parent thread.
    Pending,
    /// Reserved by the cohort wakeup reactor while enqueuing the parent wakeup turn.
    Claimed,
    /// Parent wakeup turn has been enqueued.
    Delivered,
    /// Parent explicitly read the terminal outcome via `task_status` or inline `wait`.
    Acknowledged,
    /// Task was explicitly cancelled or discarded; never wake parent.
    Disposed,
}

impl DelegationDeliveryState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Disposed => "disposed",
        }
    }

    pub fn from_db_str(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "claimed" => Ok(Self::Claimed),
            "delivered" => Ok(Self::Delivered),
            "acknowledged" => Ok(Self::Acknowledged),
            "disposed" => Ok(Self::Disposed),
            other => Err(StorageError::DataCorruption(format!(
                "invalid delegated_tasks.delivery_state `{other}`"
            ))),
        }
    }
}

#[must_use]
pub const fn delegated_task_status_to_str(status: DelegatedTaskStatus) -> &'static str {
    match status {
        DelegatedTaskStatus::Queued => "queued",
        DelegatedTaskStatus::Starting => "starting",
        DelegatedTaskStatus::Running => "running",
        DelegatedTaskStatus::Waiting => "waiting",
        DelegatedTaskStatus::Completed => "completed",
        DelegatedTaskStatus::Failed => "failed",
        DelegatedTaskStatus::Cancelled => "cancelled",
        DelegatedTaskStatus::Interrupted => "interrupted",
    }
}

pub fn delegated_task_status_from_str(raw: &str) -> Result<DelegatedTaskStatus, StorageError> {
    match raw {
        "queued" => Ok(DelegatedTaskStatus::Queued),
        "starting" => Ok(DelegatedTaskStatus::Starting),
        "running" => Ok(DelegatedTaskStatus::Running),
        "waiting" => Ok(DelegatedTaskStatus::Waiting),
        "completed" => Ok(DelegatedTaskStatus::Completed),
        "failed" => Ok(DelegatedTaskStatus::Failed),
        "cancelled" => Ok(DelegatedTaskStatus::Cancelled),
        "interrupted" => Ok(DelegatedTaskStatus::Interrupted),
        other => Err(StorageError::DataCorruption(format!(
            "invalid delegated_tasks.status `{other}`"
        ))),
    }
}

/// Full persisted record from `delegated_tasks`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedTaskRecord {
    pub id: String,
    pub parent_thread_id: ThreadId,
    pub parent_run_id: RunId,
    pub child_thread_id: ThreadId,
    pub child_run_id: Option<RunId>,
    pub tool_call_id: String,
    pub command_id: Option<String>,
    pub title: String,
    pub role: Option<String>,
    pub target_agent_id: String,
    pub target_instance_id: Option<String>,
    pub target_model_id: Option<String>,
    pub isolation: String,
    pub worktree_id: Option<WorktreeId>,
    pub depth: u32,
    pub status: DelegatedTaskStatus,
    pub completion_wake: CompletionWakePolicy,
    pub delivery_state: DelegationDeliveryState,
    pub result_summary: Option<String>,
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
}

/// Input payload for creating a new `delegated_tasks` row.
#[derive(Debug, Clone)]
pub struct NewDelegatedTask {
    pub id: Option<String>,
    pub parent_thread_id: ThreadId,
    pub parent_run_id: RunId,
    pub child_thread_id: ThreadId,
    pub child_run_id: Option<RunId>,
    pub tool_call_id: String,
    pub command_id: Option<String>,
    pub title: String,
    pub role: Option<String>,
    pub target_agent_id: String,
    pub target_instance_id: Option<String>,
    pub target_model_id: Option<String>,
    pub isolation: String,
    pub worktree_id: Option<WorktreeId>,
    pub depth: u32,
    pub status: DelegatedTaskStatus,
    pub completion_wake: CompletionWakePolicy,
}

/// Partial update patch for an existing `delegated_tasks` row.
#[derive(Debug, Clone, Default)]
pub struct DelegatedTaskPatch {
    pub parent_run_id: Option<RunId>,
    pub child_run_id: Option<Option<RunId>>,
    pub tool_call_id: Option<String>,
    pub status: Option<DelegatedTaskStatus>,
    pub completion_wake: Option<CompletionWakePolicy>,
    pub delivery_state: Option<DelegationDeliveryState>,
    pub result_summary: Option<Option<String>>,
    pub error_message: Option<Option<String>>,
    pub completed_at: Option<Option<String>>,
}

const DELEGATED_TASK_SELECT_COLS: &str = "
    id,
    parent_thread_id,
    parent_run_id,
    child_thread_id,
    child_run_id,
    tool_call_id,
    command_id,
    title,
    role,
    target_agent_id,
    target_instance_id,
    target_model_id,
    isolation,
    worktree_id,
    depth,
    status,
    completion_wake,
    delivery_state,
    result_summary,
    error_message,
    created_at,
    updated_at,
    completed_at
";

const DELEGATED_TASK_SELECT_COLS_PREFIXED: &str = "
    dt.id,
    dt.parent_thread_id,
    dt.parent_run_id,
    dt.child_thread_id,
    dt.child_run_id,
    dt.tool_call_id,
    dt.command_id,
    dt.title,
    dt.role,
    dt.target_agent_id,
    dt.target_instance_id,
    dt.target_model_id,
    dt.isolation,
    dt.worktree_id,
    dt.depth,
    dt.status,
    dt.completion_wake,
    dt.delivery_state,
    dt.result_summary,
    dt.error_message,
    dt.created_at,
    dt.updated_at,
    dt.completed_at
";

fn row_to_delegated_task(row: &Row<'_>) -> Result<DelegatedTaskRecord, StorageError> {
    let status_raw: String = row.get(15)?;
    let wake_raw: String = row.get(16)?;
    let delivery_raw: String = row.get(17)?;
    let depth_i64: i64 = row.get(14)?;
    Ok(DelegatedTaskRecord {
        id: row.get(0)?,
        parent_thread_id: ThreadId(row.get(1)?),
        parent_run_id: RunId(row.get(2)?),
        child_thread_id: ThreadId(row.get(3)?),
        child_run_id: row.get::<_, Option<String>>(4)?.map(RunId),
        tool_call_id: row.get(5)?,
        command_id: row.get(6)?,
        title: row.get(7)?,
        role: row.get(8)?,
        target_agent_id: row.get(9)?,
        target_instance_id: row.get(10)?,
        target_model_id: row.get(11)?,
        isolation: row.get(12)?,
        worktree_id: row.get::<_, Option<String>>(13)?.map(WorktreeId),
        depth: u32::try_from(depth_i64.max(0)).unwrap_or(1),
        status: delegated_task_status_from_str(&status_raw)?,
        completion_wake: CompletionWakePolicy::from_db_str(&wake_raw)?,
        delivery_state: DelegationDeliveryState::from_db_str(&delivery_raw)?,
        result_summary: row.get(18)?,
        error_message: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
        completed_at: row.get(22)?,
    })
}

fn get_delegated_task_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<DelegatedTaskRecord>, StorageError> {
    let sql = format!("SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks WHERE id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([id])?;
    if let Some(row) = rows.next()? {
        Ok(Some(row_to_delegated_task(row)?))
    } else {
        Ok(None)
    }
}

fn count_active_children_conn(conn: &Connection, parent_thread_id: &str) -> Result<usize, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM delegated_tasks
         WHERE parent_thread_id = ?1
           AND status IN ('queued', 'starting', 'running', 'waiting')",
        [parent_thread_id],
        |row| row.get(0),
    )?;
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

fn pending_kind_for_thread_conn(
    conn: &Connection,
    thread_id: &str,
) -> Result<Option<PendingRequestKind>, StorageError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT kind FROM pending_requests
             WHERE thread_id = ?1 AND status = 'pending'
             ORDER BY created_at ASC LIMIT 1",
            [thread_id],
            |row| row.get(0),
        )
        .optional()?;
    raw.as_deref()
        .map(pending_request_kind_from_str)
        .transpose()
}

pub fn hydrate_delegated_task_view_conn(
    conn: &Connection,
    record: DelegatedTaskRecord,
    parent_task_id: Option<String>,
) -> Result<DelegatedTaskView, StorageError> {
    let active_grandchildren = count_active_children_conn(conn, &record.child_thread_id.0)?;
    let pending_kind = pending_kind_for_thread_conn(conn, &record.child_thread_id.0)?;
    let work_state = if record.status.is_terminal() && active_grandchildren == 0 {
        DelegatedTaskWorkState::ResultAvailable
    } else if active_grandchildren > 0 {
        DelegatedTaskWorkState::WaitingForChildren
    } else {
        DelegatedTaskWorkState::Working
    };

    let worktree_branch: Option<String> = if let Some(ref wt_id) = record.worktree_id {
        conn.query_row(
            "SELECT branch FROM worktrees WHERE id = ?1 LIMIT 1",
            [&wt_id.0],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .filter(|s| !s.trim().is_empty())
    } else {
        None
    };

    let step_count: Option<u32> = conn
        .query_row(
            "SELECT COUNT(*) FROM thread_items
             WHERE thread_id = ?1 AND kind IN ('tool', 'command', 'file_change', 'subagent')",
            [&record.child_thread_id.0],
            |row| row.get::<_, i64>(0),
        )
        .ok()
        .and_then(|c| u32::try_from(c).ok())
        .filter(|&c| c > 0);

    let current_activity: Option<String> = if !record.status.is_terminal() {
        conn.query_row(
            "SELECT kind, text, payload_json FROM thread_items
             WHERE thread_id = ?1 AND kind IN ('tool', 'command', 'file_change', 'subagent')
             ORDER BY position DESC LIMIT 1",
            [&record.child_thread_id.0],
            |row| {
                let kind: String = row.get(0)?;
                let text: String = row.get(1)?;
                let payload_json: String = row.get(2)?;
                Ok((kind, text, payload_json))
            },
        )
        .optional()?
        .and_then(|(kind, text, payload_json)| {
            let parsed: Option<serde_json::Value> = serde_json::from_str(&payload_json).ok();
            let candidate = parsed
                .as_ref()
                .and_then(|v| {
                    v.get("summary")
                        .or_else(|| v.get("toolName"))
                        .or_else(|| v.get("command"))
                        .or_else(|| v.get("title"))
                        .and_then(serde_json::Value::as_str)
                })
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned())
                .or_else(|| {
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        Some(kind)
                    } else {
                        Some(trimmed.to_owned())
                    }
                })?;
            let clipped: String = candidate.chars().take(64).collect();
            Some(clipped)
        })
    } else {
        None
    };

    let duration_ms: Option<u64> =
        chrono::DateTime::parse_from_rfc3339(&record.created_at)
            .ok()
            .and_then(|start| {
                let end = record
                    .completed_at
                    .as_deref()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&chrono::Utc))
                    .unwrap_or_else(chrono::Utc::now);
                let delta = end.signed_duration_since(start.with_timezone(&chrono::Utc));
                u64::try_from(delta.num_milliseconds().max(0)).ok()
            });

    let total_tokens: Option<u64> = conn
        .query_row(
            "SELECT COALESCE(SUM(input_tokens + output_tokens + cached_input_tokens + cache_creation_tokens + reasoning_tokens), 0)
             FROM run_usage WHERE thread_id = ?1",
            [&record.child_thread_id.0],
            |row| row.get::<_, i64>(0),
        )
        .ok()
        .and_then(|v| u64::try_from(v).ok())
        .filter(|&v| v > 0);

    Ok(DelegatedTaskView {
        id: record.id,
        parent_thread_id: record.parent_thread_id,
        parent_run_id: record.parent_run_id,
        child_thread_id: record.child_thread_id,
        child_run_id: record.child_run_id,
        tool_call_id: record.tool_call_id,
        title: record.title,
        role: record.role,
        target_agent_id: record.target_agent_id,
        target_instance_id: record.target_instance_id,
        target_model_id: record.target_model_id,
        isolation: record.isolation,
        worktree_id: record.worktree_id,
        worktree_branch,
        parent_task_id,
        depth: record.depth,
        status: record.status,
        work_state,
        pending_kind,
        current_activity,
        step_count,
        duration_ms,
        total_tokens,
        result_summary: record.result_summary,
        error_message: record.error_message,
        created_at: record.created_at,
        updated_at: record.updated_at,
        completed_at: record.completed_at,
    })
}

impl StorageHandle {
    /// Persists a new [`DelegatedTaskRecord`].
    pub async fn create_delegated_task(
        &self,
        input: NewDelegatedTask,
    ) -> Result<DelegatedTaskRecord, StorageError> {
        self.run(move |conn| {
            let id = input
                .id
                .unwrap_or_else(|| format!("task_{}", Uuid::new_v4().simple()));
            let now = now_utc_iso8601();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO delegated_tasks (
                    id, parent_thread_id, parent_run_id, child_thread_id, child_run_id,
                    tool_call_id, command_id, title, role, target_agent_id,
                    target_instance_id, target_model_id, isolation, worktree_id, depth,
                    status, completion_wake, delivery_state, created_at, updated_at
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, 'pending', ?18, ?18)",
                params![
                    id,
                    input.parent_thread_id.0,
                    input.parent_run_id.0,
                    input.child_thread_id.0,
                    input.child_run_id.map(|r| r.0),
                    input.tool_call_id,
                    input.command_id,
                    input.title,
                    input.role,
                    input.target_agent_id,
                    input.target_instance_id,
                    input.target_model_id,
                    input.isolation,
                    input.worktree_id.map(|w| w.0),
                    i64::from(input.depth),
                    delegated_task_status_to_str(input.status),
                    input.completion_wake.as_str(),
                    now,
                ],
            )
            .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            let record = get_delegated_task_conn(&tx, &id)?.ok_or_else(|| {
                StorageError::NotFound {
                    entity: "delegated_task",
                    id: id.clone(),
                }
            })?;
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Fetches a single [`DelegatedTaskRecord`] by primary key.
    pub async fn get_delegated_task(
        &self,
        id: String,
    ) -> Result<Option<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| get_delegated_task_conn(conn, &id))
            .await
    }

    /// Hydrates a single [`DelegatedTaskView`] with live `work_state` and child `pending_kind`.
    pub async fn get_delegated_task_view(
        &self,
        id: String,
    ) -> Result<Option<DelegatedTaskView>, StorageError> {
        self.run(move |conn| {
            let Some(record) = get_delegated_task_conn(conn, &id)? else {
                return Ok(None);
            };
            Ok(Some(hydrate_delegated_task_view_conn(conn, record, None)?))
        })
        .await
    }

    /// Looks up a delegated task by `(parent_thread_id, command_id)` for idempotent `delegate_task`.
    pub async fn get_delegated_task_by_command_id(
        &self,
        parent_thread_id: ThreadId,
        command_id: String,
    ) -> Result<Option<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE parent_thread_id = ?1 AND command_id = ?2 LIMIT 1"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params![parent_thread_id.0, command_id])?;
            if let Some(row) = rows.next()? {
                Ok(Some(row_to_delegated_task(row)?))
            } else {
                Ok(None)
            }
        })
        .await
    }

    /// Looks up the delegated task record whose child thread is `child_thread_id`.
    pub async fn get_delegated_task_by_child_thread(
        &self,
        child_thread_id: ThreadId,
    ) -> Result<Option<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE child_thread_id = ?1 LIMIT 1"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([child_thread_id.0])?;
            if let Some(row) = rows.next()? {
                Ok(Some(row_to_delegated_task(row)?))
            } else {
                Ok(None)
            }
        })
        .await
    }

    /// Lists all delegated tasks owned by `parent_thread_id`, ordered oldest-first.
    pub async fn list_delegated_tasks_for_parent(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<Vec<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE parent_thread_id = ?1
                 ORDER BY created_at ASC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([parent_thread_id.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_delegated_task(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Counts non-terminal delegated child tasks launched in the same `(parent_thread_id, parent_run_id)` batch.
    pub async fn count_active_siblings_in_run(
        &self,
        parent_thread_id: ThreadId,
        parent_run_id: RunId,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM delegated_tasks
                 WHERE parent_thread_id = ?1
                   AND parent_run_id = ?2
                   AND status IN ('queued', 'starting', 'running', 'waiting')",
                params![parent_thread_id.0, parent_run_id.0],
                |row| row.get(0),
            )?;
            Ok(usize::try_from(count.max(0)).unwrap_or(0))
        })
        .await
    }

    /// Lists all non-terminal delegated tasks owned by `parent_thread_id`.
    pub async fn list_active_delegated_tasks_for_parent(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<Vec<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE parent_thread_id = ?1
                   AND status IN ('queued', 'starting', 'running', 'waiting')
                 ORDER BY created_at ASC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([parent_thread_id.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_delegated_task(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Lists all delegated task views in the descendant tree rooted at `parent_thread_id` (DFS
    /// parent-before-children order), hydrated with live telemetry, worktree branch, and nesting.
    pub async fn list_delegated_task_views_for_parent(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<Vec<DelegatedTaskView>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE parent_thread_id = ?1
                 ORDER BY created_at ASC, id ASC"
            );
            let mut visited_threads = std::collections::HashSet::new();
            visited_threads.insert(parent_thread_id.0.clone());

            fn collect_tree(
                conn: &Connection,
                sql: &str,
                thread_id: &str,
                parent_task_id: Option<&str>,
                level: u32,
                visited_threads: &mut std::collections::HashSet<String>,
                out: &mut Vec<DelegatedTaskView>,
            ) -> Result<(), StorageError> {
                if level > 8 {
                    return Ok(());
                }
                let mut stmt = conn.prepare(sql)?;
                let mut rows = stmt.query([thread_id])?;
                let mut records = Vec::new();
                while let Some(row) = rows.next()? {
                    records.push(row_to_delegated_task(row)?);
                }
                drop(rows);
                drop(stmt);
                for record in records {
                    let task_id = record.id.clone();
                    let child_tid = record.child_thread_id.0.clone();
                    out.push(hydrate_delegated_task_view_conn(
                        conn,
                        record,
                        parent_task_id.map(str::to_owned),
                    )?);
                    if visited_threads.insert(child_tid.clone()) {
                        collect_tree(
                            conn,
                            sql,
                            &child_tid,
                            Some(&task_id),
                            level + 1,
                            visited_threads,
                            out,
                        )?;
                    }
                }
                Ok(())
            }

            let mut views = Vec::new();
            collect_tree(
                conn,
                &sql,
                &parent_thread_id.0,
                None,
                0,
                &mut visited_threads,
                &mut views,
            )?;
            Ok(views)
        })
        .await
    }

    /// Atomically transitions a non-terminal delegated task into a terminal state, returning
    /// `Ok(true)` ONLY for the single winning caller (preventing duplicate `SubagentCompleted`
    /// events when `mode = "wait"` races with `DelegationReactor::settle_child_run` or cancel).
    pub async fn settle_delegated_task_atomic(
        &self,
        id: String,
        status: DelegatedTaskStatus,
        delivery_state: Option<DelegationDeliveryState>,
        result_summary: Option<String>,
        error_message: Option<String>,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut current) = get_delegated_task_conn(&tx, &id)? else {
                return Ok(false);
            };
            if current.status.is_terminal() {
                return Ok(false);
            }
            current.status = status;
            if let Some(ds) = delivery_state {
                current.delivery_state = ds;
            }
            if let Some(summary) = result_summary {
                current.result_summary = Some(summary);
            }
            current.error_message = error_message;
            current.updated_at = now.clone();
            current.completed_at = Some(now);

            let updated = tx
                .execute(
                    "UPDATE delegated_tasks
                     SET status = ?2,
                         delivery_state = ?3,
                         result_summary = ?4,
                         error_message = ?5,
                         updated_at = ?6,
                         completed_at = ?7
                     WHERE id = ?1
                       AND status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')",
                    params![
                        current.id,
                        delegated_task_status_to_str(current.status),
                        current.delivery_state.as_str(),
                        current.result_summary,
                        current.error_message,
                        current.updated_at,
                        current.completed_at,
                    ],
                )
                .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            tx.commit()?;
            Ok(updated > 0)
        })
        .await
    }

    /// Applies a partial [`DelegatedTaskPatch`] atomically.
    pub async fn update_delegated_task(
        &self,
        id: String,
        patch: DelegatedTaskPatch,
    ) -> Result<Option<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(mut current) = get_delegated_task_conn(&tx, &id)? else {
                return Ok(None);
            };
            if let Some(parent_run_id) = patch.parent_run_id {
                current.parent_run_id = parent_run_id;
            }
            if let Some(child_run_id) = patch.child_run_id {
                current.child_run_id = child_run_id;
            }
            if let Some(tool_call_id) = patch.tool_call_id {
                current.tool_call_id = tool_call_id;
            }
            if let Some(status) = patch.status {
                current.status = status;
            }
            if let Some(wake) = patch.completion_wake {
                current.completion_wake = wake;
            }
            if let Some(delivery) = patch.delivery_state {
                current.delivery_state = delivery;
            }
            if let Some(summary) = patch.result_summary {
                current.result_summary = summary;
            }
            if let Some(err_msg) = patch.error_message {
                current.error_message = err_msg;
            }
            if let Some(completed_at) = patch.completed_at {
                current.completed_at = completed_at;
            }
            current.updated_at = now_utc_iso8601();

            tx.execute(
                "UPDATE delegated_tasks
                 SET parent_run_id = ?2,
                     child_run_id = ?3,
                     tool_call_id = ?4,
                     status = ?5,
                     completion_wake = ?6,
                     delivery_state = ?7,
                     result_summary = ?8,
                     error_message = ?9,
                     updated_at = ?10,
                     completed_at = ?11
                 WHERE id = ?1",
                params![
                    current.id,
                    current.parent_run_id.0,
                    current.child_run_id.as_ref().map(|r| r.0.as_str()),
                    current.tool_call_id,
                    delegated_task_status_to_str(current.status),
                    current.completion_wake.as_str(),
                    current.delivery_state.as_str(),
                    current.result_summary,
                    current.error_message,
                    current.updated_at,
                    current.completed_at,
                ],
            )
            .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            tx.commit()?;
            Ok(Some(current))
        })
        .await
    }

    /// Updates `child_run_id` and non-terminal `status` ONLY while the task has not already
    /// settled into a terminal state (`completed` / `failed` / `cancelled` / `interrupted`),
    /// preventing a fast-finishing child run from being overwritten back to `running`.
    pub async fn update_delegated_task_if_non_terminal(
        &self,
        id: String,
        child_run_id: RunId,
        status: DelegatedTaskStatus,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let updated = conn
                .execute(
                    "UPDATE delegated_tasks
                     SET child_run_id = ?2,
                         status = ?3,
                         updated_at = ?4
                     WHERE id = ?1
                       AND status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')",
                    params![
                        id,
                        child_run_id.0,
                        delegated_task_status_to_str(status),
                        now,
                    ],
                )
                .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            Ok(updated > 0)
        })
        .await
    }

    /// Reactivates a delegated task when a direct run starts on its child thread (e.g. human
    /// follow-up or retry from Desktop UI, or a grandchild wakeup).
    ///
    /// - If the task was already terminal, transitions it back to `initial_status` with
    ///   `delivery_state = 'acknowledged'` so UI progress & summary update cleanly without
    ///   triggering an unexpected parent LLM wakeup.
    /// - If the task is still non-terminal (e.g. grandchild wakeup while parent is waiting),
    ///   refreshes `child_run_id` and `status` while preserving `delivery_state` and
    ///   `completion_wake`.
    pub async fn reactivate_delegated_task_for_direct_run(
        &self,
        child_thread_id: ThreadId,
        child_run_id: RunId,
        initial_status: DelegatedTaskStatus,
    ) -> Result<Option<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE child_thread_id = ?1 LIMIT 1"
            );
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query([child_thread_id.0.as_str()])?;
            let current = match rows.next()? {
                Some(row) => Some(row_to_delegated_task(row)?),
                None => None,
            };
            drop(rows);
            drop(stmt);

            let Some(mut task) = current else {
                return Ok(None);
            };
            let now = now_utc_iso8601();
            task.child_run_id = Some(child_run_id);
            if task.status.is_terminal() {
                task.status = initial_status;
                task.delivery_state = DelegationDeliveryState::Acknowledged;
                task.error_message = None;
                task.completed_at = None;
            } else {
                task.status = initial_status;
            }
            task.updated_at = now;

            tx.execute(
                "UPDATE delegated_tasks
                 SET child_run_id = ?2,
                     status = ?3,
                     delivery_state = ?4,
                     error_message = ?5,
                     completed_at = ?6,
                     updated_at = ?7
                 WHERE id = ?1",
                params![
                    task.id,
                    task.child_run_id.as_ref().map(|r| r.0.as_str()),
                    delegated_task_status_to_str(task.status),
                    task.delivery_state.as_str(),
                    task.error_message,
                    task.completed_at,
                    task.updated_at,
                ],
            )
            .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            tx.commit()?;
            Ok(Some(task))
        })
        .await
    }

    /// Monotonically upgrades `completion_wake` from `settled_only` to `always` (never downgrades).
    ///
    /// Returns `Some(parent_thread_id)` if the task is ALREADY in a terminal state with
    /// `delivery_state = 'pending'` (meaning the reactor's earlier settle pass skipped wakeup while
    /// `completion_wake` was still `'settled_only'` and the caller should immediately trigger a
    /// cohort wakeup sweep for `parent_thread_id`).
    pub async fn upgrade_delegated_task_wake_to_always(
        &self,
        id: String,
    ) -> Result<Option<ThreadId>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            tx.execute(
                "UPDATE delegated_tasks
                 SET completion_wake = 'always', updated_at = ?2
                 WHERE id = ?1 AND completion_wake != 'always'",
                params![id, now],
            )
            .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
            let ready_parent: Option<String> = tx
                .query_row(
                    "SELECT parent_thread_id FROM delegated_tasks
                     WHERE id = ?1
                       AND completion_wake = 'always'
                       AND delivery_state = 'pending'
                       AND status IN ('completed', 'failed', 'cancelled', 'interrupted')",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            tx.commit()?;
            Ok(ready_parent.map(ThreadId))
        })
        .await
    }

    /// Lists distinct `parent_thread_id` values that currently have terminal, wake-eligible
    /// delegated tasks waiting in `delivery_state = 'pending'`.
    pub async fn list_parents_with_pending_wake_tasks(
        &self,
    ) -> Result<Vec<ThreadId>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT parent_thread_id FROM delegated_tasks
                 WHERE completion_wake = 'always'
                   AND delivery_state = 'pending'
                   AND status IN ('completed', 'failed', 'cancelled', 'interrupted')",
            )?;
            let mut rows = stmt.query([])?;
            let mut parents = Vec::new();
            while let Some(row) = rows.next()? {
                parents.push(ThreadId(row.get(0)?));
            }
            Ok(parents)
        })
        .await
    }

    /// Finds non-terminal `delegated_tasks` whose `child_run_id` has already settled to a terminal
    /// status in `runs` (used by `DelegationReactor` to recover after a broadcast lag).
    pub async fn list_unsettled_tasks_with_terminal_runs(
        &self,
    ) -> Result<Vec<(DelegatedTaskRecord, pigcode_protocol::RunStatus)>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS_PREFIXED}, r.status
                 FROM delegated_tasks dt
                 JOIN runs r ON r.id = dt.child_run_id
                 WHERE dt.status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')
                   AND r.status IN ('completed', 'failed', 'interrupted')
                 ORDER BY dt.created_at ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let task = row_to_delegated_task(row)?;
                let run_status_raw: String = row.get(23)?;
                let run_status = super::run_status_from_str(&run_status_raw)?;
                out.push((task, run_status));
            }
            Ok(out)
        })
        .await
    }

    /// Atomically claims all terminal, wake-eligible, pending tasks for `parent_thread_id` whose
    /// child threads have no remaining active sub-delegations (`waiting_for_children`).
    pub async fn claim_pending_wake_tasks(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<Vec<DelegatedTaskRecord>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let sql = format!(
                "SELECT {DELEGATED_TASK_SELECT_COLS} FROM delegated_tasks
                 WHERE parent_thread_id = ?1
                   AND completion_wake = 'always'
                   AND delivery_state = 'pending'
                   AND status IN ('completed', 'failed', 'cancelled', 'interrupted')
                 ORDER BY completed_at ASC, created_at ASC"
            );
            let mut stmt = tx.prepare(&sql)?;
            let mut rows = stmt.query([parent_thread_id.0.as_str()])?;
            let mut candidates = Vec::new();
            while let Some(row) = rows.next()? {
                candidates.push(row_to_delegated_task(row)?);
            }
            drop(rows);
            drop(stmt);

            let now = now_utc_iso8601();
            let mut claimed = Vec::new();
            for mut task in candidates {
                let active_grand = count_active_children_conn(&tx, &task.child_thread_id.0)?;
                if active_grand > 0 {
                    continue;
                }
                tx.execute(
                    "UPDATE delegated_tasks
                     SET delivery_state = 'claimed', updated_at = ?2
                     WHERE id = ?1 AND delivery_state = 'pending'",
                    params![task.id, now],
                )
                .map_err(|e| map_sqlite_err(e, "delegated_task"))?;
                task.delivery_state = DelegationDeliveryState::Claimed;
                task.updated_at = now.clone();
                claimed.push(task);
            }
            tx.commit()?;
            Ok(claimed)
        })
        .await
    }

    /// Transitions `delivery_state` for a batch of task IDs (optionally guarded by `from`).
    pub async fn mark_delegated_tasks_delivery_state(
        &self,
        ids: Vec<String>,
        from: Option<DelegationDeliveryState>,
        to: DelegationDeliveryState,
    ) -> Result<usize, StorageError> {
        if ids.is_empty() {
            return Ok(0);
        }
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let mut total = 0usize;
            for id in ids {
                let changed = if let Some(expected) = from {
                    tx.execute(
                        "UPDATE delegated_tasks
                         SET delivery_state = ?2, updated_at = ?3
                         WHERE id = ?1 AND delivery_state = ?4",
                        params![id, to.as_str(), now, expected.as_str()],
                    )
                    .map_err(|e| map_sqlite_err(e, "delegated_task"))?
                } else {
                    tx.execute(
                        "UPDATE delegated_tasks
                         SET delivery_state = ?2, updated_at = ?3
                         WHERE id = ?1",
                        params![id, to.as_str(), now],
                    )
                    .map_err(|e| map_sqlite_err(e, "delegated_task"))?
                };
                total += changed;
            }
            tx.commit()?;
            Ok(total)
        })
        .await
    }

    /// Counts currently active (non-terminal) delegated child tasks owned by `parent_thread_id`.
    pub async fn count_active_delegated_children(
        &self,
        parent_thread_id: ThreadId,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| count_active_children_conn(conn, &parent_thread_id.0))
            .await
    }

    /// Returns `true` if `thread_id` is a host-delegated subagent child recorded in
    /// `delegated_tasks` (returns `false` for `thread.fork` branches and Bot child threads).
    pub async fn is_delegated_child_thread(&self, thread_id: ThreadId) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM delegated_tasks WHERE child_thread_id = ?1 LIMIT 1",
                    [thread_id.0.as_str()],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    /// Walks `delegated_tasks(child_thread_id -> parent_thread_id)` ancestors to compute the
    /// cross-agent delegation nesting depth of `thread_id` (`0` for root, forked, and Bot threads;
    /// `1` for direct delegated children, etc., bounded against cycles).
    pub async fn compute_thread_delegation_depth(
        &self,
        thread_id: ThreadId,
    ) -> Result<u8, StorageError> {
        self.run(move |conn| {
            let mut depth: u8 = 0;
            let mut current = thread_id.0;
            for _ in 0..16 {
                let parent: Option<String> = conn
                    .query_row(
                        "SELECT parent_thread_id FROM delegated_tasks WHERE child_thread_id = ?1",
                        [current.as_str()],
                        |row| row.get(0),
                    )
                    .optional()?;
                match parent {
                    Some(pid) if !pid.is_empty() && pid != current => {
                        depth = depth.saturating_add(1);
                        current = pid;
                    }
                    _ => break,
                }
            }
            Ok(depth)
        })
        .await
    }

    /// Returns the most recent top-level `message-assistant` text persisted on `thread_id`
    /// (optionally scoped to `run_id`), used to build concise delegated task summaries.
    pub async fn latest_assistant_message_for_run(
        &self,
        thread_id: ThreadId,
        run_id: Option<RunId>,
    ) -> Result<Option<String>, StorageError> {
        self.run(move |conn| {
            let payload_json: Option<String> = if let Some(rid) = run_id {
                conn.query_row(
                    "SELECT payload_json FROM thread_events
                     WHERE thread_id = ?1 AND run_id = ?2 AND kind = 'message-assistant'
                     ORDER BY seq DESC LIMIT 1",
                    params![thread_id.0, rid.0],
                    |row| row.get(0),
                )
                .optional()?
            } else {
                conn.query_row(
                    "SELECT payload_json FROM thread_events
                     WHERE thread_id = ?1 AND kind = 'message-assistant'
                     ORDER BY seq DESC LIMIT 1",
                    [thread_id.0],
                    |row| row.get(0),
                )
                .optional()?
            };
            let Some(raw) = payload_json else {
                return Ok(None);
            };
            let val: serde_json::Value = serde_json::from_str(&raw)?;
            Ok(val
                .get("text")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned))
        })
        .await
    }
}
