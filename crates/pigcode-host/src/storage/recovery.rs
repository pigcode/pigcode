//! Single-transaction startup database crash recovery (RFC 02 §2.3 stage 1).

use std::collections::HashSet;

use pigcode_protocol::{
    BotRoutineRunId, NoticeLevel, RequestId, RunId, ThreadEventPayload, ThreadId,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::events::{NewThreadEvent, append_event_in_tx};
use super::{StorageError, StorageHandle, map_sqlite_err, now_utc_iso8601};

/// Reason tag written to `run-interrupted` events during host restart recovery.
pub const HOST_RESTART_REASON: &str = "host-restart";

/// Localization key written to `notice` events during host restart recovery.
pub const HOST_RESTARTED_NOTICE_KEY: &str = "host.restarted";

/// Human-readable message written to `notice` events during host restart recovery.
pub const HOST_RESTARTED_NOTICE_MESSAGE: &str = "Host restarted while a run was in progress.";

/// Summary of database mutations performed by a startup crash recovery pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    pub orphaned_requests: Vec<RequestId>,
    pub interrupted_runs: Vec<RunId>,
    pub affected_threads: Vec<ThreadId>,
    pub orphaned_sessions: Vec<String>,
    pub appended_event_seqs: Vec<u64>,
    pub interrupted_routine_runs: Vec<BotRoutineRunId>,
    pub interrupted_delegated_tasks: Vec<String>,
}

impl RecoveryReport {
    /// Returns `true` when the database was already clean and no records needed recovery.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.orphaned_requests.is_empty()
            && self.interrupted_runs.is_empty()
            && self.orphaned_sessions.is_empty()
            && self.interrupted_routine_runs.is_empty()
            && self.interrupted_delegated_tasks.is_empty()
    }
}

