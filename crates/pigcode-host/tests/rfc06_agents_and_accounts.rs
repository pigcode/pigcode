#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

//! Per-instance Agent management & authentication integration tests (T3 Code multi-instance model):
//! - Zero phantom `ACP Agent` default & legacy bare `"acp"` placeholder filtering
//! - Fast `PATH` auto-discovery of `builtin_acp_presets()`, `agent.delete` dismissal, and re-enable
//! - Lossless partial-patch `agent.configure`, `#RRGGBB` validation, `customModels` & `"default"`
//!   filtering, `enabled: false` blocking `thread.create`, built-in `"claude"` reset vs reject
//! - Per-instance auth RPCs (`agent.authStart`, `agent.authStatus`, `agent.authRespond`,
//!   `agent.authCancel`, `agent.authLogout`), Antigravity `SSH_CONNECTION` isolated OAuth +
//!   unauthenticated model isolation + API Key mode, Claude isolated OAuth & API Gateway guard,
//!   Codex Shadow Home, and Mobile path redaction & sync.

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pigcode_host::agents::acp::{AcpAdapter, AcpAdapterConfig, AcpTimeouts};
use pigcode_host::agents::claude::ClaudeAdapter;
use pigcode_host::agents::process_tree::ProcessTreeRegistry;
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, BoxFuture, CreateSessionRequest,
    RunEventSink, RunScheduler, SchedulerConfig, SendTurnRequest, TurnOutcome,
};
use pigcode_host::capabilities::{
    ANTIGRAVITY_APP_DATA_DIR, ANTIGRAVITY_OAUTH_TOKEN_FILE, ANTIGRAVITY_SSH_CONNECTION_TRICK,
    CapabilitySecretStore, InstanceAuthManager, InstanceScanRoots,
};
use pigcode_host::config::HostConfig;
use pigcode_host::crypto::{AgentSecretStore, MasterKey};
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::rpc::{
    DesktopRpcDeps, DesktopRpcDispatcher, InstanceSyncConfig, MobileRpcConfig, MobileRpcDispatcher,
    RoleRpcDispatcher, load_mobile_agent_instances,
};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::{NewThread, StorageHandle};
use pigcode_host::transport::{
    AuthenticatedPeer, PeerMessageSender, ReadySessionHandler, TransportConfig, TransportService,
};
use pigcode_protocol::TransportChannel;
use pigcode_protocol::domain::{
    AgentAuthPhase, AgentAuthState, AgentAuthStatusResult, AgentInstanceOrigin, CommandId,
    DeviceId, DevicePlatform, DeviceRole, PermissionMode,
};
use pigcode_protocol::methods::{
    AgentAuthLogoutParams, AgentAuthLogoutResult, AgentAuthRespondParams, AgentAuthStartParams,
    AgentAuthStatusParams, AgentConfigureParams, AgentConfigureResult, AgentDeleteParams,
    AgentDeleteResult, AgentListResult, AgentProbeParams, AgentProbeResult, ProjectAddParams,
    ProjectAddResult, ThreadCreateParams, ThreadDraftOptionsResult, desktop_only, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcFailure, RpcMessage, RpcRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

struct NoopReadySessionHandler;

/// Hermetic test stub for built-in native slots (`claude` / `codex`) when no mock binary is
/// supplied, ensuring tests never probe real developer CLIs installed under `$HOME`.
struct UnavailableNativeStub {
    id: &'static str,
    display_name: &'static str,
}

impl AgentAdapter for UnavailableNativeStub {
    fn id(&self) -> &str {
        self.id
    }

    fn display_name(&self) -> &str {
        self.display_name
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures::default()
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: false,
                reason: Some("未检测到本机 CLI，请安装后重新探测".to_owned()),
                ..AgentDetection::default()
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<pigcode_protocol::AgentModelOption>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        _request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async {
            Err(AgentError::Unavailable {
                message: "stub unavailable".to_owned(),
            })
        })
    }

    fn send<'a>(
        &'a self,
        _request: SendTurnRequest,
        _sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async {
            Err(AgentError::Unavailable {
                message: "stub unavailable".to_owned(),
            })
        })
    }

    fn interrupt<'a>(
        &'a self,
        _session_id: &'a str,
        _run_id: &'a pigcode_protocol::RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }

    fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

impl ReadySessionHandler for NoopReadySessionHandler {
    fn handle_request(
        &self,
        _peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = RpcMessage> + Send + 'static>> {
        Box::pin(async move {
            RpcMessage::Failure(RpcFailure::new(
                request.id,
                RpcError::new(ErrorCode::MethodNotFound, "noop"),
            ))
        })
    }
}

struct Rfc06Fixture {
    _temp_dir: TempDir,
    profile_path: PathBuf,
    bin_dir: PathBuf,
    storage: StorageHandle,
    scheduler: RunScheduler,
    transport: Arc<TransportService>,
    settings_store: SettingsStore,
    dispatcher: DesktopRpcDispatcher,
}

impl Rfc06Fixture {
    async fn new(mock_claude_cli: Option<PathBuf>) -> Self {
        let temp_dir = TempDir::new().expect("temp dir");
        let profile_path = temp_dir.path().join("profile");
        let bin_dir = temp_dir.path().join("bin");
        fs::create_dir_all(&profile_path).expect("create profile dir");
        fs::create_dir_all(&bin_dir).expect("create bin dir");

        let settings_store = SettingsStore::in_profile_dir(&profile_path);
        let master_key = MasterKey::from_bytes([0x42; 32]);
        let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite db");
        let checkpoints = CheckpointEngine::new(GitCli::new());

        let registry = AgentRegistry::new();
        if mock_claude_cli.is_some() {
            registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
        } else {
            registry.register(Arc::new(UnavailableNativeStub {
                id: "claude",
                display_name: "Claude Code",
            }) as Arc<dyn AgentAdapter>);
        }
        registry.register(Arc::new(UnavailableNativeStub {
            id: "codex",
            display_name: "Codex",
        }) as Arc<dyn AgentAdapter>);
        // Cold launches of newly created scripts can queue for several seconds on macOS
        // when the account suite runs in parallel. These fixtures exercise activation
        // and identity, independently of the production version-probe deadline.
        let acp = AcpAdapter::with_config(AcpAdapterConfig {
            timeouts: AcpTimeouts {
                version_probe: Duration::from_secs(10),
                ..AcpTimeouts::default()
            },
            ..AcpAdapterConfig::default()
        });
        registry.register(Arc::new(acp) as Arc<dyn AgentAdapter>);

        let transport = Arc::new(
            TransportService::start(
                TransportConfig {
                    default_host_name: "RFC06 Test Host".to_owned(),
                    lan: None,
                    handshake_step_timeout: Duration::from_secs(5),
                    ..TransportConfig::default()
                },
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
        host_config.runtime = "rfc06-test".to_owned();

        let mut deps = DesktopRpcDeps::from_host_components(
            &host_config,
            storage.clone(),
            scheduler.clone(),
            Arc::clone(&transport),
            settings_store.clone(),
            master_key.clone(),
            None,
        );
        // Isolate PATH strictly to our temp `bin_dir` so host-machine CLIs never leak into tests.
        let isolated_path = OsString::from(bin_dir.as_os_str());
        deps.effective_path = Some(isolated_path.clone());
        deps.instance_auth = InstanceAuthManager::with_scan_roots(
            profile_path.clone(),
            ProcessTreeRegistry::new(&profile_path),
            Some(isolated_path),
            InstanceScanRoots {
                claude_native_dir: Some(temp_dir.path().join("empty-claude")),
                codex_native_dir: Some(temp_dir.path().join("empty-codex")),
                gemini_native_dir: Some(temp_dir.path().join("empty-gemini")),
                opencode_data_dir: Some(temp_dir.path().join("empty-opencode")),
                claude_cli_override: mock_claude_cli,
                codex_cli_override: None,
                agy_cli_override: None,
            },
        );

        let dispatcher = DesktopRpcDispatcher::new(deps);

        Self {
            _temp_dir: temp_dir,
            profile_path,
            bin_dir,
            storage,
            scheduler,
            transport,
            settings_store,
            dispatcher,
        }
    }

    async fn shutdown(self) {
        self.dispatcher.shutdown();
        self.transport.shutdown(None).await;
        self.scheduler.shutdown().await;
        self.storage.shutdown().await.expect("shutdown db");
    }
}

async fn call_ok<T: DeserializeOwned>(
    dispatcher: &DesktopRpcDispatcher,
    method: &str,
    params: Option<Value>,
) -> T {
    let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, params);
    match dispatcher.dispatch_local(req).await {
        RpcMessage::Success(ok) => {
            serde_json::from_value(ok.result).expect("decode RPC success result")
        }
        RpcMessage::Failure(fail) => {
            panic!("expected RPC success for `{method}`, got {:?}", fail.error)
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
    match dispatcher.dispatch_local(req).await {
        RpcMessage::Failure(fail) => fail.error.code,
        other => panic!("expected RPC failure for `{method}`, got {other:?}"),
    }
}

#[cfg(unix)]
fn write_executable(path: &std::path::Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

// The legacy desktop still activates the host CLI in one step. Exercise this
// path explicitly in tests which also configure a second, isolated account.
async fn activate_legacy_antigravity(fixture: &Rfc06Fixture) -> AgentConfigureResult {
    call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "antigravity", "agentId": "acp", "config": {"enabled": true}})),
    )
    .await
}

#[tokio::test]
async fn agent_list_omits_phantom_acp_and_ignores_legacy_bare_acp_placeholder() {
    let fixture = Rfc06Fixture::new(None).await;

    let initial: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(initial.instances.len(), 2);
    for slot_id in ["codex", "claude"] {
        let slot = initial
            .instances
            .iter()
            .find(|i| i.id == slot_id)
            .expect("default slot");
        assert_eq!(slot.origin, Some(AgentInstanceOrigin::BuiltinDefault));
        assert!(!slot.available);
        assert!(!slot.customized);
        assert!(!slot.can_sign_in);
        assert!(!slot.can_sign_out);
    }
    assert!(!initial.instances.iter().any(|i| i.id == "acp"));

    // Inject a legacy bare `acp` placeholder without command/presetId into `settings.json`.
    let _ = fixture
        .settings_store
        .update(|doc| {
            doc.set_raw(
                "agents.instances",
                json!([
                    {
                        "instanceId": "acp",
                        "agentId": "acp",
                        "displayName": "ACP Agent"
                    }
                ]),
            );
        })
        .expect("persist legacy placeholder");

    let after_legacy: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(after_legacy.instances.len(), 2);
    assert!(!after_legacy.instances.iter().any(|i| i.id == "acp"));

    // Legacy persisted `"<Preset> (ACP)"` names in `settings.json` must normalize cleanly on read
    // for both Desktop `agent.list` and Mobile instance sync, while preserving custom names.
    #[cfg(unix)]
    {
        write_executable(&fixture.bin_dir.join("agy"), "#!/bin/sh\necho agy 0.9.0\n");
        write_executable(
            &fixture.bin_dir.join("opencode"),
            "#!/bin/sh\necho opencode 1.0.0\n",
        );
    }
    #[cfg(windows)]
    {
        fs::write(
            fixture.bin_dir.join("agy.cmd"),
            "@echo off\r\necho agy 0.9.0\r\n",
        )
        .expect("write Windows agy fixture");
        fs::write(
            fixture.bin_dir.join("opencode.cmd"),
            "@echo off\r\necho opencode 1.0.0\r\n",
        )
        .expect("write Windows OpenCode fixture");
    }
    let _saved_legacy_names = fixture
        .settings_store
        .update(|doc| {
            doc.set_raw(
                "agents.instances",
                json!([
                    {
                        "instanceId": "antigravity-acp",
                        "agentId": "acp",
                        "displayName": "Antigravity (ACP)",
                        "extra": { "presetId": "antigravity-acp", "command": "agy" }
                    },
                    {
                        "instanceId": "opencode-acp",
                        "agentId": "acp",
                        "displayName": "OpenCode (ACP)",
                        "extra": { "presetId": "opencode-acp", "command": "opencode" }
                    },
                    {
                        "instanceId": "antigravity-work",
                        "agentId": "acp",
                        "displayName": "Antigravity · Work",
                        "extra": { "presetId": "antigravity-acp", "command": "agy" }
                    }
                ]),
            );
        })
        .expect("persist legacy preset displayNames");

    let normalized_list: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let agy_default = normalized_list
        .instances
        .iter()
        .find(|i| i.id == "antigravity-acp")
        .expect("antigravity-acp present");
    assert_eq!(agy_default.display_name, "Antigravity");
    let oc_default = normalized_list
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp present");
    assert_eq!(oc_default.display_name, "OpenCode");
    let agy_work = normalized_list
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("antigravity-work present");
    assert_eq!(agy_work.display_name, "Antigravity · Work");

    let master_key = MasterKey::from_bytes([0x63; 32]);
    let mobile_synced = load_mobile_agent_instances(&InstanceSyncConfig {
        settings_store: fixture.settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&fixture.profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(
            &fixture.profile_path,
            master_key,
        ),
        profile_dir: fixture.profile_path.clone(),
        effective_path: Some(OsString::from(fixture.bin_dir.as_os_str())),
        instance_auth: None,
        disable_ambient_cli_discovery: false,
    });
    assert_eq!(
        mobile_synced
            .iter()
            .find(|i| i.id == "antigravity-acp")
            .and_then(|i| i.display_name.as_deref()),
        Some("Antigravity")
    );
    assert_eq!(
        mobile_synced
            .iter()
            .find(|i| i.id == "opencode-acp")
            .and_then(|i| i.display_name.as_deref()),
        Some("OpenCode")
    );
    assert_eq!(
        mobile_synced
            .iter()
            .find(|i| i.id == "antigravity-work")
            .and_then(|i| i.display_name.as_deref()),
        Some("Antigravity · Work")
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn default_cli_slots_require_explicit_activation_and_keep_their_identity() {
    let fixture = Rfc06Fixture::new(None).await;
    for (command, version) in [
        ("opencode", "1.2.3"),
        ("agy", "1.5.29"),
        ("goose", "1.0.0"),
        ("kiro-cli", "1.0.0"),
    ] {
        write_executable(
            &fixture.bin_dir.join(command),
            &format!("#!/bin/sh\necho {command} {version}\n"),
        );
    }

    let fresh: AgentListResult = call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let mut ids = fresh
        .instances
        .iter()
        .map(|instance| instance.id.as_str())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["claude", "codex"]);
    assert!(
        fresh.instances.iter().all(|instance| instance.enabled
            && instance.origin == Some(AgentInstanceOrigin::BuiltinDefault))
    );
    let antigravity = activate_legacy_antigravity(&fixture).await.instance;
    let launch = antigravity.config_summary.as_ref().unwrap();
    assert_eq!(launch.args, ["acp"]);
    assert!(launch.config_dir.is_none());
    assert!(!antigravity.can_sign_in);

    let activate = || {
        serde_json::to_value(AgentConfigureParams {
            agent_id: "acp".into(),
            instance_id: Some("opencode-acp".into()),
            display_name: None,
            config: json!({"enabled": true}),
        })
        .unwrap()
    };
    let activated: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(activate()),
    )
    .await;
    assert_eq!(activated.instance.id, "opencode-acp");
    assert_eq!(
        activated.instance.origin,
        Some(AgentInstanceOrigin::BuiltinDefault)
    );
    assert_eq!(activated.instance.version.as_deref(), Some("1.2.3"));
    assert!(activated.instance.enabled);
    assert!(
        activated
            .instance
            .config_summary
            .as_ref()
            .unwrap()
            .config_dir
            .is_none()
    );
    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(activate()),
    )
    .await;
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(
        listed
            .instances
            .iter()
            .filter(|i| i.id == "opencode-acp")
            .count(),
        1
    );

    let error = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(json!({"instanceId": "opencode-acp", "removeRegistryFiles": false})),
    )
    .await;
    assert_eq!(error, ErrorCode::InvalidParams);
    let copy: AgentConfigureResult = call_ok(&fixture.dispatcher, desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-work", "agentId": "acp", "displayName": "Work OpenCode", "config": {"presetId": "opencode-acp", "accentColor": "#16A34A"}}))).await;
    assert_eq!(copy.instance.origin, Some(AgentInstanceOrigin::Custom));

    let _: AgentConfigureResult = call_ok(&fixture.dispatcher, desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "displayName": "Renamed OpenCode", "config": {"accentColor": "#2563EB", "customModels": ["test/override"]}}))).await;
    let reset_params = || json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"resetToDefault": true}});
    let reset: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(reset_params()),
    )
    .await;
    assert_eq!(reset.instance.id, "opencode-acp");
    assert_eq!(reset.instance.display_name, "OpenCode");
    assert!(reset.instance.enabled, "reset must retain the activation");
    assert_eq!(reset.instance.version.as_deref(), Some("1.2.3"));
    assert!(reset.instance.accent_color.is_none());
    assert!(reset.instance.custom_models.is_empty());
    assert!(reset.instance.config_summary.unwrap().config_dir.is_none());

    let disabled: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"enabled": false}})),
    )
    .await;
    assert!(!disabled.instance.enabled);
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        listed
            .instances
            .iter()
            .any(|i| i.id == "opencode-acp" && !i.enabled)
    );
    let reset: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(reset_params()),
    )
    .await;
    assert!(!reset.instance.enabled);
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        listed
            .instances
            .iter()
            .any(|i| i.id == "opencode-acp" && !i.enabled)
    );
    let listed_copy = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-work")
        .unwrap();
    assert_eq!(listed_copy.display_name, "Work OpenCode");
    assert_eq!(listed_copy.accent_color, copy.instance.accent_color);
    assert_eq!(listed_copy.config_summary, copy.instance.config_summary);
    let deleted: AgentDeleteResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(json!({"instanceId": "opencode-work", "removeRegistryFiles": false})),
    )
    .await;
    assert!(deleted.deleted);
    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(activate()),
    )
    .await;
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        listed
            .instances
            .iter()
            .any(|i| i.id == "opencode-acp" && i.enabled)
    );
    assert!(!listed.instances.iter().any(|i| i.id == "opencode-work"));
    fixture.shutdown().await;
}

