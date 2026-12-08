//! Remote Pigcode Host Noise IK initiator client (LAN direct WS & Relay v1)
//! supporting Desktop pairing (`device.pair`) and persistent authenticated JSON-RPC 2.0 sessions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pigcode_protocol::bots::{
    BotChangedParams, BotChannelChangedParams, BotChannelDispatchChangedParams,
    BotChannelMessageAppendedParams, BotConnectorChangedParams, BotConnectorPairingChangedParams,
    BotEstopChangedParams, BotItemChangedParams, BotLearningChangedParams,
    BotRoutineRunChangedParams, BotTaskChangedParams,
};
use pigcode_protocol::framing::{
    FrameReassembler, FramingError, encode_frames, encode_json_for_role,
};
use pigcode_protocol::methods::{
    self, AcpRegistryInstallParams, AcpRegistryInstallResult, AcpRegistryListParams,
    AcpRegistryListResult, AcpRegistryUninstallParams, AcpRegistryUninstallResult,
    AgentDeleteParams, AgentDeleteResult, AgentProbeParams, AgentProbeResult,
    CapabilitiesChangedParams, KbChangedParams, KbNoteChangedParams, KbSchemaChangedParams,
    McpDeleteParams, McpDeleteResult, McpImportParams, McpImportResult, McpListParams,
    McpListResult, McpProbeParams, McpProbeResult, McpToggleParams, McpToggleResult,
    McpUpsertParams, McpUpsertResult, ProjectChangedParams, RequestPendingParams,
    RequestResolvedParams, SkillDeleteParams, SkillDeleteResult, SkillImportParams,
    SkillImportResult, SkillListParams, SkillListResult, SkillReadParams, SkillReadResult,
    SkillToggleParams, SkillToggleResult, SkillUpsertParams, SkillUpsertResult,
    ThreadChangedParams, ThreadContextUsageParams, ThreadDeltaParams, ThreadEventParams,
    ThreadRewoundParams, desktop_only, notifications, shared,
};
use pigcode_protocol::noise::{
    NoiseError, NoiseHandshake, NoiseTransport, StaticPrivateKey, StaticPublicKey,
};
use pigcode_protocol::pairing::{
    DesktopPairPayload, HANDSHAKE_STEP_TIMEOUT_SECS, HandshakeControlFrame, NoiseMsg0Payload,
    NoiseMsg1Payload, PairingError, TransportChannel,
};
use pigcode_protocol::relay::{
    RELAY_PROTOCOL_VERSION, RELAY_WS_PATH, RelayControlFrame, RelayResultStatus,
    normalize_relay_url,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcMessage, RpcNotification, RpcRequest};
use pigcode_protocol::{
    DeviceId, DevicePlatform, DeviceRole, HostEvent, HostId, MAX_PROTOCOL_VERSION,
    MIN_PROTOCOL_VERSION,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use tracing::debug;
use url::Url;
use uuid::Uuid;

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
const ACP_REGISTRY_INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_HANDSHAKE_CONTROL_BYTES: usize = 32 * 1024;

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type RpcReply = oneshot::Sender<Result<Value, RpcError>>;

#[derive(Default)]
struct PendingCalls(Mutex<HashMap<String, RpcReply>>);

impl PendingCalls {
    // Only hold this lock for a map operation. Removing from Drop makes
    // cancellation safe even when a caller drops its future mid-request.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, RpcReply>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn register<'a>(&'a self, id: &'a str, reply: RpcReply) -> PendingCall<'a> {
        self.lock().insert(id.to_owned(), reply);
        PendingCall { calls: self, id }
    }

    fn finish(&self, id: &str, result: Result<Value, RpcError>) {
        let reply = self.lock().remove(id);
        if let Some(reply) = reply {
            drop(reply.send(result));
        }
    }
}

struct PendingCall<'a> {
    calls: &'a PendingCalls,
    id: &'a str,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.calls.lock().remove(self.id);
    }
}

struct QueuedRequest {
    id: String,
    frames: Vec<Vec<u8>>,
    started: Instant,
    timeout: Duration,
}

impl QueuedRequest {
    fn is_live(&self, pending: &PendingCalls) -> bool {
        self.started.elapsed() < self.timeout && pending.lock().contains_key(&self.id)
    }
}

/// Serializable credentials for reconnecting to a previously paired remote Pigcode Host.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHostCredentials {
    pub host_id: HostId,
    pub host_name: String,
    pub host_public_key: String,
    #[serde(default)]
    pub lan_addresses: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_revision: Option<String>,
    /// Persists explicit operator consent to dial `127.0.0.1` / `localhost` (e.g. SSH port
    /// forwarding) so reconnects and restarts keep working without weakening default guards.
    #[serde(default)]
    pub allow_insecure_loopback: bool,
}

impl std::fmt::Debug for RemoteHostCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteHostCredentials")
            .field("host_id", &self.host_id)
            .field("has_relay", &self.relay_url.is_some())
            .finish_non_exhaustive()
    }
}

/// Progress update emitted during an interactive 5-stage Desktop pairing handshake.
#[derive(Debug, Clone)]
pub enum RemotePairingUpdate {
    /// Connected to remote Host and verified proof; awaiting operator confirmation on Host.
    AwaitingApproval {
        host_name: String,
        verification_code: String,
        channel: TransportChannel,
    },
}

/// Metadata negotiated on `session.welcome` once a remote session enters `ready` state.
#[derive(Debug, Clone)]
pub struct RemoteSessionWelcome {
    pub protocol_version: u32,
    pub host_id: HostId,
    pub host_name: String,
    pub device_id: DeviceId,
    pub runtime: String,
    pub channel: TransportChannel,
    pub lan_addresses: Vec<String>,
    pub capabilities: Vec<String>,
}

