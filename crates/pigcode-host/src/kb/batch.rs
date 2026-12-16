//! Slice 6 Knowledge Base write preview, unified Markdown/JSON diff generation, mandatory
//! pre-write snapshot capture (`AgentWrite` / `RenameRefactor` / `PreDelete`), atomic
//! `batch_group_id` execution, and 1-click batch rollback (including newly created notes and
//! `.pigcode-kb/{types,views}` schema changes).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::Utc;
use pigcode_kb::{
    BlockKind, CreateNoteRequest, EngineError, KbEngine, MetaStore, SnapshotReason, SnapshotStore,
    UpdateNoteRequest, YamlFrontmatter, new_note_id, new_snapshot_id, parse_body_blocks,
    resolve_path_within_root, unified_diff, validate_note_properties, validate_slug,
};
use pigcode_protocol::kb::{
    KbDataView, KbId, KbNoteChangeKind, KbNoteSummary, KbNoteType, KbPropertyDiagnostic,
    KbSchemaChangeKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::convert::{
    data_view_from_wire, diagnostic_to_wire, note_summary_to_wire, note_type_from_wire,
};
use super::manager::KbManagerError;
use super::path::{is_reserved_internal_rel_path, resolve_confined_path};
use super::watcher::sha256_hex;

/// Maximum number of operations allowed in an `auto_write` `kb_propose_batch` without forced
/// human approval (`research/knowledge-base.md` §6.2).
pub const KB_AUTO_WRITE_MAX_BATCH_OPS: usize = 5;

/// Maximum number of referencing backlinks allowed in an `auto_write` `kb_rename_note` without
/// forced human approval (`research/knowledge-base.md` §6.2).
pub const KB_AUTO_WRITE_MAX_RENAME_BACKLINKS: usize = 5;

/// Filename stored inside `<data_dir>/snapshots/<sanitized_bg>/` to roll back newly created
/// notes, nested rename refactors, and `.pigcode-kb/` schema mutations made inside a
/// `kb_propose_batch` transaction using only public `pigcode_kb` APIs.
const BATCH_MANIFEST_FILENAME: &str = "batch_manifest.json";

/// How a targeted heading section edit modifies an existing note body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionEditMode {
    #[default]
    Replace,
    Append,
}

/// Targeted Markdown `#heading` section edit specification for `kb_write_note` / `kb_propose_batch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SectionEdit {
    pub heading: String,
    pub content: String,
    #[serde(default)]
    pub mode: SectionEditMode,
}

/// Structured note create/update request shared by `kb_write_note` and `kb_propose_batch`.
#[derive(Debug, Clone, Default)]
pub struct KbWriteNoteInput {
    pub rel_path: String,
    pub content: Option<String>,
    pub body: Option<String>,
    pub section: Option<SectionEdit>,
    pub title: Option<String>,
    pub note_type: Option<String>,
    pub properties_patch: Option<Map<String, Value>>,
    pub tags: Option<Vec<String>>,
    pub aliases: Option<Vec<String>>,
    pub base_revision: Option<u64>,
    /// When `true`, `execute_write_note_on_engine` rejects if the target note already exists
    /// (TOCTOU guard pinned when an approval preview saw a `create_note` for an absent path).
    pub require_absent: bool,
}

/// Atomic operation inside `kb_propose_batch`.
#[derive(Debug, Clone)]
pub enum KbBatchOp {
    CreateNote(KbWriteNoteInput),
    UpdateNote(KbWriteNoteInput),
    PatchProperties {
        rel_path: String,
        note_type: Option<String>,
        properties_patch: Map<String, Value>,
        base_revision: Option<u64>,
    },
    RenameNote {
        from_rel_path: String,
        to_rel_path: String,
        base_revision: Option<u64>,
        update_links: Option<bool>,
        /// Pinned from the preview, never read from caller-supplied arguments.
        reviewed_paths: Option<Vec<String>>,
    },
    DeleteNote {
        rel_path: String,
        base_revision: Option<u64>,
    },
    UpsertType {
        note_type: KbNoteType,
        expected_prev_sha256: Option<String>,
    },
    DeleteType {
        slug: String,
        expected_prev_sha256: Option<String>,
    },
    UpsertView {
        view: KbDataView,
        expected_prev_sha256: Option<String>,
    },
    DeleteView {
        slug: String,
        expected_prev_sha256: Option<String>,
    },
}

impl KbBatchOp {
    #[must_use]
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::CreateNote(_) => "create_note",
            Self::UpdateNote(_) => "update_note",
            Self::PatchProperties { .. } => "patch_properties",
            Self::RenameNote { .. } => "rename_note",
            Self::DeleteNote { .. } => "delete_note",
            Self::UpsertType { .. } => "upsert_type",
            Self::DeleteType { .. } => "delete_type",
            Self::UpsertView { .. } => "upsert_view",
            Self::DeleteView { .. } => "delete_view",
        }
    }

    #[must_use]
    pub const fn is_delete(&self) -> bool {
        matches!(
            self,
            Self::DeleteNote { .. } | Self::DeleteType { .. } | Self::DeleteView { .. }
        )
    }

    #[must_use]
    pub const fn is_schema(&self) -> bool {
        matches!(
            self,
            Self::UpsertType { .. }
                | Self::DeleteType { .. }
                | Self::UpsertView { .. }
                | Self::DeleteView { .. }
        )
    }

    #[must_use]
    pub fn display_rel_path(&self) -> String {
        match self {
            Self::CreateNote(w) | Self::UpdateNote(w) => w.rel_path.clone(),
            Self::PatchProperties { rel_path, .. } | Self::DeleteNote { rel_path, .. } => {
                rel_path.clone()
            }
            Self::RenameNote { from_rel_path, .. } => from_rel_path.clone(),
            Self::UpsertType { note_type, .. } => {
                format!(".pigcode-kb/types/{}.json", note_type.slug)
            }
            Self::DeleteType { slug, .. } => format!(".pigcode-kb/types/{slug}.json"),
            Self::UpsertView { view, .. } => format!(".pigcode-kb/views/{}.json", view.slug),
            Self::DeleteView { slug, .. } => format!(".pigcode-kb/views/{slug}.json"),
        }
    }

    #[must_use]
    pub fn target_rel_path(&self) -> Option<String> {
        match self {
            Self::RenameNote { to_rel_path, .. } => Some(to_rel_path.clone()),
            _ => None,
        }
    }
}

/// Canonical per-operation preview item embedded in `ApprovalPayload::input.items`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbDiffPreviewItem {
    pub index: usize,
    pub op: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_slug: Option<String>,
    pub high_risk: bool,
    pub affected_backlinks: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_paths: Vec<String>,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff: String,
    #[serde(default)]
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    /// Internal TOCTOU guard: note revision observed during preview (not serialized to approval UI).
    #[serde(skip)]
    pub observed_revision: Option<u64>,
    /// Internal TOCTOU guard: SHA-256 of existing schema JSON observed during preview (`""` if absent).
    #[serde(skip)]
    pub observed_schema_sha256: Option<String>,
}

/// Per-operation execution outcome returned by `kb_propose_batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbBatchOpResult {
    pub index: usize,
    pub op: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<KbNoteSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_backlinks: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<KbPropertyDiagnostic>,
}

/// Side effects recorded during a batch or single write so `KnowledgeBaseManager` can suppress
/// filesystem watcher echo and broadcast `HostEvent::KbNoteChanged` / `HostEvent::KbSchemaChanged`.
#[derive(Debug, Clone, Default)]
pub struct BatchSideEffects {
    pub suppress_write_shas: Vec<(String, String)>,
    pub suppress_write_bytes: Vec<(String, Vec<u8>)>,
    pub suppress_deletes: Vec<String>,
    pub note_events: Vec<NoteChangeRecord>,
    pub schema_events: Vec<SchemaChangeRecord>,
}

#[derive(Debug, Clone)]
pub struct NoteChangeRecord {
    pub note_key: String,
    pub rel_path: String,
    pub previous_rel_path: Option<String>,
    pub revision: u64,
    pub kind: KbNoteChangeKind,
}

#[derive(Debug, Clone)]
pub struct SchemaChangeRecord {
    pub kind: KbSchemaChangeKind,
    pub slug: Option<String>,
    pub removed: bool,
}

/// Complete result of executing a single `kb_write_note` call.
#[derive(Debug, Clone)]
pub struct SingleWriteOutcome {
    pub op: String,
    pub note: KbNoteSummary,
    pub revision: u64,
    pub snapshot_id: Option<String>,
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    pub content_sha256: String,
    pub kind: KbNoteChangeKind,
}

/// Complete result of executing an atomic `kb_propose_batch` call.
#[derive(Debug, Clone)]
pub struct BatchExecutionOutcome {
    pub batch_group_id: String,
    pub results: Vec<KbBatchOpResult>,
    pub side_effects: BatchSideEffects,
}

/// Persisted schema pre-state backup enabling 1-click rollback of schema ops inside a batch
/// or standalone `kb_upsert_schema`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaBackupEntry {
    pub kind: String,
    pub slug: String,
    pub rel_path: String,
    pub previous_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchRollbackManifest {
    pub batch_group_id: String,
    #[serde(default)]
    pub created_paths: Vec<String>,
    #[serde(default)]
    pub child_batch_group_ids: Vec<String>,
    #[serde(default)]
    pub schema_backups: Vec<SchemaBackupEntry>,
    /// Only files whose rollback would overwrite/delete the current version
    /// without first taking a restorable note snapshot. None means absent.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub written_files: BTreeMap<String, Option<String>>,
}

/// Outcome of rolling back a `batch_group_id` (notes, created files, moves, and schemas).
#[derive(Debug, Default)]
pub struct ExtendedBatchRollback {
    pub backup_batch_group_id: Option<String>,
    pub restored_notes: Vec<(String, String, u64, String)>,
    pub removed_created_notes: Vec<(String, String, u64)>,
    pub removed_moved_paths: Vec<String>,
    pub reversed_moves: Vec<(String, String)>,
    pub restored_schemas: Vec<SchemaRollbackRecord>,
}

#[derive(Debug, Clone)]
pub struct SchemaRollbackRecord {
    pub kind: KbSchemaChangeKind,
    pub slug: String,
    pub rel_path: String,
    pub removed: bool,
    pub restored_bytes: Option<Vec<u8>>,
}

// ---------------------------------------------------------------------------
// Section & Frontmatter Content Helpers (Pure / Zero-Side-Effect)
// ---------------------------------------------------------------------------

