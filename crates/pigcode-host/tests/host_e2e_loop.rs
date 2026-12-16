//! Full-stack HostRuntime end-to-end tests (`M1-16`):
//!
//! 1. **Pure-Rust full-loop E2E (default, zero Dart dependency)**:
//!    - In-process Mock Relay v1 + full `HostRuntime` + `AdminSocketClient`
//!    - `host.status` / `host.setName` / `relay.testAndSave` / `pairing.start`
//!    - Simulated Mobile peer 5-stage `snow` Noise IK pairing + 6-digit code confirmation + `session.hello`/`welcome`
//!    - Simulated Desktop peer LAN pairing + strict role isolation (`project.add` Desktop vs Mobile `rootPath` redaction + `FORBIDDEN`)
//!    - `agent.configure` (mock ACP subprocess) → `thread.create` → `run.start` → live `thread.delta`
//!      → `request.details` + `run.respondApproval` → run completion + zero-pollution Git checkpoints
//!      (`HEAD` & `.git/index` untouched)
//!    - Simulated crash & restart verifying two-stage crash recovery (Stage-1 DB + Stage-2 orphan process tree sweep)
//!    - `host.stop` five-step graceful shutdown delivering `relay.hostState("exited")` and releasing `host.lock`
//! 2. **Compiled `pigcode` CLI binary smoke test** (offline JSON status + live control subcommands).
//! 3. **Real cross-process Rust ↔ Dart Noise IK + 9B fragmented framing loopback (`#[ignore]`)**:
//!    - Rust `snow` Responder over local WS ↔ real `dart run tool/loopback_initiator.dart`
//!    - Verifies matching 32-byte `handshakeHash`, matching 6-digit verification code, and byte-exact
//!      single-frame + 75 KiB (`> 65519 B`) bidirectional 9B fragmented echo.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pigcode_host::admin_socket::AdminSocketClient;
use pigcode_host::agents::acp::catalog::resolve_executable;
use pigcode_host::agents::{
    ProcessTreeRegistry, capture_process_record, configure_isolated_command,
    resolve_windows_shim_command,
};
use pigcode_host::git::GitCli;
use pigcode_host::lock::sysinfo_is_pid_alive;
use pigcode_host::storage::{HOST_RESTART_REASON, HOST_RESTARTED_NOTICE_KEY, ThreadEventsQuery};
use pigcode_host::transport::{
    LanServerConfig, RelayConnectOptions, RelayConnectionState, ensure_rustls_ring_provider,
};
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::admin::HostStopParams;
use pigcode_protocol::domain::{
    ApprovalDecision, CheckpointPhase, CommandId, DevicePlatform, DeviceRole, PendingRequestKind,
    PermissionMode, ProjectId, RequestActionState, RequestId, RunId, RunStatus, ThreadEventPayload,
    ThreadId,
};
use pigcode_protocol::framing::{FrameReassembler, encode_frames_for_role, encode_json_for_role};
use pigcode_protocol::methods::{
    AgentConfigureParams, AgentConfigureResult, CheckpointListParams, CheckpointListResult,
    HostSetNameParams, PairingConfirmParams, PairingStartParams, ProjectAddParams,
    ProjectAddResult, ProjectChangedParams, ProjectListResult, RelayAcknowledgeParams,
    RelayAcknowledgeResult, RelayTestAndSaveParams, RequestDetailsParams, RequestDetailsResult,
    RequestPendingParams, RunRespondApprovalParams, RunRespondApprovalResult, RunStartParams,
    RunStartResult, ThreadCreateParams, ThreadCreateResult, ThreadDeltaParams, ThreadEventParams,
    ThreadSubscribeParams, ThreadSubscribeResult, desktop_only, notifications, shared,
};
use pigcode_protocol::noise::{NoiseHandshake, NoiseTransport, StaticKeypair, StaticPublicKey};
use pigcode_protocol::pairing::{
    DesktopPairPayload, HandshakeControlFrame, HandshakeStage, MobilePairPayload, NoiseMsg0Payload,
};
use pigcode_protocol::relay::{
    RELAY_CAPABILITY_STATUS, RELAY_PROTOCOL_VERSION, RELAY_WS_PATH, RelayControlFrame,
    RelayExtensions, RelayHostLifecycleState, RelayProbeStatus, RelayResultStatus,
    decode_host_binary_frame, encode_host_binary_frame, parse_control_frame,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcNotification, RpcRequest};
use pigcode_protocol::{
    MAX_NOISE_PLAINTEXT_BYTES, MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_hdr_async, connect_async};

// ---------------------------------------------------------------------------
// In-Process Mock Relay v1 Server
// ---------------------------------------------------------------------------

enum MockHostOut {
    Text(String),
    Binary(Vec<u8>),
}

type MockPeerMap = HashMap<(String, u32), mpsc::Sender<Vec<u8>>>;

struct MockRelayState {
    token: String,
    next_session_id: AtomicU32,
    host_states: Mutex<Vec<RelayHostLifecycleState>>,
    hosts: Mutex<HashMap<String, mpsc::Sender<MockHostOut>>>,
    peers: Mutex<MockPeerMap>,
}

impl MockRelayState {
    fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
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

    fn received_host_states(&self) -> Vec<RelayHostLifecycleState> {
        self.state
            .host_states
            .lock()
            .expect("lock host_states")
            .clone()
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
    let Ok(first_frame) = parse_control_frame(&first_text) else {
        return;
    };

    match first_frame {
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
            let text = serde_json::to_string(&reply).expect("serialize probeResult");
            let _sent = ws.send(Message::Text(text.into())).await;
            let _closed = ws.close(None).await;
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
                let text = serde_json::to_string(&reply).expect("serialize host reject");
                let _sent = ws.send(Message::Text(text.into())).await;
                let _closed = ws.close(None).await;
                return;
            }

            let reply = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: Some(25),
                capabilities: Some(vec![RELAY_CAPABILITY_STATUS.to_owned()]),
                extensions: Some(RelayExtensions::default()),
            };
            let text = serde_json::to_string(&reply).expect("serialize host ok");
            if ws.send(Message::Text(text.into())).await.is_err() {
                return;
            }

            let (tx, mut rx) = mpsc::channel::<MockHostOut>(128);
            state
                .hosts
                .lock()
                .expect("lock hosts")
                .insert(host_id.0.clone(), tx.clone());

