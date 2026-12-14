//! Pure-Rust Crockford Base32 ULID generator and canonical POSIX path security helpers.

use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rand::RngCore;

use crate::error::EngineError;

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

static ULID_STATE: Mutex<(u64, u128)> = Mutex::new((0, 0));

/// Generates a 26-character monotonic Crockford Base32 ULID (48-bit ms timestamp + 80-bit random).
pub fn generate_ulid() -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
        & ((1u64 << 48) - 1);

    let (ts, rand80) = {
        let mut guard = ULID_STATE.lock().unwrap_or_else(|e| e.into_inner());
        let (last_ts, last_rand) = *guard;
        let (next_ts, next_rand) = if now_ms > last_ts {
            let mut buf = [0u8; 10];
            rand::thread_rng().fill_bytes(&mut buf);
            let mut r = 0u128;
            for b in buf {
                r = (r << 8) | u128::from(b);
            }
            (now_ms, r)
        } else {
            let max80 = (1u128 << 80) - 1;
            if last_rand < max80 {
                (last_ts, last_rand + 1)
            } else {
                // Overflowed 80-bit random within same millisecond: advance timestamp by 1ms.
                (last_ts.saturating_add(1), 0)
            }
        };
        *guard = (next_ts, next_rand);
        (next_ts, next_rand)
    };

    encode_ulid(ts, rand80)
}

fn encode_ulid(ts_ms: u64, rand80: u128) -> String {
    let mut out = [0u8; 26];
    // 10 chars for 48-bit timestamp (MSB first)
    let mut t = ts_ms;
    for i in (0..10).rev() {
        out[i] = CROCKFORD[(t & 0x1F) as usize];
        t >>= 5;
    }
    // 16 chars for 80-bit random (MSB first)
    let mut r = rand80;
    for i in (10..26).rev() {
        out[i] = CROCKFORD[(r & 0x1F) as usize];
        r >>= 5;
    }
    String::from_utf8(out.to_vec()).expect("Crockford Base32 is valid ASCII")
}

/// Generates a canonical knowledge base ID (`kb_<26-char ULID>`).
pub fn new_kb_id() -> String {
    format!("kb_{}", generate_ulid())
}

/// Generates a canonical note ID (`nt_<26-char ULID>`).
pub fn new_note_id() -> String {
    format!("nt_{}", generate_ulid())
}

/// Generates a canonical snapshot ID (`snap_<26-char ULID>`).
pub fn new_snapshot_id() -> String {
    format!("snap_{}", generate_ulid())
}

/// Generates a canonical trash item ID (`tr_<26-char ULID>`).
pub fn new_trash_id() -> String {
    format!("tr_{}", generate_ulid())
}

/// Generates a canonical batch snapshot group ID (`bg_<26-char ULID>`).
pub fn new_batch_group_id() -> String {
    format!("bg_{}", generate_ulid())
}

/// Returns `true` if `s` is a valid 26-character Crockford Base32 ULID string.
pub fn is_valid_ulid(s: &str) -> bool {
    if s.len() != 26 {
        return false;
    }
    let bytes = s.as_bytes();
    // Highest bit of first char must be <= '7' (48-bit timestamp fits in 0..=7).
    if bytes[0] > b'7' || !CROCKFORD.contains(&bytes[0]) {
        return false;
    }
    bytes.iter().all(|b| CROCKFORD.contains(b))
}

/// Returns `true` if `s` has `prefix` followed by a valid 26-character ULID.
pub fn is_valid_prefixed_id(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(is_valid_ulid)
}

/// Validates a schema/view/template slug (`[A-Za-z0-9_-]{1,128}`).
pub fn validate_slug(slug: &str) -> Result<&str, EngineError> {
    if slug.is_empty() || slug.len() > 128 {
        return Err(EngineError::InvalidSlug {
            slug: slug.to_string(),
            reason: "slug length must be 1..=128".to_string(),
        });
    }
    if slug.starts_with('.') || slug.starts_with('-') {
        return Err(EngineError::InvalidSlug {
            slug: slug.to_string(),
            reason: "slug must start with an alphanumeric character or '_'".to_string(),
        });
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(EngineError::InvalidSlug {
            slug: slug.to_string(),
            reason: "slug may only contain ASCII alphanumeric, '-', or '_'".to_string(),
        });
    }
    Ok(slug)
}

/// Normalizes and validates a POSIX-style relative file path within a knowledge base.
///
/// Strictly rejects:
/// - Empty paths or NUL / ASCII control bytes,
/// - Leading `/` or `\` or Windows drive prefixes (`C:`),
/// - Backslashes (`\`),
/// - Trailing `/`,
/// - Empty segments (`a//b`), `.`, or `..` traversal segments.
pub fn normalize_rel_path(input: &str) -> Result<String, EngineError> {
    if input.is_empty() {
        return Err(EngineError::InvalidPath {
            path: input.to_string(),
            reason: "path must not be empty".to_string(),
        });
    }
    if input.bytes().any(|b| b == 0 || b < 0x20) {
        return Err(EngineError::InvalidPath {
            path: input.to_string(),
            reason: "path contains NUL or control byte".to_string(),
        });
    }
    if input.starts_with('/') || input.starts_with('\\') || input.contains('\\') {
        return Err(EngineError::PathTraversal {
            path: input.to_string(),
        });
    }
    if input.ends_with('/') {
        return Err(EngineError::InvalidPath {
            path: input.to_string(),
            reason: "file path must not end with '/'".to_string(),
        });
    }
    // Reject Windows drive prefix like `C:foo`.
    let bytes = input.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err(EngineError::PathTraversal {
            path: input.to_string(),
        });
    }

    let mut segments = Vec::new();
    for seg in input.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(EngineError::PathTraversal {
                path: input.to_string(),
            });
        }
        segments.push(seg);
    }

    Ok(segments.join("/"))
}

