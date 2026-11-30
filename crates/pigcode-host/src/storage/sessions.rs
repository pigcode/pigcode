//! Persistence operations for `agent_sessions` and `thread_handoffs` tables.

use pigcode_protocol::{RunId, ThreadId};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{StorageError, StorageHandle, i64_to_u64, map_sqlite_err, now_utc_iso8601, u64_to_i64};

// ---------------------------------------------------------------------------
// Table 8: agent_sessions
// ---------------------------------------------------------------------------

/// Lifecycle state of a native agent CLI session mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentSessionStatus {
    Active,
    Parked,
    Orphaned,
    Stopped,
}

impl AgentSessionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Parked => "parked",
            Self::Orphaned => "orphaned",
            Self::Stopped => "stopped",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "active" => Ok(Self::Active),
            "parked" => Ok(Self::Parked),
            "orphaned" => Ok(Self::Orphaned),
            "stopped" => Ok(Self::Stopped),
            other => Err(StorageError::DataCorruption(format!(
                "unknown agent_sessions.status value: {other}"
            ))),
        }
    }
}

/// Persisted native agent session row (`agent_sessions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSessionRecord {
    pub id: String,
    pub thread_id: ThreadId,
    pub agent_id: String,
    pub instance_id: Option<String>,
    pub native_session_id: Option<String>,
    pub cwd: String,
    pub status: AgentSessionStatus,
    pub created_at: String,
    pub stopped_at: Option<String>,
}

/// Input payload for creating an `agent_sessions` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentSession {
    pub id: Option<String>,
    pub thread_id: ThreadId,
    pub agent_id: String,
    pub instance_id: Option<String>,
    pub native_session_id: Option<String>,
    pub cwd: String,
    pub status: AgentSessionStatus,
    pub created_at: Option<String>,
}

fn row_to_agent_session(row: &Row<'_>) -> Result<AgentSessionRecord, StorageError> {
    let status_raw: String = row.get(6)?;
    Ok(AgentSessionRecord {
        id: row.get(0)?,
        thread_id: ThreadId(row.get(1)?),
        agent_id: row.get(2)?,
        instance_id: row.get(3)?,
        native_session_id: row.get(4)?,
        cwd: row.get(5)?,
        status: AgentSessionStatus::parse(&status_raw)?,
        created_at: row.get(7)?,
        stopped_at: row.get(8)?,
    })
}

pub(crate) fn create_agent_session_conn(
    conn: &Connection,
    input: NewAgentSession,
) -> Result<AgentSessionRecord, StorageError> {
    if input.agent_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "agent_session agent_id must not be empty".to_owned(),
        ));
    }
    if input.cwd.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "agent_session cwd must not be empty".to_owned(),
        ));
    }

    let id = input
        .id
        .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4()));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    let stopped_at = (input.status == AgentSessionStatus::Stopped).then(|| created_at.clone());

    conn.execute(
        "INSERT INTO agent_sessions (
            id, thread_id, agent_id, instance_id, native_session_id,
            cwd, status, created_at, stopped_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            input.thread_id.0,
            input.agent_id,
            input.instance_id,
            input.native_session_id,
            input.cwd,
            input.status.as_str(),
            created_at,
            stopped_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "agent_session"))?;

    Ok(AgentSessionRecord {
        id,
        thread_id: input.thread_id,
        agent_id: input.agent_id,
        instance_id: input.instance_id,
        native_session_id: input.native_session_id,
        cwd: input.cwd,
        status: input.status,
        created_at,
        stopped_at,
    })
}

pub(crate) fn get_agent_session_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<AgentSessionRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_id, instance_id, native_session_id,
                cwd, status, created_at, stopped_at
         FROM agent_sessions
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_agent_session(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn find_resumable_agent_session_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    agent_id: &str,
    instance_id: Option<&str>,
) -> Result<Option<AgentSessionRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_id, instance_id, native_session_id,
                cwd, status, created_at, stopped_at
         FROM agent_sessions
         WHERE thread_id = ?1
           AND agent_id = ?2
           AND instance_id IS ?3
           AND status IN ('active', 'parked', 'orphaned')
         ORDER BY created_at DESC, rowid DESC
         LIMIT 1",
    )?;
    let mut rows = stmt.query(params![thread_id.0, agent_id, instance_id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_agent_session(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_agent_sessions_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Vec<AgentSessionRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, agent_id, instance_id, native_session_id,
                cwd, status, created_at, stopped_at
         FROM agent_sessions
         WHERE thread_id = ?1
         ORDER BY created_at ASC, rowid ASC",
    )?;
    let mut rows = stmt.query(params![thread_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_agent_session(row)?);
    }
    Ok(out)
}

pub(crate) fn update_agent_session_native_id_conn(
    conn: &Connection,
    id: &str,
    native_session_id: String,
) -> Result<AgentSessionRecord, StorageError> {
    let affected = conn
        .execute(
            "UPDATE agent_sessions SET native_session_id = ?1 WHERE id = ?2",
            params![native_session_id, id],
        )
        .map_err(|err| map_sqlite_err(err, "agent_session"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "agent_session",
            id: id.to_owned(),
        });
    }
    get_agent_session_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "agent_session",
        id: id.to_owned(),
    })
}

