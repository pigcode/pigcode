//! Desktop zero-pollution Checkpoint management RPC handlers
//! (`checkpoint.list`, `checkpoint.create`, `checkpoint.diff`, `checkpoint.restore`).

use std::path::{Path, PathBuf};

use pigcode_protocol::domain::{
    CheckpointId, CheckpointPhase, CheckpointSummary, HostEvent, ProjectSummary,
    ThreadEventPayload, ThreadId, WorktreeStatus,
};
use pigcode_protocol::methods::{
    CheckpointCreateParams, CheckpointCreateResult, CheckpointDiffParams, CheckpointListParams,
    CheckpointListResult, CheckpointRestoreParams, CheckpointRestoreResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::git::{
    CaptureCheckpointRequest, DiffPageRequest, EMPTY_TREE_SHA, RestoreCheckpointRequest,
    diff_checkpoints, diff_working_tree, resolve_repo_layout,
};
use crate::rpc::desktop::{
    DesktopRpcInner, RpcResult, decode_required_params, encode_result, map_git_error,
    map_storage_error,
};
use crate::storage::{NewCheckpoint, NewThreadEvent, ThreadRecord};

struct ResolvedWorkspace {
    thread: ThreadRecord,
    project: ProjectSummary,
    workspace_path: PathBuf,
}

async fn resolve_thread_workspace(
    inner: &DesktopRpcInner,
    thread_id: &ThreadId,
    historical: bool,
) -> Result<ResolvedWorkspace, RpcError> {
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

    let project = inner
        .deps
        .storage
        .get_project(thread.project_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("project not found: {}", thread.project_id.0),
            )
        })?;

    let project_root = project.root_path.as_deref().ok_or_else(|| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("project `{}` is missing rootPath", project.id.0),
        )
    })?;

    let workspace_path = if let Some(wt_id) = &thread.worktree_id {
        match inner
            .deps
            .storage
            .get_worktree(wt_id.clone())
            .await
            .map_err(map_storage_error)?
        {
            Some(wt) if wt.status == WorktreeStatus::Active => {
                PathBuf::from(wt.cwd.unwrap_or(wt.path))
            }
            _ => {
                if !historical
                    && inner
                        .deps
                        .storage
                        .get_bot_by_thread(thread_id)
                        .await
                        .map_err(map_storage_error)?
                        .is_some()
                {
                    return Err(RpcError::new(
                        ErrorCode::NotFound,
                        "the Bot thread's worktree is no longer available",
                    ));
                }
                PathBuf::from(project_root)
            }
        }
    } else {
        PathBuf::from(project_root)
    };

    Ok(ResolvedWorkspace {
        thread,
        project,
        workspace_path,
    })
}

async fn load_thread_checkpoint(
    inner: &DesktopRpcInner,
    thread_id: &ThreadId,
    checkpoint_id: &CheckpointId,
) -> Result<CheckpointSummary, RpcError> {
    let cp = inner
        .deps
        .storage
        .get_checkpoint(checkpoint_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("checkpoint not found: {}", checkpoint_id.0),
            )
        })?;
    if &cp.thread_id != thread_id {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!(
                "checkpoint `{}` does not belong to thread `{}`",
                checkpoint_id.0, thread_id.0
            ),
        ));
    }
    Ok(cp)
}

fn checkpoint_revision(cp: &CheckpointSummary) -> &str {
    cp.commit_sha
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&cp.git_ref)
}

/// `checkpoint.list` — lists all recorded checkpoints for `threadId` in chronological order.
pub(crate) async fn checkpoint_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: CheckpointListParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    if inner
        .deps
        .storage
        .get_thread(parsed.thread_id.clone())
        .await
        .map_err(map_storage_error)?
        .is_none()
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("thread not found: {}", parsed.thread_id.0),
        ));
    }

    let checkpoints = inner
        .deps
        .storage
        .list_checkpoints_for_thread(parsed.thread_id)
        .await
        .map_err(map_storage_error)?;

    encode_result(&CheckpointListResult { checkpoints })
}

/// `checkpoint.create` — captures a zero-pollution `manual` workspace snapshot without touching
/// `.git/index` or `HEAD`, records it in SQLite, and broadcasts `checkpoint-created` + `thread.changed`.
pub(crate) async fn checkpoint_create(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: CheckpointCreateParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    let resolved = resolve_thread_workspace(inner, &parsed.thread_id, false).await?;
    let captured = inner
        .deps
        .checkpoints
        .capture_checkpoint(&CaptureCheckpointRequest {
            workspace_path: resolved.workspace_path,
            thread_id: resolved.thread.id.clone(),
            run_id: None,
            phase: CheckpointPhase::Manual,
            label: parsed.label.clone(),
            timeout: None,
        })
        .await
        .map_err(map_git_error)?;

    let summary = inner
        .deps
        .storage
        .create_checkpoint(NewCheckpoint {
            id: None,
            thread_id: resolved.thread.id.clone(),
            run_id: None,
            phase: CheckpointPhase::Manual,
            git_ref: captured.git_ref,
            commit_sha: Some(captured.commit_sha),
            label: parsed.label,
            created_at: None,
        })
        .await
        .map_err(map_storage_error)?;

    let event = inner
        .deps
        .storage
        .append_event(NewThreadEvent::new(
            resolved.thread.id.clone(),
            None,
            ThreadEventPayload::CheckpointCreated {
                checkpoint_id: summary.id.clone(),
                phase: CheckpointPhase::Manual,
                label: summary.label.clone(),
            },
        ))
        .await
        .map_err(map_storage_error)?;

    inner.emit_host_event(HostEvent::ThreadEvent { event });
    if let Some(updated_thread) = inner
        .deps
        .storage
        .get_thread_summary(resolved.thread.id, inner.host_id())
        .await
        .map_err(map_storage_error)?
    {
        inner.emit_host_event(HostEvent::ThreadChanged {
            thread: updated_thread,
        });
    }

    encode_result(&CheckpointCreateResult {
        checkpoint: summary,
    })
}

