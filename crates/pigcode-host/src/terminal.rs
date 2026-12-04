//! Sandboxed interactive remote PTY terminal manager (`terminal.open`, `terminal.write`,
//! `terminal.resize`, `terminal.close`, plus `terminal.output` and `terminal.exit` notifications).
//!
//! Security and resource invariants:
//! - Working directory is ALWAYS resolved from `(project_id, worktree_id)` via `StorageHandle`;
//!   raw filesystem paths are never accepted from peers or echoed back (`cwd_label` only).
//! - Dimensions are clamped to `20..=240` cols x `5..=100` rows; writes are capped at `8192` bytes.
//! - Every session is strictly bound to `(connection_id, device_id)`; cross-peer access is rejected.
//! - Concurrent sessions are capped at `4` per peer connection and `16` globally.
//! - PTY output is streamed in `<= 16 KiB` UTF-8-safe chunks (preserving trailing incomplete
//!   multi-byte sequences across read boundaries so CJK glyphs never split into `U+FFFD`) using
//!   non-blocking bounded sends so runaway output cannot wedge a peer.
//! - All sessions for a peer are killed deterministically on disconnect and on Host shutdown.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use pigcode_protocol::domain::{DeviceId, ProjectId, WorktreeId, WorktreeStatus};
use pigcode_protocol::methods::{
    TerminalExitNotification, TerminalOpenResult, TerminalOutputNotification, notifications,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcNotification};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use thiserror::Error;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::storage::{StorageError, StorageHandle};
use crate::transport::SessionSendError;

/// Minimum allowed remote terminal columns.
pub const MIN_TERMINAL_COLS: u16 = 20;
/// Maximum allowed remote terminal columns.
pub const MAX_TERMINAL_COLS: u16 = 240;
/// Minimum allowed remote terminal rows.
pub const MIN_TERMINAL_ROWS: u16 = 5;
/// Maximum allowed remote terminal rows.
pub const MAX_TERMINAL_ROWS: u16 = 100;

/// Maximum UTF-8 byte length accepted in a single `terminal.write` request.
pub const MAX_TERMINAL_WRITE_BYTES: usize = 8_192;

/// Maximum UTF-8 byte length emitted per `terminal.output` notification.
pub const MAX_TERMINAL_OUTPUT_CHUNK_BYTES: usize = 16 * 1024;

/// Maximum concurrent remote terminals allowed per peer connection.
pub const MAX_TERMINALS_PER_PEER: usize = 4;

/// Maximum concurrent remote terminals allowed across the entire Host.
pub const MAX_TERMINALS_GLOBAL: usize = 16;

/// Non-blocking notification sink callback for one remote terminal owner connection.
pub type TerminalNotificationSink =
    Arc<dyn Fn(RpcNotification) -> Result<(), SessionSendError> + Send + Sync>;

/// Errors returned by [`RemoteTerminalManager`].
#[derive(Debug, Error)]
pub enum RemoteTerminalError {
    #[error("invalid terminal request: {0}")]
    InvalidParams(String),
    #[error("terminal payload too large: {0}")]
    PayloadTooLarge(String),
    #[error("terminal resource not found: {0}")]
    NotFound(String),
    #[error("terminal access forbidden: {0}")]
    Forbidden(String),
    #[error("terminal conflict or capacity exceeded: {0}")]
    Conflict(String),
    #[error("terminal internal error: {0}")]
    Internal(String),
}

impl RemoteTerminalError {
    /// Maps this error onto the canonical JSON-RPC 2.0 [`RpcError`].
    #[must_use]
    pub fn to_rpc_error(&self) -> RpcError {
        let code = match self {
            Self::InvalidParams(_) => ErrorCode::InvalidParams,
            Self::PayloadTooLarge(_) => ErrorCode::PayloadTooLarge,
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::Forbidden(_) => ErrorCode::Forbidden,
            Self::Conflict(_) => ErrorCode::Conflict,
            Self::Internal(_) => ErrorCode::InternalError,
        };
        RpcError::new(code, self.to_string())
    }
}

