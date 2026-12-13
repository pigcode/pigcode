//! End-to-end integration tests for M1-12 (`pigcode_host::rpc::mobile`):
//! - Hard role isolation: all 21 Desktop-only methods rejected with `FORBIDDEN`, unknown methods
//!   return `METHOD_NOT_FOUND`, non-mobile peers rejected with `FORBIDDEN`, malformed envelopes
//!   return `INVALID_PARAMS`
//! - Strict Mobile path redaction: `project.list`, `project.changed`, and `thread.draftOptions`
//!   never leak host filesystem `rootPath` / `binaryPath`
//! - `host.status`, `host.statusChanged`, `relay.acknowledge`, `thread.draftOptions`, `thread.list`
//! - `thread.create` & `run.start` `commandId` idempotent replay, `COMMAND_ID_CONFLICT` (same
//!   method + cross-method), `command.receipt`, `THREAD_BUSY`, and `run.interrupt`
//! - Pure `seq` forward/backward/window pagination (`thread.events`) & `thread.update`
//!   (`pinned`, `archived`, `title`, clamped `readSeq`)
//! - ~50ms `thread.delta` coalescing throttle, immediate causal-order flush before terminal /
//!   approval / kind-switch / `thread.unsubscribe` events, and per-thread subscription isolation
//! - Complete interactive loop: `run.start -> request.details -> run.respondApproval /
//!   run.answerQuestion -> completed`
//! - Real `snow` Noise IK `run_responder_session` + `ReadySessionHandler` wire integration
//!   guaranteeing 100% standard JSON-RPC 2.0 frames in `ready` state.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use futures_util::{SinkExt, StreamExt};
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, ApprovalRequest, ApprovalResolution,
    BoxFuture, CreateSessionRequest, QuestionRequest, QuestionResolution, RunEventSink,
    RunScheduler, SameThreadPolicy, SchedulerConfig, SendTurnRequest, TurnOutcome,
};
use pigcode_host::capabilities::CapabilitySecretStore;
use pigcode_host::crypto::{AgentSecretStore, MasterKey};
use pigcode_host::git::CheckpointEngine;
use pigcode_host::rpc::mobile::{
    AgentInstanceConfig, MobileRpcConfig, MobileRpcDispatcher, NOTIFICATION_HOST_STATUS_CHANGED,
};
use pigcode_host::rpc::{InstanceSyncConfig, load_mobile_agent_instances};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::{NewProject, NewThread, NewThreadEvent, StorageHandle};
use pigcode_host::transport::{
    AuthenticatedPeer, BinarySessionLink, DeviceStore, LanServerConfig, PairingManager,
    RelayConnectOptions, SessionContext, SessionWireOut, run_responder_session,
};
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::domain::{
    AgentModelOption, ApprovalDecision, ApprovalPayload, CommandId, DeltaKind, DeviceId,
    DevicePlatform, DeviceRole, HostEvent, PendingRequestKind, PermissionMode, ProjectId,
    ProjectSummary, QuestionAnswer, QuestionItem, QuestionOption, RequestActionState, RequestId,
    RunId, RunStatus, ThreadEventPayload, ThreadId, ThreadStatus,
};
use pigcode_protocol::framing::{FrameReassembler, encode_json_for_role};
use pigcode_protocol::methods::{
    AttachmentReadResult, AttachmentUploadResult, CommandReceiptResult, DESKTOP_ONLY_METHODS,
    DevicesListResult, HostStatusResult, ProjectListResult, PushRegisterResult,
    PushUnregisterResult, RelayAcknowledgeResult, RequestDetailsResult, RunAnswerQuestionResult,
    RunInterruptResult, RunRespondApprovalResult, RunStartResult, TerminalCloseResult,
    TerminalExitNotification, TerminalOpenResult, TerminalOutputNotification, TerminalResizeResult,
    TerminalWriteResult, ThreadCreateResult, ThreadDeltaParams, ThreadDraftOptionsResult,
    ThreadEventsResult, ThreadListResult, ThreadSubscribeResult, ThreadUnsubscribeResult,
    ThreadUpdateResult, desktop_only, notifications, shared,
};
use pigcode_protocol::noise::{NoiseHandshake, StaticKeypair};
use pigcode_protocol::pairing::{HandshakeControlFrame, NoiseMsg0Payload, TransportChannel};
use pigcode_protocol::relay::{
    RELAY_PROTOCOL_VERSION, RelayApnsEnvironment, RelayApnsExtension, RelayControlFrame,
    RelayExtensions, RelayProbeStatus, RelayPushStatus, RelayResultStatus,
};
use pigcode_protocol::rpc::{
    ErrorCode, JSONRPC_VERSION, RpcFailure, RpcMessage, RpcNotification, RpcRequest, RpcSuccess,
};
use pigcode_protocol::{
    DESKTOP_MAX_IMAGE_BYTES, MOBILE_MAX_IMAGE_BYTES, PROTOCOL_VERSION, ThreadEvent,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Shared Configurable MockAdapter & Test Harness
// ---------------------------------------------------------------------------

type TurnBehaviorFn = Arc<
    dyn Fn(
            SendTurnRequest,
            Arc<dyn RunEventSink>,
        ) -> BoxFuture<'static, Result<TurnOutcome, AgentError>>
        + Send
        + Sync,
>;

struct MockAdapter {
    id: String,
    display_name: String,
    models: Vec<AgentModelOption>,
    send_fn: TurnBehaviorFn,
    start_count: Arc<AtomicUsize>,
    interrupted_runs: Arc<Mutex<Vec<RunId>>>,
}

impl MockAdapter {
    fn new(id: impl Into<String>, send_fn: TurnBehaviorFn) -> Self {
        let id = id.into();
        Self {
            display_name: format!("Mock {id}"),
            id,
            models: vec![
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
            ],
            send_fn,
            start_count: Arc::new(AtomicUsize::new(0)),
            interrupted_runs: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl AgentAdapter for MockAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            tool_calls: true,
            subagents: true,
            plan_mode: true,
            tool_approvals: true,
            session_grants: true,
            interactive_questions: true,
            graceful_interrupt: true,
            session_resume: true,
            session_fork: false,
            model_selection: true,
            effort_levels: true,
            mcp_http: true,
        }
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                version: Some("2.1.332".to_owned()),
                binary_path: Some(PathBuf::from("/Users/secret-owner/.local/bin/claude")),
                auth: None,
                reason: None,
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        let models = self.models.clone();
        Box::pin(async move { Ok(models) })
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
                session_id: format!("sess_{}", Uuid::new_v4().simple()),
                native_session_id: request
                    .resume_native_session_id
                    .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                live_only: false,
            })
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        self.start_count.fetch_add(1, Ordering::AcqRel);
        (self.send_fn)(request, sink)
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        let interrupted = Arc::clone(&self.interrupted_runs);
        let rid = run_id.clone();
        Box::pin(async move {
            interrupted.lock().expect("lock").push(rid);
            Ok(())
        })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

struct MobileTestEnv {
    _tmp: TempDir,
    storage: StorageHandle,
    scheduler: RunScheduler,
    device_store: Arc<DeviceStore>,
    dispatcher: MobileRpcDispatcher,
    mobile_peer: AuthenticatedPeer,
    mobile_keypair: StaticKeypair,
    workspace_dir: PathBuf,
}

impl MobileTestEnv {
    async fn new(
        adapter: Arc<MockAdapter>,
        scheduler_cfg_override: Option<SchedulerConfig>,
        rpc_cfg_override: Option<MobileRpcConfig>,
    ) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let profile_dir = tmp.path().join("profile");
        let workspace_dir = tmp.path().join("workspace");
        std::fs::create_dir_all(&profile_dir).expect("create profile_dir");
        std::fs::create_dir_all(&workspace_dir).expect("create workspace_dir");

        let db_path = profile_dir.join("pigcode.db");
        let storage = StorageHandle::open(&db_path).expect("open sqlite storage");

        let settings_store = SettingsStore::in_profile_dir(&profile_dir);
        let master_key = MasterKey::from_bytes([0x42; 32]);
        let device_store = Arc::new(
            DeviceStore::load_or_init(settings_store, master_key, "Studio MacBook")
                .expect("init device store"),
        );

        let mobile_keypair = StaticKeypair::generate().expect("generate mobile keypair");
        let device_summary = device_store
            .upsert_paired_device(
                mobile_keypair.public,
                "iPhone 16 Pro".to_owned(),
                DeviceRole::Mobile,
                DevicePlatform::Ios,
                Some("rev-initial".to_owned()),
            )
            .expect("register paired mobile device");

        let registry = AgentRegistry::new();
        registry.register(adapter);

        let mut sched_cfg = scheduler_cfg_override.unwrap_or_default();
        sched_cfg.host_id = device_store.host_id();
        sched_cfg.enable_checkpoints_by_default = false;
        let checkpoints = CheckpointEngine::default();
        let scheduler = RunScheduler::new(storage.clone(), checkpoints, registry, sched_cfg);

        let rpc_cfg = rpc_cfg_override.unwrap_or_default();
        let dispatcher = MobileRpcDispatcher::new(
            storage.clone(),
            scheduler.clone(),
            Arc::clone(&device_store),
            rpc_cfg,
        );

        let mobile_peer = AuthenticatedPeer {
            connection_id: Uuid::new_v4(),
            device_id: device_summary.device_id,
            device_name: "iPhone 16 Pro".to_owned(),
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Ios,
            channel: TransportChannel::Relay,
            protocol_version: PROTOCOL_VERSION,
            capabilities: vec!["status".to_owned()],
        };

        Self {
            _tmp: tmp,
            storage,
            scheduler,
            device_store,
            dispatcher,
            mobile_peer,
            mobile_keypair,
            workspace_dir,
        }
    }

    async fn seed_project(&self, name: &str, root_path: &str) -> ProjectSummary {
        self.storage
            .create_project(NewProject {
                id: None,
                root_path: root_path.to_owned(),
                name: name.to_owned(),
                created_at: None,
            })
            .await
            .expect("seed project")
    }

    async fn seed_thread(&self, project_id: &ProjectId, title: &str, agent_id: &str) -> ThreadId {
        self.storage
            .create_thread(NewThread {
                id: None,
                project_id: project_id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: title.to_owned(),
                default_agent_id: agent_id.to_owned(),
                default_instance_id: Some(agent_id.to_owned()),
                permission_mode: PermissionMode::FullAccess,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("seed thread")
            .id
    }

    async fn call_raw(&self, method: &str, params: Option<Value>) -> RpcMessage {
        let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, params);
        self.dispatcher.dispatch(&self.mobile_peer, req).await
    }

    async fn call_ok<T: DeserializeOwned>(&self, method: &str, params: Option<Value>) -> T {
        let msg = self.call_raw(method, params).await;
        match msg {
            RpcMessage::Success(ok) => {
                ok.validate().expect("valid RpcSuccess envelope");
                assert_eq!(ok.jsonrpc, JSONRPC_VERSION);
                serde_json::from_value(ok.result).expect("deserialize typed RPC result")
            }
            RpcMessage::Failure(fail) => {
                panic!("expected RpcSuccess for `{method}`, got failure: {fail:?}")
            }
            other => panic!("unexpected RPC reply envelope for `{method}`: {other:?}"),
        }
    }

    async fn call_err(&self, method: &str, params: Option<Value>) -> RpcFailure {
        let msg = self.call_raw(method, params).await;
        match msg {
            RpcMessage::Failure(fail) => {
                fail.validate().expect("valid RpcFailure envelope");
                assert_eq!(fail.jsonrpc, JSONRPC_VERSION);
                fail
            }
            other => panic!("expected RpcFailure for `{method}`, got: {other:?}"),
        }
    }

    async fn shutdown(self) {
        self.dispatcher.shutdown().await;
        self.scheduler.shutdown().await;
        self.storage.shutdown().await.expect("shutdown storage");
    }
}

fn simple_echo_adapter() -> Arc<MockAdapter> {
    Arc::new(MockAdapter::new(
        "claude",
        Arc::new(|req, sink| {
            Box::pin(async move {
                sink.emit(AgentEvent::MessageAssistant {
                    text: format!("echo: {}", req.prompt),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(TurnOutcome {
                    native_session_id: Some("native_echo".to_owned()),
                    final_text: None,
                    stop_reason: Some("end_turn".to_owned()),
                    dispose_after_turn: false,
                    usage: None,
                })
            })
        }),
    ))
}

async fn recv_notification_timeout(
    rx: &mut mpsc::Receiver<RpcNotification>,
    wait: Duration,
) -> Option<RpcNotification> {
    match timeout(wait, rx.recv()).await {
        Ok(Some(notif)) => {
            notif.validate().expect("valid RpcNotification envelope");
            assert_eq!(notif.jsonrpc, JSONRPC_VERSION);
            Some(notif)
        }
        Ok(None) | Err(_) => None,
    }
}

// ---------------------------------------------------------------------------
// Test 1: Strict Role Isolation — All Desktop-Only Methods -> FORBIDDEN
// ---------------------------------------------------------------------------

#[tokio::test]
async fn all_desktop_only_methods_hard_rejected_with_forbidden() {
    assert_eq!(
        DESKTOP_ONLY_METHODS.len(),
        80,
        "protocol must define exactly 80 desktop-only methods"
    );

    let env = MobileTestEnv::new(simple_echo_adapter(), None, None).await;

    for method in DESKTOP_ONLY_METHODS {
        // Without params — authorization must reject BEFORE param parsing.
        let fail_no_params = env.call_err(method, None).await;
        assert_eq!(
            fail_no_params.error.code,
            ErrorCode::Forbidden,
            "desktop-only method `{method}` without params must return FORBIDDEN"
        );
        assert!(
            !fail_no_params.error.retryable,
            "FORBIDDEN error for `{method}` must not be retryable"
        );
        let wire_json = serde_json::to_string(&fail_no_params).expect("serialize failure");
        assert!(wire_json.contains("\"code\":\"FORBIDDEN\""));

        // With object params — still FORBIDDEN.
        let fail_with_params = env
            .call_err(method, Some(json!({ "rootPath": "/etc/passwd" })))
            .await;
        assert_eq!(
            fail_with_params.error.code,
            ErrorCode::Forbidden,
            "desktop-only method `{method}` with params must return FORBIDDEN"
        );
    }

    // Unknown and M2+ reserved methods must return METHOD_NOT_FOUND.
    for unknown in [
        "unknown.method",
        "workbench.open",
        "push.apns.register",
        "host.stop",
    ] {
        let fail = env.call_err(unknown, None).await;
        assert_eq!(
            fail.error.code,
            ErrorCode::MethodNotFound,
            "unknown method `{unknown}` must return METHOD_NOT_FOUND"
        );
    }

    // Non-mobile peer reaching MobileRpcDispatcher must also be rejected with FORBIDDEN.
    let mut desktop_peer = env.mobile_peer.clone();
    desktop_peer.role = DeviceRole::Desktop;
    desktop_peer.platform = DevicePlatform::Macos;
    let resp = env
        .dispatcher
        .dispatch(
            &desktop_peer,
            RpcRequest::new("d-1", shared::HOST_STATUS, None),
        )
        .await;
    match resp {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!("expected FORBIDDEN for desktop peer on mobile dispatcher, got {other:?}"),
    }

    // Malformed envelope validation.
    let bad_req = RpcRequest {
        jsonrpc: "1.0".to_owned(),
        id: "bad-1".to_owned(),
        method: shared::HOST_STATUS.to_owned(),
        params: None,
    };
    match env.dispatcher.dispatch(&env.mobile_peer, bad_req).await {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::InvalidParams),
        other => panic!("expected INVALID_PARAMS for jsonrpc 1.0, got {other:?}"),
    }

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 2: Zero Host Path Leakage in `project.list`, `project.changed`, `thread.draftOptions`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn project_list_notifications_and_draft_options_zero_host_path_leak() {
    let launch = AgentLaunchConfig {
        instance_id: Some("claude-work".to_owned()),
        binary_path: Some(PathBuf::from("/Users/secret-owner/.bun/bin/claude")),
        api_key: Some("sk-ant-super-secret".to_owned()),
        ..AgentLaunchConfig::default()
    };

    let rpc_cfg = MobileRpcConfig {
        runtime_name: "headless".to_owned(),
        instances: vec![AgentInstanceConfig {
            enabled: true,
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            id: "claude-work".to_owned(),
            agent_id: "claude".to_owned(),
            display_name: Some("Claude Work".to_owned()),
            default_model_id: Some("mock-sonnet".to_owned()),
            accent_color: Some("#0F766E".to_owned()),
            preset_id: Some("claude".to_owned()),
            auth_state: None,
            launch_config: launch,
        }],
        default_instance_id: Some("claude-work".to_owned()),
        ..MobileRpcConfig::default()
    };

    let env = MobileTestEnv::new(simple_echo_adapter(), None, Some(rpc_cfg)).await;

    let secret_paths = [
        "/Users/secret-owner/private/alpha-repo",
        "/srv/internal-nas/beta-repo",
        "/opt/hidden/gamma-repo",
    ];
    let p1 = env.seed_project("Alpha", secret_paths[0]).await;
    let _p2 = env.seed_project("Beta", secret_paths[1]).await;
    let _p3 = env.seed_project("Gamma", secret_paths[2]).await;

    // Page 1 (`limit: 2`).
    let raw_page1 = env
        .call_raw(shared::PROJECT_LIST, Some(json!({ "limit": 2 })))
        .await;
    let page1_json = serde_json::to_string(&raw_page1).expect("serialize page1");
    assert!(
        !page1_json.contains("rootPath"),
        "project.list response must never contain rootPath key: {page1_json}"
    );
    for secret in secret_paths {
        assert!(
            !page1_json.contains(secret),
            "project.list leaked host path `{secret}`"
        );
    }
    let page1: ProjectListResult = match raw_page1 {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("parse page1"),
        other => panic!("expected RpcSuccess, got {other:?}"),
    };
    assert_eq!(page1.projects.len(), 2);
    assert!(page1.next_cursor.is_some());
    for proj in &page1.projects {
        assert_eq!(proj.root_path, None);
    }

    // Page 2 using cursor.
    let raw_page2 = env
        .call_raw(
            shared::PROJECT_LIST,
            Some(json!({ "cursor": page1.next_cursor, "limit": 2 })),
        )
        .await;
    let page2_json = serde_json::to_string(&raw_page2).expect("serialize page2");
    assert!(!page2_json.contains("rootPath"));
    let page2: ProjectListResult = match raw_page2 {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("parse page2"),
        other => panic!("expected RpcSuccess, got {other:?}"),
    };
    assert_eq!(page2.projects.len(), 1);
    assert_eq!(page2.next_cursor, None);
    assert_eq!(page2.projects[0].root_path, None);

    // `project.changed` notification must also strip `rootPath`.
    let mut rx = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 32)
        .await;
    env.dispatcher.publish_event(HostEvent::ProjectChanged {
        project: p1.clone(),
        removed: false,
    });
    let notif = recv_notification_timeout(&mut rx, Duration::from_secs(1))
        .await
        .expect("project.changed notification");
    assert_eq!(notif.method, notifications::PROJECT_CHANGED);
    let notif_json = serde_json::to_string(&notif).expect("serialize project.changed");
    assert!(
        !notif_json.contains("rootPath"),
        "project.changed notification leaked rootPath: {notif_json}"
    );
    assert!(!notif_json.contains("secret-owner"));

    // `thread.draftOptions` must never leak `binaryPath` or `apiKey`.
    let raw_draft = env.call_raw(shared::THREAD_DRAFT_OPTIONS, None).await;
    let draft_json = serde_json::to_string(&raw_draft).expect("serialize draftOptions");
    assert!(!draft_json.contains("binaryPath"));
    assert!(!draft_json.contains("secret-owner"));
    assert!(!draft_json.contains("sk-ant-"));
    let draft: ThreadDraftOptionsResult = match raw_draft {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("parse draftOptions"),
        other => panic!("expected RpcSuccess, got {other:?}"),
    };
    assert_eq!(draft.default_instance_id.as_deref(), Some("claude-work"));
    assert_eq!(draft.instances.len(), 1);
    assert!(draft.instances[0].available);
    assert_eq!(draft.instances[0].models.len(), 2);
    assert_eq!(
        draft.instances[0].default_model_id.as_deref(),
        Some("mock-sonnet")
    );

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 3: `host.status`, `host.statusChanged`, and `relay.acknowledge`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn host_status_notifications_and_relay_acknowledge() {
    let env = MobileTestEnv::new(simple_echo_adapter(), None, None).await;

    let status: HostStatusResult = env.call_ok(shared::HOST_STATUS, None).await;
    assert_eq!(status.host_id, env.device_store.host_id());
    assert_eq!(status.host_name, "Studio MacBook");
    assert_eq!(status.device_id, Some(env.mobile_peer.device_id.clone()));
    assert_eq!(status.runtime, "headless");
    assert_eq!(status.protocol_version, PROTOCOL_VERSION);
    assert_eq!(status.active_runs, 0);
    assert_eq!(status.pending_requests, 0);

    // `host.statusChanged` push when host metadata updates.
    let mut rx = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 16)
        .await;
    env.device_store
        .set_host_name("Build Mac Studio")
        .expect("rename host");
    env.dispatcher.notify_host_status_changed().await;
    let status_notif = recv_notification_timeout(&mut rx, Duration::from_secs(1))
        .await
        .expect("host.statusChanged notification");
    assert_eq!(status_notif.method, NOTIFICATION_HOST_STATUS_CHANGED);
    let pushed_status: HostStatusResult =
        serde_json::from_value(status_notif.params).expect("parse pushed status");
    assert_eq!(pushed_status.host_name, "Build Mac Studio");
    assert_eq!(
        pushed_status.device_id,
        Some(env.mobile_peer.device_id.clone())
    );

    // `relay.acknowledge` persists relay revision on the paired mobile device.
    let ack: RelayAcknowledgeResult = env
        .call_ok(
            shared::RELAY_ACKNOWLEDGE,
            Some(json!({ "relayRevision": "rev-2026-11-30" })),
        )
        .await;
    assert!(ack.acknowledged);
    assert_eq!(ack.relay_revision, "rev-2026-11-30");
    let stored = env
        .device_store
        .get_device(&env.mobile_peer.device_id)
        .expect("device exists");
    assert_eq!(stored.relay_revision.as_deref(), Some("rev-2026-11-30"));

    // Empty relayRevision -> INVALID_PARAMS.
    let bad_ack = env
        .call_err(
            shared::RELAY_ACKNOWLEDGE,
            Some(json!({ "relayRevision": "   " })),
        )
        .await;
    assert_eq!(bad_ack.error.code, ErrorCode::InvalidParams);

    // Revoked device calling `relay.acknowledge` -> DEVICE_REVOKED.
    assert!(
        env.device_store
            .revoke_device(&env.mobile_peer.device_id)
            .expect("revoke device")
    );
    let revoked_ack = env
        .call_err(
            shared::RELAY_ACKNOWLEDGE,
            Some(json!({ "relayRevision": "rev-after-revoke" })),
        )
        .await;
    assert_eq!(revoked_ack.error.code, ErrorCode::DeviceRevoked);

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 4: Pure `seq` Pagination, `thread.update` (`readSeq`/title/pin/archive) & `thread.create`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn pure_seq_pagination_read_seq_update_and_thread_create_idempotency() {
    let adapter = simple_echo_adapter();
    let env = MobileTestEnv::new(Arc::clone(&adapter), None, None).await;
    let project = env
        .seed_project("Pigcode", &env.workspace_dir.to_string_lossy())
        .await;

    let mut rx = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 64)
        .await;

    // 1. `thread.create` with `commandId` idempotency and conflict detection.
    let create_cmd_id = CommandId("cmd-create-001".to_owned());
    let created: ThreadCreateResult = env
        .call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": create_cmd_id,
                "projectId": project.id,
                "instanceId": "claude",
                "modelId": "mock-sonnet",
                "permissionMode": "auto-accept-edits",
                "planMode": true,
                "text": "Implement mobile RPC dispatcher\nwith full tests"
            })),
        )
        .await;
    assert_eq!(created.receipt.command_id, create_cmd_id);
    assert_eq!(created.thread.title, "Implement mobile RPC dispatcher");
    assert_eq!(
        created.thread.permission_mode,
        PermissionMode::AutoAcceptEdits
    );
    assert!(created.thread.plan_mode);

    let report = env
        .scheduler
        .wait_for_run(&created.run_id)
        .await
        .expect("initial run report");
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(adapter.start_count.load(Ordering::Acquire), 1);

    // Replaying `thread.create` with identical params returns identical threadId & runId without re-running.
    let replayed: ThreadCreateResult = env
        .call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "text": "Implement mobile RPC dispatcher\nwith full tests",
                "planMode": true,
                "permissionMode": "auto-accept-edits",
                "modelId": "mock-sonnet",
                "instanceId": "claude",
                "projectId": project.id,
                "commandId": create_cmd_id
            })),
        )
        .await;
    assert_eq!(replayed.thread.id, created.thread.id);
    assert_eq!(replayed.run_id, created.run_id);
    assert_eq!(replayed.receipt, created.receipt);
    assert_eq!(adapter.start_count.load(Ordering::Acquire), 1);

    // Reusing the same `commandId` with altered params returns `COMMAND_ID_CONFLICT`.
    let conflict = env
        .call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": create_cmd_id,
                "projectId": project.id,
                "instanceId": "claude",
                "modelId": "mock-sonnet",
                "permissionMode": "auto-accept-edits",
                "planMode": false,
                "text": "Different prompt"
            })),
        )
        .await;
    assert_eq!(conflict.error.code, ErrorCode::CommandIdConflict);

    let changed_skills = env
        .call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": create_cmd_id,
                "projectId": project.id,
                "instanceId": "claude",
                "modelId": "mock-sonnet",
                "permissionMode": "auto-accept-edits",
                "planMode": true,
                "text": "Implement mobile RPC dispatcher\nwith full tests",
                "skillRefs": [{"id": "review", "name": "Review"}]
            })),
        )
        .await;
    assert_eq!(changed_skills.error.code, ErrorCode::CommandIdConflict);

    // 2. Seed a clean thread with 10 sequential timeline events for pure `seq` pagination checks.
    let paged_thread_id = env
        .seed_thread(&project.id, "Pagination thread", "claude")
        .await;
    let mut expected_seqs = Vec::new();
    for idx in 1..=10u32 {
        let ev = env
            .storage
            .append_event(NewThreadEvent::new(
                paged_thread_id.clone(),
                None,
                ThreadEventPayload::Notice {
                    key: Some(format!("step.{idx}")),
                    message: format!("event-{idx}"),
                    level: None,
                },
            ))
            .await
            .expect("append notice event");
        expected_seqs.push(ev.seq);
    }
    let latest_seq = *expected_seqs.last().expect("latest seq");

    // Initial tail (`limit: 3`): newest 3 events in ascending seq order.
    let tail: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({ "threadId": paged_thread_id, "limit": 3 })),
        )
        .await;
    assert_eq!(tail.latest_seq, latest_seq);
    assert!(tail.has_more);
    assert_eq!(
        tail.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[7..10]
    );

    // Backward scroll (`beforeSeq`): walk back in pages of 4 until oldest event.
    let back1: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({
                "threadId": paged_thread_id,
                "beforeSeq": tail.events[0].seq,
                "limit": 4
            })),
        )
        .await;
    assert!(back1.has_more);
    assert_eq!(
        back1.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[3..7]
    );

    let back2: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({
                "threadId": paged_thread_id,
                "beforeSeq": back1.events[0].seq,
                "limit": 4
            })),
        )
        .await;
    assert!(!back2.has_more);
    assert_eq!(
        back2.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[0..3]
    );

    // Forward catch-up (`afterSeq`).
    let fwd1: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({
                "threadId": paged_thread_id,
                "afterSeq": expected_seqs[3],
                "limit": 3
            })),
        )
        .await;
    assert!(fwd1.has_more);
    assert_eq!(
        fwd1.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[4..7]
    );

    let fwd2: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({
                "threadId": paged_thread_id,
                "afterSeq": expected_seqs[6],
                "limit": 10
            })),
        )
        .await;
    assert!(!fwd2.has_more);
    assert_eq!(
        fwd2.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[7..10]
    );

    // Bounded window (`afterSeq < seq < beforeSeq`).
    let window: ThreadEventsResult = env
        .call_ok(
            shared::THREAD_EVENTS,
            Some(json!({
                "threadId": paged_thread_id,
                "afterSeq": expected_seqs[1],
                "beforeSeq": expected_seqs[5],
                "limit": 10
            })),
        )
        .await;
    assert!(!window.has_more);
    assert_eq!(
        window.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[2..5]
    );

    // 3. `thread.update` (title, pinned, archived, readSeq + clamping).
    let partial_read_seq = expected_seqs[6];
    let updated: ThreadUpdateResult = env
        .call_ok(
            shared::THREAD_UPDATE,
            Some(json!({
                "threadId": paged_thread_id,
                "title": "Updated from mobile",
                "pinned": true,
                "archived": true,
                "readSeq": partial_read_seq
            })),
        )
        .await;
    assert_eq!(updated.thread.title, "Updated from mobile");
    assert!(updated.thread.pinned);
    assert!(updated.thread.archived);
    assert_eq!(updated.thread.read_seq, partial_read_seq);
    assert_eq!(updated.thread.latest_seq, latest_seq);
    assert!(updated.thread.unread);

    // Clamp `readSeq` above `latestSeq` and unarchive.
    let fully_read: ThreadUpdateResult = env
        .call_ok(
            shared::THREAD_UPDATE,
            Some(json!({
                "threadId": paged_thread_id,
                "archived": false,
                "readSeq": latest_seq + 500
            })),
        )
        .await;
    assert!(!fully_read.thread.archived);
    assert_eq!(fully_read.thread.read_seq, latest_seq);
    assert!(!fully_read.thread.unread);

    // Verify `thread.changed` notifications were broadcast.
    let mut saw_updated_title = false;
    while let Some(notif) = recv_notification_timeout(&mut rx, Duration::from_millis(80)).await {
        if notif.method == notifications::THREAD_CHANGED
            && notif.params["thread"]["id"] == paged_thread_id.0
            && notif.params["thread"]["title"] == "Updated from mobile"
        {
            saw_updated_title = true;
            break;
        }
    }
    assert!(
        saw_updated_title,
        "expected thread.changed notification reflecting thread.update"
    );

    // `thread.list` returns both threads cleanly (pinned thread first).
    let list: ThreadListResult = env
        .call_ok(
            shared::THREAD_LIST,
            Some(json!({ "projectId": project.id, "includeArchived": false })),
        )
        .await;
    assert_eq!(list.threads.len(), 2);
    assert_eq!(list.threads[0].id, paged_thread_id);
    assert!(list.threads[0].pinned);

    // `thread.subscribe` with `afterSeq` returns only strictly newer events.
    let sub_catchup: ThreadSubscribeResult = env
        .call_ok(
            shared::THREAD_SUBSCRIBE,
            Some(json!({
                "threadId": paged_thread_id,
                "afterSeq": expected_seqs[7],
                "limit": 10
            })),
        )
        .await;
    assert_eq!(sub_catchup.latest_seq, latest_seq);
    assert!(!sub_catchup.has_more);
    assert_eq!(
        sub_catchup.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        expected_seqs[8..10]
    );
    assert!(sub_catchup.active_run.is_none());

    // Error coverage for missing entities and unavailable agent instances.
    assert_eq!(
        env.call_err(
            shared::THREAD_EVENTS,
            Some(json!({ "threadId": "th_missing" }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::THREAD_SUBSCRIBE,
            Some(json!({ "threadId": "th_missing" }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::THREAD_UPDATE,
            Some(json!({ "threadId": "th_missing", "pinned": true }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-missing-proj",
                "projectId": "proj_missing",
                "instanceId": "claude",
                "permissionMode": "full-access",
                "text": "hello"
            }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-bad-agent",
                "projectId": project.id,
                "instanceId": "nonexistent-agent",
                "permissionMode": "full-access",
                "text": "hello"
            }))
        )
        .await
        .error
        .code,
        ErrorCode::AgentUnavailable
    );
    assert_eq!(
        env.call_err(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-missing-thread",
                "threadId": "th_missing",
                "text": "hello"
            }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::RUN_INTERRUPT,
            Some(json!({ "threadId": "th_missing" }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    let missing_req: RequestDetailsResult = env
        .call_ok(
            shared::REQUEST_DETAILS,
            Some(json!({ "requestId": "req_missing" })),
        )
        .await;
    assert!(missing_req.request.is_none());
    assert_eq!(
        env.call_err(
            shared::RUN_RESPOND_APPROVAL,
            Some(json!({ "requestId": "req_missing", "decision": "deny" }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        env.call_err(
            shared::RUN_ANSWER_QUESTION,
            Some(json!({
                "requestId": "req_missing",
                "answers": [{ "questionId": "q1", "selected": ["A"] }]
            }))
        )
        .await
        .error
        .code,
        ErrorCode::NotFound
    );

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 5: `run.start` Idempotency, `COMMAND_ID_CONFLICT`, `command.receipt`, `THREAD_BUSY`, `run.interrupt`
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_start_idempotency_conflict_receipt_busy_and_interrupt() {
    let entered_turn = Arc::new(Notify::new());
    let release_turn = Arc::new(Notify::new());

    let entered_clone = Arc::clone(&entered_turn);
    let release_clone = Arc::clone(&release_turn);
    let adapter = Arc::new(MockAdapter::new(
        "claude",
        Arc::new(move |req, sink| {
            let entered = Arc::clone(&entered_clone);
            let release = Arc::clone(&release_clone);
            Box::pin(async move {
                entered.notify_waiters();
                if req.prompt == "quick-turn" {
                    sink.emit(AgentEvent::MessageAssistant {
                        text: "quick done".to_owned(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    return Ok(TurnOutcome {
                        native_session_id: Some("native_quick".to_owned()),
                        final_text: None,
                        stop_reason: Some("end_turn".to_owned()),
                        dispose_after_turn: false,
                        usage: None,
                    });
                }

                tokio::select! {
                    () = req.cancel.cancelled() => {
                        Err(AgentError::Interrupted {
                            reason: "user-interrupted".to_owned(),
                        })
                    }
                    () = release.notified() => {
                        Ok(TurnOutcome {
                            native_session_id: Some("native_slow".to_owned()),
                            final_text: Some("slow done".to_owned()),
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    }
                }
            })
        }),
    ));

    let sched_cfg = SchedulerConfig {
        same_thread_policy: SameThreadPolicy::RejectBusy,
        ..SchedulerConfig::default()
    };
    let env = MobileTestEnv::new(Arc::clone(&adapter), Some(sched_cfg), None).await;
    let project = env
        .seed_project("Pigcode", &env.workspace_dir.to_string_lossy())
        .await;
    let thread_id = env.seed_thread(&project.id, "Runs thread", "claude").await;

    // 1. Concurrent identical `run.start` calls with the same `commandId` serialize and only run ONCE.
    let cmd_id = CommandId("cmd-run-001".to_owned());
    let (started, concurrent_replay): (RunStartResult, RunStartResult) = tokio::join!(
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": cmd_id,
                "threadId": thread_id,
                "text": "quick-turn",
                "permissionMode": "auto"
            })),
        ),
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "permissionMode": "auto",
                "text": "quick-turn",
                "threadId": thread_id,
                "commandId": cmd_id
            })),
        )
    );
    assert_eq!(started.receipt.command_id, cmd_id);
    assert_eq!(concurrent_replay.run_id, started.run_id);
    assert_eq!(concurrent_replay.receipt, started.receipt);

    let report = env
        .scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("quick run completed");
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(adapter.start_count.load(Ordering::Acquire), 1);

    // Identical retry -> replays same runId & receipt without launching a new run.
    let replayed: RunStartResult = env
        .call_ok(
            shared::RUN_START,
            Some(json!({
                "permissionMode": "auto",
                "text": "quick-turn",
                "threadId": thread_id,
                "commandId": cmd_id
            })),
        )
        .await;
    assert_eq!(replayed.run_id, started.run_id);
    assert_eq!(replayed.receipt, started.receipt);
    assert_eq!(replayed.status, RunStatus::Completed);
    assert_eq!(adapter.start_count.load(Ordering::Acquire), 1);

    // Same `commandId`, different `text` -> `COMMAND_ID_CONFLICT`.
    let text_conflict = env
        .call_err(
            shared::RUN_START,
            Some(json!({
                "commandId": cmd_id,
                "threadId": thread_id,
                "text": "different-prompt",
                "permissionMode": "auto"
            })),
        )
        .await;
    assert_eq!(text_conflict.error.code, ErrorCode::CommandIdConflict);

    let changed_skills = env
        .call_err(
            shared::RUN_START,
            Some(json!({
                "commandId": cmd_id,
                "threadId": thread_id,
                "text": "quick-turn",
                "permissionMode": "auto",
                "skillRefs": [{"id": "review", "name": "Review"}]
            })),
        )
        .await;
    assert_eq!(changed_skills.error.code, ErrorCode::CommandIdConflict);

    // Cross-method reuse of `cmd_id` on `thread.create` -> `COMMAND_ID_CONFLICT`.
    let cross_method_conflict = env
        .call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": cmd_id,
                "projectId": project.id,
                "instanceId": "claude",
                "permissionMode": "auto",
                "text": "quick-turn"
            })),
        )
        .await;
    assert_eq!(
        cross_method_conflict.error.code,
        ErrorCode::CommandIdConflict
    );

    // `command.receipt` lookup (existing and missing).
    let receipt_found: CommandReceiptResult = env
        .call_ok(
            shared::COMMAND_RECEIPT,
            Some(json!({ "commandId": cmd_id })),
        )
        .await;
    assert_eq!(receipt_found.receipt, Some(started.receipt));

    let receipt_missing: CommandReceiptResult = env
        .call_ok(
            shared::COMMAND_RECEIPT,
            Some(json!({ "commandId": "cmd-does-not-exist" })),
        )
        .await;
    assert_eq!(receipt_missing.receipt, None);

    // 2. Blocking run -> `THREAD_BUSY` on concurrent submission + `run.interrupt` cancellation.
    let slow_started: RunStartResult = env
        .call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-run-slow",
                "threadId": thread_id,
                "text": "blocking-turn"
            })),
        )
        .await;
    timeout(Duration::from_secs(2), entered_turn.notified())
        .await
        .expect("slow run entered adapter");

    // `thread.subscribe` reports `activeRun`.
    let sub: ThreadSubscribeResult = env
        .call_ok(
            shared::THREAD_SUBSCRIBE,
            Some(json!({ "threadId": thread_id })),
        )
        .await;
    let active = sub.active_run.expect("activeRun must be populated");
    assert_eq!(active.id, slow_started.run_id);

    // Concurrent `run.start` on busy thread fails with `THREAD_BUSY` carrying `activeRunId` detail.
    let busy_err = env
        .call_err(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-run-busy",
                "threadId": thread_id,
                "text": "second-concurrent-turn"
            })),
        )
        .await;
    assert_eq!(busy_err.error.code, ErrorCode::ThreadBusy);
    assert!(busy_err.error.retryable);
    assert_eq!(
        busy_err
            .error
            .details
            .as_ref()
            .and_then(|d| d.get("activeRunId")),
        Some(&json!(slow_started.run_id.0))
    );

    // `run.interrupt` interrupts the active run cleanly.
    let interrupted: RunInterruptResult = env
        .call_ok(
            shared::RUN_INTERRUPT,
            Some(json!({
                "threadId": thread_id,
                "runId": slow_started.run_id
            })),
        )
        .await;
    assert!(interrupted.interrupted);
    assert_eq!(interrupted.run_id, Some(slow_started.run_id.clone()));

    let slow_report = env
        .scheduler
        .wait_for_run(&slow_started.run_id)
        .await
        .expect("interrupted run report");
    assert_eq!(slow_report.status, RunStatus::Interrupted);

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 6: ~50ms `thread.delta` Coalescing Throttle & Strict Causal Order Flush
// ---------------------------------------------------------------------------