pub(crate) fn update_agent_session_status_conn(
    conn: &Connection,
    id: &str,
    status: AgentSessionStatus,
) -> Result<AgentSessionRecord, StorageError> {
    let stopped_at = (status == AgentSessionStatus::Stopped).then(now_utc_iso8601);
    let affected = if let Some(ts) = stopped_at {
        conn.execute(
            "UPDATE agent_sessions
             SET status = ?1, stopped_at = COALESCE(stopped_at, ?2)
             WHERE id = ?3",
            params![status.as_str(), ts, id],
        )
    } else {
        conn.execute(
            "UPDATE agent_sessions SET status = ?1 WHERE id = ?2",
            params![status.as_str(), id],
        )
    }
    .map_err(|err| map_sqlite_err(err, "agent_session"))?;

    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "agent_session",
            id: id.to_owned(),
        });
    }
    get_agent_session_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "agent_session",
        id: id.to_owned(),
    })
}

// ---------------------------------------------------------------------------
// Table 7: thread_handoffs
// ---------------------------------------------------------------------------

/// Strategy recorded in `thread_handoffs.strategy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffStrategy {
    Switch,
    SwitchDelta,
    FreshSession,
    SubagentBrief,
    ThreadReference,
}

impl HandoffStrategy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::SwitchDelta => "switch_delta",
            Self::FreshSession => "fresh_session",
            Self::SubagentBrief => "subagent_brief",
            Self::ThreadReference => "thread_reference",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "switch" => Ok(Self::Switch),
            "switch_delta" => Ok(Self::SwitchDelta),
            "fresh_session" => Ok(Self::FreshSession),
            "subagent_brief" => Ok(Self::SubagentBrief),
            "thread_reference" => Ok(Self::ThreadReference),
            other => Err(StorageError::DataCorruption(format!(
                "unknown thread_handoffs.strategy value: {other}"
            ))),
        }
    }
}

/// Delivery lifecycle state recorded in `thread_handoffs.delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffDelivery {
    Pending,
    Inline,
    Injected,
    Superseded,
}

impl HandoffDelivery {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Inline => "inline",
            Self::Injected => "injected",
            Self::Superseded => "superseded",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "inline" => Ok(Self::Inline),
            "injected" => Ok(Self::Injected),
            "superseded" => Ok(Self::Superseded),
            other => Err(StorageError::DataCorruption(format!(
                "unknown thread_handoffs.delivery value: {other}"
            ))),
        }
    }
}

/// Persisted cross-agent / cross-thread handoff record (`thread_handoffs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHandoffRecord {
    pub id: String,
    pub thread_id: ThreadId,
    pub strategy: HandoffStrategy,
    pub from_instance_ids: Vec<String>,
    pub to_instance_id: Option<String>,
    pub covered_from: Option<i64>,
    pub covered_to: Option<i64>,
    pub selected_item_ids: Vec<String>,
    pub omitted_count: u64,
    pub text: String,
    pub delivery: HandoffDelivery,
    pub target_run_id: Option<RunId>,
    pub created_at: String,
    pub updated_at: String,
}

/// Input payload for creating a `thread_handoffs` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThreadHandoff {
    pub id: Option<String>,
    pub thread_id: ThreadId,
    pub strategy: HandoffStrategy,
    pub from_instance_ids: Vec<String>,
    pub to_instance_id: Option<String>,
    pub covered_from: Option<i64>,
    pub covered_to: Option<i64>,
    pub selected_item_ids: Vec<String>,
    pub omitted_count: u64,
    pub text: String,
    pub delivery: HandoffDelivery,
    pub target_run_id: Option<RunId>,
    pub created_at: Option<String>,
}

