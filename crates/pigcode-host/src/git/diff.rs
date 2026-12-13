//! Deterministic checkpoint historical diffs (`--git-dir`) and live working-tree diffs
//! (supporting unborn empty repos via `EMPTY_TREE` and clean UTF-8 line/byte pagination).

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::path::{Path, PathBuf};

use pigcode_protocol::methods::CheckpointDiffResult;
use uuid::Uuid;

use crate::git::cli::{
    GitCli, GitError, GitExecOptions, canonicalize_or_normalize, normalize_rel_path,
    resolve_repo_layout, validate_revision_arg,
};

/// Canonical Git empty tree object SHA-1 used when diffing unborn / empty repositories.
pub const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Maximum number of untracked non-ignored files included in a live working-tree diff.
pub const MAX_UNTRACKED_DIFF_FILES: usize = 200;

/// Default UTF-8 byte budget per paginated diff page (64 KiB).
pub const DEFAULT_DIFF_LIMIT_BYTES: usize = 64 * 1024;

/// Deterministic `git diff` subcommand flags mandated by RFC 02 §4.3.
const DETERMINISTIC_DIFF_FLAGS: &[&str] = &[
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--no-renames",
    "--submodule=short",
];

/// Pagination parameters for UTF-8 line/byte bounded patch responses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiffPageRequest {
    /// Decimal UTF-8 byte offset cursor returned by a previous page (`None` starts at byte `0`).
    pub cursor: Option<String>,
    /// Maximum UTF-8 bytes to return in this page (defaults to [`DEFAULT_DIFF_LIMIT_BYTES`]).
    pub limit_bytes: Option<usize>,
    /// Optional maximum number of lines (`\n`-delimited) to return in this page.
    pub max_lines: Option<usize>,
}

/// Paginated slice of a unified diff patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaginatedPatch {
    pub patch: String,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub total_bytes: usize,
}

/// Complete diff result returned by historical checkpoint diffs and live working-tree diffs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffResult {
    pub patch: String,
    pub changed_paths: Vec<String>,
    pub has_more: bool,
    pub next_cursor: Option<String>,
    pub total_bytes: usize,
    pub untracked_truncated: bool,
}

impl DiffResult {
    /// Converts this diff result into the wire-level [`CheckpointDiffResult`] protocol payload.
    #[must_use]
    pub fn into_protocol_result(self) -> CheckpointDiffResult {
        CheckpointDiffResult {
            patch: self.patch,
            changed_paths: self.changed_paths,
            has_more: self.has_more,
            next_cursor: self.next_cursor,
        }
    }
}

