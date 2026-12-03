//! Noise IK responder session state machine (`handshake -> proof -> approval -> hello -> ready`)
//! with bidirectional 9-byte 64 KiB framing and JSON-RPC 2.0 dispatch.

use std::sync::Arc;
use std::time::Duration;

use pigcode_protocol::domain::DeviceRole;
use pigcode_protocol::framing::{
    FrameReassembler, FramingError, encode_frames, encode_json_for_role,
};
use pigcode_protocol::noise::{NoiseError, NoiseHandshake, NoiseTransport};
use pigcode_protocol::pairing::{
    HANDSHAKE_STEP_TIMEOUT_SECS, HandshakeControlFrame, NoiseMsg0Payload, NoiseMsg1Payload,
    PairingError, TransportChannel, negotiate_protocol_version, validate_existing_device_role,
};
use pigcode_protocol::relay::RELAY_CAPABILITY_STATUS;
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcFailure, RpcMessage};
use pigcode_protocol::{MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION};
use serde::Serialize;
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{Semaphore, mpsc, watch};
use tokio::time::{Instant, timeout};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::transport::devices::{
    AuthenticatedPeer, DeviceStore, DeviceStoreError, OutboundSessionCommand,
    PEER_OUTBOUND_QUEUE_CAPACITY, PeerMessageSender, ReadySessionHandler, StoredDeviceRecord,
};
use crate::transport::pairing::{
    IncomingPairingRequest, PairingDecision, PairingManager, PairingManagerError,
};

/// Upper bound on reassembled pre-ready control JSON frames (`proof -> approval -> hello`).
const MAX_HANDSHAKE_CONTROL_BYTES: usize = 32 * 1024;

/// Maximum concurrent in-flight JSON-RPC requests dispatched per authenticated peer session.
const MAX_INFLIGHT_RPC_REQUESTS: usize = 64;

/// Outbound wire command delivered to the underlying LAN WS or Relay multiplexed link.
#[derive(Debug)]
pub enum SessionWireOut {
    /// Raw Noise ciphertext frame (`1..=65_535 B`).
    Frame(Vec<u8>),
    /// Graceful link closure after all previously queued frames are flushed.
    Close,
}

/// Unified channel-backed binary transport link shared by LAN WebSocket and Relay sessions.
pub struct BinarySessionLink {
    channel: TransportChannel,
    inbound_rx: mpsc::Receiver<Vec<u8>>,
    outbound_tx: mpsc::Sender<SessionWireOut>,
}

impl BinarySessionLink {
    /// Constructs a new binary transport link for `channel`.
    #[must_use]
    pub fn new(
        channel: TransportChannel,
        inbound_rx: mpsc::Receiver<Vec<u8>>,
        outbound_tx: mpsc::Sender<SessionWireOut>,
    ) -> Self {
        Self {
            channel,
            inbound_rx,
            outbound_tx,
        }
    }

    /// Returns whether this link arrived over LAN or Relay.
    #[must_use]
    pub const fn channel(&self) -> TransportChannel {
        self.channel
    }

    /// Receives the next raw Noise ciphertext binary frame from the peer.
    pub async fn recv(&mut self) -> Option<Vec<u8>> {
        self.inbound_rx.recv().await
    }

    /// Sends one raw Noise ciphertext binary frame to the peer.
    pub async fn send(&self, ciphertext: Vec<u8>) -> Result<(), SessionError> {
        self.outbound_tx
            .send(SessionWireOut::Frame(ciphertext))
            .await
            .map_err(|_| SessionError::LinkClosed)
    }

    /// Requests graceful closure of the underlying link after queued frames flush.
    pub async fn close(&self) {
        if self.outbound_tx.send(SessionWireOut::Close).await.is_err() {
            debug!("binary session link already closed");
        }
    }
}

/// Callback supplying the Host's current LAN WebSocket URLs for `session.welcome.lanAddresses`.
pub type LanAddressesProvider = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// Shared runtime context injected into every responder session spawned by LAN or Relay.
#[derive(Clone)]
pub struct SessionContext {
    pub device_store: Arc<DeviceStore>,
    pub pairing_manager: Arc<PairingManager>,
    pub handler: Arc<dyn ReadySessionHandler>,
    pub lan_addresses: LanAddressesProvider,
    pub runtime_name: String,
    pub advertised_capabilities: Vec<String>,
    pub handshake_step_timeout: Duration,
    pub shutdown_rx: watch::Receiver<bool>,
}