/// Replaces or appends to a Markdown `#heading` section in `existing_body`.
/// If the target heading does not exist yet, appends a new `## <heading>` section at the end.
#[must_use]
pub fn apply_section_edit(existing_body: &str, section: &SectionEdit) -> String {
    let blocks = parse_body_blocks(existing_body);
    let target_heading = section
        .heading
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_lowercase();

    let mut start_idx = None;
    let mut start_level = 0u8;
    for (idx, block) in blocks.iter().enumerate() {
        if let BlockKind::Heading {
            level,
            marker_range,
        } = &block.kind
        {
            let text = block.raw[marker_range.end..].trim();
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

    let replacement_trimmed = section.content.trim_matches('\n');
    let Some(start) = start_idx else {
        let heading_label = section.heading.trim().trim_start_matches('#').trim();
        let mut out = existing_body.trim_end_matches('\n').to_owned();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if replacement_trimmed.starts_with('#') {
            out.push_str(replacement_trimmed);
        } else {
            out.push_str("## ");
            out.push_str(heading_label);
            if !replacement_trimmed.is_empty() {
                out.push_str("\n\n");
                out.push_str(replacement_trimmed);
            }
        }
        out.push('\n');
        return out;
    };

    let mut end = blocks.len();
    for (idx, block) in blocks.iter().enumerate().skip(start + 1) {
        if let BlockKind::Heading { level, .. } = &block.kind
            && *level <= start_level
        {
            end = idx;
            break;
        }
    }

    let mut out_parts: Vec<String> = Vec::with_capacity(blocks.len() + 2);
    for b in &blocks[..start] {
        out_parts.push(b.raw.clone());
    }

    match section.mode {
        SectionEditMode::Replace => {
            if replacement_trimmed.starts_with('#') {
                out_parts.push(replacement_trimmed.to_owned());
            } else {
                out_parts.push(blocks[start].raw.clone());
                if !replacement_trimmed.is_empty() {
                    out_parts.push(String::new());
                    out_parts.push(replacement_trimmed.to_owned());
                }
            }
        }
        SectionEditMode::Append => {
            for b in &blocks[start..end] {
                out_parts.push(b.raw.clone());
            }
            if !replacement_trimmed.is_empty() {
                if !out_parts.last().is_some_and(String::is_empty) {
                    out_parts.push(String::new());
                }
                out_parts.push(replacement_trimmed.to_owned());
            }
        }
    }

    for b in &blocks[end..] {
        out_parts.push(b.raw.clone());
    }

    let mut joined = out_parts.join("\n");
    if !joined.ends_with('\n') {
        joined.push('\n');
    }
    joined
}

fn build_combined_properties_patch(
    input: &KbWriteNoteInput,
    _is_create: bool,
) -> Option<Map<String, Value>> {
    let mut map: Map<String, Value> = input.properties_patch.clone().unwrap_or_default();
    if let Some(ref nt) = input.note_type {
        map.insert("type".to_owned(), Value::String(nt.clone()));
    }
    // Filename stem IS the canonical title (Spec §3.2); never inject redundant YAML `title:`.
    if let Some(ref tags) = input.tags {
        map.insert(
            "tags".to_owned(),
            Value::Array(tags.iter().cloned().map(Value::String).collect()),
        );
    }
    if let Some(ref aliases) = input.aliases {
        map.insert(
            "aliases".to_owned(),
            Value::Array(aliases.iter().cloned().map(Value::String).collect()),
        );
    }
    (!map.is_empty()).then_some(map)
}

/// Computes the prospective Markdown content of a create/update op WITHOUT touching disk,
/// along with soft Schema validation diagnostics.
fn simulate_note_write(
    engine: &KbEngine,
    existing_content: Option<&str>,
    input: &KbWriteNoteInput,
    preview_id_hint: Option<&str>,
) -> (String, Vec<KbPropertyDiagnostic>) {
    let is_create = existing_content.is_none();
    let current = existing_content.unwrap_or("");

    let mut working = if let Some(ref full) = input.content {
        full.clone()
    } else if let Some(ref new_body) = input.body {
        if is_create {
            new_body.clone()
        } else {
            let (fm_opt, sep, _old_body) = YamlFrontmatter::split_markdown(current);
            YamlFrontmatter::compose_markdown(fm_opt.as_ref(), &sep, new_body)
        }
    } else if let Some(ref section) = input.section {
        let (fm_opt, sep, old_body) = YamlFrontmatter::split_markdown(current);
        let updated_body = apply_section_edit(old_body, section);
        YamlFrontmatter::compose_markdown(fm_opt.as_ref(), &sep, &updated_body)
    } else {
        current.to_owned()
    };

    if let Some(patch) = build_combined_properties_patch(input, is_create) {
        let (fm_opt, sep, body) = YamlFrontmatter::split_markdown(&working);
        let mut fm = fm_opt.unwrap_or_else(YamlFrontmatter::new);
        let now = Utc::now().to_rfc3339();
        if let Some(id_val) = preview_id_hint {
            fm.ensure_id(id_val);
        } else {
            fm.ensure_id(&new_note_id());
        }
        fm.apply_patch(&patch, !is_create);
        if is_create && fm.created_at().is_none() {
            fm.set("created_at", Value::String(now.clone()));
        }
        if !is_create || fm.updated_at().is_none() {
            fm.set("updated_at", Value::String(now));
        }
        let sep = if sep.is_empty() && !body.is_empty() {
            "\n".to_owned()
        } else {
            sep
        };
        working = YamlFrontmatter::compose_markdown(Some(&fm), &sep, body);
    }

    let diagnostics = compute_soft_diagnostics(engine, &working);
    (working, diagnostics)
}

fn compute_soft_diagnostics(engine: &KbEngine, markdown: &str) -> Vec<KbPropertyDiagnostic> {
    let (fm_opt, _, _) = YamlFrontmatter::split_markdown(markdown);
    let Some(ref fm) = fm_opt else {
        return Vec::new();
    };
    let Some(note_type_slug) = fm.note_type() else {
        return Vec::new();
    };
    let Ok(types) = engine.list_types() else {
        return Vec::new();
    };
    let Some(schema) = types.into_iter().find(|t| t.slug == note_type_slug) else {
        return Vec::new();
    };
    let raw = validate_note_properties(Some(fm), &schema, |target| {
        engine.resolve_note_key(target).is_ok()
    });
    let fm_map = fm.to_json_map();
    raw.iter()
        .map(|d| diagnostic_to_wire(d, Some(&fm_map)))
        .collect()
}

fn validate_confined_note_path(kb_root: &Path, rel_path: &str) -> Result<String, KbManagerError> {
    let (clean, _) = resolve_confined_path(kb_root, rel_path)?;
    if is_reserved_internal_rel_path(&clean) {
        return Err(KbManagerError::Forbidden(format!(
            "cannot modify reserved metadata file `{clean}` via note tool"
        )));
    }
    if !clean.to_ascii_lowercase().ends_with(".md") {
        return Err(KbManagerError::InvalidParams(format!(
            "note path `{clean}` must end with `.md`"
        )));
    }
    Ok(clean)
}

fn check_base_revision(
    kb_id: &KbId,
    engine: &mut KbEngine,
    clean_rel: &str,
    base_revision: Option<u64>,
) -> Result<(String, i64, String), KbManagerError> {
    let abs = resolve_path_within_root(engine.kb_root(), clean_rel)
        .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;
    if !abs.is_file() {
        return Err(KbManagerError::NotFound(format!(
            "note not found: {clean_rel}"
        )));
    }
    if engine
        .index()
        .get_note_summary_by_path(clean_rel)
        .map_err(|e| KbManagerError::Internal(e.to_string()))?
        .is_none()
    {
        engine
            .reindex_file(clean_rel)
            .map_err(|e| KbManagerError::Internal(e.to_string()))?;
    }
    let summary = engine
        .index()
        .get_note_summary_by_path(clean_rel)
        .map_err(|e| KbManagerError::Internal(e.to_string()))?
        .ok_or_else(|| KbManagerError::NotFound(format!("note not found: {clean_rel}")))?;
    let content = fs::read_to_string(&abs)
        .map_err(|e| KbManagerError::Internal(format!("failed reading `{clean_rel}`: {e}")))?;

    if let Some(expected) = base_revision
        && summary.revision.max(0) as u64 != expected
    {
        return Err(KbManagerError::Conflict {
            message: format!(
                "optimistic concurrency conflict on `{clean_rel}` in `{}` (expected rev {expected}, current rev {})",
                kb_id.0, summary.revision
            ),
            detail: None,
        });
    }

    Ok((summary.note_key, summary.revision, content))
}

fn serialize_pretty_json<T: Serialize>(value: &T) -> Result<String, KbManagerError> {
    let mut s = serde_json::to_string_pretty(value).map_err(|err| {
        KbManagerError::InvalidParams(format!("JSON serialization failed: {err}"))
    })?;
    s.push('\n');
    Ok(s)
}

// ---------------------------------------------------------------------------
// Previews (Zero Disk Mutations)
// ---------------------------------------------------------------------------

/// Previews a standalone `kb_write_note` (create if missing, update if existing).
pub fn preview_write_note_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    input: &KbWriteNoteInput,
) -> Result<KbDiffPreviewItem, KbManagerError> {
    let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
    let abs = resolve_path_within_root(engine.kb_root(), &clean_rel)
        .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;

    if abs.is_file() {
        let (_note_key, rev, existing_content) =
            check_base_revision(kb_id, engine, &clean_rel, input.base_revision)?;
        let (next_content, diagnostics) = simulate_note_write(
            engine,
            Some(&existing_content),
            input,
            Some("<new-note-id>"),
        );
        let (diff, added_lines, removed_lines) = unified_diff(
            &format!("a/{clean_rel}"),
            &existing_content,
            &format!("b/{clean_rel}"),
            &next_content,
            3,
        );
        Ok(KbDiffPreviewItem {
            index: 0,
            op: "update_note".to_owned(),
            rel_path: clean_rel,
            target_rel_path: None,
            schema_kind: None,
            schema_slug: None,
            high_risk: false,
            affected_backlinks: 0,
            affected_paths: Vec::new(),
            added_lines,
            removed_lines,
            diff,
            diagnostics,
            observed_revision: Some(rev.max(0) as u64),
            observed_schema_sha256: None,
        })
    } else {
        if let Some(expected) = input.base_revision {
            return Err(KbManagerError::Conflict {
                message: format!(
                    "baseRevision {expected} specified for non-existent note `{clean_rel}`"
                ),
                detail: None,
            });
        }
        let (next_content, diagnostics) =
            simulate_note_write(engine, None, input, Some("<new-note-id>"));
        let (diff, added_lines, removed_lines) =
            unified_diff("/dev/null", "", &format!("b/{clean_rel}"), &next_content, 3);
        Ok(KbDiffPreviewItem {
            index: 0,
            op: "create_note".to_owned(),
            rel_path: clean_rel,
            target_rel_path: None,
            schema_kind: None,
            schema_slug: None,
            high_risk: false,
            affected_backlinks: 0,
            affected_paths: Vec::new(),
            added_lines,
            removed_lines,
            diff,
            diagnostics,
            observed_revision: None,
            observed_schema_sha256: None,
        })
    }
}

/// Previews a `rename_note` operation (impacted backlinks + high-risk check).
pub fn preview_rename_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    index: usize,
    from_rel_path: &str,
    to_rel_path: &str,
    base_revision: Option<u64>,
    update_links: Option<bool>,
) -> Result<KbDiffPreviewItem, KbManagerError> {
    let from_clean = validate_confined_note_path(engine.kb_root(), from_rel_path)?;
    let to_clean = validate_confined_note_path(engine.kb_root(), to_rel_path)?;
    let (_note_key, rev, _existing) =
        check_base_revision(kb_id, engine, &from_clean, base_revision)?;

    if from_clean != to_clean {
        let to_abs = resolve_path_within_root(engine.kb_root(), &to_clean)
            .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;
        if to_abs.exists() {
            return Err(KbManagerError::Conflict {
                message: format!("destination note already exists: `{to_clean}`"),
                detail: None,
            });
        }
    }

    let path_set = engine
        .rename_impact(&from_clean, &to_clean, update_links)
        .map_err(|err| map_simple_engine_err(kb_id, err))?;
    let affected_backlinks = path_set.len() as u64;
    let changed_links = path_set.values().sum::<usize>();
    let affected_paths: Vec<String> = path_set.keys().cloned().collect();

    let mut diff = format!(
        "--- a/{from_clean}\n+++ b/{to_clean}\n@@ -1,1 +1,1 @@\n-path: {from_clean}\n+path: {to_clean}\n"
    );
    if !path_set.is_empty() {
        diff.push_str(&format!(
            "@@ backlink auto-refactor: {changed_links} link(s) across {} note(s) @@\n",
            path_set.len()
        ));
        for (src, count) in path_set.iter().take(20) {
            diff.push_str(&format!("  {src} ({count} ref)\n"));
        }
        if path_set.len() > 20 {
            diff.push_str(&format!("  ... (+{} more notes)\n", path_set.len() - 20));
        }
    }

    let high_risk = affected_backlinks > KB_AUTO_WRITE_MAX_RENAME_BACKLINKS as u64;
    Ok(KbDiffPreviewItem {
        index,
        op: "rename_note".to_owned(),
        rel_path: from_clean,
        target_rel_path: Some(to_clean),
        schema_kind: None,
        schema_slug: None,
        high_risk,
        affected_backlinks,
        affected_paths,
        added_lines: 1,
        removed_lines: 1,
        diff,
        diagnostics: Vec::new(),
        observed_revision: Some(rev.max(0) as u64),
        observed_schema_sha256: None,
    })
}

