//! Persistence operations for the `worktrees` table.

use pigcode_protocol::{ProjectId, ThreadId, WorktreeId, WorktreeStatus, WorktreeSummary};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, bool_to_i64, i64_to_bool, i64_to_u64, map_sqlite_err,
    now_utc_iso8601, worktree_status_from_str, worktree_status_to_str,
};

/// Input payload for registering a new session workspace Git worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorktree {
    pub id: Option<WorktreeId>,
    pub project_id: ProjectId,
    pub thread_id: Option<ThreadId>,
    pub path: String,
    pub branch: Option<String>,
    pub cwd: Option<String>,
    pub external: bool,
    pub created_at: Option<String>,
}

fn row_to_worktree(row: &Row<'_>) -> Result<WorktreeSummary, StorageError> {
    let status_raw: String = row.get(6)?;
    let external_raw: i64 = row.get(7)?;
    Ok(WorktreeSummary {
        id: WorktreeId(row.get(0)?),
        project_id: ProjectId(row.get(1)?),
        thread_id: row.get::<_, Option<String>>(2)?.map(ThreadId),
        path: row.get(3)?,
        branch: row.get(4)?,
        cwd: row.get(5)?,
        status: worktree_status_from_str(&status_raw)?,
        external: i64_to_bool(external_raw, "worktrees.external")?,
        created_at: row.get(8)?,
        removed_at: row.get(9)?,
    })
}

pub(crate) fn create_worktree_conn(
    conn: &Connection,
    input: NewWorktree,
) -> Result<WorktreeSummary, StorageError> {
    if input.path.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "worktree path must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| WorktreeId(format!("wt_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    let status = WorktreeStatus::Active;

    conn.execute(
        "INSERT INTO worktrees (
            id, project_id, thread_id, path, branch, cwd, status, external, created_at, removed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
        params![
            id.0,
            input.project_id.0,
            input.thread_id.as_ref().map(|t| t.0.as_str()),
            input.path,
            input.branch,
            input.cwd,
            worktree_status_to_str(status),
            bool_to_i64(input.external),
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "worktree"))?;

    Ok(WorktreeSummary {
        id,
        project_id: input.project_id,
        thread_id: input.thread_id,
        path: input.path,
        branch: input.branch,
        cwd: input.cwd,
        status,
        external: input.external,
        created_at,
        removed_at: None,
    })
}

pub(crate) fn get_worktree_conn(
    conn: &Connection,
    id: &WorktreeId,
) -> Result<Option<WorktreeSummary>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, thread_id, path, branch, cwd, status, external, created_at, removed_at
         FROM worktrees
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_worktree(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn get_active_worktree_by_path_conn(
    conn: &Connection,
    project_id: &ProjectId,
    path: &str,
) -> Result<Option<WorktreeSummary>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, project_id, thread_id, path, branch, cwd, status, external, created_at, removed_at
         FROM worktrees
         WHERE project_id = ?1 AND path = ?2 AND status <> 'deleted'",
    )?;
    let mut rows = stmt.query(params![project_id.0, path])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_worktree(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_worktrees_conn(
    conn: &Connection,
    project_id: &ProjectId,
    include_deleted: bool,
) -> Result<Vec<WorktreeSummary>, StorageError> {
    let sql = if include_deleted {
        "SELECT id, project_id, thread_id, path, branch, cwd, status, external, created_at, removed_at
         FROM worktrees
         WHERE project_id = ?1
         ORDER BY created_at DESC, id DESC"
    } else {
        "SELECT id, project_id, thread_id, path, branch, cwd, status, external, created_at, removed_at
         FROM worktrees
         WHERE project_id = ?1 AND status <> 'deleted'
         ORDER BY created_at DESC, id DESC"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![project_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_worktree(row)?);
    }
    Ok(out)
}

pub(crate) fn mark_worktree_deleted_conn(
    conn: &Connection,
    id: &WorktreeId,
    removed_at: Option<String>,
) -> Result<WorktreeSummary, StorageError> {
    let ts = removed_at.unwrap_or_else(now_utc_iso8601);
    let affected = conn
        .execute(
            "UPDATE worktrees
             SET status = 'deleted', removed_at = COALESCE(removed_at, ?1)
             WHERE id = ?2",
            params![ts, id.0],
        )
        .map_err(|err| map_sqlite_err(err, "worktree"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "worktree",
            id: id.0.clone(),
        });
    }
    get_worktree_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "worktree",
        id: id.0.clone(),
    })
}

pub(crate) fn set_worktree_origin_thread_conn(
    conn: &Connection,
    id: &WorktreeId,
    thread_id: Option<&ThreadId>,
) -> Result<WorktreeSummary, StorageError> {
    let affected = conn
        .execute(
            "UPDATE worktrees SET thread_id = ?1 WHERE id = ?2",
            params![thread_id.map(|t| t.0.as_str()), id.0],
        )
        .map_err(|err| map_sqlite_err(err, "worktree"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "worktree",
            id: id.0.clone(),
        });
    }
    get_worktree_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "worktree",
        id: id.0.clone(),
    })
}

pub(crate) fn count_threads_using_worktree_conn(
    conn: &Connection,
    id: &WorktreeId,
) -> Result<u64, StorageError> {
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM threads WHERE worktree_id = ?1",
            params![id.0],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0);
    i64_to_u64(count, "worktree_thread_count")
}

impl StorageHandle {
    /// Registers an active Git worktree (enforcing partial unique index on active `(project_id, path)`).
    pub async fn create_worktree(
        &self,
        input: NewWorktree,
    ) -> Result<WorktreeSummary, StorageError> {
        self.run(move |conn| create_worktree_conn(conn, input))
            .await
    }

    /// Fetches a worktree by ID.
    pub async fn get_worktree(
        &self,
        id: WorktreeId,
    ) -> Result<Option<WorktreeSummary>, StorageError> {
        self.run(move |conn| get_worktree_conn(conn, &id)).await
    }

    /// Fetches the active (non-deleted) worktree at `(project_id, path)`.
    pub async fn get_active_worktree_by_path(
        &self,
        project_id: ProjectId,
        path: String,
    ) -> Result<Option<WorktreeSummary>, StorageError> {
        self.run(move |conn| get_active_worktree_by_path_conn(conn, &project_id, &path))
            .await
    }

    /// Lists worktrees belonging to a project.
    pub async fn list_worktrees(
        &self,
        project_id: ProjectId,
        include_deleted: bool,
    ) -> Result<Vec<WorktreeSummary>, StorageError> {
        self.run(move |conn| list_worktrees_conn(conn, &project_id, include_deleted))
            .await
    }

    /// Marks a worktree as `deleted` (freeing its `(project_id, path)` slot in the partial unique index).
    pub async fn mark_worktree_deleted(
        &self,
        id: WorktreeId,
    ) -> Result<WorktreeSummary, StorageError> {
        self.run(move |conn| mark_worktree_deleted_conn(conn, &id, None))
            .await
    }

    /// Associates or clears the origin `thread_id` on a worktree record.
    pub async fn set_worktree_origin_thread(
        &self,
        id: WorktreeId,
        thread_id: Option<ThreadId>,
    ) -> Result<WorktreeSummary, StorageError> {
        self.run(move |conn| set_worktree_origin_thread_conn(conn, &id, thread_id.as_ref()))
            .await
    }

    /// Counts how many threads currently reference `worktree_id`.
    pub async fn count_threads_using_worktree(&self, id: WorktreeId) -> Result<u64, StorageError> {
        self.run(move |conn| count_threads_using_worktree_conn(conn, &id))
            .await
    }
}
