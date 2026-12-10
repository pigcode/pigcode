//! Durable intake for Bot side tasks waiting for a per-Bot admission slot.

use pigcode_protocol::{BotId, BotTaskState, InitiatorKind, ProjectId, RunId, ThreadId};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::bots::{create_bot_side_thread_in_tx, get_bot_task_conn, update_bot_task_state_in_tx};
use super::worktrees::create_worktree_conn;
use super::{BotTaskRecord, NewBotSideThread, NewWorktree, StorageError, StorageHandle};

pub(crate) const WAITING_FOR_SLOT: &str = "task-limit";
pub(crate) const DISPATCHING_QUEUE_TASK: &str = "task-dispatching";

pub(super) const BOT_SIDE_TASK_QUEUE_SQL: &str = "
CREATE TABLE IF NOT EXISTS bot_side_task_queue (
    thread_id TEXT PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    run_id TEXT NOT NULL UNIQUE,
    request_json TEXT NOT NULL
);
";

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct QueuedTaskRequest {
    pub prompt: String,
    pub project_id: Option<ProjectId>,
    pub use_worktree: Option<bool>,
    pub initiator: InitiatorKind,
    pub initiator_ref: Option<String>,
    pub root_run_id: Option<RunId>,
    pub handoff_depth: u8,
}

pub(crate) struct QueuedTaskClaim {
    pub task: BotTaskRecord,
    pub run_id: RunId,
    pub request: QueuedTaskRequest,
}

pub(super) fn recover_side_task_queue(tx: &Transaction<'_>) -> Result<(), StorageError> {
    let has_queue: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'bot_side_task_queue' AND type = 'table')",
        [], |row| row.get(0),
    )?;
    if !has_queue {
        return Ok(());
    }

    // A durably admitted run is handled by ordinary run recovery. Never replay it.
    tx.execute(
        "DELETE FROM bot_side_task_queue WHERE run_id IN (SELECT id FROM runs)
            OR thread_id IN (SELECT id FROM threads WHERE archived_at IS NOT NULL)",
        [],
    )?;
    tx.execute(
        "UPDATE threads
         SET task_state = 'idle',
             task_hold_reason = CASE WHEN task_hold_reason = 'task-limit'
                                     THEN 'queue-prompt-unavailable' ELSE NULL END
         WHERE thread_kind IN ('bot-side-task', 'bot-routine') AND task_state IN ('running', 'queued')
             AND archived_at IS NULL AND id NOT IN (SELECT thread_id FROM bot_side_task_queue)",
        [],
    )?;
    tx.execute(
        "UPDATE threads SET task_state = 'queued', task_hold_reason = ?1
         WHERE archived_at IS NULL AND id IN (SELECT thread_id FROM bot_side_task_queue)",
        params![WAITING_FOR_SLOT],
    )?;
    Ok(())
}

