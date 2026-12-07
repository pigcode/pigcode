//! SQLite WAL v1 persistence engine, dedicated OS-thread DB actor, and startup crash recovery.
//!
//! All storage entrypoints take an explicit `db_path: &Path` without coupling to `crate::config`.

mod agent_references;
pub mod attachments;
pub(crate) mod bot_approvals;
pub(crate) mod bot_channels;
pub(crate) mod bot_connectors;
pub(crate) mod bot_learning;
pub(crate) mod bot_reminders;
pub(crate) mod bot_task_queue;
pub mod bots;
pub mod checkpoints;
pub mod db;
pub mod delegation;
pub mod events;
pub mod items;
pub mod kb;
pub mod model_limits;
pub mod projects;
pub mod receipts;
pub mod recovery;
pub mod requests;
pub mod runs;
pub mod sessions;
pub mod threads;
pub mod usage;
pub mod worktrees;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{SecondsFormat, Utc};
use pigcode_protocol::{
    CheckpointPhase, CommandId, ErrorCode, PendingRequestKind, PermissionMode, RunStatus,
    WorktreeStatus,
};
use rusqlite::ffi;
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

pub use attachments::{
    DEFAULT_STAGING_ATTACHMENT_TTL, InspectedImage, ResolvedAttachment, inspect_image_bytes,
    sanitize_attachment_file_name, validate_storage_name,
};
pub use bot_channels::{
    BotChannelDispatchProvenance, BotChannelDispatchRecord, ClaimNewBotChannelDispatch,
    NewBotChannelMessage, RetryDispatchExpectation, UpsertBotChannelDispatch,
};
pub use bot_connectors::{
    BindConnectorThreadOutcome, InboundClaimOutcome, NewBotConnectorEvent, PAIRING_CODE_ALPHABET,
    PairingRequestOutcome, ResolvedConnectorPairing, UpsertBotConnectorRecord,
    hash_outbound_url_tag, mask_url_preview, redact_connector_prompt_text, redact_urls_in_text,
};
pub use bot_learning::NewBotLearningProposal;
pub use bots::{
    BOT_AUDIT_EVENTS_TABLE_SQL, BOT_ITEM_EVENTS_TABLE_SQL, BOT_ITEMS_TABLE_SQL,
    BOT_ROUTINE_RUNS_TABLE_SQL, BOT_ROUTINES_TABLE_SQL, BOTS_ADDITIVE_SCHEMA_HOOK, BOTS_TABLE_SQL,
    BotAuditEventRecord, BotItemOutboxEvent, BotItemPatch, BotItemRecord, BotPatch, BotRecord,
    BotRoutineRecord, BotRoutineRunRecord, BotTaskRecord, BotThreadMessageRow,
    DEFAULT_BOT_LOG_LIMIT, MAX_BOT_HISTORY_SCAN_ROWS, MAX_BOT_LOG_LIMIT, NewBotAuditEvent,
    NewBotItem, NewBotSideThread, NewBotWithHome, RunInitiatorMetadata, UpsertBotRoutine,
    ensure_bots_schema,
};
pub use checkpoints::NewCheckpoint;
pub use db::{
    AdditiveSchemaHook, AdditiveSchemaMigrationFn, BUILTIN_ADDITIVE_SCHEMA_HOOKS, BUSY_TIMEOUT_MS,
    CURRENT_SCHEMA_VERSION, DEFAULT_ACTOR_CHANNEL_CAPACITY, DbPragmaInfo, SCHEMA_V1_SQL,
    StorageHandle, apply_additive_schema_hooks, ensure_columns_exist, ensure_table_ddl,
    open_connection, open_connection_with_hooks, open_read_only,
};
pub use delegation::{
    CompletionWakePolicy, DELEGATED_TASKS_TABLE_SQL, DelegatedTaskPatch, DelegatedTaskRecord,
    DelegationDeliveryState, NewDelegatedTask, delegated_task_status_from_str,
    delegated_task_status_to_str,
};
pub use events::{
    AppendedEvent, DEFAULT_EVENTS_LIMIT, MAX_EVENTS_LIMIT, NewThreadEvent, ThreadEventsPage,
    ThreadEventsQuery, event_payload_kind,
};
pub use items::{
    ItemAttribution, ThreadItem, ThreadItemKind, plan_item_id, subagent_item_id, tool_item_id,
};
pub use kb::{
    DEFAULT_KB_TRASH_RETENTION_DAYS, KB_ADDITIVE_SCHEMA_HOOK, KB_TABLES_SQL, KbProjectMountRecord,
    KbRecord, KnowledgeBasePatch, MAX_KB_TRASH_RETENTION_DAYS, NewKnowledgeBase,
    StoredKbAgentPolicy, VisibleKbRecord, ensure_kb_tables, generate_kb_id,
};
pub use model_limits::{
    LocalContextCatalogRoots, LocalModelContextCatalog, resolve_catalog_model_context_window,
    resolve_thread_model_context_window,
};
pub use projects::{
    DEFAULT_PROJECT_LIST_LIMIT, MAX_PROJECT_LIST_LIMIT, NewProject, ProjectListQuery, ProjectPage,
};
pub use receipts::{ReceiptLookup, ReceiptOutcome, compute_request_fingerprint};
pub use recovery::{
    HOST_RESTART_REASON, HOST_RESTARTED_NOTICE_KEY, HOST_RESTARTED_NOTICE_MESSAGE, RecoveryReport,
    recover_database_conn,
};
pub use requests::{
    NewPendingRequest, PendingRequestRecord, PendingRequestStatus, ResolveRequestOutcome,
};
pub(crate) use requests::{
    is_private_chrome_picker_question_id, payload_has_private_chrome_picker,
};
pub use runs::{NewRun, RunRecord, RunStatusUpdate, is_terminal_run_status};
pub use sessions::{
    AgentSessionRecord, AgentSessionStatus, HandoffDelivery, HandoffStrategy, NewAgentSession,
    NewThreadHandoff, ThreadHandoffRecord,
};
pub use threads::{
    DEFAULT_THREAD_LIST_LIMIT, MAX_THREAD_LIST_LIMIT, NewThread, RewindThreadOutcome,
    ThreadListQuery, ThreadPage, ThreadPatch, ThreadRecord,
};
pub use usage::{
    DEFAULT_USAGE_PAGE_SIZE, ExternalUsageRecord, MAX_BY_MODEL_SUMMARY, MAX_USAGE_PAGE_SIZE,
    NewRunUsage, ROLLING_DAY_MS, ROLLING_WEEK_MS, UsageInstanceMeta, UsageSyncWatermark,
    infer_model_context_window,
};
pub use worktrees::NewWorktree;

