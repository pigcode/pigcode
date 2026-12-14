//! Host-private per-KB bookmarks persistence (`<profileDir>/kb/<kb-id>/bookmarks.json`),
//! synchronized across Desktop and Mobile without polluting the user's local KB directory.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use pigcode_protocol::kb::KbBookmarkItem;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::path::{KbPathError, is_reserved_internal_rel_path, normalize_kb_rel_path};

#[derive(Debug, Default, Serialize, Deserialize)]
struct BookmarksFile {
    schema_version: u32,
    items: Vec<KbBookmarkItem>,
}

/// Errors returned while reading or writing host-private KB bookmarks.
#[derive(Debug, thiserror::Error)]
pub enum KbBookmarksError {
    #[error(transparent)]
    Path(#[from] KbPathError),

    #[error("invalid bookmark item: {0}")]
    InvalidItem(String),

    #[error("bookmark I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("bookmark JSON serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Loads persisted bookmarks from `<kb_data_dir>/bookmarks.json` (empty list if absent).
pub fn load_bookmarks(kb_data_dir: &Path) -> Result<Vec<KbBookmarkItem>, KbBookmarksError> {
    let path = kb_data_dir.join("bookmarks.json");
    match fs::read(&path) {
        Ok(bytes) => {
            let parsed: BookmarksFile = serde_json::from_slice(&bytes)?;
            Ok(parsed.items)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(KbBookmarksError::Io(err)),
    }
}

/// A single-note toggle is a delta, not an authoritative snapshot. The
/// manager holds the same per-library lock for reads, merges and renames.
pub(super) fn update_note_bookmark(
    dir: &Path,
    path: &str,
    incoming: &[KbBookmarkItem],
) -> Result<Vec<KbBookmarkItem>, KbBookmarksError> {
    let clean = normalize_kb_rel_path(path)?;
    if clean != path || is_reserved_internal_rel_path(&clean) {
        return Err(KbBookmarksError::InvalidItem("无效的笔记路径".into()));
    }
    let matches = |item: &KbBookmarkItem| item.kind == "note" && item.target == clean;
    let mut current = load_bookmarks(dir)?;
    match (
        current.iter().position(matches),
        incoming.iter().find(|x| matches(x)),
    ) {
        (Some(index), None) => {
            current.remove(index);
        }
        (None, Some(item)) => current.push(item.clone()),
        _ => return Ok(current),
    }
    save_bookmarks(dir, &current)
}

/// Apply successful note moves in order so chained batch renames and their
/// inverses keep user labels, groups and unrelated entries intact.
pub(super) fn move_bookmarks<'a>(
    data_dir: &Path,
    moves: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), KbBookmarksError> {
    let mut moves = moves.into_iter().peekable();
    if moves.peek().is_none() {
        return Ok(());
    }
    let mut items = load_bookmarks(data_dir)?;
    let mut changed = false;
    for (from, to) in moves {
        for item in &mut items {
            if matches!(item.kind.as_str(), "note" | "file") && item.target == from {
                to.clone_into(&mut item.target);
                changed = true;
            }
        }
    }
    if changed {
        save_bookmarks(data_dir, &items)?;
    }
    Ok(())
}

/// Atomically persists a validated, deduplicated list of bookmarks to
/// `<kb_data_dir>/bookmarks.json`.
pub fn save_bookmarks(
    kb_data_dir: &Path,
    items: &[KbBookmarkItem],
) -> Result<Vec<KbBookmarkItem>, KbBookmarksError> {
    let mut seen = HashSet::new();
    let mut normalized = Vec::with_capacity(items.len());
    for item in items {
        let kind = item.kind.trim().to_ascii_lowercase();
        if kind.is_empty() {
            return Err(KbBookmarksError::InvalidItem(
                "bookmark kind must not be empty".to_owned(),
            ));
        }

        let target = if matches!(kind.as_str(), "note" | "folder" | "asset" | "file") {
            let norm = normalize_kb_rel_path(&item.target)?;
            if is_reserved_internal_rel_path(&norm) {
                return Err(KbBookmarksError::InvalidItem(format!(
                    "cannot bookmark reserved metadata path `{norm}`"
                )));
            }
            norm
        } else {
            let trimmed = item.target.trim();
            if trimmed.is_empty() || trimmed.bytes().any(|b| b == 0 || b < 0x20) {
                return Err(KbBookmarksError::InvalidItem(
                    "bookmark target must not be empty or contain control characters".to_owned(),
                ));
            }
            trimmed.to_owned()
        };

        if seen.insert((kind.clone(), target.clone())) {
            let title = item
                .title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let group = item
                .group
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            normalized.push(KbBookmarkItem {
                target,
                kind,
                title,
                group,
            });
        }
    }

    fs::create_dir_all(kb_data_dir)?;
    let payload = BookmarksFile {
        schema_version: 1,
        items: normalized.clone(),
    };
    let json_bytes = serde_json::to_vec_pretty(&payload)?;
    let target_file = kb_data_dir.join("bookmarks.json");
    let tmp = kb_data_dir.join(format!(".bookmarks-{}.tmp", Uuid::new_v4().simple()));
    fs::write(&tmp, json_bytes)?;
    if let Err(err) = fs::rename(&tmp, &target_file) {
        let _removed = fs::remove_file(&tmp);
        return Err(KbBookmarksError::Io(err));
    }
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn chained_moves_preserve_bookmark_order_and_leave_non_note_targets_alone() {
        let dir = TempDir::new().unwrap();
        let note = KbBookmarkItem {
            target: "a.md".into(),
            kind: "note".into(),
            title: Some("自定义名称".into()),
            group: Some("项目".into()),
        };
        let view = KbBookmarkItem {
            kind: "view".into(),
            ..note.clone()
        };
        let duplicate = KbBookmarkItem {
            target: "c.md".into(),
            ..note.clone()
        };
        save_bookmarks(dir.path(), &[note.clone(), view.clone(), duplicate.clone()]).unwrap();
        move_bookmarks(dir.path(), [("a.md", "b.md"), ("b.md", "c.md")]).unwrap();
        assert_eq!(
            load_bookmarks(dir.path()).unwrap(),
            [duplicate, view.clone()]
        );
        move_bookmarks(dir.path(), [("c.md", "b.md"), ("b.md", "a.md")]).unwrap();
        assert_eq!(load_bookmarks(dir.path()).unwrap(), [note, view]);
    }

    #[test]
    fn bookmarks_roundtrip_dedupes_and_rejects_traversal() {
        let data_dir = TempDir::new().expect("tempdir");
        assert!(
            load_bookmarks(data_dir.path())
                .expect("load empty")
                .is_empty()
        );

        let saved = save_bookmarks(
            data_dir.path(),
            &[
                KbBookmarkItem {
                    target: "adr/0003.md".to_owned(),
                    kind: "note".to_owned(),
                    title: Some("ADR 0003".to_owned()),
                    group: Some("Architecture".to_owned()),
                },
                KbBookmarkItem {
                    target: "adr/0003.md".to_owned(),
                    kind: "note".to_owned(),
                    title: Some("Duplicate".to_owned()),
                    group: None,
                },
                KbBookmarkItem {
                    target: "all-adrs".to_owned(),
                    kind: "view".to_owned(),
                    title: Some("All ADRs".to_owned()),
                    group: None,
                },
            ],
        )
        .expect("save bookmarks");
        assert_eq!(saved.len(), 2);
        assert_eq!(load_bookmarks(data_dir.path()).expect("reload"), saved);

        let err = save_bookmarks(
            data_dir.path(),
            &[KbBookmarkItem {
                target: "../escape.md".to_owned(),
                kind: "note".to_owned(),
                title: None,
                group: None,
            }],
        );
        assert!(matches!(err, Err(KbBookmarksError::Path(_))));
    }
}
