//! Local `host.sock` (POSIX Unix Domain Socket) / Windows Named Pipe NDJSON control channel.
//!
//! Provides both [`AdminSocketServer`] (listener + bounded NDJSON request framing + graceful stop
//! signaling) and [`AdminSocketClient`] (reusable async caller for `pigcode` CLI subcommands and
//! `host.lock` liveness probing), implementing all 12 canonical local admin methods and all 6
//! [`AdminErrorCode`] responses (RFC 02 §1.3 & §6).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::admin::{
    ADMIN_MAX_LINE_BYTES, AdminError, AdminErrorCode, AdminRequest, AdminResponse, HostStopParams,
    HostStopResult, admin_methods,
};
use pigcode_protocol::methods::{
    DevicesListResult, DevicesRevokeParams, DevicesRevokeResult, HostSetNameParams,
    HostSetNameResult, HostStatusResult, PairingCancelParams, PairingCancelResult,
    PairingConfirmParams, PairingConfirmResult, PairingStartParams, PairingStartResult,
    PairingViewResult, RelayClearResult, RelayTestAndSaveParams, RelayTestAndSaveResult,
    RelayViewResult,
};
use pigcode_protocol::relay::RelayHostLifecycleState;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;
#[cfg(windows)]
use tokio::time::Instant;
use tokio::time::timeout;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::config::{AdminSocketEndpoint, ConfigError, resolve_admin_socket_endpoint};
use crate::lock::read_lock_record;
use crate::storage::StorageHandle;
use crate::transport::{
    DeviceStoreError, PairingManagerError, RelayClientError, TransportError, TransportService,
};

#[cfg(windows)]
use crate::config::windows_named_pipe_name;
#[cfg(unix)]
use crate::config::{
    PRIVATE_FILE_MODE, prepare_and_validate_unix_socket_dir, resolve_unix_socket_path,
};
#[cfg(unix)]
use pigcode_protocol::admin::UNIX_SOCK_MAX_PATH_BYTES;

/// Default per-call timeout used by [`AdminSocketClient`] (accommodating `relay.testAndSave` probes).
pub const DEFAULT_ADMIN_CLIENT_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum number of concurrent client connections accepted by [`AdminSocketServer`].
pub const DEFAULT_MAX_ADMIN_CONNECTIONS: usize = 64;

/// Maximum time [`AdminSocketServer::shutdown`] waits for in-flight connection tasks to settle.
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Short probe timeout when inspecting whether an existing Unix socket file belongs to a live host.
#[cfg(unix)]
const STALE_SOCKET_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);

/// Boxed future returned by [`AdminRequestHandler::handle`].
pub type AdminBoxFuture<'a, T> = Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Graceful shutdown request triggered by `host.stop` over the local admin control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostStopSignal {
    pub reason: RelayHostLifecycleState,
}

/// Dispatch result returned by an [`AdminRequestHandler`].
#[derive(Debug, Clone, PartialEq)]
pub struct AdminDispatchOutcome {
    pub response: AdminResponse,
    /// When present, [`AdminSocketServer`] flushes `response` to the caller FIRST, then broadcasts
    /// the [`HostStopSignal`] to `HostRuntime` and gracefully closes the connection.
    pub stop_signal: Option<HostStopSignal>,
}

impl AdminDispatchOutcome {
    /// Creates a normal reply without triggering host shutdown.
    #[must_use]
    pub fn reply(response: AdminResponse) -> Self {
        Self {
            response,
            stop_signal: None,
        }
    }

    /// Creates a reply that triggers graceful host shutdown immediately after flushing to the caller.
    #[must_use]
    pub fn reply_and_stop(response: AdminResponse, reason: RelayHostLifecycleState) -> Self {
        Self {
            response,
            stop_signal: Some(HostStopSignal { reason }),
        }
    }
}

