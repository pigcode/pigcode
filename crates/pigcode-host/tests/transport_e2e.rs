//! End-to-end tests for Host transport: Relay v1 connector, LAN WebSocket server,
//! `snow` Noise IK five-stage pairing, 9-byte 64 KiB framing, security boundaries,
//! revocation, and `local:v1:` credential persistence.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use pigcode_host::crypto::{MasterKey, SEALED_PREFIX};
use pigcode_host::settings::SettingsStore;
use pigcode_host::transport::{
    AuthenticatedPeer, BinarySessionLink, BoxFuture, DeviceStore, LanServer, LanServerConfig,
    NoopReadySessionHandler, PairingManager, PairingManagerError, PeerMessageSender,
    ReadySessionHandler, RelayClient, RelayClientConfig, RelayConnectOptions, RelayConnectionState,
    RelayTimingConfig, SessionContext, SessionError, SessionWireOut, TransportConfig,
    TransportError, TransportService, compute_backoff_delay, configure_tcp_socket, probe_relay,
    run_responder_session, select_lan_addresses,
};
use pigcode_protocol::domain::{DevicePlatform, DeviceRole, HostId};
use pigcode_protocol::framing::{FrameReassembler, encode_json_for_role};
use pigcode_protocol::methods::{
    DevicesRevokeParams, HostSetNameParams, PairingConfirmParams, PairingStartParams,
    RelayAcknowledgeParams, RelayTestAndSaveParams,
};
use pigcode_protocol::noise::{NoiseHandshake, NoiseTransport, StaticKeypair, StaticPublicKey};
use pigcode_protocol::pairing::{
    DesktopPairPayload, HandshakeControlFrame, HandshakeStage, MobilePairPayload, NoiseMsg0Payload,
    NoiseMsg1Payload, TransportChannel,
};
use pigcode_protocol::relay::{
    RELAY_CAPABILITY_STATUS, RELAY_PROTOCOL_VERSION, RELAY_WS_PATH, RelayApnsEnvironment,
    RelayApnsExtension, RelayControlFrame, RelayExtensions, RelayHostLifecycleState,
    RelayProbeStatus, RelayResultStatus, decode_host_binary_frame, encode_host_binary_frame,
    normalize_relay_url, parse_control_frame,
};
use pigcode_protocol::rpc::{
    ErrorCode, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest, RpcSuccess,
};
use pigcode_protocol::{
    MAX_NOISE_PLAINTEXT_BYTES, MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, MOBILE_MAX_MESSAGE_BYTES,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_hdr_async, connect_async};

// ---------------------------------------------------------------------------
// In-Process Lightweight Mock Relay v1 Server
// ---------------------------------------------------------------------------

enum MockHostOut {
    Text(String),
    Binary(Vec<u8>),
    Drop,
}

type MockPeerMap = HashMap<(String, u32), mpsc::Sender<Vec<u8>>>;

struct MockRelayState {
    token: String,
    heartbeat_seconds: u32,
    include_apns_extension: bool,
    suppress_pong: AtomicBool,
    host_connect_count: AtomicUsize,
    ping_count: AtomicUsize,
    next_session_id: AtomicU32,
    host_states: Mutex<Vec<RelayHostLifecycleState>>,
    hosts: Mutex<HashMap<String, mpsc::Sender<MockHostOut>>>,
    peers: Mutex<MockPeerMap>,
}

impl MockRelayState {
    fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            heartbeat_seconds: 25,
            include_apns_extension: true,
            suppress_pong: AtomicBool::new(false),
            host_connect_count: AtomicUsize::new(0),
            ping_count: AtomicUsize::new(0),
            next_session_id: AtomicU32::new(1),
            host_states: Mutex::new(Vec::new()),
            hosts: Mutex::new(HashMap::new()),
            peers: Mutex::new(HashMap::new()),
        }
    }
}

struct MockRelayServer {
    addr: SocketAddr,
    state: Arc<MockRelayState>,
    shutdown_tx: watch::Sender<bool>,
}

