#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

//! Offline deterministic integration tests for Per-Agent Usage & Rate Limits (`agent.usageCheck`),
//! live `RunScheduler` usage/rate-limit ingestion, 2m TTL cache + non-poisoning, `agent.list`
//! zero-probe guarantee, and Mobile projection redaction.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use pigcode_host::agents::acp::AcpAdapter;
use pigcode_host::agents::claude::ClaudeAdapter;
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, BoxFuture, CreateSessionRequest,
    RunEventSink, RunScheduler, SchedulerConfig, SendTurnRequest, StartRunRequest, TurnOutcome,
    TurnUsageStats,
};
use pigcode_host::capabilities::{
    ANTIGRAVITY_APP_DATA_DIR, ANTIGRAVITY_OAUTH_TOKEN_FILE, AgentUsageConfig, AgentUsageManager,
    InstanceAuthManager, InstanceScanRoots,
};
use pigcode_host::config::HostConfig;
use pigcode_host::crypto::MasterKey;
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::rpc::{DesktopRpcDeps, DesktopRpcDispatcher};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::{NewProject, NewRunUsage, NewThread, StorageHandle};
use pigcode_host::transport::{
    AuthenticatedPeer, PeerMessageSender, ReadySessionHandler, TransportConfig, TransportService,
};
use pigcode_protocol::domain::{
    AgentAuthState, AgentInstanceOption, AgentModelOption, AgentUsageLimits,
    AgentUsageUnavailableReason, AgentUsageWindow, AgentUsageWindowKind, DeviceRole,
    PermissionMode, RunId, RunStatus,
};
use pigcode_protocol::methods::{
    AgentAuthLogoutParams, AgentConfigureParams, AgentConfigureResult, AgentListResult,
    AgentUsageCheckParams, AgentUsageCheckResult, desktop_only,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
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
    ) -> pigcode_host::transport::BoxFuture<'static, RpcMessage> {
        Box::pin(async move {
            RpcMessage::Failure(pigcode_protocol::rpc::RpcFailure::new(
                request.id,
                pigcode_protocol::rpc::RpcError::new(ErrorCode::MethodNotFound, "noop"),
            ))
        })
    }
}

struct UsageFixture {
    temp_dir: TempDir,
    dispatcher: DesktopRpcDispatcher,
    agent_usage: AgentUsageManager,
    transport: Arc<TransportService>,
    scheduler: RunScheduler,
    storage: StorageHandle,
}

