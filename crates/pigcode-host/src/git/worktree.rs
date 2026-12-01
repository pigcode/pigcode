//! Git Worktree session workspace creation, atomic rollback, external discovery, and safe removal.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io;
use std::path::{Path, PathBuf};

use pigcode_protocol::{ProjectId, WorktreeId};
use rand::Rng;
use sha2::{Digest, Sha256};

use crate::git::cli::{
    GitCli, GitError, GitExecOptions, canonicalize_or_normalize, normalize_git_path,
    resolve_repo_layout, validate_revision_arg,
};
use crate::git::includes::{IncludeCopyReport, copy_worktree_includes};

/// Maximum attempts to allocate a unique sibling temporary directory.
const MKDTEMP_MAX_ATTEMPTS: usize = 64;

/// Alphanumeric alphabet for sibling worktree directory suffixes (`XXXXXX`).
const MKDTEMP_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// Request parameters for creating a managed Git worktree session workspace.
#[derive(Debug, Clone)]
pub struct CreateWorktreeRequest {
    /// Project directory (either Git repository root or a tracked subdirectory inside it).
    pub project_path: PathBuf,
    /// New branch name to create atomically via CAS `update-ref`.
    pub branch: String,
    /// Optional base revision (defaults to `"HEAD"`).
    pub base_ref: Option<String>,
}

/// Result metadata describing a newly created Git worktree session workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    /// Canonicalized main repository root.
    pub repo_root: PathBuf,
    /// Canonicalized shared `.git` common directory.
    pub git_common_dir: PathBuf,
    /// Canonicalized root directory of the newly created worktree.
    pub path: PathBuf,
    /// Canonicalized working directory matching the project's `subdir` inside the new worktree.
    pub cwd: PathBuf,
    /// Normalized `/`-separated relative subdirectory (`""` when project is at repo root).
    pub subdir: String,
    /// Newly created branch name.
    pub branch: String,
    /// Resolved base commit SHA from which the branch was created.
    pub base_commit: String,
    /// Summary of `.worktreeinclude` files copied or skipped.
    pub includes: IncludeCopyReport,
}

/// Raw parsed entry from `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    /// Canonicalized filesystem path of the worktree checkout.
    pub path: PathBuf,
    /// Current `HEAD` commit SHA, if attached/present.
    pub head_sha: Option<String>,
    /// Short branch name (without `refs/heads/`), if attached to a local branch.
    pub branch: Option<String>,
    /// Full ref name (e.g. `refs/heads/main`), if attached.
    pub branch_ref: Option<String>,
    /// Whether this entry is the repository's primary checkout (first entry in porcelain output).
    pub is_main: bool,
    /// Whether this entry is a bare repository.
    pub bare: bool,
    /// Whether `HEAD` is detached.
    pub detached: bool,
    /// Lock reason if the worktree is locked.
    pub locked: Option<String>,
    /// Prunable reason if the worktree is missing/prunable.
    pub prunable: Option<String>,
}

/// Read-only external worktree discovered via `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredWorktree {
    /// Deterministic identifier: `wt_external_<sha256(projectId + "\0" + normalized_path)>`.
    pub id: WorktreeId,
    pub project_id: ProjectId,
    /// Canonicalized worktree root directory.
    pub path: PathBuf,
    /// Effective working directory inside the worktree (joined with project `subdir` when present).
    pub cwd: PathBuf,
    /// Short branch name, if attached.
    pub branch: Option<String>,
    /// Current `HEAD` commit SHA, if present.
    pub head_sha: Option<String>,
    /// Always `true` for discovered external worktrees (read-only; cannot be deleted).
    pub external: bool,
}

/// Request parameters for safely removing a managed Git worktree.
#[derive(Debug, Clone)]
pub struct RemoveWorktreeRequest {
    /// Any directory inside the project repository (typically the main project root).
    pub project_path: PathBuf,
    /// Worktree directory to remove.
    pub worktree_path: PathBuf,
    /// Whether this worktree is marked external (always refused with [`GitError::WorktreeExternalReadOnly`]).
    pub external: bool,
    /// Must be `true` to bypass the untracked-ignored-files safety check (e.g. `.env`) and pass `--force`.
    pub force: bool,
}

