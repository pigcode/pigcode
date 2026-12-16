//! Canonical Pigcode Knowledge Base (`kb.*`) domain identifiers, enums, DTOs,
//! JSON-RPC 2.0 request/response payloads, and real-time notification payloads.

mod ask;
pub use ask::*;
mod manual;
pub use manual::*;
mod review;
pub use review::*;
mod board;
pub use board::*;
mod setup;
pub use setup::*;

use std::collections::BTreeMap;
use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::{DeviceRole, HostId, ProjectId, RunId, ThreadId};

/// Current `.pigcode-kb/` versioned JSON meta-layer schema version.
pub const KB_SCHEMA_VERSION: u32 = 1;

/// Maximum raw asset chunk payload size per `kb.asset.uploadChunk` / `kb.asset.readChunk` call
/// (32 KiB raw; after base64 expansion ~43.7 KiB + JSON envelope stays safely below the
/// 65,519-byte Noise plaintext frame ceiling).
pub const KB_ASSET_MAX_CHUNK_BYTES: usize = 32 * 1024;

/// Default soft-delete trash retention period in days.
pub const KB_DEFAULT_TRASH_RETENTION_DAYS: u32 = 30;

/// Default maximum hits returned by `kb.search` when `limit` is omitted.
pub const KB_DEFAULT_SEARCH_LIMIT: u32 = 50;

/// Default maximum rows returned per page by `kb.view.query` when `limit` is omitted.
pub const KB_DEFAULT_VIEW_PAGE_SIZE: u32 = 100;

// ---------------------------------------------------------------------------
// Strongly-Typed Identifiers
// ---------------------------------------------------------------------------

/// Strongly-typed Knowledge Base identifier (`kb_<ulid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct KbId(pub String);

impl AsRef<str> for KbId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KbId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Strongly-typed Knowledge Base snapshot identifier (`snap_<ulid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct KbSnapshotId(pub String);

impl AsRef<str> for KbSnapshotId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KbSnapshotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Strongly-typed Knowledge Base soft-delete trash entry identifier (`tr_<ulid>`).
#[derive(
    Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct KbTrashId(pub String);

impl AsRef<str> for KbTrashId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KbTrashId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// ---------------------------------------------------------------------------
// Canonical Enums
// ---------------------------------------------------------------------------

/// Agent write-permission tier applied to a Knowledge Base (global default or per-project override).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAgentPolicy {
    #[default]
    ReadOnly,
    ApprovalWrite,
    AutoWrite,
}

/// Category of Knowledge Base registry, configuration, mount, or reindex lifecycle change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbChangeKind {
    Created,
    Registered,
    Updated,
    Unregistered,
    MountChanged,
    ReindexProgress,
    ReindexCompleted,
}

/// Category of individual note mutation broadcast via `kb.noteChanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbNoteChangeKind {
    Created,
    Updated,
    Renamed,
    Deleted,
    Restored,
    External,
}

/// Category of `.pigcode-kb/` meta-layer change broadcast via `kb.schemaChanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbSchemaChangeKind {
    Manifest,
    NoteType,
    DataView,
    Template,
}

/// Supported strong-typed property field kinds in a `KbNoteType` schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbFieldKind {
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

/// Soft-validation diagnostic categories emitted for typed note properties without blocking edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbDiagnosticKind {
    MissingRequired,
    TypeMismatch,
    UnknownOption,
    BrokenRelation,
}

/// Display layout mode for a declarative `KbDataView`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbViewLayout {
    #[default]
    Table,
    Card,
    Board,
}

/// Comparison operator supported inside `KbFilterExpr::Condition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbFilterOp {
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

/// Sort direction for a `KbSortRule`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbSortDirection {
    #[default]
    Asc,
    Desc,
}

/// Directed link kind stored in the per-KB link graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbLinkKind {
    Wikilink,
    Embed,
    Relation,
    MarkdownLink,
}

/// Indexed intra-note anchor kind (`#heading` or `^block-id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAnchorKind {
    Heading,
    Block,
}

/// Trigger reason recorded on each zstd-compressed note history snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbSnapshotReason {
    Periodic,
    AgentWrite,
    RenameRefactor,
    PreDelete,
    Manual,
}