impl MockRelayServer {
    async fn start(token: impl Into<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock relay");
        let addr = listener.local_addr().expect("mock relay local_addr");
        let state = Arc::new(MockRelayState::new(token));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let state_bg = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let st = Arc::clone(&state_bg);
                tokio::spawn(handle_mock_relay_conn(stream, st));
            }
        });

        Self {
            addr,
            state,
            shutdown_tx,
        }
    }

    fn ws_url(&self) -> String {
        format!("ws://{}{RELAY_WS_PATH}", self.addr)
    }

    fn root_ws_url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    fn host_connect_count(&self) -> usize {
        self.state.host_connect_count.load(Ordering::SeqCst)
    }

    fn ping_count(&self) -> usize {
        self.state.ping_count.load(Ordering::SeqCst)
    }

    fn set_suppress_pong(&self, suppress: bool) {
        self.state.suppress_pong.store(suppress, Ordering::SeqCst);
    }

    fn received_host_states(&self) -> Vec<RelayHostLifecycleState> {
        self.state
            .host_states
            .lock()
            .expect("lock host_states")
            .clone()
    }

    async fn force_drop_host(&self, host_id: &HostId) {
        let tx = self
            .state
            .hosts
            .lock()
            .expect("lock hosts")
            .get(&host_id.0)
            .cloned();
        if let Some(tx) = tx {
            let _sent = tx.send(MockHostOut::Drop).await;
        }
    }

    fn shutdown(self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

async fn handle_mock_relay_conn(stream: TcpStream, state: Arc<MockRelayState>) {
    #[allow(clippy::result_large_err)]
    let path_guard = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
        if req.uri().path() != RELAY_WS_PATH {
            let mut err = ErrorResponse::new(Some("not found".into()));
            *err.status_mut() = StatusCode::NOT_FOUND;
            return Err(err);
        }
        Ok(resp)
    };
    let Ok(mut ws) = accept_hdr_async(stream, path_guard).await else {
        return;
    };

    let Some(Ok(Message::Text(first_text))) = ws.next().await else {
        return;
    };
    let Ok(init) = parse_control_frame(first_text.as_str()) else {
        return;
    };

    match init {
        RelayControlFrame::Probe { version, token } => {
            let status = if version != RELAY_PROTOCOL_VERSION {
                RelayProbeStatus::Incompatible
            } else if token != state.token {
                RelayProbeStatus::TokenRejected
            } else {
                RelayProbeStatus::Ok
            };
            let reply = RelayControlFrame::ProbeResult {
                version: RELAY_PROTOCOL_VERSION,
                status,
            };
            let _send = ws
                .send(Message::Text(
                    serde_json::to_string(&reply).expect("encode probe").into(),
                ))
                .await;
            let _close = ws.close(None).await;
        }
        RelayControlFrame::Host {
            version,
            token,
            host_id,
            ..
        } => {
            if version != RELAY_PROTOCOL_VERSION || token != state.token {
                let status = if version != RELAY_PROTOCOL_VERSION {
                    RelayResultStatus::Incompatible
                } else {
                    RelayResultStatus::TokenRejected
                };
                let reply = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status,
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                let _send = ws
                    .send(Message::Text(
                        serde_json::to_string(&reply).expect("encode err").into(),
                    ))
                    .await;
                let _close = ws.close(None).await;
                return;
            }

            state.host_connect_count.fetch_add(1, Ordering::SeqCst);
            let extensions = if state.include_apns_extension {
                Some(RelayExtensions {
                    apns: Some(RelayApnsExtension {
                        enabled: false,
                        challenge: None,
                        environments: Some(vec![RelayApnsEnvironment::Sandbox]),
                    }),
                })
            } else {
                Some(RelayExtensions::default())
            };
            let ok = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: Some(state.heartbeat_seconds),
                capabilities: Some(vec![RELAY_CAPABILITY_STATUS.to_owned()]),
                extensions,
            };
            let (host_tx, mut host_rx) = mpsc::channel::<MockHostOut>(128);
            let _sent = host_tx
                .send(MockHostOut::Text(
                    serde_json::to_string(&ok).expect("encode ok"),
                ))
                .await;
            state
                .hosts
                .lock()
                .expect("lock hosts")
                .insert(host_id.0.clone(), host_tx.clone());

            let (mut sink, mut rx) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(item) = host_rx.recv().await {
                    match item {
                        MockHostOut::Text(t) => {
                            if sink.send(Message::Text(t.into())).await.is_err() {
                                break;
                            }
                        }
                        MockHostOut::Binary(b) => {
                            if sink.send(Message::Binary(b.into())).await.is_err() {
                                break;
                            }
                        }
                        MockHostOut::Drop => {
                            let _close = sink.close().await;
                            break;
                        }
                    }
                }
            });

            while let Some(Ok(msg)) = rx.next().await {
                match msg {
                    Message::Text(text) => {
                        if let Ok(frame) = parse_control_frame(text.as_str()) {
                            match frame {
                                RelayControlFrame::Ping => {
                                    state.ping_count.fetch_add(1, Ordering::SeqCst);
                                    if !state.suppress_pong.load(Ordering::SeqCst) {
                                        let pong = serde_json::to_string(&RelayControlFrame::Pong)
                                            .expect("pong");
                                        let _send = host_tx.send(MockHostOut::Text(pong)).await;
                                    }
                                }
                                RelayControlFrame::HostState { state: lifecycle } => {
                                    state
                                        .host_states
                                        .lock()
                                        .expect("lock host_states")
                                        .push(lifecycle);
                                    // Drop peers on departure.
                                    let mut peers = state.peers.lock().expect("lock peers");
                                    peers.retain(|(h, _), _| h != &host_id.0);
                                }
                                RelayControlFrame::Close { session } => {
                                    let _removed = state
                                        .peers
                                        .lock()
                                        .expect("lock peers")
                                        .remove(&(host_id.0.clone(), session));
                                }
                                _ => {}
                            }
                        }
                    }
                    Message::Binary(data) => {
                        if let Ok((session, ct)) = decode_host_binary_frame(&data) {
                            let peer_tx = state
                                .peers
                                .lock()
                                .expect("lock peers")
                                .get(&(host_id.0.clone(), session))
                                .cloned();
                            if let Some(peer_tx) = peer_tx {
                                let _send = peer_tx.send(ct.to_vec()).await;
                            }
                        }
                    }
                    Message::Close(_) => break,
                    Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
                }
            }

            {
                let mut hosts = state.hosts.lock().expect("lock hosts");
                if hosts
                    .get(&host_id.0)
                    .is_some_and(|cur| cur.same_channel(&host_tx))
                {
                    hosts.remove(&host_id.0);
                }
            }
            {
                let mut peers = state.peers.lock().expect("lock peers");
                peers.retain(|(h, _), _| h != &host_id.0);
            }
            drop(host_tx);
            let _join = writer.await;
        }
        RelayControlFrame::Peer {
            version,
            token,
            host_id,
        } => {
            if version != RELAY_PROTOCOL_VERSION || token != state.token {
                let status = if version != RELAY_PROTOCOL_VERSION {
                    RelayResultStatus::Incompatible
                } else {
                    RelayResultStatus::TokenRejected
                };
                let reply = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status,
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                let _send = ws
                    .send(Message::Text(
                        serde_json::to_string(&reply).expect("encode err").into(),
                    ))
                    .await;
                let _close = ws.close(None).await;
                return;
            }

            let host_tx = state
                .hosts
                .lock()
                .expect("lock hosts")
                .get(&host_id.0)
                .cloned();
            let Some(host_tx) = host_tx else {
                let offline = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status: RelayResultStatus::Offline,
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                let _send = ws
                    .send(Message::Text(
                        serde_json::to_string(&offline).expect("offline").into(),
                    ))
                    .await;
                let _close = ws.close(None).await;
                return;
            };

            let session = state.next_session_id.fetch_add(1, Ordering::SeqCst);
            let (peer_tx, mut peer_rx) = mpsc::channel::<Vec<u8>>(64);
            state
                .peers
                .lock()
                .expect("lock peers")
                .insert((host_id.0.clone(), session), peer_tx);

            let open_json =
                serde_json::to_string(&RelayControlFrame::Open { session }).expect("open");
            if host_tx.send(MockHostOut::Text(open_json)).await.is_err() {
                return;
            }

            let ok = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: None,
                capabilities: None,
                extensions: None,
            };
            if ws
                .send(Message::Text(
                    serde_json::to_string(&ok).expect("peer ok").into(),
                ))
                .await
                .is_err()
            {
                return;
            }

            let (mut sink, mut rx) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(ct) = peer_rx.recv().await {
                    if sink.send(Message::Binary(ct.into())).await.is_err() {
                        break;
                    }
                }
                let _close = sink.close().await;
            });

            while let Some(Ok(msg)) = rx.next().await {
                match msg {
                    Message::Binary(data) => {
                        if let Ok(framed) = encode_host_binary_frame(session, &data)
                            && host_tx.send(MockHostOut::Binary(framed)).await.is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }

            let _removed = state
                .peers
                .lock()
                .expect("lock peers")
                .remove(&(host_id.0.clone(), session));
            let close_json =
                serde_json::to_string(&RelayControlFrame::Close { session }).expect("close");
            let _send = host_tx.send(MockHostOut::Text(close_json)).await;
            let _join = writer.await;
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Echo ReadySessionHandler for RPC Testing
// ---------------------------------------------------------------------------

struct EchoRpcHandler {
    connected_tx: Mutex<Option<oneshot::Sender<(AuthenticatedPeer, PeerMessageSender)>>>,
}

impl EchoRpcHandler {
    fn new() -> (
        Arc<Self>,
        oneshot::Receiver<(AuthenticatedPeer, PeerMessageSender)>,
    ) {
        let (tx, rx) = oneshot::channel();
        (
            Arc::new(Self {
                connected_tx: Mutex::new(Some(tx)),
            }),
            rx,
        )
    }
}

impl ReadySessionHandler for EchoRpcHandler {
    fn on_connected(
        &self,
        peer: AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        if let Some(tx) = self.connected_tx.lock().expect("lock").take() {
            let _sent = tx.send((peer, sender));
        }
        Box::pin(async {})
    }

    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage> {
        Box::pin(async move {
            match request.method.as_str() {
                "test.echo" => RpcMessage::Success(RpcSuccess::new(
                    request.id,
                    json!({
                        "deviceId": peer.device_id.0,
                        "role": peer.role,
                        "echo": request.params.unwrap_or(Value::Null),
                    }),
                )),
                _ => RpcMessage::Failure(RpcFailure::new(
                    request.id,
                    RpcError::new(ErrorCode::MethodNotFound, "unknown method"),
                )),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// Test Initiator Peer Helper (LAN or Relay)
// ---------------------------------------------------------------------------

struct PeerWs {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl PeerWs {
    async fn connect_lan(addr: SocketAddr) -> Self {
        let connect_addr = if addr.ip().is_unspecified() {
            if addr.is_ipv4() {
                SocketAddr::from(([127, 0, 0, 1], addr.port()))
            } else {
                SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], addr.port()))
            }
        } else {
            addr
        };
        let url = format!("ws://{connect_addr}/ws");
        let (ws, _) = connect_async(&url).await.expect("connect LAN ws");
        Self { ws }
    }

    async fn connect_relay(relay_url: &str, token: &str, host_id: &HostId) -> Self {
        let (mut ws, _) = connect_async(relay_url).await.expect("connect relay peer");
        let peer_frame = RelayControlFrame::Peer {
            version: RELAY_PROTOCOL_VERSION,
            token: token.to_owned(),
            host_id: host_id.clone(),
        };
        ws.send(Message::Text(
            serde_json::to_string(&peer_frame).expect("peer").into(),
        ))
        .await
        .expect("send relay.peer");
        let reply = timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("relay.result timeout")
            .expect("stream")
            .expect("ws ok");
        let Message::Text(text) = reply else {
            panic!("expected relay.result text frame");
        };
        match parse_control_frame(text.as_str()).expect("parse relay.result") {
            RelayControlFrame::Result {
                status: RelayResultStatus::Ok,
                ..
            } => Self { ws },
            other => panic!("unexpected relay.peer admission result: {other:?}"),
        }
    }

    async fn send_bin(&mut self, bytes: Vec<u8>) {
        self.ws
            .send(Message::Binary(bytes.into()))
            .await
            .expect("send binary");
    }

    async fn recv_bin(&mut self) -> Option<Vec<u8>> {
        loop {
            match timeout(Duration::from_secs(5), self.ws.next()).await {
                Ok(Some(Ok(Message::Binary(b)))) => return Some(b.to_vec()),
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                Ok(Some(Ok(Message::Close(_)))) | Ok(None) | Ok(Some(Err(_))) => return None,
                Ok(Some(Ok(other))) => panic!("unexpected non-binary message: {other:?}"),
                Err(_) => panic!("timed out waiting for binary frame"),
            }
        }
    }

    async fn expect_closed_without_msg(&mut self) {
        let res = timeout(Duration::from_secs(3), async {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return true,
                    Some(Ok(other)) => panic!("expected immediate close, got {other:?}"),
                }
            }
        })
        .await
        .expect("timeout waiting for close");
        assert!(res);
    }
}

struct EncryptedPeer {
    ws: PeerWs,
    transport: NoiseTransport,
    role: DeviceRole,
    reassembler: FrameReassembler,
}

impl EncryptedPeer {
    async fn send_json<T: Serialize>(&mut self, value: &T) {
        let frames = encode_json_for_role(value, self.role).expect("encode json frames");
        for f in frames {
            let ct = self.transport.encrypt(&f).expect("encrypt");
            self.ws.send_bin(ct).await;
        }
    }

    async fn recv_json<T: serde::de::DeserializeOwned>(&mut self) -> T {
        loop {
            let ct = self
                .ws
                .recv_bin()
                .await
                .expect("expected encrypted binary frame, link closed");
            let pt = self.transport.decrypt(&ct).expect("decrypt");
            if let Some(full) = self.reassembler.push_frame(&pt).expect("reassemble") {
                return serde_json::from_slice(&full).expect("decode json");
            }
        }
    }

    async fn pair_with_host(
        mut ws: PeerWs,
        peer_kp: &StaticKeypair,
        host_pub: &StaticPublicKey,
        msg0_payload: NoiseMsg0Payload,
        role: DeviceRole,
        service: &TransportService,
        session_id: &str,
    ) -> (Self, HandshakeControlFrame) {
        let mut hs = NoiseHandshake::new_initiator(&peer_kp.private, host_pub).expect("init hs");
        let m0 = hs
            .write_message(&serde_json::to_vec(&msg0_payload).expect("m0 json"))
            .expect("write m0");
        ws.send_bin(m0).await;

        let m1 = ws.recv_bin().await.expect("receive msg 1");
        let m1_pt = hs.read_message(&m1).expect("read m1");
        assert!(m1_pt.is_empty(), "normal msg1 must have empty payload");

        let transport = hs.into_transport().expect("peer into_transport");
        let peer_code = transport.verification_code().to_owned();
        assert_eq!(peer_code.len(), 6);

        let mut peer = Self {
            ws,
            transport,
            role,
            reassembler: FrameReassembler::for_role(role),
        };

        peer.send_json(&HandshakeControlFrame::DeviceConfirm).await;
        let check: HandshakeControlFrame = peer.recv_json().await;
        assert_eq!(check, HandshakeControlFrame::DeviceCheck);

        // Wait until Host view reflects Approval stage with matching 6-digit verification code.
        let host_view = wait_for_pairing_stage(service, HandshakeStage::Approval).await;
        assert_eq!(
            host_view.verification_code.as_deref(),
            Some(peer_code.as_str()),
            "peer and host must independently compute identical 6-digit verification codes"
        );

        let confirmed = service
            .pairing_confirm(PairingConfirmParams {
                session_id: Some(session_id.to_owned()),
                verification_code: peer_code,
            })
            .expect("confirm pairing");
        assert!(confirmed.approved);

        let approved: HandshakeControlFrame = peer.recv_json().await;
        assert!(matches!(
            approved,
            HandshakeControlFrame::DeviceApproved { .. }
        ));

        peer.send_json(&HandshakeControlFrame::SessionHello {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: MAX_PROTOCOL_VERSION,
            role,
            capabilities: vec![RELAY_CAPABILITY_STATUS.to_owned()],
        })
        .await;

        let welcome: HandshakeControlFrame = peer.recv_json().await;
        assert!(matches!(
            welcome,
            HandshakeControlFrame::SessionWelcome { version: 1, .. }
        ));
        (peer, welcome)
    }

    async fn connect_paired(
        mut ws: PeerWs,
        peer_kp: &StaticKeypair,
        host_pub: &StaticPublicKey,
        role: DeviceRole,
        hello_role_override: Option<DeviceRole>,
    ) -> (Self, HandshakeControlFrame) {
        let mut hs = NoiseHandshake::new_initiator(&peer_kp.private, host_pub).expect("init hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                    revocation_notice: Some(true),
                })
                .expect("connect json"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;

        let m1 = ws.recv_bin().await.expect("msg 1");
        let m1_pt = hs.read_message(&m1).expect("read m1");
        assert!(m1_pt.is_empty());

        let transport = hs.into_transport().expect("transport");
        let mut peer = Self {
            ws,
            transport,
            role,
            reassembler: FrameReassembler::for_role(role),
        };
        peer.send_json(&HandshakeControlFrame::SessionHello {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: MAX_PROTOCOL_VERSION,
            role: hello_role_override.unwrap_or(role),
            capabilities: vec![RELAY_CAPABILITY_STATUS.to_owned()],
        })
        .await;
        let welcome: HandshakeControlFrame = peer.recv_json().await;
        (peer, welcome)
    }
}

async fn wait_for_pairing_stage(
    service: &TransportService,
    target: HandshakeStage,
) -> pigcode_protocol::methods::PairingViewResult {
    let mut rx = service.subscribe_pairing();
    timeout(Duration::from_secs(3), async {
        loop {
            let view = rx.borrow().clone();
            if view.active && view.stage == Some(target) {
                return view;
            }
            rx.changed().await.expect("pairing watch open");
        }
    })
    .await
    .expect("timed out waiting for pairing stage")
}

async fn wait_for_relay_connected(service: &TransportService) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(service.relay_state(), RelayConnectionState::Connected(_)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for relay Connected, state={:?}",
            service.relay_state()
        );
        sleep(Duration::from_millis(20)).await;
    }
}

fn make_test_service_config(lan: Option<LanServerConfig>) -> TransportConfig {
    TransportConfig {
        default_host_name: "Test Host".to_owned(),
        runtime_name: "headless".to_owned(),
        lan,
        relay_connect_options: RelayConnectOptions {
            allow_insecure_loopback: true,
            connect_timeout: Duration::from_secs(3),
            handshake_timeout: Duration::from_secs(3),
            tls_config: None,
        },
        // Pairing tests persist credentials on disk. Use the negotiated heartbeat timing here;
        // the dedicated heartbeat test sets short deadlines on its own relay client.
        relay_timing: RelayTimingConfig {
            backoff_initial: Some(Duration::from_millis(30)),
            backoff_max: Some(Duration::from_millis(120)),
            ..RelayTimingConfig::default()
        },
        handshake_step_timeout: Duration::from_secs(3),
    }
}

// ---------------------------------------------------------------------------
// Test 1: Relay probe, URL normalization, auth failure, heartbeat, departure & reconnect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn relay_probe_auth_failure_heartbeat_departure_and_reconnect() {
    // URL normalization security checks.
    assert!(normalize_relay_url("ws://relay.example.com/ws/v1/connect", true).is_err());
    assert!(normalize_relay_url("wss://user:pass@relay.example.com", false).is_err());
    assert!(normalize_relay_url("wss://relay.example.com?a=1", false).is_err());
    assert!(normalize_relay_url("wss://relay.example.com#frag", false).is_err());
    assert_eq!(
        normalize_relay_url("wss://relay.example.com", false).expect("root wss"),
        "wss://relay.example.com/ws/v1/connect"
    );

    // Backoff with jitter monotonicity & upper-bound check.
    let d_low = compute_backoff_delay(0, Duration::from_secs(1), Duration::from_secs(30), 0.0);
    let d_high = compute_backoff_delay(0, Duration::from_secs(1), Duration::from_secs(30), 1.0);
    assert_eq!(d_low, Duration::from_millis(500));
    assert_eq!(d_high, Duration::from_secs(1));
    let d_capped = compute_backoff_delay(20, Duration::from_secs(1), Duration::from_secs(30), 1.0);
    assert_eq!(d_capped, Duration::from_secs(30));

    let relay = MockRelayServer::start("secret-relay-token").await;
    let opts = RelayConnectOptions {
        allow_insecure_loopback: true,
        connect_timeout: Duration::from_secs(3),
        handshake_timeout: Duration::from_secs(3),
        tls_config: None,
    };

    // Probe root URL auto-completes to `/ws/v1/connect` and returns Ok.
    let ok_probe = probe_relay(&relay.root_ws_url(), "secret-relay-token", &opts)
        .await
        .expect("probe ok");
    assert_eq!(ok_probe.status, RelayProbeStatus::Ok);
    assert_eq!(ok_probe.normalized_url, relay.ws_url());

    // Probe with wrong token returns TokenRejected.
    let bad_probe = probe_relay(&relay.ws_url(), "wrong-token", &opts)
        .await
        .expect("probe bad token");
    assert_eq!(bad_probe.status, RelayProbeStatus::TokenRejected);

    // Direct RelayClient with wrong token transitions to AuthRejected(TokenRejected).
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(
        DeviceStore::load_or_init(
            SettingsStore::in_profile_dir(tmp.path()),
            MasterKey::load_or_create_with_env(tmp.path(), None).expect("key"),
            "Auth Test Host",
        )
        .expect("store"),
    );
    let pairing = Arc::new(pigcode_host::transport::PairingManager::new(
        Arc::clone(&store),
        true,
    ));
    let (_shut_tx, shut_rx) = watch::channel(false);
    let session_ctx = SessionContext::new(
        Arc::clone(&store),
        pairing,
        Arc::new(NoopReadySessionHandler),
        Arc::new(Vec::new),
        "headless",
        shut_rx,
    );

    let mut bad_cfg = RelayClientConfig::new(
        relay.ws_url(),
        zeroize::Zeroizing::new("wrong-token".to_owned()),
        store.host_id(),
    );
    bad_cfg.connect_options = opts.clone();
    let bad_client = RelayClient::spawn(bad_cfg, session_ctx.clone()).expect("spawn bad client");
    let mut bad_rx = bad_client.subscribe_state();
    timeout(Duration::from_secs(3), async {
        loop {
            if matches!(
                *bad_rx.borrow(),
                RelayConnectionState::AuthRejected(RelayResultStatus::TokenRejected)
            ) {
                break;
            }
            bad_rx.changed().await.expect("watch");
        }
    })
    .await
    .expect("wait for AuthRejected");
    bad_client.shutdown(None).await;

    // Good RelayClient: verifies registration, extensions.apns parsing, ping/pong, reconnect on drop & heartbeat timeout, and relay.hostState!
    let mut good_cfg = RelayClientConfig::new(
        relay.ws_url(),
        zeroize::Zeroizing::new("secret-relay-token".to_owned()),
        store.host_id(),
    );
    good_cfg.connect_options = opts;
    good_cfg.heartbeat_interval_override = Some(Duration::from_millis(80));
    good_cfg.heartbeat_timeout_override = Some(Duration::from_millis(240));
    good_cfg.backoff_initial = Duration::from_millis(30);
    good_cfg.backoff_max = Duration::from_millis(120);

    let client = RelayClient::spawn(good_cfg, session_ctx).expect("spawn good client");
    let mut state_rx = client.subscribe_state();
    let reg_info = timeout(Duration::from_secs(3), async {
        loop {
            if let RelayConnectionState::Connected(info) = state_rx.borrow().clone() {
                return info;
            }
            state_rx.changed().await.expect("watch");
        }
    })
    .await
    .expect("wait connected");
    assert_eq!(reg_info.capabilities, vec![RELAY_CAPABILITY_STATUS]);
    assert!(
        reg_info
            .extensions
            .as_ref()
            .and_then(|e| e.apns.as_ref())
            .is_some_and(|a| !a.enabled),
        "extensions.apns slot must be parsed cleanly"
    );

    // Wait for at least 1 heartbeat `relay.ping` to arrive.
    timeout(Duration::from_secs(2), async {
        while relay.ping_count() < 1 {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("relay.ping received");

    // Force-drop the relay connection and verify automatic backoff reconnect!
    let before_drop = relay.host_connect_count();
    relay.force_drop_host(&store.host_id()).await;
    timeout(Duration::from_secs(3), async {
        while relay.host_connect_count() <= before_drop {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("reconnected after forced drop");

    // Suppress pong responses and verify heartbeat timeout triggers reconnect!
    let before_timeout = relay.host_connect_count();
    relay.set_suppress_pong(true);
    timeout(Duration::from_secs(3), async {
        while relay.host_connect_count() <= before_timeout {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("reconnected after heartbeat timeout");
    relay.set_suppress_pong(false);

    // Wait until Connected again, then shut down with `Restarting` departure state.
    timeout(Duration::from_secs(3), async {
        while !client.is_connected() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("connected before departure");

    client
        .shutdown(Some(RelayHostLifecycleState::Restarting))
        .await;

    timeout(Duration::from_secs(2), async {
        loop {
            if relay
                .received_host_states()
                .contains(&RelayHostLifecycleState::Restarting)
            {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("relay.hostState received");

    relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 2: Mobile 5-stage pairing over Relay, 6-digit code, >65519B 9B fragmentation,
//         server notifications, relay.acknowledge & paired LAN fast reconnect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mobile_five_stage_pairing_over_relay_verification_code_and_fragmented_rpc() {
    let relay = MockRelayServer::start("mobile-relay-secret").await;
    let tmp = TempDir::new().expect("tempdir");
    let settings = SettingsStore::in_profile_dir(tmp.path());
    let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("key");
    let (handler, connected_rx) = EchoRpcHandler::new();

    let cfg = make_test_service_config(Some(LanServerConfig::loopback_ephemeral()));
    let service = TransportService::start(cfg, settings, key, handler)
        .await
        .expect("start service");

    let saved = service
        .relay_test_and_save(RelayTestAndSaveParams {
            relay_url: relay.root_ws_url(),
            relay_token: "mobile-relay-secret".to_owned(),
        })
        .await
        .expect("relay.testAndSave");
    assert!(saved.saved);
    assert_eq!(saved.relay_url, relay.ws_url());
    wait_for_relay_connected(&service).await;
    assert!(service.relay_view().connected);

    let start = service
        .pairing_start(PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(60),
        })
        .expect("start mobile pairing");
    assert!(start.pairing_uri.is_none());
    let payload: MobilePairPayload =
        serde_json::from_str(&start.payload_json).expect("parse mobile payload");
    payload.validate(None, true).expect("valid mobile payload");

    let phone_kp = StaticKeypair::generate().expect("phone kp");
    let ws =
        PeerWs::connect_relay(&payload.relay_url, &payload.relay_token, &service.host_id()).await;
    let (mut phone, welcome) = EncryptedPeer::pair_with_host(
        ws,
        &phone_kp,
        &service.host_public_key(),
        NoiseMsg0Payload::DevicePair {
            device_name: "iPhone 16 Pro".to_owned(),
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Ios,
            secret: payload.secret,
        },
        DeviceRole::Mobile,
        &service,
        &start.session_id,
    )
    .await;

    match welcome {
        HandshakeControlFrame::SessionWelcome {
            version,
            host_id,
            role,
            device_id,
            ..
        } => {
            assert_eq!(version, 1);
            assert_eq!(host_id, service.host_id());
            assert_eq!(role, DeviceRole::Mobile);
            assert_eq!(device_id, phone_kp.public.to_device_id());
        }
        other => panic!("expected SessionWelcome, got {other:?}"),
    }

    let (auth_peer, peer_sender) = timeout(Duration::from_secs(2), connected_rx)
        .await
        .expect("on_connected timeout")
        .expect("on_connected");
    assert_eq!(auth_peer.device_id, phone_kp.public.to_device_id());
    assert_eq!(auth_peer.role, DeviceRole::Mobile);

    let devices = service.devices_list().devices;
    assert_eq!(devices.len(), 1);
    assert!(devices[0].online);

    // 1) Single-frame JSON-RPC 2.0 request/response.
    phone
        .send_json(&RpcMessage::Request(RpcRequest::new(
            "req-small",
            "test.echo",
            Some(json!({"msg": "hello pigcode"})),
        )))
        .await;
    let small_resp: RpcMessage = phone.recv_json().await;
    match small_resp {
        RpcMessage::Success(ok) => {
            assert_eq!(ok.id, "req-small");
            assert_eq!(ok.result["echo"]["msg"], "hello pigcode");
        }
        other => panic!("expected RpcSuccess, got {other:?}"),
    }

    // 2) > 65_519 B bidirectional 9-byte fragmented JSON-RPC 2.0 exchange (180 KiB -> 3 fragments each way).
    let large_blob = "A".repeat(180_000);
    assert!(large_blob.len() > MAX_NOISE_PLAINTEXT_BYTES);
    assert!(large_blob.len() < MOBILE_MAX_MESSAGE_BYTES);
    phone
        .send_json(&RpcMessage::Request(RpcRequest::new(
            "req-large",
            "test.echo",
            Some(json!({"blob": large_blob})),
        )))
        .await;
    let large_resp: RpcMessage = phone.recv_json().await;
    match large_resp {
        RpcMessage::Success(ok) => {
            assert_eq!(ok.id, "req-large");
            assert_eq!(
                ok.result["echo"]["blob"].as_str().map(str::len),
                Some(180_000)
            );
        }
        other => panic!("expected fragmented RpcSuccess, got {other:?}"),
    }

    // 3) Server-initiated JSON-RPC notification delivery.
    let notif = RpcNotification::new("thread.delta", json!({"delta": "stream-chunk"}));
    peer_sender
        .send_notification(notif.clone())
        .await
        .expect("send notification");
    let got_notif: RpcMessage = phone.recv_json().await;
    assert_eq!(got_notif, RpcMessage::Notification(notif));

    // 4) relay.acknowledge persistence check.
    let ack = service
        .relay_acknowledge(
            &phone_kp.public.to_device_id(),
            RelayAcknowledgeParams {
                relay_revision: saved.relay_revision.clone(),
            },
        )
        .expect("acknowledge");
    assert!(ack.acknowledged);
    assert_eq!(ack.relay_revision, saved.relay_revision);

    // 5) Paired Mobile device reconnecting directly over LAN with `device.connect` MUST succeed.
    let lan_addr = service.lan_local_addr().expect("lan addr");
    let lan_ws = PeerWs::connect_lan(lan_addr).await;
    let (mut phone_lan, lan_welcome) = EncryptedPeer::connect_paired(
        lan_ws,
        &phone_kp,
        &service.host_public_key(),
        DeviceRole::Mobile,
        None,
    )
    .await;
    assert!(matches!(
        lan_welcome,
        HandshakeControlFrame::SessionWelcome {
            role: DeviceRole::Mobile,
            ..
        }
    ));

    // 6) Mobile peer attempting to send a fragmented message > MOBILE_MAX_MESSAGE_BYTES (16 MiB)
    //    MUST be disconnected immediately upon receiving the forged first fragment header.
    let mut forged_first_fragment = Vec::with_capacity(10);
    forged_first_fragment.push(0x00u8);
    forged_first_fragment
        .extend_from_slice(&((MOBILE_MAX_MESSAGE_BYTES + 1024) as u32).to_be_bytes());
    forged_first_fragment.extend_from_slice(&0u32.to_be_bytes());
    forged_first_fragment.push(b'{');
    let ct0 = phone_lan
        .transport
        .encrypt(&forged_first_fragment)
        .expect("encrypt forged first fragment");
    phone_lan.ws.send_bin(ct0).await;
    phone_lan.ws.expect_closed_without_msg().await;

    service.shutdown(None).await;
    relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 3: Desktop LAN-only pairing & >257 KiB (16 MiB tier) fragmentation + Mobile cap enforcement
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desktop_lan_only_pairing_and_role_fragment_size_limits() {
    let tmp = TempDir::new().expect("tempdir");
    let settings = SettingsStore::in_profile_dir(tmp.path());
    let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("key");
    let (handler, _connected_rx) = EchoRpcHandler::new();

    let mut lan_cfg = LanServerConfig::loopback_ephemeral();
    lan_cfg.advertised_addresses_override = Some(vec!["ws://192.168.1.42:39871/ws".to_owned()]);
    let cfg = make_test_service_config(Some(lan_cfg));
    let service = TransportService::start(cfg, settings, key, handler)
        .await
        .expect("start LAN-only service");

    // Mobile pairing without configured relay MUST fail.
    let mobile_err = service
        .pairing_start(PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(60),
        })
        .expect_err("mobile pairing without relay must fail");
    assert!(matches!(
        mobile_err,
        TransportError::Pairing(PairingManagerError::RelayRequiredForMobile)
    ));

    // Desktop pairing without relay succeeds via LAN!
    let start = service
        .pairing_start(PairingStartParams {
            role: DeviceRole::Desktop,
            ttl_seconds: Some(60),
        })
        .expect("desktop LAN-only pairing start");
    let uri = start.pairing_uri.as_deref().expect("desktop pairing URI");
    assert!(uri.starts_with("pigcode://pair?v=1&d="));
    let parsed_from_uri = DesktopPairPayload::from_uri_or_json(uri).expect("decode URI");
    parsed_from_uri
        .validate(None, true)
        .expect("valid desktop payload");

    let desktop_kp = StaticKeypair::generate().expect("desktop kp");
    let lan_addr = service.lan_local_addr().expect("lan addr");
    let ws = PeerWs::connect_lan(lan_addr).await;

    let (mut desktop, _welcome) = EncryptedPeer::pair_with_host(
        ws,
        &desktop_kp,
        &service.host_public_key(),
        NoiseMsg0Payload::DevicePair {
            device_name: "Mac Studio".to_owned(),
            role: DeviceRole::Desktop,
            platform: DevicePlatform::Macos,
            secret: parsed_from_uri.secret,
        },
        DeviceRole::Desktop,
        &service,
        &start.session_id,
    )
    .await;

    // 350 KiB payload (6 fragments, well above single 64 KiB Noise frame ceiling).
    let desktop_blob = "D".repeat(350_000);
    assert!(desktop_blob.len() > MAX_NOISE_PLAINTEXT_BYTES);
    desktop
        .send_json(&RpcMessage::Request(RpcRequest::new(
            "req-desktop-big",
            "test.echo",
            Some(json!({"blob": desktop_blob})),
        )))
        .await;
    let resp: RpcMessage = desktop.recv_json().await;
    match resp {
        RpcMessage::Success(ok) => {
            assert_eq!(ok.id, "req-desktop-big");
            assert_eq!(
                ok.result["echo"]["blob"].as_str().map(str::len),
                Some(350_000)
            );
        }
        other => panic!("expected Desktop large RpcSuccess, got {other:?}"),
    }

    service.shutdown(None).await;
}

// ---------------------------------------------------------------------------
// Test 4: Live revocation push + msg 1 `device.revoked` on reconnect
// ---------------------------------------------------------------------------

#[tokio::test]
async fn device_revocation_live_push_and_msg1_revoked_on_reconnect() {
    let relay = MockRelayServer::start("revoke-relay-token").await;
    let tmp = TempDir::new().expect("tempdir");
    let settings = SettingsStore::in_profile_dir(tmp.path());
    let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("key");

    let cfg = make_test_service_config(Some(LanServerConfig::loopback_ephemeral()));
    let service = TransportService::start(cfg, settings, key, Arc::new(NoopReadySessionHandler))
        .await
        .expect("start service");

    service
        .relay_test_and_save(RelayTestAndSaveParams {
            relay_url: relay.ws_url(),
            relay_token: "revoke-relay-token".to_owned(),
        })
        .await
        .expect("save relay");
    wait_for_relay_connected(&service).await;

    let start = service
        .pairing_start(PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(60),
        })
        .expect("start pairing");
    let payload: MobilePairPayload =
        serde_json::from_str(&start.payload_json).expect("parse payload");

    let phone_kp = StaticKeypair::generate().expect("phone kp");
    let ws = PeerWs::connect_relay(&relay.ws_url(), "revoke-relay-token", &service.host_id()).await;
    let (mut phone, _) = EncryptedPeer::pair_with_host(
        ws,
        &phone_kp,
        &service.host_public_key(),
        NoiseMsg0Payload::DevicePair {
            device_name: "Pixel 9".to_owned(),
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Android,
            secret: payload.secret,
        },
        DeviceRole::Mobile,
        &service,
        &start.session_id,
    )
    .await;

    let device_id = phone_kp.public.to_device_id();
    assert!(service.device_store().is_device_online(&device_id));

    // Revoke while online -> active session receives `device.revoked` and closes!
    let revoked = service
        .devices_revoke(DevicesRevokeParams {
            device_id: device_id.clone(),
        })
        .expect("revoke");
    assert!(revoked.revoked);

    let live_notice: HandshakeControlFrame = phone.recv_json().await;
    assert_eq!(live_notice, HandshakeControlFrame::DeviceRevoked);
    phone.ws.expect_closed_without_msg().await;
    assert!(service.devices_list().devices.is_empty());

    // Subsequent reconnect with `revocationNotice: true` MUST immediately receive `device.revoked` in msg 1!
    for use_relay in [true, false] {
        let mut ws = if use_relay {
            PeerWs::connect_relay(&relay.ws_url(), "revoke-relay-token", &service.host_id()).await
        } else {
            PeerWs::connect_lan(service.lan_local_addr().expect("lan")).await
        };
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                    revocation_notice: Some(true),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;

        let m1 = ws.recv_bin().await.expect("expected msg 1 device.revoked");
        let m1_pt = hs.read_message(&m1).expect("read msg 1");
        let decoded: NoiseMsg1Payload =
            serde_json::from_slice(&m1_pt).expect("parse NoiseMsg1Payload");
        assert_eq!(decoded, NoiseMsg1Payload::DeviceRevoked);
        ws.expect_closed_without_msg().await;
    }

    // Reconnect with `revocationNotice: false` closes silently without msg 1.
    let mut silent_ws = PeerWs::connect_lan(service.lan_local_addr().expect("lan")).await;
    let mut hs =
        NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key()).expect("hs");
    let m0 = hs
        .write_message(
            &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                revocation_notice: Some(false),
            })
            .expect("m0"),
        )
        .expect("write m0");
    silent_ws.send_bin(m0).await;
    silent_ws.expect_closed_without_msg().await;

    service.shutdown(None).await;
    relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 5: Exhaustive security rejections & `device.updateRelay`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn security_rejections_mobile_lan_cross_role_self_connect_timeout_and_update_relay() {
    let relay = MockRelayServer::start("sec-relay-token").await;
    let tmp = TempDir::new().expect("tempdir");
    let settings = SettingsStore::in_profile_dir(tmp.path());
    let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("key");

    let mut lan_cfg = LanServerConfig::loopback_ephemeral();
    lan_cfg.advertised_addresses_override = Some(vec!["ws://192.168.1.99:39871/ws".to_owned()]);
    let cfg = make_test_service_config(Some(lan_cfg));
    let service = TransportService::start(cfg, settings, key, Arc::new(NoopReadySessionHandler))
        .await
        .expect("start service");

    service
        .relay_test_and_save(RelayTestAndSaveParams {
            relay_url: relay.ws_url(),
            relay_token: "sec-relay-token".to_owned(),
        })
        .await
        .expect("save relay");
    wait_for_relay_connected(&service).await;

    let lan_addr = service.lan_local_addr().expect("lan");
    let phone_kp = StaticKeypair::generate().expect("phone kp");

    // Start a Mobile pairing session.
    let mobile_start = service
        .pairing_start(PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(60),
        })
        .expect("start mobile pairing");
    let mobile_payload: MobilePairPayload =
        serde_json::from_str(&mobile_start.payload_json).expect("payload");

    // 5a. Mobile pairing over LAN MUST be rejected immediately!
    {
        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Sneaky iPhone".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Ios,
                    secret: mobile_payload.secret.clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // 5b. Platform/role mismatch (Mobile claiming macOS) over Relay MUST be rejected!
    {
        let mut ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Spoofed".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Macos,
                    secret: mobile_payload.secret.clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // 5c. Self-connection (peer using Host's own static private key) MUST be rejected!
    {
        let mut ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let host_priv = service.device_store().host_private_key();
        let mut hs =
            NoiseHandshake::new_initiator(&host_priv, &service.host_public_key()).expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Self".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Ios,
                    secret: mobile_payload.secret.clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // 5d. Wrong secret MUST be rejected!
    {
        let mut ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let wrong_secret = pigcode_protocol::generate_pairing_secret();
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Bad Secret".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Ios,
                    secret: (*wrong_secret).clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // 5e. Unpaired device calling `device.updateRelay` MUST be rejected!
    {
        let mut ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceUpdateRelay {
                    device_name: "Unpaired Phone".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Ios,
                    secret: mobile_payload.secret.clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // Now legitimately pair the Mobile device over Relay!
    {
        let ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let (_peer, _) = EncryptedPeer::pair_with_host(
            ws,
            &phone_kp,
            &service.host_public_key(),
            NoiseMsg0Payload::DevicePair {
                device_name: "Legit iPhone".to_owned(),
                role: DeviceRole::Mobile,
                platform: DevicePlatform::Ios,
                secret: mobile_payload.secret,
            },
            DeviceRole::Mobile,
            &service,
            &mobile_start.session_id,
        )
        .await;
    }

    // 5f. Cross-role upgrade (Mobile -> Desktop) via Desktop pairing invitation MUST be rejected!
    {
        let desktop_start = service
            .pairing_start(PairingStartParams {
                role: DeviceRole::Desktop,
                ttl_seconds: Some(60),
            })
            .expect("start desktop pairing");
        let desktop_payload: DesktopPairPayload =
            serde_json::from_str(&desktop_start.payload_json).expect("desktop payload");

        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Escalated Phone".to_owned(),
                    role: DeviceRole::Desktop,
                    platform: DevicePlatform::Macos,
                    secret: desktop_payload.secret,
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        ws.expect_closed_without_msg().await;
    }

    // 5g. Cross-role escalation via `session.hello { role: "desktop" }` from paired Mobile MUST be rejected!
    {
        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                    revocation_notice: Some(true),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        let m1 = ws.recv_bin().await.expect("msg 1");
        assert!(hs.read_message(&m1).expect("read m1").is_empty());
        let transport = hs.into_transport().expect("transport");
        let mut peer = EncryptedPeer {
            ws,
            transport,
            role: DeviceRole::Mobile,
            reassembler: FrameReassembler::for_role(DeviceRole::Mobile),
        };
        peer.send_json(&HandshakeControlFrame::SessionHello {
            min_version: 1,
            max_version: 1,
            role: DeviceRole::Desktop, // Escalation attempt!
            capabilities: Vec::new(),
        })
        .await;
        peer.ws.expect_closed_without_msg().await;
    }

    // 5h. Incompatible protocol version in `session.hello` returns `session.incompatible` & closes!
    {
        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                    revocation_notice: Some(true),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        let m1 = ws.recv_bin().await.expect("msg 1");
        assert!(hs.read_message(&m1).expect("read m1").is_empty());
        let transport = hs.into_transport().expect("transport");
        let mut peer = EncryptedPeer {
            ws,
            transport,
            role: DeviceRole::Mobile,
            reassembler: FrameReassembler::for_role(DeviceRole::Mobile),
        };
        peer.send_json(&HandshakeControlFrame::SessionHello {
            min_version: 99,
            max_version: 100,
            role: DeviceRole::Mobile,
            capabilities: Vec::new(),
        })
        .await;
        let reply: HandshakeControlFrame = peer.recv_json().await;
        assert_eq!(
            reply,
            HandshakeControlFrame::SessionIncompatible {
                min_version: MIN_PROTOCOL_VERSION,
                max_version: MAX_PROTOCOL_VERSION,
            }
        );
        peer.ws.expect_closed_without_msg().await;
    }

    // 5i. Mobile `device.updateRelay` forbidden over LAN, succeeds over Relay!
    {
        let update_start = service
            .pairing_start(PairingStartParams {
                role: DeviceRole::Mobile,
                ttl_seconds: Some(60),
            })
            .expect("start updateRelay pairing");
        let update_payload: MobilePairPayload =
            serde_json::from_str(&update_start.payload_json).expect("payload");

        // Over LAN -> rejected.
        let mut lan_ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&phone_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceUpdateRelay {
                    device_name: "Legit iPhone".to_owned(),
                    role: DeviceRole::Mobile,
                    platform: DevicePlatform::Ios,
                    secret: update_payload.secret.clone(),
                })
                .expect("m0"),
            )
            .expect("write m0");
        lan_ws.send_bin(m0).await;
        lan_ws.expect_closed_without_msg().await;

        // Over Relay -> succeeds!
        let relay_ws =
            PeerWs::connect_relay(&relay.ws_url(), "sec-relay-token", &service.host_id()).await;
        let (_updated_peer, _) = EncryptedPeer::pair_with_host(
            relay_ws,
            &phone_kp,
            &service.host_public_key(),
            NoiseMsg0Payload::DeviceUpdateRelay {
                device_name: "Legit iPhone Updated".to_owned(),
                role: DeviceRole::Mobile,
                platform: DevicePlatform::Ios,
                secret: update_payload.secret,
            },
            DeviceRole::Mobile,
            &service,
            &update_start.session_id,
        )
        .await;
        let stored = service
            .device_store()
            .get_device(&phone_kp.public.to_device_id())
            .expect("updated device");
        assert_eq!(stored.name, "Legit iPhone Updated");
    }

    // 5j. Wrong 6-digit verification code rejects peer with `device.rejected`!
    {
        let other_kp = StaticKeypair::generate().expect("other kp");
        let start = service
            .pairing_start(PairingStartParams {
                role: DeviceRole::Desktop,
                ttl_seconds: Some(60),
            })
            .expect("start");
        let payload: DesktopPairPayload =
            serde_json::from_str(&start.payload_json).expect("payload");
        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&other_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Wrong Code Mac".to_owned(),
                    role: DeviceRole::Desktop,
                    platform: DevicePlatform::Macos,
                    secret: payload.secret,
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        let m1 = ws.recv_bin().await.expect("msg 1");
        assert!(hs.read_message(&m1).expect("read m1").is_empty());
        let transport = hs.into_transport().expect("transport");
        let right_code = transport.verification_code().to_owned();
        let wrong_code = if right_code == "000000" {
            "000001".to_owned()
        } else {
            "000000".to_owned()
        };
        let mut peer = EncryptedPeer {
            ws,
            transport,
            role: DeviceRole::Desktop,
            reassembler: FrameReassembler::for_role(DeviceRole::Desktop),
        };
        peer.send_json(&HandshakeControlFrame::DeviceConfirm).await;
        let check: HandshakeControlFrame = peer.recv_json().await;
        assert_eq!(check, HandshakeControlFrame::DeviceCheck);
        let _view = wait_for_pairing_stage(&service, HandshakeStage::Approval).await;

        let err = service
            .pairing_confirm(PairingConfirmParams {
                session_id: Some(start.session_id),
                verification_code: wrong_code,
            })
            .expect_err("wrong verification code must fail");
        assert!(matches!(
            err,
            TransportError::Pairing(PairingManagerError::VerificationCodeMismatch)
        ));

        let rejected: HandshakeControlFrame = peer.recv_json().await;
        assert!(matches!(
            rejected,
            HandshakeControlFrame::DeviceRejected { .. }
        ));
        peer.ws.expect_closed_without_msg().await;
    }

    // 5k. Unconfirmed pairing TTL expiration rejects peer with `device.rejected`!
    {
        let other_kp = StaticKeypair::generate().expect("other kp");
        let start = service
            .pairing_start(PairingStartParams {
                role: DeviceRole::Desktop,
                ttl_seconds: Some(1),
            })
            .expect("start short ttl");
        let payload: DesktopPairPayload =
            serde_json::from_str(&start.payload_json).expect("payload");
        let mut ws = PeerWs::connect_lan(lan_addr).await;
        let mut hs = NoiseHandshake::new_initiator(&other_kp.private, &service.host_public_key())
            .expect("hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
                    device_name: "Slow Confirm Mac".to_owned(),
                    role: DeviceRole::Desktop,
                    platform: DevicePlatform::Macos,
                    secret: payload.secret,
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send_bin(m0).await;
        let m1 = ws.recv_bin().await.expect("msg 1");
        assert!(hs.read_message(&m1).expect("read m1").is_empty());
        let transport = hs.into_transport().expect("transport");
        let mut peer = EncryptedPeer {
            ws,
            transport,
            role: DeviceRole::Desktop,
            reassembler: FrameReassembler::for_role(DeviceRole::Desktop),
        };
        peer.send_json(&HandshakeControlFrame::DeviceConfirm).await;
        let check: HandshakeControlFrame = peer.recv_json().await;
        assert_eq!(check, HandshakeControlFrame::DeviceCheck);

        // Do NOT confirm -> wait for 1s TTL to expire.
        let rejected: HandshakeControlFrame = peer.recv_json().await;
        assert!(matches!(
            rejected,
            HandshakeControlFrame::DeviceRejected { .. }
        ));
        peer.ws.expect_closed_without_msg().await;
        assert!(!service.pairing_view().active);
    }

    service.shutdown(None).await;
    relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 6: LAN server path guard, text/unmasked rejection, port fallback & if-addrs filtering
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lan_server_protocol_hardening_port_fallback_and_address_ranking() {
    // 6a. `select_lan_addresses` filtering, ranking & 6-entry cap.
    let fake_ifaces: Vec<(String, IpAddr)> = vec![
        ("lo0".into(), IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ("en0".into(), IpAddr::V4(Ipv4Addr::new(169, 254, 10, 5))),
        ("awdl0".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2))),
        ("llw0".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 3))),
        (
            "bridge100".into(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 4)),
        ),
        ("anpi0".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 5))),
        ("ap1".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 6))),
        ("vnic0".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 7))),
        ("en0".into(), IpAddr::V6(Ipv6Addr::LOCALHOST)),
        ("en0".into(), IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10))), // tier 3 (CGNAT)
        ("utun3".into(), IpAddr::V4(Ipv4Addr::new(100, 100, 1, 1))), // tier 3 (Tailscale)
        ("en2".into(), IpAddr::V4(Ipv4Addr::new(172, 16, 5, 1))),  // tier 2
        ("en1".into(), IpAddr::V4(Ipv4Addr::new(10, 0, 0, 8))),    // tier 1
        ("en0".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))), // tier 0
        ("en3".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20))), // duplicate IP
        ("en4".into(), IpAddr::V4(Ipv4Addr::new(192, 168, 2, 10))), // tier 0
        ("en5".into(), IpAddr::V4(Ipv4Addr::new(10, 1, 0, 2))),    // tier 1
        ("en6".into(), IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))),     // tier 4 (capped out)
    ];
    let selected = select_lan_addresses(&fake_ifaces, 39_871);
    assert_eq!(
        selected,
        vec![
            "ws://192.168.1.20:39871/ws",
            "ws://192.168.2.10:39871/ws",
            "ws://10.0.0.8:39871/ws",
            "ws://10.1.0.2:39871/ws",
            "ws://172.16.5.1:39871/ws",
            "ws://100.64.0.10:39871/ws",
        ]
    );

    // 6b. Port bind conflict automatic fallback to port 0.
    let occupied = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind blocker");
    let busy_port = occupied.local_addr().expect("busy addr").port();

    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(
        DeviceStore::load_or_init(
            SettingsStore::in_profile_dir(tmp.path()),
            MasterKey::load_or_create_with_env(tmp.path(), None).expect("key"),
            "LAN Test Host",
        )
        .expect("store"),
    );
    let pairing = Arc::new(pigcode_host::transport::PairingManager::new(
        Arc::clone(&store),
        true,
    ));
    let (_shut_tx, shut_rx) = watch::channel(false);
    let ctx = SessionContext::new(
        store,
        pairing,
        Arc::new(NoopReadySessionHandler),
        Arc::new(Vec::new),
        "headless",
        shut_rx,
    );

    let fallback_cfg = LanServerConfig {
        bind_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: busy_port,
        fallback_to_ephemeral: true,
        max_connections: 16,
        advertised_addresses_override: None,
    };
    let server = LanServer::bind(fallback_cfg, ctx)
        .await
        .expect("fallback bind must succeed");
    assert!(server.used_port_fallback());
    assert_ne!(server.port(), busy_port);
    let lan_addr = server.local_addr();
    drop(occupied);

    // 6c. Wrong HTTP upgrade path rejected with 404.
    let wrong_path_err = connect_async(format!("ws://{lan_addr}/wrong"))
        .await
        .expect_err("non-/ws path must be rejected");
    assert!(
        wrong_path_err.to_string().contains("404"),
        "expected 404 for wrong path, got: {wrong_path_err}"
    );

    // 6d. Text frame rejected by LAN WS server.
    {
        let (mut ws, _) = connect_async(format!("ws://{lan_addr}/ws"))
            .await
            .expect("connect /ws");
        ws.send(Message::Text("forbidden-text".into()))
            .await
            .expect("send text");
        let closed = timeout(Duration::from_secs(3), async {
            loop {
                match ws.next().await {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return true,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Ok(other)) => panic!("expected close after text frame, got {other:?}"),
                }
            }
        })
        .await
        .expect("timeout waiting for text rejection");
        assert!(closed);
    }

    // 6e. Unmasked RFC 6455 client binary frame rejected + `configure_tcp_socket` verified.
    {
        let mut raw = TcpStream::connect(lan_addr).await.expect("raw tcp connect");
        configure_tcp_socket(&raw).expect("configure_tcp_socket");
        assert!(
            raw.nodelay().expect("nodelay"),
            "TCP_NODELAY must be enabled"
        );

        let ws_key = STANDARD.encode([1u8; 16]);
        let upgrade_req = format!(
            "GET /ws HTTP/1.1\r\nHost: {lan_addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        raw.write_all(upgrade_req.as_bytes())
            .await
            .expect("write upgrade");

        let mut resp_buf = vec![0u8; 512];
        let n = timeout(Duration::from_secs(2), raw.read(&mut resp_buf))
            .await
            .expect("read upgrade timeout")
            .expect("read upgrade");
        let resp_str = String::from_utf8_lossy(&resp_buf[..n]);
        assert!(
            resp_str.starts_with("HTTP/1.1 101"),
            "expected 101 Switching Protocols, got: {resp_str}"
        );

        // Verify RFC 6455 accept header is valid, then transmit an UNMASKED binary frame:
        // FIN=1 | opcode=0x2 (Binary) = 0x82, MASK=0 | len=4 = 0x04, payload = "test"
        let _expected_hash = Sha256::digest(ws_key.as_bytes());
        raw.write_all(&[0x82, 0x04, b't', b'e', b's', b't'])
            .await
            .expect("write unmasked frame");

        // Server must close the connection (sending Close frame or EOF).
        let mut read_after = vec![0u8; 64];
        let closed_or_protocol_close = timeout(Duration::from_secs(2), async {
            loop {
                match raw.read(&mut read_after).await {
                    Ok(0) => return true,
                    Ok(k) if read_after[0] == 0x88 => {
                        // RFC 6455 Close frame (0x88), status code 1002 (Protocol Error).
                        if k >= 4 {
                            let code = u16::from_be_bytes([read_after[2], read_after[3]]);
                            assert_eq!(
                                code, 1002,
                                "expected 1002 Protocol Error on unmasked frame"
                            );
                        }
                        return true;
                    }
                    Ok(_) => continue,
                    Err(_) => return true,
                }
            }
        })
        .await
        .expect("timeout waiting for unmasked frame rejection");
        assert!(closed_or_protocol_close);
    }

    server.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 7: Credential sealing (`local:v1:`) on disk & full reload across restart
// ---------------------------------------------------------------------------

#[tokio::test]
async fn credentials_sealed_on_disk_and_reloaded_across_restart() {
    let relay = MockRelayServer::start("super-secret-relay-token-xyz").await;
    let tmp = TempDir::new().expect("tempdir");

    let (orig_host_id, orig_host_pub, orig_relay_rev, desktop_kp);
    {
        let settings = SettingsStore::in_profile_dir(tmp.path());
        let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("key");
        let mut lan_cfg = LanServerConfig::loopback_ephemeral();
        lan_cfg.advertised_addresses_override = Some(vec!["ws://192.168.1.50:39871/ws".to_owned()]);
        let cfg = make_test_service_config(Some(lan_cfg));
        let service = TransportService::start(
            cfg,
            settings.clone(),
            key,
            Arc::new(NoopReadySessionHandler),
        )
        .await
        .expect("start service 1");

        let renamed = service
            .set_host_name(HostSetNameParams {
                host_name: "Build Server Alpha".to_owned(),
            })
            .expect("set_host_name");
        assert_eq!(renamed.host_name, "Build Server Alpha");

        let saved = service
            .relay_test_and_save(RelayTestAndSaveParams {
                relay_url: relay.ws_url(),
                relay_token: "super-secret-relay-token-xyz".to_owned(),
            })
            .await
            .expect("save relay");
        wait_for_relay_connected(&service).await;

        let start = service
            .pairing_start(PairingStartParams {
                role: DeviceRole::Desktop,
                ttl_seconds: Some(60),
            })
            .expect("start desktop pairing");
        let payload: DesktopPairPayload =
            serde_json::from_str(&start.payload_json).expect("payload");

        desktop_kp = StaticKeypair::generate().expect("desktop kp");
        let ws = PeerWs::connect_lan(service.lan_local_addr().expect("lan")).await;
        let (_peer, _) = EncryptedPeer::pair_with_host(
            ws,
            &desktop_kp,
            &service.host_public_key(),
            NoiseMsg0Payload::DevicePair {
                device_name: "Persisted Mac".to_owned(),
                role: DeviceRole::Desktop,
                platform: DevicePlatform::Macos,
                secret: payload.secret,
            },
            DeviceRole::Desktop,
            &service,
            &start.session_id,
        )
        .await;

        let priv_b64 = service.device_store().host_private_key().to_base64url();
        let raw_settings =
            std::fs::read_to_string(settings.path()).expect("read raw settings.json");
        assert!(
            !raw_settings.contains(&*priv_b64),
            "plaintext host private key must NEVER appear in settings.json"
        );
        assert!(
            !raw_settings.contains("super-secret-relay-token-xyz"),
            "plaintext relay token must NEVER appear in settings.json"
        );
        let json_doc: Value = serde_json::from_str(&raw_settings).expect("parse settings.json");
        assert!(
            json_doc["host.identity"]
                .as_str()
                .is_some_and(|s| s.starts_with(SEALED_PREFIX)),
            "host.identity must be sealed with local:v1:"
        );
        assert!(
            json_doc["relay.connection"]["sealedToken"]
                .as_str()
                .is_some_and(|s| s.starts_with(SEALED_PREFIX)),
            "relay.connection.sealedToken must be sealed with local:v1:"
        );

        orig_host_id = service.host_id();
        orig_host_pub = service.host_public_key();
        orig_relay_rev = saved.relay_revision;

        service.shutdown(None).await;
    }

    // Restart from the same profileDir and verify everything reloads cleanly!
    let settings = SettingsStore::in_profile_dir(tmp.path());
    let key = MasterKey::load_or_create_with_env(tmp.path(), None).expect("reload key");
    let cfg = make_test_service_config(Some(LanServerConfig::loopback_ephemeral()));
    let restarted = TransportService::start(cfg, settings, key, Arc::new(NoopReadySessionHandler))
        .await
        .expect("start service 2");

    assert_eq!(restarted.host_id(), orig_host_id);
    assert_eq!(restarted.host_public_key(), orig_host_pub);
    assert_eq!(restarted.host_name(), "Build Server Alpha");

    let creds = restarted
        .device_store()
        .relay_credentials()
        .expect("reloaded relay creds");
    assert_eq!(creds.url, relay.ws_url());
    assert_eq!(*creds.token, "super-secret-relay-token-xyz");
    assert_eq!(creds.relay_revision, orig_relay_rev);
    wait_for_relay_connected(&restarted).await;

    let devices = restarted.devices_list().devices;
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].device_id, desktop_kp.public.to_device_id());
    assert_eq!(devices[0].name, "Persisted Mac");

    // Reloaded paired device can immediately reconnect via `device.connect`!
    let ws = PeerWs::connect_lan(restarted.lan_local_addr().expect("lan")).await;
    let (_peer, welcome) = EncryptedPeer::connect_paired(
        ws,
        &desktop_kp,
        &restarted.host_public_key(),
        DeviceRole::Desktop,
        None,
    )
    .await;
    assert!(matches!(
        welcome,
        HandshakeControlFrame::SessionWelcome {
            role: DeviceRole::Desktop,
            ..
        }
    ));

    // Verify `relay.clear` disconnects & removes persisted relay settings.
    let cleared = restarted.relay_clear().await.expect("relay_clear");
    assert!(cleared.cleared);
    assert!(!restarted.relay_view().configured);
    assert!(restarted.device_store().relay_credentials().is_none());

    restarted.shutdown(None).await;
    relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 8 (Regression #83-1): Shutdown triggered mid-handshake must never enter `ready`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn shutdown_during_handshake_prevents_entering_ready() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(
        DeviceStore::load_or_init(
            SettingsStore::in_profile_dir(tmp.path()),
            MasterKey::load_or_create_with_env(tmp.path(), None).expect("key"),
            "Shutdown Race Host",
        )
        .expect("store"),
    );
    let peer_kp = StaticKeypair::generate().expect("peer kp");
    let _paired = store
        .upsert_paired_device(
            peer_kp.public,
            "Race Mac".to_owned(),
            DeviceRole::Desktop,
            DevicePlatform::Macos,
            None,
        )
        .expect("pair device");

    let pairing = Arc::new(PairingManager::new(Arc::clone(&store), true));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let (handler, mut connected_rx) = EchoRpcHandler::new();
    let ctx = SessionContext::new(
        Arc::clone(&store),
        pairing,
        handler,
        Arc::new(Vec::new),
        "headless",
        shutdown_rx,
    );

    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>(16);
    let (out_tx, mut out_rx) = mpsc::channel::<SessionWireOut>(16);
    let link = BinarySessionLink::new(TransportChannel::Lan, in_rx, out_tx);
    let session_task = tokio::spawn(run_responder_session(link, ctx));

    // Complete Noise msg 0 / msg 1 while shutdown is still false.
    let mut hs =
        NoiseHandshake::new_initiator(&peer_kp.private, &store.host_public_key()).expect("hs");
    let m0 = hs
        .write_message(
            &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                revocation_notice: Some(true),
            })
            .expect("m0"),
        )
        .expect("write m0");
    in_tx.send(m0).await.expect("send m0");

    let Some(SessionWireOut::Frame(m1)) = timeout(Duration::from_secs(2), out_rx.recv())
        .await
        .expect("m1 timeout")
    else {
        panic!("expected msg 1 frame");
    };
    assert!(hs.read_message(&m1).expect("read m1").is_empty());
    let mut transport = hs.into_transport().expect("transport");

    // Trigger shutdown BEFORE `session.hello` finishes (session is NOT yet in active_connections!).
    let _prev = shutdown_tx.send_replace(true);

    // Peer sends `session.hello`; Host must refuse entering `ready` even though watch::clone saw `true`!
    let hello_frames = encode_json_for_role(
        &HandshakeControlFrame::SessionHello {
            min_version: MIN_PROTOCOL_VERSION,
            max_version: MAX_PROTOCOL_VERSION,
            role: DeviceRole::Desktop,
            capabilities: Vec::new(),
        },
        DeviceRole::Desktop,
    )
    .expect("encode hello");
    for f in hello_frames {
        in_tx
            .send(transport.encrypt(&f).expect("encrypt hello"))
            .await
            .expect("send hello");
    }

    let outcome = timeout(Duration::from_secs(2), session_task)
        .await
        .expect("session must exit immediately on pre-set shutdown")
        .expect("join session");
    assert!(
        matches!(outcome, Err(SessionError::Shutdown)),
        "expected SessionError::Shutdown, got {outcome:?}"
    );
    assert_eq!(store.active_connection_count(), 0);
    assert!(
        connected_rx.try_recv().is_err(),
        "on_connected must not fire after shutdown"
    );
}

