//! Durable Host-owned decisions for parked Bot actions.
use pigcode_protocol::{BotId, BotItemId, BotItemStatus, BotRoutineId, RunId, ThreadId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::bots::{
    create_bot_item_in_tx, get_bot_item_conn, get_bot_routine_conn, toggle_bot_routine_in_tx,
    try_claim_routine_slot_in_tx, update_bot_item_in_tx,
};
use super::{
    BotItemPatch, BotItemRecord, BotRoutineRecord, BotRoutineRunRecord, NewBotItem, StorageError,
    StorageHandle,
};

pub(super) const BOT_ACTION_APPROVALS_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_action_approvals (
    item_id TEXT PRIMARY KEY REFERENCES bot_items(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('precheck', 'tool')),
    subject_id TEXT NOT NULL,
    request_key TEXT NOT NULL UNIQUE,
    fingerprint TEXT NOT NULL,
    handoff_cap_json TEXT
);
CREATE INDEX IF NOT EXISTS idx_bot_action_approvals_subject
    ON bot_action_approvals(kind, subject_id);
";

pub(super) const BOT_ACTION_APPROVALS_EXTRA_COLUMNS: &[(&str, &str)] =
    &[("handoff_cap_json", "TEXT")];

pub(crate) const APPROVAL_ALLOWED_OPTION: u32 = 0;

#[derive(Debug, Clone)]
pub(crate) struct BotActionApproval {
    pub item_id: BotItemId,
    pub subject_id: String,
    pub fingerprint: String,
    pub handoff_cap_json: Option<String>,
}

pub(crate) enum ToolApprovalClaim {
    Granted(Box<BotItemRecord>),
    DifferentAction,
    Unavailable,
}

fn read_approval(row: &Row<'_>) -> rusqlite::Result<BotActionApproval> {
    Ok(BotActionApproval {
        item_id: BotItemId(row.get(0)?),
        subject_id: row.get(1)?,
        fingerprint: row.get(2)?,
        handoff_cap_json: row.get(3)?,
    })
}

pub(super) fn is_host_approval(
    conn: &Connection,
    item_id: &BotItemId,
) -> Result<bool, StorageError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_action_approvals WHERE item_id = ?1)",
        params![item_id.0],
        |row| row.get(0),
    )?)
}

/// Returns `true` when `item` is owned by Host safety/policy/connector subsystems and MUST NOT be
/// overwritten, renamed, or canceled by Bot-facing MCP tools (`bot_item_upsert` / `bot_item_ask`).
pub(super) fn is_host_owned_item_conn(
    conn: &Connection,
    item: &BotItemRecord,
) -> Result<bool, StorageError> {
    if matches!(
        item.source.as_str(),
        "host-policy" | "connector-outbound" | "connector-inbound-recovery" | "routine-fatigue"
    ) {
        return Ok(true);
    }
    if is_host_approval(conn, &item.id)? {
        return Ok(true);
    }
    let has_pending_delivery: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_connector_pending_deliveries WHERE item_id = ?1)",
        params![item.id.0],
        |row| row.get(0),
    )?;
    Ok(has_pending_delivery)
}

fn cancel_routine_approvals(
    tx: &Transaction<'_>,
    routine: &BotRoutineId,
) -> Result<Vec<BotItemRecord>, StorageError> {
    let mut stmt = tx.prepare(
        "SELECT p.item_id FROM bot_action_approvals p
         JOIN bot_items i ON i.id = p.item_id
         LEFT JOIN runs r ON p.kind = 'tool' AND r.id = p.subject_id
         LEFT JOIN runs root ON root.id = r.root_run_id
         WHERE i.status IN ('needs-you', 'working')
           AND ((p.kind = 'precheck' AND p.subject_id = ?1)
                OR r.initiator_ref = ?2 OR root.initiator_ref = ?2)",
    )?;
    let ids: Vec<BotItemId> = stmt
        .query_map(
            params![routine.0, format!("routine:{}", routine.0)],
            |row| row.get::<_, String>(0).map(BotItemId),
        )?
        .collect::<Result<_, _>>()?;
    let mut canceled = Vec::new();
    for id in ids {
        if let Some(item) = get_bot_item_conn(tx, &id)? {
            canceled.push(close_approval_in_tx(
                tx,
                &item,
                false,
                "例程已停用，原审批失效".to_owned(),
            )?);
        }
    }
    Ok(canceled)
}

