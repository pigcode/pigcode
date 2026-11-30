//! `.worktreeinclude` rule intersection and symlink-safe ignored file copying.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::git::cli::{
    GitCli, GitError, GitExecOptions, canonicalize_or_normalize, normalize_rel_path,
};

/// Repository-root file listing ignored files to copy into newly created worktrees.
pub const WORKTREE_INCLUDE_FILE: &str = ".worktreeinclude";

/// Maximum pathspec arguments passed to a single `git ls-files` intersection batch.
const LS_FILES_BATCH_SIZE: usize = 200;

/// Reason a candidate path matched by `.worktreeinclude` was skipped instead of copied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncludeSkipReason {
    /// Path targets `.git` or an entry inside `.git`.
    GitInternalPath,
    /// Path attempts directory traversal, absolute indexing, or contains invalid components.
    PathTraversal,
    /// Source or destination path traverses or points through a symlink escaping the repository root.
    SymlinkEscape,
    /// Source entry is a symlink (symlinks are never copied to prevent escape or broken links).
    Symlink,
    /// Source entry is not a regular file (e.g. directory, FIFO, socket).
    UnsupportedFileType,
    /// Target file already exists in the destination worktree (`O_EXCL` collision).
    AlreadyExists,
}

/// Record of a candidate path that was safely filtered out during `.worktreeinclude` copying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedInclude {
    pub path: String,
    pub reason: IncludeSkipReason,
    pub detail: String,
}

/// Summary report returned after copying `.worktreeinclude` matches into a worktree.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IncludeCopyReport {
    /// `/`-normalized relative paths that were copied into the destination worktree.
    pub copied: Vec<String>,
    /// Candidate paths that were filtered out for safety or conflict reasons.
    pub skipped: Vec<SkippedInclude>,
}

/// Validates a single relative include candidate against path traversal, `.git` targeting,
/// non-regular file types, and source/destination symlink escapes.
///
/// Returns the sanitized relative [`PathBuf`] built exclusively from validated normal segments.
pub fn validate_include_candidate(
    source_root: &Path,
    dest_root: &Path,
    rel_path: &str,
) -> Result<PathBuf, GitError> {
    let segments =
        validate_relative_segments(rel_path).map_err(|(reason, detail)| GitError::InvalidPath {
            path: PathBuf::from(rel_path),
            reason: format!("{reason:?}: {detail}"),
        })?;

    let canon_source = canonicalize_or_normalize(source_root);
    let canon_dest = canonicalize_or_normalize(dest_root);

    // 1. Walk source components using `symlink_metadata` so no intermediate or final symlink is followed.
    let mut cur_src = canon_source.clone();
    for (idx, seg) in segments.iter().enumerate() {
        cur_src.push(seg);
        let meta = fs::symlink_metadata(&cur_src).map_err(|source| GitError::Io {
            context: format!("inspecting include source '{}'", cur_src.display()),
            source,
        })?;
        let is_last = idx + 1 == segments.len();

        if meta.file_type().is_symlink() {
            let target = resolve_symlink_target_for_error(&cur_src);
            return Err(GitError::SymlinkEscape {
                path: cur_src,
                target,
            });
        }

        if is_last {
            if !meta.file_type().is_file() {
                return Err(GitError::InvalidPath {
                    path: cur_src,
                    reason: "include candidate is not a regular file".to_owned(),
                });
            }
        } else if !meta.file_type().is_dir() {
            return Err(GitError::InvalidPath {
                path: cur_src,
                reason: "include parent component is not a directory".to_owned(),
            });
        }
    }

    // Defense-in-depth: confirm canonicalized source file stays strictly inside `canon_source`.
    let canon_src_file = fs::canonicalize(&cur_src).map_err(|source| GitError::Io {
        context: format!("canonicalizing include source '{}'", cur_src.display()),
        source,
    })?;
    let canon_src_file = canonicalize_or_normalize(&canon_src_file);
    if !canon_src_file.starts_with(&canon_source) {
        return Err(GitError::SymlinkEscape {
            path: cur_src,
            target: canon_src_file,
        });
    }

    // 2. Walk existing destination ancestors to ensure tracked symlinks cannot redirect writes outside `dest_root`.
    let mut cur_dst = canon_dest;
    for (idx, seg) in segments.iter().enumerate() {
        cur_dst.push(seg);
        let is_last = idx + 1 == segments.len();
        match fs::symlink_metadata(&cur_dst) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let target = resolve_symlink_target_for_error(&cur_dst);
                    return Err(GitError::SymlinkEscape {
                        path: cur_dst,
                        target,
                    });
                }
                if !is_last && !meta.file_type().is_dir() {
                    return Err(GitError::InvalidPath {
                        path: cur_dst,
                        reason: "destination parent component exists and is not a directory"
                            .to_owned(),
                    });
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(GitError::Io {
                    context: format!("inspecting include destination '{}'", cur_dst.display()),
                    source,
                });
            }
        }
    }

    let mut clean_rel = PathBuf::new();
    for seg in segments {
        clean_rel.push(seg);
    }
    Ok(clean_rel)
}

