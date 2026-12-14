//! Rename / move auto-refactor engine: shortest unique wikilink target computation,
//! name-collision disambiguation, atomic rewriting across referencing notes, and
//! batch-grouped pre-write snapshots for single-step rollback.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::EngineError;
use crate::index::{KbIndex, NoteSummary, stem_of_rel_path, strip_md_ext};
use crate::meta::{atomic_write_checked, atomic_write_like};
use crate::snapshots::{SnapshotReason, SnapshotStore};
use crate::ulid::{
    folder_of_rel_path, new_batch_group_id, normalize_user_rel_path, resolve_path_within_root,
};
use crate::yaml_fm::YamlFrontmatter;

/// Summary of a referencing note modified during a rename auto-refactor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefactoredFile {
    pub note_key: String,
    pub rel_path: String,
    pub new_revision: i64,
    pub updated_links: usize,
}

/// Complete result of renaming or moving a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenameResult {
    pub note_key: String,
    pub old_rel_path: String,
    pub new_rel_path: String,
    pub new_revision: i64,
    pub batch_group_id: String,
    pub updated_files: Vec<RefactoredFile>,
    pub updated_link_count: usize,
}

#[derive(Debug, Clone)]
struct LinkEdit {
    byte_start: usize,
    byte_end: usize,
    replacement: String,
}

