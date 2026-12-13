//! Persistence operations for the `projects` table.

use pigcode_protocol::{ProjectId, ProjectSummary};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, decode_cursor, encode_cursor, map_sqlite_err, now_utc_iso8601,
};

/// Default page size for [`StorageHandle::list_projects`].
pub const DEFAULT_PROJECT_LIST_LIMIT: u32 = 100;

/// Maximum page size for [`StorageHandle::list_projects`].
pub const MAX_PROJECT_LIST_LIMIT: u32 = 500;

/// Input payload for creating a new project row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProject {
    pub id: Option<ProjectId>,
    pub root_path: String,
    pub name: String,
    pub created_at: Option<String>,
}

/// Filter and pagination options for listing projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectListQuery {
    pub include_archived: bool,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Paginated list of projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectPage {
    pub projects: Vec<ProjectSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProjectCursor {
    created_at: String,
    id: String,
}

fn detect_project_is_git(root_path: &str) -> Option<bool> {
    let path = std::path::Path::new(root_path.trim());
    if !path.exists() {
        return None;
    }
    Some(
        path.ancestors()
            .take(16)
            .any(|dir| dir.join(".git").exists()),
    )
}

fn row_to_project(row: &Row<'_>) -> rusqlite::Result<ProjectSummary> {
    let mut project = project_columns(row)?;
    project.is_git = project.root_path.as_deref().and_then(detect_project_is_git);
    Ok(project)
}

fn project_columns(row: &Row<'_>) -> rusqlite::Result<ProjectSummary> {
    Ok(ProjectSummary {
        id: ProjectId(row.get(0)?),
        root_path: Some(row.get(1)?),
        is_git: None,
        name: row.get(2)?,
        created_at: row.get(3)?,
        archived_at: row.get(4)?,
    })
}

pub(crate) fn create_project_conn(
    conn: &Connection,
    input: NewProject,
) -> Result<ProjectSummary, StorageError> {
    if input.root_path.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "project root_path must not be empty".to_owned(),
        ));
    }
    if input.name.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "project name must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| ProjectId(format!("proj_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);

    conn.execute(
        "INSERT INTO projects (id, root_path, name, created_at, archived_at)
         VALUES (?1, ?2, ?3, ?4, NULL)",
        params![id.0, input.root_path, input.name, created_at],
    )
    .map_err(|err| map_sqlite_err(err, "project"))?;

    let is_git = detect_project_is_git(&input.root_path);
    Ok(ProjectSummary {
        id,
        name: input.name,
        root_path: Some(input.root_path),
        is_git,
        created_at,
        archived_at: None,
    })
}

pub(crate) fn get_project_conn(
    conn: &Connection,
    id: &ProjectId,
) -> Result<Option<ProjectSummary>, StorageError> {
    conn.query_row(
        "SELECT id, root_path, name, created_at, archived_at
         FROM projects
         WHERE id = ?1",
        params![id.0],
        row_to_project,
    )
    .optional()
    .map_err(StorageError::from)
}

pub(crate) fn get_project_by_root_path_conn(
    conn: &Connection,
    root_path: &str,
) -> Result<Option<ProjectSummary>, StorageError> {
    conn.query_row(
        "SELECT id, root_path, name, created_at, archived_at
         FROM projects
         WHERE root_path = ?1",
        params![root_path],
        row_to_project,
    )
    .optional()
    .map_err(StorageError::from)
}

pub(crate) fn list_projects_conn(
    conn: &Connection,
    query: ProjectListQuery,
) -> Result<ProjectPage, StorageError> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_PROJECT_LIST_LIMIT)
        .clamp(1, MAX_PROJECT_LIST_LIMIT) as usize;
    let fetch_limit = (limit + 1) as i64;
    let cursor = query
        .cursor
        .as_deref()
        .map(decode_cursor::<ProjectCursor>)
        .transpose()?;

    let mut sql = String::from(
        "SELECT id, root_path, name, created_at, archived_at FROM projects WHERE is_bot_home = 0",
    );
    if !query.include_archived {
        sql.push_str(" AND archived_at IS NULL");
    }
    let mut values = Vec::<rusqlite::types::Value>::with_capacity(3);
    if let Some(cur) = cursor {
        sql.push_str(" AND (created_at, id) < (?, ?)");
        values.push(cur.created_at.into());
        values.push(cur.id.into());
    }
    sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
    values.push(fetch_limit.into());

    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows_out = Vec::with_capacity(limit + 1);
    for row in stmt.query_map(rusqlite::params_from_iter(values), project_columns)? {
        rows_out.push(row?);
    }
    let has_more = rows_out.len() > limit;
    if has_more {
        rows_out.truncate(limit);
    }
    let next_cursor = if has_more {
        rows_out
            .last()
            .map(|last| {
                encode_cursor(&ProjectCursor {
                    created_at: last.created_at.clone(),
                    id: last.id.0.clone(),
                })
            })
            .transpose()?
    } else {
        None
    };

    Ok(ProjectPage {
        projects: rows_out,
        next_cursor,
    })
}