/// Strictly validates a candidate Git branch name against option injection, reserved names,
/// traversal sequences, control characters, and `git check-ref-format`.
pub async fn validate_branch_name(
    cli: &GitCli,
    repo_root: &Path,
    branch: &str,
) -> Result<(), GitError> {
    validate_branch_name_lexical(branch)?;

    let full_ref = format!("refs/heads/{branch}");
    let opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let out = cli
        .run_raw(Some(repo_root), ["check-ref-format", &full_ref], &opts)
        .await?;

    if !out.success() {
        return Err(GitError::InvalidBranchName {
            name: branch.to_owned(),
            reason: format!(
                "rejected by git check-ref-format: {}",
                out.stderr_string().trim()
            ),
        });
    }

    Ok(())
}

/// Pure lexical pre-check for branch names (executed before invoking `git check-ref-format`).
pub fn validate_branch_name_lexical(branch: &str) -> Result<(), GitError> {
    let invalid = |reason: &str| GitError::InvalidBranchName {
        name: branch.to_owned(),
        reason: reason.to_owned(),
    };

    if branch.is_empty() {
        return Err(invalid("branch name must not be empty"));
    }
    if branch.trim() != branch {
        return Err(invalid(
            "branch name must not have leading or trailing whitespace",
        ));
    }
    if branch.starts_with('-') {
        return Err(invalid("branch name must not start with '-'"));
    }
    if branch == "HEAD" || branch == "@" {
        return Err(invalid("reserved ref name is not allowed as a branch name"));
    }
    if branch.starts_with('/') || branch.ends_with('/') {
        return Err(invalid("branch name must not start or end with '/'"));
    }
    if branch.starts_with('.') || branch.ends_with('.') {
        return Err(invalid("branch name must not start or end with '.'"));
    }
    if branch.contains("..") {
        return Err(invalid("branch name must not contain '..'"));
    }
    if branch.contains("//") {
        return Err(invalid(
            "branch name must not contain consecutive slashes '//'",
        ));
    }
    if branch.contains("@{") {
        return Err(invalid("branch name must not contain '@{'"));
    }

    for ch in branch.chars() {
        if ch == '\0'
            || ch.is_control()
            || ch.is_whitespace()
            || matches!(ch, '\\' | ':' | '?' | '*' | '[' | '~' | '^')
        {
            return Err(invalid(
                "branch name contains forbidden or control characters",
            ));
        }
    }

    for segment in branch.split('/') {
        if segment.is_empty() {
            return Err(invalid("branch name contains an empty path segment"));
        }
        if segment.starts_with('.') || segment.ends_with('.') {
            return Err(invalid(
                "branch path segment must not start or end with '.'",
            ));
        }
        if segment.ends_with(".lock") {
            return Err(invalid("branch path segment must not end with '.lock'"));
        }
    }

    Ok(())
}

