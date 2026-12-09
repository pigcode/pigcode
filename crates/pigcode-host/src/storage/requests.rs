//! Persistence operations for the `pending_requests` table (approvals and questions).

use pigcode_protocol::{
    ApprovalPayload, PendingRequestKind, PendingRequestView, QuestionItem, RequestActionState,
    RequestId, RunId, ThreadId,
};
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    StorageError, StorageHandle, map_sqlite_err, now_utc_iso8601, pending_request_kind_from_str,
    pending_request_kind_to_str,
};

/// Lifecycle state recorded in `pending_requests.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PendingRequestStatus {
    Pending,
    Resolved,
    Orphaned,
}

impl PendingRequestStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Resolved => "resolved",
            Self::Orphaned => "orphaned",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "resolved" => Ok(Self::Resolved),
            "orphaned" => Ok(Self::Orphaned),
            other => Err(StorageError::DataCorruption(format!(
                "unknown pending_requests.status value: {other}"
            ))),
        }
    }
}

/// Persisted approval or question request row (`pending_requests`).
#[derive(Debug, Clone, PartialEq)]
pub struct PendingRequestRecord {
    pub id: RequestId,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub kind: PendingRequestKind,
    pub agent_request_id: Option<String>,
    pub payload: Value,
    pub status: PendingRequestStatus,
    pub created_at: String,
    pub resolved_at: Option<String>,
    pub resolution: Option<Value>,
}

impl PendingRequestRecord {
    /// Projects this database row into the canonical wire [`PendingRequestView`].
    pub fn to_view(&self) -> Result<PendingRequestView, StorageError> {
        let (approval, questions) = match self.kind {
            PendingRequestKind::Approval => {
                let target = self
                    .payload
                    .get("approval")
                    .cloned()
                    .unwrap_or_else(|| self.payload.clone());
                let approval: ApprovalPayload = serde_json::from_value(target)?;
                (Some(approval), None)
            }
            PendingRequestKind::Question => {
                let target = self
                    .payload
                    .get("questions")
                    .cloned()
                    .unwrap_or_else(|| self.payload.clone());
                let questions: Vec<QuestionItem> = serde_json::from_value(target)?;
                (None, Some(questions))
            }
        };

        Ok(PendingRequestView {
            id: self.id.clone(),
            thread_id: self.thread_id.clone(),
            run_id: self.run_id.clone(),
            kind: self.kind,
            created_at: self.created_at.clone(),
            approval,
            questions,
        })
    }
}

/// Input payload for creating a `pending_requests` row.
#[derive(Debug, Clone, PartialEq)]
pub struct NewPendingRequest {
    pub id: Option<RequestId>,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub kind: PendingRequestKind,
    pub agent_request_id: Option<String>,
    pub payload: Value,
    pub created_at: Option<String>,
}

impl NewPendingRequest {
    /// Constructs a typed tool approval pending request.
    pub fn approval(
        thread_id: ThreadId,
        run_id: RunId,
        agent_request_id: Option<String>,
        approval: &ApprovalPayload,
    ) -> Result<Self, StorageError> {
        Ok(Self {
            id: None,
            thread_id,
            run_id,
            kind: PendingRequestKind::Approval,
            agent_request_id,
            payload: json!({ "approval": serde_json::to_value(approval)? }),
            created_at: None,
        })
    }

    /// Constructs a typed interactive question pending request.
    pub fn question(
        thread_id: ThreadId,
        run_id: RunId,
        agent_request_id: Option<String>,
        questions: &[QuestionItem],
    ) -> Result<Self, StorageError> {
        Ok(Self {
            id: None,
            thread_id,
            run_id,
            kind: PendingRequestKind::Question,
            agent_request_id,
            payload: json!({ "questions": serde_json::to_value(questions)? }),
            created_at: None,
        })
    }
}

/// Result of attempting to resolve a pending approval or question request.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolveRequestOutcome {
    pub state: RequestActionState,
    pub record: PendingRequestRecord,
}

fn row_to_pending_request(row: &Row<'_>) -> Result<PendingRequestRecord, StorageError> {
    let kind_raw: String = row.get(3)?;
    let payload_raw: String = row.get(5)?;
    let status_raw: String = row.get(6)?;
    let resolution_raw: Option<String> = row.get(9)?;

    let payload: Value = serde_json::from_str(&payload_raw)?;
    let resolution = resolution_raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()?;

    Ok(PendingRequestRecord {
        id: RequestId(row.get(0)?),
        thread_id: ThreadId(row.get(1)?),
        run_id: RunId(row.get(2)?),
        kind: pending_request_kind_from_str(&kind_raw)?,
        agent_request_id: row.get(4)?,
        payload,
        status: PendingRequestStatus::parse(&status_raw)?,
        created_at: row.get(7)?,
        resolved_at: row.get(8)?,
        resolution,
    })
}