impl SessionContext {
    /// Creates a [`SessionContext`] with canonical defaults (`10s` handshake step timeout).
    #[must_use]
    pub fn new(
        device_store: Arc<DeviceStore>,
        pairing_manager: Arc<PairingManager>,
        handler: Arc<dyn ReadySessionHandler>,
        lan_addresses: LanAddressesProvider,
        runtime_name: impl Into<String>,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            device_store,
            pairing_manager,
            handler,
            lan_addresses,
            runtime_name: runtime_name.into(),
            advertised_capabilities: vec![
                RELAY_CAPABILITY_STATUS.to_owned(),
                "mcp".to_owned(),
                "skills".to_owned(),
                "acp.registry".to_owned(),
            ],
            handshake_step_timeout: Duration::from_secs(HANDSHAKE_STEP_TIMEOUT_SECS),
            shutdown_rx,
        }
    }
}

/// Errors that terminate an individual peer session.
#[derive(Debug, Error)]
pub enum SessionError {
    #[error("underlying transport link closed")]
    LinkClosed,
    #[error("handshake step timed out")]
    HandshakeTimeout,
    #[error("Noise IK crypto error: {0}")]
    Noise(#[from] NoiseError),
    #[error("framing error: {0}")]
    Framing(#[from] FramingError),
    #[error("invalid JSON payload: {0}")]
    Json(#[from] serde_json::Error),
    #[error("pairing rejected or invalid: {0}")]
    Pairing(#[from] PairingManagerError),
    #[error("pairing security error: {0}")]
    PairingProtocol(#[from] PairingError),
    #[error("device store error: {0}")]
    DeviceStore(#[from] DeviceStoreError),
    #[error("host cannot accept connection from its own public key")]
    SelfConnection,
    #[error("missing authenticated peer static public key")]
    MissingPeerKey,
    #[error("peer public key is not authorized or has been revoked")]
    DeviceRevoked,
    #[error("pairing was rejected: {0}")]
    PairingRejected(String),
    #[error("pairing invitation expired before approval")]
    PairingExpired,
    #[error("unexpected handshake control frame: {0}")]
    UnexpectedControlFrame(&'static str),
    #[error("incompatible protocol version range [{min}, {max}]")]
    IncompatibleVersion { min: u32, max: u32 },
    #[error("invalid JSON-RPC envelope in ready state")]
    InvalidReadyMessage,
    #[error("host is shutting down")]
    Shutdown,
}

/// Drives a complete Host-side responder session from Noise IK msg 0 through `ready` RPC dispatch.
pub async fn run_responder_session(
    mut link: BinarySessionLink,
    ctx: SessionContext,
) -> Result<(), SessionError> {
    let result = run_responder_session_inner(&mut link, &ctx).await;
    link.close().await;
    result
}

async fn run_responder_session_inner(
    link: &mut BinarySessionLink,
    ctx: &SessionContext,
) -> Result<(), SessionError> {
    if *ctx.shutdown_rx.borrow() {
        return Err(SessionError::Shutdown);
    }

    // -----------------------------------------------------------------------
    // Stage 1: `handshake` — receive & authenticate Noise IK msg 0
    // -----------------------------------------------------------------------
    let msg0_wire = recv_with_timeout(link, ctx.handshake_step_timeout).await?;

    let host_private = ctx.device_store.host_private_key();
    let host_public = ctx.device_store.host_public_key();
    let mut handshake = NoiseHandshake::new_responder(&host_private)?;
    let msg0_plaintext = handshake.read_message(&msg0_wire)?;
    let peer_public_key = handshake
        .remote_static()?
        .ok_or(SessionError::MissingPeerKey)?;

    if peer_public_key == host_public {
        return Err(SessionError::SelfConnection);
    }

    let msg0: NoiseMsg0Payload = serde_json::from_slice(&msg0_plaintext)?;

    let (device, mut transport) = match msg0 {
        NoiseMsg0Payload::DeviceConnect { revocation_notice } => {
            let Some(record) = ctx.device_store.get_device_by_public_key(&peer_public_key) else {
                if revocation_notice == Some(true) {
                    let revoked_payload = serde_json::to_vec(&NoiseMsg1Payload::DeviceRevoked)?;
                    let msg1 = handshake.write_message(&revoked_payload)?;
                    link.send(msg1).await?;
                }
                return Err(SessionError::DeviceRevoked);
            };

            if record.public_key != peer_public_key.to_base64url() {
                return Err(SessionError::DeviceRevoked);
            }

            let msg1 = handshake.write_message(&[])?;
            // Extracts handshake_hash & remote_static BEFORE transitioning into transport mode.
            let transport = handshake.into_transport()?;
            link.send(msg1).await?;
            (record, transport)
        }
        NoiseMsg0Payload::DevicePair {
            device_name,
            role,
            platform,
            secret,
        } => {
            run_pairing_stages(
                link,
                ctx,
                handshake,
                IncomingPairingRequest {
                    peer_public_key,
                    channel: link.channel(),
                    device_name,
                    role,
                    platform,
                    secret,
                    is_relay_update: false,
                },
            )
            .await?
        }
        NoiseMsg0Payload::DeviceUpdateRelay {
            device_name,
            role,
            platform,
            secret,
        } => {
            run_pairing_stages(
                link,
                ctx,
                handshake,
                IncomingPairingRequest {
                    peer_public_key,
                    channel: link.channel(),
                    device_name,
                    role,
                    platform,
                    secret,
                    is_relay_update: true,
                },
            )
            .await?
        }
    };

    // -----------------------------------------------------------------------
    // Stage 4: `hello` — negotiate version, verify role, send `session.welcome`
    // -----------------------------------------------------------------------
    let mut ctrl_reassembler = FrameReassembler::new(MAX_HANDSHAKE_CONTROL_BYTES);
    let hello_bytes = recv_encrypted_message_with_timeout(
        link,
        &mut transport,
        &mut ctrl_reassembler,
        ctx.handshake_step_timeout,
    )
    .await?;

    let hello_frame: HandshakeControlFrame = serde_json::from_slice(&hello_bytes)?;
    let HandshakeControlFrame::SessionHello {
        min_version,
        max_version,
        role: claimed_role,
        capabilities: peer_capabilities,
    } = hello_frame
    else {
        return Err(SessionError::UnexpectedControlFrame(
            "expected session.hello",
        ));
    };

    validate_existing_device_role(device.role, claimed_role)?;

    let Some(protocol_version) = negotiate_protocol_version(min_version, max_version) else {
        let incompatible = HandshakeControlFrame::SessionIncompatible {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: MAX_PROTOCOL_VERSION,
        };
        send_encrypted_control(link, &mut transport, &incompatible).await?;
        return Err(SessionError::IncompatibleVersion {
            min: min_version,
            max: max_version,
        });
    };

    let welcome = HandshakeControlFrame::SessionWelcome {
        version: protocol_version,
        host_id: ctx.device_store.host_id(),
        host_name: ctx.device_store.host_name(),
        device_id: device.device_id.clone(),
        runtime: ctx.runtime_name.clone(),
        role: device.role,
        capabilities: ctx.advertised_capabilities.clone(),
        lan_addresses: (ctx.lan_addresses)(),
        extensions: Value::Object(Map::new()),
    };
    send_encrypted_control(link, &mut transport, &welcome).await?;

    if let Err(err) = ctx.device_store.touch_device_last_seen(&device.device_id) {
        debug!(
            device_id = %device.device_id.0,
            error = %err,
            "failed to update device last_seen_at"
        );
    }

    // -----------------------------------------------------------------------
    // Stage 5: `ready` — 100% standard JSON-RPC 2.0 over fragmented Noise transport
    // -----------------------------------------------------------------------
    let peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: device.device_id.clone(),
        device_name: device.name.clone(),
        role: device.role,
        platform: device.platform,
        channel: link.channel(),
        protocol_version,
        capabilities: peer_capabilities,
    };

    // Re-check shutdown right before registering the active connection so a peer finishing
    // handshake concurrently with `TransportService::shutdown()` cannot slip into `ready`.
    if *ctx.shutdown_rx.borrow() {
        return Err(SessionError::Shutdown);
    }

    let (outbound_tx, mut outbound_rx) =
        mpsc::channel::<OutboundSessionCommand>(PEER_OUTBOUND_QUEUE_CAPACITY);
    let sender = PeerMessageSender::new(outbound_tx);

    let mut registration = match ctx
        .device_store
        .register_active_connection(&peer, sender.clone())
    {
        Ok(reg) => reg,
        Err(DeviceStoreError::DeviceNotFound(_)) => {
            if let Err(err) =
                send_encrypted_control(link, &mut transport, &HandshakeControlFrame::DeviceRevoked)
                    .await
            {
                debug!(error = %err, "failed sending device.revoked during ready registration");
            }
            return Err(SessionError::DeviceRevoked);
        }
        Err(err) => return Err(SessionError::DeviceStore(err)),
    };

    let mut shutdown_rx = ctx.shutdown_rx.clone();
    if *shutdown_rx.borrow() {
        drop(registration);
        return Err(SessionError::Shutdown);
    }

    ctx.handler.on_connected(peer.clone(), sender.clone()).await;

    let mut reassembler = FrameReassembler::for_role(peer.role);
    let inflight_limit = Arc::new(Semaphore::new(MAX_INFLIGHT_RPC_REQUESTS));

    let mut revoke_open = true;
    let loop_result: Result<(), SessionError> = loop {
        if *shutdown_rx.borrow() {
            break Ok(());
        }
        if registration.is_revoked() {
            if let Err(err) =
                send_encrypted_control(link, &mut transport, &HandshakeControlFrame::DeviceRevoked)
                    .await
            {
                debug!(error = %err, "failed sending device.revoked on live revoke");
            }
            break Err(SessionError::DeviceRevoked);
        }

        tokio::select! {
            biased;
            changed = registration.revoke_rx_mut().changed(), if revoke_open => {
                match changed {
                    Ok(()) if registration.is_revoked() => {
                        if let Err(err) = send_encrypted_control(
                            link,
                            &mut transport,
                            &HandshakeControlFrame::DeviceRevoked,
                        ).await {
                            debug!(error = %err, "failed sending device.revoked on live revoke");
                        }
                        break Err(SessionError::DeviceRevoked);
                    }
                    Ok(()) => {}
                    Err(_) => {
                        revoke_open = false;
                    }
                }
            }
            () = wait_watch_true(&mut shutdown_rx) => {
                break Ok(());
            }
            cmd = outbound_rx.recv() => {
                match cmd {
                    Some(OutboundSessionCommand::Message(msg)) => {
                        if let Err(err) = send_ready_rpc_message(link, &mut transport, peer.role, msg).await {
                            break Err(err);
                        }
                    }
                    Some(OutboundSessionCommand::Close) | None => {
                        break Ok(());
                    }
                }
            }
            incoming = link.recv() => {
                let Some(ciphertext) = incoming else {
                    break Ok(());
                };
                let plaintext = match transport.decrypt(&ciphertext) {
                    Ok(pt) => pt,
                    Err(err) => break Err(SessionError::Noise(err)),
                };
                let maybe_complete = match reassembler.push_frame(&plaintext) {
                    Ok(msg) => msg,
                    Err(err) => break Err(SessionError::Framing(err)),
                };
                let Some(message_bytes) = maybe_complete else {
                    continue;
                };

                let rpc_msg: RpcMessage = match serde_json::from_slice(&message_bytes) {
                    Ok(msg) => msg,
                    Err(err) => break Err(SessionError::Json(err)),
                };

                match rpc_msg {
                    RpcMessage::Request(request) => {
                        if let Err(validation_err) = request.validate() {
                            if request.id.trim().is_empty() {
                                break Err(SessionError::InvalidReadyMessage);
                            }
                            let failure = RpcMessage::Failure(RpcFailure::new(
                                request.id,
                                RpcError::new(ErrorCode::InvalidParams, validation_err.to_string()),
                            ));
                            if sender.try_send_message(failure).is_err() {
                                break Err(SessionError::LinkClosed);
                            }
                            continue;
                        }

                        match Arc::clone(&inflight_limit).try_acquire_owned() {
                            Ok(permit) => {
                                let handler = Arc::clone(&ctx.handler);
                                let peer_clone = peer.clone();
                                let sender_clone = sender.clone();
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    let reply = handler
                                        .handle_request(peer_clone, request, sender_clone.clone())
                                        .await;
                                    if sender_clone.send_message(reply).await.is_err() {
                                        debug!("peer session closed before RPC reply was queued");
                                    }
                                });
                            }
                            Err(_) => {
                                let busy = RpcMessage::Failure(RpcFailure::new(
                                    request.id,
                                    RpcError::new(
                                        ErrorCode::InternalError,
                                        "too many concurrent RPC requests on session",
                                    )
                                    .with_retryable(true),
                                ));
                                if sender.try_send_message(busy).is_err() {
                                    break Err(SessionError::LinkClosed);
                                }
                            }
                        }
                    }
                    RpcMessage::Notification(notification) => {
                        if notification.validate().is_err() {
                            break Err(SessionError::InvalidReadyMessage);
                        }
                        if let Ok(permit) = Arc::clone(&inflight_limit).try_acquire_owned() {
                            let handler = Arc::clone(&ctx.handler);
                            let peer_clone = peer.clone();
                            let sender_clone = sender.clone();
                            tokio::spawn(async move {
                                let _permit = permit;
                                handler
                                    .handle_notification(peer_clone, notification, sender_clone)
                                    .await;
                            });
                        } else {
                            warn!(
                                device_id = %peer.device_id.0,
                                "dropping peer notification due to concurrency saturation"
                            );
                        }
                    }
                    RpcMessage::Success(success) => {
                        if success.validate().is_err() {
                            break Err(SessionError::InvalidReadyMessage);
                        }
                        debug!(
                            device_id = %peer.device_id.0,
                            id = %success.id,
                            "ignoring unexpected client JSON-RPC success frame"
                        );
                    }
                    RpcMessage::Failure(failure) => {
                        if failure.validate().is_err() {
                            break Err(SessionError::InvalidReadyMessage);
                        }
                        debug!(
                            device_id = %peer.device_id.0,
                            id = %failure.id,
                            "ignoring unexpected client JSON-RPC failure frame"
                        );
                    }
                }
            }
        }
    };

    drop(registration);
    ctx.handler.on_disconnected(peer).await;
    loop_result
}

/// Executes Stages 2 (`proof`) and 3 (`approval`) for `device.pair` and `device.updateRelay`.
async fn run_pairing_stages(
    link: &mut BinarySessionLink,
    ctx: &SessionContext,
    mut handshake: NoiseHandshake,
    request: IncomingPairingRequest,
) -> Result<(StoredDeviceRecord, NoiseTransport), SessionError> {
    let peer_public_key = request.peer_public_key;
    let mut lease = ctx.pairing_manager.reserve_attempt(request)?;

    let msg1 = handshake.write_message(&[])?;
    // Extracts handshake_hash, remote_static, and 6-digit verification code BEFORE transport mode.
    let mut transport = handshake.into_transport()?;
    let verification_code = transport.verification_code().to_owned();
    lease.enter_proof(verification_code)?;
    link.send(msg1).await?;

    // Stage 2: `proof` — wait for `device.confirm` from peer within handshake step timeout.
    let mut ctrl_reassembler = FrameReassembler::new(MAX_HANDSHAKE_CONTROL_BYTES);
    let remaining_ttl = lease.expires_at().saturating_duration_since(Instant::now());
    let proof_timeout = ctx.handshake_step_timeout.min(remaining_ttl);
    if proof_timeout.is_zero() {
        ctx.pairing_manager.expire_if_needed();
        send_encrypted_control(
            link,
            &mut transport,
            &HandshakeControlFrame::DeviceRejected {
                reason: Some("pairing expired".to_owned()),
            },
        )
        .await?;
        return Err(SessionError::PairingExpired);
    }

    let confirm_bytes = recv_encrypted_message_with_timeout(
        link,
        &mut transport,
        &mut ctrl_reassembler,
        proof_timeout,
    )
    .await?;
    let confirm_frame: HandshakeControlFrame = serde_json::from_slice(&confirm_bytes)?;
    if !matches!(confirm_frame, HandshakeControlFrame::DeviceConfirm) {
        return Err(SessionError::UnexpectedControlFrame(
            "expected device.confirm",
        ));
    }

    // Stage 3: `approval` — emit `device.check` and wait for operator confirmation or expiry.
    let mut shutdown_rx = ctx.shutdown_rx.clone();
    if *shutdown_rx.borrow() {
        return Err(SessionError::Shutdown);
    }

    let approval_rx = lease.enter_approval()?;
    send_encrypted_control(link, &mut transport, &HandshakeControlFrame::DeviceCheck).await?;

    let decision = tokio::select! {
        biased;
        () = wait_watch_true(&mut shutdown_rx) => {
            if let Err(err) = send_encrypted_control(
                link,
                &mut transport,
                &HandshakeControlFrame::DeviceRejected {
                    reason: Some("host shutting down".to_owned()),
                },
            ).await {
                debug!(error = %err, "failed sending device.rejected during shutdown");
            }
            return Err(SessionError::Shutdown);
        }
        res = approval_rx => {
            match res {
                Ok(decision) => decision,
                Err(_) => PairingDecision::Rejected {
                    reason: "pairing cancelled".to_owned(),
                },
            }
        }
        _ = tokio::time::sleep_until(lease.expires_at()) => {
            ctx.pairing_manager.expire_if_needed();
            if let Err(err) = send_encrypted_control(
                link,
                &mut transport,
                &HandshakeControlFrame::DeviceRejected {
                    reason: Some("pairing expired".to_owned()),
                },
            ).await {
                debug!(error = %err, "failed sending device.rejected on expiry");
            }
            return Err(SessionError::PairingExpired);
        }
        incoming = link.recv() => {
            match incoming {
                None => return Err(SessionError::LinkClosed),
                Some(_) => {
                    return Err(SessionError::UnexpectedControlFrame(
                        "unexpected frame while awaiting approval",
                    ));
                }
            }
        }
    };

    match decision {
        PairingDecision::Approved {
            device,
            relay_revision,
        } => {
            lease.disarm();
            let approved = HandshakeControlFrame::DeviceApproved {
                host_id: ctx.device_store.host_id(),
                host_name: ctx.device_store.host_name(),
                relay_revision,
            };
            send_encrypted_control(link, &mut transport, &approved).await?;

            let stored = ctx
                .device_store
                .get_device_by_public_key(&peer_public_key)
                .unwrap_or(StoredDeviceRecord {
                    device_id: device.device_id,
                    name: device.name,
                    role: device.role,
                    platform: device.platform,
                    public_key: device.public_key,
                    paired_at: device.paired_at,
                    last_seen_at: device.last_seen_at,
                    relay_revision: device.relay_revision,
                    extensions: device.extensions,
                });
            Ok((stored, transport))
        }
        PairingDecision::Rejected { reason } => {
            if let Err(err) = send_encrypted_control(
                link,
                &mut transport,
                &HandshakeControlFrame::DeviceRejected {
                    reason: Some(reason.clone()),
                },
            )
            .await
            {
                debug!(error = %err, "failed sending device.rejected");
            }
            Err(SessionError::PairingRejected(reason))
        }
    }
}

/// Completes immediately if `*rx` is already `true` or the sender has dropped; otherwise waits
/// until the watched boolean becomes `true` or the sender drops.
///
/// Immune to `watch::Receiver::clone()` marking an already-`true` value as seen.
pub(crate) async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow_and_update() {
            return;
        }
    }
}

async fn recv_with_timeout(
    link: &mut BinarySessionLink,
    duration: Duration,
) -> Result<Vec<u8>, SessionError> {
    match timeout(duration, link.recv()).await {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(SessionError::LinkClosed),
        Err(_) => Err(SessionError::HandshakeTimeout),
    }
}

async fn recv_encrypted_message_with_timeout(
    link: &mut BinarySessionLink,
    transport: &mut NoiseTransport,
    reassembler: &mut FrameReassembler,
    duration: Duration,
) -> Result<Vec<u8>, SessionError> {
    let deadline = Instant::now() + duration;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(SessionError::HandshakeTimeout);
        }
        let ciphertext = recv_with_timeout(link, remaining).await?;
        let plaintext = transport.decrypt(&ciphertext)?;
        if let Some(full) = reassembler.push_frame(&plaintext)? {
            return Ok(full);
        }
    }
}