#[tokio::test]
async fn delta_50ms_coalescing_and_causal_flush_before_terminal_and_unsubscribe() {
    let adapter = Arc::new(MockAdapter::new(
        "claude",
        Arc::new(|req, sink| {
            Box::pin(async move {
                match req.prompt.as_str() {
                    "burst-then-pause" => {
                        // Emit 24 rapid deltas in <5ms, pause 120ms so the 50ms fixed window
                        // fires naturally, then emit a second short burst immediately before finish.
                        for i in 0..24u32 {
                            sink.emit(AgentEvent::Delta {
                                kind: DeltaKind::Text,
                                delta: format!("w{i} "),
                                tool_id: None,
                                parent_tool_use_id: None,
                            })
                            .await?;
                        }
                        sleep(Duration::from_millis(120)).await;

                        // Kind switch: Reasoning -> Text must flush Reasoning before Text.
                        sink.emit(AgentEvent::Delta {
                            kind: DeltaKind::Reasoning,
                            delta: "think-1 ".to_owned(),
                            tool_id: None,
                            parent_tool_use_id: None,
                        })
                        .await?;
                        sink.emit(AgentEvent::Delta {
                            kind: DeltaKind::Reasoning,
                            delta: "think-2".to_owned(),
                            tool_id: None,
                            parent_tool_use_id: None,
                        })
                        .await?;

                        // Emit final burst immediately before `MessageAssistant` + `RunCompleted`
                        // (well inside the 50ms window) to prove eager causal flush!
                        for i in 0..10u32 {
                            sink.emit(AgentEvent::Delta {
                                kind: DeltaKind::Text,
                                delta: format!("tail{i} "),
                                tool_id: None,
                                parent_tool_use_id: None,
                            })
                            .await?;
                        }
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "final message".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some("native_delta".to_owned()),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    }
                    _ => Ok(TurnOutcome::default()),
                }
            })
        }),
    ));

    let env = MobileTestEnv::new(
        adapter,
        None,
        Some(MobileRpcConfig {
            delta_throttle_window: Duration::from_millis(50),
            ..MobileRpcConfig::default()
        }),
    )
    .await;

    let project = env
        .seed_project("StreamRepo", &env.workspace_dir.to_string_lossy())
        .await;
    let thread_a = env.seed_thread(&project.id, "Thread A", "claude").await;
    let thread_b = env.seed_thread(&project.id, "Thread B", "claude").await;

    let mut rx = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 256)
        .await;

    // Subscribe ONLY to `thread_a`.
    let _sub: ThreadSubscribeResult = env
        .call_ok(
            shared::THREAD_SUBSCRIBE,
            Some(json!({ "threadId": thread_a })),
        )
        .await;

    // Emit an unsubscribed delta on `thread_b` — must NEVER arrive at this connection.
    env.dispatcher.publish_event(HostEvent::ThreadDelta {
        thread_id: thread_b.clone(),
        run_id: RunId("run_other".to_owned()),
        revision: 1,
        kind: DeltaKind::Text,
        delta: "leaked-from-b".to_owned(),
        tool_id: None,
    });

    // Launch the high-frequency streaming turn on `thread_a`.
    let started: RunStartResult = env
        .call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-delta-burst",
                "threadId": thread_a,
                "text": "burst-then-pause"
            })),
        )
        .await;

    let report = env
        .scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("burst run settled");
    assert_eq!(report.status, RunStatus::Completed);

    // Wait >100ms after completion to ensure NO stale delayed delta arrives after `run-completed`.
    sleep(Duration::from_millis(120)).await;

    let mut received = Vec::new();
    while let Ok(notif) = rx.try_recv() {
        notif.validate().expect("valid notification");
        received.push(notif);
    }

    // Verify isolation from `thread_b`.
    assert!(
        !received
            .iter()
            .any(|n| n.params.to_string().contains("leaked-from-b")),
        "unsubscribed thread_b delta leaked to subscriber"
    );

    // Analyze `thread_a` notifications in exact arrival order.
    let mut delta_frames: Vec<(usize, ThreadDeltaParams)> = Vec::new();
    let mut assistant_msg_idx: Option<usize> = None;
    let mut run_completed_idx: Option<usize> = None;
    let mut terminal_thread_changed_idx: Option<usize> = None;

    for (idx, notif) in received.iter().enumerate() {
        match notif.method.as_str() {
            notifications::THREAD_DELTA => {
                let d: ThreadDeltaParams =
                    serde_json::from_value(notif.params.clone()).expect("parse delta");
                assert_eq!(d.thread_id, thread_a);
                delta_frames.push((idx, d));
            }
            notifications::THREAD_EVENT => {
                let ev: ThreadEvent =
                    serde_json::from_value(notif.params["event"].clone()).expect("parse event");
                assert_eq!(ev.thread_id, thread_a);
                match ev.payload {
                    ThreadEventPayload::MessageAssistant { .. } => {
                        assistant_msg_idx = Some(idx);
                    }
                    ThreadEventPayload::RunCompleted { .. } => {
                        run_completed_idx = Some(idx);
                    }
                    _ => {}
                }
            }
            notifications::THREAD_CHANGED => {
                let status: ThreadStatus =
                    serde_json::from_value(notif.params["thread"]["status"].clone())
                        .expect("parse thread status");
                if status == ThreadStatus::Completed {
                    terminal_thread_changed_idx = Some(idx);
                }
            }
            _ => {}
        }
    }

    // 36 individual deltas (24 text + 2 reasoning + 10 tail text) must coalesce into far fewer
    // frames (ideally 3: initial text burst, reasoning burst, tail text burst).
    assert!(
        delta_frames.len() <= 6,
        "expected 36 rapid deltas to coalesce into <= 6 frames under 50ms throttle, got {}: {:?}",
        delta_frames.len(),
        delta_frames
    );

    let combined_text: String = delta_frames
        .iter()
        .filter(|(_, d)| d.kind == DeltaKind::Text)
        .map(|(_, d)| d.delta.as_str())
        .collect();
    let expected_first: String = (0..24u32).map(|i| format!("w{i} ")).collect();
    let expected_tail: String = (0..10u32).map(|i| format!("tail{i} ")).collect();
    assert_eq!(combined_text, format!("{expected_first}{expected_tail}"));

    let combined_reasoning: String = delta_frames
        .iter()
        .filter(|(_, d)| d.kind == DeltaKind::Reasoning)
        .map(|(_, d)| d.delta.as_str())
        .collect();
    assert_eq!(combined_reasoning, "think-1 think-2");

    // Verify monotonic delta revisions and causal ordering:
    // reasoning delta comes before tail text delta, and ALL deltas come strictly BEFORE
    // `message-assistant`, `run-completed`, and terminal `thread.changed`.
    let mut last_rev = 0u64;
    for (_, d) in &delta_frames {
        assert!(
            d.revision > last_rev,
            "delta revision must strictly increase"
        );
        last_rev = d.revision;
    }
    let reasoning_pos = delta_frames
        .iter()
        .find(|(_, d)| d.kind == DeltaKind::Reasoning)
        .map(|(i, _)| *i)
        .expect("reasoning delta frame");
    let tail_pos = delta_frames
        .iter()
        .find(|(_, d)| d.delta.contains("tail0"))
        .map(|(i, _)| *i)
        .expect("tail text delta frame");
    assert!(
        reasoning_pos < tail_pos,
        "reasoning delta must flush before subsequent text delta"
    );

    let last_delta_idx = delta_frames.last().expect("at least one delta").0;
    let assistant_idx = assistant_msg_idx.expect("message-assistant event");
    let completed_idx = run_completed_idx.expect("run-completed event");
    let changed_idx = terminal_thread_changed_idx.expect("terminal thread.changed");
    assert!(
        last_delta_idx < assistant_idx,
        "buffered delta (idx {last_delta_idx}) must flush BEFORE message-assistant (idx {assistant_idx})"
    );
    assert!(
        last_delta_idx < completed_idx,
        "buffered delta (idx {last_delta_idx}) must flush BEFORE run-completed (idx {completed_idx})"
    );
    assert!(
        completed_idx < changed_idx,
        "run-completed must arrive before terminal thread.changed"
    );

    // Subtest: Unsubscribing while deltas are buffered immediately flushes them before stopping.
    for i in 0..5u32 {
        env.dispatcher.publish_event(HostEvent::ThreadDelta {
            thread_id: thread_a.clone(),
            run_id: RunId("run_unsub".to_owned()),
            revision: u64::from(i + 1),
            kind: DeltaKind::Text,
            delta: format!("u{i}"),
            tool_id: None,
        });
    }
    let unsub: ThreadUnsubscribeResult = env
        .call_ok(
            shared::THREAD_UNSUBSCRIBE,
            Some(json!({ "threadId": thread_a })),
        )
        .await;
    assert!(unsub.unsubscribed);

    // Flushed coalesced delta MUST already be present in the channel immediately after unsubscribe.
    let flushed = recv_notification_timeout(&mut rx, Duration::from_millis(20))
        .await
        .expect("buffered delta must flush immediately on thread.unsubscribe");
    assert_eq!(flushed.method, notifications::THREAD_DELTA);
    let flushed_params: ThreadDeltaParams =
        serde_json::from_value(flushed.params).expect("parse flushed delta");
    assert_eq!(flushed_params.delta, "u0u1u2u3u4");
    assert_eq!(flushed_params.revision, 5);

    // Subsequent deltas after unsubscribe must NOT be delivered.
    env.dispatcher.publish_event(HostEvent::ThreadDelta {
        thread_id: thread_a.clone(),
        run_id: RunId("run_unsub".to_owned()),
        revision: 6,
        kind: DeltaKind::Text,
        delta: "after-unsub".to_owned(),
        tool_id: None,
    });
    assert!(
        recv_notification_timeout(&mut rx, Duration::from_millis(80))
            .await
            .is_none(),
        "deltas after thread.unsubscribe must not be delivered"
    );

    // Second unsubscribe is idempotent and returns `unsubscribed: false`.
    let unsub_again: ThreadUnsubscribeResult = env
        .call_ok(
            shared::THREAD_UNSUBSCRIBE,
            Some(json!({ "threadId": thread_a })),
        )
        .await;
    assert!(!unsub_again.unsubscribed);

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 7: Full Interactive Closure (`run.start -> request.details -> respondApproval / answerQuestion -> completed`)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn full_approval_and_question_interactive_closure() {
    let observed_approval: Arc<Mutex<Option<ApprovalResolution>>> = Arc::new(Mutex::new(None));
    let observed_question: Arc<Mutex<Option<QuestionResolution>>> = Arc::new(Mutex::new(None));

    let obs_apr = Arc::clone(&observed_approval);
    let obs_q = Arc::clone(&observed_question);

    let adapter = Arc::new(MockAdapter::new(
        "claude",
        Arc::new(move |req, sink| {
            let obs_apr = Arc::clone(&obs_apr);
            let obs_q = Arc::clone(&obs_q);
            Box::pin(async move {
                // Stream delta immediately before approval prompt (must flush before approval!).
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "Preparing to run command...".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;

                let approval_res = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("cli_apr_1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: "bash".to_owned(),
                            summary: Some("Run cargo test".to_owned()),
                            command: Some("cargo test -p pigcode-host".to_owned()),
                            input: Some(json!({ "command": "cargo test -p pigcode-host" })),
                            risk_level: Some("medium".to_owned()),
                            allows_session_grant: true,
                        },
                        permission_suggestions: Some(json!([{ "tool": "bash", "allow": true }])),
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                *obs_apr.lock().expect("lock") = Some(approval_res.clone());
                assert!(approval_res.is_allowed());

                // Emit another delta immediately before question prompt.
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "Tests passed; confirming target...".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;

                let question_res = req
                    .interactions
                    .request_question(QuestionRequest {
                        agent_request_id: Some("cli_q_1".to_owned()),
                        questions: vec![QuestionItem {
                            id: "deploy_target".to_owned(),
                            header: Some("Target".to_owned()),
                            question: "Which target should be built?".to_owned(),
                            multi_select: false,
                            options: vec![
                                QuestionOption {
                                    label: "Staging".to_owned(),
                                    description: Some("Staging cluster".to_owned()),
                                },
                                QuestionOption {
                                    label: "Production".to_owned(),
                                    description: None,
                                },
                            ],
                        }],
                    })
                    .await?;
                *obs_q.lock().expect("lock") = Some(question_res.clone());
                assert!(question_res.answered);

                sink.emit(AgentEvent::MessageAssistant {
                    text: "All steps approved and answered!".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;

                Ok(TurnOutcome {
                    native_session_id: Some("native_interactive".to_owned()),
                    final_text: None,
                    stop_reason: Some("end_turn".to_owned()),
                    dispose_after_turn: false,
                    usage: None,
                })
            })
        }),
    ));

    let env = MobileTestEnv::new(adapter, None, None).await;
    let project = env
        .seed_project("InteractiveRepo", &env.workspace_dir.to_string_lossy())
        .await;
    let thread_id = env
        .seed_thread(&project.id, "Interactive thread", "claude")
        .await;

    let mut rx = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 128)
        .await;

    let _sub: ThreadSubscribeResult = env
        .call_ok(
            shared::THREAD_SUBSCRIBE,
            Some(json!({ "threadId": thread_id })),
        )
        .await;

    let started: RunStartResult = env
        .call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-interactive-1",
                "threadId": thread_id,
                "text": "Run tests and ask target"
            })),
        )
        .await;

    // Wait for approval `request.pending` while confirming the pre-approval delta arrived FIRST.
    let mut saw_pre_approval_delta = false;
    let approval_req_id: RequestId = loop {
        let notif = recv_notification_timeout(&mut rx, Duration::from_secs(3))
            .await
            .expect("expected approval request.pending notification");
        if notif.method == notifications::THREAD_DELTA
            && notif.params["delta"] == "Preparing to run command..."
        {
            saw_pre_approval_delta = true;
        }
        if notif.method == notifications::REQUEST_PENDING {
            assert_eq!(notif.params["request"]["kind"], "approval");
            break RequestId(
                notif.params["request"]["id"]
                    .as_str()
                    .expect("request id")
                    .to_owned(),
            );
        }
    };
    assert!(
        saw_pre_approval_delta,
        "buffered delta must flush BEFORE approval request.pending"
    );

    // Check `host.status` reflects 1 active run and 1 pending request.
    let status: HostStatusResult = env.call_ok(shared::HOST_STATUS, None).await;
    assert_eq!(status.active_runs, 1);
    assert_eq!(status.pending_requests, 1);

    // Fetch `request.details`.
    let details: RequestDetailsResult = env
        .call_ok(
            shared::REQUEST_DETAILS,
            Some(json!({ "requestId": approval_req_id })),
        )
        .await;
    let pending_view = details.request.expect("approval request view");
    assert_eq!(pending_view.kind, PendingRequestKind::Approval);
    assert_eq!(
        pending_view.approval.as_ref().map(|a| a.tool_name.as_str()),
        Some("bash")
    );

    // Wrong handler (`run.answerQuestion` on approval request) -> `INVALID_PARAMS`.
    let mismatch = env
        .call_err(
            shared::RUN_ANSWER_QUESTION,
            Some(json!({
                "requestId": approval_req_id,
                "answers": [{ "questionId": "q1", "selected": ["Yes"] }]
            })),
        )
        .await;
    assert_eq!(mismatch.error.code, ErrorCode::InvalidParams);

    // Respond to approval with `allow-for-session`.
    let apr_resp: RunRespondApprovalResult = env
        .call_ok(
            shared::RUN_RESPOND_APPROVAL,
            Some(json!({
                "requestId": approval_req_id,
                "decision": "allow-for-session",
                "reason": "Verified from mobile"
            })),
        )
        .await;
    assert_eq!(apr_resp.state, RequestActionState::Applied);

    // Duplicate response is idempotent -> `AlreadyHandled`.
    let apr_dup: RunRespondApprovalResult = env
        .call_ok(
            shared::RUN_RESPOND_APPROVAL,
            Some(json!({
                "requestId": approval_req_id,
                "decision": "deny"
            })),
        )
        .await;
    assert_eq!(apr_dup.state, RequestActionState::AlreadyHandled);

    // Wait for `request.pending` of kind `question` (confirming pre-question delta flushed first).
    let mut saw_pre_question_delta = false;
    let question_req_id: RequestId = loop {
        let notif = recv_notification_timeout(&mut rx, Duration::from_secs(3))
            .await
            .expect("expected question request.pending notification");
        if notif.method == notifications::THREAD_DELTA
            && notif.params["delta"] == "Tests passed; confirming target..."
        {
            saw_pre_question_delta = true;
        }
        if notif.method == notifications::REQUEST_PENDING
            && notif.params["request"]["kind"] == "question"
        {
            break RequestId(
                notif.params["request"]["id"]
                    .as_str()
                    .expect("question request id")
                    .to_owned(),
            );
        }
    };
    assert!(
        saw_pre_question_delta,
        "buffered delta must flush BEFORE question request.pending"
    );

    // Fetch question `request.details`.
    let q_details: RequestDetailsResult = env
        .call_ok(
            shared::REQUEST_DETAILS,
            Some(json!({ "requestId": question_req_id })),
        )
        .await;
    let q_view = q_details.request.expect("question request view");
    assert_eq!(q_view.kind, PendingRequestKind::Question);
    assert_eq!(q_view.questions.as_ref().map(Vec::len), Some(1));

    // Answer the question.
    let q_resp: RunAnswerQuestionResult = env
        .call_ok(
            shared::RUN_ANSWER_QUESTION,
            Some(json!({
                "requestId": question_req_id,
                "answers": [{
                    "questionId": "deploy_target",
                    "selected": ["Staging"],
                    "customText": "Run canary first"
                }]
            })),
        )
        .await;
    assert_eq!(q_resp.state, RequestActionState::Applied);

    // Wait for full run completion.
    let report = env
        .scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("interactive run completed");
    assert_eq!(report.status, RunStatus::Completed);

    // Assert adapter received exact approval (`updated_permissions` forwarded!) & question answers.
    let apr = observed_approval
        .lock()
        .expect("lock")
        .clone()
        .expect("approval resolution");
    assert_eq!(apr.decision, ApprovalDecision::AllowForSession);
    assert_eq!(apr.reason.as_deref(), Some("Verified from mobile"));
    assert_eq!(
        apr.updated_permissions,
        Some(json!([{ "tool": "bash", "allow": true }]))
    );

    let q = observed_question
        .lock()
        .expect("lock")
        .clone()
        .expect("question resolution");
    assert!(q.answered);
    assert_eq!(
        q.answers,
        vec![QuestionAnswer {
            question_id: "deploy_target".to_owned(),
            selected: vec!["Staging".to_owned()],
            custom_text: Some("Run canary first".to_owned()),
        }]
    );

    // Confirm `run-completed` timeline event arrived via notification.
    let mut saw_completed_event = false;
    while let Some(notif) = recv_notification_timeout(&mut rx, Duration::from_secs(1)).await {
        if notif.method == notifications::THREAD_EVENT
            && notif.params["event"]["payload"]["kind"] == "run-completed"
        {
            saw_completed_event = true;
            break;
        }
    }
    assert!(
        saw_completed_event,
        "expected run-completed thread.event notification"
    );

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Test 8: Real Noise IK `run_responder_session` + `ReadySessionHandler` Wire Verification
// ---------------------------------------------------------------------------