/// Errors produced when binding or operating [`AdminSocketServer`].
#[derive(Debug, Error)]
pub enum AdminSocketError {
    #[error("failed to resolve admin socket endpoint: {0}")]
    Config(#[from] ConfigError),

    #[error("admin socket endpoint `{endpoint}` is already served by a live host instance")]
    SocketAlreadyInUse { endpoint: String },

    #[error("path `{path}` already exists and is not a Unix domain socket")]
    ExistingPathNotSocket { path: PathBuf },

    #[error("local admin socket is not supported on this target platform")]
    UnsupportedPlatform,

    #[error("admin socket I/O error ({context}): {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

/// Errors produced by [`AdminSocketClient`] when calling a local `host.sock` / Named Pipe server.
#[derive(Debug, Error)]
pub enum AdminClientError {
    #[error("failed to resolve admin socket endpoint: {0}")]
    Config(#[from] ConfigError),

    #[error("failed to connect to admin socket `{endpoint}`: {source}")]
    Connect {
        endpoint: String,
        #[source]
        source: io::Error,
    },

    #[error("admin socket call to `{endpoint}` timed out after {timeout:?}")]
    Timeout { endpoint: String, timeout: Duration },

    #[error("encoded admin request length {len} exceeds maximum {max} bytes")]
    RequestTooLarge { len: usize, max: usize },

    #[error("admin response line exceeded maximum {max} bytes")]
    ResponseTooLarge { max: usize },

    #[error("admin socket closed before a response line was received")]
    UnexpectedEof,

    #[error("admin response line was not valid UTF-8")]
    InvalidUtf8,

    #[error("failed to serialize admin request: {0}")]
    Serialize(#[source] serde_json::Error),

    #[error("failed to deserialize admin response: {0}")]
    Deserialize(#[source] serde_json::Error),

    #[error("admin RPC error ({:?}): {}", .0.code, .0.message)]
    Remote(AdminError),

    #[error("admin method `{method}` returned ok=true without a result payload")]
    MissingResult { method: String },

    #[error("local admin socket client is not supported on this target platform")]
    UnsupportedPlatform,

    #[error("admin socket I/O error: {0}")]
    Io(#[source] io::Error),
}

/// Async handler interface invoked by [`AdminSocketServer`] for validated [`AdminRequest`] frames.
pub trait AdminRequestHandler: Send + Sync + 'static {
    fn handle(&self, request: AdminRequest) -> AdminBoxFuture<'static, AdminDispatchOutcome>;
}

/// Production [`AdminRequestHandler`] serving all 12 canonical local admin control methods
/// backed by [`TransportService`] and [`StorageHandle`].
#[derive(Clone)]
pub struct HostAdminHandler {
    transport: Arc<TransportService>,
    storage: StorageHandle,
    runtime: String,
}

impl fmt::Debug for HostAdminHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostAdminHandler")
            .field("host_id", &self.transport.host_id())
            .field("runtime", &self.runtime)
            .finish()
    }
}

impl HostAdminHandler {
    /// Creates a new local admin handler wired to the host's transport service and SQLite storage.
    #[must_use]
    pub fn new(
        transport: Arc<TransportService>,
        storage: StorageHandle,
        runtime: impl Into<String>,
    ) -> Self {
        Self {
            transport,
            storage,
            runtime: runtime.into(),
        }
    }

    /// Dispatches a validated [`AdminRequest`] against all 12 canonical control methods.
    pub async fn dispatch_request(&self, request: AdminRequest) -> AdminDispatchOutcome {
        let id = request.id;
        let params = request.params;

        match request.method.as_str() {
            admin_methods::HOST_STATUS => {
                let active_runs = match self.storage.count_active_runs().await {
                    Ok(count) => count,
                    Err(err) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InternalError,
                            format!("failed to query active runs: {err}"),
                        ));
                    }
                };
                let pending_requests = match self.storage.count_pending_requests().await {
                    Ok(count) => count,
                    Err(err) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InternalError,
                            format!("failed to query pending requests: {err}"),
                        ));
                    }
                };
                let (apns_enabled, apns_environments) = self.transport.negotiated_apns_info();
                let result = HostStatusResult {
                    host_id: self.transport.host_id(),
                    host_name: self.transport.host_name(),
                    device_id: None,
                    runtime: self.runtime.clone(),
                    protocol_version: PROTOCOL_VERSION,
                    active_runs,
                    pending_requests,
                    apns_enabled,
                    apns_environments,
                    remote_terminal_enabled: true,
                };
                AdminDispatchOutcome::reply(ok_typed_response(id, &result))
            }

            admin_methods::HOST_SET_NAME => {
                let parsed: HostSetNameParams = match parse_required_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                match self.transport.set_host_name(parsed) {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            admin_methods::HOST_STOP => {
                let parsed: HostStopParams = match parse_optional_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                let reason = parsed.reason.unwrap_or(RelayHostLifecycleState::Exited);
                let result = HostStopResult { stopping: true };
                AdminDispatchOutcome::reply_and_stop(ok_typed_response(id, &result), reason)
            }

            admin_methods::RELAY_VIEW => {
                let result = self.transport.relay_view();
                AdminDispatchOutcome::reply(ok_typed_response(id, &result))
            }

            admin_methods::RELAY_TEST_AND_SAVE => {
                let parsed: RelayTestAndSaveParams = match parse_required_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                match self.transport.relay_test_and_save(parsed).await {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            admin_methods::RELAY_CLEAR => match self.transport.relay_clear().await {
                Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
            },

            admin_methods::PAIRING_VIEW => {
                let result = self.transport.pairing_view();
                AdminDispatchOutcome::reply(ok_typed_response(id, &result))
            }

            admin_methods::PAIRING_START => {
                let parsed: PairingStartParams = match parse_required_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                match self.transport.pairing_start(parsed) {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            admin_methods::PAIRING_CANCEL => {
                let parsed: PairingCancelParams = match parse_optional_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                match self.transport.pairing_cancel(parsed) {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            admin_methods::PAIRING_CONFIRM => {
                let parsed: PairingConfirmParams = match parse_required_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                match self.transport.pairing_confirm(parsed) {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            admin_methods::DEVICES_LIST => {
                let result = self.transport.devices_list();
                AdminDispatchOutcome::reply(ok_typed_response(id, &result))
            }

            admin_methods::DEVICES_REVOKE => {
                let parsed: DevicesRevokeParams = match parse_required_params(params) {
                    Ok(p) => p,
                    Err(msg) => {
                        return AdminDispatchOutcome::reply(AdminResponse::err(
                            Some(id),
                            AdminErrorCode::InvalidParams,
                            msg,
                        ));
                    }
                };
                if parsed.device_id.0.trim().is_empty() {
                    return AdminDispatchOutcome::reply(AdminResponse::err(
                        Some(id),
                        AdminErrorCode::InvalidParams,
                        "deviceId must not be empty",
                    ));
                }
                match self.transport.devices_revoke(parsed) {
                    Ok(result) => AdminDispatchOutcome::reply(ok_typed_response(id, &result)),
                    Err(err) => AdminDispatchOutcome::reply(transport_error_response(id, err)),
                }
            }

            unknown => AdminDispatchOutcome::reply(AdminResponse::err(
                Some(id),
                AdminErrorCode::MethodNotFound,
                format!("unknown admin method `{unknown}`"),
            )),
        }
    }
}

impl AdminRequestHandler for HostAdminHandler {
    fn handle(&self, request: AdminRequest) -> AdminBoxFuture<'static, AdminDispatchOutcome> {
        let this = self.clone();
        Box::pin(async move { this.dispatch_request(request).await })
    }
}

#[cfg(unix)]
#[derive(Debug, Clone)]
struct UnixSocketCleanup {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
impl UnixSocketCleanup {
    fn remove_if_owned(&self) {
        use std::os::unix::fs::MetadataExt;

        let Ok(meta) = std::fs::symlink_metadata(&self.path) else {
            return;
        };
        if meta.dev() != self.dev || meta.ino() != self.ino {
            return;
        }
        if let Err(err) = std::fs::remove_file(&self.path)
            && err.kind() != io::ErrorKind::NotFound
        {
            debug!(
                path = %self.path.display(),
                error = %err,
                "failed to remove admin Unix domain socket during cleanup"
            );
        }
    }
}

struct ServerShared {
    handler: Arc<dyn AdminRequestHandler>,
    stop_tx: watch::Sender<Option<HostStopSignal>>,
    conn_permits: Arc<Semaphore>,
}

/// Local NDJSON control server listening on a POSIX Unix Domain Socket (`0o600`, with `>96 B`
/// short-path fallback) or a Windows Named Pipe (`\\.\pipe\pigcode-host-<sha256[:16]>`).
pub struct AdminSocketServer {
    endpoint: AdminSocketEndpoint,
    stop_tx: watch::Sender<Option<HostStopSignal>>,
    shutdown_tx: watch::Sender<bool>,
    accept_task: Option<JoinHandle<()>>,
    conn_permits: Arc<Semaphore>,
    #[cfg(unix)]
    unix_cleanup: Option<UnixSocketCleanup>,
}

impl fmt::Debug for AdminSocketServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdminSocketServer")
            .field("endpoint", &self.endpoint)
            .field("stop_signal", &*self.stop_tx.borrow())
            .finish()
    }
}

impl AdminSocketServer {
    /// Resolves `<profile_dir>`'s local admin endpoint (including POSIX `>96 B` short-path
    /// fallback and `0o700` parent directory validation) and binds the server.
    pub async fn bind_profile_dir(
        profile_dir: &Path,
        handler: Arc<dyn AdminRequestHandler>,
    ) -> Result<Self, AdminSocketError> {
        let endpoint = resolve_admin_socket_endpoint(profile_dir)?;
        Self::bind_endpoint(endpoint, handler).await
    }

    /// Convenience constructor wiring [`HostAdminHandler`] directly for `HostRuntime`.
    pub async fn bind_profile_dir_for_host(
        profile_dir: &Path,
        transport: Arc<TransportService>,
        storage: StorageHandle,
        runtime: impl Into<String>,
    ) -> Result<Self, AdminSocketError> {
        let handler = Arc::new(HostAdminHandler::new(transport, storage, runtime));
        Self::bind_profile_dir(profile_dir, handler).await
    }

    /// Binds [`AdminSocketServer`] on an explicit [`AdminSocketEndpoint`].
    pub async fn bind_endpoint(
        endpoint: AdminSocketEndpoint,
        handler: Arc<dyn AdminRequestHandler>,
    ) -> Result<Self, AdminSocketError> {
        let (stop_tx, _stop_rx) = watch::channel(None);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let conn_permits = Arc::new(Semaphore::new(DEFAULT_MAX_ADMIN_CONNECTIONS));
        let shared = Arc::new(ServerShared {
            handler,
            stop_tx: stop_tx.clone(),
            conn_permits: Arc::clone(&conn_permits),
        });

        #[cfg(unix)]
        {
            let AdminSocketEndpoint::Unix {
                path,
                used_fallback,
            } = &endpoint
            else {
                return Err(AdminSocketError::UnsupportedPlatform);
            };
            let (listener, cleanup) = bind_unix_listener(path, *used_fallback).await?;
            let accept_task = tokio::spawn(run_unix_accept_loop(listener, shared, shutdown_rx));
            Ok(Self {
                endpoint,
                stop_tx,
                shutdown_tx,
                accept_task: Some(accept_task),
                conn_permits,
                unix_cleanup: Some(cleanup),
            })
        }

        #[cfg(windows)]
        {
            let AdminSocketEndpoint::WindowsNamedPipe(pipe_name) = &endpoint else {
                return Err(AdminSocketError::UnsupportedPlatform);
            };
            let initial_server = bind_windows_named_pipe(pipe_name)?;
            let accept_task = tokio::spawn(run_windows_accept_loop(
                pipe_name.clone(),
                initial_server,
                shared,
                shutdown_rx,
            ));
            Ok(Self {
                endpoint,
                stop_tx,
                shutdown_tx,
                accept_task: Some(accept_task),
                conn_permits,
            })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (
                endpoint,
                shared,
                shutdown_rx,
                stop_tx,
                shutdown_tx,
                conn_permits,
            );
            Err(AdminSocketError::UnsupportedPlatform)
        }
    }

    /// Returns the bound [`AdminSocketEndpoint`].
    #[must_use]
    pub fn endpoint(&self) -> &AdminSocketEndpoint {
        &self.endpoint
    }

    /// Returns the UTF-8 `socketPath` string suitable for recording in `host.lock`.
    pub fn socket_path(&self) -> Result<String, ConfigError> {
        self.endpoint.to_lock_socket_path()
    }

    /// Subscribes to graceful shutdown signals triggered by `host.stop`.
    #[must_use]
    pub fn subscribe_stop(&self) -> watch::Receiver<Option<HostStopSignal>> {
        self.stop_tx.subscribe()
    }

    /// Returns the current [`HostStopSignal`] if `host.stop` has already been invoked.
    #[must_use]
    pub fn stop_signal(&self) -> Option<HostStopSignal> {
        *self.stop_tx.borrow()
    }

    /// Waits until a client invokes `host.stop` and returns the received [`HostStopSignal`].
    pub async fn wait_for_stop(&self) -> HostStopSignal {
        let mut rx = self.subscribe_stop();
        loop {
            if let Some(signal) = *rx.borrow() {
                return signal;
            }
            if rx.changed().await.is_err() {
                return HostStopSignal {
                    reason: RelayHostLifecycleState::Exited,
                };
            }
        }
    }

    /// Gracefully stops accepting new connections, drains active admin requests (bounded),
    /// and removes the Unix socket file if still owned by this instance.
    pub async fn shutdown(mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.accept_task.take()
            && let Err(err) = handle.await
        {
            debug!(error = %err, "admin socket accept task join returned error");
        }

        // Wait briefly for in-flight connection handlers to finish flushing responses.
        let permits_result = timeout(
            SHUTDOWN_DRAIN_TIMEOUT,
            self.conn_permits
                .acquire_many(DEFAULT_MAX_ADMIN_CONNECTIONS as u32),
        )
        .await;
        if permits_result.is_err() {
            debug!("timed out waiting for in-flight admin socket connections to drain");
        }

        #[cfg(unix)]
        if let Some(cleanup) = self.unix_cleanup.take() {
            cleanup.remove_if_owned();
        }
    }
}

impl Drop for AdminSocketServer {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.accept_task.take() {
            handle.abort();
        }
        #[cfg(unix)]
        if let Some(cleanup) = self.unix_cleanup.take() {
            cleanup.remove_if_owned();
        }
    }
}

/// Reusable async NDJSON client for invoking local `host.sock` / Windows Named Pipe methods
/// (used by Wave 4b `pigcode` CLI subcommands and integration tests).
#[derive(Debug, Clone)]
pub struct AdminSocketClient {
    endpoint: AdminSocketEndpoint,
    timeout: Duration,
}

impl AdminSocketClient {
    /// Targets an explicit [`AdminSocketEndpoint`].
    #[must_use]
    pub fn from_endpoint(endpoint: AdminSocketEndpoint) -> Self {
        Self {
            endpoint,
            timeout: DEFAULT_ADMIN_CLIENT_TIMEOUT,
        }
    }

    /// Targets a raw `socketPath` string (for example, `HostLockRecord::socket_path`).
    #[must_use]
    pub fn from_socket_path(socket_path: impl Into<String>) -> Self {
        let raw = socket_path.into();
        #[cfg(windows)]
        let endpoint = AdminSocketEndpoint::WindowsNamedPipe(raw);
        #[cfg(not(windows))]
        let endpoint = AdminSocketEndpoint::Unix {
            path: PathBuf::from(raw),
            used_fallback: false,
        };
        Self::from_endpoint(endpoint)
    }

    /// Resolves the admin endpoint for `profile_dir` WITHOUT creating missing directories:
    /// prefers `<profile_dir>/host.lock`'s `socketPath` when present, otherwise derives the
    /// deterministic platform socket path (including POSIX `>96 B` short-path fallback).
    pub fn for_profile_dir(profile_dir: &Path) -> Result<Self, AdminClientError> {
        if let Ok(Some(record)) = read_lock_record(profile_dir) {
            let trimmed = record.socket_path.trim();
            if !trimmed.is_empty() {
                return Ok(Self::from_socket_path(trimmed.to_owned()));
            }
        }

        #[cfg(unix)]
        {
            let resolved = resolve_unix_socket_path(profile_dir)?;
            Ok(Self::from_endpoint(AdminSocketEndpoint::Unix {
                path: resolved.path,
                used_fallback: resolved.used_fallback,
            }))
        }

        #[cfg(windows)]
        {
            Ok(Self::from_endpoint(AdminSocketEndpoint::WindowsNamedPipe(
                windows_named_pipe_name(profile_dir),
            )))
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = profile_dir;
            Err(AdminClientError::UnsupportedPlatform)
        }
    }

    /// Overrides the per-call connect + round-trip timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Returns the target [`AdminSocketEndpoint`].
    #[must_use]
    pub fn endpoint(&self) -> &AdminSocketEndpoint {
        &self.endpoint
    }

    /// Sends one raw [`AdminRequest`] NDJSON line and returns the decoded [`AdminResponse`].
    pub async fn call_raw(
        &self,
        request: &AdminRequest,
    ) -> Result<AdminResponse, AdminClientError> {
        let mut encoded = serde_json::to_vec(request).map_err(AdminClientError::Serialize)?;
        if encoded.len() > ADMIN_MAX_LINE_BYTES {
            return Err(AdminClientError::RequestTooLarge {
                len: encoded.len(),
                max: ADMIN_MAX_LINE_BYTES,
            });
        }
        encoded.push(b'\n');

        let endpoint_label = endpoint_display(&self.endpoint);
        #[cfg(windows)]
        let deadline = Instant::now() + self.timeout;
        let fut = async {
            #[cfg(unix)]
            {
                let AdminSocketEndpoint::Unix { path, .. } = &self.endpoint else {
                    return Err(AdminClientError::UnsupportedPlatform);
                };
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|source| AdminClientError::Connect {
                        endpoint: endpoint_label.clone(),
                        source,
                    })?;
                exchange_ndjson_line(stream, &encoded).await
            }

            #[cfg(windows)]
            {
                let AdminSocketEndpoint::WindowsNamedPipe(pipe_name) = &self.endpoint else {
                    return Err(AdminClientError::UnsupportedPlatform);
                };
                let stream = connect_windows_pipe(pipe_name, deadline)
                    .await
                    .map_err(|source| AdminClientError::Connect {
                        endpoint: endpoint_label.clone(),
                        source,
                    })?;
                exchange_ndjson_line(stream, &encoded).await
            }

            #[cfg(not(any(unix, windows)))]
            {
                let _ = encoded;
                Err(AdminClientError::UnsupportedPlatform)
            }
        };

        match timeout(self.timeout, fut).await {
            Ok(result) => result,
            Err(_) => Err(AdminClientError::Timeout {
                endpoint: endpoint_label,
                timeout: self.timeout,
            }),
        }
    }

    /// Invokes an admin method with optional typed parameters and decodes the typed result.
    pub async fn call<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, AdminClientError> {
        let params_val = match params {
            Some(p) => Some(serde_json::to_value(p).map_err(AdminClientError::Serialize)?),
            None => None,
        };
        let req = AdminRequest::new(
            format!("adm-{}", Uuid::new_v4().simple()),
            method,
            params_val,
        );
        let resp = self.call_raw(&req).await?;
        decode_admin_result(method, resp)
    }

    /// Invokes an admin method taking no parameters and decodes the typed result.
    pub async fn call_no_params<R: DeserializeOwned>(
        &self,
        method: &str,
    ) -> Result<R, AdminClientError> {
        self.call::<Value, R>(method, None).await
    }

    /// Calls `host.status`.
    pub async fn host_status(&self) -> Result<HostStatusResult, AdminClientError> {
        self.call_no_params(admin_methods::HOST_STATUS).await
    }

    /// Calls `host.setName`.
    pub async fn host_set_name(
        &self,
        params: &HostSetNameParams,
    ) -> Result<HostSetNameResult, AdminClientError> {
        self.call(admin_methods::HOST_SET_NAME, Some(params)).await
    }

    /// Calls `host.stop`.
    pub async fn host_stop(
        &self,
        params: &HostStopParams,
    ) -> Result<HostStopResult, AdminClientError> {
        self.call(admin_methods::HOST_STOP, Some(params)).await
    }

    /// Calls `relay.view`.
    pub async fn relay_view(&self) -> Result<RelayViewResult, AdminClientError> {
        self.call_no_params(admin_methods::RELAY_VIEW).await
    }

    /// Calls `relay.testAndSave`.
    pub async fn relay_test_and_save(
        &self,
        params: &RelayTestAndSaveParams,
    ) -> Result<RelayTestAndSaveResult, AdminClientError> {
        self.call(admin_methods::RELAY_TEST_AND_SAVE, Some(params))
            .await
    }

    /// Calls `relay.clear`.
    pub async fn relay_clear(&self) -> Result<RelayClearResult, AdminClientError> {
        self.call_no_params(admin_methods::RELAY_CLEAR).await
    }

    /// Calls `pairing.view`.
    pub async fn pairing_view(&self) -> Result<PairingViewResult, AdminClientError> {
        self.call_no_params(admin_methods::PAIRING_VIEW).await
    }

    /// Calls `pairing.start`.
    pub async fn pairing_start(
        &self,
        params: &PairingStartParams,
    ) -> Result<PairingStartResult, AdminClientError> {
        self.call(admin_methods::PAIRING_START, Some(params)).await
    }

    /// Calls `pairing.cancel`.
    pub async fn pairing_cancel(
        &self,
        params: &PairingCancelParams,
    ) -> Result<PairingCancelResult, AdminClientError> {
        self.call(admin_methods::PAIRING_CANCEL, Some(params)).await
    }

    /// Calls `pairing.confirm`.
    pub async fn pairing_confirm(
        &self,
        params: &PairingConfirmParams,
    ) -> Result<PairingConfirmResult, AdminClientError> {
        self.call(admin_methods::PAIRING_CONFIRM, Some(params))
            .await
    }

    /// Calls `devices.list`.
    pub async fn devices_list(&self) -> Result<DevicesListResult, AdminClientError> {
        self.call_no_params(admin_methods::DEVICES_LIST).await
    }

    /// Calls `devices.revoke`.
    pub async fn devices_revoke(
        &self,
        params: &DevicesRevokeParams,
    ) -> Result<DevicesRevokeResult, AdminClientError> {
        self.call(admin_methods::DEVICES_REVOKE, Some(params)).await
    }

    /// Async liveness probe checking whether a live host responds `ok: true` to `host.status`.
    pub async fn is_alive(&self, probe_timeout: Duration) -> bool {
        self.clone()
            .with_timeout(probe_timeout)
            .host_status()
            .await
            .is_ok()
    }
}

// ---------------------------------------------------------------------------
// Bounded NDJSON Framing & Connection Loop (Shared Across Unix & Windows)
// ---------------------------------------------------------------------------

enum BoundedLine {
    Eof,
    Line(Vec<u8>),
    TooLarge,
}

/// Reads a single NDJSON line without EVER buffering more than `max_bytes + 1` bytes in memory.
///
/// Immediately returns [`BoundedLine::TooLarge`] as soon as incoming bytes exceed `max_bytes`
/// prior to seeing `'\n'`, preventing OOM attacks from unbounded non-terminated streams.
async fn read_bounded_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            if buf.len() > max_bytes {
                return Ok(BoundedLine::TooLarge);
            }
            return Ok(BoundedLine::Line(buf));
        }

        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let total_before_nl = buf.len().saturating_add(nl_pos);
            let has_trailing_cr = if nl_pos > 0 {
                available[nl_pos - 1] == b'\r'
            } else {
                buf.last() == Some(&b'\r')
            };
            let effective_len = if has_trailing_cr {
                total_before_nl.saturating_sub(1)
            } else {
                total_before_nl
            };
            if effective_len > max_bytes {
                reader.consume(nl_pos + 1);
                return Ok(BoundedLine::TooLarge);
            }

            buf.extend_from_slice(&available[..nl_pos]);
            reader.consume(nl_pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(BoundedLine::Line(buf));
        }

        // No '\n' found in the current chunk: abort immediately if appending would exceed max_bytes
        // (tolerating at most a single trailing '\r' at index `max_bytes` awaiting the '\n').
        let remaining = max_bytes.saturating_sub(buf.len());
        if buf.len() > max_bytes || available.len() > remaining {
            let allow_boundary_cr = buf.len() <= max_bytes
                && available.len() == remaining + 1
                && available[remaining] == b'\r';
            if !allow_boundary_cr {
                let to_consume = remaining.saturating_add(1).min(available.len());
                reader.consume(to_consume);
                return Ok(BoundedLine::TooLarge);
            }
        }

        let chunk_len = available.len();
        buf.extend_from_slice(available);
        reader.consume(chunk_len);
    }
}

