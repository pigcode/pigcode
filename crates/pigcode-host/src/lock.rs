//! Cross-runtime single-instance `host.lock` acquisition, liveness probing,
//! stale lock recovery, and `instanceId`-guarded release.

use std::fs::{self, OpenOptions};
use std::io;
#[cfg(any(unix, windows))]
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, SecondsFormat, Utc};
use pigcode_protocol::admin::{
    ADMIN_MAX_LINE_BYTES, AdminRequest, AdminResponse, HOST_LOCK_STARTUP_GRACE_SECS,
    HostLockRecord, admin_methods,
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::config::{
    ConfigError, ExclusiveCreateOutcome, HOST_LOCK_FILE_NAME, TempFileGuard,
    create_private_file_exclusive, ensure_profile_dir, resolve_admin_socket_path, sync_parent_dir,
};

/// Canonical filename for the host lock inside `profileDir`.
pub const LOCK_FILE_NAME: &str = HOST_LOCK_FILE_NAME;

/// Hidden coordination lock used solely to serialize stale-lock removal across racing processes.
const CLEANUP_LOCK_FILE_NAME: &str = ".host.lock.cleanup";

/// Maximum attempts to acquire `host.lock` under contention or stale-lock recovery.
const MAX_ACQUIRE_ATTEMPTS: usize = 32;

/// On Windows NTFS, unlinking a file while another thread briefly holds a read handle puts the
/// path in `STATUS_DELETE_PENDING`, causing concurrent `hard_link` / `open` / `remove_file` calls
/// to transiently fail with `ERROR_ACCESS_DENIED` (5), `ERROR_SHARING_VIOLATION` (32), or
/// `ERROR_LOCK_VIOLATION` (33). Treat those as retryable contention during lock acquisition.
#[cfg(windows)]
fn is_windows_transient_lock_race(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(not(windows))]
const fn is_windows_transient_lock_race(_err: &io::Error) -> bool {
    false
}

/// Age after which a leftover `.host.lock.cleanup` file is assumed abandoned by a crashed process.
const STALE_CLEANUP_LOCK_AGE: Duration = Duration::from_secs(5);

/// Default read/write timeout for probing `host.status` over `socketPath`.
pub const DEFAULT_SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(750);

/// Options controlling a [`HostLockGuard::acquire`] call.
#[derive(Debug, Clone)]
pub struct LockAcquireOptions {
    pub instance_id: String,
    pub runtime: String,
    pub socket_path: String,
    pub version: String,
    pub startup_grace_secs: u64,
    pub socket_probe_timeout: Duration,
}

impl LockAcquireOptions {
    /// Creates standard lock options with a fresh UUID `instance_id`, crate version,
    /// and the RFC 02 `15s` startup grace window.
    #[must_use]
    pub fn new(runtime: impl Into<String>, socket_path: impl Into<String>) -> Self {
        Self {
            instance_id: Uuid::new_v4().to_string(),
            runtime: runtime.into(),
            socket_path: socket_path.into(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            startup_grace_secs: HOST_LOCK_STARTUP_GRACE_SECS,
            socket_probe_timeout: DEFAULT_SOCKET_PROBE_TIMEOUT,
        }
    }

    /// Resolves `socket_path` from `profile_dir` (including POSIX `>96 B` fallback) and builds
    /// standard lock options for `runtime`.
    pub fn for_profile_dir(
        profile_dir: &Path,
        runtime: impl Into<String>,
    ) -> Result<Self, ConfigError> {
        let socket_path = resolve_admin_socket_path(profile_dir)?;
        Ok(Self::new(runtime, socket_path))
    }
}

/// Errors produced during `host.lock` acquisition, inspection, or release.
#[derive(Debug, Error)]
pub enum LockError {
    #[error("failed to prepare profile directory for host.lock: {0}")]
    Config(#[from] ConfigError),
    #[error(
        "profile directory is already locked by live host instance `{}` (pid {}, runtime `{}`, socket `{}`)",
        existing.instance_id,
        existing.pid,
        existing.runtime,
        existing.socket_path
    )]
    AlreadyLocked { existing: Box<HostLockRecord> },
    #[error("unable to acquire host.lock at `{path}` after {attempts} attempts due to contention")]
    ContentionExhausted { path: PathBuf, attempts: usize },
    #[error("failed to serialize host.lock record: {0}")]
    Serialize(#[source] serde_json::Error),
    #[error("filesystem error at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Liveness probing hooks used when `host.lock` already exists.
///
/// The default implementation ([`SystemLivenessProbe`]) probes `socketPath` via NDJSON
/// `host.status` first, and falls back to `sysinfo` PID checks strictly within the
/// `15s` startup grace window.
pub trait LockLivenessProbe {
    /// Returns `true` if a live host responds `ok: true` to `host.status` on `record.socket_path`.
    fn probe_socket(&self, record: &HostLockRecord, timeout: Duration) -> bool;

    /// Returns `true` if OS process `pid` is currently alive (not missing, zombie, or dead).
    fn is_pid_alive(&self, pid: u32) -> bool;

    /// Returns the current UTC wall-clock time.
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Production [`LockLivenessProbe`] backed by real local socket NDJSON `host.status` calls
/// and `sysinfo` process queries.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLivenessProbe;

impl LockLivenessProbe for SystemLivenessProbe {
    fn probe_socket(&self, record: &HostLockRecord, timeout: Duration) -> bool {
        probe_admin_socket_status(&record.socket_path, timeout)
    }

    fn is_pid_alive(&self, pid: u32) -> bool {
        sysinfo_is_pid_alive(pid)
    }
}

/// RAII single-instance lock guard owning `<profileDir>/host.lock`.
///
/// On [`Drop`] (or explicit [`Self::release`]), deletes `host.lock` only if the on-disk
/// record still carries this guard's exact `instanceId`.
#[derive(Debug)]
pub struct HostLockGuard {
    lock_path: PathBuf,
    record: HostLockRecord,
    released: bool,
}

impl HostLockGuard {
    /// Atomically acquires `<profile_dir>/host.lock` using the default [`SystemLivenessProbe`].
    pub fn acquire(profile_dir: &Path, options: LockAcquireOptions) -> Result<Self, LockError> {
        Self::acquire_with_probe(profile_dir, options, &SystemLivenessProbe)
    }

    /// Atomically acquires `<profile_dir>/host.lock` using a custom [`LockLivenessProbe`].
    pub fn acquire_with_probe(
        profile_dir: &Path,
        options: LockAcquireOptions,
        probe: &dyn LockLivenessProbe,
    ) -> Result<Self, LockError> {
        ensure_profile_dir(profile_dir)?;

        let lock_path = profile_dir.join(LOCK_FILE_NAME);
        let record = HostLockRecord {
            pid: std::process::id(),
            instance_id: options.instance_id,
            runtime: options.runtime,
            socket_path: options.socket_path,
            started_at: probe.now().to_rfc3339_opts(SecondsFormat::Millis, true),
            version: options.version,
        };
        let mut payload = serde_json::to_vec_pretty(&record).map_err(LockError::Serialize)?;
        payload.push(b'\n');

        for attempt in 0..MAX_ACQUIRE_ATTEMPTS {
            match create_private_file_exclusive(&lock_path, &payload) {
                Ok(ExclusiveCreateOutcome::Created) => {
                    return Ok(Self {
                        lock_path,
                        record,
                        released: false,
                    });
                }
                Ok(ExclusiveCreateOutcome::AlreadyExists) => {}
                Err(source)
                    if is_windows_transient_lock_race(&source)
                        && attempt + 1 < MAX_ACQUIRE_ATTEMPTS =>
                {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(source) => {
                    return Err(LockError::Io {
                        path: lock_path,
                        source,
                    });
                }
            }

            let existing_raw = match fs::read(&lock_path) {
                Ok(bytes) => bytes,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(source)
                    if is_windows_transient_lock_race(&source)
                        && attempt + 1 < MAX_ACQUIRE_ATTEMPTS =>
                {
                    thread::sleep(Duration::from_millis(15));
                    continue;
                }
                Err(source) => {
                    return Err(LockError::Io {
                        path: lock_path,
                        source,
                    });
                }
            };

            let stale_target = match serde_json::from_slice::<HostLockRecord>(&existing_raw) {
                Ok(existing) => {
                    if is_lock_holder_alive(
                        &existing,
                        options.startup_grace_secs,
                        options.socket_probe_timeout,
                        probe,
                    ) {
                        return Err(LockError::AlreadyLocked {
                            existing: Box::new(existing),
                        });
                    }
                    StaleTarget::InstanceId(existing.instance_id)
                }
                Err(err) => {
                    warn!(
                        path = %lock_path.display(),
                        error = %err,
                        "found corrupt host.lock; treating as stale"
                    );
                    StaleTarget::Corrupt
                }
            };

            match replace_stale_lock_coordinated(profile_dir, &lock_path, &stale_target, &payload)?
            {
                StaleReplaceOutcome::Acquired => {
                    return Ok(Self {
                        lock_path,
                        record,
                        released: false,
                    });
                }
                StaleReplaceOutcome::Retry => {
                    if attempt + 1 < MAX_ACQUIRE_ATTEMPTS {
                        thread::sleep(Duration::from_millis(15));
                    }
                }
            }
        }

        Err(LockError::ContentionExhausted {
            path: lock_path,
            attempts: MAX_ACQUIRE_ATTEMPTS,
        })
    }

    /// Returns the path to `<profileDir>/host.lock`.
    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Returns the [`HostLockRecord`] persisted for this lock holder.
    #[must_use]
    pub fn record(&self) -> &HostLockRecord {
        &self.record
    }

    /// Explicitly releases the lock, removing `host.lock` only if its `instanceId` still matches.
    pub fn release(mut self) -> Result<(), LockError> {
        self.released = true;
        remove_lock_if_instance_matches(&self.lock_path, &self.record.instance_id)
    }
}

impl Drop for HostLockGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Err(err) = remove_lock_if_instance_matches(&self.lock_path, &self.record.instance_id)
        {
            warn!(
                path = %self.lock_path.display(),
                instance_id = %self.record.instance_id,
                error = %err,
                "failed to clean up host.lock on drop"
            );
        }
    }
}

/// Reads and parses `<profile_dir>/host.lock`, returning `Ok(None)` if absent.
pub fn read_lock_record(profile_dir: &Path) -> Result<Option<HostLockRecord>, LockError> {
    let lock_path = profile_dir.join(LOCK_FILE_NAME);
    let raw = match fs::read(&lock_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(LockError::Io {
                path: lock_path,
                source,
            });
        }
    };
    let record =
        serde_json::from_slice::<HostLockRecord>(&raw).map_err(|source| LockError::Io {
            path: lock_path,
            source: io::Error::new(io::ErrorKind::InvalidData, source),
        })?;
    Ok(Some(record))
}

/// Evaluates whether an existing [`HostLockRecord`] belongs to a live host instance:
/// 1. First probes `socketPath` via NDJSON `host.status`.
/// 2. Only when the socket is unavailable AND `now - started_at <= startup_grace_secs` (15s),
///    falls back to `sysinfo` PID liveness check to prevent PID-reuse deadlocks.
pub fn is_lock_holder_alive(
    existing: &HostLockRecord,
    startup_grace_secs: u64,
    socket_probe_timeout: Duration,
    probe: &dyn LockLivenessProbe,
) -> bool {
    if !existing.socket_path.trim().is_empty() && probe.probe_socket(existing, socket_probe_timeout)
    {
        return true;
    }

    let Ok(parsed_started_at) = DateTime::parse_from_rfc3339(&existing.started_at) else {
        debug!(
            instance_id = %existing.instance_id,
            started_at = %existing.started_at,
            "host.lock has unparseable startedAt; treating as stale"
        );
        return false;
    };

    let now = probe.now();
    if is_within_startup_grace(
        parsed_started_at.with_timezone(&Utc),
        now,
        startup_grace_secs,
    ) {
        return probe.is_pid_alive(existing.pid);
    }

    false
}

/// Probes a local `host.sock` / Windows Named Pipe endpoint by sending a single NDJSON
/// `host.status` [`AdminRequest`] and verifying a bounded [`AdminResponse`] with `ok: true`.
pub fn probe_admin_socket_status(socket_path: &str, timeout: Duration) -> bool {
    if socket_path.trim().is_empty() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        let Ok(mut stream) = UnixStream::connect(socket_path) else {
            return false;
        };
        if stream.set_read_timeout(Some(timeout)).is_err()
            || stream.set_write_timeout(Some(timeout)).is_err()
        {
            return false;
        }
        probe_ndjson_stream(&mut stream)
    }

    #[cfg(windows)]
    {
        let pipe_path = socket_path.to_owned();
        let (tx, rx) = std::sync::mpsc::channel();
        let spawn_result = thread::Builder::new()
            .name("pigcode-lock-probe".into())
            .spawn(move || {
                let alive = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&pipe_path)
                    .map(|mut file| probe_ndjson_stream(&mut file))
                    .unwrap_or(false);
                if tx.send(alive).is_err() {
                    debug!("lock probe caller timed out before receiving named-pipe result");
                }
            });
        if spawn_result.is_err() {
            return false;
        }
        rx.recv_timeout(timeout).unwrap_or(false)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = timeout;
        false
    }
}