async fn send_encrypted_control<T: Serialize>(
    link: &BinarySessionLink,
    transport: &mut NoiseTransport,
    value: &T,
) -> Result<(), SessionError> {
    let bytes = serde_json::to_vec(value)?;
    let frames = encode_frames(&bytes, MAX_HANDSHAKE_CONTROL_BYTES)?;
    for frame in frames {
        let ciphertext = transport.encrypt(&frame)?;
        link.send(ciphertext).await?;
    }
    Ok(())
}

async fn send_ready_rpc_message(
    link: &BinarySessionLink,
    transport: &mut NoiseTransport,
    role: DeviceRole,
    msg: RpcMessage,
) -> Result<(), SessionError> {
    let frames = match encode_json_for_role(&msg, role) {
        Ok(frames) => frames,
        Err(FramingError::MessageTooLarge { len, max }) => {
            if let RpcMessage::Success(ok) = msg {
                let err_msg = RpcMessage::Failure(RpcFailure::new(
                    ok.id,
                    RpcError::new(
                        ErrorCode::PayloadTooLarge,
                        format!("response payload {len} bytes exceeds limit of {max} bytes"),
                    ),
                ));
                encode_json_for_role(&err_msg, role)?
            } else {
                warn!(
                    len,
                    max,
                    role = ?role,
                    "dropping oversized outbound JSON-RPC message"
                );
                return Ok(());
            }
        }
        Err(err) => return Err(SessionError::Framing(err)),
    };

    for frame in frames {
        let ciphertext = transport.encrypt(&frame)?;
        link.send(ciphertext).await?;
    }
    Ok(())
}