#[tokio::test]
async fn noise_ik_ready_session_handler_emits_only_standard_jsonrpc_2_0_frames() {
    let env = MobileTestEnv::new(simple_echo_adapter(), None, None).await;
    let project = env
        .seed_project("EncryptedRepo", "/Users/secret-owner/encrypted-repo")
        .await;
    let thread_id = env
        .seed_thread(&project.id, "Noise wire thread", "claude")
        .await;

    let pairing_manager = Arc::new(PairingManager::new(Arc::clone(&env.device_store), true));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let ctx = SessionContext::new(
        Arc::clone(&env.device_store),
        pairing_manager,
        Arc::new(env.dispatcher.clone()),
        Arc::new(Vec::new),
        "headless",
        shutdown_rx,
    );

    let (client_to_host_tx, host_inbound_rx) = mpsc::channel::<Vec<u8>>(64);
    let (host_outbound_tx, mut host_to_client_rx) = mpsc::channel::<SessionWireOut>(64);
    let link = BinarySessionLink::new(TransportChannel::Relay, host_inbound_rx, host_outbound_tx);

    let session_task = tokio::spawn(run_responder_session(link, ctx));

    // Complete real `snow` Noise IK handshake as the paired Mobile iOS device.
    let host_pub = env.device_store.host_public_key();
    let mut init =
        NoiseHandshake::new_initiator(&env.mobile_keypair.private, &host_pub).expect("initiator");
    let msg0_payload = serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
        revocation_notice: Some(true),
    })
    .expect("msg0 json");
    let msg0 = init.write_message(&msg0_payload).expect("write msg0");
    client_to_host_tx.send(msg0).await.expect("send msg0");

    let msg1 = match timeout(Duration::from_secs(2), host_to_client_rx.recv())
        .await
        .expect("msg1 timeout")
        .expect("msg1 frame")
    {
        SessionWireOut::Frame(bytes) => bytes,
        SessionWireOut::Close => panic!("unexpected close before msg1"),
    };
    let _ = init.read_message(&msg1).expect("read msg1");
    let mut client_noise = init.into_transport().expect("client transport");

    // Stage 4: `session.hello` -> `session.welcome`.
    let hello = HandshakeControlFrame::SessionHello {
        min_version: 1,
        max_version: 1,
        role: DeviceRole::Mobile,
        capabilities: vec!["status".to_owned()],
    };
    for frame in encode_json_for_role(&hello, DeviceRole::Mobile).expect("encode hello") {
        let ct = client_noise.encrypt(&frame).expect("encrypt hello");
        client_to_host_tx.send(ct).await.expect("send hello");
    }

    let mut reassembler = FrameReassembler::for_role(DeviceRole::Mobile);
    let welcome_bytes =
        recv_decrypted_message(&mut host_to_client_rx, &mut client_noise, &mut reassembler).await;
    let welcome: HandshakeControlFrame =
        serde_json::from_slice(&welcome_bytes).expect("parse session.welcome");
    assert!(matches!(
        welcome,
        HandshakeControlFrame::SessionWelcome {
            role: DeviceRole::Mobile,
            ..
        }
    ));

    // Stage 5 (`ready`): Send `project.list`, `project.add` (FORBIDDEN), `thread.subscribe`, and `run.start`.
    let wire_requests = vec![
        RpcRequest::new("w-1", shared::PROJECT_LIST, None),
        RpcRequest::new(
            "w-2",
            "project.add",
            Some(json!({ "rootPath": "/tmp/hack" })),
        ),
        RpcRequest::new(
            "w-3",
            shared::THREAD_SUBSCRIBE,
            Some(json!({ "threadId": thread_id })),
        ),
    ];
    for req in wire_requests {
        let msg = RpcMessage::Request(req);
        for frame in encode_json_for_role(&msg, DeviceRole::Mobile).expect("encode rpc") {
            let ct = client_noise.encrypt(&frame).expect("encrypt rpc");
            client_to_host_tx.send(ct).await.expect("send rpc");
        }
    }

    // Collect the 3 responses (requests execute concurrently on session task, so match by `id`).
    let mut got_project_list = false;
    let mut got_forbidden = false;
    let mut got_subscribe = false;
    while !(got_project_list && got_forbidden && got_subscribe) {
        let raw =
            recv_decrypted_message(&mut host_to_client_rx, &mut client_noise, &mut reassembler)
                .await;
        let msg: RpcMessage = serde_json::from_slice(&raw)
            .expect("every ready-state frame must be valid JSON-RPC 2.0");
        msg.validate().expect("valid JSON-RPC 2.0 envelope");

        match msg {
            RpcMessage::Success(ok) if ok.id == "w-1" => {
                let s = serde_json::to_string(&ok).expect("serialize");
                assert!(!s.contains("rootPath"));
                assert!(!s.contains("secret-owner"));
                got_project_list = true;
            }
            RpcMessage::Failure(fail) if fail.id == "w-2" => {
                assert_eq!(fail.error.code, ErrorCode::Forbidden);
                got_forbidden = true;
            }
            RpcMessage::Success(ok) if ok.id == "w-3" => {
                got_subscribe = true;
            }
            RpcMessage::Notification(_) => {}
            other => panic!("unexpected ready message: {other:?}"),
        }
    }

    // Trigger `run.start` over the encrypted Noise link and verify live JSON-RPC notifications flow back.
    let run_req = RpcMessage::Request(RpcRequest::new(
        "w-4",
        shared::RUN_START,
        Some(json!({
            "commandId": "cmd-wire-1",
            "threadId": thread_id,
            "text": "hello over Noise IK"
        })),
    ));
    for frame in encode_json_for_role(&run_req, DeviceRole::Mobile).expect("encode run.start") {
        let ct = client_noise.encrypt(&frame).expect("encrypt run.start");
        client_to_host_tx.send(ct).await.expect("send run.start");
    }

    let mut got_run_ok = false;
    let mut got_completed_notif = false;
    while !(got_run_ok && got_completed_notif) {
        let raw =
            recv_decrypted_message(&mut host_to_client_rx, &mut client_noise, &mut reassembler)
                .await;
        let msg: RpcMessage = serde_json::from_slice(&raw)
            .expect("every ready-state frame must be valid JSON-RPC 2.0");
        msg.validate().expect("valid JSON-RPC 2.0 envelope");

        match msg {
            RpcMessage::Success(RpcSuccess { id, .. }) if id == "w-4" => {
                got_run_ok = true;
            }
            RpcMessage::Notification(notif)
                if notif.method == notifications::THREAD_EVENT
                    && notif.params["event"]["payload"]["kind"] == "run-completed" =>
            {
                got_completed_notif = true;
            }
            RpcMessage::Notification(_) => {}
            other => panic!("unexpected ready message during run: {other:?}"),
        }
    }

    let _prev = shutdown_tx.send_replace(true);
    drop(client_to_host_tx);
    let session_res = timeout(Duration::from_secs(2), session_task)
        .await
        .expect("session exit timeout")
        .expect("session task join");
    assert!(
        session_res.is_ok(),
        "session exited cleanly: {session_res:?}"
    );

    env.shutdown().await;
}