impl From<StorageError> for RemoteTerminalError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::NotFound { entity, id } => Self::NotFound(format!("{entity} `{id}`")),
            StorageError::InvalidInput(msg) => Self::InvalidParams(msg),
            StorageError::Forbidden(msg) => Self::Forbidden(msg),
            StorageError::Conflict { message, .. } => Self::Conflict(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

/// Clamps requested `(cols, rows)` into safe bounds (`20..=240`, `5..=100`).
#[must_use]
pub fn clamp_terminal_size(cols: u16, rows: u16) -> (u16, u16) {
    (
        cols.clamp(MIN_TERMINAL_COLS, MAX_TERMINAL_COLS),
        rows.clamp(MIN_TERMINAL_ROWS, MAX_TERMINAL_ROWS),
    )
}

/// Drains the longest valid UTF-8 prefix from `buf` (converting truly invalid non-trailing bytes
/// to `U+FFFD`), leaving up to 3 trailing incomplete UTF-8 sequence bytes in `buf` for the next
/// read chunk so multi-byte characters (such as CJK) never split into `U+FFFD`.
///
/// When `flush_incomplete` is `true` (EOF), any leftover trailing incomplete bytes are flushed
/// lossily and `buf` is emptied.
#[must_use]
pub fn drain_valid_utf8_prefix(buf: &mut Vec<u8>, flush_incomplete: bool) -> String {
    if buf.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let mut consumed = 0usize;

    while consumed < buf.len() {
        match std::str::from_utf8(&buf[consumed..]) {
            Ok(valid) => {
                out.push_str(valid);
                consumed = buf.len();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    // SAFETY invariant: `std::str::from_utf8` guarantees `0..valid_len` is valid UTF-8.
                    if let Ok(valid) = std::str::from_utf8(&buf[consumed..consumed + valid_len]) {
                        out.push_str(valid);
                    }
                    consumed += valid_len;
                }
                match err.error_len() {
                    Some(bad_len) => {
                        // Definitively invalid byte sequence -> replace with U+FFFD and advance.
                        out.push('\u{FFFD}');
                        consumed += bad_len;
                    }
                    None => {
                        // Incomplete multi-byte sequence at the tail of `buf`.
                        if flush_incomplete {
                            out.push('\u{FFFD}');
                            consumed = buf.len();
                        }
                        break;
                    }
                }
            }
        }
    }

    if consumed >= buf.len() {
        buf.clear();
    } else if consumed > 0 {
        buf.drain(..consumed);
    }

    out
}

struct ActiveTerminalSession {
    owner_connection_id: Uuid,
    owner_device_id: DeviceId,
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    closed: Arc<AtomicBool>,
}

impl ActiveTerminalSession {
    fn terminate(&self) {
        self.closed.store(true, Ordering::Release);
        if let Ok(mut child) = self.child.lock() {
            let _kill = child.kill();
        }
    }
}

/// Manages active sandboxed remote PTY terminals across connected peers.
#[derive(Clone)]
pub struct RemoteTerminalManager {
    sessions: Arc<Mutex<HashMap<String, Arc<ActiveTerminalSession>>>>,
    effective_path: Option<OsString>,
}

impl std::fmt::Debug for RemoteTerminalManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        f.debug_struct("RemoteTerminalManager")
            .field("active_sessions", &count)
            .finish()
    }
}

impl Default for RemoteTerminalManager {
    fn default() -> Self {
        Self::new(None)
    }
}

