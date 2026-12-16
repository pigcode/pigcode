//! Comprehensive integration tests for `admin_socket` (`host.sock` / Named Pipe local NDJSON
//! control channel) and `rpc::desktop` (Desktop full-access JSON-RPC 2.0 dispatcher + unredacted
//! `HostEvent` broadcast bus).

use std::collections::HashMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use pigcode_host::admin_socket::{
    AdminClientError, AdminSocketClient, AdminSocketServer, HostStopSignal,
};
#[cfg(unix)]
use pigcode_host::admin_socket::{AdminSocketError, HostAdminHandler};
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, ApprovalRequest, BoxFuture,
    CreateSessionRequest, QuestionRequest, RunEventSink, RunScheduler, SchedulerConfig,
    SendTurnRequest, TurnOutcome,
};
use pigcode_host::config::HostConfig;
#[cfg(unix)]
use pigcode_host::config::{AdminSocketEndpoint, resolve_admin_socket_endpoint};
use pigcode_host::crypto::{MasterKey, SEALED_PREFIX};
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::lock::{HostLockGuard, LockAcquireOptions, LockError};
use pigcode_host::rpc::desktop::{DesktopRpcDeps, DesktopRpcDispatcher};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::StorageHandle;
use pigcode_host::transport::{
    AuthenticatedPeer, LanServerConfig, NoopReadySessionHandler, PeerMessageSender,
    ReadySessionHandler, RelayConnectOptions, RelayConnectionState, RelayTimingConfig,
    TransportConfig, TransportService,
};
use pigcode_protocol::PROTOCOL_VERSION;
#[cfg(unix)]
use pigcode_protocol::admin::{
    ADMIN_MAX_LINE_BYTES, AdminRequest, AdminResponse, UNIX_SOCK_MAX_PATH_BYTES, admin_methods,
};
use pigcode_protocol::admin::{AdminErrorCode, HostStopParams};
use pigcode_protocol::domain::{
    AgentModelOption, ApprovalDecision, ApprovalPayload, CommandId, DeltaKind, DeviceId,
    DevicePlatform, DeviceRole, HostEvent, PermissionMode, ProjectId, QuestionAnswer, QuestionItem,
    QuestionOption, RequestActionState, RequestId, RunId, RunStatus, ThreadId, WorktreeId,
};
use pigcode_protocol::framing::{FrameReassembler, encode_json_for_role};
use pigcode_protocol::methods::{
    self, AgentConfigureParams, AgentConfigureResult, AgentListResult, CheckpointCreateParams,
    CheckpointCreateResult, CheckpointDiffParams, CheckpointDiffResult, CheckpointListParams,
    CheckpointListResult, CheckpointRestoreParams, CheckpointRestoreResult, CommandReceiptParams,
    CommandReceiptResult, DESKTOP_ONLY_METHODS, DevicesListResult, DevicesRevokeParams,
    DevicesRevokeResult, HostSetNameParams, HostSetNameResult, HostStatusResult,
    MOBILE_ALLOWED_METHODS, PairingCancelParams, PairingCancelResult, PairingConfirmParams,
    PairingConfirmResult, PairingStartParams, PairingStartResult, PairingViewResult,
    ProjectAddParams, ProjectAddResult, ProjectListParams, ProjectListResult, ProjectRemoveParams,
    ProjectRemoveResult, RelayAcknowledgeParams, RelayAcknowledgeResult, RelayClearResult,
    RelayTestAndSaveParams, RelayTestAndSaveResult, RelayViewResult, RequestDetailsParams,
    RequestDetailsResult, RunAnswerQuestionParams, RunAnswerQuestionResult, RunInterruptParams,
    RunInterruptResult, RunRespondApprovalParams, RunRespondApprovalResult, RunStartParams,
    RunStartResult, ThreadCreateParams, ThreadCreateResult, ThreadDraftOptionsResult,
    ThreadEventsParams, ThreadEventsResult, ThreadListParams, ThreadListResult,
    ThreadSubscribeParams, ThreadSubscribeResult, ThreadUnsubscribeParams, ThreadUnsubscribeResult,
    ThreadUpdateParams, ThreadUpdateResult, WorktreeCreateParams, WorktreeCreateResult,
    WorktreeListParams, WorktreeListResult, WorktreeRemoveParams, WorktreeRemoveResult,
    desktop_only, notifications, shared,
};
use pigcode_protocol::noise::{NoiseHandshake, StaticKeypair, StaticPublicKey};
use pigcode_protocol::pairing::{
    DesktopPairPayload, HandshakeControlFrame, HandshakeStage, MobilePairPayload, NoiseMsg0Payload,
    TransportChannel,
};
use pigcode_protocol::relay::{
    RELAY_CAPABILITY_STATUS, RELAY_PROTOCOL_VERSION, RELAY_WS_PATH, RelayControlFrame,
    RelayExtensions, RelayHostLifecycleState, RelayProbeStatus, RelayResultStatus,
    decode_host_binary_frame, encode_host_binary_frame, parse_control_frame,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{accept_async, connect_async};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Lightweight In-Process Mock Relay v1 Server
// ---------------------------------------------------------------------------

enum MockHostOut {
    Text(String),
    Binary(Vec<u8>),
}

type PeerSinkMap = HashMap<(String, u32), mpsc::Sender<Vec<u8>>>;

struct MockRelayState {
    token: String,
    next_session: AtomicU32,
    hosts: Mutex<HashMap<String, mpsc::Sender<MockHostOut>>>,
    peers: Mutex<PeerSinkMap>,
}

struct MockRelayServer {
    addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
}

impl MockRelayServer {
    async fn start(token: impl Into<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock relay listener");
        let addr = listener.local_addr().expect("mock relay local addr");
        let state = Arc::new(MockRelayState {
            token: token.into(),
            next_session: AtomicU32::new(1),
            hosts: Mutex::new(HashMap::new()),
            peers: Mutex::new(HashMap::new()),
        });
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let bg_state = Arc::clone(&state);
        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    res = listener.accept() => res,
                };
                let Ok((tcp, _)) = accepted else {
                    break;
                };
                let st = Arc::clone(&bg_state);
                tokio::spawn(async move {
                    handle_mock_relay_conn(tcp, st).await;
                });
            }
        });

        Self { addr, shutdown_tx }
    }

    fn ws_url(&self) -> String {
        format!("ws://{}{RELAY_WS_PATH}", self.addr)
    }

    fn shutdown(&self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

impl Drop for MockRelayServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_mock_relay_conn(tcp: tokio::net::TcpStream, state: Arc<MockRelayState>) {
    let Ok(mut ws) = accept_async(tcp).await else {
        return;
    };

    let Some(Ok(Message::Text(first_text))) = ws.next().await else {
        return;
    };
    let Ok(frame) = parse_control_frame(&first_text) else {
        return;
    };

    match frame {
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
            if let Ok(json) = serde_json::to_string(&reply) {
                let _res = ws.send(Message::Text(json.into())).await;
            }
            let _res = ws.close(None).await;
        }
        RelayControlFrame::Host {
            version,
            token,
            host_id,
            ..
        } => {
            if version != RELAY_PROTOCOL_VERSION || token != state.token {
                let reply = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status: if token != state.token {
                        RelayResultStatus::TokenRejected
                    } else {
                        RelayResultStatus::Incompatible
                    },
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                if let Ok(json) = serde_json::to_string(&reply) {
                    let _res = ws.send(Message::Text(json.into())).await;
                }
                return;
            }

            let ok_reply = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: Some(25),
                capabilities: Some(vec![RELAY_CAPABILITY_STATUS.to_owned()]),
                extensions: Some(RelayExtensions::default()),
            };
            if let Ok(json) = serde_json::to_string(&ok_reply)
                && ws.send(Message::Text(json.into())).await.is_err()
            {
                return;
            }

            let (tx, mut rx) = mpsc::channel::<MockHostOut>(64);
            {
                let mut hosts = state.hosts.lock().expect("hosts lock");
                hosts.insert(host_id.0.clone(), tx);
            }

            let (mut ws_tx, mut ws_rx) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(item) = rx.recv().await {
                    let send_res = match item {
                        MockHostOut::Text(t) => ws_tx.send(Message::Text(t.into())).await,
                        MockHostOut::Binary(b) => ws_tx.send(Message::Binary(b.into())).await,
                    };
                    if send_res.is_err() {
                        break;
                    }
                }
            });

            while let Some(Ok(msg)) = ws_rx.next().await {
                match msg {
                    Message::Text(t) => {
                        if let Ok(RelayControlFrame::Ping) = parse_control_frame(&t)
                            && let Ok(pong) = serde_json::to_string(&RelayControlFrame::Pong)
                            && let Some(host_tx) = state
                                .hosts
                                .lock()
                                .expect("hosts lock")
                                .get(&host_id.0)
                                .cloned()
                        {
                            let _pong_sent = host_tx.try_send(MockHostOut::Text(pong));
                        }
                    }
                    Message::Binary(bytes) => {
                        if let Ok((session, ct)) = decode_host_binary_frame(&bytes) {
                            let peer_tx = state
                                .peers
                                .lock()
                                .expect("peers lock")
                                .get(&(host_id.0.clone(), session))
                                .cloned();
                            if let Some(tx) = peer_tx {
                                let _fwd_sent = tx.try_send(ct.to_vec());
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }

            writer.abort();
            state.hosts.lock().expect("hosts lock").remove(&host_id.0);
        }
        RelayControlFrame::Peer {
            version,
            token,
            host_id,
        } => {
            let host_tx = state
                .hosts
                .lock()
                .expect("hosts lock")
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
                if let Ok(json) = serde_json::to_string(&reply) {
                    let _res = ws.send(Message::Text(json.into())).await;
                }
                return;
            };
            if version != RELAY_PROTOCOL_VERSION || token != state.token {
                let reply = RelayControlFrame::Result {
                    version: RELAY_PROTOCOL_VERSION,
                    status: RelayResultStatus::TokenRejected,
                    heartbeat_seconds: None,
                    capabilities: None,
                    extensions: None,
                };
                if let Ok(json) = serde_json::to_string(&reply) {
                    let _res = ws.send(Message::Text(json.into())).await;
                }
                return;
            }

            let session = state.next_session.fetch_add(1, Ordering::SeqCst);
            let (peer_tx, mut peer_rx) = mpsc::channel::<Vec<u8>>(64);
            {
                let mut peers = state.peers.lock().expect("peers lock");
                peers.insert((host_id.0.clone(), session), peer_tx);
            }

            let open_json =
                serde_json::to_string(&RelayControlFrame::Open { session }).expect("open json");
            if host_tx.send(MockHostOut::Text(open_json)).await.is_err() {
                return;
            }

            let ok_reply = RelayControlFrame::Result {
                version: RELAY_PROTOCOL_VERSION,
                status: RelayResultStatus::Ok,
                heartbeat_seconds: None,
                capabilities: None,
                extensions: None,
            };
            let ok_json = serde_json::to_string(&ok_reply).expect("ok json");
            if ws.send(Message::Text(ok_json.into())).await.is_err() {
                return;
            }

            let (mut ws_tx, mut ws_rx) = ws.split();
            let writer = tokio::spawn(async move {
                while let Some(ct) = peer_rx.recv().await {
                    if ws_tx.send(Message::Binary(ct.into())).await.is_err() {
                        break;
                    }
                }
            });

            while let Some(Ok(msg)) = ws_rx.next().await {
                match msg {
                    Message::Binary(ct) => {
                        if let Ok(wrapped) = encode_host_binary_frame(session, &ct)
                            && host_tx.send(MockHostOut::Binary(wrapped)).await.is_err()
                        {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }

            writer.abort();
            state
                .peers
                .lock()
                .expect("peers lock")
                .remove(&(host_id.0.clone(), session));
            if let Ok(close_json) = serde_json::to_string(&RelayControlFrame::Close { session }) {
                let _close_sent = host_tx.try_send(MockHostOut::Text(close_json));
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Test Helpers: Real Git Repo, Test Transport, Mock Agent Adapter, RPC Unwrap
// ---------------------------------------------------------------------------

fn init_temp_git_repo() -> TempDir {
    let dir = TempDir::new().expect("create temp git dir");
    let root = dir.path();

    run_git(root, &["init", "-b", "main"]);
    run_git(root, &["config", "user.name", "Pigcode Test"]);
    run_git(root, &["config", "user.email", "test@pigcode.local"]);
    run_git(root, &["config", "core.autocrlf", "false"]);

    fs::write(root.join("README.md"), "# Pigcode\ninitial line\n").expect("write README");
    fs::write(root.join(".gitignore"), ".env\n").expect("write .gitignore");
    fs::write(root.join(".worktreeinclude"), ".env\n").expect("write .worktreeinclude");
    fs::write(root.join(".env"), "LOCAL_SECRET=1\n").expect("write .env");

    run_git(
        root,
        &["add", "README.md", ".gitignore", ".worktreeinclude"],
    );
    run_git(root, &["commit", "-m", "initial commit"]);
    dir
}

fn run_git(cwd: &Path, args: &[&str]) {
    let out = StdCommand::new("git")
        .current_dir(cwd)
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn wait_for_relay_connected(transport: &TransportService) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if matches!(transport.relay_state(), RelayConnectionState::Connected(_)) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for TransportService relay connection; state={:?}",
            transport.relay_state()
        );
        sleep(Duration::from_millis(20)).await;
    }
}

fn test_transport_config() -> TransportConfig {
    TransportConfig {
        default_host_name: "Initial Host".to_owned(),
        runtime_name: "headless-test".to_owned(),
        lan: Some(LanServerConfig {
            port: 0,
            fallback_to_ephemeral: true,
            advertised_addresses_override: Some(vec!["ws://127.0.0.1:39871/ws".to_owned()]),
            ..LanServerConfig::default()
        }),
        relay_connect_options: RelayConnectOptions {
            allow_insecure_loopback: true,
            connect_timeout: Duration::from_secs(3),
            handshake_timeout: Duration::from_secs(3),
            tls_config: None,
        },
        relay_timing: RelayTimingConfig {
            heartbeat_interval_override: Some(Duration::from_secs(10)),
            heartbeat_timeout_override: Some(Duration::from_secs(20)),
            backoff_initial: Some(Duration::from_millis(50)),
            backoff_max: Some(Duration::from_millis(200)),
        },
        handshake_step_timeout: Duration::from_secs(5),
    }
}

#[derive(Clone, Default)]
struct MockDesktopAdapter {
    last_api_key: Arc<Mutex<Option<String>>>,
}

impl AgentAdapter for MockDesktopAdapter {
    fn id(&self) -> &str {
        "mock"
    }

    fn display_name(&self) -> &str {
        "Mock Desktop Agent"
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            tool_calls: true,
            plan_mode: true,
            tool_approvals: true,
            session_grants: true,
            interactive_questions: true,
            graceful_interrupt: true,
            model_selection: true,
            ..AgentFeatures::default()
        }
    }

    fn detect<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        let key_slot = Arc::clone(&self.last_api_key);
        let api_key = config.api_key.clone();
        Box::pin(async move {
            *key_slot.lock().expect("api_key lock") = api_key;
            Ok(AgentDetection {
                available: true,
                version: Some("1.0.0-mock".to_owned()),
                binary_path: Some(PathBuf::from("/usr/local/bin/mock-agent")),
                auth: None,
                reason: None,
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async {
            Ok(vec![
                AgentModelOption {
                    id: "mock-sonnet".to_owned(),
                    display_name: "Mock Sonnet".to_owned(),
                    context_window: Some(200_000),
                    efforts: Vec::new(),
                    default_effort: None,
                },
                AgentModelOption {
                    id: "mock-opus".to_owned(),
                    display_name: "Mock Opus".to_owned(),
                    context_window: Some(200_000),
                    efforts: Vec::new(),
                    default_effort: None,
                },
            ])
        })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: format!("mock-sess-{}", request.host_session_id),
                native_session_id: Some(format!("native-{}", request.host_session_id)),
                live_only: false,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let prompt = request.prompt.clone();

            if prompt.contains("APPROVAL_TEST") {
                let res = request
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("tool-req-1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: "bash".to_owned(),
                            summary: Some("Run build verification".to_owned()),
                            command: Some("cargo check".to_owned()),
                            input: Some(json!({ "command": "cargo check" })),
                            risk_level: Some("medium".to_owned()),
                            allows_session_grant: true,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: format!("approval={:?}", res.decision),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::MessageAssistant {
                    text: format!("Approval outcome: {:?}", res.decision),
                    parent_tool_use_id: None,
                })
                .await?;
                return Ok(TurnOutcome::default());
            }

            if prompt.contains("QUESTION_TEST") {
                let res = request
                    .interactions
                    .request_question(QuestionRequest {
                        agent_request_id: Some("q-req-1".to_owned()),
                        questions: vec![QuestionItem {
                            id: "q1".to_owned(),
                            header: Some("Target".to_owned()),
                            question: "Which target should we deploy?".to_owned(),
                            multi_select: false,
                            options: vec![
                                QuestionOption {
                                    label: "staging".to_owned(),
                                    description: Some("Staging env".to_owned()),
                                },
                                QuestionOption {
                                    label: "prod".to_owned(),
                                    description: Some("Production env".to_owned()),
                                },
                            ],
                        }],
                    })
                    .await?;
                let picked = res
                    .answers
                    .first()
                    .and_then(|a| a.selected.first())
                    .cloned()
                    .unwrap_or_else(|| "none".to_owned());
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: format!("chosen={picked}"),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::MessageAssistant {
                    text: format!("Answered with {picked}"),
                    parent_tool_use_id: None,
                })
                .await?;
                return Ok(TurnOutcome::default());
            }

            if prompt.contains("SLOW_INTERRUPT") {
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "working...".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                tokio::select! {
                    () = request.cancel.cancelled() => {
                        return Err(AgentError::Interrupted {
                            reason: "user-interrupted".to_owned(),
                        });
                    }
                    () = sleep(Duration::from_secs(10)) => {}
                }
            }

            sink.emit(AgentEvent::Delta {
                kind: DeltaKind::Text,
                delta: format!("echo: {prompt}"),
                tool_id: None,
                parent_tool_use_id: None,
            })
            .await?;
            sink.emit(AgentEvent::MessageAssistant {
                text: format!("Completed: {prompt}"),
                parent_tool_use_id: None,
            })
            .await?;

            Ok(TurnOutcome::default())
        })
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

async fn call_ok<T: DeserializeOwned>(
    dispatcher: &DesktopRpcDispatcher,
    method: &str,
    params: Option<Value>,
) -> T {
    let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, params);
    let resp = dispatcher.dispatch_local(req).await;
    match resp {
        RpcMessage::Success(ok) => {
            serde_json::from_value(ok.result).expect("decode desktop RPC success result")
        }
        RpcMessage::Failure(fail) => {
            panic!(
                "expected RPC success for `{method}`, got error: {:?}",
                fail.error
            )
        }
        other => panic!("unexpected RPC reply for `{method}`: {other:?}"),
    }
}

async fn call_err(
    dispatcher: &DesktopRpcDispatcher,
    method: &str,
    params: Option<Value>,
) -> ErrorCode {
    let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, params);
    let resp = dispatcher.dispatch_local(req).await;
    match resp {
        RpcMessage::Failure(fail) => fail.error.code,
        other => panic!("expected RPC failure for `{method}`, got: {other:?}"),
    }
}

struct TestHostFixture {
    _profile_dir: TempDir,
    profile_path: PathBuf,
    storage: StorageHandle,
    scheduler: RunScheduler,
    transport: Arc<TransportService>,
    settings_store: SettingsStore,
    dispatcher: DesktopRpcDispatcher,
    mock_adapter: Arc<MockDesktopAdapter>,
}

async fn build_test_host_fixture() -> TestHostFixture {
    let profile_dir = TempDir::new().expect("temp profile dir");
    let profile_path = profile_dir.path().to_path_buf();
    let settings_store = SettingsStore::in_profile_dir(&profile_path);
    let master_key = MasterKey::load_or_create_with_env(&profile_path, None).expect("master key");
    let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite db");
    let checkpoints = CheckpointEngine::new(GitCli::new());
    let registry = AgentRegistry::new();
    let mock_adapter = Arc::new(MockDesktopAdapter::default());
    registry.register(Arc::clone(&mock_adapter) as Arc<dyn AgentAdapter>);

    let transport = Arc::new(
        TransportService::start(
            test_transport_config(),
            settings_store.clone(),
            master_key.clone(),
            Arc::new(NoopReadySessionHandler),
        )
        .await
        .expect("start transport service"),
    );

    let scheduler = RunScheduler::new(
        storage.clone(),
        checkpoints,
        registry,
        SchedulerConfig {
            host_id: transport.host_id(),
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    let mut host_config = HostConfig::local_default();
    host_config.profile_dir = profile_path.clone();
    host_config.runtime = "headless-test".to_owned();

    let deps = DesktopRpcDeps::from_host_components(
        &host_config,
        storage.clone(),
        scheduler.clone(),
        Arc::clone(&transport),
        settings_store.clone(),
        master_key,
        None,
    );
    let dispatcher = DesktopRpcDispatcher::new(deps);

    TestHostFixture {
        _profile_dir: profile_dir,
        profile_path,
        storage,
        scheduler,
        transport,
        settings_store,
        dispatcher,
        mock_adapter,
    }
}

/// Runs a real Noise IK Initiator pairing attempt against the Host over the mock Relay until
/// `device.check` is received (putting the Host into `HandshakeStage::Approval`), returning
/// the derived 6-digit verification code and a handle waiting for `device.approved`.
async fn start_mobile_pairing_peer_over_relay(
    payload: MobilePairPayload,
) -> (
    String,
    DeviceId,
    tokio::task::JoinHandle<HandshakeControlFrame>,
) {
    let peer_kp = StaticKeypair::generate().expect("peer keypair");
    let peer_device_id = peer_kp.public.to_device_id();
    let host_pub = StaticPublicKey::from_base64url(&payload.host_key).expect("host pubkey");
    let host_id = host_pub.to_host_id();

    let (mut ws, _) = connect_async(&payload.relay_url)
        .await
        .expect("peer connect mock relay");
    let peer_init = RelayControlFrame::Peer {
        version: RELAY_PROTOCOL_VERSION,
        token: payload.relay_token.clone(),
        host_id,
    };
    ws.send(Message::Text(
        serde_json::to_string(&peer_init)
            .expect("peer init json")
            .into(),
    ))
    .await
    .expect("send relay.peer");

    let first = ws
        .next()
        .await
        .expect("relay.result")
        .expect("relay.result ok");
    let Message::Text(result_txt) = first else {
        panic!("expected text relay.result");
    };
    let RelayControlFrame::Result {
        status: RelayResultStatus::Ok,
        ..
    } = parse_control_frame(&result_txt).expect("parse relay.result")
    else {
        panic!("expected relay.result ok, got {result_txt}");
    };

    let mut noise =
        NoiseHandshake::new_initiator(&peer_kp.private, &host_pub).expect("noise initiator");
    let msg0_payload = NoiseMsg0Payload::DevicePair {
        device_name: "Test iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        secret: payload.secret,
    };
    let msg0_bytes = serde_json::to_vec(&msg0_payload).expect("serialize msg0");
    let msg0_wire = noise.write_message(&msg0_bytes).expect("noise write msg0");
    ws.send(Message::Binary(msg0_wire.into()))
        .await
        .expect("send msg0");

    let msg1_frame = ws.next().await.expect("noise msg1").expect("noise msg1 ok");
    let Message::Binary(msg1_bytes) = msg1_frame else {
        panic!("expected binary msg1");
    };
    let _msg1_plain = noise.read_message(&msg1_bytes).expect("noise read msg1");
    let mut transport = noise.into_transport().expect("into transport");
    let code = transport.verification_code().to_owned();

    // Send `device.confirm`
    let confirm_frames =
        encode_json_for_role(&HandshakeControlFrame::DeviceConfirm, DeviceRole::Mobile)
            .expect("encode confirm");
    for pt in confirm_frames {
        let ct = transport.encrypt(&pt).expect("encrypt confirm");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send confirm");
    }

    // Receive `device.check`
    let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
    let check_frame = loop {
        let bin = ws
            .next()
            .await
            .expect("device.check")
            .expect("device.check ok");
        let Message::Binary(ct) = bin else {
            panic!("expected binary device.check");
        };
        let pt = transport.decrypt(&ct).expect("decrypt device.check");
        if let Some(full) = reassembler.push_frame(&pt).expect("reassemble") {
            break serde_json::from_slice::<HandshakeControlFrame>(&full)
                .expect("decode device.check");
        }
    };
    assert_eq!(check_frame, HandshakeControlFrame::DeviceCheck);

    let approved_task = tokio::spawn(async move {
        loop {
            let bin = ws
                .next()
                .await
                .expect("device.approved")
                .expect("device.approved ok");
            let Message::Binary(ct) = bin else {
                panic!("expected binary device.approved");
            };
            let pt = transport.decrypt(&ct).expect("decrypt device.approved");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble") {
                return serde_json::from_slice::<HandshakeControlFrame>(&full)
                    .expect("decode device.approved");
            }
        }
    });

    (code, peer_device_id, approved_task)
}

// ---------------------------------------------------------------------------
// Test 1: All 12 `host.sock` Admin Methods, Permissions, Lock Probe & Graceful Stop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_socket_all_12_methods_roundtrip_and_graceful_stop() {
    let relay = MockRelayServer::start("relay-secret-token-123").await;
    let fixture = build_test_host_fixture().await;

    let server = AdminSocketServer::bind_profile_dir_for_host(
        &fixture.profile_path,
        Arc::clone(&fixture.transport),
        fixture.storage.clone(),
        "headless-test",
    )
    .await
    .expect("bind admin socket server");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let AdminSocketEndpoint::Unix { path, .. } = server.endpoint() else {
            panic!("expected Unix admin socket endpoint");
        };
        let mode = fs::symlink_metadata(path)
            .expect("stat host.sock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "host.sock must have strict 0o600 permissions");
    }

    // Verify `host.lock` SystemLivenessProbe interoperates directly with AdminSocketServer!
    let lock_opts =
        LockAcquireOptions::new("headless-test", server.socket_path().expect("socket path"));
    let _lock_guard =
        HostLockGuard::acquire(&fixture.profile_path, lock_opts).expect("acquire host.lock");
    let racing_opts =
        LockAcquireOptions::new("headless-test", server.socket_path().expect("socket path"));
    assert!(
        matches!(
            HostLockGuard::acquire(&fixture.profile_path, racing_opts),
            Err(LockError::AlreadyLocked { .. })
        ),
        "live host.sock must block second host instance from stealing host.lock"
    );

    let client =
        AdminSocketClient::for_profile_dir(&fixture.profile_path).expect("client for profile dir");
    assert!(client.is_alive(Duration::from_secs(2)).await);

    // 1. host.status
    let status = client.host_status().await.expect("host.status");
    assert_eq!(status.host_id, fixture.transport.host_id());
    assert_eq!(status.host_name, "Initial Host");
    assert_eq!(status.device_id, None);
    assert_eq!(status.runtime, "headless-test");
    assert_eq!(status.protocol_version, PROTOCOL_VERSION);
    assert_eq!(status.active_runs, 0);
    assert_eq!(status.pending_requests, 0);

    // 2. host.setName
    let renamed = client
        .host_set_name(&HostSetNameParams {
            host_name: "Studio Mac".to_owned(),
        })
        .await
        .expect("host.setName");
    assert_eq!(renamed.host_name, "Studio Mac");
    assert_eq!(
        client
            .host_status()
            .await
            .expect("host.status after rename")
            .host_name,
        "Studio Mac"
    );

    // 3. relay.view (initially unconfigured)
    let rv0 = client.relay_view().await.expect("relay.view initial");
    assert!(!rv0.configured);
    assert!(!rv0.connected);
    assert_eq!(rv0.relay_url, None);

    // 4. relay.testAndSave — wrong token fails cleanly with INVALID_PARAMS
    let bad_save = client
        .relay_test_and_save(&RelayTestAndSaveParams {
            relay_url: relay.ws_url(),
            relay_token: "wrong-token".to_owned(),
        })
        .await;
    assert!(matches!(
        bad_save,
        Err(AdminClientError::Remote(ref err)) if err.code == AdminErrorCode::InvalidParams
    ));

    // Valid token probes mock relay, seals credentials via local:v1:, and connects live client
    let saved_relay = client
        .relay_test_and_save(&RelayTestAndSaveParams {
            relay_url: relay.ws_url(),
            relay_token: "relay-secret-token-123".to_owned(),
        })
        .await
        .expect("relay.testAndSave");
    assert!(saved_relay.saved);
    assert_eq!(saved_relay.relay_url, relay.ws_url());
    assert!(!saved_relay.relay_revision.is_empty());

    // Confirm settings.json sealedToken is local:v1: and does NOT contain plaintext token
    let raw_settings =
        fs::read_to_string(fixture.settings_store.path()).expect("read settings.json");
    assert!(raw_settings.contains(SEALED_PREFIX));
    assert!(!raw_settings.contains("relay-secret-token-123"));

    wait_for_relay_connected(&fixture.transport).await;
    let rv1 = client.relay_view().await.expect("relay.view connected");
    assert!(rv1.configured);
    assert!(rv1.connected);
    assert_eq!(rv1.relay_url.as_deref(), Some(relay.ws_url().as_str()));

    // 5. pairing.view (initially inactive)
    let pv0 = client.pairing_view().await.expect("pairing.view initial");
    assert!(!pv0.active);

    // 6. pairing.start (role: desktop) + pairing.view + pairing.cancel
    let desktop_pair = client
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Desktop,
            ttl_seconds: Some(60),
        })
        .await
        .expect("pairing.start desktop");
    assert_eq!(desktop_pair.role, DeviceRole::Desktop);
    let uri = desktop_pair
        .pairing_uri
        .as_deref()
        .expect("desktop pairing URI");
    assert!(uri.starts_with("pigcode://pair?v=1&d="));
    let parsed_desktop =
        DesktopPairPayload::from_uri_or_json(uri).expect("parse desktop pairing URI");
    assert_eq!(parsed_desktop.host_name, "Studio Mac");

    let pv_desktop = client.pairing_view().await.expect("pairing.view desktop");
    assert!(pv_desktop.active);
    assert_eq!(pv_desktop.role, Some(DeviceRole::Desktop));
    assert_eq!(
        pv_desktop.session_id.as_deref(),
        Some(desktop_pair.session_id.as_str())
    );

    let cancelled = client
        .pairing_cancel(&PairingCancelParams {
            session_id: Some(desktop_pair.session_id),
        })
        .await
        .expect("pairing.cancel");
    assert!(cancelled.cancelled);
    assert!(
        !client
            .pairing_view()
            .await
            .expect("pairing.view after cancel")
            .active
    );

    // 7. pairing.start (role: mobile) + real Noise IK peer + pairing.confirm
    let mobile_pair = client
        .pairing_start(&PairingStartParams {
            role: DeviceRole::Mobile,
            ttl_seconds: Some(60),
        })
        .await
        .expect("pairing.start mobile");
    assert_eq!(mobile_pair.role, DeviceRole::Mobile);
    assert!(mobile_pair.pairing_uri.is_none());
    let mobile_payload: MobilePairPayload =
        serde_json::from_str(&mobile_pair.payload_json).expect("decode MobilePairPayload");

    let (peer_code, peer_device_id, approved_task) =
        start_mobile_pairing_peer_over_relay(mobile_payload).await;

    let pv_approval = client.pairing_view().await.expect("pairing.view approval");
    assert!(pv_approval.active);
    assert_eq!(pv_approval.stage, Some(HandshakeStage::Approval));
    assert_eq!(
        pv_approval.verification_code.as_deref(),
        Some(peer_code.as_str())
    );
    assert_eq!(pv_approval.device_name.as_deref(), Some("Test iPhone"));

    let confirmed = client
        .pairing_confirm(&PairingConfirmParams {
            session_id: Some(mobile_pair.session_id),
            verification_code: peer_code,
        })
        .await
        .expect("pairing.confirm");
    assert!(confirmed.approved);
    let device = confirmed.device.expect("approved device summary");
    assert_eq!(device.device_id, peer_device_id);
    assert_eq!(device.role, DeviceRole::Mobile);

    let approved_frame = timeout(Duration::from_secs(3), approved_task)
        .await
        .expect("approved frame timeout")
        .expect("approved task join");
    assert!(matches!(
        approved_frame,
        HandshakeControlFrame::DeviceApproved { .. }
    ));

    // 8. devices.list
    let listed = client.devices_list().await.expect("devices.list");
    assert_eq!(listed.devices.len(), 1);
    assert_eq!(listed.devices[0].device_id, peer_device_id);

    // 9. devices.revoke
    let revoked = client
        .devices_revoke(&DevicesRevokeParams {
            device_id: peer_device_id.clone(),
        })
        .await
        .expect("devices.revoke");
    assert!(revoked.revoked);
    assert!(
        client
            .devices_list()
            .await
            .expect("devices.list after revoke")
            .devices
            .is_empty()
    );
    let revoked_again = client
        .devices_revoke(&DevicesRevokeParams {
            device_id: peer_device_id,
        })
        .await
        .expect("devices.revoke idempotent");
    assert!(!revoked_again.revoked);

    // 10. relay.clear
    let cleared = client.relay_clear().await.expect("relay.clear");
    assert!(cleared.cleared);
    let rv2 = client.relay_view().await.expect("relay.view cleared");
    assert!(!rv2.configured);
    assert!(!rv2.connected);

    // 11. host.stop triggers graceful shutdown watch channel AFTER replying
    let mut stop_rx = server.subscribe_stop();
    assert_eq!(*stop_rx.borrow(), None);
    let stop_res = client
        .host_stop(&HostStopParams {
            reason: Some(RelayHostLifecycleState::Restarting),
        })
        .await
        .expect("host.stop");
    assert!(stop_res.stopping);

    timeout(Duration::from_secs(2), stop_rx.changed())
        .await
        .expect("stop signal wait")
        .expect("stop channel open");
    assert_eq!(
        *stop_rx.borrow(),
        Some(HostStopSignal {
            reason: RelayHostLifecycleState::Restarting
        })
    );
    assert_eq!(
        server.wait_for_stop().await,
        HostStopSignal {
            reason: RelayHostLifecycleState::Restarting
        }
    );

    #[cfg(unix)]
    let sock_path = match server.endpoint() {
        AdminSocketEndpoint::Unix { path, .. } => path.clone(),
        _ => unreachable!(),
    };

    server.shutdown().await;

    #[cfg(unix)]
    assert!(
        !sock_path.exists(),
        "host.sock must be cleaned up after server.shutdown()"
    );

    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// Test 2: All 6 AdminErrorCode Variants + 256 KiB Anti-OOM Early Cutoff
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn admin_socket_all_6_error_codes_and_256kib_oom_cap() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;

    let fixture = build_test_host_fixture().await;
    let server = AdminSocketServer::bind_profile_dir_for_host(
        &fixture.profile_path,
        Arc::clone(&fixture.transport),
        fixture.storage.clone(),
        "headless-test",
    )
    .await
    .expect("bind admin socket");

    let AdminSocketEndpoint::Unix { path, .. } = server.endpoint().clone() else {
        panic!("expected Unix endpoint");
    };

    // Helper: send raw bytes on a fresh stream and read one NDJSON response line.
    let send_raw = |raw: Vec<u8>| {
        let p = path.clone();
        async move {
            let mut stream = UnixStream::connect(&p).await.expect("connect host.sock");
            stream.write_all(&raw).await.expect("write raw");
            stream.flush().await.expect("flush raw");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let n = timeout(Duration::from_secs(2), reader.read_line(&mut line))
                .await
                .expect("read response timeout")
                .expect("read response");
            assert!(n > 0, "expected response line");
            serde_json::from_str::<AdminResponse>(line.trim()).expect("parse AdminResponse")
        }
    };

    // 1. INVALID_JSON (broken JSON & invalid UTF-8)
    let r1 = send_raw(b"{not-valid-json\n".to_vec()).await;
    assert!(!r1.ok);
    assert_eq!(r1.error.expect("err").code, AdminErrorCode::InvalidJson);

    let r1_utf8 = send_raw(vec![0xff, 0xfe, b'\n']).await;
    assert!(!r1_utf8.ok);
    assert_eq!(
        r1_utf8.error.expect("err").code,
        AdminErrorCode::InvalidJson
    );

    // 2. INVALID_REQUEST (array root, missing id, blank method, non-object params)
    let r2_arr = send_raw(b"[1, 2, 3]\n".to_vec()).await;
    assert_eq!(
        r2_arr.error.expect("err").code,
        AdminErrorCode::InvalidRequest
    );

    let r2_no_id =
        send_raw(br#"{"method":"host.status"}"#.iter().copied().chain(*b"\n").collect()).await;
    assert_eq!(
        r2_no_id.error.expect("err").code,
        AdminErrorCode::InvalidRequest
    );

    let r2_bad_params = send_raw(
        br#"{"id":"req-bad-p","method":"host.status","params":[1,2]}"#
            .iter()
            .copied()
            .chain(*b"\n")
            .collect(),
    )
    .await;
    assert_eq!(r2_bad_params.id.as_deref(), Some("req-bad-p"));
    assert_eq!(
        r2_bad_params.error.expect("err").code,
        AdminErrorCode::InvalidRequest
    );

    // 3. METHOD_NOT_FOUND
    let r3 = send_raw(
        br#"{"id":"req-nf","method":"host.doesNotExist"}"#.iter().copied().chain(*b"\n").collect(),
    )
    .await;
    assert_eq!(r3.id.as_deref(), Some("req-nf"));
    assert_eq!(r3.error.expect("err").code, AdminErrorCode::MethodNotFound);

    // 4. INVALID_PARAMS (including invalid host.stop reason without triggering shutdown)
    let r4 = send_raw(
        br#"{"id":"req-ip","method":"host.setName","params":{"hostName":"   "}}"#
            .iter()
            .copied()
            .chain(*b"\n")
            .collect(),
    )
    .await;
    assert_eq!(r4.id.as_deref(), Some("req-ip"));
    assert_eq!(r4.error.expect("err").code, AdminErrorCode::InvalidParams);

    let r4_bad_stop = send_raw(
        br#"{"id":"req-stop-bad","method":"host.stop","params":{"reason":"bogus"}}"#
            .iter()
            .copied()
            .chain(*b"\n")
            .collect(),
    )
    .await;
    assert_eq!(
        r4_bad_stop.error.expect("err").code,
        AdminErrorCode::InvalidParams
    );
    assert_eq!(
        server.stop_signal(),
        None,
        "invalid host.stop params must not trigger shutdown"
    );

    // Multi-request sequential NDJSON over a single Unix socket connection
    {
        let mut stream = UnixStream::connect(&path).await.expect("connect multi");
        stream
            .write_all(
                br#"{"id":"m1","method":"host.status"}
{"id":"m2","method":"relay.view"}
"#,
            )
            .await
            .expect("write two lines");
        stream.flush().await.expect("flush two lines");
        let mut reader = BufReader::new(stream);
        let mut l1 = String::new();
        let mut l2 = String::new();
        assert!(reader.read_line(&mut l1).await.expect("read l1") > 0);
        assert!(reader.read_line(&mut l2).await.expect("read l2") > 0);
        let resp1: AdminResponse = serde_json::from_str(l1.trim()).expect("parse l1");
        let resp2: AdminResponse = serde_json::from_str(l2.trim()).expect("parse l2");
        assert!(resp1.ok && resp1.id.as_deref() == Some("m1"));
        assert!(resp2.ok && resp2.id.as_deref() == Some("m2"));
    }

    // 5a. Exact 256 KiB line boundary succeeds (not rejected prematurely)
    let prefix = br#"{"id":"exact-max","method":"host.status","params":{"pad":""#;
    let suffix = br#""}}"#;
    let pad_len = ADMIN_MAX_LINE_BYTES - prefix.len() - suffix.len();
    let mut exact_line = Vec::with_capacity(ADMIN_MAX_LINE_BYTES + 1);
    exact_line.extend_from_slice(prefix);
    exact_line.resize(exact_line.len() + pad_len, b'a');
    exact_line.extend_from_slice(suffix);
    assert_eq!(exact_line.len(), ADMIN_MAX_LINE_BYTES);
    exact_line.push(b'\n');

    let exact_resp = send_raw(exact_line).await;
    assert!(
        exact_resp.ok,
        "exact 256 KiB NDJSON line should be accepted: {exact_resp:?}"
    );
    assert_eq!(exact_resp.id.as_deref(), Some("exact-max"));

    // 5b. REQUEST_TOO_LARGE — stream > 256 KiB WITHOUT any '\n' and prove server responds
    // IMMEDIATELY and closes the connection without waiting for newline (anti-OOM).
    {
        let mut stream = UnixStream::connect(&path).await.expect("connect oversized");
        let oversized_no_newline = vec![b'x'; ADMIN_MAX_LINE_BYTES + 4096];
        // Write oversized non-terminated payload; server must cut off & reply immediately!
        let _write_res = stream.write_all(&oversized_no_newline).await;
        let _flush_res = stream.flush().await;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        let n = timeout(Duration::from_secs(2), reader.read_line(&mut resp_line))
            .await
            .expect("server must reply REQUEST_TOO_LARGE immediately without waiting for newline")
            .expect("read REQUEST_TOO_LARGE");
        assert!(n > 0);
        let resp: AdminResponse =
            serde_json::from_str(resp_line.trim()).expect("parse REQUEST_TOO_LARGE");
        assert!(!resp.ok);
        assert_eq!(
            resp.error.expect("err").code,
            AdminErrorCode::RequestTooLarge
        );

        // Next read must hit EOF because the server closed the connection after REQUEST_TOO_LARGE.
        let mut trailing = String::new();
        let eof_n = timeout(Duration::from_secs(2), reader.read_line(&mut trailing))
            .await
            .expect("eof timeout")
            .expect("eof read");
        assert_eq!(
            eof_n, 0,
            "server must close connection after REQUEST_TOO_LARGE"
        );
    }

    // Client also guards against sending > 256 KiB locally
    let client = AdminSocketClient::from_endpoint(server.endpoint().clone());
    let oversized_req = AdminRequest::new(
        "huge",
        admin_methods::HOST_SET_NAME,
        Some(json!({ "hostName": "a".repeat(ADMIN_MAX_LINE_BYTES) })),
    );
    assert!(matches!(
        client.call_raw(&oversized_req).await,
        Err(AdminClientError::RequestTooLarge { .. })
    ));

    // 6. INTERNAL_ERROR — shut down SQLite DB actor so host.status triggers real internal failure
    fixture.storage.shutdown().await.expect("shutdown storage");
    let r6 = client.host_status().await;
    assert!(matches!(
        r6,
        Err(AdminClientError::Remote(ref err)) if err.code == AdminErrorCode::InternalError
    ));

    server.shutdown().await;
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 3: POSIX >96 B Long `profileDir` Short-Path Fallback & Stale Socket Cleanup
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn admin_socket_unix_long_profile_dir_fallback_and_stale_socket_cleanup() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener as StdUnixListener;

    let base = TempDir::new().expect("temp base");
    let deep_profile_dir = base
        .path()
        .join("very-long-profile-segment-alpha-0123456789")
        .join("very-long-profile-segment-beta-0123456789")
        .join("very-long-profile-segment-gamma-0123456789");
    fs::create_dir_all(&deep_profile_dir).expect("create deep profile dir");
    assert!(
        deep_profile_dir
            .join("host.sock")
            .as_os_str()
            .as_encoded_bytes()
            .len()
            > UNIX_SOCK_MAX_PATH_BYTES
    );

    let settings_store = SettingsStore::in_profile_dir(&deep_profile_dir);
    let master_key =
        MasterKey::load_or_create_with_env(&deep_profile_dir, None).expect("master key");
    let storage = StorageHandle::open(deep_profile_dir.join("pigcode.db")).expect("open sqlite db");
    let transport = Arc::new(
        TransportService::start(
            test_transport_config(),
            settings_store,
            master_key,
            Arc::new(NoopReadySessionHandler),
        )
        .await
        .expect("start transport"),
    );

    // Pre-create a STALE Unix socket at the resolved fallback path to prove safe cleanup on bind!
    let pre_endpoint =
        resolve_admin_socket_endpoint(&deep_profile_dir).expect("resolve fallback endpoint");
    let AdminSocketEndpoint::Unix {
        path: fallback_sock,
        used_fallback,
    } = pre_endpoint
    else {
        panic!("expected Unix fallback endpoint");
    };
    assert!(
        used_fallback,
        "profileDir > 96 B must trigger short-path fallback"
    );
    assert!(
        fallback_sock.as_os_str().as_encoded_bytes().len() <= UNIX_SOCK_MAX_PATH_BYTES,
        "fallback socket path must be <= 96 bytes"
    );

    {
        let _stale = StdUnixListener::bind(&fallback_sock).expect("create stale socket");
    }
    assert!(
        fallback_sock.exists(),
        "stale socket inode exists before bind"
    );

    // Under concurrent process launches the just-dropped test listener can
    // briefly accept a connection. Establish the stale-inode precondition
    // without weakening the server's refusal to replace a live listener.
    timeout(Duration::from_secs(2), async {
        loop {
            match tokio::net::UnixStream::connect(&fallback_sock).await {
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => break,
                Err(err) => panic!("unexpected stale socket probe error: {err}"),
                Ok(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .expect("test listener remained active after drop");

    // Bind AdminSocketServer -> cleans stale socket, sets 0o600, validates 0o700 fallback dir!
    let server = AdminSocketServer::bind_profile_dir_for_host(
        &deep_profile_dir,
        Arc::clone(&transport),
        storage.clone(),
        "fallback-test",
    )
    .await
    .expect("bind on >96B profileDir with stale socket");

    let sock_mode = fs::symlink_metadata(&fallback_sock)
        .expect("stat fallback sock")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(sock_mode, 0o600);

    let parent_mode = fs::symlink_metadata(fallback_sock.parent().expect("parent"))
        .expect("stat fallback dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(parent_mode, 0o700);

    // Client resolves the same fallback path automatically from deep_profile_dir
    let client =
        AdminSocketClient::for_profile_dir(&deep_profile_dir).expect("client for deep profile");
    let status = client
        .host_status()
        .await
        .expect("status over fallback sock");
    assert_eq!(status.runtime, "fallback-test");

    // Attempting to bind a second server on the LIVE socket MUST fail with SocketAlreadyInUse!
    let dup = AdminSocketServer::bind_profile_dir_for_host(
        &deep_profile_dir,
        Arc::clone(&transport),
        storage.clone(),
        "duplicate",
    )
    .await;
    assert!(matches!(
        dup,
        Err(AdminSocketError::SocketAlreadyInUse { .. })
    ));

    // Verify original live server is completely unaffected
    assert!(client.is_alive(Duration::from_secs(2)).await);

    // Verify a regular file occupying the socket path is NEVER clobbered
    let regular_file_dir = TempDir::new().expect("regular file dir");
    let regular_sock_path = regular_file_dir.path().join("host.sock");
    fs::write(&regular_sock_path, b"do-not-delete").expect("write regular file");
    let bad_bind = AdminSocketServer::bind_endpoint(
        AdminSocketEndpoint::Unix {
            path: regular_sock_path.clone(),
            used_fallback: false,
        },
        Arc::new(HostAdminHandler::new(
            Arc::clone(&transport),
            storage.clone(),
            "regular-test",
        )),
    )
    .await;
    assert!(matches!(
        bad_bind,
        Err(AdminSocketError::ExistingPathNotSocket { .. })
    ));
    assert_eq!(
        fs::read(&regular_sock_path).expect("regular file preserved"),
        b"do-not-delete"
    );

    server.shutdown().await;
    assert!(
        !fallback_sock.exists(),
        "fallback socket removed on shutdown"
    );
    transport.shutdown(None).await;
    storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// Test 4: DesktopRpcDispatcher — Projects (full rootPath), Worktrees, Checkpoints Diff/Restore
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desktop_rpc_projects_worktrees_and_checkpoints_full_lifecycle() {
    let repo_dir = init_temp_git_repo();
    let repo_path_str = repo_dir.path().to_string_lossy().into_owned();
    let second_dir = TempDir::new().expect("second project dir");
    let fixture = build_test_host_fixture().await;
    let dispatcher = &fixture.dispatcher;

    let mut events_rx = dispatcher.subscribe_events();

    // 1. project.add preserves full unredacted rootPath and emits ProjectChanged
    let added: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(
            serde_json::to_value(ProjectAddParams {
                root_path: repo_path_str.clone(),
                name: Some("Core Repo".to_owned()),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(added.project.name, "Core Repo");
    let canonical_root = added
        .project
        .root_path
        .clone()
        .expect("Desktop project.add must preserve full rootPath");
    assert!(Path::new(&canonical_root).is_dir());

    let ev = timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("project.changed timeout")
        .expect("project.changed event");
    assert!(matches!(
        ev,
        HostEvent::ProjectChanged { ref project, removed: false }
            if project.id == added.project.id && project.root_path.as_deref() == Some(canonical_root.as_str())
    ));

    // Duplicate project.add returns Conflict
    let dup_code = call_err(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(json!({ "rootPath": repo_path_str })),
    )
    .await;
    assert_eq!(dup_code, ErrorCode::Conflict);

    // 2. project.list preserves full rootPath (unredacted for Desktop!) and supports pagination
    let listed_projects: ProjectListResult = call_ok(
        dispatcher,
        shared::PROJECT_LIST,
        Some(
            serde_json::to_value(ProjectListParams {
                cursor: None,
                limit: Some(10),
            })
            .expect("project list params"),
        ),
    )
    .await;
    assert_eq!(listed_projects.projects.len(), 1);
    assert_eq!(
        listed_projects.projects[0].root_path.as_deref(),
        Some(canonical_root.as_str())
    );

    // 3. worktree.create — invalid branch rejected with GIT_INVALID_BRANCH_NAME
    let bad_branch = call_err(
        dispatcher,
        desktop_only::WORKTREE_CREATE,
        Some(
            serde_json::to_value(WorktreeCreateParams {
                project_id: added.project.id.clone(),
                branch: "--evil-branch".to_owned(),
                base_ref: None,
                thread_id: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(bad_branch, ErrorCode::GitInvalidBranchName);

    // Valid managed worktree creation (copies .env via .worktreeinclude)
    let wt_created: WorktreeCreateResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_CREATE,
        Some(
            serde_json::to_value(WorktreeCreateParams {
                project_id: added.project.id.clone(),
                branch: "feat/desktop-rpc".to_owned(),
                base_ref: Some("HEAD".to_owned()),
                thread_id: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(!wt_created.worktree.external);
    assert_eq!(
        wt_created.worktree.branch.as_deref(),
        Some("feat/desktop-rpc")
    );
    let wt_path = PathBuf::from(&wt_created.worktree.path);
    assert!(
        wt_path.join(".env").is_file(),
        ".worktreeinclude must copy .env into new worktree"
    );

    // Create an external worktree manually outside Pigcode to test discovery in worktree.list
    let ext_wt_parent = TempDir::new().expect("external wt parent");
    let ext_wt_path = ext_wt_parent.path().join("manual-wt");
    run_git(
        repo_dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "ext/manual",
            ext_wt_path.to_str().expect("ext path"),
            "HEAD",
        ],
    );

    let wt_list: WorktreeListResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_LIST,
        Some(
            serde_json::to_value(WorktreeListParams {
                project_id: added.project.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(wt_list.worktrees.len(), 2);
    let external_wt = wt_list
        .worktrees
        .iter()
        .find(|w| w.external)
        .expect("discovered external worktree");
    assert!(external_wt.id.0.starts_with("wt_external_"));

    // External worktree removal MUST be forbidden
    let ext_rm_err = call_err(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(
            serde_json::to_value(WorktreeRemoveParams {
                worktree_id: external_wt.id.clone(),
                force: true,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(ext_rm_err, ErrorCode::Forbidden);

    // Managed worktree contains untracked ignored `.env` -> force=false refused (WORKTREE_FAILED)
    let ignored_rm_err = call_err(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(
            serde_json::to_value(WorktreeRemoveParams {
                worktree_id: wt_created.worktree.id.clone(),
                force: false,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(ignored_rm_err, ErrorCode::WorktreeFailed);

    // 4. Create a thread, bind a second worktree to it, and verify checkpoints create/list/diff/restore!
    let created_thread: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: added.project.id.clone(),
                worktree_id: None,
                instance_id: "mock".to_owned(),
                model_id: Some("mock-sonnet".to_owned()),
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Initial checkpoint workflow".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    let _report = fixture
        .scheduler
        .wait_for_run(&created_thread.run_id)
        .await
        .expect("wait initial run");

    // Capture manual checkpoint cp1
    let cp1: CheckpointCreateResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_CREATE,
        Some(
            serde_json::to_value(CheckpointCreateParams {
                thread_id: created_thread.thread.id.clone(),
                label: Some("before edits".to_owned()),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(cp1.checkpoint.label.as_deref(), Some("before edits"));

    // Modify README.md and add an untracked file
    fs::write(
        repo_dir.path().join("README.md"),
        "# Pigcode\nmodified line\nsecond edit\n",
    )
    .expect("modify README");
    fs::write(
        repo_dir.path().join("notes.txt"),
        "brand new untracked note\n",
    )
    .expect("write untracked");

    // Live diff against cp1 (toCheckpointId = None) shows both README.md and untracked notes.txt
    let live_diff: CheckpointDiffResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_DIFF,
        Some(
            serde_json::to_value(CheckpointDiffParams {
                thread_id: created_thread.thread.id.clone(),
                from_checkpoint_id: Some(cp1.checkpoint.id.clone()),
                to_checkpoint_id: None,
                cursor: None,
                limit_bytes: Some(120),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(live_diff.changed_paths.contains(&"README.md".to_owned()));
    assert!(live_diff.changed_paths.contains(&"notes.txt".to_owned()));

    // Paginate remaining live diff chunks to verify UTF-8 byte cursor reassembly
    let mut full_patch = live_diff.patch;
    let mut cursor = live_diff.next_cursor;
    while let Some(cur) = cursor {
        let next_page: CheckpointDiffResult = call_ok(
            dispatcher,
            desktop_only::CHECKPOINT_DIFF,
            Some(
                serde_json::to_value(CheckpointDiffParams {
                    thread_id: created_thread.thread.id.clone(),
                    from_checkpoint_id: Some(cp1.checkpoint.id.clone()),
                    to_checkpoint_id: None,
                    cursor: Some(cur),
                    limit_bytes: Some(120),
                })
                .expect("params"),
            ),
        )
        .await;
        full_patch.push_str(&next_page.patch);
        cursor = next_page.next_cursor;
    }
    assert!(full_patch.contains("modified line"));
    assert!(full_patch.contains("brand new untracked note"));

    // Capture cp2 and run historical diff (cp1 -> cp2)
    let cp2: CheckpointCreateResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_CREATE,
        Some(
            serde_json::to_value(CheckpointCreateParams {
                thread_id: created_thread.thread.id.clone(),
                label: Some("after edits".to_owned()),
            })
            .expect("params"),
        ),
    )
    .await;

    let cp_list: CheckpointListResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_LIST,
        Some(
            serde_json::to_value(CheckpointListParams {
                thread_id: created_thread.thread.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(cp_list.checkpoints.len(), 2);

    let hist_diff: CheckpointDiffResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_DIFF,
        Some(
            serde_json::to_value(CheckpointDiffParams {
                thread_id: created_thread.thread.id.clone(),
                from_checkpoint_id: Some(cp1.checkpoint.id.clone()),
                to_checkpoint_id: Some(cp2.checkpoint.id.clone()),
                cursor: None,
                limit_bytes: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(hist_diff.changed_paths.contains(&"README.md".to_owned()));
    assert!(hist_diff.changed_paths.contains(&"notes.txt".to_owned()));
    assert!(hist_diff.patch.contains("modified line"));

    // Restore back to cp1: workspace files revert while thread events remain intact
    let restored: CheckpointRestoreResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_RESTORE,
        Some(
            serde_json::to_value(CheckpointRestoreParams {
                thread_id: created_thread.thread.id.clone(),
                checkpoint_id: cp1.checkpoint.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(restored.restored);
    assert_eq!(restored.checkpoint_id, cp1.checkpoint.id);
    assert_eq!(
        fs::read_to_string(repo_dir.path().join("README.md")).expect("read README"),
        "# Pigcode\ninitial line\n"
    );
    assert!(!repo_dir.path().join("notes.txt").exists());
    // .env ignored file must be preserved across restore
    assert!(repo_dir.path().join(".env").is_file());

    // Force-remove the unbound managed worktree -> removed == true
    let wt_removed: WorktreeRemoveResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(
            serde_json::to_value(WorktreeRemoveParams {
                worktree_id: wt_created.worktree.id,
                force: true,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(wt_removed.removed);
    assert!(!wt_path.exists());

    // Remove project with existing threads (soft-archives cleanly & emits ProjectChanged removed=true)
    let proj_removed: ProjectRemoveResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_REMOVE,
        Some(
            serde_json::to_value(ProjectRemoveParams {
                project_id: added.project.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(proj_removed.removed);

    let remaining_projects: ProjectListResult =
        call_ok(dispatcher, shared::PROJECT_LIST, None).await;
    assert!(remaining_projects.projects.is_empty());

    // Clean project (no threads) hard-deletes
    let second_proj: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(json!({ "rootPath": second_dir.path().to_string_lossy() })),
    )
    .await;
    let hard_removed: ProjectRemoveResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_REMOVE,
        Some(json!({ "projectId": second_proj.project.id })),
    )
    .await;
    assert!(hard_removed.removed);

    // Clean up manual external worktree before temp dirs drop
    run_git(
        repo_dir.path(),
        &[
            "worktree",
            "remove",
            "--force",
            ext_wt_path.to_str().expect("ext path"),
        ],
    );

    // 5. Verify bound worktree refuses removal (Conflict), and historical checkpoint diff
    //    remains readable via `--git-dir` even AFTER the worktree checkout is removed!
    let hist_proj: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(json!({ "rootPath": repo_path_str, "name": "Restored Repo" })),
    )
    .await;
    let wt_thread: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: hist_proj.project.id.clone(),
                worktree_id: None,
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Worktree checkpoint thread".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    let _ = fixture.scheduler.wait_for_run(&wt_thread.run_id).await;

    let bound_wt: WorktreeCreateResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_CREATE,
        Some(
            serde_json::to_value(WorktreeCreateParams {
                project_id: hist_proj.project.id.clone(),
                branch: "feat/historical-diff".to_owned(),
                base_ref: Some("HEAD".to_owned()),
                thread_id: Some(wt_thread.thread.id.clone()),
            })
            .expect("params"),
        ),
    )
    .await;
    let bound_wt_path = PathBuf::from(&bound_wt.worktree.path);

    // Removing a worktree still bound to a thread MUST return Conflict
    let bound_rm_err = call_err(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(json!({ "worktreeId": bound_wt.worktree.id, "force": true })),
    )
    .await;
    assert_eq!(bound_rm_err, ErrorCode::Conflict);

    // Capture baseline & final manual checkpoints inside the worktree
    let wt_cp1: CheckpointCreateResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_CREATE,
        Some(json!({ "threadId": wt_thread.thread.id, "label": "wt-before" })),
    )
    .await;
    fs::write(
        bound_wt_path.join("README.md"),
        "# Pigcode\nworktree change survived deletion\n",
    )
    .expect("edit README in worktree");
    let wt_cp2: CheckpointCreateResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_CREATE,
        Some(json!({ "threadId": wt_thread.thread.id, "label": "wt-after" })),
    )
    .await;

    // Detach thread from worktree and force-remove worktree checkout from disk
    let _detached = fixture
        .storage
        .update_thread(
            wt_thread.thread.id.clone(),
            pigcode_host::storage::ThreadPatch {
                worktree_id: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("detach worktree");
    let bound_removed: WorktreeRemoveResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(json!({ "worktreeId": bound_wt.worktree.id, "force": true })),
    )
    .await;
    assert!(bound_removed.removed);
    assert!(!bound_wt_path.exists());

    // Historical checkpoint diff MUST still succeed via shared `--git-dir` after worktree removal!
    let post_delete_diff: CheckpointDiffResult = call_ok(
        dispatcher,
        desktop_only::CHECKPOINT_DIFF,
        Some(
            serde_json::to_value(CheckpointDiffParams {
                thread_id: wt_thread.thread.id.clone(),
                from_checkpoint_id: Some(wt_cp1.checkpoint.id),
                to_checkpoint_id: Some(wt_cp2.checkpoint.id),
                cursor: None,
                limit_bytes: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(
        post_delete_diff
            .patch
            .contains("worktree change survived deletion")
    );

    dispatcher.shutdown();
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// Test 5: DesktopRpcDispatcher — Threads, Runs, Approvals, Questions, Agents, Idempotency & Events
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desktop_rpc_threads_runs_approvals_questions_idempotency_and_events() {
    let project_dir = TempDir::new().expect("temp project");
    let fixture = build_test_host_fixture().await;
    let dispatcher = &fixture.dispatcher;

    // Defense-in-depth: Mobile role calling DesktopRpcDispatcher MUST get FORBIDDEN!
    let mobile_peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("a".repeat(64)),
        device_name: "Rogue Mobile".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };
    let mobile_reply = dispatcher
        .dispatch_for_peer(
            &mobile_peer,
            RpcRequest::new(
                "m1",
                desktop_only::PROJECT_ADD,
                Some(json!({"rootPath":"/tmp"})),
            ),
        )
        .await;
    assert!(matches!(
        mobile_reply,
        RpcMessage::Failure(ref f) if f.error.code == ErrorCode::Forbidden
    ));

    // Attach a real full-access Desktop peer to verify live notification delivery
    let desktop_peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("b".repeat(64)),
        device_name: "Mac Studio".to_owned(),
        role: DeviceRole::Desktop,
        platform: DevicePlatform::Macos,
        channel: TransportChannel::Lan,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };

    // Use DeviceStore / TransportService? We can observe notifications via subscribe_events()
    // AND verify `ReadySessionHandler` request routing for Desktop peer!
    let mut host_events = dispatcher.subscribe_events();

    // 1. agent.list & thread.draftOptions
    let agents: AgentListResult = call_ok(dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(agents.instances.len(), 1);
    assert_eq!(agents.instances[0].id, "mock");
    assert!(agents.instances[0].available);
    assert_eq!(agents.instances[0].models.len(), 2);

    // 2. agent.configure seals apiKey in agents/.secrets/<slot> and NEVER writes plaintext to settings.json
    let configured: AgentConfigureResult = call_ok(
        dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                instance_id: Some("mock-work".to_owned()),
                agent_id: "mock".to_owned(),
                display_name: Some("Mock Work Profile".to_owned()),
                config: json!({
                    "defaultModelId": "mock-opus",
                    "apiKey": "sk-super-secret-agent-key"
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(configured.instance.id, "mock-work");
    assert_eq!(configured.instance.display_name, "Mock Work Profile");
    assert_eq!(
        configured.instance.default_model_id.as_deref(),
        Some("mock-opus")
    );
    assert_eq!(
        fixture
            .mock_adapter
            .last_api_key
            .lock()
            .expect("lock")
            .as_deref(),
        Some("sk-super-secret-agent-key")
    );
    let raw_settings =
        fs::read_to_string(fixture.settings_store.path()).expect("read settings.json");
    assert!(
        !raw_settings.contains("sk-super-secret-agent-key"),
        "plaintext apiKey must NEVER appear in settings.json"
    );

    // Updating metadata without `apiKey` preserves the previously sealed secret slot
    let preserved: AgentConfigureResult = call_ok(
        dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                instance_id: Some("mock-work".to_owned()),
                agent_id: "mock".to_owned(),
                display_name: Some("Mock Work Renamed".to_owned()),
                config: json!({
                    "defaultModelId": "mock-sonnet"
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(preserved.instance.display_name, "Mock Work Renamed");
    assert_eq!(
        fixture
            .mock_adapter
            .last_api_key
            .lock()
            .expect("lock")
            .as_deref(),
        Some("sk-super-secret-agent-key"),
        "omitting apiKey on update must preserve existing sealed apiKey"
    );

    // Passing `apiKey: null` clears and deletes the secret slot
    let _cleared_key: AgentConfigureResult = call_ok(
        dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                instance_id: Some("mock-work".to_owned()),
                agent_id: "mock".to_owned(),
                display_name: Some("Mock Work Profile".to_owned()),
                config: json!({
                    "defaultModelId": "mock-opus",
                    "apiKey": null
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(
        fixture
            .mock_adapter
            .last_api_key
            .lock()
            .expect("lock")
            .as_deref(),
        None,
        "explicit null apiKey must clear the secret slot"
    );

    // Unknown adapter returns AgentUnavailable
    assert_eq!(
        call_err(
            dispatcher,
            desktop_only::AGENT_CONFIGURE,
            Some(json!({ "agentId": "nonexistent-agent", "config": {} })),
        )
        .await,
        ErrorCode::AgentUnavailable
    );

    let draft_opts: ThreadDraftOptionsResult =
        call_ok(dispatcher, shared::THREAD_DRAFT_OPTIONS, None).await;
    assert_eq!(draft_opts.default_instance_id.as_deref(), Some("mock-work"));

    // 3. Add project and create thread with idempotency check
    let proj: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(json!({ "rootPath": project_dir.path().to_string_lossy(), "name": "Demo" })),
    )
    .await;

    let cmd_create = CommandId(Uuid::new_v4().to_string());
    let create_params = ThreadCreateParams {
        kb_refs: Vec::new(),
        command_id: cmd_create.clone(),
        project_id: proj.project.id.clone(),
        worktree_id: None,
        instance_id: "mock-work".to_owned(),
        model_id: None,
        effort: None,
        permission_mode: PermissionMode::ApprovalRequired,
        plan_mode: Some(false),
        text: "Hello desktop world".to_owned(),
        attachment_ids: Vec::new(),
        skill_refs: Vec::new(),
    };
    let created: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(serde_json::to_value(&create_params).expect("params")),
    )
    .await;
    let _ = fixture.scheduler.wait_for_run(&created.run_id).await;

    // Replay same commandId + same params -> identical thread & runId
    let replayed: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(serde_json::to_value(&create_params).expect("params")),
    )
    .await;
    assert_eq!(replayed.thread.id, created.thread.id);
    assert_eq!(replayed.run_id, created.run_id);

    // Reuse same commandId with different prompt -> COMMAND_ID_CONFLICT
    let mut conflicting = create_params.clone();
    conflicting.text = "Different prompt".to_owned();
    let conflict_code = call_err(
        dispatcher,
        shared::THREAD_CREATE,
        Some(serde_json::to_value(&conflicting).expect("params")),
    )
    .await;
    assert_eq!(conflict_code, ErrorCode::CommandIdConflict);

    // command.receipt returns stored receipt
    let receipt_res: CommandReceiptResult = call_ok(
        dispatcher,
        shared::COMMAND_RECEIPT,
        Some(
            serde_json::to_value(CommandReceiptParams {
                command_id: cmd_create,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(receipt_res.receipt.is_some());

    // thread.list, thread.update, thread.subscribe, thread.events, thread.unsubscribe
    let threads: ThreadListResult = call_ok(
        dispatcher,
        shared::THREAD_LIST,
        Some(
            serde_json::to_value(ThreadListParams {
                project_id: Some(proj.project.id.clone()),
                include_archived: Some(false),
                cursor: None,
                limit: Some(20),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(threads.threads.len(), 1);

    let updated: ThreadUpdateResult = call_ok(
        dispatcher,
        shared::THREAD_UPDATE,
        Some(
            serde_json::to_value(ThreadUpdateParams {
                thread_id: created.thread.id.clone(),
                pinned: Some(true),
                archived: None,
                read_seq: Some(1),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(updated.thread.pinned);
    assert_eq!(updated.thread.read_seq, 1);

    let sub: ThreadSubscribeResult = call_ok(
        dispatcher,
        shared::THREAD_SUBSCRIBE,
        Some(
            serde_json::to_value(ThreadSubscribeParams {
                thread_id: created.thread.id.clone(),
                after_seq: None,
                limit: Some(50),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(!sub.events.is_empty());
    assert!(sub.latest_seq >= 1);

    let paged: ThreadEventsResult = call_ok(
        dispatcher,
        shared::THREAD_EVENTS,
        Some(
            serde_json::to_value(ThreadEventsParams {
                thread_id: created.thread.id.clone(),
                before_seq: Some(sub.latest_seq),
                after_seq: None,
                limit: Some(2),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(paged.events.len() <= 2);

    let unsub: ThreadUnsubscribeResult = call_ok(
        dispatcher,
        shared::THREAD_UNSUBSCRIBE,
        Some(
            serde_json::to_value(ThreadUnsubscribeParams {
                thread_id: created.thread.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(unsub.unsubscribed);

    // 4. Interactive approval end-to-end via run.start -> request.pending -> request.details -> run.respondApproval
    let approval_cmd = CommandId(Uuid::new_v4().to_string());
    let approval_run: RunStartResult = call_ok(
        dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: approval_cmd.clone(),
                thread_id: created.thread.id.clone(),
                text: "APPROVAL_TEST".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::ApprovalRequired),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;

    // Replay same run.start commandId returns identical runId
    let approval_replay: RunStartResult = call_ok(
        dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: approval_cmd,
                thread_id: created.thread.id.clone(),
                text: "APPROVAL_TEST".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: Some(PermissionMode::ApprovalRequired),
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(approval_replay.run_id, approval_run.run_id);

    // Wait for RequestPending on full HostEvent broadcast stream
    let approval_req_id = timeout(Duration::from_secs(3), async {
        loop {
            match host_events.recv().await {
                Ok(HostEvent::RequestPending { request })
                    if request.run_id == approval_run.run_id =>
                {
                    return request.id;
                }
                Ok(_) => continue,
                Err(err) => panic!("host_events recv failed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for approval RequestPending");

    let details: RequestDetailsResult = call_ok(
        dispatcher,
        shared::REQUEST_DETAILS,
        Some(
            serde_json::to_value(RequestDetailsParams {
                request_id: approval_req_id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    let req_view = details.request.expect("pending approval details");
    assert_eq!(
        req_view.approval.expect("approval payload").tool_name,
        "bash"
    );

    // host.status reflects 1 active run and 1 pending request (and echoes desktop peer deviceId!)
    let peer_status_msg = dispatcher
        .dispatch_for_peer(
            &desktop_peer,
            RpcRequest::new("st-1", shared::HOST_STATUS, None),
        )
        .await;
    let RpcMessage::Success(peer_status_ok) = peer_status_msg else {
        panic!("expected host.status success for desktop peer");
    };
    let peer_status: HostStatusResult =
        serde_json::from_value(peer_status_ok.result).expect("decode host.status");
    assert_eq!(peer_status.device_id, Some(desktop_peer.device_id.clone()));
    assert_eq!(peer_status.active_runs, 1);
    assert_eq!(peer_status.pending_requests, 1);

    let approve_res: RunRespondApprovalResult = call_ok(
        dispatcher,
        shared::RUN_RESPOND_APPROVAL,
        Some(
            serde_json::to_value(RunRespondApprovalParams {
                request_id: approval_req_id.clone(),
                decision: ApprovalDecision::AllowOnce,
                reason: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(approve_res.state, RequestActionState::Applied);

    // Second response returns AlreadyHandled
    let approve_dup: RunRespondApprovalResult = call_ok(
        dispatcher,
        shared::RUN_RESPOND_APPROVAL,
        Some(
            serde_json::to_value(RunRespondApprovalParams {
                request_id: approval_req_id,
                decision: ApprovalDecision::Deny,
                reason: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(approve_dup.state, RequestActionState::AlreadyHandled);

    let approval_report = fixture
        .scheduler
        .wait_for_run(&approval_run.run_id)
        .await
        .expect("approval run report");
    assert_eq!(approval_report.status, RunStatus::Completed);

    // 5. Interactive question end-to-end via run.answerQuestion
    let question_run: RunStartResult = call_ok(
        dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                thread_id: created.thread.id.clone(),
                text: "QUESTION_TEST".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;

    let question_req_id = timeout(Duration::from_secs(3), async {
        loop {
            match host_events.recv().await {
                Ok(HostEvent::RequestPending { request })
                    if request.run_id == question_run.run_id =>
                {
                    return request.id;
                }
                Ok(_) => continue,
                Err(err) => panic!("host_events recv failed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for question RequestPending");

    let answer_res: RunAnswerQuestionResult = call_ok(
        dispatcher,
        shared::RUN_ANSWER_QUESTION,
        Some(
            serde_json::to_value(RunAnswerQuestionParams {
                request_id: question_req_id,
                answers: vec![QuestionAnswer {
                    question_id: "q1".to_owned(),
                    selected: vec!["staging".to_owned()],
                    custom_text: None,
                }],
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(answer_res.state, RequestActionState::Applied);

    let question_report = fixture
        .scheduler
        .wait_for_run(&question_run.run_id)
        .await
        .expect("question run report");
    assert_eq!(question_report.status, RunStatus::Completed);

    // 6. run.interrupt cleanly interrupts a long-running turn
    let slow_run: RunStartResult = call_ok(
        dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                thread_id: created.thread.id.clone(),
                text: "SLOW_INTERRUPT".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    sleep(Duration::from_millis(50)).await;

    let interrupt_res: RunInterruptResult = call_ok(
        dispatcher,
        shared::RUN_INTERRUPT,
        Some(
            serde_json::to_value(RunInterruptParams {
                thread_id: created.thread.id.clone(),
                run_id: Some(slow_run.run_id.clone()),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(interrupt_res.interrupted);
    assert_eq!(interrupt_res.run_id, Some(slow_run.run_id.clone()));

    let slow_report = fixture
        .scheduler
        .wait_for_run(&slow_run.run_id)
        .await
        .expect("slow run report");
    assert_eq!(slow_report.status, RunStatus::Interrupted);

    dispatcher.shutdown();
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// Test 6: DesktopRpcDispatcher Management Methods, Pairing/Revoke, and All Registered Methods Coverage
// ---------------------------------------------------------------------------

#[tokio::test]
async fn desktop_rpc_management_methods_and_all_registered_methods_routed() {
    let relay = MockRelayServer::start("desktop-rpc-relay-token").await;
    let fixture = build_test_host_fixture().await;
    let dispatcher = &fixture.dispatcher;

    // Confirm total canonical Desktop method count is exactly 202 (111 shared + 91 desktop-only)
    assert_eq!(MOBILE_ALLOWED_METHODS.len(), 111);
    assert!(MOBILE_ALLOWED_METHODS.contains(&"kb.task.setDue"));
    assert!(MOBILE_ALLOWED_METHODS.contains(&"kb.capture"));
    assert!(MOBILE_ALLOWED_METHODS.contains(&"kb.task.list"));
    assert!(MOBILE_ALLOWED_METHODS.contains(&"kb.task.setChecked"));
    assert_eq!(DESKTOP_ONLY_METHODS.len(), 91);

    for method in MOBILE_ALLOWED_METHODS
        .iter()
        .chain(DESKTOP_ONLY_METHODS.iter())
    {
        assert!(
            pigcode_host::rpc::desktop::is_desktop_method(method),
            "method `{method}` must be allowed for Desktop"
        );
        // Dispatch with empty params object: NO canonical method may ever return METHOD_NOT_FOUND!
        let reply = dispatcher
            .dispatch_local(RpcRequest::new("probe", *method, Some(json!({}))))
            .await;
        if let RpcMessage::Failure(fail) = reply {
            assert_ne!(
                fail.error.code,
                ErrorCode::MethodNotFound,
                "canonical desktop method `{method}` returned METHOD_NOT_FOUND"
            );
        }
    }

    // Unknown method returns METHOD_NOT_FOUND
    assert_eq!(
        call_err(dispatcher, "unknown.method", None).await,
        ErrorCode::MethodNotFound
    );

    // host.setName + host.status
    let renamed: HostSetNameResult = call_ok(
        dispatcher,
        desktop_only::HOST_SET_NAME,
        Some(json!({ "hostName": "Desktop Build Node" })),
    )
    .await;
    assert_eq!(renamed.host_name, "Desktop Build Node");

    // relay.testAndSave -> relay.view -> relay.acknowledge -> pairing -> devices -> relay.clear
    let saved: RelayTestAndSaveResult = call_ok(
        dispatcher,
        desktop_only::RELAY_TEST_AND_SAVE,
        Some(
            serde_json::to_value(RelayTestAndSaveParams {
                relay_url: relay.ws_url(),
                relay_token: "desktop-rpc-relay-token".to_owned(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(saved.saved);
    wait_for_relay_connected(&fixture.transport).await;

    let rview: RelayViewResult = call_ok(dispatcher, desktop_only::RELAY_VIEW, None).await;
    assert!(rview.configured && rview.connected);

    let ack: RelayAcknowledgeResult = call_ok(
        dispatcher,
        shared::RELAY_ACKNOWLEDGE,
        Some(
            serde_json::to_value(RelayAcknowledgeParams {
                relay_revision: saved.relay_revision.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(ack.acknowledged);
    assert_eq!(ack.relay_revision, saved.relay_revision);

    // Pairing full lifecycle via DesktopRpcDispatcher
    let started: PairingStartResult = call_ok(
        dispatcher,
        desktop_only::PAIRING_START,
        Some(
            serde_json::to_value(PairingStartParams {
                role: DeviceRole::Mobile,
                ttl_seconds: Some(60),
            })
            .expect("params"),
        ),
    )
    .await;
    let payload: MobilePairPayload =
        serde_json::from_str(&started.payload_json).expect("mobile payload");
    let (peer_code, peer_device_id, approved_task) =
        start_mobile_pairing_peer_over_relay(payload).await;

    let pview: PairingViewResult = call_ok(dispatcher, desktop_only::PAIRING_VIEW, None).await;
    assert!(pview.active);
    assert_eq!(pview.verification_code.as_deref(), Some(peer_code.as_str()));

    let confirm: PairingConfirmResult = call_ok(
        dispatcher,
        desktop_only::PAIRING_CONFIRM,
        Some(
            serde_json::to_value(PairingConfirmParams {
                session_id: Some(started.session_id),
                verification_code: peer_code,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(confirm.approved);
    let _approved = timeout(Duration::from_secs(3), approved_task)
        .await
        .expect("approved timeout")
        .expect("approved join");

    let devices: DevicesListResult = call_ok(dispatcher, desktop_only::DEVICES_LIST, None).await;
    assert_eq!(devices.devices.len(), 1);
    assert_eq!(devices.devices[0].device_id, peer_device_id);

    // Pairing cancel after starting a desktop session
    let d_pair: PairingStartResult = call_ok(
        dispatcher,
        desktop_only::PAIRING_START,
        Some(json!({ "role": "desktop" })),
    )
    .await;
    let cancelled: PairingCancelResult = call_ok(
        dispatcher,
        desktop_only::PAIRING_CANCEL,
        Some(json!({ "sessionId": d_pair.session_id })),
    )
    .await;
    assert!(cancelled.cancelled);

    // Revoke device
    let revoked: DevicesRevokeResult = call_ok(
        dispatcher,
        desktop_only::DEVICES_REVOKE,
        Some(
            serde_json::to_value(DevicesRevokeParams {
                device_id: peer_device_id,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(revoked.revoked);

    // Clear relay
    let cleared: RelayClearResult = call_ok(dispatcher, desktop_only::RELAY_CLEAR, None).await;
    assert!(cleared.cleared);

    // Verify notification conversion helper preserves full unredacted rootPath
    let notif =
        pigcode_host::rpc::desktop::host_event_to_notification(&HostEvent::ProjectChanged {
            project: pigcode_protocol::ProjectSummary {
                id: ProjectId("proj_test".to_owned()),
                name: "Unredacted".to_owned(),
                root_path: Some("/Users/dev/secret-repo".to_owned()),
                is_git: None,
                created_at: "2026-11-30T00:00:00Z".to_owned(),
                archived_at: None,
            },
            removed: false,
        })
        .expect("convert HostEvent to RpcNotification");
    assert_eq!(notif.method, notifications::PROJECT_CHANGED);
    assert_eq!(
        notif.params["project"]["rootPath"].as_str(),
        Some("/Users/dev/secret-repo")
    );

    // Verify ReadySessionHandler trait compatibility (compile-time & runtime sanity)
    let handler: Arc<dyn ReadySessionHandler> = Arc::new(dispatcher.clone());
    let (tx, _rx) = mpsc::channel::<()>(1);
    drop(tx);
    let _ = (
        handler,
        RequestId("r".into()),
        ThreadId("t".into()),
        WorktreeId("w".into()),
        methods::shared::HOST_STATUS,
        PeerMessageSender::is_closed,
    );

    dispatcher.shutdown();
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// Test 7: Full Remote Desktop Peer over Real LAN Noise IK -> ReadySessionHandler -> Push Events
// ---------------------------------------------------------------------------

struct LateBoundDesktopHandler {
    inner: std::sync::OnceLock<DesktopRpcDispatcher>,
}

impl ReadySessionHandler for LateBoundDesktopHandler {
    fn on_connected(
        &self,
        peer: AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> pigcode_host::transport::BoxFuture<'static, ()> {
        let dispatcher = self.inner.get().expect("dispatcher bound").clone();
        Box::pin(async move {
            dispatcher.on_connected(peer, sender).await;
        })
    }

    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        sender: PeerMessageSender,
    ) -> pigcode_host::transport::BoxFuture<'static, RpcMessage> {
        let dispatcher = self.inner.get().expect("dispatcher bound").clone();
        Box::pin(async move { dispatcher.handle_request(peer, request, sender).await })
    }

    fn on_disconnected(
        &self,
        peer: AuthenticatedPeer,
    ) -> pigcode_host::transport::BoxFuture<'static, ()> {
        let dispatcher = self.inner.get().expect("dispatcher bound").clone();
        Box::pin(async move {
            dispatcher.on_disconnected(peer).await;
        })
    }
}

#[tokio::test]
async fn desktop_rpc_ready_session_over_lan_noise_pushes_unredacted_notifications() {
    let profile_dir = TempDir::new().expect("profile dir");
    let project_dir = TempDir::new().expect("project dir");
    let settings_store = SettingsStore::in_profile_dir(profile_dir.path());
    let master_key =
        MasterKey::load_or_create_with_env(profile_dir.path(), None).expect("master key");
    let storage =
        StorageHandle::open(profile_dir.path().join("pigcode.db")).expect("open sqlite db");
    let checkpoints = CheckpointEngine::new(GitCli::new());
    let registry = AgentRegistry::new();
    registry.register(Arc::new(MockDesktopAdapter::default()) as Arc<dyn AgentAdapter>);

    let late_handler = Arc::new(LateBoundDesktopHandler {
        inner: std::sync::OnceLock::new(),
    });
    let transport = Arc::new(
        TransportService::start(
            test_transport_config(),
            settings_store.clone(),
            master_key.clone(),
            Arc::clone(&late_handler) as Arc<dyn ReadySessionHandler>,
        )
        .await
        .expect("start transport"),
    );

    let scheduler = RunScheduler::new(
        storage.clone(),
        checkpoints,
        registry,
        SchedulerConfig {
            host_id: transport.host_id(),
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        },
    );

    let mut host_config = HostConfig::local_default();
    host_config.profile_dir = profile_dir.path().to_path_buf();
    let dispatcher = DesktopRpcDispatcher::new(DesktopRpcDeps::from_host_components(
        &host_config,
        storage.clone(),
        scheduler.clone(),
        Arc::clone(&transport),
        settings_store,
        master_key,
        None,
    ));
    assert!(late_handler.inner.set(dispatcher.clone()).is_ok());

    // Pre-pair a Desktop peer in DeviceStore and connect directly over LAN WS + Noise IK
    let peer_kp = StaticKeypair::generate().expect("desktop peer kp");
    let _paired = transport
        .device_store()
        .upsert_paired_device(
            peer_kp.public,
            "Remote Rune Desktop".to_owned(),
            DeviceRole::Desktop,
            DevicePlatform::Macos,
            None,
        )
        .expect("pair desktop device");

    let lan_addr = transport.lan_local_addr().expect("lan addr");
    let connect_addr = if lan_addr.ip().is_unspecified() {
        if lan_addr.is_ipv4() {
            SocketAddr::from(([127, 0, 0, 1], lan_addr.port()))
        } else {
            SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], lan_addr.port()))
        }
    } else {
        lan_addr
    };
    let lan_url = format!("ws://{connect_addr}/ws");
    let (mut ws, _) = connect_async(&lan_url).await.expect("connect LAN WS");

    let mut noise = NoiseHandshake::new_initiator(&peer_kp.private, &transport.host_public_key())
        .expect("noise initiator");
    let msg0_plain = serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
        revocation_notice: Some(true),
    })
    .expect("msg0 json");
    let msg0 = noise.write_message(&msg0_plain).expect("write msg0");
    ws.send(Message::Binary(msg0.into()))
        .await
        .expect("send msg0");

    let Message::Binary(msg1) = ws.next().await.expect("msg1").expect("msg1 ok") else {
        panic!("expected binary msg1");
    };
    let _ = noise.read_message(&msg1).expect("read msg1");
    let mut noise_tx = noise.into_transport().expect("into transport");
    let mut reassembler = FrameReassembler::for_role(DeviceRole::Desktop);

    // Send `session.hello` and wait for `session.welcome`
    let hello = HandshakeControlFrame::SessionHello {
        min_version: 1,
        max_version: 1,
        role: DeviceRole::Desktop,
        capabilities: vec!["status".to_owned()],
    };
    for pt in encode_json_for_role(&hello, DeviceRole::Desktop).expect("encode hello") {
        let ct = noise_tx.encrypt(&pt).expect("encrypt hello");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send hello");
    }

    let welcome: HandshakeControlFrame = loop {
        let Message::Binary(ct) = ws.next().await.expect("welcome").expect("welcome ok") else {
            panic!("expected binary welcome");
        };
        let pt = noise_tx.decrypt(&ct).expect("decrypt welcome");
        if let Some(full) = reassembler.push_frame(&pt).expect("reassemble") {
            break serde_json::from_slice(&full).expect("decode welcome");
        }
    };
    assert!(matches!(
        welcome,
        HandshakeControlFrame::SessionWelcome {
            role: DeviceRole::Desktop,
            ..
        }
    ));

    // Send `project.add` as a JSON-RPC 2.0 request over the encrypted Desktop Noise channel
    let add_req = RpcMessage::Request(RpcRequest::new(
        "rpc-1",
        desktop_only::PROJECT_ADD,
        Some(json!({
            "rootPath": project_dir.path().to_string_lossy(),
            "name": "LAN Project"
        })),
    ));
    for pt in encode_json_for_role(&add_req, DeviceRole::Desktop).expect("encode add_req") {
        let ct = noise_tx.encrypt(&pt).expect("encrypt add_req");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send add_req");
    }

    // Collect BOTH the RpcSuccess AND the unredacted `project.changed` RpcNotification!
    let mut project_id_opt: Option<String> = None;
    let mut saw_unredacted_notification = false;
    timeout(Duration::from_secs(3), async {
        while !(project_id_opt.is_some() && saw_unredacted_notification) {
            let Message::Binary(ct) = ws.next().await.expect("frame").expect("frame ok") else {
                panic!("expected binary rpc frame");
            };
            let pt = noise_tx.decrypt(&ct).expect("decrypt rpc");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble rpc") {
                let msg: RpcMessage = serde_json::from_slice(&full).expect("decode rpc");
                match msg {
                    RpcMessage::Success(ok) if ok.id == "rpc-1" => {
                        assert!(ok.result["project"]["rootPath"].as_str().is_some());
                        project_id_opt = ok.result["project"]["id"].as_str().map(ToOwned::to_owned);
                    }
                    RpcMessage::Notification(notif)
                        if notif.method == notifications::PROJECT_CHANGED =>
                    {
                        assert_eq!(
                            notif.params["project"]["name"].as_str(),
                            Some("LAN Project")
                        );
                        assert!(
                            notif.params["project"]["rootPath"].as_str().is_some(),
                            "Desktop project.changed notification MUST preserve full rootPath"
                        );
                        saw_unredacted_notification = true;
                    }
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("timed out waiting for RPC success and unredacted project.changed notification");

    // Verify `thread.subscribe` on a nonexistent thread returns NOT_FOUND
    let missing_sub = RpcMessage::Request(RpcRequest::new(
        "rpc-sub-missing",
        shared::THREAD_SUBSCRIBE,
        Some(json!({ "threadId": "th_missing" })),
    ));
    for pt in encode_json_for_role(&missing_sub, DeviceRole::Desktop).expect("encode missing_sub") {
        let ct = noise_tx.encrypt(&pt).expect("encrypt missing_sub");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send missing_sub");
    }
    timeout(Duration::from_secs(3), async {
        loop {
            let Message::Binary(ct) = ws.next().await.expect("frame").expect("frame ok") else {
                panic!("expected binary rpc frame");
            };
            let pt = noise_tx.decrypt(&ct).expect("decrypt rpc");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble rpc") {
                let msg: RpcMessage = serde_json::from_slice(&full).expect("decode rpc");
                if let RpcMessage::Failure(fail) = msg
                    && fail.id == "rpc-sub-missing"
                {
                    assert_eq!(fail.error.code, ErrorCode::NotFound);
                    break;
                }
            }
        }
    })
    .await
    .expect("timed out waiting for NOT_FOUND on missing thread.subscribe");

    // Create a thread, subscribe to it BEFORE starting a run, and verify live `thread.delta`
    // and `thread.event` notifications stream unthrottled over the encrypted Desktop Noise channel!
    let proj_id = project_id_opt.expect("project id");
    let created_th: ThreadCreateResult = call_ok(
        &dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: ProjectId(proj_id),
                worktree_id: None,
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Initial seed".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    let _seed_report = scheduler.wait_for_run(&created_th.run_id).await;

    let sub_req = RpcMessage::Request(RpcRequest::new(
        "rpc-sub-1",
        shared::THREAD_SUBSCRIBE,
        Some(json!({ "threadId": created_th.thread.id })),
    ));
    for pt in encode_json_for_role(&sub_req, DeviceRole::Desktop).expect("encode sub_req") {
        let ct = noise_tx.encrypt(&pt).expect("encrypt sub_req");
        ws.send(Message::Binary(ct.into()))
            .await
            .expect("send sub_req");
    }
    timeout(Duration::from_secs(3), async {
        loop {
            let Message::Binary(ct) = ws.next().await.expect("frame").expect("frame ok") else {
                panic!("expected binary rpc frame");
            };
            let pt = noise_tx.decrypt(&ct).expect("decrypt rpc");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble rpc") {
                let msg: RpcMessage = serde_json::from_slice(&full).expect("decode rpc");
                if let RpcMessage::Success(ok) = msg
                    && ok.id == "rpc-sub-1"
                {
                    break;
                }
            }
        }
    })
    .await
    .expect("timed out waiting for thread.subscribe success");

    let live_run: RunStartResult = call_ok(
        &dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                thread_id: created_th.thread.id.clone(),
                text: "stream-over-lan".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;

    let mut saw_delta = false;
    let mut saw_event = false;
    timeout(Duration::from_secs(3), async {
        while !(saw_delta && saw_event) {
            let Message::Binary(ct) = ws.next().await.expect("frame").expect("frame ok") else {
                panic!("expected binary rpc frame");
            };
            let pt = noise_tx.decrypt(&ct).expect("decrypt rpc");
            if let Some(full) = reassembler.push_frame(&pt).expect("reassemble rpc") {
                let msg: RpcMessage = serde_json::from_slice(&full).expect("decode rpc");
                if let RpcMessage::Notification(notif) = msg {
                    if notif.method == notifications::THREAD_DELTA
                        && notif.params["runId"].as_str() == Some(live_run.run_id.0.as_str())
                    {
                        saw_delta = true;
                    } else if notif.method == notifications::THREAD_EVENT
                        && notif.params["event"]["runId"].as_str()
                            == Some(live_run.run_id.0.as_str())
                    {
                        saw_event = true;
                    }
                }
            }
        }
    })
    .await
    .expect("timed out waiting for live thread.delta and thread.event over LAN Desktop session");
    let _live_report = scheduler.wait_for_run(&live_run.run_id).await;

    let _ws_closed = ws.close(None).await;
    dispatcher.shutdown();
    transport.shutdown(None).await;
    scheduler.shutdown().await;
    storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn desktop_rpc_thread_create_binds_managed_and_external_worktrees() {
    let repo_dir = init_temp_git_repo();
    let other_repo_dir = init_temp_git_repo();
    let fixture = build_test_host_fixture().await;
    let dispatcher = &fixture.dispatcher;

    let proj_a: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(
            serde_json::to_value(ProjectAddParams {
                root_path: repo_dir.path().to_string_lossy().into_owned(),
                name: Some("Repo A".to_owned()),
            })
            .expect("params"),
        ),
    )
    .await;
    let proj_b: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(
            serde_json::to_value(ProjectAddParams {
                root_path: other_repo_dir.path().to_string_lossy().into_owned(),
                name: Some("Repo B".to_owned()),
            })
            .expect("params"),
        ),
    )
    .await;

    // 1. Managed worktree created before thread exists -> thread.create binds worktree_id & origin thread.
    let managed: WorktreeCreateResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_CREATE,
        Some(
            serde_json::to_value(WorktreeCreateParams {
                project_id: proj_a.project.id.clone(),
                branch: "feat/precreated-wt".to_owned(),
                base_ref: Some("HEAD".to_owned()),
                thread_id: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(managed.worktree.thread_id.is_none());

    let th_managed: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_a.project.id.clone(),
                worktree_id: Some(managed.worktree.id.clone()),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Run inside managed worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(
        th_managed.thread.worktree_id,
        Some(managed.worktree.id.clone())
    );
    let _ = fixture.scheduler.wait_for_run(&th_managed.run_id).await;

    let stored_wt = fixture
        .storage
        .get_worktree(managed.worktree.id.clone())
        .await
        .expect("get worktree")
        .expect("worktree row");
    assert_eq!(stored_wt.thread_id, Some(th_managed.thread.id.clone()));

    // 2. External worktree discovered via worktree.list -> thread.create registers & binds it cleanly.
    let ext_parent = TempDir::new().expect("ext parent");
    let ext_path = ext_parent.path().join("ext-checkout");
    run_git(
        repo_dir.path(),
        &[
            "worktree",
            "add",
            "-b",
            "ext/thread-create",
            ext_path.to_str().expect("ext path"),
            "HEAD",
        ],
    );
    let wt_list: WorktreeListResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_LIST,
        Some(
            serde_json::to_value(WorktreeListParams {
                project_id: proj_a.project.id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    let ext_wt = wt_list
        .worktrees
        .iter()
        .find(|w| w.external)
        .expect("external worktree discovered");

    let th_ext: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_a.project.id.clone(),
                worktree_id: Some(ext_wt.id.clone()),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Run inside external worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(th_ext.thread.worktree_id, Some(ext_wt.id.clone()));
    let _ = fixture.scheduler.wait_for_run(&th_ext.run_id).await;

    // 3. Reject empty, unknown, cross-project, and deleted worktree IDs.
    let empty_err = call_err(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_a.project.id.clone(),
                worktree_id: Some(WorktreeId("   ".to_owned())),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "bad empty worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(empty_err, ErrorCode::InvalidParams);

    let missing_err = call_err(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_a.project.id.clone(),
                worktree_id: Some(WorktreeId("wt_does_not_exist".to_owned())),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "bad missing worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(missing_err, ErrorCode::NotFound);

    let wrong_proj_err = call_err(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_b.project.id.clone(),
                worktree_id: Some(managed.worktree.id.clone()),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "bad cross-project worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(wrong_proj_err, ErrorCode::InvalidParams);

    let disposable: WorktreeCreateResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_CREATE,
        Some(
            serde_json::to_value(WorktreeCreateParams {
                project_id: proj_a.project.id.clone(),
                branch: "feat/to-delete".to_owned(),
                base_ref: Some("HEAD".to_owned()),
                thread_id: None,
            })
            .expect("params"),
        ),
    )
    .await;
    let _: WorktreeRemoveResult = call_ok(
        dispatcher,
        desktop_only::WORKTREE_REMOVE,
        Some(
            serde_json::to_value(WorktreeRemoveParams {
                worktree_id: disposable.worktree.id.clone(),
                force: true,
            })
            .expect("params"),
        ),
    )
    .await;
    let deleted_err = call_err(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj_a.project.id.clone(),
                worktree_id: Some(disposable.worktree.id.clone()),
                instance_id: "mock".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "bad deleted worktree".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(deleted_err, ErrorCode::Conflict);

    fixture.dispatcher.shutdown();
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn desktop_thread_create_and_run_start_forward_normalized_effort_to_policy() {
    let repo_dir = init_temp_git_repo();
    let fixture = build_test_host_fixture().await;
    let dispatcher = &fixture.dispatcher;

    let proj: ProjectAddResult = call_ok(
        dispatcher,
        desktop_only::PROJECT_ADD,
        Some(
            serde_json::to_value(ProjectAddParams {
                root_path: repo_dir.path().to_string_lossy().into_owned(),
                name: Some("Effort Repo".to_owned()),
            })
            .expect("project.add params"),
        ),
    )
    .await;

    // 1. `thread.create` trims `effort` and forwards it into `ExecutionPolicySnapshot.effort`.
    let created: ThreadCreateResult = call_ok(
        dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                project_id: proj.project.id.clone(),
                worktree_id: None,
                instance_id: "mock".to_owned(),
                model_id: Some("mock-opus".to_owned()),
                effort: Some("  xhigh  ".to_owned()),
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: "Initial effort test".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("thread.create params"),
        ),
    )
    .await;
    let create_report = timeout(
        Duration::from_secs(5),
        fixture.scheduler.wait_for_run(&created.run_id),
    )
    .await
    .expect("wait create run")
    .expect("create run report");
    assert_eq!(create_report.status, RunStatus::Completed);
    assert_eq!(create_report.policy.model_id.as_deref(), Some("mock-opus"));
    assert_eq!(create_report.policy.effort.as_deref(), Some("xhigh"));

    // 2. `run.start` forwards explicit `effort` (`"low"`).
    let run_low: RunStartResult = call_ok(
        dispatcher,
        shared::RUN_START,
        Some(
            serde_json::to_value(RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId(Uuid::new_v4().to_string()),
                thread_id: created.thread.id.clone(),
                text: "Follow-up low effort".to_owned(),
                instance_id: Some("mock".to_owned()),
                model_id: Some("mock-sonnet".to_owned()),
                effort: Some("low".to_owned()),
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("run.start low"),
        ),
    )
    .await;
    let low_report = timeout(
        Duration::from_secs(5),
        fixture.scheduler.wait_for_run(&run_low.run_id),
    )
    .await
    .expect("wait low run")
    .expect("low report");
    assert_eq!(low_report.policy.effort.as_deref(), Some("low"));

    // 3. `run.start` normalizes literal `"default"` and whitespace-only effort to `None`.
    for raw_effort in [Some("default".to_owned()), Some("   ".to_owned())] {
        let run_res: RunStartResult = call_ok(
            dispatcher,
            shared::RUN_START,
            Some(
                serde_json::to_value(RunStartParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId(Uuid::new_v4().to_string()),
                    thread_id: created.thread.id.clone(),
                    text: "Follow-up default effort".to_owned(),
                    instance_id: Some("mock".to_owned()),
                    model_id: None,
                    effort: raw_effort,
                    permission_mode: None,
                    plan_mode: None,
                    attachment_ids: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .expect("run.start default"),
            ),
        )
        .await;
        let report = timeout(
            Duration::from_secs(5),
            fixture.scheduler.wait_for_run(&run_res.run_id),
        )
        .await
        .expect("wait default run")
        .expect("default report");
        assert_eq!(report.policy.effort, None);
    }

    fixture.dispatcher.shutdown();
    fixture.transport.shutdown(None).await;
    fixture.scheduler.shutdown().await;
    fixture.storage.shutdown().await.expect("shutdown db");
}
