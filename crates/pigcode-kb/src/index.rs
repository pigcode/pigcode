//! Per-KB isolated WAL SQLite index (`<data_dir>/index.sqlite`) and pluggable `SearchProvider`.
//!
//! Strictly implements the physical index schema in `research/knowledge-base.md` §4.2,
//! isolated from the host main database (`pigcode.db`).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::EngineError;
use crate::meta::{FieldKind, KbManifest, MetaStore, NoteTypeSchema, should_ignore_rel_path};
use crate::model::{BlockKind, InlineNode};
use crate::parser::parse_body_blocks;
use crate::ulid::{folder_of_rel_path, normalize_folder_prefix, verified_rel_path_from_abs};
use crate::yaml_fm::{PropertyDiagnostic, YamlFrontmatter, validate_note_properties};

const INDEX_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS notes (
    note_key         TEXT PRIMARY KEY,
    note_id          TEXT UNIQUE,
    rel_path         TEXT NOT NULL UNIQUE,
    folder           TEXT NOT NULL,
    title            TEXT NOT NULL,
    note_type        TEXT,
    revision         INTEGER NOT NULL DEFAULT 1,
    content_sha256   TEXT NOT NULL,
    mtime_ms         INTEGER NOT NULL,
    byte_size        INTEGER NOT NULL,
    word_count       INTEGER NOT NULL DEFAULT 0,
    has_frontmatter  INTEGER NOT NULL DEFAULT 0,
    frontmatter_json TEXT,
    diagnostics_json TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notes_folder ON notes(folder);
CREATE INDEX IF NOT EXISTS idx_notes_type ON notes(note_type);
CREATE INDEX IF NOT EXISTS idx_notes_recency ON notes(updated_at DESC,rel_path);

CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(
    note_key UNINDEXED,
    title,
    aliases,
    tags,
    body,
    tokenize = 'trigram case_sensitive 0'
);

-- Kept across index rebuilds. Never store a draft or a note body here.
-- Only opaque hashes and a revision. Receipt lifetime follows this library,
-- including an index rebuild. Replaying a delete must never recreate a file.
CREATE TABLE IF NOT EXISTS note_write_receipts(
    token TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    after_sha TEXT NOT NULL,
    revision INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS capture_receipts(
    capture_id TEXT PRIMARY KEY,
    body_hash TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    confirmed INTEGER NOT NULL DEFAULT 0
);

-- Private provenance and acknowledgements survive a full reindex. Contents
-- live only in Markdown and the standard pre-write snapshot, never in receipts.
CREATE TABLE IF NOT EXISTS manual_receipts(
    review_id TEXT PRIMARY KEY,
    owner TEXT NOT NULL,
    project TEXT NOT NULL,
    receipt TEXT NOT NULL,
    confirmed INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_manual_receipts ON manual_receipts(owner,project);

-- Explicit project links, never inferred from Markdown or indexed prose.
-- No FK to the derived notes table: rebuilding it must preserve verification.
CREATE TABLE IF NOT EXISTS review_links(
    project TEXT NOT NULL,
    note_key TEXT NOT NULL,
    token TEXT NOT NULL,
    data TEXT NOT NULL,
    pending INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(project, note_key)
);
CREATE INDEX IF NOT EXISTS idx_review_note ON review_links(note_key, project);
CREATE INDEX IF NOT EXISTS idx_review_pending ON review_links(project, pending DESC,note_key);
-- Keep run completion proportional to changed files and actual matches.
CREATE TABLE IF NOT EXISTS review_files(
    project TEXT NOT NULL,
    path TEXT NOT NULL,
    note_key TEXT NOT NULL,
    PRIMARY KEY(project,path,note_key),
    FOREIGN KEY(project,note_key) REFERENCES review_links(project,note_key) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_review_file_note ON review_files(project,note_key);
CREATE TABLE IF NOT EXISTS review_seen(
    project TEXT NOT NULL,
    run_digest TEXT NOT NULL,
    PRIMARY KEY(project,run_digest)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS review_cases(
    project TEXT NOT NULL,
    id TEXT NOT NULL,
    token TEXT NOT NULL,
    data TEXT NOT NULL,
    resolved INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(project,id)
);
CREATE INDEX IF NOT EXISTS idx_review_cases ON review_cases(resolved,project);

CREATE TABLE IF NOT EXISTS projection_versions(
    name TEXT PRIMARY KEY,
    version INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS note_tasks(
    note_key TEXT NOT NULL REFERENCES notes(note_key) ON DELETE CASCADE,
    block_index INTEGER NOT NULL,
    line INTEGER NOT NULL,
    checkbox_column INTEGER NOT NULL,
    checked INTEGER NOT NULL,
    label TEXT NOT NULL,
    search_text TEXT NOT NULL,
    due_date TEXT,
    PRIMARY KEY(note_key,block_index)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_tasks_state ON note_tasks(checked,note_key,block_index);

CREATE TABLE IF NOT EXISTS note_properties (
    note_key    TEXT NOT NULL REFERENCES notes(note_key) ON DELETE CASCADE,
    prop_key    TEXT NOT NULL,
    value_kind  TEXT NOT NULL,
    text_val    TEXT NOT NULL DEFAULT '',
    num_val     REAL,
    PRIMARY KEY (note_key, prop_key, value_kind, text_val)
);
CREATE INDEX IF NOT EXISTS idx_props_key_text ON note_properties(prop_key, text_val);
CREATE INDEX IF NOT EXISTS idx_props_key_num  ON note_properties(prop_key, num_val);

CREATE TABLE IF NOT EXISTS note_tags (
    note_key    TEXT NOT NULL REFERENCES notes(note_key) ON DELETE CASCADE,
    tag         TEXT NOT NULL,
    PRIMARY KEY (note_key, tag)
);
CREATE INDEX IF NOT EXISTS idx_note_tags_tag ON note_tags(tag);

CREATE TABLE IF NOT EXISTS links (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    source_note_key TEXT NOT NULL REFERENCES notes(note_key) ON DELETE CASCADE,
    raw_target      TEXT NOT NULL,
    normalized_key  TEXT NOT NULL,
    target_note_key TEXT,
    subpath         TEXT,
    alias           TEXT,
    kind            TEXT NOT NULL CHECK (kind IN ('wikilink', 'embed', 'relation', 'markdown_link')),
    byte_start      INTEGER,
    byte_end        INTEGER
);
CREATE INDEX IF NOT EXISTS idx_links_source ON links(source_note_key);
CREATE INDEX IF NOT EXISTS idx_links_target ON links(target_note_key);
CREATE INDEX IF NOT EXISTS idx_links_norm   ON links(normalized_key);

CREATE TABLE IF NOT EXISTS note_anchors (
    note_key    TEXT NOT NULL REFERENCES notes(note_key) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('heading', 'block')),
    anchor_id   TEXT NOT NULL,
    label       TEXT NOT NULL,
    level       INTEGER,
    line_no     INTEGER NOT NULL,
    PRIMARY KEY (note_key, kind, anchor_id, line_no)
);

CREATE TABLE IF NOT EXISTS assets (
    rel_path    TEXT PRIMARY KEY,
    mime_type   TEXT NOT NULL,
    byte_size   INTEGER NOT NULL,
    sha256      TEXT NOT NULL,
    mtime_ms    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS note_snapshots (
    id              TEXT PRIMARY KEY,
    batch_group_id  TEXT,
    note_key        TEXT NOT NULL,
    rel_path        TEXT NOT NULL,
    revision        INTEGER NOT NULL,
    reason          TEXT NOT NULL CHECK (reason IN ('periodic', 'agent_write', 'rename_refactor', 'pre_delete', 'manual')),
    actor           TEXT NOT NULL,
    blob_rel_path   TEXT NOT NULL,
    byte_size       INTEGER NOT NULL,
    created_at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_snapshots_note ON note_snapshots(note_key, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_snapshots_group ON note_snapshots(batch_group_id);

CREATE TABLE IF NOT EXISTS trash_items (
    id              TEXT PRIMARY KEY,
    item_kind       TEXT NOT NULL CHECK (item_kind IN ('note', 'asset')),
    original_path   TEXT NOT NULL,
    note_id         TEXT,
    title           TEXT NOT NULL,
    byte_size       INTEGER NOT NULL,
    deleted_by      TEXT NOT NULL,
    deleted_at      TEXT NOT NULL,
    expires_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS kb_bookmarks (
    rel_path    TEXT PRIMARY KEY,
    position    INTEGER NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS snapshot_batch_moves (
    batch_group_id TEXT NOT NULL,
    old_rel_path   TEXT NOT NULL,
    new_rel_path   TEXT NOT NULL,
    PRIMARY KEY (batch_group_id, old_rel_path)
);
"#;

/// Compact indexed metadata for a single note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteSummary {
    pub note_key: String,
    pub note_id: Option<String>,
    pub rel_path: String,
    pub folder: String,
    pub title: String,
    pub note_type: Option<String>,
    pub revision: i64,
    pub content_sha256: String,
    pub byte_size: i64,
    pub word_count: i64,
    pub has_frontmatter: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Heading or explicit `^block-id` anchor indexed for a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteAnchor {
    pub kind: String,
    pub anchor_id: String,
    pub label: String,
    pub level: Option<u8>,
    pub line_no: usize,
}

/// Indexed binary/media asset metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetRecord {
    pub rel_path: String,
    pub mime_type: String,
    pub byte_size: i64,
    pub sha256: String,
    pub mtime_ms: i64,
}

/// Summary statistics returned by full or incremental reindex runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReindexReport {
    pub indexed_notes: usize,
    pub skipped_unchanged_notes: usize,
    pub removed_notes: usize,
    pub indexed_assets: usize,
    pub total_links: usize,
    pub ghost_links: usize,
}

/// Structured + full-text search query.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchQuery {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub note_type: Option<String>,
    #[serde(default)]
    pub folder_prefix: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub properties: Vec<(String, String)>,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
    /// Optional 1–2 hop graph neighborhood expansion from top lexical hits.
    #[serde(default)]
    pub expand_graph_hops: u8,
    /// Require every literal word, including across paths and text.
    #[serde(default)]
    pub match_all: bool,
}

fn default_search_limit() -> usize {
    50
}

/// A single ranked search result hit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub note_key: String,
    pub rel_path: String,
    pub title: String,
    pub note_type: Option<String>,
    pub score: f64,
    pub snippet: String,
    pub tags: Vec<String>,
    pub matched_via_graph: bool,
    pub updated_at: String,
}

/// Pluggable search provider interface (default: [`DeterministicSearchProvider`]).
pub trait SearchProvider: Send + Sync {
    fn search(&self, index: &KbIndex, query: &SearchQuery) -> Result<Vec<SearchHit>, EngineError>;
}

/// Reserved semantic retrieval extension point for future local embeddings / RRF reranking
/// (per `research/knowledge-base.md` §4.3).
pub trait SemanticSearchProvider: Send + Sync {
    fn semantic_search(
        &self,
        index: &KbIndex,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, f64)>, EngineError>;
}

/// Built-in deterministic hybrid lexical + CJK/English + metadata + graph search provider.
#[derive(Debug, Default, Clone, Copy)]
pub struct DeterministicSearchProvider;

impl SearchProvider for DeterministicSearchProvider {
    fn search(&self, index: &KbIndex, query: &SearchQuery) -> Result<Vec<SearchHit>, EngineError> {
        index.search_deterministic(query)
    }
}

/// Extracted raw link before resolution against the KB note table.
#[derive(Debug, Clone)]
pub(crate) struct ExtractedLink {
    pub raw_target: String,
    pub subpath: Option<String>,
    pub alias: Option<String>,
    pub kind: &'static str,
    pub byte_start: Option<usize>,
    pub byte_end: Option<usize>,
}

/// Per-KB isolated WAL SQLite index connection and operations.
pub struct KbIndex {
    conn: Connection,
    db_path: PathBuf,
}

impl KbIndex {
    /// Opens (or initializes) `<data_dir>/index.sqlite` in WAL mode with foreign keys enabled.
    pub fn open(data_dir: &Path) -> Result<Self, EngineError> {
        fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("index.sqlite");
        let conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(INDEX_DDL)?;
        // Upgrade the derived task projection in place. The version marker
        // is advanced only after the next complete, successful scan.
        if !conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('note_tasks') WHERE name='due_date')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            conn.execute_batch("ALTER TABLE note_tasks ADD COLUMN due_date TEXT;")?;
        }
        conn.execute_batch("CREATE INDEX IF NOT EXISTS idx_tasks_due ON note_tasks(due_date,note_key,block_index) WHERE checked=0 AND due_date IS NOT NULL;")?;
        Ok(Self { conn, db_path })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Scans `kb_root` (read-only; NEVER modifies files or creates `.pigcode-kb/`),
    /// incrementally updates `notes`, `notes_fts`, `note_properties`, `note_tags`, `note_anchors`,
    /// `links`, and `assets`, removes deleted files, and resolves all links & soft schema diagnostics.
    pub fn reindex_all(
        &mut self,
        kb_root: &Path,
        manifest: &KbManifest,
        force: bool,
    ) -> Result<ReindexReport, EngineError> {
        let canon_root = fs::canonicalize(kb_root)?;
        let schemas = load_schema_map(kb_root)?;
        // A new derived table must be populated even for unchanged files.
        // The marker and all projected rows commit in the same transaction.
        let force=force || !self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM projection_versions WHERE name='markdown_tasks' AND version=2)",[],|r|r.get::<_,bool>(0))?;

        // Collect all files on disk (strictly ignoring symlinks escaping kb_root & ignoreGlobs).
        let mut disk_md: HashMap<String, PathBuf> = HashMap::new();
        let mut disk_assets: HashMap<String, PathBuf> = HashMap::new();
        walk_kb_files(
            &canon_root,
            &canon_root,
            &manifest.ignore_globs,
            &mut disk_md,
            &mut disk_assets,
        )?;

        // Load existing note fingerprints so unchanged files are skipped when `!force`.
        let existing_notes = self.load_existing_fingerprints()?;

        let mut report = ReindexReport::default();
        let tx = self.conn.unchecked_transaction()?;

        // Remove notes that no longer exist on disk.
        for (rel_path, existing) in &existing_notes {
            if !disk_md.contains_key(rel_path) {
                delete_note_rows(&tx, &existing.note_key)?;
                report.removed_notes += 1;
            }
        }

        // Index new or modified markdown notes.
        let mut md_paths: Vec<String> = disk_md.keys().cloned().collect();
        md_paths.sort();

        for rel_path in &md_paths {
            let abs = &disk_md[rel_path];
            let meta = fs::metadata(abs)?;
            let mtime_ms = system_time_to_ms(meta.modified().ok());
            let byte_size = meta.len() as i64;

            if !force
                && let Some(prev) = existing_notes.get(rel_path)
                && prev.mtime_ms == mtime_ms
                && prev.byte_size == byte_size
            {
                report.skipped_unchanged_notes += 1;
                continue;
            }

            let raw = match fs::read_to_string(abs) {
                Ok(s) => s,
                Err(_) => continue, // Skip non-UTF-8 files gracefully
            };
            let sha = sha256_hex(raw.as_bytes());
            if !force
                && let Some(prev) = existing_notes.get(rel_path)
                && prev.content_sha256 == sha
            {
                tx.execute(
                    "UPDATE notes SET mtime_ms = ?1, byte_size = ?2 WHERE note_key = ?3",
                    params![mtime_ms, byte_size, prev.note_key],
                )?;
                report.skipped_unchanged_notes += 1;
                continue;
            }

            let prev = existing_notes.get(rel_path);
            // Rebuilding derived indexes must not invalidate an open editor.
            let next_rev = prev.map_or(1, |p| p.revision + i64::from(p.content_sha256 != sha));
            upsert_single_note_in_tx(
                &tx,
                rel_path,
                &raw,
                &sha,
                mtime_ms,
                byte_size,
                next_rev,
                prev.map(|p| p.note_key.as_str()),
                &schemas,
            )?;
            report.indexed_notes += 1;
        }

        // Reconcile binary/media assets.
        let existing_assets = load_existing_assets_in_tx(&tx)?;
        for rel in existing_assets.keys() {
            if !disk_assets.contains_key(rel) {
                tx.execute("DELETE FROM assets WHERE rel_path = ?1", params![rel])?;
            }
        }
        for (rel_path, abs) in &disk_assets {
            let meta = fs::metadata(abs)?;
            let mtime_ms = system_time_to_ms(meta.modified().ok());
            let byte_size = meta.len() as i64;
            if !force
                && let Some(&(prev_mtime, prev_size)) = existing_assets.get(rel_path)
                && prev_mtime == mtime_ms
                && prev_size == byte_size
            {
                continue;
            }
            let sha = hash_file_sha256(abs)?;
            let mime = guess_mime_type(rel_path);
            tx.execute(
                "INSERT INTO assets (rel_path, mime_type, byte_size, sha256, mtime_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(rel_path) DO UPDATE SET
                   mime_type = excluded.mime_type,
                   byte_size = excluded.byte_size,
                   sha256 = excluded.sha256,
                   mtime_ms = excluded.mtime_ms",
                params![rel_path, mime, byte_size, sha, mtime_ms],
            )?;
            report.indexed_assets += 1;
        }

        // Resolve all link targets and update schema relation diagnostics in one fast pass.
        let (total_links, ghost_links) = resolve_all_links_in_tx(&tx)?;
        refresh_schema_diagnostics_in_tx(&tx, &schemas, None)?;
        tx.execute(
            "INSERT OR REPLACE INTO projection_versions(name,version) VALUES('markdown_tasks',2)",
            [],
        )?;
        tx.commit()?;

        report.total_links = total_links;
        report.ghost_links = ghost_links;
        Ok(report)
    }

    /// Incrementally reindexes a single `.md` file in O(local note + affected links) time.
    /// Does NOT touch any file on disk.
    pub fn reindex_single_file(
        &mut self,
        kb_root: &Path,
        rel_path: &str,
        explicit_revision: Option<i64>,
    ) -> Result<Option<NoteSummary>, EngineError> {
        let abs = crate::ulid::resolve_path_within_root(kb_root, rel_path)?;
        if !abs.is_file() {
            self.remove_note_by_path(rel_path)?;
            return Ok(None);
        }

        let raw = fs::read_to_string(&abs)?;
        let sha = sha256_hex(raw.as_bytes());
        self.index_markdown(kb_root, rel_path, &abs, &raw, &sha, explicit_revision)
    }

    /// Reconcile the exact bytes already read by the editor, even when the
    /// watcher is delayed or another program preserved size and mtime.
    pub(crate) fn current_summary(
        &mut self,
        kb_root: &Path,
        rel_path: &str,
        abs: &Path,
        raw: &str,
    ) -> Result<NoteSummary, EngineError> {
        let sha = sha256_hex(raw.as_bytes());
        if let Some(summary) = self.get_note_summary_by_path(rel_path)?
            && summary.content_sha256 == sha
        {
            return Ok(summary);
        }
        self.index_markdown(kb_root, rel_path, abs, raw, &sha, None)?
            .ok_or_else(|| EngineError::NoteNotFound(rel_path.to_owned()))
    }

    fn index_markdown(
        &mut self,
        kb_root: &Path,
        rel_path: &str,
        abs: &Path,
        raw: &str,
        sha: &str,
        explicit_revision: Option<i64>,
    ) -> Result<Option<NoteSummary>, EngineError> {
        let schemas = load_schema_map(kb_root)?;
        let mtime_ms = system_time_to_ms(fs::metadata(abs)?.modified().ok());
        let byte_size = raw.len() as i64;
        let tx = self.conn.unchecked_transaction()?;
        let prev: Option<(String, i64, String)> = tx
            .query_row(
                "SELECT note_key, revision, content_sha256 FROM notes WHERE rel_path = ?1",
                params![rel_path],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;

        let next_rev = match explicit_revision {
            Some(r) => r,
            None => match &prev {
                Some((_, rev, old_sha)) if old_sha == sha => *rev,
                Some((_, rev, _)) => rev + 1,
                None => 1,
            },
        };

        let new_note_key = upsert_single_note_in_tx(
            &tx,
            rel_path,
            raw,
            sha,
            mtime_ms,
            byte_size,
            next_rev,
            prev.as_ref().map(|(k, _, _)| k.as_str()),
            &schemas,
        )?;

        // Extract lowercase aliases (if any) so newly added/updated aliases resolve matching ghost links.
        let aliases_lower: Vec<String> = YamlFrontmatter::split_markdown(raw)
            .0
            .map(|fm| {
                fm.aliases()
                    .into_iter()
                    .map(|a| a.trim().to_lowercase())
                    .filter(|a| !a.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        // Incrementally resolve links originating from this note AND any incoming links that
        // might point to this note (or previously pointed to its old key).
        resolve_incremental_links_in_tx(
            &tx,
            &new_note_key,
            prev.as_ref().map(|(k, _, _)| k.as_str()),
            rel_path,
            &aliases_lower,
        )?;
        refresh_schema_diagnostics_in_tx(&tx, &schemas, Some(&new_note_key))?;
        tx.commit()?;

        self.get_note_summary_by_path(rel_path)
    }

    /// Indexes or updates a single non-Markdown asset file.
    pub fn index_single_asset(
        &mut self,
        kb_root: &Path,
        rel_path: &str,
    ) -> Result<Option<AssetRecord>, EngineError> {
        let abs = crate::ulid::resolve_path_within_root(kb_root, rel_path)?;
        if !abs.is_file() {
            self.conn
                .execute("DELETE FROM assets WHERE rel_path = ?1", params![rel_path])?;
            return Ok(None);
        }
        let meta = fs::metadata(&abs)?;
        let mtime_ms = system_time_to_ms(meta.modified().ok());
        let byte_size = meta.len() as i64;
        let sha = hash_file_sha256(&abs)?;
        let mime = guess_mime_type(rel_path).to_string();
        self.conn.execute(
            "INSERT INTO assets (rel_path, mime_type, byte_size, sha256, mtime_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(rel_path) DO UPDATE SET
               mime_type = excluded.mime_type,
               byte_size = excluded.byte_size,
               sha256 = excluded.sha256,
               mtime_ms = excluded.mtime_ms",
            params![rel_path, mime, byte_size, sha, mtime_ms],
        )?;
        Ok(Some(AssetRecord {
            rel_path: rel_path.to_string(),
            mime_type: mime,
            byte_size,
            sha256: sha,
            mtime_ms,
        }))
    }

    /// Removes a note from the index and turns incoming links to it into ghost links (`NULL`).
    pub fn remove_note_by_path(&mut self, rel_path: &str) -> Result<bool, EngineError> {
        let tx = self.conn.unchecked_transaction()?;
        let note_key: Option<String> = tx
            .query_row(
                "SELECT note_key FROM notes WHERE rel_path = ?1",
                params![rel_path],
                |row| row.get(0),
            )
            .optional()?;
        let Some(note_key) = note_key else {
            return Ok(false);
        };
        tx.execute(
            "UPDATE links SET target_note_key = NULL WHERE target_note_key = ?1",
            params![note_key],
        )?;
        delete_note_rows(&tx, &note_key)?;
        tx.commit()?;
        Ok(true)
    }

    /// Re-runs soft schema validation across all notes (e.g. after `upsert_type` or `delete_type`).
    pub fn refresh_all_diagnostics(&mut self, kb_root: &Path) -> Result<(), EngineError> {
        let schemas = load_schema_map(kb_root)?;
        let tx = self.conn.unchecked_transaction()?;
        refresh_schema_diagnostics_in_tx(&tx, &schemas, None)?;
        tx.commit()?;
        Ok(())
    }

    pub fn get_note_summary_by_path(
        &self,
        rel_path: &str,
    ) -> Result<Option<NoteSummary>, EngineError> {
        self.conn
            .query_row(
                "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                        content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
                 FROM notes WHERE rel_path = ?1",
                params![rel_path],
                row_to_note_summary,
            )
            .optional()
            .map_err(EngineError::Sqlite)
    }

    pub fn get_note_summary_by_key(
        &self,
        note_key: &str,
    ) -> Result<Option<NoteSummary>, EngineError> {
        self.conn
            .query_row(
                "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                        content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
                 FROM notes WHERE note_key = ?1 OR note_id = ?1 OR rel_path = ?1",
                params![note_key],
                row_to_note_summary,
            )
            .optional()
            .map_err(EngineError::Sqlite)
    }

    /// Metadata only. A prompt mention must be unique across all visible
    /// libraries, regardless of full-text rank or the current search page.
    pub fn exact_note_matches(&self, target: &str) -> Result<Vec<NoteSummary>, EngineError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                    content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
             FROM notes WHERE note_key = ?1 OR rel_path = ?1 COLLATE NOCASE
                OR (?1 NOT LIKE '%.md' AND (
                    rel_path = ?1 || '.md' COLLATE NOCASE OR title = ?1 COLLATE NOCASE
                    OR EXISTS (SELECT 1 FROM json_each(frontmatter_json, '$.aliases')
                               WHERE value = ?1 COLLATE NOCASE)))
             ORDER BY rel_path LIMIT 8",
        )?;
        Ok(stmt
            .query_map([target], row_to_note_summary)?
            .collect::<Result<_, _>>()?)
    }

    pub fn contains_tag(&self, tag: &str) -> Result<bool, EngineError> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM note_tags
            WHERE tag = ?1 COLLATE NOCASE OR instr(lower(tag),lower(?1)||'/') = 1)",
            [tag],
            |r| r.get(0),
        )?)
    }

    /// Count indexed notes without materializing each summary for a registry refresh.
    pub fn note_count(&self) -> Result<u64, EngineError> {
        self.conn
            .query_row("SELECT COUNT(*) FROM notes", [], |row| row.get::<_, i64>(0))
            .map(|count| count as u64)
            .map_err(EngineError::Sqlite)
    }

    /// Stable metadata-only pages, ordered like unfiltered search. Scanning
    /// the FTS body for each sidebar page makes a full hydration quadratic.
    pub fn recent_notes_page(
        &self,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<NoteSummary>, EngineError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                    content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
             FROM notes ORDER BY updated_at DESC, rel_path ASC LIMIT ?1 OFFSET ?2",
        )?;
        Ok(stmt
            .query_map(
                params![
                    i64::try_from(limit).unwrap_or(i64::MAX),
                    i64::try_from(offset).unwrap_or(i64::MAX)
                ],
                row_to_note_summary,
            )?
            .collect::<Result<_, _>>()?)
    }

    pub fn list_notes(&self, folder_prefix: Option<&str>) -> Result<Vec<NoteSummary>, EngineError> {
        let mut out = Vec::new();
        if let Some(prefix) = folder_prefix {
            let clean = normalize_folder_prefix(prefix)?;
            if clean.is_empty() {
                return self.list_notes(None);
            }
            let like_pat = format!("{}/%", escape_like(&clean));
            let mut stmt = self.conn.prepare(
                "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                        content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
                 FROM notes WHERE folder = ?1 OR rel_path LIKE ?2 ESCAPE '\\'
                 ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map(params![clean, like_pat], row_to_note_summary)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT note_key, note_id, rel_path, folder, title, note_type, revision,
                        content_sha256, byte_size, word_count, has_frontmatter, created_at, updated_at
                 FROM notes ORDER BY rel_path ASC",
            )?;
            let rows = stmt.query_map([], row_to_note_summary)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn list_assets(&self) -> Result<Vec<AssetRecord>, EngineError> {
        let mut stmt = self.conn.prepare(
            "SELECT rel_path, mime_type, byte_size, sha256, mtime_ms FROM assets ORDER BY rel_path ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(AssetRecord {
                rel_path: row.get(0)?,
                mime_type: row.get(1)?,
                byte_size: row.get(2)?,
                sha256: row.get(3)?,
                mtime_ms: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn note_anchors(&self, note_key: &str) -> Result<Vec<NoteAnchor>, EngineError> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, anchor_id, label, level, line_no
             FROM note_anchors WHERE note_key = ?1 ORDER BY line_no ASC",
        )?;
        let rows = stmt.query_map(params![note_key], |row| {
            let level: Option<i64> = row.get(3)?;
            let line_no: i64 = row.get(4)?;
            Ok(NoteAnchor {
                kind: row.get(0)?,
                anchor_id: row.get(1)?,
                label: row.get(2)?,
                level: level.map(|v| v as u8),
                line_no: line_no.max(0) as usize,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn note_diagnostics(&self, note_key: &str) -> Result<Vec<PropertyDiagnostic>, EngineError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT diagnostics_json FROM notes WHERE note_key = ?1",
                params![note_key],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        match raw {
            Some(s) if !s.is_empty() => Ok(serde_json::from_str(&s)?),
            _ => Ok(Vec::new()),
        }
    }

    pub fn note_tags(&self, note_key: &str) -> Result<Vec<String>, EngineError> {
        let mut stmt = self
            .conn
            .prepare("SELECT tag FROM note_tags WHERE note_key = ?1 ORDER BY tag ASC")?;
        let rows = stmt.query_map(params![note_key], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// The local graph deduplicates links by (source, target, kind), excludes
    /// self-edges and includes unresolved targets. Count the same edges without
    /// constructing a graph for every item in a search response.
    pub fn note_link_counts(&self, key: &str) -> Result<(u64, u64), EngineError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT
                (SELECT count(*) FROM (
                    SELECT DISTINCT source_note_key, kind FROM links
                    WHERE target_note_key = ?1 AND source_note_key <> ?1
                )),
                (SELECT count(*) FROM (
                    SELECT DISTINCT coalesce(target_note_key, 'ghost:' || normalized_key), kind
                    FROM links WHERE source_note_key = ?1
                    AND (target_note_key <> ?1 OR (target_note_key IS NULL AND normalized_key <> ''))
                ))",
        )?;
        let (incoming, outgoing) = stmt.query_row([key], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
        })?;
        Ok((incoming as u64, outgoing as u64))
    }

    pub fn note_aliases(&self, key: &str) -> Result<Vec<String>, EngineError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT frontmatter_json FROM notes WHERE note_key = ?1")?;
        let Some(raw) = stmt.query_row([key], |row| row.get::<_, Option<String>>(0))? else {
            return Ok(Vec::new());
        };
        let fm: Value = serde_json::from_str(&raw)?;
        let aliases = match fm.get("aliases") {
            Some(Value::Array(values)) => values.as_slice(),
            Some(value) => std::slice::from_ref(value),
            None => &[],
        };
        Ok(aliases
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|alias| !alias.is_empty())
            .map(str::to_owned)
            .collect())
    }

    pub fn list_bookmarks(&self) -> Result<Vec<String>, EngineError> {
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path FROM kb_bookmarks ORDER BY position ASC, rel_path ASC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Carry the history of an explicitly edited or moved note across path-key
    /// changes. The original path and bytes of every snapshot remain intact.
    pub(crate) fn retarget_history(&self, from: &str, to: &str) -> Result<(), EngineError> {
        if from != to && (from.starts_with("path:") || to.starts_with("path:")) {
            self.conn.execute(
                "UPDATE note_snapshots SET note_key = ?1 WHERE note_key = ?2",
                params![to, from],
            )?;
        }
        Ok(())
    }

    pub(crate) fn move_bookmark(&mut self, from: &str, to: &str) -> Result<(), EngineError> {
        let mut items = self.list_bookmarks()?;
        if let Some(item) = items.iter_mut().find(|path| *path == from) {
            to.clone_into(item);
            self.set_bookmarks(&items)?;
        }
        Ok(())
    }

    pub fn set_bookmarks(&mut self, rel_paths: &[String]) -> Result<Vec<String>, EngineError> {
        let now = Utc::now().to_rfc3339();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM kb_bookmarks", [])?;
        let mut deduped = Vec::new();
        let mut seen = HashSet::new();
        for p in rel_paths {
            let clean = crate::ulid::normalize_user_rel_path(p)?;
            if seen.insert(clean.clone()) {
                tx.execute(
                    "INSERT INTO kb_bookmarks (rel_path, position, created_at) VALUES (?1, ?2, ?3)",
                    params![clean, deduped.len() as i64, now],
                )?;
                deduped.push(clean);
            }
        }
        tx.commit()?;
        Ok(deduped)
    }

    /// Hybrid FTS5 trigram + 1–2 char CJK/short-term + camelCase + structured + 1–2 hop graph search.
    pub fn search_deterministic(&self, query: &SearchQuery) -> Result<Vec<SearchHit>, EngineError> {
        self.search_in_scope(query, None)
    }

    /// Apply the caller's view filter before choosing graph seeds and
    /// traversing neighbours, even when the first page contains no match.
    pub fn search_in_scope(
        &self,
        query: &SearchQuery,
        allowed: Option<&HashSet<String>>,
    ) -> Result<Vec<SearchHit>, EngineError> {
        if allowed.is_some_and(HashSet::is_empty) {
            return Ok(Vec::new());
        }
        let limit = if query.limit == 0 { 50 } else { query.limit };
        let (text, mut tags) = split_search_text(&query.text);
        tags.extend(query.tags.iter().cloned());
        let literal = crate::retrieval::verbatim(&text);
        let trimmed_q = literal.unwrap_or(&text);
        let question = literal
            .is_none()
            .then(|| crate::retrieval::Question::parse(trimmed_q))
            .flatten();
        let terms = if question.is_some() {
            Vec::new()
        } else if literal.is_some() {
            vec![trimmed_q.to_lowercase()]
        } else if query.match_all {
            trimmed_q
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            split_query_terms(trimmed_q)
        };

        // Step 1: Collect candidate note_keys + FTS text directly from notes_fts (avoids full-scanning
        // the unindexed `notes_fts.note_key` virtual table column during Step 2!).
        let mut fts_candidates: Option<HashMap<String, (String, String, String)>> = None;
        if !terms.is_empty() {
            let mut matched: HashMap<String, (String, String, String)> = HashMap::new();
            for term in &terms {
                let char_len = term.chars().count();
                if char_len >= 3 {
                    let fts_expr = format!("\"{}\"", term.replace('"', "\"\""));
                    let mut stmt = self.conn.prepare(
                        "SELECT note_key, aliases, tags, body FROM notes_fts WHERE notes_fts MATCH ?1",
                    )?;
                    let rows = stmt.query_map(params![fts_expr], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?;
                    for r in rows {
                        let (k, aliases, tags, body) = r?;
                        matched.entry(k).or_insert((aliases, tags, body));
                    }
                } else if char_len > 0 {
                    // 1–2 char Chinese terms (e.g. "双链", "图") or short acronyms ("AI"):
                    // trigram FTS5 cannot match < 3 chars, so match directly against notes_fts columns.
                    let pat = format!("%{}%", escape_like(term));
                    let mut stmt = self.conn.prepare(
                        "SELECT note_key, aliases, tags, body FROM notes_fts
                         WHERE lower(title) LIKE lower(?1) ESCAPE '\\'
                            OR lower(aliases) LIKE lower(?1) ESCAPE '\\'
                            OR lower(tags) LIKE lower(?1) ESCAPE '\\'
                            OR lower(body) LIKE lower(?1) ESCAPE '\\'",
                    )?;
                    let rows = stmt.query_map(params![pat], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?;
                    for r in rows {
                        let (k, aliases, tags, body) = r?;
                        matched.entry(k).or_insert((aliases, tags, body));
                    }
                }
            }
            // Paths aren't in the Markdown FTS columns. Match the complete
            // query against the relative path and avoid interpreting SQL
            // wildcard characters in user-supplied folder or file names.
            let mut stmt = self.conn.prepare_cached(
                "SELECT note_key FROM notes WHERE instr(lower(rel_path), lower(?1)) > 0",
            )?;
            // In strict mode every hit contains at least the first term
            // somewhere. Remaining path-only words are verified by the scorer.
            let needle = if query.match_all {
                terms[0].as_str()
            } else {
                trimmed_q
            };
            let rows = stmt.query_map([needle], |r| r.get::<_, String>(0))?;
            for row in rows {
                if let std::collections::hash_map::Entry::Vacant(entry) = matched.entry(row?) {
                    let tags = self.note_tags(entry.key())?.join(" ");
                    entry.insert((String::new(), tags, String::new()));
                }
            }
            if matched.is_empty() {
                return Ok(Vec::new());
            }
            fts_candidates = Some(matched);
        }

        // Step 2: Load candidate rows with structured filters applied.
        let folder_clean = match &query.folder_prefix {
            Some(fp) if !fp.trim().is_empty() => Some(normalize_folder_prefix(fp)?),
            _ => None,
        };

        let mut sql_params: Vec<String> = Vec::new();
        let mut sql = if fts_candidates.is_some() {
            String::from(
                "SELECT n.note_key, n.rel_path, n.title, n.note_type, n.updated_at
                 FROM notes n
                 WHERE 1=1",
            )
        } else {
            String::from(
                "SELECT n.note_key, n.rel_path, n.title, n.note_type, n.updated_at,
                        f.aliases, f.tags, f.body
                 FROM notes n
                 JOIN notes_fts f ON f.note_key = n.note_key
                 WHERE 1=1",
            )
        };

        if let Some(ref cands) = fts_candidates
            && cands.len() <= 500
        {
            let mut placeholders = Vec::with_capacity(cands.len());
            for k in cands.keys() {
                sql_params.push(k.clone());
                placeholders.push(format!("?{}", sql_params.len()));
            }
            sql.push_str(&format!(" AND n.note_key IN ({})", placeholders.join(",")));
        }
        append_search_scope(
            &mut sql,
            &mut sql_params,
            query,
            folder_clean.as_deref(),
            &tags,
        );

        let q_lower = trimmed_q.to_lowercase();
        let primary_tokens: Vec<String> = trimmed_q
            .split_whitespace()
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect();
        let expanded_tokens: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();

        let mut hits: Vec<SearchHit> = Vec::new();
        if let Some(ref cands) = fts_candidates {
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (note_key, rel_path, title, note_type, updated_at) = row?;
                if allowed.is_some_and(|keys| !keys.contains(&note_key)) {
                    continue;
                }
                let Some((aliases, tags_str, body)) = cands.get(&note_key) else {
                    continue;
                };
                let path = rel_path.to_lowercase();
                let mut score = score_candidate(
                    (&q_lower, &path, query.match_all),
                    &primary_tokens,
                    &expanded_tokens,
                    &title,
                    aliases,
                    tags_str,
                    body,
                );
                if path == q_lower || path.strip_suffix(".md") == Some(&q_lower) {
                    score += 180.0;
                } else if path.contains(&q_lower) {
                    score += 35.0;
                }
                if score <= 0.0 {
                    continue;
                }
                let snippet = crate::preview::search(body, &title, &expanded_tokens);
                let tags = if tags_str.is_empty() {
                    Vec::new()
                } else {
                    tags_str.split(' ').map(str::to_string).collect()
                };
                hits.push(SearchHit {
                    note_key,
                    rel_path,
                    title,
                    note_type,
                    score,
                    snippet,
                    tags,
                    matched_via_graph: false,
                    updated_at,
                });
            }
        } else {
            let mut stmt = self.conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?;
            for row in rows {
                let (note_key, rel_path, title, note_type, updated_at, aliases, tags_str, body) =
                    row?;
                if allowed.is_some_and(|keys| !keys.contains(&note_key)) {
                    continue;
                }
                let (score, snippet_terms) = if let Some(plan) = &question {
                    let score = plan.score(&title, &aliases, &rel_path, &tags_str, &body);
                    if score == 0.0 {
                        continue;
                    }
                    (score, &plan.terms)
                } else {
                    (1.0, &expanded_tokens)
                };
                let snippet = crate::preview::search(&body, &title, snippet_terms);
                let tags = if tags_str.is_empty() {
                    Vec::new()
                } else {
                    tags_str.split(' ').map(str::to_string).collect()
                };
                hits.push(SearchHit {
                    note_key,
                    rel_path,
                    title,
                    note_type,
                    score,
                    snippet,
                    tags,
                    matched_via_graph: false,
                    updated_at,
                });
            }
        }

        // Step 3: Optional 1–2 hop graph neighborhood expansion from top lexical hits.
        let hops = query.expand_graph_hops.min(2);
        if !query.match_all
            && literal.is_none()
            && hops > 0
            && !hits.is_empty()
            && !trimmed_q.is_empty()
        {
            hits.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| b.updated_at.cmp(&a.updated_at))
                    .then_with(|| a.rel_path.cmp(&b.rel_path))
            });
            let existing: HashSet<String> = hits.iter().map(|h| h.note_key.clone()).collect();
            let seeds: Vec<(String, f64)> = hits
                .iter()
                .take(5)
                .map(|h| (h.note_key.clone(), h.score))
                .collect();
            let mut visited = existing;
            let mut frontier = seeds;
            let max_graph_hits = limit.min(25);
            let mut graph_added = 0usize;

            for hop in 1..=hops {
                if graph_added >= max_graph_hits {
                    break;
                }
                let decay = if hop == 1 { 0.35 } else { 0.15 };
                let mut next_frontier = Vec::new();
                for (src_key, src_score) in &frontier {
                    if graph_added >= max_graph_hits {
                        break;
                    }
                    let remaining = max_graph_hits - graph_added;
                    let neighbors = self.filtered_neighbor_summaries(
                        src_key,
                        query,
                        folder_clean.as_deref(),
                        &tags,
                        remaining.saturating_add(5),
                    )?;
                    for nb in neighbors {
                        if graph_added >= max_graph_hits {
                            break;
                        }
                        if allowed.is_some_and(|keys| !keys.contains(&nb.note_key))
                            || !visited.insert(nb.note_key.clone())
                        {
                            continue;
                        }
                        let nb_tags = self.note_tags(&nb.note_key)?;
                        let nb_score = (src_score * decay).max(0.5);
                        hits.push(SearchHit {
                            note_key: nb.note_key.clone(),
                            rel_path: nb.rel_path,
                            title: nb.title,
                            note_type: nb.note_type,
                            score: nb_score,
                            snippet: format!("与搜索结果相隔 {hop} 层双链"),
                            tags: nb_tags,
                            matched_via_graph: true,
                            updated_at: nb.updated_at,
                        });
                        graph_added += 1;
                        next_frontier.push((nb.note_key, nb_score));
                    }
                }
                frontier = next_frontier;
            }
        }

        hits.sort_by(|a, b| {
            a.matched_via_graph
                .cmp(&b.matched_via_graph)
                .then_with(|| b.score.total_cmp(&a.score))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        hits.truncate(limit);
        Ok(hits)
    }

    fn filtered_neighbor_summaries(
        &self,
        note_key: &str,
        query: &SearchQuery,
        folder: Option<&str>,
        required_tags: &[String],
        row_limit: usize,
    ) -> Result<Vec<NeighborSummaryRow>, EngineError> {
        let mut sql = String::from(
            "SELECT n.note_key, n.rel_path, n.title, n.note_type, n.updated_at
             FROM notes n
             WHERE n.note_key IN (
                 SELECT target_note_key FROM links WHERE source_note_key = ?1 AND target_note_key IS NOT NULL
                 UNION
                 SELECT source_note_key FROM links WHERE target_note_key = ?1
             )",
        );
        let mut q_params: Vec<String> = vec![note_key.to_string()];
        append_search_scope(&mut sql, &mut q_params, query, folder, required_tags);
        sql.push_str(&format!(
            " ORDER BY n.updated_at DESC, n.rel_path ASC LIMIT {}",
            row_limit.max(1)
        ));

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(q_params.iter()), |row| {
            Ok(NeighborSummaryRow {
                note_key: row.get(0)?,
                rel_path: row.get(1)?,
                title: row.get(2)?,
                note_type: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn load_existing_fingerprints(&self) -> Result<HashMap<String, NoteFingerprint>, EngineError> {
        let mut stmt = self.conn.prepare(
            "SELECT rel_path, note_key, revision, content_sha256, mtime_ms, byte_size FROM notes",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(NoteFingerprint {
                rel_path: row.get(0)?,
                note_key: row.get(1)?,
                revision: row.get(2)?,
                content_sha256: row.get(3)?,
                mtime_ms: row.get(4)?,
                byte_size: row.get(5)?,
            })
        })?;
        let mut map = HashMap::new();
        for r in rows {
            let fp = r?;
            map.insert(fp.rel_path.clone(), fp);
        }
        Ok(map)
    }
}

struct NeighborSummaryRow {
    note_key: String,
    rel_path: String,
    title: String,
    note_type: Option<String>,
    updated_at: String,
}

struct NoteFingerprint {
    rel_path: String,
    note_key: String,
    revision: i64,
    content_sha256: String,
    mtime_ms: i64,
    byte_size: i64,
}

fn row_to_note_summary(row: &rusqlite::Row<'_>) -> rusqlite::Result<NoteSummary> {
    let has_fm: i64 = row.get(10)?;
    Ok(NoteSummary {
        note_key: row.get(0)?,
        note_id: row.get(1)?,
        rel_path: row.get(2)?,
        folder: row.get(3)?,
        title: row.get(4)?,
        note_type: row.get(5)?,
        revision: row.get(6)?,
        content_sha256: row.get(7)?,
        byte_size: row.get(8)?,
        word_count: row.get(9)?,
        has_frontmatter: has_fm != 0,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn load_schema_map(kb_root: &Path) -> Result<HashMap<String, NoteTypeSchema>, EngineError> {
    let schemas = MetaStore::list_types(kb_root)?;
    Ok(schemas.into_iter().map(|s| (s.slug.clone(), s)).collect())
}

fn walk_kb_files(
    canon_root: &Path,
    dir: &Path,
    ignore_globs: &[String],
    md_out: &mut HashMap<String, PathBuf>,
    assets_out: &mut HashMap<String, PathBuf>,
) -> Result<(), EngineError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.file_type().is_symlink() {
            // Skip any symlink escaping kb_root or broken symlinks.
            let Ok(target) = fs::canonicalize(&path) else {
                continue;
            };
            if !target.starts_with(canon_root) {
                continue;
            }
            if target.is_dir() {
                // Do not follow directory symlinks to prevent cycles.
                continue;
            }
        }

        let Ok(rel_path) = verified_rel_path_from_abs(canon_root, &path) else {
            continue;
        };
        if should_ignore_rel_path(&rel_path, ignore_globs) {
            continue;
        }
        if meta.is_dir() {
            walk_kb_files(canon_root, &path, ignore_globs, md_out, assets_out)?;
        } else if meta.is_file() {
            if rel_path.to_ascii_lowercase().ends_with(".md") {
                md_out.insert(rel_path, path);
            } else {
                assets_out.insert(rel_path, path);
            }
        }
    }
    Ok(())
}

fn delete_note_rows(tx: &rusqlite::Transaction<'_>, note_key: &str) -> Result<(), EngineError> {
    tx.execute(
        "DELETE FROM notes_fts WHERE note_key = ?1",
        params![note_key],
    )?;
    tx.execute("DELETE FROM notes WHERE note_key = ?1", params![note_key])?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_single_note_in_tx(
    tx: &rusqlite::Transaction<'_>,
    rel_path: &str,
    raw: &str,
    content_sha256: &str,
    mtime_ms: i64,
    byte_size: i64,
    revision: i64,
    prev_note_key: Option<&str>,
    schemas: &HashMap<String, NoteTypeSchema>,
) -> Result<String, EngineError> {
    let (fm_opt, _sep, body) = YamlFrontmatter::split_markdown(raw);
    let body_byte_offset = raw.len() - body.len();

    // External copies can legitimately contain the same YAML id. Never
    // delete a different file's index row. The copy keeps a path-based key
    // without any edits to the user's Markdown.
    let note_id = match fm_opt.as_ref().and_then(YamlFrontmatter::id) {
        Some(id)
            if !id.starts_with("path:")
                && !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM notes WHERE note_key = ?1 AND rel_path <> ?2)",
                    params![id, rel_path],
                    |row| row.get::<_, bool>(0),
                )? =>
        {
            Some(id.to_owned())
        }
        _ => None,
    };
    let note_key = note_id
        .clone()
        .unwrap_or_else(|| format!("path:{rel_path}"));
    let folder = folder_of_rel_path(rel_path);
    let note_type = fm_opt
        .as_ref()
        .and_then(|f| f.note_type().map(str::to_string));
    let has_frontmatter = fm_opt.is_some();

    let blocks = parse_body_blocks(body);

    // Canonical title is ALWAYS the filename stem (without `.md`), matching Obsidian's
    // single-source-of-truth simplicity (`adr/ADR-0001 知识库架构总览.md` -> `"ADR-0001 知识库架构总览"`).
    // Any legacy YAML `title:` is preserved untouched on disk (zero-intrusion) and folded into
    // `notes_fts.aliases` below so imported notes remain searchable by their legacy title.
    let title = stem_of_rel_path(rel_path).to_string();

    let now_iso = ms_to_rfc3339(mtime_ms);
    let created_at = fm_opt
        .as_ref()
        .and_then(|f| f.created_at().map(str::to_string))
        .unwrap_or_else(|| now_iso.clone());
    let updated_at = fm_opt
        .as_ref()
        .and_then(|f| f.updated_at().map(str::to_string))
        .unwrap_or(now_iso);

    let word_count = count_mixed_words(body) as i64;
    let fm_json = fm_opt.as_ref().map(|f| {
        serde_json::to_string(&Value::Object(f.to_json_map())).unwrap_or_else(|_| "{}".to_string())
    });

    // If note_key migrated (e.g. `path:foo.md` -> `nt_<ulid>`), clean old rows cleanly.
    if let Some(old_key) = prev_note_key
        && old_key != note_key
    {
        delete_note_rows(tx, old_key)?;
    }
    delete_note_rows(tx, &note_key)?;

    tx.execute(
        "INSERT INTO notes (
            note_key, note_id, rel_path, folder, title, note_type, revision,
            content_sha256, mtime_ms, byte_size, word_count, has_frontmatter,
            frontmatter_json, diagnostics_json, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL, ?14, ?15)",
        params![
            note_key,
            note_id,
            rel_path,
            folder,
            title,
            note_type,
            revision,
            content_sha256,
            mtime_ms,
            byte_size,
            word_count,
            i64::from(has_frontmatter),
            fm_json,
            created_at,
            updated_at,
        ],
    )?;

    // Extract tags (frontmatter + body AST), anchors (headings + ^block-id), and links.
    let mut raw_tags: HashSet<String> = HashSet::new();
    if let Some(fm) = &fm_opt {
        for t in fm.tags() {
            raw_tags.insert(t);
        }
    }

    let mut extracted_links: Vec<ExtractedLink> = Vec::new();
    let mut anchors: Vec<NoteAnchor> = Vec::new();

    // Calculate line number and byte offset of each parsed block inside `raw`.
    let fm_line_offset = raw[..body_byte_offset]
        .bytes()
        .filter(|&b| b == b'\n')
        .count();
    let mut cur_line = fm_line_offset + 1;
    let mut cur_byte = body_byte_offset;

    for (b_idx, block) in blocks.iter().enumerate() {
        if b_idx > 0 {
            cur_byte += 1; // '\n' separator
        }
        let block_line_count = block.raw.bytes().filter(|&b| b == b'\n').count() + 1;

        match &block.kind {
            BlockKind::Heading {
                level,
                marker_range,
            } => {
                let heading_text = block.raw[marker_range.end..].trim();
                if !heading_text.is_empty() {
                    let (clean_label, blk_id) = strip_trailing_block_id(heading_text);
                    anchors.push(NoteAnchor {
                        kind: "heading".to_string(),
                        anchor_id: clean_label.to_string(),
                        label: clean_label.to_string(),
                        level: Some(*level),
                        line_no: cur_line,
                    });
                    if let Some(bid) = blk_id {
                        anchors.push(NoteAnchor {
                            kind: "block".to_string(),
                            anchor_id: format!("^{bid}"),
                            label: clean_label.to_string(),
                            level: None,
                            line_no: cur_line,
                        });
                    }
                }
            }
            BlockKind::EmbedBlock {
                note_path,
                heading,
                block_ref,
                alias,
                raw_range,
                ..
            } => {
                let subpath = build_subpath(heading.as_deref(), block_ref.as_deref());
                extracted_links.push(ExtractedLink {
                    raw_target: note_path.clone(),
                    subpath,
                    alias: alias.clone(),
                    kind: "embed",
                    byte_start: Some(cur_byte + raw_range.start),
                    byte_end: Some(cur_byte + raw_range.end),
                });
            }
            BlockKind::Table { table } => {
                for cell in &table.header {
                    collect_inline_tags_and_links(
                        &cell.inline,
                        cur_byte,
                        &mut raw_tags,
                        &mut extracted_links,
                    );
                }
                for row in &table.rows {
                    for cell in row {
                        collect_inline_tags_and_links(
                            &cell.inline,
                            cur_byte,
                            &mut raw_tags,
                            &mut extracted_links,
                        );
                    }
                }
            }
            _ => {
                // Detect explicit trailing `^block-id` on paragraphs, list items, quotes, etc.
                if !matches!(
                    block.kind,
                    BlockKind::CodeFence { .. }
                        | BlockKind::MermaidBlock { .. }
                        | BlockKind::MathBlock { .. }
                ) && let Some((snippet, bid)) =
                    crate::parser::split_trailing_block_id(&block.raw)
                {
                    anchors.push(NoteAnchor {
                        kind: "block".to_string(),
                        anchor_id: format!("^{bid}"),
                        label: snippet.trim().chars().take(80).collect(),
                        level: None,
                        line_no: cur_line,
                    });
                }
            }
        }

        if let BlockKind::ListItem {
            task: Some(task),
            prefix_range,
            ..
        } = &block.kind
        {
            let label = block.raw.get(prefix_range.end..).unwrap_or_default().trim();
            let label =
                crate::parser::split_trailing_block_id(label).map_or(label, |(text, _)| text);
            let search = format!("{rel_path}\n{label}").to_lowercase();
            let (label, due_date) = crate::tasks::split_deadline(label);
            tx.prepare_cached("INSERT INTO note_tasks(note_key,block_index,line,checkbox_column,checked,label,search_text,due_date)
                VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?.execute(
                params![note_key,b_idx as i64,cur_line as i64,task.checkbox_range.start as i64,task.checked,label,search,due_date])?;
        }
        collect_inline_tags_and_links(&block.inline, cur_byte, &mut raw_tags, &mut extracted_links);

        cur_byte += block.raw.len();
        cur_line += block_line_count;
    }

    // Insert expanded nested tags (`a/b/c` -> `a/b/c`, `a/b`, `a`).
    let mut expanded_tags: HashSet<String> = HashSet::new();
    for t in &raw_tags {
        let mut parts = Vec::new();
        for seg in t.split('/').filter(|s| !s.is_empty()) {
            parts.push(seg);
            expanded_tags.insert(parts.join("/"));
        }
    }
    let mut sorted_tags: Vec<String> = expanded_tags.into_iter().collect();
    sorted_tags.sort();
    for tag in &sorted_tags {
        tx.execute(
            "INSERT OR IGNORE INTO note_tags (note_key, tag) VALUES (?1, ?2)",
            params![note_key, tag],
        )?;
    }

    // Insert anchors.
    for anchor in &anchors {
        tx.execute(
            "INSERT OR IGNORE INTO note_anchors (note_key, kind, anchor_id, label, level, line_no)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                note_key,
                anchor.kind,
                anchor.anchor_id,
                anchor.label,
                anchor.level.map(i64::from),
                anchor.line_no as i64,
            ],
        )?;
    }

    // Insert frontmatter properties + extract relation links.
    let schema = note_type.as_deref().and_then(|slug| schemas.get(slug));
    if let Some(fm) = &fm_opt {
        for (prop_key, val) in fm.to_json_map() {
            let field_kind = schema
                .and_then(|s| s.fields.iter().find(|f| f.key == prop_key))
                .map(|f| f.kind);
            index_property_value(
                tx,
                &note_key,
                &prop_key,
                &val,
                field_kind,
                &mut extracted_links,
            )?;
        }
    }

    // Insert links (target_note_key resolved right after).
    for lk in &extracted_links {
        let norm = normalize_link_key(&lk.raw_target, &folder, lk.kind);
        tx.execute(
            "INSERT INTO links (
                source_note_key, raw_target, normalized_key, target_note_key,
                subpath, alias, kind, byte_start, byte_end
             ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8)",
            params![
                note_key,
                lk.raw_target,
                norm,
                lk.subpath,
                lk.alias,
                lk.kind,
                lk.byte_start.map(|v| v as i64),
                lk.byte_end.map(|v| v as i64),
            ],
        )?;
    }

    // Insert FTS5 document (including any legacy YAML `title:` in `aliases` so searching by an
    // imported note's legacy YAML title still hits cleanly while `notes.title` stays the filename stem).
    let mut fts_aliases = fm_opt
        .as_ref()
        .map(YamlFrontmatter::aliases)
        .unwrap_or_default();
    if let Some(legacy_title) = fm_opt
        .as_ref()
        .and_then(YamlFrontmatter::title)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        let legacy_lower = legacy_title.to_lowercase();
        let dup_title = legacy_lower == title.to_lowercase();
        let dup_alias = fts_aliases
            .iter()
            .any(|a| a.trim().to_lowercase() == legacy_lower);
        if !dup_title && !dup_alias {
            fts_aliases.push(legacy_title.to_string());
        }
    }
    let aliases_text = fts_aliases.join(" ");
    let tags_text = sorted_tags.join(" ");
    tx.execute(
        "INSERT INTO notes_fts (note_key, title, aliases, tags, body) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![note_key, title, aliases_text, tags_text, body],
    )?;

    Ok(note_key)
}

fn index_property_value(
    tx: &rusqlite::Transaction<'_>,
    note_key: &str,
    prop_key: &str,
    val: &Value,
    field_kind: Option<FieldKind>,
    extracted_links: &mut Vec<ExtractedLink>,
) -> Result<(), EngineError> {
    match val {
        Value::Null | Value::Object(_) => {}
        Value::Bool(b) => {
            tx.execute(
                "INSERT OR IGNORE INTO note_properties (note_key, prop_key, value_kind, text_val, num_val)
                 VALUES (?1, ?2, 'boolean', ?3, ?4)",
                params![note_key, prop_key, if *b { "true" } else { "false" }, if *b { 1.0 } else { 0.0 }],
            )?;
        }
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                tx.execute(
                    "INSERT OR IGNORE INTO note_properties (note_key, prop_key, value_kind, text_val, num_val)
                     VALUES (?1, ?2, 'number', ?3, ?4)",
                    params![note_key, prop_key, n.to_string(), f],
                )?;
            }
        }
        Value::String(s) => {
            let is_relation = field_kind == Some(FieldKind::Relation)
                || (prop_key != "id" && (s.starts_with("nt_") || s.starts_with("path:")));
            let kind_str = if is_relation {
                "relation"
            } else if matches!(field_kind, Some(FieldKind::Date | FieldKind::Datetime)) {
                "date"
            } else {
                "text"
            };
            tx.execute(
                "INSERT OR IGNORE INTO note_properties (note_key, prop_key, value_kind, text_val, num_val)
                 VALUES (?1, ?2, ?3, ?4, NULL)",
                params![note_key, prop_key, kind_str, s],
            )?;
            if is_relation && !s.trim().is_empty() {
                extracted_links.push(ExtractedLink {
                    raw_target: s.trim().to_string(),
                    subpath: None,
                    alias: None,
                    kind: "relation",
                    byte_start: None,
                    byte_end: None,
                });
            }
        }
        Value::Array(arr) => {
            for item in arr {
                index_property_value(tx, note_key, prop_key, item, field_kind, extracted_links)?;
            }
        }
    }
    Ok(())
}

fn collect_inline_tags_and_links(
    nodes: &[InlineNode],
    block_byte_offset: usize,
    tags_out: &mut HashSet<String>,
    links_out: &mut Vec<ExtractedLink>,
) {
    for node in nodes {
        match node {
            InlineNode::Tag { name, .. } => {
                tags_out.insert(name.clone());
            }
            InlineNode::Wikilink {
                range,
                note_path,
                heading,
                block_ref,
                alias,
                ..
            } => {
                links_out.push(ExtractedLink {
                    raw_target: note_path.clone(),
                    subpath: build_subpath(heading.as_deref(), block_ref.as_deref()),
                    alias: alias.clone(),
                    kind: "wikilink",
                    byte_start: Some(block_byte_offset + range.start),
                    byte_end: Some(block_byte_offset + range.end),
                });
            }
            InlineNode::Embed {
                range,
                note_path,
                heading,
                block_ref,
                alias,
                ..
            } => {
                links_out.push(ExtractedLink {
                    raw_target: note_path.clone(),
                    subpath: build_subpath(heading.as_deref(), block_ref.as_deref()),
                    alias: alias.clone(),
                    kind: "embed",
                    byte_start: Some(block_byte_offset + range.start),
                    byte_end: Some(block_byte_offset + range.end),
                });
            }
            InlineNode::Link {
                range,
                url,
                children,
                ..
            } => {
                if !is_external_url(url) && !url.starts_with('#') {
                    let (path_part, frag) = match url.split_once('#') {
                        Some((p, f)) => (p, Some(format!("#{f}"))),
                        None => (url.as_str(), None),
                    };
                    if !path_part.is_empty() {
                        links_out.push(ExtractedLink {
                            raw_target: path_part.to_string(),
                            subpath: frag,
                            alias: None,
                            kind: "markdown_link",
                            byte_start: Some(block_byte_offset + range.start),
                            byte_end: Some(block_byte_offset + range.end),
                        });
                    }
                }
                collect_inline_tags_and_links(children, block_byte_offset, tags_out, links_out);
            }
            InlineNode::Bold { children, .. }
            | InlineNode::Italic { children, .. }
            | InlineNode::Strikethrough { children, .. }
            | InlineNode::Highlight { children, .. } => {
                collect_inline_tags_and_links(children, block_byte_offset, tags_out, links_out);
            }
            InlineNode::InlineCode { .. }
            | InlineNode::InlineMath { .. }
            | InlineNode::AutoLink { .. }
            | InlineNode::EscapedChar { .. } => {}
        }
    }
}

fn build_subpath(heading: Option<&str>, block_ref: Option<&str>) -> Option<String> {
    match (heading, block_ref) {
        (Some(h), Some(b)) => Some(format!("#{h}#^{b}")),
        (Some(h), None) => Some(format!("#{h}")),
        (None, Some(b)) => Some(format!("^{b}")),
        (None, None) => None,
    }
}

fn is_external_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("data:")
        || lower.starts_with("ftp://")
}

/// In-memory lookup table for fast link target resolution (`exact id > exact path > unique stem > unique alias`).
pub(crate) struct LinkLookup {
    by_key: HashMap<String, String>,
    by_rel_path: HashMap<String, String>,
    by_rel_no_ext: HashMap<String, String>,
    by_stem_exact: HashMap<String, Vec<String>>,
    by_stem_lower: HashMap<String, Vec<String>>,
    by_alias_lower: HashMap<String, Vec<String>>,
    folder_by_key: HashMap<String, String>,
}

impl LinkLookup {
    pub(crate) fn load(conn: &Connection) -> Result<Self, EngineError> {
        let mut by_key = HashMap::new();
        let mut by_rel_path = HashMap::new();
        let mut by_rel_no_ext = HashMap::new();
        let mut by_stem_exact: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_stem_lower: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_alias_lower: HashMap<String, Vec<String>> = HashMap::new();
        let mut folder_by_key = HashMap::new();

        let mut stmt = conn
            .prepare("SELECT note_key, note_id, rel_path, folder, frontmatter_json FROM notes")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?;
        for r in rows {
            let (note_key, note_id, rel_path, folder, fm_json) = r?;
            by_key.insert(note_key.clone(), note_key.clone());
            if let Some(nid) = note_id {
                by_key.insert(nid, note_key.clone());
            }
            by_key.insert(format!("path:{rel_path}"), note_key.clone());

            by_rel_path.insert(rel_path.clone(), note_key.clone());
            by_rel_path.insert(rel_path.to_lowercase(), note_key.clone());
            let no_ext = strip_md_ext(&rel_path);
            by_rel_no_ext.insert(no_ext.to_string(), note_key.clone());
            by_rel_no_ext.insert(no_ext.to_lowercase(), note_key.clone());

            let stem = stem_of_rel_path(&rel_path);
            by_stem_exact
                .entry(stem.to_string())
                .or_default()
                .push(note_key.clone());
            by_stem_lower
                .entry(stem.to_lowercase())
                .or_default()
                .push(note_key.clone());

            if let Some(fm_str) = fm_json
                && fm_str.contains("\"aliases\"")
                && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&fm_str)
                && let Some(Value::Array(aliases)) = map.get("aliases")
            {
                for a in aliases.iter().filter_map(Value::as_str) {
                    let key = a.trim().to_lowercase();
                    if !key.is_empty() {
                        by_alias_lower
                            .entry(key)
                            .or_default()
                            .push(note_key.clone());
                    }
                }
            }

            folder_by_key.insert(note_key, folder);
        }

        Ok(Self {
            by_key,
            by_rel_path,
            by_rel_no_ext,
            by_stem_exact,
            by_stem_lower,
            by_alias_lower,
            folder_by_key,
        })
    }

    pub(crate) fn exists_relation(&self, target: &str) -> bool {
        let trimmed = target.trim();
        self.by_key.contains_key(trimmed)
            || self.by_rel_path.contains_key(trimmed)
            || self.by_rel_no_ext.contains_key(trimmed)
    }

    pub(crate) fn resolve(
        &self,
        source_note_key: &str,
        raw_target: &str,
        kind: &str,
    ) -> Option<String> {
        let trimmed = raw_target.trim();
        if trimmed.is_empty() {
            // Same-note `#heading` or `#^block` link resolves to self.
            return Some(source_note_key.to_string());
        }

        // 1. Exact note_id / note_key (`nt_...` or `path:...`)
        if let Some(k) = self.by_key.get(trimmed) {
            return Some(k.clone());
        }

        // A Markdown path is resolved from the source directory or the
        // explicit root. Never fall through to wiki-style bare-name search.
        if kind == "markdown_link" {
            let source = self
                .folder_by_key
                .get(source_note_key)
                .map(String::as_str)
                .unwrap_or("");
            let joined = resolve_markdown_path(source, trimmed)?;
            return self
                .by_rel_path
                .get(&joined)
                .or_else(|| self.by_rel_no_ext.get(strip_md_ext(&joined)))
                .or_else(|| {
                    self.by_rel_no_ext
                        .get(&strip_md_ext(&joined).to_lowercase())
                })
                .cloned();
        }

        // 3. Exact relative path (with or without `.md`)
        let clean = trimmed.trim_start_matches("./");
        if let Some(k) = self.by_rel_path.get(clean) {
            return Some(k.clone());
        }
        let no_ext = strip_md_ext(clean);
        if let Some(k) = self.by_rel_no_ext.get(no_ext) {
            return Some(k.clone());
        }
        if let Some(k) = self.by_rel_no_ext.get(&no_ext.to_lowercase()) {
            return Some(k.clone());
        }

        // 4. Unique filename stem across KB (exact case first, then lowercase)
        if !no_ext.contains('/') {
            if let Some(matches) = self.by_stem_exact.get(no_ext)
                && matches.len() == 1
            {
                return Some(matches[0].clone());
            }
            if let Some(matches) = self.by_stem_lower.get(&no_ext.to_lowercase())
                && matches.len() == 1
            {
                return Some(matches[0].clone());
            }
            // 5. Unique alias match
            if let Some(matches) = self.by_alias_lower.get(&no_ext.to_lowercase())
                && matches.len() == 1
            {
                return Some(matches[0].clone());
            }
        }

        None
    }
}

fn resolve_all_links_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<(usize, usize), EngineError> {
    let lookup = LinkLookup::load(tx)?;
    let rows: Vec<(i64, String, String, String)> = {
        let mut stmt = tx.prepare("SELECT id, source_note_key, raw_target, kind FROM links")?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        let mut v = Vec::new();
        for item in mapped {
            v.push(item?);
        }
        v
    };

    let mut total = 0usize;
    let mut ghosts = 0usize;
    let mut update_stmt = tx.prepare("UPDATE links SET target_note_key = ?1 WHERE id = ?2")?;
    for (id, src_key, raw_target, kind) in rows {
        total += 1;
        let resolved = lookup.resolve(&src_key, &raw_target, &kind);
        if resolved.is_none() {
            ghosts += 1;
        }
        update_stmt.execute(params![resolved, id])?;
    }
    Ok((total, ghosts))
}

fn resolve_incremental_links_in_tx(
    tx: &rusqlite::Transaction<'_>,
    note_key: &str,
    old_note_key: Option<&str>,
    rel_path: &str,
    aliases_lower: &[String],
) -> Result<(), EngineError> {
    let stem_lower = stem_of_rel_path(rel_path).to_lowercase();
    let no_ext_lower = strip_md_ext(rel_path).to_lowercase();
    let key_lower = note_key.to_lowercase();
    let path_key_no_ext_lower = format!("path:{no_ext_lower}");

    // Collect every normalized_key value that could resolve to this note (index-backed via idx_links_norm).
    let mut norm_keys: Vec<String> = Vec::with_capacity(4 + aliases_lower.len());
    norm_keys.push(stem_lower);
    if !norm_keys.contains(&no_ext_lower) {
        norm_keys.push(no_ext_lower);
    }
    if !norm_keys.contains(&key_lower) {
        norm_keys.push(key_lower);
    }
    if !norm_keys.contains(&path_key_no_ext_lower) {
        norm_keys.push(path_key_no_ext_lower);
    }
    for alias in aliases_lower {
        if !norm_keys.contains(alias) {
            norm_keys.push(alias.clone());
        }
    }

    // Only re-resolve:
    // 1. Outgoing links of this note,
    // 2. Incoming links currently pointing to `note_key` or `old_note_key`,
    // 3. Any links (including ghost links) whose `normalized_key` matches this note's stem/path/id/aliases.
    let mut sql = String::from(
        "SELECT id, source_note_key, raw_target, kind FROM links
         WHERE source_note_key = ?1
            OR target_note_key = ?1",
    );
    let mut q_params: Vec<String> = vec![note_key.to_string()];
    if let Some(old_k) = old_note_key
        && old_k != note_key
    {
        q_params.push(old_k.to_string());
        sql.push_str(&format!(" OR target_note_key = ?{}", q_params.len()));
    }
    if !norm_keys.is_empty() {
        let mut placeholders = Vec::with_capacity(norm_keys.len());
        for nk in norm_keys {
            q_params.push(nk);
            placeholders.push(format!("?{}", q_params.len()));
        }
        sql.push_str(&format!(
            " OR normalized_key IN ({})",
            placeholders.join(",")
        ));
    }

    let rows: Vec<(i64, String, String, String)> = {
        let mut stmt = tx.prepare(&sql)?;
        let mapped = stmt.query_map(rusqlite::params_from_iter(q_params.iter()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?;
        let mut v = Vec::new();
        for item in mapped {
            v.push(item?);
        }
        v
    };

    if rows.is_empty() {
        return Ok(());
    }

    let lookup = LinkLookup::load(tx)?;
    let mut update_stmt = tx.prepare("UPDATE links SET target_note_key = ?1 WHERE id = ?2")?;
    for (id, src_key, raw_target, kind) in rows {
        let resolved = lookup.resolve(&src_key, &raw_target, &kind);
        update_stmt.execute(params![resolved, id])?;
    }
    Ok(())
}

fn refresh_schema_diagnostics_in_tx(
    tx: &rusqlite::Transaction<'_>,
    schemas: &HashMap<String, NoteTypeSchema>,
    only_note_key: Option<&str>,
) -> Result<(), EngineError> {
    if schemas.is_empty() {
        if let Some(k) = only_note_key {
            tx.execute(
                "UPDATE notes SET diagnostics_json = '[]' WHERE note_key = ?1",
                params![k],
            )?;
        } else {
            tx.execute("UPDATE notes SET diagnostics_json = '[]'", [])?;
        }
        return Ok(());
    }

    let notes_to_check: Vec<(String, Option<String>, Option<String>)> = match only_note_key {
        Some(k) => {
            let row = tx
                .query_row(
                    "SELECT note_key, note_type, frontmatter_json FROM notes WHERE note_key = ?1",
                    params![k],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            row.into_iter().collect()
        }
        None => {
            let mut stmt = tx.prepare("SELECT note_key, note_type, frontmatter_json FROM notes")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            out
        }
    };

    let needs_lookup = notes_to_check.iter().any(|(_, nt, _)| {
        nt.as_deref()
            .and_then(|slug| schemas.get(slug))
            .is_some_and(|s| s.fields.iter().any(|f| f.kind == FieldKind::Relation))
    });
    let lookup = if needs_lookup {
        Some(LinkLookup::load(tx)?)
    } else {
        None
    };

    let mut upd = tx.prepare("UPDATE notes SET diagnostics_json = ?1 WHERE note_key = ?2")?;
    for (note_key, note_type, fm_json) in notes_to_check {
        let diags_json = if let Some(slug) = note_type.as_deref()
            && let Some(schema) = schemas.get(slug)
        {
            let fm = fm_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| match v {
                    Value::Object(map) => {
                        let mut yf = YamlFrontmatter::new();
                        for (k, val) in map {
                            yf.set(k, val);
                        }
                        Some(yf)
                    }
                    _ => None,
                });
            let diags = validate_note_properties(fm.as_ref(), schema, |target| {
                lookup.as_ref().is_some_and(|l| l.exists_relation(target))
            });
            Some(serde_json::to_string(&diags)?)
        } else {
            Some("[]".to_string())
        };
        upd.execute(params![diags_json, note_key])?;
    }
    Ok(())
}

fn load_existing_assets_in_tx(
    tx: &rusqlite::Transaction<'_>,
) -> Result<HashMap<String, (i64, i64)>, EngineError> {
    let mut stmt = tx.prepare("SELECT rel_path, mtime_ms, byte_size FROM assets")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut map = HashMap::new();
    for r in rows {
        let (p, m, s) = r?;
        map.insert(p, (m, s));
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Text, Path, Hashing & Search Scoring Helpers
// ---------------------------------------------------------------------------

/// Computes streaming lowercase hex SHA-256 of a file without loading large binaries into RAM.
pub fn hash_file_sha256(path: &Path) -> Result<String, std::io::Error> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub(crate) fn system_time_to_ms(st: Option<std::time::SystemTime>) -> i64 {
    st.and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

fn ms_to_rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

pub(crate) fn strip_md_ext(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 3 && bytes[bytes.len() - 3..].eq_ignore_ascii_case(b".md") {
        &path[..path.len() - 3]
    } else {
        path
    }
}

/// Derives the canonical note title from a relative POSIX path: the filename stem without `.md`
/// (e.g. `adr/ADR-0001 知识库架构总览.md` -> `"ADR-0001 知识库架构总览"`).
#[must_use]
pub fn stem_of_rel_path(rel_path: &str) -> &str {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    strip_md_ext(file_name)
}

pub(crate) fn normalize_link_key(raw_target: &str, source_folder: &str, kind: &str) -> String {
    let trimmed = raw_target.trim();
    if kind == "markdown_link"
        && let Some(resolved) = resolve_markdown_path(source_folder, trimmed)
    {
        return strip_md_ext(&resolved).to_lowercase();
    }
    strip_md_ext(trimmed.trim_start_matches("./")).to_lowercase()
}

/// Decode a Markdown path once. Only lookup keys reach callers. Normal
/// root confinement still applies to every file operation.
#[must_use]
pub fn resolve_markdown_path(folder: &str, href: &str) -> Option<String> {
    let path = href.split(['?', '#']).next()?;
    let path = crate::parser::percent_decode(path);
    if path.is_empty() || path.contains(['\0', '\\']) || path.starts_with("//") {
        return None;
    }
    resolve_relative_posix(if path.starts_with('/') { "" } else { folder }, &path)
}

/// Resolve a relative POSIX reference against a note's relative directory.
/// Reject references that go above the library root. The result is a lookup key,
/// and still needs the normal path validation before filesystem access.
pub fn resolve_relative_posix(base_folder: &str, rel: &str) -> Option<String> {
    let mut stack: Vec<&str> = if base_folder.is_empty() {
        Vec::new()
    } else {
        base_folder.split('/').collect()
    };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        None
    } else {
        Some(stack.join("/"))
    }
}

fn strip_trailing_block_id(s: &str) -> (&str, Option<&str>) {
    match crate::parser::split_trailing_block_id(s) {
        Some((head, id)) => (head, Some(id)),
        None => (s, None),
    }
}

fn count_mixed_words(text: &str) -> usize {
    let mut count = 0usize;
    let mut in_ascii_word = false;
    for ch in text.chars() {
        if is_cjk(ch) {
            if in_ascii_word {
                in_ascii_word = false;
            }
            count += 1;
        } else if ch.is_alphanumeric() {
            if !in_ascii_word {
                count += 1;
                in_ascii_word = true;
            }
        } else {
            in_ascii_word = false;
        }
    }
    count
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

/// Splits a query into whitespace terms plus camelCase sub-tokens (for code identifier recall).
/// Standalone hashtags constrain the results. Keep C#, punctuation and
/// an isolated '#' available as ordinary full-text search terms.
#[must_use]
pub fn split_search_text(input: &str) -> (String, Vec<String>) {
    if crate::retrieval::verbatim(input.trim()).is_some() {
        return (input.trim().to_owned(), Vec::new());
    }
    let mut words = Vec::new();
    let mut tags = Vec::new();
    for word in input.split_whitespace() {
        if let Some(tag) = word.strip_prefix('#')
            && !tag.is_empty()
            && !tag.starts_with('#')
        {
            tags.push(tag.to_owned());
        } else {
            words.push(word);
        }
    }
    (words.join(" "), tags)
}

fn append_search_scope(
    sql: &mut String,
    sql_params: &mut Vec<String>,
    query: &SearchQuery,
    folder: Option<&str>,
    tags: &[String],
) {
    if let Some(nt) = &query.note_type {
        sql_params.push(nt.clone());
        sql.push_str(&format!(" AND n.note_type = ?{}", sql_params.len()));
    }
    if let Some(fp) = folder
        && !fp.is_empty()
    {
        sql_params.push(fp.to_owned());
        let p1 = sql_params.len();
        sql_params.push(format!("{}/%", escape_like(fp)));
        let p2 = sql_params.len();
        sql.push_str(&format!(
            " AND (n.folder = ?{p1} OR n.rel_path LIKE ?{p2} ESCAPE '\\')"
        ));
    }
    for tag in tags {
        let clean_tag = tag.trim().trim_start_matches('#').to_string();
        if !clean_tag.is_empty() {
            sql_params.push(clean_tag);
            let p = sql_params.len();
            sql.push_str(&format!(
                    " AND EXISTS (SELECT 1 FROM note_tags t WHERE t.note_key = n.note_key AND t.tag = ?{p})"
                ));
        }
    }
    for (pk, pv) in &query.properties {
        sql_params.push(pk.clone());
        let p1 = sql_params.len();
        sql_params.push(pv.clone());
        let p2 = sql_params.len();
        sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM note_properties p WHERE p.note_key = n.note_key AND p.prop_key = ?{p1} AND lower(p.text_val) = lower(?{p2}))"
            ));
    }
}

pub(crate) fn split_query_terms(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw in query.split_whitespace() {
        let cleaned = raw.trim();
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            out.push(cleaned.to_string());
        }
        // Split camelCase / snake_case identifiers into sub-tokens (e.g. `DocumentBuffer` -> `Document`, `Buffer`)
        let sub_tokens = split_identifier_parts(cleaned);
        if sub_tokens.len() > 1 {
            for part in sub_tokens {
                if part.chars().count() >= 2 && seen.insert(part.to_lowercase()) {
                    out.push(part);
                }
            }
        }
    }
    out
}

fn split_identifier_parts(token: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in token.chars() {
        if ch == '_' || ch == '-' || ch == '/' || ch == '.' {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
        } else if ch.is_ascii_uppercase() && prev_lower {
            if !cur.is_empty() {
                parts.push(std::mem::take(&mut cur));
            }
            cur.push(ch);
            prev_lower = false;
        } else {
            prev_lower = ch.is_ascii_lowercase();
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

fn score_candidate(
    (full_query_lower, path, match_all): (&str, &str, bool),
    primary_tokens: &[String],
    expanded_tokens: &[String],
    title: &str,
    aliases: &str,
    tags: &str,
    body: &str,
) -> f64 {
    let title_l = title.to_lowercase();
    let aliases_l = aliases.to_lowercase();
    let tags_l = tags.to_lowercase();
    let body_l = body.to_lowercase();

    let mut score = 0.0f64;

    if title_l == full_query_lower {
        score += 120.0;
    } else if title_l.contains(full_query_lower) {
        score += 60.0;
    }
    if aliases_l.contains(full_query_lower) {
        score += 45.0;
    }
    if tags_l.contains(full_query_lower) {
        score += 30.0;
    }
    if body_l.contains(full_query_lower) {
        let count = body_l.matches(full_query_lower).count().min(10) as f64;
        score += 18.0 + count * 4.0;
    }

    let mut matched_primary = 0usize;
    for tok in primary_tokens {
        let mut hit = false;
        if title_l.contains(tok.as_str()) {
            score += 25.0;
            hit = true;
        }
        if aliases_l.contains(tok.as_str()) {
            score += 20.0;
            hit = true;
        }
        if tags_l.contains(tok.as_str()) {
            score += 15.0;
            hit = true;
        }
        if body_l.contains(tok.as_str()) {
            let count = body_l.matches(tok.as_str()).count().min(8) as f64;
            score += 8.0 + count * 2.0;
            hit = true;
        }
        if match_all && path.contains(tok.as_str()) {
            score += 12.;
            hit = true;
        }
        if hit {
            matched_primary += 1;
        } else if match_all {
            return 0.;
        }
    }

    // Bonus when all primary query terms match.
    if !primary_tokens.is_empty() && matched_primary == primary_tokens.len() {
        score += 20.0;
    }

    // Sub-token recall bonus (camelCase / snake_case parts).
    for tok in expanded_tokens {
        if primary_tokens.contains(tok) {
            continue;
        }
        if title_l.contains(tok.as_str()) {
            score += 10.0;
        } else if body_l.contains(tok.as_str()) {
            score += 5.0;
        }
    }

    score
}

pub(crate) fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub fn guess_mime_type(rel_path: &str) -> &'static str {
    let lower = rel_path.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        "image/jpeg"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".webp") {
        "image/webp"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".pdf") {
        "application/pdf"
    } else if lower.ends_with(".mp3") {
        "audio/mpeg"
    } else if lower.ends_with(".wav") {
        "audio/wav"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".txt") || lower.ends_with(".md") {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}
