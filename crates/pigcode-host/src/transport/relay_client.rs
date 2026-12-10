//! Host-side Relay v1 WebSocket connector (`wss://` + `rustls` `ring`), `relay.probe`,
//! `relay.host` registration, jittered exponential backoff, 25s/50s heartbeat, `relay.hostState`,
//! and 4-byte BigEndian `session` multiplexing.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Once};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use pigcode_protocol::domain::HostId;
use pigcode_protocol::noise::is_valid_hex_id;
use pigcode_protocol::pairing::TransportChannel;
use pigcode_protocol::relay::{
    RELAY_CAPABILITY_APNS, RELAY_CAPABILITY_STATUS, RELAY_FIRST_FRAME_TIMEOUT_SECS,
    RELAY_HEARTBEAT_SECONDS, RELAY_MAX_CONTROL_FRAME_BYTES, RELAY_MAX_HOST_BINARY_FRAME_BYTES,
    RELAY_PROTOCOL_VERSION, RelayApnsEnvironment, RelayControlFrame, RelayExtensions,
    RelayFrameError, RelayHostLifecycleState, RelayProbeStatus, RelayPushStatus, RelayResultStatus,
    RelayUrlError, decode_host_binary_frame, encode_host_binary_frame, normalize_relay_url,
    parse_control_frame,
};
use rand::Rng;
use rand::rngs::OsRng;
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, timeout};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Message, WebSocketConfig};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};
use tracing::{debug, info, warn};
use url::Url;
use zeroize::Zeroizing;

use crate::transport::lan_server::configure_tcp_socket;
use crate::transport::session::{
    BinarySessionLink, SessionContext, SessionWireOut, run_responder_session, wait_watch_true,
};

/// Default TCP + TLS + WebSocket dial timeout for Relay connections.
pub const DEFAULT_RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default initial exponential backoff delay after a transient Relay disconnect.
pub const DEFAULT_RELAY_BACKOFF_INITIAL: Duration = Duration::from_secs(1);

/// Default maximum exponential backoff delay between Relay reconnect attempts.
pub const DEFAULT_RELAY_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Default bounded capacity for Host -> Relay outbound frames.
pub const DEFAULT_RELAY_OUTBOUND_CAPACITY: usize = 128;

/// Per-frame WS send timeout preventing a wedged TCP socket from hanging the writer task.
const RELAY_WS_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

static RUSTLS_RING_INIT: Once = Once::new();

/// Explicitly installs `rustls`'s `ring` `CryptoProvider` as the process default (idempotent).
pub fn ensure_rustls_ring_provider() {
    RUSTLS_RING_INIT.call_once(|| {
        if rustls::crypto::ring::default_provider()
            .install_default()
            .is_err()
        {
            debug!("rustls default CryptoProvider was already installed");
        }
    });
}

/// Errors returned by [`probe_relay`] or [`RelayClient`].
#[derive(Debug, Error)]
pub enum RelayClientError {
    #[error("invalid relay URL: {0}")]
    Url(#[from] RelayUrlError),
    #[error("relay token must not be empty")]
    EmptyToken,
    #[error("invalid hostId: expected 64 lowercase hex characters")]
    InvalidHostId,
    #[error("relay connection timed out")]
    Timeout,
    #[error("failed to connect to relay TCP endpoint: {0}")]
    TcpConnect(#[source] std::io::Error),
    #[error("relay WebSocket error: {0}")]
    WebSocket(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    #[error("relay frame error: {0}")]
    Frame(#[from] RelayFrameError),
    #[error("unexpected relay control frame during handshake: {0}")]
    UnexpectedFrame(&'static str),
    #[error("relay connection closed unexpectedly")]
    Closed,
    #[error("relay connector task is no longer running")]
    ConnectorStopped,
}

/// Shared dial options for [`probe_relay`] and [`RelayClient`].
#[derive(Clone)]
pub struct RelayConnectOptions {
    /// Permits `ws://` strictly on loopback hosts (`127.0.0.1`, `[::1]`, `localhost`) for tests.
    pub allow_insecure_loopback: bool,
    /// Timeout for TCP connect + TLS + WebSocket upgrade.
    pub connect_timeout: Duration,
    /// Timeout waiting for `relay.probeResult` or `relay.result`.
    pub handshake_timeout: Duration,
    /// Optional custom `rustls::ClientConfig` (built with `ring` provider); uses `ring` + webpki-roots when `None`.
    pub tls_config: Option<Arc<ClientConfig>>,
}

impl Default for RelayConnectOptions {
    fn default() -> Self {
        Self {
            allow_insecure_loopback: false,
            connect_timeout: DEFAULT_RELAY_CONNECT_TIMEOUT,
            handshake_timeout: Duration::from_secs(RELAY_FIRST_FRAME_TIMEOUT_SECS),
            tls_config: None,
        }
    }
}

impl fmt::Debug for RelayConnectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayConnectOptions")
            .field("allow_insecure_loopback", &self.allow_insecure_loopback)
            .field("connect_timeout", &self.connect_timeout)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("has_custom_tls_config", &self.tls_config.is_some())
            .finish()
    }
}

/// Structured outcome returned by [`probe_relay`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayProbeOutcome {
    pub normalized_url: String,
    pub version: u32,
    pub status: RelayProbeStatus,
}

/// Probes a Relay v1 endpoint via `relay.probe` / `relay.probeResult` and immediately disconnects.
pub async fn probe_relay(
    raw_url: &str,
    token: &str,
    options: &RelayConnectOptions,
) -> Result<RelayProbeOutcome, RelayClientError> {
    let trimmed_token = token.trim();
    if trimmed_token.is_empty() {
        return Err(RelayClientError::EmptyToken);
    }

    let (normalized_url, mut ws) = dial_relay_ws(raw_url, options).await?;
    let probe_frame = RelayControlFrame::Probe {
        version: RELAY_PROTOCOL_VERSION,
        token: trimmed_token.to_owned(),
    };
    let probe_json = serde_json::to_string(&probe_frame)
        .map_err(|err| RelayFrameError::InvalidControlJson(err.to_string()))?;

    timeout(
        options.handshake_timeout,
        ws.send(Message::Text(probe_json.into())),
    )
    .await
    .map_err(|_| RelayClientError::Timeout)?
    .map_err(|err| RelayClientError::WebSocket(Box::new(err)))?;

    let deadline = Instant::now() + options.handshake_timeout;
    let outcome = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RelayClientError::Timeout);
        }
        let next = timeout(remaining, ws.next())
            .await
            .map_err(|_| RelayClientError::Timeout)?;