impl RemoteTerminalManager {
    /// Creates a new [`RemoteTerminalManager`] optionally inheriting `effective_path` for shells.
    #[must_use]
    pub fn new(effective_path: Option<OsString>) -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            effective_path,
        }
    }

    /// Returns the number of currently active remote terminal sessions.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Opens a new PTY terminal bound strictly to `(connection_id, device_id)` with working
    /// directory resolved solely from `(project_id, worktree_id)` in `storage`.
    #[allow(clippy::too_many_arguments)]
    pub async fn open_session(
        &self,
        storage: &StorageHandle,
        connection_id: Uuid,
        device_id: DeviceId,
        project_id: ProjectId,
        worktree_id: Option<WorktreeId>,
        raw_cols: u16,
        raw_rows: u16,
        sink: TerminalNotificationSink,
    ) -> Result<TerminalOpenResult, RemoteTerminalError> {
        if project_id.0.trim().is_empty() {
            return Err(RemoteTerminalError::InvalidParams(
                "projectId must not be empty".to_owned(),
            ));
        }
        if worktree_id.as_ref().is_some_and(|w| w.0.trim().is_empty()) {
            return Err(RemoteTerminalError::InvalidParams(
                "worktreeId must not be empty".to_owned(),
            ));
        }

        // Check per-peer and global capacity before hitting disk/spawning PTY.
        {
            let guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() >= MAX_TERMINALS_GLOBAL {
                return Err(RemoteTerminalError::Conflict(format!(
                    "global remote terminal limit ({MAX_TERMINALS_GLOBAL}) reached"
                )));
            }
            let peer_count = guard
                .values()
                .filter(|s| s.owner_connection_id == connection_id)
                .count();
            if peer_count >= MAX_TERMINALS_PER_PEER {
                return Err(RemoteTerminalError::Conflict(format!(
                    "per-connection remote terminal limit ({MAX_TERMINALS_PER_PEER}) reached"
                )));
            }
        }

        let (cwd, cwd_label, resolved_worktree_id) =
            resolve_terminal_cwd(storage, &project_id, worktree_id.as_ref()).await?;

        let (cols, rows) = clamp_terminal_size(raw_cols, raw_rows);
        let session_id = format!("term_{}", Uuid::new_v4().simple());
        let effective_path = self.effective_path.clone();

        let spawned =
            tokio::task::spawn_blocking(move || spawn_pty_shell(&cwd, cols, rows, effective_path))
                .await
                .map_err(|err| {
                    RemoteTerminalError::Internal(format!("PTY spawn task failed: {err}"))
                })??;

        let closed = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(spawned.child));
        let session = Arc::new(ActiveTerminalSession {
            owner_connection_id: connection_id,
            owner_device_id: device_id,
            master: Mutex::new(spawned.master),
            writer: Mutex::new(spawned.writer),
            child: Arc::clone(&child),
            closed: Arc::clone(&closed),
        });

        // Re-check capacity atomically under lock before inserting to prevent TOCTOU races.
        {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let peer_count = guard
                .values()
                .filter(|s| s.owner_connection_id == connection_id)
                .count();
            if guard.len() >= MAX_TERMINALS_GLOBAL || peer_count >= MAX_TERMINALS_PER_PEER {
                drop(guard);
                session.terminate();
                return Err(RemoteTerminalError::Conflict(
                    "remote terminal limit reached".to_owned(),
                ));
            }
            guard.insert(session_id.clone(), Arc::clone(&session));
        }

        let sessions_map = Arc::clone(&self.sessions);
        let reader_session_id = session_id.clone();
        let reader_closed = Arc::clone(&closed);
        let reader_child = Arc::clone(&child);
        let mut reader = spawned.reader;

        if let Err(err) = thread::Builder::new()
            .name(format!(
                "pigcode-pty-{}",
                &session_id[..session_id.len().min(12)]
            ))
            .spawn(move || {
                run_pty_reader_loop(
                    reader_session_id,
                    &mut reader,
                    reader_child,
                    reader_closed,
                    sink,
                    sessions_map,
                );
            })
        {
            let removed = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&session_id);
            if let Some(s) = removed {
                s.terminate();
            }
            return Err(RemoteTerminalError::Internal(format!(
                "failed spawning PTY reader thread: {err}"
            )));
        }

        Ok(TerminalOpenResult {
            session_id,
            project_id,
            worktree_id: resolved_worktree_id,
            cwd_label,
            cols,
            rows,
        })
    }

    /// Writes user input bytes (`<= 8192 B`) to an owned remote terminal session.
    pub fn write_session(
        &self,
        connection_id: Uuid,
        device_id: &DeviceId,
        session_id: &str,
        data: &str,
    ) -> Result<(), RemoteTerminalError> {
        if session_id.trim().is_empty() {
            return Err(RemoteTerminalError::InvalidParams(
                "sessionId must not be empty".to_owned(),
            ));
        }
        if data.len() > MAX_TERMINAL_WRITE_BYTES {
            return Err(RemoteTerminalError::PayloadTooLarge(format!(
                "terminal.write payload {} bytes exceeds maximum {MAX_TERMINAL_WRITE_BYTES} bytes",
                data.len()
            )));
        }

        let session = self.lookup_owned_session(connection_id, device_id, session_id)?;
        let mut writer = session
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        writer
            .write_all(data.as_bytes())
            .and_then(|()| writer.flush())
            .map_err(|err| RemoteTerminalError::Internal(format!("PTY write failed: {err}")))
    }

    /// Resizes an owned remote terminal session, returning the clamped `(cols, rows)`.
    pub fn resize_session(
        &self,
        connection_id: Uuid,
        device_id: &DeviceId,
        session_id: &str,
        raw_cols: u16,
        raw_rows: u16,
    ) -> Result<(u16, u16), RemoteTerminalError> {
        if session_id.trim().is_empty() {
            return Err(RemoteTerminalError::InvalidParams(
                "sessionId must not be empty".to_owned(),
            ));
        }
        let session = self.lookup_owned_session(connection_id, device_id, session_id)?;
        let (cols, rows) = clamp_terminal_size(raw_cols, raw_rows);
        let master = session
            .master
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| RemoteTerminalError::Internal(format!("PTY resize failed: {err}")))?;
        Ok((cols, rows))
    }

    /// Closes and terminates an owned remote terminal session.
    pub fn close_session(
        &self,
        connection_id: Uuid,
        device_id: &DeviceId,
        session_id: &str,
    ) -> Result<bool, RemoteTerminalError> {
        if session_id.trim().is_empty() {
            return Err(RemoteTerminalError::InvalidParams(
                "sessionId must not be empty".to_owned(),
            ));
        }
        let session = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(existing) = guard.get(session_id) else {
                return Ok(false);
            };
            if existing.owner_connection_id != connection_id
                || &existing.owner_device_id != device_id
            {
                return Err(RemoteTerminalError::Forbidden(
                    "terminal session belongs to another connection".to_owned(),
                ));
            }
            guard.remove(session_id)
        };
        if let Some(s) = session {
            s.terminate();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Kills and removes all remote terminal sessions belonging to `connection_id` (called on peer
    /// disconnect). Returns the number of terminated sessions.
    pub fn close_for_connection(&self, connection_id: Uuid) -> usize {
        let doomed: Vec<Arc<ActiveTerminalSession>> = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<String> = guard
                .iter()
                .filter(|(_, s)| s.owner_connection_id == connection_id)
                .map(|(k, _)| k.clone())
                .collect();
            let mut removed = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(s) = guard.remove(&key) {
                    removed.push(s);
                }
            }
            removed
        };
        let count = doomed.len();
        for s in doomed {
            s.terminate();
        }
        count
    }

    /// Kills and removes every active remote terminal session across all peers (Host shutdown).
    pub fn shutdown_all(&self) -> usize {
        let doomed: Vec<Arc<ActiveTerminalSession>> = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, s)| s).collect()
        };
        let count = doomed.len();
        for s in doomed {
            s.terminate();
        }
        count
    }

    fn lookup_owned_session(
        &self,
        connection_id: Uuid,
        device_id: &DeviceId,
        session_id: &str,
    ) -> Result<Arc<ActiveTerminalSession>, RemoteTerminalError> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = guard.get(session_id) else {
            return Err(RemoteTerminalError::NotFound(format!(
                "terminal session `{session_id}`"
            )));
        };
        if session.owner_connection_id != connection_id || &session.owner_device_id != device_id {
            return Err(RemoteTerminalError::Forbidden(
                "terminal session belongs to another connection".to_owned(),
            ));
        }
        Ok(Arc::clone(session))
    }
}