async fn write_admin_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &AdminResponse,
) -> io::Result<()> {
    let mut bytes = match serde_json::to_vec(response) {
        Ok(b) => b,
        Err(err) => {
            let fallback = AdminResponse::err(
                response.id.clone(),
                AdminErrorCode::InternalError,
                format!("failed to serialize admin response: {err}"),
            );
            serde_json::to_vec(&fallback).unwrap_or_else(|_| {
                br#"{"ok":false,"error":{"code":"INTERNAL_ERROR","message":"serialization failed"}}"#
                    .to_vec()
            })
        }
    };
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

fn spawn_connection_task<S>(
    stream: S,
    shared: Arc<ServerShared>,
    shutdown_rx: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let permit = match Arc::clone(&shared.conn_permits).try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            warn!("dropping local admin socket connection: concurrency limit reached");
            return;
        }
    };

    tokio::spawn(async move {
        let _permit = permit;
        handle_admin_connection(stream, shared, shutdown_rx).await;
    });
}

async fn handle_admin_connection<S>(
    stream: S,
    shared: Arc<ServerShared>,
    mut shutdown_rx: watch::Receiver<bool>,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut reader = BufReader::new(read_half);

    loop {
        let line_result = tokio::select! {
            biased;
            () = wait_watch_true(&mut shutdown_rx) => break,
            res = read_bounded_line(&mut reader, ADMIN_MAX_LINE_BYTES) => res,
        };

        let line = match line_result {
            Ok(BoundedLine::Eof) => break,
            Ok(BoundedLine::TooLarge) => {
                let resp = AdminResponse::err(
                    None,
                    AdminErrorCode::RequestTooLarge,
                    format!("request line exceeds maximum {ADMIN_MAX_LINE_BYTES} bytes"),
                );
                if let Err(err) = write_admin_response(&mut write_half, &resp).await {
                    debug!(error = %err, "failed to write REQUEST_TOO_LARGE response");
                }
                if let Err(err) = write_half.shutdown().await {
                    debug!(error = %err, "failed to shut down admin stream after REQUEST_TOO_LARGE");
                }
                break;
            }
            Ok(BoundedLine::Line(bytes)) => bytes,
            Err(err) => {
                debug!(error = %err, "admin socket read error");
                break;
            }
        };

        let request = match parse_and_validate_admin_request(&line) {
            Ok(req) => req,
            Err(err_resp) => {
                if let Err(err) = write_admin_response(&mut write_half, &err_resp).await {
                    debug!(error = %err, "failed to write admin validation error response");
                    break;
                }
                continue;
            }
        };

        let outcome = shared.handler.handle(request).await;

        if let Err(err) = write_admin_response(&mut write_half, &outcome.response).await {
            debug!(error = %err, "failed to write admin response");
            if let Some(signal) = outcome.stop_signal {
                trigger_stop_signal(&shared.stop_tx, signal);
            }
            break;
        }

        if let Some(signal) = outcome.stop_signal {
            // Response has been flushed to the client; now notify HostRuntime and close smoothly.
            trigger_stop_signal(&shared.stop_tx, signal);
            if let Err(err) = write_half.shutdown().await {
                debug!(error = %err, "failed to shut down admin stream after host.stop");
            }
            break;
        }
    }
}

