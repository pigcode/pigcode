#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

//! Offline integration tests for Per-Agent version control (`agent.versionCheck` &
//! `agent.versionUpdate`), install-method detection, 1h TTL cache + deduplication,
//! update/rollback execution, per-runtime lock serialization, and `CapabilitiesChanged::Agents`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_host::agents::acp::AcpAdapter;
use pigcode_host::agents::claude::ClaudeAdapter;
use pigcode_host::agents::{AgentAdapter, AgentRegistry, RunScheduler, SchedulerConfig};
use pigcode_host::capabilities::{
    AgentVersionEndpoints, AgentVersionManager, InstanceAuthManager, InstanceScanRoots,
};
use pigcode_host::config::HostConfig;
use pigcode_host::crypto::MasterKey;
use pigcode_host::git::{CheckpointEngine, GitCli};
use pigcode_host::rpc::{DesktopRpcDeps, DesktopRpcDispatcher};
use pigcode_host::settings::SettingsStore;
use pigcode_host::storage::StorageHandle;
use pigcode_host::transport::{
    AuthenticatedPeer, PeerMessageSender, ReadySessionHandler, TransportConfig, TransportService,
};
use pigcode_protocol::domain::{
    AgentInstallMethod, AgentVersionStatus, CapabilityChangeKind, HostEvent,
};
use pigcode_protocol::methods::{
    AgentConfigureParams, AgentConfigureResult, AgentListResult, AgentVersionCheckParams,
    AgentVersionCheckResult, AgentVersionUpdateParams, AgentVersionUpdateResult, desktop_only,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcRequest};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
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

type MockRouteMap = HashMap<String, (u16, String, String)>;

struct MockUpstreamServer {
    base_url: String,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    routes: Arc<Mutex<MockRouteMap>>,
    handle: JoinHandle<()>,
}

impl MockUpstreamServer {
    async fn start(routes: MockRouteMap) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock http");
        let addr = listener.local_addr().expect("local addr");
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let hits_clone = Arc::clone(&hits);
        let routes = Arc::new(Mutex::new(routes));
        let routes_clone = Arc::clone(&routes);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits_inner = Arc::clone(&hits_clone);
                let routes_inner = Arc::clone(&routes_clone);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_owned();
                    {
                        let mut guard = hits_inner
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        *guard.entry(path.clone()).or_insert(0) += 1;
                    }
                    let (status, content_type, body) = routes_inner
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .get(&path)
                        .cloned()
                        .unwrap_or_else(|| (404, "text/plain".to_owned(), "not found".to_owned()));
                    let status_text = match status {
                        200 => "OK",
                        404 => "Not Found",
                        _ => "Error",
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _written = stream.write_all(resp.as_bytes()).await;
                    let _shut = stream.shutdown().await;
                });
            }
        });

        Self {
            base_url: format!("http://{addr}"),
            hits,
            routes,
            handle,
        }
    }

    fn set_route(&self, path: &str, status: u16, content_type: &str, body: String) {
        self.routes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path.to_owned(), (status, content_type.to_owned(), body));
    }

    fn hit_count(&self, path: &str) -> usize {
        self.hits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    fn total_hits(&self) -> usize {
        self.hits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .sum()
    }
}

impl Drop for MockUpstreamServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

struct VersionFixture {
    _temp_dir: TempDir,
    bin_dir: PathBuf,
    dispatcher: DesktopRpcDispatcher,
    transport: Arc<TransportService>,
    scheduler: RunScheduler,
    storage: StorageHandle,
}

impl VersionFixture {
    async fn new(
        path_dirs: Vec<PathBuf>,
        claude_cli_override: Option<PathBuf>,
        endpoints: AgentVersionEndpoints,
    ) -> Self {
        let temp_dir = TempDir::new().expect("tempdir");
        let profile_path = temp_dir.path().join("profile");
        let bin_dir = temp_dir.path().join("bin");
        fs::create_dir_all(&profile_path).expect("profile dir");
        fs::create_dir_all(&bin_dir).expect("bin dir");

        let mut all_dirs = path_dirs;
        all_dirs.push(bin_dir.clone());
        let joined_path = std::env::join_paths(all_dirs).expect("join PATH");

        let settings_store = SettingsStore::in_profile_dir(&profile_path);
        let master_key = MasterKey::from_bytes([0x77; 32]);
        let storage = StorageHandle::open(profile_path.join("pigcode.db")).expect("open sqlite");
        let checkpoints = CheckpointEngine::new(GitCli::new());
        let registry = AgentRegistry::new();
        registry.register(Arc::new(ClaudeAdapter::new()) as Arc<dyn AgentAdapter>);
        registry.register(Arc::new(AcpAdapter::new()) as Arc<dyn AgentAdapter>);

        let transport = Arc::new(
            TransportService::start(
                TransportConfig {
                    default_host_name: "Version Test Host".to_owned(),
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
                claude_cli_override,
                codex_cli_override: None,
                agy_cli_override: None,
            },
        );
        deps.agent_versions = AgentVersionManager::with_endpoints(
            Some(joined_path),
            deps.process_tree.clone(),
            endpoints,
        );

        let dispatcher = DesktopRpcDispatcher::new(deps);
        Self {
            _temp_dir: temp_dir,
            bin_dir,
            dispatcher,
            transport,
            scheduler,
            storage,
        }
    }

    // New profiles no longer include Antigravity. Enable its CLI explicitly
    // only in tests that exercise a real version manifest or update path.
    async fn enable_antigravity(&self) {
        let _: AgentConfigureResult = call_ok(
            &self.dispatcher,
            desktop_only::AGENT_CONFIGURE,
            Some(json!({"instanceId":"antigravity","agentId":"acp","config":{"enabled":true}})),
        )
        .await;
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
) -> (ErrorCode, String) {
    let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, params);
    match dispatcher.dispatch_local(req).await {
        RpcMessage::Failure(fail) => (fail.error.code, fail.error.message),
        other => panic!("expected RPC failure for `{method}`, got {other:?}"),
    }
}

#[cfg(unix)]
fn write_executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, contents).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod +x");
}

