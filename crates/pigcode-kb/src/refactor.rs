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
use crate::meta::{StagedWrite, atomic_write_checked, atomic_write_like};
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
    plan_rename(
        kb_root,
        index,
        old_rel_path,
        new_rel_path,
        auto_update_links,
    )?
    .commit(kb_root, index, snapshots, actor, None)
}

pub(crate) struct RenamePlan {
    moved: NoteRewrite,
    destination: String,
    references: Vec<NoteRewrite>,
}

struct NoteRewrite {
    summary: NoteSummary,
    before: String,
    after: String,
    changed_links: usize,
}

impl RenamePlan {
    /// The same paths and link counts drive approval and the actual write.
    pub(crate) fn impact(&self) -> std::collections::BTreeMap<String, usize> {
        self.references
            .iter()
            .map(|r| (r.summary.rel_path.clone(), r.changed_links))
            .collect()
    }

    pub(crate) fn commit(
        self,
        root: &Path,
        index: &mut KbIndex,
        snapshots: &SnapshotStore,
        actor: &str,
        reviewed: Option<&[String]>,
    ) -> Result<RenameResult, EngineError> {
        let from = &self.moved.summary.rel_path;
        let to = &self.destination;
        let group = new_batch_group_id();
        if from == to {
            return Ok(RenameResult {
                note_key: self.moved.summary.note_key.clone(),
                old_rel_path: from.clone(),
                new_rel_path: to.clone(),
                new_revision: self.moved.summary.revision,
                batch_group_id: group,
                updated_files: Vec::new(),
                updated_link_count: 0,
            });
        }
        if let Some(paths) = reviewed
            && self
                .references
                .iter()
                .any(|r| !paths.contains(&r.summary.rel_path))
        {
            return Err(EngineError::InvalidQuery(
                "引用范围已变化，请重新预览重命名。".into(),
            ));
        }
        let old = resolve_path_within_root(root, from)?;
        let new = resolve_path_within_root(root, to)?;
        let mut stages = Vec::with_capacity(self.references.len());
        for r in &self.references {
            let dest = resolve_path_within_root(root, &r.summary.rel_path)?;
            stages.push(StagedWrite::prepare(&dest, &dest, r.after.as_bytes())?);
        }
        if let Some(parent) = new.parent() {
            fs::create_dir_all(parent)?;
        }
        let moved_stage = if self.moved.before == self.moved.after {
            None
        } else {
            Some(StagedWrite::prepare(
                &new,
                &old,
                self.moved.after.as_bytes(),
            )?)
        };
        let mut committed = 0;
        let mut moved_to = false;
        let mut source_removed = false;
        let mut indexed = false;
        let result = (|| {
            for change in std::iter::once(&self.moved).chain(&self.references) {
                let n = &change.summary;
                snapshots.capture(
                    index,
                    &n.note_key,
                    &n.rel_path,
                    n.revision,
                    SnapshotReason::RenameRefactor,
                    actor,
                    Some(&group),
                    &change.before,
                )?;
            }
            index.conn().execute(
                "INSERT INTO snapshot_batch_moves (batch_group_id, old_rel_path, new_rel_path) VALUES (?1, ?2, ?3)",
                params![group, from, to],
            )?;
            // Check every file after staging and snapshot compression. Recheck
            // each immediately before replace in case another editor won.
            for change in std::iter::once(&self.moved).chain(&self.references) {
                change.verify(root, &change.before)?;
            }
            if new.try_exists()? {
                return Err(EngineError::AlreadyExists(to.clone()));
            }
            for (reference, stage) in self.references.iter().zip(stages) {
                reference.verify(root, &reference.before)?;
                stage.commit()?;
                committed += 1;
            }
            self.moved.verify(root, &self.moved.before)?;
            if new.try_exists()? {
                return Err(EngineError::AlreadyExists(to.clone()));
            }
            if let Some(stage) = moved_stage {
                stage.commit()?;
                moved_to = true;
                self.moved.verify(root, &self.moved.before)?;
                fs::remove_file(&old)?;
            } else {
                fs::rename(&old, &new)?;
                moved_to = true;
            }
            source_removed = true;
            indexed = true;
            index.remove_note_by_path(from)?;
            let moved = index
                .reindex_single_file(root, to, Some(self.moved.summary.revision + 1))?
                .ok_or_else(|| EngineError::NoteNotFound(to.clone()))?;
            let mut updated_files = Vec::with_capacity(self.references.len());
            let mut updated_link_count = self.moved.changed_links;
            for edit in &self.references {
                let rel = &edit.summary.rel_path;
                let updated = index
                    .reindex_single_file(root, rel, Some(edit.summary.revision + 1))?
                    .ok_or_else(|| EngineError::NoteNotFound(rel.clone()))?;
                updated_link_count += edit.changed_links;
                updated_files.push(RefactoredFile {
                    note_key: updated.note_key,
                    rel_path: rel.clone(),
                    new_revision: updated.revision,
                    updated_links: edit.changed_links,
                });
            }
            index.move_bookmark(from, to)?;
            index.retarget_history(&self.moved.summary.note_key, &moved.note_key)?;
            Ok(RenameResult {
                note_key: moved.note_key,
                old_rel_path: from.clone(),
                new_rel_path: to.clone(),
                new_revision: moved.revision,
                batch_group_id: group.clone(),
                updated_files,
                updated_link_count,
            })
        })();
        if let Err(error) = result {
            // Restore only bytes written by this invocation. Keep all recovery
            // snapshots if a parallel writer has changed any of the paths.
            let mut restored = true;
            if moved_to {
                restored &= self.restore_moved(&old, &new, source_removed).is_ok();
            }
            for change in self.references[..committed].iter().rev() {
                restored &= change.restore(root).is_ok();
            }
            if indexed {
                // Rebuild affected index rows from disk even if one restore
                // was obstructed. Unrelated files and their revisions stay put.
                restored &= index.remove_note_by_path(to).is_ok();
                for edit in std::iter::once(&self.moved).chain(&self.references) {
                    restored &= index
                        .reindex_single_file(
                            root,
                            &edit.summary.rel_path,
                            Some(edit.summary.revision),
                        )
                        .is_ok();
                }
                if !restored
                    && let Ok(manifest) = crate::meta::MetaStore::effective_manifest(root, "")
                {
                    drop(index.reindex_all(root, &manifest, false));
                }
            }
            if restored {
                snapshots.discard_failed_batch(index, &group)?;
                return Err(error);
            }
            return Err(EngineError::Io(std::io::Error::other(format!(
                "重命名未完成，部分文件在恢复时发生变化。请检查历史快照 {group}。{error}"
            ))));
        }
        result
    }