fn trigger_stop_signal(stop_tx: &watch::Sender<Option<HostStopSignal>>, signal: HostStopSignal) {
    let _changed = stop_tx.send_if_modified(|slot| {
        if slot.is_none() {
            *slot = Some(signal);
            true
        } else {
            false
        }
    });
}

fn parse_and_validate_admin_request(line: &[u8]) -> Result<AdminRequest, AdminResponse> {
    let text = std::str::from_utf8(line).map_err(|_| {
        AdminResponse::err(
            None,
            AdminErrorCode::InvalidJson,
            "request line is not valid UTF-8",
        )
    })?;

    let value: Value = serde_json::from_str(text).map_err(|err| {
        AdminResponse::err(
            None,
            AdminErrorCode::InvalidJson,
            format!("invalid JSON request: {err}"),
        )
    })?;

    let Some(obj) = value.as_object() else {
        return Err(AdminResponse::err(
            None,
            AdminErrorCode::InvalidRequest,
            "admin request must be a JSON object",
        ));
    };

    let id = match obj.get("id") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        _ => {
            return Err(AdminResponse::err(
                None,
                AdminErrorCode::InvalidRequest,
                "admin request requires a non-empty string `id`",
            ));
        }
    };

    let method = match obj.get("method") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        _ => {
            return Err(AdminResponse::err(
                Some(id),
                AdminErrorCode::InvalidRequest,
                "admin request requires a non-empty string `method`",
            ));
        }
    };

    let params = match obj.get("params") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(Value::Object(map.clone())),
        Some(_) => {
            return Err(AdminResponse::err(
                Some(id),
                AdminErrorCode::InvalidRequest,
                "admin request `params` must be a JSON object when provided",
            ));
        }
    };

    Ok(AdminRequest { id, method, params })
}

