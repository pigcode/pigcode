//! Error types for the Pigcode Knowledge Base persistence, indexing, and refactor engine.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Structured optimistic-concurrency conflict payload returned when `base_revision` does not
/// match the current stored revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictDetail {
    pub rel_path: String,
    pub note_key: String,
    pub expected_revision: i64,
    pub current_revision: i64,
    pub current_content: String,
    pub current_frontmatter: Option<serde_json::Value>,
    pub current_sha256: String,
    pub current_updated_at: String,
}

impl std::fmt::Display for ConflictDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (expected rev {}, current rev {})",
            self.rel_path, self.expected_revision, self.current_revision
        )
    }
}

/// Errors produced by `KbEngine` and its underlying storage, schema, index, and refactor layers.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("invalid relative path '{path}': {reason}")]
    InvalidPath { path: String, reason: String },

    #[error("path traversal or symlink escape rejected for '{path}'")]
    PathTraversal { path: String },

    #[error("invalid identifier or slug '{slug}': {reason}")]
    InvalidSlug { slug: String, reason: String },

    #[error("note not found: {0}")]
    NoteNotFound(String),

    #[error("note or file already exists: {0}")]
    AlreadyExists(String),

    #[error("schema or resource not found: {0}")]
    NotFound(String),

    #[error("optimistic concurrency conflict on '{0}' (revision mismatch)")]
    Conflict(Box<ConflictDetail>),

    /// A concurrent check or a new run invalidated a private review token.
    /// Unlike a note edit conflict, it must never carry the original document.
    #[error("{0}")]
    ReviewConflict(&'static str),

    #[error("invalid query or filter: {0}")]
    InvalidQuery(String),

    #[error("YAML frontmatter error: {0}")]
    YamlError(String),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("SQLite index error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}