async fn resolve_terminal_cwd(
    storage: &StorageHandle,
    project_id: &ProjectId,
    worktree_id: Option<&WorktreeId>,
) -> Result<(PathBuf, String, Option<WorktreeId>), RemoteTerminalError> {
    let project = storage
        .get_project(project_id.clone())
        .await?
        .ok_or_else(|| RemoteTerminalError::NotFound(format!("project `{}`", project_id.0)))?;
    if project.archived_at.is_some() {
        return Err(RemoteTerminalError::Conflict(format!(
            "project `{}` is archived",
            project.id.0
        )));
    }

    let (cwd, cwd_label, resolved_wt) = if let Some(wt_id) = worktree_id {
        let wt = storage
            .get_worktree(wt_id.clone())
            .await?
            .ok_or_else(|| RemoteTerminalError::NotFound(format!("worktree `{}`", wt_id.0)))?;
        if wt.project_id != project.id {
            return Err(RemoteTerminalError::InvalidParams(format!(
                "worktree `{}` does not belong to project `{}`",
                wt_id.0, project.id.0
            )));
        }
        if wt.status != WorktreeStatus::Active {
            return Err(RemoteTerminalError::Conflict(format!(
                "worktree `{}` is deleted",
                wt_id.0
            )));
        }
        let branch_label = wt
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("worktree");
        let label = format!("{} · {branch_label}", project.name);
        (PathBuf::from(&wt.path), label, Some(wt.id))
    } else {
        let root_path = project
            .root_path
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                RemoteTerminalError::NotFound(
                    "project workspace directory does not exist on host".to_owned(),
                )
            })?;
        (PathBuf::from(root_path), project.name.clone(), None)
    };

    if !cwd.is_dir() {
        return Err(RemoteTerminalError::NotFound(
            "project workspace directory does not exist on host".to_owned(),
        ));
    }
    Ok((cwd, cwd_label, resolved_wt))
}