/// Errors returned by [`RemoteRpcSession`] connection, pairing, or JSON-RPC calls.
#[derive(Debug, Error)]
pub enum RemoteClientError {
    #[error("pairing payload error: {0}")]
    Pairing(#[from] PairingError),
    #[error("invalid host public key: {0}")]
    Noise(#[from] NoiseError),
    #[error("framing error: {0}")]
    Framing(#[from] FramingError),
    #[error("invalid JSON frame: {0}")]
    Json(#[from] serde_json::Error),
    #[error("WebSocket transport error: {0}")]
    WebSocket(String),
    #[error("relay URL error: {0}")]
    RelayUrl(String),
    #[error("relay rejected peer admission: {0:?}")]
    RelayRejected(RelayResultStatus),
    #[error("connection failed across all LAN and Relay routes: {0}")]
    AllRoutesFailed(String),
    #[error("remote device has been revoked by the host")]
    DeviceRevoked,
    #[error("pairing rejected by host: {0}")]
    PairingRejected(String),
    #[error("incompatible protocol version range [{min}, {max}]")]
    IncompatibleVersion { min: u32, max: u32 },
    #[error("unexpected handshake control frame: {0}")]
    UnexpectedControlFrame(&'static str),
    #[error("remote operation timed out")]
    Timeout,
    #[error("remote session closed")]
    Closed,
    #[error("RPC error ({code:?}): {message}")]
    Rpc {
        code: ErrorCode,
        message: String,
        details: Option<Value>,
    },
}

impl RemoteClientError {
    /// Extracts structured [`KbConflictDetail`] when this error is an optimistic concurrency
    /// `ErrorCode::Conflict` response from `kb.note.update` / `kb.note.rename`.
    #[must_use]
    pub fn kb_conflict_detail(&self) -> Option<pigcode_protocol::kb::KbConflictDetail> {
        match self {
            Self::Rpc {
                code: ErrorCode::Conflict,
                details: Some(val),
                ..
            } => serde_json::from_value(val.clone()).ok(),
            _ => None,
        }
    }
}

/// Active authenticated JSON-RPC 2.0 session to one remote Pigcode Host (`DeviceRole::Desktop`).
#[derive(Debug, Clone)]
pub enum RemoteTerminalEvent {
    Output(pigcode_protocol::methods::TerminalOutputNotification),
    Exit(pigcode_protocol::methods::TerminalExitNotification),
}

#[derive(Clone)]
pub struct RemoteRpcSession {
    welcome: RemoteSessionWelcome,
    outbound_tx: mpsc::Sender<QueuedRequest>,
    pending: Arc<PendingCalls>,
    events_tx: broadcast::Sender<HostEvent>,
    terminal_events_tx: broadcast::Sender<RemoteTerminalEvent>,
    disconnected_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
}

impl std::fmt::Debug for RemoteRpcSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteRpcSession")
            .field("host_id", &self.welcome.host_id)
            .field("host_name", &self.welcome.host_name)
            .field("channel", &self.welcome.channel)
            .finish()
    }
}

impl RemoteRpcSession {
    /// Returns negotiated remote host identity and channel metadata.
    #[must_use]
    pub fn welcome(&self) -> &RemoteSessionWelcome {
        &self.welcome
    }

    /// Subscribes to live [`HostEvent`] push notifications decoded from remote JSON-RPC notifications.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.events_tx.subscribe()
    }

    pub fn subscribe_terminal_events(&self) -> broadcast::Receiver<RemoteTerminalEvent> {
        self.terminal_events_tx.subscribe()
    }

    /// Returns a watch receiver that turns `true` when the underlying remote transport disconnects.
    #[must_use]
    pub fn disconnected_rx(&self) -> watch::Receiver<bool> {
        self.disconnected_tx.subscribe()
    }

    /// Returns `true` if the session is still open.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        !*self.shutdown_tx.borrow() && !*self.disconnected_tx.borrow()
    }

    /// Closes the remote session cleanly.
    pub fn close(&self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }

    /// Sends a typed JSON-RPC 2.0 request and awaits the typed result.
    pub async fn call_typed<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
    ) -> Result<R, RemoteClientError> {
        self.call_typed_with_timeout(method, params, DEFAULT_RPC_TIMEOUT)
            .await
    }

    /// Sends a typed JSON-RPC 2.0 request with a custom timeout and awaits the typed result.
    pub async fn call_typed_with_timeout<P: Serialize, R: DeserializeOwned>(
        &self,
        method: &str,
        params: Option<&P>,
        rpc_timeout: Duration,
    ) -> Result<R, RemoteClientError> {
        let encoded_params = match params {
            Some(p) => Some(serde_json::to_value(p)?),
            None => None,
        };
        let raw = self
            .call_raw_with_timeout(method, encoded_params, rpc_timeout)
            .await?;
        Ok(serde_json::from_value(raw)?)
    }