            let (mut ws_sink, mut ws_stream) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(msg) = rx.recv().await {
                    let res = match msg {
                        MockHostOut::Text(t) => ws_sink.send(Message::Text(t.into())).await,
                        MockHostOut::Binary(b) => ws_sink.send(Message::Binary(b.into())).await,
                    };
                    if res.is_err() {
                        break;
                    }
                }
            });

            while let Some(Ok(frame)) = ws_stream.next().await {
                match frame {
                    Message::Text(t) => {
                        if let Ok(ctrl) = parse_control_frame(&t) {
                            match ctrl {
                                RelayControlFrame::Ping => {
                                    let pong = serde_json::to_string(&RelayControlFrame::Pong)
                                        .expect("serialize pong");
                                    let _sent = tx.send(MockHostOut::Text(pong)).await;
                                }
                                RelayControlFrame::HostState { state: lifecycle } => {
                                    state
                                        .host_states
                                        .lock()
                                        .expect("lock host_states")
                                        .push(lifecycle);
                                    let mut peers = state.peers.lock().expect("lock peers");
                                    peers.retain(|(hid, _), _| hid != &host_id.0);
                                }
                                RelayControlFrame::Close { session } => {
                                    let _ = state
                                        .peers
                                        .lock()
                                        .expect("lock peers")
                                        .remove(&(host_id.0.clone(), session));
                                }
                                _ => {}
                            }
                        }
                    }
                    Message::Binary(raw) => {
                        if let Ok((session, ct)) = decode_host_binary_frame(&raw) {
                            let peer_tx = state
                                .peers
                                .lock()
                                .expect("lock peers")
                                .get(&(host_id.0.clone(), session))
                                .cloned();
                            if let Some(ptx) = peer_tx {
                                let _sent = ptx.try_send(ct.to_vec());
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }

            writer.abort();
            let mut hosts = state.hosts.lock().expect("lock hosts");
            if hosts
                .get(&host_id.0)
                .is_some_and(|cur| cur.same_channel(&tx))
            {
                hosts.remove(&host_id.0);
            }
            drop(hosts);
            let mut peers = state.peers.lock().expect("lock peers");
            peers.retain(|(hid, _), _| hid != &host_id.0);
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
                let text = serde_json::to_string(&reply).expect("serialize peer reject");
                let _sent = ws.send(Message::Text(text.into())).await;
                let _closed = ws.close(None).await;
                return;
            }

            let host_tx = state
                .hosts
                .lock()
                .expect("lock hosts")
                .get(&host_id.0)
                .cloned();
            let Some(host_tx) = host_tx else {
                let reply = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status: RelayResultStatus::Offline,
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                let text = serde_json::to_string(&reply).expect("serialize peer offline");
                let _sent = ws.send(Message::Text(text.into())).await;
                let _closed = ws.close(None).await;
                return;
            };

            let session = state.next_session_id.fetch_add(1, Ordering::SeqCst);
            let (peer_tx, mut peer_rx) = mpsc::channel::<Vec<u8>>(128);
            state
                .peers
                .lock()
                .expect("lock peers")
                .insert((host_id.0.clone(), session), peer_tx);

            let open = serde_json::to_string(&RelayControlFrame::Open { session })
                .expect("serialize relay.open");
            if host_tx.send(MockHostOut::Text(open)).await.is_err() {
                let _ = state
                    .peers
                    .lock()
                    .expect("lock peers")
                    .remove(&(host_id.0.clone(), session));
                return;
            }

            let ok_reply = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: None,
                capabilities: None,
                extensions: None,
            };
            let ok_text = serde_json::to_string(&ok_reply).expect("serialize peer ok");
            if ws.send(Message::Text(ok_text.into())).await.is_err() {
                let _ = state
                    .peers
                    .lock()
                    .expect("lock peers")
                    .remove(&(host_id.0.clone(), session));
                return;
            }

            let (mut ws_sink, mut ws_stream) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(ct) = peer_rx.recv().await {
                    if ws_sink.send(Message::Binary(ct.into())).await.is_err() {
                        break;
                    }
                }
            });

            while let Some(Ok(frame)) = ws_stream.next().await {
                match frame {
                    Message::Binary(ct) => {
                        if let Ok(framed) = encode_host_binary_frame(session, &ct)
                            && host_tx.send(MockHostOut::Binary(framed)).await.is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }

            writer.abort();
            let _ = state
                .peers
                .lock()
                .expect("lock peers")
                .remove(&(host_id.0.clone(), session));
            let close = serde_json::to_string(&RelayControlFrame::Close { session })
                .expect("serialize relay.close");
            let _sent = host_tx.send(MockHostOut::Text(close)).await;
        }
        _ => {
            let _closed = ws.close(None).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Simulated Encrypted Peer Client (`snow` Noise IK + 9B Framing + JSON-RPC 2.0)
// ---------------------------------------------------------------------------

struct SimulatedPeerClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    noise: NoiseTransport,
    reassembler: FrameReassembler,
    role: DeviceRole,
    buffered_notifications: Vec<RpcNotification>,
    next_rpc_id: u64,
}

impl SimulatedPeerClient {
    async fn pair_over_relay_mobile(
        relay_url: &str,
        relay_token: &str,
        payload: &MobilePairPayload,
        admin: &AdminSocketClient,
        session_id: &str,
    ) -> (Self, StaticKeypair) {
        let host_pub = StaticPublicKey::from_base64url(&payload.host_key).expect("host_key");
        let host_id = host_pub.to_host_id();
        let (mut ws, _) = connect_async(relay_url)
            .await
            .expect("connect mobile peer to mock relay");

        let peer_req = RelayControlFrame::Peer {
            version: RELAY_PROTOCOL_VERSION,
            token: relay_token.to_owned(),
            host_id: host_id.clone(),
        };
        ws.send(Message::Text(
            serde_json::to_string(&peer_req)
                .expect("serialize relay.peer")
                .into(),
        ))
        .await
        .expect("send relay.peer");

        let Some(Ok(Message::Text(reply_text))) = ws.next().await else {
            panic!("expected relay.result text frame");
        };
        let reply = parse_control_frame(&reply_text).expect("parse relay.result");
        assert!(matches!(
            reply,
            RelayControlFrame::Result {
                status: RelayResultStatus::Ok,
                ..
            }
        ));

        Self::complete_five_stage_pairing(
            ws,
            host_pub,
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            "E2E iPhone",
            &payload.secret,
            admin,
            session_id,
        )
        .await
    }

    async fn pair_over_lan_desktop(
        lan_ws_url: &str,
        payload: &DesktopPairPayload,
        admin: &AdminSocketClient,
        session_id: &str,
    ) -> (Self, StaticKeypair) {
        let host_pub = StaticPublicKey::from_base64url(&payload.host_key).expect("host_key");
        let (ws, _) = connect_async(lan_ws_url)
            .await
            .expect("connect desktop peer to LAN WS");

        Self::complete_five_stage_pairing(
            ws,
            host_pub,
            DeviceRole::Desktop,
            DevicePlatform::Macos,
            "E2E MacBook",
            &payload.secret,
            admin,
            session_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_five_stage_pairing(
        mut ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
        host_pub: StaticPublicKey,
        role: DeviceRole,
        platform: DevicePlatform,
        device_name: &str,
        secret: &str,
        admin: &AdminSocketClient,
        session_id: &str,
    ) -> (Self, StaticKeypair) {
        let peer_kp = StaticKeypair::generate().expect("generate peer kp");
        let mut hs = NoiseHandshake::new_initiator(&peer_kp.private, &host_pub)
            .expect("init Noise IK initiator");

        // Stage 1: Noise IK msg 0 carrying encrypted `device.pair`.
        let msg0_payload = serde_json::to_vec(&NoiseMsg0Payload::DevicePair {
            device_name: device_name.to_owned(),
            role,
            platform,
            secret: secret.to_owned(),
        })
        .expect("serialize msg0");
        let msg0 = hs.write_message(&msg0_payload).expect("write noise msg0");
        ws.send(Message::Binary(msg0.into()))
            .await
            .expect("send msg0");

        // Receive Noise IK msg 1 and derive 6-digit verification code BEFORE `into_transport_mode`.
        let msg1 = read_ws_binary(&mut ws).await;
        let msg1_plain = hs.read_message(&msg1).expect("read noise msg1");
        assert!(msg1_plain.is_empty(), "expected empty msg1 payload");

        let mut noise = hs.into_transport().expect("enter noise transport");
        let peer_code = noise.verification_code().to_owned();
        assert_eq!(peer_code.len(), 6);
        let mut reassembler = FrameReassembler::for_role(role);

        // Stage 2: Proof (`device.confirm` -> `device.check`).
        send_framed_json(
            &mut ws,
            &mut noise,
            role,
            &HandshakeControlFrame::DeviceConfirm,
        )
        .await;
        let check: HandshakeControlFrame =
            recv_framed_json(&mut ws, &mut noise, &mut reassembler).await;
        assert_eq!(check, HandshakeControlFrame::DeviceCheck);

        // Stage 3: Approval via `AdminSocketClient::pairing_view` + `pairing_confirm`.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let view = admin.pairing_view().await.expect("pairing.view");
            if view.stage == Some(HandshakeStage::Approval) {
                assert_eq!(
                    view.verification_code.as_deref(),
                    Some(peer_code.as_str()),
                    "Host and Peer 6-digit verification codes MUST match"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Host pairing stage=Approval, last={view:?}"
            );
            sleep(Duration::from_millis(25)).await;
        }

        let confirm = admin
            .pairing_confirm(&PairingConfirmParams {
                session_id: Some(session_id.to_owned()),
                verification_code: peer_code,
            })
            .await
            .expect("pairing.confirm");
        assert!(confirm.approved);

        let approved: HandshakeControlFrame =
            recv_framed_json(&mut ws, &mut noise, &mut reassembler).await;
        assert!(matches!(
            approved,
            HandshakeControlFrame::DeviceApproved { .. }
        ));

        // Stage 4: `session.hello` -> `session.welcome`.
        send_framed_json(
            &mut ws,
            &mut noise,
            role,
            &HandshakeControlFrame::SessionHello {
                min_version: MIN_PROTOCOL_VERSION,
                max_version: MAX_PROTOCOL_VERSION,
                role,
                capabilities: vec!["status".to_owned()],
            },
        )
        .await;
        let welcome: HandshakeControlFrame =
            recv_framed_json(&mut ws, &mut noise, &mut reassembler).await;
        match welcome {
            HandshakeControlFrame::SessionWelcome {
                version,
                role: welcome_role,
                ..
            } => {
                assert_eq!(version, PROTOCOL_VERSION);
                assert_eq!(welcome_role, role);
            }
            other => panic!("expected session.welcome, got {other:?}"),
        }

        // Stage 5: Ready state (100% JSON-RPC 2.0).
        (
            Self {
                ws,
                noise,
                reassembler,
                role,
                buffered_notifications: Vec::new(),
                next_rpc_id: 1,
            },
            peer_kp,
        )
    }

    async fn call_raw(&mut self, method: &str, params: Option<Value>) -> RpcMessage {
        let req_id = format!("e2e-rpc-{}", self.next_rpc_id);
        self.next_rpc_id += 1;
        let req = RpcRequest::new(req_id.clone(), method, params);
        send_framed_json(&mut self.ws, &mut self.noise, self.role, &req).await;

        loop {
            let msg: RpcMessage =
                recv_framed_json(&mut self.ws, &mut self.noise, &mut self.reassembler).await;
            match msg {
                RpcMessage::Notification(notif) => {
                    self.buffered_notifications.push(notif);
                }
                RpcMessage::Success(ref ok) if ok.id == req_id => return msg,
                RpcMessage::Failure(ref err) if err.id == req_id => return msg,
                other => panic!("unexpected RPC message while waiting for {req_id}: {other:?}"),
            }
        }
    }

    async fn call_typed<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<&P>,
    ) -> R {
        let raw_params = params.map(|p| serde_json::to_value(p).expect("serialize rpc params"));
        match self.call_raw(method, raw_params).await {
            RpcMessage::Success(ok) => {
                serde_json::from_value(ok.result).expect("deserialize rpc result")
            }
            RpcMessage::Failure(err) => {
                panic!("RPC `{method}` unexpectedly failed: {:?}", err.error)
            }
            other => panic!("unexpected RPC reply for `{method}`: {other:?}"),
        }
    }

    async fn next_notification(&mut self, wait: Duration) -> RpcNotification {
        if !self.buffered_notifications.is_empty() {
            return self.buffered_notifications.remove(0);
        }
        timeout(wait, async {
            let msg: RpcMessage =
                recv_framed_json(&mut self.ws, &mut self.noise, &mut self.reassembler).await;
            match msg {
                RpcMessage::Notification(notif) => notif,
                other => panic!("expected notification, got {other:?}"),
            }
        })
        .await
        .expect("timed out waiting for JSON-RPC notification")
    }
}

async fn read_ws_binary(ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) -> Vec<u8> {
    timeout(Duration::from_secs(10), async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Binary(bytes))) => return bytes.to_vec(),
                Some(Ok(Message::Ping(payload))) => {
                    let _sent = ws.send(Message::Pong(payload)).await;
                }
                other => panic!("expected WS binary frame, got {other:?}"),
            }
        }
    })
    .await
    .expect("timed out reading WS binary frame")
}