async fn exchange_ndjson_line<S>(
    mut stream: S,
    encoded_line: &[u8],
) -> Result<AdminResponse, AdminClientError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    stream
        .write_all(encoded_line)
        .await
        .map_err(AdminClientError::Io)?;
    stream.flush().await.map_err(AdminClientError::Io)?;

    let mut reader = BufReader::new(stream);
    match read_bounded_line(&mut reader, ADMIN_MAX_LINE_BYTES)
        .await
        .map_err(AdminClientError::Io)?
    {
        BoundedLine::Eof => Err(AdminClientError::UnexpectedEof),
        BoundedLine::TooLarge => Err(AdminClientError::ResponseTooLarge {
            max: ADMIN_MAX_LINE_BYTES,
        }),
        BoundedLine::Line(bytes) => {
            let text = std::str::from_utf8(&bytes).map_err(|_| AdminClientError::InvalidUtf8)?;
            serde_json::from_str(text).map_err(AdminClientError::Deserialize)
        }
    }
}

fn decode_admin_result<R: DeserializeOwned>(
    method: &str,
    resp: AdminResponse,
) -> Result<R, AdminClientError> {
    if !resp.ok {
        let err = resp.error.unwrap_or(AdminError {
            code: AdminErrorCode::InternalError,
            message: format!("admin method `{method}` failed without error payload"),
        });
        return Err(AdminClientError::Remote(err));
    }

    let result_val = resp.result.ok_or_else(|| AdminClientError::MissingResult {
        method: method.to_owned(),
    })?;
    serde_json::from_value(result_val).map_err(AdminClientError::Deserialize)
}