/// Lists ignored untracked files matched by BOTH `.worktreeinclude` and standard Git ignore rules
/// (`git ls-files --others --ignored --exclude-standard`).
///
/// Returns an empty list if `.worktreeinclude` does not exist.
/// Returns [`GitError::SymlinkEscape`] if `.worktreeinclude` itself is a symlink escaping `repo_root`.
pub async fn list_worktree_include_candidates(
    cli: &GitCli,
    repo_root: &Path,
) -> Result<Vec<String>, GitError> {
    let canon_root = canonicalize_or_normalize(repo_root);
    let include_file = canon_root.join(WORKTREE_INCLUDE_FILE);

    let meta = match fs::symlink_metadata(&include_file) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(GitError::Io {
                context: format!("inspecting '{}'", include_file.display()),
                source,
            });
        }
    };

    if meta.file_type().is_symlink() {
        let resolved = fs::canonicalize(&include_file)
            .map(|p| canonicalize_or_normalize(&p))
            .map_err(|_| GitError::SymlinkEscape {
                path: include_file.clone(),
                target: resolve_symlink_target_for_error(&include_file),
            })?;
        if !resolved.starts_with(&canon_root) {
            return Err(GitError::SymlinkEscape {
                path: include_file,
                target: resolved,
            });
        }
        if !resolved.is_file() {
            return Err(GitError::InvalidPath {
                path: include_file,
                reason: ".worktreeinclude symlink does not point to a regular file".to_owned(),
            });
        }
    } else if !meta.file_type().is_file() {
        return Err(GitError::InvalidPath {
            path: include_file,
            reason: ".worktreeinclude must be a regular file".to_owned(),
        });
    }

    // Step 1: untracked files matched by `.worktreeinclude` rules.
    let opts = GitExecOptions::new(cli.default_timeout()).read_only();
    let mut exclude_arg = OsString::from("--exclude-from=");
    exclude_arg.push(include_file.as_os_str());

    let matched_include = cli
        .run_checked(
            Some(&canon_root),
            [
                OsString::from("ls-files"),
                OsString::from("-z"),
                OsString::from("--others"),
                OsString::from("--ignored"),
                exclude_arg,
            ],
            &opts,
        )
        .await?
        .split_nul_paths();

    if matched_include.is_empty() {
        return Ok(Vec::new());
    }

    // Step 2: intersect with standard ignore rules (`--exclude-standard`), scoped to Step 1 candidates
    // so large unrelated ignored trees (e.g. `node_modules/`, `target/`) are never enumerated.
    let intersect_opts = GitExecOptions::new(cli.default_timeout())
        .read_only()
        .with_literal_pathspecs();

    let mut intersection = BTreeSet::new();
    for chunk in matched_include.chunks(LS_FILES_BATCH_SIZE) {
        let mut args: Vec<OsString> = Vec::with_capacity(chunk.len() + 6);
        args.push(OsString::from("ls-files"));
        args.push(OsString::from("-z"));
        args.push(OsString::from("--others"));
        args.push(OsString::from("--ignored"));
        args.push(OsString::from("--exclude-standard"));
        args.push(OsString::from("--"));
        for rel in chunk {
            args.push(OsString::from(rel));
        }

        let batch_out = cli
            .run_checked(Some(&canon_root), &args, &intersect_opts)
            .await?;
        for path in batch_out.split_nul_paths() {
            intersection.insert(path);
        }
    }

    Ok(intersection.into_iter().collect())
}

