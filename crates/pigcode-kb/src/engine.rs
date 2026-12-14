//! High-level `KbEngine` facade for a single Knowledge Base instance.
//!
//! Coordinates the local Markdown directory (`kb_root`), `.pigcode-kb/` versioned JSON meta layer,
//! isolated WAL SQLite index (`<data_dir>/index.sqlite`), zstd snapshots, soft-delete trash,
//! graph/view/search engines, link auto-refactor, daily notes, and templates.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate, Utc};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ConflictDetail, EngineError};
use crate::graph::{
    BacklinkItem, GraphResult, OutlinkItem, query_backlinks, query_global_graph, query_local_graph,
    query_outlinks,
};
use crate::index::{
    AssetRecord, DeterministicSearchProvider, KbIndex, NoteAnchor, NoteSummary, ReindexReport,
    SearchHit, SearchProvider, SearchQuery, guess_mime_type, sha256_hex,
};
use crate::meta::{
    DataViewDef, KbManifest, MetaStore, NoteTypeSchema, TemplateDef, atomic_write_checked,
    atomic_write_like,
};
use crate::model::BlockKind;
use crate::parser::parse_body_blocks;
use crate::refactor::{RenameResult, plan_rename};
use crate::snapshots::{
    SnapshotDiff, SnapshotReason, SnapshotStore, SnapshotSummary, TrashItem, TrashStore,
    unified_diff,
};
use crate::ulid::{
    folder_of_rel_path, new_batch_group_id, new_note_id, normalize_folder_prefix,
    normalize_user_rel_path, resolve_path_within_root,
};
use crate::views::{ViewQueryOptions, ViewQueryResult, execute_data_view};
use crate::yaml_fm::{PropertyDiagnostic, YamlFrontmatter};

/// Hierarchical file/folder node returned by `KbEngine::tree`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeNode {
    pub name: String,
    pub rel_path: String,
    pub is_dir: bool,
    #[serde(default)]
    pub note_key: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub note_type: Option<String>,
    #[serde(default)]
    pub is_asset: bool,
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

/// Complete detail payload returned when reading or writing a note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteDetail {
    pub note_key: String,
    pub note_id: Option<String>,
    pub rel_path: String,
    pub folder: String,
    pub title: String,
    pub note_type: Option<String>,
    pub revision: i64,
    pub content: String,
    pub body: String,
    pub frontmatter: Option<Map<String, Value>>,
    pub diagnostics: Vec<PropertyDiagnostic>,
    pub anchors: Vec<NoteAnchor>,
    pub tags: Vec<String>,
    pub content_sha256: String,
    pub word_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// Request to create a new note in the knowledge base.
#[derive(Debug, Clone, Default)]
pub struct CreateNoteRequest {
    pub rel_path: String,
    pub content: String,
    pub note_type: Option<String>,
    pub properties: Option<Map<String, Value>>,
    pub actor: String,
}

/// Request to update an existing note with optional optimistic concurrency check and/or
/// structured property patch (lazily injecting `id: nt_<ulid>` when properties are edited).
#[derive(Debug, Clone, Default)]
pub struct UpdateNoteRequest {
    pub rel_path: String,
    pub base_revision: Option<i64>,
    /// Full Markdown replacement (when `Some`, replaces the whole file before any property patch).
    pub content: Option<String>,
    /// Optional body-only replacement (preserving existing lossless YAML frontmatter).
    pub body: Option<String>,
    /// Optional structured frontmatter property patch (triggers lazy `id: nt_<ulid>` injection!).
    pub properties_patch: Option<Map<String, Value>>,
    /// Remove keys set to `Value::Null` in `properties_patch`.
    pub remove_null_properties: bool,
    pub reason: Option<SnapshotReason>,
    pub batch_group_id: Option<String>,
    pub actor: String,
}

/// Variables expanded by [`render_template`] (`{{YYYY}}`, `{{MM}}`, `{{DD}}`, `{{date}}`, `{{time}}`, `{{title}}`, `{{project}}`).
#[derive(Debug, Clone, Default)]
pub struct TemplateVars {
    pub title: Option<String>,
    pub project: Option<String>,
    pub date: Option<NaiveDate>,
    pub time: Option<String>,
}

/// Result returned by [`KbEngine::open_daily_note`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyNoteResult {
    pub created: bool,
    pub note: NoteDetail,
}

/// Result returned by [`KbEngine::rollback_batch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRollbackResult {
    pub batch_group_id: String,
    pub restored_paths: Vec<String>,
    pub removed_paths: Vec<String>,
    /// Moves applied by the rollback, in order (pre-rollback path, restored path).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reversed_moves: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_batch_group_id: Option<String>,
}

struct RestorePlan {
    snapshot: SnapshotSummary,
    content: String,
    source: String,
    current: Option<(NoteSummary, String)>,
}

impl RestorePlan {
    fn moved(&self) -> bool {
        self.source != self.snapshot.rel_path
    }
}

/// High-level facade operating on a single Knowledge Base (`kb_root` + isolated `data_dir`).
pub struct KbEngine {
    kb_root: PathBuf,
    data_dir: PathBuf,
    fallback_name: String,
    index: KbIndex,
    snapshots: SnapshotStore,
    trash: TrashStore,
}

impl KbEngine {
    /// Opens an existing local directory as a Knowledge Base with **strict zero-intrusion**:
    /// does NOT create `.pigcode-kb/` and does NOT mutate any existing `.md` file on disk.
    pub fn open(
        kb_root: impl AsRef<Path>,
        data_dir: impl AsRef<Path>,
        fallback_name: impl Into<String>,
    ) -> Result<Self, EngineError> {
        let kb_root = kb_root.as_ref().to_path_buf();
        if !kb_root.is_dir() {
            return Err(EngineError::NotFound(
                "knowledge base root directory does not exist".to_string(),
            ));
        }
        let data_dir = data_dir.as_ref().to_path_buf();
        let index = KbIndex::open(&data_dir)?;
        let snapshots = SnapshotStore::new(&data_dir);
        let trash = TrashStore::new(&data_dir);
        Ok(Self {
            kb_root,
            data_dir,
            fallback_name: fallback_name.into(),
            index,
            snapshots,
            trash,
        })
    }

