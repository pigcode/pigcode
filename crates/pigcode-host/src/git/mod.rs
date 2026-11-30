//! Native Git CLI wrapper, session workspace worktrees, zero-pollution checkpoints,
//! historical/live diffs, and workspace-only file restoration.

pub mod checkpoint;
pub mod cli;
pub mod diff;
pub mod includes;
pub mod restore;
pub mod worktree;

pub use checkpoint::{
    CHECKPOINT_REF_PREFIX, CaptureCheckpointRequest, CapturedCheckpoint, CheckpointEngine,
    DEFAULT_BASELINE_TIMEOUT, DEFAULT_FINAL_TIMEOUT, DEFAULT_MANUAL_TIMEOUT,
    FinalizeRunCheckpointRequest, FinalizedRunCheckpoint, WorkspaceRunGuard, checkpoint_phase_str,
    checkpoint_ref, default_timeout_for_phase, validate_ref_segment,
};
pub use cli::{
    DEFAULT_GIT_TIMEOUT, GitCli, GitError, GitExecOptions, GitOutput, RepoLayout,
    canonicalize_or_normalize, normalize_git_path, normalize_rel_path, resolve_repo_layout,
    validate_revision_arg,
};
pub use diff::{
    DEFAULT_DIFF_LIMIT_BYTES, DiffPageRequest, DiffResult, EMPTY_TREE_SHA,
    MAX_UNTRACKED_DIFF_FILES, PaginatedPatch, diff_changed_paths, diff_checkpoints,
    diff_working_tree, paginate_utf8_patch,
};
pub use includes::{
    IncludeCopyReport, IncludeSkipReason, SkippedInclude, WORKTREE_INCLUDE_FILE,
    copy_worktree_includes, list_worktree_include_candidates, validate_include_candidate,
};
pub use restore::{RestoreCheckpointRequest, RestoreCheckpointResult, restore_checkpoint};
pub use worktree::{
    CreateWorktreeRequest, CreatedWorktree, DiscoveredWorktree, RemoveWorktreeRequest,
    WorktreeEntry, create_worktree, discover_external_worktrees, external_worktree_id,
    list_untracked_ignored_files, list_worktrees, remove_worktree, validate_branch_name,
    validate_branch_name_lexical,
};
