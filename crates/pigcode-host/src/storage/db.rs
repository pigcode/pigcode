//! SQLite connection setup, schema version guard, WAL PRAGMAs, and dedicated OS-thread DB actor.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};
use uuid::Uuid;

use super::StorageError;

/// Current SQLite schema version supported by this binary (`PRAGMA user_version = 1`).
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Default bounded channel capacity for the dedicated DB actor thread.
pub const DEFAULT_ACTOR_CHANNEL_CAPACITY: usize = 256;

/// Busy timeout configured on every SQLite connection (milliseconds).
pub const BUSY_TIMEOUT_MS: u32 = 5_000;

/// Canonical v1 DDL executed atomically on fresh database initialization.
pub const SCHEMA_V1_SQL: &str = include_str!("schema.sql");

/// Function signature for an additive, idempotent SQLite v1 schema extension hook.
///
/// Hooks MUST be strictly additive (`CREATE TABLE IF NOT EXISTS`, `CREATE INDEX IF NOT EXISTS`,
/// or idempotent `PRAGMA table_info` + `ALTER TABLE ... ADD COLUMN`) and MUST NOT change
/// [`CURRENT_SCHEMA_VERSION`].
pub type AdditiveSchemaMigrationFn = fn(&mut Connection) -> Result<(), StorageError>;

/// Named modular additive v1 schema hook executed idempotently on database open without touching
/// `schema.sql` or bumping [`CURRENT_SCHEMA_VERSION`].
#[derive(Clone, Copy)]
pub struct AdditiveSchemaHook {
    pub name: &'static str,
    pub apply: AdditiveSchemaMigrationFn,
}

impl fmt::Debug for AdditiveSchemaHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdditiveSchemaHook")
            .field("name", &self.name)
            .finish()
    }
}

/// Built-in additive v1 schema hooks registered on every [`open_connection`] call.
/// Feature modules (e.g. Computer Use, Bots) may append independent hooks via
/// [`open_connection_with_hooks`], [`StorageHandle::open_with_hooks`], or
/// [`StorageHandle::apply_additive_hook`] without editing `schema.sql`.
pub const BUILTIN_ADDITIVE_SCHEMA_HOOKS: &[AdditiveSchemaHook] = &[
    AdditiveSchemaHook {
        name: "attachments",
        apply: ensure_attachments_table,
    },
    AdditiveSchemaHook {
        name: "run_usage",
        apply: ensure_run_usage_table,
    },
    AdditiveSchemaHook {
        name: "external_usage",
        apply: ensure_external_usage_tables,
    },
    super::bots::BOTS_ADDITIVE_SCHEMA_HOOK,
    AdditiveSchemaHook {
        name: "delegated_tasks",
        apply: ensure_delegated_tasks_table,
    },
    AdditiveSchemaHook {
        name: "thread_observed_model",
        apply: ensure_thread_observed_model_columns,
    },
    AdditiveSchemaHook {
        name: "sidebar_list_indexes",
        apply: ensure_sidebar_list_indexes,
    },
    super::kb::KB_ADDITIVE_SCHEMA_HOOK,
];

/// Must follow the Bot hook, which adds thread_kind and is_bot_home to v1.
/// Both archived and active lists can seek directly to the last row of a page.
fn ensure_sidebar_list_indexes(conn: &mut Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_threads_list_order
           ON threads(pinned DESC, updated_at DESC, id DESC) WHERE thread_kind = 'user';
         CREATE INDEX IF NOT EXISTS idx_threads_project_order
           ON threads(project_id, pinned DESC, updated_at DESC, id DESC) WHERE thread_kind = 'user';
         CREATE INDEX IF NOT EXISTS idx_projects_list_order
           ON projects(created_at DESC, id DESC) WHERE is_bot_home = 0;",
    )?;
    Ok(())
}

fn ensure_thread_observed_model_columns(conn: &mut Connection) -> Result<(), StorageError> {
    let _ = ensure_columns_exist(
        conn,
        "threads",
        &[
            ("observed_model_id", "TEXT"),
            ("observed_model_run_id", "TEXT"),
        ],
    )?;
    Ok(())
}

/// Idempotently executes `ddl_sql` inside an `IMMEDIATE` transaction whenever `table_name` does
/// not yet exist in `sqlite_master`.
pub fn ensure_table_ddl(
    conn: &mut Connection,
    table_name: &str,
    ddl_sql: &str,
) -> Result<bool, StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table_name],
        |row| row.get(0),
    )?;
    if exists == 0 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(ddl_sql)?;
        tx.commit()?;
        return Ok(true);
    }
    Ok(false)
}

