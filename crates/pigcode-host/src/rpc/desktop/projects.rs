//! Desktop project management RPC handlers (`project.list`, `project.add`, `project.remove`).

use std::path::Path;

use pigcode_protocol::domain::{DeviceRole, HostEvent};
use pigcode_protocol::methods::{
    ProjectAddParams, ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::git::{canonicalize_or_normalize, normalize_git_path};
use crate::rpc::desktop::{
    DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params, encode_result,
    map_storage_error,
};
use crate::storage::{
    MAX_THREAD_LIST_LIMIT, NewProject, ProjectListQuery, StorageError, ThreadListQuery,
};

/// `project.list` — returns active projects with FULL unredacted `rootPath` for Desktop clients.
pub(crate) async fn project_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ProjectListParams = decode_optional_params(params)?;
    if parsed.limit == Some(0) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "limit must be greater than zero",
        ));
    }

    let page = inner
        .deps
        .storage
        .list_projects(ProjectListQuery {
            include_archived: false,
            cursor: parsed.cursor,
            limit: parsed.limit,
        })
        .await
        .map_err(map_storage_error)?;

    let projects = page
        .projects
        .into_iter()
        .map(|p| p.for_role(DeviceRole::Desktop))
        .collect();

    encode_result(&ProjectListResult {
        projects,
        next_cursor: page.next_cursor,
    })
}

/// `project.add` — validates and registers a local project directory (or unarchives a previously
/// archived project at the same canonical root path), broadcasting `project.changed`.
pub(crate) async fn project_add(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ProjectAddParams = decode_required_params(params)?;
    let raw_path = parsed.root_path.trim();
    if raw_path.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "rootPath must not be empty",
        ));
    }

    let path = Path::new(raw_path);
    let meta = std::fs::metadata(path).map_err(|err| {
        RpcError::new(
            ErrorCode::InvalidParams,
            format!("project rootPath `{raw_path}` is not accessible: {err}"),
        )
    })?;
    if !meta.is_dir() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("project rootPath `{raw_path}` is not a directory"),
        ));
    }

    let canonical = canonicalize_or_normalize(path);
    let normalized_root = normalize_git_path(&canonical);
    let explicit_name = parsed
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let default_name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Project")
        .to_owned();

    if let Some(existing) = inner
        .deps
        .storage
        .get_project_by_root_path(normalized_root.clone())
        .await
        .map_err(map_storage_error)?
    {
        if existing.archived_at.is_some() {
            let mut restored = inner
                .deps
                .storage
                .archive_project(existing.id.clone(), false)
                .await
                .map_err(map_storage_error)?;
            if let Some(new_name) = explicit_name {
                restored = inner
                    .deps
                    .storage
                    .update_project_name(restored.id.clone(), new_name)
                    .await
                    .map_err(map_storage_error)?;
            }
            let summary = restored.for_role(DeviceRole::Desktop);
            inner.emit_host_event(HostEvent::ProjectChanged {
                project: summary.clone(),
                removed: false,
            });
            return encode_result(&ProjectAddResult { project: summary });
        }

        return Err(RpcError::new(
            ErrorCode::Conflict,
            format!("project already exists at `{normalized_root}`"),
        ));
    }

    let project = inner
        .deps
        .storage
        .create_project(NewProject {
            id: None,
            root_path: normalized_root,
            name: explicit_name.unwrap_or(default_name),
            created_at: None,
        })
        .await
        .map_err(map_storage_error)?
        .for_role(DeviceRole::Desktop);

    inner.emit_host_event(HostEvent::ProjectChanged {
        project: project.clone(),
        removed: false,
    });

    encode_result(&ProjectAddResult { project })
}

/// `project.remove` — removes a project when no thread is actively running; hard-deletes when
/// unreferenced, or archives when historical threads/worktrees remain bound via foreign keys.
pub(crate) async fn project_remove(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ProjectRemoveParams = decode_required_params(params)?;
    if parsed.project_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "projectId must not be empty",
        ));
    }

    let Some(project) = inner
        .deps
        .storage
        .get_project(parsed.project_id.clone())
        .await
        .map_err(map_storage_error)?
    else {
        return encode_result(&ProjectRemoveResult { removed: false });
    };

    if inner
        .deps
        .storage
        .is_project_bot_home(&project.id)
        .await
        .map_err(map_storage_error)?
        == Some(true)
    {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "cannot remove a Bot's internal home project",
        ));
    }

    // Refuse removal while any Bot thread referencing this project has an active or queued run
    // (`list_threads` excludes Bot threads, so check them explicitly).
    for bot_tid in inner
        .deps
        .storage
        .list_bot_thread_ids_for_project(&project.id)
        .await
        .map_err(map_storage_error)?
    {
        if inner.deps.scheduler.is_thread_busy(&bot_tid) {
            return Err(RpcError::new(
                ErrorCode::ThreadBusy,
                format!(
                    "cannot remove project `{}` while Bot thread `{}` has an active or queued run",
                    project.id.0, bot_tid.0
                ),
            ));
        }
    }

    // Refuse removal while any thread in this project has a running or queued Agent turn, and
    // collect every thread ID so active CUA sessions are closed and cached user MCP leases revoked.
    let mut cursor: Option<String> = None;
    let mut project_thread_ids = Vec::new();
    loop {
        let page = inner
            .deps
            .storage
            .list_threads(ThreadListQuery {
                host_id: inner.host_id(),
                project_id: Some(project.id.clone()),
                include_archived: true,
                cursor: cursor.clone(),
                limit: Some(MAX_THREAD_LIST_LIMIT),
            })
            .await
            .map_err(map_storage_error)?;

        for thread in &page.threads {
            if inner.deps.scheduler.is_thread_busy(&thread.id) {
                return Err(RpcError::new(
                    ErrorCode::ThreadBusy,
                    format!(
                        "cannot remove project `{}` while thread `{}` has an active or queued run",
                        project.id.0, thread.id.0
                    ),
                ));
            }
            project_thread_ids.push(thread.id.clone());
        }

        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }

    match inner.deps.storage.delete_project(project.id.clone()).await {
        Ok(removed) => {
            if removed {
                for tid in &project_thread_ids {
                    inner.deps.scheduler.emit_cua_session_closed(&tid.0);
                    inner.deps.scheduler.revoke_user_mcp_lease(tid);
                }
                inner.emit_host_event(HostEvent::ProjectChanged {
                    project: project.for_role(DeviceRole::Desktop),
                    removed: true,
                });
            }
            encode_result(&ProjectRemoveResult { removed })
        }
        Err(StorageError::ForeignKeyViolation(_)) => {
            for tid in &project_thread_ids {
                inner.deps.scheduler.revoke_user_mcp_lease(tid);
            }
            if project.archived_at.is_none() {
                let archived = inner
                    .deps
                    .storage
                    .archive_project(project.id.clone(), true)
                    .await
                    .map_err(map_storage_error)?
                    .for_role(DeviceRole::Desktop);
                for tid in &project_thread_ids {
                    inner.deps.scheduler.emit_cua_session_closed(&tid.0);
                }
                inner.emit_host_event(HostEvent::ProjectChanged {
                    project: archived,
                    removed: true,
                });
                encode_result(&ProjectRemoveResult { removed: true })
            } else {
                encode_result(&ProjectRemoveResult { removed: false })
            }
        }
        Err(err) => Err(map_storage_error(err)),
    }
}