/// Creates a managed Git worktree session workspace with:
/// 1. Repository root & `subdir` tree validation (`git cat-file -t <commit>:<subdir> == tree`),
/// 2. Strict branch name validation & CAS atomic branch creation (`git update-ref`),
/// 3. Exclusive sibling `mkdtemp(<basename>-pigcode-XXXXXX)` + `git worktree add`,
/// 4. `.worktreeinclude` ∩ `--exclude-standard` symlink-safe file copying,
/// 5. Automatic full rollback of directory, worktree metadata, and untouched branch on any failure.
pub async fn create_worktree(
    cli: &GitCli,
    req: &CreateWorktreeRequest,
) -> Result<CreatedWorktree, GitError> {
    let layout = resolve_repo_layout(cli, &req.project_path).await?;

    let base_ref = req.base_ref.as_deref().unwrap_or("HEAD");
    validate_revision_arg(base_ref)?;

    let ro_opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let commit_spec = format!("{base_ref}^{{commit}}");
    let base_commit = cli
        .run_checked(
            Some(&layout.repo_root),
            ["rev-parse", "--verify", &commit_spec],
            &ro_opts,
        )
        .await?
        .stdout_trimmed();

    if base_commit.is_empty() {
        return Err(GitError::InvalidRevision {
            rev: base_ref.to_owned(),
            reason: "base revision resolved to empty commit SHA".to_owned(),
        });
    }

    // Validate non-empty project subdirectory exists as a tree in `<base_commit>`.
    if !layout.subdir.is_empty() {
        let tree_spec = format!("{base_commit}:{}", layout.subdir);
        let obj_type_out = cli
            .run_raw(
                Some(&layout.repo_root),
                ["cat-file", "-t", &tree_spec],
                &ro_opts,
            )
            .await?;

        if !obj_type_out.success() || obj_type_out.stdout_trimmed() != "tree" {
            return Err(GitError::InvalidSubdir {
                subdir: layout.subdir.clone(),
                reason: format!(
                    "expected git tree at '{tree_spec}', got status={:?} out='{}' err='{}'",
                    obj_type_out.status_code,
                    obj_type_out.stdout_trimmed(),
                    obj_type_out.stderr_string().trim()
                ),
            });
        }
    }

    validate_branch_name(cli, &layout.repo_root, &req.branch).await?;

    // Atomic CAS branch creation: only succeeds if `refs/heads/<branch>` does not exist.
    let branch_ref = format!("refs/heads/{}", req.branch);
    let zero_oid = "0".repeat(base_commit.len());
    let cas_opts = GitExecOptions::new(cli.default_timeout());
    let cas_out = cli
        .run_raw(
            Some(&layout.repo_root),
            ["update-ref", &branch_ref, &base_commit, &zero_oid],
            &cas_opts,
        )
        .await?;

    if !cas_out.success() {
        // Distinguish branch collision from other git errors.
        let exists = cli
            .run_raw(
                Some(&layout.repo_root),
                ["show-ref", "--verify", "--quiet", &branch_ref],
                &ro_opts,
            )
            .await
            .is_ok_and(|o| o.success());

        if exists {
            return Err(GitError::BranchAlreadyExists {
                branch: req.branch.clone(),
            });
        }

        return Err(GitError::WorktreeOperationFailed {
            message: format!(
                "CAS branch creation failed for '{branch_ref}': {}",
                cas_out.stderr_string().trim()
            ),
            rollback_errors: Vec::new(),
        });
    }

    // From this point on, `branch_ref` exists and must be rolled back if any subsequent step fails.
    let mut worktree_dir: Option<PathBuf> = None;
    let mut worktree_added = false;

    let creation_result: Result<(PathBuf, PathBuf, IncludeCopyReport), GitError> = async {
        let wt_dir = create_sibling_temp_dir(&layout.repo_root)?;
        worktree_dir = Some(wt_dir.clone());

        let wt_opts = GitExecOptions::new(cli.default_timeout());
        cli.run_checked(
            Some(&layout.repo_root),
            [
                OsString::from("worktree"),
                OsString::from("add"),
                OsString::from("--"),
                wt_dir.as_os_str().to_os_string(),
                OsString::from(&req.branch),
            ],
            &wt_opts,
        )
        .await?;
        worktree_added = true;

        let canonical_wt = canonicalize_or_normalize(&wt_dir);
        worktree_dir = Some(canonical_wt.clone());

        let includes = copy_worktree_includes(cli, &layout.repo_root, &canonical_wt).await?;

        let cwd = if layout.subdir.is_empty() {
            canonical_wt.clone()
        } else {
            let sub = canonical_wt.join(&layout.subdir);
            if !sub.is_dir() {
                return Err(GitError::InvalidSubdir {
                    subdir: layout.subdir.clone(),
                    reason: format!(
                        "checked-out subdirectory '{}' does not exist in worktree",
                        sub.display()
                    ),
                });
            }
            canonicalize_or_normalize(&sub)
        };

        Ok((canonical_wt, cwd, includes))
    }
    .await;

    match creation_result {
        Ok((path, cwd, includes)) => Ok(CreatedWorktree {
            repo_root: layout.repo_root,
            git_common_dir: layout.git_common_dir,
            path,
            cwd,
            subdir: layout.subdir,
            branch: req.branch.clone(),
            base_commit,
            includes,
        }),
        Err(err) => {
            let rollback_errors = rollback_worktree_creation(
                cli,
                &layout.repo_root,
                worktree_dir.as_deref(),
                worktree_added,
                &branch_ref,
                &base_commit,
            )
            .await;

            if !rollback_errors.is_empty() {
                return Err(GitError::WorktreeOperationFailed {
                    message: err.to_string(),
                    rollback_errors,
                });
            }

            // Preserve structured security/validation errors when rollback completed cleanly.
            match err {
                GitError::SymlinkEscape { .. }
                | GitError::InvalidSubdir { .. }
                | GitError::InvalidPath { .. }
                | GitError::CommandTimedOut { .. } => Err(err),
                other => Err(GitError::WorktreeOperationFailed {
                    message: other.to_string(),
                    rollback_errors,
                }),
            }
        }
    }
}

