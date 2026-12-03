//! Self-contained JSON-RPC 2.0 NDJSON stdio engine for ACP Agents (RFC 02 §5.3).
//!
//! Enforces a hard single-message byte cap (`16 MiB` default, anti-OOM incremental line reading
//! without unbounded buffering), configurable setup timeouts (`90s` default), concurrent
//! bidirectional request/response/notification dispatch, structured line-by-line `stderr`
//! logging, and `process_tree` lifecycle registration/termination.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::agents::adapter::AgentError;
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, TrackedProcessRecord, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};

/// Hard maximum byte size of a single inbound or outbound ACP JSON-RPC NDJSON message (`16 MiB`).
pub const DEFAULT_MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Default setup timeout covering `initialize`, `authenticate`, and `session/{new,resume,load}` (`90s`).
pub const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(90);

/// Maximum byte length retained for a single `stderr` diagnostic line (`64 KiB`).
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

/// Number of recent `stderr` lines retained in memory for crash diagnostics.
const MAX_RETAINED_STDERR_LINES: usize = 20;

/// Bounded queue depth for outbound `stdin` NDJSON frames.
const WRITER_QUEUE_CAPACITY: usize = 256;

/// Grace wait after closing `stdin` before escalating to process-tree termination.
const STDIN_EOF_EXIT_GRACE: Duration = Duration::from_millis(250);

/// Standard JSON-RPC 2.0 error code: Method not found.
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;

/// Standard JSON-RPC 2.0 error code: Invalid params.
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;

/// Standard JSON-RPC 2.0 error code: Internal error.
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;

/// ACP-specific JSON-RPC error code: Authentication required.
pub const ACP_AUTH_REQUIRED: i64 = -32000;

/// ACP-specific JSON-RPC error code: Resource / session not found.
pub const ACP_RESOURCE_NOT_FOUND: i64 = -32002;

/// JSON-RPC 2.0 request identifier (unsigned int, signed int, or string).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JsonRpcId {
    Uint(u64),
    Int(i64),
    Str(String),
}

impl fmt::Display for JsonRpcId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Uint(n) => write!(f, "{n}"),
            Self::Int(n) => write!(f, "{n}"),
            Self::Str(s) => f.write_str(s),
        }
    }
}

/// JSON-RPC 2.0 error object returned by the ACP subprocess.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Inbound JSON-RPC 2.0 request initiated by the ACP subprocess toward the Host.
#[derive(Debug, Clone, PartialEq)]
pub struct InboundRequest {
    pub id: JsonRpcId,
    pub method: String,
    pub params: Value,
}

/// Inbound JSON-RPC 2.0 notification emitted by the ACP subprocess (e.g. `session/update`).
#[derive(Debug, Clone, PartialEq)]
pub struct InboundNotification {
    pub method: String,
    pub params: Value,
}

/// Ordered inbound event emitted by the stdout reader for session/turn processing.
#[derive(Debug, Clone, PartialEq)]
pub enum InboundEvent {
    Notification(InboundNotification),
    Request(InboundRequest),
}

/// Synchronous callback invoked by the stdout reader in exact arrival order for inbound
/// notifications and requests. Implementations MUST NOT block or perform slow I/O inline.
pub type InboundEventHandler = Arc<dyn Fn(InboundEvent) + Send + Sync>;

/// Structured transport/protocol errors produced by [`AcpConnection`].
#[derive(Debug, Clone, Error)]
pub enum ConnectionError {
    #[error("ACP JSON-RPC error ({}): {}", .0.code, .0.message)]
    Rpc(JsonRpcError),

    #[error("ACP request `{method}` timed out after {}ms", timeout.as_millis())]
    Timeout { method: String, timeout: Duration },

    #[error("ACP message exceeds hard size limit ({bytes_seen} > {limit} bytes)")]
    MessageTooLarge { bytes_seen: usize, limit: usize },

    #[error("ACP connection closed: {reason}")]
    Closed { reason: String },

    #[error("ACP protocol error: {message}")]
    Protocol { message: String },

    #[error("ACP process I/O error: {message}")]
    Io { message: String },
}

impl ConnectionError {
    /// Returns the JSON-RPC numeric error code if this error is an RPC error response.
    #[must_use]
    pub const fn rpc_code(&self) -> Option<i64> {
        match self {
            Self::Rpc(err) => Some(err.code),
            _ => None,
        }
    }

