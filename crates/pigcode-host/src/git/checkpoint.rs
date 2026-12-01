//! Zero-pollution Git checkpoint capture engine, per-workspace async serialization,
//! and concurrent `shared_worktree` attribution tracking.

use std::collections::HashMap;
use std::fs::{self, DirBuilder};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration, Instant};

use pigcode_protocol::{CheckpointPhase, RunId, ThreadId};
use tokio::sync::{Mutex as TokioMutex, OwnedMutexGuard};
use uuid::Uuid;

use crate::git::cli::{
    GitCli, GitError, GitExecOptions, canonicalize_or_normalize, resolve_repo_layout,
};
use crate::git::diff::diff_changed_paths;
use crate::git::restore::{RestoreCheckpointRequest, RestoreCheckpointResult, restore_checkpoint};

/// Hidden ref namespace anchoring Pigcode checkpoints against `git gc`.
pub const CHECKPOINT_REF_PREFIX: &str = "refs/pigcode/checkpoints";

/// Default capture timeout for pre-run `baseline` checkpoints (RFC 02 §4.3).
pub const DEFAULT_BASELINE_TIMEOUT: Duration = Duration::from_secs(8);

/// Default capture timeout for post-run `final` checkpoints (RFC 02 §4.3).
pub const DEFAULT_FINAL_TIMEOUT: Duration = Duration::from_secs(12);

/// Default capture timeout for user-initiated `manual` checkpoints.
pub const DEFAULT_MANUAL_TIMEOUT: Duration = Duration::from_secs(8);

/// Maximum allowed byte length for a single hidden ref path segment.
const MAX_REF_SEGMENT_LEN: usize = 128;

const CHECKPOINT_AUTHOR_NAME: &str = "Pigcode";
const CHECKPOINT_AUTHOR_EMAIL: &str = "checkpoint@pigcode.local";

/// Validates a single segment used in `refs/pigcode/checkpoints/<thread_id>/<run_id>/<phase>`.
///
/// Rejects path traversal (`..`, `/`, `\`), option injection (leading `-`), lock suffixes
/// (`.lock`), control characters, whitespace, and Git refspec metacharacters.
pub fn validate_ref_segment(segment: &str) -> Result<(), GitError> {
    let invalid = |reason: &str| GitError::InvalidRefSegment {
        segment: segment.to_owned(),
        reason: reason.to_owned(),
    };

    if segment.is_empty() {
        return Err(invalid("segment must not be empty"));
    }
    if segment.len() > MAX_REF_SEGMENT_LEN {
        return Err(invalid("segment exceeds maximum length of 128 characters"));
    }
    if segment.starts_with('-') {
        return Err(invalid("segment must not start with '-'"));
    }
    if segment.starts_with('.') || segment.ends_with('.') {
        return Err(invalid("segment must not start or end with '.'"));
    }
    if segment.contains("..") {
        return Err(invalid("segment must not contain '..'"));
    }
    if segment.ends_with(".lock") {
        return Err(invalid("segment must not end with '.lock'"));
    }
    if !segment
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(invalid(
            "segment may only contain ASCII alphanumeric characters, '-', '_', or '.'",
        ));
    }

    Ok(())
}

/// Returns the canonical lowercase ref segment for a [`CheckpointPhase`].
#[must_use]
pub const fn checkpoint_phase_str(phase: CheckpointPhase) -> &'static str {
    match phase {
        CheckpointPhase::Baseline => "baseline",
        CheckpointPhase::Final => "final",
        CheckpointPhase::Manual => "manual",
    }
}

/// Returns the default capture timeout for a [`CheckpointPhase`].
#[must_use]
pub const fn default_timeout_for_phase(phase: CheckpointPhase) -> Duration {
    match phase {
        CheckpointPhase::Baseline => DEFAULT_BASELINE_TIMEOUT,
        CheckpointPhase::Final => DEFAULT_FINAL_TIMEOUT,
        CheckpointPhase::Manual => DEFAULT_MANUAL_TIMEOUT,
    }
}