#[tokio::test]
async fn agent_configure_partial_patch_validation_disabled_guard_and_builtin_reset() {
    let fixture = Rfc06Fixture::new(None).await;

    // Invalid accentColor must be rejected cleanly.
    let bad_color_err = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude".to_owned()),
                display_name: None,
                config: json!({
                    "accentColor": "blue"
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(bad_color_err, ErrorCode::InvalidParams);

    // Customize the built-in Claude appearance and model preferences,
    // and literal `"default"` as defaultModelId (which must be filtered out).
    let configured: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude".to_owned()),
                display_name: Some("Claude Main".to_owned()),
                config: json!({
                    "accentColor": "#16a34a",
                    "customModels": ["my-custom-sonnet"],
                    "hiddenModels": ["haiku"],
                    "defaultModelId": "default"
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(configured.instance.customized);
    assert_eq!(configured.instance.accent_color.as_deref(), Some("#16A34A"));
    assert_eq!(configured.instance.custom_models, vec!["my-custom-sonnet"]);
    assert_eq!(configured.instance.hidden_models, vec!["haiku"]);
    assert!(
        configured
            .instance
            .models
            .iter()
            .any(|m| m.id == "my-custom-sonnet"),
        "customModels must be merged into option.models"
    );
    assert_ne!(
        configured.instance.default_model_id.as_deref(),
        Some("default"),
        "literal `default` must be filtered out of default_model_id"
    );

    let invalid = call_err(&fixture.dispatcher, desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId":"claude","agentId":"claude","config":{"serverPassword":"not-a-claude-setting"}}))).await;
    assert_eq!(invalid, ErrorCode::InvalidParams);

    // Partial patch setting ONLY `enabled: false` must preserve all other fields losslessly!
    let disabled: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude".to_owned()),
                display_name: None,
                config: json!({ "enabled": false }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(!disabled.instance.enabled);
    assert_eq!(disabled.instance.display_name, "Claude Main");
    assert_eq!(disabled.instance.accent_color.as_deref(), Some("#16A34A"));
    assert_eq!(disabled.instance.custom_models, vec!["my-custom-sonnet"]);
    assert_eq!(disabled.instance.hidden_models, vec!["haiku"]);
    // `thread.create` using a disabled instance MUST be rejected with AgentUnavailable!
    let proj_dir = fixture._temp_dir.path().join("proj");
    fs::create_dir_all(&proj_dir).expect("create project dir");
    let proj: ProjectAddResult = call_ok(
        &fixture.dispatcher,
        desktop_only::PROJECT_ADD,
        Some(
            serde_json::to_value(ProjectAddParams {
                root_path: proj_dir.to_string_lossy().into_owned(),
                name: Some("TestProj".to_owned()),
            })
            .expect("project add params"),
        ),
    )
    .await;

    let create_err = call_err(
        &fixture.dispatcher,
        shared::THREAD_CREATE,
        Some(
            serde_json::to_value(ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-disabled-agent".to_owned()),
                project_id: proj.project.id.clone(),
                worktree_id: None,
                instance_id: "claude".to_owned(),
                model_id: None,
                effort: None,
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: None,
                text: "Hello".to_owned(),
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            })
            .expect("thread.create params"),
        ),
    )
    .await;
    assert_eq!(create_err, ErrorCode::AgentUnavailable);

    let thread = fixture
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: proj.project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Paused agent".into(),
            default_agent_id: "claude".into(),
            default_instance_id: Some("claude".into()),
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("create bound thread");
    let run_error = call_err(
        &fixture.dispatcher,
        shared::RUN_START,
        Some(json!({"commandId": "cmd-disabled-continuation", "threadId": thread.id, "text": "Continue"})),
    ).await;
    assert_eq!(run_error, ErrorCode::AgentUnavailable);

    let reset: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId":"claude","agentId":"claude","config":{"resetToDefault": true}})),
    )
    .await;
    assert!(reset.instance.enabled);

    let after_reset: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let claude = after_reset
        .instances
        .iter()
        .find(|i| i.id == "claude")
        .expect("built-in claude still present after reset");
    assert!(!claude.customized);
    assert!(claude.enabled);
    assert!(claude.custom_models.is_empty());

    // Calling `agent.delete("claude")` again when uncustomized MUST fail with InvalidParams!
    let del_again = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(
            serde_json::to_value(AgentDeleteParams {
                instance_id: "claude".to_owned(),
                remove_registry_files: false,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(del_again, ErrorCode::InvalidParams);

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_isolated_oauth_full_lifecycle_ssh_trick_model_isolation_and_logout() {
    let fixture = Rfc06Fixture::new(None).await;
    let agy_log = fixture._temp_dir.path().join("agy-auth-lifecycle.jsonl");
    let agy_py = fixture._temp_dir.path().join("mock_agy_auth.py");
    let agy_bin = fixture.bin_dir.join("agy");

    write_python_wrapper(
        &agy_bin,
        &agy_py,
        &format!(
            r#"import json
import os
import pathlib
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{
        "argv": sys.argv[1:],
        "gemini_home": os.environ.get("GEMINI_HOME"),
        "ssh_connection": os.environ.get("SSH_CONNECTION"),
        "force_file_storage": os.environ.get("AGY_ACP_FORCE_FILE_STORAGE"),
        "disable_auto_update": os.environ.get("AGY_CLI_DISABLE_AUTO_UPDATE"),
        "display": os.environ.get("DISPLAY"),
        "gemini_api_key": os.environ.get("GEMINI_API_KEY"),
        "home": os.environ.get("HOME"),
    }}) + "\n")

args = sys.argv[1:]
if args == ["--version"]:
    print("agy 2.0.0")
    sys.exit(0)

if args == ["models"]:
    home = os.environ.get("HOME", "")
    gemini_home = os.environ.get("GEMINI_HOME", "")
    expected_gemini_home = str(pathlib.Path(home) / ".gemini")
    # Real `agy models` may read `GEMINI_HOME` ahead of `$HOME/.gemini`; assert it points
    # strictly to the isolated temp HOME's `.gemini` dir (never the original configDir!).
    tok_file = pathlib.Path(gemini_home) / "antigravity-cli" / "antigravity-oauth-token"
    if (
        os.environ.get("SSH_CONNECTION") == "127.0.0.1 0 127.0.0.1 0"
        and os.environ.get("AGY_ACP_FORCE_FILE_STORAGE") == "1"
        and gemini_home == expected_gemini_home
        and tok_file.is_file()
        and tok_file.read_text(encoding="utf-8").strip() == "tok-work-1"
    ):
        print("gemini-2.5-pro\tGemini 2.5 Pro")
        print("gemini-2.5-flash\tGemini 2.5 Flash")
    else:
        # Simulates global macOS Keychain models that MUST NEVER leak into an unauthenticated isolated profile!
        print("leaked-global-model\tLeaked Global Model")
    sys.exit(0)

if "--login" in args:
    if os.environ.get("SSH_CONNECTION") != "127.0.0.1 0 127.0.0.1 0":
        sys.stderr.write("missing SSH_CONNECTION trick\n")
        sys.exit(2)
    if os.environ.get("AGY_ACP_FORCE_FILE_STORAGE") != "1":
        sys.stderr.write("missing AGY_ACP_FORCE_FILE_STORAGE\n")
        sys.exit(2)
    if os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY"):
        sys.stderr.write("DISPLAY/WAYLAND_DISPLAY must be stripped\n")
        sys.exit(2)
    gemini_dir = None
    app_data_dir = None
    for idx, tok in enumerate(args):
        if tok == "--gemini-dir" and idx + 1 < len(args):
            gemini_dir = args[idx + 1]
        elif tok == "--app-data-dir" and idx + 1 < len(args):
            app_data_dir = args[idx + 1]
    if not gemini_dir or app_data_dir != "antigravity-acp":
        sys.stderr.write(f"missing --gemini-dir / --app-data-dir: {{args}}\n")
        sys.exit(2)

    print(
        "Open URL: https://accounts.google.com/o/oauth2/auth"
        "?client_id=agy&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback"
        "&response_type=code&state=agy-state-42",
        flush=True,
    )
    resp_line = sys.stdin.readline().strip()
    if "4%2F0ValidCode" not in resp_line and "4/0ValidCode" not in resp_line:
        sys.stderr.write(f"unexpected auth code response: {{resp_line}}\n")
        sys.exit(3)

    tok_dst = pathlib.Path(gemini_dir) / app_data_dir / "antigravity-oauth-token"
    tok_dst.parent.mkdir(parents=True, exist_ok=True)
    tok_dst.write_text("tok-work-1", encoding="utf-8")
    print("Login succeeded", flush=True)
    sys.exit(0)

# Standard ACP session handshake
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "agy", "version": "2.0.0"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "agy-sess-1",
                "models": {{"availableModels": [{{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}}]}},
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            agy_log.display()
        ),
    );

    // 1. Create `antigravity-work` with `isolatedProfile: true` and Vertex GCP metadata.
    let created: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-work".to_owned()),
                display_name: Some("Antigravity · Work".to_owned()),
                config: json!({
                    "presetId": "antigravity-acp",
                    "accentColor": "#22C55E",
                    "isolatedProfile": true,
                    "gcpProject": "my-vertex-proj",
                    "gcpLocation": "us-central1",
                }),
            })
            .expect("configure params"),
        ),
    )
    .await;

    let allocated_dir = PathBuf::from(
        created
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.config_dir.as_deref())
            .expect("isolatedProfile: true must auto-allocate configDir"),
    );
    assert!(
        allocated_dir.starts_with(fixture.profile_path.join("instances/antigravity")),
        "expected managed dir under <profileDir>/instances/antigravity, got {}",
        allocated_dir.display()
    );
    assert_eq!(
        created
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.gcp_project.as_deref()),
        Some("my-vertex-proj")
    );
    assert_eq!(
        created
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.gcp_location.as_deref()),
        Some("us-central1")
    );

    // Verify `antigravity-acp/settings.json` was atomically written with `auth.type` + `gcp`.
    let agy_settings: Value = serde_json::from_str(
        &fs::read_to_string(
            allocated_dir
                .join(ANTIGRAVITY_APP_DATA_DIR)
                .join("settings.json"),
        )
        .expect("read antigravity settings.json"),
    )
    .expect("parse antigravity settings.json");
    assert_eq!(agy_settings["auth"]["type"], "oauth-personal");
    assert_eq!(agy_settings["gcp"]["project"], "my-vertex-proj");
    assert_eq!(agy_settings["gcp"]["location"], "us-central1");

    // 2. CRITICAL: Before login, `antigravity-work` MUST report `Unauthenticated` with EMPTY models
    //    (NEVER leaking `leaked-global-model` from global macOS Keychain!), while default
    //    un-isolated `antigravity-acp` still works normally.
    assert_eq!(
        created.instance.auth_state,
        Some(AgentAuthState::Unauthenticated)
    );
    assert!(created.instance.can_sign_in);
    assert!(!created.instance.can_sign_out);
    assert!(
        created.instance.models.is_empty(),
        "unauthenticated isolated Antigravity must NOT leak global keychain models: {:?}",
        created.instance.models
    );

    activate_legacy_antigravity(&fixture).await;
    let before_login: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let default_agy = before_login
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .expect("default antigravity coexists");
    assert_eq!(
        default_agy.auth_summary.as_deref(),
        Some("沿用本机 agy 登录")
    );
    assert_eq!(default_agy.auth_state, Some(AgentAuthState::Authenticated));
    assert!(!default_agy.can_sign_in);
    assert!(!default_agy.can_sign_out);
    let work_before = before_login
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("antigravity-work listed");
    assert!(work_before.models.is_empty());

    // 3. `agent.authStart` captures the validated Google OAuth URL -> `AwaitingCode`.
    let started: AgentAuthStatusResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_AUTH_START,
        Some(
            serde_json::to_value(AgentAuthStartParams {
                instance_id: "antigravity-work".to_owned(),
            })
            .expect("authStart params"),
        ),
    )
    .await;
    assert_eq!(started.instance_id, "antigravity-work");
    assert_eq!(started.phase, AgentAuthPhase::AwaitingCode);
    assert!(
        started
            .auth_url
            .as_deref()
            .is_some_and(|u| u.starts_with("https://accounts.google.com/o/oauth2/auth?")),
        "expected validated Google OAuth URL, got {:?}",
        started.auth_url
    );

    // 4. Reject invalid `agent.authRespond` inputs (mismatched state & newline injection).
    assert_eq!(
        call_err(
            &fixture.dispatcher,
            desktop_only::AGENT_AUTH_RESPOND,
            Some(
                serde_json::to_value(AgentAuthRespondParams {
                    login_session_id: started.login_session_id.clone(),
                    code:
                        "https://antigravity.google/oauth-callback?code=4%2F0ValidCode&state=WRONG"
                            .to_owned(),
                })
                .expect("bad state params"),
            ),
        )
        .await,
        ErrorCode::InvalidParams
    );
    assert_eq!(
        call_err(
            &fixture.dispatcher,
            desktop_only::AGENT_AUTH_RESPOND,
            Some(
                serde_json::to_value(AgentAuthRespondParams {
                    login_session_id: started.login_session_id.clone(),
                    code: "4/0ValidCode\ninjected".to_owned(),
                })
                .expect("newline params"),
            ),
        )
        .await,
        ErrorCode::InvalidParams
    );

    // 5. Submit valid callback URL -> `Succeeded` + isolated token persisted + models unlocked!
    let completed: AgentAuthStatusResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_AUTH_RESPOND,
        Some(
            serde_json::to_value(AgentAuthRespondParams {
                login_session_id: started.login_session_id.clone(),
                code: "https://antigravity.google/oauth-callback?code=4%2F0ValidCode&state=agy-state-42"
                    .to_owned(),
            })
            .expect("respond params"),
        ),
    )
    .await;
    assert_eq!(completed.phase, AgentAuthPhase::Succeeded);
    assert_eq!(completed.auth_state, Some(AgentAuthState::Authenticated));
    assert!(
        allocated_dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE)
            .is_file(),
        "isolated antigravity-oauth-token must be written inside configDir"
    );

    let after_login: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let work_after = after_login
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("antigravity-work after login");
    assert_eq!(work_after.auth_state, Some(AgentAuthState::Authenticated));
    assert!(work_after.can_sign_out);
    let model_ids: Vec<&str> = work_after.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        model_ids,
        vec!["gemini-2.5-pro", "gemini-2.5-flash"],
        "authenticated isolated Antigravity must discover models using ONLY its staged token"
    );
    let lifecycle_logs: Vec<Value> = fs::read_to_string(&agy_log)
        .expect("read agy lifecycle log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse lifecycle log entry"))
        .collect();
    let allocated_str = allocated_dir.to_string_lossy();
    assert!(
        lifecycle_logs.iter().any(|entry| {
            let is_models = entry["argv"] == json!(["models"]);
            let is_isolated_ssh =
                entry["ssh_connection"].as_str() == Some(ANTIGRAVITY_SSH_CONNECTION_TRICK);
            let home = entry["home"].as_str().unwrap_or_default();
            let gemini_home = entry["gemini_home"].as_str().unwrap_or_default();
            is_models
                && is_isolated_ssh
                && !home.is_empty()
                && gemini_home != allocated_str.as_ref()
                && gemini_home == format!("{home}/.gemini")
        }),
        "isolated `agy models` fast-path must point GEMINI_HOME to `<temp_home>/.gemini`, got {lifecycle_logs:?}"
    );

    // 6. `agent.authLogout` removes the isolated token and immediately invalidates cached models!
    let logged_out: AgentAuthLogoutResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_AUTH_LOGOUT,
        Some(
            serde_json::to_value(AgentAuthLogoutParams {
                instance_id: "antigravity-work".to_owned(),
            })
            .expect("logout params"),
        ),
    )
    .await;
    assert!(logged_out.logged_out);
    assert_eq!(logged_out.auth_state, AgentAuthState::Unauthenticated);
    assert!(
        !allocated_dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE)
            .exists()
    );

    let after_logout: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let work_logged_out = after_logout
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("antigravity-work after logout");
    assert_eq!(
        work_logged_out.auth_state,
        Some(AgentAuthState::Unauthenticated)
    );
    assert!(!work_logged_out.can_sign_out);
    assert!(
        work_logged_out.models.is_empty(),
        "logout must immediately bust cached models and avoid global keychain fallback"
    );

    // 7. `agent.delete` cleans up Host-managed `<profileDir>/instances/antigravity/antigravity-work`.
    let del: AgentDeleteResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(
            serde_json::to_value(AgentDeleteParams {
                instance_id: "antigravity-work".to_owned(),
                remove_registry_files: false,
            })
            .expect("delete params"),
        ),
    )
    .await;
    assert!(del.deleted);
    assert!(
        !allocated_dir.exists(),
        "Host-managed isolated directory must be removed when deleting custom instance"
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_api_key_mode_and_default_cli_login_remain_separate() {
    let fixture = Rfc06Fixture::new(None).await;
    let agy_log = fixture._temp_dir.path().join("agy-apikey.jsonl");
    let agy_py = fixture._temp_dir.path().join("mock_agy_apikey.py");
    let agy_bin = fixture.bin_dir.join("agy");

    write_python_wrapper(
        &agy_bin,
        &agy_py,
        &format!(
            r#"import json
import os
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{
        "argv": sys.argv[1:],
        "gemini_home": os.environ.get("GEMINI_HOME"),
        "ssh_connection": os.environ.get("SSH_CONNECTION"),
        "gemini_api_key": os.environ.get("GEMINI_API_KEY"),
    }}) + "\n")

args = sys.argv[1:]
if args == ["--version"]:
    print("agy 2.0.1")
    sys.exit(0)
if args == ["models"]:
    print("should-not-use-cli-models\tShould Not Use CLI Models")
    sys.exit(0)
if "--login" in args:
    print(
        "https://accounts.google.com/o/oauth2/auth"
        "?client_id=agy&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback"
        "&response_type=code&state=default-state-1",
        flush=True,
    )
    sys.stdin.readline()
    sys.exit(0)

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "agy", "version": "2.0.1"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "agy-key-sess",
                "models": {{"availableModels": [{{"modelId": "gemini-2.5-pro-api", "name": "Gemini 2.5 Pro API"}}]}},
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            agy_log.display()
        ),
    );

    // 1. Configure `antigravity-api` with `authMethodId: "gemini-api-key"` + `secretEnv.GEMINI_API_KEY`
    //    WITHOUT specifying `configDir` — Host must auto-allocate an isolated profile, write
    //    `settings.json` without plaintext keys, omit `SSH_CONNECTION`, and discover via ACP session!
    let configured: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-api".to_owned()),
                display_name: Some("Antigravity · API Key".to_owned()),
                config: json!({
                    "presetId": "antigravity-acp",
                    "authMethodId": "gemini-api-key",
                    "secretEnv": {
                        "GEMINI_API_KEY": "gk-super-secret-999"
                    }
                }),
            })
            .expect("configure api key params"),
        ),
    )
    .await;

    assert_eq!(
        configured.instance.auth_state,
        Some(AgentAuthState::Configured)
    );
    assert!(!configured.instance.can_sign_in);
    assert!(!configured.instance.can_sign_out);
    let api_dir = PathBuf::from(
        configured
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.config_dir.as_deref())
            .expect("gemini-api-key mode must auto-allocate configDir"),
    );
    let settings_raw =
        fs::read_to_string(api_dir.join(ANTIGRAVITY_APP_DATA_DIR).join("settings.json"))
            .expect("read api key settings.json");
    assert!(
        !settings_raw.contains("gk-super-secret-999"),
        "settings.json must NEVER contain plaintext API key: {settings_raw}"
    );
    let settings_json: Value = serde_json::from_str(&settings_raw).expect("parse settings.json");
    assert_eq!(settings_json["auth"]["type"], "gemini-api-key");

    let model_ids: Vec<&str> = configured
        .instance
        .models
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        model_ids,
        vec!["gemini-2.5-pro-api"],
        "gemini-api-key mode must discover models via isolated ACP session (not global `agy models`)"
    );

    let log_entries: Vec<Value> = fs::read_to_string(&agy_log)
        .expect("read agy log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse log line"))
        .collect();
    assert!(
        log_entries.iter().any(|e| {
            e["gemini_api_key"].as_str() == Some("gk-super-secret-999")
                && e["ssh_connection"].is_null()
                && e["gemini_home"].as_str() == Some(api_dir.to_string_lossy().as_ref())
        }),
        "expected ACP spawn with GEMINI_API_KEY and no SSH_CONNECTION, got {log_entries:?}"
    );

    activate_legacy_antigravity(&fixture).await;
    let error = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_AUTH_START,
        Some(json!({"instanceId": "antigravity"})),
    )
    .await;
    assert_eq!(error, ErrorCode::InvalidParams);
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let default_agy = listed
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .unwrap();
    assert!(!default_agy.can_sign_in);
    let summary = default_agy.config_summary.as_ref().unwrap();
    assert!(summary.config_dir.is_none());
    assert_eq!(summary.args, ["acp"]);
    assert!(
        !fixture
            .profile_path
            .join("instances/antigravity/antigravity")
            .exists()
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_mode_switch_strips_stale_api_keys_oauth_business_parity_and_builtin_claude_logout()
 {
    let fixture = Rfc06Fixture::new(None).await;
    let agy_log = fixture._temp_dir.path().join("agy-mode-switch.jsonl");
    let agy_py = fixture._temp_dir.path().join("mock_agy_switch.py");
    let agy_bin = fixture.bin_dir.join("agy");

    write_python_wrapper(
        &agy_bin,
        &agy_py,
        &format!(
            r#"import json
import os
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{
        "argv": sys.argv[1:],
        "gemini_home": os.environ.get("GEMINI_HOME"),
        "ssh_connection": os.environ.get("SSH_CONNECTION"),
        "force_file_storage": os.environ.get("AGY_ACP_FORCE_FILE_STORAGE"),
        "gemini_api_key": os.environ.get("GEMINI_API_KEY"),
        "google_api_key": os.environ.get("GOOGLE_API_KEY"),
        "api_key": os.environ.get("ANTHROPIC_API_KEY"),
    }}) + "\n")

args = sys.argv[1:]
if args == ["--version"]:
    print("agy 2.0.2")
    sys.exit(0)
if args == ["models"]:
    print("leaked-cli-models\tLeaked CLI Models")
    sys.exit(0)

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "agy", "version": "2.0.2"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "agy-switch-sess",
                "models": {{"availableModels": [{{"modelId": "gemini-2.5-enterprise", "name": "Gemini 2.5 Enterprise"}}]}},
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            agy_log.display()
        ),
    );

    let read_acp_logs = |path: &PathBuf| -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<Value>(l).expect("parse log entry"))
            .filter(|e| {
                e["argv"]
                    .as_array()
                    .is_some_and(|a| a.first().and_then(Value::as_str) == Some("acp"))
            })
            .collect()
    };

    // 0. Un-customized built-in `claude`: `agent.authLogout` must return `InvalidParams` (never `NotFound`),
    //    matching `agent.authStart` semantics.
    assert_eq!(
        call_err(
            &fixture.dispatcher,
            desktop_only::AGENT_AUTH_LOGOUT,
            Some(
                serde_json::to_value(AgentAuthLogoutParams {
                    instance_id: "claude".to_owned(),
                })
                .expect("claude logout params"),
            ),
        )
        .await,
        ErrorCode::InvalidParams
    );

    // 1. Configure `antigravity-switch` in `gemini-api-key` mode with BOTH GEMINI_API_KEY and
    //    GOOGLE_API_KEY in `secretEnv` -> only GEMINI_API_KEY reaches the ACP child process.
    let cfg_api: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-switch".to_owned()),
                display_name: Some("Antigravity · Switch".to_owned()),
                config: json!({
                    "presetId": "antigravity-acp",
                    "authMethodId": "gemini-api-key",
                    "secretEnv": {
                        "GEMINI_API_KEY": "gk-gemini-stale",
                        "GOOGLE_API_KEY": "gk-platform-stale"
                    }
                }),
            })
            .expect("configure gemini-api-key"),
        ),
    )
    .await;
    let switch_dir = PathBuf::from(
        cfg_api
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.config_dir.as_deref())
            .expect("configDir allocated"),
    );
    let _probe_api: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("antigravity-switch".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("probe api"),
        ),
    )
    .await;
    let api_logs = read_acp_logs(&agy_log);
    let last_api = api_logs.last().expect("api probe log");
    assert_eq!(last_api["gemini_api_key"].as_str(), Some("gk-gemini-stale"));
    assert!(last_api["google_api_key"].is_null());
    assert!(last_api["ssh_connection"].is_null());
    assert!(last_api["force_file_storage"].is_null());

    // 2. Switch to `oauth-personal` WITHOUT clearing `secretEnv`: stale keys MUST be stripped,
    //    `SSH_CONNECTION` + `AGY_ACP_FORCE_FILE_STORAGE=1` MUST be injected, and models MUST stay
    //    empty while unauthenticated!
    fs::write(&agy_log, "").expect("reset agy log");
    let cfg_personal: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-switch".to_owned()),
                display_name: None,
                config: json!({
                    "authMethodId": "oauth-personal",
                }),
            })
            .expect("switch to oauth-personal"),
        ),
    )
    .await;
    assert_eq!(
        cfg_personal.instance.auth_state,
        Some(AgentAuthState::Unauthenticated)
    );
    assert!(
        cfg_personal.instance.models.is_empty(),
        "unauthenticated oauth-personal must return empty models: {:?}",
        cfg_personal.instance.models
    );
    let _probe_personal: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("antigravity-switch".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("probe personal"),
        ),
    )
    .await;
    let personal_logs = read_acp_logs(&agy_log);
    let last_personal = personal_logs.last().expect("personal probe log");
    assert!(last_personal["gemini_api_key"].is_null());
    assert!(last_personal["google_api_key"].is_null());
    assert_eq!(
        last_personal["ssh_connection"].as_str(),
        Some(ANTIGRAVITY_SSH_CONNECTION_TRICK)
    );
    assert_eq!(last_personal["force_file_storage"].as_str(), Some("1"));

    // 3. Switch to `oauth-business` WITHOUT clearing `secretEnv`:
    //    (a) Before login (no token file): models MUST be empty (anti-keychain-leak guard) and
    //        ACP subprocess receives `SSH_CONNECTION` + `AGY_ACP_FORCE_FILE_STORAGE=1` with zero API keys.
    fs::write(&agy_log, "").expect("reset agy log");
    let cfg_biz: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-switch".to_owned()),
                display_name: None,
                config: json!({
                    "authMethodId": "oauth-business",
                    "gcpProject": "corp-vertex",
                }),
            })
            .expect("switch to oauth-business"),
        ),
    )
    .await;
    assert!(
        cfg_biz.instance.models.is_empty(),
        "unauthenticated oauth-business must NOT leak global keychain models: {:?}",
        cfg_biz.instance.models
    );
    let _probe_biz: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("antigravity-switch".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("probe biz"),
        ),
    )
    .await;
    let biz_logs = read_acp_logs(&agy_log);
    let last_biz = biz_logs.last().expect("biz probe log");
    assert!(last_biz["gemini_api_key"].is_null());
    assert!(last_biz["google_api_key"].is_null());
    assert_eq!(
        last_biz["ssh_connection"].as_str(),
        Some(ANTIGRAVITY_SSH_CONNECTION_TRICK)
    );
    assert_eq!(last_biz["force_file_storage"].as_str(), Some("1"));

    //    (b) Once isolated `antigravity-oauth-token` exists, `oauth-business` discovers models
    //        via isolated ACP session (NOT `agy models`), preserving file-storage isolation!
    fs::write(&agy_log, "").expect("reset agy log");
    let biz_tok = switch_dir
        .join(ANTIGRAVITY_APP_DATA_DIR)
        .join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
    fs::write(&biz_tok, "tok-biz-1").expect("write oauth-business token");
    let listed_biz: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let biz_inst = listed_biz
        .instances
        .iter()
        .find(|i| i.id == "antigravity-switch")
        .expect("antigravity-switch listed");
    assert_eq!(biz_inst.auth_state, Some(AgentAuthState::Authenticated));
    let biz_model_ids: Vec<&str> = biz_inst.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        biz_model_ids,
        vec!["gemini-2.5-enterprise"],
        "authenticated oauth-business must discover models over isolated ACP session (not `agy models`)"
    );

    // 4. Switch to `agent-platform`: keeps GOOGLE_API_KEY, strips GEMINI_API_KEY & SSH trick.
    fs::write(&agy_log, "").expect("reset agy log");
    let _cfg_plat: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-switch".to_owned()),
                display_name: None,
                config: json!({
                    "authMethodId": "agent-platform",
                }),
            })
            .expect("switch to agent-platform"),
        ),
    )
    .await;
    let _probe_plat: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("antigravity-switch".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("probe platform"),
        ),
    )
    .await;
    let plat_logs = read_acp_logs(&agy_log);
    let last_plat = plat_logs.last().expect("platform probe log");
    assert!(last_plat["gemini_api_key"].is_null());
    assert_eq!(
        last_plat["google_api_key"].as_str(),
        Some("gk-platform-stale")
    );
    assert!(last_plat["ssh_connection"].is_null());
    assert!(last_plat["force_file_storage"].is_null());

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn claude_and_codex_per_instance_isolated_oauth_shadow_home_and_api_gateway() {
    let temp_dir = TempDir::new().expect("temp dir");
    let profile_path = temp_dir.path().join("profile");
    let bin_dir = temp_dir.path().join("bin");
    let native_claude_dir = temp_dir.path().join("native-claude");
    let native_codex_dir = temp_dir.path().join("native-codex");
    fs::create_dir_all(&profile_path).expect("profile dir");
    fs::create_dir_all(&bin_dir).expect("bin dir");
    fs::create_dir_all(native_claude_dir.join("skills")).expect("claude skills");
    fs::write(native_claude_dir.join("CLAUDE.md"), "# Native Claude\n").expect("CLAUDE.md");
    fs::create_dir_all(native_codex_dir.join("sessions")).expect("codex sessions");
    fs::write(native_codex_dir.join("config.toml"), "model = \"gpt-5\"\n").expect("config.toml");
    fs::write(
        native_codex_dir.join("auth.json"),
        r#"{"OPENAI_API_KEY":"native-key-do-not-touch"}"#,
    )
    .expect("native codex auth.json");

    let claude_probe_dump = temp_dir.path().join("claude-probe-env.txt");
    let mock_claude = bin_dir.join("claude");
    write_executable(
        &mock_claude,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.250 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "Open https://claude.ai/oauth/authorize?state=claude-work-1"
  mkdir -p "$CLAUDE_CONFIG_DIR"
  printf '{{"token":"isolated-claude-token"}}\n' > "$CLAUDE_CONFIG_DIR/.credentials.json"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -n "$CLAUDE_CONFIG_DIR" ] && [ -f "$CLAUDE_CONFIG_DIR/.credentials.json" ]; then
    echo '{{"loggedIn":true,"authMethod":"oauth","subscriptionType":"max","email":"work@example.com"}}'
    exit 0
  fi
  echo '{{"loggedIn":false}}'
  exit 1
fi
printf "BASE=%s\nTOKEN=%s\nAPIKEY=<%s>\nCFGDIR=%s\n" \
  "$ANTHROPIC_BASE_URL" "$ANTHROPIC_AUTH_TOKEN" "$ANTHROPIC_API_KEY" "$CLAUDE_CONFIG_DIR" \
  > "{}"
IFS= read -r line
after="${{line#*\"request_id\":\"}}"
req_id="${{after%%\"*}}"
printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"models":[{{"value":"glm-4.7","displayName":"GLM 4.7"}}]}}}}}}\n' "$req_id"
exit 0
"#,
            claude_probe_dump.display()
        ),
    );

    let mock_codex = bin_dir.join("codex");
    write_executable(
        &mock_codex,
        r#"#!/bin/sh
if [ "$1" = "login" ] && [ "$2" = "status" ]; then
  [ -f "$CODEX_HOME/auth.json" ] && exit 0 || exit 1
fi
if [ "$1" = "login" ]; then
  echo "Open https://auth.openai.com/authorize?state=codex-1"
  mkdir -p "$CODEX_HOME"
  printf '{"tokens":{"access_token":"tok-codex-work"}}\n' > "$CODEX_HOME/auth.json"
  exit 0
fi
exit 0
"#,
    );

    let mock_codex_acp = bin_dir.join("codex-acp");
    write_executable(
        &mock_codex_acp,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "codex-acp 0.4.0"
  exit 0
fi
exit 0
"#,
    );

    let settings_store = SettingsStore::in_profile_dir(&profile_path);
    let master_key = MasterKey::from_bytes([0x51; 32]);
    let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite");
    let checkpoints = CheckpointEngine::new(GitCli::new());
    let registry = AgentRegistry::new();
    registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
    registry.register(Arc::new(AcpAdapter::new()) as Arc<dyn AgentAdapter>);

    let transport = Arc::new(
        TransportService::start(
            TransportConfig {
                default_host_name: "Per-Instance Auth Test Host".to_owned(),
                lan: None,
                handshake_step_timeout: Duration::from_secs(5),
                ..TransportConfig::default()
            },
            settings_store.clone(),
            master_key.clone(),
            Arc::new(NoopReadySessionHandler),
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
    host_config.profile_dir = profile_path.clone();
    let isolated_path = OsString::from(bin_dir.as_os_str());
    let mut deps = DesktopRpcDeps::from_host_components(
        &host_config,
        storage.clone(),
        scheduler.clone(),
        Arc::clone(&transport),
        settings_store.clone(),
        master_key.clone(),
        None,
    );
    deps.effective_path = Some(isolated_path.clone());
    let instance_auth = InstanceAuthManager::with_scan_roots(
        profile_path.clone(),
        ProcessTreeRegistry::new(&profile_path),
        Some(isolated_path.clone()),
        InstanceScanRoots {
            claude_native_dir: Some(native_claude_dir.clone()),
            codex_native_dir: Some(native_codex_dir.clone()),
            gemini_native_dir: Some(temp_dir.path().join("empty-gemini")),
            opencode_data_dir: Some(temp_dir.path().join("empty-opencode")),
            claude_cli_override: Some(mock_claude.clone()),
            codex_cli_override: Some(mock_codex.clone()),
            agy_cli_override: None,
        },
    );
    deps.instance_auth = instance_auth.clone();
    let desktop = DesktopRpcDispatcher::new(deps);

    let sync_cfg = InstanceSyncConfig {
        settings_store: settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(&profile_path, master_key),
        profile_dir: profile_path.clone(),
        effective_path: Some(isolated_path),
        instance_auth: Some(instance_auth),
        disable_ambient_cli_discovery: false,
    };
    let mobile = MobileRpcDispatcher::new(
        storage.clone(),
        scheduler.clone(),
        Arc::clone(transport.device_store()),
        MobileRpcConfig {
            runtime_name: "per-instance-mobile".to_owned(),
            instances: load_mobile_agent_instances(&sync_cfg),
            ..MobileRpcConfig::default()
        },
    );
    let role_dispatcher = RoleRpcDispatcher::new_with_scheduler(
        desktop,
        mobile.clone(),
        &scheduler,
        Some(sync_cfg.clone()),
    );

    // 1. Claude API Gateway instance (`ANTHROPIC_AUTH_TOKEN` + `ANTHROPIC_BASE_URL` -> auto `ANTHROPIC_API_KEY=""`).
    let glm_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "cfg-glm",
            desktop_only::AGENT_CONFIGURE,
            Some(
                serde_json::to_value(AgentConfigureParams {
                    agent_id: "claude".to_owned(),
                    instance_id: Some("claude-glm".to_owned()),
                    display_name: Some("Claude · GLM".to_owned()),
                    config: json!({
                        "isolatedProfile": true,
                        "accentColor": "#2563EB",
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://open.bigmodel.cn/api/anthropic"
                        },
                        "secretEnv": {
                            "ANTHROPIC_AUTH_TOKEN": "glm-secret-token"
                        }
                    }),
                })
                .expect("glm params"),
            ),
        ))
        .await;
    let glm_res: AgentConfigureResult = match glm_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode glm"),
        other => panic!("expected success configuring claude-glm, got {other:?}"),
    };
    assert_eq!(
        glm_res.instance.auth_state,
        Some(AgentAuthState::Configured)
    );
    assert!(!glm_res.instance.can_sign_in);

    let probe_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "probe-glm",
            desktop_only::AGENT_PROBE,
            Some(
                serde_json::to_value(AgentProbeParams {
                    instance_id: Some("claude-glm".to_owned()),
                    agent_id: None,
                    draft_config: None,
                })
                .expect("probe params"),
            ),
        ))
        .await;
    let probe_res: AgentProbeResult = match probe_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode probe"),
        other => panic!("expected success probing claude-glm, got {other:?}"),
    };
    assert!(
        probe_res.probe.ok,
        "claude-glm probe must succeed: {:?}",
        probe_res.probe
    );
    let dumped = fs::read_to_string(&claude_probe_dump).expect("read claude probe dump");
    assert!(dumped.contains("BASE=https://open.bigmodel.cn/api/anthropic"));
    assert!(dumped.contains("TOKEN=glm-secret-token"));
    assert!(
        dumped.contains("APIKEY=<>"),
        "Claude gateway must inject empty ANTHROPIC_API_KEY=\"\" guard: {dumped}"
    );
    assert!(
        dumped.contains("instances/claude/claude-glm"),
        "Claude gateway must pass isolated CLAUDE_CONFIG_DIR: {dumped}"
    );

    // 2. Claude isolated OAuth instance (`agent.authStart` -> `Succeeded` -> `agent.authLogout`).
    let _claude_work = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "cfg-claude-work",
            desktop_only::AGENT_CONFIGURE,
            Some(
                serde_json::to_value(AgentConfigureParams {
                    agent_id: "claude".to_owned(),
                    instance_id: Some("claude-work".to_owned()),
                    display_name: Some("Claude · Work".to_owned()),
                    config: json!({
                        "isolatedProfile": true,
                    }),
                })
                .expect("claude-work params"),
            ),
        ))
        .await;

    let claude_start_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "auth-claude-start",
            desktop_only::AGENT_AUTH_START,
            Some(
                serde_json::to_value(AgentAuthStartParams {
                    instance_id: "claude-work".to_owned(),
                })
                .expect("authStart params"),
            ),
        ))
        .await;
    let claude_started: AgentAuthStatusResult = match claude_start_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode authStart"),
        other => panic!("expected claude-work authStart success, got {other:?}"),
    };
    let mut claude_succeeded = claude_started.phase == AgentAuthPhase::Succeeded;
    for _ in 0..40 {
        if claude_succeeded {
            break;
        }
        let st_reply = role_dispatcher
            .dispatch_local(RpcRequest::new(
                "auth-claude-status",
                desktop_only::AGENT_AUTH_STATUS,
                Some(
                    serde_json::to_value(AgentAuthStatusParams {
                        login_session_id: claude_started.login_session_id.clone(),
                    })
                    .expect("status params"),
                ),
            ))
            .await;
        if let RpcMessage::Success(ok) = st_reply
            && let Ok(st) = serde_json::from_value::<AgentAuthStatusResult>(ok.result)
            && st.phase == AgentAuthPhase::Succeeded
        {
            claude_succeeded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        claude_succeeded,
        "claude-work isolated OAuth login must succeed"
    );

    let claude_logout_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "auth-claude-logout",
            desktop_only::AGENT_AUTH_LOGOUT,
            Some(
                serde_json::to_value(AgentAuthLogoutParams {
                    instance_id: "claude-work".to_owned(),
                })
                .expect("logout params"),
            ),
        ))
        .await;
    let claude_logout: AgentAuthLogoutResult = match claude_logout_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode logout"),
        other => panic!("expected claude-work logout success, got {other:?}"),
    };
    assert!(claude_logout.logged_out);
    assert_eq!(claude_logout.auth_state, AgentAuthState::Unauthenticated);

    // 3. Codex Shadow Home instance (`useShadowHome: true` -> symlinked sessions + private auth.json).
    let codex_cfg_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "cfg-codex-work",
            desktop_only::AGENT_CONFIGURE,
            Some(
                serde_json::to_value(AgentConfigureParams {
                    agent_id: "acp".to_owned(),
                    instance_id: Some("codex-work".to_owned()),
                    display_name: Some("Codex · Work".to_owned()),
                    config: json!({
                        "presetId": "codex-acp",
                        "useShadowHome": true,
                    }),
                })
                .expect("codex-work params"),
            ),
        ))
        .await;
    let codex_res: AgentConfigureResult = match codex_cfg_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode codex-work"),
        other => panic!("expected codex-work configure success, got {other:?}"),
    };
    let shadow_dir = PathBuf::from(
        codex_res
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.shadow_home.as_deref())
            .expect("useShadowHome: true must auto-allocate shadowHome"),
    );
    assert!(shadow_dir.starts_with(profile_path.join("instances/codex")));
    assert!(
        fs::symlink_metadata(shadow_dir.join("sessions"))
            .expect("sessions symlink")
            .file_type()
            .is_symlink()
    );
    assert!(
        !shadow_dir.join("auth.json").exists(),
        "shadow home must not inherit native auth.json before login"
    );

    let codex_start_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "auth-codex-start",
            desktop_only::AGENT_AUTH_START,
            Some(
                serde_json::to_value(AgentAuthStartParams {
                    instance_id: "codex-work".to_owned(),
                })
                .expect("codex authStart params"),
            ),
        ))
        .await;
    let codex_started: AgentAuthStatusResult = match codex_start_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode codex start"),
        other => panic!("expected codex authStart success, got {other:?}"),
    };
    let mut codex_succeeded = codex_started.phase == AgentAuthPhase::Succeeded;
    for _ in 0..40 {
        if codex_succeeded {
            break;
        }
        let st_reply = role_dispatcher
            .dispatch_local(RpcRequest::new(
                "auth-codex-status",
                desktop_only::AGENT_AUTH_STATUS,
                Some(
                    serde_json::to_value(AgentAuthStatusParams {
                        login_session_id: codex_started.login_session_id.clone(),
                    })
                    .expect("codex status params"),
                ),
            ))
            .await;
        if let RpcMessage::Success(ok) = st_reply
            && let Ok(st) = serde_json::from_value::<AgentAuthStatusResult>(ok.result)
            && st.phase == AgentAuthPhase::Succeeded
        {
            codex_succeeded = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(codex_succeeded, "codex-work shadow home login must succeed");
    assert!(shadow_dir.join("auth.json").is_file());

    // Logout removes shadow home `auth.json` while keeping native `~/.codex/auth.json` untouched!
    let codex_logout_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "auth-codex-logout",
            desktop_only::AGENT_AUTH_LOGOUT,
            Some(
                serde_json::to_value(AgentAuthLogoutParams {
                    instance_id: "codex-work".to_owned(),
                })
                .expect("codex logout params"),
            ),
        ))
        .await;
    let codex_logout: AgentAuthLogoutResult = match codex_logout_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode codex logout"),
        other => panic!("expected codex logout success, got {other:?}"),
    };
    assert!(codex_logout.logged_out);
    assert!(!shadow_dir.join("auth.json").exists());
    assert!(
        native_codex_dir.join("auth.json").is_file(),
        "native Codex auth.json must NEVER be touched by shadow-home logout"
    );

    // 4. Verify Mobile catalog sync carries isolated env + fingerprints without leaking host paths!
    let synced_mobile = load_mobile_agent_instances(&sync_cfg);
    let mob_glm = synced_mobile
        .iter()
        .find(|i| i.id == "claude-glm")
        .expect("mobile claude-glm");
    assert_eq!(
        mob_glm
            .launch_config
            .env
            .get("ANTHROPIC_API_KEY")
            .map(String::as_str),
        Some("")
    );
    assert!(mob_glm.launch_config.account_fingerprint.is_some());

    let mob_codex = synced_mobile
        .iter()
        .find(|i| i.id == "codex-work")
        .expect("mobile codex-work");
    assert_eq!(
        mob_codex
            .launch_config
            .env
            .get("CODEX_HOME")
            .map(String::as_str),
        Some(shadow_dir.to_string_lossy().as_ref())
    );

    let mobile_peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("mob-auth-1".to_owned()),
        device_name: "Phone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        capabilities: vec!["status".to_owned()],
    };
    let draft_reply = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new("mob-draft", shared::THREAD_DRAFT_OPTIONS, None),
        )
        .await;
    let raw_draft = serde_json::to_string(&draft_reply).expect("serialize mobile draft");
    assert!(
        !raw_draft.contains(&profile_path.to_string_lossy().to_string()),
        "Mobile thread.draftOptions must never leak host profile_path: {raw_draft}"
    );
    assert!(
        !raw_draft.contains("glm-secret-token"),
        "Mobile thread.draftOptions must never leak sealed secrets: {raw_draft}"
    );

    role_dispatcher.shutdown().await;
    transport.shutdown(None).await;
    scheduler.shutdown().await;
    storage.shutdown().await.expect("shutdown db");
}

