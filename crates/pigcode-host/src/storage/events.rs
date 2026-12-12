//! Append-only `thread_events` log with atomic `thread_items` projection and pure `seq` cursor pagination.

use pigcode_protocol::{PROTOCOL_VERSION, RunId, ThreadEvent, ThreadEventPayload, ThreadId};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde_json::Value;

use super::items::{ItemAttribution, ThreadItem, project_event_in_tx};
use super::{StorageError, StorageHandle, i64_to_u64, map_sqlite_err, now_utc_iso8601, u64_to_i64};

/// Default page size for pure `seq` event pagination.
pub const DEFAULT_EVENTS_LIMIT: u32 = 100;

/// Maximum page size for pure `seq` event pagination.
pub const MAX_EVENTS_LIMIT: u32 = 500;

/// Input payload for atomically appending an event to `thread_events` and projecting into `thread_items`.
#[derive(Debug, Clone, PartialEq)]
pub struct NewThreadEvent {
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    pub payload: ThreadEventPayload,
    pub created_at: Option<String>,
    pub attribution: ItemAttribution,
}

impl NewThreadEvent {
    /// Creates a new event with default attribution and current UTC timestamp.
    #[must_use]
    pub fn new(thread_id: ThreadId, run_id: Option<RunId>, payload: ThreadEventPayload) -> Self {
        Self {
            thread_id,
            run_id,
            payload,
            created_at: None,
            attribution: ItemAttribution::default(),
        }
    }

    /// Sets an explicit ISO-8601 UTC timestamp.
    #[must_use]
    pub fn with_created_at(mut self, created_at: impl Into<String>) -> Self {
        self.created_at = Some(created_at.into());
        self
    }

    /// Attaches explicit agent attribution metadata for projected `thread_items`.
    #[must_use]
    pub fn with_attribution(mut self, attribution: ItemAttribution) -> Self {
        self.attribution = attribution;
        self
    }
}

/// Output of an atomic dual-write append (`thread_events` + optional projected `thread_items`).
#[derive(Debug, Clone, PartialEq)]
pub struct AppendedEvent {
    pub event: ThreadEvent,
    pub projected_item: Option<ThreadItem>,
}

/// Pure `seq` cursor query covering initial tail, backward `history` (`before_seq`),
/// forward `catchUp` (`after_seq`), and bounded window (`after_seq < seq < before_seq`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadEventsQuery {
    pub thread_id: ThreadId,
    pub before_seq: Option<u64>,
    pub after_seq: Option<u64>,
    pub limit: Option<u32>,
}

/// Paginated event timeline slice returned in strictly ascending `seq` order.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadEventsPage {
    pub events: Vec<ThreadEvent>,
    pub latest_seq: u64,
    pub has_more: bool,
}

/// Returns the canonical `kebab-case` `thread_events.kind` string for a [`ThreadEventPayload`].
pub fn event_payload_kind(payload: &ThreadEventPayload) -> Result<&'static str, StorageError> {
    match payload {
        ThreadEventPayload::RunQueued { .. } => Ok("run-queued"),
        ThreadEventPayload::RunStarted { .. } => Ok("run-started"),
        ThreadEventPayload::RunCompleted { .. } => Ok("run-completed"),
        ThreadEventPayload::RunFailed { .. } => Ok("run-failed"),
        ThreadEventPayload::RunInterrupted { .. } => Ok("run-interrupted"),
        ThreadEventPayload::MessageUser { .. } => Ok("message-user"),
        ThreadEventPayload::MessageAssistant { .. } => Ok("message-assistant"),
        ThreadEventPayload::Reasoning { .. } => Ok("reasoning"),
        ThreadEventPayload::ToolStarted { .. } => Ok("tool-started"),
        ThreadEventPayload::ToolCompleted { .. } => Ok("tool-completed"),
        ThreadEventPayload::SubagentStarted { .. } => Ok("subagent-started"),
        ThreadEventPayload::SubagentCompleted { .. } => Ok("subagent-completed"),
        ThreadEventPayload::PlanUpdated { .. } => Ok("plan-updated"),
        ThreadEventPayload::ApprovalRequested { .. } => Ok("approval-requested"),
        ThreadEventPayload::ApprovalResolved { .. } => Ok("approval-resolved"),
        ThreadEventPayload::QuestionRequested { .. } => Ok("question-requested"),
        ThreadEventPayload::QuestionAnswered { .. } => Ok("question-answered"),
        ThreadEventPayload::CheckpointCreated { .. } => Ok("checkpoint-created"),
        ThreadEventPayload::Notice { .. } => Ok("notice"),
        ThreadEventPayload::Unknown => Err(StorageError::InvalidInput(
            "cannot append ThreadEventPayload::Unknown".to_owned(),
        )),
    }
}