/// Splits `full_patch` on clean UTF-8 line and character boundaries without ever breaking
/// multi-byte UTF-8 sequences or stalling on oversized single lines.
pub fn paginate_utf8_patch(
    full_patch: &str,
    page: &DiffPageRequest,
) -> Result<PaginatedPatch, GitError> {
    let total_bytes = full_patch.len();
    let offset = match &page.cursor {
        None => 0,
        Some(raw) => {
            let parsed = raw.parse::<usize>().map_err(|_| GitError::InvalidCursor {
                cursor: raw.clone(),
                reason: "cursor must be a non-negative integer UTF-8 byte offset".to_owned(),
            })?;
            if parsed > total_bytes {
                return Err(GitError::InvalidCursor {
                    cursor: raw.clone(),
                    reason: format!("cursor {parsed} exceeds patch length {total_bytes}"),
                });
            }
            if !full_patch.is_char_boundary(parsed) {
                return Err(GitError::InvalidCursor {
                    cursor: raw.clone(),
                    reason: format!("cursor {parsed} is not on a UTF-8 character boundary"),
                });
            }
            parsed
        }
    };

    let limit_bytes = match page.limit_bytes {
        Some(0) => {
            return Err(GitError::InvalidCursor {
                cursor: page.cursor.clone().unwrap_or_default(),
                reason: "limit_bytes must be greater than zero".to_owned(),
            });
        }
        Some(n) => n,
        None => DEFAULT_DIFF_LIMIT_BYTES,
    };

    if page.max_lines == Some(0) {
        return Err(GitError::InvalidCursor {
            cursor: page.cursor.clone().unwrap_or_default(),
            reason: "max_lines must be greater than zero".to_owned(),
        });
    }

    if offset == total_bytes {
        return Ok(PaginatedPatch {
            patch: String::new(),
            has_more: false,
            next_cursor: None,
            total_bytes,
        });
    }

    let remaining = &full_patch[offset..];

    // Optional line cap (count up to `max_lines` newline-terminated lines).
    let line_cap_bytes = match page.max_lines {
        Some(max_lines) => byte_end_after_n_lines(remaining, max_lines),
        None => remaining.len(),
    };

    let effective_cap = limit_bytes.min(line_cap_bytes);

    if remaining.len() <= effective_cap {
        return Ok(PaginatedPatch {
            patch: remaining.to_owned(),
            has_more: false,
            next_cursor: None,
            total_bytes,
        });
    }

    // Clamp to the largest valid UTF-8 character boundary `<= effective_cap`.
    let mut char_end = floor_char_boundary(remaining, effective_cap);
    if char_end == 0 {
        // Guarantee strict forward progress even when `limit_bytes` is smaller than one multi-byte char.
        char_end = remaining.chars().next().map(char::len_utf8).unwrap_or(0);
    }

    // Prefer a clean `\n` line boundary inside `[0..char_end]` when available.
    let slice_end = match remaining[..char_end].rfind('\n') {
        Some(nl_idx) => nl_idx + 1,
        None => char_end,
    };

    let next_offset = offset + slice_end;
    let has_more = next_offset < total_bytes;
    let next_cursor = has_more.then(|| next_offset.to_string());

    Ok(PaginatedPatch {
        patch: remaining[..slice_end].to_owned(),
        has_more,
        next_cursor,
        total_bytes,
    })
}

fn byte_end_after_n_lines(s: &str, max_lines: usize) -> usize {
    let mut seen = 0usize;
    for (idx, b) in s.bytes().enumerate() {
        if b == b'\n' {
            seen += 1;
            if seen == max_lines {
                return idx + 1;
            }
        }
    }
    s.len()
}