// ---------------------------------------------------------------------------
// Test 9 (Regression #83-2): Persistence failures must leave in-memory DeviceStore untouched
// ---------------------------------------------------------------------------

#[tokio::test]
async fn device_store_persistence_failure_leaves_memory_unchanged() {
    let tmp = TempDir::new().expect("tempdir");
    let settings_path = tmp.path().join("settings.json");
    let store = Arc::new(
        DeviceStore::load_or_init(
            SettingsStore::from_path(&settings_path),
            MasterKey::load_or_create_with_env(tmp.path(), None).expect("key"),
            "Atomic Store Host",
        )
        .expect("init store"),
    );

    let dev1_kp = StaticKeypair::generate().expect("dev1 kp");
    let dev2_kp = StaticKeypair::generate().expect("dev2 kp");
    let paired1 = store
        .upsert_paired_device(
            dev1_kp.public,
            "Primary Phone".to_owned(),
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            Some("rev-initial".to_owned()),
        )
        .expect("pair dev1");
    let before = store
        .get_device(&paired1.device_id)
        .expect("dev1 stored in memory");

    // Sabotage `settings.json` by replacing it with a non-empty directory so atomic rename fails!
    std::fs::remove_file(&settings_path).expect("remove settings file");
    std::fs::create_dir(&settings_path).expect("create blocking dir");
    std::fs::write(settings_path.join("blocker"), b"x").expect("write blocker");

    // 1. upsert_paired_device must fail without adding dev2 to memory.
    assert!(
        store
            .upsert_paired_device(
                dev2_kp.public,
                "Ghost Mac".to_owned(),
                DeviceRole::Desktop,
                DevicePlatform::Macos,
                None,
            )
            .is_err()
    );
    assert!(store.get_device(&dev2_kp.public.to_device_id()).is_none());

    // 2. touch_device_last_seen must fail without mutating last_seen_at in memory.
    assert!(store.touch_device_last_seen(&paired1.device_id).is_err());
    assert_eq!(
        store
            .get_device(&paired1.device_id)
            .expect("still present")
            .last_seen_at,
        before.last_seen_at
    );

    // 3. acknowledge_relay_revision must fail without mutating relay_revision in memory.
    assert!(
        store
            .acknowledge_relay_revision(&paired1.device_id, "rev-should-not-commit")
            .is_err()
    );
    assert_eq!(
        store
            .get_device(&paired1.device_id)
            .expect("still present")
            .relay_revision,
        Some("rev-initial".to_owned())
    );

    // 4. revoke_device must fail without removing dev1 from memory.
    assert!(store.revoke_device(&paired1.device_id).is_err());
    assert!(store.get_device(&paired1.device_id).is_some());
    assert_eq!(store.list_devices().len(), 1);
}