fn parse_required_params<T: DeserializeOwned>(params: Option<Value>) -> Result<T, String> {
    let value = params.unwrap_or_else(|| json!({}));
    serde_json::from_value(value).map_err(|err| format!("invalid params: {err}"))
}

fn parse_optional_params<T: DeserializeOwned + Default>(
    params: Option<Value>,
) -> Result<T, String> {
    match params {
        None => Ok(T::default()),
        Some(value) => {
            serde_json::from_value(value).map_err(|err| format!("invalid params: {err}"))
        }
    }
}

fn ok_typed_response<T: Serialize>(id: String, result: &T) -> AdminResponse {
    match serde_json::to_value(result) {
        Ok(value) => AdminResponse::ok(id, value),
        Err(err) => AdminResponse::err(
            Some(id),
            AdminErrorCode::InternalError,
            format!("failed to serialize result: {err}"),
        ),
    }
}

fn transport_error_response(id: String, err: TransportError) -> AdminResponse {
    let code = map_transport_error_to_admin_code(&err);
    AdminResponse::err(Some(id), code, err.to_string())
}

fn map_transport_error_to_admin_code(err: &TransportError) -> AdminErrorCode {
    match err {
        TransportError::RelayProbeRejected(_) => AdminErrorCode::InvalidParams,
        TransportError::DeviceStore(inner) => match inner {
            DeviceStoreError::EmptyHostName
            | DeviceStoreError::EmptyDeviceName
            | DeviceStoreError::EmptyRelayToken
            | DeviceStoreError::EmptyRelayRevision
            | DeviceStoreError::InvalidApnsRegistration(_)
            | DeviceStoreError::RelayUrl(_)
            | DeviceStoreError::Pairing(_)
            | DeviceStoreError::DeviceNotFound(_) => AdminErrorCode::InvalidParams,
            DeviceStoreError::Settings(_)
            | DeviceStoreError::Crypto(_)
            | DeviceStoreError::Noise(_)
            | DeviceStoreError::UnsealedCredential(_)
            | DeviceStoreError::InvalidDeviceRecord(_) => AdminErrorCode::InternalError,
        },
        TransportError::Pairing(inner) => match inner {
            PairingManagerError::DeviceStore(ds) => match ds {
                DeviceStoreError::EmptyHostName
                | DeviceStoreError::EmptyDeviceName
                | DeviceStoreError::EmptyRelayToken
                | DeviceStoreError::EmptyRelayRevision
                | DeviceStoreError::InvalidApnsRegistration(_)
                | DeviceStoreError::RelayUrl(_)
                | DeviceStoreError::Pairing(_)
                | DeviceStoreError::DeviceNotFound(_) => AdminErrorCode::InvalidParams,
                DeviceStoreError::Settings(_)
                | DeviceStoreError::Crypto(_)
                | DeviceStoreError::Noise(_)
                | DeviceStoreError::UnsealedCredential(_)
                | DeviceStoreError::InvalidDeviceRecord(_) => AdminErrorCode::InternalError,
            },
            PairingManagerError::Protocol(_)
            | PairingManagerError::RelayRequiredForMobile
            | PairingManagerError::InvalidTtl
            | PairingManagerError::NoActiveSession
            | PairingManagerError::Expired
            | PairingManagerError::SessionIdMismatch
            | PairingManagerError::SessionBusy
            | PairingManagerError::NotAwaitingApproval { .. }
            | PairingManagerError::InvalidDeviceName
            | PairingManagerError::UnknownDeviceForRelayUpdate
            | PairingManagerError::VerificationCodeMismatch
            | PairingManagerError::AttemptStale => AdminErrorCode::InvalidParams,
        },
        TransportError::RelayClient(inner) => match inner {
            RelayClientError::Url(_)
            | RelayClientError::EmptyToken
            | RelayClientError::InvalidHostId => AdminErrorCode::InvalidParams,
            RelayClientError::Timeout
            | RelayClientError::TcpConnect(_)
            | RelayClientError::WebSocket(_)
            | RelayClientError::Frame(_)
            | RelayClientError::UnexpectedFrame(_)
            | RelayClientError::Closed
            | RelayClientError::ConnectorStopped => AdminErrorCode::InternalError,
        },
        TransportError::LanServer(_) => AdminErrorCode::InternalError,
    }
}