#[tokio::test]
async fn mobile_thread_create_and_run_start_forward_normalized_effort_to_policy() {
    let env = MobileTestEnv::new(simple_echo_adapter(), None, None).await;
    let project = env
        .seed_project(
            "Mobile Effort Repo",
            env.workspace_dir.to_str().expect("utf8"),
        )
        .await;

    // 1. Mobile `thread.create` forwards trimmed `effort` into `ExecutionPolicySnapshot.effort`.
    let created: ThreadCreateResult = serde_json::from_value(
        env.call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-mob-effort-1",
                "projectId": project.id.0,
                "instanceId": "claude",
                "modelId": "mock-opus",
                "effort": "  xhigh  ",
                "permissionMode": "full-access",
                "planMode": false,
                "text": "Mobile effort test"
            })),
        )
        .await,
    )
    .expect("decode ThreadCreateResult");
    let create_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&created.run_id),
    )
    .await
    .expect("wait mobile create run")
    .expect("create run report");
    assert_eq!(create_report.status, RunStatus::Completed);
    assert_eq!(create_report.policy.effort.as_deref(), Some("xhigh"));

    // 2. Reusing same `commandId` with a different `effort` triggers `COMMAND_ID_CONFLICT`.
    let conflict = env
        .call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-mob-effort-1",
                "projectId": project.id.0,
                "instanceId": "claude",
                "modelId": "mock-opus",
                "effort": "low",
                "permissionMode": "full-access",
                "planMode": false,
                "text": "Mobile effort test"
            })),
        )
        .await;
    assert_eq!(conflict.error.code, ErrorCode::CommandIdConflict);

    // 3. Mobile `run.start` forwards `"high"` and normalizes `"default"` / whitespace to `None`.
    let run_high: RunStartResult = serde_json::from_value(
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-mob-effort-2",
                "threadId": created.thread.id.0,
                "text": "Follow-up high",
                "modelId": "mock-sonnet",
                "effort": "high"
            })),
        )
        .await,
    )
    .expect("decode RunStartResult");
    let high_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&run_high.run_id),
    )
    .await
    .expect("wait mobile high run")
    .expect("high report");
    assert_eq!(high_report.policy.effort.as_deref(), Some("high"));

    let run_default: RunStartResult = serde_json::from_value(
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-mob-effort-3",
                "threadId": created.thread.id.0,
                "text": "Follow-up default",
                "effort": "default"
            })),
        )
        .await,
    )
    .expect("decode RunStartResult default");
    let default_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&run_default.run_id),
    )
    .await
    .expect("wait mobile default run")
    .expect("default report");
    assert_eq!(default_report.policy.effort, None);

    env.shutdown().await;
}