/// Entry kind inside a Knowledge Base soft-delete trash bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbTrashItemKind {
    Note,
    Asset,
}

/// Node type within a `kb.tree` hierarchical directory listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbTreeNodeKind {
    Folder,
    Note,
    Asset,
}

/// Storage placement strategy for newly uploaded Knowledge Base assets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbAssetStrategy {
    #[default]
    CentralFolder,
    SameFolder,
    Subfolder,
}

/// Supported external source formats for the one-way `kb.importExternal` wizard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbImportSourceKind {
    ObsidianVault,
    MarkdownFolder,
}

// ---------------------------------------------------------------------------
// Registry, Mount & Manifest DTOs
// ---------------------------------------------------------------------------

/// Explicit association mounting a Knowledge Base onto a same-host Project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbProjectMount {
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_policy_override: Option<KbAgentPolicy>,
    pub mounted_at: String,
}

/// Knowledge Base summary shared across Desktop and Mobile (with `rootPath` redacted for Mobile).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSummary {
    pub id: KbId,
    pub host_id: HostId,
    pub name: String,
    /// Host-local absolute root directory path (strictly redacted to `None` for Mobile clients).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    pub description: String,
    pub global_enabled: bool,
    pub default_agent_policy: KbAgentPolicy,
    pub trash_retention_days: u32,
    pub has_meta_layer: bool,
    /// Effective writing preferences on the owning host. Desktop only.
    /// Older hosts may omit this field. Absence must never authorize a reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<Box<KbManifest>>,
    /// Relative quick-capture directory, also safe for mobile. An empty
    /// string means the library root, older hosts omit this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_dir: Option<String>,
    pub note_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounted_projects: Vec<KbProjectMount>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_counts: Vec<KbReviewCount>,
    pub created_at: String,
    pub updated_at: String,
}

impl KbSummary {
    /// Returns a role-appropriate copy, strictly redacting `root_path` for Mobile clients.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut copy = self.clone();
        if role == DeviceRole::Mobile {
            copy.root_path = None;
            copy.manifest = None;
        }
        copy
    }
}

/// Asset storage policy stored in `.pigcode-kb/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetConfig {
    pub strategy: KbAssetStrategy,
    pub dir: String,
    #[serde(default)]
    pub dedup_by_hash: bool,
}

/// Daily note convention stored in `.pigcode-kb/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDailyNotesConfig {
    pub enabled: bool,
    pub dir: String,
    pub filename_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

/// Inbox convention stored in `.pigcode-kb/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbInboxConfig {
    pub enabled: bool,
    pub dir: String,
}

/// Link refactoring behavior stored in `.pigcode-kb/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbLinksConfig {
    pub auto_update_on_rename: bool,
}

/// Canonical `.pigcode-kb/manifest.json` configuration DTO.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbManifest {
    pub schema_version: u32,
    pub format: String,
    pub name: String,
    pub description: String,
    pub assets: KbAssetConfig,
    pub daily_notes: KbDailyNotesConfig,
    pub inbox: KbInboxConfig,
    pub links: KbLinksConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_globs: Vec<String>,
}

// ---------------------------------------------------------------------------
// Strong-Typed Note Schema & Soft Validation DTOs
// ---------------------------------------------------------------------------

/// Selectable option value inside a `select` or `multi_select` `KbFieldDef`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSelectOption {
    pub value: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Strong-typed field declaration belonging to a `KbNoteType`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbFieldDef {
    pub key: String,
    pub label: String,
    pub kind: KbFieldKind,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<KbSelectOption>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Versioned `.pigcode-kb/types/<slug>.json` note type schema definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteType {
    pub schema_version: u32,
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_folder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_template: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<KbFieldDef>,
}

/// Non-blocking soft-validation diagnostic for a single note frontmatter property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbPropertyDiagnostic {
    pub field_key: String,
    pub kind: KbDiagnosticKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<String>,
}

// ---------------------------------------------------------------------------
// Tree, Note, Anchor & Optimistic Conflict DTOs
// ---------------------------------------------------------------------------

