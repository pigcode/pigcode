//! Additive SQLite v1 persistence for Multi-Bot Group Channels (`bot_channels`,
//! `bot_channel_members`, `bot_channel_messages`).
//!
//! Keeps `PRAGMA user_version = 1` unchanged (registered via `ensure_bots_schema`).

use pigcode_protocol::{
    BotChannelAuthorKind, BotChannelDispatch, BotChannelDispatchStatus, BotChannelId,
    BotChannelMessage, BotChannelMessageId, BotChannelSummary, BotId, HostId, InitiatorKind,
    PermissionMode, RunId, ThreadId,
};
use rusqlite::{OptionalExtension, params};

use super::bots::{initiator_kind_from_str, initiator_kind_to_str};
use super::{
    StorageError, StorageHandle, now_utc_iso8601, permission_mode_from_str, permission_mode_to_str,
};

/// Additive DDL invoked from `ensure_bots_schema` without bumping `PRAGMA user_version`.
pub const BOT_CHANNELS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_channels (
    id                   TEXT PRIMARY KEY,
    name                 TEXT NOT NULL,
    topic                TEXT NOT NULL DEFAULT '',
    default_bot_id       TEXT REFERENCES bots(id) ON DELETE SET NULL,
    last_message_preview TEXT,
    last_message_at      TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS bot_channel_members (
    channel_id TEXT NOT NULL REFERENCES bot_channels(id) ON DELETE CASCADE,
    bot_id     TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    position   INTEGER NOT NULL DEFAULT 0,
    thread_id  TEXT REFERENCES threads(id) ON DELETE SET NULL,
    added_at   TEXT NOT NULL,
    PRIMARY KEY (channel_id, bot_id)
);
CREATE INDEX IF NOT EXISTS idx_bot_channel_members_channel
    ON bot_channel_members(channel_id, position ASC);

CREATE TABLE IF NOT EXISTS bot_channel_messages (
    id                     TEXT PRIMARY KEY,
    channel_id             TEXT NOT NULL REFERENCES bot_channels(id) ON DELETE CASCADE,
    author_kind            TEXT NOT NULL CHECK (author_kind IN ('user', 'bot', 'system')),
    author_bot_id          TEXT REFERENCES bots(id) ON DELETE SET NULL,
    author_name            TEXT NOT NULL,
    text                   TEXT NOT NULL,
    mentioned_bot_ids_json TEXT NOT NULL DEFAULT '[]',
    handoff_depth          INTEGER NOT NULL DEFAULT 0,
    run_id                 TEXT,
    created_at             TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_channel_messages_channel_time
    ON bot_channel_messages(channel_id, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_bot_channel_messages_channel_run
    ON bot_channel_messages(channel_id, run_id);
"#;

/// Initializes the channel dispatch ledger independently of the channel and message tables.
pub const BOT_CHANNEL_DISPATCHES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_channel_dispatches (
    id                 TEXT PRIMARY KEY,
    channel_id         TEXT NOT NULL REFERENCES bot_channels(id) ON DELETE CASCADE,
    source_message_id  TEXT NOT NULL REFERENCES bot_channel_messages(id) ON DELETE CASCADE,
    bot_id             TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    bot_name           TEXT NOT NULL,
    thread_id          TEXT REFERENCES threads(id) ON DELETE SET NULL,
    run_id             TEXT,
    reply_message_id   TEXT REFERENCES bot_channel_messages(id) ON DELETE SET NULL,
    status             TEXT NOT NULL CHECK (status IN ('queued', 'running', 'completed', 'failed', 'skipped', 'interrupted')),
    reason             TEXT,
    initiator_kind     TEXT,
    root_run_id        TEXT,
    permission_cap     TEXT,
    policy_cap_json    TEXT,
    attempt            INTEGER NOT NULL DEFAULT 1,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    UNIQUE (source_message_id, bot_id)
);
CREATE INDEX IF NOT EXISTS idx_bot_channel_dispatches_channel_msg
    ON bot_channel_dispatches(channel_id, source_message_id, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_bot_channel_dispatches_run
    ON bot_channel_dispatches(run_id);
CREATE INDEX IF NOT EXISTS idx_bot_channel_dispatches_status
    ON bot_channel_dispatches(status);
"#;

/// Additive columns ensured on pre-existing `bot_channel_dispatches` tables without bumping
/// `PRAGMA user_version`.
pub const BOT_CHANNEL_DISPATCHES_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("initiator_kind", "TEXT"),
    ("root_run_id", "TEXT"),
    ("permission_cap", "TEXT"),
    ("policy_cap_json", "TEXT"),
    ("attempt", "INTEGER NOT NULL DEFAULT 1"),
];

/// Additive columns ensured on pre-existing `bot_channel_members` tables without bumping
/// `PRAGMA user_version`.
pub const BOT_CHANNEL_MEMBERS_EXTRA_COLUMNS: &[(&str, &str)] = &[(
    "thread_id",
    "TEXT REFERENCES threads(id) ON DELETE SET NULL",
)];

/// Input payload for creating a multi-Bot channel.
#[derive(Debug, Clone)]
pub struct NewBotChannel {
    pub id: BotChannelId,
    pub name: String,
    pub topic: String,
    pub member_bot_ids: Vec<BotId>,
    pub default_bot_id: Option<BotId>,
}

/// Input payload for updating a multi-Bot channel.
#[derive(Debug, Clone)]
pub struct PatchBotChannel {
    pub channel_id: BotChannelId,
    pub name: Option<String>,
    pub topic: Option<String>,
    pub member_bot_ids: Option<Vec<BotId>>,
    pub default_bot_id: Option<Option<BotId>>,
}

/// Input payload for appending a channel message.
#[derive(Debug, Clone)]
pub struct NewBotChannelMessage {
    pub id: BotChannelMessageId,
    pub channel_id: BotChannelId,
    pub author_kind: BotChannelAuthorKind,
    pub author_bot_id: Option<BotId>,
    pub author_name: String,
    pub text: String,
    pub mentioned_bot_ids: Vec<BotId>,
    pub handoff_depth: u8,
    pub run_id: Option<RunId>,
}

/// Persisted provenance and effective permission/policy ceilings captured on a channel dispatch
/// row so retries and downstream handoffs can never drop origin traceability or escalate privilege.
#[derive(Debug, Clone, Default)]
pub struct BotChannelDispatchProvenance {
    pub initiator_kind: Option<InitiatorKind>,
    pub root_run_id: Option<RunId>,
    pub permission_cap: Option<PermissionMode>,
    pub policy_cap_json: Option<String>,
}

/// Internal storage view of a channel dispatch row paired with its persisted provenance ceilings.
#[derive(Debug, Clone)]
pub struct BotChannelDispatchRecord {
    pub dispatch: BotChannelDispatch,
    pub provenance: BotChannelDispatchProvenance,
}

/// Compare-and-swap version predicate verifying that a retry request targets the exact failure
/// generation observed by the caller rather than a newer fast-failing attempt.
#[derive(Debug, Clone, Default)]
pub struct RetryDispatchExpectation {
    pub expected_attempt: Option<u64>,
    pub expected_run_id: Option<Option<RunId>>,
    pub expected_updated_at: Option<String>,
}

/// Input payload for atomically claiming a brand-new `(source_message_id, bot_id)` dispatch row.
#[derive(Debug, Clone)]
pub struct ClaimNewBotChannelDispatch {
    pub id: String,
    pub channel_id: BotChannelId,
    pub source_message_id: BotChannelMessageId,
    pub bot_id: BotId,
    pub bot_name: String,
    pub thread_id: Option<ThreadId>,
    pub run_id: Option<RunId>,
    pub status: BotChannelDispatchStatus,
    pub reason: Option<String>,
    pub provenance: BotChannelDispatchProvenance,
}

/// Input payload for upserting a durable channel dispatch status row.
#[derive(Debug, Clone)]
pub struct UpsertBotChannelDispatch {
    pub id: String,
    pub channel_id: BotChannelId,
    pub source_message_id: BotChannelMessageId,
    pub bot_id: BotId,
    pub bot_name: String,
    pub thread_id: Option<ThreadId>,
    pub run_id: Option<RunId>,
    pub reply_message_id: Option<BotChannelMessageId>,
    pub status: BotChannelDispatchStatus,
    pub reason: Option<String>,
}

/// Paginated backward-scrollable channel message page returned by [`StorageHandle::list_bot_channel_messages_page`].
#[derive(Debug, Clone)]
pub struct BotChannelMessagesPage {
    pub messages: Vec<BotChannelMessage>,
    pub has_more: bool,
    pub next_before_message_id: Option<BotChannelMessageId>,
}

fn dispatch_status_to_db(status: BotChannelDispatchStatus) -> &'static str {
    match status {
        BotChannelDispatchStatus::Queued => "queued",
        BotChannelDispatchStatus::Running => "running",
        BotChannelDispatchStatus::Completed => "completed",
        BotChannelDispatchStatus::Failed => "failed",
        BotChannelDispatchStatus::Skipped => "skipped",
        BotChannelDispatchStatus::Interrupted => "interrupted",
    }
}

fn dispatch_status_from_db(raw: &str) -> Result<BotChannelDispatchStatus, StorageError> {
    match raw {
        "queued" => Ok(BotChannelDispatchStatus::Queued),
        "running" => Ok(BotChannelDispatchStatus::Running),
        "completed" => Ok(BotChannelDispatchStatus::Completed),
        "failed" => Ok(BotChannelDispatchStatus::Failed),
        "skipped" => Ok(BotChannelDispatchStatus::Skipped),
        "interrupted" => Ok(BotChannelDispatchStatus::Interrupted),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_channel_dispatches.status: {other}"
        ))),
    }
}