// ---------------------------------------------------------------------------
// Track 2 Stage 1 Integration Tests
// ---------------------------------------------------------------------------

fn sample_png_with_size(width: u32, height: u32, total_len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(total_len.max(33));
    bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    bytes.extend_from_slice(&[0u8; 4]);
    if bytes.len() < total_len {
        bytes.resize(total_len, 0x2A);
    }
    bytes
}

#[tokio::test]
async fn mobile_draft_options_hydrates_accent_color_and_preset_id_while_redacting_desktop_fields() {
    let temp = TempDir::new().expect("tempdir");
    let settings = SettingsStore::in_profile_dir(temp.path());
    let key = MasterKey::load_or_create_with_env(temp.path(), None).expect("master key");
    settings
        .update(|doc| {
            doc.set_typed(
                "agents.instances",
                &json!([
                    {
                        "instanceId": "claude-work",
                        "agentId": "claude",
                        "displayName": "Claude Work",
                        "enabled": true,
                        "accentColor": "#0F766E",
                        "binaryPath": "/Users/secret-owner/.local/bin/claude",
                        "defaultModelId": "mock-sonnet",
                        "extra": { "presetId": "claude" }
                    },
                    {
                        "instanceId": "opencode-lab",
                        "agentId": "missing-adapter",
                        "displayName": "OpenCode Lab",
                        "enabled": true,
                        "accentColor": "#2563EB",
                        "binaryPath": "/Users/secret-owner/.local/bin/opencode",
                        "extra": { "presetId": "opencode" }
                    }
                ]),
            )
            .expect("set_typed agents.instances");
        })
        .expect("persist agent instances");

    let sync_cfg = InstanceSyncConfig {
        settings_store: settings.clone(),
        secret_store: AgentSecretStore::in_profile_dir(temp.path(), key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(temp.path(), key),
        profile_dir: temp.path().to_path_buf(),
        effective_path: None,
        instance_auth: None,
        disable_ambient_cli_discovery: false,
    };
    let loaded_instances = load_mobile_agent_instances(&sync_cfg);
    assert!(loaded_instances.iter().any(|i| {
        i.id == "claude-work"
            && i.accent_color.as_deref() == Some("#0F766E")
            && i.preset_id.as_deref() == Some("claude")
    }));
    assert!(loaded_instances.iter().any(|i| {
        i.id == "opencode-lab"
            && i.accent_color.as_deref() == Some("#2563EB")
            && i.preset_id.as_deref() == Some("opencode")
    }));

    let env = MobileTestEnv::new(
        simple_echo_adapter(),
        None,
        Some(MobileRpcConfig {
            instances: loaded_instances,
            default_instance_id: Some("claude-work".to_owned()),
            ..MobileRpcConfig::default()
        }),
    )
    .await;

    let raw = env.call_ok(shared::THREAD_DRAFT_OPTIONS, None).await;
    let raw_json = serde_json::to_string(&raw).expect("serialize draftOptions");
    assert!(
        !raw_json.contains("/Users/secret-owner"),
        "mobile draftOptions must never leak binaryPath: {raw_json}"
    );
    assert!(!raw_json.contains("configSummary"));
    assert!(!raw_json.contains("versionInfo"));
    assert!(!raw_json.contains("usageLimits"));
    assert!(!raw_json.contains("authSummary"));

    let opts: ThreadDraftOptionsResult =
        serde_json::from_value(raw).expect("decode ThreadDraftOptionsResult");
    let claude = opts
        .instances
        .iter()
        .find(|i| i.id == "claude-work")
        .expect("claude-work present");
    assert!(claude.available);
    assert_eq!(claude.accent_color.as_deref(), Some("#0F766E"));
    assert_eq!(claude.preset_id.as_deref(), Some("claude"));
    assert!(claude.config_summary.is_none());
    assert!(claude.version_info.is_none());
    assert!(claude.usage_limits.is_none());
    assert!(claude.auth_summary.is_none());
    assert!(!claude.can_sign_in);
    assert!(!claude.can_sign_out);

    let unavailable = opts
        .instances
        .iter()
        .find(|i| i.id == "opencode-lab")
        .expect("opencode-lab present");
    assert!(!unavailable.available);
    assert_eq!(unavailable.accent_color.as_deref(), Some("#2563EB"));
    assert_eq!(unavailable.preset_id.as_deref(), Some("opencode"));

    env.shutdown().await;
}

#[tokio::test]
async fn mobile_attachments_upload_read_cap_isolation_and_pure_image_turns() {
    let seen_turns: Arc<Mutex<Vec<SendTurnRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_turns_bg = Arc::clone(&seen_turns);
    let adapter = Arc::new(MockAdapter::new(
        "claude",
        Arc::new(move |req, sink| {
            let seen = Arc::clone(&seen_turns_bg);
            Box::pin(async move {
                seen.lock().expect("lock seen_turns").push(req);
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "seen image".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(TurnOutcome::default())
            })
        }),
    ));

    let env = MobileTestEnv::new(adapter, None, None).await;
    let project = env
        .seed_project("MobilePhoto", "/tmp/mobile-photo-repo")
        .await;

    let peer_b = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("cd".repeat(32)),
        device_name: "Other iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };

    // 1. Mobile upload exceeding MOBILE_MAX_IMAGE_BYTES (5 MiB + 1) -> PAYLOAD_TOO_LARGE.
    let oversized_png = sample_png_with_size(64, 64, MOBILE_MAX_IMAGE_BYTES + 1);
    let too_large_err = env
        .call_err(
            shared::ATTACHMENT_UPLOAD,
            Some(json!({
                "dataBase64": BASE64_STANDARD.encode(&oversized_png),
                "fileName": "huge.png",
                "mimeType": "image/png"
            })),
        )
        .await;
    assert_eq!(too_large_err.error.code, ErrorCode::PayloadTooLarge);

    // 2. Peer A uploads a valid PNG into staging (`threadId: None`).
    let small_png = sample_png_with_size(120, 80, 128);
    let uploaded: AttachmentUploadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_UPLOAD,
            Some(json!({
                "dataBase64": BASE64_STANDARD.encode(&small_png),
                "fileName": "../secret/photo-mobile.png",
                "mimeType": "image/png"
            })),
        )
        .await,
    )
    .expect("decode AttachmentUploadResult");
    assert_eq!(uploaded.attachment.mime_type, "image/png");
    assert_eq!(uploaded.attachment.file_name, "photo-mobile.png");
    assert_eq!(uploaded.attachment.width, Some(120));
    assert_eq!(uploaded.attachment.height, Some(80));

    // Peer A can read its own staged upload.
    let read_self: AttachmentReadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_READ,
            Some(json!({ "attachmentId": uploaded.attachment.id.0 })),
        )
        .await,
    )
    .expect("decode AttachmentReadResult");
    assert_eq!(
        BASE64_STANDARD
            .decode(read_self.data_base64.as_bytes())
            .expect("decode read_self"),
        small_png
    );

    // 3. Peer B MUST get FORBIDDEN reading or committing Peer A's staged attachment.
    match env
        .dispatcher
        .dispatch(
            &peer_b,
            RpcRequest::new(
                "b-read",
                shared::ATTACHMENT_READ,
                Some(json!({ "attachmentId": uploaded.attachment.id.0 })),
            ),
        )
        .await
    {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!("expected FORBIDDEN for cross-session staged read, got {other:?}"),
    }
    match env
        .dispatcher
        .dispatch(
            &peer_b,
            RpcRequest::new(
                "b-create",
                shared::THREAD_CREATE,
                Some(json!({
                    "commandId": "cmd-b-hijack",
                    "projectId": project.id.0,
                    "instanceId": "claude",
                    "permissionMode": "full-access",
                    "text": "",
                    "attachmentIds": [uploaded.attachment.id.0]
                })),
            ),
        )
        .await
    {
        RpcMessage::Failure(fail) => assert_eq!(fail.error.code, ErrorCode::Forbidden),
        other => panic!("expected FORBIDDEN for cross-session staged thread.create, got {other:?}"),
    }

    // 4. Peer A creates a pure-image thread (`text: ""`) using its staged attachment.
    let created: ThreadCreateResult = serde_json::from_value(
        env.call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-mob-img-create",
                "projectId": project.id.0,
                "instanceId": "claude",
                "permissionMode": "full-access",
                "planMode": false,
                "text": "",
                "attachmentIds": [uploaded.attachment.id.0]
            })),
        )
        .await,
    )
    .expect("decode pure-image ThreadCreateResult");
    assert_eq!(created.thread.title, "photo-mobile.png");

    let create_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&created.run_id),
    )
    .await
    .expect("wait create run")
    .expect("create report");
    assert_eq!(create_report.status, RunStatus::Completed);

    // Verify MessageUser event carries attachment metadata only (no local filesystem paths!).
    let events: ThreadEventsResult = serde_json::from_value(
        env.call_ok(
            shared::THREAD_EVENTS,
            Some(json!({ "threadId": created.thread.id.0 })),
        )
        .await,
    )
    .expect("decode ThreadEventsResult");
    let user_msg = events
        .events
        .iter()
        .find_map(|ev| match &ev.payload {
            ThreadEventPayload::MessageUser {
                text, attachments, ..
            } => Some((text, attachments)),
            _ => None,
        })
        .expect("MessageUser event present");
    assert_eq!(user_msg.0, "");
    assert_eq!(user_msg.1.len(), 1);
    assert_eq!(user_msg.1[0].id, uploaded.attachment.id);

    // 5. Peer A sends a follow-up pure-image `run.start` on the same thread.
    let followup_png = sample_png_with_size(64, 48, 96);
    let uploaded2: AttachmentUploadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_UPLOAD,
            Some(json!({
                "dataBase64": BASE64_STANDARD.encode(&followup_png),
                "fileName": "followup.png",
                "mimeType": "image/png",
                "threadId": created.thread.id.0
            })),
        )
        .await,
    )
    .expect("decode followup upload");

    let run2: RunStartResult = serde_json::from_value(
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-mob-img-run2",
                "threadId": created.thread.id.0,
                "text": "",
                "attachmentIds": [uploaded2.attachment.id.0]
            })),
        )
        .await,
    )
    .expect("decode followup RunStartResult");
    let run2_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&run2.run_id),
    )
    .await
    .expect("wait run2")
    .expect("run2 report");
    assert_eq!(run2_report.status, RunStatus::Completed);
    assert_eq!(seen_turns.lock().expect("lock seen_turns").len(), 2);

    // 6. Reading a >5 MiB (<= 10 MiB DESKTOP_MAX_IMAGE_BYTES) thread-bound Desktop screenshot
    //    succeeds on Mobile `attachment.read`!
    let desktop_shot_size = MOBILE_MAX_IMAGE_BYTES + 256 * 1024;
    assert!(desktop_shot_size <= DESKTOP_MAX_IMAGE_BYTES);
    let desktop_shot = sample_png_with_size(1920, 1080, desktop_shot_size);
    let saved_desktop = env
        .storage
        .save_staging(
            desktop_shot,
            Some("desktop-4k.png".to_owned()),
            Some("image/png".to_owned()),
            Some(created.thread.id.clone()),
        )
        .await
        .expect("save desktop screenshot");
    let read_desktop: AttachmentReadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_READ,
            Some(json!({
                "attachmentId": saved_desktop.id.0,
                "threadId": created.thread.id.0
            })),
        )
        .await,
    )
    .expect("decode desktop screenshot read");
    assert_eq!(
        read_desktop.attachment.size_bytes as usize,
        desktop_shot_size
    );
    assert_eq!(
        BASE64_STANDARD
            .decode(read_desktop.data_base64.as_bytes())
            .expect("decode desktop b64")
            .len(),
        desktop_shot_size
    );

    // 7. Cross-thread `attachment.read` surfaces `StorageError::Forbidden` message cleanly
    //    (not masked as "internal storage error").
    let other_thread = env.seed_thread(&project.id, "Other Thread", "claude").await;
    let wrong_thread_err = env
        .call_err(
            shared::ATTACHMENT_READ,
            Some(json!({
                "attachmentId": saved_desktop.id.0,
                "threadId": other_thread.0
            })),
        )
        .await;
    assert_eq!(wrong_thread_err.error.code, ErrorCode::Forbidden);
    assert!(
        wrong_thread_err.error.message.contains("not accessible"),
        "StorageError::Forbidden must not be masked as internal storage error: {}",
        wrong_thread_err.error.message
    );

    env.shutdown().await;
}