async fn send_framed_json<T: Serialize>(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    noise: &mut NoiseTransport,
    role: DeviceRole,
    value: &T,
) {
    let frames = encode_json_for_role(value, role).expect("encode framed json");
    for frame in frames {
        let ct = noise.encrypt(&frame).expect("encrypt noise frame");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send encrypted WS frame");
    }
}

async fn recv_framed_json<T: DeserializeOwned>(
    ws: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    noise: &mut NoiseTransport,
    reassembler: &mut FrameReassembler,
) -> T {
    loop {
        let ct = read_ws_binary(ws).await;
        let pt = noise.decrypt(&ct).expect("decrypt noise frame");
        if let Some(full) = reassembler.push_frame(&pt).expect("reassemble frame") {
            return serde_json::from_slice(&full).expect("deserialize framed JSON");
        }
    }
}

// ---------------------------------------------------------------------------
// Mock ACP Agent Subprocess Script (Python stdlib, cross-platform)
// ---------------------------------------------------------------------------

const MOCK_ACP_E2E_PY: &str = r#"
import json
import os
import sys
import threading
import time

for _stream in (sys.stdin, sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        _stream.reconfigure(encoding="utf-8")

write_lock = threading.Lock()
pending_client_requests = {}
next_client_req_id = 100
sessions = {}
session_counter = 0

def send_msg(obj):
    line = json.dumps(obj, separators=(",", ":")) + "\n"
    with write_lock:
        sys.stdout.write(line)
        sys.stdout.flush()

def send_result(req_id, result):
    send_msg({"jsonrpc": "2.0", "id": req_id, "result": result})

def send_error(req_id, code, message):
    send_msg({"jsonrpc": "2.0", "id": req_id, "error": {"code": code, "message": message}})

def send_update(session_id, update):
    send_msg({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {"sessionId": session_id, "update": update},
    })

def request_permission(session_id, tool_call, options):
    global next_client_req_id
    req_id = next_client_req_id
    next_client_req_id += 1
    ev = threading.Event()
    box = {}
    pending_client_requests[req_id] = (ev, box)
    send_msg({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": options,
        },
    })
    ev.wait(timeout=20.0)
    return box.get("response", {"result": {"outcome": {"outcome": "cancelled"}}})

def extract_prompt_text(params):
    parts = []
    for block in params.get("prompt") or []:
        if isinstance(block, dict) and block.get("type") == "text":
            parts.append(block.get("text", ""))
    return "\n".join(parts)

def handle_prompt(req_id, params):
    sid = params.get("sessionId", "")
    cwd = sessions.get(sid, os.getcwd())
    text = extract_prompt_text(params)

    if "QUICK_HELLO" in text:
        send_update(sid, {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Hello from mock ACP!"},
        })
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if "MODIFY_AND_APPROVE" in text:
        send_update(sid, {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Streaming chunk 1. "},
        })
        time.sleep(0.08)
        send_update(sid, {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Requesting write approval..."},
        })
        resp = request_permission(
            sid,
            {
                "toolCallId": "tc_e2e_write",
                "title": "Write E2E marker file",
                "kind": "edit",
                "rawInput": {"path": "e2e-agent-output.txt"},
            },
            [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"},
            ],
        )
        outcome = resp.get("result", {}).get("outcome", {})
        if outcome.get("outcome") == "selected" and outcome.get("optionId") == "allow_once":
            target = os.path.join(cwd, "e2e-agent-output.txt")
            with open(target, "w", encoding="utf-8") as f:
                f.write("approved-by-mobile-e2e\n")
            send_update(sid, {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": " Approved and written!"},
            })
        else:
            send_update(sid, {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": " Denied."},
            })
        send_result(req_id, {"stopReason": "end_turn"})
        return

    if "HOLD_FOR_CRASH" in text:
        send_update(sid, {
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Holding pending approval before simulated crash..."},
        })
        request_permission(
            sid,
            {
                "toolCallId": "tc_e2e_crash_hold",
                "title": "Hold for crash recovery test",
                "kind": "execute",
                "rawInput": {"command": "echo hold"},
            },
            [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Deny", "kind": "reject_once"},
            ],
        )
        send_result(req_id, {"stopReason": "end_turn"})
        return

    send_update(sid, {
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": f"Echo: {text}"},
    })
    send_result(req_id, {"stopReason": "end_turn"})

def main():
    global session_counter
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        msg = json.loads(line)
        if "method" not in msg and "id" in msg:
            entry = pending_client_requests.pop(msg["id"], None)
            if entry is not None:
                ev, box = entry
                box["response"] = msg
                ev.set()
            continue

        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}

        if method == "initialize":
            send_result(req_id, {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": False,
                    "mcpCapabilities": {"http": True, "sse": False},
                    "sessionCapabilities": {"resume": {}, "close": {}},
                },
                "authMethods": [],
                "agentInfo": {"name": "mock-acp-e2e", "version": "1.0.0"},
            })
        elif method == "session/new":
            session_counter += 1
            sid = f"acp_e2e_sess_{session_counter}"
            sessions[sid] = params.get("cwd") or os.getcwd()
            send_result(req_id, {"sessionId": sid})
        elif method == "session/resume":
            sid = params.get("sessionId") or "acp_e2e_resumed"
            sessions[sid] = params.get("cwd") or os.getcwd()
            send_result(req_id, {"sessionId": sid})
        elif method == "session/set_config_option":
            send_result(req_id, {})
        elif method == "session/prompt":
            t = threading.Thread(target=handle_prompt, args=(req_id, params), daemon=True)
            t.start()
        elif method == "session/close":
            send_result(req_id, {})
        elif req_id is not None:
            send_error(req_id, -32601, f"method not found: {method}")

if __name__ == "__main__":
    main()
"#;

fn python_executable() -> PathBuf {
    for candidate in ["python3", "python"] {
        if let Some(found) = resolve_executable(Path::new(candidate), None)
            && std::process::Command::new(&found)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
        {
            return found;
        }
    }
    panic!("python3 or python executable is required to run E2E ACP tests");
}