    /// Initializes a brand-new Knowledge Base directory, writing `.pigcode-kb/manifest.json`
    /// immediately and opening its isolated `index.sqlite`.
    pub fn init_new(
        kb_root: impl AsRef<Path>,
        data_dir: impl AsRef<Path>,
        manifest: &KbManifest,
    ) -> Result<Self, EngineError> {
        let kb_root = kb_root.as_ref();
        MetaStore::init_new_kb(kb_root, manifest)?;
        Self::open(kb_root, data_dir, manifest.name.clone())
    }

    /// Configures periodic snapshot coalescing window in seconds (default 300s).
    pub fn set_periodic_coalesce_secs(&mut self, secs: i64) {
        self.snapshots = SnapshotStore::new(&self.data_dir).with_coalesce_secs(secs);
    }

    pub fn kb_root(&self) -> &Path {
        &self.kb_root
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn index(&self) -> &KbIndex {
        &self.index
    }

    /// Returns whether `.pigcode-kb/` exists on disk (read-only).
    pub fn has_meta_dir(&self) -> bool {
        MetaStore::has_meta_dir(&self.kb_root)
    }

    /// Reads the effective manifest (on-disk if present, else in-memory default; zero disk writes).
    pub fn manifest(&self) -> Result<KbManifest, EngineError> {
        MetaStore::effective_manifest(&self.kb_root, &self.fallback_name)
    }

    /// Updates `.pigcode-kb/manifest.json` explicitly.
    pub fn write_manifest(&self, manifest: &KbManifest) -> Result<(), EngineError> {
        MetaStore::write_manifest(&self.kb_root, manifest)
    }

    // -----------------------------------------------------------------------
    // Indexing & Tree
    // -----------------------------------------------------------------------

    /// Scans `kb_root` and updates the isolated index. Zero-intrusion on disk files.
    pub fn reindex_all(&mut self, force: bool) -> Result<ReindexReport, EngineError> {
        let manifest = self.manifest()?;
        self.index.reindex_all(&self.kb_root, &manifest, force)
    }

    /// Incrementally reindexes a single `.md` or asset file by relative path.
    pub fn reindex_file(&mut self, rel_path: &str) -> Result<Option<NoteSummary>, EngineError> {
        let clean = normalize_user_rel_path(rel_path)?;
        let manifest = self.manifest()?;
        if crate::meta::should_ignore_rel_path(&clean, &manifest.ignore_globs) {
            return Ok(None);
        }
        if clean.to_ascii_lowercase().ends_with(".md") {
            self.index.reindex_single_file(&self.kb_root, &clean, None)
        } else {
            let _ = self.index.index_single_asset(&self.kb_root, &clean)?;
            Ok(None)
        }
    }

    /// Removes a deleted file from the index (note or asset).
    pub fn remove_file_from_index(&mut self, rel_path: &str) -> Result<bool, EngineError> {
        let clean = normalize_user_rel_path(rel_path)?;
        if clean.to_ascii_lowercase().ends_with(".md") {
            self.index.remove_note_by_path(&clean)
        } else {
            let n = self.index.conn().execute(
                "DELETE FROM assets WHERE rel_path = ?1",
                rusqlite::params![clean],
            )?;
            Ok(n > 0)
        }
    }

    pub fn list_notes(&self, folder_prefix: Option<&str>) -> Result<Vec<NoteSummary>, EngineError> {
        self.index.list_notes(folder_prefix)
    }

    pub fn list_assets(&self) -> Result<Vec<AssetRecord>, EngineError> {
        self.index.list_assets()
    }

    /// Builds a sorted hierarchical tree of folders, notes, and assets from the index.
    pub fn tree(&self) -> Result<Vec<TreeNode>, EngineError> {
        let notes = self.index.list_notes(None)?;
        let assets = self.index.list_assets()?;

        #[derive(Default)]
        struct DirBuilder {
            dirs: BTreeMap<String, DirBuilder>,
            files: Vec<TreeNode>,
        }

        impl DirBuilder {
            fn insert_file(&mut self, rel_path: &str, node: TreeNode) {
                let mut parts = rel_path.split('/').peekable();
                let mut cur = self;
                while let Some(seg) = parts.next() {
                    if parts.peek().is_some() {
                        cur = cur.dirs.entry(seg.to_string()).or_default();
                    } else {
                        cur.files.push(node);
                        return;
                    }
                }
            }

            fn into_nodes(self, prefix: &str) -> Vec<TreeNode> {
                let mut out = Vec::new();
                for (name, sub) in self.dirs {
                    let rel_path = if prefix.is_empty() {
                        name.clone()
                    } else {
                        format!("{prefix}/{name}")
                    };
                    let children = sub.into_nodes(&rel_path);
                    out.push(TreeNode {
                        name,
                        rel_path,
                        is_dir: true,
                        note_key: None,
                        title: None,
                        note_type: None,
                        is_asset: false,
                        children,
                    });
                }
                let mut files = self.files;
                files.sort_by(|a, b| a.name.cmp(&b.name));
                out.extend(files);
                out
            }
        }

        let mut root = DirBuilder::default();
        for n in notes {
            let name = n
                .rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&n.rel_path)
                .to_string();
            root.insert_file(
                &n.rel_path,
                TreeNode {
                    name,
                    rel_path: n.rel_path.clone(),
                    is_dir: false,
                    note_key: Some(n.note_key),
                    title: Some(n.title),
                    note_type: n.note_type,
                    is_asset: false,
                    children: Vec::new(),
                },
            );
        }
        for a in assets {
            let name = a
                .rel_path
                .rsplit('/')
                .next()
                .unwrap_or(&a.rel_path)
                .to_string();
            root.insert_file(
                &a.rel_path,
                TreeNode {
                    name,
                    rel_path: a.rel_path.clone(),
                    is_dir: false,
                    note_key: None,
                    title: None,
                    note_type: None,
                    is_asset: true,
                    children: Vec::new(),
                },
            );
        }

        Ok(root.into_nodes(""))
    }