fn floor_char_boundary(s: &str, max_bytes: usize) -> usize {
    let mut idx = max_bytes.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Validates and normalizes an optional `--relative=<prefix>` subdirectory filter.
fn sanitize_relative_prefix(prefix: Option<&str>) -> Result<Option<String>, GitError> {
    let Some(raw) = prefix else {
        return Ok(None);
    };
    let normalized = normalize_rel_path(raw);
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.starts_with('-')
        || normalized.contains('\0')
        || normalized.chars().any(char::is_control)
        || normalized.split('/').any(|seg| seg == "..")
    {
        return Err(GitError::InvalidSubdir {
            subdir: raw.to_owned(),
            reason: "relative diff prefix contains forbidden or traversal characters".to_owned(),
        });
    }
    Ok(Some(normalized))
}

/// Returns only the normalized changed file paths between two historical revisions using
/// `--git-dir <git_common_dir>` (works even after the original worktree has been deleted).
pub async fn diff_changed_paths(
    cli: &GitCli,
    git_common_dir: &Path,
    from_rev: &str,
    to_rev: &str,
    relative_prefix: Option<&str>,
) -> Result<Vec<String>, GitError> {
    validate_revision_arg(from_rev)?;
    validate_revision_arg(to_rev)?;
    let rel = sanitize_relative_prefix(relative_prefix)?;

    if !git_common_dir.is_dir() {
        return Err(GitError::InvalidPath {
            path: git_common_dir.to_path_buf(),
            reason: "git_common_dir does not exist or is not a directory".to_owned(),
        });
    }

    let opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs()
        .with_git_dir(git_common_dir);

    let mut args: Vec<String> = vec![
        "diff".to_owned(),
        "--name-only".to_owned(),
        "-z".to_owned(),
        "--no-renames".to_owned(),
    ];
    if let Some(prefix) = rel {
        args.push(format!("--relative={prefix}"));
    }
    args.push(from_rev.to_owned());
    args.push(to_rev.to_owned());
    args.push("--".to_owned());

    let out = cli.run_checked(None, &args, &opts).await?;
    let mut paths = out.split_nul_paths();
    paths.sort();
    paths.dedup();
    Ok(paths)
}

/// Computes a deterministic paginated diff between two historical checkpoint revisions using
/// `--git-dir <git_common_dir>`.
///
/// Because this reads directly from the shared Git object database, historical checkpoint diffs
/// remain readable even after the associated worktree checkout has been removed.
pub async fn diff_checkpoints(
    cli: &GitCli,
    git_common_dir: &Path,
    from_rev: &str,
    to_rev: &str,
    relative_prefix: Option<&str>,
    page: &DiffPageRequest,
) -> Result<DiffResult, GitError> {
    validate_revision_arg(from_rev)?;
    validate_revision_arg(to_rev)?;
    let rel = sanitize_relative_prefix(relative_prefix)?;

    if !git_common_dir.is_dir() {
        return Err(GitError::InvalidPath {
            path: git_common_dir.to_path_buf(),
            reason: "git_common_dir does not exist or is not a directory".to_owned(),
        });
    }

    let opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs()
        .with_git_dir(git_common_dir);

    let mut patch_args: Vec<String> = Vec::with_capacity(10);
    patch_args.push("diff".to_owned());
    for flag in DETERMINISTIC_DIFF_FLAGS {
        patch_args.push((*flag).to_owned());
    }
    if let Some(prefix) = &rel {
        patch_args.push(format!("--relative={prefix}"));
    }
    patch_args.push(from_rev.to_owned());
    patch_args.push(to_rev.to_owned());
    patch_args.push("--".to_owned());

    let patch_out = cli.run_checked(None, &patch_args, &opts).await?;
    let changed_paths =
        diff_changed_paths(cli, git_common_dir, from_rev, to_rev, rel.as_deref()).await?;

    let full_patch = patch_out.stdout_string();
    let paginated = paginate_utf8_patch(&full_patch, page)?;

    Ok(DiffResult {
        patch: paginated.patch,
        changed_paths,
        has_more: paginated.has_more,
        next_cursor: paginated.next_cursor,
        total_bytes: paginated.total_bytes,
        untracked_truncated: false,
    })
}

/// Computes a deterministic live working-tree diff against `base_rev` (defaulting to `HEAD`, or
/// [`EMPTY_TREE_SHA`] in unborn empty repositories), including up to [`MAX_UNTRACKED_DIFF_FILES`]
/// untracked non-ignored files via `git diff --no-index`.
pub async fn diff_working_tree(
    cli: &GitCli,
    workspace_path: &Path,
    base_rev: Option<&str>,
    page: &DiffPageRequest,
) -> Result<DiffResult, GitError> {
    let result = collect_working_tree(cli, workspace_path, base_rev, None).await?;
    let paginated = paginate_utf8_patch(&result.text, page)?;
    Ok(DiffResult {
        patch: paginated.patch,
        changed_paths: result.changed_paths,
        has_more: paginated.has_more,
        next_cursor: paginated.next_cursor,
        total_bytes: paginated.total_bytes,
        untracked_truncated: result.untracked_truncated,
    })
}

/// First-page preview without a cursor or exact full-patch length.
#[derive(Debug, Clone, Default)]
pub struct WorkingTreePreview {
    pub patch: String,
    pub truncated: bool,
    /// All tracked changes and non-ignored new files, even past the preview.
    pub total_files: usize,
}

/// Matches the first page of [`diff_working_tree`] without materializing
/// all file contents just to count the bytes outside the viewport.
pub async fn preview_working_tree(
    cli: &GitCli,
    workspace_path: &Path,
    limit_bytes: usize,
) -> Result<WorkingTreePreview, GitError> {
    let page = DiffPageRequest {
        limit_bytes: Some(limit_bytes),
        ..Default::default()
    };
    let result = collect_working_tree(cli, workspace_path, None, Some(limit_bytes)).await?;
    let first = paginate_utf8_patch(&result.text, &page)?;
    Ok(WorkingTreePreview {
        patch: first.patch,
        truncated: first.has_more || result.untracked_truncated,
        total_files: result.total_files,
    })
}

struct WorkingTreePatch {
    text: String,
    changed_paths: Vec<String>,
    total_files: usize,
    untracked_truncated: bool,
}

async fn collect_working_tree(
    cli: &GitCli,
    workspace_path: &Path,
    base_rev: Option<&str>,
    preview_limit: Option<usize>,
) -> Result<WorkingTreePatch, GitError> {
    let layout = resolve_repo_layout(cli, workspace_path).await?;
    let canon_ws = canonicalize_or_normalize(workspace_path);

    let ro_opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let effective_base = match base_rev {
        Some(rev) => {
            validate_revision_arg(rev)?;
            if rev == "HEAD" {
                resolve_head_or_empty_tree(cli, &layout.repo_root, &ro_opts).await?
            } else {
                rev.to_owned()
            }
        }
        None => resolve_head_or_empty_tree(cli, &layout.repo_root, &ro_opts).await?,
    };

    let rel_prefix = if layout.subdir.is_empty() {
        None
    } else {
        Some(layout.subdir.clone())
    };

    // 1. Discover untracked non-ignored files first so we can separate brand-new untracked files
    // from files that already existed in `effective_base` (e.g. a zero-pollution checkpoint).
    let untracked_out = cli
        .run_checked(
            Some(&canon_ws),
            ["ls-files", "-z", "--others", "--exclude-standard"],
            &ro_opts,
        )
        .await?;
    let mut untracked_files = untracked_out.split_nul_paths();
    untracked_files.sort();
    untracked_files.dedup();

    let base_present = if !untracked_files.is_empty() && effective_base != EMPTY_TREE_SHA {
        filter_paths_present_in_tree(
            cli,
            &layout.repo_root,
            &effective_base,
            rel_prefix.as_deref(),
            &untracked_files,
        )
        .await?
    } else {
        BTreeSet::new()
    };

    if !base_present.is_empty() {
        untracked_files.retain(|rel| !base_present.contains(rel));
    }

    // If `effective_base` contains files that are currently untracked in the user's index,
    // use an isolated temporary index copy with intent-to-add (`git add -N`) so `git diff`
    // compares those working-tree files accurately against `effective_base` without writing
    // objects or touching `.git/index`.
    let temp_diff_index = if !base_present.is_empty() {
        let guard = TempDiffIndexGuard::from_existing_index(&layout.git_dir.join("index"))?;
        let base_repo_paths: Vec<String> = base_present
            .iter()
            .map(|rel| match &rel_prefix {
                Some(prefix) => format!("{prefix}/{rel}"),
                None => rel.clone(),
            })
            .collect();
        let intent_opts = GitExecOptions::new(cli.default_timeout())
            .with_literal_pathspecs()
            .with_env("GIT_INDEX_FILE", guard.index_path());
        for chunk in base_repo_paths.chunks(MAX_UNTRACKED_DIFF_FILES) {
            let mut args: Vec<OsString> = Vec::with_capacity(chunk.len() + 3);
            args.push(OsString::from("add"));
            args.push(OsString::from("-N"));
            args.push(OsString::from("--"));
            for path in chunk {
                args.push(OsString::from(path));
            }
            cli.run_checked(Some(&layout.repo_root), &args, &intent_opts)
                .await?;
        }
        Some(guard)
    } else {
        None
    };

    let mut diff_opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs();
    if let Some(guard) = &temp_diff_index {
        diff_opts = diff_opts.with_env("GIT_INDEX_FILE", guard.index_path());
    }

    // 2. Tracked / staged (plus checkpoint-baseline) changes against `effective_base`.
    let mut tracked_args: Vec<String> = Vec::with_capacity(10);
    tracked_args.push("diff".to_owned());
    for flag in DETERMINISTIC_DIFF_FLAGS {
        tracked_args.push((*flag).to_owned());
    }
    if let Some(prefix) = &rel_prefix {
        tracked_args.push(format!("--relative={prefix}"));
    }
    tracked_args.push(effective_base.clone());
    tracked_args.push("--".to_owned());

    // Retain one complete UTF-8 scalar beyond the page boundary so truncation
    // is distinguishable from an exact fit, even on a long non-ASCII line.
    let patch_cli = preview_limit.map(|n| cli.capture_prefix(n.saturating_add(4)));
    let patch_cli = patch_cli.as_ref().unwrap_or(cli);
    let tracked_patch = patch_cli
        .run_checked(Some(&layout.repo_root), &tracked_args, &diff_opts)
        .await?
        .stdout_string();

    let mut name_args: Vec<String> = vec![
        "diff".to_owned(),
        "--name-only".to_owned(),
        "-z".to_owned(),
        "--no-renames".to_owned(),
    ];
    if let Some(prefix) = &rel_prefix {
        name_args.push(format!("--relative={prefix}"));
    }
    name_args.push(effective_base);
    name_args.push("--".to_owned());

    let tracked_names = cli
        .run_checked(Some(&layout.repo_root), &name_args, &diff_opts)
        .await?
        .split_nul_paths();

    drop(temp_diff_index);

    let mut changed_set: BTreeSet<String> = tracked_names.into_iter().collect();
    // Files present in the baseline were already removed from untracked_files.
    let total_files = changed_set.len().saturating_add(untracked_files.len());

    // 3. Brand-new untracked non-ignored files (capped at `MAX_UNTRACKED_DIFF_FILES`).
    let untracked_truncated = untracked_files.len() > MAX_UNTRACKED_DIFF_FILES;
    if untracked_truncated {
        untracked_files.truncate(MAX_UNTRACKED_DIFF_FILES);
    }

    let no_index_opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs();

    let mut full_patch = tracked_patch;
    for rel in untracked_files {
        if preview_limit.is_some_and(|limit| full_patch.len() > limit) {
            break;
        }
        if preview_limit.is_none() {
            changed_set.insert(rel.clone());
        }

        let args = [
            OsString::from("diff"),
            OsString::from("--no-index"),
            OsString::from("--no-color"),
            OsString::from("--no-ext-diff"),
            OsString::from("--no-textconv"),
            OsString::from("--"),
            OsString::from("/dev/null"),
            OsString::from(&rel),
        ];

        let out = patch_cli
            .run_raw(Some(&canon_ws), &args, &no_index_opts)
            .await?;
        // `git diff --no-index` returns exit code 1 when differences are found (normal).
        match out.status_code {
            Some(0 | 1) => {
                let chunk = out.stdout_string();
                if !chunk.is_empty() {
                    if !full_patch.is_empty() && !full_patch.ends_with('\n') {
                        full_patch.push('\n');
                    }
                    full_patch.push_str(&chunk);
                }
            }
            code => {
                return Err(GitError::CommandFailed {
                    args: vec![
                        "diff".to_owned(),
                        "--no-index".to_owned(),
                        "/dev/null".to_owned(),
                        rel,
                    ],
                    cwd: Some(canon_ws),
                    exit_code: code,
                    stdout: out.stdout_string(),
                    stderr: out.stderr_string(),
                });
            }
        }
    }

    Ok(WorkingTreePatch {
        text: full_patch,
        changed_paths: changed_set.into_iter().collect(),
        total_files,
        untracked_truncated,
    })
}

async fn filter_paths_present_in_tree(
    cli: &GitCli,
    repo_root: &Path,
    tree_ish: &str,
    rel_prefix: Option<&str>,
    rel_paths: &[String],
) -> Result<BTreeSet<String>, GitError> {
    let opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs();

    let mut present = BTreeSet::new();
    for chunk in rel_paths.chunks(MAX_UNTRACKED_DIFF_FILES) {
        let mut args: Vec<OsString> = Vec::with_capacity(chunk.len() + 6);
        args.push(OsString::from("ls-tree"));
        args.push(OsString::from("-r"));
        args.push(OsString::from("-z"));
        args.push(OsString::from("--name-only"));
        args.push(OsString::from(tree_ish));
        args.push(OsString::from("--"));
        for rel in chunk {
            let repo_rel = match rel_prefix {
                Some(prefix) => format!("{prefix}/{rel}"),
                None => rel.clone(),
            };
            args.push(OsString::from(repo_rel));
        }

        let out = cli.run_checked(Some(repo_root), &args, &opts).await?;
        for found in out.split_nul_paths() {
            let local = match rel_prefix {
                Some(prefix) => found
                    .strip_prefix(&format!("{prefix}/"))
                    .unwrap_or(&found)
                    .to_owned(),
                None => found,
            };
            present.insert(local);
        }
    }

    Ok(present)
}

struct TempDiffIndexGuard {
    dir: PathBuf,
    index_path: PathBuf,
}

impl TempDiffIndexGuard {
    fn from_existing_index(existing_index: &Path) -> Result<Self, GitError> {
        let dir =
            std::env::temp_dir().join(format!("pigcode-diff-index-{}", Uuid::new_v4().simple()));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(|source| GitError::Io {
            context: format!(
                "creating private temporary diff index directory '{}'",
                dir.display()
            ),
            source,
        })?;

        let index_path = dir.join("index");
        if existing_index.is_file() {
            fs::copy(existing_index, &index_path).map_err(|source| {
                if let Err(rm_err) = fs::remove_dir_all(&dir)
                    && rm_err.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::debug!(path = %dir.display(), error = %rm_err, "failed to clean up temp diff dir");
                }
                GitError::Io {
                    context: format!(
                        "copying git index '{}' for read-only live diff",
                        existing_index.display()
                    ),
                    source,
                }
            })?;
        }

        Ok(Self { dir, index_path })
    }

    fn index_path(&self) -> &Path {
        &self.index_path
    }
}