/// Builds and validates a hidden checkpoint Git ref:
/// `refs/pigcode/checkpoints/<thread_id>/<run_id>/<phase>`.
pub fn checkpoint_ref(
    thread_id: &str,
    run_id: &str,
    phase: CheckpointPhase,
) -> Result<String, GitError> {
    validate_ref_segment(thread_id)?;
    validate_ref_segment(run_id)?;
    let phase_seg = checkpoint_phase_str(phase);
    validate_ref_segment(phase_seg)?;
    Ok(format!(
        "{CHECKPOINT_REF_PREFIX}/{thread_id}/{run_id}/{phase_seg}"
    ))
}

/// Request parameters for capturing a zero-pollution workspace checkpoint.
#[derive(Debug, Clone)]
pub struct CaptureCheckpointRequest {
    /// Any directory inside the target workspace (capture snapshots the entire worktree root).
    pub workspace_path: PathBuf,
    pub thread_id: ThreadId,
    /// Run identifier (`None` is allowed for [`CheckpointPhase::Manual`] and generates a unique manual key).
    pub run_id: Option<RunId>,
    pub phase: CheckpointPhase,
    /// Optional human-readable label recorded in the checkpoint commit message.
    pub label: Option<String>,
    /// Optional total deadline budget override (defaults to 8s baseline / 12s final / 8s manual).
    pub timeout: Option<Duration>,
}

/// Metadata returned after capturing a zero-pollution checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCheckpoint {
    /// Full hidden Git ref (`refs/pigcode/checkpoints/<thread_id>/<run_id>/<phase>`).
    pub git_ref: String,
    /// Commit SHA written to the object database and anchored by `git_ref`.
    pub commit_sha: String,
    /// Tree SHA written from the temporary `GIT_INDEX_FILE`.
    pub tree_sha: String,
    /// Canonicalized `--git-common-dir` (needed to read historical diffs even after worktree removal).
    pub git_common_dir: PathBuf,
    /// Canonicalized worktree root directory.
    pub workspace_root: PathBuf,
    /// Normalized `/`-separated project subdirectory (`""` at repository root).
    pub subdir: String,
    pub phase: CheckpointPhase,
}

/// Request parameters for capturing a run's `final` checkpoint with `shared_worktree` attribution.
#[derive(Debug, Clone)]
pub struct FinalizeRunCheckpointRequest {
    pub workspace_path: PathBuf,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    /// Optional baseline checkpoint commit SHA used to attribute `changed_paths` when unshared.
    pub baseline_commit_sha: Option<String>,
    pub label: Option<String>,
    pub timeout: Option<Duration>,
}

/// Outcome of finalizing a run checkpoint, reflecting whether concurrent runs shared the worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizedRunCheckpoint {
    pub checkpoint: CapturedCheckpoint,
    /// `true` if another run overlapped on the same `workspace.root` during this run's lifetime.
    pub shared_worktree: bool,
    /// Per-run changed paths between baseline and final (`None` when `shared_worktree == true`
    /// or when no baseline commit was provided).
    pub changed_paths: Option<Vec<String>>,
}

/// RAII guard for an active run on a normalized `workspace.root`.
///
/// Automatically tracks whether any other run overlapped on the same `workspace.root` at any point
/// during this guard's lifetime (`is_shared_worktree()`), and unregisters the run on `Drop`.
#[derive(Debug)]
pub struct WorkspaceRunGuard {
    workspace_root: PathBuf,
    entry_id: u64,
    shared: Arc<AtomicBool>,
    tracker: Arc<StdMutex<ActiveRunsState>>,
}

impl WorkspaceRunGuard {
    /// Returns the canonicalized `workspace.root` key associated with this run.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    /// Returns `true` if another run overlapped on the same `workspace.root` at any point
    /// while this run was active.
    #[must_use]
    pub fn is_shared_worktree(&self) -> bool {
        self.shared.load(Ordering::Acquire)
    }
}