fn row_to_event(row: &Row<'_>) -> Result<ThreadEvent, StorageError> {
    let seq_raw: i64 = row.get(0)?;
    let thread_id = ThreadId(row.get(1)?);
    let run_id = row.get::<_, Option<String>>(2)?.map(RunId);
    let payload_json: String = row.get(3)?;
    let created_at: String = row.get(4)?;
    let payload: ThreadEventPayload = serde_json::from_str(&payload_json)?;

    Ok(ThreadEvent {
        seq: i64_to_u64(seq_raw, "thread_events.seq")?,
        thread_id,
        run_id,
        created_at,
        payload,
    })
}

/// Atomically appends a single event to `thread_events`, projects it into `thread_items`,
/// and refreshes `threads.updated_at` (plus `last_*` metadata on run lifecycle events)
/// within the caller's write transaction.
pub(crate) fn append_event_in_tx(
    tx: &Transaction<'_>,
    input: &NewThreadEvent,
) -> Result<AppendedEvent, StorageError> {
    let kind = event_payload_kind(&input.payload)?;
    let payload_value: Value = serde_json::to_value(&input.payload)?;
    let payload_json = serde_json::to_string(&payload_value)?;
    let created_at = input.created_at.clone().unwrap_or_else(now_utc_iso8601);

    tx.execute(
        "INSERT INTO thread_events (
            thread_id, run_id, kind, payload_json, schema_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            input.thread_id.0,
            input.run_id.as_ref().map(|r| r.0.as_str()),
            kind,
            payload_json,
            i64::from(PROTOCOL_VERSION),
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread_event"))?;

    let seq = i64_to_u64(tx.last_insert_rowid(), "thread_events.seq")?;
    let event = ThreadEvent {
        seq,
        thread_id: input.thread_id.clone(),
        run_id: input.run_id.clone(),
        created_at: created_at.clone(),
        payload: input.payload.clone(),
    };

    let projected_item = project_event_in_tx(tx, &event, &payload_value, &input.attribution)?;

    // Queue admission and the event append are separate transactions. Recheck
    // the owner before replacing the running instance and model metadata.
    let queued_behind = matches!(input.payload, ThreadEventPayload::RunQueued { .. })
        && super::runs::get_active_run_for_thread_conn(tx, &input.thread_id)?
            .is_some_and(|run| input.run_id.as_ref() != Some(&run.id));
    match &input.payload {
        ThreadEventPayload::RunQueued {
            agent_id,
            instance_id,
            model_id,
        }
        | ThreadEventPayload::RunStarted {
            agent_id,
            instance_id,
            model_id,
        } if !queued_behind => {
            tx.execute(
                "UPDATE threads
                 SET last_run_id = COALESCE(?1, last_run_id),
                     last_agent_id = COALESCE(?2, last_agent_id),
                     last_instance_id = COALESCE(?3, last_instance_id),
                     last_model_id = COALESCE(?4, last_model_id),
                     updated_at = ?5
                 WHERE id = ?6",
                params![
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    agent_id,
                    instance_id,
                    model_id,
                    created_at,
                    input.thread_id.0,
                ],
            )
            .map_err(|err| map_sqlite_err(err, "thread"))?;
        }
        _ => {
            tx.execute(
                "UPDATE threads SET updated_at = ?1 WHERE id = ?2",
                params![created_at, input.thread_id.0],
            )
            .map_err(|err| map_sqlite_err(err, "thread"))?;
        }
    }

    Ok(AppendedEvent {
        event,
        projected_item,
    })
}

pub(crate) fn get_event_conn(
    conn: &Connection,
    seq: u64,
) -> Result<Option<ThreadEvent>, StorageError> {
    let seq_i64 = u64_to_i64(seq, "thread_events.seq")?;
    let mut stmt = conn.prepare_cached(
        "SELECT seq, thread_id, run_id, payload_json, created_at
         FROM thread_events
         WHERE seq = ?1",
    )?;
    let mut rows = stmt.query(params![seq_i64])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_event(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn latest_seq_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<u64, StorageError> {
    // Distinguish a missing thread from one with no events in the same indexed read.
    let max_seq = conn
        .prepare_cached(
            "SELECT COALESCE((SELECT MAX(seq) FROM thread_events WHERE thread_id = t.id), 0)
         FROM threads t WHERE t.id = ?1",
        )?
        .query_row(params![thread_id.0], |row| row.get(0))
        .optional()?
        .ok_or_else(|| StorageError::NotFound {
            entity: "thread",
            id: thread_id.0.clone(),
        })?;
    i64_to_u64(max_seq, "thread_events.latest_seq")
}

pub(crate) fn query_events_conn(
    conn: &Connection,
    query: ThreadEventsQuery,
) -> Result<ThreadEventsPage, StorageError> {
    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT) as usize;
    let fetch_limit = limit as i64;
    let latest_seq = latest_seq_conn(conn, &query.thread_id)?;

    let mut stmt;
    let reverse_result = query.after_seq.is_none();
    let mut rows = match (query.after_seq, query.before_seq) {
        (Some(after), Some(before)) if after >= before => {
            return Ok(ThreadEventsPage {
                events: Vec::new(),
                latest_seq,
                has_more: false,
            });
        }
        (Some(after), Some(before)) => {
            stmt = conn.prepare_cached(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq > ?2 AND seq < ?3
                 ORDER BY seq ASC LIMIT ?4",
            )?;
            stmt.query(params![
                query.thread_id.0,
                u64_to_i64(after, "after_seq")?,
                u64_to_i64(before, "before_seq")?,
                fetch_limit
            ])?
        }
        (Some(after), None) => {
            stmt = conn.prepare_cached(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq > ?2
                 ORDER BY seq ASC LIMIT ?3",
            )?;
            stmt.query(params![
                query.thread_id.0,
                u64_to_i64(after, "after_seq")?,
                fetch_limit
            ])?
        }
        (None, Some(before)) => {
            stmt = conn.prepare_cached(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq < ?2
                 ORDER BY seq DESC LIMIT ?3",
            )?;
            stmt.query(params![
                query.thread_id.0,
                u64_to_i64(before, "before_seq")?,
                fetch_limit
            ])?
        }
        (None, None) => {
            stmt = conn.prepare_cached(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1
                 ORDER BY seq DESC LIMIT ?2",
            )?;
            stmt.query(params![query.thread_id.0, fetch_limit])?
        }
    };

    let mut events = Vec::with_capacity(limit);
    while let Some(row) = rows.next()? {
        events.push(row_to_event(row)?);
    }
    if reverse_result {
        events.reverse();
    }

    // Only read the requested payloads. The thread tip covers forward catch-up.
    // For a full history page or bounded window, look up one key in the
    // (thread_id, seq) index without fetching a potentially large JSON blob.
    let has_more = if events.len() < limit {
        false
    } else if reverse_result {
        conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM thread_events WHERE thread_id = ?1 AND seq < ?2)",
        )?
        .query_row(
            params![
                query.thread_id.0,
                u64_to_i64(events[0].seq, "thread_events.seq")?
            ],
            |row| row.get(0),
        )?
    } else {
        let last_seq = events[limit - 1].seq;
        if let Some(before) = query.before_seq {
            conn.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM thread_events
                 WHERE thread_id = ?1 AND seq > ?2 AND seq < ?3)",
            )?
            .query_row(
                params![
                    query.thread_id.0,
                    u64_to_i64(last_seq, "thread_events.seq")?,
                    u64_to_i64(before, "before_seq")?
                ],
                |row| row.get(0),
            )?
        } else {
            last_seq < latest_seq
        }
    };

    Ok(ThreadEventsPage {
        events,
        latest_seq,
        has_more,
    })
}