    // -----------------------------------------------------------------------
    // Note Read / Section Read / Create / Update / Rename / Delete
    // -----------------------------------------------------------------------

    /// The filesystem is authoritative. The watcher's index may be up to one
    /// debounce interval behind the bytes that are about to be edited.
    pub(crate) fn checked_note(
        &mut self,
        path: &Path,
        rel_path: &str,
        revision: Option<i64>,
        expected_sha256: Option<&str>,
    ) -> Result<(NoteSummary, String), EngineError> {
        crate::ulid::normalize_note_path(rel_path)?;
        if !path.is_file() {
            return Err(EngineError::NoteNotFound(rel_path.to_owned()));
        }
        let content = fs::read_to_string(path)?;
        let summary = self
            .index
            .current_summary(&self.kb_root, rel_path, path, &content)?;
        if revision.is_some_and(|expected| expected != summary.revision)
            || expected_sha256
                .is_some_and(|expected| !summary.content_sha256.eq_ignore_ascii_case(expected))
        {
            let (fm, _, _) = YamlFrontmatter::split_markdown(&content);
            return Err(EngineError::Conflict(Box::new(ConflictDetail {
                rel_path: rel_path.to_owned(),
                note_key: summary.note_key,
                expected_revision: revision.unwrap_or(summary.revision),
                current_revision: summary.revision,
                current_content: content,
                current_frontmatter: fm.map(|f| Value::Object(f.to_json_map())),
                current_sha256: summary.content_sha256,
                current_updated_at: summary.updated_at,
            })));
        }
        Ok((summary, content))
    }

    /// Verify again after compression and staging. A user may have edited or
    /// replaced the file while we were preparing the snapshot.
    fn verify_original(&mut self, summary: &NoteSummary, content: &str) -> Result<(), EngineError> {
        let path = resolve_path_within_root(&self.kb_root, &summary.rel_path)?;
        if fs::read(&path)? != content.as_bytes() {
            self.checked_note(
                &path,
                &summary.rel_path,
                Some(summary.revision),
                Some(&summary.content_sha256),
            )?;
        }
        Ok(())
    }

    /// Reads a note by relative path (or `note_key`/`note_id`), returning full content,
    /// parsed frontmatter, soft schema diagnostics, anchors, and revision.
    pub fn read_note(&mut self, rel_path_or_key: &str) -> Result<NoteDetail, EngineError> {
        let rel_path = self.resolve_note_rel_path(rel_path_or_key)?;
        let abs = resolve_path_within_root(&self.kb_root, &rel_path)?;
        let (summary, content) = self.checked_note(&abs, &rel_path, None, None)?;
        let (fm_opt, _sep, body) = YamlFrontmatter::split_markdown(&content);
        let diagnostics = self.index.note_diagnostics(&summary.note_key)?;
        let anchors = self.index.note_anchors(&summary.note_key)?;
        let tags = self.index.note_tags(&summary.note_key)?;

        Ok(NoteDetail {
            note_key: summary.note_key,
            note_id: summary.note_id,
            rel_path: summary.rel_path,
            folder: summary.folder,
            title: summary.title,
            note_type: summary.note_type,
            revision: summary.revision,
            body: body.to_string(),
            frontmatter: fm_opt.map(|f| f.to_json_map()),
            content,
            diagnostics,
            anchors,
            tags,
            content_sha256: summary.content_sha256,
            word_count: summary.word_count,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
        })
    }

    /// Extracts a section (`#heading`) or block (`^block-id`) excerpt from a note.
    pub fn read_note_section(
        &mut self,
        rel_path_or_key: &str,
        subpath: &str,
    ) -> Result<String, EngineError> {
        let detail = self.read_note(rel_path_or_key)?;
        let blocks = parse_body_blocks(&detail.body);
        let trimmed = subpath.trim();

        // Block ID lookup (`^blk` or `#^blk`)
        if let Some(blk_id) = trimmed
            .strip_prefix("#^")
            .or_else(|| trimmed.strip_prefix('^'))
        {
            let suffix = format!("^{blk_id}");
            for b in &blocks {
                if b.raw.trim_end().ends_with(&suffix) {
                    return Ok(b.raw.clone());
                }
            }
            return Err(EngineError::NotFound(format!(
                "block anchor '{trimmed}' in '{}'",
                detail.rel_path
            )));
        }

        // Heading section lookup (`#heading` or `heading`)
        let target_heading = trimmed.trim_start_matches('#').trim().to_lowercase();
        let mut start_idx = None;
        let mut start_level = 0u8;
        for (idx, b) in blocks.iter().enumerate() {
            if let BlockKind::Heading {
                level,
                marker_range,
            } = &b.kind
            {
                let text = b.raw[marker_range.end..].trim();
                let clean = text
                    .rfind(" ^")
                    .map_or(text, |i| text[..i].trim_end())
                    .to_lowercase();
                if clean == target_heading {
                    start_idx = Some(idx);
                    start_level = *level;
                    break;
                }
            }
        }

        let Some(start) = start_idx else {
            return Err(EngineError::NotFound(format!(
                "heading '{trimmed}' in '{}'",
                detail.rel_path
            )));
        };

        let mut end = blocks.len();
        for (idx, b) in blocks.iter().enumerate().skip(start + 1) {
            if let BlockKind::Heading { level, .. } = &b.kind
                && *level <= start_level
            {
                end = idx;
                break;
            }
        }

        let section: Vec<&str> = blocks[start..end].iter().map(|b| b.raw.as_str()).collect();
        Ok(section.join("\n"))
    }

