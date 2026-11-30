//! Persistence operations for the `checkpoints` table.

use pigcode_protocol::{CheckpointId, CheckpointPhase, CheckpointSummary, RunId, ThreadId};
use rusqlite::{Connection, Row, params};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, checkpoint_phase_from_str, checkpoint_phase_to_str,
    map_sqlite_err, now_utc_iso8601,
};

/// Input payload for recording a new zero-pollution Git checkpoint metadata row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCheckpoint {
    pub id: Option<CheckpointId>,
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    pub phase: CheckpointPhase,
    pub git_ref: String,
    pub commit_sha: Option<String>,
    pub label: Option<String>,
    pub created_at: Option<String>,
}

fn row_to_checkpoint(row: &Row<'_>) -> Result<CheckpointSummary, StorageError> {
    let phase_raw: String = row.get(3)?;
    Ok(CheckpointSummary {
        id: CheckpointId(row.get(0)?),
        thread_id: ThreadId(row.get(1)?),
        run_id: row.get::<_, Option<String>>(2)?.map(RunId),
        phase: checkpoint_phase_from_str(&phase_raw)?,
        git_ref: row.get(4)?,
        commit_sha: row.get(5)?,
        label: row.get(6)?,
        created_at: row.get(7)?,
    })
}

pub(crate) fn create_checkpoint_conn(
    conn: &Connection,
    input: NewCheckpoint,
) -> Result<CheckpointSummary, StorageError> {
    if input.git_ref.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "checkpoint git_ref must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| CheckpointId(format!("cp_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);

    conn.execute(
        "INSERT INTO checkpoints (
            id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id.0,
            input.thread_id.0,
            input.run_id.as_ref().map(|r| r.0.as_str()),
            checkpoint_phase_to_str(input.phase),
            input.git_ref,
            input.commit_sha,
            input.label,
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "checkpoint"))?;

    Ok(CheckpointSummary {
        id,
        thread_id: input.thread_id,
        run_id: input.run_id,
        phase: input.phase,
        git_ref: input.git_ref,
        commit_sha: input.commit_sha,
        label: input.label,
        created_at,
    })
}

pub(crate) fn get_checkpoint_conn(
    conn: &Connection,
    id: &CheckpointId,
) -> Result<Option<CheckpointSummary>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
         FROM checkpoints
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_checkpoint(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_checkpoints_for_thread_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Vec<CheckpointSummary>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
         FROM checkpoints
         WHERE thread_id = ?1
         ORDER BY created_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query(params![thread_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_checkpoint(row)?);
    }
    Ok(out)
}

pub(crate) fn list_checkpoints_for_run_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    run_id: &RunId,
) -> Result<Vec<CheckpointSummary>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
         FROM checkpoints
         WHERE thread_id = ?1 AND run_id = ?2
         ORDER BY created_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query(params![thread_id.0, run_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_checkpoint(row)?);
    }
    Ok(out)
}

pub(crate) fn latest_checkpoint_for_thread_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    phase: Option<CheckpointPhase>,
) -> Result<Option<CheckpointSummary>, StorageError> {
    match phase {
        Some(p) => {
            let mut stmt = conn.prepare(
                "SELECT id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
                 FROM checkpoints
                 WHERE thread_id = ?1 AND phase = ?2
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
            )?;
            let mut rows = stmt.query(params![thread_id.0, checkpoint_phase_to_str(p)])?;
            match rows.next()? {
                Some(row) => Ok(Some(row_to_checkpoint(row)?)),
                None => Ok(None),
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT id, thread_id, run_id, phase, git_ref, commit_sha, label, created_at
                 FROM checkpoints
                 WHERE thread_id = ?1
                 ORDER BY created_at DESC, rowid DESC
                 LIMIT 1",
            )?;
            let mut rows = stmt.query(params![thread_id.0])?;
            match rows.next()? {
                Some(row) => Ok(Some(row_to_checkpoint(row)?)),
                None => Ok(None),
            }
        }
    }
}

pub(crate) fn delete_checkpoint_conn(
    conn: &Connection,
    id: &CheckpointId,
) -> Result<bool, StorageError> {
    let affected = conn
        .execute("DELETE FROM checkpoints WHERE id = ?1", params![id.0])
        .map_err(|err| map_sqlite_err(err, "checkpoint"))?;
    Ok(affected > 0)
}

impl StorageHandle {
    /// Persists a checkpoint metadata row.
    pub async fn create_checkpoint(
        &self,
        input: NewCheckpoint,
    ) -> Result<CheckpointSummary, StorageError> {
        self.run(move |conn| create_checkpoint_conn(conn, input))
            .await
    }

    /// Fetches a checkpoint by ID.
    pub async fn get_checkpoint(
        &self,
        id: CheckpointId,
    ) -> Result<Option<CheckpointSummary>, StorageError> {
        self.run(move |conn| get_checkpoint_conn(conn, &id)).await
    }

    /// Lists all checkpoints recorded for a thread in chronological order.
    pub async fn list_checkpoints_for_thread(
        &self,
        thread_id: ThreadId,
    ) -> Result<Vec<CheckpointSummary>, StorageError> {
        self.run(move |conn| list_checkpoints_for_thread_conn(conn, &thread_id))
            .await
    }

    /// Lists checkpoints recorded for a specific `(thread_id, run_id)` pair.
    pub async fn list_checkpoints_for_run(
        &self,
        thread_id: ThreadId,
        run_id: RunId,
    ) -> Result<Vec<CheckpointSummary>, StorageError> {
        self.run(move |conn| list_checkpoints_for_run_conn(conn, &thread_id, &run_id))
            .await
    }

    /// Fetches the most recent checkpoint for a thread, optionally filtered by `phase`.
    pub async fn latest_checkpoint_for_thread(
        &self,
        thread_id: ThreadId,
        phase: Option<CheckpointPhase>,
    ) -> Result<Option<CheckpointSummary>, StorageError> {
        self.run(move |conn| latest_checkpoint_for_thread_conn(conn, &thread_id, phase))
            .await
    }

    /// Deletes a checkpoint metadata row by ID.
    pub async fn delete_checkpoint(&self, id: CheckpointId) -> Result<bool, StorageError> {
        self.run(move |conn| delete_checkpoint_conn(conn, &id))
            .await
    }
}
