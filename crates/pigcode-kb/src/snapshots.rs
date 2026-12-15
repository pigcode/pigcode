//! Zstd-compressed historical snapshots, pure-Rust unified diff, and soft-delete trash management
//! stored physically under `<data_dir>/snapshots/` and `<data_dir>/trash/`.

use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::index::KbIndex;
use crate::ulid::{
    is_valid_prefixed_id, new_snapshot_id, new_trash_id, normalize_rel_path,
    normalize_user_rel_path,
};

/// Why a note snapshot was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotReason {
    Periodic,
    AgentWrite,
    RenameRefactor,
    PreDelete,
    Manual,
}

impl SnapshotReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Periodic => "periodic",
            Self::AgentWrite => "agent_write",
            Self::RenameRefactor => "rename_refactor",
            Self::PreDelete => "pre_delete",
            Self::Manual => "manual",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "periodic" => Self::Periodic,
            "agent_write" => Self::AgentWrite,
            "rename_refactor" => Self::RenameRefactor,
            "pre_delete" => Self::PreDelete,
            _ => Self::Manual,
        }
    }
}

/// Metadata summary for a stored note snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSummary {
    pub id: String,
    pub batch_group_id: Option<String>,
    pub note_key: String,
    pub rel_path: String,
    pub revision: i64,
    pub reason: SnapshotReason,
    pub actor: String,
    pub blob_rel_path: String,
    pub byte_size: i64,
    pub created_at: String,
}

/// Unified diff result comparing a snapshot against another snapshot or current note text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotDiff {
    pub snapshot_id: String,
    pub rel_path: String,
    pub old_label: String,
    pub new_label: String,
    pub unified_diff: String,
    pub added_lines: usize,
    pub removed_lines: usize,
}

/// A soft-deleted note or asset stored in `<data_dir>/trash/<trash_id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashItem {
    pub id: String,
    pub item_kind: String,
    pub original_path: String,
    pub note_id: Option<String>,
    pub title: String,
    pub byte_size: i64,
    pub deleted_by: String,
    pub deleted_at: String,
    pub expires_at: String,
}

/// Manages zstd-compressed snapshots under `<data_dir>/snapshots/`.
pub struct SnapshotStore {
    root: PathBuf,
    periodic_coalesce_secs: i64,
}