    /// Creates a new Markdown note on disk and indexes it immediately.
    ///
    /// If `note_type` or `properties` are provided, injects a fresh `id: nt_<ulid>` into YAML
    /// frontmatter; plain Markdown notes without structured fields are written cleanly as-is.
    pub fn create_note(&mut self, req: CreateNoteRequest) -> Result<NoteDetail, EngineError> {
        let rel_path = crate::ulid::normalize_note_path(&req.rel_path)?;
        let abs = resolve_path_within_root(&self.kb_root, &rel_path)?;
        if abs.exists() {
            return Err(EngineError::AlreadyExists(rel_path));
        }

        let final_content = if req.note_type.is_some() || req.properties.is_some() {
            let (fm_opt, sep, body) = YamlFrontmatter::split_markdown(&req.content);
            let mut fm = fm_opt.unwrap_or_else(YamlFrontmatter::new);
            let now = Utc::now().to_rfc3339();
            fm.ensure_id(&new_note_id());
            if let Some(nt) = req.note_type {
                fm.set("type", Value::String(nt));
            }
            if let Some(props) = req.properties {
                fm.apply_patch(&props, false);
            }
            if fm.created_at().is_none() {
                fm.set("created_at", Value::String(now.clone()));
            }
            if fm.updated_at().is_none() {
                fm.set("updated_at", Value::String(now));
            }
            let sep = if sep.is_empty() {
                "\n".to_string()
            } else {
                sep
            };
            YamlFrontmatter::compose_markdown(Some(&fm), &sep, body)
        } else {
            req.content
        };

        // A conflict copy can carry the original id in the raw Markdown, in
        // its property patch, or both. Give it its own identity before indexing.
        let (frontmatter, separator, body) = YamlFrontmatter::split_markdown(&final_content);
        let final_content = if let Some(mut fm) = frontmatter
            && let Some(id) = fm.id()
            && (id.starts_with("path:") || self.index.get_note_summary_by_key(id)?.is_some())
        {
            fm.set("id", Value::String(new_note_id()));
            YamlFrontmatter::compose_markdown(Some(&fm), &separator, body)
        } else {
            final_content
        };
        crate::meta::atomic_create(&abs, final_content.as_bytes(), &rel_path)?;
        self.index
            .reindex_single_file(&self.kb_root, &rel_path, Some(1))?;
        self.read_note(&rel_path)
    }

    /// Updates an existing note with optimistic concurrency (`base_revision`), lossless YAML
    /// patching + lazy `id: nt_<ulid>` injection when structured properties are edited,
    /// pre-write zstd snapshot, atomic disk write, and incremental reindex.
    pub fn update_note(&mut self, req: UpdateNoteRequest) -> Result<NoteDetail, EngineError> {
        self.update_note_if_match(req, None)
    }

    /// Also guard against a different file reusing an old revision after a
    /// delete/recreate or an index rebuild.
    pub fn update_note_if_match(
        &mut self,
        req: UpdateNoteRequest,
        expected_sha256: Option<&str>,
    ) -> Result<NoteDetail, EngineError> {
        let rel_path = normalize_user_rel_path(&req.rel_path)?;
        let abs = resolve_path_within_root(&self.kb_root, &rel_path)?;
        let (current_summary, current_content) =
            self.checked_note(&abs, &rel_path, req.base_revision, expected_sha256)?;

        // Build next file content.
        let mut working = match req.content {
            Some(full) => full,
            None => match req.body {
                Some(new_body) => {
                    let (fm_opt, sep, _old_body) =
                        YamlFrontmatter::split_markdown(&current_content);
                    YamlFrontmatter::compose_markdown(fm_opt.as_ref(), &sep, &new_body)
                }
                None => current_content.clone(),
            },
        };

        // Structured property edits lazily inject `id: nt_<ulid>` while preserving unknown keys/comments.
        if let Some(patch) = req.properties_patch {
            let (fm_opt, sep, body) = YamlFrontmatter::split_markdown(&working);
            let mut fm = fm_opt.unwrap_or_else(YamlFrontmatter::new);
            fm.ensure_id(&new_note_id());
            fm.apply_patch(&patch, req.remove_null_properties);
            fm.set("updated_at", Value::String(Utc::now().to_rfc3339()));
            let sep = if sep.is_empty() && !body.is_empty() {
                "\n".to_string()
            } else {
                sep
            };
            working = YamlFrontmatter::compose_markdown(Some(&fm), &sep, body);
        }

        if working == current_content {
            return self.read_note(&rel_path);
        }

        // Capture snapshot BEFORE overwriting on disk.
        let reason = req.reason.unwrap_or(SnapshotReason::Periodic);
        let actor = if req.actor.is_empty() {
            "user_desktop"
        } else {
            req.actor.as_str()
        };
        self.snapshots.capture(
            &self.index,
            &current_summary.note_key,
            &rel_path,
            current_summary.revision,
            reason,
            actor,
            req.batch_group_id.as_deref(),
            &current_content,
        )?;

        atomic_write_checked(&abs, working.as_bytes(), || {
            self.verify_original(&current_summary, &current_content)
        })?;
        if let Some(updated) = self.index.reindex_single_file(
            &self.kb_root,
            &rel_path,
            Some(current_summary.revision + 1),
        )? {
            self.index
                .retarget_history(&current_summary.note_key, &updated.note_key)?;
        }
        self.read_note(&rel_path)
    }

    /// Renames or moves a note, automatically updating backlinks/relative links (unless overridden
    /// via `update_links = Some(false)`) and disambiguating collisions under a single rollbackable
    /// `batch_group_id`.
    pub fn rename_note(
        &mut self,
        old_rel_path: &str,
        new_rel_path: &str,
        update_links: Option<bool>,
        actor: &str,
    ) -> Result<RenameResult, EngineError> {
        self.rename_note_reviewed(old_rel_path, new_rel_path, update_links, actor, None)
    }

    /// Return distinct files that actually need edits, with the number of
    /// changed references per file. No snapshots or user files are written.
    pub fn rename_impact(
        &mut self,
        from: &str,
        to: &str,
        update_links: Option<bool>,
    ) -> Result<BTreeMap<String, usize>, EngineError> {
        let rewrite = update_links.unwrap_or(self.manifest()?.links.auto_update_on_rename);
        Ok(plan_rename(&self.kb_root, &mut self.index, from, to, rewrite)?.impact())
    }