    /// Sends a raw JSON-RPC 2.0 request and awaits its JSON result payload.
    pub async fn call_raw(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, RemoteClientError> {
        self.call_raw_with_timeout(method, params, DEFAULT_RPC_TIMEOUT)
            .await
    }

    /// Sends a raw JSON-RPC 2.0 request with an explicit timeout and awaits its JSON result payload.
    pub async fn call_raw_with_timeout(
        &self,
        method: &str,
        params: Option<Value>,
        rpc_timeout: Duration,
    ) -> Result<Value, RemoteClientError> {
        if !self.is_connected() {
            return Err(RemoteClientError::Closed);
        }
        let started = Instant::now();
        let mut shutdown = self.shutdown_tx.subscribe();
        let call = async {
            // Backpressure is part of the caller's timeout. Do not retain
            // reply senders for requests that have not acquired a queue slot.
            let permit = self
                .outbound_tx
                .reserve()
                .await
                .map_err(|_| RemoteClientError::Closed)?;
            let id = format!("rpc-{}", Uuid::new_v4().simple());
            let request = RpcRequest::new(id.clone(), method.to_owned(), params);
            let frames = encode_json_for_role(&request, DeviceRole::Desktop)?;
            if started.elapsed() >= rpc_timeout {
                return Err(RemoteClientError::Timeout);
            }
            let (reply_tx, reply_rx) = oneshot::channel();
            let _pending = self.pending.register(&id, reply_tx);
            if !self.is_connected() {
                return Err(RemoteClientError::Closed);
            }
            permit.send(QueuedRequest {
                id: id.clone(),
                frames,
                started,
                timeout: rpc_timeout,
            });
            reply_rx
                .await
                .map_err(|_| RemoteClientError::Closed)?
                .map_err(|err| RemoteClientError::Rpc {
                    code: err.code,
                    message: err.message,
                    details: err.details,
                })
        };
        tokio::select! {
            biased;
            _ = wait_true(&mut shutdown) => Err(RemoteClientError::Closed),
            result = timeout(rpc_timeout, call) => result.unwrap_or(Err(RemoteClientError::Timeout)),
        }
    }

    // -----------------------------------------------------------------------
    // Typed M3 Capability RPCs (Slice 1 MCP, Slice 2 Skills, Slice 3 ACP)
    // -----------------------------------------------------------------------

    pub async fn mcp_list(
        &self,
        params: &McpListParams,
    ) -> Result<McpListResult, RemoteClientError> {
        self.call_typed(shared::MCP_LIST, Some(params)).await
    }

    pub async fn mcp_upsert(
        &self,
        params: &McpUpsertParams,
    ) -> Result<McpUpsertResult, RemoteClientError> {
        self.call_typed(desktop_only::MCP_UPSERT, Some(params))
            .await
    }

    pub async fn mcp_toggle(
        &self,
        params: &McpToggleParams,
    ) -> Result<McpToggleResult, RemoteClientError> {
        self.call_typed(desktop_only::MCP_TOGGLE, Some(params))
            .await
    }

    pub async fn mcp_delete(
        &self,
        params: &McpDeleteParams,
    ) -> Result<McpDeleteResult, RemoteClientError> {
        self.call_typed(desktop_only::MCP_DELETE, Some(params))
            .await
    }

    pub async fn mcp_probe(
        &self,
        params: &McpProbeParams,
    ) -> Result<McpProbeResult, RemoteClientError> {
        self.call_typed(desktop_only::MCP_PROBE, Some(params)).await
    }

    pub async fn mcp_import(
        &self,
        params: &McpImportParams,
    ) -> Result<McpImportResult, RemoteClientError> {
        self.call_typed(desktop_only::MCP_IMPORT, Some(params))
            .await
    }

    pub async fn skill_list(
        &self,
        params: &SkillListParams,
    ) -> Result<SkillListResult, RemoteClientError> {
        self.call_typed(shared::SKILL_LIST, Some(params)).await
    }

    pub async fn skill_read(
        &self,
        params: &SkillReadParams,
    ) -> Result<SkillReadResult, RemoteClientError> {
        self.call_typed(desktop_only::SKILL_READ, Some(params))
            .await
    }

    pub async fn skill_upsert(
        &self,
        params: &SkillUpsertParams,
    ) -> Result<SkillUpsertResult, RemoteClientError> {
        self.call_typed(desktop_only::SKILL_UPSERT, Some(params))
            .await
    }

    pub async fn skill_toggle(
        &self,
        params: &SkillToggleParams,
    ) -> Result<SkillToggleResult, RemoteClientError> {
        self.call_typed(desktop_only::SKILL_TOGGLE, Some(params))
            .await
    }

    pub async fn skill_delete(
        &self,
        params: &SkillDeleteParams,
    ) -> Result<SkillDeleteResult, RemoteClientError> {
        self.call_typed(desktop_only::SKILL_DELETE, Some(params))
            .await
    }

    pub async fn skill_import(
        &self,
        params: &SkillImportParams,
    ) -> Result<SkillImportResult, RemoteClientError> {
        self.call_typed(desktop_only::SKILL_IMPORT, Some(params))
            .await
    }

    pub async fn agent_delete(
        &self,
        params: &AgentDeleteParams,
    ) -> Result<AgentDeleteResult, RemoteClientError> {
        self.call_typed(desktop_only::AGENT_DELETE, Some(params))
            .await
    }

    pub async fn agent_probe(
        &self,
        params: &AgentProbeParams,
    ) -> Result<AgentProbeResult, RemoteClientError> {
        self.call_typed(desktop_only::AGENT_PROBE, Some(params))
            .await
    }

    pub async fn acp_registry_list(
        &self,
        params: &AcpRegistryListParams,
    ) -> Result<AcpRegistryListResult, RemoteClientError> {
        self.call_typed(desktop_only::ACP_REGISTRY_LIST, Some(params))
            .await
    }

    pub async fn acp_registry_install(
        &self,
        params: &AcpRegistryInstallParams,
    ) -> Result<AcpRegistryInstallResult, RemoteClientError> {
        self.call_typed_with_timeout(
            desktop_only::ACP_REGISTRY_INSTALL,
            Some(params),
            ACP_REGISTRY_INSTALL_TIMEOUT,
        )
        .await
    }

    pub async fn acp_registry_uninstall(
        &self,
        params: &AcpRegistryUninstallParams,
    ) -> Result<AcpRegistryUninstallResult, RemoteClientError> {
        self.call_typed(desktop_only::ACP_REGISTRY_UNINSTALL, Some(params))
            .await
    }

    /// Pairs this Desktop device with a remote Host using a `DesktopPairPayload` (from
    /// `pigcode://pair?...` URI or JSON), emitting the 6-digit verification code once awaiting
    /// Host approval, and returns both persistent [`RemoteHostCredentials`] and the live session.
    pub async fn pair_desktop(
        local_private_key: &StaticPrivateKey,
        device_name: &str,
        payload: &DesktopPairPayload,
        allow_insecure_loopback: bool,
        on_update: impl Fn(RemotePairingUpdate) + Send + Sync,
    ) -> Result<(RemoteHostCredentials, Self), RemoteClientError> {
        payload.validate(None, allow_insecure_loopback)?;
        let host_public = StaticPublicKey::from_base64url(&payload.host_key)?;
        let host_id = host_public.to_host_id();

        let (mut ws, channel) = dial_best_route(
            &payload.lan_addresses,
            payload.relay_url.as_deref(),
            payload.relay_token.as_deref(),
            &host_id,
            allow_insecure_loopback,
        )
        .await?;

        let msg0_payload = NoiseMsg0Payload::DevicePair {
            device_name: device_name.to_owned(),
            role: DeviceRole::Desktop,
            platform: current_desktop_platform(),
            secret: payload.secret.clone(),
        };
        let mut hs = NoiseHandshake::new_initiator(local_private_key, &host_public)?;
        let msg0 = hs.write_message(&serde_json::to_vec(&msg0_payload)?)?;
        send_binary(&mut ws, msg0).await?;

        let step_timeout = Duration::from_secs(HANDSHAKE_STEP_TIMEOUT_SECS);
        let msg1 = recv_binary_with_timeout(&mut ws, step_timeout).await?;
        let msg1_plain = hs.read_message(&msg1)?;
        check_msg1_revocation(&msg1_plain)?;

        let mut transport = hs.into_transport()?;
        let verification_code = transport.verification_code().to_owned();

        // Stage 2: proof (`device.confirm`)
        send_encrypted_control(
            &mut ws,
            &mut transport,
            &HandshakeControlFrame::DeviceConfirm,
        )
        .await?;

        let mut ctrl_reassembler = FrameReassembler::new(MAX_HANDSHAKE_CONTROL_BYTES);
        let check_frame =
            recv_encrypted_control(&mut ws, &mut transport, &mut ctrl_reassembler, step_timeout)
                .await?;
        match check_frame {
            HandshakeControlFrame::DeviceCheck => {}
            HandshakeControlFrame::DeviceRejected { reason } => {
                return Err(RemoteClientError::PairingRejected(
                    reason.unwrap_or_else(|| "rejected".into()),
                ));
            }
            _ => {
                return Err(RemoteClientError::UnexpectedControlFrame(
                    "expected device.check",
                ));
            }
        }

        on_update(RemotePairingUpdate::AwaitingApproval {
            host_name: payload.host_name.clone(),
            verification_code,
            channel,
        });

        // Stage 3: approval (`device.approved` or `device.rejected`) — allow up to 3 minutes for user confirm.
        let approval_frame = recv_encrypted_control(
            &mut ws,
            &mut transport,
            &mut ctrl_reassembler,
            Duration::from_secs(200),
        )
        .await?;
        let (approved_host_id, approved_host_name, relay_revision) = match approval_frame {
            HandshakeControlFrame::DeviceApproved {
                host_id,
                host_name,
                relay_revision,
            } => (host_id, host_name, relay_revision),
            HandshakeControlFrame::DeviceRejected { reason } => {
                return Err(RemoteClientError::PairingRejected(
                    reason.unwrap_or_else(|| "pairing rejected".into()),
                ));
            }
            HandshakeControlFrame::DeviceRevoked => return Err(RemoteClientError::DeviceRevoked),
            _ => {
                return Err(RemoteClientError::UnexpectedControlFrame(
                    "expected device.approved",
                ));
            }
        };

        // Stage 4: hello -> welcome
        let welcome = complete_hello_stage(
            &mut ws,
            &mut transport,
            &mut ctrl_reassembler,
            channel,
            step_timeout,
        )
        .await?;

        // Preserve the pairing payload's reachable LAN addresses first (e.g. an SSH tunnel
        // `127.0.0.1` forward) and append any newly advertised `welcome.lan_addresses` without duplicates.
        let mut lan_addresses = Vec::new();
        for addr in payload
            .lan_addresses
            .iter()
            .chain(welcome.lan_addresses.iter())
        {
            if !lan_addresses.iter().any(|existing| existing == addr) {
                lan_addresses.push(addr.clone());
            }
        }

        let creds = RemoteHostCredentials {
            host_id: approved_host_id,
            host_name: approved_host_name,
            host_public_key: payload.host_key.clone(),
            lan_addresses,
            relay_url: payload.relay_url.clone(),
            relay_token: payload.relay_token.clone(),
            relay_revision: Some(relay_revision),
            allow_insecure_loopback,
        };
        let session = spawn_ready_session(ws, transport, welcome);
        Ok((creds, session))
    }

    /// Reconnects to an already-paired remote Host (`device.connect`), racing/falling back across
    /// LAN addresses first and then Relay.
    pub async fn connect_desktop(
        local_private_key: &StaticPrivateKey,
        creds: &RemoteHostCredentials,
        allow_insecure_loopback: bool,
    ) -> Result<Self, RemoteClientError> {
        let host_public = StaticPublicKey::from_base64url(&creds.host_public_key)?;
        let (mut ws, channel) = dial_best_route(
            &creds.lan_addresses,
            creds.relay_url.as_deref(),
            creds.relay_token.as_deref(),
            &creds.host_id,
            allow_insecure_loopback || creds.allow_insecure_loopback,
        )
        .await?;

        let msg0_payload = NoiseMsg0Payload::DeviceConnect {
            revocation_notice: Some(true),
        };
        let mut hs = NoiseHandshake::new_initiator(local_private_key, &host_public)?;
        let msg0 = hs.write_message(&serde_json::to_vec(&msg0_payload)?)?;
        send_binary(&mut ws, msg0).await?;

        let step_timeout = Duration::from_secs(HANDSHAKE_STEP_TIMEOUT_SECS);
        let msg1 = recv_binary_with_timeout(&mut ws, step_timeout).await?;
        let msg1_plain = hs.read_message(&msg1)?;
        check_msg1_revocation(&msg1_plain)?;

        let mut transport = hs.into_transport()?;
        let mut ctrl_reassembler = FrameReassembler::new(MAX_HANDSHAKE_CONTROL_BYTES);
        let welcome = complete_hello_stage(
            &mut ws,
            &mut transport,
            &mut ctrl_reassembler,
            channel,
            step_timeout,
        )
        .await?;

        Ok(spawn_ready_session(ws, transport, welcome))
    }
}

/// Decodes a canonical JSON-RPC 2.0 server notification into a strongly-typed [`HostEvent`].
#[must_use]
pub fn notification_to_host_event(notification: &RpcNotification) -> Option<HostEvent> {
    let params = notification.params.clone();
    match notification.method.as_str() {
        notifications::PROJECT_CHANGED => {
            let p: ProjectChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ProjectChanged {
                project: p.project,
                removed: p.removed.unwrap_or(false),
            })
        }
        notifications::THREAD_CHANGED => {
            let p: ThreadChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ThreadChanged { thread: p.thread })
        }
        notifications::THREAD_EVENT => {
            let p: ThreadEventParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ThreadEvent { event: p.event })
        }
        notifications::THREAD_DELTA => {
            let p: ThreadDeltaParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ThreadDelta {
                thread_id: p.thread_id,
                run_id: p.run_id,
                revision: p.revision,
                kind: p.kind,
                delta: p.delta,
                tool_id: p.tool_id,
            })
        }
        notifications::THREAD_CONTEXT_USAGE => {
            let p: ThreadContextUsageParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ThreadContextUsageUpdated {
                thread_id: p.thread_id,
                usage: p.usage,
            })
        }
        notifications::THREAD_REWOUND => {
            let p: ThreadRewoundParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::ThreadRewound {
                thread_id: p.thread_id,
                before_seq: p.before_seq,
                latest_seq: p.latest_seq,
            })
        }
        notifications::REQUEST_PENDING => {
            let p: RequestPendingParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::RequestPending { request: p.request })
        }
        notifications::REQUEST_RESOLVED => {
            let p: RequestResolvedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::RequestResolved {
                request_id: p.request_id,
                thread_id: p.thread_id,
                run_id: p.run_id,
                state: p.state,
            })
        }
        notifications::CAPABILITIES_CHANGED => {
            let p: CapabilitiesChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::CapabilitiesChanged {
                kind: p.kind,
                project_id: p.project_id,
            })
        }
        notifications::BOT_CHANGED => {
            let p: BotChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotChanged {
                bot: p.bot,
                removed: p.removed,
            })
        }
        notifications::BOT_TASK_CHANGED => {
            let p: BotTaskChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotTaskChanged { task: p.task })
        }
        notifications::BOT_ITEM_CHANGED => {
            let p: BotItemChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotItemChanged { item: p.item })
        }
        notifications::BOT_ROUTINE_RUN_CHANGED => {
            let p: BotRoutineRunChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotRoutineRunChanged {
                bot_id: p.bot_id,
                run: p.run,
            })
        }
        notifications::BOT_ESTOP_CHANGED => {
            let p: BotEstopChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotEstopChanged { estop: p.estop })
        }
        notifications::BOT_LEARNING_CHANGED => {
            let p: BotLearningChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotLearningChanged {
                proposal: p.proposal,
            })
        }
        notifications::BOT_CONNECTOR_CHANGED => {
            let p: BotConnectorChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotConnectorChanged {
                connector: p.connector,
                removed: p.removed,
            })
        }
        notifications::BOT_CONNECTOR_PAIRING_CHANGED => {
            let p: BotConnectorPairingChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotConnectorPairingChanged { request: p.request })
        }
        notifications::BOT_CHANNEL_CHANGED => {
            let p: BotChannelChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotChannelChanged {
                channel: p.channel,
                removed: p.removed,
            })
        }
        notifications::BOT_CHANNEL_MESSAGE_APPENDED => {
            let p: BotChannelMessageAppendedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotChannelMessageAppended { message: p.message })
        }
        notifications::BOT_CHANNEL_DISPATCH_CHANGED => {
            let p: BotChannelDispatchChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::BotChannelDispatchChanged {
                dispatch: p.dispatch,
            })
        }
        notifications::KB_CHANGED => {
            let p: KbChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::KbChanged {
                kb_id: p.kb_id,
                kind: p.kind,
                kb: p.kb,
                indexed_notes: p.indexed_notes,
                total_notes: p.total_notes,
            })
        }
        notifications::KB_NOTE_CHANGED => {
            let p: KbNoteChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::KbNoteChanged {
                kb_id: p.kb_id,
                note_key: p.note_key,
                rel_path: p.rel_path,
                previous_rel_path: p.previous_rel_path,
                revision: p.revision,
                kind: p.kind,
                actor: p.actor,
                batch_group_id: p.batch_group_id,
            })
        }
        notifications::KB_SCHEMA_CHANGED => {
            let p: KbSchemaChangedParams = serde_json::from_value(params).ok()?;
            Some(HostEvent::KbSchemaChanged {
                kb_id: p.kb_id,
                kind: p.kind,
                slug: p.slug,
                removed: p.removed,
            })
        }
        _ => None,
    }
}