impl SnapshotStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("snapshots"),
            periodic_coalesce_secs: 300,
        }
    }

    pub fn with_coalesce_secs(mut self, secs: i64) -> Self {
        self.periodic_coalesce_secs = secs.max(0);
        self
    }

    /// Captures a zstd-compressed snapshot of `content`.
    ///
    /// For [`SnapshotReason::Periodic`], coalesces within `periodic_coalesce_secs` and returns
    /// `Ok(None)` if a recent periodic snapshot already exists for `note_key`. All non-periodic
    /// reasons (`AgentWrite`, `RenameRefactor`, `PreDelete`, `Manual`) ALWAYS force a snapshot.
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        &self,
        index: &KbIndex,
        note_key: &str,
        rel_path: &str,
        revision: i64,
        reason: SnapshotReason,
        actor: &str,
        batch_group_id: Option<&str>,
        content: &str,
    ) -> Result<Option<SnapshotSummary>, EngineError> {
        let now = Utc::now();

        if reason == SnapshotReason::Periodic && self.periodic_coalesce_secs > 0 {
            let last_ts: Option<String> = index
                .conn()
                .query_row(
                    "SELECT created_at FROM note_snapshots
                     WHERE note_key = ?1 AND reason = 'periodic'
                     ORDER BY created_at DESC LIMIT 1",
                    params![note_key],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(ts_str) = last_ts
                && let Ok(parsed) = DateTime::parse_from_rfc3339(&ts_str)
                && (now - parsed.with_timezone(&Utc))
                    < Duration::seconds(self.periodic_coalesce_secs)
            {
                return Ok(None);
            }
        }

        let snap_id = new_snapshot_id();
        let group_folder = batch_group_id
            .map(sanitize_dir_segment)
            .unwrap_or_else(|| sanitize_dir_segment(note_key));
        let blob_rel_path = format!("{group_folder}/{snap_id}.zst");
        let blob_abs = self.root.join(&blob_rel_path);
        if let Some(parent) = blob_abs.parent() {
            fs::create_dir_all(parent)?;
        }

        let compressed = zstd::stream::encode_all(content.as_bytes(), 3)?;
        fs::write(&blob_abs, &compressed)?;

        let created_at = now.to_rfc3339();
        let byte_size = content.len() as i64;
        index.conn().execute(
            "INSERT INTO note_snapshots (
                id, batch_group_id, note_key, rel_path, revision,
                reason, actor, blob_rel_path, byte_size, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                snap_id,
                batch_group_id,
                note_key,
                rel_path,
                revision,
                reason.as_str(),
                actor,
                blob_rel_path,
                byte_size,
                created_at,
            ],
        )?;

        Ok(Some(SnapshotSummary {
            id: snap_id,
            batch_group_id: batch_group_id.map(str::to_string),
            note_key: note_key.to_string(),
            rel_path: rel_path.to_string(),
            revision,
            reason,
            actor: actor.to_string(),
            blob_rel_path,
            byte_size,
            created_at,
        }))
    }

    /// Only called for a just-created rename group after the filesystem and
    /// index have both been restored. Incomplete groups must never be offered
    /// to the user as valid history.
    pub(crate) fn discard_failed_batch(
        &self,
        index: &KbIndex,
        group: &str,
    ) -> Result<(), EngineError> {
        let snapshots = self.list_for_batch(index, group)?;
        let tx = index.conn().unchecked_transaction()?;
        tx.execute(
            "DELETE FROM snapshot_batch_moves WHERE batch_group_id=?1",
            params![group],
        )?;
        tx.execute(
            "DELETE FROM note_snapshots WHERE batch_group_id=?1",
            params![group],
        )?;
        tx.commit()?;
        for snap in snapshots {
            if let Ok(blob) = normalize_rel_path(&snap.blob_rel_path) {
                drop(fs::remove_file(self.root.join(blob)));
            }
        }
        drop(fs::remove_dir(self.root.join(sanitize_dir_segment(group))));
        Ok(())
    }

    pub fn get_summary(
        &self,
        index: &KbIndex,
        snapshot_id: &str,
    ) -> Result<Option<SnapshotSummary>, EngineError> {
        index
            .conn()
            .query_row(
                "SELECT id, batch_group_id, note_key, rel_path, revision,
                        reason, actor, blob_rel_path, byte_size, created_at
                 FROM note_snapshots WHERE id = ?1",
                params![snapshot_id],
                row_to_snapshot,
            )
            .optional()
            .map_err(EngineError::Sqlite)
    }

    pub fn list_for_note(
        &self,
        index: &KbIndex,
        note_key: &str,
        limit: usize,
    ) -> Result<Vec<SnapshotSummary>, EngineError> {
        let limit = if limit == 0 { 50 } else { limit } as i64;
        let mut stmt = index.conn().prepare(
            "SELECT id, batch_group_id, note_key, rel_path, revision,
                    reason, actor, blob_rel_path, byte_size, created_at
             FROM note_snapshots
             WHERE note_key = ?1
             ORDER BY created_at DESC, id DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![note_key, limit], row_to_snapshot)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_for_batch(
        &self,
        index: &KbIndex,
        batch_group_id: &str,
    ) -> Result<Vec<SnapshotSummary>, EngineError> {
        let mut stmt = index.conn().prepare(
            "SELECT id, batch_group_id, note_key, rel_path, revision,
                    reason, actor, blob_rel_path, byte_size, created_at
             FROM note_snapshots
             WHERE batch_group_id = ?1
             ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![batch_group_id], row_to_snapshot)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn read_content(
        &self,
        index: &KbIndex,
        snapshot_id: &str,
    ) -> Result<(SnapshotSummary, String), EngineError> {
        let summary = self
            .get_summary(index, snapshot_id)?
            .ok_or_else(|| EngineError::NotFound(format!("snapshot {snapshot_id}")))?;
        let clean_blob = normalize_rel_path(&summary.blob_rel_path)?;
        let blob_abs = self.root.join(&clean_blob);
        let compressed = fs::read(&blob_abs)?;
        let raw = zstd::stream::decode_all(compressed.as_slice())?;
        let text = String::from_utf8(raw).map_err(|e| {
            EngineError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        })?;
        Ok((summary, text))
    }
}

/// Manages soft-deleted notes/assets under `<data_dir>/trash/<trash_id>/`.
pub struct TrashStore {
    root: PathBuf,
}

impl TrashStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("trash"),
        }
    }

    pub fn payload_path(&self, trash_id: &str) -> PathBuf {
        self.root.join(trash_id).join("payload")
    }

    /// Moves a file from `abs_source` into `<data_dir>/trash/<trash_id>/payload` and indexes it.
    #[allow(clippy::too_many_arguments)]
    pub fn move_to_trash(
        &self,
        index: &KbIndex,
        abs_source: &Path,
        item_kind: &str,
        original_rel_path: &str,
        note_id: Option<&str>,
        title: &str,
        deleted_by: &str,
        retention_days: u32,
    ) -> Result<TrashItem, EngineError> {
        let trash_id = new_trash_id();
        let item_dir = self.root.join(&trash_id);
        fs::create_dir_all(&item_dir)?;
        let dest = item_dir.join("payload");

        let byte_size = fs::metadata(abs_source)?.len() as i64;
        if fs::rename(abs_source, &dest).is_err() {
            fs::copy(abs_source, &dest)?;
            fs::remove_file(abs_source)?;
        }

        let now = Utc::now();
        let deleted_at = now.to_rfc3339();
        let expires_at = (now + Duration::days(i64::from(retention_days.max(1)))).to_rfc3339();

        index.conn().execute(
            "INSERT INTO trash_items (
                id, item_kind, original_path, note_id, title,
                byte_size, deleted_by, deleted_at, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                trash_id,
                item_kind,
                original_rel_path,
                note_id,
                title,
                byte_size,
                deleted_by,
                deleted_at,
                expires_at,
            ],
        )?;

        Ok(TrashItem {
            id: trash_id,
            item_kind: item_kind.to_string(),
            original_path: original_rel_path.to_string(),
            note_id: note_id.map(str::to_string),
            title: title.to_string(),
            byte_size,
            deleted_by: deleted_by.to_string(),
            deleted_at,
            expires_at,
        })
    }

    pub fn list(&self, index: &KbIndex) -> Result<Vec<TrashItem>, EngineError> {
        let mut stmt = index.conn().prepare(
            "SELECT id, item_kind, original_path, note_id, title,
                    byte_size, deleted_by, deleted_at, expires_at
             FROM trash_items ORDER BY deleted_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], row_to_trash_item)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get(&self, index: &KbIndex, trash_id: &str) -> Result<Option<TrashItem>, EngineError> {
        if !is_valid_prefixed_id(trash_id, "tr_") {
            return Err(EngineError::PathTraversal {
                path: trash_id.to_string(),
            });
        }
        index
            .conn()
            .query_row(
                "SELECT id, item_kind, original_path, note_id, title,
                        byte_size, deleted_by, deleted_at, expires_at
                 FROM trash_items WHERE id = ?1",
                params![trash_id],
                row_to_trash_item,
            )
            .optional()
            .map_err(EngineError::Sqlite)
    }

    /// Restores a trashed item back into `kb_root` (at `override_rel_path` or `original_path`)
    /// and removes the trash record. Returns the final restored POSIX `rel_path`.
    pub fn restore(
        &self,
        index: &KbIndex,
        kb_root: &Path,
        trash_id: &str,
        override_rel_path: Option<&str>,
    ) -> Result<(TrashItem, String), EngineError> {
        if !is_valid_prefixed_id(trash_id, "tr_") {
            return Err(EngineError::PathTraversal {
                path: trash_id.to_string(),
            });
        }
        let item = self
            .get(index, trash_id)?
            .ok_or_else(|| EngineError::NotFound(format!("trash item {trash_id}")))?;

        let target_rel = match override_rel_path {
            Some(p) => normalize_user_rel_path(p)?,
            None => normalize_user_rel_path(&item.original_path)?,
        };
        if item.item_kind == "note" {
            crate::ulid::normalize_note_path(&target_rel)?;
        }
        let target_abs = crate::ulid::resolve_path_within_root(kb_root, &target_rel)?;
        if target_abs.exists() {
            return Err(EngineError::AlreadyExists(target_rel));
        }

        let payload = self.payload_path(trash_id);
        if !payload.is_file() {
            return Err(EngineError::NotFound(format!(
                "trash payload missing for {trash_id}"
            )));
        }
        if let Some(parent) = target_abs.parent() {
            fs::create_dir_all(parent)?;
        }
        if fs::rename(&payload, &target_abs).is_err() {
            fs::copy(&payload, &target_abs)?;
            fs::remove_file(&payload)?;
        }
        remove_dir_if_exists(&self.root.join(trash_id))?;
        index
            .conn()
            .execute("DELETE FROM trash_items WHERE id = ?1", params![trash_id])?;

        Ok((item, target_rel))
    }

    /// Permanently purges either a single trash item, all expired items, or all trash items.
    pub fn purge(
        &self,
        index: &KbIndex,
        trash_id: Option<&str>,
        expired_only: bool,
        now_override: Option<DateTime<Utc>>,
    ) -> Result<usize, EngineError> {
        if let Some(id) = trash_id {
            if !is_valid_prefixed_id(id, "tr_") {
                return Err(EngineError::PathTraversal {
                    path: id.to_string(),
                });
            }
            let deleted = index
                .conn()
                .execute("DELETE FROM trash_items WHERE id = ?1", params![id])?;
            if deleted > 0 {
                remove_dir_if_exists(&self.root.join(id))?;
            }
            return Ok(deleted);
        }

        let now = now_override.unwrap_or_else(Utc::now);
        let items = self.list(index)?;
        let mut purged = 0usize;
        for item in items {
            if !is_valid_prefixed_id(&item.id, "tr_") {
                continue;
            }
            let should_purge = if expired_only {
                DateTime::parse_from_rfc3339(&item.expires_at)
                    .map(|exp| exp.with_timezone(&Utc) <= now)
                    .unwrap_or(false)
            } else {
                true
            };
            if should_purge {
                let deleted = index
                    .conn()
                    .execute("DELETE FROM trash_items WHERE id = ?1", params![item.id])?;
                if deleted > 0 {
                    remove_dir_if_exists(&self.root.join(&item.id))?;
                    purged += 1;
                }
            }
        }
        Ok(purged)
    }
}