/// A selected reference belongs to exactly one host and library. Its value
/// is the note path, folder, tag, type slug or library name seen on selection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTurnRef {
    pub host_id: HostId,
    pub kb_id: KbId,
    pub kind: KbReferenceKind,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    /// Required for a selected path-only note. Never inferred from a reused path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum KbReferenceKind {
    Kb,
    Note,
    Folder,
    Tag,
    Type,
}

impl KbReferenceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kb => "kb",
            Self::Note => "note",
            Self::Folder => "folder",
            Self::Tag => "tag",
            Self::Type => "type",
        }
    }
}

/// Provenance metadata linking a distilled note back to its originating thread/run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteSource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_id: Option<HostId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    /// Event sequences are scoped to this host and thread, never list indices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_seq: Option<u64>,
    /// Actual excerpts, in display order. A multi-run note has no single runId.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub item_seqs: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<bool>,
}

/// Heading or explicit block anchor extracted from a note for outline and deep-link navigation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAnchor {
    pub kind: KbAnchorKind,
    pub anchor_id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    pub line_no: u32,
}

/// Recursive directory tree node returned by `kb.tree` (uses canonical POSIX `relPath` only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTreeNode {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    pub kind: KbTreeNodeKind,
    pub name: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<KbTreeNode>,
}

/// Compact indexed metadata summary of a single note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    pub note_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_id: Option<String>,
    pub rel_path: String,
    pub folder: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub revision: u64,
    pub byte_size: u64,
    pub word_count: u64,
    pub backlink_count: u64,
    pub outlink_count: u64,
    pub has_frontmatter: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Full note payload including raw Markdown, body, parsed properties, soft diagnostics, and anchors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteDetail {
    pub summary: KbNoteSummary,
    pub raw_content: String,
    pub body: String,
    pub content_sha256: String,
    /// Parsed frontmatter properties keyed by property name (`{}` when absent).
    pub properties: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<KbNoteSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<KbAnchor>,
}

/// Structured detail attached to `ErrorCode::Conflict` when optimistic `baseRevision` checks fail.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbConflictDetail {
    pub kb_id: KbId,
    pub note_key: String,
    pub rel_path: String,
    pub expected_revision: u64,
    pub current_revision: u64,
    pub remote_note: KbNoteDetail,
}

// ---------------------------------------------------------------------------
// Declarative Data View DTOs
// ---------------------------------------------------------------------------

/// Input scope narrowing which notes enter a `KbDataView`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewSource {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

/// Declarative boolean AST evaluated authoritatively by the Host for views and structured search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum KbFilterExpr {
    And {
        conditions: Vec<KbFilterExpr>,
    },
    Or {
        conditions: Vec<KbFilterExpr>,
    },
    Not {
        condition: Box<KbFilterExpr>,
    },
    Condition {
        field: String,
        cmp: KbFilterOp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
}

/// Single sort key applied to a `KbDataView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSortRule {
    pub field: String,
    pub dir: KbSortDirection,
}

/// Versioned `.pigcode-kb/views/<slug>.json` declarative data view definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDataView {
    pub schema_version: u32,
    pub slug: String,
    pub name: String,
    pub layout: KbViewLayout,
    pub source: KbViewSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<KbFilterExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sort: Vec<KbSortRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub columns: Vec<String>,
}

/// Single materialized row inside a `KbViewQueryResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewRow {
    pub note: KbNoteSummary,
    /// Resolved column values keyed by column/property name (including `$` computed meta fields).
    pub values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<KbPropertyDiagnostic>,
}

/// Grouped bucket returned for `board` (or grouped `table`/`card`) `KbDataView` queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub label: String,
    pub total_count: u64,
    pub rows: Vec<KbViewRow>,
}

/// Authoritative query result returned by `kb.view.query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewQueryResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<KbDataView>,
    pub columns: Vec<String>,
    pub total_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<KbViewRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<KbViewGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

// ---------------------------------------------------------------------------
// Links & Graph DTOs
// ---------------------------------------------------------------------------