    fn restore_moved(
        &self,
        old: &Path,
        new: &Path,
        source_removed: bool,
    ) -> Result<(), EngineError> {
        verify_rename_source(new, &self.destination, &self.moved.after)?;
        if source_removed {
            if old.try_exists()? {
                return Err(EngineError::AlreadyExists(
                    self.moved.summary.rel_path.clone(),
                ));
            }
            if self.moved.before == self.moved.after {
                fs::rename(new, old)?;
                return Ok(());
            }
            atomic_write_like(old, new, self.moved.before.as_bytes(), || {
                if old.try_exists()? {
                    return Err(EngineError::AlreadyExists(
                        self.moved.summary.rel_path.clone(),
                    ));
                }
                Ok(())
            })?;
        }
        verify_rename_source(new, &self.destination, &self.moved.after)?;
        fs::remove_file(new)?;
        Ok(())
    }
}

impl NoteRewrite {
    fn verify(&self, root: &Path, expected: &str) -> Result<(), EngineError> {
        let rel = &self.summary.rel_path;
        verify_rename_source(&resolve_path_within_root(root, rel)?, rel, expected)
    }
    fn restore(&self, root: &Path) -> Result<(), EngineError> {
        let dest = resolve_path_within_root(root, &self.summary.rel_path)?;
        atomic_write_checked(&dest, self.before.as_bytes(), || {
            self.verify(root, &self.after)
        })
    }
}