/// Returns the current Desktop OS platform enum for pairing handshakes.
#[must_use]
pub const fn current_desktop_platform() -> DevicePlatform {
    if cfg!(target_os = "macos") {
        DevicePlatform::Macos
    } else if cfg!(target_os = "windows") {
        DevicePlatform::Windows
    } else {
        DevicePlatform::Linux
    }
}

async fn dial_best_route(
    lan_addresses: &[String],
    relay_url: Option<&str>,
    relay_token: Option<&str>,
    host_id: &HostId,
    allow_insecure_loopback: bool,
) -> Result<(WsStream, TransportChannel), RemoteClientError> {
    let mut last_err = String::from("no LAN or Relay endpoint configured");

    // 1. Prefer LAN direct WebSocket connections first (short connect timeout so WAN falls back fast).
    for addr in lan_addresses {
        match timeout(Duration::from_secs(3), connect_async(addr)).await {
            Ok(Ok((ws, _))) => return Ok((ws, TransportChannel::Lan)),
            Ok(Err(err)) => {
                last_err = format!("LAN `{addr}`: {err}");
                debug!(addr = %addr, error = %err, "LAN connect attempt failed");
            }
            Err(_) => {
                last_err = format!("LAN `{addr}`: timed out");
            }
        }
    }

    // 2. Fall back to blind Relay v1 (`GET /ws/v1/connect` + `relay.peer` routing frame).
    if let (Some(url_str), Some(token)) = (relay_url, relay_token) {
        let normalized = normalize_relay_url(url_str, allow_insecure_loopback)
            .map_err(|err| RemoteClientError::RelayUrl(err.to_string()))?;
        let parsed_url =
            Url::parse(&normalized).map_err(|err| RemoteClientError::RelayUrl(err.to_string()))?;
        let ws_url = build_relay_ws_url(&parsed_url)?;
        match timeout(DEFAULT_CONNECT_TIMEOUT, connect_async(ws_url.as_str())).await {
            Ok(Ok((mut ws, _))) => {
                let peer_frame = RelayControlFrame::Peer {
                    version: RELAY_PROTOCOL_VERSION,
                    token: token.to_owned(),
                    host_id: host_id.clone(),
                };
                let encoded = serde_json::to_string(&peer_frame)?;
                ws.send(Message::Text(encoded.into()))
                    .await
                    .map_err(|e| RemoteClientError::WebSocket(e.to_string()))?;

                let reply_raw = recv_text_with_timeout(
                    &mut ws,
                    Duration::from_secs(HANDSHAKE_STEP_TIMEOUT_SECS),
                )
                .await?;
                let reply: RelayControlFrame = serde_json::from_str(&reply_raw)?;
                match reply {
                    RelayControlFrame::Result {
                        status: RelayResultStatus::Ok,
                        ..
                    } => return Ok((ws, TransportChannel::Relay)),
                    RelayControlFrame::Result { status, .. } => {
                        return Err(RemoteClientError::RelayRejected(status));
                    }
                    _ => {
                        return Err(RemoteClientError::UnexpectedControlFrame(
                            "expected relay.result",
                        ));
                    }
                }
            }
            Ok(Err(err)) => {
                last_err = format!("Relay `{ws_url}`: {err}");
            }
            Err(_) => {
                last_err = format!("Relay `{ws_url}`: timed out");
            }
        }
    }

    Err(RemoteClientError::AllRoutesFailed(last_err))
}