impl Drop for WorkspaceRunGuard {
    fn drop(&mut self) {
        let mut state = self
            .tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entries) = state.by_workspace.get_mut(&self.workspace_root) {
            entries.retain(|e| e.entry_id != self.entry_id);
            if entries.is_empty() {
                state.by_workspace.remove(&self.workspace_root);
            }
        }
    }
}

#[derive(Debug, Default)]
struct ActiveRunsState {
    next_id: u64,
    by_workspace: HashMap<PathBuf, Vec<ActiveRunEntry>>,
}

#[derive(Debug)]
struct ActiveRunEntry {
    entry_id: u64,
    #[allow(dead_code)]
    run_id: String,
    shared: Arc<AtomicBool>,
}

/// Zero-pollution checkpoint engine with per-workspace async serialization and concurrent run
/// overlap tracking (`shared_worktree`).
///
/// Cheap to clone (`Arc` internals) and initialized purely via [`GitCli`] / explicit `&Path`
/// arguments without coupling to `crate::config` or `crate::storage`.
#[derive(Debug, Clone)]
pub struct CheckpointEngine {
    cli: GitCli,
    workspace_locks: Arc<StdMutex<HashMap<PathBuf, Weak<TokioMutex<()>>>>>,
    active_runs: Arc<StdMutex<ActiveRunsState>>,
}

impl Default for CheckpointEngine {
    fn default() -> Self {
        Self::new(GitCli::new())
    }
}

impl CheckpointEngine {
    /// Creates a new checkpoint engine backed by the supplied [`GitCli`].
    #[must_use]
    pub fn new(cli: GitCli) -> Self {
        Self {
            cli,
            workspace_locks: Arc::new(StdMutex::new(HashMap::new())),
            active_runs: Arc::new(StdMutex::new(ActiveRunsState::default())),
        }
    }

    /// Returns the underlying [`GitCli`].
    #[must_use]
    pub fn cli(&self) -> &GitCli {
        &self.cli
    }

