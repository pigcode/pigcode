//! Persistence operations for the `runs` table.

use pigcode_protocol::{CheckpointId, ErrorCode, RunId, RunStatus, RunSummary, ThreadId};
use rusqlite::{Connection, Row, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, error_code_from_str, error_code_to_str, map_sqlite_err,
    now_utc_iso8601, run_status_from_str, run_status_to_str,
};

/// Full database record from the `runs` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub id: RunId,
    pub thread_id: ThreadId,
    pub agent_session_id: String,
    pub status: RunStatus,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub error_code: Option<ErrorCode>,
    pub error_message: Option<String>,
    pub checkpoint_id: Option<CheckpointId>,
}

impl RunRecord {
    /// Projects this database row into the canonical wire [`RunSummary`].
    #[must_use]
    pub fn to_summary(&self) -> RunSummary {
        RunSummary {
            id: self.id.clone(),
            thread_id: self.thread_id.clone(),
            status: self.status,
            started_at: self.started_at.clone(),
            completed_at: self.completed_at.clone(),
            error_code: self.error_code,
            error_message: self.error_message.clone(),
            checkpoint_id: self.checkpoint_id.clone(),
        }
    }
}

/// Input payload for creating a new agent run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    pub id: Option<RunId>,
    pub thread_id: ThreadId,
    pub agent_session_id: String,
    pub status: RunStatus,
    pub started_at: Option<String>,
}

/// Status transition payload for an existing run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunStatusUpdate {
    pub status: RunStatus,
    pub completed_at: Option<String>,
    pub error_code: Option<ErrorCode>,
    pub error_message: Option<String>,
    pub checkpoint_id: Option<CheckpointId>,
}

/// Returns whether a [`RunStatus`] is terminal (`completed`, `failed`, or `interrupted`).
#[must_use]
pub const fn is_terminal_run_status(status: RunStatus) -> bool {
    matches!(
        status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Interrupted
    )
}

fn row_to_run(row: &Row<'_>) -> Result<RunRecord, StorageError> {
    let status_raw: String = row.get(3)?;
    let error_code_raw: Option<String> = row.get(6)?;
    Ok(RunRecord {
        id: RunId(row.get(0)?),
        thread_id: ThreadId(row.get(1)?),
        agent_session_id: row.get(2)?,
        status: run_status_from_str(&status_raw)?,
        started_at: row.get(4)?,
        completed_at: row.get(5)?,
        error_code: error_code_raw
            .as_deref()
            .map(error_code_from_str)
            .transpose()?,
        error_message: row.get(7)?,
        checkpoint_id: row.get::<_, Option<String>>(8)?.map(CheckpointId),
    })
}

pub(crate) fn create_run_in_tx(
    tx: &Transaction<'_>,
    input: NewRun,
) -> Result<RunRecord, StorageError> {
    if input.agent_session_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "run agent_session_id must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| RunId(format!("run_{}", Uuid::new_v4())));
    let started_at = input.started_at.unwrap_or_else(now_utc_iso8601);
    let completed_at = is_terminal_run_status(input.status).then(|| started_at.clone());

    tx.execute(
        "INSERT INTO runs (
            id, thread_id, agent_session_id, status, started_at,
            completed_at, error_code, error_message, checkpoint_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL)",
        params![
            id.0,
            input.thread_id.0,
            input.agent_session_id,
            run_status_to_str(input.status),
            started_at,
            completed_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "run"))?;

    // A later queued request must not steal the running turn's stop and approval target.
    let owner = if input.status == RunStatus::Queued {
        get_active_run_for_thread_conn(tx, &input.thread_id)?.map(|run| run.id)
    } else {
        None
    };
    tx.execute(
        "UPDATE threads SET last_run_id = ?1, updated_at = ?2 WHERE id = ?3",
        params![
            owner.as_ref().unwrap_or(&id).0,
            started_at,
            input.thread_id.0
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    Ok(RunRecord {
        id,
        thread_id: input.thread_id,
        agent_session_id: input.agent_session_id,
        status: input.status,
        started_at,
        completed_at,
        error_code: None,
        error_message: None,
        checkpoint_id: None,
    })
}

pub(crate) fn get_run_conn(
    conn: &Connection,
    id: &RunId,
) -> Result<Option<RunRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_session_id, status, started_at,
                completed_at, error_code, error_message, checkpoint_id
         FROM runs
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_run(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_runs_for_thread_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Vec<RunRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_session_id, status, started_at,
                completed_at, error_code, error_message, checkpoint_id
         FROM runs
         WHERE thread_id = ?1
         ORDER BY started_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query(params![thread_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_run(row)?);
    }
    Ok(out)
}

pub(crate) fn get_active_run_for_thread_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Option<RunRecord>, StorageError> {
    // Active and queued runs are bounded by scheduler capacity. Use the v1
    // status index rather than scanning every completed turn of a long thread.
    let mut stmt = conn.prepare_cached(
        "SELECT id, thread_id, agent_session_id, status, started_at,
                completed_at, error_code, error_message, checkpoint_id
         FROM runs INDEXED BY idx_runs_status
         WHERE thread_id = ?1
           AND status IN ('queued', 'running', 'waiting-approval', 'waiting-input')
         ORDER BY status = 'queued', started_at ASC, rowid ASC
         LIMIT 1",
    )?;
    let mut rows = stmt.query(params![thread_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_run(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_active_runs_conn(conn: &Connection) -> Result<Vec<RunRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_session_id, status, started_at,
                completed_at, error_code, error_message, checkpoint_id
         FROM runs
         WHERE status IN ('queued', 'running', 'waiting-approval', 'waiting-input')
         ORDER BY started_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_run(row)?);
    }
    Ok(out)
}

pub(crate) fn count_active_runs_conn(conn: &Connection) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM runs
         WHERE status IN ('queued', 'running', 'waiting-approval', 'waiting-input')",
        [],
        |row| row.get(0),
    )?;
    u32::try_from(count)
        .map_err(|_| StorageError::DataCorruption(format!("invalid active run count: {count}")))
}