/// Incoming reference pointing to a target note returned by `kb.links.backlinks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBacklinkItem {
    pub source_note_key: String,
    pub source_rel_path: String,
    pub source_title: String,
    pub raw_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub kind: KbLinkKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_no: Option<u32>,
}

/// Outgoing reference emitted by a note returned by `kb.links.outlinks`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbOutlinkItem {
    pub raw_target: String,
    pub normalized_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub kind: KbLinkKind,
    pub is_ghost: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_end: Option<u64>,
}

/// Compact graph vertex returned by `kb.graph.local` and `kb.graph.global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphNode {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub is_ghost: bool,
    pub degree: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<String>,
}

/// Directed graph edge returned by `kb.graph.local` and `kb.graph.global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphEdge {
    pub source: String,
    pub target: String,
    pub kind: KbLinkKind,
    pub weight: u32,
}

/// Cluster metadata grouping related nodes in a global Knowledge Base graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphCluster {
    pub id: String,
    pub label: String,
    pub node_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Compact graph payload returned by both `kb.graph.local` and `kb.graph.global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphResult {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub center_node_id: Option<String>,
    pub nodes: Vec<KbGraphNode>,
    pub edges: Vec<KbGraphEdge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clusters: Vec<KbGraphCluster>,
    #[serde(default)]
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// Search DTOs
// ---------------------------------------------------------------------------

/// A composer lookup is limited to a specific host and the libraries
/// available to its destination project. No project means global only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbMentionScope {
    pub host_id: HostId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

/// Location in the Markdown body (excluding YAML). Verify both the note
/// version and the block digest before selecting it in a local editor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSearchPassage {
    pub block_index: u32,
    pub block_sha256: String,
    /// Offered only when the nearest enclosing heading has a unique name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headings: Vec<String>,
}

/// Structured hybrid search query combining FTS5 lexical text, metadata filters, and graph proximity.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSearchQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention_scope: Option<KbMentionScope>,
    /// Match every space-separated term across path, aliases, tags and text.
    /// Exclude graph-only and partial identifier hits when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_all: Option<bool>,
    /// A sidebar only needs metadata. Omit previews and avoid reading bodies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_snippets: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<KbFilterExpr>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near_note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// Ranked hit returned by `kb.search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSearchHit {
    pub kb_id: KbId,
    pub note: KbNoteSummary,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_terms: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passage: Option<KbSearchPassage>,
}

impl KbSearchHit {
    #[must_use]
    pub fn via_graph(&self) -> bool {
        self.matched_fields.iter().any(|field| field == "graph")
    }
}

// ---------------------------------------------------------------------------
// History Snapshot & Soft-Delete Trash DTOs
// ---------------------------------------------------------------------------

/// Metadata summary of a zstd-compressed note history snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSnapshotSummary {
    pub id: KbSnapshotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
    pub note_key: String,
    pub rel_path: String,
    pub revision: u64,
    pub reason: KbSnapshotReason,
    pub actor: String,
    pub byte_size: u64,
    pub created_at: String,
}

/// Soft-deleted note or asset waiting in a Knowledge Base trash bin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTrashItem {
    pub id: KbTrashId,
    pub item_kind: KbTrashItemKind,
    pub original_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_id: Option<String>,
    pub title: String,
    pub byte_size: u64,
    pub deleted_by: String,
    pub deleted_at: String,
    pub expires_at: String,
}

// ---------------------------------------------------------------------------
// Templates, Bookmarks, Assets, Distill & Import DTOs
// ---------------------------------------------------------------------------

/// Summary of a `.pigcode-kb/templates/<slug>.md` template file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTemplateSummary {
    pub slug: String,
    pub name: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<String>,
}

/// Host-persisted cross-device Knowledge Base bookmark entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBookmarkItem {
    pub target: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Indexed metadata of a binary/media asset inside a Knowledge Base.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetSummary {
    pub rel_path: String,
    pub mime_type: String,
    pub byte_size: u64,
    pub sha256: String,
}