    /// Enforce the set of paths reviewed at preview time inside the commit.
    pub fn rename_note_reviewed(
        &mut self,
        from: &str,
        to: &str,
        update_links: Option<bool>,
        actor: &str,
        reviewed: Option<&[String]>,
    ) -> Result<RenameResult, EngineError> {
        let rewrite = update_links.unwrap_or(self.manifest()?.links.auto_update_on_rename);
        let plan = plan_rename(&self.kb_root, &mut self.index, from, to, rewrite)?;
        plan.commit(
            &self.kb_root,
            &mut self.index,
            &self.snapshots,
            if actor.is_empty() {
                "user_desktop"
            } else {
                actor
            },
            reviewed,
        )
    }

    /// Soft-deletes a note: checks optional `base_revision`, captures a forced `PreDelete`
    /// snapshot, moves the file to `<data_dir>/trash/<trash_id>/`, and removes it from the index.
    pub fn delete_note(
        &mut self,
        rel_path: &str,
        base_revision: Option<i64>,
        actor: &str,
        retention_days: u32,
    ) -> Result<TrashItem, EngineError> {
        let clean = normalize_user_rel_path(rel_path)?;
        let abs = resolve_path_within_root(&self.kb_root, &clean)?;
        let (summary, content) = self.checked_note(&abs, &clean, base_revision, None)?;

        let actor = if actor.is_empty() {
            "user_desktop"
        } else {
            actor
        };
        self.snapshots.capture(
            &self.index,
            &summary.note_key,
            &clean,
            summary.revision,
            SnapshotReason::PreDelete,
            actor,
            None,
            &content,
        )?;

        self.verify_original(&summary, &content)?;
        let trash_item = self.trash.move_to_trash(
            &self.index,
            &abs,
            "note",
            &clean,
            summary.note_id.as_deref(),
            &summary.title,
            actor,
            retention_days,
        )?;
        self.index.remove_note_by_path(&clean)?;
        Ok(trash_item)
    }

    // -----------------------------------------------------------------------
    // Trash & History / Diff / Rollback
    // -----------------------------------------------------------------------

    pub fn list_trash(&self) -> Result<Vec<TrashItem>, EngineError> {
        self.trash.list(&self.index)
    }

    pub fn restore_trash(
        &mut self,
        trash_id: &str,
        override_rel_path: Option<&str>,
    ) -> Result<NoteDetail, EngineError> {
        let (_item, restored_rel) =
            self.trash
                .restore(&self.index, &self.kb_root, trash_id, override_rel_path)?;
        self.index
            .reindex_single_file(&self.kb_root, &restored_rel, None)?;
        self.read_note(&restored_rel)
    }

    pub fn purge_trash(
        &mut self,
        trash_id: Option<&str>,
        expired_only: bool,
        now_override: Option<DateTime<Utc>>,
    ) -> Result<usize, EngineError> {
        self.trash
            .purge(&self.index, trash_id, expired_only, now_override)
    }

    pub fn list_history(
        &self,
        rel_path_or_key: &str,
        limit: usize,
    ) -> Result<Vec<SnapshotSummary>, EngineError> {
        let note_key = self
            .resolve_note_key(rel_path_or_key)
            .unwrap_or_else(|_| rel_path_or_key.to_string());
        self.snapshots.list_for_note(&self.index, &note_key, limit)
    }

    pub fn list_batch_history(
        &self,
        batch_group_id: &str,
    ) -> Result<Vec<SnapshotSummary>, EngineError> {
        self.snapshots.list_for_batch(&self.index, batch_group_id)
    }

    /// Computes a unified diff between `snapshot_id` (old) and either `against_snapshot_id` or the
    /// note's current content on disk (new).
    pub fn diff_snapshot(
        &self,
        snapshot_id: &str,
        against_snapshot_id: Option<&str>,
    ) -> Result<SnapshotDiff, EngineError> {
        let (old_snap, old_text) = self.snapshots.read_content(&self.index, snapshot_id)?;
        let old_label = format!(
            "{} (rev {}, {})",
            old_snap.rel_path, old_snap.revision, old_snap.id
        );

        let (new_label, new_text) = match against_snapshot_id {
            Some(other_id) => {
                let (new_snap, txt) = self.snapshots.read_content(&self.index, other_id)?;
                (
                    format!(
                        "{} (rev {}, {})",
                        new_snap.rel_path, new_snap.revision, new_snap.id
                    ),
                    txt,
                )
            }
            None => {
                let cur_rel = self
                    .index
                    .get_note_summary_by_key(&old_snap.note_key)?
                    .map(|s| s.rel_path)
                    .unwrap_or_else(|| old_snap.rel_path.clone());
                let cur_text = resolve_path_within_root(&self.kb_root, &cur_rel)
                    .ok()
                    .and_then(|p| fs::read_to_string(p).ok())
                    .unwrap_or_default();
                (format!("{cur_rel} (current)"), cur_text)
            }
        };

        let (diff_text, added_lines, removed_lines) =
            unified_diff(&old_label, &old_text, &new_label, &new_text, 3);

        Ok(SnapshotDiff {
            snapshot_id: old_snap.id,
            rel_path: old_snap.rel_path,
            old_label,
            new_label,
            unified_diff: diff_text,
            added_lines,
            removed_lines,
        })
    }

    /// Restore one note and retain the previous path for callers that track open tabs.
    pub fn restore_snapshot_with_move(
        &mut self,
        snapshot_id: &str,
        actor: &str,
    ) -> Result<(NoteDetail, Option<String>), EngineError> {
        let plan = self.plan_restore(snapshot_id)?;
        let previous = plan.moved().then(|| plan.source.clone());
        // A move needs an inverse path record even for an individual snapshot.
        let group = previous.as_ref().map(|_| new_batch_group_id());
        self.back_up_restore(&plan, actor, group.as_deref())?;
        self.apply_restore(&plan)?;
        Ok((self.read_note(&plan.snapshot.rel_path)?, previous))
    }

    /// Restore one note, preserving a snapshot of any changed contents.
    pub fn restore_snapshot(
        &mut self,
        snapshot_id: &str,
        actor: &str,
    ) -> Result<NoteDetail, EngineError> {
        self.restore_snapshot_with_move(snapshot_id, actor)
            .map(|(note, _)| note)
    }