/// Idempotently appends any missing `(column_name, sql_definition)` columns to `table_name`
/// inside an `IMMEDIATE` transaction, returning the number of columns added.
pub fn ensure_columns_exist(
    conn: &mut Connection,
    table_name: &str,
    columns: &[(&str, &str)],
) -> Result<usize, StorageError> {
    let existing_cols: std::collections::HashSet<String> = {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info({table_name})"))?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.flatten().collect()
    };
    let missing: Vec<(&str, &str)> = columns
        .iter()
        .copied()
        .filter(|(name, _)| !existing_cols.contains(*name))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let added = missing.len();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (name, def) in missing {
        tx.execute(
            &format!("ALTER TABLE {table_name} ADD COLUMN {name} {def}"),
            [],
        )?;
    }
    tx.commit()?;
    Ok(added)
}

/// Applies all [`BUILTIN_ADDITIVE_SCHEMA_HOOKS`] followed by any caller-supplied `extra_hooks`.
pub fn apply_additive_schema_hooks(
    conn: &mut Connection,
    extra_hooks: &[AdditiveSchemaHook],
) -> Result<(), StorageError> {
    for hook in BUILTIN_ADDITIVE_SCHEMA_HOOKS
        .iter()
        .chain(extra_hooks.iter())
    {
        debug!(hook = hook.name, "applying additive v1 SQLite schema hook");
        (hook.apply)(conn)?;
    }
    Ok(())
}

/// Additive idempotent DDL ensuring existing v1 databases automatically gain the `attachments`
/// table and indexes without changing `CURRENT_SCHEMA_VERSION`.
pub const ATTACHMENTS_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS attachments (
    id           TEXT PRIMARY KEY,
    thread_id    TEXT REFERENCES threads(id) ON DELETE CASCADE,
    storage_name TEXT NOT NULL,
    mime_type    TEXT NOT NULL,
    file_name    TEXT NOT NULL,
    size_bytes   INTEGER NOT NULL,
    width        INTEGER,
    height       INTEGER,
    sha256       TEXT NOT NULL,
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_attachments_thread ON attachments(thread_id);
CREATE INDEX IF NOT EXISTS idx_attachments_staging
    ON attachments(created_at) WHERE thread_id IS NULL;
"#;

/// Additive idempotent DDL ensuring existing v1 databases automatically gain the `run_usage`
/// table and index without changing `CURRENT_SCHEMA_VERSION`.
pub const RUN_USAGE_TABLE_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS run_usage (
    run_id                     TEXT PRIMARY KEY,
    thread_id                  TEXT NOT NULL,
    instance_id                TEXT NOT NULL,
    agent_id                   TEXT NOT NULL,
    model_id                   TEXT,
    input_tokens               INTEGER NOT NULL DEFAULT 0,
    output_tokens              INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens        INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens      INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens           INTEGER NOT NULL DEFAULT 0,
    context_used_tokens        INTEGER,
    context_window             INTEGER,
    last_input_tokens          INTEGER,
    last_cache_read_tokens     INTEGER,
    last_cache_creation_tokens INTEGER,
    last_output_tokens         INTEGER,
    last_reasoning_tokens      INTEGER,
    cost_usd                   REAL,
    created_at_ms              INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_run_usage_instance_time
    ON run_usage(instance_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_run_usage_thread_time
    ON run_usage(thread_id, created_at_ms);
"#;

/// Additive idempotent DDL ensuring existing v1 databases automatically gain the external usage
/// cache tables without changing `CURRENT_SCHEMA_VERSION`.
pub const EXTERNAL_USAGE_TABLES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS external_usage_records (
    record_key              TEXT PRIMARY KEY,
    instance_id             TEXT NOT NULL,
    provider_kind           TEXT NOT NULL,
    model_id                TEXT NOT NULL,
    input_tokens            INTEGER NOT NULL DEFAULT 0,
    output_tokens           INTEGER NOT NULL DEFAULT 0,
    cached_input_tokens     INTEGER NOT NULL DEFAULT 0,
    cache_creation_tokens   INTEGER NOT NULL DEFAULT 0,
    reasoning_tokens        INTEGER NOT NULL DEFAULT 0,
    cost_usd                REAL,
    input_cost_usd          REAL,
    output_cost_usd         REAL,
    cache_read_cost_usd     REAL,
    cache_creation_cost_usd REAL,
    latency_ms              INTEGER,
    first_token_ms          INTEGER,
    output_tps              REAL,
    session_id              TEXT,
    data_source             TEXT,
    created_at_ms           INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_ext_usage_time
    ON external_usage_records(created_at_ms);
CREATE INDEX IF NOT EXISTS idx_ext_usage_inst_time
    ON external_usage_records(instance_id, created_at_ms);
CREATE INDEX IF NOT EXISTS idx_ext_usage_session_time
    ON external_usage_records(session_id, created_at_ms);

CREATE TABLE IF NOT EXISTS usage_sync_state (
    sync_key       TEXT PRIMARY KEY,
    last_mtime_ns  INTEGER NOT NULL DEFAULT 0,
    last_offset    INTEGER NOT NULL DEFAULT 0,
    updated_at_ms  INTEGER NOT NULL
);
"#;

pub(crate) fn is_in_memory_db_path(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|raw| raw == ":memory:" || raw.starts_with("file::memory:"))
}

fn ensure_attachments_table(conn: &mut Connection) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'attachments'",
        [],
        |row| row.get(0),
    )?;
    if exists == 0 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(ATTACHMENTS_TABLE_SQL)?;
        tx.commit()?;
    }
    Ok(())
}