/// Copies the intersection of `.worktreeinclude` and `.gitignore` (`--exclude-standard`) from
/// `source_root` into `dest_root`, strictly filtering `.git` paths, path traversal, and symlinks,
/// and creating destination files atomically with `OpenOptions::create_new(true)` (`O_EXCL`).
pub async fn copy_worktree_includes(
    cli: &GitCli,
    source_root: &Path,
    dest_root: &Path,
) -> Result<IncludeCopyReport, GitError> {
    let canon_source = canonicalize_or_normalize(source_root);
    let canon_dest = canonicalize_or_normalize(dest_root);

    let candidates = list_worktree_include_candidates(cli, &canon_source).await?;
    let mut report = IncludeCopyReport::default();

    'candidates: for candidate in candidates {
        let norm = normalize_rel_path(&candidate);
        match classify_candidate(&canon_source, &canon_dest, &norm)? {
            CandidateDecision::Skip(skipped) => {
                report.skipped.push(skipped);
            }
            CandidateDecision::Copy(segments) => {
                let mut src_file = canon_source.clone();
                let mut dst_file = canon_dest.clone();
                for seg in &segments {
                    src_file.push(seg);
                    dst_file.push(seg);
                }

                // Create intermediate directories one segment at a time, re-verifying no symlinks.
                if segments.len() > 1 {
                    let mut cur_dst = canon_dest.clone();
                    for seg in &segments[..segments.len() - 1] {
                        cur_dst.push(seg);
                        match fs::symlink_metadata(&cur_dst) {
                            Ok(meta) => {
                                if meta.file_type().is_symlink() {
                                    report.skipped.push(SkippedInclude {
                                        path: norm.clone(),
                                        reason: IncludeSkipReason::SymlinkEscape,
                                        detail: format!(
                                            "destination parent '{}' is a symlink",
                                            cur_dst.display()
                                        ),
                                    });
                                    continue 'candidates;
                                }
                                if !meta.file_type().is_dir() {
                                    return Err(GitError::InvalidPath {
                                        path: cur_dst,
                                        reason: "destination parent exists and is not a directory"
                                            .to_owned(),
                                    });
                                }
                            }
                            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                                fs::create_dir(&cur_dst).map_err(|source| GitError::Io {
                                    context: format!(
                                        "creating include destination directory '{}'",
                                        cur_dst.display()
                                    ),
                                    source,
                                })?;
                            }
                            Err(source) => {
                                return Err(GitError::Io {
                                    context: format!(
                                        "inspecting include destination directory '{}'",
                                        cur_dst.display()
                                    ),
                                    source,
                                });
                            }
                        }
                    }
                }

                // Final re-check that destination parent didn't turn into a symlink.
                if let Some(parent) = dst_file.parent() {
                    let canon_parent = canonicalize_or_normalize(parent);
                    if !canon_parent.starts_with(&canon_dest) {
                        report.skipped.push(SkippedInclude {
                            path: norm,
                            reason: IncludeSkipReason::SymlinkEscape,
                            detail: format!(
                                "destination parent '{}' escaped worktree root",
                                canon_parent.display()
                            ),
                        });
                        continue;
                    }
                }

                // Open destination exclusively (`O_EXCL`) — fails if a file or symlink already exists.
                let mut dst = match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&dst_file)
                {
                    Ok(f) => f,
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                        report.skipped.push(SkippedInclude {
                            path: norm,
                            reason: IncludeSkipReason::AlreadyExists,
                            detail: "destination file already exists".to_owned(),
                        });
                        continue;
                    }
                    Err(source) => {
                        return Err(GitError::Io {
                            context: format!(
                                "creating include destination file '{}'",
                                dst_file.display()
                            ),
                            source,
                        });
                    }
                };

                let mut src = fs::File::open(&src_file).map_err(|source| {
                    // Clean up the newly created empty destination file before bubbling error.
                    if let Err(rm_err) = fs::remove_file(&dst_file)
                        && rm_err.kind() != io::ErrorKind::NotFound
                    {
                        tracing::debug!(path = %dst_file.display(), error = %rm_err, "failed to clean up partial include file");
                    }
                    GitError::Io {
                        context: format!("opening include source file '{}'", src_file.display()),
                        source,
                    }
                })?;

                let src_meta = src.metadata().map_err(|source| {
                    if let Err(rm_err) = fs::remove_file(&dst_file)
                        && rm_err.kind() != io::ErrorKind::NotFound
                    {
                        tracing::debug!(path = %dst_file.display(), error = %rm_err, "failed to clean up partial include file");
                    }
                    GitError::Io {
                        context: format!("reading metadata of '{}'", src_file.display()),
                        source,
                    }
                })?;

                io::copy(&mut src, &mut dst).map_err(|source| {
                    if let Err(rm_err) = fs::remove_file(&dst_file)
                        && rm_err.kind() != io::ErrorKind::NotFound
                    {
                        tracing::debug!(path = %dst_file.display(), error = %rm_err, "failed to clean up partial include file");
                    }
                    GitError::Io {
                        context: format!(
                            "copying include file '{}' to '{}'",
                            src_file.display(),
                            dst_file.display()
                        ),
                        source,
                    }
                })?;

                // Best-effort permission preservation for regular files (e.g. `0o600` `.env`).
                if let Err(perm_err) = dst.set_permissions(src_meta.permissions()) {
                    tracing::debug!(path = %dst_file.display(), error = %perm_err, "best-effort permission preservation skipped");
                }

                report.copied.push(norm);
            }
        }
    }

    Ok(report)
}

