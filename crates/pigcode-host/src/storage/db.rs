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

use super::StorageError;

/// Current SQLite schema version supported by this binary (`PRAGMA user_version = 1`).
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Default bounded channel capacity for the dedicated DB actor thread.
pub const DEFAULT_ACTOR_CHANNEL_CAPACITY: usize = 256;

/// Busy timeout configured on every SQLite connection (milliseconds).
pub const BUSY_TIMEOUT_MS: u32 = 5_000;

/// Canonical v1 DDL executed atomically on fresh database initialization.
pub const SCHEMA_V1_SQL: &str = include_str!("schema.sql");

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
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    // Strict zero-write guard for existing higher-version databases.
    precheck_existing_schema_version(db_path)?;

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
    if !journal_mode.eq_ignore_ascii_case("wal") {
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

    enforce_file_mode_0600(db_path)?;
    enforce_sidecar_permissions(db_path);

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

    enforce_sidecar_permissions(&db_path);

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
        if channel_capacity == 0 {
            return Err(StorageError::InvalidInput(
                "actor channel capacity must be >= 1".to_owned(),
            ));
        }
        let path_buf = db_path.as_ref().to_path_buf();
        let conn = open_connection(&path_buf)?;
        let (tx, rx) = mpsc::channel(channel_capacity);
        let thread_path = path_buf.clone();
        let join_handle = thread::Builder::new()
            .name("pigcode-db-actor".to_owned())
            .spawn(move || run_actor_loop(conn, thread_path, rx))?;

        Ok(Self {
            inner: Arc::new(StorageActorInner {
                db_path: path_buf,
                tx: Mutex::new(Some(tx)),
                join_handle: Mutex::new(Some(join_handle)),
                shutdown_started: AtomicBool::new(false),
            }),
        })
    }

    /// Returns the filesystem path of the backing SQLite database file.
    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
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