async fn rollback_worktree_creation(
    cli: &GitCli,
    repo_root: &Path,
    worktree_dir: Option<&Path>,
    worktree_added: bool,
    branch_ref: &str,
    expected_base_commit: &str,
) -> Vec<String> {
    let mut errors = Vec::new();
    let opts = GitExecOptions::new(cli.default_timeout());

    if let Some(wt_path) = worktree_dir {
        if worktree_added {
            let remove_res = cli
                .run_raw(
                    Some(repo_root),
                    [
                        OsString::from("worktree"),
                        OsString::from("remove"),
                        OsString::from("--force"),
                        OsString::from("--"),
                        wt_path.as_os_str().to_os_string(),
                    ],
                    &opts,
                )
                .await;

            match remove_res {
                Ok(out) if out.success() => {}
                Ok(out) => {
                    errors.push(format!(
                        "git worktree remove --force failed: {}",
                        out.stderr_string().trim()
                    ));
                }
                Err(err) => {
                    errors.push(format!("git worktree remove --force errored: {err}"));
                }
            }
        }

        // Fallback directory cleanup if `worktree add` never completed or `worktree remove` left files behind.
        if wt_path.exists()
            && let Err(io_err) = fs::remove_dir_all(wt_path)
        {
            errors.push(format!(
                "failed to remove rollback directory '{}': {io_err}",
                wt_path.display()
            ));
        }

        // Ensure stale admin files under `.git/worktrees/` are pruned after rollback directory deletion.
        if let Err(prune_err) = cli
            .run_raw(Some(repo_root), ["worktree", "prune"], &opts)
            .await
        {
            errors.push(format!(
                "git worktree prune errored during rollback: {prune_err}"
            ));
        }
    }

    // Delete branch ONLY if no remaining worktree uses it AND it still points to `expected_base_commit` (CAS).
    let branch_in_use = match list_worktrees(cli, repo_root).await {
        Ok(entries) => entries
            .iter()
            .any(|e| e.branch_ref.as_deref() == Some(branch_ref)),
        Err(err) => {
            errors.push(format!(
                "failed to inspect worktrees before branch rollback: {err}"
            ));
            true
        }
    };

    if !branch_in_use {
        let del_res = cli
            .run_raw(
                Some(repo_root),
                ["update-ref", "-d", branch_ref, expected_base_commit],
                &opts,
            )
            .await;

        match del_res {
            Ok(out) if out.success() => {}
            Ok(out) => {
                // Only record as warning if the ref still exists pointing elsewhere; if already absent it's fine.
                let ro = GitExecOptions::new(cli.default_timeout()).read_only();
                let still_exists = cli
                    .run_raw(
                        Some(repo_root),
                        ["show-ref", "--verify", "--quiet", branch_ref],
                        &ro,
                    )
                    .await
                    .is_ok_and(|o| o.success());
                if still_exists {
                    errors.push(format!(
                        "CAS branch rollback preserved '{branch_ref}' (moved or locked): {}",
                        out.stderr_string().trim()
                    ));
                }
            }
            Err(err) => {
                errors.push(format!(
                    "CAS branch rollback errored for '{branch_ref}': {err}"
                ));
            }
        }
    }

    errors
}

/// Allocates an exclusive sibling temporary directory `<basename(repo_root)>-pigcode-XXXXXX`.
fn create_sibling_temp_dir(repo_root: &Path) -> Result<PathBuf, GitError> {
    let parent = repo_root.parent().ok_or_else(|| GitError::InvalidPath {
        path: repo_root.to_path_buf(),
        reason: "repository root has no parent directory for sibling worktree".to_owned(),
    })?;

    let raw_name = repo_root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".to_owned());
    let sanitized_base: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let base = sanitized_base.trim_matches('.');
    let prefix = if base.is_empty() { "repo" } else { base };

    let mut rng = rand::thread_rng();
    for _ in 0..MKDTEMP_MAX_ATTEMPTS {
        let mut suffix = String::with_capacity(6);
        for _ in 0..6 {
            let idx = rng.gen_range(0..MKDTEMP_ALPHABET.len());
            suffix.push(char::from(MKDTEMP_ALPHABET[idx]));
        }
        let candidate = parent.join(format!("{prefix}-pigcode-{suffix}"));

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }

        match builder.create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(GitError::Io {
                    context: format!(
                        "creating sibling worktree directory '{}'",
                        candidate.display()
                    ),
                    source,
                });
            }
        }
    }

    Err(GitError::WorktreeOperationFailed {
        message: format!(
            "exhausted {MKDTEMP_MAX_ATTEMPTS} attempts creating unique sibling worktree directory under '{}'",
            parent.display()
        ),
        rollback_errors: Vec::new(),
    })
}