fn row_to_handoff(row: &Row<'_>) -> Result<ThreadHandoffRecord, StorageError> {
    let strategy_raw: String = row.get(2)?;
    let from_ids_raw: String = row.get(3)?;
    let selected_ids_raw: String = row.get(7)?;
    let omitted_raw: i64 = row.get(8)?;
    let delivery_raw: String = row.get(10)?;

    Ok(ThreadHandoffRecord {
        id: row.get(0)?,
        thread_id: ThreadId(row.get(1)?),
        strategy: HandoffStrategy::parse(&strategy_raw)?,
        from_instance_ids: serde_json::from_str(&from_ids_raw)?,
        to_instance_id: row.get(4)?,
        covered_from: row.get(5)?,
        covered_to: row.get(6)?,
        selected_item_ids: serde_json::from_str(&selected_ids_raw)?,
        omitted_count: i64_to_u64(omitted_raw, "thread_handoffs.omitted_count")?,
        text: row.get(9)?,
        delivery: HandoffDelivery::parse(&delivery_raw)?,
        target_run_id: row.get::<_, Option<String>>(11)?.map(RunId),
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

pub(crate) fn create_thread_handoff_conn(
    conn: &Connection,
    input: NewThreadHandoff,
) -> Result<ThreadHandoffRecord, StorageError> {
    let id = input
        .id
        .unwrap_or_else(|| format!("hoff_{}", Uuid::new_v4()));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    let from_json = serde_json::to_string(&input.from_instance_ids)?;
    let selected_json = serde_json::to_string(&input.selected_item_ids)?;
    let omitted_i64 = u64_to_i64(input.omitted_count, "thread_handoffs.omitted_count")?;

    conn.execute(
        "INSERT INTO thread_handoffs (
            id, thread_id, strategy, from_instance_ids, to_instance_id,
            covered_from, covered_to, selected_item_ids, omitted_count,
            text, delivery, target_run_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13)",
        params![
            id,
            input.thread_id.0,
            input.strategy.as_str(),
            from_json,
            input.to_instance_id,
            input.covered_from,
            input.covered_to,
            selected_json,
            omitted_i64,
            input.text,
            input.delivery.as_str(),
            input.target_run_id.as_ref().map(|r| r.0.as_str()),
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread_handoff"))?;

    Ok(ThreadHandoffRecord {
        id,
        thread_id: input.thread_id,
        strategy: input.strategy,
        from_instance_ids: input.from_instance_ids,
        to_instance_id: input.to_instance_id,
        covered_from: input.covered_from,
        covered_to: input.covered_to,
        selected_item_ids: input.selected_item_ids,
        omitted_count: input.omitted_count,
        text: input.text,
        delivery: input.delivery,
        target_run_id: input.target_run_id,
        created_at: created_at.clone(),
        updated_at: created_at,
    })
}

pub(crate) fn get_thread_handoff_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<ThreadHandoffRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, thread_id, strategy, from_instance_ids, to_instance_id,
                covered_from, covered_to, selected_item_ids, omitted_count,
                text, delivery, target_run_id, created_at, updated_at
         FROM thread_handoffs
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![id])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_handoff(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_thread_handoffs_conn(
    conn: &Connection,
    thread_id: &ThreadId,
    delivery: Option<HandoffDelivery>,
) -> Result<Vec<ThreadHandoffRecord>, StorageError> {
    let mut out = Vec::new();
    match delivery {
        Some(del) => {
            let mut stmt = conn.prepare(
                "SELECT id, thread_id, strategy, from_instance_ids, to_instance_id,
                        covered_from, covered_to, selected_item_ids, omitted_count,
                        text, delivery, target_run_id, created_at, updated_at
                 FROM thread_handoffs
                 WHERE thread_id = ?1 AND delivery = ?2
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let mut rows = stmt.query(params![thread_id.0, del.as_str()])?;
            while let Some(row) = rows.next()? {
                out.push(row_to_handoff(row)?);
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT id, thread_id, strategy, from_instance_ids, to_instance_id,
                        covered_from, covered_to, selected_item_ids, omitted_count,
                        text, delivery, target_run_id, created_at, updated_at
                 FROM thread_handoffs
                 WHERE thread_id = ?1
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let mut rows = stmt.query(params![thread_id.0])?;
            while let Some(row) = rows.next()? {
                out.push(row_to_handoff(row)?);
            }
        }
    }
    Ok(out)
}

pub(crate) fn update_thread_handoff_delivery_conn(
    conn: &Connection,
    id: &str,
    delivery: HandoffDelivery,
    target_run_id: Option<&RunId>,
) -> Result<ThreadHandoffRecord, StorageError> {
    let now = now_utc_iso8601();
    let affected = conn
        .execute(
            "UPDATE thread_handoffs
             SET delivery = ?1,
                 target_run_id = COALESCE(?2, target_run_id),
                 updated_at = ?3
             WHERE id = ?4",
            params![
                delivery.as_str(),
                target_run_id.map(|r| r.0.as_str()),
                now,
                id
            ],
        )
        .map_err(|err| map_sqlite_err(err, "thread_handoff"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "thread_handoff",
            id: id.to_owned(),
        });
    }
    get_thread_handoff_conn(conn, id)?.ok_or_else(|| StorageError::NotFound {
        entity: "thread_handoff",
        id: id.to_owned(),
    })
}

pub(crate) fn supersede_pending_handoffs_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<u64, StorageError> {
    let now = now_utc_iso8601();
    let affected = conn
        .execute(
            "UPDATE thread_handoffs
             SET delivery = 'superseded', updated_at = ?1
             WHERE thread_id = ?2 AND delivery = 'pending'",
            params![now, thread_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "thread_handoff"))?;
    Ok(affected as u64)
}

impl StorageHandle {
    /// Creates a new native agent session record.
    pub async fn create_agent_session(
        &self,
        input: NewAgentSession,
    ) -> Result<AgentSessionRecord, StorageError> {
        self.run(move |conn| create_agent_session_conn(conn, input))
            .await
    }

    /// Fetches a native agent session by ID.
    pub async fn get_agent_session(
        &self,
        id: String,
    ) -> Result<Option<AgentSessionRecord>, StorageError> {
        self.run(move |conn| get_agent_session_conn(conn, &id))
            .await
    }

    /// Finds the latest resumable (`active`, `parked`, or `orphaned`) agent session
    /// matching `(thread_id, agent_id, instance_id)`.
    pub async fn find_resumable_agent_session(
        &self,
        thread_id: ThreadId,
        agent_id: String,
        instance_id: Option<String>,
    ) -> Result<Option<AgentSessionRecord>, StorageError> {
        self.run(move |conn| {
            find_resumable_agent_session_conn(conn, &thread_id, &agent_id, instance_id.as_deref())
        })
        .await
    }

    /// Lists all native agent sessions associated with a thread.
    pub async fn list_agent_sessions(
        &self,
        thread_id: ThreadId,
    ) -> Result<Vec<AgentSessionRecord>, StorageError> {
        self.run(move |conn| list_agent_sessions_conn(conn, &thread_id))
            .await
    }

    /// Records or updates the native CLI session ID (e.g. Claude `--resume` session ID).
    pub async fn update_agent_session_native_id(
        &self,
        id: String,
        native_session_id: String,
    ) -> Result<AgentSessionRecord, StorageError> {
        self.run(move |conn| update_agent_session_native_id_conn(conn, &id, native_session_id))
            .await
    }

    /// Transitions an agent session status (preserving `native_session_id` across `parked`/`orphaned`).
    pub async fn update_agent_session_status(
        &self,
        id: String,
        status: AgentSessionStatus,
    ) -> Result<AgentSessionRecord, StorageError> {
        self.run(move |conn| update_agent_session_status_conn(conn, &id, status))
            .await
    }

    /// Creates a new cross-agent / cross-thread handoff record (`thread_handoffs`).
    pub async fn create_thread_handoff(
        &self,
        input: NewThreadHandoff,
    ) -> Result<ThreadHandoffRecord, StorageError> {
        self.run(move |conn| create_thread_handoff_conn(conn, input))
            .await
    }

    /// Fetches a thread handoff record by ID.
    pub async fn get_thread_handoff(
        &self,
        id: String,
    ) -> Result<Option<ThreadHandoffRecord>, StorageError> {
        self.run(move |conn| get_thread_handoff_conn(conn, &id))
            .await
    }

    /// Lists handoff records for a thread, optionally filtered by `delivery` state.
    pub async fn list_thread_handoffs(
        &self,
        thread_id: ThreadId,
        delivery: Option<HandoffDelivery>,
    ) -> Result<Vec<ThreadHandoffRecord>, StorageError> {
        self.run(move |conn| list_thread_handoffs_conn(conn, &thread_id, delivery))
            .await
    }

    /// Updates a handoff record's delivery status and optional `target_run_id`.
    pub async fn update_thread_handoff_delivery(
        &self,
        id: String,
        delivery: HandoffDelivery,
        target_run_id: Option<RunId>,
    ) -> Result<ThreadHandoffRecord, StorageError> {
        self.run(move |conn| {
            update_thread_handoff_delivery_conn(conn, &id, delivery, target_run_id.as_ref())
        })
        .await
    }

    /// Marks all `pending` handoffs for a thread as `superseded`.
    pub async fn supersede_pending_handoffs(
        &self,
        thread_id: ThreadId,
    ) -> Result<u64, StorageError> {
        self.run(move |conn| supersede_pending_handoffs_conn(conn, &thread_id))
            .await
    }
}
