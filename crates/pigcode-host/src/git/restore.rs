//! Workspace-only checkpoint file restoration without altering Git branch history or `HEAD`.

use std::path::PathBuf;
use std::time::Duration;

use crate::git::cli::{
    GitCli, GitError, GitExecOptions, resolve_repo_layout, validate_revision_arg,
};
use crate::git::diff::EMPTY_TREE_SHA;

/// Request parameters for restoring workspace files from a checkpoint revision.
#[derive(Debug, Clone)]
pub struct RestoreCheckpointRequest {
    /// Any directory inside the target workspace (restoration operates on the worktree root).
    pub workspace_path: PathBuf,
    /// Checkpoint commit SHA or hidden ref (`refs/pigcode/checkpoints/...`).
    pub source_rev: String,
    /// Optional execution timeout override.
    pub timeout: Option<Duration>,
}

/// Summary returned after restoring workspace files from a checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreCheckpointResult {
    /// Canonicalized worktree root directory that was restored.
    pub workspace_root: PathBuf,
    /// Resolved checkpoint commit SHA applied to the workspace.
    pub restored_commit_sha: String,
}

/// Restores workspace files to match `req.source_rev` strictly without rewriting Git branch
/// history, moving `HEAD`, or removing `.git` or `.gitignore`d local files (e.g. `.env`).
///
/// Implementation follows RFC 02 §4.3:
/// 1. Resolve `source_rev^{commit}` and `source_rev^{tree}` defensively.
/// 2. Run `git restore --source=<commit_sha> --worktree --staged -- .` (gracefully skipping when
///    both the target tree and current index are completely empty).
/// 3. Run `git clean -fd` to remove newly added untracked files and directories while preserving
///    `.git` and ignored files.
pub async fn restore_checkpoint(
    cli: &GitCli,
    req: &RestoreCheckpointRequest,
) -> Result<RestoreCheckpointResult, GitError> {
    validate_revision_arg(&req.source_rev)?;

    let layout = resolve_repo_layout(cli, &req.workspace_path).await?;
    let timeout = req.timeout.unwrap_or_else(|| cli.default_timeout());
    let ro_opts = GitExecOptions::new(timeout).read_only();

    let commit_spec = format!("{}^{{commit}}", req.source_rev);
    let commit_sha = cli
        .run_checked(
            Some(&layout.repo_root),
            ["rev-parse", "--verify", &commit_spec],
            &ro_opts,
        )
        .await?
        .stdout_trimmed();

    if commit_sha.is_empty() {
        return Err(GitError::InvalidRevision {
            rev: req.source_rev.clone(),
            reason: "checkpoint revision resolved to empty commit SHA".to_owned(),
        });
    }

    let tree_spec = format!("{commit_sha}^{{tree}}");
    let tree_sha = cli
        .run_checked(
            Some(&layout.repo_root),
            ["rev-parse", "--verify", &tree_spec],
            &ro_opts,
        )
        .await?
        .stdout_trimmed();

    // If both the target checkpoint tree and the current index are empty, `git restore ... -- .`
    // fails with `pathspec '.' did not match any file(s)`; skip straight to `git clean -fd`.
    let skip_restore = if tree_sha == EMPTY_TREE_SHA {
        let tracked = cli
            .run_checked(Some(&layout.repo_root), ["ls-files", "-z"], &ro_opts)
            .await?;
        tracked.stdout.is_empty()
    } else {
        false
    };

    let write_opts = GitExecOptions::new(timeout);
    if !skip_restore {
        let source_arg = format!("--source={commit_sha}");
        cli.run_checked(
            Some(&layout.repo_root),
            ["restore", &source_arg, "--worktree", "--staged", "--", "."],
            &write_opts,
        )
        .await?;
    }

    // Remove newly created untracked files/directories; preserves `.git` and `.gitignore`d files.
    cli.run_checked(Some(&layout.repo_root), ["clean", "-fd"], &write_opts)
        .await?;

    Ok(RestoreCheckpointResult {
        workspace_root: layout.repo_root,
        restored_commit_sha: commit_sha,
    })
}
