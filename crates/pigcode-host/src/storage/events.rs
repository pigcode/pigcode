//! Append-only `thread_events` log with atomic `thread_items` projection and pure `seq` cursor pagination.

use pigcode_protocol::{PROTOCOL_VERSION, RunId, ThreadEvent, ThreadEventPayload, ThreadId};
use rusqlite::{Connection, Row, Transaction, TransactionBehavior, params};
use serde_json::Value;

use super::items::{ItemAttribution, ThreadItem, project_event_in_tx};
use super::threads::ensure_thread_exists_conn;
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
        } => {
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
    let mut stmt = conn.prepare(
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
    ensure_thread_exists_conn(conn, thread_id)?;
    let max_seq: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM thread_events WHERE thread_id = ?1",
        params![thread_id.0],
        |row| row.get(0),
    )?;
    i64_to_u64(max_seq, "thread_events.latest_seq")
}

pub(crate) fn query_events_conn(
    conn: &Connection,
    query: ThreadEventsQuery,
) -> Result<ThreadEventsPage, StorageError> {
    ensure_thread_exists_conn(conn, &query.thread_id)?;

    let limit = query
        .limit
        .unwrap_or(DEFAULT_EVENTS_LIMIT)
        .clamp(1, MAX_EVENTS_LIMIT) as usize;
    let fetch_limit = (limit + 1) as i64;
    let latest_seq = latest_seq_conn(conn, &query.thread_id)?;

    let mut events = Vec::with_capacity(limit + 1);
    let reverse_result;

    match (query.after_seq, query.before_seq) {
        // Forward catch-up: strictly newer than `after_seq`.
        (Some(after_seq), None) => {
            reverse_result = false;
            let after_i64 = u64_to_i64(after_seq, "after_seq")?;
            let mut stmt = conn.prepare(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )?;
            let mut rows = stmt.query(params![query.thread_id.0, after_i64, fetch_limit])?;
            while let Some(row) = rows.next()? {
                events.push(row_to_event(row)?);
            }
        }
        // Backward history scroll: strictly older than `before_seq`, returned in ascending order.
        (None, Some(before_seq)) => {
            reverse_result = true;
            let before_i64 = u64_to_i64(before_seq, "before_seq")?;
            let mut stmt = conn.prepare(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1 AND seq < ?2
                 ORDER BY seq DESC
                 LIMIT ?3",
            )?;
            let mut rows = stmt.query(params![query.thread_id.0, before_i64, fetch_limit])?;
            while let Some(row) = rows.next()? {
                events.push(row_to_event(row)?);
            }
        }
        // Initial tail: most recent `limit` events, returned in ascending order.
        (None, None) => {
            reverse_result = true;
            let mut stmt = conn.prepare(
                "SELECT seq, thread_id, run_id, payload_json, created_at
                 FROM thread_events
                 WHERE thread_id = ?1
                 ORDER BY seq DESC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![query.thread_id.0, fetch_limit])?;
            while let Some(row) = rows.next()? {
                events.push(row_to_event(row)?);
            }
        }
        // Bounded window: `after_seq < seq < before_seq` in ascending order.
        (Some(after_seq), Some(before_seq)) => {
            reverse_result = false;
            if after_seq < before_seq {
                let after_i64 = u64_to_i64(after_seq, "after_seq")?;
                let before_i64 = u64_to_i64(before_seq, "before_seq")?;
                let mut stmt = conn.prepare(
                    "SELECT seq, thread_id, run_id, payload_json, created_at
                     FROM thread_events
                     WHERE thread_id = ?1 AND seq > ?2 AND seq < ?3
                     ORDER BY seq ASC
                     LIMIT ?4",
                )?;
                let mut rows = stmt.query(params![
                    query.thread_id.0,
                    after_i64,
                    before_i64,
                    fetch_limit
                ])?;
                while let Some(row) = rows.next()? {
                    events.push(row_to_event(row)?);
                }
            }
        }
    }

    let has_more = events.len() > limit;
    if has_more {
        events.truncate(limit);
    }
    if reverse_result {
        events.reverse();
    }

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