        match next {
            Some(Ok(Message::Text(text))) => {
                let parsed = parse_control_frame(text.as_str())?;
                match parsed {
                    RelayControlFrame::ProbeResult { version, status } => {
                        break RelayProbeOutcome {
                            normalized_url,
                            version,
                            status,
                        };
                    }
                    _ => {
                        return Err(RelayClientError::UnexpectedFrame(
                            "expected relay.probeResult",
                        ));
                    }
                }
            }
            Some(Ok(Message::Ping(payload))) => {
                timeout(remaining, ws.send(Message::Pong(payload)))
                    .await
                    .map_err(|_| RelayClientError::Timeout)?
                    .map_err(|err| RelayClientError::WebSocket(Box::new(err)))?;
            }
            Some(Ok(Message::Pong(_) | Message::Frame(_))) => continue,
            Some(Ok(Message::Binary(_))) => {
                return Err(RelayClientError::UnexpectedFrame(
                    "unexpected binary frame during relay.probe",
                ));
            }
            Some(Ok(Message::Close(_))) | None => return Err(RelayClientError::Closed),
            Some(Err(err)) => return Err(RelayClientError::WebSocket(Box::new(err))),
        }
    };

    if timeout(
        Duration::from_millis(200),
        ws.send(Message::Close(Some(CloseFrame {
            code: CloseCode::Normal,
            reason: "probe complete".into(),
        }))),
    )
    .await
    .is_err()
    {
        debug!("timed out sending close frame after relay.probe");
    }

    Ok(outcome)
}

/// Configuration for the persistent Host [`RelayClient`].
#[derive(Clone)]
pub struct RelayClientConfig {
    pub relay_url: String,
    pub token: Zeroizing<String>,
    pub host_id: HostId,
    /// Capabilities advertised in `relay.host` (M1 defaults to `["status"]`).
    pub capabilities: Vec<String>,
    pub connect_options: RelayConnectOptions,
    /// Default heartbeat interval when the relay omits `heartbeatSeconds` (`25s`).
    pub default_heartbeat_interval: Duration,
    /// Optional explicit heartbeat interval override (intended for fast tests).
    pub heartbeat_interval_override: Option<Duration>,
    /// Optional explicit liveness timeout override (defaults to `2 * heartbeat_interval`, i.e. `50s`).
    pub heartbeat_timeout_override: Option<Duration>,
    pub backoff_initial: Duration,
    pub backoff_max: Duration,
    pub outbound_queue_capacity: usize,
}

impl fmt::Debug for RelayClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayClientConfig")
            .field("relay_url", &self.relay_url)
            .field("token", &"[REDACTED]")
            .field("host_id", &self.host_id)
            .field("capabilities", &self.capabilities)
            .field("connect_options", &self.connect_options)
            .field("backoff_initial", &self.backoff_initial)
            .field("backoff_max", &self.backoff_max)
            .finish()
    }
}

impl RelayClientConfig {
    /// Creates a [`RelayClientConfig`] with RFC 01 §4.2 production defaults
    /// (`capabilities: ["status", "apns"]`, 25s ping / 50s timeout, 1s..30s jittered backoff).
    #[must_use]
    pub fn new(relay_url: impl Into<String>, token: Zeroizing<String>, host_id: HostId) -> Self {
        Self {
            relay_url: relay_url.into(),
            token,
            host_id,
            capabilities: vec![
                RELAY_CAPABILITY_STATUS.to_owned(),
                RELAY_CAPABILITY_APNS.to_owned(),
            ],
            connect_options: RelayConnectOptions::default(),
            default_heartbeat_interval: Duration::from_secs(u64::from(RELAY_HEARTBEAT_SECONDS)),
            heartbeat_interval_override: None,
            heartbeat_timeout_override: None,
            backoff_initial: DEFAULT_RELAY_BACKOFF_INITIAL,
            backoff_max: DEFAULT_RELAY_BACKOFF_MAX,
            outbound_queue_capacity: DEFAULT_RELAY_OUTBOUND_CAPACITY,
        }
    }
}

/// Canonical APNs push event categories defined in the Relay <-> Host wire contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApnsPushEvent {
    ApprovalRequired,
    QuestionRequired,
    RunCompleted,
    RunFailed,
}

/// Target APNs recipient metadata carried inside `relay.push.target`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApnsPushTarget {
    pub device_token: String,
    pub environment: RelayApnsEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
}