impl UsageFixture {
    async fn new(
        usage_config: AgentUsageConfig,
        extra_adapters: Vec<Arc<dyn AgentAdapter>>,
    ) -> Self {
        let temp_dir = TempDir::new().expect("tempdir");
        let profile_path = temp_dir.path().join("profile");
        let bin_dir = temp_dir.path().join("bin");
        fs::create_dir_all(&profile_path).expect("profile dir");
        fs::create_dir_all(&bin_dir).expect("bin dir");

        let joined_path = std::env::join_paths([bin_dir]).expect("join PATH");

        let settings_store = SettingsStore::in_profile_dir(&profile_path);
        let master_key = MasterKey::from_bytes([0x66; 32]);
        let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite");
        let checkpoints = CheckpointEngine::new(GitCli::new());
        let registry = AgentRegistry::new();
        registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
        registry.register(Arc::new(AcpAdapter::new()) as Arc<dyn AgentAdapter>);
        for adapter in extra_adapters {
            registry.register(adapter);
        }

        let transport = Arc::new(
            TransportService::start(
                TransportConfig {
                    default_host_name: "Usage Test Host".to_owned(),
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
        let mut deps = DesktopRpcDeps::from_host_components(
            &host_config,
            storage.clone(),
            scheduler.clone(),
            Arc::clone(&transport),
            settings_store,
            master_key,
            None,
        );
        deps.effective_path = Some(joined_path.clone());
        deps.instance_auth = InstanceAuthManager::with_scan_roots(
            &profile_path,
            deps.process_tree.clone(),
            Some(joined_path.clone()),
            InstanceScanRoots {
                claude_native_dir: Some(temp_dir.path().join("empty-claude")),
                codex_native_dir: Some(temp_dir.path().join("empty-codex")),
                gemini_native_dir: Some(temp_dir.path().join("empty-gemini")),
                opencode_data_dir: Some(temp_dir.path().join("empty-opencode")),
                claude_cli_override: usage_config.claude_cli_override.clone(),
                codex_cli_override: usage_config.codex_cli_override.clone(),
                agy_cli_override: usage_config.agy_cli_override.clone(),
            },
        );

        let agent_usage = AgentUsageManager::with_config(
            Some(joined_path),
            deps.process_tree.clone(),
            usage_config,
        );
        scheduler.set_agent_usage(Some(agent_usage.clone()));
        deps.agent_usage = agent_usage.clone();

        let dispatcher = DesktopRpcDispatcher::new(deps);
        Self {
            temp_dir,
            dispatcher,
            agent_usage,
            transport,
            scheduler,
            storage,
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
        other => panic!("unexpected RPC response for `{method}`: {other:?}"),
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
fn write_executable_script(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create script parent");
    }
    fs::write(path, script).expect("write mock script");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

async fn configure_instance(
    dispatcher: &DesktopRpcDispatcher,
    instance_id: &str,
    agent_id: &str,
    config: Value,
) -> AgentConfigureResult {
    call_ok(
        dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                instance_id: Some(instance_id.to_owned()),
                agent_id: agent_id.to_owned(),
                display_name: None,
                config,
            })
            .expect("serialize AgentConfigureParams"),
        ),
    )
    .await
}

fn new_thread(
    project_id: pigcode_protocol::ProjectId,
    title: &str,
    agent_id: &str,
    instance_id: &str,
) -> NewThread {
    NewThread {
        id: None,
        project_id,
        parent_thread_id: None,
        worktree_id: None,
        title: title.to_owned(),
        default_agent_id: agent_id.to_owned(),
        default_instance_id: Some(instance_id.to_owned()),
        permission_mode: PermissionMode::default(),
        plan_mode: false,
        pinned: false,
        created_at: None,
    }
}

#[cfg(unix)]
#[tokio::test]
async fn antigravity_isolated_usage_probe_env_and_api_key_unsupported() {
    let script_dir = TempDir::new().expect("script dir");
    let agy_bin = script_dir.path().join("agy");
    let env_log = script_dir.path().join("agy_env.log");

    write_executable_script(
        &agy_bin,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' "agy 1.12.0"
  exit 0
fi
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  TOKEN_CONTENT=""
  if [ -f "$GEMINI_HOME/antigravity-cli/{}" ]; then
    IFS= read -r TOKEN_CONTENT < "$GEMINI_HOME/antigravity-cli/{}"
  fi
  printf 'HOME=%s|GEMINI_HOME=%s|CLI_FILE=%s|ACP_FILE=%s|SSH=%s|TOK=%s\n' \
    "$HOME" "$GEMINI_HOME" "$AGY_CLI_FORCE_FILE_TOKEN_STORAGE" "$AGY_ACP_FORCE_FILE_STORAGE" "$SSH_CONNECTION" "$TOKEN_CONTENT" >> "{}"
  printf '%s\n' '{{"command":{{"data":{{"plan":"Pro","groups":[{{"name":"Gemini Pro","buckets":[{{"window":"5h","remaining_fraction":0.65,"reset_time":"2026-12-04T15:00:00Z"}},{{"window":"weekly","remaining_fraction":1.0,"reset_time":"1970-01-01T00:00:00Z"}}]}}]}}}}}}'
  exit 0
fi
exit 1
"#,
            ANTIGRAVITY_OAUTH_TOKEN_FILE,
            ANTIGRAVITY_OAUTH_TOKEN_FILE,
            env_log.display()
        ),
    );

    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(script_dir.path().join("no-claude")),
        codex_native_dir: Some(script_dir.path().join("no-codex")),
        agy_cli_override: Some(agy_bin.clone()),
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    // 1. Authenticated isolated Antigravity profile.
    let work_dir = fixture.temp_dir.path().join("agy-work-cfg");
    let token_path = work_dir
        .join(ANTIGRAVITY_APP_DATA_DIR)
        .join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
    fs::create_dir_all(token_path.parent().expect("parent")).expect("mkdir");
    fs::write(&token_path, r#"{"access_token":"work-secret-token"}"#).expect("write token");

    configure_instance(
        &fixture.dispatcher,
        "agy-work",
        "acp",
        json!({
            "command": agy_bin.to_string_lossy(),
            "args": ["acp"],
            "configDir": work_dir.to_string_lossy(),
            "presetId": "antigravity-acp",
        }),
    )
    .await;

    // 2. Unauthenticated isolated Antigravity profile (missing oauth_token.json).
    let empty_dir = fixture.temp_dir.path().join("agy-empty-cfg");
    fs::create_dir_all(&empty_dir).expect("mkdir");
    configure_instance(
        &fixture.dispatcher,
        "agy-empty",
        "acp",
        json!({
            "command": agy_bin.to_string_lossy(),
            "args": ["acp"],
            "configDir": empty_dir.to_string_lossy(),
            "presetId": "antigravity-acp",
        }),
    )
    .await;

    // 3. API Key mode Antigravity profile.
    configure_instance(
        &fixture.dispatcher,
        "agy-apikey",
        "acp",
        json!({
            "command": agy_bin.to_string_lossy(),
            "args": ["acp"],
            "presetId": "antigravity-acp",
            "authMethodId": "gemini-api-key",
        }),
    )
    .await;

    let work_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-work".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    let work_snap = work_res.usage.get("agy-work").expect("agy-work snapshot");
    assert_eq!(work_snap.limits.unavailable_reason, None);
    assert_eq!(work_snap.limits.plan.as_deref(), Some("Pro"));
    assert_eq!(work_snap.limits.windows.len(), 2);

    let session_win = work_snap
        .limits
        .windows
        .iter()
        .find(|w| w.kind == AgentUsageWindowKind::Session)
        .expect("5h bucket");
    assert!((session_win.used_percent - 35.0).abs() < 0.05);
    assert!(session_win.resets_at_ms.is_some());

    let untouched_win = work_snap
        .limits
        .windows
        .iter()
        .find(|w| w.kind == AgentUsageWindowKind::Weekly)
        .expect("weekly bucket");
    assert!((untouched_win.used_percent - 0.0).abs() < 0.05);
    assert_eq!(
        untouched_win.resets_at_ms, None,
        "epoch-0 reset_time must normalize to None"
    );

    let empty_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-empty".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        empty_res.usage["agy-empty"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unauthenticated)
    );

    let api_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-apikey".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        api_res.usage["agy-apikey"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unsupported)
    );

    // Verify `agy usage --json` was ONLY invoked once (for `agy-work`) with isolated env & staged token!
    let log_text = fs::read_to_string(&env_log).expect("read agy env log");
    let lines: Vec<&str> = log_text.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "only authenticated isolated instance may spawn agy usage"
    );
    let line = lines[0];
    assert!(
        line.contains("CLI_FILE=1"),
        "missing CLI force file flag: {line}"
    );
    assert!(
        line.contains("ACP_FILE=1"),
        "missing ACP force file flag: {line}"
    );
    assert!(
        line.contains("SSH=127.0.0.1"),
        "missing SSH_CONNECTION trick: {line}"
    );
    assert!(
        line.contains(r#"TOK={"access_token":"work-secret-token"}"#),
        "staged isolated token mismatch: {line}"
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn claude_usage_probe_gateway_unsupported_and_jsonl_sqlite_merge() {
    let script_dir = TempDir::new().expect("script dir");
    let claude_bin = script_dir.path().join("claude");
    let invoke_log = script_dir.path().join("claude_usage.log");

    write_executable_script(
        &claude_bin,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' "2.1.100 (Claude Code)"
  exit 0
fi
while IFS= read -r line; do
  rid=${{line#*'"request_id":"'}}
  rid=${{rid%%'"'*}}
  case "$line" in
    *'"subtype":"initialize"'*)
      printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"subscription_type":"max","models":[]}}}}}}\n' "$rid"
      ;;
    *'"subtype":"get_usage"'*)
      printf 'get_usage:%s:%s\n' "$CLAUDE_CONFIG_DIR" "$MOCK_CLAUDE_MODE" >> "{}"
      if [ "$MOCK_CLAUDE_MODE" = "unavailable" ]; then
        printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"rate_limits_available":false}}}}}}\n' "$rid"
      else
        printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"subscription_type":"max","five_hour":{{"utilization":42.5,"resets_at":"2026-12-04T18:00:00Z"}},"seven_day":{{"utilization":12.0,"resets_at":"2026-12-10T00:00:00Z"}},"seven_day_sonnet":{{"utilization":8.5}},"extra_usage":{{"is_enabled":true,"used_credits":525,"monthly_limit":2000,"utilization":26.25}}}}}}}}\n' "$rid"
      fi
      exit 0
      ;;
  esac