    /// Converts this connection error into the canonical [`AgentError`], preserving ACP `-32000`
    /// (authentication required) and `-32002` (session not found) semantics.
    #[must_use]
    pub fn into_agent_error(self, native_session_id: Option<String>) -> AgentError {
        match self {
            Self::Rpc(err) if err.code == ACP_AUTH_REQUIRED => AgentError::AuthRequired {
                message: err.message,
            },
            Self::Rpc(err) if err.code == ACP_RESOURCE_NOT_FOUND => AgentError::SessionNotFound {
                native_session_id,
                message: err.message,
            },
            Self::Rpc(err) => AgentError::Protocol {
                code: Some(err.code),
                message: err.message,
            },
            Self::Timeout { method, timeout } => AgentError::Timeout {
                message: format!(
                    "ACP request `{method}` timed out after {}ms",
                    timeout.as_millis()
                ),
            },
            Self::MessageTooLarge { bytes_seen, limit } => AgentError::Protocol {
                code: None,
                message: format!(
                    "ACP message exceeds hard size limit ({bytes_seen} > {limit} bytes)"
                ),
            },
            Self::Closed { reason } | Self::Io { message: reason } => {
                AgentError::Process { message: reason }
            }
            Self::Protocol { message } => AgentError::Protocol {
                code: None,
                message,
            },
        }
    }
}

/// Parameters required to spawn an ACP subprocess and attach a JSON-RPC 2.0 NDJSON connection.
#[derive(Debug, Clone)]
pub struct AcpSpawnConfig {
    pub agent_id: String,
    pub session_id: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub effective_path: Option<OsString>,
    pub profile_dir: Option<PathBuf>,
    pub max_message_bytes: usize,
    pub terminate_grace: Duration,
}

impl AcpSpawnConfig {
    /// Returns the effective message size limit, falling back to [`DEFAULT_MAX_MESSAGE_BYTES`].
    #[must_use]
    pub fn effective_max_message_bytes(&self) -> usize {
        if self.max_message_bytes == 0 {
            DEFAULT_MAX_MESSAGE_BYTES
        } else {
            self.max_message_bytes
        }
    }
}

type PendingMap = HashMap<JsonRpcId, oneshot::Sender<Result<Value, ConnectionError>>>;

struct ConnectionInner {
    agent_id: String,
    max_message_bytes: usize,
    terminate_grace: Duration,
    next_id: AtomicU64,
    alive: AtomicBool,
    writer_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    pending: Mutex<PendingMap>,
    stderr_tail: Mutex<VecDeque<String>>,
    terminal_error: Mutex<Option<ConnectionError>>,
    child: AsyncMutex<Option<Child>>,
    tracked_process: Mutex<Option<TrackedProcessRecord>>,
    process_registry: Option<ProcessTreeRegistry>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

/// Live bidirectional JSON-RPC 2.0 NDJSON stdio connection to an ACP subprocess.
#[derive(Clone)]
pub struct AcpConnection {
    inner: Arc<ConnectionInner>,
}

impl fmt::Debug for AcpConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpConnection")
            .field("agent_id", &self.inner.agent_id)
            .field("alive", &self.is_alive())
            .field("pid", &self.pid())
            .finish()
    }
}