fn ensure_run_usage_table(conn: &mut Connection) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'run_usage'",
        [],
        |row| row.get(0),
    )?;
    if exists == 0 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(RUN_USAGE_TABLE_SQL)?;
        tx.commit()?;
        return Ok(());
    }

    const EXTRA_RUN_COLS: &[(&str, &str)] = &[
        ("cache_creation_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("context_used_tokens", "INTEGER"),
        ("context_window", "INTEGER"),
        ("last_input_tokens", "INTEGER"),
        ("last_cache_read_tokens", "INTEGER"),
        ("last_cache_creation_tokens", "INTEGER"),
        ("last_output_tokens", "INTEGER"),
        ("last_reasoning_tokens", "INTEGER"),
    ];
    let existing_cols: std::collections::HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(run_usage)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.flatten().collect()
    };
    let missing: Vec<(&str, &str)> = EXTRA_RUN_COLS
        .iter()
        .copied()
        .filter(|(name, _)| !existing_cols.contains(*name))
        .collect();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (name, def) in missing {
        tx.execute(
            &format!("ALTER TABLE run_usage ADD COLUMN {name} {def}"),
            [],
        )?;
    }
    tx.execute(
        "CREATE INDEX IF NOT EXISTS idx_run_usage_thread_time ON run_usage(thread_id, created_at_ms)",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

fn ensure_external_usage_tables(conn: &mut Connection) -> Result<(), StorageError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('external_usage_records', 'usage_sync_state')",
        [],
        |row| row.get(0),
    )?;
    if exists < 2 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(EXTERNAL_USAGE_TABLES_SQL)?;
        tx.commit()?;
    }

    // Additive idempotent column upgrades for existing v1 databases.
    const EXTRA_COLS: &[(&str, &str)] = &[
        ("cache_creation_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("reasoning_tokens", "INTEGER NOT NULL DEFAULT 0"),
        ("input_cost_usd", "REAL"),
        ("output_cost_usd", "REAL"),
        ("cache_read_cost_usd", "REAL"),
        ("cache_creation_cost_usd", "REAL"),
        ("latency_ms", "INTEGER"),
        ("first_token_ms", "INTEGER"),
        ("output_tps", "REAL"),
        ("session_id", "TEXT"),
        ("data_source", "TEXT"),
    ];
    let existing_cols: std::collections::HashSet<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(external_usage_records)")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
        rows.flatten().collect()
    };
    let missing: Vec<(&str, &str)> = EXTRA_COLS
        .iter()
        .copied()
        .filter(|(name, _)| !existing_cols.contains(*name))
        .collect();
    if !missing.is_empty() {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (name, def) in missing {
            tx.execute(
                &format!("ALTER TABLE external_usage_records ADD COLUMN {name} {def}"),
                [],
            )?;
        }
        tx.execute(
            "CREATE INDEX IF NOT EXISTS idx_ext_usage_session_time ON external_usage_records(session_id, created_at_ms)",
            [],
        )?;
        tx.commit()?;
    } else {
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_ext_usage_session_time ON external_usage_records(session_id, created_at_ms)",
            [],
        )?;
    }

    // Idempotently migrate legacy default `codex-acp` external usage rows & sync watermarks to the
    // native `codex` slot so upgrading from ACP-bridged Codex to native `codex app-server` never
    // double-counts `~/.codex/sessions` telemetry.
    let legacy_rows: i64 = conn.query_row(
        "SELECT COUNT(*) FROM external_usage_records WHERE instance_id = 'codex-acp' AND record_key LIKE 'codex:codex-acp:%'",
        [],
        |row| row.get(0),
    )?;
    let legacy_wm: i64 = conn.query_row(
        "SELECT COUNT(*) FROM usage_sync_state WHERE sync_key LIKE 'codex:codex-acp:%'",
        [],
        |row| row.get(0),
    )?;
    if legacy_rows > 0 || legacy_wm > 0 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if legacy_rows > 0 {
            tx.execute(
                "INSERT OR IGNORE INTO external_usage_records (
                    record_key, instance_id, provider_kind, model_id,
                    input_tokens, output_tokens, cached_input_tokens,
                    cache_creation_tokens, reasoning_tokens,
                    cost_usd, input_cost_usd, output_cost_usd,
                    cache_read_cost_usd, cache_creation_cost_usd,
                    latency_ms, first_token_ms, output_tps,
                    session_id, data_source, created_at_ms
                 )
                 SELECT 'codex:codex:' || substr(record_key, 17), 'codex', provider_kind, model_id,
                        input_tokens, output_tokens, cached_input_tokens,
                        cache_creation_tokens, reasoning_tokens,
                        cost_usd, input_cost_usd, output_cost_usd,
                        cache_read_cost_usd, cache_creation_cost_usd,
                        latency_ms, first_token_ms, output_tps,
                        session_id, data_source, created_at_ms
                 FROM external_usage_records
                 WHERE instance_id = 'codex-acp' AND record_key LIKE 'codex:codex-acp:%'",
                [],
            )?;
            tx.execute(
                "DELETE FROM external_usage_records WHERE instance_id = 'codex-acp' AND record_key LIKE 'codex:codex-acp:%'",
                [],
            )?;
        }
        if legacy_wm > 0 {
            tx.execute(
                "INSERT OR IGNORE INTO usage_sync_state (sync_key, last_mtime_ns, last_offset, updated_at_ms)
                 SELECT 'codex:codex:' || substr(sync_key, 17), last_mtime_ns, last_offset, updated_at_ms
                 FROM usage_sync_state
                 WHERE sync_key LIKE 'codex:codex-acp:%'",
                [],
            )?;
            tx.execute(
                "DELETE FROM usage_sync_state WHERE sync_key LIKE 'codex:codex-acp:%'",
                [],
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

fn ensure_delegated_tasks_table(conn: &mut Connection) -> Result<(), StorageError> {
    ensure_table_ddl(
        conn,
        "delegated_tasks",
        super::delegation::DELEGATED_TASKS_TABLE_SQL,
    )?;
    Ok(())
}

type DbJob = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

enum ActorMessage {
    Job(DbJob),
    Shutdown(oneshot::Sender<Result<(), StorageError>>),
}

/// Validates an existing database file's `PRAGMA user_version` in read-only mode
/// before any write-capable open or PRAGMA can mutate the file on disk.
fn precheck_existing_schema_version(db_path: &Path) -> Result<(), StorageError> {
    if !db_path.exists() {
        return Ok(());
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    match Connection::open_with_flags(db_path, flags) {
        Ok(conn) => {
            let version = read_user_version(&conn)?;
            drop(conn);
            validate_schema_version(version)
        }
        Err(err) => {
            // If read-only open cannot read an unrecovered WAL without write permission
            // to create `-shm`, fall through to the read-write open which still checks
            // `PRAGMA user_version` before any mutating PRAGMA or transaction.
            debug!(
                path = %db_path.display(),
                error = %err,
                "read-only schema precheck deferred to primary open"
            );
            Ok(())
        }
    }
}

fn read_user_version(conn: &Connection) -> Result<i32, StorageError> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version)
}

fn validate_schema_version(version: i32) -> Result<(), StorageError> {
    if version < 0 {
        return Err(StorageError::InvalidSchemaVersion { found: version });
    }
    if version as u32 > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::UnsupportedSchemaVersion {
            found: version,
            max_supported: CURRENT_SCHEMA_VERSION,
        });
    }
    Ok(())
}