struct SpawnedPty {
    master: Box<dyn MasterPty + Send>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

fn spawn_pty_shell(
    cwd: &PathBuf,
    cols: u16,
    rows: u16,
    effective_path: Option<OsString>,
) -> Result<SpawnedPty, RemoteTerminalError> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| RemoteTerminalError::Internal(format!("failed opening PTY: {err}")))?;

    let mut cmd = build_shell_command(cwd, effective_path);
    let child = pair
        .slave
        .spawn_command(cmd.take_cmd())
        .map_err(|err| RemoteTerminalError::Internal(format!("failed spawning shell: {err}")))?;
    drop(pair.slave);

    let reader = pair.master.try_clone_reader().map_err(|err| {
        RemoteTerminalError::Internal(format!("failed cloning PTY reader: {err}"))
    })?;
    let writer = pair.master.take_writer().map_err(|err| {
        RemoteTerminalError::Internal(format!("failed opening PTY writer: {err}"))
    })?;

    Ok(SpawnedPty {
        master: pair.master,
        reader,
        writer,
        child,
    })
}

struct ShellCmd(Option<CommandBuilder>);

impl ShellCmd {
    fn take_cmd(&mut self) -> CommandBuilder {
        self.0.take().expect("command builder consumed once")
    }
}

fn build_shell_command(cwd: &PathBuf, effective_path: Option<OsString>) -> ShellCmd {
    #[cfg(unix)]
    let program = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/sh".to_owned());

    #[cfg(windows)]
    let program = std::env::var("COMSPEC")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cmd.exe".to_owned());

    let mut cmd = CommandBuilder::new(program);
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    if std::env::var_os("LANG").is_none() {
        cmd.env("LANG", "en_US.UTF-8");
    }
    if let Some(path) = effective_path
        && !path.is_empty()
    {
        cmd.env("PATH", path);
    }
    ShellCmd(Some(cmd))
}

