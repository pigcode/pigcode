//! Strict host-side relative path normalization and symlink-safe KB root confinement.
//!
//! Used as defense-in-depth on every `relPath` input received from Desktop/Mobile RPC or MCP tools
//! so path traversal (`../`), absolute paths, NUL bytes, Windows drive prefixes, and symlinks
//! pointing outside `<kb-root>` are unconditionally rejected.

use std::fs;
use std::path::{Component, Path, PathBuf};

use thiserror::Error;

/// Errors returned when validating or resolving a Knowledge Base relative path.
#[derive(Debug, Error)]
pub enum KbPathError {
    #[error("invalid relative path `{path}`: {reason}")]
    InvalidPath { path: String, reason: &'static str },

    #[error("path `{path}` escapes knowledge base root")]
    EscapesRoot { path: String },

    #[error("knowledge base root is not accessible: {0}")]
    InvalidRoot(#[source] std::io::Error),

    #[error("filesystem error inspecting path `{path}`: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
}

/// Validates and normalizes a POSIX-style Knowledge Base relative path.
///
/// Rejects:
/// - empty or whitespace-only paths,
/// - NUL bytes or ASCII control characters,
/// - leading or trailing `/`, empty segments (`//`),
/// - backslashes (`\`) or Windows drive prefixes,
/// - `.` and `..` traversal components.
pub fn normalize_kb_rel_path(raw: &str) -> Result<String, KbPathError> {
    if raw.is_empty() || raw.trim().is_empty() {
        return Err(KbPathError::InvalidPath {
            path: raw.to_owned(),
            reason: "path must not be empty",
        });
    }
    if raw.bytes().any(|b| b == 0 || b < 0x20 || b == 0x7f) {
        return Err(KbPathError::InvalidPath {
            path: raw.to_owned(),
            reason: "path contains NUL or control characters",
        });
    }
    if raw.starts_with('/') || raw.ends_with('/') {
        return Err(KbPathError::InvalidPath {
            path: raw.to_owned(),
            reason: "path must be relative without leading or trailing slash",
        });
    }
    if raw.contains('\\') {
        return Err(KbPathError::InvalidPath {
            path: raw.to_owned(),
            reason: "path must use POSIX '/' separators without backslashes",
        });
    }

    let mut segments = Vec::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            return Err(KbPathError::InvalidPath {
                path: raw.to_owned(),
                reason: "path contains empty segment",
            });
        }
        if segment == "." || segment == ".." {
            return Err(KbPathError::EscapesRoot {
                path: raw.to_owned(),
            });
        }
        // Reject Windows drive-letter prefix like `C:` in first segment.
        if segments.is_empty()
            && segment.len() >= 2
            && segment.as_bytes()[0].is_ascii_alphabetic()
            && segment.as_bytes()[1] == b':'
        {
            return Err(KbPathError::InvalidPath {
                path: raw.to_owned(),
                reason: "path must not contain a drive prefix",
            });
        }
        segments.push(segment);
    }

    let rel = Path::new(raw);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(KbPathError::EscapesRoot {
                    path: raw.to_owned(),
                });
            }
            Component::CurDir => {
                return Err(KbPathError::InvalidPath {
                    path: raw.to_owned(),
                    reason: "path must not contain '.' components",
                });
            }
        }
    }

    Ok(segments.join("/"))
}

fn resolved_targets_reserved_internal_dir(canonical_root: &Path, resolved: &Path) -> bool {
    let Ok(rel) = resolved.strip_prefix(canonical_root) else {
        return true;
    };
    rel.components().any(|comp| match comp {
        Component::Normal(seg) => {
            let s = seg.to_string_lossy();
            s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case(".pigcode-kb")
        }
        _ => false,
    })
}

/// Resolves `rel_path` inside `kb_root`, rejecting any traversal or symlink (at any ancestor or
/// at the target leaf itself, including dangling symlinks) that points outside `kb_root` or into
/// reserved internal directories (`.git`, `.pigcode-kb`).
///
/// The target file itself need not exist yet (suitable for creates and uploads).
pub fn resolve_confined_path(
    kb_root: &Path,
    rel_path: &str,
) -> Result<(String, PathBuf), KbPathError> {
    let normalized = normalize_kb_rel_path(rel_path)?;
    let canonical_root = fs::canonicalize(kb_root).map_err(KbPathError::InvalidRoot)?;
    if !canonical_root.is_dir() {
        return Err(KbPathError::InvalidRoot(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            "knowledge base root is not a directory",
        )));
    }

    let mut current = canonical_root.clone();
    for segment in normalized.split('/') {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    // Reject dangling symlinks, symlinks escaping canonical_root, and internal
                    // symlinks targeting reserved `.git` / `.pigcode-kb` directories.
                    let resolved =
                        fs::canonicalize(&current).map_err(|_| KbPathError::EscapesRoot {
                            path: normalized.clone(),
                        })?;
                    if !resolved.starts_with(&canonical_root)
                        || resolved_targets_reserved_internal_dir(&canonical_root, &resolved)
                    {
                        return Err(KbPathError::EscapesRoot {
                            path: normalized.clone(),
                        });
                    }
                    current = resolved;
                } else {
                    let resolved =
                        fs::canonicalize(&current).map_err(|source| KbPathError::Io {
                            path: normalized.clone(),
                            source,
                        })?;
                    if !resolved.starts_with(&canonical_root)
                        || resolved_targets_reserved_internal_dir(&canonical_root, &resolved)
                    {
                        return Err(KbPathError::EscapesRoot {
                            path: normalized.clone(),
                        });
                    }
                    current = resolved;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Non-existent suffix is safe because `normalized` has no `.`/`..` and all
                // existing ancestors were already verified within `canonical_root`.
                continue;
            }
            Err(source) => {
                return Err(KbPathError::Io {
                    path: normalized.clone(),
                    source,
                });
            }
        }
    }

    if !current.starts_with(&canonical_root)
        || resolved_targets_reserved_internal_dir(&canonical_root, &current)
    {
        return Err(KbPathError::EscapesRoot { path: normalized });
    }

    Ok((normalized, current))
}