/// Preview draft assembled by `kb.distill.preview` from a Thread or Run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillDraft {
    pub kb_id: KbId,
    pub suggested_rel_path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Pre-filled structured properties (`{}` when empty).
    pub properties: BTreeMap<String, Value>,
    pub body: String,
    pub source: KbNoteSource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<KbPropertyDiagnostic>,
    /// Absent on hosts that do not support scoped extraction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extraction: Option<KbDistillExtraction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillExtraction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_status: Option<crate::domain::RunStatus>,
    pub omitted_items: u32,
    pub truncated_items: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_template: Option<String>,
}

/// Summary report returned after one-way external migration via `kb.importExternal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbImportReport {
    pub kb: KbSummary,
    pub notes_imported: u64,
    pub assets_imported: u64,
    pub links_rewritten: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// Desktop-Only KB Management RPC Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbCreateParams {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<KbAgentPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_retention_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbCreateResult {
    pub kb: KbSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbRegisterParams {
    pub root_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<KbAgentPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_retention_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbRegisterResult {
    pub kb: KbSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnregisterParams {
    pub kb_id: KbId,
    #[serde(default)]
    pub delete_files: bool,
    /// Must match the Knowledge Base name when `delete_files == true` before disk files are deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnregisterResult {
    pub unregistered: bool,
    #[serde(default)]
    pub deleted_files: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbConfigureParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<KbAgentPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_retention_days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<KbManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbConfigureResult {
    pub kb: KbSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbMountProjectParams {
    pub kb_id: KbId,
    pub project_id: ProjectId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_policy_override: Option<KbAgentPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbMountProjectResult {
    pub kb: KbSummary,
    pub mount: KbProjectMount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnmountProjectParams {
    pub kb_id: KbId,
    pub project_id: ProjectId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnmountProjectResult {
    pub unmounted: bool,
    pub kb: KbSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReindexParams {
    pub kb_id: KbId,
    #[serde(default)]
    pub full_rebuild: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbReindexResult {
    pub kb_id: KbId,
    pub indexed_notes: u64,
    pub indexed_assets: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbImportExternalParams {
    pub source_path: String,
    pub source_kind: KbImportSourceKind,
    pub target_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent_policy: Option<KbAgentPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbImportExternalResult {
    pub report: KbImportReport,
}

// ---------------------------------------------------------------------------
// Shared KB RPC Payloads (Desktop + Mobile)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<ProjectId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbListResult {
    /// False on older hosts that would silently discard kbRefs.
    #[serde(default)]
    pub supports_turn_refs: bool,
    pub kbs: Vec<KbSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTreeParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_assets: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTreeResult {
    pub kb_id: KbId,
    pub root: Vec<KbTreeNode>,
    pub total_notes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSubscribeParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSubscribeResult {
    pub subscribed: bool,
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnsubscribeParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbUnsubscribeResult {
    pub unsubscribed: bool,
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteReadParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteReadResult {
    pub note: KbNoteDetail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteCreateParams {
    /// Stable across retries of exactly this write. Scope includes the authenticated device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    pub kb_id: KbId,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<KbNoteSource>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteCreateResult {
    pub note: KbNoteDetail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteUpdateParams {
    /// Stable across retries of exactly this write. Scope includes the authenticated device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    pub kb_id: KbId,
    pub rel_path: String,
    /// Required optimistic concurrency revision; mismatch fails with `ErrorCode::Conflict` + `KbConflictDetail`.
    pub base_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_reason: Option<KbSnapshotReason>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteUpdateResult {
    pub note: KbNoteDetail,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<KbSnapshotId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteRenameParams {
    pub kb_id: KbId,
    pub from_rel_path: String,
    pub to_rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_links: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteRenameResult {
    pub note: KbNoteDetail,
    pub updated_backlinks: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteDeleteParams {
    pub kb_id: KbId,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteDeleteResult {
    pub deleted: bool,
    pub trash_item: KbTrashItem,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<KbSnapshotId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteRestoreParams {
    pub kb_id: KbId,
    pub trash_id: KbTrashId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_rel_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteRestoreResult {
    pub restored: bool,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<KbNoteDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTrashListParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTrashListResult {
    pub kb_id: KbId,
    pub items: Vec<KbTrashItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTrashPurgeParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_id: Option<KbTrashId>,
    #[serde(default)]
    pub purge_expired_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTrashPurgeResult {
    pub purged_count: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryListParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryListResult {
    pub kb_id: KbId,
    pub snapshots: Vec<KbSnapshotSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryDiffParams {
    pub kb_id: KbId,
    pub snapshot_id: KbSnapshotId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against_snapshot_id: Option<KbSnapshotId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryDiffResult {
    pub snapshot: KbSnapshotSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against_snapshot_id: Option<KbSnapshotId>,
    pub unified_diff: String,
    pub snapshot_content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryRestoreParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<KbSnapshotId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbHistoryRestoreResult {
    pub restored_count: u64,
    pub restored_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_batch_group_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSearchParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb_id: Option<KbId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kb_ids: Vec<KbId>,
    pub query: KbSearchQuery,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSearchResult {
    pub hits: Vec<KbSearchHit>,
    pub total_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbLinksBacklinksParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbLinksBacklinksResult {
    pub kb_id: KbId,
    pub note_key: String,
    pub backlinks: Vec<KbBacklinkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbLinksOutlinksParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbLinksOutlinksResult {
    pub kb_id: KbId,
    pub note_key: String,
    pub outlinks: Vec<KbOutlinkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphLocalParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_ghosts: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbGraphGlobalParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_ghosts: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub note_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_nodes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeListParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeListResult {
    pub kb_id: KbId,
    pub types: Vec<KbNoteType>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeUpsertParams {
    pub kb_id: KbId,
    pub note_type: KbNoteType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeUpsertResult {
    pub kb_id: KbId,
    pub note_type: KbNoteType,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeDeleteParams {
    pub kb_id: KbId,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTypeDeleteResult {
    pub deleted: bool,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewListParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewListResult {
    pub kb_id: KbId,
    pub views: Vec<KbDataView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewQueryParams {
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_view: Option<KbDataView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewUpsertParams {
    pub kb_id: KbId,
    pub view: KbDataView,
    /// The last saved definition the editor read. Reject stale updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_view: Option<Box<KbDataView>>,
    /// Reject a create if another client already saved this slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewUpsertResult {
    pub kb_id: KbId,
    pub view: KbDataView,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewDeleteParams {
    pub kb_id: KbId,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbViewDeleteResult {
    pub deleted: bool,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTemplateListParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTemplateListResult {
    pub kb_id: KbId,
    pub templates: Vec<KbTemplateSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTemplateApplyParams {
    pub kb_id: KbId,
    pub slug: String,
    pub target_rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_note: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTemplateApplyResult {
    pub rel_path: String,
    pub rendered_content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<KbNoteDetail>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDailyOpenParams {
    pub kb_id: KbId,
    /// Optional calendar date `YYYY-MM-DD`; defaults to today in the Host's local timezone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_if_missing: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDailyOpenResult {
    pub created: bool,
    pub note: KbNoteDetail,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBookmarksListParams {
    pub kb_id: KbId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBookmarksListResult {
    pub kb_id: KbId,
    pub items: Vec<KbBookmarkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBookmarksSetParams {
    pub kb_id: KbId,
    /// Legacy clients replace the list. New clients editing one note name it
    /// so the host can merge the intent into its authoritative list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_note: Option<String>,
    pub items: Vec<KbBookmarkItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbBookmarksSetResult {
    pub kb_id: KbId,
    pub items: Vec<KbBookmarkItem>,
}

/// Chunked asset upload respecting the 64 KiB Noise frame cap (max 32 KiB raw payload per chunk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetUploadChunkParams {
    pub kb_id: KbId,
    pub upload_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub total_bytes: u64,
    pub offset: u64,
    /// Base64-encoded chunk bytes (decoded byte length must be `<= KB_ASSET_MAX_CHUNK_BYTES`).
    pub data_base64: String,
    /// SHA-256 hex digest of the complete asset, verified by the Host on `is_final == true`.
    pub sha256: String,
    pub is_final: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetUploadChunkResult {
    pub upload_id: String,
    pub bytes_received: u64,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<KbAssetSummary>,
}

/// Chunked asset download respecting the 64 KiB Noise frame cap with `sha256` LRU cache skip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetReadChunkParams {
    pub kb_id: KbId,
    pub rel_path: String,
    pub offset: u64,
    /// Maximum raw chunk size in bytes (clamped by Host to `<= KB_ASSET_MAX_CHUNK_BYTES`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u32>,
    /// Optional client-cached SHA-256 hex digest; matching Host digest returns `notModified = true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_none_match_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbAssetReadChunkResult {
    pub asset: KbAssetSummary,
    pub offset: u64,
    pub chunk_bytes: u32,
    pub data_base64: String,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u64>,
    #[serde(default)]
    pub not_modified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillPreviewParams {
    pub kb_id: KbId,
    pub thread_id: ThreadId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<RunId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// The main assistant message the user chose. It pins its own run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_seq: Option<u64>,
    /// Bypass a note type's default template.
    #[serde(default)]
    pub plain: bool,
    /// Request all eligible excerpts, without the compact preview budget.
    #[serde(default)]
    pub full_text: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillPreviewResult {
    pub draft: KbDistillDraft,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillCommitParams {
    pub kb_id: KbId,
    pub rel_path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_type: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub properties: Option<BTreeMap<String, Value>>,
    pub body: String,
    pub source: KbNoteSource,
    #[serde(default)]
    pub confirm_partial: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbDistillCommitResult {
    pub note: KbNoteDetail,
}

// ---------------------------------------------------------------------------
// Real-Time KB Notification Payloads
// ---------------------------------------------------------------------------

/// Payload for `kb.changed` notifications (registry, configuration, mount, or reindex updates).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbChangedParams {
    pub kb_id: KbId,
    pub kind: KbChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kb: Option<KbSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexed_notes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_notes: Option<u64>,
}

impl KbChangedParams {
    /// Returns a role-appropriate copy, redacting host paths inside `kb` for Mobile clients.
    #[must_use]
    pub fn for_role(&self, role: DeviceRole) -> Self {
        let mut copy = self.clone();
        copy.kb = copy.kb.as_ref().map(|summary| summary.for_role(role));
        copy
    }
}

/// Payload for `kb.noteChanged` notifications (live note hot-reload & conflict detection).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbNoteChangedParams {
    pub kb_id: KbId,
    pub note_key: String,
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_rel_path: Option<String>,
    pub revision: u64,
    pub kind: KbNoteChangeKind,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_group_id: Option<String>,
}

/// Payload for `kb.schemaChanged` notifications (manifest, note type, data view, or template updates).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbSchemaChangedParams {
    pub kb_id: KbId,
    pub kind: KbSchemaChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default)]
    pub removed: bool,
}

/// Submit an immutable quick-capture revision, or check its receipt by
/// omitting both stem and body. Receipt probes never create notes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbCaptureParams {
    pub kb_id: KbId,
    pub capture_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbCaptureResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_path: Option<String>,
}

/// A checkbox in a specific saved revision, identified by its source block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    pub rel_path: String,
    pub block_index: u32,
    pub line: u32,
    pub label: String,
    pub checked: bool,
    pub revision: u64,
    pub content_sha256: String,
}

/// Offset is relative to the filtered task stream in source order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskListParams {
    /// The viewer's local calendar date, ISO YYYY-MM-DD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub today: Option<String>,
    /// Only incomplete tasks due today or overdue, relative to today.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    pub kb_id: KbId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// Counts cover all matches for the search terms, before filtering by state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskListResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_today: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overdue: Option<u64>,
    pub kb_id: KbId,
    pub items: Vec<KbTaskItem>,
    pub total: u64,
    pub remaining: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskSetCheckedParams {
    pub kb_id: KbId,
    pub rel_path: String,
    pub block_index: u32,
    pub checked: bool,
    pub base_revision: u64,
    pub expected_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskSetCheckedResult {
    pub revision: u64,
    pub content_sha256: String,
}

/// Only the deadline changes. The checked value must match the source.
/// A missing due date explicitly clears it. Returns KbTaskSetCheckedResult.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KbTaskSetDueParams {
    pub target: KbTaskSetCheckedParams,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
}