#[cfg(unix)]
fn enforce_file_mode_0600(path: &Path) -> Result<(), StorageError> {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

#[cfg(not(unix))]
fn enforce_file_mode_0600(_path: &Path) -> Result<(), StorageError> {
    Ok(())
}

#[cfg(unix)]
fn enforce_sidecar_permissions(db_path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let base = db_path.as_os_str();
    for suffix in ["-wal", "-shm"] {
        let mut sidecar = base.to_os_string();
        sidecar.push(suffix);
        let sidecar_path = PathBuf::from(sidecar);
        if sidecar_path.exists()
            && let Err(err) = fs::set_permissions(&sidecar_path, fs::Permissions::from_mode(0o600))
        {
            warn!(
                path = %sidecar_path.display(),
                error = %err,
                "failed to tighten SQLite sidecar permissions to 0600"
            );
        }
    }
}

#[cfg(not(unix))]
fn enforce_sidecar_permissions(_db_path: &Path) {}

/// Opens and initializes a SQLite WAL v1 connection at `db_path`.
///
/// Guarantees:
/// 1. Checks `PRAGMA user_version` before executing any mutating PRAGMA or DDL; if `> 1`,
///    immediately closes the connection and returns [`StorageError::UnsupportedSchemaVersion`]
///    with zero writes to disk.
/// 2. Enables `busy_timeout = 5000`, `journal_mode = WAL`, `synchronous = NORMAL`, and
///    `foreign_keys = ON`.
/// 3. Initializes all 11 v1 tables and sets `PRAGMA user_version = 1` in a single
///    `IMMEDIATE` transaction when `user_version == 0`.
/// 4. Sets `0o600` permissions on `db_path` (and best-effort on `-wal`/`-shm`) on Unix.
pub fn open_connection(db_path: &Path) -> Result<Connection, StorageError> {
    open_connection_with_hooks(db_path, &[])
}

/// Opens and initializes a SQLite WAL v1 connection at `db_path`, applying both
/// [`BUILTIN_ADDITIVE_SCHEMA_HOOKS`] and any modular `extra_hooks` without bumping
/// [`CURRENT_SCHEMA_VERSION`].
pub fn open_connection_with_hooks(
    db_path: &Path,
    extra_hooks: &[AdditiveSchemaHook],
) -> Result<Connection, StorageError> {
    let in_memory = is_in_memory_db_path(db_path);
    if !in_memory
        && let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    // Strict zero-write guard for existing higher-version databases.
    if !in_memory {
        precheck_existing_schema_version(db_path)?;
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(db_path, flags)?;

    // Second check before any mutating PRAGMA (handles concurrent version bump).
    let version = read_user_version(&conn)?;
    if let Err(err) = validate_schema_version(version) {
        drop(conn);
        return Err(err);
    }

    // Configure connection pragmas outside any transaction.
    conn.pragma_update(None, "busy_timeout", BUSY_TIMEOUT_MS)?;
    let journal_mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if !in_memory && !journal_mode.eq_ignore_ascii_case("wal") {
        return Err(StorageError::DataCorruption(format!(
            "failed to enable WAL mode for {}: got journal_mode={journal_mode}",
            db_path.display()
        )));
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;

    // Initialize schema + user_version = 1 in a single atomic transaction if version == 0.
    if version == 0 {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let tx_version = read_user_version(&tx)?;
        validate_schema_version(tx_version)?;
        if tx_version == 0 {
            tx.execute_batch(SCHEMA_V1_SQL)?;
            tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        }
        tx.commit()?;
    }

    // Apply all additive v1 hooks idempotently for both fresh and upgraded databases without
    // bumping `CURRENT_SCHEMA_VERSION`.
    apply_additive_schema_hooks(&mut conn, extra_hooks)?;

    if !in_memory {
        enforce_file_mode_0600(db_path)?;
        enforce_sidecar_permissions(db_path);
    }

    Ok(conn)
}

/// Opens a read-only SQLite connection against an already-initialized WAL database.
///
/// Useful for concurrent read verification or diagnostic inspection without blocking
/// the writer actor.
pub fn open_read_only(db_path: &Path) -> Result<Connection, StorageError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)?;
    let version = read_user_version(&conn)?;
    validate_schema_version(version)?;
    conn.pragma_update(None, "busy_timeout", BUSY_TIMEOUT_MS)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(conn)
}

fn run_actor_loop(mut conn: Connection, db_path: PathBuf, mut rx: mpsc::Receiver<ActorMessage>) {
    let mut explicit_shutdown_reply: Option<oneshot::Sender<Result<(), StorageError>>> = None;

    while let Some(msg) = rx.blocking_recv() {
        match msg {
            ActorMessage::Job(job) => job(&mut conn),
            ActorMessage::Shutdown(reply) => {
                // Close the receiver to stop accepting new messages and drain any
                // jobs that were queued prior to shutdown.
                rx.close();
                while let Ok(pending) = rx.try_recv() {
                    match pending {
                        ActorMessage::Job(job) => job(&mut conn),
                        ActorMessage::Shutdown(other_reply) => {
                            if other_reply.send(Ok(())).is_err() {
                                debug!(
                                    path = %db_path.display(),
                                    "caller dropped duplicate shutdown acknowledgement receiver"
                                );
                            }
                        }
                    }
                }
                explicit_shutdown_reply = Some(reply);
                break;
            }
        }
    }

    // Best-effort WAL checkpoint before closing connection.
    let checkpoint_sql = if explicit_shutdown_reply.is_some() {
        "PRAGMA wal_checkpoint(TRUNCATE)"
    } else {
        "PRAGMA wal_checkpoint(PASSIVE)"
    };
    if let Err(err) = conn.query_row(checkpoint_sql, [], |row| {
        let busy: i64 = row.get(0)?;
        let log: i64 = row.get(1)?;
        let checkpointed: i64 = row.get(2)?;
        Ok((busy, log, checkpointed))
    }) {
        warn!(
            path = %db_path.display(),
            error = %err,
            "WAL checkpoint during DB actor shutdown returned warning"
        );
    }

    let close_result = conn.close().map_err(|(_conn, err)| StorageError::from(err));

    if !is_in_memory_db_path(&db_path) {
        enforce_sidecar_permissions(&db_path);
    }

    if let Some(reply) = explicit_shutdown_reply {
        if reply.send(close_result).is_err() {
            debug!(
                path = %db_path.display(),
                "caller dropped shutdown acknowledgement receiver"
            );
        }
    } else if let Err(err) = close_result {
        warn!(
            path = %db_path.display(),
            error = %err,
            "error closing SQLite connection on actor drop"
        );
    }
}

struct StorageActorInner {
    db_path: PathBuf,
    attachments_dir: PathBuf,
    ephemeral_attachments_dir: Option<PathBuf>,
    tx: Mutex<Option<mpsc::Sender<ActorMessage>>>,
    join_handle: Mutex<Option<thread::JoinHandle<()>>>,
    shutdown_started: AtomicBool,
}

impl Drop for StorageActorInner {
    fn drop(&mut self) {
        if let Ok(mut tx_guard) = self.tx.lock() {
            let _ = tx_guard.take();
        }
        if let Ok(mut handle_guard) = self.join_handle.lock()
            && let Some(handle) = handle_guard.take()
            && handle.join().is_err()
        {
            warn!(
                path = %self.db_path.display(),
                "DB actor thread panicked during drop"
            );
        }
        if let Some(ref temp_dir) = self.ephemeral_attachments_dir
            && let Err(err) = fs::remove_dir_all(temp_dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            debug!(
                dir = %temp_dir.display(),
                error = %err,
                "best-effort cleanup of ephemeral :memory: attachments dir failed"
            );
        }
    }
}

/// Cloneable async handle to the dedicated OS-thread SQLite WAL DB actor.
///
/// All database operations execute sequentially on a dedicated OS thread that owns
/// the single `rusqlite::Connection`, communicating over a bounded `tokio::sync::mpsc`
/// channel and per-request `tokio::sync::oneshot` channels so Tokio worker threads
/// are never blocked by SQLite I/O.
#[derive(Clone)]
pub struct StorageHandle {
    inner: Arc<StorageActorInner>,
}

impl fmt::Debug for StorageHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StorageHandle")
            .field("db_path", &self.inner.db_path)
            .finish()
    }
}