/// `checkpoint.diff` — computes either:
/// - Historical checkpoint diff via `--git-dir <gitCommonDir>` when `toCheckpointId` is present
///   (readable even if the thread's original worktree was deleted), or
/// - Live working-tree diff (including untracked files & empty repos via `EMPTY_TREE`) when
///   `toCheckpointId` is omitted.
pub(crate) async fn checkpoint_diff(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: CheckpointDiffParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.limit_bytes == Some(0) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "limitBytes must be greater than zero",
        ));
    }

    let resolved =
        resolve_thread_workspace(inner, &parsed.thread_id, parsed.to_checkpoint_id.is_some())
            .await?;
    let from_cp = match &parsed.from_checkpoint_id {
        Some(id) => Some(load_thread_checkpoint(inner, &resolved.thread.id, id).await?),
        None => None,
    };
    let to_cp = match &parsed.to_checkpoint_id {
        Some(id) => Some(load_thread_checkpoint(inner, &resolved.thread.id, id).await?),
        None => None,
    };

    let page = DiffPageRequest {
        cursor: parsed.cursor,
        limit_bytes: parsed.limit_bytes.map(|n| n as usize),
        max_lines: None,
    };

    let diff_result = if let Some(to) = to_cp {
        // Historical checkpoint diff via shared `--git-dir`: fall back to project root if worktree was removed.
        let layout = match resolve_repo_layout(&inner.deps.git_cli, &resolved.workspace_path).await
        {
            Ok(layout) => layout,
            Err(_) => {
                let project_root = resolved.project.root_path.as_deref().ok_or_else(|| {
                    RpcError::new(
                        ErrorCode::InternalError,
                        format!("project `{}` is missing rootPath", resolved.project.id.0),
                    )
                })?;
                resolve_repo_layout(&inner.deps.git_cli, Path::new(project_root))
                    .await
                    .map_err(map_git_error)?
            }
        };

        let from_rev = from_cp
            .as_ref()
            .map(checkpoint_revision)
            .unwrap_or(EMPTY_TREE_SHA);
        let to_rev = checkpoint_revision(&to);
        let rel = (!layout.subdir.is_empty()).then_some(layout.subdir.as_str());

        diff_checkpoints(
            &inner.deps.git_cli,
            &layout.git_common_dir,
            from_rev,
            to_rev,
            rel,
            &page,
        )
        .await
        .map_err(map_git_error)?
    } else {
        // Live working-tree diff against `fromCheckpointId` (or `HEAD` / `EMPTY_TREE`).
        let base_rev = from_cp.as_ref().map(checkpoint_revision);
        diff_working_tree(
            &inner.deps.git_cli,
            &resolved.workspace_path,
            base_rev,
            &page,
        )
        .await
        .map_err(map_git_error)?
    };

    encode_result(&diff_result.into_protocol_result())
}

/// `checkpoint.restore` — restores workspace files strictly from a checkpoint snapshot without
/// rewriting Git branch history, moving `HEAD`, or deleting conversation timeline history.
pub(crate) async fn checkpoint_restore(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: CheckpointRestoreParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.checkpoint_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "checkpointId must not be empty",
        ));
    }

    let resolved = resolve_thread_workspace(inner, &parsed.thread_id, false).await?;
    if inner.deps.scheduler.is_thread_busy(&resolved.thread.id)
        || inner
            .deps
            .checkpoints
            .active_run_count(&resolved.workspace_path)
            > 0
    {
        return Err(RpcError::new(
            ErrorCode::ThreadBusy,
            format!(
                "cannot restore checkpoint while thread `{}` or its workspace has an active run",
                resolved.thread.id.0
            ),
        ));
    }

    let cp = load_thread_checkpoint(inner, &resolved.thread.id, &parsed.checkpoint_id).await?;
    let source_rev = checkpoint_revision(&cp).to_owned();

    let _restored = inner
        .deps
        .checkpoints
        .restore_checkpoint(&RestoreCheckpointRequest {
            workspace_path: resolved.workspace_path,
            source_rev,
            timeout: None,
        })
        .await
        .map_err(map_git_error)?;

    encode_result(&CheckpointRestoreResult {
        restored: true,
        checkpoint_id: cp.id,
    })
}