    /// Resolve both sides before any destructive change. A path-only note loses
    /// its old key on rename, so consult the recorded move even for single undo.
    fn plan_restore(&mut self, id: &str) -> Result<RestorePlan, EngineError> {
        let (snapshot, content) = self.snapshots.read_content(&self.index, id)?;
        let target = &snapshot.rel_path;
        crate::ulid::normalize_note_path(target)?;
        let target_abs = resolve_path_within_root(&self.kb_root, target)?;
        let mut source = None;
        if let Some(group) = &snapshot.batch_group_id {
            source = self.index.conn().query_row(
                "SELECT new_rel_path FROM snapshot_batch_moves WHERE batch_group_id = ?1 AND old_rel_path = ?2",
                rusqlite::params![group, target], |row| row.get::<_, String>(0),
            ).optional()?;
        }
        if let Some(location) = self.index.get_note_summary_by_key(&snapshot.note_key)?
            && location.rel_path != *target
        {
            // Stable IDs can survive several subsequent renames. Never remove
            // a different note now occupying an intermediate destination.
            source = Some(location.rel_path);
        }
        let source = source.unwrap_or_else(|| target.clone());
        if source != *target && target_abs.try_exists()? {
            return Err(EngineError::AlreadyExists(target.clone()));
        }
        let source_abs = resolve_path_within_root(&self.kb_root, &source)?;
        let current = if source_abs.try_exists()? {
            let (summary, text) = self.checked_note(&source_abs, &source, None, None)?;
            if !snapshot.note_key.starts_with("path:") && summary.note_key != snapshot.note_key {
                return Err(EngineError::AlreadyExists(source));
            }
            Some((summary, text))
        } else {
            None
        };
        Ok(RestorePlan {
            snapshot,
            content,
            source,
            current,
        })
    }

    fn back_up_restore(
        &self,
        plan: &RestorePlan,
        actor: &str,
        group: Option<&str>,
    ) -> Result<(), EngineError> {
        let Some((summary, content)) = &plan.current else {
            return Ok(());
        };
        if !plan.moved() && *content == plan.content {
            return Ok(());
        }
        self.snapshots.capture(
            &self.index,
            &summary.note_key,
            &plan.source,
            summary.revision,
            SnapshotReason::Manual,
            if actor.is_empty() {
                "user_desktop"
            } else {
                actor
            },
            group,
            content,
        )?;
        if plan.moved()
            && let Some(group) = group
        {
            self.index.conn().execute(
                "INSERT INTO snapshot_batch_moves (batch_group_id, old_rel_path, new_rel_path) VALUES (?1, ?2, ?3)",
                rusqlite::params![group, plan.source, plan.snapshot.rel_path],
            )?;
        }
        Ok(())
    }

    fn apply_restore(&mut self, plan: &RestorePlan) -> Result<(), EngineError> {
        let target = &plan.snapshot.rel_path;
        let abs = resolve_path_within_root(&self.kb_root, target)?;
        let source = resolve_path_within_root(&self.kb_root, &plan.source)?;
        let mut revision = plan.snapshot.revision;
        atomic_write_like(&abs, &source, plan.content.as_bytes(), || {
            if (plan.moved() || plan.current.is_none()) && abs.try_exists()? {
                return Err(EngineError::AlreadyExists(target.clone()));
            }
            if let Some((summary, content)) = &plan.current {
                self.verify_original(summary, content)?;
                revision = revision.max(summary.revision);
            }
            Ok(())
        })?;
        // The new file has been written successfully. Only now retire the
        // moved copy, and only if it still contains the bytes we backed up.
        if plan.moved() {
            if let Some((summary, content)) = &plan.current {
                self.verify_original(summary, content)?;
                fs::remove_file(&source)?;
            }
            self.index.remove_note_by_path(&plan.source)?;
            self.index.move_bookmark(&plan.source, target)?;
        }
        if let Some(updated) =
            self.index
                .reindex_single_file(&self.kb_root, target, Some(revision + 1))?
        {
            self.index
                .retarget_history(&plan.snapshot.note_key, &updated.note_key)?;
        }
        Ok(())
    }

    /// Preflight the entire group, capture its current contents, then restore
    /// the moved note and refactored backlinks under their original paths.
    pub fn rollback_batch(
        &mut self,
        batch_group_id: &str,
        actor: &str,
    ) -> Result<BatchRollbackResult, EngineError> {
        let snaps = self.snapshots.list_for_batch(&self.index, batch_group_id)?;
        if snaps.is_empty() {
            return Err(EngineError::NotFound(format!(
                "batch snapshot group {batch_group_id}"
            )));
        }
        let plans = snaps
            .iter()
            .map(|snap| self.plan_restore(&snap.id))
            .collect::<Result<Vec<_>, _>>()?;
        // Only advertise a reversible backup if every original exists. A
        // create/delete batch also needs its host-side file manifest.
        let backup_batch_group_id = (plans
            .iter()
            .all(|plan| plan.current.is_some() && plan.snapshot.revision > 0)
            && plans.iter().any(|plan| {
                plan.moved()
                    || plan
                        .current
                        .as_ref()
                        .is_some_and(|(_, text)| *text != plan.content)
            }))
        .then(new_batch_group_id);
        for plan in &plans {
            self.back_up_restore(plan, actor, backup_batch_group_id.as_deref())?;
        }

        let mut restored_paths = Vec::with_capacity(plans.len());
        let mut removed_paths = Vec::new();
        let mut reversed_moves = Vec::new();
        for plan in plans {
            self.apply_restore(&plan)?;
            if plan.moved() {
                removed_paths.push(plan.source.clone());
                reversed_moves.push((plan.source, plan.snapshot.rel_path.clone()));
            }
            restored_paths.push(plan.snapshot.rel_path);
        }
        let manifest = self.manifest()?;
        self.index.reindex_all(&self.kb_root, &manifest, false)?;

        Ok(BatchRollbackResult {
            batch_group_id: batch_group_id.to_string(),
            restored_paths,
            removed_paths,
            reversed_moves,
            backup_batch_group_id,
        })
    }

    // -----------------------------------------------------------------------
    // Search, Links, Graph, Types, Views
    // -----------------------------------------------------------------------