impl AcpConnection {
    /// Spawns the configured ACP subprocess in an isolated process group, registers it with
    /// `ProcessTreeRegistry` (when `profile_dir` is set), and starts concurrent stdout/stdin/stderr
    /// NDJSON loops.
    pub fn spawn(
        config: AcpSpawnConfig,
        inbound_handler: InboundEventHandler,
    ) -> Result<Self, AgentError> {
        let max_message_bytes = config.effective_max_message_bytes();
        let terminate_grace = if config.terminate_grace.is_zero() {
            DEFAULT_TERMINATE_GRACE
        } else {
            config.terminate_grace
        };

        let raw_args: Vec<OsString> = config.args.iter().map(OsString::from).collect();
        let resolved_cmd = resolve_windows_shim_command(&config.program, &raw_args);

        let mut cmd = Command::new(&resolved_cmd.program);
        cmd.args(&resolved_cmd.args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_isolated_command(&mut cmd);

        if let Some(ref path) = config.effective_path {
            cmd.env("PATH", path);
        }
        for k in &config.env_remove {
            cmd.env_remove(k);
        }
        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|err| AgentError::Process {
            message: format!(
                "failed to spawn ACP process `{}`: {err}",
                config.program.display()
            ),
        })?;

        let pid = child.id();
        let process_registry = config.profile_dir.as_ref().map(ProcessTreeRegistry::new);
        let tracked_process = pid.and_then(|child_pid| {
            capture_process_record(
                child_pid,
                Some(config.program.to_string_lossy().into_owned()),
                Some(config.agent_id.clone()),
                Some(config.session_id.clone()),
                None,
            )
        });
        if let (Some(registry), Some(record)) = (&process_registry, &tracked_process)
            && let Err(err) = registry.register_process(record.clone())
        {
            warn!(
                pid = record.pid,
                error = %err,
                "failed to register ACP child process in agent-processes.json"
            );
        }

        let stdin = child.stdin.take().ok_or_else(|| AgentError::Process {
            message: "ACP child process did not expose stdin pipe".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| AgentError::Process {
            message: "ACP child process did not expose stdout pipe".to_owned(),
        })?;
        let stderr = child.stderr.take().ok_or_else(|| AgentError::Process {
            message: "ACP child process did not expose stderr pipe".to_owned(),
        })?;

        let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(WRITER_QUEUE_CAPACITY);

        let inner = Arc::new(ConnectionInner {
            agent_id: config.agent_id,
            max_message_bytes,
            terminate_grace,
            next_id: AtomicU64::new(1),
            alive: AtomicBool::new(true),
            writer_tx: Mutex::new(Some(writer_tx)),
            pending: Mutex::new(HashMap::new()),
            stderr_tail: Mutex::new(VecDeque::new()),
            terminal_error: Mutex::new(None),
            child: AsyncMutex::new(Some(child)),
            tracked_process: Mutex::new(tracked_process),
            process_registry,
            tasks: Mutex::new(Vec::new()),
        });

        // 1. Writer task: serializes NDJSON lines to child stdin.
        let writer_inner = Arc::clone(&inner);
        let writer_handle = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(frame) = writer_rx.recv().await {
                if let Err(err) = stdin.write_all(&frame).await {
                    let conn_err = ConnectionError::Io {
                        message: format!("failed to write to ACP stdin: {err}"),
                    };
                    fail_connection(&writer_inner, conn_err);
                    break;
                }
                if let Err(err) = stdin.flush().await {
                    let conn_err = ConnectionError::Io {
                        message: format!("failed to flush ACP stdin: {err}"),
                    };
                    fail_connection(&writer_inner, conn_err);
                    break;
                }
            }
            if let Err(err) = stdin.shutdown().await {
                debug!(error = %err, "ACP stdin shutdown returned error");
            }
        });