pub(crate) fn update_project_name_conn(
    conn: &Connection,
    id: &ProjectId,
    name: String,
) -> Result<ProjectSummary, StorageError> {
    if name.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "project name must not be empty".to_owned(),
        ));
    }

    let affected = conn
        .execute(
            "UPDATE projects SET name = ?1 WHERE id = ?2",
            params![name, id.0],
        )
        .map_err(|err| map_sqlite_err(err, "project"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "project",
            id: id.0.clone(),
        });
    }

    get_project_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "project",
        id: id.0.clone(),
    })
}

pub(crate) fn archive_project_conn(
    conn: &Connection,
    id: &ProjectId,
    archived: bool,
) -> Result<ProjectSummary, StorageError> {
    let archived_at = archived.then(now_utc_iso8601);
    let affected = conn
        .execute(
            "UPDATE projects SET archived_at = ?1 WHERE id = ?2",
            params![archived_at, id.0],
        )
        .map_err(|err| map_sqlite_err(err, "project"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "project",
            id: id.0.clone(),
        });
    }

    get_project_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "project",
        id: id.0.clone(),
    })
}

pub(crate) fn delete_project_conn(conn: &Connection, id: &ProjectId) -> Result<bool, StorageError> {
    let affected = conn
        .execute("DELETE FROM projects WHERE id = ?1", params![id.0])
        .map_err(|err| map_sqlite_err(err, "project"))?;
    Ok(affected > 0)
}

impl StorageHandle {
    /// Creates a new project record (enforcing unique `root_path`).
    pub async fn create_project(&self, input: NewProject) -> Result<ProjectSummary, StorageError> {
        self.run(move |conn| create_project_conn(conn, input)).await
    }

    /// Fetches a project by its identifier.
    pub async fn get_project(&self, id: ProjectId) -> Result<Option<ProjectSummary>, StorageError> {
        self.run(move |conn| get_project_conn(conn, &id)).await
    }

    /// Fetches a project by its canonical root filesystem path.
    pub async fn get_project_by_root_path(
        &self,
        root_path: String,
    ) -> Result<Option<ProjectSummary>, StorageError> {
        self.run(move |conn| get_project_by_root_path_conn(conn, &root_path))
            .await
    }

    /// Lists projects with deterministic keyset pagination.
    pub async fn list_projects(
        &self,
        query: ProjectListQuery,
    ) -> Result<ProjectPage, StorageError> {
        let mut page = self
            .run(move |conn| list_projects_conn(conn, query))
            .await?;
        if page.projects.is_empty() {
            return Ok(page);
        }
        // An unavailable volume can block a metadata read for seconds. The
        // single database actor must remain free to ingest events and approvals.
        tokio::task::spawn_blocking(move || {
            for project in &mut page.projects {
                project.is_git = project.root_path.as_deref().and_then(detect_project_is_git);
            }
            page
        })
        .await
        .map_err(|error| StorageError::Io(std::io::Error::other(error)))
    }

    /// Renames an existing project.
    pub async fn update_project_name(
        &self,
        id: ProjectId,
        name: String,
    ) -> Result<ProjectSummary, StorageError> {
        self.run(move |conn| update_project_name_conn(conn, &id, name))
            .await
    }

    /// Archives or unarchives a project.
    pub async fn archive_project(
        &self,
        id: ProjectId,
        archived: bool,
    ) -> Result<ProjectSummary, StorageError> {
        self.run(move |conn| archive_project_conn(conn, &id, archived))
            .await
    }

    /// Deletes a project by ID (fails with [`StorageError::ForeignKeyViolation`] if still referenced).
    pub async fn delete_project(&self, id: ProjectId) -> Result<bool, StorageError> {
        self.run(move |conn| delete_project_conn(conn, &id)).await
    }
}
