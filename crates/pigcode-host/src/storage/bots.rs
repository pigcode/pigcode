//! Additive SQLite v1 schema hook (`PRAGMA user_version = 1`) and persistence layer for Pigcode Bots.
//!
//! All Bot DDL is strictly additive (`CREATE TABLE IF NOT EXISTS`, `CREATE INDEX IF NOT EXISTS`,
//! and idempotent `ALTER TABLE ... ADD COLUMN` via [`ensure_columns_exist`]) so existing v1
//! databases upgrade transparently without bumping `CURRENT_SCHEMA_VERSION`.

use chrono::{DateTime, SecondsFormat, Utc};
use pigcode_protocol::{
    BotAvatarConfig, BotBackupModel, BotCodeWorktreeMode, BotDetail, BotExternalActionPolicy,
    BotId, BotItemId, BotItemQuestion, BotItemStatus, BotItemSummary, BotMemoryMode,
    BotNotifyPolicy, BotPermissionLevel, BotRoutineId, BotRoutineMissedPolicy, BotRoutineRunId,
    BotRoutineRunStatus, BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineSummary,
    BotRoutineTriggerKind, BotSummary, BotTaskState, BotTaskSummary, BotThreadKind,
    BotUnattendedPolicy, HostId, InitiatorKind, PermissionMode, ProjectId, RunId, SkillRef,
    ThreadId, WorktreeId,
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::db::{AdditiveSchemaHook, ensure_columns_exist, ensure_table_ddl};
use super::items::ThreadItemKind;
use super::{
    StorageError, StorageHandle, bool_to_i64, i64_to_bool, i64_to_u64, map_sqlite_err,
    now_utc_iso8601, permission_mode_to_str, u64_to_i64,
};

/// Built-in additive SQLite v1 schema hook for Pigcode Bots.
pub const BOTS_ADDITIVE_SCHEMA_HOOK: AdditiveSchemaHook = AdditiveSchemaHook {
    name: "bots",
    apply: ensure_bots_schema,
};

/// Default page limit for bot routine run history and audit event listings.
pub const DEFAULT_BOT_LOG_LIMIT: u32 = 50;

/// Maximum page limit for bot routine run history, due routines, outbox claims, and audit logs.
pub const MAX_BOT_LOG_LIMIT: u32 = 500;

/// Maximum number of message rows scanned in a single bounded [`StorageHandle::search_bot_thread_messages`] query.
pub const MAX_BOT_HISTORY_SCAN_ROWS: u32 = 2_000;

/// Maximum character length for hydrated single-line `BotSummary::last_preview`.
const MAX_BOT_PREVIEW_CHARS: usize = 160;

const PROJECTS_BOT_COLUMNS: &[(&str, &str)] = &[("is_bot_home", "INTEGER NOT NULL DEFAULT 0")];

const THREADS_BOT_COLUMNS: &[(&str, &str)] = &[
    ("bot_id", "TEXT"),
    ("thread_kind", "TEXT NOT NULL DEFAULT 'user'"),
    ("task_state", "TEXT"),
    ("task_hold_reason", "TEXT"),
    ("routine_id", "TEXT"),
    ("silent_unread", "INTEGER NOT NULL DEFAULT 0"),
    ("is_archived_topic", "INTEGER NOT NULL DEFAULT 0"),
    ("bot_topic_started", "INTEGER NOT NULL DEFAULT 0"),
];

const RUNS_BOT_COLUMNS: &[(&str, &str)] = &[
    ("initiator_kind", "TEXT NOT NULL DEFAULT 'person'"),
    ("initiator_ref", "TEXT"),
    ("root_run_id", "TEXT"),
    ("handoff_depth", "INTEGER NOT NULL DEFAULT 0"),
];

/// Additive DDL for the `bots` table.
pub const BOTS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bots (
    id                      TEXT PRIMARY KEY,
    slug                    TEXT NOT NULL UNIQUE,
    name                    TEXT NOT NULL,
    title                   TEXT NOT NULL DEFAULT '',
    description             TEXT NOT NULL DEFAULT '',
    avatar_json             TEXT NOT NULL DEFAULT '{}',
    default_agent_id        TEXT NOT NULL,
    default_instance_id     TEXT,
    default_model_id        TEXT,
    default_effort          TEXT,
    backup_models_json      TEXT NOT NULL DEFAULT '[]',
    home_project_id         TEXT REFERENCES projects(id),
    home_thread_id          TEXT REFERENCES threads(id),
    linked_project_ids_json TEXT NOT NULL DEFAULT '[]',
    excluded_folders_json   TEXT NOT NULL DEFAULT '[]',
    permission_level        TEXT NOT NULL DEFAULT 'workspace'
                            CHECK (permission_level IN ('workspace', 'ask', 'full')),
    external_action_policy  TEXT NOT NULL DEFAULT 'ask'
                            CHECK (external_action_policy IN ('ask', 'auto')),
    unattended_policy       TEXT NOT NULL DEFAULT 'park-needs-you'
                            CHECK (unattended_policy IN ('park-needs-you', 'fail-closed', 'auto')),
    code_task_worktree_mode TEXT NOT NULL DEFAULT 'auto'
                            CHECK (code_task_worktree_mode IN ('auto', 'shared')),
    max_concurrent_tasks    INTEGER NOT NULL DEFAULT 4,
    memory_mode             TEXT NOT NULL DEFAULT 'auto'
                            CHECK (memory_mode IN ('auto', 'review', 'off')),
    tool_grants_json        TEXT NOT NULL DEFAULT '{}',
    notify_policy_json      TEXT NOT NULL DEFAULT '{}',
    paused                  INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1)),
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL,
    archived_at             TEXT
);
"#;

/// Additive DDL for the `bot_items` table and index.
pub const BOT_ITEMS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_items (
    id            TEXT PRIMARY KEY,
    bot_id        TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    number        INTEGER NOT NULL,
    title         TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    status        TEXT NOT NULL CHECK (status IN (
                      'planned', 'working', 'waiting', 'needs-you', 'done', 'canceled'
                  )),
    source        TEXT NOT NULL DEFAULT 'app',
    thread_id     TEXT REFERENCES threads(id) ON DELETE SET NULL,
    question_json TEXT,
    wait_reason   TEXT,
    close_note    TEXT,
    snoozed_until TEXT,
    version       INTEGER NOT NULL DEFAULT 1,
    created_at    TEXT NOT NULL,
    updated_at    TEXT NOT NULL,
    closed_at     TEXT,
    UNIQUE(bot_id, number)
);
CREATE INDEX IF NOT EXISTS idx_bot_items_needs_you
    ON bot_items(bot_id, status, snoozed_until);
"#;

/// Additive DDL for the `bot_item_events` transactional outbox table and partial index.
pub const BOT_ITEM_EVENTS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_item_events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id      TEXT NOT NULL REFERENCES bot_items(id) ON DELETE CASCADE,
    kind         TEXT NOT NULL,
    actor        TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    outbox_state TEXT NOT NULL DEFAULT 'none' CHECK (outbox_state IN ('none', 'owed', 'sent')),
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_item_events_outbox
    ON bot_item_events(outbox_state) WHERE outbox_state = 'owed';
CREATE INDEX IF NOT EXISTS idx_bot_item_events_item
    ON bot_item_events(item_id);
"#;

/// Additive DDL for the `bot_routines` table and due-scan index.
pub const BOT_ROUTINES_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_routines (
    id                   TEXT PRIMARY KEY,
    bot_id               TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    name                 TEXT NOT NULL,
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_by           TEXT NOT NULL DEFAULT 'owner' CHECK (created_by IN ('owner', 'bot')),
    trigger_kind         TEXT NOT NULL CHECK (trigger_kind IN ('cron', 'interval', 'once', 'event')),
    schedule_spec        TEXT,
    timezone             TEXT NOT NULL DEFAULT 'UTC',
    event_filter_json    TEXT,
    precheck_cmd         TEXT,
    session_mode         TEXT NOT NULL DEFAULT 'isolated'
                         CHECK (session_mode IN ('isolated', 'reuse-side-thread', 'bot-home')),
    routine_thread_id    TEXT REFERENCES threads(id) ON DELETE SET NULL,
    target_project_id    TEXT REFERENCES projects(id) ON DELETE SET NULL,
    unattended_override  TEXT CHECK (
                             unattended_override IS NULL
                             OR unattended_override IN ('park-needs-you', 'fail-closed', 'auto')
                         ),
    agent_id             TEXT,
    instance_id          TEXT,
    model_id             TEXT,
    effort               TEXT,
    prompt               TEXT NOT NULL,
    skill_refs_json      TEXT NOT NULL DEFAULT '[]',
    missed_run_policy    TEXT NOT NULL DEFAULT 'skip'
                         CHECK (missed_run_policy IN ('skip', 'run-once-within-grace')),
    grace_secs           INTEGER NOT NULL DEFAULT 600,
    pending_slot         TEXT,
    next_run_at          TEXT,
    quota_hold_until     TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0,
    auto_paused_reason   TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_routines_due
    ON bot_routines(enabled, next_run_at);
CREATE INDEX IF NOT EXISTS idx_bot_routines_bot
    ON bot_routines(bot_id);
"#;

/// Additive per-routine model override columns appended to existing v1 `bot_routines` tables.
pub const BOT_ROUTINES_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("agent_id", "TEXT"),
    ("instance_id", "TEXT"),
    ("model_id", "TEXT"),
    ("effort", "TEXT"),
];

/// Additive DDL for the `bot_routine_runs` at-most-once execution ledger table and index.
pub const BOT_ROUTINE_RUNS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_routine_runs (
    id                TEXT PRIMARY KEY,
    routine_id        TEXT NOT NULL REFERENCES bot_routines(id) ON DELETE CASCADE,
    scheduled_instant TEXT NOT NULL,
    run_id            TEXT REFERENCES runs(id) ON DELETE SET NULL,
    status            TEXT NOT NULL CHECK (status IN (
                          'skipped-precheck', 'skipped-quota', 'skipped-estop',
                          'running', 'quiet-ok', 'notified', 'failed'
                      )),
    summary           TEXT,
    started_at        TEXT NOT NULL,
    finished_at       TEXT,
    UNIQUE(routine_id, scheduled_instant)
);
CREATE INDEX IF NOT EXISTS idx_bot_routine_runs_routine
    ON bot_routine_runs(routine_id, started_at DESC);
"#;

/// Additive DDL for the `bot_audit_events` table and index.
pub const BOT_AUDIT_EVENTS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_audit_events (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    bot_id         TEXT NOT NULL,
    run_id         TEXT,
    initiator_kind TEXT NOT NULL CHECK (initiator_kind IN (
                       'person', 'routine', 'channel', 'handoff', 'system'
                   )),
    initiator_ref  TEXT,
    tool_name      TEXT NOT NULL,
    target_summary TEXT,
    decision       TEXT NOT NULL CHECK (decision IN ('allow', 'ask', 'deny')),
    reason         TEXT,
    created_at     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_audit_bot_time
    ON bot_audit_events(bot_id, created_at DESC);
"#;

/// Idempotently applies all Bot additive columns, tables, and indexes without modifying
/// `PRAGMA user_version`.
pub fn ensure_bots_schema(conn: &mut Connection) -> Result<(), StorageError> {
    let _ = ensure_columns_exist(conn, "projects", PROJECTS_BOT_COLUMNS)?;
    let _ = ensure_columns_exist(conn, "threads", THREADS_BOT_COLUMNS)?;
    // Idempotent backfill for pre-upgrade archived Bot main topics (P2-1):
    // Before `is_archived_topic` existed, rotating a Bot's main topic kept its `th_bot_*` ID
    // (distinct from side tasks `th_btask_*`) and real/inferred title while flipping
    // `thread_kind = 'bot_task'` + `archived_at` with NULL parent/routine/worktree.
    conn.execute(
        "UPDATE threads
         SET is_archived_topic = 1
         WHERE bot_id IS NOT NULL
           AND COALESCE(is_archived_topic, 0) = 0
           AND archived_at IS NOT NULL
           AND thread_kind = 'bot-side-task'
           AND parent_thread_id IS NULL
           AND routine_id IS NULL
           AND worktree_id IS NULL
           AND (id LIKE 'th_bot_%' OR title LIKE '历史话题 · %')",
        [],
    )?;
    let _ = ensure_columns_exist(conn, "runs", RUNS_BOT_COLUMNS)?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_threads_bot_kind ON threads(bot_id, thread_kind)",
        [],
    )?;

    let _ = ensure_table_ddl(conn, "bots", BOTS_TABLE_SQL)?;
    let _ = ensure_table_ddl(conn, "bot_items", BOT_ITEMS_TABLE_SQL)?;
    let _ = ensure_table_ddl(
        conn,
        "bot_reminders",
        super::bot_reminders::BOT_REMINDERS_SQL,
    )?;
    let _ = ensure_table_ddl(conn, "bot_item_events", BOT_ITEM_EVENTS_TABLE_SQL)?;
    let _ = ensure_table_ddl(
        conn,
        "bot_action_approvals",
        super::bot_approvals::BOT_ACTION_APPROVALS_SQL,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_action_approvals",
        super::bot_approvals::BOT_ACTION_APPROVALS_EXTRA_COLUMNS,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_side_task_queue",
        super::bot_task_queue::BOT_SIDE_TASK_QUEUE_SQL,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_learning_proposals",
        super::bot_learning::BOT_LEARNING_SQL,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_connectors",
        super::bot_connectors::BOT_CONNECTORS_SQL,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_connectors",
        super::bot_connectors::BOT_CONNECTORS_EXTRA_COLUMNS,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_connector_events",
        super::bot_connectors::BOT_CONNECTOR_EVENTS_EXTRA_COLUMNS,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_connector_pending_deliveries",
        super::bot_connectors::BOT_CONNECTORS_SQL,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_connector_pending_deliveries",
        super::bot_connectors::BOT_CONNECTOR_PENDING_DELIVERIES_EXTRA_COLUMNS,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_connector_pairing_requests",
        super::bot_connectors::BOT_CONNECTORS_PAIRING_SQL,
    )?;
    let _ = ensure_table_ddl(
        conn,
        "bot_connector_pairing_failures",
        super::bot_connectors::BOT_CONNECTORS_PAIRING_SQL,
    )?;
    let _ = ensure_table_ddl(conn, "bot_channels", super::bot_channels::BOT_CHANNELS_SQL)?;
    let _ = ensure_table_ddl(
        conn,
        "bot_channel_dispatches",
        super::bot_channels::BOT_CHANNEL_DISPATCHES_SQL,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_channel_dispatches",
        super::bot_channels::BOT_CHANNEL_DISPATCHES_EXTRA_COLUMNS,
    )?;
    let _ = ensure_columns_exist(
        conn,
        "bot_channel_members",
        super::bot_channels::BOT_CHANNEL_MEMBERS_EXTRA_COLUMNS,
    )?;
    let _ = ensure_table_ddl(conn, "bot_routines", BOT_ROUTINES_TABLE_SQL)?;
    let _ = ensure_columns_exist(conn, "bot_routines", BOT_ROUTINES_EXTRA_COLUMNS)?;
    let _ = ensure_table_ddl(conn, "bot_routine_runs", BOT_ROUTINE_RUNS_TABLE_SQL)?;
    let _ = ensure_table_ddl(conn, "bot_audit_events", BOT_AUDIT_EVENTS_TABLE_SQL)?;

    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_bot_item_events_item ON bot_item_events(item_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_bot_routines_bot ON bot_routines(bot_id)",
        [],
    )?;
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_bot_connector_events_inbound_run
         ON bot_connector_events(run_id)
         WHERE direction = 'inbound' AND dispatched_at IS NULL",
        [],
    )?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Enum & Primitive Conversion Helpers
// ---------------------------------------------------------------------------

fn canonicalize_rfc3339_utc(raw: &str, field: &'static str) -> Result<String, StorageError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StorageError::InvalidInput(format!(
            "{field} must be a non-empty RFC3339 timestamp"
        )));
    }
    let parsed = DateTime::parse_from_rfc3339(trimmed).map_err(|err| {
        StorageError::InvalidInput(format!("invalid RFC3339 timestamp for {field}: {err}"))
    })?;
    Ok(parsed
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn canonicalize_optional_rfc3339_utc(
    raw: Option<&str>,
    field: &'static str,
) -> Result<Option<String>, StorageError> {
    raw.map(|value| canonicalize_rfc3339_utc(value, field))
        .transpose()
}

fn canonicalize_routine_slot(raw: &str) -> Result<String, StorageError> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("manual:") {
        if rest.trim().is_empty() {
            return Err(StorageError::InvalidInput(
                "manual routine slot key must not be empty after 'manual:'".to_owned(),
            ));
        }
        return Ok(trimmed.to_owned());
    }
    canonicalize_rfc3339_utc(trimmed, "scheduled_instant")
}

fn i64_to_u32(value: i64, field: &'static str) -> Result<u32, StorageError> {
    u32::try_from(value)
        .map_err(|_| StorageError::DataCorruption(format!("invalid u32 {field} value: {value}")))
}

fn i64_to_u8(value: i64, field: &'static str) -> Result<u8, StorageError> {
    u8::try_from(value)
        .map_err(|_| StorageError::DataCorruption(format!("invalid u8 {field} value: {value}")))
}

const fn permission_level_to_str(level: BotPermissionLevel) -> &'static str {
    match level {
        BotPermissionLevel::Workspace => "workspace",
        BotPermissionLevel::Ask => "ask",
        BotPermissionLevel::Full => "full",
    }
}

fn permission_level_from_str(raw: &str) -> Result<BotPermissionLevel, StorageError> {
    match raw {
        "workspace" => Ok(BotPermissionLevel::Workspace),
        "ask" => Ok(BotPermissionLevel::Ask),
        "full" => Ok(BotPermissionLevel::Full),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bots.permission_level value: {other}"
        ))),
    }
}

pub(crate) const fn permission_level_to_thread_mode(level: BotPermissionLevel) -> PermissionMode {
    match level {
        BotPermissionLevel::Ask => PermissionMode::ApprovalRequired,
        BotPermissionLevel::Workspace => PermissionMode::AutoAcceptEdits,
        BotPermissionLevel::Full => PermissionMode::FullAccess,
    }
}

const fn external_action_policy_to_str(policy: BotExternalActionPolicy) -> &'static str {
    match policy {
        BotExternalActionPolicy::Ask => "ask",
        BotExternalActionPolicy::Auto => "auto",
    }
}

fn external_action_policy_from_str(raw: &str) -> Result<BotExternalActionPolicy, StorageError> {
    match raw {
        "ask" => Ok(BotExternalActionPolicy::Ask),
        "auto" => Ok(BotExternalActionPolicy::Auto),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bots.external_action_policy value: {other}"
        ))),
    }
}

const fn unattended_policy_to_str(policy: BotUnattendedPolicy) -> &'static str {
    match policy {
        BotUnattendedPolicy::ParkNeedsYou => "park-needs-you",
        BotUnattendedPolicy::FailClosed => "fail-closed",
        BotUnattendedPolicy::Auto => "auto",
    }
}

fn unattended_policy_from_str(raw: &str) -> Result<BotUnattendedPolicy, StorageError> {
    match raw {
        "park-needs-you" => Ok(BotUnattendedPolicy::ParkNeedsYou),
        "fail-closed" => Ok(BotUnattendedPolicy::FailClosed),
        "auto" => Ok(BotUnattendedPolicy::Auto),
        other => Err(StorageError::DataCorruption(format!(
            "unknown unattended_policy value: {other}"
        ))),
    }
}

const fn code_worktree_mode_to_str(mode: BotCodeWorktreeMode) -> &'static str {
    match mode {
        BotCodeWorktreeMode::Auto => "auto",
        BotCodeWorktreeMode::Shared => "shared",
    }
}

fn code_worktree_mode_from_str(raw: &str) -> Result<BotCodeWorktreeMode, StorageError> {
    match raw {
        "auto" => Ok(BotCodeWorktreeMode::Auto),
        "shared" => Ok(BotCodeWorktreeMode::Shared),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bots.code_task_worktree_mode value: {other}"
        ))),
    }
}

const fn memory_mode_to_str(mode: BotMemoryMode) -> &'static str {
    match mode {
        BotMemoryMode::Auto => "auto",
        BotMemoryMode::Review => "review",
        BotMemoryMode::Off => "off",
    }
}

fn memory_mode_from_str(raw: &str) -> Result<BotMemoryMode, StorageError> {
    match raw {
        "auto" => Ok(BotMemoryMode::Auto),
        "review" => Ok(BotMemoryMode::Review),
        "off" => Ok(BotMemoryMode::Off),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bots.memory_mode value: {other}"
        ))),
    }
}

pub(super) const fn bot_thread_kind_to_str(kind: BotThreadKind) -> &'static str {
    match kind {
        BotThreadKind::User => "user",
        BotThreadKind::BotHome => "bot-home",
        BotThreadKind::BotSideTask => "bot-side-task",
        BotThreadKind::BotRoutine => "bot-routine",
        BotThreadKind::BotChannel => "bot-channel",
    }
}

fn bot_thread_kind_from_str(raw: &str) -> Result<BotThreadKind, StorageError> {
    match raw {
        "user" => Ok(BotThreadKind::User),
        "bot-home" => Ok(BotThreadKind::BotHome),
        "bot-side-task" => Ok(BotThreadKind::BotSideTask),
        "bot-routine" => Ok(BotThreadKind::BotRoutine),
        "bot-channel" => Ok(BotThreadKind::BotChannel),
        other => Err(StorageError::DataCorruption(format!(
            "unknown threads.thread_kind value: {other}"
        ))),
    }
}

pub(super) const fn bot_task_state_to_str(state: BotTaskState) -> &'static str {
    match state {
        BotTaskState::Running => "running",
        BotTaskState::Queued => "queued",
        BotTaskState::Idle => "idle",
        BotTaskState::Archived => "archived",
    }
}

fn bot_task_state_from_str(raw: &str) -> Result<BotTaskState, StorageError> {
    match raw {
        "running" => Ok(BotTaskState::Running),
        "queued" => Ok(BotTaskState::Queued),
        "idle" => Ok(BotTaskState::Idle),
        "archived" => Ok(BotTaskState::Archived),
        other => Err(StorageError::DataCorruption(format!(
            "unknown threads.task_state value: {other}"
        ))),
    }
}

pub(crate) const fn bot_item_status_to_str(status: BotItemStatus) -> &'static str {
    match status {
        BotItemStatus::Planned => "planned",
        BotItemStatus::Working => "working",
        BotItemStatus::Waiting => "waiting",
        BotItemStatus::NeedsYou => "needs-you",
        BotItemStatus::Done => "done",
        BotItemStatus::Canceled => "canceled",
    }
}

fn bot_item_status_from_str(raw: &str) -> Result<BotItemStatus, StorageError> {
    match raw {
        "planned" => Ok(BotItemStatus::Planned),
        "working" => Ok(BotItemStatus::Working),
        "waiting" => Ok(BotItemStatus::Waiting),
        "needs-you" => Ok(BotItemStatus::NeedsYou),
        "done" => Ok(BotItemStatus::Done),
        "canceled" => Ok(BotItemStatus::Canceled),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bot_items.status value: {other}"
        ))),
    }
}

const fn routine_trigger_kind_to_str(kind: BotRoutineTriggerKind) -> &'static str {
    match kind {
        BotRoutineTriggerKind::Cron => "cron",
        BotRoutineTriggerKind::Interval => "interval",
        BotRoutineTriggerKind::Once => "once",
        BotRoutineTriggerKind::Event => "event",
    }
}

fn routine_trigger_kind_from_str(raw: &str) -> Result<BotRoutineTriggerKind, StorageError> {
    match raw {
        "cron" => Ok(BotRoutineTriggerKind::Cron),
        "interval" => Ok(BotRoutineTriggerKind::Interval),
        "once" => Ok(BotRoutineTriggerKind::Once),
        "event" => Ok(BotRoutineTriggerKind::Event),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bot_routines.trigger_kind value: {other}"
        ))),
    }
}

const fn routine_session_mode_to_str(mode: BotRoutineSessionMode) -> &'static str {
    match mode {
        BotRoutineSessionMode::Isolated => "isolated",
        BotRoutineSessionMode::ReuseSideThread => "reuse-side-thread",
        BotRoutineSessionMode::BotHome => "bot-home",
    }
}

fn routine_session_mode_from_str(raw: &str) -> Result<BotRoutineSessionMode, StorageError> {
    match raw {
        "isolated" => Ok(BotRoutineSessionMode::Isolated),
        "reuse-side-thread" => Ok(BotRoutineSessionMode::ReuseSideThread),
        "bot-home" => Ok(BotRoutineSessionMode::BotHome),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bot_routines.session_mode value: {other}"
        ))),
    }
}

const fn routine_missed_policy_to_str(policy: BotRoutineMissedPolicy) -> &'static str {
    match policy {
        BotRoutineMissedPolicy::Skip => "skip",
        BotRoutineMissedPolicy::RunOnceWithinGrace => "run-once-within-grace",
    }
}

fn routine_missed_policy_from_str(raw: &str) -> Result<BotRoutineMissedPolicy, StorageError> {
    match raw {
        "skip" => Ok(BotRoutineMissedPolicy::Skip),
        "run-once-within-grace" => Ok(BotRoutineMissedPolicy::RunOnceWithinGrace),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bot_routines.missed_run_policy value: {other}"
        ))),
    }
}

const fn routine_run_status_to_str(status: BotRoutineRunStatus) -> &'static str {
    match status {
        BotRoutineRunStatus::SkippedPrecheck => "skipped-precheck",
        BotRoutineRunStatus::SkippedQuota => "skipped-quota",
        BotRoutineRunStatus::SkippedEstop => "skipped-estop",
        BotRoutineRunStatus::Running => "running",
        BotRoutineRunStatus::QuietOk => "quiet-ok",
        BotRoutineRunStatus::Notified => "notified",
        BotRoutineRunStatus::Failed => "failed",
    }
}

fn routine_run_status_from_str(raw: &str) -> Result<BotRoutineRunStatus, StorageError> {
    match raw {
        "skipped-precheck" => Ok(BotRoutineRunStatus::SkippedPrecheck),
        "skipped-quota" => Ok(BotRoutineRunStatus::SkippedQuota),
        "skipped-estop" => Ok(BotRoutineRunStatus::SkippedEstop),
        "running" => Ok(BotRoutineRunStatus::Running),
        "quiet-ok" => Ok(BotRoutineRunStatus::QuietOk),
        "notified" => Ok(BotRoutineRunStatus::Notified),
        "failed" => Ok(BotRoutineRunStatus::Failed),
        other => Err(StorageError::DataCorruption(format!(
            "unknown bot_routine_runs.status value: {other}"
        ))),
    }
}

pub(crate) const fn initiator_kind_to_str(kind: InitiatorKind) -> &'static str {
    match kind {
        InitiatorKind::Person => "person",
        InitiatorKind::Routine => "routine",
        InitiatorKind::Channel => "channel",
        InitiatorKind::Handoff => "handoff",
        InitiatorKind::System => "system",
    }
}

pub(crate) fn initiator_kind_from_str(raw: &str) -> Result<InitiatorKind, StorageError> {
    match raw {
        "person" => Ok(InitiatorKind::Person),
        "routine" => Ok(InitiatorKind::Routine),
        "channel" => Ok(InitiatorKind::Channel),
        "handoff" => Ok(InitiatorKind::Handoff),
        "system" => Ok(InitiatorKind::System),
        other => Err(StorageError::DataCorruption(format!(
            "unknown initiator_kind value: {other}"
        ))),
    }
}

fn format_preview(raw: Option<String>) -> Option<String> {
    let text = raw?;
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(MAX_BOT_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

// ---------------------------------------------------------------------------
// Typed Storage Records & Input Payloads
// ---------------------------------------------------------------------------

/// Full hydrated persistent Bot record backed by `bots` plus live unread, task, item, and preview
/// counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRecord {
    pub id: BotId,
    pub slug: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub avatar: BotAvatarConfig,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub default_model_id: Option<String>,
    pub default_effort: Option<String>,
    pub backup_models: Vec<BotBackupModel>,
    pub home_project_id: Option<ProjectId>,
    pub home_thread_id: Option<ThreadId>,
    pub linked_project_ids: Vec<ProjectId>,
    pub excluded_folders: Vec<String>,
    pub permission_level: BotPermissionLevel,
    pub external_action_policy: BotExternalActionPolicy,
    pub unattended_policy: BotUnattendedPolicy,
    pub code_task_worktree_mode: BotCodeWorktreeMode,
    pub max_concurrent_tasks: u32,
    pub memory_mode: BotMemoryMode,
    pub tool_grants: Value,
    pub notify_policy: BotNotifyPolicy,
    pub paused: bool,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
    pub needs_you_count: u32,
    pub active_task_count: u32,
    pub main_unread: bool,
    pub side_unread_dot: bool,
    pub last_preview: Option<String>,
}

impl BotRecord {
    /// Projects this database record into the lightweight wire [`BotSummary`].
    #[must_use]
    pub fn into_summary(self, host_id: HostId) -> BotSummary {
        self.into_detail(host_id).summary
    }

    /// Projects this database record into the full wire [`BotDetail`].
    #[must_use]
    pub fn into_detail(self, host_id: HostId) -> BotDetail {
        BotDetail {
            summary: BotSummary {
                id: self.id,
                host_id,
                slug: self.slug,
                name: self.name,
                title: self.title,
                description: self.description,
                avatar: self.avatar,
                default_agent_id: self.default_agent_id,
                default_instance_id: self.default_instance_id,
                default_model_id: self.default_model_id,
                home_thread_id: self.home_thread_id,
                permission_level: self.permission_level,
                paused: self.paused,
                needs_you_count: self.needs_you_count,
                active_task_count: self.active_task_count,
                main_unread: self.main_unread,
                side_unread_dot: self.side_unread_dot,
                last_preview: self.last_preview,
                updated_at: self.updated_at,
            },
            default_effort: self.default_effort,
            backup_models: self.backup_models,
            linked_project_ids: self.linked_project_ids,
            excluded_folders: self.excluded_folders,
            external_action_policy: self.external_action_policy,
            unattended_policy: self.unattended_policy,
            code_task_worktree_mode: self.code_task_worktree_mode,
            max_concurrent_tasks: self.max_concurrent_tasks,
            memory_mode: self.memory_mode,
            tool_grants: {
                let parsed = crate::bots::tool_relay::parse_bot_tool_grants(&self.tool_grants);
                (!parsed.is_empty()).then_some(parsed)
            },
            notify_policy: self.notify_policy,
            created_at: self.created_at,
        }
    }
}

/// Input payload for atomically creating a Bot alongside its hidden home project and home thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBotWithHome {
    pub id: Option<BotId>,
    pub slug: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub home_dir: String,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub default_model_id: Option<String>,
    pub default_effort: Option<String>,
    pub permission_level: BotPermissionLevel,
    pub avatar: BotAvatarConfig,
    pub linked_project_ids: Vec<ProjectId>,
}