/// Errors returned by the SQLite WAL persistence layer and DB actor.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error(
        "database schema version {found} is newer than supported version {max_supported}; refusing to open to prevent downgrade corruption"
    )]
    UnsupportedSchemaVersion { found: i32, max_supported: u32 },

    #[error("invalid negative database schema user_version: {found}")]
    InvalidSchemaVersion { found: i32 },

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("json serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("{entity} not found: {id}")]
    NotFound { entity: &'static str, id: String },

    #[error("{entity} conflict: {message}")]
    Conflict {
        entity: &'static str,
        message: String,
    },

    #[error("foreign key violation: {0}")]
    ForeignKeyViolation(String),

    #[error("constraint violation: {0}")]
    ConstraintViolation(String),

    #[error("idempotent command_id conflict: {}", command_id.0)]
    CommandIdConflict { command_id: CommandId },

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("payload too large: {size_bytes} bytes exceeds maximum {max_bytes} bytes")]
    PayloadTooLarge { size_bytes: usize, max_bytes: usize },

    #[error("invalid pagination cursor: {0}")]
    InvalidCursor(String),

    #[error("stored data corruption: {0}")]
    DataCorruption(String),

    #[error("storage actor is closed")]
    ActorClosed,
}

impl StorageError {
    /// Maps this storage error onto the closest unified wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::NotFound { .. } => ErrorCode::NotFound,
            Self::Conflict { .. } => ErrorCode::Conflict,
            Self::CommandIdConflict { .. } => ErrorCode::CommandIdConflict,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::PayloadTooLarge { .. } => ErrorCode::PayloadTooLarge,
            Self::InvalidInput(_) | Self::InvalidCursor(_) => ErrorCode::InvalidParams,
            Self::UnsupportedSchemaVersion { .. }
            | Self::InvalidSchemaVersion { .. }
            | Self::Io(_)
            | Self::Sqlite(_)
            | Self::Serde(_)
            | Self::ForeignKeyViolation(_)
            | Self::ConstraintViolation(_)
            | Self::DataCorruption(_)
            | Self::ActorClosed => ErrorCode::InternalError,
        }
    }
}

pub(crate) fn map_sqlite_err(err: rusqlite::Error, entity: &'static str) -> StorageError {
    if let rusqlite::Error::SqliteFailure(ffi_err, ref msg) = err {
        let detail = msg
            .clone()
            .unwrap_or_else(|| format!("sqlite code {}", ffi_err.extended_code));
        match ffi_err.extended_code {
            ffi::SQLITE_CONSTRAINT_FOREIGNKEY => {
                return StorageError::ForeignKeyViolation(detail);
            }
            ffi::SQLITE_CONSTRAINT_UNIQUE | ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
                return StorageError::Conflict {
                    entity,
                    message: detail,
                };
            }
            ffi::SQLITE_CONSTRAINT_CHECK | ffi::SQLITE_CONSTRAINT_NOTNULL => {
                return StorageError::ConstraintViolation(detail);
            }
            _ => {}
        }
        if ffi_err.code == rusqlite::ErrorCode::ConstraintViolation {
            return StorageError::ConstraintViolation(detail);
        }
    }
    StorageError::Sqlite(err)
}