    /// Acquires the per-workspace async serialization lock keyed by normalized `workspace_root`.
    ///
    /// Operations targeting the same `workspace.root` execute strictly serially in FIFO order,
    /// while operations on distinct worktrees proceed in parallel.
    pub async fn lock_workspace(&self, workspace_root: &Path) -> OwnedMutexGuard<()> {
        let key = canonicalize_or_normalize(workspace_root);
        let mutex = {
            let mut map = self
                .workspace_locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(existing) = map.get(&key).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(TokioMutex::new(()));
                map.insert(key, Arc::downgrade(&fresh));
                map.retain(|_, weak| weak.strong_count() > 0);
                fresh
            }
        };
        mutex.lock_owned().await
    }

    /// Registers an active agent run on `workspace_root` and returns an RAII [`WorkspaceRunGuard`].
    ///
    /// If one or more runs are already active on the same normalized `workspace_root`, both the
    /// newly entering run AND all currently active runs on that workspace are immediately marked
    /// `shared_worktree = true`.
    #[must_use]
    pub fn begin_run(&self, workspace_root: &Path, run_id: impl Into<String>) -> WorkspaceRunGuard {
        let key = canonicalize_or_normalize(workspace_root);
        let shared = Arc::new(AtomicBool::new(false));
        let entry_id = {
            let mut state = self
                .active_runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.next_id = state.next_id.wrapping_add(1);
            let id = state.next_id;
            let entries = state.by_workspace.entry(key.clone()).or_default();
            if !entries.is_empty() {
                shared.store(true, Ordering::Release);
                for existing in entries.iter() {
                    existing.shared.store(true, Ordering::Release);
                }
            }
            entries.push(ActiveRunEntry {
                entry_id: id,
                run_id: run_id.into(),
                shared: Arc::clone(&shared),
            });
            id
        };

        WorkspaceRunGuard {
            workspace_root: key,
            entry_id,
            shared,
            tracker: Arc::clone(&self.active_runs),
        }
    }

    /// Returns the number of currently active runs registered on `workspace_root`.
    #[must_use]
    pub fn active_run_count(&self, workspace_root: &Path) -> usize {
        let key = canonicalize_or_normalize(workspace_root);
        let state = self
            .active_runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.by_workspace.get(&key).map_or(0, Vec::len)
    }

    /// Captures a zero-pollution checkpoint using an isolated temporary `GIT_INDEX_FILE`,
    /// serialized per canonicalized `workspace.root`.
    ///
    /// Never modifies `.git/index`, `HEAD`, or any user branch ref.
    pub async fn capture_checkpoint(
        &self,
        req: &CaptureCheckpointRequest,
    ) -> Result<CapturedCheckpoint, GitError> {
        let run_segment = match &req.run_id {
            Some(run_id) => run_id.0.clone(),
            None => match req.phase {
                CheckpointPhase::Manual => format!("manual-{}", Uuid::new_v4().simple()),
                CheckpointPhase::Baseline | CheckpointPhase::Final => {
                    return Err(GitError::InvalidRefSegment {
                        segment: String::new(),
                        reason: "run_id is required for baseline and final checkpoints".to_owned(),
                    });
                }
            },
        };

        let git_ref = checkpoint_ref(&req.thread_id.0, &run_segment, req.phase)?;
        let layout = resolve_repo_layout(&self.cli, &req.workspace_path).await?;
        let timeout = req
            .timeout
            .unwrap_or_else(|| default_timeout_for_phase(req.phase));

        let _workspace_guard = self.lock_workspace(&layout.repo_root).await;
        let deadline = Instant::now() + timeout;

        // RAII guard ensures the temporary index directory, index file, and any `.lock` file
        // are always cleaned up on return, error, cancellation, or panic.
        let temp_index = TempIndexGuard::new()?;

        // 1. Stage the full working tree into the temporary index (`GIT_INDEX_FILE`).
        let add_opts =
            GitExecOptions::new(remaining_budget(deadline, "add -A", &layout.repo_root)?)
                .with_env("GIT_INDEX_FILE", temp_index.index_path());
        self.cli
            .run_checked(Some(&layout.repo_root), ["add", "-A"], &add_opts)
            .await?;

        // 2. Materialize a tree object from the temporary index.
        let write_tree_opts =
            GitExecOptions::new(remaining_budget(deadline, "write-tree", &layout.repo_root)?)
                .with_env("GIT_INDEX_FILE", temp_index.index_path());
        let tree_sha = self
            .cli
            .run_checked(Some(&layout.repo_root), ["write-tree"], &write_tree_opts)
            .await?
            .stdout_trimmed();

        if tree_sha.is_empty() {
            return Err(GitError::CommandFailed {
                args: vec!["write-tree".to_owned()],
                cwd: Some(layout.repo_root.clone()),
                exit_code: Some(0),
                stdout: String::new(),
                stderr: "git write-tree returned an empty tree SHA".to_owned(),
            });
        }

        // 3. Optionally record current `HEAD` commit as parent (read-only; unborn repo has no parent).
        let head_opts = GitExecOptions::new(remaining_budget(
            deadline,
            "rev-parse HEAD",
            &layout.repo_root,
        )?)
        .read_only();
        let head_out = self
            .cli
            .run_raw(
                Some(&layout.repo_root),
                ["rev-parse", "--verify", "-q", "HEAD^{commit}"],
                &head_opts,
            )
            .await?;
        let parent_sha = if head_out.success() {
            head_out.stdout_trimmed()
        } else {
            String::new()
        };

        // 4. Create an unattached commit object without moving `HEAD` or user branches.
        let message = build_commit_message(
            &req.thread_id.0,
            &run_segment,
            req.phase,
            req.label.as_deref(),
        );
        let mut commit_args = vec!["commit-tree".to_owned(), tree_sha.clone()];
        if !parent_sha.is_empty() {
            commit_args.push("-p".to_owned());
            commit_args.push(parent_sha);
        }
        let commit_opts = GitExecOptions::new(remaining_budget(
            deadline,
            "commit-tree",
            &layout.repo_root,
        )?)
        .with_env("GIT_AUTHOR_NAME", CHECKPOINT_AUTHOR_NAME)
        .with_env("GIT_AUTHOR_EMAIL", CHECKPOINT_AUTHOR_EMAIL)
        .with_env("GIT_COMMITTER_NAME", CHECKPOINT_AUTHOR_NAME)
        .with_env("GIT_COMMITTER_EMAIL", CHECKPOINT_AUTHOR_EMAIL)
        .with_stdin(message.into_bytes());

        let commit_sha = self
            .cli
            .run_checked(Some(&layout.repo_root), &commit_args, &commit_opts)
            .await?
            .stdout_trimmed();

        // 5. Anchor the commit under `refs/pigcode/checkpoints/...` to prevent `git gc` pruning.
        let ref_opts =
            GitExecOptions::new(remaining_budget(deadline, "update-ref", &layout.repo_root)?);
        self.cli
            .run_checked(
                Some(&layout.repo_root),
                ["update-ref", &git_ref, &commit_sha],
                &ref_opts,
            )
            .await?;

        Ok(CapturedCheckpoint {
            git_ref,
            commit_sha,
            tree_sha,
            git_common_dir: layout.git_common_dir,
            workspace_root: layout.repo_root,
            subdir: layout.subdir,
            phase: req.phase,
        })
    }

    /// Captures a run's `final` checkpoint and computes single-run `changed_paths` attribution
    /// unless concurrent runs shared the worktree (`shared_worktree == true`).
    pub async fn finalize_run_checkpoint(
        &self,
        guard: &WorkspaceRunGuard,
        req: &FinalizeRunCheckpointRequest,
    ) -> Result<FinalizedRunCheckpoint, GitError> {
        let checkpoint = self
            .capture_checkpoint(&CaptureCheckpointRequest {
                workspace_path: req.workspace_path.clone(),
                thread_id: req.thread_id.clone(),
                run_id: Some(req.run_id.clone()),
                phase: CheckpointPhase::Final,
                label: req.label.clone(),
                timeout: req.timeout,
            })
            .await?;

        let shared_worktree = guard.is_shared_worktree();
        let changed_paths = if shared_worktree {
            None
        } else if let Some(baseline) = &req.baseline_commit_sha {
            let rel = (!checkpoint.subdir.is_empty()).then_some(checkpoint.subdir.as_str());
            let paths = diff_changed_paths(
                &self.cli,
                &checkpoint.git_common_dir,
                baseline,
                &checkpoint.commit_sha,
                rel,
            )
            .await?;
            Some(paths)
        } else {
            None
        };

        Ok(FinalizedRunCheckpoint {
            checkpoint,
            shared_worktree,
            changed_paths,
        })
    }

    /// Serializes a workspace-only checkpoint restore on the target `workspace.root` lock.
    pub async fn restore_checkpoint(
        &self,
        req: &RestoreCheckpointRequest,
    ) -> Result<RestoreCheckpointResult, GitError> {
        let layout = resolve_repo_layout(&self.cli, &req.workspace_path).await?;
        let _workspace_guard = self.lock_workspace(&layout.repo_root).await;
        restore_checkpoint(&self.cli, req).await
    }
}