#[tokio::test]
async fn mobile_thread_create_rollback_preserves_staged_attachments_for_retry() {
    let gate = Arc::new(Notify::new());
    let started_notify = Arc::new(Notify::new());
    let gate_bg = Arc::clone(&gate);
    let started_bg = Arc::clone(&started_notify);
    let adapter = Arc::new(MockAdapter::new(
        "claude",
        Arc::new(move |req, _sink| {
            let gate = Arc::clone(&gate_bg);
            let started = Arc::clone(&started_bg);
            Box::pin(async move {
                if req.prompt == "hold-slot" {
                    started.notify_one();
                    gate.notified().await;
                }
                Ok(TurnOutcome::default())
            })
        }),
    ));

    let sched_cfg = SchedulerConfig {
        max_concurrent_runs: 1,
        max_queued_runs: 0,
        ..SchedulerConfig::default()
    };
    let env = MobileTestEnv::new(adapter, Some(sched_cfg), None).await;
    let project = env.seed_project("RollbackProj", "/tmp/rollback-proj").await;
    let blocker_thread = env.seed_thread(&project.id, "Blocker", "claude").await;

    // 1. Occupy the sole concurrent run slot (with max_queued_runs == 0).
    let blocker: RunStartResult = serde_json::from_value(
        env.call_ok(
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-blocker",
                "threadId": blocker_thread.0,
                "text": "hold-slot"
            })),
        )
        .await,
    )
    .expect("decode blocker run");
    timeout(Duration::from_secs(3), started_notify.notified())
        .await
        .expect("blocker run started");

    // 2. Stage an image attachment and attempt `thread.create` -> fails with RUN_QUEUE_FULL.
    let png = sample_png_with_size(32, 32, 96);
    let staged: AttachmentUploadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_UPLOAD,
            Some(json!({
                "dataBase64": BASE64_STANDARD.encode(&png),
                "fileName": "retry-shot.png",
                "mimeType": "image/png"
            })),
        )
        .await,
    )
    .expect("decode staged upload");

    let queue_full = env
        .call_err(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-retry-create",
                "projectId": project.id.0,
                "instanceId": "claude",
                "permissionMode": "full-access",
                "text": "",
                "attachmentIds": [staged.attachment.id.0]
            })),
        )
        .await;
    assert_eq!(queue_full.error.code, ErrorCode::RunQueueFull);

    // 3. Staged attachment MUST survive rollback and remain owned by this session!
    let still_staged: AttachmentReadResult = serde_json::from_value(
        env.call_ok(
            shared::ATTACHMENT_READ,
            Some(json!({ "attachmentId": staged.attachment.id.0 })),
        )
        .await,
    )
    .expect("staged attachment must survive thread.create rollback");
    assert_eq!(still_staged.attachment.id, staged.attachment.id);

    // 4. Release the blocker and retry with the EXACT same commandId & attachmentIds -> succeeds!
    gate.notify_waiters();
    let _blocker_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&blocker.run_id),
    )
    .await
    .expect("blocker finish");

    let retried: ThreadCreateResult = serde_json::from_value(
        env.call_ok(
            shared::THREAD_CREATE,
            Some(json!({
                "commandId": "cmd-retry-create",
                "projectId": project.id.0,
                "instanceId": "claude",
                "permissionMode": "full-access",
                "text": "",
                "attachmentIds": [staged.attachment.id.0]
            })),
        )
        .await,
    )
    .expect("retried thread.create with preserved staged attachment must succeed");
    assert_eq!(retried.thread.title, "retry-shot.png");

    let retry_report = timeout(
        Duration::from_secs(5),
        env.scheduler.wait_for_run(&retried.run_id),
    )
    .await
    .expect("wait retry run")
    .expect("retry report");
    assert_eq!(retry_report.status, RunStatus::Completed);

    env.shutdown().await;
}