#[cfg(unix)]
#[tokio::test]
async fn agent_list_and_mobile_draft_options_discover_models_for_opencode_and_antigravity_presets()
{
    let fixture = Rfc06Fixture::new(None).await;

    // Mock `opencode` supporting `opencode models` (2.x plain + MiMo window suffix) and `opencode acp`.
    let opencode_refresh_marker = fixture._temp_dir.path().join("opencode-v2.marker");
    let opencode_bin = fixture.bin_dir.join("opencode");
    write_executable(
        &opencode_bin,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "models" ]; then
  if [ -f "{}" ]; then
    echo "anthropic/claude-opus-4-6"
    echo "opencode/big-pickle"
    exit 0
  fi
  echo "anthropic/claude-sonnet-4-5"
  echo "xiaomi/mimo-v2-flash — window 128k"
  echo "opencode/big-pickle"
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo "opencode 2.4.1"
  exit 0
fi
if [ "$1" = "acp" ]; then
  IFS= read -r line
  printf '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1,"agentInfo":{{"name":"opencode","version":"2.4.1"}},"agentCapabilities":{{"sessionCapabilities":{{"delete":{{}}}}}}}}}}\n'
  exit 0
fi
exit 0
"#,
            opencode_refresh_marker.display()
        ),
    );

    // Mock `agy` supporting `agy models` (banner + 2-column TSV).
    let agy_bin = fixture.bin_dir.join("agy");
    write_executable(
        &agy_bin,
        r#"#!/bin/sh
if [ "$1" = "models" ]; then
  echo "Fetching available models..."
  printf "gemini-2.5-pro\tGemini 2.5 Pro\n"
  printf "claude-sonnet-4-5\tClaude Sonnet 4.5 (Thinking)\n"
  exit 0
fi
if [ "$1" = "--version" ]; then
  echo "agy 1.5.23"
  exit 0
fi
exit 0
"#,
    );

    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId":"opencode-acp","agentId":"acp","config":{"enabled":true}})),
    )
    .await;
    // 1. Desktop `agent.list` concurrently discovers models & default_model_id for both presets.
    activate_legacy_antigravity(&fixture).await;
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp should be enabled");
    assert_eq!(oc.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert_eq!(oc.display_name, "OpenCode");
    assert_eq!(oc.version.as_deref(), Some("2.4.1"));
    let oc_ids: Vec<&str> = oc.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        oc_ids,
        vec![
            "anthropic/claude-sonnet-4-5",
            "xiaomi/mimo-v2-flash",
            "opencode/big-pickle",
        ]
    );
    assert_eq!(
        oc.default_model_id.as_deref(),
        Some("anthropic/claude-sonnet-4-5")
    );
    assert_eq!(oc.models[1].context_window, Some(128_000));

    let agy = listed
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .expect("antigravity default CLI slot");
    assert_eq!(agy.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert_eq!(agy.display_name, "Antigravity");
    assert_eq!(agy.version.as_deref(), Some("1.5.23"));
    let agy_ids: Vec<&str> = agy.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(agy_ids, vec!["gemini-2.5-pro", "claude-sonnet-4-5"]);
    assert_eq!(agy.models[0].display_name, "Gemini 2.5 Pro");
    assert_eq!(agy.default_model_id.as_deref(), Some("gemini-2.5-pro"));

    // 2. Verify Mobile instance sync + `thread.draftOptions` also exposes discovered models for
    //    both auto-discovered presets with zero host binary path leakage.
    let master_key = MasterKey::from_bytes([0x42; 32]);
    let isolated_path = OsString::from(fixture.bin_dir.as_os_str());
    let instance_auth = InstanceAuthManager::with_scan_roots(
        fixture.profile_path.clone(),
        ProcessTreeRegistry::new(&fixture.profile_path),
        Some(isolated_path.clone()),
        InstanceScanRoots {
            claude_native_dir: Some(fixture._temp_dir.path().join("empty-claude")),
            codex_native_dir: Some(fixture._temp_dir.path().join("empty-codex")),
            gemini_native_dir: Some(fixture._temp_dir.path().join("empty-gemini")),
            opencode_data_dir: Some(fixture._temp_dir.path().join("empty-opencode")),
            claude_cli_override: None,
            codex_cli_override: None,
            agy_cli_override: None,
        },
    );
    let sync_cfg = InstanceSyncConfig {
        settings_store: fixture.settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&fixture.profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(
            &fixture.profile_path,
            master_key,
        ),
        profile_dir: fixture.profile_path.clone(),
        effective_path: Some(isolated_path),
        instance_auth: Some(instance_auth),
        disable_ambient_cli_discovery: false,
    };
    let mobile = MobileRpcDispatcher::new(
        fixture.storage.clone(),
        fixture.scheduler.clone(),
        Arc::clone(fixture.transport.device_store()),
        MobileRpcConfig {
            runtime_name: "rfc06-mobile-discover".to_owned(),
            instances: load_mobile_agent_instances(&sync_cfg),
            ..MobileRpcConfig::default()
        },
    );
    let peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("mob-discover-1".to_owned()),
        device_name: "Test Phone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        capabilities: vec!["status".to_owned()],
    };
    let draft_reply = mobile
        .dispatch(
            &peer,
            RpcRequest::new("draft-discover", shared::THREAD_DRAFT_OPTIONS, None),
        )
        .await;
    let draft_raw = serde_json::to_string(&draft_reply).expect("serialize mobile draftOptions");
    assert!(
        !draft_raw.contains(&fixture.bin_dir.to_string_lossy().to_string()),
        "Mobile draftOptions must never leak host bin_dir path: {draft_raw}"
    );
    let draft: ThreadDraftOptionsResult = match draft_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode draftOptions"),
        other => panic!("expected Success for mobile draftOptions, got {other:?}"),
    };
    let mob_oc = draft
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("Mobile draftOptions should include opencode-acp");
    assert_eq!(mob_oc.models.len(), 3);
    assert!(mob_oc.config_summary.is_none());
    let mob_agy = draft
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .expect("Mobile draftOptions includes the Antigravity default");
    assert_eq!(mob_agy.models.len(), 2);
    assert!(mob_agy.config_summary.is_none());

    // 3. `agent.probe` on `opencode-acp` invalidates cached models and refreshes the cache!
    fs::write(&opencode_refresh_marker, "1").expect("write refresh marker");
    let probed: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("opencode-acp".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("probe params"),
        ),
    )
    .await;
    assert!(
        probed.probe.ok,
        "opencode-acp probe should succeed: {:?}",
        probed.probe
    );

    let after_probe: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc_after = after_probe
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp after probe");
    let oc_after_ids: Vec<&str> = oc_after.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        oc_after_ids,
        vec!["anthropic/claude-opus-4-6", "opencode/big-pickle"],
        "agent.probe must invalidate stale model cache and refresh live models"
    );

    mobile.shutdown().await;
    fixture.shutdown().await;
}