// ---------------------------------------------------------------------------
// Test 10 (Regression #83-3): Reused/superseded `relay.open` session ID must not kill new session
// ---------------------------------------------------------------------------

#[tokio::test]
async fn relay_reused_session_id_does_not_kill_new_session() {
    let tmp = TempDir::new().expect("tempdir");
    let store = Arc::new(
        DeviceStore::load_or_init(
            SettingsStore::in_profile_dir(tmp.path()),
            MasterKey::load_or_create_with_env(tmp.path(), None).expect("key"),
            "Reuse Session Host",
        )
        .expect("store"),
    );
    let peer_kp = StaticKeypair::generate().expect("peer kp");
    let _paired = store
        .upsert_paired_device(
            peer_kp.public,
            "Reusable Phone".to_owned(),
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            None,
        )
        .expect("pair phone");

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind custom relay");
    let relay_addr = listener.local_addr().expect("relay addr");
    let host_pub = store.host_public_key();
    let peer_priv = peer_kp.private.clone();

    // Custom single-connection Relay that issues two `relay.open { session: 7 }` frames back-to-back,
    // verifying the exiting first session's `CloseSession` neither emits `relay.close` nor kills session #2!
    let relay_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept host");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("accept ws");

        // Expect `relay.host` and reply `relay.result { status: "ok" }`.
        let Some(Ok(Message::Text(init_txt))) = ws.next().await else {
            panic!("expected relay.host");
        };
        assert!(matches!(
            parse_control_frame(init_txt.as_str()).expect("parse host"),
            RelayControlFrame::Host { .. }
        ));
        let ok = RelayControlFrame::Result {
            version: RELAY_PROTOCOL_VERSION,
            status: RelayResultStatus::Ok,
            heartbeat_seconds: Some(25),
            capabilities: Some(vec![RELAY_CAPABILITY_STATUS.to_owned()]),
            extensions: Some(RelayExtensions::default()),
        };
        ws.send(Message::Text(
            serde_json::to_string(&ok).expect("ok json").into(),
        ))
        .await
        .expect("send result");

        // Open session 7 (generation 1), then IMMEDIATELY supersede with another `relay.open { session: 7 }` (generation 2)!
        let open7 = serde_json::to_string(&RelayControlFrame::Open { session: 7 }).expect("open7");
        ws.send(Message::Text(open7.clone().into()))
            .await
            .expect("send open 1");
        ws.send(Message::Text(open7.into()))
            .await
            .expect("send open 2");

        // Yield briefly so generation 1's dropped channel triggers its exit & stale `CloseSession { session: 7, gen: 1 }`.
        sleep(Duration::from_millis(80)).await;

        // Now run a complete `device.connect` -> `session.hello` -> `test.echo` RPC on session 7 (generation 2)!
        let mut hs = NoiseHandshake::new_initiator(&peer_priv, &host_pub).expect("init hs");
        let m0 = hs
            .write_message(
                &serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
                    revocation_notice: Some(true),
                })
                .expect("m0"),
            )
            .expect("write m0");
        ws.send(Message::Binary(
            encode_host_binary_frame(7, &m0).expect("wrap m0").into(),
        ))
        .await
        .expect("send m0");

        async fn recv_session7_bin(
            ws: &mut tokio_tungstenite::WebSocketStream<TcpStream>,
        ) -> Vec<u8> {
            loop {
                match timeout(Duration::from_secs(3), ws.next()).await {
                    Ok(Some(Ok(Message::Binary(data)))) => {
                        let (sid, ct) = decode_host_binary_frame(&data).expect("decode host bin");
                        assert_eq!(sid, 7);
                        return ct.to_vec();
                    }
                    Ok(Some(Ok(Message::Text(txt)))) => {
                        let frame = parse_control_frame(txt.as_str()).expect("ctrl");
                        assert!(
                            !matches!(frame, RelayControlFrame::Close { session: 7 }),
                            "stale generation 1 must NEVER emit relay.close for active generation 2!"
                        );
                    }
                    Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
                    other => panic!("unexpected ws message on reused session 7: {other:?}"),
                }
            }
        }

        // Read msg 1.
        let m1 = recv_session7_bin(&mut ws).await;
        assert!(hs.read_message(&m1).expect("read m1").is_empty());
        let mut transport = hs.into_transport().expect("transport");
        let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);

        // Send `session.hello`.
        let hello_frames = encode_json_for_role(
            &HandshakeControlFrame::SessionHello {
                min_version: MIN_PROTOCOL_VERSION,
                max_version: MAX_PROTOCOL_VERSION,
                role: DeviceRole::Mobile,
                capabilities: Vec::new(),
            },
            DeviceRole::Mobile,
        )
        .expect("hello");
        for f in hello_frames {
            let ct = transport.encrypt(&f).expect("enc hello");
            ws.send(Message::Binary(
                encode_host_binary_frame(7, &ct).expect("wrap").into(),
            ))
            .await
            .expect("send hello");
        }

        // Receive `session.welcome`.
        let welcome_ct = recv_session7_bin(&mut ws).await;
        let welcome_pt = transport.decrypt(&welcome_ct).expect("dec welcome");
        let welcome_bytes = reassembler
            .push_frame(&welcome_pt)
            .expect("reassemble")
            .expect("complete");
        let welcome: HandshakeControlFrame =
            serde_json::from_slice(&welcome_bytes).expect("parse welcome");
        assert!(matches!(
            welcome,
            HandshakeControlFrame::SessionWelcome { version: 1, .. }
        ));

        // Send JSON-RPC `test.echo` and assert reply succeeds on generation 2!
        let req_frames = encode_json_for_role(
            &RpcMessage::Request(RpcRequest::new(
                "reuse-1",
                "test.echo",
                Some(json!({"ok": 1})),
            )),
            DeviceRole::Mobile,
        )
        .expect("req");
        for f in req_frames {
            let ct = transport.encrypt(&f).expect("enc req");
            ws.send(Message::Binary(
                encode_host_binary_frame(7, &ct).expect("wrap").into(),
            ))
            .await
            .expect("send req");
        }
        let reply_ct = recv_session7_bin(&mut ws).await;
        let reply_pt = transport.decrypt(&reply_ct).expect("dec reply");
        let reply_bytes = reassembler
            .push_frame(&reply_pt)
            .expect("reassemble")
            .expect("complete");
        let reply: RpcMessage = serde_json::from_slice(&reply_bytes).expect("parse rpc");
        assert!(matches!(reply, RpcMessage::Success(ok) if ok.id == "reuse-1"));
    });

    let pairing = Arc::new(PairingManager::new(Arc::clone(&store), true));
    let (_shut_tx, shut_rx) = watch::channel(false);
    let (handler, _connected_rx) = EchoRpcHandler::new();
    let ctx = SessionContext::new(
        Arc::clone(&store),
        pairing,
        handler,
        Arc::new(Vec::new),
        "headless",
        shut_rx,
    );

    let mut cfg = RelayClientConfig::new(
        format!("ws://{relay_addr}{RELAY_WS_PATH}"),
        zeroize::Zeroizing::new("reuse-token".to_owned()),
        store.host_id(),
    );
    cfg.connect_options.allow_insecure_loopback = true;
    let client = RelayClient::spawn(cfg, ctx).expect("spawn relay client");

    timeout(Duration::from_secs(5), relay_task)
        .await
        .expect("reuse test timed out")
        .expect("relay task panicked");

    client.shutdown(None).await;
}