fn endpoint_display(endpoint: &AdminSocketEndpoint) -> String {
    match endpoint {
        AdminSocketEndpoint::Unix { path, .. } => path.display().to_string(),
        AdminSocketEndpoint::WindowsNamedPipe(pipe) => pipe.clone(),
    }
}

async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// POSIX Unix Domain Socket Listener (0o600, Safe Stale Cleanup, >96B Guard)
// ---------------------------------------------------------------------------

#[cfg(unix)]
async fn bind_unix_listener(
    path: &Path,
    used_fallback: bool,
) -> Result<(tokio::net::UnixListener, UnixSocketCleanup), AdminSocketError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

    let path_len = path.as_os_str().as_encoded_bytes().len();
    if path_len > UNIX_SOCK_MAX_PATH_BYTES {
        return Err(AdminSocketError::Config(ConfigError::SocketPathTooLong {
            path: path.to_path_buf(),
            len: path_len,
            max: UNIX_SOCK_MAX_PATH_BYTES,
        }));
    }

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        if used_fallback {
            prepare_and_validate_unix_socket_dir(parent)?;
        } else {
            crate::config::ensure_profile_dir(parent)?;
        }
    }

    // Safely inspect and remove any stale socket file without clobbering a live host or non-socket.
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                return Err(AdminSocketError::ExistingPathNotSocket {
                    path: path.to_path_buf(),
                });
            }

            match timeout(
                STALE_SOCKET_CONNECT_TIMEOUT,
                tokio::net::UnixStream::connect(path),
            )
            .await
            {
                Ok(Ok(_live_stream)) => {
                    return Err(AdminSocketError::SocketAlreadyInUse {
                        endpoint: path.display().to_string(),
                    });
                }
                Ok(Err(err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    if let Err(rm_err) = std::fs::remove_file(path)
                        && rm_err.kind() != io::ErrorKind::NotFound
                    {
                        return Err(AdminSocketError::Io {
                            context: format!("removing stale Unix socket `{}`", path.display()),
                            source: rm_err,
                        });
                    }
                }
                Ok(Err(err)) => {
                    return Err(AdminSocketError::Io {
                        context: format!("probing existing Unix socket `{}`", path.display()),
                        source: err,
                    });
                }
                Err(_) => {
                    return Err(AdminSocketError::SocketAlreadyInUse {
                        endpoint: path.display().to_string(),
                    });
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(AdminSocketError::Io {
                context: format!("inspecting Unix socket path `{}`", path.display()),
                source,
            });
        }
    }

    let listener = tokio::net::UnixListener::bind(path).map_err(|source| {
        if source.kind() == io::ErrorKind::AddrInUse {
            AdminSocketError::SocketAlreadyInUse {
                endpoint: path.display().to_string(),
            }
        } else {
            AdminSocketError::Io {
                context: format!("binding Unix socket `{}`", path.display()),
                source,
            }
        }
    })?;

    if let Err(source) =
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(PRIVATE_FILE_MODE))
    {
        drop(listener);
        if let Err(rm_err) = std::fs::remove_file(path)
            && rm_err.kind() != io::ErrorKind::NotFound
        {
            debug!(
                path = %path.display(),
                error = %rm_err,
                "failed to remove Unix socket after chmod failure"
            );
        }
        return Err(AdminSocketError::Io {
            context: format!(
                "setting 0o600 permissions on Unix socket `{}`",
                path.display()
            ),
            source,
        });
    }

    let meta = std::fs::symlink_metadata(path).map_err(|source| AdminSocketError::Io {
        context: format!("reading metadata of bound Unix socket `{}`", path.display()),
        source,
    })?;

    let cleanup = UnixSocketCleanup {
        path: path.to_path_buf(),
        dev: meta.dev(),
        ino: meta.ino(),
    };

    Ok((listener, cleanup))
}

