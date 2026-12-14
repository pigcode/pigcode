//! `.pigcode-kb/` versioned JSON meta layer (`manifest.json`, `types/<slug>.json`,
//! `views/<slug>.json`, `templates/<slug>.md`) with strict zero-intrusion lazy injection.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::ulid::validate_slug;

pub const META_DIR_NAME: &str = ".pigcode-kb";
pub const MANIFEST_FILE_NAME: &str = "manifest.json";
pub const SCHEMA_VERSION_V1: u32 = 1;
pub const FORMAT_V1: &str = "pigcode-kb/v1";

/// Default ignore globs applied when scanning a knowledge base directory.
pub fn default_ignore_globs() -> Vec<String> {
    vec![
        ".git/**".to_string(),
        "node_modules/**".to_string(),
        "target/**".to_string(),
        ".obsidian/**".to_string(),
        ".pigcode-kb/**".to_string(),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AssetsStrategy {
    #[default]
    CentralFolder,
    Colocated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetsConfig {
    #[serde(default)]
    pub strategy: AssetsStrategy,
    #[serde(default = "default_assets_dir")]
    pub dir: String,
    #[serde(default)]
    pub dedup_by_hash: bool,
}

fn default_assets_dir() -> String {
    "assets".to_string()
}

impl Default for AssetsConfig {
    fn default() -> Self {
        Self {
            strategy: AssetsStrategy::CentralFolder,
            dir: default_assets_dir(),
            dedup_by_hash: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyNotesConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_daily_dir")]
    pub dir: String,
    #[serde(default = "default_daily_pattern")]
    pub filename_pattern: String,
    #[serde(default)]
    pub template: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_daily_dir() -> String {
    "daily".to_string()
}

fn default_daily_pattern() -> String {
    "{{YYYY}}/{{YYYY}}-{{MM}}-{{DD}}.md".to_string()
}

impl Default for DailyNotesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: default_daily_dir(),
            filename_pattern: default_daily_pattern(),
            template: Some("daily".to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_inbox_dir")]
    pub dir: String,
}

fn default_inbox_dir() -> String {
    "inbox".to_string()
}

impl Default for InboxConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dir: default_inbox_dir(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LinksConfig {
    #[serde(default = "default_true")]
    pub auto_update_on_rename: bool,
}

impl Default for LinksConfig {
    fn default() -> Self {
        Self {
            auto_update_on_rename: true,
        }
    }
}

/// `.pigcode-kb/manifest.json` schema (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KbManifest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_format")]
    pub format: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub assets: AssetsConfig,
    #[serde(default)]
    pub daily_notes: DailyNotesConfig,
    #[serde(default)]
    pub inbox: InboxConfig,
    #[serde(default)]
    pub links: LinksConfig,
    #[serde(default = "default_ignore_globs")]
    pub ignore_globs: Vec<String>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION_V1
}

fn default_format() -> String {
    FORMAT_V1.to_string()
}

impl KbManifest {
    pub fn default_with_name(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            schema_version: SCHEMA_VERSION_V1,
            format: FORMAT_V1.to_string(),
            name: name.into(),
            description: description.into(),
            assets: AssetsConfig::default(),
            daily_notes: DailyNotesConfig::default(),
            inbox: InboxConfig::default(),
            links: LinksConfig::default(),
            ignore_globs: default_ignore_globs(),
        }
    }
}

/// Strong-typed field kinds supported by Pigcode `NoteTypeSchema`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Text,
    Number,
    Boolean,
    Date,
    Datetime,
    Select,
    MultiSelect,
    Relation,
    Url,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOption {
    pub value: String,
    pub label: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldDef {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub options: Vec<SelectOption>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub target_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `.pigcode-kb/types/<slug>.json` note type schema (version 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteTypeSchema {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub default_folder: Option<String>,
    #[serde(default)]
    pub default_template: Option<String>,
    #[serde(default)]
    pub fields: Vec<FieldDef>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViewLayout {
    #[default]
    Table,
    Card,
    Board,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ViewSource {
    #[serde(default)]
    pub note_types: Vec<String>,
    #[serde(default)]
    pub folder_prefix: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterCmp {
    Eq,
    Neq,
    Gt,
    Gte,
    Lt,
    Lte,
    Contains,
    StartsWith,
    In,
    IsEmpty,
    IsNotEmpty,
    WithinDays,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterLogicOp {
    And,
    Or,
    Not,
}

/// Declarative Data View filter AST matching `research/knowledge-base.md` §3.5.
///
/// Serializes as:
/// - `{ "op": "and", "conditions": [...] }`
/// - `{ "op": "or", "conditions": [...] }`
/// - `{ "op": "not", "condition": { ... } }`
/// - `{ "field": "status", "cmp": "neq", "value": "deprecated" }`
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FilterExpr {
    Group(FilterGroupExpr),
    Not(FilterNotExpr),
    Condition(FilterConditionExpr),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterGroupExpr {
    pub op: FilterGroupOp,
    pub conditions: Vec<FilterExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterGroupOp {
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterNotExpr {
    pub op: FilterNotTag,
    pub condition: Box<FilterExpr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterNotTag {
    Not,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterConditionExpr {
    pub field: String,
    pub cmp: FilterCmp,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
}

impl FilterExpr {
    pub fn and(conditions: Vec<FilterExpr>) -> Self {
        Self::Group(FilterGroupExpr {
            op: FilterGroupOp::And,
            conditions,
        })
    }

    pub fn or(conditions: Vec<FilterExpr>) -> Self {
        Self::Group(FilterGroupExpr {
            op: FilterGroupOp::Or,
            conditions,
        })
    }

    pub fn negate(condition: FilterExpr) -> Self {
        Self::Not(FilterNotExpr {
            op: FilterNotTag::Not,
            condition: Box::new(condition),
        })
    }

    pub fn condition(
        field: impl Into<String>,
        cmp: FilterCmp,
        value: Option<serde_json::Value>,
    ) -> Self {
        Self::Condition(FilterConditionExpr {
            field: field.into(),
            cmp,
            value,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortDir {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SortRule {
    pub field: String,
    #[serde(default)]
    pub dir: SortDir,
}

/// `.pigcode-kb/views/<slug>.json` declarative Data View definition (version 1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataViewDef {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub layout: ViewLayout,
    #[serde(default)]
    pub source: ViewSource,
    #[serde(default)]
    pub filter: Option<FilterExpr>,
    #[serde(default)]
    pub sort: Vec<SortRule>,
    #[serde(default)]
    pub group_by: Option<String>,
    #[serde(default)]
    pub columns: Vec<String>,
}

/// A note template stored under `.pigcode-kb/templates/<slug>.md`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateDef {
    pub slug: String,
    pub rel_path: String,
    pub content: String,
}

/// Stateless reader/writer for `.pigcode-kb/` with strict zero-intrusion guarantees on reads.
pub struct MetaStore;

impl MetaStore {
    pub fn meta_dir(kb_root: &Path) -> PathBuf {
        kb_root.join(META_DIR_NAME)
    }

    pub fn manifest_path(kb_root: &Path) -> PathBuf {
        Self::meta_dir(kb_root).join(MANIFEST_FILE_NAME)
    }

    pub fn has_meta_dir(kb_root: &Path) -> bool {
        Self::meta_dir(kb_root).is_dir()
    }

    /// Reads `.pigcode-kb/manifest.json` if present. NEVER creates `.pigcode-kb/` or writes to disk.
    pub fn read_manifest(kb_root: &Path) -> Result<Option<KbManifest>, EngineError> {
        let path = Self::manifest_path(kb_root);
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        let manifest: KbManifest = serde_json::from_str(&raw)?;
        Ok(Some(manifest))
    }

    /// Returns on-disk manifest if present, otherwise an in-memory default WITHOUT touching disk.
    pub fn effective_manifest(
        kb_root: &Path,
        fallback_name: &str,
    ) -> Result<KbManifest, EngineError> {
        if let Some(m) = Self::read_manifest(kb_root)? {
            return Ok(m);
        }
        Ok(KbManifest::default_with_name(fallback_name, ""))
    }

    /// Initializes a brand-new KB directory and writes `.pigcode-kb/manifest.json` immediately.
    pub fn init_new_kb(kb_root: &Path, manifest: &KbManifest) -> Result<(), EngineError> {
        fs::create_dir_all(kb_root)?;
        Self::write_manifest(kb_root, manifest)
    }

    /// Writes `.pigcode-kb/manifest.json` atomically.
    pub fn write_manifest(kb_root: &Path, manifest: &KbManifest) -> Result<(), EngineError> {
        Self::write_manifest_bytes(kb_root, manifest).map(drop)
    }

    /// Return the exact bytes for watcher suppression, including extensions.
    pub fn write_manifest_bytes(
        kb_root: &Path,
        manifest: &KbManifest,
    ) -> Result<Vec<u8>, EngineError> {
        let path = Self::manifest_path(kb_root);
        let previous = match fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        // Keep the typed struct's normal field order on initial creation. This
        // also matches the payload used by lazy schema initialization.
        let mut bytes = if let Some(raw) = previous.as_deref() {
            let _: KbManifest = serde_json::from_slice(raw)?;
            let typed = serde_json::to_value(manifest)?;
            let mut merged = typed.clone();
            merge_manifest_extensions(&mut merged, serde_json::from_slice(raw)?);
            if merged == typed {
                serde_json::to_vec_pretty(manifest)?
            } else {
                serde_json::to_vec_pretty(&merged)?
            }
        } else {
            serde_json::to_vec_pretty(manifest)?
        };
        bytes.push(b'\n');
        atomic_write_checked(&path, &bytes, || {
            let unchanged = match &previous {
                Some(old) => fs::read(&path)? == *old,
                None => !path.try_exists()?,
            };
            if !unchanged {
                return Err(EngineError::InvalidQuery(
                    "写作设置已在外部更新，请刷新后重试。".into(),
                ));
            }
            Ok(())
        })?;
        Ok(bytes)
    }

    /// Lazily initializes `.pigcode-kb/manifest.json` ONLY when an explicit structured meta-layer
    /// write occurs on a previously plain Markdown directory.
    pub fn ensure_manifest_lazy(kb_root: &Path, fallback_name: &str) -> Result<(), EngineError> {
        if !Self::manifest_path(kb_root).is_file() {
            let manifest = KbManifest::default_with_name(fallback_name, "");
            Self::write_manifest(kb_root, &manifest)?;
        }
        Ok(())
    }

    /// Lists all `NoteTypeSchema` definitions in `.pigcode-kb/types/*.json`. Zero-intrusion if absent.
    pub fn list_types(kb_root: &Path) -> Result<Vec<NoteTypeSchema>, EngineError> {
        let dir = Self::meta_dir(kb_root).join("types");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
                let raw = fs::read_to_string(&path)?;
                let schema: NoteTypeSchema = serde_json::from_str(&raw)?;
                items.push(schema);
            }
        }
        items.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(items)
    }

    pub fn read_type(kb_root: &Path, slug: &str) -> Result<Option<NoteTypeSchema>, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("types")
            .join(format!("{slug}.json"));
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        Ok(Some(serde_json::from_str(&raw)?))
    }

    pub fn upsert_type(
        kb_root: &Path,
        fallback_name: &str,
        schema: &NoteTypeSchema,
    ) -> Result<(), EngineError> {
        validate_slug(&schema.slug)?;
        Self::ensure_manifest_lazy(kb_root, fallback_name)?;
        let dir = Self::meta_dir(kb_root).join("types");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", schema.slug));
        let json = serde_json::to_string_pretty(schema)?;
        atomic_write_text(&path, &format!("{json}\n"))
    }

    pub fn delete_type(kb_root: &Path, slug: &str) -> Result<bool, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("types")
            .join(format!("{slug}.json"));
        if !path.is_file() {
            return Ok(false);
        }
        fs::remove_file(&path)?;
        Ok(true)
    }

    /// Lists all `DataViewDef` definitions in `.pigcode-kb/views/*.json`. Zero-intrusion if absent.
    pub fn list_views(kb_root: &Path) -> Result<Vec<DataViewDef>, EngineError> {
        let dir = Self::meta_dir(kb_root).join("views");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("json") {
                let raw = fs::read_to_string(&path)?;
                let view: DataViewDef = serde_json::from_str(&raw)?;
                items.push(view);
            }
        }
        items.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(items)
    }

    pub fn read_view(kb_root: &Path, slug: &str) -> Result<Option<DataViewDef>, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("views")
            .join(format!("{slug}.json"));
        if !path.is_file() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&path)?;
        Ok(Some(serde_json::from_str(&raw)?))
    }

    pub fn upsert_view(
        kb_root: &Path,
        fallback_name: &str,
        view: &DataViewDef,
    ) -> Result<(), EngineError> {
        validate_slug(&view.slug)?;
        Self::ensure_manifest_lazy(kb_root, fallback_name)?;
        let dir = Self::meta_dir(kb_root).join("views");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", view.slug));
        let json = serde_json::to_string_pretty(view)?;
        atomic_write_text(&path, &format!("{json}\n"))
    }

    pub fn delete_view(kb_root: &Path, slug: &str) -> Result<bool, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("views")
            .join(format!("{slug}.json"));
        if !path.is_file() {
            return Ok(false);
        }
        fs::remove_file(&path)?;
        Ok(true)
    }

    /// Lists all templates in `.pigcode-kb/templates/*.md`. Zero-intrusion if absent.
    pub fn list_templates(kb_root: &Path) -> Result<Vec<TemplateDef>, EngineError> {
        let dir = Self::meta_dir(kb_root).join("templates");
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("md") {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if validate_slug(stem).is_err() {
                    continue;
                }
                let content = fs::read_to_string(&path)?;
                items.push(TemplateDef {
                    slug: stem.to_string(),
                    rel_path: format!("{META_DIR_NAME}/templates/{stem}.md"),
                    content,
                });
            }
        }
        items.sort_by(|a, b| a.slug.cmp(&b.slug));
        Ok(items)
    }

    pub fn read_template(kb_root: &Path, slug: &str) -> Result<Option<TemplateDef>, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("templates")
            .join(format!("{slug}.md"));
        if !path.is_file() {
            return Ok(None);
        }
        let content = fs::read_to_string(&path)?;
        Ok(Some(TemplateDef {
            slug: slug.to_string(),
            rel_path: format!("{META_DIR_NAME}/templates/{slug}.md"),
            content,
        }))
    }

    pub fn upsert_template(
        kb_root: &Path,
        fallback_name: &str,
        slug: &str,
        content: &str,
    ) -> Result<TemplateDef, EngineError> {
        validate_slug(slug)?;
        Self::ensure_manifest_lazy(kb_root, fallback_name)?;
        let dir = Self::meta_dir(kb_root).join("templates");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{slug}.md"));
        atomic_write_text(&path, content)?;
        Ok(TemplateDef {
            slug: slug.to_string(),
            rel_path: format!("{META_DIR_NAME}/templates/{slug}.md"),
            content: content.to_string(),
        })
    }

    pub fn delete_template(kb_root: &Path, slug: &str) -> Result<bool, EngineError> {
        validate_slug(slug)?;
        let path = Self::meta_dir(kb_root)
            .join("templates")
            .join(format!("{slug}.md"));
        if !path.is_file() {
            return Ok(false);
        }
        fs::remove_file(&path)?;
        Ok(true)
    }
}

fn merge_manifest_extensions(current: &mut serde_json::Value, previous: serde_json::Value) {
    if let (Some(object), serde_json::Value::Object(old)) = (current.as_object_mut(), previous) {
        for (key, value) in old {
            if let Some(child) = object.get_mut(&key) {
                merge_manifest_extensions(child, value);
            } else {
                object.insert(key, value);
            }
        }
    }
}

/// Writes UTF-8 text atomically via sibling temp file + rename.
pub(crate) fn atomic_write_text(path: &Path, content: &str) -> Result<(), EngineError> {
    atomic_write_bytes(path, content.as_bytes())
}

/// Writes raw bytes atomically via sibling temp file + rename.
pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    atomic_write_checked(path, bytes, || Ok(()))
}

/// Publish a new file without a check-then-replace race with external programs.
/// The temporary file lives on the same volume as the destination.
pub(crate) fn atomic_create(path: &Path, bytes: &[u8], rel: &str) -> Result<(), EngineError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = tempfile::Builder::new()
        .prefix(".pigcode-kb-tmp-")
        .tempfile_in(path.parent().unwrap_or_else(|| Path::new(".")))?;
    file.write_all(bytes)?;
    file.as_file().sync_data()?;
    file.persist_noclobber(path)
        .map_err(|err| match err.error.kind() {
            std::io::ErrorKind::AlreadyExists => EngineError::AlreadyExists(rel.to_owned()),
            _ => EngineError::Io(err.error),
        })?;
    Ok(())
}

/// Stage in the same directory, then verify the original immediately before
/// replacing it. A rejected update must not leave a draft file in the vault.
pub fn atomic_write_checked(
    path: &Path,
    bytes: &[u8],
    verify: impl FnOnce() -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    atomic_write_like(path, path, bytes, verify)
}

/// When a rewrite also moves the note, its permissions belong to the source
/// file. Set them on the temporary file before writing any private content.
pub(crate) fn atomic_write_like(
    path: &Path,
    permissions_from: &Path,
    bytes: &[u8],
    verify: impl FnOnce() -> Result<(), EngineError>,
) -> Result<(), EngineError> {
    let staged = StagedWrite::prepare(path, permissions_from, bytes)?;
    verify()?;
    staged.commit()
}

/// Stage in a sibling file so the final replace never crosses filesystems.
/// Dropping an uncommitted stage also cleans up a partially written file.
pub(crate) struct StagedWrite {
    temporary: Option<PathBuf>,
    destination: PathBuf,
}

impl StagedWrite {
    pub(crate) fn prepare(
        path: &Path,
        permissions_from: &Path,
        bytes: &[u8],
    ) -> Result<Self, EngineError> {
        #[cfg(not(unix))]
        let _ = permissions_from;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("tmp");
        let temporary =
            path.with_file_name(format!(".{name}.{}.tmp", crate::ulid::generate_ulid()));
        let mut file = fs::File::create_new(&temporary)?;
        let staged = Self {
            temporary: Some(temporary),
            destination: path.to_path_buf(),
        };
        let write_result = (|| -> Result<(), EngineError> {
            #[cfg(unix)]
            if let Ok(meta) = fs::symlink_metadata(permissions_from)
                && meta.is_file()
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(
                    meta.permissions().mode() & 0o777,
                ))?;
            }
            file.write_all(bytes)?;
            Ok(())
        })();
        drop(file);
        write_result?;
        Ok(staged)
    }

    pub(crate) fn commit(mut self) -> Result<(), EngineError> {
        if let Some(tmp) = &self.temporary {
            fs::rename(tmp, &self.destination)?;
            self.temporary = None;
        }
        Ok(())
    }
}

impl Drop for StagedWrite {
    fn drop(&mut self) {
        if let Some(tmp) = &self.temporary {
            drop(fs::remove_file(tmp));
        }
    }
}

/// Checks whether a POSIX relative path matches any ignore glob pattern (supports `**`, `*`, `?`).
/// Always ignores `.pigcode-kb` and `.git` internal metadata directories.
pub fn should_ignore_rel_path(rel_path: &str, ignore_globs: &[String]) -> bool {
    if crate::ulid::is_reserved_internal_path(rel_path) {
        return true;
    }
    ignore_globs.iter().any(|pat| {
        glob_match(pat, rel_path)
            || pat
                .strip_suffix("/**")
                .is_some_and(|dir| rel_path == dir || rel_path.starts_with(&format!("{dir}/")))
    })
}

/// Pure-Rust glob matcher supporting `**`, `*` (single segment), and `?`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = text.split('/').collect();
    glob_match_segments(&p_segs, &t_segs)
}

fn glob_match_segments(pat: &[&str], text: &[&str]) -> bool {
    match (pat.first(), text.first()) {
        (None, None) => true,
        (Some(&"**"), _) => {
            glob_match_segments(&pat[1..], text)
                || (!text.is_empty() && glob_match_segments(pat, &text[1..]))
        }
        (Some(p), Some(t)) => segment_match(p, t) && glob_match_segments(&pat[1..], &text[1..]),
        _ => false,
    }
}

fn segment_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