/// Queries `sysinfo` for whether `pid` currently exists and is neither `Zombie` nor `Dead`.
#[must_use]
pub fn sysinfo_is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let Ok(mut system) = System::new() else {
        return false;
    };
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let Some(process) = system.process(target) else {
        return false;
    };
    !matches!(
        process.status(),
        ProcessStatus::Zombie | ProcessStatus::Dead
    )
}

#[cfg(any(unix, windows))]
fn probe_ndjson_stream<S: Read + Write>(stream: &mut S) -> bool {
    let request_id = format!("lock-probe-{}", Uuid::new_v4().simple());
    let req = AdminRequest::new(request_id.clone(), admin_methods::HOST_STATUS, None);
    let Ok(mut line) = serde_json::to_vec(&req) else {
        return false;
    };
    line.push(b'\n');

    if stream.write_all(&line).is_err() || stream.flush().is_err() {
        return false;
    }

    let mut response_line = String::new();
    let max_read = (ADMIN_MAX_LINE_BYTES + 1) as u64;
    let mut reader = BufReader::new(stream.take(max_read));
    let Ok(bytes_read) = reader.read_line(&mut response_line) else {
        return false;
    };
    if bytes_read == 0 || response_line.len() > ADMIN_MAX_LINE_BYTES {
        return false;
    }

    let Ok(resp) = serde_json::from_str::<AdminResponse>(response_line.trim()) else {
        return false;
    };
    if !resp.ok {
        return false;
    }
    if let Some(resp_id) = resp.id.as_deref()
        && resp_id != request_id
    {
        return false;
    }
    true
}