fn dart_command(args: &[&str]) -> tokio::process::Command {
    let dart_bin = resolve_executable(Path::new("dart"), None)
        .expect("`dart` executable must be on PATH to run `rust_dart_loopback`");
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(&dart_bin, &os_args);
    let mut cmd = tokio::process::Command::new(resolved.program);
    cmd.args(resolved.args);
    cmd
}

async fn init_temp_git_repo(dir: &Path) -> (String, Vec<u8>) {
    let git = GitCli::new();
    git.run(Some(dir), ["init"]).await.expect("git init");
    git.run(Some(dir), ["config", "user.name", "Pigcode E2E"])
        .await
        .expect("git config user.name");
    git.run(Some(dir), ["config", "user.email", "e2e@pigcode.local"])
        .await
        .expect("git config user.email");
    git.run(Some(dir), ["config", "core.autocrlf", "false"])
        .await
        .expect("git config core.autocrlf");
    fs::write(dir.join("README.md"), "# Pigcode E2E Repo\n").expect("write README.md");
    git.run(Some(dir), ["add", "README.md"])
        .await
        .expect("git add");
    git.run(Some(dir), ["commit", "-m", "initial commit"])
        .await
        .expect("git commit");

    let head = git
        .run(Some(dir), ["rev-parse", "HEAD"])
        .await
        .expect("rev-parse HEAD")
        .stdout_trimmed();
    let index_bytes = fs::read(dir.join(".git").join("index")).expect("read .git/index");
    (head, index_bytes)
}

fn test_host_options(profile_dir: &Path) -> HostStartOptions {
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.to_path_buf();
    cfg.db_path = None;
    cfg.display_name = "Initial E2E Host".to_owned();

    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
    opts.relay_connect_options = RelayConnectOptions {
        allow_insecure_loopback: true,
        ..RelayConnectOptions::default()
    };
    opts.orphan_sweep_grace = Duration::from_millis(500);
    opts.shutdown_grace = Duration::from_millis(500);
    opts.mobile_delta_throttle_window = Duration::from_millis(40);
    opts
}

async fn wait_for_relay_connected(runtime: &HostRuntime) {
    let transport = runtime.transport().expect("running transport");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(transport.relay_state(), RelayConnectionState::Connected(_)) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for HostRuntime RelayConnectionState::Connected, current={:?}",
            transport.relay_state()
        );
        sleep(Duration::from_millis(25)).await;
    }
}