/// Previews a `delete_note` operation (soft-delete to trash; ALWAYS high-risk).
pub fn preview_delete_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    index: usize,
    rel_path: &str,
    base_revision: Option<u64>,
) -> Result<KbDiffPreviewItem, KbManagerError> {
    let clean_rel = validate_confined_note_path(engine.kb_root(), rel_path)?;
    let (_note_key, rev, existing_content) =
        check_base_revision(kb_id, engine, &clean_rel, base_revision)?;
    let (diff, added_lines, removed_lines) = unified_diff(
        &format!("a/{clean_rel}"),
        &existing_content,
        "/dev/null",
        "",
        3,
    );
    Ok(KbDiffPreviewItem {
        index,
        op: "delete_note".to_owned(),
        rel_path: clean_rel,
        target_rel_path: None,
        schema_kind: None,
        schema_slug: None,
        high_risk: true,
        affected_backlinks: 0,
        affected_paths: Vec::new(),
        added_lines,
        removed_lines,
        diff,
        diagnostics: Vec::new(),
        observed_revision: Some(rev.max(0) as u64),
        observed_schema_sha256: None,
    })
}

/// Previews a `NoteType` or `DataView` schema upsert/delete (ALWAYS high-risk).
pub fn preview_schema_op_on_engine(
    engine: &KbEngine,
    index: usize,
    op: &KbBatchOp,
) -> Result<KbDiffPreviewItem, KbManagerError> {
    match op {
        KbBatchOp::UpsertType { note_type, .. } => {
            let core = note_type_from_wire(note_type);
            validate_slug(&core.slug)
                .map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/types/{}.json", core.slug);
            let old_text = engine
                .list_types()
                .ok()
                .and_then(|v| v.into_iter().find(|t| t.slug == core.slug))
                .and_then(|existing| serialize_pretty_json(&existing).ok())
                .unwrap_or_default();
            let observed_sha = if old_text.is_empty() {
                String::new()
            } else {
                sha256_hex(old_text.as_bytes())
            };
            let new_text = serialize_pretty_json(&core)?;
            let old_label = if old_text.is_empty() {
                "/dev/null".to_owned()
            } else {
                format!("a/{rel_path}")
            };
            let (diff, added_lines, removed_lines) = unified_diff(
                &old_label,
                &old_text,
                &format!("b/{rel_path}"),
                &new_text,
                3,
            );
            Ok(KbDiffPreviewItem {
                index,
                op: "upsert_type".to_owned(),
                rel_path,
                target_rel_path: None,
                schema_kind: Some("note_type".to_owned()),
                schema_slug: Some(core.slug),
                high_risk: true,
                affected_backlinks: 0,
                affected_paths: Vec::new(),
                added_lines,
                removed_lines,
                diff,
                diagnostics: Vec::new(),
                observed_revision: None,
                observed_schema_sha256: Some(observed_sha),
            })
        }
        KbBatchOp::DeleteType { slug, .. } => {
            validate_slug(slug).map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/types/{slug}.json");
            let existing = engine
                .list_types()
                .map_err(|err| KbManagerError::Internal(err.to_string()))?
                .into_iter()
                .find(|t| t.slug == *slug)
                .ok_or_else(|| KbManagerError::NotFound(format!("note type not found: {slug}")))?;
            let old_text = serialize_pretty_json(&existing)?;
            let observed_sha = sha256_hex(old_text.as_bytes());
            let (diff, added_lines, removed_lines) =
                unified_diff(&format!("a/{rel_path}"), &old_text, "/dev/null", "", 3);
            Ok(KbDiffPreviewItem {
                index,
                op: "delete_type".to_owned(),
                rel_path,
                target_rel_path: None,
                schema_kind: Some("note_type".to_owned()),
                schema_slug: Some(slug.clone()),
                high_risk: true,
                affected_backlinks: 0,
                affected_paths: Vec::new(),
                added_lines,
                removed_lines,
                diff,
                diagnostics: Vec::new(),
                observed_revision: None,
                observed_schema_sha256: Some(observed_sha),
            })
        }
        KbBatchOp::UpsertView { view, .. } => {
            let core = data_view_from_wire(view);
            validate_slug(&core.slug)
                .map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/views/{}.json", core.slug);
            let old_text = engine
                .list_views()
                .ok()
                .and_then(|v| v.into_iter().find(|item| item.slug == core.slug))
                .and_then(|existing| serialize_pretty_json(&existing).ok())
                .unwrap_or_default();
            let observed_sha = if old_text.is_empty() {
                String::new()
            } else {
                sha256_hex(old_text.as_bytes())
            };
            let new_text = serialize_pretty_json(&core)?;
            let old_label = if old_text.is_empty() {
                "/dev/null".to_owned()
            } else {
                format!("a/{rel_path}")
            };
            let (diff, added_lines, removed_lines) = unified_diff(
                &old_label,
                &old_text,
                &format!("b/{rel_path}"),
                &new_text,
                3,
            );
            Ok(KbDiffPreviewItem {
                index,
                op: "upsert_view".to_owned(),
                rel_path,
                target_rel_path: None,
                schema_kind: Some("data_view".to_owned()),
                schema_slug: Some(core.slug),
                high_risk: true,
                affected_backlinks: 0,
                affected_paths: Vec::new(),
                added_lines,
                removed_lines,
                diff,
                diagnostics: Vec::new(),
                observed_revision: None,
                observed_schema_sha256: Some(observed_sha),
            })
        }
        KbBatchOp::DeleteView { slug, .. } => {
            validate_slug(slug).map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/views/{slug}.json");
            let existing = engine
                .list_views()
                .map_err(|err| KbManagerError::Internal(err.to_string()))?
                .into_iter()
                .find(|v| v.slug == *slug)
                .ok_or_else(|| KbManagerError::NotFound(format!("data view not found: {slug}")))?;
            let old_text = serialize_pretty_json(&existing)?;
            let observed_sha = sha256_hex(old_text.as_bytes());
            let (diff, added_lines, removed_lines) =
                unified_diff(&format!("a/{rel_path}"), &old_text, "/dev/null", "", 3);
            Ok(KbDiffPreviewItem {
                index,
                op: "delete_view".to_owned(),
                rel_path,
                target_rel_path: None,
                schema_kind: Some("data_view".to_owned()),
                schema_slug: Some(slug.clone()),
                high_risk: true,
                affected_backlinks: 0,
                affected_paths: Vec::new(),
                added_lines,
                removed_lines,
                diff,
                diagnostics: Vec::new(),
                observed_revision: None,
                observed_schema_sha256: Some(observed_sha),
            })
        }
        _ => Err(KbManagerError::InvalidParams(
            "expected a schema operation".to_owned(),
        )),
    }
}

