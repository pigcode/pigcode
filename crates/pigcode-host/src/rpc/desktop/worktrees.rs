//! Desktop Git Worktree session workspace management RPC handlers
//! (`worktree.list`, `worktree.create`, `worktree.remove`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pigcode_protocol::domain::{HostEvent, WorktreeStatus, WorktreeSummary};
use pigcode_protocol::methods::{
    WorktreeCreateParams, WorktreeCreateResult, WorktreeListParams, WorktreeListResult,
    WorktreeRemoveParams, WorktreeRemoveResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;
use tracing::warn;

use crate::git::{
    CreateWorktreeRequest, GitError, RemoveWorktreeRequest, create_worktree,
    discover_external_worktrees, normalize_git_path, remove_worktree,
};
use crate::rpc::desktop::{
    DesktopRpcInner, RpcResult, decode_required_params, encode_result, map_git_error,
    map_storage_error,
};
use crate::storage::{NewWorktree, ThreadPatch};

/// Prefix assigned by RFC 02 §4.2 to read-only discovered external worktrees.
const EXTERNAL_WORKTREE_ID_PREFIX: &str = "wt_external_";

/// `worktree.list` — lists active managed worktrees for a project merged with read-only external
/// Git worktrees discovered via `git worktree list --porcelain -z`.
pub(crate) async fn worktree_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: WorktreeListParams = decode_required_params(params)?;
    if parsed.project_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "projectId must not be empty",
        ));
    }

    let project = inner
        .deps
        .storage
        .get_project(parsed.project_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("project not found: {}", parsed.project_id.0),
            )
        })?;

    let mut worktrees = inner
        .deps
        .storage
        .list_worktrees(project.id.clone(), false)
        .await
        .map_err(map_storage_error)?;

    if let Some(root_path) = project.root_path.as_deref() {
        let known_paths: Vec<PathBuf> = worktrees.iter().map(|w| PathBuf::from(&w.path)).collect();
        let mut seen_ids: HashSet<String> = worktrees.iter().map(|w| w.id.0.clone()).collect();

        match discover_external_worktrees(
            &inner.deps.git_cli,
            &project.id,
            Path::new(root_path),
            &known_paths,
        )
        .await
        {
            Ok(discovered) => {
                for ext in discovered {
                    if !seen_ids.insert(ext.id.0.clone()) {
                        continue;
                    }
                    worktrees.push(WorktreeSummary {
                        id: ext.id,
                        project_id: ext.project_id,
                        thread_id: None,
                        path: normalize_git_path(&ext.path),
                        branch: ext.branch,
                        cwd: Some(normalize_git_path(&ext.cwd)),
                        status: WorktreeStatus::Active,
                        external: true,
                        created_at: project.created_at.clone(),
                        removed_at: None,
                    });
                }
            }
            Err(GitError::NotAGitRepository { .. } | GitError::InvalidPath { .. }) => {
                // Non-git projects legitimately have no external Git worktrees.
            }
            Err(err) => {
                return Err(map_git_error(err));
            }
        }
    }

    encode_result(&WorktreeListResult { worktrees })
}