/// Privacy-preserving APNs notification payload carried inside `relay.push.notification`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApnsPushNotification {
    pub event: ApnsPushEvent,
    pub title: String,
    pub body: String,
    pub host_id: String,
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// Outbound `relay.push` envelope dispatched by [`RelayClient::send_push`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApnsPushRequest {
    pub request_id: String,
    pub target: ApnsPushTarget,
    pub notification: ApnsPushNotification,
}

/// Metadata negotiated on successful `relay.host` registration (`relay.result { status: "ok" }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayRegistrationInfo {
    pub normalized_url: String,
    pub version: u32,
    pub heartbeat_seconds: u32,
    pub capabilities: Vec<String>,
    /// Negotiated extension metadata (e.g. `extensions.apns`).
    pub extensions: Option<RelayExtensions>,
}

/// Observable lifecycle state of [`RelayClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayConnectionState {
    Disconnected,
    Connecting { attempt: u32 },
    Connected(RelayRegistrationInfo),
    AuthRejected(RelayResultStatus),
    Stopped,
}

enum RelayClientCommand {
    SendHostState(RelayHostLifecycleState),
    SendPush {
        request: Box<ApnsPushRequest>,
        receipt: Option<oneshot::Sender<RelayPushStatus>>,
    },
    Shutdown(Option<RelayHostLifecycleState>),
}

/// Running Host-side Relay v1 connector handle.
pub struct RelayClient {
    normalized_url: String,
    state_rx: watch::Receiver<RelayConnectionState>,
    cmd_tx: mpsc::Sender<RelayClientCommand>,
    task_handle: JoinHandle<()>,
}

impl RelayClient {
    /// Validates configuration and spawns the persistent Relay v1 connector task.
    pub fn spawn(
        config: RelayClientConfig,
        session_ctx: SessionContext,
    ) -> Result<Self, RelayClientError> {
        let normalized_url = normalize_relay_url(
            &config.relay_url,
            config.connect_options.allow_insecure_loopback,
        )?;
        if config.token.trim().is_empty() {
            return Err(RelayClientError::EmptyToken);
        }
        if !is_valid_hex_id(&config.host_id.0) {
            return Err(RelayClientError::InvalidHostId);
        }

        let (state_tx, state_rx) = watch::channel(RelayConnectionState::Disconnected);
        let (cmd_tx, cmd_rx) = mpsc::channel(16);

        let url_clone = normalized_url.clone();
        let task_handle = tokio::spawn(run_relay_loop(
            config,
            url_clone,
            session_ctx,
            state_tx,
            cmd_rx,
        ));

        Ok(Self {
            normalized_url,
            state_rx,
            cmd_tx,
            task_handle,
        })
    }

    /// Returns the normalized Relay WebSocket URL.
    #[must_use]
    pub fn normalized_url(&self) -> &str {
        &self.normalized_url
    }

    /// Returns the latest [`RelayConnectionState`].
    #[must_use]
    pub fn state(&self) -> RelayConnectionState {
        self.state_rx.borrow().clone()
    }

    /// Subscribes to live [`RelayConnectionState`] transitions.
    #[must_use]
    pub fn subscribe_state(&self) -> watch::Receiver<RelayConnectionState> {
        self.state_rx.clone()
    }

    /// Returns `true` when currently registered and connected to the Relay.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        matches!(*self.state_rx.borrow(), RelayConnectionState::Connected(_))
    }

    /// Sends an explicit `relay.hostState` lifecycle notification to the Relay.
    pub async fn send_host_state(
        &self,
        state: RelayHostLifecycleState,
    ) -> Result<(), RelayClientError> {
        self.cmd_tx
            .send(RelayClientCommand::SendHostState(state))
            .await
            .map_err(|_| RelayClientError::ConnectorStopped)
    }

    /// Sends an APNs `relay.push` delivery request to the Relay.
    pub async fn send_push(&self, request: ApnsPushRequest) -> Result<(), RelayClientError> {
        self.cmd_tx
            .send(RelayClientCommand::SendPush {
                request: Box::new(request),
                receipt: None,
            })
            .await
            .map_err(|_| RelayClientError::ConnectorStopped)
    }

    pub(super) async fn send_push_with_receipt(
        &self,
        request: ApnsPushRequest,
    ) -> Result<oneshot::Receiver<RelayPushStatus>, RelayClientError> {
        let (receipt, receiver) = oneshot::channel();
        self.cmd_tx
            .send(RelayClientCommand::SendPush {
                request: Box::new(request),
                receipt: Some(receipt),
            })
            .await
            .map_err(|_| RelayClientError::ConnectorStopped)?;
        Ok(receiver)
    }

    /// Gracefully shuts down the connector, optionally emitting `relay.hostState` before closing.
    pub async fn shutdown(self, departure_state: Option<RelayHostLifecycleState>) {
        if self
            .cmd_tx
            .send(RelayClientCommand::Shutdown(departure_state))
            .await
            .is_err()
        {
            debug!("relay connector task already stopped prior to shutdown");
        }
        if let Err(err) = self.task_handle.await {
            warn!(error = %err, "relay connector task exited abnormally");
        }
    }
}

/// Computes an equal-jittered exponential backoff duration bounded by `max`.
///
/// `jitter_unit` is clamped to `[0.0, 1.0]`, scaling the exponential delay between
/// `50%` and `100%` of `min(initial * 2^attempt, max)`.
#[must_use]
pub fn compute_backoff_delay(
    attempt: u32,
    initial: Duration,
    max: Duration,
    jitter_unit: f64,
) -> Duration {
    if max.is_zero() {
        return Duration::ZERO;
    }
    let initial_clamped = initial.min(max);
    let shift = attempt.min(10);
    let multiplier = 1u32 << shift;
    let exp = initial_clamped.saturating_mul(multiplier).min(max);
    let unit = jitter_unit.clamp(0.0, 1.0);
    let factor = 0.5 + 0.5 * unit;
    let jittered = Duration::from_secs_f64(exp.as_secs_f64() * factor);
    jittered.min(max)
}