    pub fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, EngineError> {
        DeterministicSearchProvider.search(&self.index, query)
    }

    pub fn search_with(
        &self,
        provider: &dyn SearchProvider,
        query: &SearchQuery,
    ) -> Result<Vec<SearchHit>, EngineError> {
        provider.search(&self.index, query)
    }

    pub fn backlinks(&self, rel_path_or_key: &str) -> Result<Vec<BacklinkItem>, EngineError> {
        let key = self.resolve_note_key(rel_path_or_key)?;
        query_backlinks(&self.index, &self.kb_root, &key)
    }

    pub fn outlinks(&self, rel_path_or_key: &str) -> Result<Vec<OutlinkItem>, EngineError> {
        let key = self.resolve_note_key(rel_path_or_key)?;
        query_outlinks(&self.index, &key)
    }

    pub fn local_graph(
        &self,
        rel_path_or_key: &str,
        depth: u8,
        include_ghosts: bool,
    ) -> Result<GraphResult, EngineError> {
        let key = self.resolve_note_key(rel_path_or_key)?;
        query_local_graph(&self.index, &key, depth, include_ghosts)
    }

    pub fn global_graph(
        &self,
        include_ghosts: bool,
        filter_folder: Option<&str>,
        filter_tag: Option<&str>,
    ) -> Result<GraphResult, EngineError> {
        query_global_graph(&self.index, include_ghosts, filter_folder, filter_tag)
    }

    pub fn list_types(&self) -> Result<Vec<NoteTypeSchema>, EngineError> {
        MetaStore::list_types(&self.kb_root)
    }

    pub fn upsert_type(&mut self, schema: &NoteTypeSchema) -> Result<(), EngineError> {
        MetaStore::upsert_type(&self.kb_root, &self.fallback_name, schema)?;
        self.index.refresh_all_diagnostics(&self.kb_root)
    }

    pub fn delete_type(&mut self, slug: &str) -> Result<bool, EngineError> {
        let deleted = MetaStore::delete_type(&self.kb_root, slug)?;
        if deleted {
            self.index.refresh_all_diagnostics(&self.kb_root)?;
        }
        Ok(deleted)
    }

    pub fn list_views(&self) -> Result<Vec<DataViewDef>, EngineError> {
        MetaStore::list_views(&self.kb_root)
    }

    pub fn upsert_view(&self, view: &DataViewDef) -> Result<(), EngineError> {
        MetaStore::upsert_view(&self.kb_root, &self.fallback_name, view)
    }

    pub fn delete_view(&self, slug: &str) -> Result<bool, EngineError> {
        MetaStore::delete_view(&self.kb_root, slug)
    }

    /// Executes a saved view by `slug`.
    pub fn query_saved_view(
        &self,
        slug: &str,
        options: &ViewQueryOptions,
    ) -> Result<ViewQueryResult, EngineError> {
        let view = MetaStore::read_view(&self.kb_root, slug)?
            .ok_or_else(|| EngineError::NotFound(format!("data view '{slug}'")))?;
        self.query_ad_hoc_view(&view, options)
    }

    /// Executes an ad-hoc `DataViewDef` query (used by both UI previews and MCP `kb_query_view`).
    pub fn query_ad_hoc_view(
        &self,
        view: &DataViewDef,
        options: &ViewQueryOptions,
    ) -> Result<ViewQueryResult, EngineError> {
        let schemas = MetaStore::list_types(&self.kb_root)?;
        execute_data_view(&self.index, view, &schemas, options)
    }

    // -----------------------------------------------------------------------
    // Templates, Daily Notes, Bookmarks & Assets
    // -----------------------------------------------------------------------

    pub fn list_templates(&self) -> Result<Vec<TemplateDef>, EngineError> {
        MetaStore::list_templates(&self.kb_root)
    }

    pub fn read_template(&self, slug: &str) -> Result<Option<TemplateDef>, EngineError> {
        MetaStore::read_template(&self.kb_root, slug)
    }

    pub fn upsert_template(&self, slug: &str, content: &str) -> Result<TemplateDef, EngineError> {
        MetaStore::upsert_template(&self.kb_root, &self.fallback_name, slug, content)
    }

    pub fn delete_template(&self, slug: &str) -> Result<bool, EngineError> {
        MetaStore::delete_template(&self.kb_root, slug)
    }

    /// Applies template `slug` with variable substitution and writes the resulting note at
    /// `target_rel_path`.
    pub fn apply_template(
        &mut self,
        slug: &str,
        target_rel_path: &str,
        vars: &TemplateVars,
        actor: &str,
    ) -> Result<NoteDetail, EngineError> {
        let tpl = MetaStore::read_template(&self.kb_root, slug)?
            .ok_or_else(|| EngineError::NotFound(format!("template '{slug}'")))?;
        let rendered = render_template(&tpl.content, vars);
        self.create_note(CreateNoteRequest {
            rel_path: target_rel_path.to_string(),
            content: rendered,
            note_type: None,
            properties: None,
            actor: actor.to_string(),
        })
    }