impl StorageHandle {
    /// Atomically appends an event to `thread_events`, projects it into `thread_items`,
    /// and updates `threads.updated_at` in a single `IMMEDIATE` transaction.
    pub async fn append_event(&self, input: NewThreadEvent) -> Result<ThreadEvent, StorageError> {
        let appended = self.append_event_with_item(input).await?;
        Ok(appended.event)
    }

    /// Same as [`Self::append_event`], also returning any projected [`ThreadItem`].
    pub async fn append_event_with_item(
        &self,
        input: NewThreadEvent,
    ) -> Result<AppendedEvent, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let appended = append_event_in_tx(&tx, &input)?;
            tx.commit()?;
            Ok(appended)
        })
        .await
    }

    /// Atomically appends multiple events and their projections inside a single write transaction.
    pub async fn append_events_batch(
        &self,
        inputs: Vec<NewThreadEvent>,
    ) -> Result<Vec<AppendedEvent>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut results = Vec::with_capacity(inputs.len());
            for input in &inputs {
                results.push(append_event_in_tx(&tx, input)?);
            }
            tx.commit()?;
            Ok(results)
        })
        .await
    }

    /// Fetches a single event by its global monotonic `seq`.
    pub async fn get_event(&self, seq: u64) -> Result<Option<ThreadEvent>, StorageError> {
        self.run(move |conn| get_event_conn(conn, seq)).await
    }

    /// Returns the latest `seq` for a thread (`0` when the thread has no events yet).
    pub async fn latest_seq(&self, thread_id: ThreadId) -> Result<u64, StorageError> {
        self.run(move |conn| latest_seq_conn(conn, &thread_id))
            .await
    }

    /// Queries thread events using pure monotonic `seq` cursor pagination (`history` / `catchUp`).
    pub async fn query_events(
        &self,
        query: ThreadEventsQuery,
    ) -> Result<ThreadEventsPage, StorageError> {
        self.run(move |conn| query_events_conn(conn, query)).await
    }

    /// Backward history pagination helper (`seq < before_seq`, or latest tail when `before_seq` is `None`).
    pub async fn history_events(
        &self,
        thread_id: ThreadId,
        before_seq: Option<u64>,
        limit: Option<u32>,
    ) -> Result<ThreadEventsPage, StorageError> {
        self.query_events(ThreadEventsQuery {
            thread_id,
            before_seq,
            after_seq: None,
            limit,
        })
        .await
    }

    /// Forward catch-up pagination helper (`seq > after_seq`).
    pub async fn catch_up_events(
        &self,
        thread_id: ThreadId,
        after_seq: u64,
        limit: Option<u32>,
    ) -> Result<ThreadEventsPage, StorageError> {
        self.query_events(ThreadEventsQuery {
            thread_id,
            before_seq: None,
            after_seq: Some(after_seq),
            limit,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::open_connection;

    #[test]
    fn pagination_does_not_decode_the_lookahead_row() {
        let conn = open_connection(std::path::Path::new(":memory:")).unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, root_path, name, created_at) VALUES ('p','/tmp/p','p','now');
             INSERT INTO threads (id, project_id, title, default_agent_id, permission_mode, created_at, updated_at)
             VALUES ('t','p','t','test','workspace','now','now');",
        ).unwrap();
        assert_eq!(latest_seq_conn(&conn, &ThreadId("t".into())).unwrap(), 0);
        assert!(matches!(
            latest_seq_conn(&conn, &ThreadId("missing".into())),
            Err(StorageError::NotFound { .. })
        ));
        let json = serde_json::to_string(&ThreadEventPayload::Reasoning {
            text: "visible".into(),
            parent_tool_use_id: None,
        })
        .unwrap();
        // A damaged middle event should fail its own page, never either adjacent one.
        for (seq, data) in [(10, json.as_str()), (20, "{"), (30, json.as_str())] {
            conn.execute(
                "INSERT INTO thread_events (seq,thread_id,kind,payload_json,created_at)
                 VALUES (?1,'t','reasoning',?2,'now')",
                params![seq, data],
            )
            .unwrap();
        }
        let page = |after_seq, before_seq| {
            query_events_conn(
                &conn,
                ThreadEventsQuery {
                    thread_id: ThreadId("t".into()),
                    after_seq,
                    before_seq,
                    limit: Some(1),
                },
            )
        };
        for (after, before, expected) in [
            (None, None, 30),
            (None, Some(31), 30),
            (Some(0), None, 10),
            (Some(0), Some(30), 10),
        ] {
            let p = page(after, before).unwrap();
            assert!(p.has_more);
            assert_eq!(p.latest_seq, 30);
            assert_eq!(p.events.len(), 1);
            assert_eq!(p.events[0].seq, expected);
        }
        assert!(matches!(
            page(Some(10), Some(30)),
            Err(StorageError::Serde(_))
        ));
        for (after, before, expected) in [
            (None, Some(20), 10),
            (Some(20), None, 30),
            (Some(0), Some(20), 10),
        ] {
            let p = page(after, before).unwrap();
            assert!(!p.has_more);
            assert_eq!(p.events[0].seq, expected);
        }
        let empty = page(Some(30), Some(30)).unwrap();
        assert!(empty.events.is_empty() && !empty.has_more);
    }
}
