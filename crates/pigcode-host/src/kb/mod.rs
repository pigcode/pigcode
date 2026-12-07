//! Knowledge Base host integration subsystem: strict path confinement, debounced FS watcher with
//! content-hash-aware echo suppression, 64 KiB frame-safe chunked asset transfer, host-private
//! bookmarks, `KnowledgeBaseManager`, and built-in read-only MCP tools.

pub mod assets;
pub mod bookmarks;
pub mod convert;
pub mod distill;
pub mod manager;
pub mod mcp_tools;
pub mod path;
pub mod watcher;

/// Built-in read-only Knowledge Base MCP tool names automatically approved without user prompt.
pub const BUILTIN_TOOL_KB_LIST: &str = "kb_list";
pub const BUILTIN_TOOL_KB_SEARCH: &str = "kb_search";
pub const BUILTIN_TOOL_KB_READ_NOTE: &str = "kb_read_note";
pub const BUILTIN_TOOL_KB_GRAPH_NEIGHBORS: &str = "kb_graph_neighbors";
pub const BUILTIN_TOOL_KB_QUERY_VIEW: &str = "kb_query_view";

pub use assets::{
    AssetUploadChunkInput, KB_ASSET_MAX_CHUNK_BYTES, KB_ASSET_MAX_TOTAL_BYTES, KbAssetError,
    KbAssetStore, hash_file_sha256, infer_asset_mime,
};
pub use bookmarks::{KbBookmarksError, load_bookmarks, save_bookmarks};
pub use distill::{build_distill_preview, slugify_note_name};
pub use manager::{
    KbManagerError, KnowledgeBaseManager, VisibleKbEntry, validate_import_external_stub,
};
pub use mcp_tools::{
    KbGraphNeighborsTool, KbListTool, KbQueryViewTool, KbReadNoteTool, KbSearchTool,
    register_kb_mcp_tools,
};
pub use path::{
    KbPathError, is_reserved_internal_rel_path, normalize_kb_rel_path,
    resolve_confined_existing_path, resolve_confined_path,
};
pub use watcher::{
    DEFAULT_KB_FS_DEBOUNCE, DEFAULT_KB_IGNORE_GLOBS, EchoSuppressor, KbFsBatch, KbFsChange,
    KbFsWatcher, KbWatcherError, WatchedSchemaKind, classify_rel_path, sha256_hex,
    should_ignore_rel_path, simple_glob_match,
};