/// Partial update patch for an existing Bot record (`bots`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotPatch {
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub avatar: Option<BotAvatarConfig>,
    pub default_agent_id: Option<String>,
    pub default_instance_id: Option<Option<String>>,
    pub default_model_id: Option<Option<String>>,
    pub default_effort: Option<Option<String>>,
    pub backup_models: Option<Vec<BotBackupModel>>,
    pub linked_project_ids: Option<Vec<ProjectId>>,
    pub excluded_folders: Option<Vec<String>>,
    pub permission_level: Option<BotPermissionLevel>,
    pub external_action_policy: Option<BotExternalActionPolicy>,
    pub unattended_policy: Option<BotUnattendedPolicy>,
    pub code_task_worktree_mode: Option<BotCodeWorktreeMode>,
    pub max_concurrent_tasks: Option<u32>,
    pub memory_mode: Option<BotMemoryMode>,
    pub tool_grants: Option<Value>,
    pub notify_policy: Option<BotNotifyPolicy>,
    pub paused: Option<bool>,
    pub archived: Option<bool>,
}

/// Input payload for creating a Bot parallel side thread (`bot-side-task`, `bot-routine`, or
/// `bot-channel`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBotSideThread {
    pub id: Option<ThreadId>,
    pub bot_id: BotId,
    pub project_id: ProjectId,
    pub parent_thread_id: Option<ThreadId>,
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub default_agent_id: String,
    pub default_instance_id: Option<String>,
    pub permission_mode: PermissionMode,
    pub thread_kind: BotThreadKind,
    pub task_state: BotTaskState,
    pub hold_reason: Option<String>,
    pub routine_id: Option<BotRoutineId>,
    pub silent_unread: bool,
    pub created_at: Option<String>,
}

/// Hydrated record for a Bot side thread (parallel task or routine thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotTaskRecord {
    pub thread_id: ThreadId,
    pub bot_id: BotId,
    pub project_id: ProjectId,
    pub is_bot_home_project: bool,
    pub worktree_id: Option<WorktreeId>,
    pub title: String,
    pub thread_kind: BotThreadKind,
    pub state: BotTaskState,
    pub hold_reason: Option<String>,
    pub routine_id: Option<BotRoutineId>,
    pub is_archived_topic: bool,
    pub has_conversation: bool,
    pub silent_unread: bool,
    pub read_seq: u64,
    pub latest_seq: u64,
    pub created_at: String,
    pub updated_at: String,
    pub archived_at: Option<String>,
}

impl BotTaskRecord {
    /// Returns whether this side thread has unread activity (new events or silent-unread dot).
    #[must_use]
    pub const fn is_unread(&self) -> bool {
        self.latest_seq > self.read_seq || self.silent_unread
    }

    /// Projects this database record into the wire [`BotTaskSummary`].
    #[must_use]
    pub fn into_summary(self, host_id: HostId) -> BotTaskSummary {
        let unread = self.is_unread();
        let project_id = (!self.is_bot_home_project).then_some(self.project_id);
        BotTaskSummary {
            thread_id: self.thread_id,
            bot_id: self.bot_id,
            host_id,
            title: self.title,
            state: self.state,
            hold_reason: self.hold_reason,
            project_id,
            worktree_id: self.worktree_id,
            routine_id: self.routine_id,
            is_archived_topic: self.is_archived_topic,
            has_conversation: Some(self.has_conversation),
            unread,
            updated_at: self.updated_at,
        }
    }
}

/// Result of rotating a Bot's main conversation thread (`home_thread_id`) to a fresh topic.
#[derive(Debug, Clone)]
pub struct RotatedBotTopic {
    pub bot: BotRecord,
    pub home_thread_id: ThreadId,
    pub archived_topic: Option<BotTaskRecord>,
}

fn infer_topic_title_from_events(conn: &Connection, thread_id: &ThreadId) -> Option<String> {
    let payload_json: Option<String> = conn
        .query_row(
            "SELECT payload_json
             FROM thread_events
             WHERE thread_id = ?1 AND kind = 'message-user'
             ORDER BY seq ASC
             LIMIT 1",
            params![thread_id.0],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let raw = payload_json?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let text = val.get("text")?.as_str()?;
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let snippet: String = chars.by_ref().take(36).collect();
    if chars.next().is_some() {
        Some(format!("{snippet}…"))
    } else {
        Some(snippet)
    }
}

/// Provenance metadata stored in additive columns on `runs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInitiatorMetadata {
    pub initiator_kind: InitiatorKind,
    pub initiator_ref: Option<String>,
    pub root_run_id: Option<RunId>,
    pub handoff_depth: u8,
}

/// Input payload for creating a structured Bot work item (`bot_items`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBotItem {
    pub bot_id: BotId,
    pub title: String,
    pub description: String,
    pub status: BotItemStatus,
    pub source: String,
    pub thread_id: Option<ThreadId>,
    pub question: Option<BotItemQuestion>,
    pub wait_reason: Option<String>,
}

/// Persisted Bot work item record (`bot_items`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotItemRecord {
    pub id: BotItemId,
    pub bot_id: BotId,
    pub number: u32,
    pub title: String,
    pub description: String,
    pub status: BotItemStatus,
    pub source: String,
    pub thread_id: Option<ThreadId>,
    pub question: Option<BotItemQuestion>,
    pub wait_reason: Option<String>,
    pub close_note: Option<String>,
    pub snoozed_until: Option<String>,
    pub version: u64,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
}

impl BotItemRecord {
    /// Projects this database record into the wire [`BotItemSummary`].
    #[must_use]
    pub fn into_summary(self, host_id: HostId) -> BotItemSummary {
        BotItemSummary {
            id: self.id,
            bot_id: self.bot_id,
            host_id,
            number: self.number,
            title: self.title,
            description: self.description,
            status: self.status,
            source: self.source,
            thread_id: self.thread_id,
            question: self.question,
            wait_reason: self.wait_reason,
            close_note: self.close_note,
            snoozed_until: self.snoozed_until,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Partial update patch for an existing Bot work item with optional optimistic locking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BotItemPatch {
    pub expected_version: Option<u64>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: Option<BotItemStatus>,
    pub thread_id: Option<Option<ThreadId>>,
    pub question: Option<Option<BotItemQuestion>>,
    pub wait_reason: Option<Option<String>>,
    pub close_note: Option<Option<String>>,
    pub snoozed_until: Option<Option<String>>,
    pub actor: Option<String>,
    /// Optional thread-ownership assertion enforced atomically inside `update_bot_item_in_tx` for
    /// untrusted/unattended actors (`handoff`/`channel`) so they cannot modify items bound to
    /// other threads.
    pub expected_thread_id: Option<ThreadId>,
    /// When `true` (all Bot-facing MCP tools), rejects any attempt to modify or cancel a
    /// Host-owned approval, connector delivery, or safety card.
    pub reject_host_owned: bool,
}

/// Owed transactional outbox event fetched from `bot_item_events` joined with `bot_items`.
#[derive(Debug, Clone, PartialEq)]
pub struct BotItemOutboxEvent {
    pub event_id: i64,
    pub item_id: BotItemId,
    pub bot_id: BotId,
    pub item_number: u32,
    pub thread_id: Option<ThreadId>,
    pub kind: String,
    pub actor: String,
    pub payload: Value,
    pub created_at: String,
}

/// Input payload for creating or updating a Bot Routine (`bot_routines`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertBotRoutine {
    pub id: Option<BotRoutineId>,
    pub bot_id: BotId,
    pub name: String,
    pub enabled: bool,
    pub created_by: String,
    pub trigger_kind: BotRoutineTriggerKind,
    pub schedule_spec: Option<String>,
    pub timezone: String,
    pub precheck_cmd: Option<String>,
    pub session_mode: BotRoutineSessionMode,
    pub target_project_id: Option<ProjectId>,
    pub unattended_override: Option<BotUnattendedPolicy>,
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub prompt: String,
    pub skill_refs: Vec<SkillRef>,
    pub missed_run_policy: BotRoutineMissedPolicy,
    pub next_run_at: Option<String>,
}

/// Persisted Bot Routine record (`bot_routines`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRoutineRecord {
    pub id: BotRoutineId,
    pub bot_id: BotId,
    pub name: String,
    pub enabled: bool,
    pub created_by: String,
    pub trigger_kind: BotRoutineTriggerKind,
    pub schedule_spec: Option<String>,
    pub timezone: String,
    pub event_filter_json: Option<String>,
    pub precheck_cmd: Option<String>,
    pub session_mode: BotRoutineSessionMode,
    pub routine_thread_id: Option<ThreadId>,
    pub target_project_id: Option<ProjectId>,
    pub unattended_override: Option<BotUnattendedPolicy>,
    pub agent_id: Option<String>,
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub effort: Option<String>,
    pub prompt: String,
    pub skill_refs: Vec<SkillRef>,
    pub missed_run_policy: BotRoutineMissedPolicy,
    pub grace_secs: u32,
    pub pending_slot: Option<String>,
    pub next_run_at: Option<String>,
    pub quota_hold_until: Option<String>,
    pub consecutive_failures: u32,
    pub auto_paused_reason: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl BotRoutineRecord {
    /// Projects this database record into the wire [`BotRoutineSummary`].
    #[must_use]
    pub fn into_summary(self, host_id: HostId) -> BotRoutineSummary {
        BotRoutineSummary {
            id: self.id,
            bot_id: self.bot_id,
            host_id,
            name: self.name,
            enabled: self.enabled,
            trigger_kind: self.trigger_kind,
            schedule_spec: self.schedule_spec,
            timezone: self.timezone,
            precheck_cmd: self.precheck_cmd,
            session_mode: self.session_mode,
            target_project_id: self.target_project_id,
            unattended_override: self.unattended_override,
            agent_id: self.agent_id,
            instance_id: self.instance_id,
            model_id: self.model_id,
            effort: self.effort,
            prompt: self.prompt,
            skill_refs: self.skill_refs,
            missed_run_policy: self.missed_run_policy,
            next_run_at: self.next_run_at,
            quota_hold_until: self.quota_hold_until,
            consecutive_failures: self.consecutive_failures,
            auto_paused_reason: self.auto_paused_reason,
            updated_at: self.updated_at,
        }
    }
}

/// Persisted at-most-once execution record from `bot_routine_runs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRoutineRunRecord {
    pub id: BotRoutineRunId,
    pub routine_id: BotRoutineId,
    pub scheduled_instant: String,
    pub run_id: Option<RunId>,
    pub status: BotRoutineRunStatus,
    pub summary: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

impl BotRoutineRunRecord {
    /// Projects this database record into the wire [`BotRoutineRunSummary`].
    #[must_use]
    pub fn into_summary(self) -> BotRoutineRunSummary {
        BotRoutineRunSummary {
            id: self.id,
            routine_id: self.routine_id,
            scheduled_instant: self.scheduled_instant,
            run_id: self.run_id,
            status: self.status,
            summary: self.summary,
            started_at: self.started_at,
            finished_at: self.finished_at,
        }
    }
}

/// Input payload for appending a Bot policy/action audit event (`bot_audit_events`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBotAuditEvent {
    pub bot_id: BotId,
    pub run_id: Option<RunId>,
    pub initiator_kind: InitiatorKind,
    pub initiator_ref: Option<String>,
    pub tool_name: String,
    pub target_summary: Option<String>,
    pub decision: String,
    pub reason: Option<String>,
    pub created_at: Option<String>,
}

/// Persisted Bot audit event record (`bot_audit_events`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotAuditEventRecord {
    pub id: i64,
    pub bot_id: BotId,
    pub run_id: Option<RunId>,
    pub initiator_kind: InitiatorKind,
    pub initiator_ref: Option<String>,
    pub tool_name: String,
    pub target_summary: Option<String>,
    pub decision: String,
    pub reason: Option<String>,
    pub created_at: String,
}

/// Lightweight projected message row returned by [`StorageHandle::search_bot_thread_messages`]
/// without deserializing `thread_items.payload_json` or triggering N+1 event lookups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotThreadMessageRow {
    pub thread_id: ThreadId,
    pub kind: ThreadItemKind,
    pub position: i64,
    pub updated_seq: u64,
    pub text: String,
    pub created_at: Option<String>,
}

// ---------------------------------------------------------------------------
// SQL Projections & Row Mappers
// ---------------------------------------------------------------------------

/// `SELECT` column list for hydrating [`BotRecord`]. Parameter `?1` MUST be `now_utc`.
const BOT_SELECT_COLUMNS: &str = "
    b.id,
    b.slug,
    b.name,
    b.title,
    b.description,
    b.avatar_json,
    b.default_agent_id,
    b.default_instance_id,
    b.default_model_id,
    b.default_effort,
    b.backup_models_json,
    b.home_project_id,
    b.home_thread_id,
    b.linked_project_ids_json,
    b.excluded_folders_json,
    b.permission_level,
    b.external_action_policy,
    b.unattended_policy,
    b.code_task_worktree_mode,
    b.max_concurrent_tasks,
    b.memory_mode,
    b.tool_grants_json,
    b.notify_policy_json,
    b.paused,
    b.created_at,
    MAX(b.updated_at, COALESCE((SELECT ht.updated_at FROM threads ht WHERE ht.id = b.home_thread_id), b.updated_at)) AS updated_at,
    b.archived_at,
    (SELECT COUNT(*) FROM bot_items bi
     WHERE bi.bot_id = b.id
       AND bi.status = 'needs-you'
       AND (
           bi.snoozed_until IS NULL
           OR (
               bi.snoozed_until <= ?1
               AND unixepoch(bi.snoozed_until, 'subsec') IS NOT NULL
           )
       )) AS needs_you_count,
    (SELECT COUNT(*) FROM threads t
     WHERE t.bot_id = b.id
       AND t.thread_kind = 'bot-side-task'
       AND t.task_state IN ('running', 'queued')
       AND t.archived_at IS NULL) AS active_task_count,
    EXISTS (
        SELECT 1 FROM threads ht
        WHERE ht.id = b.home_thread_id
          AND COALESCE((SELECT MAX(e.seq) FROM thread_events e WHERE e.thread_id = ht.id), 0) > ht.read_seq
    ) AS main_unread,
    EXISTS (
        SELECT 1 FROM threads st
        WHERE st.bot_id = b.id
          AND st.thread_kind NOT IN ('user', 'bot-home', 'bot-channel')
          AND st.archived_at IS NULL
          AND (
              st.silent_unread = 1
              OR COALESCE((SELECT MAX(e.seq) FROM thread_events e WHERE e.thread_id = st.id), 0) > st.read_seq
          )
    ) AS side_unread_dot,
    (SELECT ti.text
     FROM thread_items ti
     WHERE ti.thread_id = b.home_thread_id
       AND ti.kind IN ('assistant_message', 'user_message')
       AND length(trim(ti.text, ' ' || char(9) || char(10) || char(13))) > 0
     ORDER BY ti.updated_seq DESC, ti.position DESC
     LIMIT 1) AS last_preview
";

fn row_to_bot_record(row: &Row<'_>) -> Result<BotRecord, StorageError> {
    let avatar_json: String = row.get(5)?;
    let backup_models_json: String = row.get(10)?;
    let linked_project_ids_json: String = row.get(13)?;
    let excluded_folders_json: String = row.get(14)?;
    let permission_raw: String = row.get(15)?;
    let external_raw: String = row.get(16)?;
    let unattended_raw: String = row.get(17)?;
    let worktree_mode_raw: String = row.get(18)?;
    let max_concurrent_raw: i64 = row.get(19)?;
    let memory_raw: String = row.get(20)?;
    let tool_grants_json: String = row.get(21)?;
    let notify_policy_json: String = row.get(22)?;
    let paused_raw: i64 = row.get(23)?;
    let needs_you_raw: i64 = row.get(27)?;
    let active_task_raw: i64 = row.get(28)?;
    let main_unread_raw: i64 = row.get(29)?;
    let side_unread_raw: i64 = row.get(30)?;
    let last_preview_raw: Option<String> = row.get(31)?;

    Ok(BotRecord {
        id: BotId(row.get(0)?),
        slug: row.get(1)?,
        name: row.get(2)?,
        title: row.get(3)?,
        description: row.get(4)?,
        avatar: serde_json::from_str(&avatar_json)?,
        default_agent_id: row.get(6)?,
        default_instance_id: row.get(7)?,
        default_model_id: row.get(8)?,
        default_effort: row.get(9)?,
        backup_models: serde_json::from_str(&backup_models_json)?,
        home_project_id: row.get::<_, Option<String>>(11)?.map(ProjectId),
        home_thread_id: row.get::<_, Option<String>>(12)?.map(ThreadId),
        linked_project_ids: serde_json::from_str(&linked_project_ids_json)?,
        excluded_folders: serde_json::from_str(&excluded_folders_json)?,
        permission_level: permission_level_from_str(&permission_raw)?,
        external_action_policy: external_action_policy_from_str(&external_raw)?,
        unattended_policy: unattended_policy_from_str(&unattended_raw)?,
        code_task_worktree_mode: code_worktree_mode_from_str(&worktree_mode_raw)?,
        max_concurrent_tasks: i64_to_u32(max_concurrent_raw, "bots.max_concurrent_tasks")?,
        memory_mode: memory_mode_from_str(&memory_raw)?,
        tool_grants: serde_json::from_str(&tool_grants_json)?,
        notify_policy: serde_json::from_str(&notify_policy_json)?,
        paused: i64_to_bool(paused_raw, "bots.paused")?,
        created_at: row.get(24)?,
        updated_at: row.get(25)?,
        archived_at: row.get(26)?,
        needs_you_count: i64_to_u32(needs_you_raw, "bots.needs_you_count")?,
        active_task_count: i64_to_u32(active_task_raw, "bots.active_task_count")?,
        main_unread: i64_to_bool(main_unread_raw, "bots.main_unread")?,
        side_unread_dot: i64_to_bool(side_unread_raw, "bots.side_unread_dot")?,
        last_preview: format_preview(last_preview_raw),
    })
}

const BOT_TASK_SELECT_COLUMNS: &str = "
    t.id,
    t.bot_id,
    t.project_id,
    COALESCE(p.is_bot_home, 0) AS is_bot_home_project,
    t.worktree_id,
    t.title,
    t.thread_kind,
    t.task_state,
    t.task_hold_reason,
    t.routine_id,
    t.silent_unread,
    t.read_seq,
    COALESCE((SELECT MAX(e.seq) FROM thread_events e WHERE e.thread_id = t.id), 0) AS latest_seq,
    t.created_at,
    t.updated_at,
    t.archived_at,
    COALESCE(t.is_archived_topic, 0) AS is_archived_topic,
    t.parent_thread_id,
    (t.bot_topic_started = 1 OR t.last_run_id IS NOT NULL OR t.routine_id IS NOT NULL OR t.worktree_id IS NOT NULL OR (t.thread_kind = 'bot-side-task' AND p.is_bot_home = 0) OR COALESCE(t.task_state, 'idle') IN ('running', 'queued') OR EXISTS (
        SELECT 1 FROM thread_events e WHERE e.thread_id = t.id AND e.kind IN ('message-user', 'message-assistant')
    )) AS has_conversation
";

fn row_to_bot_task_record(row: &Row<'_>) -> Result<BotTaskRecord, StorageError> {
    let bot_id_raw: Option<String> = row.get(1)?;
    let bot_id = bot_id_raw
        .map(BotId)
        .ok_or_else(|| StorageError::DataCorruption("bot task thread missing bot_id".to_owned()))?;
    let is_bot_home_raw: i64 = row.get(3)?;
    let title: String = row.get(5)?;
    let thread_kind_raw: String = row.get(6)?;
    let task_state_raw: Option<String> = row.get(7)?;
    let routine_id = row.get::<_, Option<String>>(9)?.map(BotRoutineId);
    let silent_unread_raw: i64 = row.get(10)?;
    let read_seq_raw: i64 = row.get(11)?;
    let latest_seq_raw: i64 = row.get(12)?;
    let archived_at: Option<String> = row.get(15)?;
    let is_archived_topic_raw: i64 = row.get(16)?;
    let parent_thread_id: Option<String> = row.get(17)?;
    let worktree_id = row.get::<_, Option<String>>(4)?.map(WorktreeId);

    let state = match task_state_raw.as_deref() {
        Some(raw) => bot_task_state_from_str(raw)?,
        None if archived_at.is_some() => BotTaskState::Archived,
        None => BotTaskState::Idle,
    };
    let thread_id = ThreadId(row.get(0)?);
    let is_archived_topic = i64_to_bool(is_archived_topic_raw, "threads.is_archived_topic")?
        || (state == BotTaskState::Archived
            && parent_thread_id.is_none()
            && routine_id.is_none()
            && worktree_id.is_none()
            && (thread_id.0.starts_with("th_bot_") || title.starts_with("历史话题 · ")));

    Ok(BotTaskRecord {
        thread_id,
        bot_id,
        project_id: ProjectId(row.get(2)?),
        is_bot_home_project: i64_to_bool(is_bot_home_raw, "projects.is_bot_home")?,
        worktree_id,
        title,
        thread_kind: bot_thread_kind_from_str(&thread_kind_raw)?,
        state,
        hold_reason: row.get(8)?,
        routine_id,
        is_archived_topic,
        has_conversation: row.get(18)?,
        silent_unread: i64_to_bool(silent_unread_raw, "threads.silent_unread")?,
        read_seq: i64_to_u64(read_seq_raw, "threads.read_seq")?,
        latest_seq: i64_to_u64(latest_seq_raw, "thread_events.latest_seq")?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        archived_at,
    })
}

const BOT_ITEM_SELECT_COLUMNS: &str = "
    id, bot_id, number, title, description, status, source, thread_id,
    question_json, wait_reason, close_note, snoozed_until, version,
    created_at, updated_at, closed_at
";

const BOT_ITEM_ALIASED_SELECT_COLUMNS: &str = "
    i.id, i.bot_id, i.number, i.title, i.description, i.status, i.source, i.thread_id,
    i.question_json, i.wait_reason, i.close_note, i.snoozed_until, i.version,
    i.created_at, i.updated_at, i.closed_at
";

fn row_to_bot_item_record(row: &Row<'_>) -> Result<BotItemRecord, StorageError> {
    let number_raw: i64 = row.get(2)?;
    let status_raw: String = row.get(5)?;
    let question_raw: Option<String> = row.get(8)?;
    let version_raw: i64 = row.get(12)?;

    let question = question_raw
        .as_deref()
        .map(serde_json::from_str::<BotItemQuestion>)
        .transpose()?;

    Ok(BotItemRecord {
        id: BotItemId(row.get(0)?),
        bot_id: BotId(row.get(1)?),
        number: i64_to_u32(number_raw, "bot_items.number")?,
        title: row.get(3)?,
        description: row.get(4)?,
        status: bot_item_status_from_str(&status_raw)?,
        source: row.get(6)?,
        thread_id: row.get::<_, Option<String>>(7)?.map(ThreadId),
        question,
        wait_reason: row.get(9)?,
        close_note: row.get(10)?,
        snoozed_until: row.get(11)?,
        version: i64_to_u64(version_raw, "bot_items.version")?,
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
        closed_at: row.get(15)?,
    })
}

const BOT_ROUTINE_SELECT_COLUMNS: &str = "
    r.id,
    r.bot_id,
    r.name,
    r.enabled,
    r.created_by,
    r.trigger_kind,
    r.schedule_spec,
    r.timezone,
    r.event_filter_json,
    r.precheck_cmd,
    r.session_mode,
    r.routine_thread_id,
    r.target_project_id,
    r.unattended_override,
    r.agent_id,
    r.instance_id,
    r.model_id,
    r.effort,
    r.prompt,
    r.skill_refs_json,
    r.missed_run_policy,
    r.grace_secs,
    r.pending_slot,
    r.next_run_at,
    r.quota_hold_until,
    r.consecutive_failures,
    r.auto_paused_reason,
    r.created_at,
    r.updated_at
";

fn row_to_bot_routine_record(row: &Row<'_>) -> Result<BotRoutineRecord, StorageError> {
    let enabled_raw: i64 = row.get(3)?;
    let trigger_raw: String = row.get(5)?;
    let session_mode_raw: String = row.get(10)?;
    let unattended_raw: Option<String> = row.get(13)?;
    let skill_refs_json: String = row.get(19)?;
    let missed_raw: String = row.get(20)?;
    let grace_raw: i64 = row.get(21)?;
    let failures_raw: i64 = row.get(25)?;

    Ok(BotRoutineRecord {
        id: BotRoutineId(row.get(0)?),
        bot_id: BotId(row.get(1)?),
        name: row.get(2)?,
        enabled: i64_to_bool(enabled_raw, "bot_routines.enabled")?,
        created_by: row.get(4)?,
        trigger_kind: routine_trigger_kind_from_str(&trigger_raw)?,
        schedule_spec: row.get(6)?,
        timezone: row.get(7)?,
        event_filter_json: row.get(8)?,
        precheck_cmd: row.get(9)?,
        session_mode: routine_session_mode_from_str(&session_mode_raw)?,
        routine_thread_id: row.get::<_, Option<String>>(11)?.map(ThreadId),
        target_project_id: row.get::<_, Option<String>>(12)?.map(ProjectId),
        unattended_override: unattended_raw
            .as_deref()
            .map(unattended_policy_from_str)
            .transpose()?,
        agent_id: row.get(14)?,
        instance_id: row.get(15)?,
        model_id: row.get(16)?,
        effort: row.get(17)?,
        prompt: row.get(18)?,
        skill_refs: serde_json::from_str(&skill_refs_json)?,
        missed_run_policy: routine_missed_policy_from_str(&missed_raw)?,
        grace_secs: i64_to_u32(grace_raw, "bot_routines.grace_secs")?,
        pending_slot: row.get(22)?,
        next_run_at: row.get(23)?,
        quota_hold_until: row.get(24)?,
        consecutive_failures: i64_to_u32(failures_raw, "bot_routines.consecutive_failures")?,
        auto_paused_reason: row.get(26)?,
        created_at: row.get(27)?,
        updated_at: row.get(28)?,
    })
}

fn row_to_bot_routine_run_record(row: &Row<'_>) -> Result<BotRoutineRunRecord, StorageError> {
    let status_raw: String = row.get(4)?;
    Ok(BotRoutineRunRecord {
        id: BotRoutineRunId(row.get(0)?),
        routine_id: BotRoutineId(row.get(1)?),
        scheduled_instant: row.get(2)?,
        run_id: row.get::<_, Option<String>>(3)?.map(RunId),
        status: routine_run_status_from_str(&status_raw)?,
        summary: row.get(5)?,
        started_at: row.get(6)?,
        finished_at: row.get(7)?,
    })
}

fn row_to_bot_audit_event_record(row: &Row<'_>) -> Result<BotAuditEventRecord, StorageError> {
    let initiator_raw: String = row.get(3)?;
    Ok(BotAuditEventRecord {
        id: row.get(0)?,
        bot_id: BotId(row.get(1)?),
        run_id: row.get::<_, Option<String>>(2)?.map(RunId),
        initiator_kind: initiator_kind_from_str(&initiator_raw)?,
        initiator_ref: row.get(4)?,
        tool_name: row.get(5)?,
        target_summary: row.get(6)?,
        decision: row.get(7)?,
        reason: row.get(8)?,
        created_at: row.get(9)?,
    })
}

// ---------------------------------------------------------------------------
// Connection / Transaction Operations: Bots
// ---------------------------------------------------------------------------