pub(crate) fn update_run_status_in_tx(
    tx: &Transaction<'_>,
    id: &RunId,
    update: RunStatusUpdate,
) -> Result<RunRecord, StorageError> {
    let existing = get_run_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "run",
        id: id.0.clone(),
    })?;

    let now = now_utc_iso8601();
    let completed_at = if is_terminal_run_status(update.status) {
        update
            .completed_at
            .or(existing.completed_at)
            .or_else(|| Some(now.clone()))
    } else {
        update.completed_at.or(existing.completed_at)
    };
    let error_code_str = update
        .error_code
        .or(existing.error_code)
        .map(error_code_to_str)
        .transpose()?;
    let error_message = update.error_message.or(existing.error_message);
    let checkpoint_id = update.checkpoint_id.or(existing.checkpoint_id);

    tx.execute(
        "UPDATE runs
         SET status = ?1,
             completed_at = ?2,
             error_code = ?3,
             error_message = ?4,
             checkpoint_id = ?5
         WHERE id = ?6",
        params![
            run_status_to_str(update.status),
            completed_at,
            error_code_str,
            error_message,
            checkpoint_id.as_ref().map(|c| c.0.as_str()),
            id.0,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "run"))?;

    // A cancelled queue head may leave another request waiting. When the
    // queue is empty, retain the last run for the completed thread summary.
    let next = if is_terminal_run_status(update.status) {
        get_active_run_for_thread_conn(tx, &existing.thread_id)?.map(|run| run.id.0)
    } else {
        None
    };
    tx.execute(
        "UPDATE threads SET updated_at = ?1, last_run_id = COALESCE(?3, last_run_id) WHERE id = ?2",
        params![now, existing.thread_id.0, next],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    get_run_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "run",
        id: id.0.clone(),
    })
}

pub(crate) fn set_run_checkpoint_in_tx(
    tx: &Transaction<'_>,
    id: &RunId,
    checkpoint_id: &CheckpointId,
) -> Result<RunRecord, StorageError> {
    let affected = tx
        .execute(
            "UPDATE runs SET checkpoint_id = ?1 WHERE id = ?2",
            params![checkpoint_id.0, id.0],
        )
        .map_err(|err| map_sqlite_err(err, "run"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "run",
            id: id.0.clone(),
        });
    }
    get_run_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "run",
        id: id.0.clone(),
    })
}

impl StorageHandle {
    /// Creates a new run and atomically updates `threads.last_run_id` and `threads.updated_at`.
    pub async fn create_run(&self, input: NewRun) -> Result<RunRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let run = create_run_in_tx(&tx, input)?;
            tx.commit()?;
            Ok(run)
        })
        .await
    }

    /// Fetches a run by ID.
    pub async fn get_run(&self, id: RunId) -> Result<Option<RunRecord>, StorageError> {
        self.run(move |conn| get_run_conn(conn, &id)).await
    }

    /// Lists all runs belonging to a thread in chronological order.
    pub async fn list_runs_for_thread(
        &self,
        thread_id: ThreadId,
    ) -> Result<Vec<RunRecord>, StorageError> {
        self.run(move |conn| list_runs_for_thread_conn(conn, &thread_id))
            .await
    }

    /// Returns the executing or waiting-for-input run, falling back to the queue head.
    pub async fn get_active_run_for_thread(
        &self,
        thread_id: ThreadId,
    ) -> Result<Option<RunRecord>, StorageError> {
        self.run(move |conn| get_active_run_for_thread_conn(conn, &thread_id))
            .await
    }

    /// Lists all non-terminal runs across the host.
    pub async fn list_active_runs(&self) -> Result<Vec<RunRecord>, StorageError> {
        self.run(|conn| list_active_runs_conn(conn)).await
    }

    /// Counts all non-terminal runs across the host (for `host.status`).
    pub async fn count_active_runs(&self) -> Result<u32, StorageError> {
        self.run(|conn| count_active_runs_conn(conn)).await
    }

    /// Transitions a run's status (and optional error/checkpoint metadata) and refreshes `threads.updated_at`.
    pub async fn update_run_status(
        &self,
        id: RunId,
        update: RunStatusUpdate,
    ) -> Result<RunRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = update_run_status_in_tx(&tx, &id, update)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Attaches a checkpoint ID to an existing run.
    pub async fn set_run_checkpoint(
        &self,
        id: RunId,
        checkpoint_id: CheckpointId,
    ) -> Result<RunRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = set_run_checkpoint_in_tx(&tx, &id, &checkpoint_id)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }
}