#[cfg(unix)]
fn resolve_python3_for_test() -> PathBuf {
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("python3");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from("/usr/bin/python3")
}

#[cfg(unix)]
fn write_python_wrapper(bin_path: &std::path::Path, py_path: &std::path::Path, py_source: &str) {
    fs::write(py_path, py_source).expect("write python mock script");
    let python = resolve_python3_for_test();
    let wrapper = format!(
        "#!/bin/sh\nexec \"{}\" -u \"{}\" \"$@\"\n",
        python.display(),
        py_path.display()
    );
    write_executable(bin_path, &wrapper);
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_default_slot_passes_single_acp_arg_and_discovers_per_model_efforts() {
    let fixture = Rfc06Fixture::new(None).await;
    let invocations_log = fixture._temp_dir.path().join("opencode-invocations.jsonl");
    let opencode_py = fixture._temp_dir.path().join("mock_opencode.py");
    let opencode_bin = fixture.bin_dir.join("opencode");

    write_python_wrapper(
        &opencode_bin,
        &opencode_py,
        &format!(
            r#"import json
import os
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{
        "argv": sys.argv[1:],
        "opencode_config_dir": os.environ.get("OPENCODE_CONFIG_DIR"),
    }}) + "\n")

if sys.argv[1:] == ["--version"]:
    print("opencode 2.5.0")
    sys.exit(0)

if sys.argv[1:] != ["acp"]:
    sys.stderr.write(f"unexpected opencode args: {{sys.argv[1:]}}\n")
    sys.exit(2)

MODEL_OPTS = [
    {{"value": "opencode/big-pickle", "name": "Big Pickle"}},
    {{"value": "deepseek/deepseek-v4-pro", "name": "DeepSeek V4 Pro"}},
]
EFFORTS = {{
    "opencode/big-pickle": None,
    "deepseek/deepseek-v4-pro": ("high", ["default", "none", "low", "high", "max"]),
}}

def build_opts(current_model):
    opts = [{{
        "id": "model",
        "name": "Model",
        "category": "model",
        "currentValue": current_model,
        "options": MODEL_OPTS,
    }}]
    eff = EFFORTS.get(current_model)
    if eff is not None:
        cur, levels = eff
        opts.append({{
            "id": "effort",
            "name": "Reasoning Effort",
            "category": "thought_level",
            "currentValue": cur,
            "options": [{{"value": v, "name": v}} for v in levels],
        }})
    return opts

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    params = msg.get("params") or {{}}
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "opencode", "version": "2.5.0"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "oc-session-1",
                "configOptions": build_opts("opencode/big-pickle"),
            }},
        }}
    elif method == "session/set_config_option":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "configOptions": build_opts(params.get("value", "")),
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            invocations_log.display()
        ),
    );

    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"enabled": true}})),
    )
    .await;
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp should be enabled");
    assert_eq!(oc.display_name, "OpenCode");
    assert_eq!(oc.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert_eq!(oc.version.as_deref(), Some("2.5.0"));
    assert_eq!(oc.models.len(), 2);

    let big_pickle = oc
        .models
        .iter()
        .find(|m| m.id == "opencode/big-pickle")
        .expect("opencode/big-pickle discovered");
    assert!(
        big_pickle.efforts.is_empty(),
        "big-pickle should have no reasoning effort options"
    );

    let deepseek = oc
        .models
        .iter()
        .find(|m| m.id == "deepseek/deepseek-v4-pro")
        .expect("deepseek/deepseek-v4-pro discovered");
    let effort_vals: Vec<&str> = deepseek.efforts.iter().map(|e| e.value.as_str()).collect();
    assert_eq!(effort_vals, vec!["none", "low", "high", "max"]);
    assert_eq!(deepseek.default_effort.as_deref(), Some("high"));

    let raw_log = fs::read_to_string(&invocations_log).expect("read opencode invocations log");
    let entries: Vec<Value> = raw_log
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse invocation entry"))
        .collect();
    let acp_calls: Vec<&Value> = entries
        .iter()
        .filter(|e| {
            e["argv"]
                .as_array()
                .is_some_and(|arr| arr.first().and_then(Value::as_str) == Some("acp"))
        })
        .collect();
    assert!(
        !acp_calls.is_empty(),
        "expected at least one `opencode acp` invocation, got {entries:?}"
    );
    for call in acp_calls {
        assert_eq!(
            call["argv"],
            json!(["acp"]),
            "opencode ACP invocation must receive single `[\"acp\"]`, never duplicated `acp acp`"
        );
    }

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn t3_code_multi_instance_coexistence_config_dir_isolation_and_delete_preserves_preset() {
    let fixture = Rfc06Fixture::new(None).await;
    let oc_log = fixture._temp_dir.path().join("oc-multi.jsonl");
    let agy_log = fixture._temp_dir.path().join("agy-multi.jsonl");
    let oc_work_dir = fixture._temp_dir.path().join("oc-work-cfg");
    let agy_work_dir = fixture._temp_dir.path().join("agy-work-cfg");
    let agy_override_dir = fixture._temp_dir.path().join("agy-explicit-override");
    fs::create_dir_all(&oc_work_dir).expect("create oc_work_dir");
    fs::create_dir_all(&agy_work_dir).expect("create agy_work_dir");
    fs::create_dir_all(&agy_override_dir).expect("create agy_override_dir");

    let opencode_py = fixture._temp_dir.path().join("mock_opencode_multi.py");
    let opencode_bin = fixture.bin_dir.join("opencode");
    write_python_wrapper(
        &opencode_bin,
        &opencode_py,
        &format!(
            r#"import json
import os
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{
        "argv": sys.argv[1:],
        "opencode_config_dir": os.environ.get("OPENCODE_CONFIG_DIR"),
    }}) + "\n")

if sys.argv[1:] == ["--version"]:
    print("opencode 2.6.0")
    sys.exit(0)

if sys.argv[1:] == ["models"]:
    print("opencode/big-pickle")
    sys.exit(0)

if sys.argv[1:] != ["acp"]:
    sys.stderr.write(f"invalid opencode argv: {{sys.argv[1:]}}\n")
    sys.exit(2)

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "opencode", "version": "2.6.0"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "oc-multi-1",
                "configOptions": [{{
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "currentValue": "opencode/big-pickle",
                    "options": [{{"value": "opencode/big-pickle", "name": "Big Pickle"}}],
                }}],
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            oc_log.display()
        ),
    );

    let agy_py = fixture._temp_dir.path().join("mock_agy_multi.py");
    let agy_bin = fixture.bin_dir.join("agy");
    write_python_wrapper(
        &agy_bin,
        &agy_py,
        &format!(
            r#"import json
import sys

log_path = r"{}"
with open(log_path, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"argv": sys.argv[1:]}}) + "\n")