fn row_to_channel_dispatch(
    row: &rusqlite::Row<'_>,
    host_id: &HostId,
) -> Result<BotChannelDispatch, StorageError> {
    let status_raw: String = row.get(8)?;
    let attempt_raw: i64 = row.get(12)?;
    let attempt = u64::try_from(attempt_raw.max(1)).unwrap_or(1);
    Ok(BotChannelDispatch {
        id: row.get(0)?,
        channel_id: BotChannelId(row.get(1)?),
        host_id: host_id.clone(),
        source_message_id: BotChannelMessageId(row.get(2)?),
        bot_id: BotId(row.get(3)?),
        bot_name: row.get(4)?,
        thread_id: row.get::<_, Option<String>>(5)?.map(ThreadId),
        run_id: row.get::<_, Option<String>>(6)?.map(RunId),
        reply_message_id: row.get::<_, Option<String>>(7)?.map(BotChannelMessageId),
        status: dispatch_status_from_db(&status_raw)?,
        reason: row.get(9)?,
        attempt: Some(attempt),
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

fn row_to_channel_dispatch_record(
    row: &rusqlite::Row<'_>,
    host_id: &HostId,
) -> Result<BotChannelDispatchRecord, StorageError> {
    let dispatch = row_to_channel_dispatch(row, host_id)?;
    let initiator_kind = row
        .get::<_, Option<String>>(13)?
        .map(|raw| initiator_kind_from_str(&raw))
        .transpose()?;
    let root_run_id = row.get::<_, Option<String>>(14)?.map(RunId);
    let permission_cap = row
        .get::<_, Option<String>>(15)?
        .map(|raw| permission_mode_from_str(&raw))
        .transpose()?;
    let policy_cap_json: Option<String> = row.get(16)?;
    Ok(BotChannelDispatchRecord {
        dispatch,
        provenance: BotChannelDispatchProvenance {
            initiator_kind,
            root_run_id,
            permission_cap,
            policy_cap_json,
        },
    })
}

fn load_dispatches_for_message_sync(
    conn: &rusqlite::Connection,
    host_id: &HostId,
    source_message_id: &str,
) -> Result<Vec<BotChannelDispatch>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
         FROM bot_channel_dispatches
         WHERE source_message_id = ?1
         ORDER BY rowid ASC",
    )?;
    let mut rows = stmt.query(params![source_message_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_channel_dispatch(row, host_id)?);
    }
    Ok(out)
}

fn author_to_db(kind: BotChannelAuthorKind) -> &'static str {
    match kind {
        BotChannelAuthorKind::User => "user",
        BotChannelAuthorKind::Bot => "bot",
        BotChannelAuthorKind::System => "system",
    }
}