fn build_relay_ws_url(base_http_or_ws: &Url) -> Result<Url, RemoteClientError> {
    let mut url = base_http_or_ws.clone();
    let next_scheme = match url.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" => "ws",
        other => {
            return Err(RemoteClientError::RelayUrl(format!(
                "unsupported relay scheme `{other}`"
            )));
        }
    };
    url.set_scheme(next_scheme)
        .map_err(|()| RemoteClientError::RelayUrl("failed to switch scheme to ws/wss".into()))?;
    url.set_path(RELAY_WS_PATH);
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

fn check_msg1_revocation(msg1_plain: &[u8]) -> Result<(), RemoteClientError> {
    if msg1_plain.is_empty() {
        return Ok(());
    }
    if let Ok(NoiseMsg1Payload::DeviceRevoked) =
        serde_json::from_slice::<NoiseMsg1Payload>(msg1_plain)
    {
        return Err(RemoteClientError::DeviceRevoked);
    }
    Ok(())
}

async fn complete_hello_stage(
    ws: &mut WsStream,
    transport: &mut NoiseTransport,
    ctrl_reassembler: &mut FrameReassembler,
    channel: TransportChannel,
    step_timeout: Duration,
) -> Result<RemoteSessionWelcome, RemoteClientError> {
    let hello = HandshakeControlFrame::SessionHello {
        min_version: MIN_PROTOCOL_VERSION,
        max_version: MAX_PROTOCOL_VERSION,
        role: DeviceRole::Desktop,
        capabilities: methods::RESERVED_EXTENSION_NAMESPACES
            .iter()
            .map(|ns| (*ns).to_owned())
            .collect(),
    };
    send_encrypted_control(ws, transport, &hello).await?;

    let frame = recv_encrypted_control(ws, transport, ctrl_reassembler, step_timeout).await?;
    match frame {
        HandshakeControlFrame::SessionWelcome {
            version,
            host_id,
            host_name,
            device_id,
            runtime,
            capabilities,
            lan_addresses,
            ..
        } => Ok(RemoteSessionWelcome {
            protocol_version: version,
            host_id,
            host_name,
            device_id,
            runtime,
            channel,
            lan_addresses,
            capabilities,
        }),
        HandshakeControlFrame::SessionIncompatible {
            min_version,
            max_version,
        } => Err(RemoteClientError::IncompatibleVersion {
            min: min_version,
            max: max_version,
        }),
        HandshakeControlFrame::DeviceRevoked => Err(RemoteClientError::DeviceRevoked),
        _ => Err(RemoteClientError::UnexpectedControlFrame(
            "expected session.welcome",
        )),
    }
}