#[cfg(unix)]
async fn run_unix_accept_loop(
    listener: tokio::net::UnixListener,
    shared: Arc<ServerShared>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = wait_watch_true(&mut shutdown_rx) => break,
            res = listener.accept() => res,
        };

        match accepted {
            Ok((stream, _addr)) => {
                spawn_connection_task(stream, Arc::clone(&shared), shutdown_rx.clone());
            }
            Err(err) => {
                warn!(error = %err, "failed to accept local Unix admin socket connection");
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Windows Named Pipe Listener & Client (Local-Only `reject_remote_clients`)
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn bind_windows_named_pipe(
    pipe_name: &str,
) -> Result<tokio::net::windows::named_pipe::NamedPipeServer, AdminSocketError> {
    use tokio::net::windows::named_pipe::ServerOptions;

    ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(pipe_name)
        .map_err(|source| {
            if matches!(
                source.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::AlreadyExists
                    | io::ErrorKind::AddrInUse
            ) {
                AdminSocketError::SocketAlreadyInUse {
                    endpoint: pipe_name.to_owned(),
                }
            } else {
                AdminSocketError::Io {
                    context: format!("creating Windows named pipe `{pipe_name}`"),
                    source,
                }
            }
        })
}

#[cfg(windows)]
async fn run_windows_accept_loop(
    pipe_name: String,
    mut server: tokio::net::windows::named_pipe::NamedPipeServer,
    shared: Arc<ServerShared>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use tokio::net::windows::named_pipe::ServerOptions;

    loop {
        let connected_res = tokio::select! {
            biased;
            () = wait_watch_true(&mut shutdown_rx) => break,
            res = server.connect() => res,
        };

        match connected_res {
            Ok(()) => {
                let connected = server;
                match ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(&pipe_name)
                {
                    Ok(next_server) => {
                        server = next_server;
                        spawn_connection_task(connected, Arc::clone(&shared), shutdown_rx.clone());
                    }
                    Err(err) => {
                        warn!(
                            pipe = %pipe_name,
                            error = %err,
                            "failed to allocate next Windows named pipe instance"
                        );
                        spawn_connection_task(connected, Arc::clone(&shared), shutdown_rx.clone());
                        break;
                    }
                }
            }
            Err(err) => {
                warn!(
                    pipe = %pipe_name,
                    error = %err,
                    "Windows named pipe accept loop failed"
                );
                break;
            }
        }
    }
}

#[cfg(windows)]
async fn connect_windows_pipe(
    pipe_name: &str,
    deadline: Instant,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, io::Error> {
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_PIPE_BUSY: i32 = 231;

    loop {
        match ClientOptions::new().open(pipe_name) {
            Ok(client) => return Ok(client),
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("timed out waiting for busy named pipe `{pipe_name}`"),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(err) => return Err(err),
        }
    }
}