/// Renames/moves `old_rel_path` -> `new_rel_path`, automatically rewriting `[[...]]`, `![[...]]`,
/// relative Markdown links, and `path:<old>` relation fallbacks across referencing notes (plus
/// disambiguating any newly colliding sibling stems), while preserving `nt_<ulid>` relations.
///
/// Captures a shared `batch_group_id` snapshot of the moved note and every affected referencing
/// note BEFORE writing to disk so the entire refactor can roll back atomically.
pub fn rename_note_with_refactor(
    kb_root: &Path,
    index: &mut KbIndex,
    snapshots: &SnapshotStore,
    old_rel_path: &str,
    new_rel_path: &str,
    auto_update_links: bool,
    actor: &str,
) -> Result<RenameResult, EngineError> {
    let old_rel = normalize_user_rel_path(old_rel_path)?;
    let new_rel = normalize_user_rel_path(new_rel_path)?;
    if old_rel == new_rel {
        let summary = index
            .get_note_summary_by_path(&old_rel)?
            .ok_or_else(|| EngineError::NoteNotFound(old_rel.clone()))?;
        return Ok(RenameResult {
            note_key: summary.note_key,
            old_rel_path: old_rel,
            new_rel_path: new_rel,
            new_revision: summary.revision,
            batch_group_id: new_batch_group_id(),
            updated_files: Vec::new(),
            updated_link_count: 0,
        });
    }

    let old_abs = resolve_path_within_root(kb_root, &old_rel)?;
    if !old_abs.is_file() {
        return Err(EngineError::NoteNotFound(old_rel));
    }
    let new_abs = resolve_path_within_root(kb_root, &new_rel)?;
    if new_abs.exists() {
        return Err(EngineError::AlreadyExists(new_rel));
    }

    let moved_content_before = fs::read_to_string(&old_abs)?;
    let moved_summary =
        index.current_summary(kb_root, &old_rel, &old_abs, &moved_content_before)?;
    let moved_key = moved_summary.note_key.clone();

    // Build post-move note path table to compute shortest unique wikilink targets & detect stem collisions.
    let all_notes = index.list_notes(None)?;
    let mut post_move_paths: Vec<String> = all_notes
        .iter()
        .map(|n| {
            if n.rel_path == old_rel {
                new_rel.clone()
            } else {
                n.rel_path.clone()
            }
        })
        .collect();
    post_move_paths.sort();

    let new_moved_wikilink = shortest_unique_target(&new_rel, &post_move_paths);
    let new_stem_lower = stem_of_rel_path(&new_rel).to_lowercase();

    // Find sibling notes that now collide with `new_stem_lower` so bare `[[stem]]` links pointing
    // to those siblings get disambiguated automatically!
    let colliding_siblings: Vec<(String, String, String)> = all_notes
        .iter()
        .filter(|n| {
            n.rel_path != old_rel && stem_of_rel_path(&n.rel_path).to_lowercase() == new_stem_lower
        })
        .map(|n| {
            let disambig = shortest_unique_target(&n.rel_path, &post_move_paths);
            (n.note_key.clone(), n.rel_path.clone(), disambig)
        })
        .collect();

    // Plan per-file text rewrites keyed by source `rel_path`.
    let mut planned_rewrites: HashMap<String, Vec<LinkEdit>> = HashMap::new();
    let mut originals = HashMap::new();
    let mut planned_relation_path_updates: HashSet<String> = HashSet::new();

    if auto_update_links {
        // Byte ranges must come from the exact text we will rewrite. Refresh
        // known sources once, including edits made before the watcher fired.
        let targets = std::iter::once(&moved_key).chain(colliding_siblings.iter().map(|s| &s.0));
        let mut source_paths = HashSet::new();
        {
            let mut stmt = index.conn().prepare(
                "SELECT DISTINCT n.rel_path FROM links l JOIN notes n ON l.source_note_key = n.note_key WHERE l.target_note_key = ?1"
            )?;
            for target in targets {
                for path in stmt.query_map([target], |row| row.get::<_, String>(0))? {
                    source_paths.insert(path?);
                }
            }
        }
        for rel in source_paths {
            let (summary, content) = if rel == old_rel {
                (moved_summary.clone(), moved_content_before.clone())
            } else {
                let abs = resolve_path_within_root(kb_root, &rel)?;
                let content = fs::read_to_string(&abs)?;
                (
                    index.current_summary(kb_root, &rel, &abs, &content)?,
                    content,
                )
            };
            originals.insert(rel, (summary, content));
        }

        // 1. Links pointing to the moved note.
        collect_link_rewrites_for_target(
            index,
            &originals,
            &moved_key,
            &old_rel,
            &new_rel,
            &new_moved_wikilink,
            false,
            &mut planned_rewrites,
            &mut planned_relation_path_updates,
        )?;

        // 2. Bare-stem links pointing to colliding sibling notes whose stem is no longer unique.
        for (sib_key, sib_rel, sib_disambig) in &colliding_siblings {
            collect_link_rewrites_for_target(
                index,
                &originals,
                sib_key,
                sib_rel,
                sib_rel,
                sib_disambig,
                true,
                &mut planned_rewrites,
                &mut planned_relation_path_updates,
            )?;
        }
    }

    // Self-links and outgoing links share byte offsets in the original text.
    // Apply all of them in one descending pass before touching frontmatter.
    let old_folder = folder_of_rel_path(&old_rel);
    let new_folder = folder_of_rel_path(&new_rel);
    let mut self_edits = planned_rewrites.remove(&old_rel).unwrap_or_default();
    if auto_update_links && old_folder != new_folder {
        self_edits.extend(moved_note_relative_edits(
            index,
            &moved_key,
            &moved_content_before,
            &new_folder,
            &old_rel,
        )?);
    }
    let mut self_link_count = self_edits.len();
    let mut moved_content_after = apply_byte_edits(&moved_content_before, self_edits);
    let old_path_key = format!("path:{old_rel}");
    let new_path_key = format!("path:{new_rel}");
    if planned_relation_path_updates.remove(&old_rel) {
        let (rewritten, count) =
            rewrite_path_fallback_relations(&moved_content_after, &old_path_key, &new_path_key);
        moved_content_after = rewritten;
        self_link_count += count;
    }

    let batch_group_id = new_batch_group_id();

    // Step 1: Capture pre-refactor snapshots for moved note AND all referencing notes under `batch_group_id`.
    snapshots.capture(
        index,
        &moved_key,
        &old_rel,
        moved_summary.revision,
        SnapshotReason::RenameRefactor,
        actor,
        Some(&batch_group_id),
        &moved_content_before,
    )?;
    index.conn().execute(
        "INSERT OR REPLACE INTO snapshot_batch_moves (batch_group_id, old_rel_path, new_rel_path)
         VALUES (?1, ?2, ?3)",
        params![batch_group_id, old_rel, new_rel],
    )?;

    let mut ref_paths_sorted: Vec<String> = planned_rewrites
        .keys()
        .chain(planned_relation_path_updates.iter())
        .filter(|p| p.as_str() != old_rel.as_str())
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    ref_paths_sorted.sort();

    for ref_rel in &ref_paths_sorted {
        let (summary, content) = originals
            .get(ref_rel)
            .ok_or_else(|| EngineError::NoteNotFound(ref_rel.clone()))?;
        snapshots.capture(
            index,
            &summary.note_key,
            ref_rel,
            summary.revision,
            SnapshotReason::RenameRefactor,
            actor,
            Some(&batch_group_id),
            content,
        )?;
    }

    // Compression may take time. Refuse stale offsets before moving any files.
    verify_rename_source(&old_abs, &old_rel, &moved_content_before)?;
    for rel in &ref_paths_sorted {
        let abs = resolve_path_within_root(kb_root, rel)?;
        verify_rename_source(&abs, rel, &originals[rel].1)?;
    }
    if new_abs.try_exists()? {
        return Err(EngineError::AlreadyExists(new_rel.clone()));
    }

    // Step 2: Move the renamed note on disk (writing updated self-links if needed).
    if let Some(parent) = new_abs.parent() {
        fs::create_dir_all(parent)?;
    }
    if moved_content_after == moved_content_before {
        fs::rename(&old_abs, &new_abs)?;
    } else {
        atomic_write_like(&new_abs, &old_abs, moved_content_after.as_bytes(), || {
            if new_abs.try_exists()? {
                return Err(EngineError::AlreadyExists(new_rel.clone()));
            }
            verify_rename_source(&old_abs, &old_rel, &moved_content_before)
        })?;
        verify_rename_source(&old_abs, &old_rel, &moved_content_before)?;
        fs::remove_file(&old_abs)?;
    }

    // Remove old path from index and index new path (preserving monotonic revision bump).
    index.remove_note_by_path(&old_rel)?;
    let new_moved_summary = index
        .reindex_single_file(kb_root, &new_rel, Some(moved_summary.revision + 1))?
        .ok_or_else(|| EngineError::NoteNotFound(new_rel.clone()))?;

    // Step 3: Rewrite referencing notes on disk and incrementally reindex each.
    let mut updated_files = Vec::new();
    let mut total_updated_links = self_link_count;
    for ref_rel in &ref_paths_sorted {
        let (previous, orig_content) = &originals[ref_rel];
        let mut updated_text = orig_content.clone();
        let mut count = 0usize;

        if let Some(edits) = planned_rewrites.remove(ref_rel) {
            count += edits.len();
            updated_text = apply_byte_edits(&updated_text, edits);
        }

        if planned_relation_path_updates.contains(ref_rel) {
            let (rewritten, rel_changes) =
                rewrite_path_fallback_relations(&updated_text, &old_path_key, &new_path_key);
            updated_text = rewritten;
            count += rel_changes;
        }

        if updated_text != *orig_content {
            let abs = resolve_path_within_root(kb_root, ref_rel)?;
            atomic_write_checked(&abs, updated_text.as_bytes(), || {
                verify_rename_source(&abs, ref_rel, orig_content)
            })?;
            let updated_summary = index
                .reindex_single_file(kb_root, ref_rel, Some(previous.revision + 1))?
                .ok_or_else(|| EngineError::NoteNotFound(ref_rel.clone()))?;
            total_updated_links += count;
            updated_files.push(RefactoredFile {
                note_key: updated_summary.note_key,
                rel_path: ref_rel.clone(),
                new_revision: updated_summary.revision,
                updated_links: count,
            });
        }
    }

    // Update bookmark entry if the renamed note was bookmarked.
    index.retarget_history(&moved_key, &new_moved_summary.note_key)?;
    index.move_bookmark(&old_rel, &new_rel)?;

    Ok(RenameResult {
        note_key: new_moved_summary.note_key,
        old_rel_path: old_rel,
        new_rel_path: new_rel,
        new_revision: new_moved_summary.revision,
        batch_group_id,
        updated_files,
        updated_link_count: total_updated_links,
    })
}