fn author_from_db(raw: &str) -> Result<BotChannelAuthorKind, StorageError> {
    match raw {
        "user" => Ok(BotChannelAuthorKind::User),
        "bot" => Ok(BotChannelAuthorKind::Bot),
        "system" => Ok(BotChannelAuthorKind::System),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_channel_messages.author_kind: {other}"
        ))),
    }
}

fn load_channel_members(
    conn: &rusqlite::Connection,
    channel_id: &str,
) -> Result<Vec<BotId>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT bot_id FROM bot_channel_members WHERE channel_id = ?1 ORDER BY position ASC, added_at ASC",
    )?;
    let mut rows = stmt.query(params![channel_id])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(BotId(row.get(0)?));
    }
    Ok(out)
}

fn count_channel_messages(
    conn: &rusqlite::Connection,
    channel_id: &str,
) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM bot_channel_messages WHERE channel_id = ?1",
        params![channel_id],
        |row| row.get(0),
    )?;
    Ok(u32::try_from(count).unwrap_or(u32::MAX))
}

fn load_channel_summary_sync(
    conn: &rusqlite::Connection,
    host_id: &HostId,
    channel_id: &str,
) -> Result<Option<BotChannelSummary>, StorageError> {
    let raw = conn
        .query_row(
            "SELECT id, name, topic, default_bot_id, last_message_preview, last_message_at,
                    created_at, updated_at,
                    EXISTS (
                        SELECT 1 FROM bot_channel_dispatches d WHERE d.channel_id = ?1 AND (
                            d.status IN ('failed', 'skipped', 'interrupted') OR
                            (d.status IN ('queued', 'running') AND EXISTS (
                                SELECT 1 FROM pending_requests r WHERE r.thread_id = d.thread_id
                                AND r.status = 'pending' AND (d.run_id IS NULL OR r.run_id = d.run_id)
                            ))
                        )
                    )
             FROM bot_channels
             WHERE id = ?1",
            params![channel_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        name,
        topic,
        default_bot_id,
        last_preview,
        last_at,
        created_at,
        updated_at,
        needs_attention,
    )) = raw
    else {
        return Ok(None);
    };
    let member_bot_ids = load_channel_members(conn, &id)?;
    let message_count = count_channel_messages(conn, &id)?;
    Ok(Some(BotChannelSummary {
        id: BotChannelId(id),
        host_id: host_id.clone(),
        name,
        topic,
        member_bot_ids,
        default_bot_id: default_bot_id.map(BotId),
        last_message_preview: last_preview,
        last_message_at: last_at,
        needs_attention: Some(needs_attention),
        message_count,
        created_at,
        updated_at,
    }))
}

fn row_to_channel_message(
    row: &rusqlite::Row<'_>,
    host_id: &HostId,
) -> Result<BotChannelMessage, StorageError> {
    let author_raw: String = row.get(2)?;
    let author_bot: Option<String> = row.get(3)?;
    let mentions_json: String = row.get(6)?;
    let depth: i64 = row.get(7)?;
    let run_id: Option<String> = row.get(8)?;
    let rowid: i64 = row.get(10)?;
    let mentioned_bot_ids: Vec<BotId> = serde_json::from_str(&mentions_json).unwrap_or_default();
    Ok(BotChannelMessage {
        id: BotChannelMessageId(row.get(0)?),
        channel_id: BotChannelId(row.get(1)?),
        host_id: host_id.clone(),
        author_kind: author_from_db(&author_raw)?,
        author_bot_id: author_bot.map(BotId),
        author_name: row.get(4)?,
        text: row.get(5)?,
        mentioned_bot_ids,
        handoff_depth: u8::try_from(depth.max(0)).unwrap_or(u8::MAX),
        run_id: run_id.map(RunId),
        dispatches: Vec::new(),
        seq: u64::try_from(rowid).ok(),
        created_at: row.get(9)?,
    })
}