fn remaining_budget(deadline: Instant, step: &str, cwd: &Path) -> Result<Duration, GitError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| GitError::CommandTimedOut {
            args: vec![step.to_owned()],
            cwd: Some(cwd.to_path_buf()),
            timeout: Duration::ZERO,
        })
}

fn build_commit_message(
    thread_id: &str,
    run_segment: &str,
    phase: CheckpointPhase,
    label: Option<&str>,
) -> String {
    let phase_str = checkpoint_phase_str(phase);
    match label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(lbl) => {
            format!(
                "pigcode checkpoint ({phase_str}): {lbl}\n\nthread: {thread_id}\nrun: {run_segment}\n"
            )
        }
        None => {
            format!("pigcode checkpoint ({phase_str})\n\nthread: {thread_id}\nrun: {run_segment}\n")
        }
    }
}

/// RAII temporary directory holding an isolated `GIT_INDEX_FILE` path.
///
/// The index file itself is intentionally NOT pre-created (a 0-byte existing file would cause
/// `git add -A` to fail with `index file smaller than expected`); only the private parent
/// directory is created with `0o700` on Unix.
struct TempIndexGuard {
    dir: PathBuf,
    index_path: PathBuf,
}

impl TempIndexGuard {
    fn new() -> Result<Self, GitError> {
        let dir = std::env::temp_dir().join(format!("pigcode-index-{}", Uuid::new_v4().simple()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(|source| GitError::Io {
            context: format!(
                "creating private temporary checkpoint index directory '{}'",
                dir.display()
            ),
            source,
        })?;

        let index_path = dir.join("index");
        Ok(Self { dir, index_path })
    }

    fn index_path(&self) -> &Path {
        &self.index_path
    }
}

impl Drop for TempIndexGuard {
    fn drop(&mut self) {
        for file in [&self.index_path, &self.dir.join("index.lock")] {
            if let Err(err) = fs::remove_file(file)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::debug!(path = %file.display(), error = %err, "failed to remove temporary checkpoint index file");
            }
        }
        if let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(path = %self.dir.display(), error = %err, "failed to remove temporary checkpoint index directory");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ref_segment_validation_blocks_traversal_and_control_chars() {
        assert!(validate_ref_segment("thr_01-abc.2").is_ok());
        assert!(validate_ref_segment("run-123").is_ok());

        for bad in [
            "",
            "-opt",
            ".hidden",
            "trailing.",
            "a..b",
            "..",
            "a/b",
            r"a\b",
            "seg.lock",
            "bad space",
            "bad\nline",
            "bad\0nul",
            "bad~1",
            "bad^2",
            "bad@{0}",
        ] {
            assert!(
                validate_ref_segment(bad).is_err(),
                "expected invalid ref segment: {bad:?}"
            );
        }
    }

    #[test]
    fn checkpoint_ref_formats_hidden_namespace() {
        let r = checkpoint_ref("thr_1", "run_2", CheckpointPhase::Baseline).expect("valid ref");
        assert_eq!(r, "refs/pigcode/checkpoints/thr_1/run_2/baseline");
    }

    #[test]
    fn shared_worktree_flag_sticks_for_both_overlapping_runs() {
        let engine = CheckpointEngine::default();
        let ws = Path::new("/tmp/pigcode-test-ws-shared");

        let g1 = engine.begin_run(ws, "run_1");
        assert!(!g1.is_shared_worktree());
        assert_eq!(engine.active_run_count(ws), 1);

        let g2 = engine.begin_run(ws, "run_2");
        assert!(g1.is_shared_worktree());
        assert!(g2.is_shared_worktree());
        assert_eq!(engine.active_run_count(ws), 2);

        drop(g2);
        // Must remain sticky on `g1` even after `g2` exits!
        assert!(g1.is_shared_worktree());
        assert_eq!(engine.active_run_count(ws), 1);

        drop(g1);
        assert_eq!(engine.active_run_count(ws), 0);

        // A fresh non-overlapping run starts unshared again.
        let g3 = engine.begin_run(ws, "run_3");
        assert!(!g3.is_shared_worktree());
    }
}