        // 2. Stderr collector task: logs every line structurally and keeps diagnostic tail.
        let stderr_inner = Arc::clone(&inner);
        let stderr_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            loop {
                match read_bounded_line(&mut reader, MAX_STDERR_LINE_BYTES).await {
                    Ok(BoundedLineOutcome::Line(bytes)) => {
                        let text = String::from_utf8_lossy(&bytes).trim_end().to_owned();
                        if text.is_empty() {
                            continue;
                        }
                        debug!(
                            agent_id = %stderr_inner.agent_id,
                            pid = ?pid,
                            stderr = %text,
                            "ACP agent stderr"
                        );
                        let mut tail = stderr_inner
                            .stderr_tail
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if tail.len() >= MAX_RETAINED_STDERR_LINES {
                            let _ = tail.pop_front();
                        }
                        tail.push_back(text);
                    }
                    Ok(BoundedLineOutcome::TooLarge { bytes_seen, limit }) => {
                        warn!(
                            agent_id = %stderr_inner.agent_id,
                            pid = ?pid,
                            bytes_seen,
                            limit,
                            "ACP agent emitted oversized stderr line; discarding remainder"
                        );
                        if discard_until_newline(&mut reader).await.is_err() {
                            break;
                        }
                    }
                    Ok(BoundedLineOutcome::Eof) => break,
                    Err(err) => {
                        debug!(
                            agent_id = %stderr_inner.agent_id,
                            pid = ?pid,
                            error = %err,
                            "ACP stderr reader terminated"
                        );
                        break;
                    }
                }
            }
        });

        // 3. Stdout NDJSON reader task: strictly bounded to `max_message_bytes` (anti-OOM).
        let reader_inner = Arc::clone(&inner);
        let reader_handle = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, reader_inner.max_message_bytes).await {
                    Ok(BoundedLineOutcome::Line(bytes)) => {
                        if bytes.iter().all(u8::is_ascii_whitespace) {
                            continue;
                        }
                        let raw_msg: Value = match serde_json::from_slice(&bytes) {
                            Ok(val) => val,
                            Err(err) => {
                                warn!(
                                    agent_id = %reader_inner.agent_id,
                                    error = %err,
                                    "ignoring malformed non-JSON line on ACP stdout"
                                );
                                continue;
                            }
                        };
                        dispatch_inbound_value(&reader_inner, raw_msg, &inbound_handler);
                    }
                    Ok(BoundedLineOutcome::TooLarge { bytes_seen, limit }) => {
                        warn!(
                            agent_id = %reader_inner.agent_id,
                            pid = ?pid,
                            bytes_seen,
                            limit,
                            "ACP stdout message exceeded hard byte cap; terminating connection"
                        );
                        let err = ConnectionError::MessageTooLarge { bytes_seen, limit };
                        record_terminal_error(&reader_inner, err.clone());
                        reader_inner.alive.store(false, Ordering::Release);
                        close_inner_writer(&reader_inner);
                        terminate_inner_process(&reader_inner).await;
                        fail_connection(&reader_inner, err);
                        break;
                    }
                    Ok(BoundedLineOutcome::Eof) => {
                        let tail = recent_stderr_summary(&reader_inner);
                        let reason = if tail.is_empty() {
                            "ACP subprocess closed stdout (EOF)".to_owned()
                        } else {
                            format!("ACP subprocess closed stdout (EOF); stderr: {tail}")
                        };
                        let err = ConnectionError::Closed { reason };
                        record_terminal_error(&reader_inner, err.clone());
                        reader_inner.alive.store(false, Ordering::Release);
                        close_inner_writer(&reader_inner);
                        terminate_inner_process(&reader_inner).await;
                        fail_connection(&reader_inner, err);
                        break;
                    }
                    Err(err) => {
                        let conn_err = ConnectionError::Io {
                            message: format!("failed reading ACP stdout: {err}"),
                        };
                        record_terminal_error(&reader_inner, conn_err.clone());
                        reader_inner.alive.store(false, Ordering::Release);
                        close_inner_writer(&reader_inner);
                        terminate_inner_process(&reader_inner).await;
                        fail_connection(&reader_inner, conn_err);
                        break;
                    }
                }
            }
        });

        {
            let mut tasks = inner
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tasks.push(writer_handle);
            tasks.push(stderr_handle);
            tasks.push(reader_handle);
        }

        Ok(Self { inner })
    }

    /// Returns `true` if the connection has not encountered EOF, fatal error, or termination.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.inner.alive.load(Ordering::Acquire)
    }

    /// Returns the OS PID of the spawned ACP subprocess, if captured.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        let guard = self
            .inner
            .tracked_process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.as_ref().map(|r| r.pid)
    }

    /// Returns the most recently collected `stderr` lines from the subprocess.
    #[must_use]
    pub fn stderr_tail(&self) -> Vec<String> {
        let guard = self
            .inner
            .stderr_tail
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.iter().cloned().collect()
    }

    /// Sends a JSON-RPC 2.0 request and awaits its response (with an optional timeout).
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, ConnectionError> {
        if !self.is_alive() {
            return Err(self.closed_error());
        }

        let id = JsonRpcId::Uint(self.inner.next_id.fetch_add(1, Ordering::AcqRel));
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let frame = encode_ndjson_frame(&payload, self.inner.max_message_bytes)?;

        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !self.is_alive() {
                return Err(self.closed_error());
            }
            pending.insert(id.clone(), tx);
        }

        if let Err(err) = self.enqueue_frame(frame).await {
            let mut pending = self
                .inner
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.remove(&id);
            return Err(err);
        }

        let response = match timeout {
            Some(dur) => match tokio::time::timeout(dur, rx).await {
                Ok(res) => res,
                Err(_) => {
                    let mut pending = self
                        .inner
                        .pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    pending.remove(&id);
                    return Err(ConnectionError::Timeout {
                        method: method.to_owned(),
                        timeout: dur,
                    });
                }
            },
            None => rx.await,
        };

        match response {
            Ok(result) => result,
            Err(_) => Err(self.closed_error()),
        }
    }

    /// Sends a JSON-RPC 2.0 notification (no `id`, no response expected).
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), ConnectionError> {
        if !self.is_alive() {
            return Err(self.closed_error());
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let frame = encode_ndjson_frame(&payload, self.inner.max_message_bytes)?;
        self.enqueue_frame(frame).await
    }

    /// Sends a JSON-RPC 2.0 success response for an Agent-initiated request.
    pub async fn respond_result(
        &self,
        id: JsonRpcId,
        result: Value,
    ) -> Result<(), ConnectionError> {
        if !self.is_alive() {
            return Err(self.closed_error());
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        let frame = encode_ndjson_frame(&payload, self.inner.max_message_bytes)?;
        self.enqueue_frame(frame).await
    }

    /// Sends a JSON-RPC 2.0 error response for an Agent-initiated request.
    pub async fn respond_error(
        &self,
        id: JsonRpcId,
        code: i64,
        message: impl Into<String>,
        data: Option<Value>,
    ) -> Result<(), ConnectionError> {
        if !self.is_alive() {
            return Err(self.closed_error());
        }
        let mut err_obj = json!({
            "code": code,
            "message": message.into(),
        });
        if let Some(extra) = data
            && let Some(map) = err_obj.as_object_mut()
        {
            map.insert("data".to_owned(), extra);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": err_obj,
        });
        let frame = encode_ndjson_frame(&payload, self.inner.max_message_bytes)?;
        self.enqueue_frame(frame).await
    }

    /// Closes `stdin`, waits briefly for clean process exit, and escalates to `process_tree`
    /// termination if the subprocess is still alive.
    pub async fn close_gracefully(&self) {
        self.close_writer();
        let exited = {
            let mut child_guard = self.inner.child.lock().await;
            if let Some(child) = child_guard.as_mut() {
                tokio::time::timeout(STDIN_EOF_EXIT_GRACE, child.wait())
                    .await
                    .is_ok()
            } else {
                true
            }
        };
        if !exited {
            self.force_terminate().await;
        } else {
            fail_connection(
                &self.inner,
                ConnectionError::Closed {
                    reason: "ACP session closed".to_owned(),
                },
            );
            unregister_if_tracked(&self.inner);
            self.abort_background_tasks();
        }
    }

    /// Immediately terminates the entire ACP subprocess tree (`SIGTERM -> grace -> SIGKILL` on
    /// Unix; `taskkill /T /F /PID` on Windows), unregisters it from `agent-processes.json`, and
    /// fails any pending RPC requests.
    pub async fn force_terminate(&self) {
        fail_connection(
            &self.inner,
            ConnectionError::Closed {
                reason: "ACP process tree terminated".to_owned(),
            },
        );
        self.close_writer();
        terminate_inner_process(&self.inner).await;
        self.abort_background_tasks();
    }

    async fn enqueue_frame(&self, frame: Vec<u8>) -> Result<(), ConnectionError> {
        let sender = {
            let guard = self
                .inner
                .writer_tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };
        let Some(tx) = sender else {
            return Err(self.closed_error());
        };
        tx.send(frame).await.map_err(|_| self.closed_error())
    }

    fn close_writer(&self) {
        let mut guard = self
            .inner
            .writer_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = guard.take();
    }

    fn abort_background_tasks(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut guard = self
                .inner
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            handle.abort();
        }
    }

    fn closed_error(&self) -> ConnectionError {
        let guard = self
            .inner
            .terminal_error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone().unwrap_or_else(|| ConnectionError::Closed {
            reason: "ACP connection is closed".to_owned(),
        })
    }
}