pub(crate) fn create_pending_request_conn(
    conn: &Connection,
    input: NewPendingRequest,
) -> Result<PendingRequestRecord, StorageError> {
    let id = input
        .id
        .unwrap_or_else(|| RequestId(format!("req_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    let payload_json = serde_json::to_string(&input.payload)?;
    let status = PendingRequestStatus::Pending;

    conn.execute(
        "INSERT INTO pending_requests (
            id, thread_id, run_id, kind, agent_request_id,
            payload_json, status, created_at, resolved_at, resolution_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL)",
        params![
            id.0,
            input.thread_id.0,
            input.run_id.0,
            pending_request_kind_to_str(input.kind),
            input.agent_request_id,
            payload_json,
            status.as_str(),
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "pending_request"))?;

    Ok(PendingRequestRecord {
        id,
        thread_id: input.thread_id,
        run_id: input.run_id,
        kind: input.kind,
        agent_request_id: input.agent_request_id,
        payload: input.payload,
        status,
        created_at,
        resolved_at: None,
        resolution: None,
    })
}

pub(crate) fn get_pending_request_conn(
    conn: &Connection,
    id: &RequestId,
) -> Result<Option<PendingRequestRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, run_id, kind, agent_request_id,
                payload_json, status, created_at, resolved_at, resolution_json
         FROM pending_requests
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_pending_request(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_pending_requests_conn(
    conn: &Connection,
    thread_id: Option<&ThreadId>,
    status: Option<PendingRequestStatus>,
) -> Result<Vec<PendingRequestRecord>, StorageError> {
    let mut sql = String::from(
        "SELECT id, thread_id, run_id, kind, agent_request_id,
                payload_json, status, created_at, resolved_at, resolution_json
         FROM pending_requests
         WHERE 1 = 1",
    );
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(tid) = thread_id {
        sql.push_str(" AND thread_id = ?");
        bind_vals.push(rusqlite::types::Value::Text(tid.0.clone()));
    }
    if let Some(st) = status {
        sql.push_str(" AND status = ?");
        bind_vals.push(rusqlite::types::Value::Text(st.as_str().to_owned()));
    }
    sql.push_str(" ORDER BY created_at ASC, rowid ASC");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_vals))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_pending_request(row)?);
    }
    Ok(out)
}

pub(crate) fn count_pending_requests_conn(conn: &Connection) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pending_requests WHERE status = 'pending'",
        [],
        |row| row.get(0),
    )?;
    u32::try_from(count).map_err(|_| {
        StorageError::DataCorruption(format!("invalid pending_requests count: {count}"))
    })
}

pub(crate) fn count_pending_requests_excluding_bot_channels_conn(
    conn: &Connection,
) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*)
         FROM pending_requests pr
         LEFT JOIN threads t ON t.id = pr.thread_id
         WHERE pr.status = 'pending'
           AND COALESCE(t.thread_kind, 'user') != 'bot-channel'",
        [],
        |row| row.get(0),
    )?;
    u32::try_from(count).map_err(|_| {
        StorageError::DataCorruption(format!("invalid mobile pending_requests count: {count}"))
    })
}

pub(crate) fn resolve_pending_request_in_tx(
    tx: &Transaction<'_>,
    id: &RequestId,
    resolution: Value,
) -> Result<ResolveRequestOutcome, StorageError> {
    let existing = get_pending_request_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "pending_request",
        id: id.0.clone(),
    })?;

    match existing.status {
        PendingRequestStatus::Resolved => Ok(ResolveRequestOutcome {
            state: RequestActionState::AlreadyHandled,
            record: existing,
        }),
        PendingRequestStatus::Orphaned => Ok(ResolveRequestOutcome {
            state: RequestActionState::Expired,
            record: existing,
        }),
        PendingRequestStatus::Pending => {
            let now = now_utc_iso8601();
            let resolution_json = serde_json::to_string(&resolution)?;
            tx.execute(
                "UPDATE pending_requests
                 SET status = 'resolved', resolved_at = ?1, resolution_json = ?2
                 WHERE id = ?3 AND status = 'pending'",
                params![now, resolution_json, id.0],
            )
            .map_err(|err| map_sqlite_err(err, "pending_request"))?;

            let updated =
                get_pending_request_conn(tx, id)?.ok_or_else(|| StorageError::NotFound {
                    entity: "pending_request",
                    id: id.0.clone(),
                })?;
            Ok(ResolveRequestOutcome {
                state: RequestActionState::Applied,
                record: updated,
            })
        }
    }
}

/// Returns `true` when `question_id` identifies a host-local Chrome tab selection picker whose
/// tab titles/URLs must remain private to the desktop host and never persist or sync to Mobile.
#[must_use]
pub(crate) fn is_private_chrome_picker_question_id(question_id: &str) -> bool {
    question_id.starts_with("select_local-chrome-")
        || question_id.starts_with("select_managed-chrome-")
        || question_id.starts_with("select_remote-cdp-")
}