fn remove_dir_if_exists(path: &Path) -> Result<(), EngineError> {
    if path.exists() {
        fs::remove_dir_all(path)?;
    }
    Ok(())
}

fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotSummary> {
    let reason_str: String = row.get(5)?;
    Ok(SnapshotSummary {
        id: row.get(0)?,
        batch_group_id: row.get(1)?,
        note_key: row.get(2)?,
        rel_path: row.get(3)?,
        revision: row.get(4)?,
        reason: SnapshotReason::from_db_str(&reason_str),
        actor: row.get(6)?,
        blob_rel_path: row.get(7)?,
        byte_size: row.get(8)?,
        created_at: row.get(9)?,
    })
}

fn row_to_trash_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<TrashItem> {
    Ok(TrashItem {
        id: row.get(0)?,
        item_kind: row.get(1)?,
        original_path: row.get(2)?,
        note_id: row.get(3)?,
        title: row.get(4)?,
        byte_size: row.get(5)?,
        deleted_by: row.get(6)?,
        deleted_at: row.get(7)?,
        expires_at: row.get(8)?,
    })
}

fn sanitize_dir_segment(s: &str) -> String {
    let clean: String = s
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
    if clean.is_empty() {
        "misc".to_string()
    } else {
        clean
    }
}

/// Computes a pure-Rust line-level unified diff (`--- old`, `+++ new`, `@@ ... @@` hunks).
/// Returns `(unified_diff_text, added_lines, removed_lines)`.
pub fn unified_diff(
    old_label: &str,
    old_text: &str,
    new_label: &str,
    new_text: &str,
    context_lines: usize,
) -> (String, usize, usize) {
    let old_lines: Vec<&str> = if old_text.is_empty() {
        Vec::new()
    } else {
        old_text.split('\n').collect()
    };
    let new_lines: Vec<&str> = if new_text.is_empty() {
        Vec::new()
    } else {
        new_text.split('\n').collect()
    };

    #[derive(Clone, Copy)]
    enum DiffOp<'a> {
        Equal(&'a str),
        Remove(&'a str),
        Add(&'a str),
    }

    // Trim common prefix and suffix for O(changed) memory & speed.
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < (old_lines.len() - prefix)
        && suffix < (new_lines.len() - prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    let mut ops: Vec<DiffOp<'_>> = Vec::with_capacity(old_lines.len() + new_lines.len());
    for &l in &old_lines[..prefix] {
        ops.push(DiffOp::Equal(l));
    }

    // Standard LCS DP on middle slice (falls back cleanly for very large diffs > 4,000 changed lines).
    if old_mid.len().saturating_mul(new_mid.len()) <= 4_000_000 {
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let stride = n + 1;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                ops.push(DiffOp::Equal(old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push(DiffOp::Remove(old_mid[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Add(new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Remove(old_mid[i]));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Add(new_mid[j]));
            j += 1;
        }
    } else {
        for &l in old_mid {
            ops.push(DiffOp::Remove(l));
        }
        for &l in new_mid {
            ops.push(DiffOp::Add(l));
        }
    }

    for &l in &old_lines[old_lines.len() - suffix..] {
        ops.push(DiffOp::Equal(l));
    }

    let mut added = 0usize;
    let mut removed = 0usize;
    let mut change_indices = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        match op {
            DiffOp::Add(_) => {
                added += 1;
                change_indices.push(idx);
            }
            DiffOp::Remove(_) => {
                removed += 1;
                change_indices.push(idx);
            }
            DiffOp::Equal(_) => {}
        }
    }

    if change_indices.is_empty() {
        return (String::new(), 0, 0);
    }

    // Merge change indices into hunks with `context_lines`.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let hs = idx.saturating_sub(context_lines);
        let he = (idx + context_lines + 1).min(ops.len());
        if let Some(last) = hunks.last_mut()
            && hs <= last.1
        {
            last.1 = last.1.max(he);
            continue;
        }
        hunks.push((hs, he));
    }

    let mut out = format!("--- {old_label}\n+++ {new_label}\n");
    // Hunks are ordered and disjoint. Advance both line numbers only
    // over the gap since the previous start, even for sparse edits.
    let (mut cursor, mut old_start, mut new_start) = (0, 1usize, 1usize);
    for (hs, he) in hunks {
        for op in &ops[cursor..hs] {
            match op {
                DiffOp::Equal(_) => {
                    old_start += 1;
                    new_start += 1;
                }
                DiffOp::Remove(_) => old_start += 1,
                DiffOp::Add(_) => new_start += 1,
            }
        }
        cursor = hs;
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        for op in &ops[hs..he] {
            match op {
                DiffOp::Equal(_) => {
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Remove(_) => old_count += 1,
                DiffOp::Add(_) => new_count += 1,
            }
        }
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[hs..he] {
            match op {
                DiffOp::Equal(l) => {
                    out.push(' ');
                    out.push_str(l);
                    out.push('\n');
                }
                DiffOp::Remove(l) => {
                    out.push('-');
                    out.push_str(l);
                    out.push('\n');
                }
                DiffOp::Add(l) => {
                    out.push('+');
                    out.push_str(l);
                    out.push('\n');
                }
            }
        }
    }

    (out, added, removed)
}