fn run_pty_reader_loop(
    session_id: String,
    reader: &mut Box<dyn Read + Send>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    closed: Arc<AtomicBool>,
    sink: TerminalNotificationSink,
    sessions: Arc<Mutex<HashMap<String, Arc<ActiveTerminalSession>>>>,
) {
    let mut read_buf = [0u8; 4096];
    let mut utf8_pending: Vec<u8> = Vec::with_capacity(8192);
    let mut seq: u64 = 0;

    loop {
        if closed.load(Ordering::Acquire) {
            break;
        }
        match reader.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
                utf8_pending.extend_from_slice(&read_buf[..n]);
                let text = drain_valid_utf8_prefix(&mut utf8_pending, false);
                if text.is_empty() {
                    continue;
                }
                if emit_chunked_output(&session_id, &text, &mut seq, &sink).is_err() {
                    closed.store(true, Ordering::Release);
                    if let Ok(mut ch) = child.lock() {
                        let _kill = ch.kill();
                    }
                    break;
                }
            }
            Err(err) => {
                debug!(session_id = %session_id, error = %err, "PTY reader loop terminated");
                break;
            }
        }
    }

    if !closed.load(Ordering::Acquire) {
        let leftover = drain_valid_utf8_prefix(&mut utf8_pending, true);
        if !leftover.is_empty()
            && emit_chunked_output(&session_id, &leftover, &mut seq, &sink).is_err()
        {
            debug!(session_id = %session_id, "terminal sink closed while flushing trailing output");
        }
    }

    let exit_code = child
        .lock()
        .ok()
        .and_then(|mut ch| ch.wait().ok())
        .and_then(|status| i32::try_from(status.exit_code()).ok());

    let was_removed = sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&session_id)
        .is_some();

    if (was_removed || !closed.load(Ordering::Acquire))
        && let Ok(notif) = RpcNotification::from_typed(
            notifications::TERMINAL_EXIT,
            &TerminalExitNotification {
                session_id: session_id.clone(),
                exit_code,
            },
        )
        && let Err(err) = sink(notif)
    {
        debug!(session_id = %session_id, error = %err, "failed delivering terminal.exit notification");
    }
}

fn emit_chunked_output(
    session_id: &str,
    text: &str,
    seq: &mut u64,
    sink: &TerminalNotificationSink,
) -> Result<(), ()> {
    let mut rest = text;
    while !rest.is_empty() {
        let split_at = if rest.len() <= MAX_TERMINAL_OUTPUT_CHUNK_BYTES {
            rest.len()
        } else {
            let mut idx = MAX_TERMINAL_OUTPUT_CHUNK_BYTES;
            while idx > 0 && !rest.is_char_boundary(idx) {
                idx -= 1;
            }
            if idx == 0 {
                rest.chars().next().map_or(0, char::len_utf8)
            } else {
                idx
            }
        };
        let chunk = &rest[..split_at];
        rest = &rest[split_at..];

        *seq = seq.saturating_add(1);
        let Ok(notif) = RpcNotification::from_typed(
            notifications::TERMINAL_OUTPUT,
            &TerminalOutputNotification {
                session_id: session_id.to_owned(),
                data: chunk.to_owned(),
                seq: *seq,
            },
        ) else {
            continue;
        };

        match sink(notif) {
            Ok(()) => {}
            Err(SessionSendError::QueueFull) => {
                warn!(
                    session_id,
                    seq = *seq,
                    "dropping terminal.output chunk because peer outbound queue is full"
                );
            }
            Err(SessionSendError::Closed) => return Err(()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_dimensions_to_documented_bounds() {
        assert_eq!(clamp_terminal_size(0, 0), (20, 5));
        assert_eq!(clamp_terminal_size(80, 24), (80, 24));
        assert_eq!(clamp_terminal_size(999, 999), (240, 100));
    }

    #[test]
    fn preserves_split_multibyte_cjk_and_emoji_across_chunks() {
        // "你好🚀" in UTF-8 = 3 + 3 + 4 = 10 bytes.
        let bytes = "你好🚀".as_bytes();
        let mut pending = Vec::new();

        // Feed byte-by-byte to stress every UTF-8 split boundary.
        let mut assembled = String::new();
        for &b in bytes {
            pending.push(b);
            assembled.push_str(&drain_valid_utf8_prefix(&mut pending, false));
        }
        assert!(pending.is_empty());
        assert_eq!(assembled, "你好🚀");
        assert!(!assembled.contains('\u{FFFD}'));
    }

    #[test]
    fn replaces_invalid_utf8_interior_bytes_and_flushes_incomplete_on_eof() {
        let mut pending = vec![b'a', 0xFF, b'b', 0xE4, 0xBD];
        let first = drain_valid_utf8_prefix(&mut pending, false);
        assert_eq!(first, "a\u{FFFD}b");
        assert_eq!(pending, vec![0xE4, 0xBD]);

        let eof = drain_valid_utf8_prefix(&mut pending, true);
        assert_eq!(eof, "\u{FFFD}");
        assert!(pending.is_empty());
    }
}