struct MockApnsRelay {
    url: String,
    pushes_rx: mpsc::UnboundedReceiver<Value>,
    shutdown_tx: watch::Sender<bool>,
}

impl MockApnsRelay {
    async fn start(token: &str, invalid_device_token: Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock APNs relay");
        let addr = listener.local_addr().expect("mock APNs relay addr");
        let (pushes_tx, pushes_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let expected_token = token.to_owned();

        tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => break,
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    break;
                };
                let pushes_tx = pushes_tx.clone();
                let expected_token = expected_token.clone();
                let invalid_token = invalid_device_token.clone();
                let mut conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    loop {
                        let next_msg = tokio::select! {
                            biased;
                            _ = conn_shutdown.changed() => break,
                            msg = ws.next() => msg,
                        };
                        let Some(Ok(Message::Text(text))) = next_msg else {
                            break;
                        };
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        match val.get("type").and_then(Value::as_str) {
                            Some("relay.probe") => {
                                let ok = val.get("token").and_then(Value::as_str)
                                    == Some(expected_token.as_str());
                                let reply = RelayControlFrame::ProbeResult {
                                    version: RELAY_PROTOCOL_VERSION,
                                    status: if ok {
                                        RelayProbeStatus::Ok
                                    } else {
                                        RelayProbeStatus::TokenRejected
                                    },
                                };
                                let _sent = ws
                                    .send(Message::Text(
                                        serde_json::to_string(&reply).expect("ser").into(),
                                    ))
                                    .await;
                                break;
                            }
                            Some("relay.host") => {
                                let reply = RelayControlFrame::Result {
                                    version: RELAY_PROTOCOL_VERSION,
                                    status: RelayResultStatus::Ok,
                                    heartbeat_seconds: Some(25),
                                    capabilities: Some(vec![
                                        "status".to_owned(),
                                        "apns".to_owned(),
                                    ]),
                                    extensions: Some(RelayExtensions {
                                        apns: Some(RelayApnsExtension {
                                            enabled: true,
                                            challenge: None,
                                            environments: Some(vec![
                                                RelayApnsEnvironment::Sandbox,
                                                RelayApnsEnvironment::Production,
                                            ]),
                                        }),
                                    }),
                                };
                                let _sent = ws
                                    .send(Message::Text(
                                        serde_json::to_string(&reply).expect("ser").into(),
                                    ))
                                    .await;
                            }
                            Some("relay.push") => {
                                let _recorded = pushes_tx.send(val.clone());
                                let target_tok = val
                                    .get("target")
                                    .and_then(|t| t.get("deviceToken"))
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned();
                                let req_id = val
                                    .get("requestId")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned);
                                let is_invalid =
                                    invalid_token.as_deref() == Some(target_tok.as_str());
                                let push_res = RelayControlFrame::PushResult {
                                    request_id: req_id,
                                    status: if is_invalid {
                                        RelayPushStatus::Rejected
                                    } else {
                                        RelayPushStatus::Accepted
                                    },
                                    message: is_invalid.then(|| "Unregistered".to_owned()),
                                };
                                let _sent = ws
                                    .send(Message::Text(
                                        serde_json::to_string(&push_res).expect("ser").into(),
                                    ))
                                    .await;
                                if is_invalid {
                                    let invalid = RelayControlFrame::PushInvalid {
                                        device_token: Some(target_tok),
                                        reason: Some("Unregistered".to_owned()),
                                    };
                                    let _sent = ws
                                        .send(Message::Text(
                                            serde_json::to_string(&invalid).expect("ser").into(),
                                        ))
                                        .await;
                                }
                            }
                            _ => {}
                        }
                    }
                });
            }
        });

        Self {
            url: format!("ws://{addr}/ws/v1/connect"),
            pushes_rx,
            shutdown_tx,
        }
    }

    fn shutdown(&self) {
        let _ = self.shutdown_tx.send_replace(true);
    }
}