fn spawn_ready_session(
    ws: WsStream,
    mut transport: NoiseTransport,
    welcome: RemoteSessionWelcome,
) -> RemoteRpcSession {
    let (outbound_tx, mut outbound_rx) = mpsc::channel::<QueuedRequest>(256);
    let pending = Arc::new(PendingCalls::default());
    let (events_tx, _) = broadcast::channel::<HostEvent>(512);
    let (terminal_events_tx, _) = broadcast::channel::<RemoteTerminalEvent>(256);
    let (disconnected_tx, _) = watch::channel(false);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

    let pending_bg = Arc::clone(&pending);
    let events_bg = events_tx.clone();
    let terminal_events_bg = terminal_events_tx.clone();
    let disconnected_bg = disconnected_tx.clone();

    let _join = tokio::spawn(async move {
        let (mut ws_sink, mut ws_stream) = ws.split();
        let mut reassembler = FrameReassembler::for_role(DeviceRole::Desktop);

        loop {
            tokio::select! {
                _ = wait_true(&mut shutdown_rx) => {
                    drop(timeout(Duration::from_millis(500), ws_sink.send(Message::Close(None))).await);
                    break;
                }
                maybe_out = outbound_rx.recv() => {
                    let Some(msg) = maybe_out else {
                        break;
                    };
                    // A cancelled or timed-out command must not start later
                    // when the queue unblocks. Once encryption begins, finish
                    // all fragments in order or discard the entire transport.
                    if !msg.is_live(&pending_bg) {
                        continue;
                    }
                    let send = async {
                        for frame in msg.frames {
                            let Ok(ct) = transport.encrypt(&frame) else { return false };
                            if ws_sink.send(Message::Binary(ct.into())).await.is_err() {
                                return false;
                            }
                        }
                        true
                    };
                    if !send_or_shutdown(send, &mut shutdown_rx).await {
                        break;
                    }
                }
                maybe_in = ws_stream.next() => {
                    let Some(Ok(ws_msg)) = maybe_in else {
                        break;
                    };
                    match ws_msg {
                        Message::Binary(bytes) => {
                            let Ok(plain) = transport.decrypt(&bytes) else {
                                break;
                            };
                            let Ok(maybe_logical) = reassembler.push_frame(&plain) else {
                                break;
                            };
                            let Some(logical) = maybe_logical else {
                                continue;
                            };
                            if let Ok(HandshakeControlFrame::DeviceRevoked) =
                                serde_json::from_slice::<HandshakeControlFrame>(&logical)
                            {
                                break;
                            }
                            let Ok(rpc_msg) = serde_json::from_slice::<RpcMessage>(&logical) else {
                                continue;
                            };
                            match rpc_msg {
                                RpcMessage::Success(ok) => pending_bg.finish(&ok.id, Ok(ok.result)),
                                RpcMessage::Failure(fail) => pending_bg.finish(&fail.id, Err(fail.error)),
                                RpcMessage::Notification(notif) => {
                                    match notif.method.as_str() {
                                        pigcode_protocol::methods::notifications::TERMINAL_OUTPUT => {
                                            if let Ok(output) = serde_json::from_value(notif.params) {
                                                drop(terminal_events_bg.send(RemoteTerminalEvent::Output(output)));
                                            }
                                        }
                                        pigcode_protocol::methods::notifications::TERMINAL_EXIT => {
                                            if let Ok(exit) = serde_json::from_value(notif.params) {
                                                drop(terminal_events_bg.send(RemoteTerminalEvent::Exit(exit)));
                                            }
                                        }
                                        _ => if let Some(event) = notification_to_host_event(&notif) {
                                            drop(events_bg.send(event));
                                        }
                                    }
                                }
                                RpcMessage::Request(_) => {}
                            }
                        }
                        Message::Text(txt) => {
                            if let Ok(RelayControlFrame::Ping) = serde_json::from_str(&txt)
                                && let Ok(pong) = serde_json::to_string(&RelayControlFrame::Pong)
                            {
                                let send = async { ws_sink.send(Message::Text(pong.into())).await.is_ok() };
                                if !send_or_shutdown(send, &mut shutdown_rx).await {
                                    break;
                                }
                            }
                        }
                        Message::Ping(payload) => {
                            let send = async { ws_sink.send(Message::Pong(payload)).await.is_ok() };
                            if !send_or_shutdown(send, &mut shutdown_rx).await {
                                break;
                            }
                        }
                        Message::Close(_) => break,
                        Message::Pong(_) | Message::Frame(_) => {}
                    }
                }
            }
        }

        let _prev = disconnected_bg.send_replace(true);
        outbound_rx.close();
        pending_bg.lock().clear();
    });

    RemoteRpcSession {
        welcome,
        outbound_tx,
        pending,
        events_tx,
        terminal_events_tx,
        disconnected_tx,
        shutdown_tx,
    }
}