/// Pre-validates EVERY op in `ops` and generates per-op unified diff previews without mutating disk.
pub fn preview_batch_ops_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    ops: &[KbBatchOp],
) -> Result<Vec<KbDiffPreviewItem>, KbManagerError> {
    if ops.is_empty() {
        return Err(KbManagerError::InvalidParams(
            "ops must contain at least one operation".to_owned(),
        ));
    }

    let mut previews = Vec::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let item = match op {
            KbBatchOp::CreateNote(input) => {
                let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
                let abs = resolve_path_within_root(engine.kb_root(), &clean_rel)
                    .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;
                if abs.exists() {
                    return Err(KbManagerError::Conflict {
                        message: format!(
                            "batch op[{idx}] create_note failed: note already exists `{clean_rel}`"
                        ),
                        detail: None,
                    });
                }
                let (next_content, diagnostics) =
                    simulate_note_write(engine, None, input, Some("<new-note-id>"));
                let (diff, added_lines, removed_lines) =
                    unified_diff("/dev/null", "", &format!("b/{clean_rel}"), &next_content, 3);
                KbDiffPreviewItem {
                    index: idx,
                    op: "create_note".to_owned(),
                    rel_path: clean_rel,
                    target_rel_path: None,
                    schema_kind: None,
                    schema_slug: None,
                    high_risk: false,
                    affected_backlinks: 0,
                    affected_paths: Vec::new(),
                    added_lines,
                    removed_lines,
                    diff,
                    diagnostics,
                    observed_revision: None,
                    observed_schema_sha256: None,
                }
            }
            KbBatchOp::UpdateNote(input) => {
                let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
                let (_note_key, rev, existing_content) =
                    check_base_revision(kb_id, engine, &clean_rel, input.base_revision)?;
                let (next_content, diagnostics) = simulate_note_write(
                    engine,
                    Some(&existing_content),
                    input,
                    Some("<new-note-id>"),
                );
                let (diff, added_lines, removed_lines) = unified_diff(
                    &format!("a/{clean_rel}"),
                    &existing_content,
                    &format!("b/{clean_rel}"),
                    &next_content,
                    3,
                );
                KbDiffPreviewItem {
                    index: idx,
                    op: "update_note".to_owned(),
                    rel_path: clean_rel,
                    target_rel_path: None,
                    schema_kind: None,
                    schema_slug: None,
                    high_risk: false,
                    affected_backlinks: 0,
                    affected_paths: Vec::new(),
                    added_lines,
                    removed_lines,
                    diff,
                    diagnostics,
                    observed_revision: Some(rev.max(0) as u64),
                    observed_schema_sha256: None,
                }
            }
            KbBatchOp::PatchProperties {
                rel_path,
                note_type,
                properties_patch,
                base_revision,
            } => {
                let clean_rel = validate_confined_note_path(engine.kb_root(), rel_path)?;
                let (_note_key, rev, existing_content) =
                    check_base_revision(kb_id, engine, &clean_rel, *base_revision)?;
                let synth = KbWriteNoteInput {
                    rel_path: clean_rel.clone(),
                    note_type: note_type.clone(),
                    properties_patch: Some(properties_patch.clone()),
                    base_revision: *base_revision,
                    ..KbWriteNoteInput::default()
                };
                let (next_content, diagnostics) = simulate_note_write(
                    engine,
                    Some(&existing_content),
                    &synth,
                    Some("<new-note-id>"),
                );
                let (diff, added_lines, removed_lines) = unified_diff(
                    &format!("a/{clean_rel}"),
                    &existing_content,
                    &format!("b/{clean_rel}"),
                    &next_content,
                    3,
                );
                KbDiffPreviewItem {
                    index: idx,
                    op: "patch_properties".to_owned(),
                    rel_path: clean_rel,
                    target_rel_path: None,
                    schema_kind: None,
                    schema_slug: None,
                    high_risk: false,
                    affected_backlinks: 0,
                    affected_paths: Vec::new(),
                    added_lines,
                    removed_lines,
                    diff,
                    diagnostics,
                    observed_revision: Some(rev.max(0) as u64),
                    observed_schema_sha256: None,
                }
            }
            KbBatchOp::RenameNote {
                from_rel_path,
                to_rel_path,
                base_revision,
                update_links,
                ..
            } => preview_rename_on_engine(
                kb_id,
                engine,
                idx,
                from_rel_path,
                to_rel_path,
                *base_revision,
                *update_links,
            )?,
            KbBatchOp::DeleteNote {
                rel_path,
                base_revision,
            } => preview_delete_on_engine(kb_id, engine, idx, rel_path, *base_revision)?,
            KbBatchOp::UpsertType { .. }
            | KbBatchOp::DeleteType { .. }
            | KbBatchOp::UpsertView { .. }
            | KbBatchOp::DeleteView { .. } => preview_schema_op_on_engine(engine, idx, op)?,
        };
        previews.push(item);
    }

    Ok(previews)
}

// ---------------------------------------------------------------------------
// Execution (Mandatory Pre-Write Snapshots + Atomic Batch Rollback)
// ---------------------------------------------------------------------------

/// Executes a standalone `kb_write_note` (create or update) with a mandatory pre-write
/// `AgentWrite` snapshot captured BEFORE mutating disk.
pub fn execute_write_note_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    input: &KbWriteNoteInput,
    actor: &str,
) -> Result<SingleWriteOutcome, KbManagerError> {
    let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
    let abs = resolve_path_within_root(engine.kb_root(), &clean_rel)
        .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;

    if abs.is_file() {
        if input.require_absent {
            return Err(KbManagerError::Conflict {
                message: format!(
                    "optimistic concurrency conflict on `{clean_rel}`: note was created concurrently while waiting for approval"
                ),
                detail: None,
            });
        }
        let (prev_note_key, current_rev, existing_content) =
            check_base_revision(kb_id, engine, &clean_rel, input.base_revision)?;
        let (next_content, _) = simulate_note_write(engine, Some(&existing_content), input, None);
        let (next_fm_opt, _, _) = YamlFrontmatter::split_markdown(&next_content);
        let next_note_key = next_fm_opt
            .as_ref()
            .and_then(|fm| fm.id().map(ToOwned::to_owned))
            .unwrap_or_else(|| prev_note_key.clone());
        let snap_store = SnapshotStore::new(engine.data_dir());

        let (detail, snapshot_id) = if next_content == existing_content {
            let existing = engine
                .read_note(&clean_rel)
                .map_err(|err| KbManagerError::Internal(err.to_string()))?;
            let snap = snap_store
                .capture(
                    engine.index(),
                    &existing.note_key,
                    &clean_rel,
                    current_rev,
                    SnapshotReason::AgentWrite,
                    actor,
                    None,
                    &existing_content,
                )
                .map_err(|err| KbManagerError::Internal(err.to_string()))?
                .map(|s| s.id);
            (existing, snap)
        } else if next_note_key != prev_note_key {
            // Lazy `id: nt_<ulid>` injection changes `note_key` from `path:<rel>` to `nt_<ulid>`:
            // capture the mandatory pre-write `AgentWrite` snapshot under `next_note_key` BEFORE
            // mutating disk so `kb.history.list(relPath)` finds it immediately!
            let explicit_snap = snap_store
                .capture(
                    engine.index(),
                    &next_note_key,
                    &clean_rel,
                    current_rev,
                    SnapshotReason::AgentWrite,
                    actor,
                    None,
                    &existing_content,
                )
                .map_err(|err| KbManagerError::Internal(err.to_string()))?
                .map(|s| s.id);
            let detail = engine
                .update_note(UpdateNoteRequest {
                    rel_path: clean_rel.clone(),
                    base_revision: Some(current_rev),
                    content: Some(next_content),
                    body: None,
                    properties_patch: None,
                    remove_null_properties: true,
                    reason: Some(SnapshotReason::AgentWrite),
                    batch_group_id: None,
                    actor: actor.to_owned(),
                })
                .map_err(|err| map_simple_engine_err(kb_id, err))?;
            (detail, explicit_snap)
        } else {
            let prev_latest = engine
                .list_history(&prev_note_key, 1)
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|s| s.id);
            let detail = engine
                .update_note(UpdateNoteRequest {
                    rel_path: clean_rel.clone(),
                    base_revision: Some(current_rev),
                    content: Some(next_content),
                    body: None,
                    properties_patch: None,
                    remove_null_properties: true,
                    reason: Some(SnapshotReason::AgentWrite),
                    batch_group_id: None,
                    actor: actor.to_owned(),
                })
                .map_err(|err| map_simple_engine_err(kb_id, err))?;
            let new_latest = engine
                .list_history(&detail.note_key, 1)
                .ok()
                .and_then(|v| v.into_iter().next())
                .map(|s| s.id);
            let snap_id = if new_latest != prev_latest {
                new_latest
            } else {
                prev_latest
            };
            (detail, snap_id)
        };

        let fm_map = detail.frontmatter.as_ref();
        let diagnostics: Vec<KbPropertyDiagnostic> = detail
            .diagnostics
            .iter()
            .map(|d| diagnostic_to_wire(d, fm_map))
            .collect();
        let summary = note_summary_from_detail(engine, &detail);
        let revision = detail.revision.max(0) as u64;

        Ok(SingleWriteOutcome {
            op: "update_note".to_owned(),
            note: summary,
            revision,
            snapshot_id,
            diagnostics,
            content_sha256: detail.content_sha256,
            kind: KbNoteChangeKind::Updated,
        })
    } else {
        if let Some(expected) = input.base_revision {
            return Err(KbManagerError::Conflict {
                message: format!(
                    "baseRevision {expected} specified for non-existent note `{clean_rel}`"
                ),
                detail: None,
            });
        }
        let pre_id = new_note_id();
        let (final_content, _) = simulate_note_write(engine, None, input, Some(&pre_id));
        let (fm_opt, _, _) = YamlFrontmatter::split_markdown(&final_content);
        let planned_note_key = fm_opt
            .as_ref()
            .and_then(|fm| fm.id().map(ToOwned::to_owned))
            .unwrap_or_else(|| format!("path:{clean_rel}"));

        // Mandatory pre-write AgentWrite snapshot BEFORE mutating disk!
        let snap_store = SnapshotStore::new(engine.data_dir());
        let pre_snap = snap_store
            .capture(
                engine.index(),
                &planned_note_key,
                &clean_rel,
                0,
                SnapshotReason::AgentWrite,
                actor,
                None,
                "",
            )
            .map_err(|err| KbManagerError::Internal(err.to_string()))?
            .map(|s| s.id);

        let detail = engine
            .create_note(CreateNoteRequest {
                rel_path: clean_rel,
                content: final_content,
                note_type: None,
                properties: None,
                actor: actor.to_owned(),
            })
            .map_err(|err| map_simple_engine_err(kb_id, err))?;

        let fm_map = detail.frontmatter.as_ref();
        let diagnostics: Vec<KbPropertyDiagnostic> = detail
            .diagnostics
            .iter()
            .map(|d| diagnostic_to_wire(d, fm_map))
            .collect();
        let summary = note_summary_from_detail(engine, &detail);
        let revision = detail.revision.max(0) as u64;

        Ok(SingleWriteOutcome {
            op: "create_note".to_owned(),
            note: summary,
            revision,
            snapshot_id: pre_snap,
            diagnostics,
            content_sha256: detail.content_sha256,
            kind: KbNoteChangeKind::Created,
        })
    }
}