fn dispatch_inbound_value(
    inner: &Arc<ConnectionInner>,
    value: Value,
    inbound_handler: &InboundEventHandler,
) {
    let Some(obj) = value.as_object() else {
        debug!(agent_id = %inner.agent_id, "ignoring non-object JSON value on ACP stdout");
        return;
    };

    let has_method = obj.get("method").and_then(Value::as_str).is_some();
    let has_id = obj.get("id").is_some_and(|v| !v.is_null());

    if has_method && has_id {
        // Agent -> Host JSON-RPC request.
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return;
        };
        let Some(id_val) = obj.get("id") else {
            return;
        };
        let Ok(id) = serde_json::from_value::<JsonRpcId>(id_val.clone()) else {
            debug!(agent_id = %inner.agent_id, method, "ignoring ACP request with unsupported id type");
            return;
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        inbound_handler(InboundEvent::Request(InboundRequest {
            id,
            method: method.to_owned(),
            params,
        }));
    } else if has_method {
        // Agent -> Host JSON-RPC notification.
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return;
        };
        let params = obj.get("params").cloned().unwrap_or(Value::Null);
        inbound_handler(InboundEvent::Notification(InboundNotification {
            method: method.to_owned(),
            params,
        }));
    } else if has_id {
        // Response to a pending Host -> Agent request.
        let Some(id_val) = obj.get("id") else {
            return;
        };
        let Ok(id) = serde_json::from_value::<JsonRpcId>(id_val.clone()) else {
            debug!(agent_id = %inner.agent_id, "ignoring ACP response with unsupported id type");
            return;
        };
        let waiter = {
            let mut pending = inner
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.remove(&id)
        };
        let Some(tx) = waiter else {
            debug!(agent_id = %inner.agent_id, id = %id, "received ACP response for unknown or timed-out request");
            return;
        };
        let outcome = if let Some(err_val) = obj.get("error") {
            match serde_json::from_value::<JsonRpcError>(err_val.clone()) {
                Ok(rpc_err) => Err(ConnectionError::Rpc(rpc_err)),
                Err(parse_err) => Err(ConnectionError::Protocol {
                    message: format!("malformed JSON-RPC error object: {parse_err}"),
                }),
            }
        } else {
            Ok(obj.get("result").cloned().unwrap_or(Value::Null))
        };
        if tx.send(outcome).is_err() {
            debug!(agent_id = %inner.agent_id, "ACP response waiter dropped before delivery");
        }
    } else {
        debug!(agent_id = %inner.agent_id, "ignoring unrecognized JSON-RPC frame without method or id");
    }
}

