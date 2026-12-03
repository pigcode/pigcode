#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

//! RFC 06 Stage 1 integration tests:
//! - Zero phantom `ACP Agent` default & legacy bare `"acp"` placeholder filtering
//! - Fast `PATH` auto-discovery of `builtin_acp_presets()`, `agent.delete` dismissal, and re-enable
//! - Lossless partial-patch `agent.configure`, `#RRGGBB` validation, `customModels` & `"default"`
//!   filtering, `enabled: false` blocking `thread.create`, built-in `"claude"` reset vs reject
//! - Account Pool RPCs (`account.*`), secret sealing, instance pinning, unbind-on-delete,
//!   unified `agent.probe` for Claude carrying Account Pool env, and Mobile path sanitization.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use pigcode_host::agents::acp::AcpAdapter;
use pigcode_host::agents::claude::ClaudeAdapter;
use pigcode_host::agents::process_tree::ProcessTreeRegistry;
use pigcode_host::agents::{AgentAdapter, AgentRegistry, RunScheduler, SchedulerConfig};
use pigcode_host::capabilities::{AccountManager, AccountScanRoots, CapabilitySecretStore};
use pigcode_host::config::HostConfig;
use pigcode_host::crypto::{AgentSecretStore, MasterKey};
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::rpc::{
    DesktopRpcDeps, DesktopRpcDispatcher, InstanceSyncConfig, MobileRpcConfig, MobileRpcDispatcher,
    RoleRpcDispatcher, load_mobile_agent_instances,
};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::StorageHandle;
use pigcode_host::transport::{
    AuthenticatedPeer, PeerMessageSender, ReadySessionHandler, TransportConfig, TransportService,
};
use pigcode_protocol::TransportChannel;
use pigcode_protocol::domain::{
    AccountFamily, AccountSignInPhase, AgentAccountBinding, AgentInstanceOrigin, CommandId,
    DeviceId, DevicePlatform, DeviceRole, PermissionMode,
};
use pigcode_protocol::methods::{
    AccountDeleteParams, AccountDeleteResult, AccountListParams, AccountListResult,
    AccountRenameParams, AccountRenameResult, AccountSelectParams, AccountSelectResult,
    AccountSignInStartParams, AccountSignInStartResult, AccountSignInStatusParams,
    AccountUpsertApiGatewayParams, AccountUpsertApiGatewayResult, AgentConfigureParams,
    AgentConfigureResult, AgentDeleteParams, AgentDeleteResult, AgentListResult, AgentProbeParams,
    AgentProbeResult, ProjectAddParams, ProjectAddResult, ThreadCreateParams,
    ThreadDraftOptionsResult, desktop_only, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcFailure, RpcMessage, RpcRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use uuid::Uuid;

struct NoopReadySessionHandler;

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
        registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
        registry.register(Arc::new(AcpAdapter::new()) as Arc<dyn AgentAdapter>);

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
        );
        // Isolate PATH strictly to our temp `bin_dir` so host-machine CLIs never leak into tests.
        let isolated_path = OsString::from(bin_dir.as_os_str());
        deps.effective_path = Some(isolated_path.clone());
        deps.account_manager = AccountManager::with_scan_roots(
            profile_path.clone(),
            settings_store.clone(),
            master_key,
            ProcessTreeRegistry::new(&profile_path),
            Some(isolated_path),
            AccountScanRoots {
                claude_native_dir: Some(temp_dir.path().join("empty-claude")),
                codex_native_dir: Some(temp_dir.path().join("empty-codex")),
                claude_cli_override: mock_claude_cli,
                codex_cli_override: None,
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

#[tokio::test]
async fn agent_list_omits_phantom_acp_and_ignores_legacy_bare_acp_placeholder() {
    let fixture = Rfc06Fixture::new(None).await;

    let initial: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(
        initial.instances.len(),
        1,
        "only built-in claude should be returned when PATH is empty: {:?}",
        initial.instances
    );
    let claude = &initial.instances[0];
    assert_eq!(claude.id, "claude");
    assert_eq!(claude.origin, Some(AgentInstanceOrigin::BuiltinDefault));
    assert!(!claude.customized);
    assert_eq!(claude.account_family, Some(AccountFamily::Claude));
    assert_eq!(claude.account_binding, AgentAccountBinding::FollowActive {});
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
    assert_eq!(after_legacy.instances.len(), 1);
    assert_eq!(after_legacy.instances[0].id, "claude");
    assert!(!after_legacy.instances.iter().any(|i| i.id == "acp"));

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn auto_discovers_local_acp_presets_supports_dismiss_and_reconfigure() {
    let fixture = Rfc06Fixture::new(None).await;

    // Place mock `opencode`, `agy`, and `gemini` executables in the isolated PATH.
    // `opencode` and `agy` must auto-discover with clean protocol-free names + versions, while
    // `gemini` must NOT auto-discover because `gemini-acp` was removed from built-in presets.
    let opencode_bin = fixture.bin_dir.join("opencode");
    let agy_bin = fixture.bin_dir.join("agy");
    let gemini_bin = fixture.bin_dir.join("gemini");
    write_executable(&opencode_bin, "#!/bin/sh\necho opencode 1.2.3\n");
    write_executable(&agy_bin, "#!/bin/sh\necho agy 0.9.0\n");
    write_executable(&gemini_bin, "#!/bin/sh\necho gemini 0.9.0\n");

    let discovered: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc = discovered
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp should be auto-discovered");
    assert_eq!(oc.origin, Some(AgentInstanceOrigin::AutoDiscovered));
    assert_eq!(oc.display_name, "OpenCode");
    assert_eq!(oc.preset_id.as_deref(), Some("opencode-acp"));
    assert_eq!(oc.version.as_deref(), Some("opencode 1.2.3"));
    assert!(oc.available);
    assert_eq!(
        oc.config_summary
            .as_ref()
            .and_then(|c| c.resolved_binary_path.as_deref()),
        Some(opencode_bin.to_string_lossy().as_ref())
    );
    let agy = discovered
        .instances
        .iter()
        .find(|i| i.id == "antigravity-acp")
        .expect("antigravity-acp should be auto-discovered");
    assert_eq!(agy.origin, Some(AgentInstanceOrigin::AutoDiscovered));
    assert_eq!(agy.display_name, "Antigravity");
    assert_eq!(agy.version.as_deref(), Some("agy 0.9.0"));
    assert!(
        !discovered.instances.iter().any(|i| i.id == "gemini-acp"),
        "gemini-acp must NOT be auto-discovered even when `gemini` is in PATH"
    );

    // Deleting an auto-discovered preset dismisses it into `agents.dismissedPresets`.
    let del: AgentDeleteResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_DELETE,
        Some(
            serde_json::to_value(AgentDeleteParams {
                instance_id: "opencode-acp".to_owned(),
                remove_registry_files: false,
            })
            .expect("delete params"),
        ),
    )
    .await;
    assert!(del.deleted);

    let after_dismiss: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        !after_dismiss
            .instances
            .iter()
            .any(|i| i.id == "opencode-acp"),
        "dismissed preset must stay hidden in agent.list"
    );

    // Re-configuring `opencode-acp` with a partial patch un-dismisses it and seeds preset launch cmd.
    let readded: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("opencode-acp".to_owned()),
                display_name: None,
                config: json!({
                    "accentColor": "#2563EB"
                }),
            })
            .expect("configure params"),
        ),
    )
    .await;
    assert_eq!(readded.instance.id, "opencode-acp");
    assert_eq!(readded.instance.accent_color.as_deref(), Some("#2563EB"));
    assert_eq!(
        readded
            .instance
            .config_summary
            .as_ref()
            .and_then(|c| c.command.as_deref()),
        Some("opencode")
    );
    assert_eq!(
        readded
            .instance
            .config_summary
            .as_ref()
            .map(|c| c.args.clone()),
        Some(vec!["acp".to_owned()])
    );

    let after_readd: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert!(
        after_readd.instances.iter().any(|i| i.id == "opencode-acp"),
        "re-configured preset must reappear in agent.list"
    );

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

    // Customize built-in `claude` with env, secretEnv, accentColor, customModels, hiddenModels,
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
                    "env": { "FOO_FLAG": "enabled" },
                    "secretEnv": { "PRIVATE_TOKEN": "top-secret-xyz" },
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

    // Verify plaintext secret NEVER lands in `settings.json` or `configSummary.env`.
    let raw_settings =
        fs::read_to_string(fixture.profile_path.join("settings.json")).expect("read settings.json");
    assert!(!raw_settings.contains("top-secret-xyz"));
    let summary = configured
        .instance
        .config_summary
        .as_ref()
        .expect("config summary");
    assert_eq!(
        summary.env.get("FOO_FLAG").map(String::as_str),
        Some("enabled")
    );
    assert!(!summary.env.contains_key("PRIVATE_TOKEN"));
    assert_eq!(summary.secret_env_keys, vec!["PRIVATE_TOKEN"]);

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
    let disabled_summary = disabled
        .instance
        .config_summary
        .as_ref()
        .expect("config summary");
    assert_eq!(
        disabled_summary.env.get("FOO_FLAG").map(String::as_str),
        Some("enabled")
    );
    assert_eq!(disabled_summary.secret_env_keys, vec!["PRIVATE_TOKEN"]);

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
                command_id: CommandId("cmd-disabled-agent".to_owned()),
                project_id: proj.project.id,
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

    // Deleting customized built-in `claude` resets overrides (`deleted: true`, `customized: false`).
    let reset: AgentDeleteResult = call_ok(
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
    assert!(reset.deleted);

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
async fn account_pool_rpcs_claude_probe_env_injection_unbind_and_mobile_redaction() {
    let temp_probe_dir = TempDir::new().expect("probe dir");
    let env_dump_path = temp_probe_dir.path().join("claude-probe-env.txt");
    let mock_claude = temp_probe_dir.path().join("mock-claude.sh");
    write_executable(
        &mock_claude,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.1.250 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{{"loggedIn":false}}'
  exit 1
fi
# Handle single control_request(initialize) on stdin and dump received account env.
printf "BASE=%s\nTOKEN=%s\nAPIKEY=<%s>\nCFGDIR=%s\n" \
  "$ANTHROPIC_BASE_URL" "$ANTHROPIC_AUTH_TOKEN" "$ANTHROPIC_API_KEY" "$CLAUDE_CONFIG_DIR" \
  > "{}"
IFS= read -r line
after="${{line#*\"request_id\":\"}}"
req_id="${{after%%\"*}}"
printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"models":[{{"value":"glm-4.7","displayName":"GLM 4.7"}}]}}}}}}\n' "$req_id"
exit 0
"#,
            env_dump_path.display()
        ),
    );

    let fixture = Rfc06Fixture::new(Some(mock_claude.clone())).await;

    // 1. `account.list` returns both Claude and Codex families.
    let listed: AccountListResult = call_ok(
        &fixture.dispatcher,
        desktop_only::ACCOUNT_LIST,
        Some(serde_json::to_value(AccountListParams { family: None }).expect("params")),
    )
    .await;
    assert_eq!(listed.families.len(), 2);

    // 2. Create a GLM Coding API Gateway account via `account.upsertApiGateway`.
    let upserted: AccountUpsertApiGatewayResult = call_ok(
        &fixture.dispatcher,
        desktop_only::ACCOUNT_UPSERT_API_GATEWAY,
        Some(
            serde_json::to_value(AccountUpsertApiGatewayParams {
                family: AccountFamily::Claude,
                account_id: None,
                label: "GLM Coding".to_owned(),
                provider_preset: Some("glm-coding".to_owned()),
                base_url: Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
                api_key: Some("glm-secret-token-789".to_owned()),
                auth_env_var: Some("ANTHROPIC_AUTH_TOKEN".to_owned()),
                model_overrides: BTreeMap::from([(
                    "ANTHROPIC_MODEL".to_owned(),
                    "glm-4.7".to_owned(),
                )]),
            })
            .expect("params"),
        ),
    )
    .await;
    let gw_id = upserted.account.id.clone();
    assert!(upserted.account.has_api_key);
    assert_eq!(
        upserted.account.provider_preset.as_deref(),
        Some("glm-coding")
    );

    // Plaintext secret MUST NOT appear in `settings.json`.
    let raw_settings =
        fs::read_to_string(fixture.profile_path.join("settings.json")).expect("read settings.json");
    assert!(!raw_settings.contains("glm-secret-token-789"));

    // 3. Select and rename the account.
    let selected: AccountSelectResult = call_ok(
        &fixture.dispatcher,
        desktop_only::ACCOUNT_SELECT,
        Some(
            serde_json::to_value(AccountSelectParams {
                family: AccountFamily::Claude,
                account_id: Some(gw_id.clone()),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(
        selected.family_state.active_account_id.as_deref(),
        Some(gw_id.as_str())
    );

    let renamed: AccountRenameResult = call_ok(
        &fixture.dispatcher,
        desktop_only::ACCOUNT_RENAME,
        Some(
            serde_json::to_value(AccountRenameParams {
                account_id: gw_id.clone(),
                label: "GLM 团队版".to_owned(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(renamed.account.label, "GLM 团队版");

    // 4. Configure a pinned Claude instance pointing at our mock Claude binary.
    let pinned_cfg: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude-glm".to_owned()),
                display_name: Some("Claude GLM".to_owned()),
                config: json!({
                    "binaryPath": mock_claude.to_string_lossy().to_string(),
                    "accountBinding": {
                        "mode": "pinned",
                        "accountId": gw_id
                    }
                }),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(pinned_cfg.instance.available);
    assert_eq!(
        pinned_cfg.instance.account_binding,
        AgentAccountBinding::Pinned {
            account_id: gw_id.clone()
        }
    );
    assert_eq!(
        pinned_cfg.instance.version.as_deref(),
        Some("2.1.250 (Claude Code)")
    );

    // 5. Unified `agent.probe` on Claude instance succeeds AND injects Account Pool env!
    let probed: AgentProbeResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_PROBE,
        Some(
            serde_json::to_value(AgentProbeParams {
                instance_id: Some("claude-glm".to_owned()),
                agent_id: None,
                draft_config: None,
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(
        probed.probe.ok,
        "Claude agent.probe should succeed: {:?}",
        probed.probe
    );
    assert_eq!(
        probed.probe.protocol_version.as_deref(),
        Some("claude-stream-json")
    );
    let dumped = fs::read_to_string(&env_dump_path).expect("read dumped env");
    assert!(
        dumped.contains("BASE=https://open.bigmodel.cn/api/anthropic"),
        "expected ANTHROPIC_BASE_URL in probe env, got:\n{dumped}"
    );
    assert!(
        dumped.contains("TOKEN=glm-secret-token-789"),
        "expected ANTHROPIC_AUTH_TOKEN in probe env, got:\n{dumped}"
    );
    assert!(
        dumped.contains("APIKEY=<>"),
        "expected empty ANTHROPIC_API_KEY guard in probe env, got:\n{dumped}"
    );
    assert!(
        dumped.contains(&format!("accounts/claude/{gw_id}/home")),
        "expected isolated CLAUDE_CONFIG_DIR in probe env, got:\n{dumped}"
    );

    // 6. Verify Mobile redaction strips `configSummary` and host paths in `statusMessage`.
    let mut dirty = pinned_cfg.instance.clone();
    dirty.status_message = Some(format!(
        "failed running {} with /Users/alice/.claude/settings.json",
        mock_claude.display()
    ));
    let mobile_view = dirty.for_role(DeviceRole::Mobile);
    assert!(mobile_view.config_summary.is_none());
    let msg = mobile_view.status_message.as_deref().unwrap_or("");
    assert!(!msg.contains("/Users/alice"));
    assert!(!msg.contains(&mock_claude.to_string_lossy().to_string()));

    // 7. Deleting the gateway account automatically unbinds `claude-glm` back to `FollowActive`.
    let deleted: AccountDeleteResult = call_ok(
        &fixture.dispatcher,
        desktop_only::ACCOUNT_DELETE,
        Some(
            serde_json::to_value(AccountDeleteParams {
                account_id: gw_id.clone(),
            })
            .expect("params"),
        ),
    )
    .await;
    assert!(deleted.deleted);
    assert_eq!(deleted.family_state.active_account_id, None);

    let after_del: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let glm_inst = after_del
        .instances
        .iter()
        .find(|i| i.id == "claude-glm")
        .expect("claude-glm remains configured");
    assert_eq!(
        glm_inst.account_binding,
        AgentAccountBinding::FollowActive {}
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn mobile_instance_sync_carries_account_pool_config_dir_and_async_oauth_updates() {
    let temp_dir = TempDir::new().expect("temp dir");
    let profile_path = temp_dir.path().join("profile");
    let bin_dir = temp_dir.path().join("bin");
    fs::create_dir_all(&profile_path).expect("profile dir");
    fs::create_dir_all(&bin_dir).expect("bin dir");

    // Mock Claude CLI that succeeds OAuth login asynchronously after emitting an https:// URL.
    let mock_claude = temp_dir.path().join("mock-claude-oauth.sh");
    write_executable(
        &mock_claude,
        r#"#!/bin/sh
if [ "$1" = "auth" ] && [ "$2" = "login" ]; then
  echo "Open https://claude.ai/oauth/authorize?state=mobile-sync"
  sleep 0.15
  printf '{"accessToken":"tok"}' > "$CLAUDE_CONFIG_DIR/.credentials.json"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  if [ -f "$CLAUDE_CONFIG_DIR/.credentials.json" ]; then
    echo '{"loggedIn":true,"authMethod":"oauth","subscriptionType":"max","email":"mob@example.com"}'
    exit 0
  fi
  echo '{"loggedIn":false}'
  exit 1
fi
exit 0
"#,
    );

    let settings_store = SettingsStore::in_profile_dir(&profile_path);
    let master_key = MasterKey::from_bytes([0x51; 32]);
    let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite db");
    let checkpoints = CheckpointEngine::new(GitCli::new());
    let registry = AgentRegistry::new();
    registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
    registry.register(Arc::new(AcpAdapter::new()) as Arc<dyn AgentAdapter>);

    let transport = Arc::new(
        TransportService::start(
            TransportConfig {
                default_host_name: "Mobile Sync Host".to_owned(),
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
    host_config.runtime = "mobile-sync-test".to_owned();

    let isolated_path = OsString::from(bin_dir.as_os_str());
    let mut deps = DesktopRpcDeps::from_host_components(
        &host_config,
        storage.clone(),
        scheduler.clone(),
        Arc::clone(&transport),
        settings_store.clone(),
        master_key.clone(),
    );
    deps.effective_path = Some(isolated_path.clone());
    let account_manager = AccountManager::with_scan_roots(
        profile_path.clone(),
        settings_store.clone(),
        master_key.clone(),
        ProcessTreeRegistry::new(&profile_path),
        Some(isolated_path.clone()),
        AccountScanRoots {
            claude_native_dir: Some(temp_dir.path().join("empty-claude")),
            codex_native_dir: Some(temp_dir.path().join("empty-codex")),
            claude_cli_override: Some(mock_claude),
            codex_cli_override: None,
        },
    );
    deps.account_manager = account_manager.clone();
    let desktop = DesktopRpcDispatcher::new(deps);

    let instance_sync = InstanceSyncConfig {
        settings_store: settings_store.clone(),
        secret_store: AgentSecretStore::in_profile_dir(&profile_path, master_key.clone()),
        capability_secret_store: CapabilitySecretStore::in_profile_dir(&profile_path, master_key),
        profile_dir: profile_path.clone(),
        effective_path: Some(isolated_path),
        account_manager: Some(account_manager),
    };
    let mobile = MobileRpcDispatcher::new(
        storage.clone(),
        scheduler.clone(),
        Arc::clone(transport.device_store()),
        MobileRpcConfig {
            runtime_name: "mobile-sync-test".to_owned(),
            instances: load_mobile_agent_instances(&instance_sync),
            ..MobileRpcConfig::default()
        },
    );
    let role_dispatcher = RoleRpcDispatcher::new_with_scheduler(
        desktop,
        mobile.clone(),
        &scheduler,
        Some(instance_sync.clone()),
    );

    // 1. Default host (empty `agents.instances`) synthesizes `claude` with System Default fingerprint
    //    and NEVER exposes phantom `acp` in Mobile `thread.draftOptions`!
    let peer = AuthenticatedPeer {
        connection_id: Uuid::new_v4(),
        device_id: DeviceId("mob-sync-1".to_owned()),
        device_name: "Test Phone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: pigcode_protocol::PROTOCOL_VERSION,
        capabilities: vec!["status".to_owned()],
    };
    let _notif_rx = mobile.connect_channel(peer.clone(), 32).await;
    let draft_reply = mobile
        .dispatch(
            &peer,
            RpcRequest::new("draft-1", shared::THREAD_DRAFT_OPTIONS, None),
        )
        .await;
    let draft: ThreadDraftOptionsResult = match draft_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("draftOptions"),
        other => panic!("expected Success for mobile thread.draftOptions, got {other:?}"),
    };
    assert!(
        draft.instances.iter().any(|i| i.id == "claude"),
        "Mobile draftOptions should include default claude: {:?}",
        draft.instances
    );
    assert!(
        !draft.instances.iter().any(|i| i.id == "acp"),
        "Mobile draftOptions must NEVER expose phantom acp: {:?}",
        draft.instances
    );

    let initial_fp = mobile
        .instances()
        .into_iter()
        .find(|i| i.id == "claude")
        .expect("synced default claude")
        .launch_config
        .account_fingerprint
        .expect("default claude must carry account_fingerprint");

    // 2. Create & select a Claude API Gateway account via RoleRpcDispatcher -> Mobile's default
    //    unpersisted `claude` instance immediately picks up gateway env + rotated fingerprint!
    let upsert_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "gw-1",
            desktop_only::ACCOUNT_UPSERT_API_GATEWAY,
            Some(
                serde_json::to_value(AccountUpsertApiGatewayParams {
                    family: AccountFamily::Claude,
                    account_id: None,
                    label: "GLM Mobile".to_owned(),
                    provider_preset: Some("glm-coding".to_owned()),
                    base_url: Some("https://open.bigmodel.cn/api/anthropic".to_owned()),
                    api_key: Some("mob-glm-secret".to_owned()),
                    auth_env_var: Some("ANTHROPIC_AUTH_TOKEN".to_owned()),
                    model_overrides: BTreeMap::new(),
                })
                .expect("params"),
            ),
        ))
        .await;
    let gw: AccountUpsertApiGatewayResult = match upsert_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("upsert result"),
        other => panic!("expected Success for upsert, got {other:?}"),
    };

    let _ = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "sel-1",
            desktop_only::ACCOUNT_SELECT,
            Some(
                serde_json::to_value(AccountSelectParams {
                    family: AccountFamily::Claude,
                    account_id: Some(gw.account.id.clone()),
                })
                .expect("params"),
            ),
        ))
        .await;

    let synced_after_gw = mobile
        .instances()
        .into_iter()
        .find(|i| i.id == "claude")
        .expect("synced claude after gateway select");
    assert_eq!(
        synced_after_gw
            .launch_config
            .env
            .get("ANTHROPIC_BASE_URL")
            .map(String::as_str),
        Some("https://open.bigmodel.cn/api/anthropic")
    );
    assert_eq!(
        synced_after_gw
            .launch_config
            .env
            .get("ANTHROPIC_AUTH_TOKEN")
            .map(String::as_str),
        Some("mob-glm-secret")
    );
    assert_eq!(
        synced_after_gw
            .launch_config
            .env
            .get("ANTHROPIC_API_KEY")
            .map(String::as_str),
        Some("")
    );
    let gw_fp = synced_after_gw
        .launch_config
        .account_fingerprint
        .clone()
        .expect("gateway account_fingerprint");
    assert_ne!(gw_fp, initial_fp);

    // 3. Verify `configDir` override and legacy bare `"acp"` filtering in `load_mobile_agent_instances`.
    let custom_cfg_dir = temp_dir.path().join("custom-claude-cfg");
    let _ = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "cfg-1",
            desktop_only::AGENT_CONFIGURE,
            Some(
                serde_json::to_value(AgentConfigureParams {
                    agent_id: "claude".to_owned(),
                    instance_id: Some("claude-custom-dir".to_owned()),
                    display_name: Some("Claude Custom Dir".to_owned()),
                    config: json!({
                        "configDir": custom_cfg_dir.to_string_lossy().to_string(),
                        "defaultModelId": "default"
                    }),
                })
                .expect("params"),
            ),
        ))
        .await;
    let custom_synced = mobile
        .instances()
        .into_iter()
        .find(|i| i.id == "claude-custom-dir")
        .expect("claude-custom-dir synced");
    assert_eq!(
        custom_synced
            .launch_config
            .env
            .get("CLAUDE_CONFIG_DIR")
            .map(String::as_str),
        Some(custom_cfg_dir.to_string_lossy().as_ref()),
        "instance configDir must layer above Account Pool CLAUDE_CONFIG_DIR"
    );
    assert_eq!(custom_synced.default_model_id, None);

    // 4. Start async OAuth login via `account.signInStart`; once it finishes in the background and
    //    emits `CapabilitiesChanged::Agents`, the Desktop->Mobile event bridge MUST automatically
    //    re-sync Mobile's instance catalog with the newly activated OAuth account!
    let start_reply = role_dispatcher
        .dispatch_local(RpcRequest::new(
            "oauth-1",
            desktop_only::ACCOUNT_SIGN_IN_START,
            Some(
                serde_json::to_value(AccountSignInStartParams {
                    family: AccountFamily::Claude,
                    account_id: None,
                    label: Some("OAuth Mobile".to_owned()),
                })
                .expect("params"),
            ),
        ))
        .await;
    let started: AccountSignInStartResult = match start_reply {
        RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("signInStart"),
        other => panic!("expected Success for signInStart, got {other:?}"),
    };

    // Wait for background login completion and event-bridge re-sync.
    let mut synced_oauth = false;
    for _ in 0..60 {
        let status_reply = role_dispatcher
            .dispatch_local(RpcRequest::new(
                "oauth-st",
                desktop_only::ACCOUNT_SIGN_IN_STATUS,
                Some(
                    serde_json::to_value(AccountSignInStatusParams {
                        login_session_id: started.login_session_id.clone(),
                    })
                    .expect("params"),
                ),
            ))
            .await;
        if let RpcMessage::Success(ok) = status_reply
            && let Ok(st) = serde_json::from_value::<AccountSignInStartResult>(ok.result)
            && st.phase == AccountSignInPhase::Succeeded
            && let Some(claude) = mobile.instances().into_iter().find(|i| i.id == "claude")
            && claude
                .launch_config
                .env
                .get("CLAUDE_CONFIG_DIR")
                .is_some_and(|dir| dir.contains(&started.account_id))
            && claude.launch_config.account_fingerprint.as_deref() != Some(gw_fp.as_str())
        {
            synced_oauth = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        synced_oauth,
        "Mobile instance catalog must auto-resync after async OAuth signInStart completion; current={:?}",
        mobile.instances()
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

    // 1. Desktop `agent.list` concurrently discovers models & default_model_id for both presets.
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp should be auto-discovered");
    assert_eq!(oc.origin, Some(AgentInstanceOrigin::AutoDiscovered));
    assert_eq!(oc.display_name, "OpenCode");
    assert_eq!(oc.version.as_deref(), Some("opencode 2.4.1"));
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
        .find(|i| i.id == "antigravity-acp")
        .expect("antigravity-acp should be auto-discovered");
    assert_eq!(agy.origin, Some(AgentInstanceOrigin::AutoDiscovered));
    assert_eq!(agy.display_name, "Antigravity");
    assert_eq!(agy.version.as_deref(), Some("agy 1.5.23"));
    let agy_ids: Vec<&str> = agy.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(agy_ids, vec!["gemini-2.5-pro", "claude-sonnet-4-5"]);
    assert_eq!(agy.models[0].display_name, "Gemini 2.5 Pro");
    assert_eq!(agy.default_model_id.as_deref(), Some("gemini-2.5-pro"));

    // 2. Verify Mobile instance sync + `thread.draftOptions` also exposes discovered models for
    //    both auto-discovered presets with zero host binary path leakage.
    let master_key = MasterKey::from_bytes([0x42; 32]);
    let isolated_path = OsString::from(fixture.bin_dir.as_os_str());
    let account_manager = AccountManager::with_scan_roots(
        fixture.profile_path.clone(),
        fixture.settings_store.clone(),
        master_key.clone(),
        ProcessTreeRegistry::new(&fixture.profile_path),
        Some(isolated_path.clone()),
        AccountScanRoots {
            claude_native_dir: Some(fixture._temp_dir.path().join("empty-claude")),
            codex_native_dir: Some(fixture._temp_dir.path().join("empty-codex")),
            claude_cli_override: None,
            codex_cli_override: None,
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
        account_manager: Some(account_manager),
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
        .find(|i| i.id == "antigravity-acp")
        .expect("Mobile draftOptions should include antigravity-acp");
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
async fn opencode_auto_discovery_passes_single_acp_arg_and_discovers_per_model_efforts() {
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

    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp should be auto-discovered");
    assert_eq!(oc.display_name, "OpenCode");
    assert_eq!(oc.origin, Some(AgentInstanceOrigin::AutoDiscovered));
    assert_eq!(oc.version.as_deref(), Some("opencode 2.5.0"));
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

    // 2. Desktop `agent.list` keeps BOTH auto-discovered defaults AND custom multi-instances side by side.
    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let oc_default = listed
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("default opencode-acp must coexist alongside opencode-work");
    assert_eq!(oc_default.origin, Some(AgentInstanceOrigin::AutoDiscovered));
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
        .find(|i| i.id == "antigravity-acp")
        .expect("default antigravity-acp must coexist alongside antigravity-work");
    assert_eq!(
        agy_default.origin,
        Some(AgentInstanceOrigin::AutoDiscovered)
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
            e["argv"] == json!(["acp", "--gemini-dir", agy_work_dir.to_string_lossy()])
        }),
        "expected antigravity-work spawn with argv=[\"acp\", \"--gemini-dir\", {}], got {agy_entries:?}",
        agy_work_dir.display()
    );
    assert!(
        agy_entries.iter().any(|e| {
            e["argv"] == json!(["acp", "--gemini-dir", agy_override_dir.to_string_lossy()])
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
        account_manager: None,
    };
    let mobile_instances = load_mobile_agent_instances(&sync_cfg);
    for expected_id in [
        "opencode-acp",
        "opencode-work",
        "antigravity-acp",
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
        ]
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