fn is_within_startup_grace(started_at: DateTime<Utc>, now: DateTime<Utc>, grace_secs: u64) -> bool {
    let elapsed = now.signed_duration_since(started_at);
    let max_backwards_skew = chrono::Duration::seconds(-5);
    let grace = chrono::Duration::seconds(i64::try_from(grace_secs).unwrap_or(i64::MAX));
    elapsed >= max_backwards_skew && elapsed <= grace
}

enum StaleTarget {
    InstanceId(String),
    Corrupt,
}

enum StaleReplaceOutcome {
    Acquired,
    Retry,
}

fn replace_stale_lock_coordinated(
    profile_dir: &Path,
    lock_path: &Path,
    stale_target: &StaleTarget,
    new_payload: &[u8],
) -> Result<StaleReplaceOutcome, LockError> {
    let cleanup_path = profile_dir.join(CLEANUP_LOCK_FILE_NAME);
    let Some(_cleanup_guard) = try_acquire_cleanup_lock(&cleanup_path)? else {
        return Ok(StaleReplaceOutcome::Retry);
    };

    // Re-read host.lock inside the cleanup critical section so we NEVER unlink a live lock
    // freshly created by another process between our probe and now.
    let still_matches = match fs::read(lock_path) {
        Ok(bytes) => match (
            stale_target,
            serde_json::from_slice::<HostLockRecord>(&bytes),
        ) {
            (StaleTarget::InstanceId(expected_id), Ok(current)) => {
                current.instance_id == *expected_id
            }
            (StaleTarget::Corrupt, Err(_)) => true,
            _ => false,
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(source) if is_windows_transient_lock_race(&source) => {
            return Ok(StaleReplaceOutcome::Retry);
        }
        Err(source) => {
            return Err(LockError::Io {
                path: lock_path.to_path_buf(),
                source,
            });
        }
    };

    if !still_matches {
        return Ok(StaleReplaceOutcome::Retry);
    }

    match fs::remove_file(lock_path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) if is_windows_transient_lock_race(&source) => {
            return Ok(StaleReplaceOutcome::Retry);
        }
        Err(source) => {
            return Err(LockError::Io {
                path: lock_path.to_path_buf(),
                source,
            });
        }
    }

    match create_private_file_exclusive(lock_path, new_payload) {
        Ok(ExclusiveCreateOutcome::Created) => Ok(StaleReplaceOutcome::Acquired),
        Ok(ExclusiveCreateOutcome::AlreadyExists) => Ok(StaleReplaceOutcome::Retry),
        Err(source) if is_windows_transient_lock_race(&source) => Ok(StaleReplaceOutcome::Retry),
        Err(source) => Err(LockError::Io {
            path: lock_path.to_path_buf(),
            source,
        }),
    }
}