impl Drop for TempDiffIndexGuard {
    fn drop(&mut self) {
        for file in [&self.index_path, &self.dir.join("index.lock")] {
            if let Err(err) = fs::remove_file(file)
                && err.kind() != std::io::ErrorKind::NotFound
            {
                tracing::debug!(path = %file.display(), error = %err, "failed to remove temporary diff index file");
            }
        }
        if let Err(err) = fs::remove_dir_all(&self.dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(path = %self.dir.display(), error = %err, "failed to remove temporary diff index directory");
        }
    }
}

async fn resolve_head_or_empty_tree(
    cli: &GitCli,
    repo_root: &Path,
    ro_opts: &GitExecOptions,
) -> Result<String, GitError> {
    let out = cli
        .run_raw(
            Some(repo_root),
            ["rev-parse", "--verify", "-q", "HEAD^{commit}"],
            ro_opts,
        )
        .await?;

    if out.success() {
        let sha = out.stdout_trimmed();
        if !sha.is_empty() {
            return Ok(sha);
        }
    }
    Ok(EMPTY_TREE_SHA.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginate_utf8_preserves_multibyte_chars_and_line_boundaries() {
        let patch = "line1: 你好世界\nline2: 🚀🦀\nline3: end\n";
        let mut reassembled = String::new();
        let mut cursor = None;
        let mut pages = 0;

        loop {
            let page = paginate_utf8_patch(
                patch,
                &DiffPageRequest {
                    cursor: cursor.clone(),
                    limit_bytes: Some(12),
                    max_lines: None,
                },
            )
            .expect("pagination must succeed");
            reassembled.push_str(&page.patch);
            pages += 1;
            if !page.has_more {
                assert!(page.next_cursor.is_none());
                break;
            }
            assert!(page.next_cursor.is_some());
            cursor = page.next_cursor;
            assert!(pages < 20, "pagination must terminate");
        }

        assert_eq!(reassembled, patch);
        assert!(pages >= 3);
    }

    #[test]
    fn paginate_utf8_makes_progress_when_limit_smaller_than_char() {
        let patch = "中🚀";
        let p1 = paginate_utf8_patch(
            patch,
            &DiffPageRequest {
                cursor: None,
                limit_bytes: Some(1),
                max_lines: None,
            },
        )
        .expect("page 1");
        assert_eq!(p1.patch, "中");
        assert!(p1.has_more);

        let p2 = paginate_utf8_patch(
            patch,
            &DiffPageRequest {
                cursor: p1.next_cursor,
                limit_bytes: Some(1),
                max_lines: None,
            },
        )
        .expect("page 2");
        assert_eq!(p2.patch, "🚀");
        assert!(!p2.has_more);
        assert!(p2.next_cursor.is_none());
    }

    #[test]
    fn paginate_utf8_rejects_mid_char_cursor() {
        let patch = "你好";
        let err = paginate_utf8_patch(
            patch,
            &DiffPageRequest {
                cursor: Some("1".to_owned()),
                limit_bytes: Some(10),
                max_lines: None,
            },
        );
        assert!(matches!(err, Err(GitError::InvalidCursor { .. })));
    }
}