fn record_terminal_error(inner: &Arc<ConnectionInner>, error: ConnectionError) {
    let mut term = inner
        .terminal_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if term.is_none() {
        *term = Some(error);
    }
}

fn close_inner_writer(inner: &Arc<ConnectionInner>) {
    let mut guard = inner
        .writer_tx
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let _ = guard.take();
}

fn fail_connection(inner: &Arc<ConnectionInner>, error: ConnectionError) {
    record_terminal_error(inner, error.clone());
    inner.alive.store(false, Ordering::Release);
    let drained: Vec<oneshot::Sender<Result<Value, ConnectionError>>> = {
        let mut pending = inner
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        pending.drain().map(|(_, tx)| tx).collect()
    };
    for tx in drained {
        if tx.send(Err(error.clone())).is_err() {
            debug!(agent_id = %inner.agent_id, "ACP pending waiter already dropped on fail");
        }
    }
}

async fn terminate_inner_process(inner: &Arc<ConnectionInner>) {
    let record = {
        let guard = inner
            .tracked_process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    };

    if let Some(rec) = record
        && let Err(err) = terminate_process_tree(
            rec.pid,
            rec.start_time_secs,
            rec.pgid,
            inner.terminate_grace,
        )
        .await
    {
        debug!(
            pid = rec.pid,
            error = %err,
            "terminate_process_tree returned error for ACP subprocess"
        );
    }

    // Reap the Tokio child handle so no zombie process lingers.
    let mut child_guard = inner.child.lock().await;
    if let Some(mut child) = child_guard.take() {
        if let Err(err) = child.start_kill() {
            debug!(error = %err, "best-effort ACP child.start_kill returned error");
        }
        if tokio::time::timeout(Duration::from_secs(1), child.wait())
            .await
            .is_err()
        {
            debug!("timed out reaping ACP child handle after termination");
        }
    }

    unregister_if_tracked(inner);
}