/// Resolves an existing path strictly inside `kb_root`, rejecting missing files, traversal, or
/// symlinks escaping `kb_root` or targeting reserved internal directories (`.git`, `.pigcode-kb`).
pub fn resolve_confined_existing_path(
    kb_root: &Path,
    rel_path: &str,
) -> Result<(String, PathBuf), KbPathError> {
    let (normalized, resolved) = resolve_confined_path(kb_root, rel_path)?;
    let canonical_root = fs::canonicalize(kb_root).map_err(KbPathError::InvalidRoot)?;
    let canonical_target = fs::canonicalize(&resolved).map_err(|source| KbPathError::Io {
        path: normalized.clone(),
        source,
    })?;
    if !canonical_target.starts_with(&canonical_root)
        || resolved_targets_reserved_internal_dir(&canonical_root, &canonical_target)
    {
        return Err(KbPathError::EscapesRoot { path: normalized });
    }
    Ok((normalized, canonical_target))
}

/// Returns `true` if `normalized_rel_path` targets reserved internal metadata (`.pigcode-kb` or `.git`)
/// on any path segment (case-insensitively).
#[must_use]
pub fn is_reserved_internal_rel_path(normalized_rel_path: &str) -> bool {
    normalized_rel_path
        .split('/')
        .any(|seg| seg.eq_ignore_ascii_case(".pigcode-kb") || seg.eq_ignore_ascii_case(".git"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn normalize_rejects_traversal_and_accepts_cjk() {
        assert_eq!(
            normalize_kb_rel_path("工程/架构决策.md").expect("valid cjk"),
            "工程/架构决策.md"
        );
        assert!(normalize_kb_rel_path("").is_err());
        assert!(normalize_kb_rel_path("../secret.md").is_err());
        assert!(normalize_kb_rel_path("notes/../../etc/passwd").is_err());
        assert!(normalize_kb_rel_path("/abs/path.md").is_err());
        assert!(normalize_kb_rel_path("notes/./a.md").is_err());
        assert!(normalize_kb_rel_path("notes//a.md").is_err());
        assert!(normalize_kb_rel_path("notes\\a.md").is_err());
        assert!(normalize_kb_rel_path("notes/a\0.md").is_err());
        assert!(normalize_kb_rel_path("C:/windows/system.ini").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_confined_rejects_symlink_escaping_root() {
        use std::os::unix::fs::symlink;

        let kb_dir = TempDir::new().expect("kb dir");
        let outside_dir = TempDir::new().expect("outside dir");
        let secret = outside_dir.path().join("secret.md");
        fs::write(&secret, "top secret").expect("write secret");

        let link_file = kb_dir.path().join("escape.md");
        symlink(&secret, &link_file).expect("symlink file");

        let link_dir = kb_dir.path().join("escape_dir");
        symlink(outside_dir.path(), &link_dir).expect("symlink dir");

        let dangling = kb_dir.path().join("dangling.md");
        symlink(outside_dir.path().join("nonexistent.md"), &dangling).expect("dangling symlink");

        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "escape.md"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "escape_dir/new.md"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "dangling.md"),
            Err(KbPathError::EscapesRoot { .. })
        ));

        // Symlink staying INSIDE kb_root is permitted.
        let inner = kb_dir.path().join("real.md");
        fs::write(&inner, "ok").expect("write real");
        let inner_link = kb_dir.path().join("alias.md");
        symlink(&inner, &inner_link).expect("inner symlink");
        assert!(resolve_confined_existing_path(kb_dir.path(), "alias.md").is_ok());

        // P0: Internal symlinks pointing to `.git` or `.pigcode-kb` MUST be strictly rejected!
        fs::create_dir_all(kb_dir.path().join(".git/hooks")).expect("mkdir .git/hooks");
        fs::write(kb_dir.path().join(".git/config"), "[core]\n").expect("write .git/config");
        fs::create_dir_all(kb_dir.path().join(".pigcode-kb")).expect("mkdir .pigcode-kb");
        fs::write(kb_dir.path().join(".pigcode-kb/manifest.json"), "{}\n").expect("write manifest");

        symlink(
            kb_dir.path().join(".git"),
            kb_dir.path().join("git-dir-link"),
        )
        .expect("symlink .git");
        symlink(
            kb_dir.path().join(".pigcode-kb"),
            kb_dir.path().join("meta-dir-link"),
        )
        .expect("symlink .pigcode-kb");
        symlink(
            kb_dir.path().join(".git/config"),
            kb_dir.path().join("sneaky.md"),
        )
        .expect("symlink .git/config");

        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "git-dir-link/config"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "git-dir-link/hooks/post-checkout"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "meta-dir-link/manifest.json"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "meta-dir-link/types/evil.json"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_path(kb_dir.path(), "sneaky.md"),
            Err(KbPathError::EscapesRoot { .. })
        ));
        assert!(matches!(
            resolve_confined_existing_path(kb_dir.path(), "sneaky.md"),
            Err(KbPathError::EscapesRoot { .. })
        ));
    }
}