enum CandidateDecision {
    Copy(Vec<String>),
    Skip(SkippedInclude),
}

fn classify_candidate(
    canon_source: &Path,
    canon_dest: &Path,
    rel_path: &str,
) -> Result<CandidateDecision, GitError> {
    let segments = match validate_relative_segments(rel_path) {
        Ok(segs) => segs,
        Err((reason, detail)) => {
            return Ok(CandidateDecision::Skip(SkippedInclude {
                path: rel_path.to_owned(),
                reason,
                detail,
            }));
        }
    };

    // Inspect every component under `canon_source`.
    let mut cur_src = canon_source.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cur_src.push(seg);
        let is_last = idx + 1 == segments.len();
        let meta = match fs::symlink_metadata(&cur_src) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(CandidateDecision::Skip(SkippedInclude {
                    path: rel_path.to_owned(),
                    reason: IncludeSkipReason::UnsupportedFileType,
                    detail: "source file disappeared before copy".to_owned(),
                }));
            }
            Err(source) => {
                return Err(GitError::Io {
                    context: format!("inspecting include source '{}'", cur_src.display()),
                    source,
                });
            }
        };

        if meta.file_type().is_symlink() {
            let escapes = match fs::canonicalize(&cur_src) {
                Ok(resolved) => !canonicalize_or_normalize(&resolved).starts_with(canon_source),
                Err(_) => true, // Broken symlink or unreadable outside target -> treat as escape.
            };
            let reason = if escapes {
                IncludeSkipReason::SymlinkEscape
            } else {
                IncludeSkipReason::Symlink
            };
            return Ok(CandidateDecision::Skip(SkippedInclude {
                path: rel_path.to_owned(),
                reason,
                detail: format!("symlink refused at '{}'", cur_src.display()),
            }));
        }

        if is_last {
            if !meta.file_type().is_file() {
                return Ok(CandidateDecision::Skip(SkippedInclude {
                    path: rel_path.to_owned(),
                    reason: IncludeSkipReason::UnsupportedFileType,
                    detail: "source entry is not a regular file".to_owned(),
                }));
            }
        } else if !meta.file_type().is_dir() {
            return Ok(CandidateDecision::Skip(SkippedInclude {
                path: rel_path.to_owned(),
                reason: IncludeSkipReason::UnsupportedFileType,
                detail: "source parent component is not a directory".to_owned(),
            }));
        }
    }

    // Defense-in-depth canonical prefix verification.
    let canon_src_file = fs::canonicalize(&cur_src).map_err(|source| GitError::Io {
        context: format!("canonicalizing include source '{}'", cur_src.display()),
        source,
    })?;
    if !canonicalize_or_normalize(&canon_src_file).starts_with(canon_source) {
        return Ok(CandidateDecision::Skip(SkippedInclude {
            path: rel_path.to_owned(),
            reason: IncludeSkipReason::SymlinkEscape,
            detail: "canonical source path escapes repository root".to_owned(),
        }));
    }

    // Inspect any existing components under `canon_dest`.
    let mut cur_dst = canon_dest.to_path_buf();
    for seg in &segments {
        cur_dst.push(seg);
        match fs::symlink_metadata(&cur_dst) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Ok(CandidateDecision::Skip(SkippedInclude {
                        path: rel_path.to_owned(),
                        reason: IncludeSkipReason::SymlinkEscape,
                        detail: format!("destination path '{}' is a symlink", cur_dst.display()),
                    }));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(source) => {
                return Err(GitError::Io {
                    context: format!("inspecting include destination '{}'", cur_dst.display()),
                    source,
                });
            }
        }
    }

    Ok(CandidateDecision::Copy(segments))
}