fn truncate_preview(raw: &str, max_chars: usize) -> String {
    let single = raw.lines().next().unwrap_or("").trim();
    let mut out = String::new();
    for (idx, ch) in single.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

impl StorageHandle {
    /// Lists all multi-Bot group channels ordered by most recent activity.
    pub async fn list_bot_channels(
        &self,
        host_id: &HostId,
    ) -> Result<Vec<BotChannelSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM bot_channels
                 ORDER BY COALESCE(last_message_at, updated_at) DESC, name ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                ids.push(row.get::<_, String>(0)?);
            }
            drop(rows);
            drop(stmt);
            let mut out = Vec::with_capacity(ids.len());
            for cid in ids {
                if let Some(summary) = load_channel_summary_sync(conn, &host_id, &cid)? {
                    out.push(summary);
                }
            }
            Ok(out)
        })
        .await
    }

    /// Loads a single multi-Bot channel summary by ID.
    pub async fn get_bot_channel(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
    ) -> Result<Option<BotChannelSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| load_channel_summary_sync(conn, &host_id, &channel_id.0))
            .await
    }

    /// Creates a new multi-Bot channel and its initial member list atomically.
    pub async fn create_bot_channel(
        &self,
        host_id: &HostId,
        input: NewBotChannel,
    ) -> Result<BotChannelSummary, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.unchecked_transaction()?;
            let now = now_utc_iso8601();
            tx.execute(
                "INSERT INTO bot_channels (
                    id, name, topic, default_bot_id, last_message_preview, last_message_at,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, ?5)",
                params![
                    input.id.0,
                    input.name,
                    input.topic,
                    input.default_bot_id.as_ref().map(|b| b.0.as_str()),
                    now,
                ],
            )?;
            for (pos, bid) in input.member_bot_ids.iter().enumerate() {
                tx.execute(
                    "INSERT OR IGNORE INTO bot_channel_members (channel_id, bot_id, position, added_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![input.id.0, bid.0, i64::try_from(pos).unwrap_or(0), now],
                )?;
            }
            tx.commit()?;
            load_channel_summary_sync(conn, &host_id, &input.id.0)?.ok_or_else(|| {
                StorageError::NotFound {
                    entity: "bot_channel",
                    id: input.id.0,
                }
            })
        })
        .await
    }

    /// Updates a channel's name, topic, member roster, or default coordinator Bot atomically.
    /// Updates channel metadata/members/default bot inside an `IMMEDIATE` transaction,
    /// returning both the updated summary and the authoritative list of `(BotId, ThreadId)` pairs
    /// whose isolated `bot-channel` threads were purged by this commit.
    pub async fn update_bot_channel(
        &self,
        host_id: &HostId,
        patch: PatchBotChannel,
    ) -> Result<Option<(BotChannelSummary, Vec<(BotId, ThreadId)>)>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let Some(existing) = load_channel_summary_sync(conn, &host_id, &patch.channel_id.0)?
            else {
                return Ok(None);
            };
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let next_name = patch.name.unwrap_or(existing.name);
            let next_topic = patch.topic.unwrap_or(existing.topic);
            let mut next_default = match patch.default_bot_id {
                Some(explicit) => explicit,
                None => existing.default_bot_id,
            };
            let mut purged_member_threads: Vec<(BotId, ThreadId)> = Vec::new();
            let active_members: Vec<BotId> = if let Some(ref members) = patch.member_bot_ids {
                // Preserve dedicated channel thread bindings for retained members.
                let mut existing_threads: std::collections::HashMap<String, Option<String>> =
                    std::collections::HashMap::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT bot_id, thread_id FROM bot_channel_members WHERE channel_id = ?1",
                    )?;
                    let mut rows = stmt.query(params![patch.channel_id.0])?;
                    while let Some(row) = rows.next()? {
                        existing_threads.insert(row.get(0)?, row.get(1)?);
                    }
                }
                tx.execute(
                    "DELETE FROM bot_channel_members WHERE channel_id = ?1",
                    params![patch.channel_id.0],
                )?;
                for (pos, bid) in members.iter().enumerate() {
                    let prior_tid = existing_threads.get(&bid.0).and_then(|v| v.as_deref());
                    tx.execute(
                        "INSERT OR IGNORE INTO bot_channel_members (channel_id, bot_id, position, thread_id, added_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            patch.channel_id.0,
                            bid.0,
                            i64::try_from(pos).unwrap_or(0),
                            prior_tid,
                            now
                        ],
                    )?;
                }
                // Delete isolated `bot-channel` threads for members removed from the channel.
                for (old_bid, old_tid_opt) in existing_threads {
                    if !members.iter().any(|m| m.0 == old_bid)
                        && let Some(old_tid) = old_tid_opt
                    {
                        let _ = super::bots::purge_bot_channel_thread_in_tx(&tx, &old_tid)?;
                        purged_member_threads.push((BotId(old_bid), ThreadId(old_tid)));
                    }
                }
                members.clone()
            } else {
                existing.member_bot_ids.clone()
            };
            if let Some(ref def_id) = next_default
                && !active_members.contains(def_id)
            {
                next_default = None;
            }
            tx.execute(
                "UPDATE bot_channels
                 SET name = ?1, topic = ?2, default_bot_id = ?3, updated_at = ?4
                 WHERE id = ?5",
                params![
                    next_name,
                    next_topic,
                    next_default.as_ref().map(|b| b.0.as_str()),
                    now,
                    patch.channel_id.0,
                ],
            )?;
            let summary = load_channel_summary_sync(&tx, &host_id, &patch.channel_id.0)?;
            tx.commit()?;
            Ok(summary.map(|ch| (ch, purged_member_threads)))
        })
        .await
    }

    /// Lists all isolated `bot-channel` threads currently bound to members of `channel_id`.
    pub async fn list_bot_channel_member_threads(
        &self,
        channel_id: BotChannelId,
    ) -> Result<Vec<(BotId, ThreadId)>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT bot_id, thread_id FROM bot_channel_members
                 WHERE channel_id = ?1 AND thread_id IS NOT NULL",
            )?;
            let mut rows = stmt.query(params![channel_id.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push((BotId(row.get(0)?), ThreadId(row.get(1)?)));
            }
            Ok(out)
        })
        .await
    }

    /// Deletes a multi-Bot channel, cascades its members & messages, AND deletes all isolated
    /// `bot-channel` Agent threads bound to its members inside the same `IMMEDIATE` transaction,
    /// returning the authoritative purged `(BotId, ThreadId)` pairs for post-commit run/lease cleanup.
    pub async fn delete_bot_channel(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
    ) -> Result<Option<(BotChannelSummary, Vec<(BotId, ThreadId)>)>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let existing = load_channel_summary_sync(&tx, &host_id, &channel_id.0)?;
            let mut purged_member_threads: Vec<(BotId, ThreadId)> = Vec::new();
            if existing.is_some() {
                {
                    let mut stmt = tx.prepare(
                        "SELECT bot_id, thread_id FROM bot_channel_members
                         WHERE channel_id = ?1 AND thread_id IS NOT NULL",
                    )?;
                    let mut rows = stmt.query(params![channel_id.0])?;
                    while let Some(row) = rows.next()? {
                        purged_member_threads.push((BotId(row.get(0)?), ThreadId(row.get(1)?)));
                    }
                }
                tx.execute(
                    "DELETE FROM bot_channels WHERE id = ?1",
                    params![channel_id.0],
                )?;
                for (_, tid) in &purged_member_threads {
                    let _ = super::bots::purge_bot_channel_thread_in_tx(&tx, &tid.0)?;
                }
            }
            tx.commit()?;
            Ok(existing.map(|ch| (ch, purged_member_threads)))
        })
        .await
    }

    /// Appends a message to a channel and updates its `last_message_preview` / `last_message_at`
    /// atomically inside an `IMMEDIATE` transaction.
    ///
    /// For Bot replies carrying a `run_id`, this is strictly idempotent on `(channel_id, run_id)`
    /// so duplicate events, watcher lag replays, or crash recovery never insert duplicate replies.
    pub async fn append_bot_channel_message(
        &self,
        host_id: &HostId,
        input: NewBotChannelMessage,
    ) -> Result<(BotChannelMessage, Option<BotChannelSummary>), StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if input.author_kind == BotChannelAuthorKind::Bot
                && let Some(ref rid) = input.run_id
            {
                let mut stmt = tx.prepare(
                    "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                            mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                     FROM bot_channel_messages
                     WHERE channel_id = ?1 AND author_kind = 'bot' AND run_id = ?2
                     LIMIT 1",
                )?;
                let mut rows = stmt.query(params![input.channel_id.0, rid.0])?;
                let existing = match rows.next()? {
                    Some(row) => Some(row_to_channel_message(row, &host_id)?),
                    None => None,
                };
                drop(rows);
                drop(stmt);
                if let Some(mut msg) = existing {
                    msg.dispatches = load_dispatches_for_message_sync(&tx, &host_id, &msg.id.0)?;
                    let summary = load_channel_summary_sync(&tx, &host_id, &input.channel_id.0)?;
                    tx.commit()?;
                    return Ok((msg, summary));
                }
            }

            let now = now_utc_iso8601();
            let mentions_json =
                serde_json::to_string(&input.mentioned_bot_ids).unwrap_or_else(|_| "[]".into());
            let preview = format!(
                "{}: {}",
                input.author_name,
                truncate_preview(&input.text, 96)
            );
            tx.execute(
                "INSERT INTO bot_channel_messages (
                    id, channel_id, author_kind, author_bot_id, author_name, text,
                    mentioned_bot_ids_json, handoff_depth, run_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    input.id.0,
                    input.channel_id.0,
                    author_to_db(input.author_kind),
                    input.author_bot_id.as_ref().map(|b| b.0.as_str()),
                    input.author_name,
                    input.text,
                    mentions_json,
                    i64::from(input.handoff_depth),
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    now,
                ],
            )?;
            let inserted_rowid = tx.last_insert_rowid();
            tx.execute(
                "UPDATE bot_channels
                 SET last_message_preview = ?1, last_message_at = ?2, updated_at = ?2
                 WHERE id = ?3",
                params![preview, now, input.channel_id.0],
            )?;
            let summary = load_channel_summary_sync(&tx, &host_id, &input.channel_id.0)?;
            tx.commit()?;
            let msg = BotChannelMessage {
                id: input.id,
                channel_id: input.channel_id,
                host_id,
                author_kind: input.author_kind,
                author_bot_id: input.author_bot_id,
                author_name: input.author_name,
                text: input.text,
                mentioned_bot_ids: input.mentioned_bot_ids,
                handoff_depth: input.handoff_depth,
                run_id: input.run_id,
                dispatches: Vec::new(),
                seq: u64::try_from(inserted_rowid).ok(),
                created_at: now,
            };
            Ok((msg, summary))
        })
        .await
    }

    /// Fetches a single channel message by `(channel_id, message_id)` hydrated with its dispatches.
    pub async fn get_bot_channel_message(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
        message_id: BotChannelMessageId,
    ) -> Result<Option<BotChannelMessage>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                        mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                 FROM bot_channel_messages
                 WHERE channel_id = ?1 AND id = ?2",
            )?;
            let mut rows = stmt.query(params![channel_id.0, message_id.0])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let mut msg = row_to_channel_message(row, &host_id)?;
            msg.dispatches = load_dispatches_for_message_sync(conn, &host_id, &msg.id.0)?;
            Ok(Some(msg))
        })
        .await
    }

    /// Finds an existing Bot reply message recorded for `(channel_id, run_id)`, if any.
    pub async fn find_bot_channel_reply_for_run(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
        run_id: RunId,
    ) -> Result<Option<BotChannelMessage>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                        mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                 FROM bot_channel_messages
                 WHERE channel_id = ?1 AND author_kind = 'bot' AND run_id = ?2
                 LIMIT 1",
            )?;
            let mut rows = stmt.query(params![channel_id.0, run_id.0])?;
            let Some(row) = rows.next()? else {
                return Ok(None);
            };
            let mut msg = row_to_channel_message(row, &host_id)?;
            msg.dispatches = load_dispatches_for_message_sync(conn, &host_id, &msg.id.0)?;
            Ok(Some(msg))
        })
        .await
    }

    /// Inserts or updates a durable `(source_message_id, bot_id)` dispatch record atomically.
    pub async fn upsert_bot_channel_dispatch(
        &self,
        host_id: &HostId,
        input: UpsertBotChannelDispatch,
    ) -> Result<BotChannelDispatch, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            tx.execute(
                "INSERT INTO bot_channel_dispatches (
                    id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                    reply_message_id, status, reason, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
                 ON CONFLICT(source_message_id, bot_id) DO UPDATE SET
                    bot_name = excluded.bot_name,
                    thread_id = COALESCE(excluded.thread_id, bot_channel_dispatches.thread_id),
                    run_id = excluded.run_id,
                    reply_message_id = COALESCE(excluded.reply_message_id, bot_channel_dispatches.reply_message_id),
                    status = excluded.status,
                    reason = excluded.reason,
                    updated_at = excluded.updated_at",
                params![
                    input.id,
                    input.channel_id.0,
                    input.source_message_id.0,
                    input.bot_id.0,
                    input.bot_name,
                    input.thread_id.as_ref().map(|t| t.0.as_str()),
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    input.reply_message_id.as_ref().map(|m| m.0.as_str()),
                    dispatch_status_to_db(input.status),
                    input.reason,
                    now,
                ],
            )?;
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![input.source_message_id.0, input.bot_id.0])?;
            let row = rows.next()?.ok_or_else(|| StorageError::NotFound {
                entity: "bot_channel_dispatch",
                id: format!("{}:{}", input.source_message_id.0, input.bot_id.0),
            })?;
            let record = row_to_channel_dispatch(row, &host_id)?;
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Atomically claims a brand-new `(source_message_id, bot_id)` dispatch row with optional
    /// pre-allocated `run_id` and persisted provenance ceilings. Returns `Ok(None)` if a dispatch
    /// row for `(source_message_id, bot_id)` already exists (preventing duplicate concurrent starts).
    pub async fn claim_new_bot_channel_dispatch(
        &self,
        host_id: &HostId,
        input: ClaimNewBotChannelDispatch,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO bot_channel_dispatches (
                    id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                    reply_message_id, status, reason, initiator_kind, root_run_id,
                    permission_cap, policy_cap_json, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    input.id,
                    input.channel_id.0,
                    input.source_message_id.0,
                    input.bot_id.0,
                    input.bot_name,
                    input.thread_id.as_ref().map(|t| t.0.as_str()),
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    dispatch_status_to_db(input.status),
                    input.reason,
                    input.provenance.initiator_kind.map(initiator_kind_to_str),
                    input.provenance.root_run_id.as_ref().map(|r| r.0.as_str()),
                    input.provenance.permission_cap.map(permission_mode_to_str),
                    input.provenance.policy_cap_json,
                    now,
                ],
            )?;
            if inserted == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![input.source_message_id.0, input.bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Atomically claims a retryable (`failed` / `skipped` / `interrupted`) dispatch row for a new
    /// pre-allocated `planned_run_id`, verifying the caller's expected failure version
    /// (`attempt`, `run_id`, `updated_at`) and incrementing `attempt` inside an `IMMEDIATE`
    /// transaction. Returns `Ok(None)` if another concurrent caller already claimed or superseded
    /// that failure generation (even if the newer attempt has already fast-failed!).
    #[allow(clippy::too_many_arguments)]
    pub async fn claim_bot_channel_dispatch_for_retry(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        bot_name: Option<String>,
        planned_run_id: RunId,
        expected: RetryDispatchExpectation,
    ) -> Result<Option<BotChannelDispatchRecord>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let current: Option<(String, i64, Option<String>, String)> = tx
                .query_row(
                    "SELECT status, COALESCE(attempt, 1), run_id, updated_at
                     FROM bot_channel_dispatches
                     WHERE source_message_id = ?1 AND bot_id = ?2",
                    params![source_message_id.0, bot_id.0],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            let Some((cur_status, cur_attempt_raw, cur_run_id, cur_updated_at)) = current else {
                tx.commit()?;
                return Ok(None);
            };
            if !matches!(cur_status.as_str(), "failed" | "skipped" | "interrupted") {
                tx.commit()?;
                return Ok(None);
            }
            let cur_attempt = u64::try_from(cur_attempt_raw.max(1)).unwrap_or(1);
            if let Some(exp_attempt) = expected.expected_attempt
                && cur_attempt != exp_attempt
            {
                tx.commit()?;
                return Ok(None);
            }
            if let Some(ref exp_run_id) = expected.expected_run_id
                && cur_run_id.as_deref() != exp_run_id.as_ref().map(|r| r.0.as_str())
            {
                tx.commit()?;
                return Ok(None);
            }
            if let Some(ref exp_updated_at) = expected.expected_updated_at
                && cur_updated_at != *exp_updated_at
            {
                tx.commit()?;
                return Ok(None);
            }

            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET status = 'queued',
                     run_id = ?1,
                     attempt = COALESCE(attempt, 1) + 1,
                     reply_message_id = NULL,
                     reason = NULL,
                     bot_name = COALESCE(?2, bot_name),
                     updated_at = ?3
                 WHERE source_message_id = ?4
                   AND bot_id = ?5
                   AND COALESCE(attempt, 1) = ?6
                   AND status IN ('failed', 'skipped', 'interrupted')",
                params![
                    planned_run_id.0,
                    bot_name,
                    now,
                    source_message_id.0,
                    bot_id.0,
                    cur_attempt_raw,
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1),
                        initiator_kind, root_run_id, permission_cap, policy_cap_json
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch_record(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Updates `thread_id` and effective permission/policy ceilings on an actively claimed dispatch
    /// row only when its `run_id` still matches `expected_run_id`.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_bot_channel_dispatch_context_for_run(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        expected_run_id: RunId,
        thread_id: Option<ThreadId>,
        permission_cap: Option<PermissionMode>,
        policy_cap_json: Option<String>,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET thread_id = COALESCE(?1, thread_id),
                     permission_cap = COALESCE(?2, permission_cap),
                     policy_cap_json = COALESCE(?3, policy_cap_json),
                     updated_at = ?4
                 WHERE source_message_id = ?5 AND bot_id = ?6 AND run_id = ?7",
                params![
                    thread_id.as_ref().map(|t| t.0.as_str()),
                    permission_cap.map(permission_mode_to_str),
                    policy_cap_json,
                    now,
                    source_message_id.0,
                    bot_id.0,
                    expected_run_id.0,
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Transitions a dispatch row only if both `run_id == expected_run_id` and
    /// `status == expected_status` (e.g. `Queued -> Running`), preventing post-admission updates
    /// from ever reverting a fast-completing run out of a terminal status.
    #[allow(clippy::too_many_arguments)]
    pub async fn transition_bot_channel_dispatch_if_status_matches(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        expected_run_id: RunId,
        expected_status: BotChannelDispatchStatus,
        next_status: BotChannelDispatchStatus,
        reason: Option<String>,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET status = ?1,
                     reason = ?2,
                     updated_at = ?3
                 WHERE source_message_id = ?4
                   AND bot_id = ?5
                   AND run_id = ?6
                   AND status = ?7",
                params![
                    dispatch_status_to_db(next_status),
                    reason,
                    now,
                    source_message_id.0,
                    bot_id.0,
                    expected_run_id.0,
                    dispatch_status_to_db(expected_status),
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Atomically updates a retryable (`failed` / `skipped` / `interrupted`) dispatch row with an
    /// auditable status/reason (for example when refusing a legacy handoff retry missing provenance)
    /// without ever clobbering a concurrently claimed active run.
    pub async fn transition_retryable_bot_channel_dispatch(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        next_status: BotChannelDispatchStatus,
        reason: Option<String>,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET status = ?1,
                     reason = ?2,
                     updated_at = ?3
                 WHERE source_message_id = ?4
                   AND bot_id = ?5
                   AND status IN ('failed', 'skipped', 'interrupted')",
                params![
                    dispatch_status_to_db(next_status),
                    reason,
                    now,
                    source_message_id.0,
                    bot_id.0,
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Transitions a legacy active dispatch row that has `run_id IS NULL` without clobbering any
    /// row that has since been claimed with a real `run_id`.
    pub async fn transition_null_run_bot_channel_dispatch(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        next_status: BotChannelDispatchStatus,
        reason: Option<String>,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET status = ?1,
                     reason = ?2,
                     updated_at = ?3
                 WHERE source_message_id = ?4
                   AND bot_id = ?5
                   AND status IN ('queued', 'running')
                   AND run_id IS NULL",
                params![
                    dispatch_status_to_db(next_status),
                    reason,
                    now,
                    source_message_id.0,
                    bot_id.0,
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Transitions a dispatch row only if its active `run_id` still matches `expected_run_id`,
    /// preventing stale watchers from clobbering a newer retry dispatch.
    #[allow(clippy::too_many_arguments)]
    pub async fn transition_bot_channel_dispatch_for_run(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
        bot_id: BotId,
        expected_run_id: RunId,
        status: BotChannelDispatchStatus,
        reply_message_id: Option<BotChannelMessageId>,
        reason: Option<String>,
    ) -> Result<Option<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let updated = tx.execute(
                "UPDATE bot_channel_dispatches
                 SET status = ?1,
                     reply_message_id = COALESCE(?2, reply_message_id),
                     reason = ?3,
                     updated_at = ?4
                 WHERE source_message_id = ?5 AND bot_id = ?6 AND run_id = ?7",
                params![
                    dispatch_status_to_db(status),
                    reply_message_id.as_ref().map(|m| m.0.as_str()),
                    reason,
                    now,
                    source_message_id.0,
                    bot_id.0,
                    expected_run_id.0,
                ],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(None);
            }
            let mut stmt = tx.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1 AND bot_id = ?2",
            )?;
            let mut rows = stmt.query(params![source_message_id.0, bot_id.0])?;
            let record = match rows.next()? {
                Some(row) => Some(row_to_channel_dispatch(row, &host_id)?),
                None => None,
            };
            drop(rows);
            drop(stmt);
            tx.commit()?;
            Ok(record)
        })
        .await
    }

    /// Lists all dispatch rows recorded for a single source channel message, including persisted
    /// provenance and permission/policy ceilings.
    pub async fn list_bot_channel_dispatch_records_for_message(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
    ) -> Result<Vec<BotChannelDispatchRecord>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                        reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1),
                        initiator_kind, root_run_id, permission_cap, policy_cap_json
                 FROM bot_channel_dispatches
                 WHERE source_message_id = ?1
                 ORDER BY rowid ASC",
            )?;
            let mut rows = stmt.query(params![source_message_id.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_channel_dispatch_record(row, &host_id)?);
            }
            Ok(out)
        })
        .await
    }

    /// Lists all dispatch rows recorded for a single source channel message.
    pub async fn list_bot_channel_dispatches_for_message(
        &self,
        host_id: &HostId,
        source_message_id: BotChannelMessageId,
    ) -> Result<Vec<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| load_dispatches_for_message_sync(conn, &host_id, &source_message_id.0))
            .await
    }

    /// Lists non-terminal (`queued` / `running`) channel dispatches, optionally scoped to one channel.
    pub async fn list_active_bot_channel_dispatches(
        &self,
        host_id: &HostId,
        channel_id: Option<BotChannelId>,
    ) -> Result<Vec<BotChannelDispatch>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let mut out = Vec::new();
            if let Some(cid) = channel_id {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                            reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                     FROM bot_channel_dispatches
                     WHERE channel_id = ?1 AND status IN ('queued', 'running')
                     ORDER BY rowid ASC",
                )?;
                let mut rows = stmt.query(params![cid.0])?;
                while let Some(row) = rows.next()? {
                    out.push(row_to_channel_dispatch(row, &host_id)?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, source_message_id, bot_id, bot_name, thread_id, run_id,
                            reply_message_id, status, reason, created_at, updated_at, COALESCE(attempt, 1)
                     FROM bot_channel_dispatches
                     WHERE status IN ('queued', 'running')
                     ORDER BY rowid ASC",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    out.push(row_to_channel_dispatch(row, &host_id)?);
                }
            }
            Ok(out)
        })
        .await
    }

    /// Fetches the dedicated isolated Agent thread bound to `(channel_id, bot_id)`, if any.
    pub async fn get_bot_channel_member_thread(
        &self,
        channel_id: BotChannelId,
        bot_id: BotId,
    ) -> Result<Option<ThreadId>, StorageError> {
        self.run(move |conn| {
            let tid: Option<Option<String>> = conn
                .query_row(
                    "SELECT thread_id FROM bot_channel_members
                     WHERE channel_id = ?1 AND bot_id = ?2",
                    params![channel_id.0, bot_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(tid.flatten().map(ThreadId))
        })
        .await
    }

    /// Atomically binds `candidate_thread_id` to `(channel_id, bot_id)` when no live binding
    /// exists (or when `replace_if_matches` matches a stale/archived thread ID), returning the
    /// persisted winning `ThreadId`.
    pub async fn bind_bot_channel_member_thread(
        &self,
        channel_id: BotChannelId,
        bot_id: BotId,
        candidate_thread_id: ThreadId,
        replace_if_matches: Option<ThreadId>,
    ) -> Result<Option<ThreadId>, StorageError> {
        self.run(move |conn| {
            if let Some(stale) = replace_if_matches {
                conn.execute(
                    "UPDATE bot_channel_members
                     SET thread_id = ?1
                     WHERE channel_id = ?2 AND bot_id = ?3
                       AND (thread_id IS NULL OR thread_id = ?4)",
                    params![candidate_thread_id.0, channel_id.0, bot_id.0, stale.0],
                )?;
            } else {
                conn.execute(
                    "UPDATE bot_channel_members
                     SET thread_id = ?1
                     WHERE channel_id = ?2 AND bot_id = ?3 AND thread_id IS NULL",
                    params![candidate_thread_id.0, channel_id.0, bot_id.0],
                )?;
            }
            let bound: Option<Option<String>> = conn
                .query_row(
                    "SELECT thread_id FROM bot_channel_members
                     WHERE channel_id = ?1 AND bot_id = ?2",
                    params![channel_id.0, bot_id.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(bound.flatten().map(ThreadId))
        })
        .await
    }

    /// Lists chronological messages in a channel with cursor-based backward pagination
    /// (`before_message_id`) and hydrated per-message dispatch status rows.
    pub async fn list_bot_channel_messages_page(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
        limit: u32,
        before_message_id: Option<BotChannelMessageId>,
    ) -> Result<BotChannelMessagesPage, StorageError> {
        let host_id = host_id.clone();
        let capped = usize::try_from(limit.clamp(1, 300)).unwrap_or(100);
        let fetch_limit = i64::try_from(capped.saturating_add(1)).unwrap_or(301);
        self.run(move |conn| {
            let mut desc_rows: Vec<BotChannelMessage> = Vec::new();
            if let Some(cursor_id) = before_message_id {
                let cursor_rowid: Option<i64> = conn
                    .query_row(
                        "SELECT rowid FROM bot_channel_messages
                         WHERE channel_id = ?1 AND id = ?2",
                        params![channel_id.0, cursor_id.0],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(before_rowid) = cursor_rowid else {
                    return Ok(BotChannelMessagesPage {
                        messages: Vec::new(),
                        has_more: false,
                        next_before_message_id: None,
                    });
                };
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                            mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                     FROM bot_channel_messages
                     WHERE channel_id = ?1 AND rowid < ?2
                     ORDER BY rowid DESC
                     LIMIT ?3",
                )?;
                let mut rows = stmt.query(params![channel_id.0, before_rowid, fetch_limit])?;
                while let Some(row) = rows.next()? {
                    desc_rows.push(row_to_channel_message(row, &host_id)?);
                }
            } else {
                let mut stmt = conn.prepare(
                    "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                            mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                     FROM bot_channel_messages
                     WHERE channel_id = ?1
                     ORDER BY rowid DESC
                     LIMIT ?2",
                )?;
                let mut rows = stmt.query(params![channel_id.0, fetch_limit])?;
                while let Some(row) = rows.next()? {
                    desc_rows.push(row_to_channel_message(row, &host_id)?);
                }
            }

            let has_more = desc_rows.len() > capped;
            if has_more {
                desc_rows.truncate(capped);
            }
            desc_rows.reverse();
            for msg in &mut desc_rows {
                msg.dispatches = load_dispatches_for_message_sync(conn, &host_id, &msg.id.0)?;
            }
            let next_before_message_id = has_more
                .then(|| desc_rows.first().map(|m| m.id.clone()))
                .flatten();
            Ok(BotChannelMessagesPage {
                messages: desc_rows,
                has_more,
                next_before_message_id,
            })
        })
        .await
    }

    /// Lists chronological messages in a channel (most recent `limit` messages returned in ascending
    /// order so the UI renders naturally top-to-bottom).
    pub async fn list_bot_channel_messages(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
        limit: u32,
    ) -> Result<Vec<BotChannelMessage>, StorageError> {
        Ok(self
            .list_bot_channel_messages_page(host_id, channel_id, limit, None)
            .await?
            .messages)
    }
}