if sys.argv[1:] == ["--version"]:
    print("agy 1.8.0")
    sys.exit(0)

if sys.argv[1:] == ["models"]:
    print("gemini-2.5-pro\tGemini 2.5 Pro")
    sys.exit(0)

args = sys.argv[1:]
if not args or args[0] != "acp":
    sys.stderr.write(f"expected leading acp subcommand, got {{args}}\n")
    sys.exit(2)
if args.count("acp") != 1:
    sys.stderr.write(f"duplicate acp subcommand: {{args}}\n")
    sys.exit(2)
gemini_dir_count = sum(1 for a in args if a in ("--gemini-dir", "--gemini_dir") or a.startswith("--gemini-dir=") or a.startswith("--gemini_dir="))
if gemini_dir_count > 1:
    sys.stderr.write(f"duplicate --gemini-dir flag: {{args}}\n")
    sys.exit(2)

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    req_id = msg.get("id")
    method = msg.get("method", "")
    if method == "initialize":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "protocolVersion": 1,
                "agentInfo": {{"name": "agy", "version": "1.8.0"}},
                "agentCapabilities": {{"sessionCapabilities": {{"delete": {{}}}}}},
                "authMethods": [],
            }},
        }}
    elif method == "session/new":
        resp = {{
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {{
                "sessionId": "agy-multi-1",
                "models": {{
                    "availableModels": [{{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}}],
                }},
            }},
        }}
    else:
        resp = {{"jsonrpc": "2.0", "id": req_id, "result": {{}}}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#,
            agy_log.display()
        ),
    );

    // 1. Create `opencode-work` & `antigravity-work` multi-instances referencing built-in presets
    //    without manually specifying `command` or `args` — Host must auto-seed both cleanly!
    let oc_work_res: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("opencode-work".to_owned()),
                display_name: Some("OpenCode · 公司".to_owned()),
                config: json!({
                    "presetId": "opencode-acp",
                    "accentColor": "#22C55E",
                    "configDir": oc_work_dir.to_string_lossy(),
                }),
            })
            .expect("oc-work params"),
        ),
    )
    .await;
    assert_eq!(oc_work_res.instance.id, "opencode-work");
    assert_eq!(oc_work_res.instance.display_name, "OpenCode · 公司");
    assert_eq!(
        oc_work_res.instance.origin,
        Some(AgentInstanceOrigin::Custom)
    );
    assert_eq!(
        oc_work_res.instance.preset_id.as_deref(),
        Some("opencode-acp")
    );
    assert_eq!(
        oc_work_res.instance.accent_color.as_deref(),
        Some("#22C55E")
    );
    assert_eq!(
        oc_work_res
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.command.as_deref()),
        Some("opencode")
    );
    assert_eq!(
        oc_work_res
            .instance
            .config_summary
            .as_ref()
            .map(|c| c.args.clone()),
        Some(vec!["acp".to_owned()])
    );

    let agy_work_res: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-work".to_owned()),
                display_name: Some("Antigravity · Work".to_owned()),
                config: json!({
                    "presetId": "antigravity-acp",
                    "accentColor": "#8B5CF6",
                    "configDir": agy_work_dir.to_string_lossy(),
                }),
            })
            .expect("agy-work params"),
        ),
    )
    .await;
    assert_eq!(agy_work_res.instance.id, "antigravity-work");
    assert_eq!(agy_work_res.instance.display_name, "Antigravity · Work");
    assert_eq!(
        agy_work_res.instance.origin,
        Some(AgentInstanceOrigin::Custom)
    );
    assert_eq!(
        agy_work_res.instance.preset_id.as_deref(),
        Some("antigravity-acp")
    );
    assert_eq!(
        agy_work_res
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.command.as_deref()),
        Some("agy")
    );
    assert_eq!(
        agy_work_res
            .instance
            .config_summary
            .as_ref()
            .map(|c| c.args.clone()),
        Some(vec!["acp".to_owned()])
    );

    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"enabled": true}})),
    )
    .await;
    // The active defaults and independent instances coexist.
    activate_legacy_antigravity(&fixture).await;
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc_default = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("default opencode-acp must coexist alongside opencode-work");
    assert_eq!(oc_default.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert_eq!(oc_default.display_name, "OpenCode");

    let oc_work = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-work")
        .expect("opencode-work must appear in agent.list");
    assert_eq!(oc_work.origin, Some(AgentInstanceOrigin::Custom));
    assert_eq!(oc_work.display_name, "OpenCode · 公司");
    assert_eq!(oc_work.preset_id.as_deref(), Some("opencode-acp"));
    assert_eq!(
        oc_work
            .config_summary
            .as_ref()
            .and_then(|c| c.config_dir.as_deref()),
        Some(oc_work_dir.to_string_lossy().as_ref())
    );

    let agy_default = listed
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .expect("default antigravity must coexist alongside antigravity-work");
    assert_eq!(
        agy_default.origin,
        Some(AgentInstanceOrigin::BuiltinDefault)
    );
    assert_eq!(agy_default.display_name, "Antigravity");

    let agy_work = listed
        .instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("antigravity-work must appear in agent.list");
    assert_eq!(agy_work.origin, Some(AgentInstanceOrigin::Custom));
    assert_eq!(agy_work.display_name, "Antigravity · Work");
    assert_eq!(agy_work.preset_id.as_deref(), Some("antigravity-acp"));

    // 3. `agent.probe` spawns `opencode-work` with `OPENCODE_CONFIG_DIR` + single `["acp"]`,
    //    and `antigravity-work` with `["acp", "--gemini-dir", <dir>]`.
    let oc_probe: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("opencode-work".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("oc probe params"),
        ),
    )
    .await;
    assert!(
        oc_probe.probe.ok,
        "opencode-work probe should succeed: {:?}",
        oc_probe.probe
    );

    let agy_probe: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("antigravity-work".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("agy probe params"),
        ),
    )
    .await;
    assert!(
        agy_probe.probe.ok,
        "antigravity-work probe should succeed: {:?}",
        agy_probe.probe
    );

    // Draft probe with explicit `--gemini-dir` in `args` + `configDir` must NOT duplicate `--gemini-dir`.
    let agy_draft_probe: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: None,
                agent_id: Some("acp".to_owned()),
                draft_config: Some(json!({
                    "presetId": "antigravity-acp",
                    "args": ["acp", "--gemini-dir", agy_override_dir.to_string_lossy()],
                    "configDir": agy_work_dir.to_string_lossy(),
                })),
            })
            .expect("agy draft probe params"),
        ),
    )
    .await;
    assert!(
        agy_draft_probe.probe.ok,
        "antigravity draft probe with explicit --gemini-dir must succeed without duplicate flag: {:?}",
        agy_draft_probe.probe
    );

    let oc_entries: Vec<Value> = fs::read_to_string(&oc_log)
        .expect("read oc log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse oc log entry"))
        .collect();
    assert!(
        oc_entries.iter().any(|e| {
            e["argv"] == json!(["acp"])
                && e["opencode_config_dir"].as_str() == Some(oc_work_dir.to_string_lossy().as_ref())
        }),
        "expected opencode-work spawn with argv=[\"acp\"] and OPENCODE_CONFIG_DIR={}, got {oc_entries:?}",
        oc_work_dir.display()
    );

    let agy_entries: Vec<Value> = fs::read_to_string(&agy_log)
        .expect("read agy log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("parse agy log entry"))
        .collect();
    assert!(
        agy_entries.iter().any(|e| {
            e["argv"]
                == json!([
                    "acp",
                    "--gemini-dir",
                    agy_work_dir.to_string_lossy(),
                    "--app-data-dir",
                    ANTIGRAVITY_APP_DATA_DIR
                ])
        }),
        "expected antigravity-work spawn with argv=[\"acp\", \"--gemini-dir\", {}, \"--app-data-dir\", \"antigravity-acp\"], got {agy_entries:?}",
        agy_work_dir.display()
    );
    assert!(
        agy_entries.iter().any(|e| {
            e["argv"]
                == json!([
                    "acp",
                    "--gemini-dir",
                    agy_override_dir.to_string_lossy(),
                    "--app-data-dir",
                    ANTIGRAVITY_APP_DATA_DIR
                ])
        }),
        "expected draft probe spawn preserving explicit --gemini-dir without duplicate, got {agy_entries:?}"
    );

    // 4. Mobile `load_mobile_agent_instances` also keeps all 4 instances and applies configDir isolation!
    let master_key = MasterKey::from_bytes([0x42; 32]);
    let isolated_path = OsString::from(fixture.bin_dir.as_os_str());
    let sync_cfg = InstanceSyncConfig {
        settings_store: fixture.settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&fixture.profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(
            &fixture.profile_path,
            master_key,
        ),
        profile_dir: fixture.profile_path.clone(),
        effective_path: Some(isolated_path),
        instance_auth: None,
        disable_ambient_cli_discovery: false,
    };
    let mobile_instances = load_mobile_agent_instances(&sync_cfg);
    for expected_id in [
        "opencode-acp",
        "opencode-work",
        "antigravity",
        "antigravity-work",
    ] {
        assert!(
            mobile_instances.iter().any(|i| i.id == expected_id),
            "Mobile instances must contain `{expected_id}`, got {:?}",
            mobile_instances.iter().map(|i| &i.id).collect::<Vec<_>>()
        );
    }
    let mob_oc_work = mobile_instances
        .iter()
        .find(|i| i.id == "opencode-work")
        .expect("mobile opencode-work");
    assert_eq!(mob_oc_work.launch_config.launch_args, vec!["acp"]);
    assert_eq!(
        mob_oc_work
            .launch_config
            .env
            .get("OPENCODE_CONFIG_DIR")
            .map(String::as_str),
        Some(oc_work_dir.to_string_lossy().as_ref())
    );
    let mob_agy_work = mobile_instances
        .iter()
        .find(|i| i.id == "antigravity-work")
        .expect("mobile antigravity-work");
    assert_eq!(
        mob_agy_work.launch_config.launch_args,
        vec![
            "acp".to_owned(),
            "--gemini-dir".to_owned(),
            agy_work_dir.to_string_lossy().into_owned(),
            "--app-data-dir".to_owned(),
            ANTIGRAVITY_APP_DATA_DIR.to_owned(),
        ]
    );
    assert_eq!(
        mob_agy_work
            .launch_config
            .env
            .get("SSH_CONNECTION")
            .map(String::as_str),
        Some(ANTIGRAVITY_SSH_CONNECTION_TRICK)
    );
    assert_eq!(
        mob_agy_work
            .launch_config
            .env
            .get("AGY_ACP_FORCE_FILE_STORAGE")
            .map(String::as_str),
        Some("1")
    );
    assert!(
        mob_agy_work
            .launch_config
            .env_remove
            .iter()
            .any(|k| k == "GEMINI_API_KEY"),
        "isolated Antigravity launch_config must strip ambient GEMINI_API_KEY"
    );

    // 5. Deleting `opencode-work` MUST delete only `opencode-work` and MUST NOT dismiss `opencode-acp`!
    let del: AgentDeleteResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(
            serde_json::to_value(AgentDeleteParams {
                instance_id: "opencode-work".to_owned(),
                remove_registry_files: false,
            })
            .expect("delete opencode-work params"),
        ),
    )
    .await;
    assert!(del.deleted);

    let dismissed_after: Vec<String> = fixture
        .settings_store
        .load()
        .expect("load settings")
        .document
        .get_typed("agents.dismissedPresets")
        .expect("decode dismissedPresets")
        .unwrap_or_default();
    assert!(
        !dismissed_after.iter().any(|id| id == "opencode-acp"),
        "deleting extra multi-instance `opencode-work` must NEVER add `opencode-acp` to dismissedPresets: {dismissed_after:?}"
    );

    let after_del: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        !after_del.instances.iter().any(|i| i.id == "opencode-work"),
        "deleted opencode-work must be removed"
    );
    assert!(
        after_del.instances.iter().any(|i| i.id == "opencode-acp"),
        "default opencode-acp must remain visible after deleting opencode-work"
    );

    fixture.shutdown().await;
}