/// Executes stage-1 database crash recovery inside a single write transaction:
///
/// 1. `pending_requests(status = 'pending')` -> `'orphaned'` (setting `resolved_at`).
/// 2. Non-terminal `runs` (`queued | running | waiting-approval | waiting-input`) -> `'interrupted'`
///    (setting `completed_at`), updating affected threads' `last_run_id`/`updated_at` so their
///    derived `ThreadStatus` becomes `interrupted`, and appending `run-interrupted`
///    (`reason = "host-restart"`) + `notice` (`key = "host.restarted"`) events atomically
///    (including projected `interrupt` items in `thread_items`).
/// 3. `agent_sessions(status = 'active')` -> `'orphaned'` while preserving `native_session_id`
///    so subsequent runs can resume the native session.
pub(crate) fn recover_in_tx(
    tx: &Transaction<'_>,
    now: &str,
) -> Result<RecoveryReport, StorageError> {
    let mut report = RecoveryReport::default();

    // 1. Orphan any still-pending approval or question requests.
    {
        let mut stmt = tx.prepare(
            "SELECT id FROM pending_requests
             WHERE status = 'pending'
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            report.orphaned_requests.push(RequestId(row.get(0)?));
        }
    }
    if !report.orphaned_requests.is_empty() {
        tx.execute(
            "UPDATE pending_requests
             SET status = 'orphaned',
                 resolved_at = COALESCE(resolved_at, ?1)
             WHERE status = 'pending'",
            params![now],
        )
        .map_err(|err| map_sqlite_err(err, "pending_request"))?;
        super::requests::scrub_orphaned_private_questions_in_tx(tx, &report.orphaned_requests)?;
    }

    // 2. Interrupt all non-terminal runs and append recovery timeline events.
    let mut non_terminal_runs: Vec<(RunId, ThreadId)> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id, thread_id
             FROM runs
             WHERE status IN ('queued', 'running', 'waiting-approval', 'waiting-input')
             ORDER BY started_at ASC, rowid ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            non_terminal_runs.push((RunId(row.get(0)?), ThreadId(row.get(1)?)));
        }
    }

    if !non_terminal_runs.is_empty() {
        tx.execute(
            "UPDATE runs
             SET status = 'interrupted',
                 completed_at = COALESCE(completed_at, ?1)
             WHERE status IN ('queued', 'running', 'waiting-approval', 'waiting-input')",
            params![now],
        )
        .map_err(|err| map_sqlite_err(err, "run"))?;

        let mut seen_threads: HashSet<ThreadId> = HashSet::new();
        for (run_id, thread_id) in non_terminal_runs {
            // Ensure the thread points to the interrupted run so hydrated ThreadStatus is `interrupted`.
            tx.execute(
                "UPDATE threads
                 SET last_run_id = ?1, updated_at = ?2
                 WHERE id = ?3",
                params![run_id.0, now, thread_id.0],
            )
            .map_err(|err| map_sqlite_err(err, "thread"))?;

            let interrupted_event = append_event_in_tx(
                tx,
                &NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::RunInterrupted {
                        reason: Some(HOST_RESTART_REASON.to_owned()),
                    },
                )
                .with_created_at(now),
            )?;
            report.appended_event_seqs.push(interrupted_event.event.seq);
            report.interrupted_runs.push(run_id);

            if seen_threads.insert(thread_id.clone()) {
                report.affected_threads.push(thread_id);
            }
        }

        // Emit one host-restarted notice per affected thread.
        for thread_id in &report.affected_threads {
            let notice_event = append_event_in_tx(
                tx,
                &NewThreadEvent::new(
                    thread_id.clone(),
                    None,
                    ThreadEventPayload::Notice {
                        key: Some(HOST_RESTARTED_NOTICE_KEY.to_owned()),
                        message: HOST_RESTARTED_NOTICE_MESSAGE.to_owned(),
                        level: Some(NoticeLevel::Warning),
                    },
                )
                .with_created_at(now),
            )?;
            report.appended_event_seqs.push(notice_event.event.seq);
        }
    }

    // 3. Orphan active agent sessions while strictly preserving `native_session_id`.
    {
        let mut stmt = tx.prepare(
            "SELECT id FROM agent_sessions
             WHERE status = 'active'
             ORDER BY created_at ASC, rowid ASC",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            report.orphaned_sessions.push(row.get(0)?);
        }
    }
    if !report.orphaned_sessions.is_empty() {
        tx.execute(
            "UPDATE agent_sessions
             SET status = 'orphaned'
             WHERE status = 'active'",
            [],
        )
        .map_err(|err| map_sqlite_err(err, "agent_session"))?;
    }

    // 4. Settle any stale `bot_routine_runs` left in `'running'` after a crash/restart and clear
    //    `bot_routines.pending_slot` WITHOUT incrementing `consecutive_failures` or tripping
    //    the 10-failure Fatigue Rule.
    let has_bot_routine_runs: bool = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'bot_routine_runs'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some();
    if has_bot_routine_runs {
        {
            let mut stmt = tx.prepare(
                "SELECT id FROM bot_routine_runs
                 WHERE status = 'running'
                 ORDER BY started_at ASC, rowid ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                report
                    .interrupted_routine_runs
                    .push(BotRoutineRunId(row.get(0)?));
            }
        }
        if !report.interrupted_routine_runs.is_empty() {
            tx.execute(
                "UPDATE bot_routine_runs
                 SET status = 'failed',
                     summary = COALESCE(summary, '主机异常重启，运行已中断'),
                     finished_at = COALESCE(finished_at, ?1)
                 WHERE status = 'running'",
                params![now],
            )
            .map_err(|err| map_sqlite_err(err, "bot_routine_run"))?;
        }
        let has_bot_routines: bool = tx
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'bot_routines'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some();
        if has_bot_routines {
            tx.execute(
                "UPDATE bot_routines
                 SET pending_slot = NULL,
                     updated_at = ?1
                 WHERE pending_slot IS NOT NULL",
                params![now],
            )
            .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
        }
    }

    // 5. Recover any non-terminal `delegated_tasks` left active across a host restart so
    //    cohort barriers never deadlock and parent timelines close cleanly, and release any
    //    already-terminal rows stuck in `delivery_state = 'claimed'` back to `'pending'`.
    let has_delegated_tasks: bool = tx
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'delegated_tasks'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some();
    if has_delegated_tasks {
        let mut stale_tasks: Vec<(String, ThreadId, RunId, ThreadId, String)> = Vec::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, parent_thread_id, parent_run_id, child_thread_id, tool_call_id
                 FROM delegated_tasks
                 WHERE status IN ('queued', 'starting', 'running', 'waiting')
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                stale_tasks.push((
                    row.get(0)?,
                    ThreadId(row.get(1)?),
                    RunId(row.get(2)?),
                    ThreadId(row.get(3)?),
                    row.get(4)?,
                ));
            }
        }
        if !stale_tasks.is_empty() {
            const SUBAGENT_RESTART_MSG: &str = "宿主重启，子代理运行已中断";
            tx.execute(
                "UPDATE delegated_tasks
                 SET status = 'interrupted',
                     delivery_state = 'disposed',
                     error_message = COALESCE(error_message, ?2),
                     completed_at = COALESCE(completed_at, ?1),
                     updated_at = ?1
                 WHERE status IN ('queued', 'starting', 'running', 'waiting')",
                params![now, SUBAGENT_RESTART_MSG],
            )
            .map_err(|err| map_sqlite_err(err, "delegated_task"))?;

            for (task_id, parent_tid, parent_rid, child_tid, tool_call_id) in stale_tasks {
                report.interrupted_delegated_tasks.push(task_id);
                let completed_ev = append_event_in_tx(
                    tx,
                    &NewThreadEvent::new(
                        parent_tid,
                        Some(parent_rid),
                        ThreadEventPayload::SubagentCompleted {
                            tool_id: tool_call_id,
                            is_error: true,
                            summary: Some(SUBAGENT_RESTART_MSG.to_owned()),
                            child_thread_id: Some(child_tid),
                        },
                    )
                    .with_created_at(now),
                )?;
                report.appended_event_seqs.push(completed_ev.event.seq);
            }
        }
        tx.execute(
            "UPDATE delegated_tasks
             SET delivery_state = 'pending',
                 updated_at = ?1
             WHERE delivery_state = 'claimed'
               AND status IN ('completed', 'failed', 'cancelled', 'interrupted')",
            params![now],
        )
        .map_err(|err| map_sqlite_err(err, "delegated_task"))?;
    }

    super::bot_task_queue::recover_side_task_queue(tx)?;
    Ok(report)
}

/// Runs stage-1 database crash recovery in a single `IMMEDIATE` transaction on `conn`.
pub fn recover_database_conn(conn: &mut Connection) -> Result<RecoveryReport, StorageError> {
    let now = now_utc_iso8601();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let report = recover_in_tx(&tx, &now)?;
    tx.commit()?;
    Ok(report)
}

impl StorageHandle {
    /// Runs stage-1 startup database crash recovery atomically in a single write transaction.
    ///
    /// Safe to invoke on a clean database (idempotent no-op).
    pub async fn recover(&self) -> Result<RecoveryReport, StorageError> {
        self.run(recover_database_conn).await
    }
}