    /// Opens today's (or `date`'s) daily note per `manifest.dailyNotes`, creating it from the
    /// configured template (or a clean default heading) if it does not yet exist.
    pub fn open_daily_note(
        &mut self,
        date: Option<NaiveDate>,
        project: Option<&str>,
        actor: &str,
    ) -> Result<DailyNoteResult, EngineError> {
        let manifest = self.manifest()?;
        if !manifest.daily_notes.enabled {
            return Err(EngineError::InvalidQuery(
                "此知识库未启用每日日记，请在写作设置中开启。".into(),
            ));
        }
        let target_date = date.unwrap_or_else(|| Local::now().date_naive());
        let vars = TemplateVars {
            title: Some(target_date.format("%Y-%m-%d").to_string()),
            project: project.map(str::to_string),
            date: Some(target_date),
            time: None,
        };
        let pattern_rel = render_template(&manifest.daily_notes.filename_pattern, &vars);
        let dir = normalize_folder_prefix(&manifest.daily_notes.dir)?;
        let rel_path = if dir.is_empty() {
            crate::ulid::normalize_note_path(&pattern_rel)?
        } else {
            crate::ulid::normalize_note_path(&format!("{dir}/{pattern_rel}"))?
        };

        let abs = resolve_path_within_root(&self.kb_root, &rel_path)?;
        if abs.is_file() {
            let note = self.read_note(&rel_path)?;
            return Ok(DailyNoteResult {
                created: false,
                note,
            });
        }

        let content = if let Some(tpl_slug) = manifest.daily_notes.template.as_deref()
            && let Some(tpl) = MetaStore::read_template(&self.kb_root, tpl_slug)?
        {
            render_template(&tpl.content, &vars)
        } else {
            // Filename stem IS the inline title (Spec §3.2); do not inject a duplicate `# YYYY-MM-DD`.
            String::new()
        };

        let note = self.create_note(CreateNoteRequest {
            rel_path,
            content,
            note_type: None,
            properties: None,
            actor: actor.to_string(),
        })?;
        Ok(DailyNoteResult {
            created: true,
            note,
        })
    }

    pub fn list_bookmarks(&self) -> Result<Vec<String>, EngineError> {
        self.index.list_bookmarks()
    }

    pub fn set_bookmarks(&mut self, rel_paths: &[String]) -> Result<Vec<String>, EngineError> {
        self.index.set_bookmarks(rel_paths)
    }

    /// Writes a binary asset safely within `kb_root` and updates the `assets` index table.
    pub fn write_asset_bytes(
        &mut self,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<AssetRecord, EngineError> {
        let clean = normalize_user_rel_path(rel_path)?;
        if clean.to_ascii_lowercase().ends_with(".md") {
            return Err(EngineError::InvalidPath {
                path: clean,
                reason: "附件不能覆盖 Markdown 笔记".into(),
            });
        }
        let abs = resolve_path_within_root(&self.kb_root, &clean)?;
        if abs.try_exists()? {
            if fs::read(&abs)? != bytes {
                return Err(EngineError::AlreadyExists(clean));
            }
        } else {
            crate::meta::atomic_create(&abs, bytes, &clean)?;
        }
        let sha = sha256_hex(bytes);
        let mime = guess_mime_type(&clean).to_string();
        let meta = fs::metadata(&abs)?;
        let mtime_ms = crate::index::system_time_to_ms(meta.modified().ok());
        let byte_size = bytes.len() as i64;
        self.index.conn().execute(
            "INSERT INTO assets (rel_path, mime_type, byte_size, sha256, mtime_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(rel_path) DO UPDATE SET
               mime_type = excluded.mime_type,
               byte_size = excluded.byte_size,
               sha256 = excluded.sha256,
               mtime_ms = excluded.mtime_ms",
            rusqlite::params![clean, mime, byte_size, sha, mtime_ms],
        )?;
        Ok(AssetRecord {
            rel_path: clean,
            mime_type: mime,
            byte_size,
            sha256: sha,
            mtime_ms,
        })
    }

    /// Reads an asset's bytes safely within `kb_root` alongside its sha256 and mime type.
    pub fn read_asset_bytes(&self, rel_path: &str) -> Result<(Vec<u8>, AssetRecord), EngineError> {
        let clean = normalize_user_rel_path(rel_path)?;
        let abs = resolve_path_within_root(&self.kb_root, &clean)?;
        if !abs.is_file() {
            return Err(EngineError::NotFound(format!("asset '{clean}'")));
        }
        let bytes = fs::read(&abs)?;
        let meta = fs::metadata(&abs)?;
        let rec = AssetRecord {
            rel_path: clean.clone(),
            mime_type: guess_mime_type(&clean).to_string(),
            byte_size: bytes.len() as i64,
            sha256: sha256_hex(&bytes),
            mtime_ms: crate::index::system_time_to_ms(meta.modified().ok()),
        };
        Ok((bytes, rec))
    }

    /// Resolves a `rel_path`, `note_id`, or `note_key` to a canonical `note_key`.
    pub fn resolve_note_key(&self, rel_path_or_key: &str) -> Result<String, EngineError> {
        if let Some(s) = self.index.get_note_summary_by_key(rel_path_or_key)? {
            return Ok(s.note_key);
        }
        if let Ok(clean) = normalize_user_rel_path(rel_path_or_key)
            && let Some(s) = self.index.get_note_summary_by_path(&clean)?
        {
            return Ok(s.note_key);
        }
        Err(EngineError::NoteNotFound(rel_path_or_key.to_string()))
    }

    fn resolve_note_rel_path(&self, rel_path_or_key: &str) -> Result<String, EngineError> {
        if let Some(s) = self.index.get_note_summary_by_key(rel_path_or_key)? {
            return normalize_user_rel_path(&s.rel_path);
        }
        normalize_user_rel_path(rel_path_or_key)
    }

    /// Returns parent folder for convenience when creating sibling files.
    pub fn folder_of(rel_path: &str) -> String {
        folder_of_rel_path(rel_path)
    }
}

/// Substitutes template variables (`{{YYYY}}`, `{{MM}}`, `{{DD}}`, `{{date}}`, `{{time}}`,
/// `{{title}}`, `{{project}}`).
pub fn render_template(template: &str, vars: &TemplateVars) -> String {
    let now_local = Local::now();
    let date = vars.date.unwrap_or_else(|| now_local.date_naive());
    let yyyy = date.format("%Y").to_string();
    let mm = date.format("%m").to_string();
    let dd = date.format("%d").to_string();
    let date_str = date.format("%Y-%m-%d").to_string();
    let time_str = vars
        .time
        .clone()
        .unwrap_or_else(|| now_local.format("%H:%M").to_string());
    let title_str = vars.title.as_deref().unwrap_or("");
    let project_str = vars.project.as_deref().unwrap_or("");

    template
        .replace("{{YYYY}}", &yyyy)
        .replace("{{MM}}", &mm)
        .replace("{{DD}}", &dd)
        .replace("{{date}}", &date_str)
        .replace("{{time}}", &time_str)
        .replace("{{title}}", title_str)
        .replace("{{project}}", project_str)
}