impl StorageHandle {
    /// Opens (or initializes) the SQLite WAL v1 database at `db_path` and spawns the
    /// dedicated DB actor OS thread with [`DEFAULT_ACTOR_CHANNEL_CAPACITY`].
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, StorageError> {
        Self::open_with_capacity(db_path, DEFAULT_ACTOR_CHANNEL_CAPACITY)
    }

    /// Opens the database with an explicit bounded actor queue capacity.
    pub fn open_with_capacity(
        db_path: impl AsRef<Path>,
        channel_capacity: usize,
    ) -> Result<Self, StorageError> {
        Self::open_with_capacity_and_hooks(db_path, channel_capacity, &[])
    }

    /// Opens the database with modular additive v1 schema hooks executed idempotently on open.
    pub fn open_with_hooks(
        db_path: impl AsRef<Path>,
        extra_hooks: &[AdditiveSchemaHook],
    ) -> Result<Self, StorageError> {
        Self::open_with_capacity_and_hooks(db_path, DEFAULT_ACTOR_CHANNEL_CAPACITY, extra_hooks)
    }

    /// Opens the database with explicit actor queue capacity and modular additive v1 schema hooks.
    pub fn open_with_capacity_and_hooks(
        db_path: impl AsRef<Path>,
        channel_capacity: usize,
        extra_hooks: &[AdditiveSchemaHook],
    ) -> Result<Self, StorageError> {
        if channel_capacity == 0 {
            return Err(StorageError::InvalidInput(
                "actor channel capacity must be >= 1".to_owned(),
            ));
        }
        let path_buf = db_path.as_ref().to_path_buf();
        let (attachments_dir, ephemeral_attachments_dir) = if is_in_memory_db_path(&path_buf) {
            let dir = std::env::temp_dir()
                .join(format!("pigcode-attachments-{}", Uuid::new_v4().simple()));
            (dir.clone(), Some(dir))
        } else {
            let base = path_buf
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            (base.join("attachments"), None)
        };
        let conn = open_connection_with_hooks(&path_buf, extra_hooks)?;
        let (tx, rx) = mpsc::channel(channel_capacity);
        let thread_path = path_buf.clone();
        let join_handle = thread::Builder::new()
            .name("pigcode-db-actor".to_owned())
            .spawn(move || run_actor_loop(conn, thread_path, rx))?;

        Ok(Self {
            inner: Arc::new(StorageActorInner {
                db_path: path_buf,
                attachments_dir,
                ephemeral_attachments_dir,
                tx: Mutex::new(Some(tx)),
                join_handle: Mutex::new(Some(join_handle)),
                shutdown_started: AtomicBool::new(false),
            }),
        })
    }