async fn dial_relay_ws(
    raw_url: &str,
    options: &RelayConnectOptions,
) -> Result<(String, WebSocketStream<MaybeTlsStream<TcpStream>>), RelayClientError> {
    let normalized_url = normalize_relay_url(raw_url, options.allow_insecure_loopback)?;
    let parsed =
        Url::parse(&normalized_url).map_err(|err| RelayUrlError::InvalidUrl(err.to_string()))?;
    let host = parsed
        .host_str()
        .ok_or(RelayUrlError::MissingHost)?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = parsed
        .port_or_known_default()
        .ok_or(RelayUrlError::InsecureScheme)?;

    ensure_rustls_ring_provider();

    let tcp = timeout(options.connect_timeout, TcpStream::connect((host, port)))
        .await
        .map_err(|_| RelayClientError::Timeout)?
        .map_err(RelayClientError::TcpConnect)?;

    if let Err(err) = configure_tcp_socket(&tcp) {
        warn!(url = %normalized_url, error = %err, "failed to set TCP nodelay/keepalive on relay socket");
    }

    let ws_config = WebSocketConfig::default()
        .max_frame_size(Some(RELAY_MAX_HOST_BINARY_FRAME_BYTES))
        .max_message_size(Some(RELAY_MAX_HOST_BINARY_FRAME_BYTES));

    let connector = match parsed.scheme() {
        "ws" => Some(Connector::Plain),
        "wss" => options.tls_config.clone().map(Connector::Rustls),
        _ => return Err(RelayClientError::Url(RelayUrlError::InsecureScheme)),
    };

    let (ws, _response) = timeout(
        options.connect_timeout,
        client_async_tls_with_config(normalized_url.as_str(), tcp, Some(ws_config), connector),
    )
    .await
    .map_err(|_| RelayClientError::Timeout)?
    .map_err(|err| RelayClientError::WebSocket(Box::new(err)))?;

    Ok((normalized_url, ws))
}

enum AttemptOutcome {
    Transient { was_connected: bool },
    FatalAuth(RelayResultStatus),
    Shutdown,
}

async fn run_relay_loop(
    config: RelayClientConfig,
    normalized_url: String,
    session_ctx: SessionContext,
    state_tx: watch::Sender<RelayConnectionState>,
    mut cmd_rx: mpsc::Receiver<RelayClientCommand>,
) {
    let mut attempt: u32 = 0;
    let mut parent_shutdown = session_ctx.shutdown_rx.clone();

    loop {
        if *parent_shutdown.borrow() {
            let _prev = state_tx.send_replace(RelayConnectionState::Stopped);
            return;
        }

        let _prev = state_tx.send_replace(RelayConnectionState::Connecting { attempt });

        let outcome = run_single_relay_connection(
            &config,
            &normalized_url,
            &session_ctx,
            &state_tx,
            &mut cmd_rx,
            &mut parent_shutdown,
        )
        .await;

        match outcome {
            AttemptOutcome::Shutdown => {
                let _prev = state_tx.send_replace(RelayConnectionState::Stopped);
                return;
            }
            AttemptOutcome::FatalAuth(status) => {
                warn!(
                    url = %normalized_url,
                    status = ?status,
                    "relay rejected host registration; stopping reconnect loop"
                );
                let _prev = state_tx.send_replace(RelayConnectionState::AuthRejected(status));
                return;
            }
            AttemptOutcome::Transient { was_connected } => {
                if was_connected {
                    attempt = 0;
                }
                let jitter: f64 = OsRng.gen_range(0.0..=1.0);
                let delay = compute_backoff_delay(
                    attempt,
                    config.backoff_initial,
                    config.backoff_max,
                    jitter,
                );
                attempt = attempt.saturating_add(1);
                let _prev = state_tx.send_replace(RelayConnectionState::Disconnected);
                debug!(
                    url = %normalized_url,
                    delay_ms = delay.as_millis(),
                    next_attempt = attempt,
                    "scheduling relay reconnect"
                );

                let sleep = tokio::time::sleep(delay);
                tokio::pin!(sleep);
                loop {
                    tokio::select! {
                        biased;
                        () = wait_watch_true(&mut parent_shutdown) => {
                            let _prev = state_tx.send_replace(RelayConnectionState::Stopped);
                            return;
                        }
                        cmd = cmd_rx.recv() => {
                            match cmd {
                                Some(RelayClientCommand::Shutdown(_)) | None => {
                                    let _prev = state_tx.send_replace(RelayConnectionState::Stopped);
                                    return;
                                }
                                Some(RelayClientCommand::SendHostState(_))
                                | Some(RelayClientCommand::SendPush { .. }) => {
                                    // Not currently connected; ignore while waiting to reconnect.
                                }
                            }
                        }
                        () = &mut sleep => break,
                    }
                }
            }
        }
    }
}

struct ActiveRelaySession {
    generation: u64,
    inbound_tx: mpsc::Sender<Vec<u8>>,
}

enum RelayOutbound {
    Binary {
        session: u32,
        generation: u64,
        ciphertext: Vec<u8>,
    },
    CloseSession {
        session: u32,
        generation: u64,
    },
}