/// Enumerates all worktrees registered in the Git repository containing `project_path`.
pub async fn list_worktrees(
    cli: &GitCli,
    project_path: &Path,
) -> Result<Vec<WorktreeEntry>, GitError> {
    let layout = resolve_repo_layout(cli, project_path).await?;
    let opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let out = cli
        .run_checked(
            Some(&layout.repo_root),
            ["worktree", "list", "--porcelain", "-z"],
            &opts,
        )
        .await?;

    Ok(parse_worktree_porcelain_z(&out.stdout))
}

/// Computes the deterministic external worktree identifier specified in RFC 02 §4.2:
/// `wt_external_<sha256_hex(projectId + "\0" + normalized_path)>`.
#[must_use]
pub fn external_worktree_id(project_id: &ProjectId, worktree_path: &Path) -> WorktreeId {
    let normalized = normalize_git_path(&canonicalize_or_normalize(worktree_path));
    let mut hasher = Sha256::new();
    hasher.update(project_id.0.as_bytes());
    hasher.update(b"\0");
    hasher.update(normalized.as_bytes());
    let digest = hex::encode(hasher.finalize());
    WorktreeId(format!("wt_external_{digest}"))
}

/// Discovers read-only external Git worktrees not already tracked in `known_worktree_paths`.
///
/// Always excludes the primary checkout (`is_main`) and bare entries.
pub async fn discover_external_worktrees(
    cli: &GitCli,
    project_id: &ProjectId,
    project_path: &Path,
    known_worktree_paths: &[PathBuf],
) -> Result<Vec<DiscoveredWorktree>, GitError> {
    let layout = resolve_repo_layout(cli, project_path).await?;
    let entries = list_worktrees(cli, &layout.repo_root).await?;

    let known_set: HashSet<PathBuf> = known_worktree_paths
        .iter()
        .map(|p| canonicalize_or_normalize(p))
        .collect();

    let mut discovered = Vec::new();
    for entry in entries {
        if entry.is_main || entry.bare {
            continue;
        }
        let canon_path = canonicalize_or_normalize(&entry.path);
        if known_set.contains(&canon_path) {
            continue;
        }

        let cwd = if layout.subdir.is_empty() {
            canon_path.clone()
        } else {
            canonicalize_or_normalize(&canon_path.join(&layout.subdir))
        };

        discovered.push(DiscoveredWorktree {
            id: external_worktree_id(project_id, &canon_path),
            project_id: project_id.clone(),
            path: canon_path,
            cwd,
            branch: entry.branch,
            head_sha: entry.head_sha,
            external: true,
        });
    }

    Ok(discovered)
}

/// Lists untracked ignored files (e.g. `.env`, local secrets) present inside `worktree_path`.
pub async fn list_untracked_ignored_files(
    cli: &GitCli,
    worktree_path: &Path,
) -> Result<Vec<String>, GitError> {
    let canon = canonicalize_or_normalize(worktree_path);
    let opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let out = cli
        .run_checked(
            Some(&canon),
            [
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
            ],
            &opts,
        )
        .await?;

    let mut files = out.split_nul_paths();
    files.sort();
    files.dedup();
    Ok(files)
}

/// Safely removes a managed Git worktree while preserving its branch and commit history.
///
/// Safety guards:
/// - External worktrees (`external == true`) are strictly refused with [`GitError::WorktreeExternalReadOnly`].
/// - Primary repository worktree is never removed.
/// - Unless `force == true`, checks `git ls-files -z --others --ignored --exclude-standard` and
///   refuses removal with [`GitError::WorktreeHasIgnoredFiles`] if any untracked ignored files
///   (such as `.env`) exist.
pub async fn remove_worktree(cli: &GitCli, req: &RemoveWorktreeRequest) -> Result<(), GitError> {
    if req.external {
        return Err(GitError::WorktreeExternalReadOnly {
            path: req.worktree_path.clone(),
        });
    }

    let layout = resolve_repo_layout(cli, &req.project_path).await?;
    let target = canonicalize_or_normalize(&req.worktree_path);

    let entries = list_worktrees(cli, &layout.repo_root).await?;
    if entries.iter().any(|e| e.is_main && e.path == target) {
        return Err(GitError::InvalidPath {
            path: target,
            reason: "cannot remove the primary repository worktree".to_owned(),
        });
    }

    if !req.force && target.exists() {
        let ignored = list_untracked_ignored_files(cli, &target).await?;
        if !ignored.is_empty() {
            return Err(GitError::WorktreeHasIgnoredFiles {
                path: target,
                files: ignored,
            });
        }
    }

    let opts = GitExecOptions::new(cli.default_timeout());
    let mut args = vec![OsString::from("worktree"), OsString::from("remove")];
    if req.force {
        args.push(OsString::from("--force"));
    }
    args.push(OsString::from("--"));
    args.push(target.as_os_str().to_os_string());

    cli.run_checked(Some(&layout.repo_root), &args, &opts)
        .await
        .map_err(|err| GitError::WorktreeOperationFailed {
            message: err.to_string(),
            rollback_errors: Vec::new(),
        })?;

    Ok(())
}