pub(crate) fn get_bot_conn(
    conn: &Connection,
    bot_id: &BotId,
) -> Result<Option<BotRecord>, StorageError> {
    let now = now_utc_iso8601();
    let sql = format!("SELECT {BOT_SELECT_COLUMNS} FROM bots b WHERE b.id = ?2");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![now, bot_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn get_bot_by_slug_conn(
    conn: &Connection,
    slug: &str,
) -> Result<Option<BotRecord>, StorageError> {
    let now = now_utc_iso8601();
    let sql = format!("SELECT {BOT_SELECT_COLUMNS} FROM bots b WHERE b.slug = ?2");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![now, slug])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn get_bot_by_thread_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Option<BotRecord>, StorageError> {
    let now = now_utc_iso8601();
    let sql = format!(
        "SELECT {BOT_SELECT_COLUMNS}
         FROM bots b
         JOIN threads th ON th.bot_id = b.id
         WHERE th.id = ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![now, thread_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn list_bots_conn(
    conn: &Connection,
    include_archived: bool,
) -> Result<Vec<BotRecord>, StorageError> {
    let now = now_utc_iso8601();
    let sql = if include_archived {
        format!(
            "SELECT {BOT_SELECT_COLUMNS}
             FROM bots b
             ORDER BY updated_at DESC, b.id DESC"
        )
    } else {
        format!(
            "SELECT {BOT_SELECT_COLUMNS}
             FROM bots b
             WHERE b.archived_at IS NULL
             ORDER BY updated_at DESC, b.id DESC"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![now])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_record(row)?);
    }
    Ok(out)
}

pub(crate) fn create_bot_with_home_in_tx(
    tx: &Transaction<'_>,
    input: NewBotWithHome,
) -> Result<BotRecord, StorageError> {
    if input.slug.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot slug must not be empty".to_owned(),
        ));
    }
    if input.name.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot name must not be empty".to_owned(),
        ));
    }
    if input.home_dir.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot home_dir must not be empty".to_owned(),
        ));
    }
    if input.default_agent_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot default_agent_id must not be empty".to_owned(),
        ));
    }

    let bot_id = input
        .id
        .unwrap_or_else(|| BotId(format!("bot_{}", Uuid::new_v4())));
    let home_project_id = ProjectId(format!("proj_bot_{}", Uuid::new_v4()));
    let home_thread_id = ThreadId(format!("th_bot_{}", Uuid::new_v4()));
    let now = now_utc_iso8601();

    let avatar_json = serde_json::to_string(&input.avatar)?;
    let linked_project_ids_json = serde_json::to_string(&input.linked_project_ids)?;
    let notify_policy_json = serde_json::to_string(&BotNotifyPolicy::default())?;
    let home_project_name = format!("Bot Home: {}", input.name);

    // 1. Insert hidden bot-home project row (`is_bot_home = 1`).
    tx.execute(
        "INSERT INTO projects (id, root_path, name, created_at, archived_at, is_bot_home)
         VALUES (?1, ?2, ?3, ?4, NULL, 1)",
        params![home_project_id.0, input.home_dir, home_project_name, now],
    )
    .map_err(|err| map_sqlite_err(err, "project"))?;

    // 2. Insert bots row with `home_project_id` set and `home_thread_id = NULL` until thread exists.
    tx.execute(
        "INSERT INTO bots (
            id, slug, name, title, description, avatar_json,
            default_agent_id, default_instance_id, default_model_id, default_effort,
            backup_models_json, home_project_id, home_thread_id,
            linked_project_ids_json, excluded_folders_json,
            permission_level, external_action_policy, unattended_policy,
            code_task_worktree_mode, max_concurrent_tasks, memory_mode,
            tool_grants_json, notify_policy_json, paused,
            created_at, updated_at, archived_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?19,
            '[]', ?10, NULL,
            ?11, '[]',
            ?12, ?13, ?14,
            ?15, 4, ?16,
            '{}', ?17, 0,
            ?18, ?18, NULL
         )",
        params![
            bot_id.0,
            input.slug,
            input.name,
            input.title,
            input.description,
            avatar_json,
            input.default_agent_id,
            input.default_instance_id,
            input.default_model_id,
            home_project_id.0,
            linked_project_ids_json,
            permission_level_to_str(input.permission_level),
            external_action_policy_to_str(BotExternalActionPolicy::default()),
            unattended_policy_to_str(BotUnattendedPolicy::default()),
            code_worktree_mode_to_str(BotCodeWorktreeMode::default()),
            memory_mode_to_str(BotMemoryMode::default()),
            notify_policy_json,
            now,
            input.default_effort,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "bot"))?;

    // 3. Insert permanent `bot-home` thread bound to the hidden project and bot.
    let thread_perm = permission_level_to_thread_mode(input.permission_level);
    tx.execute(
        "INSERT INTO threads (
            id, project_id, parent_thread_id, worktree_id, title,
            default_agent_id, default_instance_id, last_agent_id, last_instance_id, last_model_id,
            permission_mode, plan_mode, pinned, last_run_id, read_seq, read_at,
            created_at, updated_at, archived_at,
            bot_id, thread_kind, task_state, task_hold_reason, routine_id, silent_unread
         ) VALUES (
            ?1, ?2, NULL, NULL, ?3,
            ?4, ?5, NULL, NULL, NULL,
            ?6, 0, 0, NULL, 0, NULL,
            ?7, ?7, NULL,
            ?8, 'bot-home', NULL, NULL, NULL, 0
         )",
        params![
            home_thread_id.0,
            home_project_id.0,
            input.name,
            input.default_agent_id,
            input.default_instance_id,
            permission_mode_to_str(thread_perm),
            now,
            bot_id.0,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    // 4. Link `bots.home_thread_id`.
    tx.execute(
        "UPDATE bots SET home_thread_id = ?1 WHERE id = ?2",
        params![home_thread_id.0, bot_id.0],
    )
    .map_err(|err| map_sqlite_err(err, "bot"))?;

    get_bot_conn(tx, &bot_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot",
        id: bot_id.0,
    })
}

pub(crate) fn update_bot_in_tx(
    tx: &Transaction<'_>,
    bot_id: &BotId,
    patch: BotPatch,
) -> Result<Option<BotRecord>, StorageError> {
    let Some(existing) = get_bot_conn(tx, bot_id)? else {
        return Ok(None);
    };

    if let Some(ref name) = patch.name
        && name.trim().is_empty()
    {
        return Err(StorageError::InvalidInput(
            "bot name must not be empty".to_owned(),
        ));
    }
    if let Some(ref agent_id) = patch.default_agent_id
        && agent_id.trim().is_empty()
    {
        return Err(StorageError::InvalidInput(
            "bot default_agent_id must not be empty".to_owned(),
        ));
    }
    if let Some(max_tasks) = patch.max_concurrent_tasks
        && max_tasks == 0
    {
        return Err(StorageError::InvalidInput(
            "bot max_concurrent_tasks must be >= 1".to_owned(),
        ));
    }

    let now = now_utc_iso8601();
    let name = patch.name.unwrap_or_else(|| existing.name.clone());
    let title = patch.title.unwrap_or_else(|| existing.title.clone());
    let description = patch
        .description
        .unwrap_or_else(|| existing.description.clone());
    let avatar = patch.avatar.unwrap_or_else(|| existing.avatar.clone());
    let default_agent_id = patch
        .default_agent_id
        .unwrap_or_else(|| existing.default_agent_id.clone());
    let default_instance_id = patch
        .default_instance_id
        .unwrap_or_else(|| existing.default_instance_id.clone());
    let default_model_id = patch
        .default_model_id
        .unwrap_or_else(|| existing.default_model_id.clone());
    let default_effort = patch
        .default_effort
        .unwrap_or_else(|| existing.default_effort.clone());
    let backup_models = patch
        .backup_models
        .unwrap_or_else(|| existing.backup_models.clone());
    let linked_project_ids = patch
        .linked_project_ids
        .unwrap_or_else(|| existing.linked_project_ids.clone());
    let excluded_folders = patch
        .excluded_folders
        .unwrap_or_else(|| existing.excluded_folders.clone());
    let permission_level = patch.permission_level.unwrap_or(existing.permission_level);
    let external_action_policy = patch
        .external_action_policy
        .unwrap_or(existing.external_action_policy);
    let unattended_policy = patch
        .unattended_policy
        .unwrap_or(existing.unattended_policy);
    let code_task_worktree_mode = patch
        .code_task_worktree_mode
        .unwrap_or(existing.code_task_worktree_mode);
    let max_concurrent_tasks = patch
        .max_concurrent_tasks
        .unwrap_or(existing.max_concurrent_tasks);
    let memory_mode = patch.memory_mode.unwrap_or(existing.memory_mode);
    let tool_grants = patch
        .tool_grants
        .unwrap_or_else(|| existing.tool_grants.clone());
    let notify_policy = patch
        .notify_policy
        .unwrap_or_else(|| existing.notify_policy.clone());
    let paused = patch.paused.unwrap_or(existing.paused);
    let archived_at = match patch.archived {
        Some(true) => existing.archived_at.clone().or_else(|| Some(now.clone())),
        Some(false) => None,
        None => existing.archived_at.clone(),
    };

    let avatar_json = serde_json::to_string(&avatar)?;
    let backup_models_json = serde_json::to_string(&backup_models)?;
    let linked_project_ids_json = serde_json::to_string(&linked_project_ids)?;
    let excluded_folders_json = serde_json::to_string(&excluded_folders)?;
    let tool_grants_json = serde_json::to_string(&tool_grants)?;
    let notify_policy_json = serde_json::to_string(&notify_policy)?;

    tx.execute(
        "UPDATE bots
         SET name = ?1,
             title = ?2,
             description = ?3,
             avatar_json = ?4,
             default_agent_id = ?5,
             default_instance_id = ?6,
             default_model_id = ?7,
             default_effort = ?8,
             backup_models_json = ?9,
             linked_project_ids_json = ?10,
             excluded_folders_json = ?11,
             permission_level = ?12,
             external_action_policy = ?13,
             unattended_policy = ?14,
             code_task_worktree_mode = ?15,
             max_concurrent_tasks = ?16,
             memory_mode = ?17,
             tool_grants_json = ?18,
             notify_policy_json = ?19,
             paused = ?20,
             updated_at = ?21,
             archived_at = ?22
         WHERE id = ?23",
        params![
            name,
            title,
            description,
            avatar_json,
            default_agent_id,
            default_instance_id,
            default_model_id,
            default_effort,
            backup_models_json,
            linked_project_ids_json,
            excluded_folders_json,
            permission_level_to_str(permission_level),
            external_action_policy_to_str(external_action_policy),
            unattended_policy_to_str(unattended_policy),
            code_worktree_mode_to_str(code_task_worktree_mode),
            i64::from(max_concurrent_tasks),
            memory_mode_to_str(memory_mode),
            tool_grants_json,
            notify_policy_json,
            bool_to_i64(paused),
            now,
            archived_at,
            bot_id.0,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "bot"))?;

    // Keep the permanent home thread's runtime defaults aligned with the Bot's updated config.
    if let Some(ref home_thread_id) = existing.home_thread_id {
        let thread_perm = permission_level_to_thread_mode(permission_level);
        tx.execute(
            "UPDATE threads
             SET default_agent_id = ?1,
                 default_instance_id = ?2,
                 permission_mode = ?3
             WHERE id = ?4",
            params![
                default_agent_id,
                default_instance_id,
                permission_mode_to_str(thread_perm),
                home_thread_id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "thread"))?;
    }

    get_bot_conn(tx, bot_id)
}

pub(crate) fn delete_bot_in_tx(
    tx: &Transaction<'_>,
    bot_id: &BotId,
) -> Result<Option<Vec<ThreadId>>, StorageError> {
    let row: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT home_project_id, home_thread_id FROM bots WHERE id = ?1",
            params![bot_id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((home_project_id, home_thread_id)) = row else {
        return Ok(None);
    };

    // Collect every thread owned by this bot or living under its hidden home project.
    let mut thread_ids: Vec<String> = Vec::new();
    {
        let mut stmt = tx.prepare(
            "SELECT id FROM threads
             WHERE bot_id = ?1
                OR (?2 IS NOT NULL AND id = ?2)
                OR (?3 IS NOT NULL AND project_id = ?3)",
        )?;
        let mut rows = stmt.query(params![bot_id.0, home_thread_id, home_project_id])?;
        while let Some(r) = rows.next()? {
            thread_ids.push(r.get(0)?);
        }
    }

    // 1. Delete bots row first: cascades `bot_items` -> `bot_item_events` and
    //    `bot_routines` -> `bot_routine_runs`, and drops `bots.home_thread_id` /
    //    `bots.home_project_id` references. Also clean non-FK `bot_audit_events`.
    tx.execute(
        "DELETE FROM bot_audit_events WHERE bot_id = ?1",
        params![bot_id.0],
    )
    .map_err(|err| map_sqlite_err(err, "bot_audit_event"))?;
    tx.execute("DELETE FROM bots WHERE id = ?1", params![bot_id.0])
        .map_err(|err| map_sqlite_err(err, "bot"))?;

    // 2. Clean up all owned bot threads and their dependent non-cascading tables in FK order.
    for tid in &thread_ids {
        tx.execute(
            "UPDATE threads SET parent_thread_id = NULL WHERE parent_thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread"))?;
        tx.execute(
            "UPDATE threads SET worktree_id = NULL WHERE id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread"))?;
        tx.execute(
            "DELETE FROM pending_requests WHERE thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "pending_request"))?;
        tx.execute("DELETE FROM checkpoints WHERE thread_id = ?1", params![tid])
            .map_err(|err| map_sqlite_err(err, "checkpoint"))?;
        tx.execute(
            "DELETE FROM thread_events WHERE thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread_event"))?;
        tx.execute(
            "DELETE FROM thread_items WHERE thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread_item"))?;
        tx.execute(
            "DELETE FROM thread_handoffs WHERE thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread_handoff"))?;
        tx.execute("DELETE FROM run_usage WHERE thread_id = ?1", params![tid])
            .map_err(|err| map_sqlite_err(err, "run_usage"))?;
        tx.execute("DELETE FROM runs WHERE thread_id = ?1", params![tid])
            .map_err(|err| map_sqlite_err(err, "run"))?;
        tx.execute(
            "DELETE FROM agent_sessions WHERE thread_id = ?1",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "agent_session"))?;
        tx.execute("DELETE FROM attachments WHERE thread_id = ?1", params![tid])
            .map_err(|err| map_sqlite_err(err, "attachment"))?;
        tx.execute("DELETE FROM threads WHERE id = ?1", params![tid])
            .map_err(|err| map_sqlite_err(err, "thread"))?;
    }

    // 3. Remove the hidden bot-home project row (and any worktrees rooted under it).
    if let Some(pid) = home_project_id {
        tx.execute("DELETE FROM worktrees WHERE project_id = ?1", params![pid])
            .map_err(|err| map_sqlite_err(err, "worktree"))?;
        tx.execute(
            "DELETE FROM projects WHERE id = ?1 AND is_bot_home = 1",
            params![pid],
        )
        .map_err(|err| map_sqlite_err(err, "project"))?;
    }

    Ok(Some(thread_ids.into_iter().map(ThreadId).collect()))
}

/// Deletes an isolated `BotThreadKind::BotChannel` thread and all of its dependent non-cascading
/// rows (`pending_requests`, `checkpoints`, `thread_events`, `thread_items`, `thread_handoffs`,
/// `run_usage`, `runs`, `agent_sessions`, `attachments`) in strict SQLite foreign-key order.
///
/// Refuses to touch any thread whose `thread_kind` is not `'bot-channel'`.
pub(crate) fn purge_bot_channel_thread_in_tx(
    tx: &Transaction<'_>,
    tid: &str,
) -> Result<bool, StorageError> {
    let is_channel_thread: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
            params![tid],
            |row| row.get(0),
        )
        .optional()?;
    if is_channel_thread.is_none() {
        return Ok(false);
    }

    tx.execute(
        "UPDATE threads SET parent_thread_id = NULL WHERE parent_thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;
    tx.execute(
        "UPDATE threads SET worktree_id = NULL WHERE id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;
    tx.execute(
        "DELETE FROM pending_requests WHERE thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "pending_request"))?;
    tx.execute("DELETE FROM checkpoints WHERE thread_id = ?1", params![tid])
        .map_err(|err| map_sqlite_err(err, "checkpoint"))?;
    tx.execute(
        "DELETE FROM thread_events WHERE thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "thread_event"))?;
    tx.execute(
        "DELETE FROM thread_items WHERE thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "thread_item"))?;
    tx.execute(
        "DELETE FROM thread_handoffs WHERE thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "thread_handoff"))?;
    tx.execute("DELETE FROM run_usage WHERE thread_id = ?1", params![tid])
        .map_err(|err| map_sqlite_err(err, "run_usage"))?;
    tx.execute("DELETE FROM runs WHERE thread_id = ?1", params![tid])
        .map_err(|err| map_sqlite_err(err, "run"))?;
    tx.execute(
        "DELETE FROM agent_sessions WHERE thread_id = ?1",
        params![tid],
    )
    .map_err(|err| map_sqlite_err(err, "agent_session"))?;
    tx.execute("DELETE FROM attachments WHERE thread_id = ?1", params![tid])
        .map_err(|err| map_sqlite_err(err, "attachment"))?;
    // Delete any `bot_items` bound to this Desktop-only `bot-channel` thread BEFORE deleting the
    // `threads` row so `ON DELETE SET NULL` never detaches private group/connector work items and
    // exposes them to Mobile (`bot.item.list`, `needs_you_count`, or APNs reminders).
    tx.execute("DELETE FROM bot_items WHERE thread_id = ?1", params![tid])
        .map_err(|err| map_sqlite_err(err, "bot_item"))?;
    let affected = tx
        .execute(
            "DELETE FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
            params![tid],
        )
        .map_err(|err| map_sqlite_err(err, "thread"))?;
    Ok(affected > 0)
}

pub(crate) fn count_enabled_bot_routines_conn(
    conn: &Connection,
    bot_id: &BotId,
) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM bot_routines WHERE bot_id = ?1 AND enabled = 1",
        params![bot_id.0],
        |row| row.get(0),
    )?;
    i64_to_u32(count, "bot_routines.enabled_count")
}

// ---------------------------------------------------------------------------
// Connection / Transaction Operations: Bot Side Threads & Run Initiator
// ---------------------------------------------------------------------------

pub(crate) fn get_bot_task_conn(
    conn: &Connection,
    thread_id: &ThreadId,
) -> Result<Option<BotTaskRecord>, StorageError> {
    let sql = format!(
        "SELECT {BOT_TASK_SELECT_COLUMNS}
         FROM threads t
         JOIN projects p ON p.id = t.project_id
         WHERE t.id = ?1
           AND t.bot_id IS NOT NULL
           AND t.thread_kind NOT IN ('user', 'bot-home')"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![thread_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_task_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn create_bot_side_thread_in_tx(
    tx: &Transaction<'_>,
    input: NewBotSideThread,
) -> Result<BotTaskRecord, StorageError> {
    if matches!(
        input.thread_kind,
        BotThreadKind::User | BotThreadKind::BotHome
    ) {
        return Err(StorageError::InvalidInput(
            "bot side thread must have kind bot-side-task, bot-routine, or bot-channel".to_owned(),
        ));
    }
    if input.default_agent_id.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot side thread default_agent_id must not be empty".to_owned(),
        ));
    }

    let bot_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM bots WHERE id = ?1",
            params![input.bot_id.0],
            |r| r.get(0),
        )
        .optional()?;
    if bot_exists.is_none() {
        return Err(StorageError::NotFound {
            entity: "bot",
            id: input.bot_id.0,
        });
    }

    let id = input
        .id
        .unwrap_or_else(|| ThreadId(format!("th_btask_{}", Uuid::new_v4())));
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    let archived_at = (input.task_state == BotTaskState::Archived).then(|| created_at.clone());

    tx.execute(
        "INSERT INTO threads (
            id, project_id, parent_thread_id, worktree_id, title,
            default_agent_id, default_instance_id, last_agent_id, last_instance_id, last_model_id,
            permission_mode, plan_mode, pinned, last_run_id, read_seq, read_at,
            created_at, updated_at, archived_at,
            bot_id, thread_kind, task_state, task_hold_reason, routine_id, silent_unread, bot_topic_started
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, NULL, NULL, NULL,
            ?8, 0, 0, NULL, 0, NULL,
            ?9, ?9, ?10,
            ?11, ?12, ?13, ?14, ?15, ?16, CASE WHEN ?12 IN ('queued','running') THEN 1 ELSE 0 END
         )",
        params![
            id.0,
            input.project_id.0,
            input.parent_thread_id.as_ref().map(|p| p.0.as_str()),
            input.worktree_id.as_ref().map(|w| w.0.as_str()),
            input.title,
            input.default_agent_id,
            input.default_instance_id,
            permission_mode_to_str(input.permission_mode),
            created_at,
            archived_at,
            input.bot_id.0,
            bot_thread_kind_to_str(input.thread_kind),
            bot_task_state_to_str(input.task_state),
            input.hold_reason,
            input.routine_id.as_ref().map(|r| r.0.as_str()),
            bool_to_i64(input.silent_unread),
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    get_bot_task_conn(tx, &id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_task",
        id: id.0,
    })
}

pub(crate) fn list_bot_tasks_conn(
    conn: &Connection,
    bot_id: &BotId,
    include_archived: bool,
) -> Result<Vec<BotTaskRecord>, StorageError> {
    let archived_filter = if include_archived {
        ""
    } else {
        " AND t.archived_at IS NULL AND COALESCE(t.task_state, 'idle') <> 'archived'"
    };
    let sql = format!(
        "SELECT {BOT_TASK_SELECT_COLUMNS}
         FROM threads t
         JOIN projects p ON p.id = t.project_id
         WHERE t.bot_id = ?1
           AND t.thread_kind NOT IN ('user', 'bot-home', 'bot-channel')
           {archived_filter}
         ORDER BY
           CASE t.task_state
             WHEN 'running' THEN 0
             WHEN 'queued' THEN 1
             WHEN 'idle' THEN 2
             ELSE 3
           END ASC,
           t.updated_at DESC,
           t.id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![bot_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_task_record(row)?);
    }
    Ok(out)
}

pub(crate) fn update_bot_task_state_in_tx(
    tx: &Transaction<'_>,
    thread_id: &ThreadId,
    state: BotTaskState,
    hold_reason: Option<String>,
    silent_unread: Option<bool>,
) -> Result<Option<BotTaskRecord>, StorageError> {
    let Some(existing) = get_bot_task_conn(tx, thread_id)? else {
        return Ok(None);
    };

    let now = now_utc_iso8601();
    let archived_at = match state {
        BotTaskState::Archived => existing.archived_at.clone().or_else(|| Some(now.clone())),
        BotTaskState::Running | BotTaskState::Queued | BotTaskState::Idle => None,
    };
    let next_silent_unread = silent_unread.unwrap_or(existing.silent_unread);

    tx.execute(
        "UPDATE threads
         SET task_state = ?1,
             task_hold_reason = ?2,
             silent_unread = ?3,
             archived_at = ?4,
             updated_at = ?5,
             bot_topic_started = MAX(bot_topic_started, ?7)
         WHERE id = ?6",
        params![
            bot_task_state_to_str(state),
            hold_reason,
            bool_to_i64(next_silent_unread),
            archived_at,
            now,
            thread_id.0,
            bool_to_i64(
                existing.has_conversation
                    || matches!(state, BotTaskState::Running | BotTaskState::Queued)
            ),
        ],
    )
    .map_err(|err| map_sqlite_err(err, "thread"))?;

    if state == BotTaskState::Archived {
        // Admission normally records the prompt. Keep it readable when an unstarted
        // task is archived, without admitting a run on archive or restore.
        let pending_prompt: Option<String> = tx.query_row(
            "SELECT json_extract(q.request_json, '$.prompt') FROM bot_side_task_queue q
             WHERE q.thread_id = ?1 AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = q.run_id)
               AND NOT EXISTS (SELECT 1 FROM thread_events e WHERE e.thread_id = q.thread_id AND e.kind = 'message-user')",
            params![thread_id.0], |row| row.get(0),
        ).optional()?;
        if let Some(text) = pending_prompt {
            super::events::append_event_in_tx(
                tx,
                &super::events::NewThreadEvent::new(
                    thread_id.clone(),
                    None,
                    pigcode_protocol::ThreadEventPayload::MessageUser {
                        text,
                        attachments: Vec::new(),
                        skill_refs: Vec::new(),
                    },
                ),
            )?;
        }
        tx.execute(
            "DELETE FROM bot_side_task_queue WHERE thread_id = ?1",
            params![thread_id.0],
        )?;
    }
    get_bot_task_conn(tx, thread_id)
}

pub(crate) fn count_active_bot_tasks_conn(
    conn: &Connection,
    bot_id: &BotId,
) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM threads
         WHERE bot_id = ?1
           AND thread_kind = 'bot-side-task'
           AND task_state IN ('running', 'queued')
           AND archived_at IS NULL",
        params![bot_id.0],
        |row| row.get(0),
    )?;
    i64_to_u32(count, "threads.active_bot_task_count")
}

pub(crate) fn count_running_bot_tasks_conn(
    conn: &Connection,
    bot_id: &BotId,
) -> Result<u32, StorageError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM threads
         WHERE bot_id = ?1
           AND thread_kind IN ('bot-side-task', 'bot-routine')
           AND (task_state = 'running'
                OR (task_state = 'queued'
                    AND (task_hold_reason IS NULL
                         OR task_hold_reason = ?2)))
           AND archived_at IS NULL",
        params![bot_id.0, super::bot_task_queue::DISPATCHING_QUEUE_TASK],
        |row| row.get(0),
    )?;
    i64_to_u32(count, "threads.running_bot_task_count")
}

pub(crate) fn is_project_bot_home_conn(
    conn: &Connection,
    project_id: &ProjectId,
) -> Result<Option<bool>, StorageError> {
    let raw: Option<i64> = conn
        .query_row(
            "SELECT COALESCE(is_bot_home, 0) FROM projects WHERE id = ?1",
            params![project_id.0],
            |row| row.get(0),
        )
        .optional()?;
    raw.map(|v| i64_to_bool(v, "projects.is_bot_home"))
        .transpose()
}

pub(crate) fn tag_run_initiator_conn(
    conn: &Connection,
    run_id: &RunId,
    initiator_kind: InitiatorKind,
    initiator_ref: Option<String>,
    root_run_id: Option<RunId>,
    handoff_depth: u8,
) -> Result<(), StorageError> {
    let affected = conn
        .execute(
            "UPDATE runs
             SET initiator_kind = ?1,
                 initiator_ref = ?2,
                 root_run_id = ?3,
                 handoff_depth = ?4
             WHERE id = ?5",
            params![
                initiator_kind_to_str(initiator_kind),
                initiator_ref,
                root_run_id.as_ref().map(|r| r.0.as_str()),
                i64::from(handoff_depth),
                run_id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "run"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "run",
            id: run_id.0.clone(),
        });
    }
    Ok(())
}

pub(crate) fn get_run_initiator_conn(
    conn: &Connection,
    run_id: &RunId,
) -> Result<Option<RunInitiatorMetadata>, StorageError> {
    let row: Option<(String, Option<String>, Option<String>, i64)> = conn
        .query_row(
            "SELECT initiator_kind, initiator_ref, root_run_id, handoff_depth
             FROM runs
             WHERE id = ?1",
            params![run_id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((kind_raw, initiator_ref, root_run_raw, depth_raw)) = row else {
        return Ok(None);
    };
    Ok(Some(RunInitiatorMetadata {
        initiator_kind: initiator_kind_from_str(&kind_raw)?,
        initiator_ref,
        root_run_id: root_run_raw.map(RunId),
        handoff_depth: i64_to_u8(depth_raw, "runs.handoff_depth")?,
    }))
}

// ---------------------------------------------------------------------------
// Connection / Transaction Operations: Bot Items & Transactional Outbox
// ---------------------------------------------------------------------------

pub(crate) fn get_bot_item_conn(
    conn: &Connection,
    item_id: &BotItemId,
) -> Result<Option<BotItemRecord>, StorageError> {
    let sql = format!("SELECT {BOT_ITEM_SELECT_COLUMNS} FROM bot_items WHERE id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![item_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_item_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn create_bot_item_in_tx(
    tx: &Transaction<'_>,
    input: NewBotItem,
) -> Result<BotItemRecord, StorageError> {
    if input.title.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot item title must not be empty".to_owned(),
        ));
    }

    let id = BotItemId(format!("item_{}", Uuid::new_v4()));
    let next_number: i64 = tx.query_row(
        "SELECT COALESCE(MAX(number), 0) + 1 FROM bot_items WHERE bot_id = ?1",
        params![input.bot_id.0],
        |row| row.get(0),
    )?;
    let now = now_utc_iso8601();
    let closed_at =
        matches!(input.status, BotItemStatus::Done | BotItemStatus::Canceled).then(|| now.clone());
    let question_json = input
        .question
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let source = if input.source.trim().is_empty() {
        "app".to_owned()
    } else {
        input.source
    };

    tx.execute(
        "INSERT INTO bot_items (
            id, bot_id, number, title, description, status, source, thread_id,
            question_json, wait_reason, close_note, snoozed_until, version,
            created_at, updated_at, closed_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, NULL, NULL, 1,
            ?11, ?11, ?12
         )",
        params![
            id.0,
            input.bot_id.0,
            next_number,
            input.title,
            input.description,
            bot_item_status_to_str(input.status),
            source,
            input.thread_id.as_ref().map(|t| t.0.as_str()),
            question_json,
            input.wait_reason,
            now,
            closed_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item"))?;

    let created_payload = serde_json::to_string(&json!({
        "number": next_number,
        "title": input.title,
        "status": bot_item_status_to_str(input.status),
        "source": source,
    }))?;
    tx.execute(
        "INSERT INTO bot_item_events (item_id, kind, actor, payload_json, outbox_state, created_at)
         VALUES (?1, 'created', ?2, ?3, 'none', ?4)",
        params![id.0, source, created_payload, now],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item_event"))?;

    let item = get_bot_item_conn(tx, &id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: id.0,
    })?;
    super::bot_reminders::refresh_bot_reminder(tx, None, &item)?;
    Ok(item)
}

pub(crate) fn list_bot_items_conn(
    conn: &Connection,
    bot_id: Option<&BotId>,
    only_needs_you: bool,
    include_closed: bool,
) -> Result<Vec<BotItemRecord>, StorageError> {
    list_bot_items_filtered_conn(conn, bot_id, only_needs_you, include_closed, false)
}

pub(crate) fn list_mobile_visible_bot_items_conn(
    conn: &Connection,
    bot_id: Option<&BotId>,
    only_needs_you: bool,
    include_closed: bool,
) -> Result<Vec<BotItemRecord>, StorageError> {
    list_bot_items_filtered_conn(conn, bot_id, only_needs_you, include_closed, true)
}

fn list_bot_items_filtered_conn(
    conn: &Connection,
    bot_id: Option<&BotId>,
    only_needs_you: bool,
    include_closed: bool,
    mobile_visible_only: bool,
) -> Result<Vec<BotItemRecord>, StorageError> {
    let mut sql = if mobile_visible_only {
        format!(
            "SELECT {BOT_ITEM_ALIASED_SELECT_COLUMNS}
             FROM bot_items i
             LEFT JOIN threads t ON t.id = i.thread_id
             WHERE (i.thread_id IS NULL OR (t.id IS NOT NULL AND COALESCE(t.thread_kind, '') != 'bot-channel'))
               AND NOT EXISTS (
                   SELECT 1 FROM bot_action_approvals a
                   WHERE a.item_id = i.id AND a.kind = 'precheck'
               )"
        )
    } else {
        format!("SELECT {BOT_ITEM_ALIASED_SELECT_COLUMNS} FROM bot_items i WHERE 1 = 1")
    };
    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::new();

    if let Some(bid) = bot_id {
        sql.push_str(" AND i.bot_id = ?");
        bind_vals.push(rusqlite::types::Value::Text(bid.0.clone()));
    }
    if only_needs_you {
        let now = now_utc_iso8601();
        sql.push_str(
            " AND i.status = 'needs-you'
              AND (
                  i.snoozed_until IS NULL
                  OR (
                      i.snoozed_until <= ?
                      AND unixepoch(i.snoozed_until, 'subsec') IS NOT NULL
                  )
              )",
        );
        bind_vals.push(rusqlite::types::Value::Text(now));
    } else if !include_closed {
        sql.push_str(" AND i.status NOT IN ('done', 'canceled')");
    }
    sql.push_str(" ORDER BY i.updated_at DESC, i.number DESC, i.id DESC LIMIT 500");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_vals))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_item_record(row)?);
    }
    Ok(out)
}