#[cfg(unix)]
#[tokio::test]
async fn agent_version_check_single_all_cache_hit_dedup_and_force_refresh() {
    let mut claude_versions = serde_json::Map::new();
    for minor in 0..15 {
        claude_versions.insert(format!("2.{minor}.0"), json!({}));
    }
    claude_versions.insert("2.99.0-beta.1".to_owned(), json!({}));
    let claude_packument = json!({
        "dist-tags": { "latest": "2.14.0" },
        "versions": claude_versions,
    });
    let opencode_packument = json!({
        "dist-tags": { "latest": "2.6.0" },
        "versions": {
            "2.6.0": {},
            "2.5.0": {},
            "2.4.4": {},
            "2.7.0-rc.1": {}
        }
    });

    let mut routes = HashMap::new();
    routes.insert(
        "/npm/@anthropic-ai/claude-code".to_owned(),
        (
            200,
            "application/json".to_owned(),
            claude_packument.to_string(),
        ),
    );
    routes.insert(
        "/npm/@opencode/cli".to_owned(),
        (
            200,
            "application/json".to_owned(),
            opencode_packument.to_string(),
        ),
    );
    routes.insert(
        "/claude-releases/latest".to_owned(),
        (200, "text/plain".to_owned(), "2.15.2\n".to_owned()),
    );
    routes.insert(
        "/antigravity/darwin_arm64.json".to_owned(),
        (
            200,
            "application/json".to_owned(),
            json!({ "version": "1.6.0" }).to_string(),
        ),
    );
    let server = MockUpstreamServer::start(routes).await;

    let tool_root = TempDir::new().expect("tool root");
    let claude_native_dir = tool_root.path().join(".local/share/claude/versions/2.2.0");
    let claude_bin = claude_native_dir.join("claude");
    write_executable(
        &claude_bin,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.2.0 (Claude Code)"
  exit 0
fi
echo '{"loggedIn":false}'
exit 1
"#,
    );
    let opencode_dir = tool_root.path().join(".opencode/bin");
    let opencode_bin = opencode_dir.join("opencode");
    write_executable(
        &opencode_bin,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "opencode v2.4.4"
  exit 0
fi
exit 0
"#,
    );

    let endpoints = AgentVersionEndpoints {
        npm_registry_base: format!("{}/npm", server.base_url),
        claude_latest_url: format!("{}/claude-releases/latest", server.base_url),
        antigravity_manifest_base: format!("{}/antigravity", server.base_url),
        host_platform_override: Some("darwin_arm64".to_owned()),
        cache_ttl: Duration::from_secs(3600),
        http_timeout: Duration::from_secs(5),
        brew_timeout: Duration::from_secs(4),
        update_timeout: Duration::from_secs(30),
    };

    let fixture = VersionFixture::new(
        vec![claude_native_dir, opencode_dir],
        Some(claude_bin.clone()),
        endpoints,
    )
    .await;

    let agy_bin = fixture.bin_dir.join("agy");
    write_executable(
        &agy_bin,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "agy 1.5.23"
  exit 0
fi
exit 0
"#,
    );

    fixture.enable_antigravity().await;
    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"enabled": true}})),
    )
    .await;

    // 1. `agent.list` MUST NEVER block on network; it populates local install method + Unknown status.
    let initial: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(
        server.total_hits(),
        0,
        "agent.list must never make upstream HTTP calls"
    );
    let claude_opt = initial
        .instances
        .iter()
        .find(|i| i.id == "claude")
        .expect("claude listed");
    let claude_vi = claude_opt
        .version_info
        .as_ref()
        .expect("claude version_info attached");
    assert_eq!(claude_vi.install_method, AgentInstallMethod::Native);
    assert_eq!(claude_vi.status, AgentVersionStatus::Unknown);
    assert_eq!(claude_vi.current_version.as_deref(), Some("2.2.0"));
    assert!(claude_vi.can_update && claude_vi.supports_version_pinning);
    assert!(claude_vi.checked_at_ms.is_none());

    // 2. Single-instance `agent.versionCheck` hits ONLY Antigravity manifest.
    let single: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("antigravity".to_owned()),
                force_refresh: false,
            })
            .expect("params"),
        ),
    )
    .await;
    assert_eq!(single.versions.len(), 1);
    let agy_vi = &single.versions["antigravity"];
    assert_eq!(agy_vi.current_version.as_deref(), Some("1.5.23"));
    assert_eq!(agy_vi.latest_version.as_deref(), Some("1.6.0"));
    assert_eq!(agy_vi.status, AgentVersionStatus::UpdateAvailable);
    assert_eq!(agy_vi.install_method, AgentInstallMethod::Native);
    assert!(agy_vi.can_update);
    assert!(!agy_vi.supports_version_pinning);
    assert_eq!(server.hit_count("/antigravity/darwin_arm64.json"), 1);
    assert_eq!(server.hit_count("/claude-releases/latest"), 0);

    // 3. Full `agent.versionCheck` (`instanceId: None`) reuses cached Antigravity (TTL hit!)
    //    and fetches Claude native + npm packuments once each.
    let all_res: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(json!({})),
    )
    .await;
    assert_eq!(
        server.hit_count("/antigravity/darwin_arm64.json"),
        1,
        "1h TTL cache must avoid duplicate Antigravity fetch"
    );
    assert_eq!(server.hit_count("/claude-releases/latest"), 1);
    assert_eq!(server.hit_count("/npm/@anthropic-ai/claude-code"), 1);
    assert_eq!(server.hit_count("/npm/@opencode/cli"), 1);

    let claude_checked = &all_res.versions["claude"];
    assert_eq!(claude_checked.latest_version.as_deref(), Some("2.15.2"));
    assert_eq!(claude_checked.status, AgentVersionStatus::UpdateAvailable);
    assert_eq!(claude_checked.available_versions.len(), 12);
    assert_eq!(claude_checked.available_versions[0], "2.14.0");
    assert!(
        !claude_checked
            .available_versions
            .iter()
            .any(|v| v.contains("beta"))
    );

    let oc_checked = &all_res.versions["opencode-acp"];
    assert_eq!(oc_checked.current_version.as_deref(), Some("2.4.4"));
    assert_eq!(oc_checked.latest_version.as_deref(), Some("2.6.0"));
    assert_eq!(oc_checked.status, AgentVersionStatus::UpdateAvailable);
    assert_eq!(
        oc_checked.available_versions,
        vec!["2.6.0", "2.5.0", "2.4.4"]
    );

    // Subsequent `agent.list` reflects cached latest versions with ZERO extra HTTP calls.
    let hits_before_list = server.total_hits();
    let after_check_list: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    assert_eq!(server.total_hits(), hits_before_list);
    let cached_oc = after_check_list
        .instances
        .iter()
        .find(|i| i.id == "opencode-acp")
        .expect("opencode-acp");
    assert_eq!(
        cached_oc.version_info.as_ref().map(|v| v.status),
        Some(AgentVersionStatus::UpdateAvailable)
    );
    assert_eq!(
        cached_oc
            .version_info
            .as_ref()
            .and_then(|v| v.latest_version.as_deref()),
        Some("2.6.0")
    );

    // 4. Add second Antigravity instance sharing the same upstream source -> `forceRefresh: true`
    //    must deduplicate to ONE upstream fetch (+1, not +2)!
    let _agy_work: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "acp".to_owned(),
                instance_id: Some("antigravity-work".to_owned()),
                display_name: Some("Antigravity · Work".to_owned()),
                config: json!({
                    "presetId": "antigravity-acp",
                    "isolatedProfile": true,
                }),
            })
            .expect("configure work"),
        ),
    )
    .await;

    let refreshed: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: None,
                force_refresh: true,
            })
            .expect("force params"),
        ),
    )
    .await;
    assert!(refreshed.versions.contains_key("antigravity"));
    assert!(refreshed.versions.contains_key("antigravity-work"));
    assert_eq!(
        server.hit_count("/antigravity/darwin_arm64.json"),
        2,
        "forceRefresh across two Antigravity instances must deduplicate to 1 upstream request"
    );

    // 5. Unknown instanceId returns NotFound.
    let (code, _) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("does-not-exist".to_owned()),
                force_refresh: false,
            })
            .expect("missing params"),
        ),
    )
    .await;
    assert_eq!(code, ErrorCode::NotFound);

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn agent_version_update_latest_pin_rollback_lock_serialization_and_rejections() {
    let mut routes = HashMap::new();
    routes.insert(
        "/claude-releases/latest".to_owned(),
        (200, "text/plain".to_owned(), "2.3.0\n".to_owned()),
    );
    routes.insert(
        "/npm/@anthropic-ai/claude-code".to_owned(),
        (
            200,
            "application/json".to_owned(),
            json!({
                "dist-tags": { "latest": "2.3.0" },
                "versions": { "2.3.0": {}, "2.1.5": {}, "2.1.0": {} }
            })
            .to_string(),
        ),
    );
    routes.insert(
        "/antigravity/darwin_arm64.json".to_owned(),
        (
            200,
            "application/json".to_owned(),
            json!({ "version": "1.6.0" }).to_string(),
        ),
    );
    let server = MockUpstreamServer::start(routes).await;

    let tool_root = TempDir::new().expect("tool root");
    let ver_file = tool_root.path().join("claude_ver.txt");
    let update_log = tool_root.path().join("claude_update.log");
    let fail_flag = tool_root.path().join("fail_update.flag");
    fs::write(&ver_file, "2.1.0\n").expect("init version");

    let claude_native_dir = tool_root.path().join(".local/share/claude/versions");
    let claude_bin = claude_native_dir.join("claude");
    write_executable(
        &claude_bin,
        &format!(
            r#"#!/bin/sh
VER_FILE="{}"
LOG_FILE="{}"
FAIL_FLAG="{}"
if [ "$1" = "--version" ]; then
  IFS= read -r cur_ver < "$VER_FILE"
  printf "%s (Claude Code)\n" "$cur_ver"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{{"loggedIn":false}}'
  exit 1
fi
if [ "$1" = "update" ] || [ "$1" = "install" ]; then
  if [ -f "$FAIL_FLAG" ]; then
    echo "line 1 noise" >&2
    echo "EACCES: cannot write binary" >&2
    exit 1
  fi
  echo "START:$1:$2" >> "$LOG_FILE"
  if [ -x /bin/sleep ]; then /bin/sleep 0.2; elif [ -x /usr/bin/sleep ]; then /usr/bin/sleep 0.2; fi
  if [ "$1" = "update" ]; then
    printf "2.3.0\n" > "$VER_FILE"
  else
    printf "%s\n" "$2" > "$VER_FILE"
  fi
  echo "END:$1:$2" >> "$LOG_FILE"
  exit 0
fi
exit 0
"#,
            ver_file.display(),
            update_log.display(),
            fail_flag.display(),
        ),
    );

    // Manual binary outside any package manager or native path -> `Manual`, `can_update: false`.
    let manual_dir = tool_root.path().join("custom-manual");
    let manual_claude = manual_dir.join("claude");
    write_executable(
        &manual_claude,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.0.0 (Claude Code)'; exit 0; fi\nexit 1\n",
    );

    let endpoints = AgentVersionEndpoints {
        npm_registry_base: format!("{}/npm", server.base_url),
        claude_latest_url: format!("{}/claude-releases/latest", server.base_url),
        antigravity_manifest_base: format!("{}/antigravity", server.base_url),
        host_platform_override: Some("darwin_arm64".to_owned()),
        cache_ttl: Duration::from_secs(3600),
        http_timeout: Duration::from_secs(5),
        brew_timeout: Duration::from_secs(4),
        update_timeout: Duration::from_secs(30),
    };

    let fixture =
        VersionFixture::new(vec![claude_native_dir], Some(claude_bin.clone()), endpoints).await;

    let agy_bin = fixture.bin_dir.join("agy");
    write_executable(
        &agy_bin,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'agy 1.5.23'; exit 0; fi\nexit 0\n",
    );

    fixture.enable_antigravity().await;
    // Configure manual instance + second Claude instance sharing the exact same native binary.
    let _manual_cfg: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude-manual".to_owned()),
                display_name: Some("Claude Manual".to_owned()),
                config: json!({ "binaryPath": manual_claude.to_string_lossy() }),
            })
            .expect("manual cfg"),
        ),
    )
    .await;
    let _work_cfg: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(
            serde_json::to_value(AgentConfigureParams {
                agent_id: "claude".to_owned(),
                instance_id: Some("claude-work".to_owned()),
                display_name: Some("Claude Work".to_owned()),
                config: json!({
                    "binaryPath": claude_bin.to_string_lossy(),
                    "isolatedProfile": true,
                }),
            })
            .expect("work cfg"),
        ),
    )
    .await;

    // 1. Reject shell-injection targetVersion.
    let (code, _) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: Some("2.1.5; rm -rf /".to_owned()),
            })
            .expect("inject params"),
        ),
    )
    .await;
    assert_eq!(code, ErrorCode::InvalidParams);

    // 2. Reject version pinning on Antigravity (`supports_version_pinning == false`).
    let (code, _) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "antigravity".to_owned(),
                target_version: Some("1.5.0".to_owned()),
            })
            .expect("agy pin params"),
        ),
    )
    .await;
    assert_eq!(code, ErrorCode::InvalidParams);

    // 3. Reject update on Manual install (`can_update == false`).
    let (code, _) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude-manual".to_owned(),
                target_version: None,
            })
            .expect("manual update params"),
        ),
    )
    .await;
    assert_eq!(code, ErrorCode::InvalidParams);

    // 4. Update to latest + assert `CapabilitiesChanged::Agents` broadcast + re-probed version.
    let mut events_rx = fixture.dispatcher.subscribe_events();
    let updated: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: None,
            })
            .expect("update params"),
        ),
    )
    .await;
    assert!(updated.updated);
    assert_eq!(updated.previous_version.as_deref(), Some("2.1.0"));
    assert_eq!(updated.current_version.as_deref(), Some("2.3.0"));
    assert_eq!(updated.version_info.status, AgentVersionStatus::Current);
    assert_eq!(
        updated.version_info.current_version.as_deref(),
        Some("2.3.0")
    );
    let ev = tokio::time::timeout(Duration::from_secs(2), events_rx.recv())
        .await
        .expect("event before timeout")
        .expect("event ok");
    assert_eq!(
        ev,
        HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Agents,
            project_id: None,
        }
    );

    // 5. Targeted rollback/pin to specific semver (`2.1.5`).
    let pinned: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: Some("2.1.5".to_owned()),
            })
            .expect("pin params"),
        ),
    )
    .await;
    assert!(pinned.updated);
    assert_eq!(pinned.previous_version.as_deref(), Some("2.3.0"));
    assert_eq!(pinned.current_version.as_deref(), Some("2.1.5"));
    assert_eq!(
        pinned.version_info.status,
        AgentVersionStatus::UpdateAvailable
    );

    // 6. Parallel updates on two instances sharing the same binary MUST serialize via `lock_key`.
    fs::write(&update_log, "").expect("reset log");
    let disp_a = fixture.dispatcher.clone();
    let disp_b = fixture.dispatcher.clone();
    let (res_a, res_b) = tokio::join!(
        call_ok::<AgentVersionUpdateResult>(
            &disp_a,
            desktop_only::AGENT_VERSION_UPDATE,
            Some(
                serde_json::to_value(AgentVersionUpdateParams {
                    instance_id: "claude".to_owned(),
                    target_version: Some("2.1.0".to_owned()),
                })
                .expect("a params"),
            ),
        ),
        call_ok::<AgentVersionUpdateResult>(
            &disp_b,
            desktop_only::AGENT_VERSION_UPDATE,
            Some(
                serde_json::to_value(AgentVersionUpdateParams {
                    instance_id: "claude-work".to_owned(),
                    target_version: Some("2.3.0".to_owned()),
                })
                .expect("b params"),
            ),
        ),
    );
    assert!(res_a.current_version.is_some());
    assert!(res_b.current_version.is_some());
    let log_lines: Vec<String> = fs::read_to_string(&update_log)
        .expect("read log")
        .lines()
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        log_lines.len(),
        4,
        "expected 2 START + 2 END lines: {log_lines:?}"
    );
    assert!(log_lines[0].starts_with("START:"));
    assert!(
        log_lines[1].starts_with("END:"),
        "first update must finish before second starts (lock serialization): {log_lines:?}"
    );
    assert!(log_lines[2].starts_with("START:"));
    assert!(log_lines[3].starts_with("END:"));

    // 7. Non-zero exit surfaces clean sanitized last stderr line.
    fs::write(&fail_flag, "1").expect("enable failure");
    let (err_code, err_msg) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: None,
            })
            .expect("fail params"),
        ),
    )
    .await;
    assert_eq!(err_code, ErrorCode::InternalError);
    assert!(
        err_msg.contains("EACCES: cannot write binary"),
        "expected sanitized stderr tail in error message, got: {err_msg}"
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn agent_version_update_npm_custom_prefix_and_homebrew_formula() {
    let mut routes = HashMap::new();
    routes.insert(
        "/npm/@anthropic-ai/claude-code".to_owned(),
        (
            200,
            "application/json".to_owned(),
            json!({
                "dist-tags": { "latest": "2.4.0" },
                "versions": { "2.4.0": {}, "2.2.0": {}, "2.1.0": {} }
            })
            .to_string(),
        ),
    );
    let server = MockUpstreamServer::start(routes).await;

    let tool_root = TempDir::new().expect("tool root");
    let npm_prefix = tool_root.path().join("custom-npm");
    let npm_claude = npm_prefix.join("lib/node_modules/@anthropic-ai/claude-code/bin/claude");
    let npm_ver_file = tool_root.path().join("npm_claude_ver.txt");
    let npm_argv_log = tool_root.path().join("npm_argv.txt");
    fs::write(&npm_ver_file, "2.1.0\n").expect("npm ver");
    write_executable(
        &npm_claude,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then IFS= read -r cur_ver < '{}'; printf '%s (Claude Code)\\n' \"$cur_ver\"; exit 0; fi\nexit 1\n",
            npm_ver_file.display()
        ),
    );

    let brew_oc = tool_root
        .path()
        .join("opt/homebrew/Cellar/opencode/2.4.4/bin/opencode");
    let brew_ver_file = tool_root.path().join("brew_oc_ver.txt");
    let brew_argv_log = tool_root.path().join("brew_argv.txt");
    fs::write(&brew_ver_file, "2.4.4\n").expect("brew ver");
    write_executable(
        &brew_oc,
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then IFS= read -r cur_ver < '{}'; printf 'opencode v%s\\n' \"$cur_ver\"; exit 0; fi\nexit 0\n",
            brew_ver_file.display()
        ),
    );

    let endpoints = AgentVersionEndpoints {
        npm_registry_base: format!("{}/npm", server.base_url),
        claude_latest_url: format!("{}/claude-releases/latest", server.base_url),
        antigravity_manifest_base: format!("{}/antigravity", server.base_url),
        host_platform_override: Some("darwin_arm64".to_owned()),
        cache_ttl: Duration::from_secs(3600),
        http_timeout: Duration::from_secs(5),
        brew_timeout: Duration::from_secs(4),
        update_timeout: Duration::from_secs(30),
    };

    let fixture = VersionFixture::new(
        vec![
            npm_claude.parent().expect("parent").to_path_buf(),
            brew_oc.parent().expect("parent").to_path_buf(),
        ],
        Some(npm_claude.clone()),
        endpoints,
    )
    .await;

    // Mock `npm` and `brew` executables in `fixture.bin_dir`.
    write_executable(
        &fixture.bin_dir.join("npm"),
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$*" > "{}"
printf '2.2.0\n' > "{}"
exit 0
"#,
            npm_argv_log.display(),
            npm_ver_file.display(),
        ),
    );
    write_executable(
        &fixture.bin_dir.join("brew"),
        &format!(
            r#"#!/bin/sh
if [ "$1" = "info" ]; then
  echo '{{"formulae":[{{"name":"opencode","versions":{{"stable":"2.5.0"}}}}]}}'
  exit 0
fi
if [ "$1" = "upgrade" ]; then
  printf '%s\n' "$*" > "{}"
  printf '2.5.0\n' > "{}"
  exit 0
fi
exit 1
"#,
            brew_argv_log.display(),
            brew_ver_file.display(),
        ),
    );

    // 1. Custom-prefix npm global pin to `2.2.0` passes `--prefix <custom-npm> @anthropic-ai/claude-code@2.2.0`.
    let npm_res: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: Some("2.2.0".to_owned()),
            })
            .expect("npm pin params"),
        ),
    )
    .await;
    assert!(npm_res.updated);
    assert_eq!(npm_res.current_version.as_deref(), Some("2.2.0"));
    assert_eq!(
        npm_res.version_info.install_method,
        AgentInstallMethod::NpmGlobal
    );
    let npm_args = fs::read_to_string(&npm_argv_log).expect("read npm argv");
    let canonical_prefix = fs::canonicalize(&npm_prefix).unwrap_or(npm_prefix);
    assert_eq!(
        npm_args.trim(),
        format!(
            "install -g --prefix {} @anthropic-ai/claude-code@2.2.0",
            canonical_prefix.display()
        )
    );

    let _: AgentConfigureResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_CONFIGURE,
        Some(json!({"instanceId": "opencode-acp", "agentId": "acp", "config": {"enabled": true}})),
    )
    .await;

    // 2. Homebrew formula check uses `brew info --json=v2 opencode` and upgrade invokes `brew upgrade opencode`.
    let brew_check: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("opencode-acp".to_owned()),
                force_refresh: true,
            })
            .expect("brew check params"),
        ),
    )
    .await;
    let oc_vi = &brew_check.versions["opencode-acp"];
    assert_eq!(oc_vi.install_method, AgentInstallMethod::HomebrewFormula);
    assert_eq!(oc_vi.current_version.as_deref(), Some("2.4.4"));
    assert_eq!(oc_vi.latest_version.as_deref(), Some("2.5.0"));
    assert_eq!(oc_vi.status, AgentVersionStatus::UpdateAvailable);
    assert!(oc_vi.can_update);
    assert!(!oc_vi.supports_version_pinning);

    // Unpinned brew updates must re-read the real formula, even if the
    // cached version was compatible an instant ago.
    let brew = fixture.bin_dir.join("brew");
    let original = fs::read_to_string(&brew).unwrap();
    write_executable(&brew, &original.replace("2.5.0", "3.0.0"));
    let (error, _) = call_err(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(json!({"instanceId":"opencode-acp"})),
    )
    .await;
    assert_eq!(error, ErrorCode::InvalidParams);
    assert!(!brew_argv_log.exists());
    write_executable(&brew, &original);
    let brew_upd: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "opencode-acp".to_owned(),
                target_version: None,
            })
            .expect("brew upd params"),
        ),
    )
    .await;
    assert!(brew_upd.updated);
    assert_eq!(brew_upd.current_version.as_deref(), Some("2.5.0"));
    assert_eq!(brew_upd.version_info.status, AgentVersionStatus::Current);
    assert_eq!(
        fs::read_to_string(&brew_argv_log)
            .expect("read brew argv")
            .trim(),
        "upgrade opencode"
    );

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn agent_version_check_does_not_cache_transient_failures_and_noop_update_reports_accurate_message()
 {
    let mut routes = HashMap::new();
    routes.insert(
        "/antigravity/darwin_arm64.json".to_owned(),
        (500, "text/plain".to_owned(), "temporary outage".to_owned()),
    );
    routes.insert(
        "/claude-releases/latest".to_owned(),
        (200, "text/plain".to_owned(), "2.3.0\n".to_owned()),
    );
    routes.insert(
        "/npm/@anthropic-ai/claude-code".to_owned(),
        (
            200,
            "application/json".to_owned(),
            json!({
                "dist-tags": { "latest": "2.3.0" },
                "versions": { "2.3.0": {}, "2.2.0": {}, "2.1.5": {} }
            })
            .to_string(),
        ),
    );
    let server = MockUpstreamServer::start(routes).await;

    let tool_root = TempDir::new().expect("tool root");
    let claude_native_dir = tool_root.path().join(".local/share/claude/versions");
    let claude_bin = claude_native_dir.join("claude");
    // No-op mock `claude`: `update`/`install` exit 0 WITHOUT changing `--version` (`2.2.0`).
    write_executable(
        &claude_bin,
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "2.2.0 (Claude Code)"
  exit 0
fi
if [ "$1" = "auth" ] && [ "$2" = "status" ]; then
  echo '{"loggedIn":false}'
  exit 1
fi
exit 0
"#,
    );

    let endpoints = AgentVersionEndpoints {
        npm_registry_base: format!("{}/npm", server.base_url),
        claude_latest_url: format!("{}/claude-releases/latest", server.base_url),
        antigravity_manifest_base: format!("{}/antigravity", server.base_url),
        host_platform_override: Some("darwin_arm64".to_owned()),
        cache_ttl: Duration::from_secs(3600),
        http_timeout: Duration::from_secs(5),
        brew_timeout: Duration::from_secs(4),
        update_timeout: Duration::from_secs(30),
    };

    let fixture = VersionFixture::new(vec![claude_native_dir], Some(claude_bin), endpoints).await;

    // No-op mock `agy`: `update` exits 0 WITHOUT changing `--version` (`1.5.23`).
    write_executable(
        &fixture.bin_dir.join("agy"),
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "agy 1.5.23"
  exit 0
fi
exit 0
"#,
    );

    fixture.enable_antigravity().await;
    // 1. Initial failed check (HTTP 500) returns error message & Unknown status, and MUST NOT
    //    poison the 1h TTL cache.
    let first: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("antigravity".to_owned()),
                force_refresh: false,
            })
            .expect("first params"),
        ),
    )
    .await;
    let first_agy = &first.versions["antigravity"];
    assert_eq!(first_agy.status, AgentVersionStatus::Unknown);
    assert!(first_agy.latest_version.is_none());
    assert!(
        first_agy
            .message
            .as_deref()
            .is_some_and(|m| m.contains("500"))
    );
    assert_eq!(server.hit_count("/antigravity/darwin_arm64.json"), 1);

    // 2. Recover upstream -> immediate NON-forced check MUST retry and populate cache!
    server.set_route(
        "/antigravity/darwin_arm64.json",
        200,
        "application/json",
        json!({ "version": "1.6.0" }).to_string(),
    );
    let second: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("antigravity".to_owned()),
                force_refresh: false,
            })
            .expect("second params"),
        ),
    )
    .await;
    assert_eq!(
        server.hit_count("/antigravity/darwin_arm64.json"),
        2,
        "failed check must not be cached for 1h; next non-forced check must retry"
    );
    let second_agy = &second.versions["antigravity"];
    assert_eq!(second_agy.latest_version.as_deref(), Some("1.6.0"));
    assert_eq!(second_agy.status, AgentVersionStatus::UpdateAvailable);

    // 3. Transient failure on `forceRefresh: true` returns error for THIS call WITHOUT clobbering
    //    the previously valid cached version seen by `agent.list` / subsequent non-forced checks!
    server.set_route(
        "/antigravity/darwin_arm64.json",
        500,
        "text/plain",
        "outage again".to_owned(),
    );
    let failed_forced: AgentVersionCheckResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_CHECK,
        Some(
            serde_json::to_value(AgentVersionCheckParams {
                instance_id: Some("antigravity".to_owned()),
                force_refresh: true,
            })
            .expect("forced fail params"),
        ),
    )
    .await;
    assert_eq!(server.hit_count("/antigravity/darwin_arm64.json"), 3);
    assert!(failed_forced.versions["antigravity"].message.is_some());

    let listed: AgentListResult =
        call_ok(&fixture.dispatcher, desktop_only::AGENT_LIST, None).await;
    let cached_agy = listed
        .instances
        .iter()
        .find(|i| i.id == "antigravity")
        .expect("antigravity-acp listed");
    assert_eq!(
        cached_agy
            .version_info
            .as_ref()
            .and_then(|v| v.latest_version.as_deref()),
        Some("1.6.0"),
        "failed forceRefresh must not clobber previously valid cached version"
    );

    // Restore upstream to 200 before testing no-op update messages.
    server.set_route(
        "/antigravity/darwin_arm64.json",
        200,
        "application/json",
        json!({ "version": "1.6.0" }).to_string(),
    );

    // 4. No-op update to latest while `UpdateAvailable` must NOT claim `"当前已是最新版本"`.
    let noop_latest: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "antigravity".to_owned(),
                target_version: None,
            })
            .expect("noop latest params"),
        ),
    )
    .await;
    assert!(!noop_latest.updated);
    assert!(
        noop_latest.message.contains("仍为 v1.5.23") && noop_latest.message.contains("最新 v1.6.0"),
        "unexpected no-op latest message: {}",
        noop_latest.message
    );

    // 5. No-op target switch where `cur (2.2.0) != target (2.1.5)` must NOT claim `"当前已是目标版本"`.
    let noop_target_mismatch: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: Some("2.1.5".to_owned()),
            })
            .expect("noop target mismatch params"),
        ),
    )
    .await;
    assert!(!noop_target_mismatch.updated);
    assert!(
        noop_target_mismatch.message.contains("仍为 v2.2.0")
            && noop_target_mismatch.message.contains("目标 v2.1.5"),
        "unexpected no-op target mismatch message: {}",
        noop_target_mismatch.message
    );

    // 6. No-op target switch where `cur (2.2.0) == target (2.2.0)` accurately reports `"当前已是目标版本 v2.2.0"`.
    let noop_target_match: AgentVersionUpdateResult = call_ok(
        &fixture.dispatcher,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(
            serde_json::to_value(AgentVersionUpdateParams {
                instance_id: "claude".to_owned(),
                target_version: Some("2.2.0".to_owned()),
            })
            .expect("noop target match params"),
        ),
    )
    .await;
    assert!(!noop_target_match.updated);
    assert_eq!(noop_target_match.message, "当前已是目标版本 v2.2.0");

    fixture.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_update_stays_on_installed_major_and_never_updates_a_local_acp_command() {
    let mut routes = HashMap::new();
    // Keep the older stable line available even if it drops out of the
    // twelve newest releases overall.
    let mut versions = json!({"1.13.0":{},"1.14.26":{},"1.14.19":{}});
    for minor in 1..=20 {
        versions[format!("2.{minor}.0")] = json!({});
    }
    routes.insert(
        "/npm/opencode-ai".to_string(),
        (
            200,
            "application/json".into(),
            json!({"dist-tags":{"latest":"2.20.0"},"versions":versions}).to_string(),
        ),
    );
    let server = MockUpstreamServer::start(routes).await;
    let config = AgentVersionEndpoints {
        npm_registry_base: format!("{}/npm", server.base_url),
        claude_latest_url: format!("{}/claude-releases/latest", server.base_url),
        ..Default::default()
    };
    let fixture = VersionFixture::new(Vec::new(), None, config).await;
    fixture.scheduler.registry().register(Arc::new(
        pigcode_host::agents::opencode::OpenCodeAdapter::default(),
    ));
    let rpc = &fixture.dispatcher;
    let program = fixture.bin_dir.join("opencode");
    let updates = fixture.bin_dir.join("upgrade.log");
    write_executable(
        &program,
        &format!(
            r#"#!/bin/sh
if [ "$1" = '--version' ]; then echo "opencode 1.14.19"; exit 0; fi
if [ "$1" = 'upgrade' ]; then echo "$*" >> '{}'; exit 0; fi
exit 2
"#,
            updates.display()
        ),
    );
    for (id, driver, source) in [
        ("test", "opencode", "builtin"),
        ("another", "acpRegistry", "local"),
    ] {
        let _: Value = call_ok(
            rpc,
            "agent.create",
            Some(json!({"commandId":format!("add-{id}"),"driverKind":driver,
            "source":{"kind":source},"instanceId":id,"config":{"binaryPath":program}})),
        )
        .await;
    }
    let checked: AgentVersionCheckResult =
        call_ok(rpc, desktop_only::AGENT_VERSION_CHECK, None).await;
    let version = &checked.versions["test"];
    assert_eq!(version.latest_version.as_deref(), Some("1.14.26"));
    assert_eq!(version.available_versions, ["1.14.26", "1.14.19"]);
    assert!(!checked.versions["another"].can_update);
    for request in [
        json!({"instanceId":"test","targetVersion":"2.1.0"}),
        json!({"instanceId":"test","targetVersion":"1.14.18"}),
        json!({"instanceId":"another"}),
    ] {
        let (err, _) = call_err(rpc, desktop_only::AGENT_VERSION_UPDATE, Some(request)).await;
        assert_eq!(err, ErrorCode::InvalidParams);
    }
    assert!(!updates.exists());
    let _: AgentVersionUpdateResult = call_ok(
        rpc,
        desktop_only::AGENT_VERSION_UPDATE,
        Some(json!({"instanceId":"test"})),
    )
    .await;
    assert_eq!(
        fs::read_to_string(updates).unwrap().trim(),
        "upgrade 1.14.26"
    );
    fixture.shutdown().await;
}