fn validate_relative_segments(rel_path: &str) -> Result<Vec<String>, (IncludeSkipReason, String)> {
    if rel_path.is_empty() {
        return Err((
            IncludeSkipReason::PathTraversal,
            "path must not be empty".to_owned(),
        ));
    }
    if rel_path.chars().any(|c| c == '\0' || c.is_control()) {
        return Err((
            IncludeSkipReason::PathTraversal,
            "path contains NUL or control characters".to_owned(),
        ));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') {
        return Err((
            IncludeSkipReason::PathTraversal,
            "absolute path is not allowed".to_owned(),
        ));
    }

    let raw_path = Path::new(rel_path);
    if raw_path.is_absolute() {
        return Err((
            IncludeSkipReason::PathTraversal,
            "absolute path is not allowed".to_owned(),
        ));
    }
    for comp in raw_path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                return Err((
                    IncludeSkipReason::PathTraversal,
                    "path contains root, prefix, or parent traversal component".to_owned(),
                ));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    let mut segments = Vec::new();
    for seg in rel_path.split(['/', '\\']) {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err((
                IncludeSkipReason::PathTraversal,
                format!("invalid path segment '{seg}'"),
            ));
        }
        if seg.len() >= 2 && seg.as_bytes()[1] == b':' {
            return Err((
                IncludeSkipReason::PathTraversal,
                format!("drive-qualified segment '{seg}' is not allowed"),
            ));
        }
        if seg.eq_ignore_ascii_case(".git") {
            return Err((
                IncludeSkipReason::GitInternalPath,
                "access to '.git' directory is forbidden".to_owned(),
            ));
        }
        segments.push(seg.to_owned());
    }

    if segments.is_empty() {
        return Err((
            IncludeSkipReason::PathTraversal,
            "path contains no normal segments".to_owned(),
        ));
    }

    Ok(segments)
}

fn resolve_symlink_target_for_error(link_path: &Path) -> PathBuf {
    fs::canonicalize(link_path)
        .or_else(|_| fs::read_link(link_path))
        .unwrap_or_else(|_| link_path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_segments_reject_git_and_traversal() {
        assert!(validate_relative_segments(".env").is_ok());
        assert!(validate_relative_segments("config/local.env").is_ok());

        assert_eq!(
            validate_relative_segments(".git/config").err().map(|e| e.0),
            Some(IncludeSkipReason::GitInternalPath)
        );
        assert_eq!(
            validate_relative_segments("sub/.GIT/hooks")
                .err()
                .map(|e| e.0),
            Some(IncludeSkipReason::GitInternalPath)
        );
        assert_eq!(
            validate_relative_segments("../outside.env")
                .err()
                .map(|e| e.0),
            Some(IncludeSkipReason::PathTraversal)
        );
        assert_eq!(
            validate_relative_segments("/etc/passwd").err().map(|e| e.0),
            Some(IncludeSkipReason::PathTraversal)
        );
        assert_eq!(
            validate_relative_segments("a/../b").err().map(|e| e.0),
            Some(IncludeSkipReason::PathTraversal)
        );
        assert_eq!(
            validate_relative_segments("C:secret").err().map(|e| e.0),
            Some(IncludeSkipReason::PathTraversal)
        );
    }
}
