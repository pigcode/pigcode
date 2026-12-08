//! Knowledge Base host integration subsystem: strict path confinement, debounced FS watcher with
//! content-hash-aware echo suppression, 64 KiB frame-safe chunked asset transfer, host-private
//! bookmarks, `KnowledgeBaseManager`, built-in read & write MCP tools (with single-card Batch Diff
//! approval via `ApprovalBridge` and high-risk forced-approval floor), and concise run prompt
//! manifest injection.

pub mod assets;
pub mod batch;
pub mod bookmarks;
pub mod convert;
pub mod distill;
pub mod manager;
pub mod mcp_tools;
pub mod path;
pub mod prompt;
pub mod watcher;

/// Built-in read-only Knowledge Base MCP tool names automatically approved without user prompt.
pub const BUILTIN_TOOL_KB_LIST: &str = "kb_list";
pub const BUILTIN_TOOL_KB_SEARCH: &str = "kb_search";
pub const BUILTIN_TOOL_KB_READ_NOTE: &str = "kb_read_note";
pub const BUILTIN_TOOL_KB_GRAPH_NEIGHBORS: &str = "kb_graph_neighbors";
pub const BUILTIN_TOOL_KB_QUERY_VIEW: &str = "kb_query_view";

/// Built-in write Knowledge Base MCP tool names.
///
/// SAFETY INVARIANT: NONE of these 5 write tools may EVER be added to
/// [`crate::agents::BUILTIN_AUTO_APPROVE_TOOLS`].
pub const BUILTIN_TOOL_KB_WRITE_NOTE: &str = "kb_write_note";
pub const BUILTIN_TOOL_KB_PROPOSE_BATCH: &str = "kb_propose_batch";
pub const BUILTIN_TOOL_KB_RENAME_NOTE: &str = "kb_rename_note";
pub const BUILTIN_TOOL_KB_DELETE_NOTE: &str = "kb_delete_note";
pub const BUILTIN_TOOL_KB_UPSERT_SCHEMA: &str = "kb_upsert_schema";

pub use assets::{
    AssetUploadChunkInput, KB_ASSET_MAX_CHUNK_BYTES, KB_ASSET_MAX_TOTAL_BYTES, KbAssetError,
    KbAssetStore, hash_file_sha256, infer_asset_mime,
};
pub use batch::{
    KB_AUTO_WRITE_MAX_BATCH_OPS, KB_AUTO_WRITE_MAX_RENAME_BACKLINKS, KbBatchOp, KbBatchOpResult,
    KbDiffPreviewItem, KbWriteNoteInput, SectionEdit, SectionEditMode, apply_section_edit,
};
pub use bookmarks::{KbBookmarksError, load_bookmarks, save_bookmarks};
pub use distill::{build_distill_preview, slugify_note_name};
pub use manager::{
    KbManagerError, KnowledgeBaseManager, VisibleKbEntry, validate_import_external_stub,
};
pub use mcp_tools::{
    KbDeleteNoteTool, KbGraphNeighborsTool, KbListTool, KbProposeBatchTool, KbQueryViewTool,
    KbReadNoteTool, KbRenameNoteTool, KbSearchTool, KbUpsertSchemaTool, KbWriteNoteTool,
    register_all_kb_mcp_tools, register_kb_mcp_tools, register_kb_write_mcp_tools,
};
pub use path::{
    KbPathError, is_reserved_internal_rel_path, normalize_kb_rel_path,
    resolve_confined_existing_path, resolve_confined_path,
};
pub use prompt::{
    KbManifestEntry, KbMentionKind, KbPromptMention, ResolvedKbMentionHint,
    format_turn_prompt_with_kb_manifest, parse_kb_prompt_mentions, prepare_run_kb_context,
};
pub use watcher::{
    DEFAULT_KB_FS_DEBOUNCE, DEFAULT_KB_IGNORE_GLOBS, EchoSuppressor, KbFsBatch, KbFsChange,
    KbFsWatcher, KbWatcherError, WatchedSchemaKind, classify_rel_path, sha256_hex,
    should_ignore_rel_path, simple_glob_match,
};
