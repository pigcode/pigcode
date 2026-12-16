//! `pigcode-kb` — Pigcode Knowledge Base Core.
//!
//! Gate 0 (Live Preview editor core):
//! - [`DocumentBuffer`]: stable `BlockId` block-stream document model, lossless Markdown
//!   serialization, incremental re-parsing, cross-block selection/edit operations, and unified
//!   cross-block Undo/Redo command stack.
//! - [`parser`]: normalized Pigcode Markdown block & inline parser.
//! - [`project_block`]: pure deterministic Live Preview projection engine.
//! - [`benchmark`]: standardized 10,000-line (~500 KB) mixed CJK/English stress document generator.
//! - [`fixtures`]: shared cross-language golden JSON fixture schema types.
//!
//! Slice 1 (Native structured KB persistence, schema, indexing, graph, views, refactor, snapshots & trash):
//! - [`ulid`]: Crockford Base32 ULID generator (`kb_`, `nt_`, `snap_`, `tr_`, `bg_`) & path security.
//! - [`meta`]: `.pigcode-kb/` versioned JSON meta layer (`manifest.json`, `types/`, `views/`, `templates/`)
//!   with strict zero-intrusion lazy injection.
//! - [`yaml_fm`]: lossless YAML frontmatter parser/writer & strong-typed Schema soft validator.
//! - [`index`]: isolated per-KB WAL SQLite index (`index.sqlite`) + hybrid CJK/English `SearchProvider`.
//! - [`graph`]: backlinks, outlinks, local N-hop & global knowledge graph queries.
//! - [`views`]: declarative JSON AST Data View query engine (`table`, `card`, `board`).
//! - [`refactor`]: rename/move auto-refactor with shortest unique path, collision disambiguation & batch rollback.
//! - [`snapshots`]: zstd-compressed snapshots, pure-Rust unified diff, and soft-delete trash.
//! - [`engine`]: high-level [`KbEngine`] facade, daily notes, and template variable expansion.

pub mod benchmark;
pub mod capture;
pub mod document;
pub mod engine;
pub mod error;
pub mod fixtures;
pub mod graph;
pub mod importer;
pub mod index;
pub mod manual;
pub mod meta;
pub mod model;
pub mod parser;
pub mod passage;
pub mod preview;
pub mod projection;
pub mod refactor;
mod retrieval;
pub mod review;
pub mod snapshots;
pub mod tasks;
pub mod ulid;
pub mod views;
pub mod write_receipt;
pub mod yaml_fm;

// Gate 0 re-exports (preserved 100% intact)
pub use benchmark::{
    StressDoc, StressDocStats, generate_stress_document, generate_stress_document_10k,
};
pub use document::{DocumentBuffer, TextSplice, UndoEntry, UndoStack};
pub use fixtures::{
    ExpectedBlock, ExpectedFrontmatter, ExpectedLineFill, ExpectedLink, ExpectedReplacement,
    ExpectedSpan, FixtureCase, FixturePos, FixtureSelection, GoldenFixture,
};
pub use model::{
    BlockId, BlockKind, BlockNode, ByteRange, CalloutFold, ColumnAlign, CompletionKind,
    CompletionTrigger, DocPos, DocSelection, EmbedKind, Frontmatter, GfmTable, InlineNode, KbError,
    ListMarker, QuoteLineMeta, TableCell, TaskMeta, ViewMode, ceil_to_char_boundary,
    clamp_to_char_boundary,
};
pub use parser::{
    ExtractedFrontmatter, ParsedBlock, escape_table_pipes, extract_frontmatter, parse_body_blocks,
    parse_inline, split_trailing_block_id, unescape_table_pipes,
};
pub use projection::{
    BlockProjection, LineFill, LineFillKind, LinkKind, LinkRange, Replacement, ReplacementKind,
    SpanRange, SpanStyle, WidgetKind, project_block,
};

// Slice 1 re-exports
pub use engine::{
    BatchRollbackResult, CreateNoteRequest, DailyNoteResult, KbEngine, NoteDetail, TemplateVars,
    TreeNode, UpdateNoteRequest, render_template,
};
pub use error::{ConflictDetail, EngineError};
pub use graph::{
    BacklinkItem, GraphEdge, GraphNode, GraphResult, OutlinkItem, query_backlinks,
    query_global_graph, query_local_graph, query_outlinks,
};
pub use importer::{
    ImportExternalOutcome, ImportExternalRequest, ImportSourceKind, MAX_IMPORT_ASSET_BYTES,
    import_external_vault,
};
pub use index::{
    AssetRecord, DeterministicSearchProvider, KbIndex, NoteAnchor, NoteSummary, ReindexReport,
    SearchHit, SearchProvider, SearchQuery, SemanticSearchProvider, guess_mime_type,
    stem_of_rel_path,
};
pub use meta::{
    AssetsConfig, AssetsStrategy, DailyNotesConfig, DataViewDef, FORMAT_V1, FieldDef, FieldKind,
    FilterCmp, FilterConditionExpr, FilterExpr, FilterGroupExpr, FilterGroupOp, FilterLogicOp,
    FilterNotExpr, FilterNotTag, InboxConfig, KbManifest, LinksConfig, MANIFEST_FILE_NAME,
    META_DIR_NAME, MetaStore, NoteTypeSchema, SCHEMA_VERSION_V1, SelectOption, SortDir, SortRule,
    TemplateDef, ViewLayout, ViewSource, default_ignore_globs, glob_match, should_ignore_rel_path,
};
pub use refactor::{
    RefactoredFile, RenameResult, relative_posix_path, rename_note_with_refactor,
    shortest_unique_target,
};
pub use snapshots::{
    SnapshotDiff, SnapshotReason, SnapshotStore, SnapshotSummary, TrashItem, TrashStore,
    unified_diff,
};
pub use tasks::{TaskEdit, TaskItem, TaskPage, TaskQuery};
pub use ulid::{
    folder_of_rel_path, generate_ulid, is_reserved_internal_path, is_valid_prefixed_id,
    is_valid_ulid, new_batch_group_id, new_kb_id, new_note_id, new_snapshot_id, new_trash_id,
    normalize_folder_prefix, normalize_rel_path, normalize_user_rel_path, resolve_path_within_root,
    validate_slug, verified_rel_path_from_abs,
};
pub use views::{ViewGroup, ViewQueryOptions, ViewQueryResult, ViewRow, execute_data_view};
pub use yaml_fm::{
    DiagnosticKind, INTERNAL_FRONTMATTER_KEYS, NoteSource, PropertyDiagnostic, YamlEntry,
    YamlFrontmatter, is_internal_frontmatter_key, user_property_count, validate_note_properties,
};