// ---------------------------------------------------------------------------
// Test 1: Pure-Rust Full-Loop E2E (Default Must-Run, Zero Dart Dependency)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_host_runtime_e2e_pairing_role_isolation_acp_checkpoints_recovery_and_graceful_stop() {
    let tmp_profile = TempDir::new().expect("profile tempdir");
    let profile_dir = tmp_profile.path().to_path_buf();

    let tmp_repo = TempDir::new().expect("repo tempdir");
    let repo_dir = tmp_repo.path().to_path_buf();
    let (initial_head, initial_index_bytes) = init_temp_git_repo(&repo_dir).await;

    let tmp_script = TempDir::new().expect("script tempdir");
    let mock_acp_script = tmp_script.path().join("mock_acp_e2e.py");
    fs::write(&mock_acp_script, MOCK_ACP_E2E_PY).expect("write mock ACP script");
    let python = python_executable();

    let relay_token = "e2e-relay-token-001";
    let mock_relay = MockRelayServer::start(relay_token).await;

    // 1. Start full HostRuntime and verify host.lock & clean startup recovery.
    let host = HostRuntime::start_with_options(test_host_options(&profile_dir))
        .await
        .expect("start HostRuntime");
    assert!(host.is_running());
    assert!(profile_dir.join("host.lock").exists());
    assert!(
        host.startup_recovery()
            .expect("startup recovery report")
            .db_recovery
            .is_clean()
    );

    // 2. Drive local AdminSocketClient (`host.status`, `host.setName`, `relay.testAndSave`, `pairing.start`).
    let admin = AdminSocketClient::for_profile_dir(&profile_dir).expect("admin client");
    let status = admin.host_status().await.expect("admin host.status");
    assert_eq!(status.host_id, host.host_id());
    assert_eq!(status.host_id.0.len(), 64);
    assert_eq!(status.protocol_version, PROTOCOL_VERSION);
    assert_eq!(status.active_runs, 0);
    assert_eq!(status.pending_requests, 0);

    let renamed = admin
        .host_set_name(&HostSetNameParams {
            host_name: "E2E Assembly Host".to_owned(),
        })
        .await
        .expect("admin host.setName");
    assert_eq!(renamed.host_name, "E2E Assembly Host");

    let saved_relay = admin
        .relay_test_and_save(&RelayTestAndSaveParams {
            relay_url: mock_relay.ws_url(),
            relay_token: relay_token.to_owned(),
        })
        .await
        .expect("admin relay.testAndSave");
    assert!(saved_relay.saved);
    wait_for_relay_connected(&host).await;

    // 3. Pair simulated Mobile peer via Mock Relay v1 (full 5-stage snow Noise IK + 6-digit confirmation + session.hello/welcome).
    let mobile_pair_start = admin
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(120),
        })
        .await
        .expect("admin pairing.start mobile");
    assert!(mobile_pair_start.pairing_uri.is_none());
    let mobile_payload: MobilePairPayload =
        serde_json::from_str(&mobile_pair_start.payload_json).expect("parse MobilePairPayload");

    let (mut mobile, _mobile_kp) = SimulatedPeerClient::pair_over_relay_mobile(
        &mock_relay.ws_url(),
        relay_token,
        &mobile_payload,
        &admin,
        &mobile_pair_start.session_id,
    )
    .await;

    let ack: RelayAcknowledgeResult = mobile
        .call_typed(
            shared::RELAY_ACKNOWLEDGE,
            Some(&RelayAcknowledgeParams {
                relay_revision: saved_relay.relay_revision.clone(),
            }),
        )
        .await;
    assert!(ack.acknowledged);

    // 4. Pair simulated Desktop peer over LAN WS and verify strict role isolation.
    let desktop_pair_start = admin
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Desktop,
            ttl_seconds: Some(120),
        })
        .await
        .expect("admin pairing.start desktop");
    let pairing_uri = desktop_pair_start
        .pairing_uri
        .as_deref()
        .expect("desktop pairing URI");
    assert!(pairing_uri.starts_with("pigcode://pair?v=1&d="));
    let desktop_payload =
        DesktopPairPayload::from_uri_or_json(pairing_uri).expect("decode desktop pairing URI");
    let lan_addr = host
        .transport()
        .expect("transport")
        .lan_local_addr()
        .expect("LAN addr");
    let connect_addr = if lan_addr.ip().is_unspecified() {
        if lan_addr.is_ipv4() {
            SocketAddr::from(([127, 0, 0, 1], lan_addr.port()))
        } else {
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], lan_addr.port()))
        }
    } else {
        lan_addr
    };
    let lan_ws_url = format!("ws://{connect_addr}/ws");

    let (mut desktop, _desktop_kp) = SimulatedPeerClient::pair_over_lan_desktop(
        &lan_ws_url,
        &desktop_payload,
        &admin,
        &desktop_pair_start.session_id,
    )
    .await;

    let devices = admin.devices_list().await.expect("admin devices.list");
    assert_eq!(devices.devices.len(), 2);
    assert!(devices.devices.iter().all(|d| d.online));

    // Configure our mock ACP Agent instance via Desktop `agent.configure` (automatically synced to Mobile!).
    let configured: AgentConfigureResult = desktop
        .call_typed(
            desktop_only::AGENT_CONFIGURE,
            Some(&AgentConfigureParams {
                instance_id: Some("mock-acp".to_owned()),
                agent_id: "acp".to_owned(),
                display_name: Some("Mock ACP E2E".to_owned()),
                config: json!({
                    "binaryPath": python.to_string_lossy(),
                    "launchArgs": ["-u", mock_acp_script.to_string_lossy()],
                }),
            }),
        )
        .await;
    assert_eq!(configured.instance.id, "mock-acp");
    assert_eq!(configured.instance.agent_id, "acp");

    // Desktop adds project -> returns unredacted rootPath.
    let added: ProjectAddResult = desktop
        .call_typed(
            desktop_only::PROJECT_ADD,
            Some(&ProjectAddParams {
                root_path: repo_dir.to_string_lossy().into_owned(),
                name: Some("E2E Git Project".to_owned()),
            }),
        )
        .await;
    let project_id: ProjectId = added.project.id.clone();
    assert!(
        added.project.root_path.is_some(),
        "Desktop project.add MUST expose full rootPath"
    );

    // Mobile receives `capabilities.changed` (from `agent.configure`) followed by
    // `project.changed` with `rootPath` strictly redacted!
    let cap_notif = mobile.next_notification(Duration::from_secs(5)).await;
    assert_eq!(cap_notif.method, notifications::CAPABILITIES_CHANGED);

    let proj_notif = mobile.next_notification(Duration::from_secs(5)).await;
    assert_eq!(proj_notif.method, notifications::PROJECT_CHANGED);
    let proj_changed: ProjectChangedParams =
        serde_json::from_value(proj_notif.params).expect("parse project.changed");
    assert_eq!(proj_changed.project.id, project_id);
    assert!(
        proj_changed.project.root_path.is_none(),
        "Mobile project.changed MUST strip host rootPath"
    );

    // Mobile `project.list` MUST strip `rootPath`.
    let mobile_projects: ProjectListResult = mobile
        .call_typed::<Value, _>(shared::PROJECT_LIST, None)
        .await;
    assert_eq!(mobile_projects.projects.len(), 1);
    assert_eq!(mobile_projects.projects[0].id, project_id);
    assert!(
        mobile_projects.projects[0].root_path.is_none(),
        "Mobile project.list MUST strip host rootPath"
    );

    // Mobile unauthorized calls to Desktop-only methods MUST return `FORBIDDEN`.
    let forbidden_add = mobile
        .call_raw(
            desktop_only::PROJECT_ADD,
            Some(json!({ "rootPath": repo_dir.to_string_lossy() })),
        )
        .await;
    match forbidden_add {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!("expected FORBIDDEN for mobile project.add, got {other:?}"),
    }
    let forbidden_devices = mobile.call_raw(desktop_only::DEVICES_LIST, None).await;
    match forbidden_devices {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!("expected FORBIDDEN for mobile devices.list, got {other:?}"),
    }

    // 5. `thread.create` (mock ACP) -> `thread.subscribe` -> `run.start` -> live `thread.delta`
    //    -> `request.details` + `run.respondApproval` -> completion + zero-pollution Git checkpoints!
    let created: ThreadCreateResult = mobile
        .call_typed(
            shared::THREAD_CREATE,
            Some(&ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-e2e-create-1".to_owned()),
                project_id: project_id.clone(),
                worktree_id: None,
                instance_id: "mock-acp".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: Some(false),
                text: "QUICK_HELLO".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
    let thread_id: ThreadId = created.thread.id.clone();
    let initial_report = timeout(
        Duration::from_secs(15),
        host.scheduler()
            .expect("scheduler")
            .wait_for_run(&created.run_id),
    )
    .await
    .expect("wait initial run timeout")
    .expect("initial run completion report");
    assert_eq!(initial_report.status, RunStatus::Completed);

    // Subscribe Mobile to the thread before starting the approval-gated run.
    let sub: ThreadSubscribeResult = mobile
        .call_typed(
            shared::THREAD_SUBSCRIBE,
            Some(&ThreadSubscribeParams {
                thread_id: thread_id.clone(),
                after_seq: None,
                limit: Some(50),
            }),
        )
        .await;
    assert!(!sub.events.is_empty());

    let started_run: RunStartResult = mobile
        .call_typed(
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-e2e-run-2".to_owned()),
                thread_id: thread_id.clone(),
                text: "MODIFY_AND_APPROVE".to_owned(),
                instance_id: Some("mock-acp".to_owned()),
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::ApprovalRequired),
                plan_mode: Some(false),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
    let approval_run_id: RunId = started_run.run_id.clone();

    // Collect real-time `thread.delta` and wait for `request.pending` over Mobile's encrypted Noise IK channel.
    let mut accumulated_delta = String::new();
    let mut pending_request_id: Option<RequestId> = None;
    let wait_pending_deadline = Instant::now() + Duration::from_secs(15);
    while pending_request_id.is_none() {
        assert!(
            Instant::now() < wait_pending_deadline,
            "timed out waiting for live thread.delta + request.pending; delta_so_far={accumulated_delta:?}"
        );
        let notif = mobile.next_notification(Duration::from_secs(5)).await;
        match notif.method.as_str() {
            notifications::THREAD_DELTA => {
                let delta: ThreadDeltaParams =
                    serde_json::from_value(notif.params).expect("parse thread.delta");
                if delta.thread_id == thread_id && delta.run_id == approval_run_id {
                    accumulated_delta.push_str(&delta.delta);
                }
            }
            notifications::REQUEST_PENDING => {
                let pending: RequestPendingParams =
                    serde_json::from_value(notif.params).expect("parse request.pending");
                if pending.request.thread_id == thread_id
                    && pending.request.run_id == approval_run_id
                {
                    assert_eq!(pending.request.kind, PendingRequestKind::Approval);
                    pending_request_id = Some(pending.request.id);
                }
            }
            _ => {}
        }
    }
    assert!(
        !accumulated_delta.is_empty(),
        "Mobile MUST receive real-time thread.delta chunks prior to approval"
    );
    let request_id = pending_request_id.expect("captured pending requestId");

    // Inspect `request.details` and approve via `run.respondApproval`.
    let details: RequestDetailsResult = mobile
        .call_typed(
            shared::REQUEST_DETAILS,
            Some(&RequestDetailsParams {
                request_id: request_id.clone(),
            }),
        )
        .await;
    let req_view = details.request.expect("pending request details");
    assert_eq!(req_view.id, request_id);
    assert!(
        req_view.approval.as_ref().is_some_and(|a| {
            a.summary
                .as_deref()
                .is_some_and(|s| s.contains("Write E2E marker file"))
                || a.tool_name.contains("Write E2E marker file")
        }),
        "expected approval details to reference Write E2E marker file, got {:?}",
        req_view.approval
    );

    let approval_reply: RunRespondApprovalResult = mobile
        .call_typed(
            shared::RUN_RESPOND_APPROVAL,
            Some(&RunRespondApprovalParams {
                request_id: request_id.clone(),
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            }),
        )
        .await;
    assert_eq!(approval_reply.state, RequestActionState::Applied);

    // Wait for `run-completed` notification & scheduler completion report.
    let mut saw_run_completed_notif = false;
    let finish_deadline = Instant::now() + Duration::from_secs(15);
    while !saw_run_completed_notif {
        assert!(
            Instant::now() < finish_deadline,
            "timed out waiting for thread.event(run-completed)"
        );
        let notif = mobile.next_notification(Duration::from_secs(5)).await;
        if notif.method == notifications::THREAD_EVENT {
            let ev: ThreadEventParams =
                serde_json::from_value(notif.params).expect("parse thread.event");
            if ev.event.run_id.as_ref() == Some(&approval_run_id)
                && matches!(ev.event.payload, ThreadEventPayload::RunCompleted { .. })
            {
                saw_run_completed_notif = true;
            }
        }
    }
    let approval_report = timeout(
        Duration::from_secs(10),
        host.scheduler()
            .expect("scheduler")
            .wait_for_run(&approval_run_id),
    )
    .await
    .expect("wait approval run timeout")
    .expect("approval run completion report");
    assert_eq!(approval_report.status, RunStatus::Completed);

    // Verify workspace file written by the mock ACP agent after approval.
    let written = fs::read_to_string(repo_dir.join("e2e-agent-output.txt"))
        .expect("read e2e-agent-output.txt");
    assert_eq!(written.trim(), "approved-by-mobile-e2e");

    // Verify Git checkpoints were captured with ZERO pollution of user `HEAD` and `.git/index`.
    let cp_list: CheckpointListResult = desktop
        .call_typed(
            desktop_only::CHECKPOINT_LIST,
            Some(&CheckpointListParams {
                thread_id: thread_id.clone(),
            }),
        )
        .await;
    let run_checkpoints: Vec<_> = cp_list
        .checkpoints
        .iter()
        .filter(|cp| cp.run_id.as_ref() == Some(&approval_run_id))
        .collect();
    assert!(
        run_checkpoints
            .iter()
            .any(|cp| cp.phase == CheckpointPhase::Baseline),
        "expected baseline checkpoint for approval run"
    );
    let final_cp = run_checkpoints
        .iter()
        .find(|cp| cp.phase == CheckpointPhase::Final)
        .expect("expected final checkpoint for approval run");
    assert!(final_cp.git_ref.starts_with("refs/pigcode/checkpoints/"));

    let git = GitCli::new();
    let head_after = git
        .run(Some(&repo_dir), ["rev-parse", "HEAD"])
        .await
        .expect("rev-parse HEAD after")
        .stdout_trimmed();
    assert_eq!(
        head_after, initial_head,
        "checkpoint capture MUST NOT move HEAD or user branch"
    );
    let index_after = fs::read(repo_dir.join(".git").join("index")).expect("read .git/index after");
    assert_eq!(
        index_after, initial_index_bytes,
        "checkpoint capture MUST NOT pollute user .git/index"
    );
    let cp_blob = git
        .run(
            Some(&repo_dir),
            [
                "show",
                &format!("{}:e2e-agent-output.txt", final_cp.git_ref),
            ],
        )
        .await
        .expect("read file from final hidden checkpoint ref")
        .stdout_trimmed();
    assert_eq!(cp_blob, "approved-by-mobile-e2e");

    // 6. Simulate host crash mid-run (with pending approval + live tracked orphan process) and
    //    verify Stage-1 DB crash recovery + Stage-2 orphan process tree sweep on restart!
    let crash_run: RunStartResult = desktop
        .call_typed(
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-e2e-crash-3".to_owned()),
                thread_id: thread_id.clone(),
                text: "HOLD_FOR_CRASH".to_owned(),
                instance_id: Some("mock-acp".to_owned()),
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::ApprovalRequired),
                plan_mode: Some(false),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
    let crash_run_id = crash_run.run_id.clone();

    let wait_crash_pending = Instant::now() + Duration::from_secs(10);
    loop {
        let count = host
            .storage()
            .expect("storage")
            .count_pending_requests()
            .await
            .expect("count pending");
        if count >= 1 {
            break;
        }
        assert!(
            Instant::now() < wait_crash_pending,
            "timed out waiting for HOLD_FOR_CRASH pending request in DB"
        );
        sleep(Duration::from_millis(30)).await;
    }

    // Spawn an isolated sleeping child process recorded in `agent-processes.json` so Stage-2
    // orphan sweeping deterministically terminates a live surviving process tree on restart.
    let mut orphan_cmd = tokio::process::Command::new(&python);
    orphan_cmd
        .args(["-c", "import time; time.sleep(60)"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_isolated_command(&mut orphan_cmd);
    let mut orphan_child = orphan_cmd.spawn().expect("spawn simulated orphan process");
    let orphan_pid = orphan_child.id().expect("orphan pid");
    let orphan_record = capture_process_record(
        orphan_pid,
        Some("python-orphan".to_owned()),
        Some("acp".to_owned()),
        Some("sess_orphan".to_owned()),
        Some(crash_run_id.0.clone()),
    )
    .expect("capture orphan process record");
    ProcessTreeRegistry::new(&profile_dir)
        .register_process(orphan_record)
        .expect("register simulated orphan in agent-processes.json");

    // Simulate ungraceful crash: drop peers & HostRuntime WITHOUT calling `shutdown()`.
    drop(mobile);
    drop(desktop);
    drop(host);

    assert!(
        sysinfo_is_pid_alive(orphan_pid),
        "simulated orphan child should still be alive prior to restart recovery"
    );

    // Restart fresh HostRuntime on the exact same `profile_dir`.
    let restarted = HostRuntime::start_with_options(test_host_options(&profile_dir))
        .await
        .expect("restart HostRuntime after simulated crash");

    let recovery = restarted
        .startup_recovery()
        .expect("restarted recovery report");

    // Stage-1 DB recovery assertions:
    assert!(
        recovery
            .db_recovery
            .interrupted_runs
            .contains(&crash_run_id),
        "Stage-1 DB recovery MUST interrupt non-terminal run {:?}",
        recovery.db_recovery
    );
    assert!(
        !recovery.db_recovery.orphaned_requests.is_empty(),
        "Stage-1 DB recovery MUST orphan pending approval requests"
    );
    assert!(
        !recovery.db_recovery.orphaned_sessions.is_empty(),
        "Stage-1 DB recovery MUST orphan active agent sessions"
    );
    assert!(
        recovery.db_recovery.affected_threads.contains(&thread_id),
        "Stage-1 DB recovery MUST mark affected thread"
    );

    let events_page = restarted
        .storage()
        .expect("restarted storage")
        .query_events(ThreadEventsQuery {
            thread_id: thread_id.clone(),
            before_seq: None,
            after_seq: None,
            limit: Some(200),
        })
        .await
        .expect("query recovery events");
    assert!(events_page.events.iter().any(|ev| matches!(
        &ev.payload,
        ThreadEventPayload::RunInterrupted { reason: Some(r) } if r == HOST_RESTART_REASON
    )));
    assert!(events_page.events.iter().any(|ev| matches!(
        &ev.payload,
        ThreadEventPayload::Notice { key: Some(k), .. } if k == HOST_RESTARTED_NOTICE_KEY
    )));

    // Stage-2 orphan process tree sweep assertions:
    assert!(
        recovery.process_sweep.total_terminated() >= 1,
        "Stage-2 orphan sweep MUST terminate surviving orphan process: {:?}",
        recovery.process_sweep
    );
    let _reaped = timeout(Duration::from_secs(3), orphan_child.wait()).await;
    assert!(
        !sysinfo_is_pid_alive(orphan_pid),
        "orphan PID {orphan_pid} MUST be terminated after Stage-2 sweep"
    );
    assert!(
        ProcessTreeRegistry::new(&profile_dir)
            .list_tracked()
            .expect("list agent-processes.json")
            .is_empty(),
        "agent-processes.json MUST be empty after Stage-2 sweep"
    );

    // 7. Five-step graceful exit via `host.stop`: sends `relay.hostState("exited")` & releases `host.lock`.
    wait_for_relay_connected(&restarted).await;
    let restarted_admin = restarted.admin_client().expect("restarted admin client");

    let stop_task = tokio::spawn(async move {
        let mut rt = restarted;
        let stop_signal = rt.wait_for_stop_signal().await;
        rt.shutdown_with_reason(stop_signal.reason).await;
        stop_signal.reason
    });

    let stop_res = restarted_admin
        .host_stop(&HostStopParams {
            reason: Some(RelayHostLifecycleState::Exited),
        })
        .await
        .expect("admin host.stop");
    assert!(stop_res.stopping);

    let stopped_reason = timeout(Duration::from_secs(10), stop_task)
        .await
        .expect("graceful shutdown timed out")
        .expect("stop_task join");
    assert_eq!(stopped_reason, RelayHostLifecycleState::Exited);

    assert!(
        mock_relay
            .received_host_states()
            .contains(&RelayHostLifecycleState::Exited),
        "graceful shutdown MUST emit relay.hostState(\"exited\"), got {:?}",
        mock_relay.received_host_states()
    );
    assert!(
        !profile_dir.join("host.lock").exists(),
        "five-step graceful shutdown MUST release host.lock"
    );
    assert!(
        restarted_admin
            .with_timeout(Duration::from_millis(500))
            .host_status()
            .await
            .is_err(),
        "admin socket MUST stop accepting connections after graceful shutdown"
    );

    mock_relay.shutdown();
}

// ---------------------------------------------------------------------------
// Test 2: Compiled `pigcode` CLI Binary Smoke Test (Pure Rust)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pigcode_cli_binary_offline_status_and_live_control_smoke() {
    let bin = env!("CARGO_BIN_EXE_pigcode");
    let tmp = TempDir::new().expect("cli tempdir");
    let profile_dir = tmp.path();

    // Offline `pigcode status --json` exits non-zero and prints valid offline JSON.
    let offline_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "status",
        ])
        .output()
        .await
        .expect("run pigcode status offline");
    assert!(
        !offline_out.status.success(),
        "offline `pigcode status` must exit non-zero"
    );
    let offline_json: Value =
        serde_json::from_slice(&offline_out.stdout).expect("offline status JSON");
    assert_eq!(offline_json.get("running"), Some(&Value::Bool(false)));

    // Boot live HostRuntime (with loopback mock relay) and exercise all CLI control subcommands.
    let mock_relay = MockRelayServer::start("cli-relay-token").await;
    let host = HostRuntime::start_with_options(test_host_options(profile_dir))
        .await
        .expect("start host for CLI test");
    let expected_host_id = host.host_id().0;

    let shutdown_task = tokio::spawn(async move {
        let mut rt = host;
        let sig = rt.wait_for_stop_signal().await;
        rt.shutdown_with_reason(sig.reason).await;
    });

    // `pigcode status --json`
    let live_status = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "status",
        ])
        .output()
        .await
        .expect("run pigcode status online");
    assert!(live_status.status.success());
    let live_json: Value = serde_json::from_slice(&live_status.stdout).expect("live status JSON");
    assert_eq!(live_json.get("running"), Some(&Value::Bool(true)));
    assert_eq!(
        live_json.get("hostId").and_then(Value::as_str),
        Some(expected_host_id.as_str())
    );

    // `pigcode name "CLI Renamed Host" --json`
    let name_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "name",
            "CLI Renamed Host",
        ])
        .output()
        .await
        .expect("run pigcode name");
    assert!(name_out.status.success());
    let name_json: Value = serde_json::from_slice(&name_out.stdout).expect("name JSON");
    assert_eq!(
        name_json.get("hostName").and_then(Value::as_str),
        Some("CLI Renamed Host")
    );

    // `pigcode relay view` -> `relay set` -> `pair` (Mobile QR render) -> `relay clear`
    let relay_view_before = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "relay",
            "view",
        ])
        .output()
        .await
        .expect("run pigcode relay view");
    assert!(relay_view_before.status.success());
    let rv_json: Value =
        serde_json::from_slice(&relay_view_before.stdout).expect("relay view JSON");
    assert_eq!(rv_json.get("configured"), Some(&Value::Bool(false)));

    let relay_set_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "relay",
            "set",
            &mock_relay.ws_url(),
            "--token",
            "cli-relay-token",
        ])
        .output()
        .await
        .expect("run pigcode relay set");
    assert!(
        relay_set_out.status.success(),
        "relay set stderr: {}",
        String::from_utf8_lossy(&relay_set_out.stderr)
    );
    let rs_json: Value = serde_json::from_slice(&relay_set_out.stdout).expect("relay set JSON");
    assert_eq!(rs_json.get("saved"), Some(&Value::Bool(true)));

    // Render Mobile UTF-8 QR code via `pigcode pair --role mobile --no-wait`
    let mobile_qr_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "pair",
            "--role",
            "mobile",
            "--no-wait",
        ])
        .output()
        .await
        .expect("run pigcode pair mobile");
    assert!(
        mobile_qr_out.status.success(),
        "pair mobile stderr: {}",
        String::from_utf8_lossy(&mobile_qr_out.stderr)
    );
    let qr_stdout = String::from_utf8_lossy(&mobile_qr_out.stdout);
    assert!(
        qr_stdout.contains('█') || qr_stdout.contains('▀') || qr_stdout.contains('▄'),
        "expected UTF-8 QR block output from `pigcode pair --role mobile`, got:\n{qr_stdout}"
    );
    assert!(qr_stdout.contains("Session ID:"));

    // `pigcode pair --role desktop --no-wait --json` -> `pair cancel`
    let pair_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "pair",
            "--role",
            "desktop",
            "--no-wait",
        ])
        .output()
        .await
        .expect("run pigcode pair desktop");
    assert!(pair_out.status.success());
    let pair_json: Value = serde_json::from_slice(&pair_out.stdout).expect("pair JSON");
    assert!(
        pair_json
            .get("pairingUri")
            .and_then(Value::as_str)
            .is_some_and(|u| u.starts_with("pigcode://pair?v=1&d="))
    );

    let cancel_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "pair",
            "cancel",
        ])
        .output()
        .await
        .expect("run pigcode pair cancel");
    assert!(cancel_out.status.success());
    let cancel_json: Value = serde_json::from_slice(&cancel_out.stdout).expect("cancel JSON");
    assert_eq!(cancel_json.get("cancelled"), Some(&Value::Bool(true)));

    let relay_clear_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "relay",
            "clear",
        ])
        .output()
        .await
        .expect("run pigcode relay clear");
    assert!(relay_clear_out.status.success());
    let rc_json: Value = serde_json::from_slice(&relay_clear_out.stdout).expect("relay clear JSON");
    assert_eq!(rc_json.get("cleared"), Some(&Value::Bool(true)));

    // `pigcode devices --json` & `pigcode revoke <unknown> --json`
    let dev_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "devices",
        ])
        .output()
        .await
        .expect("run pigcode devices");
    assert!(dev_out.status.success());
    let dev_json: Value = serde_json::from_slice(&dev_out.stdout).expect("devices JSON");
    assert_eq!(
        dev_json
            .get("devices")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );

    let revoke_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "revoke",
            "0000000000000000000000000000000000000000000000000000000000000000",
        ])
        .output()
        .await
        .expect("run pigcode revoke");
    assert!(revoke_out.status.success());
    let rev_json: Value = serde_json::from_slice(&revoke_out.stdout).expect("revoke JSON");
    assert_eq!(rev_json.get("revoked"), Some(&Value::Bool(false)));

    // `pigcode stop --json`
    let stop_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "stop",
        ])
        .output()
        .await
        .expect("run pigcode stop");
    assert!(stop_out.status.success());
    let stop_json: Value = serde_json::from_slice(&stop_out.stdout).expect("stop JSON");
    assert_eq!(stop_json.get("stopping"), Some(&Value::Bool(true)));

    timeout(Duration::from_secs(10), shutdown_task)
        .await
        .expect("CLI stop shutdown timed out")
        .expect("CLI shutdown task join");
    assert!(!profile_dir.join("host.lock").exists());
    mock_relay.shutdown();
}