pub(crate) fn plan_rename(
    kb_root: &Path,
    index: &mut KbIndex,
    old_rel_path: &str,
    new_rel_path: &str,
    auto_update_links: bool,
) -> Result<RenamePlan, EngineError> {
    let old_rel = normalize_user_rel_path(old_rel_path)?;
    let new_rel = normalize_user_rel_path(new_rel_path)?;
    let old_abs = resolve_path_within_root(kb_root, &old_rel)?;
    if !old_abs.is_file() {
        return Err(EngineError::NoteNotFound(old_rel));
    }
    let new_abs = resolve_path_within_root(kb_root, &new_rel)?;
    if new_rel != old_rel && new_abs.exists() {
        return Err(EngineError::AlreadyExists(new_rel));
    }

    let moved_content_before = fs::read_to_string(&old_abs)?;
    let moved_summary =
        index.current_summary(kb_root, &old_rel, &old_abs, &moved_content_before)?;
    if new_rel == old_rel {
        return Ok(RenamePlan {
            moved: NoteRewrite {
                summary: moved_summary,
                before: moved_content_before.clone(),
                after: moved_content_before,
                changed_links: 0,
            },
            destination: new_rel,
            references: Vec::new(),
        });
    }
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

    let mut ref_paths_sorted: Vec<String> = planned_rewrites
        .keys()
        .chain(planned_relation_path_updates.iter())
        .filter(|p| p.as_str() != old_rel.as_str())
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    ref_paths_sorted.sort();

    let mut references = Vec::new();
    for rel in ref_paths_sorted {
        let (summary, before) = originals
            .remove(&rel)
            .ok_or_else(|| EngineError::NoteNotFound(rel.clone()))?;
        let edits = planned_rewrites.remove(&rel).unwrap_or_default();
        let mut changed_links = edits.len();
        let mut after = apply_byte_edits(&before, edits);
        if planned_relation_path_updates.contains(&rel) {
            let (updated, count) =
                rewrite_path_fallback_relations(&after, &old_path_key, &new_path_key);
            after = updated;
            changed_links += count;
        }
        if before != after {
            references.push(NoteRewrite {
                summary,
                before,
                after,
                changed_links,
            });
        }
    }
    Ok(RenamePlan {
        moved: NoteRewrite {
            summary: moved_summary,
            before: moved_content_before,
            after: moved_content_after,
            changed_links: self_link_count,
        },
        destination: new_rel,
        references,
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
                rewrite_markdown_link_url(orig_slice, &rel_url, new_target_rel)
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
        let (_target_key, target_rel_opt, _subpath, bs_opt, be_opt) = r?;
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
        let replacement = rewrite_markdown_link_url(orig, &new_url, &target_rel);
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

fn rewrite_markdown_link_url(link: &str, relative: &str, absolute: &str) -> String {
    let Some((_, tail)) = link.split_once("](") else {
        return link.to_owned();
    };
    let Some(raw) = tail.strip_suffix(')') else {
        return link.to_owned();
    };
    let Some(url) = crate::parser::markdown_destination(raw) else {
        return link.to_owned();
    };
    let angled = raw.trim_start().starts_with('<');
    let start = link.len() - tail.len() + raw.len() - raw.trim_start().len() + usize::from(angled);
    let end = start + url.find(['#', '?']).unwrap_or(url.len());
    let mut result = link[..start].to_owned();
    let target = if url.starts_with('/') {
        result.push('/');
        absolute
    } else {
        relative
    };
    for c in target.chars() {
        // Preserve readable international names. Escape syntax characters
        // instead of producing a link that parses only up to the first space.
        match c {
            '%' => result.push_str("%25"),
            '#' => result.push_str("%23"),
            '?' => result.push_str("%3F"),
            '(' => result.push_str("%28"),
            ')' => result.push_str("%29"),
            '<' => result.push_str("%3C"),
            '>' => result.push_str("%3E"),
            ' ' if !angled => result.push_str("%20"),
            '\t' => result.push_str("%09"),
            _ => result.push(c),
        }
    }
    result.push_str(&link[end..]);
    result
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CreateNoteRequest, KbEngine, KbManifest};

    #[test]
    fn failed_backlink_index_update_restores_all_files_and_revisions() {
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut engine = KbEngine::init_new(
            root.path(),
            data.path(),
            &KbManifest::default_with_name("回滚", ""),
        )
        .unwrap();
        for (file, text) in [
            ("old.md", "[[old]]"),
            ("a.md", "A [[old]]"),
            ("z.md", "B [[old]]"),
        ] {
            engine
                .create_note(CreateNoteRequest {
                    rel_path: file.into(),
                    content: text.into(),
                    ..Default::default()
                })
                .unwrap();
        }
        engine.set_bookmarks(&["old.md".into()]).unwrap();
        let previous = engine.read_note("z.md").unwrap();
        engine.index().conn().execute_batch(&format!(
            "CREATE TRIGGER fail_last_ref BEFORE INSERT ON notes WHEN NEW.rel_path='z.md' AND NEW.content_sha256 != '{}' BEGIN SELECT RAISE(ABORT, 'simulated index failure'); END;",previous.content_sha256)).unwrap();
        assert!(
            engine
                .rename_note("old.md", "renamed.md", Some(true), "test")
                .is_err()
        );
        assert!(!root.path().join("renamed.md").exists());
        for (file, text) in [
            ("old.md", "[[old]]"),
            ("a.md", "A [[old]]"),
            ("z.md", "B [[old]]"),
        ] {
            assert_eq!(fs::read_to_string(root.path().join(file)).unwrap(), text);
            let note = engine.read_note(file).unwrap();
            assert_eq!(note.revision, 1);
            assert_eq!(note.content, text);
        }
        assert_eq!(engine.list_bookmarks().unwrap(), ["old.md"]);
        assert!(engine.list_history("old.md", 10).unwrap().is_empty());
        engine
            .index()
            .conn()
            .execute_batch("DROP TRIGGER fail_last_ref")
            .unwrap();
        assert!(
            engine
                .rename_note("old.md", "renamed.md", Some(true), "test")
                .is_ok()
        );
    }
}
