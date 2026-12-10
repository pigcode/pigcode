//! Additive SQLite v1 persistence for Pigcode Bots Auto-Learning, Memory Review cursors,
//! and Re-add Guard forgotten memory fingerprints (`PRAGMA user_version = 1` unchanged).

use pigcode_protocol::{
    BotId, BotLearningId, BotLearningKind, BotLearningProposal, BotLearningStatus, HostId, ThreadId,
};
use rusqlite::{OptionalExtension, params};

use super::{StorageError, StorageHandle, now_utc_iso8601};

pub(super) const BOT_LEARNING_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_learning_proposals (
    id TEXT PRIMARY KEY,
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    title TEXT NOT NULL,
    target_doc TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    old_text TEXT,
    proposed_text TEXT NOT NULL,
    skill_slug TEXT,
    skill_description TEXT,
    fact_hash TEXT NOT NULL,
    source_thread_id TEXT,
    decision_note TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    decided_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_bot_learning_bot_status
    ON bot_learning_proposals(bot_id, status, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_bot_learning_bot_hash
    ON bot_learning_proposals(bot_id, fact_hash);

CREATE TABLE IF NOT EXISTS bot_forgotten_memory_hashes (
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    fact_hash TEXT NOT NULL,
    preview TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    PRIMARY KEY(bot_id, fact_hash)
);

CREATE TABLE IF NOT EXISTS bot_learning_cursors (
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    thread_id TEXT NOT NULL,
    last_reviewed_seq INTEGER NOT NULL DEFAULT 0,
    last_reviewed_at TEXT NOT NULL,
    PRIMARY KEY(bot_id, thread_id)
);
";

/// Input payload for creating a persistent [`BotLearningProposal`].
#[derive(Debug, Clone)]
pub struct NewBotLearningProposal {
    pub id: BotLearningId,
    pub bot_id: BotId,
    pub kind: BotLearningKind,
    pub title: String,
    pub target_doc: String,
    pub summary: String,
    pub old_text: Option<String>,
    pub proposed_text: String,
    pub skill_slug: Option<String>,
    pub skill_description: Option<String>,
    pub fact_hash: String,
    pub source_thread_id: Option<ThreadId>,
}

fn kind_to_db(kind: BotLearningKind) -> &'static str {
    match kind {
        BotLearningKind::MemoryAdd => "memory-add",
        BotLearningKind::MemoryReplace => "memory-replace",
        BotLearningKind::MemoryRemove => "memory-remove",
        BotLearningKind::SkillCreate => "skill-create",
        BotLearningKind::SkillUpdate => "skill-update",
    }
}

fn kind_from_db(raw: &str) -> Result<BotLearningKind, StorageError> {
    match raw {
        "memory-add" => Ok(BotLearningKind::MemoryAdd),
        "memory-replace" => Ok(BotLearningKind::MemoryReplace),
        "memory-remove" => Ok(BotLearningKind::MemoryRemove),
        "skill-create" => Ok(BotLearningKind::SkillCreate),
        "skill-update" => Ok(BotLearningKind::SkillUpdate),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_learning_proposals.kind: {other}"
        ))),
    }
}

fn status_to_db(status: BotLearningStatus) -> &'static str {
    match status {
        BotLearningStatus::Pending => "pending",
        BotLearningStatus::Approved => "approved",
        BotLearningStatus::Rejected => "rejected",
    }
}

fn status_from_db(raw: &str) -> Result<BotLearningStatus, StorageError> {
    match raw {
        "pending" => Ok(BotLearningStatus::Pending),
        "approved" => Ok(BotLearningStatus::Approved),
        "rejected" => Ok(BotLearningStatus::Rejected),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_learning_proposals.status: {other}"
        ))),
    }
}

fn row_to_proposal(
    row: &rusqlite::Row<'_>,
    host_id: &HostId,
) -> Result<BotLearningProposal, StorageError> {
    let kind_raw: String = row.get(2)?;
    let status_raw: String = row.get(3)?;
    let source_tid: Option<String> = row.get(12)?;
    Ok(BotLearningProposal {
        id: BotLearningId(row.get(0)?),
        bot_id: BotId(row.get(1)?),
        host_id: host_id.clone(),
        kind: kind_from_db(&kind_raw)?,
        status: status_from_db(&status_raw)?,
        title: row.get(4)?,
        target_doc: row.get(5)?,
        summary: row.get(6)?,
        old_text: row.get(7)?,
        proposed_text: row.get(8)?,
        skill_slug: row.get(9)?,
        skill_description: row.get(10)?,
        fact_hash: row.get(11)?,
        source_thread_id: source_tid.map(ThreadId),
        decision_note: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        decided_at: row.get(16)?,
    })
}

const SELECT_PROPOSAL_COLS: &str = "
    id, bot_id, kind, status, title, target_doc, summary, old_text, proposed_text,
    skill_slug, skill_description, fact_hash, source_thread_id, decision_note,
    created_at, updated_at, decided_at
";