/// Executes all non-excluded batch operations atomically under one shared `batch_group_id`.
///
/// Captures pre-batch snapshots (and schema backups) BEFORE mutating each target so both mid-batch
/// errors AND subsequent `kb.history.restore(batchGroupId)` roll back the entire batch in 1 step.
pub fn execute_batch_ops_on_engine(
    kb_id: &KbId,
    engine: &mut KbEngine,
    batch_group_id: &str,
    all_ops: &[KbBatchOp],
    excluded_indices: &HashSet<usize>,
    actor: &str,
    retention_days: u32,
) -> Result<BatchExecutionOutcome, KbManagerError> {
    let mut results = Vec::with_capacity(all_ops.len());
    let mut side_effects = BatchSideEffects::default();
    let mut captured_note_keys: HashSet<String> = HashSet::new();
    let mut created_rel_paths: HashSet<String> = HashSet::new();
    let mut manifest = BatchRollbackManifest {
        batch_group_id: batch_group_id.to_owned(),
        ..BatchRollbackManifest::default()
    };
    let mut schema_backup_keys: HashSet<(String, String)> = HashSet::new();
    let mut applied_any = false;

    for (idx, op) in all_ops.iter().enumerate() {
        if excluded_indices.contains(&idx) {
            results.push(KbBatchOpResult {
                index: idx,
                op: op.op_name().to_owned(),
                rel_path: op.display_rel_path(),
                target_rel_path: op.target_rel_path(),
                status: "excluded".to_owned(),
                note: None,
                revision: None,
                snapshot_id: None,
                trash_id: None,
                updated_backlinks: None,
                diagnostics: Vec::new(),
            });
            continue;
        }

        let writes_before = side_effects.suppress_write_shas.len();
        let deletes_before = side_effects.suppress_deletes.len();
        let schema_before = side_effects.suppress_write_bytes.len();
        let step_res = execute_single_batch_op(
            kb_id,
            engine,
            batch_group_id,
            idx,
            op,
            actor,
            retention_days,
            &mut captured_note_keys,
            &mut created_rel_paths,
            &mut manifest,
            &mut schema_backup_keys,
            &mut side_effects,
        );

        match step_res {
            Ok(item_result) => {
                let mut changed = false;
                for (path, sha) in &side_effects.suppress_write_shas[writes_before..] {
                    if created_rel_paths.contains(path)
                        || manifest.written_files.contains_key(path)
                        || matches!(op,KbBatchOp::RenameNote{from_rel_path,..} if created_rel_paths.contains(from_rel_path))
                    {
                        manifest
                            .written_files
                            .insert(path.clone(), Some(sha.clone()));
                        changed = true;
                    }
                }
                for (path, bytes) in &side_effects.suppress_write_bytes[schema_before..] {
                    manifest
                        .written_files
                        .insert(path.clone(), Some(sha256_hex(bytes)));
                    changed = true;
                }
                for path in &side_effects.suppress_deletes[deletes_before..] {
                    if op.is_schema() || manifest.written_files.contains_key(path) {
                        manifest.written_files.insert(path.clone(), None);
                        changed = true;
                    }
                }
                if changed {
                    save_batch_manifest(engine.data_dir(), &manifest)?;
                }
                applied_any = true;
                results.push(item_result);
            }
            Err(err) => {
                if applied_any
                    && let Err(rb_err) = rollback_batch_on_engine(engine, batch_group_id, actor)
                {
                    tracing::warn!(
                        batch_group_id = %batch_group_id,
                        error = %rb_err,
                        "failed rolling back partial batch after error"
                    );
                }
                return Err(err);
            }
        }
    }

    Ok(BatchExecutionOutcome {
        batch_group_id: batch_group_id.to_owned(),
        results,
        side_effects,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_single_batch_op(
    kb_id: &KbId,
    engine: &mut KbEngine,
    batch_group_id: &str,
    idx: usize,
    op: &KbBatchOp,
    actor: &str,
    retention_days: u32,
    captured_note_keys: &mut HashSet<String>,
    created_rel_paths: &mut HashSet<String>,
    manifest: &mut BatchRollbackManifest,
    schema_backup_keys: &mut HashSet<(String, String)>,
    side_effects: &mut BatchSideEffects,
) -> Result<KbBatchOpResult, KbManagerError> {
    let snap_store = SnapshotStore::new(engine.data_dir());

    match op {
        KbBatchOp::CreateNote(input) => {
            let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
            let abs = resolve_path_within_root(engine.kb_root(), &clean_rel)
                .map_err(|err| KbManagerError::Forbidden(err.to_string()))?;
            if abs.exists() {
                return Err(KbManagerError::Conflict {
                    message: format!("note already exists: `{clean_rel}`"),
                    detail: None,
                });
            }

            let pre_id = new_note_id();
            let (final_content, _) = simulate_note_write(engine, None, input, Some(&pre_id));
            let (fm_opt, _, _) = YamlFrontmatter::split_markdown(&final_content);
            let planned_note_key = fm_opt
                .as_ref()
                .and_then(|fm| fm.id().map(ToOwned::to_owned))
                .unwrap_or_else(|| format!("path:{clean_rel}"));

            // Mandatory pre-write AgentWrite snapshot + manifest creation record BEFORE writing
            // disk so 1-click rollback deletes this newly created file cleanly!
            let snap_id = snap_store
                .capture(
                    engine.index(),
                    &planned_note_key,
                    &clean_rel,
                    0,
                    SnapshotReason::AgentWrite,
                    actor,
                    Some(batch_group_id),
                    "",
                )
                .map_err(|err| KbManagerError::Internal(err.to_string()))?
                .map(|s| s.id);

            if !manifest.created_paths.contains(&clean_rel) {
                manifest.created_paths.push(clean_rel.clone());
                save_batch_manifest(engine.data_dir(), manifest)?;
            }

            let detail = engine
                .create_note(CreateNoteRequest {
                    rel_path: clean_rel.clone(),
                    content: final_content,
                    note_type: None,
                    properties: None,
                    actor: actor.to_owned(),
                })
                .map_err(|err| map_simple_engine_err(kb_id, err))?;

            captured_note_keys.insert(detail.note_key.clone());
            created_rel_paths.insert(detail.rel_path.clone());

            let fm_map = detail.frontmatter.as_ref();
            let diagnostics: Vec<KbPropertyDiagnostic> = detail
                .diagnostics
                .iter()
                .map(|d| diagnostic_to_wire(d, fm_map))
                .collect();
            let summary = note_summary_from_detail(engine, &detail);
            let revision = detail.revision.max(0) as u64;

            side_effects
                .suppress_write_shas
                .push((detail.rel_path.clone(), detail.content_sha256.clone()));
            side_effects.note_events.push(NoteChangeRecord {
                note_key: detail.note_key,
                rel_path: detail.rel_path.clone(),
                previous_rel_path: None,
                revision,
                kind: KbNoteChangeKind::Created,
            });

            Ok(KbBatchOpResult {
                index: idx,
                op: "create_note".to_owned(),
                rel_path: detail.rel_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: Some(summary),
                revision: Some(revision),
                snapshot_id: snap_id,
                trash_id: None,
                updated_backlinks: None,
                diagnostics,
            })
        }
        KbBatchOp::UpdateNote(input) => execute_batch_note_update(
            kb_id,
            engine,
            batch_group_id,
            idx,
            "update_note",
            input,
            actor,
            captured_note_keys,
            created_rel_paths,
            side_effects,
        ),
        KbBatchOp::PatchProperties {
            rel_path,
            note_type,
            properties_patch,
            base_revision,
        } => {
            let synth = KbWriteNoteInput {
                rel_path: rel_path.clone(),
                note_type: note_type.clone(),
                properties_patch: Some(properties_patch.clone()),
                base_revision: *base_revision,
                ..KbWriteNoteInput::default()
            };
            execute_batch_note_update(
                kb_id,
                engine,
                batch_group_id,
                idx,
                "patch_properties",
                &synth,
                actor,
                captured_note_keys,
                created_rel_paths,
                side_effects,
            )
        }
        KbBatchOp::RenameNote {
            from_rel_path,
            to_rel_path,
            base_revision,
            update_links,
            reviewed_paths,
        } => {
            let from_clean = validate_confined_note_path(engine.kb_root(), from_rel_path)?;
            let to_clean = validate_confined_note_path(engine.kb_root(), to_rel_path)?;
            let _ = check_base_revision(kb_id, engine, &from_clean, *base_revision)?;

            let rename_res = engine
                .rename_note_reviewed(
                    &from_clean,
                    &to_clean,
                    *update_links,
                    actor,
                    reviewed_paths.as_deref(),
                )
                .map_err(|err| map_simple_engine_err(kb_id, err))?;

            let primary_snap_id = engine
                .list_batch_history(&rename_res.batch_group_id)
                .ok()
                .and_then(|snaps| {
                    snaps
                        .into_iter()
                        .find(|s| s.rel_path == rename_res.old_rel_path)
                        .map(|s| s.id)
                });

            manifest
                .child_batch_group_ids
                .push(rename_res.batch_group_id.clone());
            if created_rel_paths.remove(&rename_res.old_rel_path) {
                if !manifest.created_paths.contains(&rename_res.new_rel_path) {
                    manifest.created_paths.push(rename_res.new_rel_path.clone());
                }
                created_rel_paths.insert(rename_res.new_rel_path.clone());
            }
            save_batch_manifest(engine.data_dir(), manifest)?;

            let moved_detail = engine
                .read_note(&rename_res.new_rel_path)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;
            let summary = note_summary_from_detail(engine, &moved_detail);
            let revision = moved_detail.revision.max(0) as u64;

            side_effects
                .suppress_deletes
                .push(rename_res.old_rel_path.clone());
            side_effects
                .suppress_write_shas
                .push((moved_detail.rel_path.clone(), moved_detail.content_sha256));
            side_effects.note_events.push(NoteChangeRecord {
                note_key: moved_detail.note_key,
                rel_path: moved_detail.rel_path.clone(),
                previous_rel_path: Some(rename_res.old_rel_path.clone()),
                revision,
                kind: KbNoteChangeKind::Renamed,
            });

            for rf in &rename_res.updated_files {
                if let Ok(Some(sum)) = engine.index().get_note_summary_by_path(&rf.rel_path) {
                    side_effects
                        .suppress_write_shas
                        .push((rf.rel_path.clone(), sum.content_sha256));
                }
                side_effects.note_events.push(NoteChangeRecord {
                    note_key: rf.note_key.clone(),
                    rel_path: rf.rel_path.clone(),
                    previous_rel_path: None,
                    revision: rf.new_revision.max(0) as u64,
                    kind: KbNoteChangeKind::Updated,
                });
            }

            Ok(KbBatchOpResult {
                index: idx,
                op: "rename_note".to_owned(),
                rel_path: rename_res.old_rel_path,
                target_rel_path: Some(rename_res.new_rel_path),
                status: "applied".to_owned(),
                note: Some(summary),
                revision: Some(revision),
                snapshot_id: primary_snap_id,
                trash_id: None,
                updated_backlinks: Some(rename_res.updated_link_count as u64),
                diagnostics: Vec::new(),
            })
        }
        KbBatchOp::DeleteNote {
            rel_path,
            base_revision,
        } => {
            let clean_rel = validate_confined_note_path(engine.kb_root(), rel_path)?;
            let (note_key, current_rev, existing_content) =
                check_base_revision(kb_id, engine, &clean_rel, *base_revision)?;
            let base_rev_i64 = base_revision.map(|r| r as i64);

            // Capture a batch-grouped `PreDelete` snapshot BEFORE moving to trash so
            // `kb.history.restore(batchGroupId)` restores this deleted note atomically!
            let batch_snap_id = if !created_rel_paths.contains(&clean_rel)
                && captured_note_keys.insert(note_key.clone())
            {
                snap_store
                    .capture(
                        engine.index(),
                        &note_key,
                        &clean_rel,
                        current_rev,
                        SnapshotReason::PreDelete,
                        actor,
                        Some(batch_group_id),
                        &existing_content,
                    )
                    .map_err(|err| KbManagerError::Internal(err.to_string()))?
                    .map(|s| s.id)
            } else {
                None
            };

            let trash_item = engine
                .delete_note(&clean_rel, base_rev_i64, actor, retention_days)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;

            let reported_snap_id = batch_snap_id.or_else(|| {
                engine
                    .list_history(&note_key, 1)
                    .ok()
                    .and_then(|v| v.into_iter().next())
                    .map(|s| s.id)
            });

            side_effects
                .suppress_deletes
                .push(trash_item.original_path.clone());
            side_effects.note_events.push(NoteChangeRecord {
                note_key,
                rel_path: trash_item.original_path.clone(),
                previous_rel_path: None,
                revision: current_rev.max(0) as u64,
                kind: KbNoteChangeKind::Deleted,
            });

            Ok(KbBatchOpResult {
                index: idx,
                op: "delete_note".to_owned(),
                rel_path: trash_item.original_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: None,
                revision: None,
                snapshot_id: reported_snap_id,
                trash_id: Some(trash_item.id),
                updated_backlinks: None,
                diagnostics: Vec::new(),
            })
        }
        KbBatchOp::UpsertType {
            note_type,
            expected_prev_sha256,
        } => {
            let core = note_type_from_wire(note_type);
            validate_slug(&core.slug)
                .map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/types/{}.json", core.slug);
            let snapshot_id = record_schema_backup(
                engine,
                "note_type",
                &core.slug,
                &rel_path,
                expected_prev_sha256.as_deref(),
                actor,
                manifest,
                schema_backup_keys,
            )?;
            let bytes = serialize_pretty_json(&core)?.into_bytes();
            engine
                .upsert_type(&core)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;

            side_effects
                .suppress_write_bytes
                .push((rel_path.clone(), bytes));
            side_effects.schema_events.push(SchemaChangeRecord {
                kind: KbSchemaChangeKind::NoteType,
                slug: Some(core.slug),
                removed: false,
            });

            Ok(KbBatchOpResult {
                index: idx,
                op: "upsert_type".to_owned(),
                rel_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: None,
                revision: None,
                snapshot_id,
                trash_id: None,
                updated_backlinks: None,
                diagnostics: Vec::new(),
            })
        }
        KbBatchOp::DeleteType {
            slug,
            expected_prev_sha256,
        } => {
            validate_slug(slug).map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/types/{slug}.json");
            let snapshot_id = record_schema_backup(
                engine,
                "note_type",
                slug,
                &rel_path,
                expected_prev_sha256.as_deref(),
                actor,
                manifest,
                schema_backup_keys,
            )?;
            let deleted = engine
                .delete_type(slug)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;
            if !deleted {
                return Err(KbManagerError::NotFound(format!(
                    "note type not found: {slug}"
                )));
            }
            side_effects.suppress_deletes.push(rel_path.clone());
            side_effects.schema_events.push(SchemaChangeRecord {
                kind: KbSchemaChangeKind::NoteType,
                slug: Some(slug.clone()),
                removed: true,
            });
            Ok(KbBatchOpResult {
                index: idx,
                op: "delete_type".to_owned(),
                rel_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: None,
                revision: None,
                snapshot_id,
                trash_id: None,
                updated_backlinks: None,
                diagnostics: Vec::new(),
            })
        }
        KbBatchOp::UpsertView {
            view,
            expected_prev_sha256,
        } => {
            let core = data_view_from_wire(view);
            validate_slug(&core.slug)
                .map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/views/{}.json", core.slug);
            let snapshot_id = record_schema_backup(
                engine,
                "data_view",
                &core.slug,
                &rel_path,
                expected_prev_sha256.as_deref(),
                actor,
                manifest,
                schema_backup_keys,
            )?;
            let bytes = serialize_pretty_json(&core)?.into_bytes();
            engine
                .upsert_view(&core)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;

            side_effects
                .suppress_write_bytes
                .push((rel_path.clone(), bytes));
            side_effects.schema_events.push(SchemaChangeRecord {
                kind: KbSchemaChangeKind::DataView,
                slug: Some(core.slug),
                removed: false,
            });

            Ok(KbBatchOpResult {
                index: idx,
                op: "upsert_view".to_owned(),
                rel_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: None,
                revision: None,
                snapshot_id,
                trash_id: None,
                updated_backlinks: None,
                diagnostics: Vec::new(),
            })
        }
        KbBatchOp::DeleteView {
            slug,
            expected_prev_sha256,
        } => {
            validate_slug(slug).map_err(|err| KbManagerError::InvalidParams(err.to_string()))?;
            let rel_path = format!(".pigcode-kb/views/{slug}.json");
            let snapshot_id = record_schema_backup(
                engine,
                "data_view",
                slug,
                &rel_path,
                expected_prev_sha256.as_deref(),
                actor,
                manifest,
                schema_backup_keys,
            )?;
            let deleted = engine
                .delete_view(slug)
                .map_err(|err| map_simple_engine_err(kb_id, err))?;
            if !deleted {
                return Err(KbManagerError::NotFound(format!(
                    "data view not found: {slug}"
                )));
            }
            side_effects.suppress_deletes.push(rel_path.clone());
            side_effects.schema_events.push(SchemaChangeRecord {
                kind: KbSchemaChangeKind::DataView,
                slug: Some(slug.clone()),
                removed: true,
            });
            Ok(KbBatchOpResult {
                index: idx,
                op: "delete_view".to_owned(),
                rel_path,
                target_rel_path: None,
                status: "applied".to_owned(),
                note: None,
                revision: None,
                snapshot_id,
                trash_id: None,
                updated_backlinks: None,
                diagnostics: Vec::new(),
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_batch_note_update(
    kb_id: &KbId,
    engine: &mut KbEngine,
    batch_group_id: &str,
    idx: usize,
    op_label: &str,
    input: &KbWriteNoteInput,
    actor: &str,
    captured_note_keys: &mut HashSet<String>,
    created_rel_paths: &HashSet<String>,
    side_effects: &mut BatchSideEffects,
) -> Result<KbBatchOpResult, KbManagerError> {
    let clean_rel = validate_confined_note_path(engine.kb_root(), &input.rel_path)?;
    let (note_key, current_rev, existing_content) =
        check_base_revision(kb_id, engine, &clean_rel, input.base_revision)?;
    let (next_content, _) = simulate_note_write(engine, Some(&existing_content), input, None);
    let (next_fm_opt, _, _) = YamlFrontmatter::split_markdown(&next_content);
    let next_note_key = next_fm_opt
        .as_ref()
        .and_then(|fm| fm.id().map(ToOwned::to_owned))
        .unwrap_or_else(|| note_key.clone());

    let attach_to_batch =
        !created_rel_paths.contains(&clean_rel) && captured_note_keys.insert(note_key.clone());
    if next_note_key != note_key {
        captured_note_keys.insert(next_note_key.clone());
    }
    let bg_for_update = attach_to_batch.then(|| batch_group_id.to_owned());

    let (detail, snap_id) = if next_content == existing_content {
        let existing = engine
            .read_note(&clean_rel)
            .map_err(|err| map_simple_engine_err(kb_id, err))?;
        let snap = SnapshotStore::new(engine.data_dir())
            .capture(
                engine.index(),
                &existing.note_key,
                &clean_rel,
                current_rev,
                SnapshotReason::AgentWrite,
                actor,
                bg_for_update.as_deref(),
                &existing_content,
            )
            .map_err(|err| KbManagerError::Internal(err.to_string()))?
            .map(|s| s.id);
        (existing, snap)
    } else if next_note_key != note_key {
        // Record pre-write snapshot under `next_note_key` with `batch_group_id` BEFORE disk write
        // so both `kb.history.list(relPath)` and `kb.history.restore(batchGroupId)` resolve cleanly.
        let explicit_snap = SnapshotStore::new(engine.data_dir())
            .capture(
                engine.index(),
                &next_note_key,
                &clean_rel,
                current_rev,
                SnapshotReason::AgentWrite,
                actor,
                bg_for_update.as_deref(),
                &existing_content,
            )
            .map_err(|err| KbManagerError::Internal(err.to_string()))?
            .map(|s| s.id);
        let detail = engine
            .update_note(UpdateNoteRequest {
                rel_path: clean_rel.clone(),
                base_revision: Some(current_rev),
                content: Some(next_content),
                body: None,
                properties_patch: None,
                remove_null_properties: true,
                reason: Some(SnapshotReason::AgentWrite),
                batch_group_id: None,
                actor: actor.to_owned(),
            })
            .map_err(|err| map_simple_engine_err(kb_id, err))?;
        (detail, explicit_snap)
    } else {
        let prev_latest = engine
            .list_history(&note_key, 1)
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|s| s.id);
        let detail = engine
            .update_note(UpdateNoteRequest {
                rel_path: clean_rel.clone(),
                base_revision: Some(current_rev),
                content: Some(next_content),
                body: None,
                properties_patch: None,
                remove_null_properties: true,
                reason: Some(SnapshotReason::AgentWrite),
                batch_group_id: bg_for_update,
                actor: actor.to_owned(),
            })
            .map_err(|err| map_simple_engine_err(kb_id, err))?;
        let new_latest = engine
            .list_history(&detail.note_key, 1)
            .ok()
            .and_then(|v| v.into_iter().next())
            .map(|s| s.id);
        let snap = if new_latest != prev_latest {
            new_latest
        } else {
            prev_latest
        };
        (detail, snap)
    };

    let fm_map = detail.frontmatter.as_ref();
    let diagnostics: Vec<KbPropertyDiagnostic> = detail
        .diagnostics
        .iter()
        .map(|d| diagnostic_to_wire(d, fm_map))
        .collect();
    let summary = note_summary_from_detail(engine, &detail);
    let revision = detail.revision.max(0) as u64;

    side_effects
        .suppress_write_shas
        .push((detail.rel_path.clone(), detail.content_sha256.clone()));
    side_effects.note_events.push(NoteChangeRecord {
        note_key: detail.note_key,
        rel_path: detail.rel_path.clone(),
        previous_rel_path: None,
        revision,
        kind: KbNoteChangeKind::Updated,
    });

    Ok(KbBatchOpResult {
        index: idx,
        op: op_label.to_owned(),
        rel_path: detail.rel_path,
        target_rel_path: None,
        status: "applied".to_owned(),
        note: Some(summary),
        revision: Some(revision),
        snapshot_id: snap_id,
        trash_id: None,
        updated_backlinks: None,
        diagnostics,
    })
}

/// Atomically rolls back an entire `batch_group_id` on `engine`, cleanly handling:
/// 1. Nested rename refactors (`child_batch_group_ids`, rolled back in reverse order),
/// 2. Modified & deleted notes via `KbEngine::rollback_batch`,
/// 3. Newly created notes (removing them from disk & index instead of leaving empty files), and
/// 4. `.pigcode-kb/{types,views}` schema changes backed up in `batch_manifest.json`.
pub fn rollback_batch_on_engine(
    engine: &mut KbEngine,
    batch_group_id: &str,
    actor: &str,
) -> Result<ExtendedBatchRollback, EngineError> {
    let mut out = ExtendedBatchRollback::default();
    let manifest = load_batch_manifest(engine.data_dir(), batch_group_id)?;
    // Preflight the complete destructive set before rolling back even the
    // first rename. A later manual edit must keep the whole batch intact.
    preflight_rollback(engine, &manifest)?;
    let created_paths: HashSet<String> = manifest.created_paths.iter().cloned().collect();
    let mut restored_path_set: HashSet<String> = HashSet::new();
    let mut any_rolled_back = false;

    // 1. Roll back any nested rename child batches in reverse order first so pre-rename paths
    //    are restored before outer pre-batch snapshots are applied.
    for child_bg in manifest.child_batch_group_ids.iter().rev() {
        let child_snaps = engine.list_batch_history(child_bg)?;
        if child_snaps.is_empty() {
            continue;
        }
        any_rolled_back = true;
        let res = engine.rollback_batch(child_bg, actor)?;
        out.removed_moved_paths.extend(res.removed_paths);
        out.reversed_moves.extend(res.reversed_moves);
        for p in res.restored_paths {
            if !created_paths.contains(&p) && restored_path_set.insert(p.clone()) {
                if let Ok(Some(sum)) = engine.index().get_note_summary_by_path(&p) {
                    out.restored_notes.push((
                        sum.note_key,
                        sum.rel_path,
                        sum.revision.max(0) as u64,
                        sum.content_sha256,
                    ));
                } else {
                    out.restored_notes
                        .push((format!("path:{p}"), p, 1, String::new()));
                }
            }
        }
    }

    // 2. Roll back outer `batch_group_id` note snapshots (updates, deletes, creates).
    let snaps = engine.list_batch_history(batch_group_id)?;
    if !snaps.is_empty() {
        any_rolled_back = true;
        let res = engine.rollback_batch(batch_group_id, actor)?;
        // A note-only backup cannot undo unrelated schema or file operations.
        if manifest.child_batch_group_ids.is_empty()
            && manifest.created_paths.is_empty()
            && manifest.schema_backups.is_empty()
        {
            out.backup_batch_group_id = res.backup_batch_group_id;
        }
        out.removed_moved_paths.extend(res.removed_paths);
        out.reversed_moves.extend(res.reversed_moves);
        for p in res.restored_paths {
            if !created_paths.contains(&p) && restored_path_set.insert(p.clone()) {
                if let Ok(Some(sum)) = engine.index().get_note_summary_by_path(&p) {
                    out.restored_notes.push((
                        sum.note_key,
                        sum.rel_path,
                        sum.revision.max(0) as u64,
                        sum.content_sha256,
                    ));
                } else {
                    out.restored_notes
                        .push((format!("path:{p}"), p, 1, String::new()));
                }
            }
        }
    }

    // 3. Remove all newly created paths (undoing both created files and any empty files written
    //    by step 2 from revision-0 create snapshots).
    for p in &manifest.created_paths {
        any_rolled_back = true;
        let prev_meta = engine.index().get_note_summary_by_path(p).ok().flatten();
        let abs = resolve_path_within_root(engine.kb_root(), p)?;
        if abs.is_file() {
            fs::remove_file(&abs)?;
        }
        let _ = engine.remove_file_from_index(p)?;
        let (nk, rev) = prev_meta.map_or_else(
            || (format!("path:{p}"), 1),
            |s| (s.note_key, s.revision.max(0) as u64),
        );
        out.removed_created_notes.push((nk, p.clone(), rev));
    }

    // 4. Roll back any schema changes backed up in `batch_manifest.json`.
    let mut restored_any_note_type = false;
    for entry in manifest.schema_backups {
        any_rolled_back = true;
        let target_abs = schema_file(engine.kb_root(), &entry)?;
        let expected = manifest.written_files.get(&entry.rel_path);
        let verify = || check_definition(&target_abs, &entry, expected);
        let wire_kind = if entry.kind == "note_type" {
            restored_any_note_type = true;
            KbSchemaChangeKind::NoteType
        } else {
            KbSchemaChangeKind::DataView
        };
        match entry.previous_content.as_ref() {
            Some(prev_json) => {
                if let Some(parent) = target_abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                pigcode_kb::meta::atomic_write_checked(&target_abs, prev_json.as_bytes(), verify)?;
                out.restored_schemas.push(SchemaRollbackRecord {
                    kind: wire_kind,
                    slug: entry.slug,
                    rel_path: entry.rel_path,
                    removed: false,
                    restored_bytes: Some(prev_json.as_bytes().to_vec()),
                });
            }
            None => {
                verify()?;
                if target_abs.is_file() {
                    fs::remove_file(&target_abs)?;
                }
                out.restored_schemas.push(SchemaRollbackRecord {
                    kind: wire_kind,
                    slug: entry.slug,
                    rel_path: entry.rel_path,
                    removed: true,
                    restored_bytes: None,
                });
            }
        }
    }

    if !any_rolled_back {
        return Err(EngineError::NotFound(format!(
            "batch snapshot group {batch_group_id}"
        )));
    }

    if !out.removed_created_notes.is_empty() || restored_any_note_type {
        let _ = engine.reindex_all(false)?;
    }

    Ok(out)
}

fn batch_manifest_path(data_dir: &Path, batch_group_id: &str) -> PathBuf {
    let segment: String = batch_group_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    data_dir
        .join("snapshots")
        .join(if segment.is_empty() {
            "misc".to_owned()
        } else {
            segment
        })
        .join(BATCH_MANIFEST_FILENAME)
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>, EngineError> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn schema_file(root: &Path, entry: &SchemaBackupEntry) -> Result<PathBuf, EngineError> {
    validate_slug(&entry.slug)?;
    let dir = match entry.kind.as_str() {
        "note_type" => "types",
        "data_view" => "views",
        _ => return Err(EngineError::InvalidQuery("快照类型不受支持".into())),
    };
    let expected = format!(".pigcode-kb/{dir}/{}.json", entry.slug);
    if expected != entry.rel_path {
        return Err(EngineError::PathTraversal {
            path: entry.rel_path.clone(),
        });
    }
    let path = root.join(&expected);
    if [
        root.join(".pigcode-kb"),
        root.join(".pigcode-kb").join(dir),
        path.clone(),
    ]
    .iter()
    .any(|path| path.is_symlink())
    {
        return Err(EngineError::PathTraversal { path: expected });
    }
    Ok(path)
}

fn changed_since_batch(rel: &str) -> EngineError {
    EngineError::InvalidQuery(format!(
        "「{rel}」在批次提交后有变化或缺少版本信息。已停止回滚，请先核对当前内容。"
    ))
}

fn check_definition(
    path: &Path,
    entry: &SchemaBackupEntry,
    expected: Option<&Option<String>>,
) -> Result<(), EngineError> {
    let content = read_optional(path)?;
    if content.as_deref() == entry.previous_content.as_deref().map(str::as_bytes)
        || expected == Some(&content.as_deref().map(sha256_hex))
    {
        return Ok(());
    }
    Err(changed_since_batch(&entry.rel_path))
}

fn preflight_rollback(
    engine: &KbEngine,
    manifest: &BatchRollbackManifest,
) -> Result<(), EngineError> {
    for entry in &manifest.schema_backups {
        let path = schema_file(engine.kb_root(), entry)?;
        check_definition(&path, entry, manifest.written_files.get(&entry.rel_path))?;
    }
    for path in &manifest.created_paths {
        if !manifest.written_files.contains_key(path)
            && resolve_path_within_root(engine.kb_root(), path)?.try_exists()?
        {
            return Err(changed_since_batch(path));
        }
    }
    for (path, expected) in &manifest.written_files {
        if manifest.schema_backups.iter().any(|s| &s.rel_path == path) {
            continue;
        }
        let actual = read_optional(&resolve_path_within_root(engine.kb_root(), path)?)?;
        if &actual.as_deref().map(sha256_hex) != expected {
            return Err(changed_since_batch(path));
        }
    }
    Ok(())
}

fn load_batch_manifest(
    data_dir: &Path,
    batch_group_id: &str,
) -> Result<BatchRollbackManifest, EngineError> {
    let path = batch_manifest_path(data_dir, batch_group_id);
    let Some(raw) = read_optional(&path)? else {
        return Ok(BatchRollbackManifest {
            batch_group_id: batch_group_id.into(),
            ..Default::default()
        });
    };
    let manifest: BatchRollbackManifest = serde_json::from_slice(&raw)?;
    if manifest.batch_group_id != batch_group_id {
        return Err(EngineError::InvalidQuery("回滚记录与批次不匹配".into()));
    }
    Ok(manifest)
}

fn save_batch_manifest(
    data_dir: &Path,
    manifest: &BatchRollbackManifest,
) -> Result<(), KbManagerError> {
    let path = batch_manifest_path(data_dir, &manifest.batch_group_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            KbManagerError::Internal(format!("batch manifest mkdir failed: {err}"))
        })?;
    }
    let bytes = serialize_pretty_json(manifest)?;
    pigcode_kb::meta::atomic_write_checked(&path, bytes.as_bytes(), || Ok(()))
        .map_err(|err| KbManagerError::Internal(format!("batch manifest write failed: {err}")))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_schema_backup(
    engine: &KbEngine,
    kind: &str,
    slug: &str,
    rel_path: &str,
    expected_prev_sha256: Option<&str>,
    actor: &str,
    manifest: &mut BatchRollbackManifest,
    seen: &mut HashSet<(String, String)>,
) -> Result<Option<String>, KbManagerError> {
    let existing_content = match kind {
        "note_type" => MetaStore::read_type(engine.kb_root(), slug)
            .map_err(|err| KbManagerError::Internal(err.to_string()))?
            .map(|schema| serialize_pretty_json(&schema))
            .transpose()?,
        "data_view" => MetaStore::read_view(engine.kb_root(), slug)
            .map_err(|err| KbManagerError::Internal(err.to_string()))?
            .map(|view| serialize_pretty_json(&view))
            .transpose()?,
        _ => None,
    };
    if let Some(expected_sha) = expected_prev_sha256 {
        let actual_sha = existing_content
            .as_deref()
            .map(|s| sha256_hex(s.as_bytes()))
            .unwrap_or_default();
        if actual_sha != expected_sha {
            return Err(KbManagerError::Conflict {
                message: format!(
                    "optimistic concurrency conflict on schema `{rel_path}`: definition changed concurrently while waiting for approval"
                ),
                detail: None,
            });
        }
    }
    if !seen.insert((kind.to_owned(), slug.to_owned())) {
        return Ok(manifest
            .schema_backups
            .iter()
            .find(|e| e.kind == kind && e.slug == slug)
            .and_then(|e| e.snapshot_id.clone()));
    }
    let snapshot_id = new_snapshot_id();
    // Preserve custom extension fields and formatting, independently of
    // the canonical representation used by approval previews.
    let existing_content = match fs::read_to_string(engine.kb_root().join(rel_path)) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(KbManagerError::Internal(e.to_string())),
    };
    manifest.schema_backups.push(SchemaBackupEntry {
        kind: kind.to_owned(),
        slug: slug.to_owned(),
        rel_path: rel_path.to_owned(),
        previous_content: existing_content,
        snapshot_id: Some(snapshot_id.clone()),
        reason: Some("agent_write".to_owned()),
        actor: Some(actor.to_owned()),
        created_at: Some(Utc::now().to_rfc3339()),
    });
    save_batch_manifest(engine.data_dir(), manifest)?;
    Ok(Some(snapshot_id))
}

fn note_summary_from_detail(engine: &KbEngine, detail: &pigcode_kb::NoteDetail) -> KbNoteSummary {
    if let Ok(Some(sum)) = engine.index().get_note_summary_by_key(&detail.note_key) {
        note_summary_to_wire(engine.index(), &sum)
    } else {
        KbNoteSummary {
            content_sha256: None,
            note_key: detail.note_key.clone(),
            note_id: detail.note_id.clone(),
            rel_path: detail.rel_path.clone(),
            folder: detail.folder.clone(),
            title: detail.title.clone(),
            note_type: detail.note_type.clone(),
            revision: detail.revision.max(0) as u64,
            tags: detail.tags.clone(),
            aliases: Vec::new(),
            word_count: detail.word_count.max(0) as u64,
            byte_size: detail.content.len() as u64,
            has_frontmatter: detail.frontmatter.is_some(),
            backlink_count: 0,
            outlink_count: 0,
            created_at: detail.created_at.clone(),
            updated_at: detail.updated_at.clone(),
        }
    }
}

fn map_simple_engine_err(kb_id: &KbId, err: EngineError) -> KbManagerError {
    match err {
        EngineError::InvalidPath { path, reason } => {
            KbManagerError::InvalidParams(format!("invalid relative path `{path}`: {reason}"))
        }
        EngineError::PathTraversal { path } => KbManagerError::Forbidden(format!(
            "path traversal or symlink escape rejected for `{path}`"
        )),
        EngineError::InvalidSlug { slug, reason } => {
            KbManagerError::InvalidParams(format!("invalid slug `{slug}`: {reason}"))
        }
        EngineError::NoteNotFound(target) => {
            KbManagerError::NotFound(format!("note not found: {target}"))
        }
        EngineError::NotFound(msg) => KbManagerError::NotFound(msg),
        EngineError::AlreadyExists(path) => KbManagerError::Conflict {
            message: format!("note or file already exists: {path}"),
            detail: None,
        },
        EngineError::Conflict(detail) => KbManagerError::Conflict {
            message: format!(
                "optimistic concurrency conflict on `{}` in `{}` (expected rev {}, current rev {})",
                detail.rel_path, kb_id.0, detail.expected_revision, detail.current_revision
            ),
            detail: None,
        },
        EngineError::ReviewConflict(message) => KbManagerError::Conflict {
            message: message.to_owned(),
            detail: None,
        },
        EngineError::InvalidQuery(msg) | EngineError::YamlError(msg) => {
            KbManagerError::InvalidParams(msg)
        }
        EngineError::Json(e) => KbManagerError::InvalidParams(format!("JSON error: {e}")),
        EngineError::Sqlite(e) => KbManagerError::Internal(format!("KB index SQLite error: {e}")),
        EngineError::Io(e) => KbManagerError::Internal(format!("KB filesystem error: {e}")),
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;

    #[test]
    fn rollback_refuses_to_overwrite_a_newer_schema_before_touching_other_files() {
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut engine = KbEngine::init_new(
            root.path(),
            data.path(),
            &pigcode_kb::KbManifest::default_with_name("验收", ""),
        )
        .unwrap();
        let ty = |name: &str| {
            serde_json::from_value::<KbNoteType>(
                serde_json::json!({"schemaVersion":1,"name":name,"slug":"report","fields":[]}),
            )
            .unwrap()
        };
        let ops = vec![
            KbBatchOp::CreateNote(KbWriteNoteInput {
                rel_path: "记录.md".into(),
                body: Some("不能提前删除".into()),
                ..Default::default()
            }),
            KbBatchOp::UpsertType {
                note_type: ty("第一版"),
                expected_prev_sha256: None,
            },
            KbBatchOp::UpsertType {
                note_type: ty("第二版"),
                expected_prev_sha256: None,
            },
        ];
        let bg = pigcode_kb::new_batch_group_id();
        execute_batch_ops_on_engine(
            &KbId("kb_check".into()),
            &mut engine,
            &bg,
            &ops,
            &HashSet::new(),
            "desktop",
            30,
        )
        .unwrap();
        let original = fs::read(root.path().join(".pigcode-kb/types/report.json")).unwrap();
        engine
            .upsert_type(&note_type_from_wire(&ty("人工修改")))
            .unwrap();
        assert!(rollback_batch_on_engine(&mut engine, &bg, "desktop").is_err());
        assert_eq!(
            MetaStore::read_type(root.path(), "report")
                .unwrap()
                .unwrap()
                .name,
            "人工修改"
        );
        assert!(
            fs::read_to_string(root.path().join("记录.md"))
                .unwrap()
                .contains("不能提前删除")
        );
        fs::write(root.path().join(".pigcode-kb/types/report.json"), original).unwrap();
        let note = root.path().join("记录.md");
        let committed = fs::read(&note).unwrap();
        fs::write(&note, "批次完成后手动补写").unwrap();
        assert!(rollback_batch_on_engine(&mut engine, &bg, "desktop").is_err());
        assert_eq!(fs::read_to_string(&note).unwrap(), "批次完成后手动补写");
        fs::write(&note, committed).unwrap();
        rollback_batch_on_engine(&mut engine, &bg, "desktop").unwrap();
        assert!(!note.exists());
        assert!(
            MetaStore::read_type(root.path(), "report")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rename_approval_counts_real_files_and_guards_late_references() {
        let root = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let kb = KbId("kb_review".into());
        let mut engine = KbEngine::init_new(
            root.path(),
            data.path(),
            &pigcode_kb::KbManifest::default_with_name("审批", ""),
        )
        .unwrap();
        for (rel, text) in [
            ("old.md", "正文"),
            ("B/new.md", "同名"),
            ("repeat.md", "[[old]] ".repeat(6).as_str()),
        ] {
            engine
                .create_note(CreateNoteRequest {
                    rel_path: rel.into(),
                    content: text.into(),
                    ..Default::default()
                })
                .unwrap();
        }
        let simple =
            preview_rename_on_engine(&kb, &mut engine, 0, "old.md", "A/next.md", None, None)
                .unwrap();
        assert_eq!(simple.affected_backlinks, 1);
        assert!(!simple.high_risk);
        assert_eq!(simple.affected_paths, ["repeat.md"]);
        for i in 0..6 {
            engine
                .create_note(CreateNoteRequest {
                    rel_path: format!("ref{i}.md"),
                    content: "[[new]]".into(),
                    ..Default::default()
                })
                .unwrap();
        }
        let none =
            preview_rename_on_engine(&kb, &mut engine, 0, "old.md", "A/new.md", None, Some(false))
                .unwrap();
        assert!(none.affected_paths.is_empty());
        assert!(!none.high_risk);
        let high = preview_rename_on_engine(&kb, &mut engine, 0, "old.md", "A/new.md", None, None)
            .unwrap();
        assert!(high.high_risk);
        assert_eq!(high.affected_backlinks, 7);
        assert_eq!(high.affected_paths.len(), 7);
        assert!(engine.list_history("old.md", 10).unwrap().is_empty());
        engine
            .create_note(CreateNoteRequest {
                rel_path: "late.md".into(),
                content: "[[old]]".into(),
                ..Default::default()
            })
            .unwrap();
        assert!(
            engine
                .rename_note_reviewed(
                    "old.md",
                    "A/new.md",
                    None,
                    "agent",
                    Some(&high.affected_paths)
                )
                .is_err()
        );
        assert!(root.path().join("old.md").exists());
        assert!(!root.path().join("A/new.md").exists());
        assert_eq!(
            fs::read_to_string(root.path().join("late.md")).unwrap(),
            "[[old]]"
        );
        let preview =
            preview_rename_on_engine(&kb, &mut engine, 0, "old.md", "A/new.md", None, None)
                .unwrap();
        let result = engine
            .rename_note_reviewed(
                "old.md",
                "A/new.md",
                None,
                "agent",
                Some(&preview.affected_paths),
            )
            .unwrap();
        assert_eq!(
            preview.affected_paths,
            result
                .updated_files
                .into_iter()
                .map(|f| f.rel_path)
                .collect::<Vec<_>>()
        );
    }
}