/// `worktree.create` — creates a new managed Git worktree (with CAS branch creation, `.worktreeinclude`
/// copying, and full rollback on failure), persists it in SQLite, and optionally binds it to a thread.
pub(crate) async fn worktree_create(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: WorktreeCreateParams = decode_required_params(params)?;
    if parsed.project_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "projectId must not be empty",
        ));
    }
    if parsed.branch.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::GitInvalidBranchName,
            "branch must not be empty",
        ));
    }

    let project = inner
        .deps
        .storage
        .get_project(parsed.project_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("project not found: {}", parsed.project_id.0),
            )
        })?;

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
            "cannot create a worktree inside an internal Bot home project",
        ));
    }

    let project_root = project.root_path.as_deref().ok_or_else(|| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("project `{}` is missing rootPath", project.id.0),
        )
    })?;

    if let Some(thread_id) = &parsed.thread_id {
        let thread = inner
            .deps
            .storage
            .get_thread(thread_id.clone())
            .await
            .map_err(map_storage_error)?
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::NotFound,
                    format!("thread not found: {}", thread_id.0),
                )
            })?;
        if thread.project_id != project.id {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "thread `{}` does not belong to project `{}`",
                    thread_id.0, project.id.0
                ),
            ));
        }
        if matches!(
            inner
                .deps
                .storage
                .get_thread_bot_kind(thread_id)
                .await
                .map_err(map_storage_error)?,
            Some((Some(_), _))
        ) {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                format!(
                    "cannot attach a manual worktree to Bot thread `{}`",
                    thread_id.0
                ),
            ));
        }
        if inner.deps.scheduler.is_thread_busy(thread_id) {
            return Err(RpcError::new(
                ErrorCode::ThreadBusy,
                format!(
                    "cannot attach worktree while thread `{}` has an active or queued run",
                    thread_id.0
                ),
            ));
        }
    }

    let created = create_worktree(
        &inner.deps.git_cli,
        &CreateWorktreeRequest {
            project_path: PathBuf::from(project_root),
            branch: parsed.branch,
            base_ref: parsed.base_ref,
        },
    )
    .await
    .map_err(map_git_error)?;

    let stored = match inner
        .deps
        .storage
        .create_worktree(NewWorktree {
            id: None,
            project_id: project.id.clone(),
            thread_id: parsed.thread_id.clone(),
            path: normalize_git_path(&created.path),
            branch: Some(created.branch.clone()),
            cwd: Some(normalize_git_path(&created.cwd)),
            external: false,
            created_at: None,
        })
        .await
    {
        Ok(wt) => wt,
        Err(db_err) => {
            // Roll back disk checkout so DB failure never leaks orphaned worktree directories.
            if let Err(rm_err) = remove_worktree(
                &inner.deps.git_cli,
                &RemoveWorktreeRequest {
                    project_path: PathBuf::from(project_root),
                    worktree_path: created.path.clone(),
                    external: false,
                    force: true,
                },
            )
            .await
            {
                warn!(
                    path = %created.path.display(),
                    error = %rm_err,
                    "failed to roll back newly created git worktree after DB error"
                );
            }
            return Err(map_storage_error(db_err));
        }
    };

    if let Some(thread_id) = parsed.thread_id {
        let updated_thread = inner
            .deps
            .storage
            .update_thread(
                thread_id,
                ThreadPatch {
                    worktree_id: Some(Some(stored.id.clone())),
                    ..ThreadPatch::default()
                },
            )
            .await
            .map_err(map_storage_error)?
            .into_summary(inner.host_id());
        inner.emit_host_event(HostEvent::ThreadChanged {
            thread: updated_thread,
        });
    }

    encode_result(&WorktreeCreateResult { worktree: stored })
}

/// `worktree.remove` — safely removes a managed Git worktree after verifying it is not external,
/// has no bound threads, has no active runs, and has no untracked ignored files unless `force = true`.
pub(crate) async fn worktree_remove(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: WorktreeRemoveParams = decode_required_params(params)?;
    if parsed.worktree_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "worktreeId must not be empty",
        ));
    }

    if parsed
        .worktree_id
        .0
        .starts_with(EXTERNAL_WORKTREE_ID_PREFIX)
    {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "external worktrees are read-only and cannot be removed",
        ));
    }

    let Some(wt) = inner
        .deps
        .storage
        .get_worktree(parsed.worktree_id.clone())
        .await
        .map_err(map_storage_error)?
    else {
        return encode_result(&WorktreeRemoveResult { removed: false });
    };

    if wt.external {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "external worktrees are read-only and cannot be removed",
        ));
    }

    if wt.status == WorktreeStatus::Deleted {
        return encode_result(&WorktreeRemoveResult { removed: false });
    }

    let bound_threads = inner
        .deps
        .storage
        .count_threads_using_worktree(wt.id.clone())
        .await
        .map_err(map_storage_error)?;
    if bound_threads > 0 {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            format!(
                "worktree `{}` is still referenced by {bound_threads} thread(s)",
                wt.id.0
            ),
        ));
    }

    if inner.deps.checkpoints.active_run_count(Path::new(&wt.path)) > 0 {
        return Err(RpcError::new(
            ErrorCode::ThreadBusy,
            format!("worktree `{}` currently has active agent runs", wt.id.0),
        ));
    }

    let project = inner
        .deps
        .storage
        .get_project(wt.project_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("owning project not found: {}", wt.project_id.0),
            )
        })?;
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
            "cannot remove a worktree inside an internal Bot home project",
        ));
    }

    let project_root = project.root_path.as_deref().ok_or_else(|| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("project `{}` is missing rootPath", project.id.0),
        )
    })?;

    remove_worktree(
        &inner.deps.git_cli,
        &RemoveWorktreeRequest {
            project_path: PathBuf::from(project_root),
            worktree_path: PathBuf::from(&wt.path),
            external: wt.external,
            force: parsed.force,
        },
    )
    .await
    .map_err(map_git_error)?;

    let _deleted = inner
        .deps
        .storage
        .mark_worktree_deleted(wt.id)
        .await
        .map_err(map_storage_error)?;

    encode_result(&WorktreeRemoveResult { removed: true })
}