fn try_acquire_cleanup_lock(cleanup_path: &Path) -> Result<Option<TempFileGuard>, LockError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(crate::config::PRIVATE_FILE_MODE);
    }

    match opts.open(cleanup_path) {
        Ok(_) => Ok(Some(TempFileGuard::new(cleanup_path.to_path_buf()))),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
            if let Ok(meta) = fs::metadata(cleanup_path)
                && let Ok(modified) = meta.modified()
                && SystemTime::now()
                    .duration_since(modified)
                    .is_ok_and(|age| age > STALE_CLEANUP_LOCK_AGE)
                && let Err(remove_err) = fs::remove_file(cleanup_path)
                && remove_err.kind() != io::ErrorKind::NotFound
            {
                debug!(
                    path = %cleanup_path.display(),
                    error = %remove_err,
                    "failed to remove stale cleanup lock"
                );
            }
            Ok(None)
        }
        Err(source) if is_windows_transient_lock_race(&source) => Ok(None),
        Err(source) => Err(LockError::Io {
            path: cleanup_path.to_path_buf(),
            source,
        }),
    }
}

fn remove_lock_if_instance_matches(lock_path: &Path, instance_id: &str) -> Result<(), LockError> {
    let raw = match fs::read(lock_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(LockError::Io {
                path: lock_path.to_path_buf(),
                source,
            });
        }
    };

    let Ok(current) = serde_json::from_slice::<HostLockRecord>(&raw) else {
        return Ok(());
    };

    if current.instance_id != instance_id {
        return Ok(());
    }

    match fs::remove_file(lock_path) {
        Ok(()) => {
            sync_parent_dir(lock_path);
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(LockError::Io {
            path: lock_path.to_path_buf(),
            source,
        }),
    }
}