pub(crate) fn update_bot_item_in_tx(
    tx: &Transaction<'_>,
    item_id: &BotItemId,
    patch: BotItemPatch,
) -> Result<BotItemRecord, StorageError> {
    let existing = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;

    if patch.reject_host_owned && super::bot_approvals::is_host_owned_item_conn(tx, &existing)? {
        return Err(StorageError::InvalidInput(
            "host-owned approval or safety items cannot be modified by Bot tools".to_owned(),
        ));
    }

    if let Some(expected) = patch.expected_version
        && expected != existing.version
    {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!(
                "version mismatch for {}: expected {expected}, found {}",
                item_id.0, existing.version
            ),
        });
    }

    if let Some(ref title) = patch.title
        && title.trim().is_empty()
    {
        return Err(StorageError::InvalidInput(
            "bot item title must not be empty".to_owned(),
        ));
    }

    let now = now_utc_iso8601();
    let title = patch.title.unwrap_or_else(|| existing.title.clone());
    let description = patch
        .description
        .unwrap_or_else(|| existing.description.clone());
    let status = patch.status.unwrap_or(existing.status);
    if let Some(actor @ ("handoff" | "channel" | "routine")) = patch.actor.as_deref() {
        if existing.source != actor {
            let msg = match actor {
                "handoff" => "群聊接力轮禁止修改或复用非接力来源的工作项",
                "channel" => "外部通道或群聊对话轮禁止修改或复用其它来源的工作项",
                _ => "例程运行禁止修改或复用其它来源的工作项",
            };
            return Err(StorageError::Forbidden(msg.to_owned()));
        }
        if matches!(
            existing.status,
            BotItemStatus::Done | BotItemStatus::Canceled
        ) {
            let msg = match actor {
                "handoff" => "群聊接力轮禁止修改已结束的工作项",
                "channel" => "外部通道或群聊对话轮禁止修改已结束的工作项",
                _ => "例程运行禁止修改已结束的工作项",
            };
            return Err(StorageError::Forbidden(msg.to_owned()));
        }
        if let Some(ref expected_tid) = patch.expected_thread_id
            && existing.thread_id.as_ref() != Some(expected_tid)
        {
            return Err(StorageError::Forbidden(
                "非交互会话禁止跨线程修改其它会话的工作项".to_owned(),
            ));
        }
    }
    if let Some(ref existing_tid) = existing.thread_id
        && let Some(ref requested_tid) = patch.thread_id
        && requested_tid.as_ref() != Some(existing_tid)
    {
        let existing_is_channel = tx
            .query_row(
                "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
                params![existing_tid.0],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some();
        if existing_is_channel {
            return Err(StorageError::InvalidInput(
                "禁止解绑或重绑桌面端专属群聊会话的工作项".to_owned(),
            ));
        }
    }
    if let Some(Some(ref requested_tid)) = patch.thread_id
        && existing.thread_id.as_ref() != Some(requested_tid)
    {
        let target_is_channel = tx
            .query_row(
                "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
                params![requested_tid.0],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some();
        if target_is_channel {
            return Err(StorageError::InvalidInput(
                "禁止将非群聊工作项重新绑定到桌面端专属群聊会话".to_owned(),
            ));
        }
    }
    let thread_id = patch
        .thread_id
        .unwrap_or_else(|| existing.thread_id.clone());
    let question_updated = patch.question.is_some();
    let question = patch.question.unwrap_or_else(|| existing.question.clone());
    let wait_reason = patch
        .wait_reason
        .unwrap_or_else(|| existing.wait_reason.clone());
    let close_note = patch
        .close_note
        .unwrap_or_else(|| existing.close_note.clone());
    let snoozed_until = match patch.snoozed_until {
        Some(explicit) => canonicalize_optional_rfc3339_utc(explicit.as_deref(), "snoozed_until")?,
        None if status != BotItemStatus::NeedsYou => None,
        None => existing.snoozed_until.clone(),
    };
    let closed_at = if matches!(status, BotItemStatus::Done | BotItemStatus::Canceled) {
        existing.closed_at.clone().or_else(|| Some(now.clone()))
    } else {
        None
    };

    let next_version = existing.version.saturating_add(1);
    let question_json = question.as_ref().map(serde_json::to_string).transpose()?;

    let affected = tx
        .execute(
            "UPDATE bot_items
             SET title = ?1,
                 description = ?2,
                 status = ?3,
                 thread_id = ?4,
                 question_json = ?5,
                 wait_reason = ?6,
                 close_note = ?7,
                 snoozed_until = ?8,
                 version = ?9,
                 updated_at = ?10,
                 closed_at = ?11
             WHERE id = ?12 AND version = ?13",
            params![
                title,
                description,
                bot_item_status_to_str(status),
                thread_id.as_ref().map(|t| t.0.as_str()),
                question_json,
                wait_reason,
                close_note,
                snoozed_until,
                u64_to_i64(next_version, "bot_items.version")?,
                now,
                closed_at,
                item_id.0,
                u64_to_i64(existing.version, "bot_items.version")?,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_item"))?;

    if affected == 0 {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!("concurrent version modification on {}", item_id.0),
        });
    }

    let event_kind = if status == BotItemStatus::NeedsYou
        && (existing.status != BotItemStatus::NeedsYou || question_updated)
    {
        "asked"
    } else if status == BotItemStatus::Done && existing.status != BotItemStatus::Done {
        "task_done"
    } else if status != existing.status {
        "status"
    } else {
        "comment"
    };
    let actor = patch.actor.unwrap_or_else(|| "system".to_owned());
    let event_payload = serde_json::to_string(&json!({
        "fromStatus": bot_item_status_to_str(existing.status),
        "toStatus": bot_item_status_to_str(status),
        "title": title,
        "waitReason": wait_reason,
        "closeNote": close_note,
        "version": next_version,
    }))?;
    tx.execute(
        "INSERT INTO bot_item_events (item_id, kind, actor, payload_json, outbox_state, created_at)
         VALUES (?1, ?2, ?3, ?4, 'none', ?5)",
        params![item_id.0, event_kind, actor, event_payload, now],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item_event"))?;

    let item = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;
    super::bot_reminders::refresh_bot_reminder(tx, Some(&existing), &item)?;
    Ok(item)
}

pub(crate) fn answer_bot_item_in_tx(
    tx: &Transaction<'_>,
    item_id: &BotItemId,
    expected_version: Option<u64>,
    selected_option_index: Option<u32>,
    text: Option<String>,
    actor: &str,
) -> Result<BotItemRecord, StorageError> {
    let trimmed_text = text.and_then(|raw| {
        let trimmed = raw.trim().to_owned();
        (!trimmed.is_empty()).then_some(trimmed)
    });
    if selected_option_index.is_none() && trimmed_text.is_none() {
        return Err(StorageError::InvalidInput(
            "bot item answer requires selected_option_index or non-empty text".to_owned(),
        ));
    }

    let existing = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;

    if let Some(expected) = expected_version
        && expected != existing.version
    {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!(
                "version mismatch for {}: expected {expected}, found {}",
                item_id.0, existing.version
            ),
        });
    }

    if existing.status != BotItemStatus::NeedsYou {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!(
                "cannot answer bot item {} in status '{}'; expected 'needs-you'",
                item_id.0,
                bot_item_status_to_str(existing.status)
            ),
        });
    }

    let selected_option_label = if let Some(idx) = selected_option_index {
        let question = existing.question.as_ref().ok_or_else(|| {
            StorageError::InvalidInput(format!(
                "bot item {} has no question options to select",
                item_id.0
            ))
        })?;
        if question.options.is_empty() {
            return Err(StorageError::InvalidInput(format!(
                "bot item {} question defines no selectable options",
                item_id.0
            )));
        }
        let label = question.options.get(idx as usize).cloned().ok_or_else(|| {
            StorageError::InvalidInput(format!(
                "selected_option_index {idx} out of range (options len = {})",
                question.options.len()
            ))
        })?;
        Some(label)
    } else {
        if let Some(ref question) = existing.question
            && !question.allow_free_text
        {
            return Err(StorageError::InvalidInput(format!(
                "bot item {} question disallows free-text answers without selecting an option",
                item_id.0
            )));
        }
        None
    };

    let now = now_utc_iso8601();
    let next_version = existing.version.saturating_add(1);
    let affected = tx
        .execute(
            "UPDATE bot_items
             SET status = 'working',
                 snoozed_until = NULL,
                 version = ?1,
                 updated_at = ?2
             WHERE id = ?3 AND version = ?4 AND status = 'needs-you'",
            params![
                u64_to_i64(next_version, "bot_items.version")?,
                now,
                item_id.0,
                u64_to_i64(existing.version, "bot_items.version")?,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_item"))?;

    if affected == 0 {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!("concurrent version modification on {}", item_id.0),
        });
    }

    let actor_name = if actor.trim().is_empty() {
        "owner"
    } else {
        actor
    };
    let answer_payload = serde_json::to_string(&json!({
        "selectedOptionIndex": selected_option_index,
        "selectedOptionLabel": selected_option_label,
        "text": trimmed_text,
        "itemNumber": existing.number,
        "itemTitle": existing.title,
        "version": next_version,
    }))?;

    // Transactional Outbox: atomically enqueue wakeup event with `outbox_state = 'owed'`.
    tx.execute(
        "INSERT INTO bot_item_events (item_id, kind, actor, payload_json, outbox_state, created_at)
         VALUES (?1, 'answered', ?2, ?3, 'owed', ?4)",
        params![item_id.0, actor_name, answer_payload, now],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item_event"))?;

    let item = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;
    super::bot_reminders::refresh_bot_reminder(tx, Some(&existing), &item)?;
    Ok(item)
}

pub(crate) fn snooze_bot_item_in_tx(
    tx: &Transaction<'_>,
    item_id: &BotItemId,
    snoozed_until: String,
) -> Result<BotItemRecord, StorageError> {
    let canonical_snoozed_until = canonicalize_rfc3339_utc(&snoozed_until, "snoozed_until")?;
    let existing = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;
    if existing.status != BotItemStatus::NeedsYou {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!(
                "cannot snooze bot item {} in status '{}'; expected 'needs-you'",
                item_id.0,
                bot_item_status_to_str(existing.status)
            ),
        });
    }

    let now = now_utc_iso8601();
    let next_version = existing.version.saturating_add(1);
    let affected = tx
        .execute(
            "UPDATE bot_items
             SET snoozed_until = ?1,
                 version = ?2,
                 updated_at = ?3
             WHERE id = ?4 AND version = ?5 AND status = 'needs-you'",
            params![
                canonical_snoozed_until,
                u64_to_i64(next_version, "bot_items.version")?,
                now,
                item_id.0,
                u64_to_i64(existing.version, "bot_items.version")?,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_item"))?;
    if affected == 0 {
        return Err(StorageError::Conflict {
            entity: "bot_item",
            message: format!("concurrent modification while snoozing {}", item_id.0),
        });
    }

    let payload = serde_json::to_string(&json!({
        "snoozedUntil": canonical_snoozed_until,
        "version": next_version,
    }))?;
    tx.execute(
        "INSERT INTO bot_item_events (item_id, kind, actor, payload_json, outbox_state, created_at)
         VALUES (?1, 'comment', 'owner', ?2, 'none', ?3)",
        params![item_id.0, payload, now],
    )
    .map_err(|err| map_sqlite_err(err, "bot_item_event"))?;

    let item = get_bot_item_conn(tx, item_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_item",
        id: item_id.0.clone(),
    })?;
    super::bot_reminders::refresh_bot_reminder(tx, Some(&existing), &item)?;
    Ok(item)
}

pub(crate) fn claim_owed_bot_item_events_conn(
    conn: &Connection,
    limit: u32,
) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
    claim_owed_bot_item_events_after_for_bot_conn(conn, None, None, limit)
}

pub(crate) fn claim_owed_bot_item_events_after_conn(
    conn: &Connection,
    after_event_id: Option<i64>,
    limit: u32,
) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
    claim_owed_bot_item_events_after_for_bot_conn(conn, None, after_event_id, limit)
}

pub(crate) fn claim_owed_bot_item_events_after_for_bot_conn(
    conn: &Connection,
    bot_id: Option<&BotId>,
    after_event_id: Option<i64>,
    limit: u32,
) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let effective_limit = i64::from(limit.min(MAX_BOT_LOG_LIMIT));
    let mut out = Vec::new();
    let bot_filter = bot_id.map(|id| id.0.as_str());
    let mut stmt = conn.prepare(
        "SELECT e.id, e.item_id, i.bot_id, i.number, i.thread_id,
                e.kind, e.actor, e.payload_json, e.created_at
         FROM bot_item_events e
         JOIN bot_items i ON i.id = e.item_id
         WHERE e.outbox_state = 'owed'
           AND NOT EXISTS (SELECT 1 FROM bot_action_approvals p
                           WHERE p.item_id = i.id AND p.kind = 'precheck')
           AND (?1 IS NULL OR i.bot_id = ?1)
           AND (?2 IS NULL OR e.id > ?2)
         ORDER BY e.id ASC
         LIMIT ?3",
    )?;
    let mut rows = stmt.query(params![bot_filter, after_event_id, effective_limit])?;
    while let Some(row) = rows.next()? {
        let number_raw: i64 = row.get(3)?;
        let payload_raw: String = row.get(7)?;
        out.push(BotItemOutboxEvent {
            event_id: row.get(0)?,
            item_id: BotItemId(row.get(1)?),
            bot_id: BotId(row.get(2)?),
            item_number: i64_to_u32(number_raw, "bot_items.number")?,
            thread_id: row.get::<_, Option<String>>(4)?.map(ThreadId),
            kind: row.get(5)?,
            actor: row.get(6)?,
            payload: serde_json::from_str(&payload_raw)?,
            created_at: row.get(8)?,
        });
    }
    Ok(out)
}

pub(crate) fn mark_bot_item_event_sent_conn(
    conn: &Connection,
    event_id: i64,
) -> Result<(), StorageError> {
    let affected = conn
        .execute(
            "UPDATE bot_item_events
             SET outbox_state = 'sent'
             WHERE id = ?1 AND outbox_state IN ('owed', 'sent')",
            params![event_id],
        )
        .map_err(|err| map_sqlite_err(err, "bot_item_event"))?;
    if affected == 0 {
        let state: Option<String> = conn
            .query_row(
                "SELECT outbox_state FROM bot_item_events WHERE id = ?1",
                params![event_id],
                |r| r.get(0),
            )
            .optional()?;
        return match state {
            Some(other) => Err(StorageError::Conflict {
                entity: "bot_item_event",
                message: format!(
                    "bot_item_event {event_id} has outbox_state '{other}' and cannot be marked sent"
                ),
            }),
            None => Err(StorageError::NotFound {
                entity: "bot_item_event",
                id: event_id.to_string(),
            }),
        };
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Connection / Transaction Operations: Bot Routines & Execution Ledger
// ---------------------------------------------------------------------------

pub(crate) fn get_bot_routine_conn(
    conn: &Connection,
    routine_id: &BotRoutineId,
) -> Result<Option<BotRoutineRecord>, StorageError> {
    let sql = format!("SELECT {BOT_ROUTINE_SELECT_COLUMNS} FROM bot_routines r WHERE r.id = ?1");
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![routine_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_routine_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn get_bot_routine_run_conn(
    conn: &Connection,
    routine_run_id: &BotRoutineRunId,
) -> Result<Option<BotRoutineRunRecord>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT id, routine_id, scheduled_instant, run_id, status, summary, started_at, finished_at
         FROM bot_routine_runs
         WHERE id = ?1",
    )?;
    let mut rows = stmt.query(params![routine_run_id.0])?;
    match rows.next()? {
        Some(row) => Ok(Some(row_to_bot_routine_run_record(row)?)),
        None => Ok(None),
    }
}

pub(crate) fn upsert_bot_routine_in_tx(
    tx: &Transaction<'_>,
    input: UpsertBotRoutine,
    max_enabled_cap: Option<u32>,
) -> Result<BotRoutineRecord, StorageError> {
    if input.name.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot routine name must not be empty".to_owned(),
        ));
    }
    if input.prompt.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot routine prompt must not be empty".to_owned(),
        ));
    }
    if !matches!(input.created_by.as_str(), "owner" | "bot") {
        return Err(StorageError::InvalidInput(format!(
            "bot routine created_by must be 'owner' or 'bot', got '{}'",
            input.created_by
        )));
    }
    let timezone = if input.timezone.trim().is_empty() {
        "UTC".to_owned()
    } else {
        input.timezone
    };
    let canonical_next_run_at =
        canonicalize_optional_rfc3339_utc(input.next_run_at.as_deref(), "next_run_at")?;
    let skill_refs_json = serde_json::to_string(&input.skill_refs)?;
    let now = now_utc_iso8601();

    if let Some(ref existing_id) = input.id
        && let Some(existing) = get_bot_routine_conn(tx, existing_id)?
    {
        if existing.bot_id != input.bot_id {
            return Err(StorageError::Forbidden(format!(
                "routine {} belongs to bot {}, not {}",
                existing_id.0, existing.bot_id.0, input.bot_id.0
            )));
        }
        if input.enabled
            && !existing.enabled
            && let Some(cap) = max_enabled_cap
        {
            let enabled_count = count_enabled_bot_routines_conn(tx, &input.bot_id)?;
            if enabled_count >= cap {
                return Err(StorageError::Conflict {
                    entity: "bot_routine",
                    message: format!(
                        "bot `{}` already has {enabled_count} enabled routines (maximum {cap})",
                        input.bot_id.0
                    ),
                });
            }
        }
        let (next_failures, next_auto_paused_reason) = if input.enabled {
            (0u32, None)
        } else {
            (existing.consecutive_failures, existing.auto_paused_reason)
        };
        let model_changed = existing.agent_id != input.agent_id
            || existing.instance_id != input.instance_id
            || existing.model_id != input.model_id
            || existing.effort != input.effort;
        let next_quota_hold_until = if model_changed || (input.enabled && !existing.enabled) {
            None
        } else {
            existing.quota_hold_until
        };
        tx.execute(
            "UPDATE bot_routines
             SET name = ?1,
                 enabled = ?2,
                 trigger_kind = ?3,
                 schedule_spec = ?4,
                 timezone = ?5,
                 precheck_cmd = ?6,
                 session_mode = ?7,
                 target_project_id = ?8,
                 unattended_override = ?9,
                 agent_id = ?10,
                 instance_id = ?11,
                 model_id = ?12,
                 effort = ?13,
                 prompt = ?14,
                 skill_refs_json = ?15,
                 missed_run_policy = ?16,
                 next_run_at = ?17,
                 quota_hold_until = ?18,
                 consecutive_failures = ?19,
                 auto_paused_reason = ?20,
                 updated_at = ?21
             WHERE id = ?22",
            params![
                input.name,
                bool_to_i64(input.enabled),
                routine_trigger_kind_to_str(input.trigger_kind),
                input.schedule_spec,
                timezone,
                input.precheck_cmd,
                routine_session_mode_to_str(input.session_mode),
                input.target_project_id.as_ref().map(|p| p.0.as_str()),
                input.unattended_override.map(unattended_policy_to_str),
                input.agent_id,
                input.instance_id,
                input.model_id,
                input.effort,
                input.prompt,
                skill_refs_json,
                routine_missed_policy_to_str(input.missed_run_policy),
                canonical_next_run_at,
                next_quota_hold_until,
                i64::from(next_failures),
                next_auto_paused_reason,
                now,
                existing_id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;

        return get_bot_routine_conn(tx, existing_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "bot_routine",
            id: existing_id.0.clone(),
        });
    }

    if input.enabled
        && let Some(cap) = max_enabled_cap
    {
        let enabled_count = count_enabled_bot_routines_conn(tx, &input.bot_id)?;
        if enabled_count >= cap {
            return Err(StorageError::Conflict {
                entity: "bot_routine",
                message: format!(
                    "bot `{}` already has {enabled_count} enabled routines (maximum {cap})",
                    input.bot_id.0
                ),
            });
        }
    }

    let id = input
        .id
        .unwrap_or_else(|| BotRoutineId(format!("rtn_{}", Uuid::new_v4())));
    tx.execute(
        "INSERT INTO bot_routines (
            id, bot_id, name, enabled, created_by, trigger_kind, schedule_spec,
            timezone, event_filter_json, precheck_cmd, session_mode, routine_thread_id,
            target_project_id, unattended_override, agent_id, instance_id, model_id, effort,
            prompt, skill_refs_json,
            missed_run_policy, grace_secs, pending_slot, next_run_at, quota_hold_until,
            consecutive_failures, auto_paused_reason, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, NULL, ?9, ?10, NULL,
            ?11, ?12, ?13, ?14, ?15, ?16,
            ?17, ?18,
            ?19, 600, NULL, ?20, NULL,
            0, NULL, ?21, ?21
         )",
        params![
            id.0,
            input.bot_id.0,
            input.name,
            bool_to_i64(input.enabled),
            input.created_by,
            routine_trigger_kind_to_str(input.trigger_kind),
            input.schedule_spec,
            timezone,
            input.precheck_cmd,
            routine_session_mode_to_str(input.session_mode),
            input.target_project_id.as_ref().map(|p| p.0.as_str()),
            input.unattended_override.map(unattended_policy_to_str),
            input.agent_id,
            input.instance_id,
            input.model_id,
            input.effort,
            input.prompt,
            skill_refs_json,
            routine_missed_policy_to_str(input.missed_run_policy),
            canonical_next_run_at,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "bot_routine"))?;

    get_bot_routine_conn(tx, &id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_routine",
        id: id.0,
    })
}

pub(crate) fn list_bot_routines_conn(
    conn: &Connection,
    bot_id: &BotId,
) -> Result<Vec<BotRoutineRecord>, StorageError> {
    let sql = format!(
        "SELECT {BOT_ROUTINE_SELECT_COLUMNS}
         FROM bot_routines r
         WHERE r.bot_id = ?1
         ORDER BY r.created_at ASC, r.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![bot_id.0])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_routine_record(row)?);
    }
    Ok(out)
}

pub(crate) fn list_recent_bot_routine_runs_conn(
    conn: &Connection,
    bot_id: &BotId,
    limit: u32,
) -> Result<Vec<BotRoutineRunRecord>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let effective_limit = i64::from(limit.min(MAX_BOT_LOG_LIMIT));
    let mut stmt = conn.prepare(
        "SELECT rr.id, rr.routine_id, rr.scheduled_instant, rr.run_id, rr.status,
                rr.summary, rr.started_at, rr.finished_at
         FROM bot_routine_runs rr
         JOIN bot_routines r ON r.id = rr.routine_id
         WHERE r.bot_id = ?1
         ORDER BY rr.started_at DESC, rr.rowid DESC
         LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![bot_id.0, effective_limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_routine_run_record(row)?);
    }
    Ok(out)
}