async fn send_or_shutdown(
    send: impl std::future::Future<Output = bool>,
    shutdown: &mut watch::Receiver<bool>,
) -> bool {
    tokio::select! {
        biased;
        _ = wait_true(shutdown) => false,
        sent = timeout(DEFAULT_RPC_TIMEOUT, send) => sent.unwrap_or(false),
    }
}

async fn wait_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn send_binary(ws: &mut WsStream, bytes: Vec<u8>) -> Result<(), RemoteClientError> {
    ws.send(Message::Binary(bytes.into()))
        .await
        .map_err(|e| RemoteClientError::WebSocket(e.to_string()))
}

async fn recv_binary_with_timeout(
    ws: &mut WsStream,
    limit: Duration,
) -> Result<Vec<u8>, RemoteClientError> {
    let fut = async {
        while let Some(item) = ws.next().await {
            let msg = item.map_err(|e| RemoteClientError::WebSocket(e.to_string()))?;
            match msg {
                Message::Binary(bytes) => return Ok(bytes.to_vec()),
                Message::Ping(p) => {
                    drop(ws.send(Message::Pong(p)).await);
                }
                Message::Text(txt) => {
                    if let Ok(RelayControlFrame::Ping) = serde_json::from_str(&txt)
                        && let Ok(pong) = serde_json::to_string(&RelayControlFrame::Pong)
                    {
                        drop(ws.send(Message::Text(pong.into())).await);
                    }
                }
                Message::Close(_) => return Err(RemoteClientError::Closed),
                Message::Pong(_) | Message::Frame(_) => {}
            }
        }
        Err(RemoteClientError::Closed)
    };
    timeout(limit, fut)
        .await
        .map_err(|_| RemoteClientError::Timeout)?
}

async fn recv_text_with_timeout(
    ws: &mut WsStream,
    limit: Duration,
) -> Result<String, RemoteClientError> {
    let fut = async {
        while let Some(item) = ws.next().await {
            let msg = item.map_err(|e| RemoteClientError::WebSocket(e.to_string()))?;
            match msg {
                Message::Text(txt) => return Ok(txt.to_string()),
                Message::Ping(p) => {
                    drop(ws.send(Message::Pong(p)).await);
                }
                Message::Close(_) => return Err(RemoteClientError::Closed),
                _ => {}
            }
        }
        Err(RemoteClientError::Closed)
    };
    timeout(limit, fut)
        .await
        .map_err(|_| RemoteClientError::Timeout)?
}

async fn send_encrypted_control(
    ws: &mut WsStream,
    transport: &mut NoiseTransport,
    frame: &HandshakeControlFrame,
) -> Result<(), RemoteClientError> {
    let bytes = serde_json::to_vec(frame)?;
    let chunks = encode_frames(&bytes, MAX_HANDSHAKE_CONTROL_BYTES)?;
    for chunk in chunks {
        let ct = transport.encrypt(&chunk)?;
        send_binary(ws, ct).await?;
    }
    Ok(())
}