fn close_approval_in_tx(
    tx: &Transaction<'_>,
    item: &BotItemRecord,
    accepted: bool,
    note: String,
) -> Result<BotItemRecord, StorageError> {
    let status = if accepted {
        BotItemStatus::Done
    } else {
        BotItemStatus::Canceled
    };
    let updated = update_bot_item_in_tx(
        tx,
        &item.id,
        BotItemPatch {
            expected_version: Some(item.version),
            status: Some(status),
            close_note: Some(Some(note)),
            actor: Some("host-policy".to_owned()),
            ..BotItemPatch::default()
        },
    )?;
    tx.execute(
        "UPDATE bot_item_events SET outbox_state = 'sent'
         WHERE item_id = ?1 AND kind = 'answered' AND outbox_state = 'owed'",
        params![item.id.0],
    )?;
    Ok(updated)
}

fn approved_in_tx(tx: &Transaction<'_>, item_id: &BotItemId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_item_events
           WHERE item_id = ?1 AND kind = 'answered'
             AND json_extract(payload_json, '$.selectedOptionIndex') = ?2)",
        params![item_id.0, APPROVAL_ALLOWED_OPTION],
        |row| row.get(0),
    )?)
}

impl StorageHandle {
    pub(crate) async fn pause_routine_and_cancel_approvals(
        &self,
        routine: &BotRoutineId,
    ) -> Result<Option<(BotRoutineRecord, Vec<BotItemRecord>)>, StorageError> {
        let id = routine.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(routine) = toggle_bot_routine_in_tx(&tx, &id, false, None, None)? else {
                return Ok(None);
            };
            let approvals = cancel_routine_approvals(&tx, &id)?;
            tx.commit()?;
            Ok(Some((routine, approvals)))
        })
        .await
    }

    pub(crate) async fn delete_routine_and_cancel_approvals(
        &self,
        routine: &BotRoutineId,
    ) -> Result<Option<Vec<BotItemRecord>>, StorageError> {
        let id = routine.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if get_bot_routine_conn(&tx, &id)?.is_none() {
                return Ok(None);
            }
            let approvals = cancel_routine_approvals(&tx, &id)?;
            let deleted = super::bots::delete_bot_routine_conn(&tx, &id)?;
            tx.commit()?;
            Ok(deleted.then_some(approvals))
        })
        .await
    }

    pub(crate) async fn create_policy_approval(
        &self,
        input: NewBotItem,
        kind: &'static str,
        subject_id: String,
        request_key: String,
        fingerprint: String,
        handoff_cap_json: Option<String>,
    ) -> Result<(BotItemRecord, bool), StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing = tx.query_row(
                "SELECT p.item_id
                 FROM bot_action_approvals p JOIN bot_items i ON i.id = p.item_id
                 WHERE p.request_key = ?1 OR
                    (p.kind = 'precheck' AND ?2 = 'precheck' AND p.subject_id = ?3
                     AND p.fingerprint = ?4 AND i.status IN ('needs-you', 'working'))
                 ORDER BY i.created_at LIMIT 1",
                params![request_key, kind, subject_id, fingerprint],
                |row| row.get::<_, String>(0).map(BotItemId),
            ).optional()?;
            if let Some(id) = existing
                && let Some(item) = get_bot_item_conn(&tx, &id)?
            {
                return Ok((item, false));
            }
            let item = create_bot_item_in_tx(&tx, input)?;
            tx.execute(
                "INSERT INTO bot_action_approvals (item_id, kind, subject_id, request_key, fingerprint, handoff_cap_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![item.id.0, kind, subject_id, request_key, fingerprint, handoff_cap_json],
            )?;
            // R8-P1-10: Routine `precheck_cmd` approvals are Desktop-only and must never schedule
            // Mobile APNs push reminders.
            if kind == "precheck" {
                tx.execute(
                    "DELETE FROM bot_reminders WHERE item_id = ?1",
                    params![item.id.0],
                )?;
            }
            tx.commit()?;
            Ok((item, true))
        }).await
    }

    /// Returns `true` iff `item_id` is a Desktop-only Routine `precheck_cmd` approval item.
    pub async fn is_precheck_approval_item(
        &self,
        item_id: &BotItemId,
    ) -> Result<bool, StorageError> {
        let id = item_id.clone();
        self.run(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM bot_action_approvals WHERE item_id = ?1 AND kind = 'precheck'",
                    params![id.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    pub(crate) async fn list_answered_prechecks(
        &self,
        limit: u32,
    ) -> Result<Vec<BotActionApproval>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT p.item_id, p.subject_id, p.fingerprint, p.handoff_cap_json FROM bot_action_approvals p
                 JOIN bot_item_events e ON e.item_id = p.item_id
                 WHERE p.kind = 'precheck' AND e.kind = 'answered' AND e.outbox_state = 'owed'
                 ORDER BY e.id LIMIT ?1",
            )?;
            Ok(stmt
                .query_map(params![limit], read_approval)?
                .collect::<Result<_, _>>()?)
        })
        .await
    }

    /// Takes an answered precheck and claims a single resume slot without changing the routine cadence.
    /// The original ledger entry records the park, while the resume slot records execution.
    pub(crate) async fn claim_precheck_approval(
        &self,
        approval: &BotActionApproval,
    ) -> Result<
        Option<(
            BotItemRecord,
            Option<(BotRoutineRecord, BotRoutineRunRecord)>,
        )>,
        StorageError,
    > {
        let approval = approval.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(item) = get_bot_item_conn(&tx, &approval.item_id)?
                .filter(|item| item.status == BotItemStatus::Working)
            else {
                return Ok(None);
            };
            let mut execution = None;
            let (accepted, note) = if !approved_in_tx(&tx, &item.id)? {
                (false, "已拒绝此预检")
            } else if let Some(routine) =
                get_bot_routine_conn(&tx, &BotRoutineId(approval.subject_id))?
                    .filter(|routine| routine.bot_id == item.bot_id)
            {
                let slot = format!("manual:approval-{}", item.id.0);
                if let Some(ledger) = try_claim_routine_slot_in_tx(
                    &tx,
                    &routine.id,
                    &slot,
                    routine.next_run_at.as_deref(),
                )? {
                    execution = Some((routine, ledger));
                }
                (true, "已确认此预检，执行结果见例程记录")
            } else {
                (false, "例程已移除")
            };
            let item = close_approval_in_tx(&tx, &item, accepted, note.to_owned())?;
            tx.commit()?;
            Ok(Some((item, execution)))
        })
        .await
    }

    pub(crate) async fn tool_approval(
        &self,
        id: &BotItemId,
    ) -> Result<Option<BotActionApproval>, StorageError> {
        let id = id.clone();
        self.run(move |conn| {
            Ok(conn
                .query_row(
                    "SELECT item_id, subject_id, fingerprint, handoff_cap_json FROM bot_action_approvals
                 WHERE item_id = ?1 AND kind = 'tool'",
                    params![id.0],
                    read_approval,
                )
                .optional()?)
        })
        .await
    }

    pub(crate) async fn run_parked_for_tool_approval(
        &self,
        run_id: &RunId,
    ) -> Result<bool, StorageError> {
        let run_id = run_id.clone();
        self.run(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_action_approvals WHERE kind = 'tool' AND subject_id = ?1)",
                params![run_id.0],
                |row| row.get(0),
            )?)
        }).await
    }

    pub(crate) async fn claim_tool_approval(
        &self,
        id: &BotItemId,
        bot_id: &BotId,
        thread_id: &ThreadId,
        fingerprint: String,
    ) -> Result<ToolApprovalClaim, StorageError> {
        let (id, bot_id, thread_id) = (id.clone(), bot_id.clone(), thread_id.clone());
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(item) = get_bot_item_conn(&tx, &id)?.filter(|item| {
                item.status == BotItemStatus::Working
                    && item.bot_id == bot_id
                    && item.thread_id.as_ref() == Some(&thread_id)
            }) else {
                return Ok(ToolApprovalClaim::Unavailable);
            };
            let expected: Option<String> = tx.query_row(
                "SELECT fingerprint FROM bot_action_approvals WHERE item_id = ?1 AND kind = 'tool'",
                params![id.0],
                |row| row.get(0),
            ).optional()?;
            let Some(expected) = expected else {
                return Ok(ToolApprovalClaim::Unavailable);
            };
            if !approved_in_tx(&tx, &id)? {
                return Ok(ToolApprovalClaim::Unavailable);
            }
            if expected != fingerprint {
                return Ok(ToolApprovalClaim::DifferentAction);
            }
            let item = close_approval_in_tx(&tx, &item, true, "已使用本次工具授权".to_owned())?;
            tx.commit()?;
            Ok(ToolApprovalClaim::Granted(Box::new(item)))
        })
        .await
    }

    pub(crate) async fn dismiss_policy_approval(
        &self,
        id: &BotItemId,
        note: String,
    ) -> Result<Option<BotItemRecord>, StorageError> {
        let id = id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(item) =
                get_bot_item_conn(&tx, &id)?.filter(|item| item.status == BotItemStatus::Working)
            else {
                return Ok(None);
            };
            if !is_host_approval(&tx, &id)? {
                return Ok(None);
            }
            let item = close_approval_in_tx(&tx, &item, false, note)?;
            tx.commit()?;
            Ok(Some(item))
        })
        .await
    }
}