pub(crate) fn toggle_bot_routine_in_tx(
    tx: &Transaction<'_>,
    routine_id: &BotRoutineId,
    enabled: bool,
    next_run_at: Option<String>,
    max_enabled_cap: Option<u32>,
) -> Result<Option<BotRoutineRecord>, StorageError> {
    let canonical_next_run_at =
        canonicalize_optional_rfc3339_utc(next_run_at.as_deref(), "next_run_at")?;
    let Some(existing) = get_bot_routine_conn(tx, routine_id)? else {
        return Ok(None);
    };

    let now = now_utc_iso8601();
    if enabled {
        if !existing.enabled
            && let Some(cap) = max_enabled_cap
        {
            let enabled_count = count_enabled_bot_routines_conn(tx, &existing.bot_id)?;
            if enabled_count >= cap {
                return Err(StorageError::Conflict {
                    entity: "bot_routine",
                    message: format!(
                        "bot `{}` already has {enabled_count} enabled routines (maximum {cap})",
                        existing.bot_id.0
                    ),
                });
            }
        }
        let effective_next = canonical_next_run_at.or(existing.next_run_at);
        tx.execute(
            "UPDATE bot_routines
             SET enabled = 1,
                 next_run_at = ?1,
                 consecutive_failures = 0,
                 auto_paused_reason = NULL,
                 updated_at = ?2
             WHERE id = ?3",
            params![effective_next, now, routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    } else {
        tx.execute(
            "UPDATE bot_routines
             SET enabled = 0,
                 next_run_at = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![canonical_next_run_at, now, routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    }

    get_bot_routine_conn(tx, routine_id)
}

pub(crate) fn set_bot_routine_thread_in_tx(
    tx: &Transaction<'_>,
    routine_id: &BotRoutineId,
    thread_id: Option<ThreadId>,
) -> Result<Option<BotRoutineRecord>, StorageError> {
    let now = now_utc_iso8601();
    let affected = tx
        .execute(
            "UPDATE bot_routines
             SET routine_thread_id = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![thread_id.as_ref().map(|t| t.0.as_str()), now, routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    if affected == 0 {
        return Ok(None);
    }
    get_bot_routine_conn(tx, routine_id)
}

pub(crate) fn delete_bot_routine_conn(
    conn: &Connection,
    routine_id: &BotRoutineId,
) -> Result<bool, StorageError> {
    let affected = conn
        .execute(
            "DELETE FROM bot_routines WHERE id = ?1",
            params![routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    Ok(affected > 0)
}

pub(crate) fn list_due_bot_routines_conn(
    conn: &Connection,
    now_utc: &str,
    limit: u32,
) -> Result<Vec<BotRoutineRecord>, StorageError> {
    let canonical_now = canonicalize_rfc3339_utc(now_utc, "now_utc")?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let effective_limit = i64::from(limit.min(MAX_BOT_LOG_LIMIT));
    let sql = format!(
        "SELECT {BOT_ROUTINE_SELECT_COLUMNS}
         FROM bot_routines r
         JOIN bots b ON b.id = r.bot_id
         WHERE r.enabled = 1
           AND b.paused = 0
           AND b.archived_at IS NULL
           AND r.next_run_at IS NOT NULL
           AND r.next_run_at <= ?1
           AND unixepoch(r.next_run_at, 'subsec') IS NOT NULL
           AND (
               r.quota_hold_until IS NULL
               OR (
                   r.quota_hold_until <= ?1
                   AND unixepoch(r.quota_hold_until, 'subsec') IS NOT NULL
               )
           )
         ORDER BY r.next_run_at ASC, r.id ASC
         LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![canonical_now, effective_limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_routine_record(row)?);
    }
    Ok(out)
}

pub(crate) fn try_claim_routine_slot_in_tx(
    tx: &Transaction<'_>,
    routine_id: &BotRoutineId,
    scheduled_instant: &str,
    next_run_at: Option<&str>,
) -> Result<Option<BotRoutineRunRecord>, StorageError> {
    let canonical_slot = canonicalize_routine_slot(scheduled_instant)?;
    let canonical_next_run_at = canonicalize_optional_rfc3339_utc(next_run_at, "next_run_at")?;

    let routine_exists: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM bot_routines WHERE id = ?1",
            params![routine_id.0],
            |r| r.get(0),
        )
        .optional()?;
    if routine_exists.is_none() {
        return Err(StorageError::NotFound {
            entity: "bot_routine",
            id: routine_id.0.clone(),
        });
    }

    let run_record_id = BotRoutineRunId(format!("rrun_{}", Uuid::new_v4()));
    let now = now_utc_iso8601();

    let inserted = tx
        .execute(
            "INSERT OR IGNORE INTO bot_routine_runs (
                id, routine_id, scheduled_instant, run_id, status, summary, started_at, finished_at
             ) VALUES (?1, ?2, ?3, NULL, 'running', NULL, ?4, NULL)",
            params![run_record_id.0, routine_id.0, canonical_slot, now],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine_run"))?;

    if inserted == 0 {
        // If a non-manual scheduled slot already exists in `bot_routine_runs` (e.g. NTP backward
        // step or re-enabled `once` routine with the same timestamp) while `bot_routines.next_run_at`
        // is still pinned to this exact slot, advance `next_run_at` so `tick_at` does not spin
        // retrying the duplicate slot until `grace_secs` expires. Guarded by `next_run_at = ?1` so a
        // concurrent duplicate claim after an already-advanced slot never clobbers the newer value.
        if !canonical_slot.starts_with("manual:") {
            tx.execute(
                "UPDATE bot_routines
                 SET enabled = CASE
                         WHEN trigger_kind = 'once' THEN 0
                         ELSE enabled
                     END,
                     next_run_at = CASE
                         WHEN trigger_kind = 'once' THEN NULL
                         ELSE ?2
                     END,
                     updated_at = ?3
                 WHERE id = ?4 AND next_run_at = ?1",
                params![canonical_slot, canonical_next_run_at, now, routine_id.0],
            )
            .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
        }
        return Ok(None);
    }

    tx.execute(
        "UPDATE bot_routines
         SET pending_slot = ?1,
             enabled = CASE
                 WHEN trigger_kind = 'once' AND ?1 NOT LIKE 'manual:%' THEN 0
                 ELSE enabled
             END,
             next_run_at = CASE
                 WHEN ?1 LIKE 'manual:%' THEN next_run_at
                 WHEN trigger_kind = 'once' THEN NULL
                 ELSE ?2
             END,
             updated_at = ?3
         WHERE id = ?4",
        params![canonical_slot, canonical_next_run_at, now, routine_id.0],
    )
    .map_err(|err| map_sqlite_err(err, "bot_routine"))?;

    let record =
        get_bot_routine_run_conn(tx, &run_record_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "bot_routine_run",
            id: run_record_id.0,
        })?;
    Ok(Some(record))
}

pub(crate) fn attach_routine_run_id_in_tx(
    tx: &Transaction<'_>,
    routine_run_id: &BotRoutineRunId,
    run_id: &RunId,
) -> Result<BotRoutineRunRecord, StorageError> {
    let existing_run =
        get_bot_routine_run_conn(tx, routine_run_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "bot_routine_run",
            id: routine_run_id.0.clone(),
        })?;
    if existing_run.status != BotRoutineRunStatus::Running {
        return Err(StorageError::Conflict {
            entity: "bot_routine_run",
            message: format!(
                "cannot attach run_id to finalized routine run {} (status '{}')",
                routine_run_id.0,
                routine_run_status_to_str(existing_run.status)
            ),
        });
    }

    let affected = tx
        .execute(
            "UPDATE bot_routine_runs
             SET run_id = ?1
             WHERE id = ?2 AND status = 'running'",
            params![run_id.0, routine_run_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine_run"))?;
    if affected == 0 {
        return Err(StorageError::Conflict {
            entity: "bot_routine_run",
            message: format!(
                "concurrent finalization while attaching run_id to {}",
                routine_run_id.0
            ),
        });
    }

    get_bot_routine_run_conn(tx, routine_run_id)?.ok_or_else(|| StorageError::NotFound {
        entity: "bot_routine_run",
        id: routine_run_id.0.clone(),
    })
}

pub(crate) fn finish_routine_run_in_tx(
    tx: &Transaction<'_>,
    routine_run_id: &BotRoutineRunId,
    status: BotRoutineRunStatus,
    run_id: Option<RunId>,
    summary: Option<String>,
    fatigue_threshold: u32,
) -> Result<(BotRoutineRunRecord, Option<BotRoutineRecord>, bool), StorageError> {
    if status == BotRoutineRunStatus::Running {
        return Err(StorageError::InvalidInput(
            "finish_routine_run requires a terminal BotRoutineRunStatus, not 'running'".to_owned(),
        ));
    }

    let existing_run =
        get_bot_routine_run_conn(tx, routine_run_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "bot_routine_run",
            id: routine_run_id.0.clone(),
        })?;
    if existing_run.status != BotRoutineRunStatus::Running {
        return Err(StorageError::Conflict {
            entity: "bot_routine_run",
            message: format!(
                "routine run {} is already finalized with status '{}'",
                routine_run_id.0,
                routine_run_status_to_str(existing_run.status)
            ),
        });
    }

    let now = now_utc_iso8601();
    let affected = tx
        .execute(
            "UPDATE bot_routine_runs
             SET status = ?1,
                 run_id = COALESCE(?2, run_id),
                 summary = ?3,
                 finished_at = ?4
             WHERE id = ?5 AND status = 'running'",
            params![
                routine_run_status_to_str(status),
                run_id.as_ref().map(|r| r.0.as_str()),
                summary,
                now,
                routine_run_id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine_run"))?;
    if affected == 0 {
        return Err(StorageError::Conflict {
            entity: "bot_routine_run",
            message: format!(
                "concurrent finalization on routine run {}",
                routine_run_id.0
            ),
        });
    }

    let mut just_auto_paused = false;
    let updated_routine = if let Some(routine) = get_bot_routine_conn(tx, &existing_run.routine_id)?
    {
        let (next_enabled, next_failures, next_auto_paused_reason) = match status {
            BotRoutineRunStatus::Failed => {
                let failures = routine.consecutive_failures.saturating_add(1);
                if fatigue_threshold > 0 && failures >= fatigue_threshold {
                    if routine.enabled {
                        just_auto_paused = true;
                    }
                    (
                        false,
                        failures,
                        Some(format!("连续失败 {failures} 次，已自动熔断暂停")),
                    )
                } else {
                    (routine.enabled, failures, routine.auto_paused_reason)
                }
            }
            BotRoutineRunStatus::QuietOk | BotRoutineRunStatus::Notified => {
                (routine.enabled, 0, routine.auto_paused_reason)
            }
            BotRoutineRunStatus::SkippedPrecheck
            | BotRoutineRunStatus::SkippedQuota
            | BotRoutineRunStatus::SkippedEstop => (
                routine.enabled,
                routine.consecutive_failures,
                routine.auto_paused_reason,
            ),
            BotRoutineRunStatus::Running => unreachable!("Running status rejected above"),
        };

        tx.execute(
            "UPDATE bot_routines
             SET enabled = ?1,
                 consecutive_failures = ?2,
                 auto_paused_reason = ?3,
                 pending_slot = CASE WHEN pending_slot = ?4 THEN NULL ELSE pending_slot END,
                 updated_at = ?5
             WHERE id = ?6",
            params![
                bool_to_i64(next_enabled),
                i64::from(next_failures),
                next_auto_paused_reason,
                existing_run.scheduled_instant,
                now,
                routine.id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;

        get_bot_routine_conn(tx, &routine.id)?
    } else {
        None
    };

    let updated_run =
        get_bot_routine_run_conn(tx, routine_run_id)?.ok_or_else(|| StorageError::NotFound {
            entity: "bot_routine_run",
            id: routine_run_id.0.clone(),
        })?;
    Ok((updated_run, updated_routine, just_auto_paused))
}

pub(crate) fn settle_interrupted_routine_run_in_tx(
    tx: &Transaction<'_>,
    routine_run_id: &BotRoutineRunId,
    run_id: Option<RunId>,
    summary: Option<String>,
) -> Result<Option<BotRoutineRunRecord>, StorageError> {
    let Some(existing_run) = get_bot_routine_run_conn(tx, routine_run_id)? else {
        return Ok(None);
    };
    if existing_run.status != BotRoutineRunStatus::Running {
        return Ok(Some(existing_run));
    }

    let now = now_utc_iso8601();
    let affected = tx
        .execute(
            "UPDATE bot_routine_runs
             SET status = 'failed',
                 run_id = COALESCE(?1, run_id),
                 summary = COALESCE(?2, summary),
                 finished_at = COALESCE(finished_at, ?3)
             WHERE id = ?4 AND status = 'running'",
            params![
                run_id.as_ref().map(|r| r.0.as_str()),
                summary,
                now,
                routine_run_id.0,
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine_run"))?;
    if affected > 0 {
        tx.execute(
            "UPDATE bot_routines
             SET pending_slot = CASE WHEN pending_slot = ?1 THEN NULL ELSE pending_slot END,
                 updated_at = ?2
             WHERE id = ?3",
            params![
                existing_run.scheduled_instant,
                now,
                existing_run.routine_id.0
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    }

    get_bot_routine_run_conn(tx, routine_run_id)
}

pub(crate) fn advance_routine_next_run_if_enabled_in_tx(
    tx: &Transaction<'_>,
    routine_id: &BotRoutineId,
    next_run_at: Option<&str>,
    disable_if_none: bool,
) -> Result<bool, StorageError> {
    let canonical_next = canonicalize_optional_rfc3339_utc(next_run_at, "next_run_at")?;
    let now = now_utc_iso8601();
    let should_disable = disable_if_none && canonical_next.is_none();
    let affected = tx
        .execute(
            "UPDATE bot_routines
             SET next_run_at = ?1,
                 enabled = CASE WHEN ?2 = 1 THEN 0 ELSE enabled END,
                 updated_at = ?3
             WHERE id = ?4 AND enabled = 1",
            params![
                canonical_next,
                bool_to_i64(should_disable),
                now,
                routine_id.0
            ],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    Ok(affected > 0)
}

pub(crate) fn auto_pause_corrupt_routine_in_tx(
    tx: &Transaction<'_>,
    routine_id: &BotRoutineId,
    reason: &str,
) -> Result<bool, StorageError> {
    let now = now_utc_iso8601();
    let affected = tx
        .execute(
            "UPDATE bot_routines
             SET enabled = 0,
                 auto_paused_reason = ?1,
                 updated_at = ?2
             WHERE id = ?3 AND enabled = 1",
            params![reason, now, routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    Ok(affected > 0)
}

pub(crate) fn set_routine_quota_hold_conn(
    conn: &Connection,
    routine_id: &BotRoutineId,
    hold_until: Option<&str>,
) -> Result<(), StorageError> {
    let canonical_hold_until = canonicalize_optional_rfc3339_utc(hold_until, "quota_hold_until")?;
    let now = now_utc_iso8601();
    let affected = conn
        .execute(
            "UPDATE bot_routines
             SET quota_hold_until = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![canonical_hold_until, now, routine_id.0],
        )
        .map_err(|err| map_sqlite_err(err, "bot_routine"))?;
    if affected == 0 {
        return Err(StorageError::NotFound {
            entity: "bot_routine",
            id: routine_id.0.clone(),
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Connection Operations: Audit Log
// ---------------------------------------------------------------------------

pub(crate) fn append_bot_audit_event_conn(
    conn: &Connection,
    input: NewBotAuditEvent,
) -> Result<i64, StorageError> {
    if input.tool_name.trim().is_empty() {
        return Err(StorageError::InvalidInput(
            "bot audit event tool_name must not be empty".to_owned(),
        ));
    }
    if !matches!(input.decision.as_str(), "allow" | "ask" | "deny") {
        return Err(StorageError::InvalidInput(format!(
            "bot audit event decision must be 'allow', 'ask', or 'deny', got '{}'",
            input.decision
        )));
    }
    let created_at = input.created_at.unwrap_or_else(now_utc_iso8601);
    conn.execute(
        "INSERT INTO bot_audit_events (
            bot_id, run_id, initiator_kind, initiator_ref,
            tool_name, target_summary, decision, reason, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            input.bot_id.0,
            input.run_id.as_ref().map(|r| r.0.as_str()),
            initiator_kind_to_str(input.initiator_kind),
            input.initiator_ref,
            input.tool_name,
            input.target_summary,
            input.decision,
            input.reason,
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err(err, "bot_audit_event"))?;
    Ok(conn.last_insert_rowid())
}

pub(crate) fn list_bot_audit_events_conn(
    conn: &Connection,
    bot_id: &BotId,
    limit: u32,
) -> Result<Vec<BotAuditEventRecord>, StorageError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let effective_limit = i64::from(limit.min(MAX_BOT_LOG_LIMIT));
    let mut stmt = conn.prepare(
        "SELECT id, bot_id, run_id, initiator_kind, initiator_ref,
                tool_name, target_summary, decision, reason, created_at
         FROM bot_audit_events
         WHERE bot_id = ?1
         ORDER BY created_at DESC, id DESC
         LIMIT ?2",
    )?;
    let mut rows = stmt.query(params![bot_id.0, effective_limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(row_to_bot_audit_event_record(row)?);
    }
    Ok(out)
}

pub(crate) fn search_bot_thread_messages_conn(
    conn: &Connection,
    thread_ids: &[ThreadId],
    max_rows: u32,
) -> Result<Vec<BotThreadMessageRow>, StorageError> {
    if thread_ids.is_empty() || max_rows == 0 {
        return Ok(Vec::new());
    }
    let effective_limit = i64::from(max_rows.min(MAX_BOT_HISTORY_SCAN_ROWS));
    let placeholders = std::iter::repeat_n("?", thread_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT ti.thread_id, ti.kind, ti.position, ti.updated_seq, ti.text, te.created_at
         FROM thread_items ti
         LEFT JOIN thread_events te ON te.seq = ti.updated_seq
         WHERE ti.thread_id IN ({placeholders})
           AND ti.kind IN ('user_message', 'assistant_message')
           AND length(trim(ti.text, ' ' || char(9) || char(10) || char(13))) > 0
         ORDER BY ti.updated_seq DESC, ti.position DESC
         LIMIT ?"
    );

    let mut bind_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(thread_ids.len() + 1);
    for tid in thread_ids {
        bind_vals.push(rusqlite::types::Value::Text(tid.0.clone()));
    }
    bind_vals.push(rusqlite::types::Value::Integer(effective_limit));

    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(bind_vals))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let kind_raw: String = row.get(1)?;
        let updated_seq_raw: i64 = row.get(3)?;
        out.push(BotThreadMessageRow {
            thread_id: ThreadId(row.get(0)?),
            kind: ThreadItemKind::parse(&kind_raw)?,
            position: row.get(2)?,
            updated_seq: i64_to_u64(updated_seq_raw, "thread_items.updated_seq")?,
            text: row.get(4)?,
            created_at: row.get(5)?,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Async StorageHandle Facade
// ---------------------------------------------------------------------------

impl StorageHandle {
    /// Atomically creates a hidden `projects(is_bot_home=1)` row, the `bots` record, and its
    /// permanent `threads(thread_kind='bot-home')` conversation inside a single `IMMEDIATE` tx.
    pub async fn create_bot_with_home(
        &self,
        input: NewBotWithHome,
    ) -> Result<BotRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let bot = create_bot_with_home_in_tx(&tx, input)?;
            tx.commit()?;
            Ok(bot)
        })
        .await
    }

    /// Fetches a hydrated Bot record by ID.
    pub async fn get_bot(&self, bot_id: &BotId) -> Result<Option<BotRecord>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| get_bot_conn(conn, &id)).await
    }

    /// Fetches a hydrated Bot record by unique slug.
    pub async fn get_bot_by_slug(&self, slug: &str) -> Result<Option<BotRecord>, StorageError> {
        let slug = slug.to_owned();
        self.run(move |conn| get_bot_by_slug_conn(conn, &slug))
            .await
    }

    /// Fetches the owning hydrated Bot record for any Bot thread (home, side task, or routine).
    pub async fn get_bot_by_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<BotRecord>, StorageError> {
        let thread_id = thread_id.clone();
        self.run(move |conn| get_bot_by_thread_conn(conn, &thread_id))
            .await
    }

    /// Lists all Bots (optionally including archived ones) with live hydrated counts and preview.
    pub async fn list_bots(&self, include_archived: bool) -> Result<Vec<BotRecord>, StorageError> {
        self.run(move |conn| list_bots_conn(conn, include_archived))
            .await
    }

    /// Applies a partial configuration update to a Bot inside an `IMMEDIATE` transaction.
    pub async fn update_bot(
        &self,
        bot_id: BotId,
        patch: BotPatch,
    ) -> Result<Option<BotRecord>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = update_bot_in_tx(&tx, &bot_id, patch)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Atomically removes a Bot along with its hidden home project, Bot threads, items, audit
    /// events, and routines in FK-safe order, returning the authoritative list of purged threads
    /// when the Bot existed so callers can interrupt runs & revoke leases post-commit.
    pub async fn delete_bot_returning_purged_threads(
        &self,
        bot_id: &BotId,
    ) -> Result<Option<Vec<ThreadId>>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let purged = delete_bot_in_tx(&tx, &id)?;
            tx.commit()?;
            Ok(purged)
        })
        .await
    }

    /// Atomically removes a Bot along with its hidden home project, Bot threads, items, audit
    /// events, and routines in FK-safe order.
    pub async fn delete_bot(&self, bot_id: &BotId) -> Result<bool, StorageError> {
        Ok(self
            .delete_bot_returning_purged_threads(bot_id)
            .await?
            .is_some())
    }

    /// Counts enabled routines currently registered for `bot_id`.
    pub async fn count_enabled_bot_routines(&self, bot_id: &BotId) -> Result<u32, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| count_enabled_bot_routines_conn(conn, &id))
            .await
    }

    /// Atomically rotates a Bot's `home_thread_id` to a brand-new empty `bot-home` thread while
    /// converting the previous non-empty main thread into an archived revisit-able topic.
    ///
    /// If the current `home_thread_id` has zero persisted events, returns it idempotently without
    /// creating an empty archived topic.
    pub async fn rotate_bot_home_thread(
        &self,
        bot_id: BotId,
        title: Option<String>,
    ) -> Result<RotatedBotTopic, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let Some(bot) = get_bot_conn(&tx, &bot_id)? else {
                return Err(StorageError::NotFound {
                    entity: "bot",
                    id: bot_id.0,
                });
            };
            if bot.archived_at.is_some() {
                return Err(StorageError::Conflict {
                    entity: "bot",
                    message: format!("bot `{}` is archived", bot.id.0),
                });
            }

            if let Some(ref old_tid) = bot.home_thread_id {
                let active_runs: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM runs WHERE thread_id = ?1 AND status IN ('queued', 'running')",
                    params![old_tid.0],
                    |row| row.get(0),
                )?;
                if active_runs > 0 {
                    return Err(StorageError::Conflict {
                        entity: "thread",
                        message: "当前主对话仍在运行中，请先停止或等待完成后再开启新话题"
                            .to_owned(),
                    });
                }

                let event_count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM thread_events WHERE thread_id = ?1",
                    params![old_tid.0],
                    |row| row.get(0),
                )?;
                if event_count == 0 {
                    let existing_tid = old_tid.clone();
                    tx.commit()?;
                    return Ok(RotatedBotTopic {
                        bot,
                        home_thread_id: existing_tid,
                        archived_topic: None,
                    });
                }
            }

            let home_project_id = bot.home_project_id.clone().ok_or_else(|| StorageError::Conflict {
                entity: "bot",
                message: format!("bot `{}` has no home project", bot.id.0),
            })?;
            let now = now_utc_iso8601();
            let new_home_tid = ThreadId(format!("th_bot_{}", Uuid::new_v4()));
            let thread_perm = permission_level_to_thread_mode(bot.permission_level);

            tx.execute(
                "INSERT INTO threads (
                    id, project_id, parent_thread_id, worktree_id, title,
                    default_agent_id, default_instance_id, last_agent_id, last_instance_id, last_model_id,
                    permission_mode, plan_mode, pinned, last_run_id, read_seq, read_at,
                    created_at, updated_at, archived_at,
                    bot_id, thread_kind, task_state, task_hold_reason, routine_id, silent_unread
                 ) VALUES (
                    ?1, ?2, NULL, NULL, ?3,
                    ?4, ?5, NULL, NULL, NULL,
                    ?6, 0, 0, NULL, 0, NULL,
                    ?7, ?7, NULL,
                    ?8, 'bot-home', NULL, NULL, NULL, 0
                 )",
                params![
                    new_home_tid.0,
                    home_project_id.0,
                    bot.name,
                    bot.default_agent_id,
                    bot.default_instance_id,
                    permission_mode_to_str(thread_perm),
                    now,
                    bot.id.0,
                ],
            )
            .map_err(|err| map_sqlite_err(err, "thread"))?;

            tx.execute(
                "UPDATE bots SET home_thread_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![new_home_tid.0, now, bot.id.0],
            )
            .map_err(|err| map_sqlite_err(err, "bot"))?;

            let archived_topic = if let Some(ref old_tid) = bot.home_thread_id {
                let explicit_title = title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(80).collect::<String>());
                let topic_title = explicit_title
                    .or_else(|| infer_topic_title_from_events(&tx, old_tid))
                    .unwrap_or_else(|| {
                        let stamp = chrono::Local::now().format("%m-%d %H:%M");
                        format!("历史话题 · {stamp}")
                    });

                tx.execute(
                    "UPDATE threads
                     SET thread_kind = 'bot-side-task',
                         task_state = 'archived',
                         is_archived_topic = 1,
                         archived_at = COALESCE(archived_at, ?1),
                         title = ?2,
                         parent_thread_id = NULL,
                         updated_at = ?1
                     WHERE id = ?3",
                    params![now, topic_title, old_tid.0],
                )
                .map_err(|err| map_sqlite_err(err, "thread"))?;

                get_bot_task_conn(&tx, old_tid)?
            } else {
                None
            };

            let updated_bot = get_bot_conn(&tx, &bot.id)?.ok_or_else(|| StorageError::NotFound {
                entity: "bot",
                id: bot.id.0.clone(),
            })?;
            tx.commit()?;
            Ok(RotatedBotTopic {
                bot: updated_bot,
                home_thread_id: new_home_tid,
                archived_topic,
            })
        })
        .await
    }

    /// Creates a Bot side thread (`bot-side-task`, `bot-routine`, or `bot-channel`) in `threads`.
    pub async fn create_bot_side_thread(
        &self,
        input: NewBotSideThread,
    ) -> Result<BotTaskRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let task = create_bot_side_thread_in_tx(&tx, input)?;
            tx.commit()?;
            Ok(task)
        })
        .await
    }

    /// Lists Bot side threads for `bot_id`.
    pub async fn list_bot_tasks(
        &self,
        bot_id: &BotId,
        include_archived: bool,
    ) -> Result<Vec<BotTaskRecord>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| list_bot_tasks_conn(conn, &id, include_archived))
            .await
    }

    /// Returns `true` iff `thread_id` is an internal Desktop-only `bot-channel` thread (used for
    /// multi-Bot group channels and external IM/Webhook connectors).
    pub async fn is_bot_channel_thread(&self, thread_id: &ThreadId) -> Result<bool, StorageError> {
        let tid = thread_id.clone();
        self.run(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind = 'bot-channel'",
                    params![tid.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    /// Lists every thread ID owned by `bot_id` (including `bot-home`, `bot-side-task`,
    /// `bot-routine`, and `bot-channel`) so `delete_bot` interrupts and cleans up all active runs.
    pub async fn list_bot_all_thread_ids(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<ThreadId>, StorageError> {
        let bid = bot_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare("SELECT id FROM threads WHERE bot_id = ?1")?;
            let rows = stmt.query_map(params![bid.0], |row| Ok(ThreadId(row.get(0)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Returns `(bot_id, thread_kind)` for `thread_id`, or `None` if the thread does not exist.
    pub async fn get_thread_bot_kind(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<(Option<BotId>, BotThreadKind)>, StorageError> {
        let tid = thread_id.clone();
        self.run(move |conn| {
            let row: Option<(Option<String>, String)> = conn
                .query_row(
                    "SELECT bot_id, COALESCE(thread_kind, 'user') FROM threads WHERE id = ?1",
                    params![tid.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            row.map(|(bot_id, kind_raw)| {
                let kind = bot_thread_kind_from_str(&kind_raw)?;
                Ok((bot_id.map(BotId), kind))
            })
            .transpose()
        })
        .await
    }

    /// Returns `true` iff `thread_id` currently exists in `threads` AND is NOT an internal
    /// Desktop-only `bot-channel` thread (`thread_kind != 'bot-channel'`).
    ///
    /// Failing closed on missing rows prevents an asynchronous Mobile broadcast or APNs worker
    /// from forwarding an in-flight snapshot belonging to a `bot-channel` thread that was just
    /// deleted concurrently.
    pub async fn is_mobile_visible_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<bool, StorageError> {
        let tid = thread_id.clone();
        self.run(move |conn| {
            let visible: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM threads WHERE id = ?1 AND thread_kind != 'bot-channel'",
                    params![tid.0],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(visible.is_some())
        })
        .await
    }

    /// Counts currently active (unsnoozed) `NeedsYou` `bot_items` that are Desktop-only
    /// (`bot-channel` threads or Routine `precheck_cmd` approvals) for `bot_id`, so Mobile
    /// `needs_you_count` excludes hidden items.
    pub async fn count_bot_channel_needs_you(&self, bot_id: &BotId) -> Result<u32, StorageError> {
        let bid = bot_id.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let count: i64 = conn.query_row(
                "SELECT COUNT(*)
                 FROM bot_items bi
                 LEFT JOIN threads t ON t.id = bi.thread_id
                 WHERE bi.bot_id = ?1
                   AND (
                       t.thread_kind = 'bot-channel'
                       OR EXISTS (
                           SELECT 1 FROM bot_action_approvals a
                           WHERE a.item_id = bi.id AND a.kind = 'precheck'
                       )
                   )
                   AND bi.status = 'needs-you'
                   AND (
                       bi.snoozed_until IS NULL
                       OR (
                           bi.snoozed_until <= ?2
                           AND unixepoch(bi.snoozed_until, 'subsec') IS NOT NULL
                       )
                   )",
                params![bid.0, now],
                |row| row.get(0),
            )?;
            i64_to_u32(count, "bot_channel_needs_you_count")
        })
        .await
    }

    /// Counts active (unsnoozed) `NeedsYou` `bot_items` that are Desktop-only (`bot-channel`
    /// threads or Routine `precheck_cmd` approvals) grouped by `bot_id`.
    pub async fn count_bot_channel_needs_you_by_bot(
        &self,
    ) -> Result<std::collections::HashMap<BotId, u32>, StorageError> {
        self.run(|conn| {
            let now = now_utc_iso8601();
            let mut stmt = conn.prepare(
                "SELECT bi.bot_id, COUNT(*)
                 FROM bot_items bi
                 LEFT JOIN threads t ON t.id = bi.thread_id
                 WHERE (
                       t.thread_kind = 'bot-channel'
                       OR EXISTS (
                           SELECT 1 FROM bot_action_approvals a
                           WHERE a.item_id = bi.id AND a.kind = 'precheck'
                       )
                   )
                   AND bi.status = 'needs-you'
                   AND (
                       bi.snoozed_until IS NULL
                       OR (
                           bi.snoozed_until <= ?1
                           AND unixepoch(bi.snoozed_until, 'subsec') IS NOT NULL
                       )
                   )
                 GROUP BY bi.bot_id",
            )?;
            let mut rows = stmt.query(params![now])?;
            let mut out = std::collections::HashMap::new();
            while let Some(row) = rows.next()? {
                let bot_id = BotId(row.get(0)?);
                let count = i64_to_u32(row.get(1)?, "bot_channel_needs_you_count")?;
                out.insert(bot_id, count);
            }
            Ok(out)
        })
        .await
    }

    /// Fetches a single Bot side task thread by `thread_id`.
    pub async fn get_bot_task(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<BotTaskRecord>, StorageError> {
        let tid = thread_id.clone();
        self.run(move |conn| get_bot_task_conn(conn, &tid)).await
    }

    /// Updates a Bot side task's lifecycle state, hold reason, and optional `silent_unread` flag.
    pub async fn update_bot_task_state(
        &self,
        thread_id: &ThreadId,
        state: BotTaskState,
        hold_reason: Option<String>,
        silent_unread: Option<bool>,
    ) -> Result<Option<BotTaskRecord>, StorageError> {
        let tid = thread_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated =
                update_bot_task_state_in_tx(&tx, &tid, state, hold_reason, silent_unread)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Counts active (`running` or `queued`, non-archived) `bot-side-task` threads for `bot_id`.
    pub async fn count_active_bot_tasks(&self, bot_id: &BotId) -> Result<u32, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| count_active_bot_tasks_conn(conn, &id))
            .await
    }

    /// Counts admitted side tasks (running or queued inside RunScheduler), excluding parked tasks
    /// that are still waiting for a Bot slot.
    pub async fn count_running_bot_tasks(&self, bot_id: &BotId) -> Result<u32, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| count_running_bot_tasks_conn(conn, &id))
            .await
    }

    /// Returns `Some(true)` if `project_id` is a hidden internal bot-home project, `Some(false)`
    /// if it is a normal user project, or `None` if no project exists with that ID.
    pub async fn is_project_bot_home(
        &self,
        project_id: &ProjectId,
    ) -> Result<Option<bool>, StorageError> {
        let pid = project_id.clone();
        self.run(move |conn| is_project_bot_home_conn(conn, &pid))
            .await
    }

    /// Returns `true` when `worktree_id` is currently bound to any Bot-owned thread
    /// (`threads.bot_id IS NOT NULL`), preventing Mobile `terminal.open` / `thread.create` from
    /// mounting a Bot's isolated worktree (P1 #6).
    pub async fn is_worktree_owned_by_bot(
        &self,
        worktree_id: &pigcode_protocol::domain::WorktreeId,
    ) -> Result<bool, StorageError> {
        let wid = worktree_id.clone();
        self.run(move |conn| {
            let owned: bool = conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM threads
                    WHERE worktree_id = ?1 AND bot_id IS NOT NULL
                 )",
                params![wid.0],
                |row| row.get(0),
            )?;
            Ok(owned)
        })
        .await
    }

    /// Lists all thread IDs belonging to any Bot that reference `project_id` (used by
    /// `project.remove` so busy Bot side-task/routine threads are never overlooked).
    pub async fn list_bot_thread_ids_for_project(
        &self,
        project_id: &ProjectId,
    ) -> Result<Vec<ThreadId>, StorageError> {
        let pid = project_id.clone();
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id FROM threads
                 WHERE project_id = ?1 AND bot_id IS NOT NULL",
            )?;
            let ids = stmt
                .query_map(params![pid.0], |row| row.get::<_, String>(0).map(ThreadId))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ids)
        })
        .await
    }

    /// Records provenance metadata (`initiator_kind`, `initiator_ref`, `root_run_id`,
    /// `handoff_depth`) on an existing `runs` row.
    pub async fn tag_run_initiator(
        &self,
        run_id: &RunId,
        initiator_kind: InitiatorKind,
        initiator_ref: Option<String>,
        root_run_id: Option<RunId>,
        handoff_depth: u8,
    ) -> Result<(), StorageError> {
        let rid = run_id.clone();
        self.run(move |conn| {
            tag_run_initiator_conn(
                conn,
                &rid,
                initiator_kind,
                initiator_ref,
                root_run_id,
                handoff_depth,
            )
        })
        .await
    }

    /// Reads back additive provenance metadata stored on an existing `runs` row.
    pub async fn get_run_initiator(
        &self,
        run_id: &RunId,
    ) -> Result<Option<RunInitiatorMetadata>, StorageError> {
        let rid = run_id.clone();
        self.run(move |conn| get_run_initiator_conn(conn, &rid))
            .await
    }

    /// Atomically allocates the next per-Bot item number and inserts `bot_items` +
    /// `bot_item_events(kind='created')`.
    pub async fn create_bot_item(&self, input: NewBotItem) -> Result<BotItemRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item = create_bot_item_in_tx(&tx, input)?;
            tx.commit()?;
            Ok(item)
        })
        .await
    }

    /// Fetches a Bot work item by ID.
    pub async fn get_bot_item(
        &self,
        item_id: &BotItemId,
    ) -> Result<Option<BotItemRecord>, StorageError> {
        let id = item_id.clone();
        self.run(move |conn| get_bot_item_conn(conn, &id)).await
    }

    /// Lists Bot work items, optionally scoped to one Bot, `only_needs_you` (excluding currently
    /// snoozed items), and/or including closed items.
    pub async fn list_bot_items(
        &self,
        bot_id: Option<&BotId>,
        only_needs_you: bool,
        include_closed: bool,
    ) -> Result<Vec<BotItemRecord>, StorageError> {
        let bid = bot_id.cloned();
        self.run(move |conn| {
            list_bot_items_conn(conn, bid.as_ref(), only_needs_you, include_closed)
        })
        .await
    }

    /// Lists Mobile-visible Bot work items in a single atomic SQLite query (`LEFT JOIN threads`),
    /// fail-closed excluding Desktop-only `bot-channel` threads and any orphaned missing-thread
    /// references so concurrent thread deletion can never expose a purged internal item to Mobile.
    pub async fn list_mobile_visible_bot_items(
        &self,
        bot_id: Option<&BotId>,
        only_needs_you: bool,
        include_closed: bool,
    ) -> Result<Vec<BotItemRecord>, StorageError> {
        let bid = bot_id.cloned();
        self.run(move |conn| {
            list_mobile_visible_bot_items_conn(conn, bid.as_ref(), only_needs_you, include_closed)
        })
        .await
    }

    /// Updates a Bot work item with optimistic locking on `expected_version` and appends an audit
    /// event to `bot_item_events`.
    pub async fn update_bot_item(
        &self,
        item_id: &BotItemId,
        patch: BotItemPatch,
    ) -> Result<BotItemRecord, StorageError> {
        let id = item_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if super::bot_approvals::is_host_approval(&tx, &id)? {
                return Err(StorageError::Conflict {
                    entity: "bot_item",
                    message: "Host policy approvals may only be answered or snoozed".to_owned(),
                });
            }
            let updated = update_bot_item_in_tx(&tx, &id, patch)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Atomically verifies optimistic lock, transitions a Bot item to `working`, clears
    /// `snoozed_until`, bumps `version`, and inserts a `bot_item_events(kind='answered',
    /// outbox_state='owed')` wakeup record.
    pub async fn answer_bot_item(
        &self,
        item_id: &BotItemId,
        expected_version: Option<u64>,
        selected_option_index: Option<u32>,
        text: Option<String>,
        actor: &str,
    ) -> Result<BotItemRecord, StorageError> {
        let id = item_id.clone();
        let actor = actor.to_owned();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = answer_bot_item_in_tx(
                &tx,
                &id,
                expected_version,
                selected_option_index,
                text,
                &actor,
            )?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Snoozes a Bot item until `snoozed_until` (UTC ISO-8601 timestamp).
    pub async fn snooze_bot_item(
        &self,
        item_id: &BotItemId,
        snoozed_until: String,
    ) -> Result<BotItemRecord, StorageError> {
        let id = item_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = snooze_bot_item_in_tx(&tx, &id, snoozed_until)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Claims up to `limit` pending transactional outbox events (`outbox_state = 'owed'`) in FIFO
    /// order.
    pub async fn claim_owed_bot_item_events(
        &self,
        limit: u32,
    ) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
        self.run(move |conn| claim_owed_bot_item_events_conn(conn, limit))
            .await
    }

    /// Claims up to `limit` pending transactional outbox events (`outbox_state = 'owed'`) strictly
    /// after `after_event_id` (when `Some`) in FIFO `id ASC` order, allowing callers to scan past
    /// persistently failing rows without head-of-line blocking healthy Bots.
    pub async fn claim_owed_bot_item_events_after(
        &self,
        after_event_id: Option<i64>,
        limit: u32,
    ) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
        self.run(move |conn| claim_owed_bot_item_events_after_conn(conn, after_event_id, limit))
            .await
    }

    /// Bot-scoped variant of [`Self::claim_owed_bot_item_events_after`] pushing the `bot_id` filter
    /// into SQL so backlogged outbox rows from paused Bots never starve healthy Bots during scan.
    pub async fn claim_owed_bot_item_events_after_for_bot(
        &self,
        bot_id: Option<BotId>,
        after_event_id: Option<i64>,
        limit: u32,
    ) -> Result<Vec<BotItemOutboxEvent>, StorageError> {
        self.run(move |conn| {
            claim_owed_bot_item_events_after_for_bot_conn(
                conn,
                bot_id.as_ref(),
                after_event_id,
                limit,
            )
        })
        .await
    }

    /// Marks an outbox event as delivered (`outbox_state = 'sent'`).
    pub async fn mark_bot_item_event_sent(&self, event_id: i64) -> Result<(), StorageError> {
        self.run(move |conn| mark_bot_item_event_sent_conn(conn, event_id))
            .await
    }

    /// Inserts or updates a Bot Routine inside an `IMMEDIATE` transaction.
    pub async fn upsert_bot_routine(
        &self,
        input: UpsertBotRoutine,
    ) -> Result<BotRoutineRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let routine = upsert_bot_routine_in_tx(&tx, input, None)?;
            tx.commit()?;
            Ok(routine)
        })
        .await
    }

    /// Inserts or updates a Bot Routine inside an `IMMEDIATE` transaction while atomically
    /// enforcing a `max_enabled` cap on enabled Routines for the target Bot.
    pub async fn upsert_bot_routine_with_cap(
        &self,
        input: UpsertBotRoutine,
        max_enabled: u32,
    ) -> Result<BotRoutineRecord, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let routine = upsert_bot_routine_in_tx(&tx, input, Some(max_enabled))?;
            tx.commit()?;
            Ok(routine)
        })
        .await
    }

    /// Fetches a Bot Routine by ID.
    pub async fn get_bot_routine(
        &self,
        routine_id: &BotRoutineId,
    ) -> Result<Option<BotRoutineRecord>, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| get_bot_routine_conn(conn, &id)).await
    }

    /// Lists all Routines belonging to `bot_id`.
    pub async fn list_bot_routines(
        &self,
        bot_id: &BotId,
    ) -> Result<Vec<BotRoutineRecord>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| list_bot_routines_conn(conn, &id))
            .await
    }

    /// Lists the most recent Routine execution ledger rows across all Routines of `bot_id`.
    pub async fn list_recent_bot_routine_runs(
        &self,
        bot_id: &BotId,
        limit: u32,
    ) -> Result<Vec<BotRoutineRunRecord>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| list_recent_bot_routine_runs_conn(conn, &id, limit))
            .await
    }

    /// Enables or disables a Routine; re-enabling clears `auto_paused_reason` and resets
    /// `consecutive_failures = 0`.
    pub async fn toggle_bot_routine(
        &self,
        routine_id: &BotRoutineId,
        enabled: bool,
        next_run_at: Option<String>,
    ) -> Result<Option<BotRoutineRecord>, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = toggle_bot_routine_in_tx(&tx, &id, enabled, next_run_at, None)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Enables or disables a Routine inside an `IMMEDIATE` transaction while atomically
    /// enforcing a `max_enabled` cap when transitioning from disabled to enabled.
    pub async fn toggle_bot_routine_with_cap(
        &self,
        routine_id: &BotRoutineId,
        enabled: bool,
        next_run_at: Option<String>,
        max_enabled: u32,
    ) -> Result<Option<BotRoutineRecord>, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated =
                toggle_bot_routine_in_tx(&tx, &id, enabled, next_run_at, Some(max_enabled))?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Associates or clears the reusable side thread bound to a `ReuseSideThread` Routine.
    pub async fn set_bot_routine_thread(
        &self,
        routine_id: &BotRoutineId,
        thread_id: Option<ThreadId>,
    ) -> Result<Option<BotRoutineRecord>, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = set_bot_routine_thread_in_tx(&tx, &id, thread_id)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Deletes a Routine and cascades its execution ledger rows.
    pub async fn delete_bot_routine(
        &self,
        routine_id: &BotRoutineId,
    ) -> Result<bool, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| delete_bot_routine_conn(conn, &id))
            .await
    }

    /// Lists enabled Routines whose `next_run_at <= now_utc`, whose `quota_hold_until` is unset or
    /// expired, and whose owning Bot is neither paused nor archived.
    pub async fn list_due_bot_routines(
        &self,
        now_utc: &str,
        limit: u32,
    ) -> Result<Vec<BotRoutineRecord>, StorageError> {
        let now = now_utc.to_owned();
        self.run(move |conn| list_due_bot_routines_conn(conn, &now, limit))
            .await
    }

    /// Atomically claims `(routine_id, scheduled_instant)` via `INSERT OR IGNORE` in an `IMMEDIATE`
    /// transaction. Returns `Ok(None)` without mutating `bot_routines` if the slot was already
    /// claimed; otherwise updates `pending_slot` and `next_run_at` and returns the new ledger row.
    pub async fn try_claim_routine_slot(
        &self,
        routine_id: &BotRoutineId,
        scheduled_instant: &str,
        next_run_at: Option<&str>,
    ) -> Result<Option<BotRoutineRunRecord>, StorageError> {
        let id = routine_id.clone();
        let slot = scheduled_instant.to_owned();
        let next = next_run_at.map(str::to_owned);
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let claimed = try_claim_routine_slot_in_tx(&tx, &id, &slot, next.as_deref())?;
            tx.commit()?;
            Ok(claimed)
        })
        .await
    }

    /// Looks up the owning routine run status and parent routine `consecutive_failures` for an
    /// Agent `run_id`, used by the offline APNs dispatcher to enforce the Fatigue Rule (notify on
    /// first failure, suppress failures 2..9, auto-pause card at threshold).
    pub async fn get_routine_failure_state_for_run(
        &self,
        run_id: &RunId,
    ) -> Result<Option<(BotRoutineRunStatus, u32)>, StorageError> {
        let rid = run_id.clone();
        self.run(move |conn| {
            let row: Option<(String, i64)> = conn
                .query_row(
                    "SELECT rr.status, r.consecutive_failures
                     FROM bot_routine_runs rr
                     JOIN bot_routines r ON r.id = rr.routine_id
                     WHERE rr.run_id = ?1
                     ORDER BY rr.started_at DESC
                     LIMIT 1",
                    params![rid.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((status_str, failures)) => {
                    let status = routine_run_status_from_str(&status_str)?;
                    Ok(Some((status, u32::try_from(failures).unwrap_or(0))))
                }
                None => Ok(None),
            }
        })
        .await
    }

    /// Attaches a `RunId` to a currently `Running` Routine execution ledger row without altering
    /// `pending_slot` or `consecutive_failures`.
    pub async fn attach_routine_run_id(
        &self,
        routine_run_id: &BotRoutineRunId,
        run_id: &RunId,
    ) -> Result<BotRoutineRunRecord, StorageError> {
        let id = routine_run_id.clone();
        let rid = run_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = attach_routine_run_id_in_tx(&tx, &id, &rid)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Finalizes a `Running` Routine ledger row into a terminal status, clears `pending_slot`,
    /// updates `consecutive_failures`, and auto-pauses the Routine when `Failed` reaches
    /// `fatigue_threshold`.
    pub async fn finish_routine_run(
        &self,
        routine_run_id: &BotRoutineRunId,
        status: BotRoutineRunStatus,
        run_id: Option<RunId>,
        summary: Option<String>,
        fatigue_threshold: u32,
    ) -> Result<(BotRoutineRunRecord, Option<BotRoutineRecord>), StorageError> {
        let (run, routine, _just_auto_paused) = self
            .finish_routine_run_detailed(routine_run_id, status, run_id, summary, fatigue_threshold)
            .await?;
        Ok((run, routine))
    }

    /// Variant of [`Self::finish_routine_run`] that also returns `just_auto_paused` computed
    /// atomically inside the `IMMEDIATE` transaction (so concurrent failures never emit duplicate
    /// Fatigue Rule alerts).
    pub async fn finish_routine_run_detailed(
        &self,
        routine_run_id: &BotRoutineRunId,
        status: BotRoutineRunStatus,
        run_id: Option<RunId>,
        summary: Option<String>,
        fatigue_threshold: u32,
    ) -> Result<(BotRoutineRunRecord, Option<BotRoutineRecord>, bool), StorageError> {
        let id = routine_run_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let outcome =
                finish_routine_run_in_tx(&tx, &id, status, run_id, summary, fatigue_threshold)?;
            tx.commit()?;
            Ok(outcome)
        })
        .await
    }

    /// Settles a `Running` Routine ledger row as interrupted (`'failed'`) and clears
    /// `bot_routines.pending_slot` WITHOUT incrementing `consecutive_failures` or tripping the
    /// Fatigue Rule (used during graceful Host shutdown).
    pub async fn settle_interrupted_routine_run(
        &self,
        routine_run_id: &BotRoutineRunId,
        run_id: Option<RunId>,
        summary: Option<String>,
    ) -> Result<Option<BotRoutineRunRecord>, StorageError> {
        let id = routine_run_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let settled = settle_interrupted_routine_run_in_tx(&tx, &id, run_id, summary)?;
            tx.commit()?;
            Ok(settled)
        })
        .await
    }

    /// Advances `next_run_at` on an enabled Routine WITHOUT touching `consecutive_failures` or
    /// `auto_paused_reason`, and without re-enabling a concurrently paused Routine.
    ///
    /// When `disable_if_none` is `true` and `next_run_at` is `None`, atomically disables the
    /// Routine (used for expired one-shot schedules).
    pub async fn advance_routine_next_run_if_enabled(
        &self,
        routine_id: &BotRoutineId,
        next_run_at: Option<String>,
        disable_if_none: bool,
    ) -> Result<bool, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = advance_routine_next_run_if_enabled_in_tx(
                &tx,
                &id,
                next_run_at.as_deref(),
                disable_if_none,
            )?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Disables a Routine with a corrupt/unparseable schedule while recording `auto_paused_reason`
    /// so it does not repeatedly starve `list_due_bot_routines`.
    pub async fn auto_pause_corrupt_routine(
        &self,
        routine_id: &BotRoutineId,
        reason: String,
    ) -> Result<bool, StorageError> {
        let id = routine_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = auto_pause_corrupt_routine_in_tx(&tx, &id, &reason)?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    /// Sets or clears `quota_hold_until` on a Routine.
    pub async fn set_routine_quota_hold(
        &self,
        routine_id: &BotRoutineId,
        hold_until: Option<&str>,
    ) -> Result<(), StorageError> {
        let id = routine_id.clone();
        let hold = hold_until.map(str::to_owned);
        self.run(move |conn| set_routine_quota_hold_conn(conn, &id, hold.as_deref()))
            .await
    }

    /// Appends a Bot policy/action audit event and returns its auto-increment ID.
    pub async fn append_bot_audit_event(
        &self,
        input: NewBotAuditEvent,
    ) -> Result<i64, StorageError> {
        self.run(move |conn| append_bot_audit_event_conn(conn, input))
            .await
    }

    /// Lists recent policy/action audit events for `bot_id` in reverse chronological order.
    pub async fn list_bot_audit_events(
        &self,
        bot_id: &BotId,
        limit: u32,
    ) -> Result<Vec<BotAuditEventRecord>, StorageError> {
        let id = bot_id.clone();
        self.run(move |conn| list_bot_audit_events_conn(conn, &id, limit))
            .await
    }

    /// Fetches up to `max_rows` (clamped to [`MAX_BOT_HISTORY_SCAN_ROWS`]) non-empty user and
    /// assistant messages across `thread_ids` in a single query ordered by `updated_seq DESC`,
    /// left-joining `thread_events.created_at` and skipping `payload_json`.
    pub async fn search_bot_thread_messages(
        &self,
        thread_ids: &[ThreadId],
        max_rows: u32,
    ) -> Result<Vec<BotThreadMessageRow>, StorageError> {
        let ids = thread_ids.to_vec();
        self.run(move |conn| search_bot_thread_messages_conn(conn, &ids, max_rows))
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::db::{CURRENT_SCHEMA_VERSION, SCHEMA_V1_SQL};
    use crate::storage::{
        AgentSessionStatus, NewAgentSession, NewPendingRequest, NewProject, NewRun, NewThread,
        NewThreadEvent, ProjectListQuery, ThreadListQuery,
    };
    use pigcode_protocol::{ApprovalPayload, RunStatus, ThreadEventPayload};
    use rusqlite::OpenFlags;
    use tempfile::tempdir;

    fn sample_new_bot(home_dir: String, slug: &str, name: &str) -> NewBotWithHome {
        NewBotWithHome {
            id: None,
            slug: slug.to_owned(),
            name: name.to_owned(),
            title: "全栈助手".to_owned(),
            description: "General-purpose assistant".to_owned(),
            home_dir,
            default_agent_id: "claude".to_owned(),
            default_instance_id: Some("claude-primary".to_owned()),
            default_model_id: Some("claude-sonnet-4-5".to_owned()),
            default_effort: None,
            permission_level: BotPermissionLevel::Workspace,
            avatar: BotAvatarConfig {
                accent_hex: Some("#4f46e5".to_owned()),
                emoji: Some("🤖".to_owned()),
                glyph: None,
                chat_color_hex: None,
            },
            linked_project_ids: vec![],
        }
    }

    #[tokio::test]
    async fn pre_bots_v1_db_upgrades_additively_keeping_user_version_one() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_v1.db");

        // Create a raw pre-Bots v1 database using ONLY canonical SCHEMA_V1_SQL and user_version = 1.
        {
            let conn = Connection::open_with_flags(
                &db_path,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
            )
            .expect("open raw sqlite");
            conn.execute_batch(SCHEMA_V1_SQL)
                .expect("init raw v1 schema");
            conn.pragma_update(None, "user_version", 1)
                .expect("set user_version=1");
            conn.execute(
                "INSERT INTO projects (id, root_path, name, created_at, archived_at)
                 VALUES ('proj_legacy', '/repo/legacy', 'Legacy Project', '2026-01-01T00:00:00.000Z', NULL)",
                [],
            )
            .expect("seed legacy project");
            conn.execute(
                "INSERT INTO threads (
                    id, project_id, title, default_agent_id, permission_mode,
                    plan_mode, pinned, read_seq, created_at, updated_at
                 ) VALUES (
                    'th_legacy', 'proj_legacy', 'Legacy Thread', 'claude', 'full-access',
                    0, 0, 0, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
                 )",
                [],
            )
            .expect("seed legacy thread");
        }

        // Opening through StorageHandle applies BOTS_ADDITIVE_SCHEMA_HOOK idempotently.
        let storage = StorageHandle::open(&db_path).expect("open legacy db via StorageHandle");
        let pragmas = storage.inspect_pragmas().await.expect("inspect pragmas");
        assert_eq!(pragmas.user_version, CURRENT_SCHEMA_VERSION as i32);
        assert_eq!(pragmas.user_version, 1);

        // Existing legacy project and thread remain visible in normal listings.
        let projects = storage
            .list_projects(ProjectListQuery::default())
            .await
            .expect("list projects");
        assert_eq!(projects.projects.len(), 1);
        assert_eq!(projects.projects[0].id.0, "proj_legacy");

        let threads = storage
            .list_threads(ThreadListQuery::default())
            .await
            .expect("list threads");
        assert_eq!(threads.threads.len(), 1);
        assert_eq!(threads.threads[0].id.0, "th_legacy");

        // Verify all 6 Bot tables, additive columns, and key secondary indexes exist.
        let (table_count, proj_col, thread_cols, run_cols, idx_count) = storage
            .run(|conn| {
                let table_count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'table'
                       AND name IN (
                           'bots', 'bot_items', 'bot_item_events',
                           'bot_routines', 'bot_routine_runs', 'bot_audit_events'
                       )",
                    [],
                    |r| r.get(0),
                )?;
                let proj_col: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('projects')
                     WHERE name = 'is_bot_home'",
                    [],
                    |r| r.get(0),
                )?;
                let thread_cols: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('threads')
                     WHERE name IN (
                         'bot_id', 'thread_kind', 'task_state',
                         'task_hold_reason', 'routine_id', 'silent_unread'
                     )",
                    [],
                    |r| r.get(0),
                )?;
                let run_cols: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('runs')
                     WHERE name IN ('initiator_kind', 'initiator_ref', 'root_run_id', 'handoff_depth')",
                    [],
                    |r| r.get(0),
                )?;
                let idx_count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                     WHERE type = 'index'
                       AND name IN (
                           'idx_threads_bot_kind',
                           'idx_bot_items_needs_you',
                           'idx_bot_item_events_outbox',
                           'idx_bot_item_events_item',
                           'idx_bot_routines_due',
                           'idx_bot_routines_bot',
                           'idx_bot_routine_runs_routine',
                           'idx_bot_audit_bot_time'
                       )",
                    [],
                    |r| r.get(0),
                )?;
                Ok((table_count, proj_col, thread_cols, run_cols, idx_count))
            })
            .await
            .expect("verify schema objects");
        assert_eq!(table_count, 6);
        assert_eq!(proj_col, 1);
        assert_eq!(thread_cols, 6);
        assert_eq!(run_cols, 4);
        assert_eq!(idx_count, 8);

        // Re-applying hook at runtime is a pure idempotent no-op.
        storage
            .apply_additive_hook(BOTS_ADDITIVE_SCHEMA_HOOK)
            .await
            .expect("idempotent hook reapply");

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn bot_home_hidden_from_lists_but_resolvable_by_get_and_crud_lifecycle() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        // Seed a normal user project + user thread.
        let user_project = storage
            .create_project(NewProject {
                id: None,
                root_path: "/repo/user-app".to_owned(),
                name: "User App".to_owned(),
                created_at: None,
            })
            .await
            .expect("create user project");
        let user_thread = storage
            .create_thread(NewThread {
                id: None,
                project_id: user_project.id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: "User Thread".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create user thread");

        // Create Bot with hidden home project + home thread.
        let home_dir = dir
            .path()
            .join("bots/assistant")
            .to_string_lossy()
            .into_owned();
        let bot = storage
            .create_bot_with_home(sample_new_bot(home_dir.clone(), "assistant", "新助手"))
            .await
            .expect("create bot");

        let home_project_id = bot.home_project_id.clone().expect("home_project_id");
        let home_thread_id = bot.home_thread_id.clone().expect("home_thread_id");

        // Duplicate slug fails with Conflict and rolls back the hidden project atomically.
        let dup_bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/dup").to_string_lossy().into_owned(),
                "assistant",
                "Duplicate",
            ))
            .await;
        assert!(matches!(dup_bot, Err(StorageError::Conflict { .. })));
        assert!(
            storage
                .get_project_by_root_path(
                    dir.path().join("bots/dup").to_string_lossy().into_owned()
                )
                .await
                .expect("lookup rolled-back home project")
                .is_none()
        );

        // Normal list_projects & list_threads MUST NOT include hidden bot-home rows!
        let projects_default = storage
            .list_projects(ProjectListQuery::default())
            .await
            .expect("list projects");
        assert_eq!(projects_default.projects.len(), 1);
        assert_eq!(projects_default.projects[0].id, user_project.id);

        let projects_all = storage
            .list_projects(ProjectListQuery {
                include_archived: true,
                cursor: None,
                limit: Some(50),
            })
            .await
            .expect("list all projects");
        assert_eq!(projects_all.projects.len(), 1);

        let threads = storage
            .list_threads(ThreadListQuery::default())
            .await
            .expect("list threads");
        assert_eq!(threads.threads.len(), 1);
        assert_eq!(threads.threads[0].id, user_thread.id);

        // Yet direct `get_project` and `get_thread` MUST resolve hidden Bot rows for RunScheduler!
        let resolved_proj = storage
            .get_project(home_project_id.clone())
            .await
            .expect("get bot home project")
            .expect("bot home project exists");
        assert_eq!(resolved_proj.root_path.as_deref(), Some(home_dir.as_str()));

        let resolved_thread = storage
            .get_thread(home_thread_id.clone())
            .await
            .expect("get bot home thread")
            .expect("bot home thread exists");
        assert_eq!(resolved_thread.project_id, home_project_id);

        // Append an event to home thread -> hydrates `main_unread = true` and `last_preview`.
        let _ = storage
            .append_event(NewThreadEvent::new(
                home_thread_id.clone(),
                None,
                ThreadEventPayload::MessageAssistant {
                    text: "   Hello   from   Bot\nSecond line   ".to_owned(),
                    parent_tool_use_id: None,
                },
            ))
            .await
            .expect("append home message");

        // A subsequent whitespace/newline/tab-only message must NOT shadow the earlier real preview.
        let _ = storage
            .append_event(NewThreadEvent::new(
                home_thread_id.clone(),
                None,
                ThreadEventPayload::MessageAssistant {
                    text: "\n\t  \r\n".to_owned(),
                    parent_tool_use_id: None,
                },
            ))
            .await
            .expect("append whitespace-only home message");

        let by_slug = storage
            .get_bot_by_slug("assistant")
            .await
            .expect("get by slug")
            .expect("bot found");
        assert_eq!(by_slug.id, bot.id);
        assert!(by_slug.main_unread);
        assert_eq!(
            by_slug.last_preview.as_deref(),
            Some("Hello from Bot Second line")
        );

        let by_thread = storage
            .get_bot_by_thread(&home_thread_id)
            .await
            .expect("get by thread")
            .expect("bot found by thread");
        assert_eq!(by_thread.id, bot.id);

        // Update bot config + pause + archive filter.
        let updated = storage
            .update_bot(
                bot.id.clone(),
                BotPatch {
                    name: Some("代码值班员".to_owned()),
                    permission_level: Some(BotPermissionLevel::Full),
                    external_action_policy: Some(BotExternalActionPolicy::Auto),
                    unattended_policy: Some(BotUnattendedPolicy::FailClosed),
                    code_task_worktree_mode: Some(BotCodeWorktreeMode::Shared),
                    max_concurrent_tasks: Some(6),
                    memory_mode: Some(BotMemoryMode::Review),
                    linked_project_ids: Some(vec![user_project.id.clone()]),
                    excluded_folders: Some(vec!["/repo/user-app/.env".to_owned()]),
                    paused: Some(true),
                    archived: Some(true),
                    ..BotPatch::default()
                },
            )
            .await
            .expect("update bot")
            .expect("bot exists");
        assert_eq!(updated.name, "代码值班员");
        assert_eq!(updated.permission_level, BotPermissionLevel::Full);
        assert_eq!(
            updated.external_action_policy,
            BotExternalActionPolicy::Auto
        );
        assert_eq!(updated.unattended_policy, BotUnattendedPolicy::FailClosed);
        assert_eq!(updated.code_task_worktree_mode, BotCodeWorktreeMode::Shared);
        assert_eq!(updated.max_concurrent_tasks, 6);
        assert_eq!(updated.memory_mode, BotMemoryMode::Review);
        assert!(updated.paused);
        assert!(updated.archived_at.is_some());

        // Home thread permission_mode stayed synced.
        let synced_home = storage
            .get_thread(home_thread_id.clone())
            .await
            .expect("get home")
            .expect("home exists");
        assert_eq!(synced_home.permission_mode, PermissionMode::FullAccess);

        // list_bots respects include_archived.
        assert!(
            storage
                .list_bots(false)
                .await
                .expect("active bots")
                .is_empty()
        );
        assert_eq!(storage.list_bots(true).await.expect("all bots").len(), 1);

        // Attach a run, pending_request, side thread, item, and routine, then verify clean FK-safe delete_bot!
        let session = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: home_thread_id.clone(),
                agent_id: "claude".to_owned(),
                instance_id: None,
                native_session_id: None,
                cwd: home_dir.clone(),
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .expect("create session");
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: home_thread_id.clone(),
                agent_session_id: session.id,
                status: RunStatus::Running,
                started_at: None,
            })
            .await
            .expect("create run");
        let _ = storage
            .create_pending_request(
                NewPendingRequest::approval(
                    home_thread_id.clone(),
                    run.id.clone(),
                    None,
                    &ApprovalPayload {
                        tool_name: "bash".to_owned(),
                        summary: Some("Run check".to_owned()),
                        command: Some("cargo check".to_owned()),
                        input: None,
                        risk_level: None,
                        allows_session_grant: false,
                    },
                )
                .expect("build pending req"),
            )
            .await
            .expect("create pending req");
        let _ = storage
            .create_bot_side_thread(NewBotSideThread {
                id: None,
                bot_id: bot.id.clone(),
                project_id: user_project.id.clone(),
                parent_thread_id: Some(home_thread_id.clone()),
                worktree_id: None,
                title: "Side task".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::AutoAcceptEdits,
                thread_kind: BotThreadKind::BotSideTask,
                task_state: BotTaskState::Running,
                hold_reason: None,
                routine_id: None,
                silent_unread: false,
                created_at: None,
            })
            .await
            .expect("create side task");
        let _ = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "Check".to_owned(),
                description: String::new(),
                status: BotItemStatus::Planned,
                source: "app".to_owned(),
                thread_id: Some(home_thread_id.clone()),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create item");

        assert!(storage.delete_bot(&bot.id).await.expect("delete bot"));
        assert!(!storage.delete_bot(&bot.id).await.expect("delete missing"));
        assert!(
            storage
                .get_bot(&bot.id)
                .await
                .expect("get deleted")
                .is_none()
        );
        assert!(
            storage
                .get_project(home_project_id)
                .await
                .expect("get deleted home proj")
                .is_none()
        );
        assert!(
            storage
                .get_thread(home_thread_id)
                .await
                .expect("get deleted home thread")
                .is_none()
        );
        // User project & user thread remain untouched.
        assert!(
            storage
                .get_project(user_project.id)
                .await
                .expect("user project intact")
                .is_some()
        );

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn side_threads_counting_archiving_silent_unread_and_run_initiator_tagging() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let user_project = storage
            .create_project(NewProject {
                id: None,
                root_path: "/repo/core".to_owned(),
                name: "Core".to_owned(),
                created_at: None,
            })
            .await
            .expect("create project");
        let home_dir = dir
            .path()
            .join("bots/worker")
            .to_string_lossy()
            .into_owned();
        let bot = storage
            .create_bot_with_home(sample_new_bot(home_dir.clone(), "worker", "Worker"))
            .await
            .expect("create bot");
        let home_project_id = bot.home_project_id.clone().expect("home project");

        // Reject user / bot-home kinds in create_bot_side_thread.
        let bad = storage
            .create_bot_side_thread(NewBotSideThread {
                id: None,
                bot_id: bot.id.clone(),
                project_id: home_project_id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: "Bad".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::AutoAcceptEdits,
                thread_kind: BotThreadKind::BotHome,
                task_state: BotTaskState::Running,
                hold_reason: None,
                routine_id: None,
                silent_unread: false,
                created_at: None,
            })
            .await;
        assert!(matches!(bad, Err(StorageError::InvalidInput(_))));

        // Create two side tasks (running + queued) and one routine thread (should not count as active side-task).
        let task_running = storage
            .create_bot_side_thread(NewBotSideThread {
                id: None,
                bot_id: bot.id.clone(),
                project_id: user_project.id.clone(),
                parent_thread_id: bot.home_thread_id.clone(),
                worktree_id: None,
                title: "Fix CI".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::AutoAcceptEdits,
                thread_kind: BotThreadKind::BotSideTask,
                task_state: BotTaskState::Running,
                hold_reason: None,
                routine_id: None,
                silent_unread: false,
                created_at: None,
            })
            .await
            .expect("create running task");

        let task_queued = storage
            .enqueue_bot_side_task(
                NewBotSideThread {
                    id: None,
                    bot_id: bot.id.clone(),
                    project_id: home_project_id.clone(),
                    parent_thread_id: bot.home_thread_id.clone(),
                    worktree_id: None,
                    title: "Research RFC".to_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    permission_mode: PermissionMode::AutoAcceptEdits,
                    thread_kind: BotThreadKind::BotSideTask,
                    task_state: BotTaskState::Queued,
                    hold_reason: Some("task-limit".to_owned()),
                    routine_id: None,
                    silent_unread: false,
                    created_at: None,
                },
                RunId("run_waiting_for_capacity".into()),
                crate::storage::bot_task_queue::QueuedTaskRequest {
                    prompt: "保留完整的排队任务请求".into(),
                    project_id: None,
                    use_worktree: None,
                    initiator: InitiatorKind::Person,
                    initiator_ref: None,
                    root_run_id: None,
                    handoff_depth: 0,
                },
            )
            .await
            .expect("create queued task");

        let routine_thread = storage
            .create_bot_side_thread(NewBotSideThread {
                id: None,
                bot_id: bot.id.clone(),
                project_id: home_project_id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: "Quiet check".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: PermissionMode::AutoAcceptEdits,
                thread_kind: BotThreadKind::BotRoutine,
                task_state: BotTaskState::Running,
                hold_reason: None,
                routine_id: None,
                silent_unread: true,
                created_at: None,
            })
            .await
            .expect("create routine thread");

        // None of these appear in normal `list_threads`.
        assert!(
            storage
                .list_threads(ThreadListQuery::default())
                .await
                .expect("list user threads")
                .threads
                .is_empty()
        );
        // Active task count only counts `bot-side-task` in `running` / `queued`.
        assert_eq!(
            storage
                .count_active_bot_tasks(&bot.id)
                .await
                .expect("count active"),
            2
        );

        // BotRecord hydrates `active_task_count = 2` and `side_unread_dot = true` (from silent_unread).
        let hydrated = storage
            .get_bot(&bot.id)
            .await
            .expect("get bot")
            .expect("bot exists");
        assert_eq!(hydrated.active_task_count, 2);
        assert!(hydrated.side_unread_dot);

        // `into_summary` exposes user project ID but hides bot-home project ID.
        let running_summary = task_running
            .clone()
            .into_summary(HostId("local".to_owned()));
        assert_eq!(running_summary.project_id, Some(user_project.id.clone()));
        let queued_summary = task_queued.clone().into_summary(HostId("local".to_owned()));
        assert_eq!(queued_summary.project_id, None);

        // Archive `task_queued` -> excluded from non-archived list and drops active count to 1.
        let archived = storage
            .update_bot_task_state(
                &task_queued.thread_id,
                BotTaskState::Archived,
                None,
                Some(false),
            )
            .await
            .expect("archive task")
            .expect("task exists");
        assert_eq!(archived.state, BotTaskState::Archived);
        assert!(archived.archived_at.is_some());
        assert_eq!(
            storage
                .count_active_bot_tasks(&bot.id)
                .await
                .expect("count after archive"),
            1
        );
        assert_eq!(
            storage
                .list_bot_tasks(&bot.id, false)
                .await
                .expect("list active tasks")
                .len(),
            2
        );
        assert_eq!(
            storage
                .list_bot_tasks(&bot.id, true)
                .await
                .expect("list all tasks")
                .len(),
            3
        );

        // Clear silent_unread on routine thread -> side_unread_dot becomes false.
        let _ = storage
            .update_bot_task_state(
                &routine_thread.thread_id,
                BotTaskState::Idle,
                None,
                Some(false),
            )
            .await
            .expect("clear silent_unread");
        let hydrated2 = storage
            .get_bot(&bot.id)
            .await
            .expect("get bot")
            .expect("bot exists");
        assert!(!hydrated2.side_unread_dot);

        for state in [BotTaskState::Archived, BotTaskState::Idle] {
            storage
                .update_bot_task_state(&task_queued.thread_id, state, None, None)
                .await
                .unwrap();
            let page = storage
                .catch_up_events(task_queued.thread_id.clone(), 0, None)
                .await
                .unwrap();
            assert_eq!(page.events.len(), 1);
            assert!(page.events[0].run_id.is_none());
            assert!(
                matches!(&page.events[0].payload, ThreadEventPayload::MessageUser { text, .. }
                if text == "保留完整的排队任务请求")
            );
        }

        // Test `tag_run_initiator` on a real run.
        let session = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: task_running.thread_id.clone(),
                agent_id: "claude".to_owned(),
                instance_id: None,
                native_session_id: None,
                cwd: "/repo/core".to_owned(),
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .expect("create session");
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: task_running.thread_id.clone(),
                agent_session_id: session.id,
                status: RunStatus::Running,
                started_at: None,
            })
            .await
            .expect("create run");
        let root_id = RunId("run_root_origin".to_owned());
        storage
            .tag_run_initiator(
                &run.id,
                InitiatorKind::Handoff,
                Some("bot_parent".to_owned()),
                Some(root_id.clone()),
                2,
            )
            .await
            .expect("tag run initiator");

        let meta = storage
            .get_run_initiator(&run.id)
            .await
            .expect("get initiator")
            .expect("run exists");
        assert_eq!(
            meta,
            RunInitiatorMetadata {
                initiator_kind: InitiatorKind::Handoff,
                initiator_ref: Some("bot_parent".to_owned()),
                root_run_id: Some(root_id),
                handoff_depth: 2,
            }
        );

        // Tagging nonexistent run returns NotFound.
        let missing = storage
            .tag_run_initiator(
                &RunId("run_missing".to_owned()),
                InitiatorKind::System,
                None,
                None,
                0,
            )
            .await;
        assert!(matches!(missing, Err(StorageError::NotFound { .. })));

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn bot_items_numbering_optimistic_lock_outbox_and_snooze_filtering() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let bot_a = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/a").to_string_lossy().into_owned(),
                "bot-a",
                "Bot A",
            ))
            .await
            .expect("create bot A");
        let bot_b = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/b").to_string_lossy().into_owned(),
                "bot-b",
                "Bot B",
            ))
            .await
            .expect("create bot B");

        // Per-bot numbering: A gets #1, #2; B independently gets #1.
        let item_a1 = storage
            .create_bot_item(NewBotItem {
                bot_id: bot_a.id.clone(),
                title: "发布前确认".to_owned(),
                description: "是否推送 tag？".to_owned(),
                status: BotItemStatus::NeedsYou,
                source: "routine".to_owned(),
                thread_id: bot_a.home_thread_id.clone(),
                question: Some(BotItemQuestion {
                    prompt: "确认发布 v1.0？".to_owned(),
                    options: vec!["确认发布".to_owned(), "取消".to_owned()],
                    recommended_index: Some(0),
                    allow_free_text: true,
                }),
                wait_reason: None,
            })
            .await
            .expect("create item a1");
        assert_eq!(item_a1.number, 1);
        assert_eq!(item_a1.version, 1);

        let item_a2 = storage
            .create_bot_item(NewBotItem {
                bot_id: bot_a.id.clone(),
                title: "等待外部 CI".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "app".to_owned(),
                thread_id: bot_a.home_thread_id.clone(),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create item a2");
        assert_eq!(item_a2.number, 2);

        let item_b1 = storage
            .create_bot_item(NewBotItem {
                bot_id: bot_b.id.clone(),
                title: "Bot B 任务".to_owned(),
                description: String::new(),
                status: BotItemStatus::Done,
                source: "app".to_owned(),
                thread_id: bot_b.home_thread_id.clone(),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create item b1");
        assert_eq!(item_b1.number, 1);
        assert!(item_b1.closed_at.is_some());

        // Snooze `item_a2` into the far future -> excluded from `only_needs_you = true` and `needs_you_count`.
        let snoozed = storage
            .snooze_bot_item(&item_a2.id, "2099-01-01T00:00:00Z".to_owned())
            .await
            .expect("snooze a2");
        assert_eq!(snoozed.version, 2);
        assert_eq!(
            snoozed.snoozed_until.as_deref(),
            Some("2099-01-01T00:00:00.000Z")
        );

        let needs_you_a = storage
            .list_bot_items(Some(&bot_a.id), true, false)
            .await
            .expect("list needs_you A");
        assert_eq!(needs_you_a.len(), 1);
        assert_eq!(needs_you_a[0].id, item_a1.id);

        let hydrated_a = storage
            .get_bot(&bot_a.id)
            .await
            .expect("get bot A")
            .expect("exists");
        assert_eq!(hydrated_a.needs_you_count, 1);

        // Snooze into the past -> expired snooze DOES appear in `only_needs_you = true`.
        let _ = storage
            .snooze_bot_item(&item_a2.id, "2020-01-01T00:00:00Z".to_owned())
            .await
            .expect("expire snooze a2");
        let needs_you_a2 = storage
            .list_bot_items(Some(&bot_a.id), true, false)
            .await
            .expect("list needs_you A after snooze expiry");
        assert_eq!(needs_you_a2.len(), 2);

        // `include_closed` filtering across all bots.
        let open_all = storage
            .list_bot_items(None, false, false)
            .await
            .expect("open all");
        assert_eq!(open_all.len(), 2);
        let with_closed = storage
            .list_bot_items(None, false, true)
            .await
            .expect("all with closed");
        assert_eq!(with_closed.len(), 3);

        // Optimistic lock conflict on stale `expected_version` for both update and answer.
        let stale_update = storage
            .update_bot_item(
                &item_a1.id,
                BotItemPatch {
                    expected_version: Some(99),
                    title: Some("Won't apply".to_owned()),
                    ..BotItemPatch::default()
                },
            )
            .await;
        assert!(matches!(stale_update, Err(StorageError::Conflict { .. })));

        let stale_answer = storage
            .answer_bot_item(&item_a1.id, Some(99), Some(0), None, "owner")
            .await;
        assert!(matches!(stale_answer, Err(StorageError::Conflict { .. })));

        // Out-of-bounds option index is rejected.
        let bad_option = storage
            .answer_bot_item(&item_a1.id, Some(item_a1.version), Some(5), None, "owner")
            .await;
        assert!(matches!(bad_option, Err(StorageError::InvalidInput(_))));

        // Valid answer atomically transitions to `working`, bumps version, clears snooze, and
        // enqueues a transactional Outbox row (`outbox_state = 'owed'`).
        let answered = storage
            .answer_bot_item(
                &item_a1.id,
                Some(item_a1.version),
                Some(0),
                Some("发吧".to_owned()),
                "owner",
            )
            .await
            .expect("answer item");
        assert_eq!(answered.status, BotItemStatus::Working);
        assert_eq!(answered.version, 2);
        assert!(answered.snoozed_until.is_none());

        let owed = storage
            .claim_owed_bot_item_events(16)
            .await
            .expect("claim outbox");
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].kind, "answered");
        assert_eq!(owed[0].item_id, item_a1.id);
        assert_eq!(owed[0].bot_id, bot_a.id);
        assert_eq!(owed[0].item_number, 1);
        assert_eq!(owed[0].payload["selectedOptionLabel"], "确认发布");
        assert_eq!(owed[0].payload["text"], "发吧");

        // Mark sent -> outbox drains cleanly.
        storage
            .mark_bot_item_event_sent(owed[0].event_id)
            .await
            .expect("mark sent");
        assert!(
            storage
                .claim_owed_bot_item_events(16)
                .await
                .expect("claim after sent")
                .is_empty()
        );

        // Update item to Done with matching version succeeds and sets closed_at.
        let closed = storage
            .update_bot_item(
                &item_a1.id,
                BotItemPatch {
                    expected_version: Some(answered.version),
                    status: Some(BotItemStatus::Done),
                    close_note: Some(Some("Released v1.0".to_owned())),
                    ..BotItemPatch::default()
                },
            )
            .await
            .expect("close item");
        assert_eq!(closed.status, BotItemStatus::Done);
        assert_eq!(closed.version, 3);
        assert!(closed.closed_at.is_some());
        assert_eq!(closed.close_note.as_deref(), Some("Released v1.0"));

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn routine_at_most_once_due_filtering_quota_hold_fatigue_rule_and_audit() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/ops").to_string_lossy().into_owned(),
                "ops",
                "Ops Bot",
            ))
            .await
            .expect("create bot");

        // Upsert new routine.
        let rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot.id.clone(),
                name: "每小时巡检".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("test -f /tmp/trigger".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: Some(BotUnattendedPolicy::ParkNeedsYou),
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "检查状态".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-05T12:00:00Z".to_owned()),
            })
            .await
            .expect("create routine");
        assert_eq!(
            storage
                .count_enabled_bot_routines(&bot.id)
                .await
                .expect("enabled count"),
            1
        );

        // `list_due_bot_routines` checks `next_run_at <= now_utc` even across RFC3339 variants.
        assert!(
            storage
                .list_due_bot_routines("2026-12-05T11:59:59.999Z", 10)
                .await
                .expect("not yet due")
                .is_empty()
        );
        let due = storage
            .list_due_bot_routines("2026-12-05T12:00:00.000Z", 10)
            .await
            .expect("due at exact instant");
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].id, rtn.id);

        // Quota hold suppresses due routine until `quota_hold_until <= now_utc`.
        storage
            .set_routine_quota_hold(&rtn.id, Some("2026-12-05T12:30:00Z"))
            .await
            .expect("set quota hold");
        assert!(
            storage
                .list_due_bot_routines("2026-12-05T12:15:00Z", 10)
                .await
                .expect("held by quota")
                .is_empty()
        );
        assert_eq!(
            storage
                .list_due_bot_routines("2026-12-05T12:30:00.000Z", 10)
                .await
                .expect("released from quota hold")
                .len(),
            1
        );
        storage
            .set_routine_quota_hold(&rtn.id, None)
            .await
            .expect("clear quota hold");

        // Paused owning Bot suppresses due routine.
        let _ = storage
            .update_bot(
                bot.id.clone(),
                BotPatch {
                    paused: Some(true),
                    ..BotPatch::default()
                },
            )
            .await
            .expect("pause bot");
        assert!(
            storage
                .list_due_bot_routines("2026-12-05T12:05:00Z", 10)
                .await
                .expect("suppressed while bot paused")
                .is_empty()
        );
        let _ = storage
            .update_bot(
                bot.id.clone(),
                BotPatch {
                    paused: Some(false),
                    ..BotPatch::default()
                },
            )
            .await
            .expect("unpause bot");

        // At-most-once slot claim: first succeeds & advances next_run_at; duplicate returns None without mutating.
        let claimed = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T12:00:00Z",
                Some("2026-12-05T13:00:00Z"),
            )
            .await
            .expect("claim slot")
            .expect("first claim succeeds");
        assert_eq!(claimed.status, BotRoutineRunStatus::Running);
        let after_claim = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(
            after_claim.pending_slot.as_deref(),
            Some("2026-12-05T12:00:00.000Z")
        );
        assert_eq!(
            after_claim.next_run_at.as_deref(),
            Some("2026-12-05T13:00:00.000Z")
        );

        let dup = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T12:00:00Z",
                Some("2026-12-05T14:00:00Z"),
            )
            .await
            .expect("duplicate claim check");
        assert!(dup.is_none());
        let unchanged = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine after dup")
            .expect("exists");
        assert_eq!(
            unchanged.next_run_at.as_deref(),
            Some("2026-12-05T13:00:00.000Z")
        );

        // Finish first run as QuietOk -> clears pending_slot and keeps failures = 0.
        let (done_run, done_rtn) = storage
            .finish_routine_run(
                &claimed.id,
                BotRoutineRunStatus::QuietOk,
                None,
                Some("all green".to_owned()),
                10,
            )
            .await
            .expect("finish quiet ok");
        assert_eq!(done_run.status, BotRoutineRunStatus::QuietOk);
        assert!(done_run.finished_at.is_some());
        let done_rtn = done_rtn.expect("routine returned");
        assert!(done_rtn.pending_slot.is_none());
        assert_eq!(done_rtn.consecutive_failures, 0);

        // Update existing routine via upsert, and reject cross-bot hijack with Forbidden.
        let updated_rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(rtn.id.clone()),
                bot_id: bot.id.clone(),
                name: "每小时巡检（更新）".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("test -f /tmp/trigger".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: Some(BotUnattendedPolicy::ParkNeedsYou),
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "检查状态".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-05T12:00:00Z".to_owned()),
            })
            .await
            .expect("update routine via upsert");
        assert_eq!(updated_rtn.id, rtn.id);
        assert_eq!(updated_rtn.name, "每小时巡检（更新）");

        let other_bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/other").to_string_lossy().into_owned(),
                "other-ops",
                "Other",
            ))
            .await
            .expect("create other bot");
        let hijack = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(rtn.id.clone()),
                bot_id: other_bot.id.clone(),
                name: "Hijack".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Hijack".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: None,
            })
            .await;
        assert!(matches!(hijack, Err(StorageError::Forbidden(_))));

        // Transient failures followed by Notified reset `consecutive_failures` back to 0.
        let fail_slot = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T15:00:00Z",
                Some("2026-12-05T16:00:00Z"),
            )
            .await
            .expect("claim transient failure slot")
            .expect("slot claimed");
        let (_, rtn_after_fail) = storage
            .finish_routine_run(
                &fail_slot.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("transient error".to_owned()),
                10,
            )
            .await
            .expect("finish transient failure");
        assert_eq!(rtn_after_fail.expect("rtn").consecutive_failures, 1);

        let ok_slot = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T16:00:00Z",
                Some("2026-12-05T17:00:00Z"),
            )
            .await
            .expect("claim recovery slot")
            .expect("slot claimed");
        let (_, rtn_after_ok) = storage
            .finish_routine_run(
                &ok_slot.id,
                BotRoutineRunStatus::Notified,
                None,
                Some("recovered".to_owned()),
                10,
            )
            .await
            .expect("finish recovery");
        assert_eq!(rtn_after_ok.expect("rtn").consecutive_failures, 0);

        // Fatigue Rule: 9 failures keep routine enabled; 10th failure auto-pauses it!
        for i in 1..=10u32 {
            let slot = format!("2026-12-06T{i:02}:00:00Z");
            let next = format!("2026-12-06T{:02}:00:00Z", i + 1);
            let run = storage
                .try_claim_routine_slot(&rtn.id, &slot, Some(&next))
                .await
                .expect("claim failure slot")
                .expect("unique slot");
            let (_, updated_rtn) = storage
                .finish_routine_run(
                    &run.id,
                    BotRoutineRunStatus::Failed,
                    None,
                    Some(format!("boom {i}")),
                    10,
                )
                .await
                .expect("finish failed");
            let updated_rtn = updated_rtn.expect("routine returned");
            assert_eq!(updated_rtn.consecutive_failures, i);
            if i < 10 {
                assert!(updated_rtn.enabled);
                assert!(updated_rtn.auto_paused_reason.is_none());
            } else {
                assert!(!updated_rtn.enabled);
                assert!(
                    updated_rtn
                        .auto_paused_reason
                        .as_deref()
                        .is_some_and(|r| r.contains("10"))
                );
            }
        }

        // Re-enabling via toggle_bot_routine clears auto_paused_reason and resets consecutive_failures = 0!
        let reenabled = storage
            .toggle_bot_routine(&rtn.id, true, Some("2026-12-07T00:00:00Z".to_owned()))
            .await
            .expect("re-enable routine")
            .expect("routine exists");
        assert!(reenabled.enabled);
        assert_eq!(reenabled.consecutive_failures, 0);
        assert!(reenabled.auto_paused_reason.is_none());
        assert_eq!(
            reenabled.next_run_at.as_deref(),
            Some("2026-12-07T00:00:00.000Z")
        );

        // Verify recent runs listing honors limit.
        let recent = storage
            .list_recent_bot_routine_runs(&bot.id, 5)
            .await
            .expect("recent runs");
        assert_eq!(recent.len(), 5);

        // Audit events append & list.
        let ev1 = storage
            .append_bot_audit_event(NewBotAuditEvent {
                bot_id: bot.id.clone(),
                run_id: None,
                initiator_kind: InitiatorKind::Routine,
                initiator_ref: Some(rtn.id.0.clone()),
                tool_name: "bot_item_ask".to_owned(),
                target_summary: Some("Ask owner about deploy".to_owned()),
                decision: "ask".to_owned(),
                reason: Some("external action gate".to_owned()),
                created_at: Some("2026-12-05T12:00:00.000Z".to_owned()),
            })
            .await
            .expect("append audit 1");
        let ev2 = storage
            .append_bot_audit_event(NewBotAuditEvent {
                bot_id: bot.id.clone(),
                run_id: None,
                initiator_kind: InitiatorKind::Person,
                initiator_ref: Some("owner".to_owned()),
                tool_name: "bash".to_owned(),
                target_summary: Some("rm -rf /etc".to_owned()),
                decision: "deny".to_owned(),
                reason: Some("outside workspace".to_owned()),
                created_at: Some("2026-12-05T12:01:00.000Z".to_owned()),
            })
            .await
            .expect("append audit 2");
        assert!(ev2 > ev1);

        let audits = storage
            .list_bot_audit_events(&bot.id, 10)
            .await
            .expect("list audits");
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].id, ev2);
        assert_eq!(audits[0].decision, "deny");
        assert_eq!(audits[1].id, ev1);
        assert_eq!(audits[1].initiator_kind, InitiatorKind::Routine);

        // Delete routine cascades its runs.
        assert!(
            storage
                .delete_bot_routine(&rtn.id)
                .await
                .expect("delete routine")
        );
        assert!(
            storage
                .list_bot_routines(&bot.id)
                .await
                .expect("routines empty")
                .is_empty()
        );
        assert!(
            storage
                .list_recent_bot_routine_runs(&bot.id, 10)
                .await
                .expect("runs cascaded")
                .is_empty()
        );

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn answer_bot_item_enforces_needs_you_status_and_question_validation() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path()
                    .join("bots/guards")
                    .to_string_lossy()
                    .into_owned(),
                "guards",
                "Guards Bot",
            ))
            .await
            .expect("create bot");

        // 1. Answering Done, Canceled, or Working items fails with Conflict and produces zero outbox events.
        for status in [
            BotItemStatus::Done,
            BotItemStatus::Canceled,
            BotItemStatus::Working,
        ] {
            let item = storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: format!("Item in {status:?}"),
                    description: String::new(),
                    status,
                    source: "app".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: None,
                    wait_reason: None,
                })
                .await
                .expect("create non-needs-you item");
            let before_closed_at = item.closed_at.clone();

            let err = storage
                .answer_bot_item(
                    &item.id,
                    Some(item.version),
                    None,
                    Some("should fail".to_owned()),
                    "owner",
                )
                .await;
            assert!(
                matches!(err, Err(StorageError::Conflict { .. })),
                "expected Conflict when answering {status:?}, got {err:?}"
            );

            // Item stays completely untouched.
            let reloaded = storage
                .get_bot_item(&item.id)
                .await
                .expect("reload item")
                .expect("exists");
            assert_eq!(reloaded.status, status);
            assert_eq!(reloaded.version, item.version);
            assert_eq!(reloaded.closed_at, before_closed_at);
        }

        // Also verify re-answering an item that already transitioned from NeedsYou -> Working fails with Conflict.
        let needs_you_item = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "Confirm deploy".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "routine".to_owned(),
                thread_id: bot.home_thread_id.clone(),
                question: Some(BotItemQuestion {
                    prompt: "Proceed?".to_owned(),
                    options: vec!["Yes".to_owned(), "No".to_owned()],
                    recommended_index: Some(0),
                    allow_free_text: false,
                }),
                wait_reason: None,
            })
            .await
            .expect("create needs_you item");

        // 2a. Free-text answer without selecting an option is rejected when `allow_free_text == false`.
        let free_text_rejected = storage
            .answer_bot_item(
                &needs_you_item.id,
                Some(needs_you_item.version),
                None,
                Some("maybe later".to_owned()),
                "owner",
            )
            .await;
        assert!(matches!(
            free_text_rejected,
            Err(StorageError::InvalidInput(_))
        ));

        // 2b. Selecting an option when `question` is None is rejected with InvalidInput.
        let no_question_item = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "No question struct".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "app".to_owned(),
                thread_id: bot.home_thread_id.clone(),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create no-question item");
        let opt_on_none = storage
            .answer_bot_item(
                &no_question_item.id,
                Some(no_question_item.version),
                Some(0),
                None,
                "owner",
            )
            .await;
        assert!(matches!(opt_on_none, Err(StorageError::InvalidInput(_))));

        // 2c. Selecting an option when `question.options` is empty is rejected with InvalidInput.
        let empty_options_item = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "Empty options".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "app".to_owned(),
                thread_id: bot.home_thread_id.clone(),
                question: Some(BotItemQuestion {
                    prompt: "Explain".to_owned(),
                    options: vec![],
                    recommended_index: None,
                    allow_free_text: true,
                }),
                wait_reason: None,
            })
            .await
            .expect("create empty-options item");
        let opt_on_empty = storage
            .answer_bot_item(
                &empty_options_item.id,
                Some(empty_options_item.version),
                Some(0),
                None,
                "owner",
            )
            .await;
        assert!(matches!(opt_on_empty, Err(StorageError::InvalidInput(_))));

        // Zero spurious outbox events were created by any rejected answer call.
        assert!(
            storage
                .claim_owed_bot_item_events(16)
                .await
                .expect("claim outbox before valid answer")
                .is_empty()
        );

        // Answering `needs_you_item` with a valid option succeeds once, then second answer fails with Conflict.
        let answered = storage
            .answer_bot_item(
                &needs_you_item.id,
                Some(needs_you_item.version),
                Some(0),
                None,
                "owner",
            )
            .await
            .expect("valid option answer");
        assert_eq!(answered.status, BotItemStatus::Working);

        let second_answer = storage
            .answer_bot_item(
                &needs_you_item.id,
                Some(answered.version),
                Some(1),
                None,
                "owner",
            )
            .await;
        assert!(matches!(second_answer, Err(StorageError::Conflict { .. })));

        // Exactly 1 owed outbox event exists (from the single accepted answer).
        let owed = storage
            .claim_owed_bot_item_events(16)
            .await
            .expect("claim outbox after valid answer");
        assert_eq!(owed.len(), 1);
        assert_eq!(owed[0].item_id, needs_you_item.id);

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn finish_routine_run_rejects_running_and_prevents_double_finalization() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let home_dir = dir
            .path()
            .join("bots/rtn-guards")
            .to_string_lossy()
            .into_owned();
        let bot = storage
            .create_bot_with_home(sample_new_bot(
                home_dir.clone(),
                "rtn-guards",
                "Routine Guards",
            ))
            .await
            .expect("create bot");
        let home_thread_id = bot.home_thread_id.clone().expect("home thread");

        let rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot.id.clone(),
                name: "Guard check".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-05T12:00:00Z".to_owned()),
            })
            .await
            .expect("create routine");

        let claimed = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T12:00:00Z",
                Some("2026-12-05T13:00:00Z"),
            )
            .await
            .expect("claim slot")
            .expect("slot claimed");

        // 1. Passing `Running` to `finish_routine_run` is rejected with InvalidInput and leaves slot intact.
        let running_err = storage
            .finish_routine_run(&claimed.id, BotRoutineRunStatus::Running, None, None, 10)
            .await;
        assert!(matches!(running_err, Err(StorageError::InvalidInput(_))));
        let still_running = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(
            still_running.pending_slot.as_deref(),
            Some("2026-12-05T12:00:00.000Z")
        );

        // 2. Attaching a real `RunId` while `Running` works without touching `pending_slot` or `consecutive_failures`.
        let session = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: home_thread_id.clone(),
                agent_id: "claude".to_owned(),
                instance_id: None,
                native_session_id: None,
                cwd: home_dir,
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .expect("create session");
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: home_thread_id,
                agent_session_id: session.id,
                status: RunStatus::Running,
                started_at: None,
            })
            .await
            .expect("create run");
        let attached = storage
            .attach_routine_run_id(&claimed.id, &run.id)
            .await
            .expect("attach run_id while running");
        assert_eq!(attached.run_id.as_ref(), Some(&run.id));
        assert_eq!(attached.status, BotRoutineRunStatus::Running);
        let after_attach = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine after attach")
            .expect("exists");
        assert_eq!(
            after_attach.pending_slot.as_deref(),
            Some("2026-12-05T12:00:00.000Z")
        );
        assert_eq!(after_attach.consecutive_failures, 0);

        // 3. Finalizing as Failed increments consecutive_failures to 1.
        let (finalized_run, finalized_rtn) = storage
            .finish_routine_run(
                &claimed.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("network error".to_owned()),
                10,
            )
            .await
            .expect("first finalize");
        assert_eq!(finalized_run.status, BotRoutineRunStatus::Failed);
        assert_eq!(finalized_run.run_id.as_ref(), Some(&run.id));
        assert_eq!(finalized_rtn.expect("rtn").consecutive_failures, 1);

        // 4. Duplicate finalization fails with Conflict and does NOT double-increment consecutive_failures!
        let dup_fail = storage
            .finish_routine_run(
                &claimed.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("duplicate".to_owned()),
                10,
            )
            .await;
        assert!(matches!(dup_fail, Err(StorageError::Conflict { .. })));

        let dup_ok = storage
            .finish_routine_run(
                &claimed.id,
                BotRoutineRunStatus::QuietOk,
                None,
                Some("late ok".to_owned()),
                10,
            )
            .await;
        assert!(matches!(dup_ok, Err(StorageError::Conflict { .. })));

        let attach_after_done = storage.attach_routine_run_id(&claimed.id, &run.id).await;
        assert!(matches!(
            attach_after_done,
            Err(StorageError::Conflict { .. })
        ));

        let rtn_after_dups = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine after dup finalize")
            .expect("exists");
        assert_eq!(rtn_after_dups.consecutive_failures, 1);

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn snooze_guard_outbox_state_guard_and_rfc3339_canonicalization() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/canon").to_string_lossy().into_owned(),
                "canon",
                "Canon Bot",
            ))
            .await
            .expect("create bot");

        // 1. Snoozing Working, Done, or Canceled items fails with Conflict without mutating item or inserting events.
        for status in [
            BotItemStatus::Working,
            BotItemStatus::Done,
            BotItemStatus::Canceled,
        ] {
            let item = storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: format!("Non-snoozable {status:?}"),
                    description: String::new(),
                    status,
                    source: "app".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: None,
                    wait_reason: None,
                })
                .await
                .expect("create non-needs-you item");

            let events_before: i64 = storage
                .run({
                    let id = item.id.0.clone();
                    move |conn| {
                        Ok(conn.query_row(
                            "SELECT COUNT(*) FROM bot_item_events WHERE item_id = ?1",
                            params![id],
                            |r| r.get(0),
                        )?)
                    }
                })
                .await
                .expect("count events before");

            let err = storage
                .snooze_bot_item(&item.id, "2099-01-01T00:00:00Z".to_owned())
                .await;
            assert!(
                matches!(err, Err(StorageError::Conflict { .. })),
                "expected Conflict snoozing {status:?}, got {err:?}"
            );

            let reloaded = storage
                .get_bot_item(&item.id)
                .await
                .expect("reload item")
                .expect("exists");
            assert_eq!(reloaded.version, item.version);
            assert!(reloaded.snoozed_until.is_none());

            let events_after: i64 = storage
                .run({
                    let id = item.id.0.clone();
                    move |conn| {
                        Ok(conn.query_row(
                            "SELECT COUNT(*) FROM bot_item_events WHERE item_id = ?1",
                            params![id],
                            |r| r.get(0),
                        )?)
                    }
                })
                .await
                .expect("count events after");
            assert_eq!(events_after, events_before);
        }

        // 2. `mark_bot_item_event_sent` rejects `'none'` events with Conflict and stays idempotent on `'sent'`.
        let needs_you = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "Ask".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "app".to_owned(),
                thread_id: bot.home_thread_id.clone(),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create needs_you");
        let created_event_id: i64 = storage
            .run({
                let id = needs_you.id.0.clone();
                move |conn| {
                    Ok(conn.query_row(
                        "SELECT id FROM bot_item_events WHERE item_id = ?1 AND outbox_state = 'none' LIMIT 1",
                        params![id],
                        |r| r.get(0),
                    )?)
                }
            })
            .await
            .expect("find created event");
        let mark_none_err = storage.mark_bot_item_event_sent(created_event_id).await;
        assert!(matches!(mark_none_err, Err(StorageError::Conflict { .. })));

        let answered = storage
            .answer_bot_item(
                &needs_you.id,
                Some(needs_you.version),
                None,
                Some("ok".to_owned()),
                "owner",
            )
            .await
            .expect("answer needs_you");
        assert_eq!(answered.status, BotItemStatus::Working);
        let owed_events = storage
            .claim_owed_bot_item_events(8)
            .await
            .expect("claim owed");
        assert_eq!(owed_events.len(), 1);
        storage
            .mark_bot_item_event_sent(owed_events[0].event_id)
            .await
            .expect("first mark sent");
        storage
            .mark_bot_item_event_sent(owed_events[0].event_id)
            .await
            .expect("second mark sent idempotent");

        // Fresh NeedsYou item for malformed timestamp checks.
        let needs_you_ts = storage
            .create_bot_item(NewBotItem {
                bot_id: bot.id.clone(),
                title: "Timestamp check".to_owned(),
                description: String::new(),
                status: BotItemStatus::NeedsYou,
                source: "app".to_owned(),
                thread_id: bot.home_thread_id.clone(),
                question: None,
                wait_reason: None,
            })
            .await
            .expect("create needs_you_ts");

        // Malformed timestamps rejected on snooze & update_bot_item.
        for bad in ["", "   ", "invalid", "now"] {
            assert!(matches!(
                storage
                    .snooze_bot_item(&needs_you_ts.id, bad.to_owned())
                    .await,
                Err(StorageError::InvalidInput(_))
            ));
            assert!(matches!(
                storage
                    .update_bot_item(
                        &needs_you_ts.id,
                        BotItemPatch {
                            snoozed_until: Some(Some(bad.to_owned())),
                            ..BotItemPatch::default()
                        },
                    )
                    .await,
                Err(StorageError::InvalidInput(_))
            ));
        }

        // 3. Routine slot canonicalization deduplicates equivalent RFC3339 instants across timezones
        //    and rejects malformed timestamps across all routine timestamp APIs.
        let rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot.id.clone(),
                name: "TZ canon".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-05T20:00:00+08:00".to_owned()),
            })
            .await
            .expect("create routine with +08:00 next_run_at");
        assert_eq!(rtn.next_run_at.as_deref(), Some("2026-12-05T12:00:00.000Z"));

        // Claiming with `Z` canonicalizes to `.000Z`; re-claiming same instant with `+08:00` deduplicates!
        let first_claim = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T12:00:00Z",
                Some("2026-12-05T21:00:00+08:00"),
            )
            .await
            .expect("first claim")
            .expect("claimed");
        assert_eq!(first_claim.scheduled_instant, "2026-12-05T12:00:00.000Z");

        let tz_dup = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T20:00:00+08:00",
                Some("2026-12-05T22:00:00+08:00"),
            )
            .await
            .expect("tz dup check");
        assert!(tz_dup.is_none());

        // Manual runNow keys (`manual:<id>`) are allowed and deduplicated; bare `manual:` is rejected.
        let manual = storage
            .try_claim_routine_slot(&rtn.id, "manual:req-1", Some("2026-12-05T13:00:00Z"))
            .await
            .expect("manual slot")
            .expect("manual claimed");
        assert_eq!(manual.scheduled_instant, "manual:req-1");
        assert!(
            storage
                .try_claim_routine_slot(&rtn.id, "manual:req-1", Some("2026-12-05T13:00:00Z"))
                .await
                .expect("dup manual")
                .is_none()
        );
        assert!(matches!(
            storage
                .try_claim_routine_slot(&rtn.id, "manual:", None)
                .await,
            Err(StorageError::InvalidInput(_))
        ));

        // Malformed timestamps rejected everywhere.
        for bad in ["", "invalid", "now"] {
            assert!(matches!(
                storage.list_due_bot_routines(bad, 10).await,
                Err(StorageError::InvalidInput(_))
            ));
            assert!(matches!(
                storage.set_routine_quota_hold(&rtn.id, Some(bad)).await,
                Err(StorageError::InvalidInput(_))
            ));
            assert!(matches!(
                storage
                    .toggle_bot_routine(&rtn.id, true, Some(bad.to_owned()))
                    .await,
                Err(StorageError::InvalidInput(_))
            ));
            assert!(matches!(
                storage.try_claim_routine_slot(&rtn.id, bad, None).await,
                Err(StorageError::InvalidInput(_))
            ));
            assert!(matches!(
                storage
                    .try_claim_routine_slot(&rtn.id, "2026-12-06T00:00:00Z", Some(bad))
                    .await,
                Err(StorageError::InvalidInput(_))
            ));
        }

        // Pre-existing malformed timestamp rows fail closed in `list_due_bot_routines`.
        storage
            .run({
                let rid = rtn.id.0.clone();
                move |conn| {
                    conn.execute(
                        "UPDATE bot_routines SET next_run_at = '0000-malformed' WHERE id = ?1",
                        params![rid],
                    )?;
                    Ok(())
                }
            })
            .await
            .expect("corrupt next_run_at");
        assert!(
            storage
                .list_due_bot_routines("2099-01-01T00:00:00Z", 10)
                .await
                .expect("malformed next_run_at fails closed")
                .is_empty()
        );

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn stage1_recovery_settles_stale_running_routine_runs_without_incrementing_failures() {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(dir.path().join("recovery.db")).expect("open storage");

        let bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/rec").to_string_lossy().into_owned(),
                "rec-bot",
                "Recovery Bot",
            ))
            .await
            .expect("create bot");

        let rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot.id.clone(),
                name: "Crash Routine".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::BotHome,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-05T00:00:00Z".to_owned()),
            })
            .await
            .expect("upsert routine");

        // Record 3 legitimate failures first.
        for idx in 1..=3u32 {
            let slot = format!("manual:fail-{idx}");
            let claimed = storage
                .try_claim_routine_slot(&rtn.id, &slot, Some("2026-12-05T00:05:00Z"))
                .await
                .expect("claim")
                .expect("claimed");
            let _ = storage
                .finish_routine_run(&claimed.id, BotRoutineRunStatus::Failed, None, None, 10)
                .await
                .expect("fail");
        }

        // Now claim a slot and simulate a crash leaving `status = 'running'` and `pending_slot` set.
        let stale = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-05T00:05:00Z",
                Some("2026-12-05T00:10:00Z"),
            )
            .await
            .expect("claim stale")
            .expect("claimed stale");
        assert_eq!(stale.status, BotRoutineRunStatus::Running);

        // Stage-1 recovery settles the stale running ledger row and clears `pending_slot`,
        // preserving `consecutive_failures == 3` and `enabled == true`.
        let report = storage.recover().await.expect("recover");
        assert_eq!(report.interrupted_routine_runs, vec![stale.id.clone()]);
        assert!(!report.is_clean());

        let runs = storage
            .list_recent_bot_routine_runs(&bot.id, 10)
            .await
            .expect("list runs");
        let recovered = runs.iter().find(|r| r.id == stale.id).expect("stale row");
        assert_eq!(recovered.status, BotRoutineRunStatus::Failed);
        assert_eq!(
            recovered.summary.as_deref(),
            Some("主机异常重启，运行已中断")
        );
        assert!(recovered.finished_at.is_some());

        let after_rtn = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(after_rtn.pending_slot, None);
        assert_eq!(
            after_rtn.consecutive_failures, 3,
            "Stage-1 crash recovery MUST NOT increment consecutive_failures"
        );
        assert!(after_rtn.enabled);
        assert!(after_rtn.auto_paused_reason.is_none());

        // Second recover() is an idempotent clean no-op.
        let clean = storage.recover().await.expect("recover 2");
        assert!(clean.is_clean());

        // Also verify `advance_routine_next_run_if_enabled` preserves consecutive_failures and
        // never re-enables a paused routine.
        assert!(
            storage
                .advance_routine_next_run_if_enabled(
                    &rtn.id,
                    Some("2026-12-06T00:00:00Z".to_owned()),
                    false
                )
                .await
                .expect("advance enabled")
        );
        let advanced = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get advanced")
            .expect("exists");
        assert_eq!(advanced.consecutive_failures, 3);
        assert_eq!(
            advanced.next_run_at.as_deref(),
            Some("2026-12-06T00:00:00.000Z")
        );

        let _paused = storage
            .toggle_bot_routine(&rtn.id, false, None)
            .await
            .expect("pause");
        assert!(
            !storage
                .advance_routine_next_run_if_enabled(
                    &rtn.id,
                    Some("2026-12-07T00:00:00Z".to_owned()),
                    false
                )
                .await
                .expect("advance paused is no-op")
        );
        let still_paused = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get paused")
            .expect("exists");
        assert!(!still_paused.enabled);
        assert_eq!(still_paused.next_run_at, None);

        storage.shutdown().await.expect("shutdown");
    }

    #[test]
    fn bot_channel_dispatch_schema_is_initialized_independently() {
        let mut conn = Connection::open_in_memory().expect("open test database");
        conn.execute_batch(SCHEMA_V1_SQL).expect("apply schema v1");
        ensure_bots_schema(&mut conn).expect("initialize Bot tables");

        // A channel table can already exist when the dispatch ledger still needs initialization.
        conn.execute_batch("DROP TABLE bot_channel_dispatches;")
            .expect("remove dispatch table from the in-memory fixture");
        ensure_bots_schema(&mut conn).expect("initialize dispatch ledger");
        ensure_bots_schema(&mut conn).expect("initialize idempotently");

        let objects: i64 = conn
            .query_row(
                "SELECT count(*) FROM sqlite_master
                 WHERE tbl_name = 'bot_channel_dispatches' AND sql IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .expect("inspect dispatch schema");
        assert_eq!(
            objects, 4,
            "dispatch table and its three indexes must exist"
        );
    }

    #[tokio::test]
    async fn legacy_bot_routines_table_upgrades_additively_with_model_override_columns() {
        let dir = tempdir().expect("tempdir");
        let db_path = dir.path().join("legacy_routines.db");

        // 1. Initialize a v1 DB with an older `bot_routines` table missing the 4 model override
        //    columns (`agent_id`, `instance_id`, `model_id`, `effort`) and insert a legacy row.
        {
            let mut conn = Connection::open(&db_path).expect("open raw sqlite");
            conn.pragma_update(None, "foreign_keys", "ON")
                .expect("fk on");
            conn.execute_batch(SCHEMA_V1_SQL).expect("apply schema v1");
            conn.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)
                .expect("set user_version 1");
            ensure_bots_schema(&mut conn).expect("ensure initial bots schema");
            conn.execute_batch(
                "DROP TABLE bot_routine_runs;
                 DROP TABLE bot_routines;
                 CREATE TABLE bot_routines (
                     id                   TEXT PRIMARY KEY,
                     bot_id               TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
                     name                 TEXT NOT NULL,
                     enabled              INTEGER NOT NULL DEFAULT 1,
                     created_by           TEXT NOT NULL DEFAULT 'owner',
                     trigger_kind         TEXT NOT NULL,
                     schedule_spec        TEXT,
                     timezone             TEXT NOT NULL DEFAULT 'UTC',
                     event_filter_json    TEXT,
                     precheck_cmd         TEXT,
                     session_mode         TEXT NOT NULL DEFAULT 'isolated',
                     routine_thread_id    TEXT REFERENCES threads(id) ON DELETE SET NULL,
                     target_project_id    TEXT REFERENCES projects(id) ON DELETE SET NULL,
                     unattended_override  TEXT,
                     prompt               TEXT NOT NULL,
                     skill_refs_json      TEXT NOT NULL DEFAULT '[]',
                     missed_run_policy    TEXT NOT NULL DEFAULT 'skip',
                     grace_secs           INTEGER NOT NULL DEFAULT 600,
                     pending_slot         TEXT,
                     next_run_at          TEXT,
                     quota_hold_until     TEXT,
                     consecutive_failures INTEGER NOT NULL DEFAULT 0,
                     auto_paused_reason   TEXT,
                     created_at           TEXT NOT NULL,
                     updated_at           TEXT NOT NULL
                 );
                 INSERT INTO bots (
                     id, slug, name, title, description, avatar_json,
                     default_agent_id, permission_level, external_action_policy,
                     unattended_policy, code_task_worktree_mode, max_concurrent_tasks,
                     memory_mode, notify_policy_json, paused, created_at, updated_at
                 ) VALUES (
                     'bot_legacy', 'legacy-bot', 'Legacy', 'Legacy', 'Legacy', '{}',
                     'claude', 'workspace', 'ask',
                     'park-needs-you', 'auto', 2,
                     'auto', '{}', 0, '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z'
                 );
                 INSERT INTO bot_routines (
                     id, bot_id, name, enabled, created_by, trigger_kind, schedule_spec,
                     timezone, session_mode, prompt, skill_refs_json, missed_run_policy,
                     grace_secs, quota_hold_until, consecutive_failures, created_at, updated_at
                 ) VALUES (
                     'rtn_legacy', 'bot_legacy', 'Legacy Cron', 1, 'owner', 'cron', '0 9 * * *',
                     'UTC', 'isolated', 'Check legacy', '[]', 'skip',
                     600, '2099-01-01T00:00:00.000Z', 0,
                     '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z'
                 );",
            )
            .expect("seed legacy bot_routines table");
        }

        // 2. Reopen via `StorageHandle::open`: additive upgrade keeps `user_version == 1`, reads
        //    the legacy row with `None` overrides, and clears `quota_hold_until` on model change.
        let storage = StorageHandle::open(&db_path).expect("reopen upgraded storage");
        let pragmas = storage.inspect_pragmas().await.expect("inspect pragmas");
        assert_eq!(pragmas.user_version, CURRENT_SCHEMA_VERSION as i32);

        let legacy = storage
            .get_bot_routine(&BotRoutineId("rtn_legacy".into()))
            .await
            .expect("read legacy routine")
            .expect("legacy routine exists");
        assert_eq!(legacy.agent_id, None);
        assert_eq!(legacy.instance_id, None);
        assert_eq!(legacy.model_id, None);
        assert_eq!(legacy.effort, None);
        assert_eq!(
            legacy.quota_hold_until.as_deref(),
            Some("2099-01-01T00:00:00.000Z")
        );

        let updated = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(legacy.id.clone()),
                bot_id: BotId("bot_legacy".into()),
                name: "Legacy Cron".into(),
                enabled: true,
                created_by: "owner".into(),
                trigger_kind: BotRoutineTriggerKind::Cron,
                schedule_spec: Some("0 9 * * *".into()),
                timezone: "UTC".into(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: Some("codex".into()),
                instance_id: Some("codex-work".into()),
                model_id: Some("gpt-5.3-codex".into()),
                effort: Some("high".into()),
                prompt: "Check legacy".into(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-09T09:00:00.000Z".into()),
            })
            .await
            .expect("update legacy routine with explicit model");
        assert_eq!(updated.agent_id.as_deref(), Some("codex"));
        assert_eq!(updated.instance_id.as_deref(), Some("codex-work"));
        assert_eq!(updated.model_id.as_deref(), Some("gpt-5.3-codex"));
        assert_eq!(updated.effort.as_deref(), Some("high"));
        assert_eq!(
            updated.quota_hold_until, None,
            "switching a routine's model MUST clear stale quota_hold_until"
        );

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn code_review_manual_slot_preserves_next_run_duplicate_advances_and_delete_cleans_audit()
    {
        let dir = tempdir().expect("tempdir");
        let storage = StorageHandle::open(":memory:").expect("open memory db");

        let bot = storage
            .create_bot_with_home(sample_new_bot(
                dir.path().join("bots/ops").to_string_lossy().into_owned(),
                "ops",
                "Ops Bot",
            ))
            .await
            .expect("create bot");

        let rtn = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: None,
                bot_id: bot.id.clone(),
                name: "每小时巡检".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "检查状态".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-10T10:00:00.000Z".to_owned()),
            })
            .await
            .expect("create routine");

        // 1. Manual slot claim MUST preserve DB `next_run_at` even when caller passes a stale or
        //    empty `next_run_at` snapshot.
        let manual = storage
            .try_claim_routine_slot(
                &rtn.id,
                "manual:test-preserve-1",
                Some("2020-01-01T00:00:00.000Z"),
            )
            .await
            .expect("claim manual slot")
            .expect("manual slot succeeds");
        assert_eq!(manual.status, BotRoutineRunStatus::Running);
        let after_manual = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine")
            .expect("exists");
        assert_eq!(
            after_manual.next_run_at.as_deref(),
            Some("2026-12-10T10:00:00.000Z"),
            "manual slot claim must never clobber bot_routines.next_run_at"
        );

        // 2. If `next_run_at` is stuck on an already-claimed scheduled slot (e.g. NTP step-back),
        //    retrying `try_claim_routine_slot` returns `Ok(None)` AND advances `next_run_at` so
        //    the scheduler does not spin retrying it until `grace_secs` expires.
        let _ = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-10T10:00:00.000Z",
                Some("2026-12-10T11:00:00.000Z"),
            )
            .await
            .expect("initial slot claim")
            .expect("initial slot succeeds");
        // Simulate routine `next_run_at` getting reset back to the already-claimed instant.
        let _ = storage
            .upsert_bot_routine(UpsertBotRoutine {
                id: Some(rtn.id.clone()),
                bot_id: bot.id.clone(),
                name: "每小时巡检".to_owned(),
                enabled: true,
                created_by: "owner".to_owned(),
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("3600".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: None,
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "检查状态".to_owned(),
                skill_refs: vec![],
                missed_run_policy: BotRoutineMissedPolicy::Skip,
                next_run_at: Some("2026-12-10T10:00:00.000Z".to_owned()),
            })
            .await
            .expect("reset next_run_at");
        let dup = storage
            .try_claim_routine_slot(
                &rtn.id,
                "2026-12-10T10:00:00.000Z",
                Some("2026-12-10T12:00:00.000Z"),
            )
            .await
            .expect("duplicate slot claim");
        assert!(dup.is_none());
        let after_dup = storage
            .get_bot_routine(&rtn.id)
            .await
            .expect("get routine after dup")
            .expect("exists");
        assert_eq!(
            after_dup.next_run_at.as_deref(),
            Some("2026-12-10T12:00:00.000Z"),
            "duplicate scheduled slot stuck on next_run_at must advance next_run_at"
        );

        // 3. Deleting a Bot must clean up its `bot_audit_events` rows.
        storage
            .append_bot_audit_event(NewBotAuditEvent {
                bot_id: bot.id.clone(),
                run_id: None,
                initiator_kind: InitiatorKind::Person,
                initiator_ref: None,
                tool_name: "test.audit".into(),
                target_summary: None,
                decision: "allow".into(),
                reason: None,
                created_at: None,
            })
            .await
            .expect("append audit");
        assert_eq!(
            storage
                .list_bot_audit_events(&bot.id, 10)
                .await
                .expect("list audit")
                .len(),
            1
        );
        let purged = storage
            .delete_bot_returning_purged_threads(&bot.id)
            .await
            .expect("delete bot")
            .expect("bot existed");
        assert!(!purged.is_empty());
        assert!(
            storage
                .list_bot_audit_events(&bot.id, 10)
                .await
                .expect("list audit after delete")
                .is_empty(),
            "deleting a Bot must remove orphaned bot_audit_events rows"
        );

        storage.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn legacy_archived_main_topics_with_real_and_default_titles_classify_separately_from_side_tasks()
     {
        let storage = StorageHandle::open(":memory:").expect("open in-memory storage");
        let created = storage
            .create_bot_with_home(NewBotWithHome {
                id: None,
                slug: "legacy-topic-qa".into(),
                name: "历史话题验收".into(),
                title: "QA".into(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "claude".into(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Ask,
                home_dir: "/tmp/pigcode-legacy-topic-qa".into(),
                linked_project_ids: Vec::new(),
            })
            .await
            .expect("create bot");
        let bot_id = created.id.clone();
        let home_proj_id = created.home_project_id.clone().expect("home_project_id");
        let home_tid = created.home_thread_id.clone().expect("home_thread_id");

        // 1. Pre-upgrade archived main topic with real inferred title (`QA-MAIN-OLD`, is_archived_topic=0).
        let legacy_real_title_tid = ThreadId("th_bot_legacy_real_title".into());
        // 2. Pre-upgrade archived main topic with default prefix title (`历史话题 · 12-10`, is_archived_topic=0).
        let legacy_default_title_tid = ThreadId("th_legacy_custom_prefix".into());
        // 3. Pre-upgrade archived real side task (`th_btask_*`, even without parent_thread_id).
        let legacy_side_task_tid = ThreadId("th_btask_legacy_side".into());
        storage
            .run({
                let bot_id = bot_id.clone();
                let home_proj_id = home_proj_id.clone();
                let t1 = legacy_real_title_tid.clone();
                let t2 = legacy_default_title_tid.clone();
                let t3 = legacy_side_task_tid.clone();
                move |conn| {
                    for (tid, title) in [
                        (&t1, "QA-MAIN-OLD"),
                        (&t2, "历史话题 · 12-10 09:00"),
                        (&t3, "修登录页样式"),
                    ] {
                        conn.execute(
                            "INSERT INTO threads (
                                id, project_id, parent_thread_id, worktree_id, title,
                                default_agent_id, permission_mode, plan_mode, pinned,
                                read_seq, created_at, updated_at, archived_at,
                                bot_id, thread_kind, task_state, routine_id, silent_unread,
                                is_archived_topic
                             ) VALUES (
                                ?1, ?2, NULL, NULL, ?3,
                                'claude', 'approval-required', 0, 0,
                                0, '2026-12-10T09:00:00Z', '2026-12-10T09:05:00Z', '2026-12-10T09:05:00Z',
                                ?4, 'bot-side-task', 'archived', NULL, 0,
                                0
                             )",
                            params![tid.0, home_proj_id.0, title, bot_id.0],
                        )?;
                    }
                    // Re-run `ensure_bots_schema` to verify idempotent startup backfill sets column to 1
                    // for BOTH legacy main topics while leaving side tasks at 0!
                    ensure_bots_schema(conn)?;
                    ensure_bots_schema(conn)?;
                    let c1: i64 = conn.query_row(
                        "SELECT is_archived_topic FROM threads WHERE id = ?1",
                        params![t1.0],
                        |r| r.get(0),
                    )?;
                    let c2: i64 = conn.query_row(
                        "SELECT is_archived_topic FROM threads WHERE id = ?1",
                        params![t2.0],
                        |r| r.get(0),
                    )?;
                    let c3: i64 = conn.query_row(
                        "SELECT is_archived_topic FROM threads WHERE id = ?1",
                        params![t3.0],
                        |r| r.get(0),
                    )?;
                    assert_eq!(c1, 1, "legacy real-titled th_bot_* must backfill is_archived_topic=1");
                    assert_eq!(c2, 1, "legacy default-titled topic must backfill is_archived_topic=1");
                    assert_eq!(c3, 0, "legacy th_btask_* side task must stay is_archived_topic=0");
                    Ok(())
                }
            })
            .await
            .expect("insert and backfill legacy threads");

        // 4. Append a message event to the current home thread, then rotate via `rotate_bot_home_thread`.
        storage
            .append_event(crate::storage::NewThreadEvent {
                thread_id: home_tid.clone(),
                run_id: None,
                payload: pigcode_protocol::ThreadEventPayload::MessageUser {
                    text: "新主话题第一条消息".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                },
                attribution: crate::storage::ItemAttribution::default(),
                created_at: None,
            })
            .await
            .expect("append home thread message");
        let rotated = storage
            .rotate_bot_home_thread(bot_id.clone(), Some("新版主话题标题".into()))
            .await
            .expect("rotate bot home thread");
        assert_eq!(
            rotated.archived_topic.as_ref().map(|t| &t.thread_id),
            Some(&home_tid)
        );

        let all_tasks = storage
            .list_bot_tasks(&bot_id, true)
            .await
            .expect("list all bot tasks including archived");
        let by_id = |tid: &ThreadId| {
            all_tasks
                .iter()
                .find(|t| &t.thread_id == tid)
                .expect("task present")
        };
        assert!(by_id(&legacy_real_title_tid).is_archived_topic);
        assert!(by_id(&legacy_default_title_tid).is_archived_topic);
        assert!(by_id(&home_tid).is_archived_topic);
        assert!(!by_id(&legacy_side_task_tid).is_archived_topic);

        storage.shutdown().await.expect("shutdown");
    }
}