async fn recv_encrypted_control(
    ws: &mut WsStream,
    transport: &mut NoiseTransport,
    reassembler: &mut FrameReassembler,
    limit: Duration,
) -> Result<HandshakeControlFrame, RemoteClientError> {
    let fut = async {
        loop {
            let ct = recv_binary_with_timeout(ws, limit).await?;
            let plain = transport.decrypt(&ct)?;
            if let Some(logical) = reassembler.push_frame(&plain)? {
                let frame: HandshakeControlFrame = serde_json::from_slice(&logical)?;
                return Ok(frame);
            }
        }
    };
    timeout(limit, fut)
        .await
        .map_err(|_| RemoteClientError::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::bots::{
        BotAvatarConfig, BotChannelAuthorKind, BotChannelId, BotChannelMessage,
        BotChannelMessageId, BotChannelSummary, BotConnectorConnectionState, BotConnectorId,
        BotConnectorKind, BotConnectorPairingStatus, BotConnectorPairingSummary,
        BotConnectorSummary, BotConnectorTransport, BotEstopStatus, BotId, BotItemId,
        BotItemStatus, BotItemSummary, BotLearningId, BotLearningKind, BotLearningProposal,
        BotLearningStatus, BotPermissionLevel, BotRoutineId, BotRoutineRunId, BotRoutineRunStatus,
        BotRoutineRunSummary, BotSummary, BotTaskState, BotTaskSummary,
    };
    use pigcode_protocol::{ProjectId, RunId, ThreadId, WorktreeId};

    #[test]
    fn notification_to_host_event_decodes_all_bot_notifications() {
        let bot = BotSummary {
            id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            slug: "ops".into(),
            name: "Ops Bot".into(),
            title: "On-call".into(),
            description: "Monitors alerts".into(),
            avatar: BotAvatarConfig::default(),
            default_agent_id: "claude".into(),
            default_instance_id: None,
            default_model_id: None,
            home_thread_id: Some(ThreadId("th_home".into())),
            permission_level: BotPermissionLevel::Workspace,
            paused: false,
            needs_you_count: 1,
            active_task_count: 1,
            main_unread: true,
            side_unread_dot: false,
            last_preview: Some("Alert triggered".into()),
            updated_at: "2026-12-05T11:30:00Z".into(),
        };
        let task = BotTaskSummary {
            thread_id: ThreadId("th_side_1".into()),
            bot_id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            title: "Investigate alert".into(),
            state: BotTaskState::Running,
            hold_reason: None,
            project_id: Some(ProjectId("proj_1".into())),
            worktree_id: Some(WorktreeId("wt_1".into())),
            routine_id: Some(BotRoutineId("rtn_01".into())),
            is_archived_topic: false,
            has_conversation: Some(true),
            unread: true,
            updated_at: "2026-12-05T11:31:00Z".into(),
        };
        let item = BotItemSummary {
            id: BotItemId("item_01".into()),
            bot_id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            number: 1,
            title: "Approve rollback".into(),
            description: "Error rate spiked".into(),
            status: BotItemStatus::NeedsYou,
            source: "routine".into(),
            thread_id: Some(ThreadId("th_side_1".into())),
            question: None,
            wait_reason: None,
            close_note: None,
            snoozed_until: None,
            version: 1,
            created_at: "2026-12-05T11:30:00Z".into(),
            updated_at: "2026-12-05T11:31:00Z".into(),
        };
        let run = BotRoutineRunSummary {
            id: BotRoutineRunId("rrun_01".into()),
            routine_id: BotRoutineId("rtn_01".into()),
            scheduled_instant: "2026-12-05T11:30:00Z".into(),
            run_id: Some(RunId("run_01".into())),
            status: BotRoutineRunStatus::Notified,
            summary: Some("Escalated".into()),
            started_at: "2026-12-05T11:30:01Z".into(),
            finished_at: Some("2026-12-05T11:30:10Z".into()),
        };
        let estop = BotEstopStatus {
            engaged: true,
            reason: Some("maintenance".into()),
            updated_at: Some("2026-12-05T11:32:00Z".into()),
        };
        let proposal = BotLearningProposal {
            id: BotLearningId("lrn_01".into()),
            bot_id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            kind: BotLearningKind::MemoryAdd,
            status: BotLearningStatus::Pending,
            title: "Use pnpm".into(),
            target_doc: "MEMORY.md".into(),
            summary: "Repo uses pnpm".into(),
            old_text: None,
            proposed_text: "Always run pnpm test".into(),
            skill_slug: None,
            skill_description: None,
            fact_hash: "h1".into(),
            source_thread_id: None,
            decision_note: None,
            created_at: "2026-12-05T11:32:00Z".into(),
            updated_at: "2026-12-05T11:32:00Z".into(),
            decided_at: None,
        };
        let connector = BotConnectorSummary {
            id: BotConnectorId("conn_01".into()),
            bot_id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            kind: BotConnectorKind::Telegram,
            transport: BotConnectorTransport::Outbound,
            name: "Ops TG".into(),
            enabled: true,
            route_token: None,
            inbound_url: None,
            outbound_url_preview: None,
            app_id: None,
            chat_target: None,
            allowed_senders: vec!["42".into()],
            group_mention_only: true,
            has_signing_secret: false,
            has_bot_token: true,
            has_app_secret: false,
            has_app_token: false,
            mcp_command: None,
            mcp_args: vec![],
            auto_reply: true,
            connection_state: BotConnectorConnectionState::Connected,
            connection_error: None,
            pending_pairing_count: 1,
            last_event_at: None,
            last_error: None,
            created_at: "2026-12-05T11:32:00Z".into(),
            updated_at: "2026-12-05T11:32:00Z".into(),
        };
        let pairing = BotConnectorPairingSummary {
            code: "AB23CD45".into(),
            connector_id: BotConnectorId("conn_01".into()),
            bot_id: BotId("bot_01".into()),
            host_id: HostId("host_remote".into()),
            kind: BotConnectorKind::Telegram,
            connector_name: "Ops TG".into(),
            sender_id: "99".into(),
            sender_label: "@bob (99)".into(),
            chat_id: Some("99".into()),
            status: BotConnectorPairingStatus::Pending,
            expires_at: "2026-12-05T12:32:00Z".into(),
            created_at: "2026-12-05T11:32:00Z".into(),
            resolved_at: None,
        };
        let channel = BotChannelSummary {
            id: BotChannelId("chn_01".into()),
            host_id: HostId("host_remote".into()),
            name: "Incident Room".into(),
            topic: "Prod alerts".into(),
            member_bot_ids: vec![BotId("bot_01".into())],
            default_bot_id: Some(BotId("bot_01".into())),
            last_message_preview: Some("Hello".into()),
            last_message_at: Some("2026-12-05T11:32:00Z".into()),
            needs_attention: Some(false),
            message_count: 1,
            created_at: "2026-12-05T11:30:00Z".into(),
            updated_at: "2026-12-05T11:32:00Z".into(),
        };
        let message = BotChannelMessage {
            id: BotChannelMessageId("cmsg_01".into()),
            channel_id: BotChannelId("chn_01".into()),
            host_id: HostId("host_remote".into()),
            author_kind: BotChannelAuthorKind::Bot,
            author_bot_id: Some(BotId("bot_01".into())),
            author_name: "Ops Bot".into(),
            text: "Investigating now".into(),
            mentioned_bot_ids: vec![],
            handoff_depth: 0,
            run_id: None,
            dispatches: Vec::new(),
            seq: Some(1),
            created_at: "2026-12-05T11:32:00Z".into(),
        };

        let cases = [
            (
                RpcNotification::from_typed(
                    notifications::BOT_CHANGED,
                    &BotChangedParams {
                        bot: bot.clone(),
                        removed: true,
                    },
                )
                .unwrap(),
                HostEvent::BotChanged { bot, removed: true },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_TASK_CHANGED,
                    &BotTaskChangedParams { task: task.clone() },
                )
                .unwrap(),
                HostEvent::BotTaskChanged { task },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_ITEM_CHANGED,
                    &BotItemChangedParams { item: item.clone() },
                )
                .unwrap(),
                HostEvent::BotItemChanged { item },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_ROUTINE_RUN_CHANGED,
                    &BotRoutineRunChangedParams {
                        bot_id: BotId("bot_01".into()),
                        run: run.clone(),
                    },
                )
                .unwrap(),
                HostEvent::BotRoutineRunChanged {
                    bot_id: BotId("bot_01".into()),
                    run,
                },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_ESTOP_CHANGED,
                    &BotEstopChangedParams {
                        estop: estop.clone(),
                    },
                )
                .unwrap(),
                HostEvent::BotEstopChanged { estop },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_LEARNING_CHANGED,
                    &BotLearningChangedParams {
                        proposal: proposal.clone(),
                    },
                )
                .unwrap(),
                HostEvent::BotLearningChanged { proposal },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_CONNECTOR_CHANGED,
                    &BotConnectorChangedParams {
                        connector: connector.clone(),
                        removed: false,
                    },
                )
                .unwrap(),
                HostEvent::BotConnectorChanged {
                    connector,
                    removed: false,
                },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_CONNECTOR_PAIRING_CHANGED,
                    &BotConnectorPairingChangedParams {
                        request: pairing.clone(),
                    },
                )
                .unwrap(),
                HostEvent::BotConnectorPairingChanged { request: pairing },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_CHANNEL_CHANGED,
                    &BotChannelChangedParams {
                        channel: channel.clone(),
                        removed: false,
                    },
                )
                .unwrap(),
                HostEvent::BotChannelChanged {
                    channel,
                    removed: false,
                },
            ),
            (
                RpcNotification::from_typed(
                    notifications::BOT_CHANNEL_MESSAGE_APPENDED,
                    &BotChannelMessageAppendedParams {
                        message: message.clone(),
                    },
                )
                .unwrap(),
                HostEvent::BotChannelMessageAppended { message },
            ),
        ];

        for (notif, expected) in cases {
            assert_eq!(notification_to_host_event(&notif), Some(expected));
        }
    }
}

#[cfg(test)]
mod request_tests;