impl StorageHandle {
    /// Lists learning proposals for a Bot (ordered newest first), along with forgotten guard count
    /// and the latest review timestamp.
    pub(crate) async fn list_bot_learning_proposals(
        &self,
        host_id: HostId,
        bot_id: BotId,
        include_decided: bool,
    ) -> Result<(Vec<BotLearningProposal>, u32, Option<String>), StorageError> {
        self.run(move |conn| {
            let sql = if include_decided {
                format!(
                    "SELECT {SELECT_PROPOSAL_COLS} FROM bot_learning_proposals
                     WHERE bot_id = ?1
                     ORDER BY CASE status WHEN 'pending' THEN 0 ELSE 1 END, updated_at DESC
                     LIMIT 200"
                )
            } else {
                format!(
                    "SELECT {SELECT_PROPOSAL_COLS} FROM bot_learning_proposals
                     WHERE bot_id = ?1 AND status = 'pending'
                     ORDER BY updated_at DESC
                     LIMIT 200"
                )
            };
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params![bot_id.0])?;
            let mut proposals = Vec::new();
            while let Some(row) = rows.next()? {
                proposals.push(row_to_proposal(row, &host_id)?);
            }

            let guard_cutoff = (chrono::Utc::now() - chrono::Duration::days(14))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let forgotten_count: u32 = conn.query_row(
                "SELECT COUNT(*) FROM bot_forgotten_memory_hashes
                 WHERE bot_id = ?1 AND created_at >= ?2",
                params![bot_id.0, guard_cutoff],
                |row| row.get(0),
            )?;
            let last_reviewed_at: Option<String> = conn
                .query_row(
                    "SELECT MAX(last_reviewed_at) FROM bot_learning_cursors WHERE bot_id = ?1",
                    params![bot_id.0],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();

            Ok((proposals, forgotten_count, last_reviewed_at))
        })
        .await
    }

    /// Reads a single learning proposal scoped to `bot_id`.
    pub(crate) async fn get_bot_learning_proposal(
        &self,
        host_id: HostId,
        bot_id: BotId,
        proposal_id: BotLearningId,
    ) -> Result<Option<BotLearningProposal>, StorageError> {
        self.run(move |conn| {
            let sql = format!(
                "SELECT {SELECT_PROPOSAL_COLS} FROM bot_learning_proposals
                 WHERE id = ?1 AND bot_id = ?2"
            );
            conn.query_row(&sql, params![proposal_id.0, bot_id.0], |row| {
                Ok(row_to_proposal(row, &host_id))
            })
            .optional()?
            .transpose()
        })
        .await
    }