/// Parses `git worktree list --porcelain -z` NUL-delimited output into [`WorktreeEntry`] records.
fn parse_worktree_porcelain_z(raw: &[u8]) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut current: Option<WorktreeEntry> = None;

    for token in raw.split(|&b| b == 0) {
        if token.is_empty() {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            continue;
        }

        let line = String::from_utf8_lossy(token);
        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(entry) = current.take() {
                entries.push(entry);
            }
            let is_main = entries.is_empty();
            current = Some(WorktreeEntry {
                path: canonicalize_or_normalize(Path::new(path_str)),
                head_sha: None,
                branch: None,
                branch_ref: None,
                is_main,
                bare: false,
                detached: false,
                locked: None,
                prunable: None,
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(sha) = line.strip_prefix("HEAD ") {
                entry.head_sha = Some(sha.to_owned());
            } else if let Some(branch_ref) = line.strip_prefix("branch ") {
                entry.branch_ref = Some(branch_ref.to_owned());
                entry.branch = Some(
                    branch_ref
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch_ref)
                        .to_owned(),
                );
            } else if line == "bare" {
                entry.bare = true;
            } else if line == "detached" {
                entry.detached = true;
            } else if line == "locked" {
                entry.locked = Some(String::new());
            } else if let Some(reason) = line.strip_prefix("locked ") {
                entry.locked = Some(reason.to_owned());
            } else if line == "prunable" {
                entry.prunable = Some(String::new());
            } else if let Some(reason) = line.strip_prefix("prunable ") {
                entry.prunable = Some(reason.to_owned());
            }
        }
    }

    if let Some(entry) = current.take() {
        entries.push(entry);
    }

    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_name_lexical_validation_rejects_unsafe_names() {
        assert!(validate_branch_name_lexical("feat/m1-06").is_ok());
        assert!(validate_branch_name_lexical("fix_123").is_ok());
        assert!(validate_branch_name_lexical("v1.2.3").is_ok());

        for bad in [
            "",
            " ",
            "-flag",
            "--orphan",
            "HEAD",
            "@",
            "a..b",
            "a//b",
            "a@{0}",
            ".hidden",
            "trailing.",
            "foo.lock",
            "a/.hidden/b",
            "a/b.lock/c",
            "with space",
            "with\nnewline",
            "with\0nul",
            "bad:colon",
            "bad*glob",
            "bad?mark",
            "bad~1",
            "bad^2",
            r"bad\slash",
        ] {
            assert!(
                validate_branch_name_lexical(bad).is_err(),
                "expected invalid branch name: {bad:?}"
            );
        }
    }

    #[test]
    fn parse_porcelain_z_handles_multiple_stanzas() {
        let sample = b"worktree /tmp/repo\0HEAD aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\0branch refs/heads/main\0\0worktree /tmp/repo-wt\0HEAD bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\0detached\0locked busy\0\0";
        let entries = parse_worktree_porcelain_z(sample);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_main);
        assert_eq!(entries[0].branch.as_deref(), Some("main"));
        assert_eq!(entries[0].branch_ref.as_deref(), Some("refs/heads/main"));
        assert!(!entries[1].is_main);
        assert!(entries[1].detached);
        assert_eq!(entries[1].locked.as_deref(), Some("busy"));
    }

    #[test]
    fn external_worktree_id_is_deterministic_sha256() {
        let project_id = ProjectId("proj_1".into());
        let id1 = external_worktree_id(&project_id, Path::new("/tmp/wt-a"));
        let id2 = external_worktree_id(&project_id, Path::new("/tmp/wt-a"));
        let id3 = external_worktree_id(&project_id, Path::new("/tmp/wt-b"));
        assert_eq!(id1, id2);
        assert_ne!(id1, id3);
        assert!(id1.0.starts_with("wt_external_"));
        assert_eq!(id1.0.len(), "wt_external_".len() + 64);
    }
}