fn unregister_if_tracked(inner: &Arc<ConnectionInner>) {
    let record = {
        let mut guard = inner
            .tracked_process
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take()
    };
    if let (Some(registry), Some(rec)) = (&inner.process_registry, record)
        && let Err(err) = registry.unregister_process(rec.pid, rec.start_time_secs)
    {
        debug!(
            pid = rec.pid,
            error = %err,
            "best-effort ACP process unregister failed"
        );
    }
}

fn recent_stderr_summary(inner: &ConnectionInner) -> String {
    let guard = inner
        .stderr_tail
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let lines: Vec<&str> = guard.iter().map(String::as_str).collect();
    lines.join(" | ")
}

fn encode_ndjson_frame(
    payload: &Value,
    max_message_bytes: usize,
) -> Result<Vec<u8>, ConnectionError> {
    let mut bytes = serde_json::to_vec(payload).map_err(|err| ConnectionError::Protocol {
        message: format!("failed to serialize ACP JSON-RPC payload: {err}"),
    })?;
    if bytes.len() > max_message_bytes {
        return Err(ConnectionError::MessageTooLarge {
            bytes_seen: bytes.len(),
            limit: max_message_bytes,
        });
    }
    bytes.push(b'\n');
    Ok(bytes)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BoundedLineOutcome {
    Line(Vec<u8>),
    Eof,
    TooLarge { bytes_seen: usize, limit: usize },
}

/// Incrementally reads one `\n` / `\r\n`-delimited line from `reader` while strictly refusing to
/// buffer more than `limit` payload bytes (preventing OOM on malicious/runaway child output).
pub(crate) async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    limit: usize,
) -> io::Result<BoundedLineOutcome> {
    let mut line = Vec::new();
    let mut pending_cr = false;

    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if pending_cr {
                if line.len() >= limit {
                    return Ok(BoundedLineOutcome::TooLarge {
                        bytes_seen: line.len().saturating_add(1),
                        limit,
                    });
                }
                line.push(b'\r');
            }
            if line.is_empty() {
                return Ok(BoundedLineOutcome::Eof);
            }
            return Ok(BoundedLineOutcome::Line(line));
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            if newline_pos == 0 {
                // `pending_cr` + `\n` across a buffer boundary is a `\r\n` terminator, not payload.
                reader.consume(1);
                return Ok(BoundedLineOutcome::Line(line));
            }

            if pending_cr {
                if line.len() >= limit {
                    reader.consume(newline_pos + 1);
                    return Ok(BoundedLineOutcome::TooLarge {
                        bytes_seen: line.len().saturating_add(1),
                        limit,
                    });
                }
                line.push(b'\r');
            }

            let segment = &available[..newline_pos];
            let effective = segment.strip_suffix(b"\r").unwrap_or(segment);
            let total_len = line.len().saturating_add(effective.len());
            if total_len > limit {
                reader.consume(newline_pos + 1);
                return Ok(BoundedLineOutcome::TooLarge {
                    bytes_seen: total_len,
                    limit,
                });
            }
            line.extend_from_slice(effective);
            reader.consume(newline_pos + 1);
            return Ok(BoundedLineOutcome::Line(line));
        }

        let available_len = available.len();
        if pending_cr {
            if line.len() >= limit {
                reader.consume(available_len);
                return Ok(BoundedLineOutcome::TooLarge {
                    bytes_seen: line.len().saturating_add(1),
                    limit,
                });
            }
            line.push(b'\r');
        }

        let (body, ends_with_cr) = match available.strip_suffix(b"\r") {
            Some(prefix) => (prefix, true),
            None => (available, false),
        };
        let total_len = line.len().saturating_add(body.len());
        if total_len > limit {
            reader.consume(available_len);
            return Ok(BoundedLineOutcome::TooLarge {
                bytes_seen: total_len,
                limit,
            });
        }
        line.extend_from_slice(body);
        pending_cr = ends_with_cr;
        reader.consume(available_len);
    }
}

async fn discard_until_newline<R: AsyncBufRead + Unpin>(reader: &mut R) -> io::Result<()> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            reader.consume(pos + 1);
            return Ok(());
        }
        let len = available.len();
        reader.consume(len);
    }
}