fn verify_rename_source(path: &Path, rel: &str, expected: &str) -> Result<(), EngineError> {
    if fs::read(path)? != expected.as_bytes() {
        return Err(EngineError::InvalidQuery(format!(
            "重命名期间笔记「{rel}」已在外部修改，请核对内容后重试"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_link_rewrites_for_target(
    index: &KbIndex,
    originals: &HashMap<String, (NoteSummary, String)>,
    target_note_key: &str,
    old_target_rel: &str,
    new_target_rel: &str,
    new_wikilink_target: &str,
    only_bare_stem: bool,
    planned: &mut HashMap<String, Vec<LinkEdit>>,
    relation_path_updates: &mut HashSet<String>,
) -> Result<(), EngineError> {
    let mut stmt = index.conn().prepare(
        "SELECT n.rel_path, l.raw_target, l.subpath,
                l.alias, l.kind, l.byte_start, l.byte_end
         FROM links l
         JOIN notes n ON n.note_key = l.source_note_key
         WHERE l.target_note_key = ?1",
    )?;
    let rows = stmt.query_map(params![target_note_key], |r| {
        let bs: Option<i64> = r.get(5)?;
        let be: Option<i64> = r.get(6)?;
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            bs.map(|v| v.max(0) as usize),
            be.map(|v| v.max(0) as usize),
        ))
    })?;

    let old_path_key = format!("path:{old_target_rel}");
    for r in rows {
        let (src_rel, raw_target, subpath, alias, kind, bs_opt, be_opt) = r?;

        if kind == "relation" {
            // `nt_<ulid>` relations stay intact! Only update `path:<old>` fallback relations.
            if !only_bare_stem && raw_target == old_path_key && old_target_rel != new_target_rel {
                relation_path_updates.insert(src_rel);
            }
            continue;
        }

        if only_bare_stem && (kind == "markdown_link" || raw_target.contains('/')) {
            continue;
        }

        let (Some(bs), Some(be)) = (bs_opt, be_opt) else {
            continue;
        };

        let (_, content) = originals
            .get(&src_rel)
            .ok_or_else(|| EngineError::NoteNotFound(src_rel.clone()))?;

        if bs >= be
            || be > content.len()
            || !content.is_char_boundary(bs)
            || !content.is_char_boundary(be)
        {
            continue;
        }
        let orig_slice = &content[bs..be];

        let replacement = match kind.as_str() {
            "wikilink" | "embed" => {
                let prefix = if kind == "embed" { "![[" } else { "[[" };
                let pipe_sep = if orig_slice.contains("\\|") {
                    "\\|"
                } else {
                    "|"
                };
                let mut target_buf = new_wikilink_target.to_string();
                if let Some(sp) = subpath.as_deref() {
                    if sp.starts_with('#') {
                        target_buf.push_str(sp);
                    } else if sp.starts_with('^') {
                        target_buf.push('#');
                        target_buf.push_str(sp);
                    }
                }
                match alias.as_deref() {
                    Some(al) => format!("{prefix}{target_buf}{pipe_sep}{al}]]"),
                    None => format!("{prefix}{target_buf}]]"),
                }
            }
            "markdown_link" => {
                let src_folder = folder_of_rel_path(if src_rel == old_target_rel {
                    new_target_rel
                } else {
                    &src_rel
                });
                let rel_url = relative_posix_path(&src_folder, new_target_rel);
                rewrite_markdown_link_url(orig_slice, &rel_url, subpath.as_deref())
            }
            _ => continue,
        };

        if replacement != orig_slice {
            planned.entry(src_rel).or_default().push(LinkEdit {
                byte_start: bs,
                byte_end: be,
                replacement,
            });
        }
    }

    Ok(())
}

fn moved_note_relative_edits(
    index: &KbIndex,
    moved_key: &str,
    content: &str,
    new_folder: &str,
    old_rel: &str,
) -> Result<Vec<LinkEdit>, EngineError> {
    let mut stmt = index.conn().prepare(
        "SELECT l.target_note_key, n.rel_path, l.subpath, l.byte_start, l.byte_end
         FROM links l
         LEFT JOIN notes n ON n.note_key = l.target_note_key
         WHERE l.source_note_key = ?1 AND l.kind = 'markdown_link'",
    )?;
    let rows = stmt.query_map(params![moved_key], |r| {
        let bs: Option<i64> = r.get(3)?;
        let be: Option<i64> = r.get(4)?;
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<String>>(2)?,
            bs.map(|v| v.max(0) as usize),
            be.map(|v| v.max(0) as usize),
        ))
    })?;

    let mut edits = Vec::new();
    for r in rows {
        let (_target_key, target_rel_opt, subpath, bs_opt, be_opt) = r?;
        let (Some(target_rel), Some(bs), Some(be)) = (target_rel_opt, bs_opt, be_opt) else {
            continue;
        };
        if target_rel == old_rel {
            continue;
        }
        if bs >= be
            || be > content.len()
            || !content.is_char_boundary(bs)
            || !content.is_char_boundary(be)
        {
            continue;
        }
        let orig = &content[bs..be];
        let new_url = relative_posix_path(new_folder, &target_rel);
        let replacement = rewrite_markdown_link_url(orig, &new_url, subpath.as_deref());
        if replacement != orig {
            edits.push(LinkEdit {
                byte_start: bs,
                byte_end: be,
                replacement,
            });
        }
    }

    Ok(edits)
}

fn rewrite_markdown_link_url(orig_link: &str, new_rel_url: &str, subpath: Option<&str>) -> String {
    let Some(split_idx) = orig_link.rfind("](") else {
        return orig_link.to_string();
    };
    let label_part = &orig_link[..split_idx + 2]; // includes `](`
    let mut full_url = new_rel_url.to_string();
    if let Some(sp) = subpath {
        if sp.starts_with('#') {
            full_url.push_str(sp);
        } else {
            full_url.push('#');
            full_url.push_str(sp);
        }
    }
    format!("{label_part}{full_url})")
}

fn rewrite_path_fallback_relations(
    content: &str,
    old_path_key: &str,
    new_path_key: &str,
) -> (String, usize) {
    let (Some(mut fm), sep, body) = YamlFrontmatter::split_markdown(content) else {
        return (content.to_string(), 0);
    };
    let mut changes = 0usize;
    let map = fm.to_json_map();
    for (k, v) in map {
        match v {
            Value::String(s) if s == old_path_key => {
                fm.set(k, Value::String(new_path_key.to_string()));
                changes += 1;
            }
            Value::Array(arr) => {
                let mut mutated = false;
                let updated: Vec<Value> = arr
                    .into_iter()
                    .map(|item| match item {
                        Value::String(s) if s == old_path_key => {
                            mutated = true;
                            changes += 1;
                            Value::String(new_path_key.to_string())
                        }
                        other => other,
                    })
                    .collect();
                if mutated {
                    fm.set(k, Value::Array(updated));
                }
            }
            _ => {}
        }
    }
    if changes == 0 {
        return (content.to_string(), 0);
    }
    (
        YamlFrontmatter::compose_markdown(Some(&fm), &sep, body),
        changes,
    )
}

fn apply_byte_edits(content: &str, mut edits: Vec<LinkEdit>) -> String {
    if edits.is_empty() {
        return content.to_string();
    }
    // Sort descending by byte_start so earlier byte offsets stay valid as we splice!
    edits.sort_by(|a, b| {
        b.byte_start
            .cmp(&a.byte_start)
            .then_with(|| b.byte_end.cmp(&a.byte_end))
    });
    let mut out = content.to_string();
    let mut last_start = usize::MAX;
    for edit in edits {
        if edit.byte_end <= last_start
            && edit.byte_end <= out.len()
            && out.is_char_boundary(edit.byte_start)
            && out.is_char_boundary(edit.byte_end)
        {
            out.replace_range(edit.byte_start..edit.byte_end, &edit.replacement);
            last_start = edit.byte_start;
        }
    }
    out
}

/// Computes the shortest unique wikilink target (without `.md`) for `target_rel_path`
/// across `all_rel_paths`.
pub fn shortest_unique_target(target_rel_path: &str, all_rel_paths: &[String]) -> String {
    let target_no_ext = strip_md_ext(target_rel_path);
    let target_segs: Vec<&str> = target_no_ext.split('/').collect();

    for suffix_len in 1..=target_segs.len() {
        let candidate = target_segs[target_segs.len() - suffix_len..].join("/");
        let cand_lower = candidate.to_lowercase();
        let matches = all_rel_paths
            .iter()
            .filter(|p| {
                let no_ext = strip_md_ext(p);
                let segs: Vec<&str> = no_ext.split('/').collect();
                segs.len() >= suffix_len
                    && segs[segs.len() - suffix_len..].join("/").to_lowercase() == cand_lower
            })
            .count();
        if matches <= 1 {
            return candidate;
        }
    }
    target_no_ext.to_string()
}

/// Computes a POSIX relative path from `from_folder` (empty = root) to `to_rel_path`.
pub fn relative_posix_path(from_folder: &str, to_rel_path: &str) -> String {
    let from_segs: Vec<&str> = if from_folder.is_empty() {
        Vec::new()
    } else {
        from_folder.split('/').collect()
    };
    let to_segs: Vec<&str> = to_rel_path.split('/').collect();
    let to_dir_len = to_segs.len().saturating_sub(1);

    let mut common = 0usize;
    while common < from_segs.len() && common < to_dir_len && from_segs[common] == to_segs[common] {
        common += 1;
    }

    let mut out = vec![".."; from_segs.len().saturating_sub(common)];
    for seg in &to_segs[common..] {
        out.push(*seg);
    }
    out.join("/")
}