#[tokio::test]
async fn mobile_apns_push_register_redaction_offline_dispatch_and_push_invalid_pruning() {
    let stale_token = "a1".repeat(32);
    let online_token = "b2".repeat(32);
    let mut relay = MockApnsRelay::start("apns-relay-secret", Some(stale_token.clone())).await;

    let temp = TempDir::new().expect("tempdir");
    let mut cfg = HostConfig::resolve(Some(temp.path())).expect("resolve HostConfig");
    cfg.display_name = "Studio Mac".to_owned();
    cfg.lan_port = None;

    let approval_adapter = MockAdapter::new(
        "apns-mock",
        Arc::new(|req, _sink| {
            Box::pin(async move {
                let res = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("apns_apr_1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: "Bash".to_owned(),
                            summary: Some("Run /Users/secret/private.env cleanup".to_owned()),
                            command: Some("rm -rf /Users/secret/private.env".to_owned()),
                            input: Some(json!({ "command": "rm -rf /Users/secret/private.env" })),
                            risk_level: Some("high".to_owned()),
                            allows_session_grant: false,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                let _ = res;
                Ok(TurnOutcome::default())
            })
        }),
    );

    let mut opts = HostStartOptions::new(cfg);
    opts.lan_config_override = Some(Some(LanServerConfig::loopback_ephemeral()));
    opts.relay_connect_options = RelayConnectOptions {
        allow_insecure_loopback: true,
        ..RelayConnectOptions::default()
    };
    opts.extra_adapters = vec![Arc::new(approval_adapter)];

    let mut runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start HostRuntime");

    let desktop = runtime.desktop_rpc().expect("desktop rpc").clone();
    let mobile = runtime.mobile_rpc().expect("mobile rpc").clone();
    let transport = Arc::clone(runtime.transport().expect("transport"));

    let save_resp = desktop
        .dispatch_local(RpcRequest::new(
            "relay-save",
            desktop_only::RELAY_TEST_AND_SAVE,
            Some(json!({
                "relayUrl": relay.url,
                "relayToken": "apns-relay-secret"
            })),
        ))
        .await;
    assert!(
        matches!(save_resp, RpcMessage::Success(_)),
        "relay.testAndSave must succeed: {save_resp:?}"
    );

    for _ in 0..200 {
        if transport.negotiated_apns_info().0 {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    let (apns_enabled, apns_envs) = transport.negotiated_apns_info();
    assert!(apns_enabled, "host must negotiate apns_enabled=true");
    assert_eq!(
        apns_envs,
        vec![
            RelayApnsEnvironment::Sandbox,
            RelayApnsEnvironment::Production
        ]
    );

    let offline_kp = StaticKeypair::generate().expect("offline kp");
    let online_kp = StaticKeypair::generate().expect("online kp");
    let offline_dev = transport
        .device_store()
        .upsert_paired_device(
            offline_kp.public,
            "Offline iPhone".to_owned(),
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            None,
        )
        .expect("upsert offline device");
    let online_dev = transport
        .device_store()
        .upsert_paired_device(
            online_kp.public,
            "Online iPhone".to_owned(),
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            None,
        )
        .expect("upsert online device");

    let peer_offline = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: offline_dev.device_id.clone(),
        device_name: "Offline iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };
    let peer_online = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: online_dev.device_id.clone(),
        device_name: "Online iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };

    // 1. Mobile `host.status` surfaces negotiated APNs & remoteTerminal capabilities.
    let status_msg = mobile
        .dispatch(
            &peer_offline,
            RpcRequest::new("hs", shared::HOST_STATUS, None),
        )
        .await;
    let status: HostStatusResult = match status_msg {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode host.status"),
        other => panic!("expected HostStatusResult, got {other:?}"),
    };
    assert!(status.apns_enabled);
    assert_eq!(
        status.apns_environments,
        vec![
            RelayApnsEnvironment::Sandbox,
            RelayApnsEnvironment::Production
        ]
    );
    assert!(status.remote_terminal_enabled);

    // 2. Both devices call `push.register` (scoped strictly to their authenticated `device_id`).
    let reg_off = mobile
        .dispatch(
            &peer_offline,
            RpcRequest::new(
                "pr-1",
                shared::PUSH_REGISTER,
                Some(json!({
                    "deviceToken": stale_token,
                    "environment": "production",
                    "bundleId": "dev.pigcode.mobile",
                    "notifyApprovals": true,
                    "notifyRunCompleted": true,
                    "notifyRunFailed": true
                })),
            ),
        )
        .await;
    let reg_off_res: PushRegisterResult = match reg_off {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode push.register"),
        other => panic!("expected push.register success, got {other:?}"),
    };
    assert!(reg_off_res.registered);
    assert!(reg_off_res.apns_enabled);

    let reg_on = mobile
        .dispatch(
            &peer_online,
            RpcRequest::new(
                "pr-2",
                shared::PUSH_REGISTER,
                Some(json!({
                    "deviceToken": online_token,
                    "environment": "sandbox"
                })),
            ),
        )
        .await;
    assert!(matches!(reg_on, RpcMessage::Success(_)));

    let bad_tok = mobile
        .dispatch(
            &peer_offline,
            RpcRequest::new(
                "pr-bad",
                shared::PUSH_REGISTER,
                Some(json!({
                    "deviceToken": "not-hex!",
                    "environment": "production"
                })),
            ),
        )
        .await;
    assert!(matches!(
        bad_tok,
        RpcMessage::Failure(ref f) if f.error.code == ErrorCode::InvalidParams
    ));

    // Malformed bundleIds rejected identically to services/relay::is_valid_bundle_id.
    for bad_bundle in [".com.pigcode", "com.pigcode.", "com..pigcode"] {
        let resp = mobile
            .dispatch(
                &peer_offline,
                RpcRequest::new(
                    "pr-bad-bundle",
                    shared::PUSH_REGISTER,
                    Some(json!({
                        "deviceToken": stale_token,
                        "environment": "production",
                        "bundleId": bad_bundle
                    })),
                ),
            )
            .await;
        assert!(
            matches!(resp, RpcMessage::Failure(ref f) if f.error.code == ErrorCode::InvalidParams),
            "invalid bundleId `{bad_bundle}` must be rejected with INVALID_PARAMS: {resp:?}"
        );
    }

    // 3. `devices.list` MUST redact raw `deviceToken` -> `tokenConfigured: true`.
    let list_msg = desktop
        .dispatch_local(RpcRequest::new("dl", desktop_only::DEVICES_LIST, None))
        .await;
    let list_raw = serde_json::to_string(&list_msg).expect("serialize devices.list");
    assert!(
        !list_raw.contains(&stale_token) && !list_raw.contains(&online_token),
        "devices.list must NEVER expose raw APNs deviceToken: {list_raw}"
    );
    assert!(!list_raw.contains("deviceToken"));
    let list_res: DevicesListResult = match list_msg {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode devices.list"),
        other => panic!("expected devices.list success, got {other:?}"),
    };
    let listed_off = list_res
        .devices
        .iter()
        .find(|d| d.device_id == offline_dev.device_id)
        .expect("offline device listed");
    let listed_ext = listed_off.extensions.as_ref().expect("offline extensions");
    assert_eq!(listed_ext["apns"]["tokenConfigured"], json!(true));
    assert_eq!(listed_ext["apns"]["environment"], json!("production"));

    // 4. Connect `online_dev` over a real Noise IK LAN WebSocket session so ONLY `offline_dev` is
    //    offline according to `DeviceStore::is_device_online`!
    let lan_addr = transport.lan_local_addr().expect("lan local addr");
    let (mut online_ws, _) = tokio_tungstenite::connect_async(format!("ws://{lan_addr}/ws"))
        .await
        .expect("connect online_dev LAN WS");
    let mut online_hs =
        NoiseHandshake::new_initiator(&online_kp.private, &transport.host_public_key())
            .expect("initiator hs");
    let msg0_bytes = serde_json::to_vec(&NoiseMsg0Payload::DeviceConnect {
        revocation_notice: Some(true),
    })
    .expect("ser reconnect");
    let msg0_ct = online_hs.write_message(&msg0_bytes).expect("write msg0");
    online_ws
        .send(Message::Binary(msg0_ct.into()))
        .await
        .expect("send msg0");
    let msg1_ct = match online_ws.next().await.expect("msg1").expect("ws msg1") {
        Message::Binary(b) => b,
        other => panic!("expected binary msg1, got {other:?}"),
    };
    let _ = online_hs.read_message(&msg1_ct).expect("read msg1");
    let mut online_noise = online_hs.into_transport().expect("transport");
    let hello = HandshakeControlFrame::SessionHello {
        min_version: PROTOCOL_VERSION,
        max_version: PROTOCOL_VERSION,
        role: DeviceRole::Mobile,
        capabilities: Vec::new(),
    };
    for frame in encode_json_for_role(&hello, DeviceRole::Mobile).expect("encode hello") {
        let ct = online_noise.encrypt(&frame).expect("enc hello");
        online_ws
            .send(Message::Binary(ct.into()))
            .await
            .expect("send hello");
    }
    let welcome_ct = match online_ws
        .next()
        .await
        .expect("welcome")
        .expect("ws welcome")
    {
        Message::Binary(b) => b,
        other => panic!("expected binary welcome, got {other:?}"),
    };
    let _welcome_pt = online_noise.decrypt(&welcome_ct).expect("dec welcome");

    for _ in 0..200 {
        if transport
            .device_store()
            .is_device_online(&online_dev.device_id)
        {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        transport
            .device_store()
            .is_device_online(&online_dev.device_id)
    );
    assert!(
        !transport
            .device_store()
            .is_device_online(&offline_dev.device_id)
    );

    // 5. Trigger a run that emits a sensitive approval request; verify privacy-preserving
    //    `relay.push` goes ONLY to `offline_dev` and `relay.pushInvalid` prunes its stale token!
    let storage = runtime.storage().expect("storage");
    let proj_dir = temp.path().join("repo");
    std::fs::create_dir_all(&proj_dir).expect("create repo dir");
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "SecretApp".to_owned(),
            root_path: proj_dir.to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "部署修复任务".to_owned(),
            default_agent_id: "apns-mock".to_owned(),
            default_instance_id: Some("apns-mock".to_owned()),
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create thread");

    let run_start_msg = desktop
        .dispatch_local(RpcRequest::new(
            "rs",
            shared::RUN_START,
            Some(json!({
                "commandId": "cmd-apns-run-1",
                "threadId": thread.id.0,
                "text": "run task",
                "instanceId": "apns-mock"
            })),
        ))
        .await;
    let started: RunStartResult = match run_start_msg {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode run.start"),
        other => panic!("expected run.start success, got {other:?}"),
    };

    let push_frame = timeout(Duration::from_secs(5), relay.pushes_rx.recv())
        .await
        .expect("timed out waiting for offline relay.push")
        .expect("relay push channel closed");
    let push_json = serde_json::to_string(&push_frame).expect("ser push");
    assert_eq!(push_frame["type"], json!("relay.push"));
    assert_eq!(push_frame["target"]["deviceToken"], json!(stale_token));
    assert_eq!(push_frame["target"]["environment"], json!("production"));
    assert_eq!(
        push_frame["target"]["bundleId"],
        json!("dev.pigcode.mobile")
    );
    assert_eq!(
        push_frame["notification"]["event"],
        json!("approval_required")
    );
    assert_eq!(
        push_frame["notification"]["hostId"],
        json!(transport.host_id().0)
    );
    assert_eq!(push_frame["notification"]["threadId"], json!(thread.id.0));
    assert_eq!(push_frame["notification"]["runId"], json!(started.run_id.0));
    assert!(push_frame["notification"]["requestId"].as_str().is_some());
    assert!(
        !push_json.contains("/Users/secret")
            && !push_json.contains("rm -rf")
            && !push_json.contains("private.env"),
        "APNs notification must NEVER leak tool args, commands, or host paths: {push_json}"
    );
    assert!(
        !push_json.contains(&online_token),
        "online mobile device must not receive offline push"
    );

    // Wait for `relay.pushInvalid` returned by MockApnsRelay to prune `offline_dev`'s stale token!
    for _ in 0..200 {
        let targets = transport.device_store().offline_apns_targets();
        if !targets.iter().any(|(id, _)| id == &offline_dev.device_id) {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !transport
            .device_store()
            .offline_apns_targets()
            .iter()
            .any(|(id, _)| id == &offline_dev.device_id),
        "relay.pushInvalid must automatically prune stale token from DeviceStore"
    );

    drop(online_ws);

    // 6. `push.unregister` removes `online_dev`'s registration cleanly.
    let unreg = mobile
        .dispatch(
            &peer_online,
            RpcRequest::new("pu", shared::PUSH_UNREGISTER, Some(json!({}))),
        )
        .await;
    let unreg_res: PushUnregisterResult = match unreg {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode unregister"),
        other => panic!("expected push.unregister success, got {other:?}"),
    };
    assert!(unreg_res.unregistered);

    runtime.shutdown().await;
    relay.shutdown();
}

#[tokio::test]
async fn mobile_remote_terminal_pty_lifecycle_cjk_isolation_limits_and_disconnect_cleanup() {
    let env = MobileTestEnv::new(simple_echo_adapter(), None, None).await;
    let project_dir = TempDir::new().expect("project tempdir");
    let project_path_str = project_dir.path().to_string_lossy().into_owned();
    let project = env.seed_project("TermProj", &project_path_str).await;

    let mut rx_a = env
        .dispatcher
        .connect_channel(env.mobile_peer.clone(), 128)
        .await;

    let peer_b = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("ef".repeat(32)),
        device_name: "Peer B iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: Vec::new(),
    };
    let _rx_b = env.dispatcher.connect_channel(peer_b.clone(), 64).await;

    // 1. Open terminal with extreme dimensions -> clamped to (20..=240, 5..=100), zero host path leaked.
    let opened_raw = env
        .call_ok(
            shared::TERMINAL_OPEN,
            Some(json!({
                "projectId": project.id.0,
                "cols": 5,
                "rows": 999
            })),
        )
        .await;
    let opened_json = serde_json::to_string(&opened_raw).expect("ser opened");
    assert!(
        !opened_json.contains(&project_path_str),
        "terminal.open must never expose host filesystem path: {opened_json}"
    );
    let opened: TerminalOpenResult =
        serde_json::from_value(opened_raw).expect("decode TerminalOpenResult");
    assert_eq!(opened.cols, 20);
    assert_eq!(opened.rows, 100);
    assert_eq!(opened.cwd_label, "TermProj");
    assert_eq!(opened.project_id, project.id);

    // 2. Resize clamps and returns applied dimensions.
    let resized: TerminalResizeResult = serde_json::from_value(
        env.call_ok(
            shared::TERMINAL_RESIZE,
            Some(json!({
                "sessionId": opened.session_id,
                "cols": 120,
                "rows": 40
            })),
        )
        .await,
    )
    .expect("decode TerminalResizeResult");
    assert_eq!(resized.cols, 120);
    assert_eq!(resized.rows, 40);

    // 3. Oversized write (> 8192 bytes) rejected with PAYLOAD_TOO_LARGE.
    let oversized_write = env
        .call_err(
            shared::TERMINAL_WRITE,
            Some(json!({
                "sessionId": opened.session_id,
                "data": "x".repeat(8193)
            })),
        )
        .await;
    assert_eq!(oversized_write.error.code, ErrorCode::PayloadTooLarge);

    // 4. Cross-peer write/resize/close MUST be rejected with FORBIDDEN.
    for (method, params) in [
        (
            shared::TERMINAL_WRITE,
            json!({ "sessionId": opened.session_id, "data": "ls\n" }),
        ),
        (
            shared::TERMINAL_RESIZE,
            json!({ "sessionId": opened.session_id, "cols": 80, "rows": 24 }),
        ),
        (
            shared::TERMINAL_CLOSE,
            json!({ "sessionId": opened.session_id }),
        ),
    ] {
        match env
            .dispatcher
            .dispatch(&peer_b, RpcRequest::new("b-op", method, Some(params)))
            .await
        {
            RpcMessage::Failure(fail) => assert_eq!(
                fail.error.code,
                ErrorCode::Forbidden,
                "cross-peer `{method}` must return FORBIDDEN"
            ),
            other => panic!("expected FORBIDDEN for cross-peer `{method}`, got {other:?}"),
        }
    }

    // 5. Write a command and verify UTF-8 (incl. CJK on Unix) `terminal.output` with monotonic `seq`.
    #[cfg(unix)]
    let marker = "PIGCODE_TERM_你好世界_42";
    #[cfg(windows)]
    let marker = "PIGCODE_TERM_WIN_42";
    #[cfg(unix)]
    let cmd = format!("echo {marker}\n");
    #[cfg(windows)]
    let cmd = format!("echo {marker}\r\n");

    let write_res: TerminalWriteResult = serde_json::from_value(
        env.call_ok(
            shared::TERMINAL_WRITE,
            Some(json!({
                "sessionId": opened.session_id,
                "data": cmd
            })),
        )
        .await,
    )
    .expect("decode TerminalWriteResult");
    assert!(write_res.accepted);

    let mut collected = String::new();
    let mut exit_events: Vec<Option<i32>> = Vec::new();
    let mut last_seq = 0u64;
    let output_timeout = if cfg!(windows) {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(8)
    };
    let deadline = tokio::time::Instant::now() + output_timeout;
    while tokio::time::Instant::now() < deadline
        && !strip_ansi_sequences(&collected).contains(marker)
    {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match timeout(remaining, rx_a.recv()).await {
            Ok(Some(notif)) if notif.method == notifications::TERMINAL_OUTPUT => {
                let payload: TerminalOutputNotification = serde_json::from_value(notif.params)
                    .expect("decode TerminalOutputNotification");
                if payload.session_id == opened.session_id {
                    assert!(
                        payload.seq > last_seq,
                        "terminal.output seq must strictly increase"
                    );
                    last_seq = payload.seq;
                    collected.push_str(&payload.data);
                }
            }
            Ok(Some(notif)) if notif.method == notifications::TERMINAL_EXIT => {
                let payload: TerminalExitNotification =
                    serde_json::from_value(notif.params).expect("decode TerminalExitNotification");
                if payload.session_id == opened.session_id {
                    exit_events.push(payload.exit_code);
                    break;
                }
            }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    let plain_output = strip_ansi_sequences(&collected);
    assert!(
        plain_output.contains(marker),
        "expected terminal.output to contain `{marker}`, plain={plain_output:?}, raw={collected:?}, exit_events={exit_events:?}"
    );

    // 6. Per-peer 4-session limit: open 3 more (total 4), 5th must fail with CONFLICT.
    let mut extra_ids = Vec::new();
    for _ in 0..3 {
        let res: TerminalOpenResult = serde_json::from_value(
            env.call_ok(
                shared::TERMINAL_OPEN,
                Some(json!({ "projectId": project.id.0, "cols": 80, "rows": 24 })),
            )
            .await,
        )
        .expect("open extra terminal");
        extra_ids.push(res.session_id);
    }
    assert_eq!(env.dispatcher.terminals().active_count(), 4);

    let fifth_err = env
        .call_err(
            shared::TERMINAL_OPEN,
            Some(json!({ "projectId": project.id.0, "cols": 80, "rows": 24 })),
        )
        .await;
    assert_eq!(fifth_err.error.code, ErrorCode::Conflict);

    // 7. Explicit `terminal.close` removes 1 session; `detach_connection` kills all remaining PTYs!
    let closed: TerminalCloseResult = serde_json::from_value(
        env.call_ok(
            shared::TERMINAL_CLOSE,
            Some(json!({ "sessionId": extra_ids[0] })),
        )
        .await,
    )
    .expect("decode TerminalCloseResult");
    assert!(closed.closed);
    assert_eq!(env.dispatcher.terminals().active_count(), 3);

    env.dispatcher
        .detach_connection(env.mobile_peer.connection_id)
        .await;
    assert_eq!(
        env.dispatcher.terminals().active_count(),
        0,
        "peer disconnect must immediately tear down all owned PTY sessions"
    );

    env.shutdown().await;
}

async fn recv_decrypted_message(
    rx: &mut mpsc::Receiver<SessionWireOut>,
    noise: &mut pigcode_protocol::noise::NoiseTransport,
    reassembler: &mut FrameReassembler,
) -> Vec<u8> {
    loop {
        let frame = match timeout(Duration::from_secs(3), rx.recv())
            .await
            .expect("wire recv timeout")
            .expect("wire closed unexpectedly")
        {
            SessionWireOut::Frame(bytes) => bytes,
            SessionWireOut::Close => panic!("unexpected SessionWireOut::Close"),
        };
        let pt = noise.decrypt(&frame).expect("decrypt frame");
        if let Some(full) = reassembler.push_frame(&pt).expect("reassemble frame") {
            return full;
        }
    }
}

/// Strips ANSI CSI (`ESC [ ... final`), OSC (`ESC ] ... BEL/ST`), and 2-byte ESC sequences while
/// preserving UTF-8 characters intact so terminal assertions stay resilient to Windows ConPTY VT
/// framing.
fn strip_ansi_sequences(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1B {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                }
                b']' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