enum WsWriteCmd {
    Text(String),
    Binary(Vec<u8>),
    Pong(Bytes),
    Close,
}

async fn run_single_relay_connection(
    config: &RelayClientConfig,
    normalized_url: &str,
    session_ctx: &SessionContext,
    state_tx: &watch::Sender<RelayConnectionState>,
    cmd_rx: &mut mpsc::Receiver<RelayClientCommand>,
    parent_shutdown: &mut watch::Receiver<bool>,
) -> AttemptOutcome {
    let dial_fut = dial_relay_ws(normalized_url, &config.connect_options);
    tokio::pin!(dial_fut);
    let dial_result = loop {
        tokio::select! {
            biased;
            () = wait_watch_true(parent_shutdown) => return AttemptOutcome::Shutdown,
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(RelayClientCommand::Shutdown(_)) | None => return AttemptOutcome::Shutdown,
                    Some(RelayClientCommand::SendHostState(_)) => {
                        return AttemptOutcome::Transient { was_connected: false };
                    }
                    Some(RelayClientCommand::SendPush { .. }) => {
                        debug!("dropping APNs push while relay connection is dialing");
                    }
                }
            }
            res = &mut dial_fut => break res,
        }
    };

    let (_, mut ws) = match dial_result {
        Ok(pair) => pair,
        Err(err) => {
            debug!(url = %normalized_url, error = %err, "relay dial failed");
            return AttemptOutcome::Transient {
                was_connected: false,
            };
        }
    };

    // Send initial `relay.host` registration frame.
    let register_frame = RelayControlFrame::Host {
        version: RELAY_PROTOCOL_VERSION,
        token: (*config.token).trim().to_owned(),
        host_id: config.host_id.clone(),
        capabilities: config.capabilities.clone(),
    };
    let Ok(register_json) = serde_json::to_string(&register_frame) else {
        return AttemptOutcome::Transient {
            was_connected: false,
        };
    };

    if !matches!(
        timeout(
            config.connect_options.handshake_timeout,
            ws.send(Message::Text(register_json.into())),
        )
        .await,
        Ok(Ok(()))
    ) {
        return AttemptOutcome::Transient {
            was_connected: false,
        };
    }

    // Await `relay.result` (interruptible on shutdown).
    let reg_result = {
        let reg_fut = read_host_registration_result(
            &mut ws,
            normalized_url,
            config.connect_options.handshake_timeout,
        );
        tokio::pin!(reg_fut);
        loop {
            tokio::select! {
                biased;
                () = wait_watch_true(parent_shutdown) => return AttemptOutcome::Shutdown,
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(RelayClientCommand::Shutdown(_)) | None => return AttemptOutcome::Shutdown,
                        Some(RelayClientCommand::SendHostState(_)) => {
                            return AttemptOutcome::Transient { was_connected: false };
                        }
                        Some(RelayClientCommand::SendPush { .. }) => {
                            debug!("dropping APNs push while relay host registration is pending");
                        }
                    }
                }
                res = &mut reg_fut => break res,
            }
        }
    };
    let reg_info = match reg_result {
        Ok(info) => info,
        Err(RegResultError::AuthRejected(status)) => return AttemptOutcome::FatalAuth(status),
        Err(RegResultError::Transient(reason)) => {
            debug!(url = %normalized_url, reason, "relay host registration transient failure");
            return AttemptOutcome::Transient {
                was_connected: false,
            };
        }
    };

    info!(
        url = %normalized_url,
        host_id = %config.host_id.0,
        heartbeat_seconds = reg_info.heartbeat_seconds,
        capabilities = ?reg_info.capabilities,
        "Host registered with Relay v1"
    );

    let heartbeat_interval = config.heartbeat_interval_override.unwrap_or_else(|| {
        if reg_info.heartbeat_seconds > 0 {
            Duration::from_secs(u64::from(reg_info.heartbeat_seconds))
        } else {
            config.default_heartbeat_interval
        }
    });
    let heartbeat_timeout = config
        .heartbeat_timeout_override
        .unwrap_or_else(|| heartbeat_interval.saturating_mul(2));

    let _prev = state_tx.send_replace(RelayConnectionState::Connected(reg_info));

    let (mut ws_sink, mut ws_rx) = ws.split();
    let outbound_cap = config.outbound_queue_capacity.max(16);
    let (ws_write_tx, mut ws_write_rx) = mpsc::channel::<WsWriteCmd>(outbound_cap);
    let (relay_out_tx, mut relay_out_rx) = mpsc::channel::<RelayOutbound>(outbound_cap);

    let writer_handle = tokio::spawn(async move {
        while let Some(cmd) = ws_write_rx.recv().await {
            match cmd {
                WsWriteCmd::Text(text) => {
                    let res = timeout(
                        RELAY_WS_WRITE_TIMEOUT,
                        ws_sink.send(Message::Text(text.into())),
                    )
                    .await;
                    if !matches!(res, Ok(Ok(()))) {
                        return;
                    }
                }
                WsWriteCmd::Binary(bytes) => {
                    let res = timeout(
                        RELAY_WS_WRITE_TIMEOUT,
                        ws_sink.send(Message::Binary(bytes.into())),
                    )
                    .await;
                    if !matches!(res, Ok(Ok(()))) {
                        return;
                    }
                }
                WsWriteCmd::Pong(payload) => {
                    let res =
                        timeout(RELAY_WS_WRITE_TIMEOUT, ws_sink.send(Message::Pong(payload))).await;
                    if !matches!(res, Ok(Ok(()))) {
                        return;
                    }
                }
                WsWriteCmd::Close => {
                    if timeout(
                        Duration::from_millis(250),
                        ws_sink.send(Message::Close(Some(CloseFrame {
                            code: CloseCode::Normal,
                            reason: "host closing".into(),
                        }))),
                    )
                    .await
                    .is_err()
                    {
                        debug!("timed out sending relay WS close frame");
                    }
                    return;
                }
            }
        }
    });

    let mut sessions: HashMap<u32, ActiveRelaySession> = HashMap::new();
    let mut push_receipts = HashMap::<String, oneshot::Sender<RelayPushStatus>>::new();
    let mut next_session_gen: u64 = 1;
    let mut last_activity = Instant::now();
    let mut ping_tick =
        tokio::time::interval_at(last_activity + heartbeat_interval, heartbeat_interval);
    ping_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    let mut requested_shutdown = false;

    loop {
        let liveness_deadline = last_activity + heartbeat_timeout;

        tokio::select! {
            biased;
            () = wait_watch_true(parent_shutdown) => {
                requested_shutdown = true;
                if ws_write_tx.try_send(WsWriteCmd::Close).is_err() {
                    debug!("relay writer closed before parent shutdown close");
                }
                break;
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(RelayClientCommand::SendHostState(lifecycle_state)) => {
                        if let Ok(json) = serde_json::to_string(&RelayControlFrame::HostState {
                            state: lifecycle_state,
                        }) && ws_write_tx.send(WsWriteCmd::Text(json)).await.is_err()
                        {
                            break;
                        }
                        sessions.clear();
                    }
                    Some(RelayClientCommand::SendPush { request: push_req, receipt }) => {
                        let target_val = serde_json::to_value(&push_req.target);
                        let notif_val = serde_json::to_value(&push_req.notification);
                        match (target_val, notif_val) {
                            (Ok(target), Ok(notification)) => {
                                let request_id = push_req.request_id;
                                let frame = RelayControlFrame::Push {
                                    request_id: Some(request_id.clone()),
                                    public_key: None,
                                    proof: None,
                                    target: Some(target),
                                    notification: Some(notification),
                                };
                                match serde_json::to_string(&frame) {
                                    Ok(json) if json.len() <= RELAY_MAX_CONTROL_FRAME_BYTES => {
                                        if ws_write_tx.try_send(WsWriteCmd::Text(json)).is_err() {
                                            warn!(
                                                url = %normalized_url,
                                                "dropping relay.push: outbound queue full or closed"
                                            );
                                        } else if let Some(receipt) = receipt {
                                            push_receipts.retain(|_, sender| !sender.is_closed());
                                            push_receipts.insert(request_id, receipt);
                                        }
                                    }
                                    Ok(json) => {
                                        warn!(
                                            len = json.len(),
                                            max = RELAY_MAX_CONTROL_FRAME_BYTES,
                                            "dropping oversized relay.push control frame"
                                        );
                                    }
                                    Err(err) => {
                                        warn!(error = %err, "failed serializing relay.push frame");
                                    }
                                }
                            }
                            (Err(err), _) | (_, Err(err)) => {
                                warn!(error = %err, "failed encoding relay.push payload");
                            }
                        }
                    }
                    Some(RelayClientCommand::Shutdown(departure_state)) => {
                        requested_shutdown = true;
                        if let Some(lifecycle_state) = departure_state
                            && let Ok(json) = serde_json::to_string(&RelayControlFrame::HostState {
                                state: lifecycle_state,
                            })
                            && timeout(
                                Duration::from_millis(250),
                                ws_write_tx.send(WsWriteCmd::Text(json)),
                            )
                            .await
                            .is_err()
                        {
                            debug!("failed queuing relay.hostState during shutdown");
                        }
                        if timeout(Duration::from_millis(250), ws_write_tx.send(WsWriteCmd::Close))
                            .await
                            .is_err()
                        {
                            debug!("failed queuing WS close during shutdown");
                        }
                        break;
                    }
                    None => {
                        requested_shutdown = true;
                        if ws_write_tx.try_send(WsWriteCmd::Close).is_err() {
                            debug!("relay writer closed before shutdown close");
                        }
                        break;
                    }
                }
            }
            () = tokio::time::sleep_until(liveness_deadline) => {
                warn!(
                    url = %normalized_url,
                    timeout_secs = heartbeat_timeout.as_secs(),
                    "relay heartbeat timeout; reconnecting"
                );
                break;
            }
            _ = ping_tick.tick() => {
                if let Ok(ping_json) = serde_json::to_string(&RelayControlFrame::Ping)
                    && ws_write_tx.try_send(WsWriteCmd::Text(ping_json)).is_err()
                {
                    warn!(url = %normalized_url, "relay outbound queue congested on ping; reconnecting");
                    break;
                }
            }
            outbound = relay_out_rx.recv() => {
                let Some(out) = outbound else {
                    break;
                };
                match out {
                    RelayOutbound::Binary {
                        session,
                        generation,
                        ciphertext,
                    } => {
                        let matches_active = sessions
                            .get(&session)
                            .is_some_and(|entry| entry.generation == generation);
                        if !matches_active {
                            continue;
                        }
                        match encode_host_binary_frame(session, &ciphertext) {
                            Ok(framed) => {
                                if ws_write_tx.send(WsWriteCmd::Binary(framed)).await.is_err() {
                                    break;
                                }
                            }
                            Err(err) => {
                                warn!(session, error = %err, "failed encoding outbound host binary frame");
                            }
                        }
                    }
                    RelayOutbound::CloseSession {
                        session,
                        generation,
                    } => {
                        let matches_active = sessions
                            .get(&session)
                            .is_some_and(|entry| entry.generation == generation);
                        if matches_active {
                            let _removed = sessions.remove(&session);
                            if let Ok(close_json) = serde_json::to_string(&RelayControlFrame::Close { session })
                                && ws_write_tx.send(WsWriteCmd::Text(close_json)).await.is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            }
            incoming = ws_rx.next() => {
                let Some(Ok(message)) = incoming else {
                    break;
                };
                last_activity = Instant::now();

                match message {
                    Message::Binary(data) => {
                        match decode_host_binary_frame(&data) {
                            Ok((session, ciphertext)) => {
                                if let Some(entry) = sessions.get(&session) {
                                    match entry.inbound_tx.try_send(ciphertext.to_vec()) {
                                        Ok(()) => {}
                                        Err(mpsc::error::TrySendError::Full(_)) => {
                                            warn!(session, "evicting congested relay peer session");
                                            let _removed = sessions.remove(&session);
                                            if let Ok(close_json) = serde_json::to_string(&RelayControlFrame::Close { session })
                                                && ws_write_tx.try_send(WsWriteCmd::Text(close_json)).is_err()
                                            {
                                                break;
                                            }
                                        }
                                        Err(mpsc::error::TrySendError::Closed(_)) => {
                                            let _removed = sessions.remove(&session);
                                            if let Ok(close_json) = serde_json::to_string(&RelayControlFrame::Close { session })
                                                && ws_write_tx.try_send(WsWriteCmd::Text(close_json)).is_err()
                                            {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                warn!(url = %normalized_url, error = %err, "invalid relay binary frame; reconnecting");
                                break;
                            }
                        }
                    }
                    Message::Text(text) => {
                        match parse_control_frame_forward_compat(text.as_str()) {
                            Ok(ParsedRelayText::Known(RelayControlFrame::Open { session })) => {
                                if session == 0 {
                                    warn!(url = %normalized_url, "relay sent zero session id in relay.open");
                                    break;
                                }
                                let generation = next_session_gen;
                                next_session_gen = next_session_gen.wrapping_add(1);
                                spawn_relay_session(
                                    session,
                                    generation,
                                    &mut sessions,
                                    relay_out_tx.clone(),
                                    session_ctx.clone(),
                                );
                            }
                            Ok(ParsedRelayText::Known(RelayControlFrame::Close { session })) => {
                                let _removed = sessions.remove(&session);
                            }
                            Ok(ParsedRelayText::Known(RelayControlFrame::Pong)) => {}
                            Ok(ParsedRelayText::Known(RelayControlFrame::Ping)) => {
                                if let Ok(pong_json) = serde_json::to_string(&RelayControlFrame::Pong)
                                    && ws_write_tx.try_send(WsWriteCmd::Text(pong_json)).is_err()
                                {
                                    break;
                                }
                            }
                            Ok(ParsedRelayText::Known(RelayControlFrame::PushResult {
                                request_id,
                                status,
                                message,
                            })) => {
                                if let Some(receipt) = request_id.as_ref().and_then(|id| push_receipts.remove(id)) {
                                    let _sent = receipt.send(status);
                                }
                                debug!(
                                    url = %normalized_url,
                                    request_id = ?request_id,
                                    status = ?status,
                                    message = ?message,
                                    "received relay.pushResult"
                                );
                            }
                            Ok(ParsedRelayText::Known(RelayControlFrame::PushInvalid {
                                device_token,
                                reason,
                            })) => {
                                if let Some(token) =
                                    device_token.filter(|t| !t.trim().is_empty())
                                {
                                    let store = Arc::clone(&session_ctx.device_store);
                                    let reason_copy = reason.clone();
                                    tokio::spawn(async move {
                                        match tokio::task::spawn_blocking(move || {
                                            store.prune_apns_device_token(&token)
                                        })
                                        .await
                                        {
                                            Ok(Ok(pruned)) => {
                                                info!(
                                                    pruned,
                                                    reason = ?reason_copy,
                                                    "pruned invalid APNs device token reported by relay"
                                                );
                                            }
                                            Ok(Err(err)) => {
                                                warn!(
                                                    error = %err,
                                                    reason = ?reason_copy,
                                                    "failed pruning invalid APNs device token"
                                                );
                                            }
                                            Err(err) => {
                                                warn!(
                                                    error = %err,
                                                    "spawn_blocking failed while pruning APNs token"
                                                );
                                            }
                                        }
                                    });
                                }
                            }
                            Ok(ParsedRelayText::UnknownExtension(frame_type)) => {
                                debug!(frame_type, "ignoring forward-compatible unknown relay frame");
                            }
                            Ok(ParsedRelayText::Known(other)) => {
                                debug!(frame = ?other, "ignoring unexpected relay server control frame");
                            }
                            Err(err) => {
                                warn!(url = %normalized_url, error = %err, "invalid relay control frame; reconnecting");
                                break;
                            }
                        }
                    }
                    Message::Ping(payload) => {
                        if ws_write_tx.try_send(WsWriteCmd::Pong(payload)).is_err() {
                            debug!("relay writer queue full while queuing Pong");
                        }
                    }
                    Message::Pong(_) | Message::Frame(_) => {}
                    Message::Close(_) => break,
                }
            }
        }
    }

    // Drop every active relay session immediately so peer tasks see EOF and clear `online` status.
    sessions.clear();
    drop(ws_write_tx);
    if timeout(Duration::from_secs(1), writer_handle)
        .await
        .is_err()
    {
        debug!("relay writer task timed out while flushing on exit");
    }

    if requested_shutdown {
        AttemptOutcome::Shutdown
    } else {
        AttemptOutcome::Transient {
            was_connected: true,
        }
    }
}

fn spawn_relay_session(
    session: u32,
    generation: u64,
    sessions: &mut HashMap<u32, ActiveRelaySession>,
    relay_out_tx: mpsc::Sender<RelayOutbound>,
    session_ctx: SessionContext,
) {
    let (inbound_tx, inbound_rx) = mpsc::channel::<Vec<u8>>(64);
    let (session_out_tx, mut session_out_rx) = mpsc::channel::<SessionWireOut>(64);

    let _replaced = sessions.insert(
        session,
        ActiveRelaySession {
            generation,
            inbound_tx,
        },
    );

    tokio::spawn(async move {
        while let Some(cmd) = session_out_rx.recv().await {
            match cmd {
                SessionWireOut::Frame(ciphertext) => {
                    if relay_out_tx
                        .send(RelayOutbound::Binary {
                            session,
                            generation,
                            ciphertext,
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                SessionWireOut::Close => {
                    if relay_out_tx
                        .send(RelayOutbound::CloseSession {
                            session,
                            generation,
                        })
                        .await
                        .is_err()
                    {
                        debug!(
                            session,
                            generation, "relay closed before session close notice"
                        );
                    }
                    return;
                }
            }
        }
        if relay_out_tx
            .send(RelayOutbound::CloseSession {
                session,
                generation,
            })
            .await
            .is_err()
        {
            debug!(
                session,
                generation, "relay closed before session drop notice"
            );
        }
    });

    let link = BinarySessionLink::new(TransportChannel::Relay, inbound_rx, session_out_tx);
    tokio::spawn(async move {
        if let Err(err) = run_responder_session(link, session_ctx).await {
            debug!(session, generation, error = %err, "relay multiplexed session terminated");
        }
    });
}

enum RegResultError {
    AuthRejected(RelayResultStatus),
    Transient(&'static str),
}

async fn read_host_registration_result(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    normalized_url: &str,
    handshake_timeout: Duration,
) -> Result<RelayRegistrationInfo, RegResultError> {
    let deadline = Instant::now() + handshake_timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RegResultError::Transient("registration timeout"));
        }

        let next = timeout(remaining, ws.next())
            .await
            .map_err(|_| RegResultError::Transient("registration timeout"))?;

        match next {
            Some(Ok(Message::Text(text))) => {
                let frame = parse_control_frame(text.as_str())
                    .map_err(|_| RegResultError::Transient("invalid relay.result frame"))?;
                match frame {
                    RelayControlFrame::Result {
                        version,
                        status,
                        heartbeat_seconds,
                        capabilities,
                        extensions,
                    } => match status {
                        RelayResultStatus::Ok => {
                            return Ok(RelayRegistrationInfo {
                                normalized_url: normalized_url.to_owned(),
                                version,
                                heartbeat_seconds: heartbeat_seconds
                                    .unwrap_or(RELAY_HEARTBEAT_SECONDS),
                                capabilities: capabilities.unwrap_or_default(),
                                extensions,
                            });
                        }
                        RelayResultStatus::TokenRejected
                        | RelayResultStatus::Incompatible
                        | RelayResultStatus::InvalidRequest => {
                            return Err(RegResultError::AuthRejected(status));
                        }
                        RelayResultStatus::Busy | RelayResultStatus::Offline => {
                            return Err(RegResultError::Transient("relay busy or offline"));
                        }
                    },
                    _ => return Err(RegResultError::Transient("expected relay.result frame")),
                }
            }
            Some(Ok(Message::Ping(payload))) => {
                if !matches!(
                    timeout(remaining, ws.send(Message::Pong(payload))).await,
                    Ok(Ok(()))
                ) {
                    return Err(RegResultError::Transient("pong send failed"));
                }
            }
            Some(Ok(Message::Pong(_) | Message::Frame(_))) => continue,
            Some(Ok(Message::Binary(_))) => {
                return Err(RegResultError::Transient(
                    "unexpected binary frame before relay.result",
                ));
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                return Err(RegResultError::Transient("closed before relay.result"));
            }
        }
    }
}

enum ParsedRelayText {
    Known(RelayControlFrame),
    UnknownExtension(String),
}

fn parse_control_frame_forward_compat(text: &str) -> Result<ParsedRelayText, RelayFrameError> {
    if text.len() > RELAY_MAX_CONTROL_FRAME_BYTES {
        return Err(RelayFrameError::ControlFrameTooLarge { len: text.len() });
    }
    match parse_control_frame(text) {
        Ok(frame) => Ok(ParsedRelayText::Known(frame)),
        Err(original_err) => {
            let Ok(Value::Object(map)) = serde_json::from_str::<Value>(text) else {
                return Err(original_err);
            };
            let Some(frame_type) = map.get("type").and_then(Value::as_str) else {
                return Err(original_err);
            };
            let is_known_v1 = matches!(
                frame_type,
                "relay.probe"
                    | "relay.probeResult"
                    | "relay.host"
                    | "relay.peer"
                    | "relay.watch"
                    | "relay.result"
                    | "relay.open"
                    | "relay.close"
                    | "relay.ping"
                    | "relay.pong"
                    | "relay.hostState"
                    | "relay.status"
                    | "relay.push"
                    | "relay.pushResult"
                    | "relay.pushInvalid"
            );
            if is_known_v1 {
                Err(original_err)
            } else {
                Ok(ParsedRelayText::UnknownExtension(frame_type.to_owned()))
            }
        }
    }
}