    /// Applies a modular additive v1 schema hook idempotently on the running DB actor thread.
    pub async fn apply_additive_hook(&self, hook: AdditiveSchemaHook) -> Result<(), StorageError> {
        self.run(move |conn| {
            debug!(
                hook = hook.name,
                "applying runtime additive v1 SQLite schema hook"
            );
            (hook.apply)(conn)
        })
        .await
    }

    /// Returns the filesystem path of the backing SQLite database file.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// Returns the directory where binary image attachment blobs are stored atomically.
    #[must_use]
    pub fn attachments_dir(&self) -> &Path {
        &self.inner.attachments_dir
    }

    /// Dispatches a synchronous database closure onto the dedicated DB actor thread
    /// and awaits its result asynchronously.
    pub(crate) async fn run<T, F>(&self, op: F) -> Result<T, StorageError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, StorageError> + Send + 'static,
    {
        let sender = {
            let guard = self
                .inner
                .tx
                .lock()
                .map_err(|_| StorageError::ActorClosed)?;
            guard.clone().ok_or(StorageError::ActorClosed)?
        };

        let (reply_tx, reply_rx) = oneshot::channel();
        let job: DbJob = Box::new(move |conn| {
            let result = op(conn);
            if reply_tx.send(result).is_err() {
                debug!("DB actor caller dropped response channel before completion");
            }
        });

        sender
            .send(ActorMessage::Job(job))
            .await
            .map_err(|_| StorageError::ActorClosed)?;

        reply_rx.await.map_err(|_| StorageError::ActorClosed)?
    }