done
"#,
            invoke_log.display()
        ),
    );

    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(script_dir.path().join("no-native-claude")),
        codex_native_dir: Some(script_dir.path().join("no-codex")),
        claude_cli_override: Some(claude_bin.clone()),
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    // 1. Claude Max isolated profile with local JSONL transcript (containing duplicate message.id:requestId).
    let max_dir = fixture.temp_dir.path().join("claude-max");
    let proj_dir = max_dir.join("projects").join("demo");
    fs::create_dir_all(&proj_dir).expect("mkdir");
    fs::write(max_dir.join(".credentials.json"), r#"{"claudeAiOauth":{}}"#).expect("creds");
    let now_rfc3339 = Utc::now().to_rfc3339();
    let jsonl_content = format!(
        concat!(
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req-1","costUSD":0.02,"message":{{"id":"msg-1","model":"claude-sonnet-4-6","usage":{{"input_tokens":500,"output_tokens":100,"cache_read_input_tokens":50}}}}}}"#,
            "\n",
            r#"{{"type":"assistant","timestamp":"{ts}","requestId":"req-1","costUSD":0.05,"message":{{"id":"msg-1","model":"claude-sonnet-4-6","usage":{{"input_tokens":500,"output_tokens":300,"cache_read_input_tokens":50}}}}}}"#,
            "\n",
            r#"{{"type":"assistant","timestamp":"2025-01-01T00:00:00Z","requestId":"req-old","costUSD":0.10,"message":{{"id":"msg-old","model":"claude-opus-4-6","usage":{{"input_tokens":1000,"output_tokens":200,"cache_read_input_tokens":0}}}}}}"#,
            "\n"
        ),
        ts = now_rfc3339
    );
    fs::write(proj_dir.join("session.jsonl"), jsonl_content).expect("write jsonl");

    configure_instance(
        &fixture.dispatcher,
        "claude-max",
        "claude",
        json!({
            "binaryPath": claude_bin.to_string_lossy(),
            "configDir": max_dir.to_string_lossy(),
        }),
    )
    .await;

    // Seed a smaller SQLite run_usage entry for `claude-max` to verify `max` merge avoids double-counting.
    let project = fixture
        .storage
        .create_project(NewProject {
            id: None,
            name: "UsageProj".to_owned(),
            root_path: fixture.temp_dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("create project");
    let thread = fixture
        .storage
        .create_thread(new_thread(
            project.id.clone(),
            "Usage Thread",
            "claude",
            "claude-max",
        ))
        .await
        .expect("create thread");
    fixture
        .storage
        .record_run_usage(NewRunUsage {
            run_id: RunId("run_claude_1".to_owned()),
            thread_id: thread.id.clone(),
            instance_id: "claude-max".to_owned(),
            agent_id: "claude".to_owned(),
            model_id: Some("claude-sonnet-4-6".to_owned()),
            input_tokens: 400,
            output_tokens: 200,
            cached_input_tokens: 25,
            cache_creation_tokens: 0,
            reasoning_tokens: 0,
            context_used_tokens: None,
            context_window: None,
            last_input_tokens: None,
            last_cache_read_tokens: None,
            last_cache_creation_tokens: None,
            last_output_tokens: None,
            last_reasoning_tokens: None,
            cost_usd: Some(0.03),
            created_at_ms: Utc::now().timestamp_millis(),
        })
        .await
        .expect("record run usage");

    // 2. Claude API Gateway profile -> Unsupported without spawning CLI.
    configure_instance(
        &fixture.dispatcher,
        "claude-gw",
        "claude",
        json!({
            "binaryPath": claude_bin.to_string_lossy(),
            "env": {
                "ANTHROPIC_BASE_URL": "https://gateway.example.internal",
            },
        }),
    )
    .await;

    // 3. Claude instance returning `rate_limits_available: false` -> Unsupported.
    let unavail_dir = fixture.temp_dir.path().join("claude-unavail");
    fs::create_dir_all(&unavail_dir).expect("mkdir");
    fs::write(
        unavail_dir.join(".credentials.json"),
        r#"{"claudeAiOauth":{}}"#,
    )
    .expect("creds");
    configure_instance(
        &fixture.dispatcher,
        "claude-unavail",
        "claude",
        json!({
            "binaryPath": claude_bin.to_string_lossy(),
            "configDir": unavail_dir.to_string_lossy(),
            "env": {
                "MOCK_CLAUDE_MODE": "unavailable",
            },
        }),
    )
    .await;

    let max_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("claude-max".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    let snap = max_res.usage.get("claude-max").expect("claude-max snap");
    assert_eq!(snap.limits.unavailable_reason, None);
    assert_eq!(snap.limits.plan.as_deref(), Some("max"));
    assert_eq!(snap.limits.windows.len(), 4);
    let five_h = snap
        .limits
        .windows
        .iter()
        .find(|w| w.id == "five_hour")
        .expect("five_hour window");
    assert_eq!(five_h.kind, AgentUsageWindowKind::Session);
    assert!((five_h.used_percent - 42.5).abs() < 0.05);
    assert!(snap.limits.windows.iter().any(|w| w.id == "seven_day"));
    assert!(
        snap.limits
            .windows
            .iter()
            .any(|w| w.id == "seven_day_sonnet")
    );
    assert!(snap.limits.windows.iter().any(|w| w.id == "extra_usage"));

    // Verify JSONL dedupe + max-merge with SQLite:
    // JSONL deduped today = 500 in + 300 out + 50 cache = 850 tokens (SQLite = 625) -> max = 850!
    // JSONL deduped total = 850 + 1200 old = 2050 tokens!
    assert_eq!(snap.local_usage.today_tokens, 850);
    assert_eq!(snap.local_usage.total_tokens, 2050);
    assert_eq!(snap.local_usage.today_cost_usd, Some(0.05));
    assert_eq!(snap.local_usage.total_cost_usd, Some(0.15));
    assert_eq!(snap.local_usage.today_turns, 1);

    let gw_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("claude-gw".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        gw_res.usage["claude-gw"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unsupported)
    );

    let unavail_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("claude-unavail".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        unavail_res.usage["claude-unavail"]
            .limits
            .unavailable_reason,
        Some(AgentUsageUnavailableReason::Unsupported)
    );

    // Ensure `claude-gw` never triggered a usage CLI probe.
    let log_text = fs::read_to_string(&invoke_log).unwrap_or_default();
    assert!(
        !log_text.contains("claude-gw"),
        "gateway instance must not spawn claude get_usage"
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn codex_app_server_usage_probe_unauthenticated_and_api_key() {
    let script_dir = TempDir::new().expect("script dir");
    let codex_bin = script_dir.path().join("codex");
    let home_log = script_dir.path().join("codex_home.log");

    write_executable_script(
        &codex_bin,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "codex-cli 0.42.0"
  exit 0
fi
if [ "$1" = "app-server" ]; then
  echo "$CODEX_HOME" >> "{}"
  while IFS= read -r line; do
    case "$line" in
      *'"method":"initialize"'*)
        echo '{{"jsonrpc":"2.0","id":1,"result":{{"userAgent":"codex-test"}}}}'
        ;;
      *'"method":"account/rateLimits/read"'*)
        echo '{{"jsonrpc":"2.0","id":2,"result":{{"rateLimits":{{"planType":"plus","primary":{{"usedPercent":25,"windowDurationMins":300,"resetsAt":1893456000}},"secondary":{{"usedPercent":60,"windowDurationMins":10080,"resetsAt":1894060800}}}}}}}}'
        exit 0
        ;;
    esac
  done
  exit 0
fi
exit 1
"#,
            home_log.display()
        ),
    );

    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(script_dir.path().join("no-claude")),
        codex_native_dir: Some(script_dir.path().join("no-codex")),
        codex_cli_override: Some(codex_bin.clone()),
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    // 1. Authenticated isolated Codex profile with `auth.json` inside shadow_home.
    let shadow_ok = fixture.temp_dir.path().join("codex-work-home");
    fs::create_dir_all(&shadow_ok).expect("mkdir");
    fs::write(
        shadow_ok.join("auth.json"),
        r#"{"tokens":{"access_token":"x"}}"#,
    )
    .expect("auth");

    configure_instance(
        &fixture.dispatcher,
        "codex-work",
        "acp",
        json!({
            "command": codex_bin.to_string_lossy(),
            "shadowHome": shadow_ok.to_string_lossy(),
            "presetId": "codex-acp",
        }),
    )
    .await;

    // 2. Unauthenticated isolated Codex profile (missing `auth.json`).
    let shadow_empty = fixture.temp_dir.path().join("codex-empty-home");
    fs::create_dir_all(&shadow_empty).expect("mkdir");
    configure_instance(
        &fixture.dispatcher,
        "codex-empty",
        "acp",
        json!({
            "command": codex_bin.to_string_lossy(),
            "shadowHome": shadow_empty.to_string_lossy(),
            "presetId": "codex-acp",
        }),
    )
    .await;

    // 3. API Key mode Codex profile.
    configure_instance(
        &fixture.dispatcher,
        "codex-apikey",
        "acp",
        json!({
            "command": codex_bin.to_string_lossy(),
            "presetId": "codex-acp",
            "env": {
                "OPENAI_API_KEY": "sk-test-123",
            },
        }),
    )
    .await;

    let work_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("codex-work".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    let snap = work_res.usage.get("codex-work").expect("codex-work snap");
    assert_eq!(snap.limits.unavailable_reason, None);
    assert_eq!(snap.limits.plan.as_deref(), Some("plus"));
    assert_eq!(snap.limits.windows.len(), 2);
    let primary = snap
        .limits
        .windows
        .iter()
        .find(|w| w.kind == AgentUsageWindowKind::Session)
        .expect("5h window");
    assert!((primary.used_percent - 25.0).abs() < 0.05);
    assert_eq!(primary.resets_at_ms, Some(1_893_456_000_000));
    let secondary = snap
        .limits
        .windows
        .iter()
        .find(|w| w.kind == AgentUsageWindowKind::Weekly)
        .expect("7d window");
    assert!((secondary.used_percent - 60.0).abs() < 0.05);

    let empty_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("codex-empty".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        empty_res.usage["codex-empty"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unauthenticated)
    );

    let key_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("codex-apikey".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;
    assert_eq!(
        key_res.usage["codex-apikey"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unsupported)
    );

    // Verify only `codex-work` invoked `codex app-server` and received its isolated `CODEX_HOME`.
    let log_text = fs::read_to_string(&home_log).expect("read codex home log");
    let lines: Vec<&str> = log_text.lines().collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0], shadow_ok.to_string_lossy());

    fixture.shutdown().await;
}

#[tokio::test]
async fn opencode_unsupported_limits_with_full_sqlite_local_usage() {
    let temp = TempDir::new().expect("temp");
    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(temp.path().join("no-claude")),
        codex_native_dir: Some(temp.path().join("no-codex")),
        opencode_native_data_dir: Some(temp.path().join("no-opencode")),
        inherit_process_opencode_env: false,
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    configure_instance(
        &fixture.dispatcher,
        "opencode-work",
        "acp",
        json!({
            "command": "opencode",
            "args": ["acp"],
            "presetId": "opencode-acp",
        }),
    )
    .await;

    let project = fixture
        .storage
        .create_project(NewProject {
            id: None,
            name: "OpenCodeProj".to_owned(),
            root_path: fixture.temp_dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = fixture
        .storage
        .create_thread(new_thread(
            project.id.clone(),
            "OpenCode Thread",
            "acp",
            "opencode-work",
        ))
        .await
        .expect("thread");

    let now_ms = Utc::now().timestamp_millis();
    let three_days_ms = 3 * 24 * 60 * 60 * 1000;
    let ten_days_ms = 10 * 24 * 60 * 60 * 1000;

    for (id, model, in_tok, out_tok, cache_tok, cost, ts) in [
        (
            "run_oc_1",
            "gpt-5.2",
            1000,
            500,
            100,
            Some(0.05),
            now_ms - 1_000,
        ),
        (
            "run_oc_2",
            "gpt-5.2",
            2000,
            1000,
            0,
            Some(0.10),
            now_ms - three_days_ms,
        ),
        (
            "run_oc_3",
            "claude-sonnet-4-6",
            4000,
            1000,
            500,
            Some(0.25),
            now_ms - ten_days_ms,
        ),
    ] {
        fixture
            .storage
            .record_run_usage(NewRunUsage {
                run_id: RunId(id.to_owned()),
                thread_id: thread.id.clone(),
                instance_id: "opencode-work".to_owned(),
                agent_id: "acp".to_owned(),
                model_id: Some(model.to_owned()),
                input_tokens: in_tok,
                output_tokens: out_tok,
                cached_input_tokens: cache_tok,
                cache_creation_tokens: 0,
                reasoning_tokens: 0,
                context_used_tokens: None,
                context_window: None,
                last_input_tokens: None,
                last_cache_read_tokens: None,
                last_cache_creation_tokens: None,
                last_output_tokens: None,
                last_reasoning_tokens: None,
                cost_usd: cost,
                created_at_ms: ts,
            })
            .await
            .expect("record run usage");
    }

    let res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("opencode-work".to_owned()),
                force_refresh: false,
            })
            .expect("serialize"),
        ),
    )
    .await;

    let snap = res.usage.get("opencode-work").expect("opencode snap");
    assert_eq!(
        snap.limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unauthenticated)
    );
    assert!(snap.limits.windows.is_empty());
    assert_eq!(snap.local_usage.today_tokens, 1600);
    assert_eq!(snap.local_usage.week_tokens, 4600);
    assert_eq!(snap.local_usage.total_tokens, 10100);
    assert_eq!(snap.local_usage.today_cost_usd, Some(0.05));
    assert_eq!(snap.local_usage.week_cost_usd, Some(0.15));
    assert_eq!(snap.local_usage.total_cost_usd, Some(0.4));
    assert_eq!(snap.local_usage.today_turns, 1);
    assert_eq!(snap.local_usage.week_turns, 2);
    assert_eq!(snap.local_usage.by_model.len(), 2);
    assert_eq!(snap.local_usage.by_model[0].model_id, "claude-sonnet-4-6");
    assert_eq!(snap.local_usage.by_model[0].total_tokens, 5500);
    assert_eq!(snap.local_usage.by_model[1].model_id, "gpt-5.2");
    assert_eq!(snap.local_usage.by_model[1].total_tokens, 4600);

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn cache_ttl_force_refresh_non_poisoning_and_agent_list_never_probes() {
    let script_dir = TempDir::new().expect("script dir");
    let agy_bin = script_dir.path().join("agy");
    let probe_count_file = script_dir.path().join("probe_count.log");
    let fail_flag_file = script_dir.path().join("fail_flag");

    write_executable_script(
        &agy_bin,
        &format!(
            r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' "agy 1.12.0"
  exit 0
fi
if [ "$1" = "usage" ] && [ "$2" = "--json" ]; then
  printf '%s\n' "hit" >> "{}"
  if [ -f "{}" ]; then
    printf '%s\n' "transient upstream 503" >&2
    exit 1
  fi
  printf '%s\n' '{{"command":{{"data":{{"plan":"Ultra","groups":[{{"name":"Gemini Pro","buckets":[{{"window":"5h","remaining_fraction":0.80,"reset_time":"2026-12-04T20:00:00Z"}}]}}]}}}}}}'
  exit 0
fi
exit 1
"#,
            probe_count_file.display(),
            fail_flag_file.display()
        ),
    );

    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(script_dir.path().join("no-claude")),
        codex_native_dir: Some(script_dir.path().join("no-codex")),
        agy_cli_override: Some(agy_bin.clone()),
        cache_ttl: Duration::from_secs(120),
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    for name in ["agy-cache", "agy-cold-fail"] {
        let dir = fixture.temp_dir.path().join(format!("{name}-cfg"));
        let tok = dir
            .join(ANTIGRAVITY_APP_DATA_DIR)
            .join(ANTIGRAVITY_OAUTH_TOKEN_FILE);
        fs::create_dir_all(tok.parent().expect("parent")).expect("mkdir");
        fs::write(&tok, r#"{"access_token":"tok"}"#).expect("write");
        configure_instance(
            &fixture.dispatcher,
            name,
            "acp",
            json!({
                "command": agy_bin.to_string_lossy(),
                "args": ["acp"],
                "configDir": dir.to_string_lossy(),
                "presetId": "antigravity-acp",
            }),
        )
        .await;
    }

    let hit_count = || -> usize {
        fs::read_to_string(&probe_count_file)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };

    // 1. `agent.list` MUST NEVER spawn usage probes!
    let list_before: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(hit_count(), 0, "agent.list must never spawn usage CLI");
    let before_opt = list_before
        .instances
        .iter()
        .find(|i| i.id == "agy-cache")
        .expect("agy-cache in list");
    assert_eq!(before_opt.usage_limits, None);

    // 2. First `agent.usageCheck` populates cache.
    let first: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-cache".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(hit_count(), 1);
    assert!((first.usage["agy-cache"].limits.windows[0].used_percent - 20.0).abs() < 0.05);

    // 3. `agent.list` now synchronously hydrates cached `usage_limits` without probing!
    let list_after: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(hit_count(), 1);
    let cached_limits = list_after
        .instances
        .iter()
        .find(|i| i.id == "agy-cache")
        .and_then(|i| i.usage_limits.as_ref())
        .expect("cached usage_limits hydrated in agent.list");
    assert_eq!(cached_limits.plan.as_deref(), Some("Ultra"));
    assert!((cached_limits.windows[0].used_percent - 20.0).abs() < 0.05);

    // 4. Subsequent `agent.usageCheck` within 2m TTL serves from cache (zero new CLI spawns).
    let _: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-cache".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(hit_count(), 1, "2m TTL cache hit must skip CLI probe");

    // 5. Enable transient failure and force refresh: must return `ProbeFailed` WITHOUT
    //    clobbering previously valid cached windows!
    fs::write(&fail_flag_file, "1").expect("set fail flag");
    let failed: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-cache".to_owned()),
                force_refresh: true,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(hit_count(), 2);
    assert_eq!(
        failed.usage["agy-cache"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::ProbeFailed)
    );

    let list_after_fail: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let preserved = list_after_fail
        .instances
        .iter()
        .find(|i| i.id == "agy-cache")
        .and_then(|i| i.usage_limits.as_ref())
        .expect("previously valid cache must survive transient ProbeFailed");
    assert!((preserved.windows[0].used_percent - 20.0).abs() < 0.05);

    // 6. Cold instance hitting `ProbeFailed` must NOT be cached (next non-forced check retries!).
    let cold_fail: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-cold-fail".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(hit_count(), 3);
    assert_eq!(
        cold_fail.usage["agy-cold-fail"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::ProbeFailed)
    );

    fs::remove_file(&fail_flag_file).expect("clear fail flag");
    let cold_retry: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("agy-cold-fail".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(
        hit_count(),
        4,
        "failed probe must not poison cache; next non-forced check must retry"
    );
    assert_eq!(
        cold_retry.usage["agy-cold-fail"].limits.unavailable_reason,
        None
    );

    // 7. `agent.authLogout` invalidates cached usage limits immediately!
    let _: Value = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_AUTH_LOGOUT,
        Some(
            serde_json::to_value(AgentAuthLogoutParams {
                instance_id: "agy-cache".to_owned(),
            })
            .expect("ser"),
        ),
    )
    .await;
    let list_after_logout: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let after_logout = list_after_logout
        .instances
        .iter()
        .find(|i| i.id == "agy-cache")
        .expect("agy-cache");
    assert_eq!(
        after_logout.usage_limits, None,
        "logout must invalidate cached usage limits"
    );

    fixture.shutdown().await;
}

struct UsageTelemetryMockAdapter;

impl AgentAdapter for UsageTelemetryMockAdapter {
    fn id(&self) -> &'static str {
        "usage-mock"
    }

    fn display_name(&self) -> &'static str {
        "Usage Mock"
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
                available: true,
                version: Some("1.0.0".to_owned()),
                binary_path: None,
                reason: None,
                auth: None,
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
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
        req: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: format!("sess-{}", req.host_session_id),
                native_session_id: Some("native-usage-1".to_owned()),
                live_only: false,
            })
        })
    }

    fn send<'a>(
        &'a self,
        _req: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            sink.emit(AgentEvent::SessionStarted {
                native_session_id: "native-usage-1".to_owned(),
                model_id: Some("claude-sonnet-4-6".to_owned()),
            })
            .await?;
            sink.emit(AgentEvent::RateLimitObserved {
                window: AgentUsageWindow {
                    id: "five_hour".to_owned(),
                    kind: AgentUsageWindowKind::Session,
                    label: "5 小时限额".to_owned(),
                    used_percent: 77.5,
                    resets_at_ms: Some(1_893_456_000_000),
                    window_duration_mins: Some(300),
                },
                plan: Some("max".to_owned()),
            })
            .await?;
            sink.emit(AgentEvent::MessageAssistant {
                text: "done".to_owned(),
                parent_tool_use_id: None,
            })
            .await?;
            Ok(TurnOutcome {
                native_session_id: Some("native-usage-1".to_owned()),
                final_text: Some("done".to_owned()),
                stop_reason: Some("end_turn".to_owned()),
                dispose_after_turn: false,
                usage: Some(TurnUsageStats {
                    input_tokens: 1200,
                    output_tokens: 450,
                    cached_input_tokens: 300,
                    cost_usd: Some(0.0125),
                    model_id: None,
                    ..TurnUsageStats::default()
                }),
            })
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