/// Returns `true` when a persisted question request `payload` contains any private Chrome tab
/// picker question.
#[must_use]
pub(crate) fn payload_has_private_chrome_picker(payload: &Value) -> bool {
    let target = payload.get("questions").unwrap_or(payload);
    serde_json::from_value::<Vec<QuestionItem>>(target.clone())
        .map(|questions| {
            questions
                .iter()
                .any(|q| is_private_chrome_picker_question_id(&q.id))
        })
        .unwrap_or(false)
}

/// Scrubs private option lists from `payload_json` on any orphaned question row in `ids` inside an
/// open SQLite write transaction (used by crash recovery).
pub(crate) fn scrub_orphaned_private_questions_in_tx(
    tx: &rusqlite::Transaction<'_>,
    ids: &[RequestId],
) -> Result<(), StorageError> {
    for id in ids {
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT kind, payload_json FROM pending_requests WHERE id = ?1",
                params![id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|err| map_sqlite_err(err, "pending_request"))?;
        let Some((kind, payload_json)) = row else {
            continue;
        };
        if kind != "question" {
            continue;
        }
        let Ok(payload) = serde_json::from_str::<Value>(&payload_json) else {
            continue;
        };
        let target = payload.get("questions").cloned().unwrap_or(payload);
        let Ok(mut questions) = serde_json::from_value::<Vec<QuestionItem>>(target) else {
            continue;
        };
        if !questions
            .iter()
            .any(|q| is_private_chrome_picker_question_id(&q.id) && !q.options.is_empty())
        {
            continue;
        }
        for q in &mut questions {
            if is_private_chrome_picker_question_id(&q.id) {
                q.options.clear();
            }
        }
        let scrubbed = serde_json::to_string(&json!({ "questions": questions }))?;
        tx.execute(
            "UPDATE pending_requests SET payload_json = ?1 WHERE id = ?2",
            params![scrubbed, id.0],
        )
        .map_err(|err| map_sqlite_err(err, "pending_request"))?;
    }
    Ok(())
}

impl StorageHandle {
    /// Persists a new pending approval or question request (default ID prefix `req_<uuid>`).
    pub async fn create_pending_request(
        &self,
        input: NewPendingRequest,
    ) -> Result<PendingRequestRecord, StorageError> {
        self.run(move |conn| create_pending_request_conn(conn, input))
            .await
    }

    /// Fetches a pending request record by ID.
    pub async fn get_pending_request(
        &self,
        id: RequestId,
    ) -> Result<Option<PendingRequestRecord>, StorageError> {
        self.run(move |conn| get_pending_request_conn(conn, &id))
            .await
    }

    /// Lists pending requests, optionally filtered by `thread_id` and/or `status`.
    pub async fn list_pending_requests(
        &self,
        thread_id: Option<ThreadId>,
        status: Option<PendingRequestStatus>,
    ) -> Result<Vec<PendingRequestRecord>, StorageError> {
        self.run(move |conn| list_pending_requests_conn(conn, thread_id.as_ref(), status))
            .await
    }

    /// Counts all currently `pending` approval and question requests (for `host.status`).
    pub async fn count_pending_requests(&self) -> Result<u32, StorageError> {
        self.run(|conn| count_pending_requests_conn(conn)).await
    }

    /// Counts currently `pending` approval and question requests visible to Mobile peers,
    /// excluding Desktop-only `bot-channel` threads.
    pub async fn count_pending_requests_excluding_bot_channels(&self) -> Result<u32, StorageError> {
        self.run(|conn| count_pending_requests_excluding_bot_channels_conn(conn))
            .await
    }

    /// Atomically resolves a pending request, distinguishing `Applied`, `AlreadyHandled`, and `Expired`.
    pub async fn resolve_pending_request(
        &self,
        id: RequestId,
        resolution: Value,
    ) -> Result<ResolveRequestOutcome, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome = resolve_pending_request_in_tx(&tx, &id, resolution)?;
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// Scrubs private option lists (e.g. host Chrome tab titles/URLs) from a persisted question
    /// request's `payload_json` once the picker has been answered or expired.
    pub async fn scrub_pending_request_question_options(
        &self,
        id: RequestId,
    ) -> Result<(), StorageError> {
        self.run(move |conn| {
            let Some(record) = get_pending_request_conn(conn, &id)? else {
                return Ok(());
            };
            if record.kind != PendingRequestKind::Question {
                return Ok(());
            }
            let target = record
                .payload
                .get("questions")
                .cloned()
                .unwrap_or(record.payload);
            let Ok(mut questions) = serde_json::from_value::<Vec<QuestionItem>>(target) else {
                return Ok(());
            };
            for q in &mut questions {
                q.options.clear();
            }
            let scrubbed = serde_json::to_string(&json!({ "questions": questions }))?;
            conn.execute(
                "UPDATE pending_requests SET payload_json = ?1 WHERE id = ?2",
                params![scrubbed, id.0],
            )
            .map_err(|err| map_sqlite_err(err, "pending_request"))?;
            Ok(())
        })
        .await
    }
}