#[tokio::test]
async fn pigcode_cli_start_status_stop_process_lifecycle() {
    let bin = env!("CARGO_BIN_EXE_pigcode");
    let tmp = TempDir::new().expect("daemon tempdir");
    let profile_dir = tmp.path();

    let mut daemon = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "start",
            "--name",
            "Headless Daemon Test",
            "--lan-port",
            "off",
            "--no-shell-env",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn `pigcode start`");

    // Wait until `pigcode status --json` succeeds against the spawned daemon.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let out = tokio::process::Command::new(bin)
            .args([
                "--profile-dir",
                &profile_dir.to_string_lossy(),
                "--json",
                "status",
            ])
            .output()
            .await
            .expect("poll `pigcode status`");
        if out.status.success() {
            let status_json: Value =
                serde_json::from_slice(&out.stdout).expect("parse daemon status JSON");
            assert_eq!(status_json.get("running"), Some(&Value::Bool(true)));
            assert_eq!(
                status_json.get("hostName").and_then(Value::as_str),
                Some("Headless Daemon Test")
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for `pigcode start` daemon to become reachable"
        );
        sleep(Duration::from_millis(50)).await;
    }

    assert!(profile_dir.join("host.lock").exists());

    let stop_out = tokio::process::Command::new(bin)
        .args([
            "--profile-dir",
            &profile_dir.to_string_lossy(),
            "--json",
            "stop",
        ])
        .output()
        .await
        .expect("run `pigcode stop`");
    assert!(stop_out.status.success());

    let exit_status = timeout(Duration::from_secs(10), daemon.wait())
        .await
        .expect("`pigcode start` did not exit after `pigcode stop`")
        .expect("wait on daemon");
    assert!(
        exit_status.success(),
        "`pigcode start` exited with non-zero status: {exit_status:?}"
    );
    assert!(
        !profile_dir.join("host.lock").exists(),
        "`pigcode start` must release host.lock on graceful exit"
    );
}