#[tokio::test]
async fn scheduler_persists_run_usage_and_ingests_live_rate_limit_and_mobile_strips_limits() {
    let temp = TempDir::new().expect("temp");
    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(temp.path().join("no-claude")),
        codex_native_dir: Some(temp.path().join("no-codex")),
        opencode_native_data_dir: Some(temp.path().join("no-opencode")),
        inherit_process_opencode_env: false,
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(
        usage_cfg,
        vec![Arc::new(UsageTelemetryMockAdapter) as Arc<dyn AgentAdapter>],
    )
    .await;

    let project = fixture
        .storage
        .create_project(NewProject {
            id: None,
            name: "TelemetryProj".to_owned(),
            root_path: fixture.temp_dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = fixture
        .storage
        .create_thread(new_thread(
            project.id.clone(),
            "Telemetry Thread",
            "usage-mock",
            "usage-mock",
        ))
        .await
        .expect("thread");

    let mut events_rx = fixture.scheduler.subscribe_events();
    let mut req = StartRunRequest::new(thread.id.clone(), "hello usage");
    req.agent_id = Some("usage-mock".to_owned());
    req.instance_id = Some("usage-mock".to_owned());
    let started = fixture.scheduler.start_run(req).await.expect("start run");
    let report = fixture
        .scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("wait for run");
    assert_eq!(report.status, RunStatus::Completed);

    // 0. P2-5: Adapter-reported `SessionStarted.model_id` persisted onto `threads.observed_model_id`
    //    + `observed_model_run_id` AND broadcast live via `HostEvent::ThreadChanged`!
    let updated_thread = fixture
        .storage
        .get_thread(thread.id.clone())
        .await
        .expect("get thread")
        .expect("thread exists");
    assert_eq!(
        updated_thread.observed_model_id.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(
        updated_thread.observed_model_run_id.as_ref(),
        Some(&started.run_id)
    );
    let mut saw_observed_thread_changed = false;
    while let Ok(evt) = events_rx.try_recv() {
        if let pigcode_protocol::HostEvent::ThreadChanged { thread: th } = evt
            && th.id == thread.id
            && th.observed_model_id.as_deref() == Some("claude-sonnet-4-6")
            && th.observed_model_run_id.as_ref() == Some(&started.run_id)
        {
            saw_observed_thread_changed = true;
        }
    }
    assert!(
        saw_observed_thread_changed,
        "P2-5: SessionStarted observed_model_id must broadcast live HostEvent::ThreadChanged"
    );

    // 1. Live `RateLimitObserved` immediately populated `AgentUsageManager` cache!
    let cached = fixture
        .agent_usage
        .get_cached_limits("usage-mock", None)
        .expect("live rate limit cached");
    assert_eq!(cached.plan.as_deref(), Some("max"));
    assert_eq!(cached.windows.len(), 1);
    assert!((cached.windows[0].used_percent - 77.5).abs() < 0.05);

    // 2. `TurnOutcome.usage` persisted into SQLite `run_usage` with model attributed from `SessionStarted`!
    let summary = fixture
        .storage
        .summarize_instance_usage("usage-mock".to_owned(), Utc::now().timestamp_millis())
        .await
        .expect("summarize usage");
    assert_eq!(summary.today_turns, 1);
    assert_eq!(summary.week_turns, 1);
    assert_eq!(summary.today_input_tokens, 1200);
    assert_eq!(summary.today_output_tokens, 450);
    assert_eq!(summary.today_cached_tokens, 300);
    assert_eq!(summary.total_tokens, 1950);
    assert_eq!(summary.total_cost_usd, Some(0.0125));
    assert_eq!(summary.by_model.len(), 1);
    assert_eq!(summary.by_model[0].model_id, "claude-sonnet-4-6");

    // 3. `AgentInstanceOption::for_role(DeviceRole::Mobile)` MUST strip `usage_limits`!
    let desktop_opt = AgentInstanceOption {
        driver_kind: None,
        id: "usage-mock".to_owned(),
        agent_id: "usage-mock".to_owned(),
        display_name: "Usage Mock".to_owned(),
        available: true,
        enabled: true,
        origin: None,
        version: Some("1.0.0".to_owned()),
        status_message: None,
        auth_state: Some(AgentAuthState::Authenticated),
        auth_summary: None,
        can_sign_in: false,
        can_sign_out: false,
        accent_color: None,
        preset_id: None,
        registry_id: None,
        registry_version: None,
        models: Vec::new(),
        default_model_id: None,
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: false,
        supported_permission_modes: Vec::new(),
        supports_plan_mode: false,
        config_summary: None,
        version_info: None,
        usage_limits: Some(AgentUsageLimits {
            checked_at_ms: 1_770_000_000_000,
            windows: cached.windows.clone(),
            plan: Some("max".to_owned()),
            unavailable_reason: None,
            message: None,
        }),
    };
    assert!(
        desktop_opt
            .for_role(DeviceRole::Desktop)
            .usage_limits
            .is_some()
    );
    assert_eq!(desktop_opt.for_role(DeviceRole::Mobile).usage_limits, None);

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stderr_classification_for_old_codex_and_unauthenticated_claude() {
    let script_dir = TempDir::new().expect("script dir");
    let old_codex = script_dir.path().join("codex");
    let unauth_claude = script_dir.path().join("claude");

    write_executable_script(
        &old_codex,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' "codex-cli 0.1.0"
  exit 0
fi
if [ "$1" = "app-server" ]; then
  printf '%s\n' "error: unrecognized subcommand 'app-server'" >&2
  exit 2
fi
exit 1
"#,
    );

    write_executable_script(
        &unauth_claude,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  printf '%s\n' "2.1.100 (Claude Code)"
  exit 0
fi
printf '%s\n' "Error: Not logged in. Please run /login." >&2
exit 1
"#,
    );

    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(script_dir.path().join("no-claude")),
        codex_native_dir: Some(script_dir.path().join("no-codex")),
        codex_cli_override: Some(old_codex.clone()),
        claude_cli_override: Some(unauth_claude.clone()),
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    // Isolated Codex profile WITH auth.json so probe spawns `codex app-server` and hits stderr.
    let shadow = fixture.temp_dir.path().join("codex-old-home");
    fs::create_dir_all(&shadow).expect("mkdir");
    fs::write(
        shadow.join("auth.json"),
        r#"{"tokens":{"access_token":"x"}}"#,
    )
    .expect("auth");
    configure_instance(
        &fixture.dispatcher,
        "codex-old",
        "acp",
        json!({
            "command": old_codex.to_string_lossy(),
            "shadowHome": shadow.to_string_lossy(),
            "presetId": "codex-acp",
        }),
    )
    .await;

    // Isolated Claude profile WITH credentials file so probe spawns `claude` and hits stderr.
    let claude_dir = fixture.temp_dir.path().join("claude-expired");
    fs::create_dir_all(&claude_dir).expect("mkdir");
    fs::write(
        claude_dir.join(".credentials.json"),
        r#"{"claudeAiOauth":{}}"#,
    )
    .expect("creds");
    configure_instance(
        &fixture.dispatcher,
        "claude-expired",
        "claude",
        json!({
            "binaryPath": unauth_claude.to_string_lossy(),
            "configDir": claude_dir.to_string_lossy(),
        }),
    )
    .await;

    let codex_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("codex-old".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(
        codex_res.usage["codex-old"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unsupported),
        "old codex stderr `unrecognized subcommand 'app-server'` must classify as Unsupported"
    );

    let claude_res: AgentUsageCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("claude-expired".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(
        claude_res.usage["claude-expired"].limits.unavailable_reason,
        Some(AgentUsageUnavailableReason::Unauthenticated),
        "claude stderr `Not logged in` must classify as Unauthenticated"
    );

    fixture.shutdown().await;
}

#[tokio::test]
async fn unknown_instance_id_returns_not_found() {
    let temp = TempDir::new().expect("temp");
    let usage_cfg = AgentUsageConfig {
        claude_native_dir: Some(temp.path().join("no-claude")),
        codex_native_dir: Some(temp.path().join("no-codex")),
        opencode_native_data_dir: Some(temp.path().join("no-opencode")),
        inherit_process_opencode_env: false,
        ..AgentUsageConfig::default()
    };
    let fixture = UsageFixture::new(usage_cfg, Vec::new()).await;

    let code = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_USAGE_CHECK,
        Some(
            serde_json::to_value(AgentUsageCheckParams {
                instance_id: Some("does-not-exist".to_owned()),
                force_refresh: false,
            })
            .expect("ser"),
        ),
    )
    .await;
    assert_eq!(code, ErrorCode::NotFound);

    fixture.shutdown().await;
}