#[tokio::test]
async fn upgrade_preserves_implicit_antigravity_without_resurrecting_reset_or_disabled_accounts() {
    use pigcode_host::transport::DeviceStore;
    use pigcode_host::{HostRuntime, HostStartOptions};

    let temp = TempDir::new().unwrap();
    let mut config = HostConfig::local_default();
    config.profile_dir = temp.path().join("profile");
    let store = SettingsStore::in_profile_dir(&config.profile_dir);
    let mut opts = HostStartOptions::new(config);
    let master = MasterKey::from_bytes([7; 32]);
    opts.master_key_override = Some(master.clone());
    opts.disable_ambient_cli_discovery = true;
    opts.lan_config_override = Some(None);
    // Simulate a pre-catalog Host. No agents.instances entry was needed for Antigravity.
    let host_id = DeviceStore::load_or_init(store.clone(), master, "Old")
        .unwrap()
        .host_id();
    let mut host = HostRuntime::start_with_options(opts.clone()).await.unwrap();
    assert_eq!(host.host_id(), host_id);
    let list: AgentListResult =
        call_ok(host.desktop_rpc().unwrap(), desktop_only::AGENT_LIST, None).await;
    let legacy = list
        .instances
        .iter()
        .find(|a| a.id == "antigravity")
        .expect("upgraded instance");
    assert!(legacy.enabled);
    assert_eq!(legacy.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert!(legacy.config_summary.as_ref().unwrap().config_dir.is_none());
    host.shutdown().await;
    drop(host);
    // Removing the explicit override after migration must survive the next restart.
    store
        .update(|doc| {
            doc.remove("agents.instances");
        })
        .unwrap();
    let mut host = HostRuntime::start_with_options(opts.clone()).await.unwrap();
    let list: AgentListResult =
        call_ok(host.desktop_rpc().unwrap(), desktop_only::AGENT_LIST, None).await;
    assert!(!list.instances.iter().any(|a| a.id == "antigravity"));
    host.shutdown().await;
    drop(host);

    store
        .update(|doc| {
            doc.remove("agents.catalogVersion");
            doc.set_raw("agents.instances", json!([{
            "instanceId":"antigravity","agentId":"acp","displayName":"留作备用","enabled":false
        }]));
        })
        .unwrap();
    let mut host = HostRuntime::start_with_options(opts).await.unwrap();
    let list: AgentListResult =
        call_ok(host.desktop_rpc().unwrap(), desktop_only::AGENT_LIST, None).await;
    let mut old = list.instances.iter().filter(|a| a.id == "antigravity");
    let saved = old.next().unwrap();
    assert!(!saved.enabled);
    assert_eq!(saved.display_name, "留作备用");
    assert!(old.next().is_none());
    host.shutdown().await;
}

#[tokio::test]
async fn catalog_offers_supported_types_without_creating_instances() {
    let fixture = Rfc06Fixture::new(None).await;
    let reply: Value = call_ok(&fixture.dispatcher, "agent.catalog", None).await;
    let drivers = reply["drivers"].as_array().expect("host driver catalog");
    assert_eq!(drivers[0]["driverKind"], "codex");
    assert_eq!(drivers[1]["driverKind"], "claudeAgent");
    assert_eq!(drivers[1]["defaultInstanceId"], "claude");
    let agy = drivers
        .iter()
        .find(|d| d["driverKind"] == "antigravity")
        .unwrap();
    assert_eq!(agy["enabledByDefault"], false);
    assert!(
        agy["authModes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "oauth-business")
    );
    assert!(drivers.iter().all(|d| d["driverKind"] != "goose"));
    assert_eq!(reply["reservedInstanceIds"], json!(["claude", "codex"]));
    let list: AgentListResult = call_ok(&fixture.dispatcher, "agent.list", None).await;
    assert_eq!(list.instances.len(), 2);
    assert_eq!(
        pigcode_protocol::methods::authorize_method(DeviceRole::Mobile, "agent.catalog"),
        Err(ErrorCode::Forbidden)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn create_is_atomic_idempotent_and_keeps_disabled_identifiers_reserved() {
    let fixture = Rfc06Fixture::new(None).await;
    let command = |key: &str, id: &str| {
        json!({
            "commandId":key, "driverKind":"codex","instanceId":id,
            "displayName":"研发","accentColor":"#2468ce","source":{"kind":"builtin"},
            "config":{"launchArgs":["--example","value with space"],"secretEnv":{"TEST_CREDENTIAL":"private-test-value"}}
        })
    };
    let create = |params| {
        fixture.dispatcher.dispatch_local(RpcRequest::new(
            Uuid::new_v4().to_string(),
            "agent.create",
            Some(params),
        ))
    };
    let first = command("create-a", "codex_2");
    let second = command("create-b", "codex_2");
    let (a, b) = tokio::join!(create(first.clone()), create(second.clone()));
    let (winner, reply, conflict) = match (a, b) {
        (RpcMessage::Success(ok), RpcMessage::Failure(err)) => (first, ok.result, err.error.code),
        (RpcMessage::Failure(err), RpcMessage::Success(ok)) => (second, ok.result, err.error.code),
        pair => panic!("expected one winner, got {pair:?}"),
    };
    assert_eq!(conflict, ErrorCode::Conflict);
    assert_eq!(reply["instanceId"], "codex_2");
    let again: Value = call_ok(&fixture.dispatcher, "agent.create", Some(winner.clone())).await;
    assert_eq!(again, reply);
    let mut changed = winner.clone();
    changed["config"]["secretEnv"]["TEST_CREDENTIAL"] = json!("new-value");
    assert_eq!(
        call_err(&fixture.dispatcher, "agent.create", Some(changed)).await,
        ErrorCode::CommandIdConflict
    );
    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        "agent.configure",
        Some(json!({
            "instanceId":"codex_2","agentId":"codex","config":{"enabled":false}
        })),
    )
    .await;
    for id in ["codex", "codex_2", "Codex_2"] {
        assert_eq!(
            call_err(
                &fixture.dispatcher,
                "agent.create",
                Some(command("duplicate", id))
            )
            .await,
            ErrorCode::Conflict
        );
    }
    for id in ["", "7bad", "_bad", "bad.id", &"a".repeat(65)] {
        assert_eq!(
            call_err(
                &fixture.dispatcher,
                "agent.create",
                Some(command("invalid", id))
            )
            .await,
            ErrorCode::InvalidParams
        );
    }
    let list: AgentListResult = call_ok(&fixture.dispatcher, "agent.list", None).await;
    let extra = list.instances.iter().find(|a| a.id == "codex_2").unwrap();
    assert_eq!(extra.display_name, "研发");
    assert_eq!(extra.accent_color.as_deref(), Some("#2468CE"));
    assert!(!extra.enabled);
    assert_eq!(
        extra.config_summary.as_ref().unwrap().args,
        ["--example", "value with space"]
    );
    assert_eq!(
        extra.config_summary.as_ref().unwrap().secret_env_keys,
        ["TEST_CREDENTIAL"]
    );
    let settings = fs::read_to_string(fixture.settings_store.path()).unwrap();
    assert!(!settings.contains("private-test-value"));
    assert!(
        !serde_json::to_string(&list)
            .unwrap()
            .contains("private-test-value")
    );
    assert_eq!(
        pigcode_protocol::methods::authorize_method(DeviceRole::Mobile, "agent.create"),
        Err(ErrorCode::Forbidden)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn optional_identity_is_not_forced_and_reset_only_hides_its_default() {
    let fixture = Rfc06Fixture::new(None).await;
    let create = |id: &str| {
        json!({"commandId":format!("add-{id}"),"driverKind":"antigravity","source":{"kind":"builtin"},
        "instanceId":id,"config":{"authMethodId":"oauth-business","gcpProject":"test","gcpLocation":"us-central1",
        "binaryPath":fixture.bin_dir.join("missing-agy")}})
    };
    let _: Value = call_ok(
        &fixture.dispatcher,
        "agent.create",
        Some(create("antigravity_work")),
    )
    .await;
    let first: AgentListResult = call_ok(&fixture.dispatcher, "agent.list", None).await;
    assert!(!first.instances.iter().any(|row| row.id == "antigravity"));
    let _: Value = call_ok(
        &fixture.dispatcher,
        "agent.create",
        Some(create("antigravity")),
    )
    .await;
    let both: AgentListResult = call_ok(&fixture.dispatcher, "agent.list", None).await;
    let default = both
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .unwrap();
    assert_eq!(default.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    let summary = default.config_summary.as_ref().unwrap();
    assert_eq!(summary.auth_method_id.as_deref(), Some("oauth-business"));
    assert_eq!(summary.gcp_project.as_deref(), Some("test"));
    assert_eq!(summary.args, ["acp"]);
    assert!(summary.config_dir.is_some());
    assert!(default.can_sign_in);
    let work = both
        .instances
        .iter()
        .find(|i| i.id == "antigravity_work")
        .unwrap();
    assert_eq!(work.origin, Some(AgentInstanceOrigin::Custom));
    assert_ne!(
        summary.config_dir,
        work.config_summary.as_ref().unwrap().config_dir
    );
    let reset = |id: &str| json!({"commandId":format!("reset-{id}"),"instanceId":id});
    assert_eq!(
        call_err(
            &fixture.dispatcher,
            "agent.reset",
            Some(reset("antigravity_work"))
        )
        .await,
        ErrorCode::InvalidParams
    );
    let ack: Value = call_ok(
        &fixture.dispatcher,
        "agent.reset",
        Some(reset("antigravity")),
    )
    .await;
    assert_eq!(ack["visible"], false);
    let replay: Value = call_ok(
        &fixture.dispatcher,
        "agent.reset",
        Some(reset("antigravity")),
    )
    .await;
    assert_eq!(ack, replay);
    let after: AgentListResult = call_ok(&fixture.dispatcher, "agent.list", None).await;
    assert!(!after.instances.iter().any(|row| row.id == "antigravity"));
    assert_eq!(
        after
            .instances
            .iter()
            .find(|i| i.id == "antigravity_work")
            .unwrap()
            .config_summary,
        work.config_summary
    );
    assert_eq!(
        pigcode_protocol::methods::authorize_method(DeviceRole::Mobile, "agent.reset"),
        Err(ErrorCode::Forbidden)
    );
    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn first_party_acp_flavors_and_local_arguments_survive_without_implicit_sessions() {
    let f = Rfc06Fixture::new(None).await;
    let binary = f.bin_dir.join("record-arguments");
    let calls = f.bin_dir.join("calls");
    write_executable(
        &binary,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "kiro-cli 3.0.0"; exit 0; fi
case "$1" in status|models|whoami|chat) exit 1 ;; esac
echo "$@" >> '{}'
exit 1
"#,
            calls.display()
        ),
    );
    for (kind, args) in [
        (
            "kiro",
            vec!["acp", "--agent-engine=v3", "--auth-method=cli"],
        ),
        ("fx", vec!["acp"]),
        ("acpRegistry", vec!["--name", "A B", "", "'one'"]),
    ] {
        let local = kind == "acpRegistry";
        let id = if local { "opencode" } else { kind };
        let mut config = json!({"binaryPath":binary});
        if local {
            config["args"] = json!(args);
        }
        let _: Value = call_ok(
            &f.dispatcher,
            "agent.create",
            Some(json!({
                "commandId":format!("add-{id}"),"driverKind":kind,"instanceId":id,
                "source":{"kind":if local{"local"}else{"builtin"}},"config":config
            })),
        )
        .await;
        let listed: Value = call_ok(&f.dispatcher, "agent.list", None).await;
        let row = listed["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == id)
            .unwrap();
        assert_eq!(
            row["origin"],
            if local { "custom" } else { "builtin-default" }
        );
        assert_eq!(row["configSummary"]["args"], json!(args));
        assert_eq!(row["driverKind"], kind);
        assert!(!calls.exists(), "passive list must not start a session");
        if local {
            let _: Value = call_ok(
                &f.dispatcher,
                "agent.delete",
                Some(json!({"instanceId":id,"removeRegistryFiles":false})),
            )
            .await;
        } else {
            assert_eq!(
                call_err(
                    &f.dispatcher,
                    "agent.delete",
                    Some(json!({"instanceId":id,"removeRegistryFiles":false}))
                )
                .await,
                ErrorCode::InvalidParams
            );
        }
    }
    f.shutdown().await;
}

#[cfg(all(
    any(target_os = "macos", target_os = "windows", target_os = "linux"),
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[tokio::test]
async fn managed_codex_has_a_private_home_and_defers_install_until_sign_in() {
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    let catalog: Value = call_ok(rpc, "agent.catalog", None).await;
    assert!(
        catalog["drivers"][0]["authModes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|mode| mode == "managed")
    );
    let id = format!("codex_{}", Uuid::new_v4());
    let create = json!({
        "commandId":"managed", "driverKind":"codex","instanceId":id,
        "displayName":"ChatGPT - 工作","source":{"kind":"builtin"},
        "config":{"setupMode":"managed"}
    });
    for bad in [
        json!({"binaryPath":"local"}),
        json!({"apiKey":"secret"}),
        json!({"env":{"CODEX_HOME":"/elsewhere"}}),
    ] {
        let mut request = create.clone();
        request["config"]
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert_eq!(
            call_err(rpc, "agent.create", Some(request)).await,
            ErrorCode::InvalidParams
        );
    }
    let saved: Value = call_ok(rpc, "agent.create", Some(create.clone())).await;
    assert_eq!(saved["instanceId"], id);
    assert_eq!(
        call_ok::<Value>(rpc, "agent.create", Some(create)).await,
        saved
    );
    let list: Value = call_ok(rpc, "agent.list", None).await;
    let item = list["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == id)
        .unwrap();
    let summary = &item["configSummary"];
    assert_eq!(summary["setupMode"], "managed");
    assert_eq!(item["canSignIn"], true);
    let home = PathBuf::from(summary["configDir"].as_str().unwrap());
    assert!(home.starts_with(fixture.profile_path.join("instances/codex")));
    assert!(!fixture.profile_path.join("tools/codex").exists());
    let bin = PathBuf::from(summary["command"].as_str().unwrap());
    assert!(bin.starts_with(fixture.profile_path.join("tools/codex")));
    for patch in [
        json!({"setupMode":"existing"}),
        json!({"binaryPath":"codex"}),
        json!({"configDir":null}),
        json!({"env":{"OPENAI_BASE_URL":"local"}}),
    ] {
        assert_eq!(
            call_err(
                rpc,
                "agent.configure",
                Some(json!({"agentId":"codex","instanceId":id,"config":patch}))
            )
            .await,
            ErrorCode::InvalidParams
        );
    }
    // An interrupted installation must fail without invoking a CLI from PATH or starting a login.
    let incomplete = bin.parent().unwrap().parent().unwrap();
    fs::create_dir_all(incomplete).unwrap();
    for _ in 0..2 {
        let login: AgentAuthStatusResult =
            call_ok(rpc, "agent.authStart", Some(json!({"instanceId":id}))).await;
        assert_eq!(login.phase, AgentAuthPhase::Failed);
        assert_eq!(login.instance_id, id);
        assert!(login.auth_url.is_none() && login.message.unwrap().contains("准备 Codex 失败"));
    }
    let _: Value = call_ok(
        rpc,
        "agent.configure",
        Some(json!({
            "agentId":"codex","instanceId":id,"config":{"displayName":"工作","enabled":false}
        })),
    )
    .await;
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join("auth.json"), "{}").unwrap();
    let _: Value = call_ok(rpc, "agent.authLogout", Some(json!({"instanceId":id}))).await;
    assert!(!home.join("auth.json").exists());
    let _: Value = call_ok(rpc, "agent.delete", Some(json!({"instanceId":id}))).await;
    assert!(!home.exists());
    fixture.shutdown().await;
}

#[tokio::test]
async fn project_availability_is_independent_of_defaults_and_applies_to_every_request() {
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    let project = |name: &str| {
        let path = fixture._temp_dir.path().join(name);
        fs::create_dir_all(&path).unwrap();
        call_ok::<ProjectAddResult>(
            rpc,
            desktop_only::PROJECT_ADD,
            Some(json!({"name":name,"rootPath":path})),
        )
    };
    let a = project("repo-a").await.project.id;
    let b = project("repo-b").await.project.id;
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(json!({
            "commandId":"create-lab", "driverKind":"codex","instanceId":"lab",
            "displayName":"实验","source":{"kind":"builtin"},"config":{"isolatedProfile":true}
        })),
    )
    .await;
    let _: Value = call_ok(
        rpc,
        "agent.configure",
        Some(json!({"instanceId":"lab","agentId":"codex","config":{"enabled":false}})),
    )
    .await;
    let _: Value = call_ok(
        rpc,
        "agent.defaultsSet",
        Some(json!({
            "projectId":a,"projectSelection":{"instanceId":"claude","modelId":"keep"},
            "defaultSelection":{"instanceId":"codex"},"fallbackSelection":{"instanceId":"claude"}
        })),
    )
    .await;
    let patch = |project: &str, agent: &str, enabled: Option<bool>| {
        json!({"projectAvailability":{
            "projectId":project,"instanceId":agent,"enabled":enabled
        }})
    };
    let reply: Value = call_ok(
        rpc,
        "agent.defaultsSet",
        Some(patch(&a.0, "lab", Some(true))),
    )
    .await;
    assert_eq!(reply["defaults"]["projectAvailability"][&a.0]["lab"], true);
    assert_eq!(
        reply["defaults"]["projectOverrides"][&a.0]["modelId"],
        "keep"
    );
    assert_eq!(
        call_err(
            rpc,
            "agent.defaultsSet",
            Some(patch(&b.0, "missing", Some(true)))
        )
        .await,
        ErrorCode::AgentUnavailable
    );
    assert_eq!(
        call_err(
            rpc,
            "agent.defaultsSet",
            Some(patch("missing", "codex", Some(false)))
        )
        .await,
        ErrorCode::NotFound
    );
    let _: Value = call_ok(
        rpc,
        "agent.defaultsSet",
        Some(patch(&a.0, "codex", Some(false))),
    )
    .await;
    let query = |project: &str| {
        call_ok::<ThreadDraftOptionsResult>(
            rpc,
            shared::THREAD_DRAFT_OPTIONS,
            Some(json!({"projectId":project})),
        )
    };
    for (id, lab, codex) in [(&a.0, true, false), (&b.0, false, true)] {
        let draft = query(id).await;
        assert_eq!(
            draft.instances.iter().any(|i| i.id == "lab" && i.enabled),
            lab
        );
        assert_eq!(
            draft.instances.iter().any(|i| i.id == "codex" && i.enabled),
            codex
        );
    }
    let list: AgentListResult = call_ok(rpc, "agent.list", None).await;
    assert!(
        !list
            .instances
            .iter()
            .find(|i| i.id == "lab")
            .unwrap()
            .enabled
    );
    assert!(
        list.instances
            .iter()
            .find(|i| i.id == "codex")
            .unwrap()
            .enabled
    );
    let thread = fixture
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: a.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "Existing".into(),
            default_agent_id: "codex".into(),
            default_instance_id: Some("codex".into()),
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap();
    let bots = rpc.bot_agent_resolver();
    let delegate = rpc.delegation_resolver();
    for (project, lab, codex) in [(&a.0, true, false), (&b.0, false, true)] {
        for (instance, expected) in [("lab", lab), ("codex", codex)] {
            assert_eq!(
                bots.resolve_for_project(instance, Some(project))
                    .unwrap()
                    .enabled,
                expected
            );
            let scoped = delegate.for_project(project).unwrap();
            assert_eq!(
                scoped
                    .list_targets()
                    .await
                    .iter()
                    .find(|i| i.instance_id == instance)
                    .unwrap()
                    .enabled,
                expected
            );
            assert_eq!(scoped.resolve_target(instance).await.is_ok(), expected);
        }
    }
    let run = json!({"commandId":"project-disabled-start","threadId":thread.id,"text":"Continue"});
    let create = serde_json::to_value(ThreadCreateParams {
        kb_refs: Vec::new(),
        command_id: CommandId("project-disabled-create".into()),
        project_id: a.clone(),
        worktree_id: None,
        instance_id: "codex".into(),
        model_id: None,
        effort: None,
        permission_mode: PermissionMode::ApprovalRequired,
        plan_mode: None,
        text: "Hello".into(),
        attachment_ids: vec![],
        skill_refs: vec![],
    })
    .unwrap();
    for (method, params) in [
        (shared::RUN_START, run.clone()),
        (shared::THREAD_CREATE, create.clone()),
    ] {
        assert_eq!(
            call_err(rpc, method, Some(params)).await,
            ErrorCode::AgentUnavailable
        );
    }
    let master_key = MasterKey::from_bytes([0x42; 32]);
    let sync = InstanceSyncConfig {
        settings_store: fixture.settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&fixture.profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(
            &fixture.profile_path,
            master_key,
        ),
        profile_dir: fixture.profile_path.clone(),
        effective_path: Some(OsString::from(&fixture.bin_dir)),
        instance_auth: None,
        disable_ambient_cli_discovery: true,
    };
    let mobile = MobileRpcDispatcher::new(
        fixture.storage.clone(),
        fixture.scheduler.clone(),
        Arc::clone(fixture.transport.device_store()),
        MobileRpcConfig {
            disable_ambient_cli_discovery: true,
            ..Default::default()
        },
    );
    let roles = RoleRpcDispatcher::new_with_scheduler(
        fixture.dispatcher.clone(),
        mobile.clone(),
        &fixture.scheduler,
        Some(sync),
    );
    let peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("testphone".into()),
        device_name: "Phone".into(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        capabilities: vec!["status".to_owned()],
    };
    let mobile_request = |method: &'static str, params: Value| {
        mobile.dispatch(
            &peer,
            RpcRequest::new(Uuid::new_v4().to_string(), method, Some(params)),
        )
    };
    for (id, lab, codex) in [(&a.0, true, false), (&b.0, false, true)] {
        let RpcMessage::Success(response) =
            mobile_request(shared::THREAD_DRAFT_OPTIONS, json!({"projectId":id})).await
        else {
            panic!("mobile draft")
        };
        assert!(!response.result.to_string().contains("configSummary"));
        let draft: ThreadDraftOptionsResult = serde_json::from_value(response.result).unwrap();
        assert_eq!(
            draft.instances.iter().any(|i| i.id == "lab" && i.enabled),
            lab
        );
        assert_eq!(
            draft.instances.iter().any(|i| i.id == "codex" && i.enabled),
            codex
        );
    }
    for (method, params) in [(shared::RUN_START, run), (shared::THREAD_CREATE, create)] {
        let RpcMessage::Failure(failure) = mobile_request(method, params).await else {
            panic!("mobile should reject {method}")
        };
        assert_eq!(failure.error.code, ErrorCode::AgentUnavailable);
    }
    let _: Value = call_ok(
        rpc,
        "agent.reset",
        Some(json!({"commandId":"reset-codex","instanceId":"codex"})),
    )
    .await;
    assert!(
        !query(&a.0)
            .await
            .instances
            .iter()
            .find(|i| i.id == "codex")
            .unwrap()
            .enabled
    );
    let _: Value = call_ok(rpc, "agent.defaultsSet", Some(patch(&a.0, "codex", None))).await;
    assert!(
        query(&a.0)
            .await
            .instances
            .iter()
            .find(|i| i.id == "codex")
            .unwrap()
            .enabled
    );
    let _: Value = call_ok(rpc, "agent.delete", Some(json!({"instanceId":"lab"}))).await;
    let defaults: Value = call_ok(
        rpc,
        "agent.defaultsSet",
        Some(json!({"defaultSelection":null,"fallbackSelection":null})),
    )
    .await;
    assert!(defaults["defaults"]["projectAvailability"].is_null());
    assert!(defaults["defaults"]["defaultSelection"].is_null());
    assert!(defaults["defaults"]["fallbackSelection"].is_null());
    assert_eq!(
        defaults["defaults"]["projectOverrides"][&a.0]["modelId"],
        "keep"
    );
    roles.shutdown().await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn unknown_driver_is_visible_but_cannot_launch_or_lose_future_fields() {
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    fixture
        .settings_store
        .update(|doc| {
            doc.set_raw("agents.instances",json!([
        {"instanceId":"future","agentId":"unregistered","displayName":"未来账号","enabled":true,
         "futureSetting":{"keep":42},"extra":{"driverKind":"future-v2","newProperty":"keep"}},
        {"instanceId":"local_agent","agentId":"acp","displayName":"新协议","enabled":true,
         "extra":{"driverKind":"acp-v9","command":"missing"}},
        {"instanceId":"pi","agentId":"acp","displayName":"旧的 Pi","enabled":false,
         "extra":{"command":"legacy"}},
    ]))
        })
        .unwrap();
    let before: AgentListResult = call_ok(rpc, "agent.list", None).await;
    for id in ["future", "local_agent"] {
        let entry = before
            .instances
            .iter()
            .find(|a| a.id == id)
            .expect("unsupported stored instance");
        assert!(!entry.is_selectable() && !entry.available && !entry.can_sign_in);
        assert!(entry.status_message.as_ref().unwrap().contains("驱动"));
        assert_eq!(
            call_err(rpc, "agent.probe", Some(json!({"instanceId":id}))).await,
            ErrorCode::AgentUnavailable
        );
    }
    assert_eq!(
        call_err(
            rpc,
            "agent.configure",
            Some(
                json!({"instanceId":"local_agent","agentId":"acp","config":{"binaryPath":"other"}})
            )
        )
        .await,
        ErrorCode::AgentUnavailable
    );
    let _: Value = call_ok(
        rpc,
        "agent.configure",
        Some(json!({"instanceId":"codex","agentId":"codex","config":{"enabled":false}})),
    )
    .await;
    let settings = fixture.settings_store.load().unwrap().document;
    let row = settings
        .get_raw("agents.instances")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["instanceId"] == "future")
        .unwrap();
    assert_eq!(row["futureSetting"]["keep"], 42);
    assert_eq!(row["extra"]["newProperty"], "keep");
    let custom = before.instances.iter().find(|a| a.id == "pi").unwrap();
    assert_eq!(custom.origin, Some(AgentInstanceOrigin::Custom));
    let _: Value = call_ok(rpc, "agent.delete", Some(json!({"instanceId":"pi"}))).await;
    fixture.shutdown().await;
}

#[tokio::test]
async fn bindings_protect_defaults_and_reserve_retired_instance_ids_for_their_history() {
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    let create = |command: &str, id: &str| {
        json!({"commandId":command,"driverKind":"codex","instanceId":id,
        "displayName":"历史账号","source":{"kind":"builtin"},"config":{"isolatedProfile":true}})
    };
    let id = "archive";
    let _: Value = call_ok(rpc, "agent.create", Some(create("add", id))).await;
    let project: ProjectAddResult = call_ok(
        rpc,
        "project.add",
        Some(json!({"rootPath":fixture.bin_dir,"name":"历史项目"})),
    )
    .await;
    let pid = project.project.id;
    let thread = fixture
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: pid.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "历史会话".into(),
            default_agent_id: "codex".into(),
            default_instance_id: Some(id.into()),
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap();
    let _:Value=call_ok(rpc,"agent.defaultsSet",Some(json!({"defaultSelection":{"instanceId":id},
        "fallbackSelection":{"instanceId":id},"projectId":pid,"projectSelection":{"instanceId":id}}))).await;
    let catalog: Value = call_ok(rpc, "agent.catalog", None).await;
    let refs = catalog["references"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["instanceId"] == id)
        .unwrap();
    assert_eq!(refs["threads"], 1);
    assert_eq!(refs["projectDefaults"], 1);
    assert_eq!(refs["globalDefault"], true);
    assert_eq!(refs["fallback"], true);
    assert_eq!(
        call_err(rpc, "agent.delete", Some(json!({"instanceId":id}))).await,
        ErrorCode::Conflict
    );
    let _: Value = call_ok(
        rpc,
        "agent.defaultsSet",
        Some(json!({"defaultSelection":null,"fallbackSelection":null,"projectId":pid})),
    )
    .await;
    let _: Value = call_ok(rpc, "agent.delete", Some(json!({"instanceId":id}))).await;
    let catalog: Value = call_ok(rpc, "agent.catalog", None).await;
    assert!(
        catalog["reservedInstanceIds"]
            .as_array()
            .unwrap()
            .contains(&json!(id))
    );
    for key in [id, "ARCHIVE"] {
        assert_eq!(
            call_err(rpc, "agent.create", Some(create("again", key))).await,
            ErrorCode::Conflict
        );
        assert_eq!(
            call_err(
                rpc,
                "agent.configure",
                Some(json!({"agentId":"codex","instanceId":key,"config":{}}))
            )
            .await,
            ErrorCode::Conflict
        );
    }
    let _: Value = call_ok(rpc, "agent.create", Some(create("another", "archive_2"))).await;
    let run = json!({"commandId":"old-account","threadId":thread.id,"text":"Continue"});
    assert_eq!(
        call_err(rpc, shared::RUN_START, Some(run)).await,
        ErrorCode::AgentUnavailable
    );
    assert_eq!(
        fixture
            .storage
            .get_thread(thread.id)
            .await
            .unwrap()
            .unwrap()
            .default_instance_id
            .as_deref(),
        Some(id)
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn bot_backup_and_subagent_bindings_prevent_accidental_removal() {
    use pigcode_host::storage::{BotPatch, NewBotWithHome};
    use pigcode_protocol::BotBackupModel;
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    let _: Value = call_ok(rpc,"agent.create",Some(json!({
        "commandId":"add-backup","instanceId":"backup","driverKind":"codex","source":{"kind":"builtin"}
    }))).await;
    let bot = fixture
        .storage
        .create_bot_with_home(NewBotWithHome {
            id: None,
            slug: "review-bot".into(),
            name: "Review".into(),
            title: String::new(),
            description: String::new(),
            avatar: Default::default(),
            default_agent_id: "claude".into(),
            default_instance_id: Some("claude".into()),
            default_model_id: None,
            default_effort: None,
            permission_level: Default::default(),
            linked_project_ids: vec![],
            home_dir: fixture
                ._temp_dir
                .path()
                .join("home")
                .to_string_lossy()
                .into_owned(),
        })
        .await
        .unwrap();
    fixture
        .storage
        .update_bot(
            bot.id.clone(),
            BotPatch {
                backup_models: Some(vec![BotBackupModel {
                    agent_id: "codex".into(),
                    instance_id: Some("backup".into()),
                    model_id: None,
                    effort: None,
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let catalog: Value = call_ok(rpc, "agent.catalog", None).await;
    assert!(
        catalog["references"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["instanceId"] == "backup" && r["bots"] == 1)
    );
    let remove = || Some(json!({"instanceId":"backup"}));
    assert_eq!(
        call_err(rpc, "agent.delete", remove()).await,
        ErrorCode::Conflict
    );
    fixture
        .storage
        .update_bot(
            bot.id,
            BotPatch {
                backup_models: Some(Vec::new()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    fixture
        .settings_store
        .update(|doc| {
            let mut profiles = doc.subagent_profiles().unwrap();
            profiles[0].target_instance_id = Some("backup".into());
            doc.set_subagent_profiles(&profiles).unwrap();
        })
        .unwrap();
    assert_eq!(
        call_err(rpc, "agent.delete", remove()).await,
        ErrorCode::Conflict
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn claude_compaction_policy_is_instance_scoped_checked_and_clearable() {
    let f = Rfc06Fixture::new(None).await;
    let rpc = &f.dispatcher;
    let request = |id: &str, window: Value, mode: &str| {
        json!({
            "commandId":format!("settings-{id}"),"instanceId":id,"driverKind":"claudeAgent","source":{"kind":"builtin"},
            "config":{"autoCompactWindow":window,"idleCompaction":mode}
        })
    };
    for bad in [
        json!(99999),
        json!(1000001),
        json!("250k"),
        json!(-1),
        json!(true),
    ] {
        assert_eq!(
            call_err(rpc, "agent.create", Some(request("work", bad, "onReturn"))).await,
            ErrorCode::InvalidParams
        );
    }
    assert_eq!(
        call_err(
            rpc,
            "agent.create",
            Some(request("work", json!(200000), "wrong"))
        )
        .await,
        ErrorCode::InvalidParams
    );
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(request("work", json!("100000"), "beforeCacheExpires")),
    )
    .await;
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(request("home", json!(1000000), "off")),
    )
    .await;
    for (id, window, idle) in [
        ("work", 100000, "beforeCacheExpires"),
        ("home", 1000000, "off"),
    ] {
        let launch = rpc
            .bot_agent_resolver()
            .resolve_instance(id)
            .unwrap()
            .launch_config;
        assert_eq!(
            launch.env.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
            Some(&window.to_string())
        );
        let list: Value = call_ok(rpc, "agent.list", None).await;
        let item = list["instances"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(item["configSummary"]["autoCompactWindow"], window);
        assert_eq!(item["configSummary"]["idleCompaction"], idle);
    }
    let launch = rpc
        .bot_agent_resolver()
        .resolve_instance("claude")
        .unwrap()
        .launch_config;
    assert!(!launch.env.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
    let cleared: Value = call_ok(
        rpc,
        "agent.configure",
        Some(json!({"instanceId":"work","agentId":"claude",
        "config":{"autoCompactWindow":null,"idleCompaction":null}})),
    )
    .await;
    assert!(cleared["instance"]["configSummary"]["autoCompactWindow"].is_null());
    assert!(cleared["instance"]["configSummary"]["idleCompaction"].is_null());
    assert!(
        !rpc.bot_agent_resolver()
            .resolve_instance("work")
            .unwrap()
            .launch_config
            .env
            .contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW")
    );
    assert_eq!(call_err(rpc,"agent.configure",Some(json!({"instanceId":"codex","agentId":"codex","config":{"autoCompactWindow":300000}}))).await,ErrorCode::InvalidParams);
    f.shutdown().await;
}

/// No real provider credentials. A completed call reports a warm prompt cache
/// with less than two minutes remaining so the scheduler can be exercised now.
struct WarmClaude(tokio::sync::mpsc::UnboundedSender<(String, pigcode_protocol::RunId)>);
impl AgentAdapter for WarmClaude {
    fn id(&self) -> &str {
        "claude"
    }
    fn display_name(&self) -> &str {
        "Warm mock"
    }
    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            session_resume: true,
            ..Default::default()
        }
    }
    fn detect<'a>(
        &'a self,
        _: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                ..Default::default()
            })
        })
    }
    fn list_models<'a>(
        &'a self,
        _: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<pigcode_protocol::AgentModelOption>, AgentError>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn list_commands<'a>(
        &'a self,
        _: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async { Ok(vec![]) })
    }
    fn create_session<'a>(
        &'a self,
        req: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: req.host_session_id,
                native_session_id: Some("warm-1".into()),
                live_only: false,
            })
        })
    }
    fn send<'a>(
        &'a self,
        _: SendTurnRequest,
        _: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async {
            Ok(TurnOutcome {
                native_session_id: Some("warm-1".into()),
                usage: Some(pigcode_host::agents::TurnUsageStats {
                    input_tokens: 250_000,
                    context_used_tokens: Some(250_000),
                    cache_creation_tokens: 4000,
                    prompt_cache_expires_at_ms: Some(
                        chrono::Utc::now().timestamp_millis() + 60_000,
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            })
        })
    }
    fn compaction_support(
        &self,
        _: &AgentLaunchConfig,
    ) -> pigcode_host::agents::AgentCompactionSupport {
        pigcode_host::agents::AgentCompactionSupport {
            supported: true,
            supports_instructions: true,
        }
    }
    fn compact_turn<'a>(
        &'a self,
        req: pigcode_host::agents::CompactTurnRequest,
        _: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            self.0
                .send((req.native_session_id.unwrap(), req.run_id))
                .unwrap();
            Ok(TurnOutcome::default())
        })
    }
    fn interrupt<'a>(
        &'a self,
        _: &'a str,
        _: &'a pigcode_protocol::RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
    fn dispose<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn only_explicit_idle_policy_may_compact_the_matching_completed_session_once() {
    let f = Rfc06Fixture::new(None).await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    f.scheduler.registry().register(Arc::new(WarmClaude(tx)));
    let project: ProjectAddResult = call_ok(
        &f.dispatcher,
        "project.add",
        Some(json!({"rootPath":f.bin_dir,"name":"Work"})),
    )
    .await;
    for mode in ["off", "onReturn", "beforeCacheExpires"] {
        let _: Value = call_ok(
            &f.dispatcher,
            "agent.create",
            Some(json!({
                "commandId":format!("create-{mode}"),"instanceId":mode,"driverKind":"claudeAgent",
                "source":{"kind":"builtin"},"config":{"idleCompaction":mode}
            })),
        )
        .await;
        let launch = f
            .dispatcher
            .bot_agent_resolver()
            .resolve_instance(mode)
            .unwrap()
            .launch_config;
        let thread = f
            .storage
            .create_thread(NewThread {
                id: None,
                project_id: project.project.id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: "Warm".into(),
                default_agent_id: "claude".into(),
                default_instance_id: Some(mode.into()),
                permission_mode: PermissionMode::ApprovalRequired,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .unwrap();
        let mut request = pigcode_host::agents::StartRunRequest::new(thread.id.clone(), "test");
        request.instance_id = Some(mode.to_owned());
        request.launch_config = Some(launch);
        let started = f.scheduler.start_run(request).await.unwrap();
        let report = f.scheduler.wait_for_run(&started.run_id).await.unwrap();
        assert_eq!(report.status, pigcode_protocol::RunStatus::Completed);
        if mode == "beforeCacheExpires" {
            let (native, run) = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("scheduled compaction")
                .unwrap();
            let compact = f.scheduler.wait_for_run(&run).await.unwrap();
            assert_eq!(native, "warm-1");
            assert_eq!(compact.thread_id, thread.id);
            assert!(run.0.starts_with("run_compact_"));
            assert!(rx.try_recv().is_err());
        }
    }
    f.shutdown().await;
}

#[tokio::test]
async fn antigravity_platform_accepts_a_sealed_api_key_or_project_and_enterprise_needs_login() {
    let fixture = Rfc06Fixture::new(None).await;
    let rpc = &fixture.dispatcher;
    let request = |id: &str, mode: &str, project: &str, secret: Value| {
        json!({
            "driverKind":"antigravity","source":{"kind":"builtin"},"commandId":id,"instanceId":id,
            "config":{"authMethodId":mode,"gcpProject":if project.is_empty(){Value::Null}else{json!(project)},
                "secretEnv":secret,"binaryPath":fixture.bin_dir.join("missing-agy")}
        })
    };
    for mode in ["agent-platform", "oauth-business", "gemini-api-key"] {
        assert_eq!(
            call_err(
                rpc,
                "agent.create",
                Some(request("invalid", mode, "", json!({})))
            )
            .await,
            ErrorCode::InvalidParams
        );
    }
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(request(
            "key",
            "agent-platform",
            "",
            json!({"GOOGLE_API_KEY":"qa-private-placeholder"}),
        )),
    )
    .await;
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(request("project", "agent-platform", "qa", json!({}))),
    )
    .await;
    let _: Value = call_ok(
        rpc,
        "agent.create",
        Some(request("enterprise", "oauth-business", "qa", json!({}))),
    )
    .await;
    let list: AgentListResult = call_ok(rpc, "agent.list", None).await;
    for id in ["key", "project"] {
        assert_eq!(
            list.instances
                .iter()
                .find(|i| i.id == id)
                .unwrap()
                .auth_state,
            Some(AgentAuthState::Configured)
        );
    }
    assert_eq!(
        list.instances
            .iter()
            .find(|i| i.id == "enterprise")
            .unwrap()
            .auth_state,
        Some(AgentAuthState::Unauthenticated)
    );
    assert!(
        !std::fs::read_to_string(fixture.settings_store.path())
            .unwrap()
            .contains("qa-private-placeholder")
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn typed_adapters_cannot_be_activated_via_the_legacy_upsert() {
    let f = Rfc06Fixture::new(None).await;
    f.scheduler.registry().register(Arc::new(
        pigcode_host::agents::opencode::OpenCodeAdapter::default(),
    ));
    let err = call_err(
        &f.dispatcher,
        "agent.configure",
        Some(json!({
            "instanceId":"legacy-shortcut","agentId":"opencode","config":{"enabled":false}
        })),
    )
    .await;
    assert_eq!(err, ErrorCode::InvalidParams);
    let list: AgentListResult = call_ok(&f.dispatcher, "agent.list", None).await;
    assert_eq!(list.instances.len(), 2);
    f.shutdown().await;
}

#[tokio::test]
async fn local_acp_requires_secrets_in_sealed_fields_and_keeps_ordinary_options_plain() {
    let f = Rfc06Fixture::new(None).await;
    for key in [
        "gemini_api_key",
        "my-App_Token",
        "SERVICE_PASSWORD",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "SERVICE_PRIVATE_KEY",
    ] {
        let err = call_err(
            &f.dispatcher,
            "agent.create",
            Some(json!({
                "driverKind":"acpRegistry","instanceId":"manual","source":{"kind":"local"},
                "commandId":format!("invalid-{key}"),
                "config":{"binaryPath":"my-tool","env":{(key):"test-only-hidden"}}
            })),
        )
        .await;
        assert_eq!(err, ErrorCode::InvalidParams, "{key}");
    }
    let _:Value=call_ok(&f.dispatcher, "agent.create", Some(json!({
        "driverKind":"acpRegistry","instanceId":"manual","source":{"kind":"local"},
        "commandId":"valid-env","config":{"binaryPath":"my-tool","env":{"MAX_TOKENS":"4096","CLI_MODE":"test"},
        "secretEnv":{"my-App_Token":"test-only-hidden"}}
    }))).await;
    let list: Value = call_ok(&f.dispatcher, "agent.list", None).await;
    let row = list["instances"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == "manual")
        .unwrap();
    assert_eq!(
        row["configSummary"]["env"],
        json!({"MAX_TOKENS":"4096","CLI_MODE":"test"})
    );
    assert_eq!(
        row["configSummary"]["secretEnvKeys"],
        json!(["my-App_Token"])
    );
    assert!(!list.to_string().contains("test-only-hidden"));
    assert!(
        !fs::read_to_string(f.settings_store.path())
            .unwrap()
            .contains("test-only-hidden")
    );
    f.shutdown().await;
}

#[tokio::test]
async fn legacy_env_credentials_are_hidden_then_sealed_on_first_edit_without_erasure() {
    let f = Rfc06Fixture::new(None).await;
    f.settings_store
        .update(|doc| {
            doc.set_raw(
                "agents.instances",
                json!([
                    {"instanceId":"imported","agentId":"claude","enabled":false,
                     "env":{"ANTHROPIC_AUTH_TOKEN":"old-gateway-value","OTHER":"x"},
                     "extra":{"env":{"SVC_TOKEN":"old-extra-secret"}}}
                ]),
            )
        })
        .unwrap();
    let rpc = &f.dispatcher;
    let list: Value = call_ok(rpc, "agent.list", None).await;
    assert!(!list.to_string().contains("old-gateway-value"));
    let edit = |config| {
        call_ok::<Value>(
            rpc,
            "agent.configure",
            Some(json!({
                "agentId":"claude","instanceId":"imported","config":config
            })),
        )
    };
    let saved = edit(json!({"displayName":"保留旧凭据","env":{"OTHER":"y"}})).await;
    let settings = fs::read_to_string(f.settings_store.path()).unwrap();
    assert!(!settings.contains("old-gateway-value") && !settings.contains("old-extra-secret"));
    let summary = &saved["instance"]["configSummary"];
    assert_eq!(summary["env"], json!({"OTHER":"y"}));
    assert_eq!(
        summary["secretEnvKeys"],
        json!(["ANTHROPIC_AUTH_TOKEN", "SVC_TOKEN"])
    );
    let cleared = edit(json!({"secretEnv":{"ANTHROPIC_AUTH_TOKEN":null}})).await;
    assert_eq!(
        cleared["instance"]["configSummary"]["secretEnvKeys"],
        json!(["SVC_TOKEN"])
    );
    f.shutdown().await;
}

#[tokio::test]
async fn changing_one_copy_keeps_shared_legacy_slots_until_last_reference_is_gone() {
    let f = Rfc06Fixture::new(None).await;
    let _:Value=call_ok(&f.dispatcher,"agent.create",Some(json!({
        "commandId":"new-gateway","instanceId":"gateway","driverKind":"claudeAgent","source":{"kind":"builtin"},
        "config":{"apiKey":"dev-fixture","secretEnv":{"CUSTOM_CREDENTIAL":"dev-only"}}
    }))).await;
    let settings = f.settings_store.load().unwrap().document;
    let a = settings.get_raw("agents.instances").unwrap()[0].clone();
    let mut b = a.clone();
    b["instanceId"] = json!("gateway2");
    f.settings_store
        .update(|doc| doc.set_raw("agents.instances", json!([a, b])))
        .unwrap();
    let env = f
        .profile_path
        .join("capabilities/.secrets")
        .join(a["secretEnvSlotId"].as_str().unwrap());
    let api = f
        .profile_path
        .join("agents/.secrets")
        .join(a["secretSlotId"].as_str().unwrap());
    assert!(env.is_file() && api.is_file());
    let _: Value = call_ok(
        &f.dispatcher,
        "agent.configure",
        Some(json!({
            "agentId":"claude","instanceId":"gateway","config":{"apiKey":null,"secretEnv":null}
        })),
    )
    .await;
    assert!(
        env.is_file() && api.is_file(),
        "the second instance is still using both credentials"
    );
    let _: Value = call_ok(
        &f.dispatcher,
        "agent.delete",
        Some(json!({"instanceId":"gateway2"})),
    )
    .await;
    assert!(!env.exists() && !api.exists());
    f.shutdown().await;
}

#[tokio::test]
async fn legacy_clients_cannot_claim_reserved_spellings_of_builtin_ids() {
    let f = Rfc06Fixture::new(None).await;
    for id in ["Codex", "CLAUDE", "OpenCode-ACP", "ANTIGRAVITY"] {
        let err = call_err(
            &f.dispatcher,
            "agent.configure",
            Some(json!({
                "instanceId":id,"agentId":"claude","config":{"enabled":false}
            })),
        )
        .await;
        assert_eq!(err, ErrorCode::Conflict);
    }
    f.shutdown().await;
}