    /// Queries the current `PRAGMA user_version` of the open database.
    pub async fn schema_version(&self) -> Result<u32, StorageError> {
        self.run(|conn| {
            let version = read_user_version(conn)?;
            validate_schema_version(version)?;
            Ok(version as u32)
        })
        .await
    }

    /// Records token & cost telemetry for a completed run in `run_usage`.
    pub async fn record_run_usage(
        &self,
        record: super::usage::NewRunUsage,
    ) -> Result<(), StorageError> {
        self.run(move |conn| super::usage::record_run_usage_conn(conn, &record))
            .await
    }

    /// Computes current context window occupancy and cumulative token/cost totals for a thread
    /// from `run_usage`, automatically backfilling from `external_usage_records` via
    /// `agent_sessions.native_session_id` when needed.
    pub async fn get_thread_context_usage(
        &self,
        thread_id: pigcode_protocol::ThreadId,
    ) -> Result<Option<pigcode_protocol::ThreadContextUsage>, StorageError> {
        self.run(move |conn| super::usage::get_thread_context_usage_conn(conn, &thread_id))
            .await
    }

    /// Aggregates rolling 24h, 7d, total, and top-5 per-model usage for `instance_id`.
    pub async fn summarize_instance_usage(
        &self,
        instance_id: String,
        now_ms: i64,
    ) -> Result<pigcode_protocol::AgentLocalUsageSummary, StorageError> {
        self.run(move |conn| {
            super::usage::summarize_instance_usage_conn(conn, &instance_id, now_ms)
        })
        .await
    }

    /// Loads all stored external usage scan watermarks (`sync_key -> (mtime_ns, offset)`).
    pub async fn load_usage_sync_states(
        &self,
    ) -> Result<std::collections::HashMap<String, (i64, i64)>, StorageError> {
        self.run(|conn| super::usage::load_usage_sync_states_conn(conn))
            .await
    }