pub(crate) fn now_utc_iso8601() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(crate) fn encode_cursor<T: Serialize>(cursor: &T) -> Result<String, StorageError> {
    let bytes = serde_json::to_vec(cursor)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) fn decode_cursor<T: DeserializeOwned>(raw: &str) -> Result<T, StorageError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(raw.as_bytes())
        .map_err(|err| StorageError::InvalidCursor(err.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|err| StorageError::InvalidCursor(err.to_string()))
}

pub(crate) const fn bool_to_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

pub(crate) fn i64_to_bool(value: i64, field: &'static str) -> Result<bool, StorageError> {
    match value {
        0 => Ok(false),
        1 => Ok(true),
        other => Err(StorageError::DataCorruption(format!(
            "invalid boolean integer {other} for {field}"
        ))),
    }
}

pub(crate) fn u64_to_i64(value: u64, field: &'static str) -> Result<i64, StorageError> {
    i64::try_from(value)
        .map_err(|_| StorageError::InvalidInput(format!("{field} exceeds SQLite i64 range")))
}

pub(crate) fn i64_to_u64(value: i64, field: &'static str) -> Result<u64, StorageError> {
    u64::try_from(value)
        .map_err(|_| StorageError::DataCorruption(format!("negative {field} value: {value}")))
}

pub(crate) const fn permission_mode_to_str(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::ApprovalRequired => "approval-required",
        PermissionMode::AutoAcceptEdits => "auto-accept-edits",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "full-access",
    }
}

pub(crate) fn permission_mode_from_str(raw: &str) -> Result<PermissionMode, StorageError> {
    match raw {
        "approval-required" => Ok(PermissionMode::ApprovalRequired),
        "auto-accept-edits" => Ok(PermissionMode::AutoAcceptEdits),
        "auto" => Ok(PermissionMode::Auto),
        "full-access" => Ok(PermissionMode::FullAccess),
        other => Err(StorageError::DataCorruption(format!(
            "unknown permission_mode value: {other}"
        ))),
    }
}

pub(crate) const fn run_status_to_str(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::WaitingApproval => "waiting-approval",
        RunStatus::WaitingInput => "waiting-input",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Interrupted => "interrupted",
    }
}

pub(crate) fn run_status_from_str(raw: &str) -> Result<RunStatus, StorageError> {
    match raw {
        "queued" => Ok(RunStatus::Queued),
        "running" => Ok(RunStatus::Running),
        "waiting-approval" => Ok(RunStatus::WaitingApproval),
        "waiting-input" => Ok(RunStatus::WaitingInput),
        "completed" => Ok(RunStatus::Completed),
        "failed" => Ok(RunStatus::Failed),
        "interrupted" => Ok(RunStatus::Interrupted),
        other => Err(StorageError::DataCorruption(format!(
            "unknown runs.status value: {other}"
        ))),
    }
}

pub(crate) const fn worktree_status_to_str(status: WorktreeStatus) -> &'static str {
    match status {
        WorktreeStatus::Active => "active",
        WorktreeStatus::Deleted => "deleted",
    }
}

pub(crate) fn worktree_status_from_str(raw: &str) -> Result<WorktreeStatus, StorageError> {
    match raw {
        "active" => Ok(WorktreeStatus::Active),
        "deleted" => Ok(WorktreeStatus::Deleted),
        other => Err(StorageError::DataCorruption(format!(
            "unknown worktrees.status value: {other}"
        ))),
    }
}

pub(crate) const fn pending_request_kind_to_str(kind: PendingRequestKind) -> &'static str {
    match kind {
        PendingRequestKind::Approval => "approval",
        PendingRequestKind::Question => "question",
    }
}

pub(crate) fn pending_request_kind_from_str(raw: &str) -> Result<PendingRequestKind, StorageError> {
    match raw {
        "approval" => Ok(PendingRequestKind::Approval),
        "question" => Ok(PendingRequestKind::Question),
        other => Err(StorageError::DataCorruption(format!(
            "unknown pending_requests.kind value: {other}"
        ))),
    }
}

pub(crate) const fn checkpoint_phase_to_str(phase: CheckpointPhase) -> &'static str {
    match phase {
        CheckpointPhase::Baseline => "baseline",
        CheckpointPhase::Final => "final",
        CheckpointPhase::Manual => "manual",
    }
}

pub(crate) fn checkpoint_phase_from_str(raw: &str) -> Result<CheckpointPhase, StorageError> {
    match raw {
        "baseline" => Ok(CheckpointPhase::Baseline),
        "final" => Ok(CheckpointPhase::Final),
        "manual" => Ok(CheckpointPhase::Manual),
        other => Err(StorageError::DataCorruption(format!(
            "unknown checkpoints.phase value: {other}"
        ))),
    }
}

pub(crate) fn error_code_to_str(code: ErrorCode) -> Result<String, StorageError> {
    match serde_json::to_value(code)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(StorageError::DataCorruption(format!(
            "unexpected serialized ErrorCode value: {other}"
        ))),
    }
}

pub(crate) fn error_code_from_str(raw: &str) -> Result<ErrorCode, StorageError> {
    let val = serde_json::Value::String(raw.to_owned());
    Ok(serde_json::from_value(val)?)
}