/// Returns `true` if any path segment targets a reserved internal metadata directory
/// or an external vault's private format. Custom ignore globs cannot opt in.
pub fn is_reserved_internal_path(clean_rel_path: &str) -> bool {
    clean_rel_path.split('/').any(|seg| {
        seg.eq_ignore_ascii_case(".git")
            || seg.eq_ignore_ascii_case(".pigcode-kb")
            || seg.eq_ignore_ascii_case(".obsidian")
            || seg
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("base"))
    })
}

/// Normalizes a user-facing note, asset, bookmark, rename, or trash-restore path, strictly
/// rejecting traversal (`..`, leading `/`, symlinks) AND reserved internal directories
/// (`.git/**`, `.pigcode-kb/**`).
pub fn normalize_user_rel_path(input: &str) -> Result<String, EngineError> {
    let clean = normalize_rel_path(input)?;
    if is_reserved_internal_path(&clean) {
        return Err(EngineError::PathTraversal { path: clean });
    }
    Ok(clean)
}

/// A writable note path must be a real Markdown filename, including
/// creation by a template and restoring from trash.
pub(crate) fn normalize_note_path(input: &str) -> Result<String, EngineError> {
    let path = normalize_user_rel_path(input)?;
    let file = path.rsplit('/').next().unwrap_or_default();
    if file.len() <= 3 || !file.to_ascii_lowercase().ends_with(".md") {
        return Err(EngineError::InvalidPath {
            path,
            reason: "笔记文件名须以 .md 结尾".into(),
        });
    }
    Ok(path)
}

/// Normalizes an optional folder prefix (empty string represents KB root; trims trailing `/`).
pub fn normalize_folder_prefix(input: &str) -> Result<String, EngineError> {
    let trimmed = input.trim_end_matches('/');
    if trimmed.is_empty() {
        if input.starts_with('/') || input.starts_with('\\') {
            return Err(EngineError::PathTraversal {
                path: input.to_string(),
            });
        }
        return Ok(String::new());
    }
    normalize_rel_path(trimmed)
}

/// Extracts the parent POSIX folder path for a normalized relative path (`""` for root-level files).
pub fn folder_of_rel_path(rel_path: &str) -> String {
    match rel_path.rfind('/') {
        Some(idx) => rel_path[..idx].to_string(),
        None => String::new(),
    }
}

fn path_targets_reserved_internal_dir(canon_root: &Path, resolved: &Path) -> bool {
    let Ok(rel) = resolved.strip_prefix(canon_root) else {
        return true;
    };
    rel.components().any(|comp| match comp {
        Component::Normal(seg) => {
            let s = seg.to_string_lossy();
            is_reserved_internal_path(&s)
        }
        _ => false,
    })
}

/// Resolves `rel_path` safely inside `kb_root`, rejecting any `..` traversal or symlink that
/// points outside the canonical `kb_root` directory or into reserved internal directories
/// (`.git`, `.pigcode-kb`) (works for both existing and new files).
pub fn resolve_path_within_root(kb_root: &Path, rel_path: &str) -> Result<PathBuf, EngineError> {
    let clean = normalize_rel_path(rel_path)?;
    let canon_root = std::fs::canonicalize(kb_root)?;

    let mut cursor = canon_root.clone();
    for seg in clean.split('/') {
        cursor.push(seg);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let target =
                        std::fs::canonicalize(&cursor).map_err(|_| EngineError::PathTraversal {
                            path: clean.clone(),
                        })?;
                    if !target.starts_with(&canon_root)
                        || path_targets_reserved_internal_dir(&canon_root, &target)
                    {
                        return Err(EngineError::PathTraversal { path: clean });
                    }
                    cursor = target;
                } else {
                    let resolved = std::fs::canonicalize(&cursor)?;
                    if !resolved.starts_with(&canon_root)
                        || path_targets_reserved_internal_dir(&canon_root, &resolved)
                    {
                        return Err(EngineError::PathTraversal { path: clean });
                    }
                    cursor = resolved;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Remaining path components do not exist yet; safe because `cursor` is already
                // verified inside `canon_root` and all subsequent segments are validated plain names.
            }
            Err(err) => return Err(EngineError::Io(err)),
        }
    }

    if !cursor.starts_with(&canon_root) || path_targets_reserved_internal_dir(&canon_root, &cursor)
    {
        return Err(EngineError::PathTraversal { path: clean });
    }

    Ok(cursor)
}

/// Verifies that an existing filesystem path `abs_path` resolves strictly within `canon_root`
/// and returns its canonical POSIX relative path.
pub fn verified_rel_path_from_abs(
    canon_root: &Path,
    abs_path: &Path,
) -> Result<String, EngineError> {
    let canon_target = std::fs::canonicalize(abs_path)?;
    if !canon_target.starts_with(canon_root) {
        return Err(EngineError::PathTraversal {
            path: abs_path.display().to_string(),
        });
    }
    let rel = canon_target
        .strip_prefix(canon_root)
        .map_err(|_| EngineError::PathTraversal {
            path: abs_path.display().to_string(),
        })?;
    let mut parts = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(os) => {
                let s = os.to_str().ok_or_else(|| EngineError::InvalidPath {
                    path: abs_path.display().to_string(),
                    reason: "non-UTF-8 path component".to_string(),
                })?;
                parts.push(s);
            }
            _ => {
                return Err(EngineError::PathTraversal {
                    path: abs_path.display().to_string(),
                });
            }
        }
    }
    normalize_rel_path(&parts.join("/"))
}