impl StorageHandle {
    pub(crate) async fn enqueue_bot_side_task(
        &self,
        mut input: NewBotSideThread,
        run_id: RunId,
        request: QueuedTaskRequest,
    ) -> Result<BotTaskRecord, StorageError> {
        input.task_state = BotTaskState::Queued;
        input.hold_reason = Some(WAITING_FOR_SLOT.to_owned());
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let task = create_bot_side_thread_in_tx(&tx, input)?;
            tx.execute(
                "INSERT INTO bot_side_task_queue (thread_id, run_id, request_json) VALUES (?1, ?2, ?3)",
                params![task.thread_id.0, run_id.0, serde_json::to_string(&request)?],
            )?;
            tx.commit()?;
            Ok(task)
        }).await
    }

    pub(crate) async fn bot_has_waiting_side_tasks(
        &self,
        bot_id: &BotId,
    ) -> Result<bool, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_side_task_queue q JOIN threads t ON t.id = q.thread_id
                    WHERE t.bot_id = ?1 AND t.task_hold_reason = ?2 AND t.archived_at IS NULL)",
                params![id.0, WAITING_FOR_SLOT], |row| row.get(0),
            )?)
        }).await
    }

    pub(crate) async fn bots_with_side_task_slots(
        &self,
        limit: u32,
    ) -> Result<Vec<BotId>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT t.bot_id FROM bot_side_task_queue q
                 JOIN threads t ON t.id = q.thread_id JOIN bots b ON b.id = t.bot_id
                 WHERE t.task_hold_reason = ?1 AND t.archived_at IS NULL
                   AND b.archived_at IS NULL AND b.paused = 0
                   AND (SELECT COUNT(*) FROM threads active
                        WHERE active.bot_id = t.bot_id
                          AND active.thread_kind IN ('bot-side-task', 'bot-routine')
                          AND active.archived_at IS NULL
                          AND (active.task_state = 'running' OR
                            (active.task_state = 'queued' AND
                             (active.task_hold_reason IS NULL OR active.task_hold_reason = ?2))))
                       < b.max_concurrent_tasks
                 GROUP BY t.bot_id ORDER BY MIN(q.rowid) LIMIT ?3",
            )?;
            Ok(stmt
                .query_map(
                    params![WAITING_FOR_SLOT, DISPATCHING_QUEUE_TASK, limit],
                    |row| row.get(0).map(BotId),
                )?
                .collect::<Result<_, _>>()?)
        })
        .await
    }

    pub(crate) async fn claim_bot_side_task(
        &self,
        bot_id: &BotId,
    ) -> Result<Option<QueuedTaskClaim>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let next = tx
                .query_row(
                    "SELECT q.thread_id, q.run_id, q.request_json FROM bot_side_task_queue q
                 JOIN threads t ON t.id = q.thread_id
                 WHERE t.bot_id = ?1 AND t.task_hold_reason = ?2 AND t.archived_at IS NULL
                 ORDER BY q.rowid LIMIT 1",
                    params![id.0, WAITING_FOR_SLOT],
                    |row| {
                        Ok((
                            ThreadId(row.get(0)?),
                            RunId(row.get(1)?),
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((thread_id, run_id, json)) = next else {
                return Ok(None);
            };
            let request = serde_json::from_str(&json)?;
            let task = update_bot_task_state_in_tx(
                &tx,
                &thread_id,
                BotTaskState::Queued,
                Some(DISPATCHING_QUEUE_TASK.to_owned()),
                None,
            )?
            .ok_or_else(|| StorageError::NotFound {
                entity: "bot_task",
                id: thread_id.0,
            })?;
            tx.commit()?;
            Ok(Some(QueuedTaskClaim {
                task,
                run_id,
                request,
            }))
        })
        .await
    }

    pub(crate) async fn is_claimed_side_task_run(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
    ) -> Result<bool, StorageError> {
        let (thread_id, run_id) = (thread_id.clone(), run_id.clone());
        self.run(move |conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM bot_side_task_queue q JOIN threads t ON t.id = q.thread_id
                   WHERE q.thread_id = ?1 AND q.run_id = ?2 AND t.task_hold_reason = ?3)",
                params![thread_id.0, run_id.0, DISPATCHING_QUEUE_TASK], |row| row.get(0),
            )?)
        }).await
    }

    pub(crate) async fn bind_claimed_side_task_worktree(
        &self,
        input: NewWorktree,
        thread_id: &ThreadId,
    ) -> Result<pigcode_protocol::WorktreeSummary, StorageError> {
        let id = thread_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let worktree = create_worktree_conn(&tx, input)?;
            let updated = tx.execute(
                "UPDATE threads SET worktree_id = ?1 WHERE id = ?2 AND project_id = ?3
                    AND archived_at IS NULL AND worktree_id IS NULL AND task_hold_reason = ?4",
                params![
                    worktree.id.0,
                    id.0,
                    worktree.project_id.0,
                    DISPATCHING_QUEUE_TASK
                ],
            )?;
            if updated != 1 {
                return Err(StorageError::Conflict {
                    entity: "bot_task",
                    message: "side task is no longer waiting for this worktree".to_owned(),
                });
            }
            tx.commit()?;
            Ok(worktree)
        })
        .await
    }

    /// Atomically unbinds a freshly allocated worktree from a claimed side-task thread before
    /// deleting that worktree on rollback, preventing a dangling deleted `threads.worktree_id`
    /// that would permanently brick retries and subsequent runs on the thread.
    pub(crate) async fn unbind_claimed_side_task_worktree(
        &self,
        thread_id: &ThreadId,
        worktree_id: &pigcode_protocol::WorktreeId,
    ) -> Result<(), StorageError> {
        let tid = thread_id.clone();
        let wid = worktree_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE threads SET worktree_id = NULL WHERE id = ?1 AND worktree_id = ?2",
                params![tid.0, wid.0],
            )?;
            tx.execute(
                "UPDATE worktrees SET thread_id = NULL WHERE id = ?1",
                params![wid.0],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn finish_side_task_claim(
        &self,
        thread_id: &ThreadId,
        outcome: SideTaskClaimOutcome,
    ) -> Result<Option<BotTaskRecord>, StorageError> {
        let id = thread_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = match outcome {
                SideTaskClaimOutcome::Admitted => None,
                SideTaskClaimOutcome::Retry | SideTaskClaimOutcome::Failed => {
                    if get_bot_task_conn(&tx, &id)?.is_some_and(|task| {
                        task.archived_at.is_none()
                            && task.hold_reason.as_deref() == Some(DISPATCHING_QUEUE_TASK)
                    }) {
                        let (state, reason) = if matches!(outcome, SideTaskClaimOutcome::Retry) {
                            (BotTaskState::Queued, WAITING_FOR_SLOT)
                        } else {
                            (BotTaskState::Idle, "task-dispatch-failed")
                        };
                        update_bot_task_state_in_tx(&tx, &id, state, Some(reason.to_owned()), None)?
                    } else {
                        None
                    }
                }
            };
            if !matches!(outcome, SideTaskClaimOutcome::Retry) {
                tx.execute(
                    "DELETE FROM bot_side_task_queue WHERE thread_id = ?1",
                    params![id.0],
                )?;
            }
            tx.commit()?;
            Ok(updated)
        })
        .await
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SideTaskClaimOutcome {
    Admitted,
    Retry,
    Failed,
}