// ---------------------------------------------------------------------------
// Test 3: Real Cross-Process Rust (`snow`) ↔ Dart (`cryptography`) Loopback
// ---------------------------------------------------------------------------

struct RustResponderLoopbackStats {
    verification_code: String,
    handshake_hash_hex: String,
    remote_public_key_b64url: String,
    msg0_payload: String,
    single_frame_len: usize,
    fragmented_payload_len: usize,
    inbound_fragment_count: usize,
    outbound_fragment_count: usize,
}

#[tokio::test]
#[ignore = "requires Dart 3.12+ SDK and `apps/mobile` packages (`flutter pub get`); executed in CI `interop` job"]
async fn rust_dart_loopback() {
    ensure_rustls_ring_provider();

    const FRAGMENTED_PAYLOAD_BYTES: usize = 76_800; // 75 KiB (> 65_519 B Noise plaintext limit)
    const EXPECTED_MSG0: &str = "rust-dart-snow-cryptography-interop";

    let host_kp = StaticKeypair::generate().expect("generate Rust Noise IK keypair");
    let host_pub_b64 = host_kp.public.to_base64url();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local loopback WS listener");
    let addr = listener.local_addr().expect("loopback WS local_addr");
    let ws_url = format!("ws://{addr}/ws");

    let (stats_tx, stats_rx) = oneshot::channel::<RustResponderLoopbackStats>();
    let responder_priv = host_kp.private.clone();
    let server_task = tokio::spawn(async move {
        let (stream, _) = timeout(Duration::from_secs(15), listener.accept())
            .await
            .expect("timed out waiting for Dart initiator TCP connect")
            .expect("accept TCP");

        #[allow(clippy::result_large_err)]
        let path_guard = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
            if req.uri().path() != "/ws" {
                let mut err = ErrorResponse::new(Some("not found".into()));
                *err.status_mut() = StatusCode::NOT_FOUND;
                return Err(err);
            }
            Ok(resp)
        };
        let mut ws = accept_hdr_async(stream, path_guard)
            .await
            .expect("WS upgrade from Dart initiator");

        // 1. Noise IK handshake (Rust `snow` Responder with `pigcode-v1` prologue).
        let msg0 = match timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("timeout reading msg0")
            .expect("WS closed before msg0")
            .expect("WS error reading msg0")
        {
            Message::Binary(bytes) => bytes,
            other => panic!("expected binary msg0 from Dart, got {other:?}"),
        };

        let mut hs = NoiseHandshake::new_responder(&responder_priv).expect("create snow responder");
        let msg0_plain = hs.read_message(&msg0).expect("decrypt Dart msg0");
        let msg0_payload =
            String::from_utf8(msg0_plain).expect("msg0 payload should be valid UTF-8");

        let msg1 = hs.write_message(&[]).expect("build snow msg1");

        // `into_transport` extracts handshake_hash, 6-digit verification code, and remote static key BEFORE transport mode.
        let mut transport = hs.into_transport().expect("enter snow transport mode");
        let handshake_hash = *transport.handshake_hash();
        let verification_code = transport.verification_code().to_owned();
        let remote_static = transport.remote_static();

        ws.send(Message::Binary(msg1.into()))
            .await
            .expect("send snow msg1 to Dart");

        // 2. Echo single-frame payload (<= 65_519 B).
        let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
        let (single_msg, single_in_frames) =
            recv_next_reassembled(&mut ws, &mut transport, &mut reassembler).await;
        assert_eq!(
            single_in_frames, 1,
            "small payload should arrive in 1 frame"
        );
        assert!(single_msg.len() <= MAX_NOISE_PLAINTEXT_BYTES);

        let single_out_frames =
            encode_frames_for_role(&single_msg, DeviceRole::Mobile).expect("encode single echo");
        assert_eq!(single_out_frames.len(), 1);
        for frame in single_out_frames {
            let ct = transport.encrypt(&frame).expect("encrypt single echo");
            ws.send(Message::Binary(ct.into()))
                .await
                .expect("send single echo");
        }

        // 3. Echo multi-frame 9B fragmented payload (75 KiB > 65_519 B).
        let (frag_msg, inbound_fragment_count) =
            recv_next_reassembled(&mut ws, &mut transport, &mut reassembler).await;
        assert_eq!(frag_msg.len(), FRAGMENTED_PAYLOAD_BYTES);
        assert!(
            inbound_fragment_count >= 2,
            "75 KiB payload from Dart MUST arrive across >= 2 9B fragments"
        );

        let frag_out_frames =
            encode_frames_for_role(&frag_msg, DeviceRole::Mobile).expect("encode fragmented echo");
        let outbound_fragment_count = frag_out_frames.len();
        assert!(
            outbound_fragment_count >= 2,
            "75 KiB echo from Rust MUST be split across >= 2 9B fragments"
        );
        for frame in frag_out_frames {
            let ct = transport.encrypt(&frame).expect("encrypt fragmented echo");
            ws.send(Message::Binary(ct.into()))
                .await
                .expect("send fragmented echo");
        }

        let _closed = ws.close(None).await;

        let _sent = stats_tx.send(RustResponderLoopbackStats {
            verification_code,
            handshake_hash_hex: hex::encode(handshake_hash),
            remote_public_key_b64url: remote_static.to_base64url(),
            msg0_payload,
            single_frame_len: single_msg.len(),
            fragmented_payload_len: frag_msg.len(),
            inbound_fragment_count,
            outbound_fragment_count,
        });
    });

    // Launch real Dart subprocess: `dart run tool/loopback_initiator.dart ...`.
    let transport_pkg_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("apps")
        .join("mobile")
        .join("packages")
        .join("pigcode_transport");
    assert!(
        transport_pkg_dir
            .join("tool")
            .join("loopback_initiator.dart")
            .is_file(),
        "loopback_initiator.dart not found at {}",
        transport_pkg_dir.display()
    );

    let payload_bytes_str = FRAGMENTED_PAYLOAD_BYTES.to_string();
    let dart_args = [
        "run",
        "tool/loopback_initiator.dart",
        "--url",
        &ws_url,
        "--remote-public-key",
        &host_pub_b64,
        "--msg0-payload",
        EXPECTED_MSG0,
        "--payload-bytes",
        &payload_bytes_str,
        "--timeout-secs",
        "15",
    ];
    let dart_output = timeout(
        Duration::from_secs(30),
        dart_command(&dart_args)
            .current_dir(&transport_pkg_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .expect("Dart loopback_initiator timed out")
    .expect("failed to execute `dart run tool/loopback_initiator.dart`");

    let dart_stdout = String::from_utf8_lossy(&dart_output.stdout);
    let dart_stderr = String::from_utf8_lossy(&dart_output.stderr);
    assert!(
        dart_output.status.success(),
        "Dart loopback_initiator failed (status={:?}):\nstdout:\n{dart_stdout}\nstderr:\n{dart_stderr}",
        dart_output.status.code()
    );

    let dart_json: Value = serde_json::from_str(dart_stdout.trim()).unwrap_or_else(|err| {
        panic!("invalid JSON from Dart loopback_initiator ({err}):\nstdout:\n{dart_stdout}\nstderr:\n{dart_stderr}")
    });

    server_task.await.expect("Rust responder task join");
    let rust_stats = stats_rx.await.expect("receive Rust responder stats");

    // Cross-language cryptographic & framing parity assertions:
    assert_eq!(dart_json.get("ok"), Some(&Value::Bool(true)));
    assert_eq!(rust_stats.msg0_payload, EXPECTED_MSG0);
    assert_eq!(
        dart_json.get("verificationCode").and_then(Value::as_str),
        Some(rust_stats.verification_code.as_str()),
        "6-digit verification code MUST match identically between Rust snow and Dart cryptography"
    );
    assert_eq!(
        dart_json.get("handshakeHash").and_then(Value::as_str),
        Some(rust_stats.handshake_hash_hex.as_str()),
        "32-byte Noise IK handshake hash MUST match identically between Rust and Dart"
    );
    assert_eq!(
        dart_json.get("localPublicKey").and_then(Value::as_str),
        Some(rust_stats.remote_public_key_b64url.as_str()),
        "Dart initiator public key MUST match Rust responder remote static key"
    );
    assert_eq!(
        dart_json.get("remotePublicKey").and_then(Value::as_str),
        Some(host_pub_b64.as_str())
    );
    assert_eq!(
        dart_json.get("singleEchoVerified"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        dart_json.get("fragmentedEchoVerified"),
        Some(&Value::Bool(true))
    );
    assert_eq!(dart_json.get("echoVerified"), Some(&Value::Bool(true)));
    assert_eq!(
        dart_json.get("singleFrameBytes").and_then(Value::as_u64),
        Some(rust_stats.single_frame_len as u64)
    );
    assert_eq!(
        dart_json
            .get("fragmentedPayloadBytes")
            .and_then(Value::as_u64),
        Some(FRAGMENTED_PAYLOAD_BYTES as u64)
    );
    assert_eq!(rust_stats.fragmented_payload_len, FRAGMENTED_PAYLOAD_BYTES);
    assert!(rust_stats.inbound_fragment_count >= 2);
    assert!(rust_stats.outbound_fragment_count >= 2);
}

async fn recv_next_reassembled(
    ws: &mut WebSocketStream<TcpStream>,
    transport: &mut NoiseTransport,
    reassembler: &mut FrameReassembler,
) -> (Vec<u8>, usize) {
    let mut frames = 0usize;
    loop {
        let msg = timeout(Duration::from_secs(15), ws.next())
            .await
            .expect("timeout reading loopback WS frame")
            .expect("WS closed unexpectedly during loopback")
            .expect("WS read error during loopback");
        match msg {
            Message::Binary(ct) => {
                frames += 1;
                let pt = transport
                    .decrypt(&ct)
                    .expect("decrypt loopback noise frame");
                if let Some(full) = reassembler
                    .push_frame(&pt)
                    .expect("reassemble loopback frame")
                {
                    return (full, frames);
                }
            }
            Message::Ping(p) => {
                let _sent = ws.send(Message::Pong(p)).await;
            }
            other => panic!("unexpected WS message during loopback: {other:?}"),
        }
    }
}