    /// Atomically persists a batch of incrementally scanned external CLI usage records and
    /// updated watermarks into SQLite.
    pub async fn apply_external_usage_batch(
        &self,
        records: Vec<super::usage::ExternalUsageRecord>,
        watermarks: Vec<super::usage::UsageSyncWatermark>,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| {
            super::usage::apply_external_usage_batch_conn(conn, &records, &watermarks, false)
        })
        .await
    }

    /// Atomically clears cached external usage rows/watermarks and persists a fresh batch inside a
    /// single SQLite `IMMEDIATE` transaction (used when the usage scanner schema version upgrades).
    pub async fn replace_external_usage_cache(
        &self,
        records: Vec<super::usage::ExternalUsageRecord>,
        watermarks: Vec<super::usage::UsageSyncWatermark>,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| {
            super::usage::apply_external_usage_batch_conn(conn, &records, &watermarks, true)
        })
        .await
    }

    /// Queries merged (`run_usage` + deduplicated `external_usage_records`) usage dashboard
    /// KPIs, time-series buckets, per-instance & per-model breakdowns, and recent logs.
    pub async fn query_usage_summary(
        &self,
        params: pigcode_protocol::methods::UsageSummaryParams,
        instances: Vec<super::usage::UsageInstanceMeta>,
        now_ms: i64,
        synced_at_ms: i64,
    ) -> Result<pigcode_protocol::methods::UsageSummaryResult, StorageError> {
        self.run(move |conn| {
            super::usage::query_usage_summary_conn(conn, &params, &instances, now_ms, synced_at_ms)
        })
        .await
    }

    /// Queries diagnostic SQLite PRAGMA settings (`journal_mode`, `synchronous`,
    /// `foreign_keys`, `busy_timeout`, `user_version`).
    pub async fn inspect_pragmas(&self) -> Result<DbPragmaInfo, StorageError> {
        self.run(|conn| {
            let journal_mode: String =
                conn.pragma_query_value(None, "journal_mode", |row| row.get(0))?;
            let synchronous: i64 =
                conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
            let foreign_keys: i64 =
                conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
            let busy_timeout: i64 =
                conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
            let user_version: i32 = read_user_version(conn)?;
            Ok(DbPragmaInfo {
                journal_mode,
                synchronous,
                foreign_keys: foreign_keys != 0,
                busy_timeout,
                user_version,
            })
        })
        .await
    }

    /// Drains all queued actor jobs, runs a `TRUNCATE` WAL checkpoint, closes the SQLite
    /// connection, and joins the dedicated DB actor OS thread without blocking Tokio workers.
    ///
    /// Calling `shutdown()` more than once is safe and returns `Ok(())`.
    pub async fn shutdown(&self) -> Result<(), StorageError> {
        if self.inner.shutdown_started.swap(true, Ordering::AcqRel) {
            return Ok(());
        }

        let sender = {
            let mut guard = self
                .inner
                .tx
                .lock()
                .map_err(|_| StorageError::ActorClosed)?;
            guard.take()
        };

        let mut shutdown_result = Ok(());
        if let Some(tx) = sender {
            let (reply_tx, reply_rx) = oneshot::channel();
            if tx.send(ActorMessage::Shutdown(reply_tx)).await.is_ok() {
                drop(tx);
                shutdown_result = reply_rx.await.unwrap_or(Err(StorageError::ActorClosed));
            }
        }

        let join_handle = {
            let mut guard = self
                .inner
                .join_handle
                .lock()
                .map_err(|_| StorageError::ActorClosed)?;
            guard.take()
        };

        if let Some(handle) = join_handle {
            let join_res = tokio::task::spawn_blocking(move || handle.join()).await;
            if !matches!(join_res, Ok(Ok(()))) {
                return Err(StorageError::ActorClosed);
            }
        }

        shutdown_result
    }
}

/// Snapshot of runtime SQLite PRAGMA settings on the active DB actor connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbPragmaInfo {
    pub journal_mode: String,
    pub synchronous: i64,
    pub foreign_keys: bool,
    pub busy_timeout: i64,
    pub user_version: i32,
}

#[cfg(test)]
mod additive_hook_tests {
    use super::*;

    fn test_feature_hook(conn: &mut Connection) -> Result<(), StorageError> {
        let _ = ensure_table_ddl(
            conn,
            "phase0_ext_items",
            "CREATE TABLE IF NOT EXISTS phase0_ext_items (id TEXT PRIMARY KEY, name TEXT NOT NULL);",
        )?;
        let _ = ensure_columns_exist(
            conn,
            "phase0_ext_items",
            &[
                ("extra_tag", "TEXT"),
                ("priority", "INTEGER NOT NULL DEFAULT 0"),
            ],
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn additive_schema_hooks_are_idempotent_and_keep_user_version_v1() {
        const HOOK: AdditiveSchemaHook = AdditiveSchemaHook {
            name: "phase0_test_feature",
            apply: test_feature_hook,
        };

        let storage = StorageHandle::open_with_hooks(":memory:", &[HOOK]).expect("open with hook");
        let pragma = storage.inspect_pragmas().await.expect("inspect pragmas");
        assert_eq!(pragma.user_version as u32, CURRENT_SCHEMA_VERSION);
        assert_eq!(CURRENT_SCHEMA_VERSION, 1);

        // Re-applying the same hook at runtime is a clean no-op.
        storage
            .apply_additive_hook(HOOK)
            .await
            .expect("idempotent re-apply");

        let added = storage
            .run(|conn| {
                let added_again = ensure_columns_exist(
                    conn,
                    "phase0_ext_items",
                    &[
                        ("extra_tag", "TEXT"),
                        ("priority", "INTEGER NOT NULL DEFAULT 0"),
                    ],
                )?;
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM pragma_table_info('phase0_ext_items')",
                    [],
                    |row| row.get(0),
                )?;
                Ok((added_again, count))
            })
            .await
            .expect("verify columns");
        assert_eq!(added, (0, 4));

        storage.shutdown().await.expect("shutdown storage");
    }
}
