//! Additive SQLite v1 persistence for Multi-Bot Group Channels (`bot_channels`,
//! `bot_channel_members`, `bot_channel_messages`).
//!
//! Keeps `PRAGMA user_version = 1` unchanged (registered via `ensure_bots_schema`).

use pigcode_protocol::{
    BotChannelAuthorKind, BotChannelId, BotChannelMessage, BotChannelMessageId, BotChannelSummary,
    BotId, HostId, RunId, ThreadId,
};
use rusqlite::{OptionalExtension, params};

use super::{StorageError, StorageHandle, now_utc_iso8601};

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
"#;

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
                    created_at, updated_at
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
                ))
            },
        )
        .optional()?;
    let Some((id, name, topic, default_bot_id, last_preview, last_at, created_at, updated_at)) =
        raw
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
    pub async fn append_bot_channel_message(
        &self,
        host_id: &HostId,
        input: NewBotChannelMessage,
    ) -> Result<(BotChannelMessage, Option<BotChannelSummary>), StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
                created_at: now,
            };
            Ok((msg, summary))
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

    /// Lists chronological messages in a channel (most recent `limit` messages returned in ascending
    /// order so the UI renders naturally top-to-bottom).
    pub async fn list_bot_channel_messages(
        &self,
        host_id: &HostId,
        channel_id: BotChannelId,
        limit: u32,
    ) -> Result<Vec<BotChannelMessage>, StorageError> {
        let host_id = host_id.clone();
        let capped = i64::from(limit.clamp(1, 300));
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                        mentioned_bot_ids_json, handoff_depth, run_id, created_at
                 FROM (
                     SELECT id, channel_id, author_kind, author_bot_id, author_name, text,
                            mentioned_bot_ids_json, handoff_depth, run_id, created_at, rowid
                     FROM bot_channel_messages
                     WHERE channel_id = ?1
                     ORDER BY rowid DESC
                     LIMIT ?2
                 )
                 ORDER BY rowid ASC",
            )?;
            let mut rows = stmt.query(params![channel_id.0, capped])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_channel_message(row, &host_id)?);
            }
            Ok(out)
        })
        .await
    }
}