    /// Inserts a new pending proposal unless an identical pending `fact_hash` already exists.
    /// Returns `Ok(Some(proposal))` if inserted, or `Ok(None)` if deduplicated.
    pub async fn insert_bot_learning_proposal_dedup(
        &self,
        host_id: HostId,
        new: NewBotLearningProposal,
    ) -> Result<Option<BotLearningProposal>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM bot_learning_proposals
                    WHERE bot_id = ?1 AND fact_hash = ?2 AND status = 'pending'
                )",
                params![new.bot_id.0, new.fact_hash],
                |row| row.get(0),
            )?;
            if exists {
                tx.commit()?;
                return Ok(None);
            }
            let now = now_utc_iso8601();
            tx.execute(
                "INSERT INTO bot_learning_proposals (
                    id, bot_id, kind, status, title, target_doc, summary, old_text, proposed_text,
                    skill_slug, skill_description, fact_hash, source_thread_id, decision_note,
                    created_at, updated_at, decided_at
                 ) VALUES (?1, ?2, ?3, 'pending', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13, ?13, NULL)",
                params![
                    new.id.0,
                    new.bot_id.0,
                    kind_to_db(new.kind),
                    new.title,
                    new.target_doc,
                    new.summary,
                    new.old_text,
                    new.proposed_text,
                    new.skill_slug,
                    new.skill_description,
                    new.fact_hash,
                    new.source_thread_id.as_ref().map(|t| t.0.as_str()),
                    now,
                ],
            )?;
            tx.commit()?;
            Ok(Some(BotLearningProposal {
                id: new.id,
                bot_id: new.bot_id,
                host_id,
                kind: new.kind,
                status: BotLearningStatus::Pending,
                title: new.title,
                target_doc: new.target_doc,
                summary: new.summary,
                old_text: new.old_text,
                proposed_text: new.proposed_text,
                skill_slug: new.skill_slug,
                skill_description: new.skill_description,
                fact_hash: new.fact_hash,
                source_thread_id: new.source_thread_id,
                decision_note: None,
                created_at: now.clone(),
                updated_at: now,
                decided_at: None,
            }))
        })
        .await
    }

    /// Marks a pending proposal as `Approved` or `Rejected` (optionally recording its `fact_hash`
    /// in the Re-add Guard atomically inside the same SQLite transaction).
    pub(crate) async fn decide_bot_learning_proposal(
        &self,
        host_id: HostId,
        bot_id: BotId,
        proposal_id: BotLearningId,
        new_status: BotLearningStatus,
        note: Option<String>,
        record_readd_guard_preview: Option<(String, String)>,
    ) -> Result<Option<BotLearningProposal>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction()?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_learning_proposals
                 SET status = ?3, decision_note = ?4, updated_at = ?5, decided_at = ?5
                 WHERE id = ?1 AND bot_id = ?2 AND status = 'pending'",
                params![proposal_id.0, bot_id.0, status_to_db(new_status), note, now,],
            )?;
            if updated == 0 {
                tx.rollback()?;
                return Ok(None);
            }
            if let Some((fact_hash, preview)) = record_readd_guard_preview {
                let cutoff = (chrono::Utc::now() - chrono::Duration::days(14))
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let _pruned = tx.execute(
                    "DELETE FROM bot_forgotten_memory_hashes WHERE bot_id = ?1 AND created_at < ?2",
                    params![bot_id.0, cutoff],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO bot_forgotten_memory_hashes
                        (bot_id, fact_hash, preview, created_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![bot_id.0, fact_hash, preview, now],
                )?;
            }
            let sql = format!(
                "SELECT {SELECT_PROPOSAL_COLS} FROM bot_learning_proposals
                 WHERE id = ?1 AND bot_id = ?2"
            );
            let proposal = tx.query_row(&sql, params![proposal_id.0, bot_id.0], |row| {
                Ok(row_to_proposal(row, &host_id))
            })??;
            tx.commit()?;
            Ok(Some(proposal))
        })
        .await
    }

    /// Returns `true` if `fact_hash` is currently blocked by the Bot's 14-day Re-add Guard.
    pub(crate) async fn is_bot_memory_hash_forgotten(
        &self,
        bot_id: BotId,
        fact_hash: String,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(14))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            Ok(conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM bot_forgotten_memory_hashes
                    WHERE bot_id = ?1 AND fact_hash = ?2 AND created_at >= ?3
                )",
                params![bot_id.0, fact_hash, cutoff],
                |row| row.get(0),
            )?)
        })
        .await
    }

    /// Records a fact hash directly into the Bot's Re-add Guard (e.g. after explicit `MemoryRemove`)
    /// atomically inside an `IMMEDIATE` transaction.
    pub(crate) async fn record_bot_forgotten_memory_hash(
        &self,
        bot_id: BotId,
        fact_hash: String,
        preview: String,
    ) -> Result<(), StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let cutoff = (chrono::Utc::now() - chrono::Duration::days(14))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            let _pruned = tx.execute(
                "DELETE FROM bot_forgotten_memory_hashes WHERE bot_id = ?1 AND created_at < ?2",
                params![bot_id.0, cutoff],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO bot_forgotten_memory_hashes
                    (bot_id, fact_hash, preview, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![bot_id.0, fact_hash, preview, now],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Clears all Re-add Guard entries for a Bot and returns how many were removed.
    pub(crate) async fn clear_bot_forgotten_memory_hashes(
        &self,
        bot_id: BotId,
    ) -> Result<u32, StorageError> {
        self.run(move |conn| {
            let count = conn.execute(
                "DELETE FROM bot_forgotten_memory_hashes WHERE bot_id = ?1",
                params![bot_id.0],
            )?;
            Ok(u32::try_from(count).unwrap_or(u32::MAX))
        })
        .await
    }

    /// Reads the last reviewed event `seq` for `(bot_id, thread_id)`.
    pub(crate) async fn get_bot_learning_cursor(
        &self,
        bot_id: BotId,
        thread_id: ThreadId,
    ) -> Result<u64, StorageError> {
        self.run(move |conn| {
            let seq: Option<i64> = conn
                .query_row(
                    "SELECT last_reviewed_seq FROM bot_learning_cursors
                     WHERE bot_id = ?1 AND thread_id = ?2",
                    params![bot_id.0, thread_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(seq.and_then(|v| u64::try_from(v).ok()).unwrap_or(0))
        })
        .await
    }

    /// Monotonically advances the review cursor for `(bot_id, thread_id)`.
    pub(crate) async fn upsert_bot_learning_cursor(
        &self,
        bot_id: BotId,
        thread_id: ThreadId,
        last_reviewed_seq: u64,
        reviewed_at: String,
    ) -> Result<(), StorageError> {
        self.run(move |conn| {
            let seq_i64 = i64::try_from(last_reviewed_seq).unwrap_or(i64::MAX);
            conn.execute(
                "INSERT INTO bot_learning_cursors (bot_id, thread_id, last_reviewed_seq, last_reviewed_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(bot_id, thread_id) DO UPDATE SET
                    last_reviewed_seq = MAX(bot_learning_cursors.last_reviewed_seq, excluded.last_reviewed_seq),
                    last_reviewed_at = excluded.last_reviewed_at",
                params![bot_id.0, thread_id.0, seq_i64, reviewed_at],
            )?;
            Ok(())
        })
        .await
    }
}
