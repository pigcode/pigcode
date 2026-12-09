//! SQLite-backed Bot Needs You reminders. An item change and its reminder commit together.

use pigcode_protocol::DeviceId;
use pigcode_protocol::bots::{BotItemId, BotItemStatus};
use rusqlite::{OptionalExtension, Transaction, params};

use super::{BotItemRecord, StorageError, StorageHandle};

pub(super) const BOT_REMINDERS_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_reminders (
    item_id TEXT PRIMARY KEY REFERENCES bot_items(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    due_at TEXT NOT NULL,
    desktop_checked INTEGER NOT NULL DEFAULT 0,
    delivered_to_json TEXT NOT NULL DEFAULT '[]',
    done INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_bot_reminders_due ON bot_reminders(due_at) WHERE done = 0;
-- Old Profiles have no delivery receipts. Import known future snoozes without replaying
-- existing unattended items whose delivery cannot be inferred.
INSERT OR IGNORE INTO bot_reminders(item_id, generation, due_at)
SELECT id, version, strftime('%Y-%m-%dT%H:%M:%fZ', snoozed_until)
FROM bot_items WHERE status = 'needs-you' AND julianday(snoozed_until) > julianday('now');
";

pub(crate) struct DueBotReminder {
    pub item_id: BotItemId,
    pub generation: i64,
    pub desktop_checked: bool,
    pub delivered_to: Vec<DeviceId>,
}

pub(super) fn refresh_bot_reminder(
    tx: &Transaction<'_>,
    previous: Option<&BotItemRecord>,
    item: &BotItemRecord,
) -> Result<(), StorageError> {
    let is_desktop_only_channel = match item.thread_id.as_ref() {
        Some(tid) => tx
            .query_row(
                "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
                params![tid.0],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some(),
        None => false,
    };
    let is_desktop_only_precheck = tx
        .query_row(
            "SELECT 1 FROM bot_action_approvals WHERE item_id = ?1 AND kind = 'precheck'",
            params![item.id.0],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some();
    if item.status != BotItemStatus::NeedsYou || is_desktop_only_channel || is_desktop_only_precheck
    {
        tx.execute(
            "DELETE FROM bot_reminders WHERE item_id = ?1",
            params![item.id.0],
        )?;
    } else if previous.is_none_or(|before| {
        before.status != BotItemStatus::NeedsYou
            || before.question != item.question
            || before.snoozed_until != item.snoozed_until
    }) {
        tx.execute(
            "INSERT INTO bot_reminders (item_id, generation, due_at)
             SELECT id, version, COALESCE(snoozed_until, updated_at) FROM bot_items WHERE id = ?1
             ON CONFLICT(item_id) DO UPDATE SET generation = excluded.generation, due_at = excluded.due_at,
                 desktop_checked = 0, delivered_to_json = '[]', done = 0",
            params![item.id.0],
        )?;
    }
    Ok(())
}

impl StorageHandle {
    pub(crate) async fn list_due_bot_reminders(
        &self,
        now: String,
        limit: u32,
    ) -> Result<Vec<DueBotReminder>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT item_id, generation, desktop_checked, delivered_to_json
                 FROM bot_reminders WHERE done = 0 AND due_at <= ?1
                 ORDER BY due_at, item_id LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![now, limit])?;
            let mut reminders = Vec::new();
            while let Some(row) = rows.next()? {
                let delivered: String = row.get(3)?;
                reminders.push(DueBotReminder {
                    item_id: BotItemId(row.get(0)?),
                    generation: row.get(1)?,
                    desktop_checked: row.get(2)?,
                    delivered_to: serde_json::from_str(&delivered)?,
                });
            }
            Ok(reminders)
        })
        .await
    }

    pub(crate) async fn next_bot_reminder_deadline(&self) -> Result<Option<String>, StorageError> {
        self.run(|conn| {
            Ok(conn
                .query_row(
                    "SELECT due_at FROM bot_reminders WHERE done = 0 ORDER BY due_at LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn bot_reminder_is_current(
        &self,
        reminder: &DueBotReminder,
    ) -> Result<bool, StorageError> {
        let (item, generation) = (reminder.item_id.clone(), reminder.generation);
        self.run(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_reminders WHERE item_id = ?1 AND generation = ?2 AND done = 0)",
                params![item.0, generation], |row| row.get(0),
            )?)
        }).await
    }

    pub(crate) async fn defer_bot_reminder(
        &self,
        reminder: &DueBotReminder,
        due: String,
    ) -> Result<(), StorageError> {
        let (item, generation) = (reminder.item_id.clone(), reminder.generation);
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_reminders SET due_at = ?3, desktop_checked = 1
                 WHERE item_id = ?1 AND generation = ?2 AND done = 0",
                params![item.0, generation, due],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn record_bot_reminder_delivery(
        &self,
        reminder: &DueBotReminder,
        device: DeviceId,
    ) -> Result<(), StorageError> {
        let (item, generation) = (reminder.item_id.clone(), reminder.generation);
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_reminders SET delivered_to_json = json_insert(delivered_to_json, '$[#]', ?3)
                 WHERE item_id = ?1 AND generation = ?2 AND done = 0
                   AND NOT EXISTS (SELECT 1 FROM json_each(delivered_to_json) WHERE value = ?3)",
                params![item.0, generation, device.0],
            )?;
            Ok(())
        }).await
    }

    pub(crate) async fn finish_bot_reminder(
        &self,
        reminder: &DueBotReminder,
    ) -> Result<(), StorageError> {
        let (item, generation) = (reminder.item_id.clone(), reminder.generation);
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_reminders SET done = 1 WHERE item_id = ?1 AND generation = ?2",
                params![item.0, generation],
            )?;
            Ok(())
        })
        .await
    }
}
