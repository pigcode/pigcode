//! Host-side integration for toggleable built-in `builtin:computer-use` and `builtin:browser-use`
//! MCP capabilities built directly on Phase 0's `McpBridgeHandle::mount_subroute` and
//! `ApprovalBridge::request_host_tool_approval` / `request_host_question`.
//!
//! Architectural guarantees:
//! - Standard toggleable built-in MCP servers (`builtin:computer-use`, `builtin:browser-use`),
//!   automatically reusable by Desktop, Mobile, Coding Agents, and Bots via `tool_grants` with
//!   zero Bot-specific branches.
//! - High-risk L2/L3 approvals run deterministically on the Host via `ApprovalBridge`, enforcing
//!   human consent + Mobile APNs push even when an underlying CLI runs in `FullAccess` mode.
//! - Outbound MCP responses enforce the `4 MiB` cap (`MAX_MCP_RESPONSE_BODY_BYTES`), and captured
//!   screenshots can be persisted to thread-scoped `AttachmentId`s via `StorageHandle`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{HeaderMap, Method, Response, StatusCode, header};
use pigcode_browser_engine::{
    BrowserAction, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
    BrowserBatchRequest, BrowserCommand, BrowserEngineServerHandle, BrowserEvent,
    BrowserProfileKind, BrowserRunner, CefOsrConfig, DEFAULT_MAX_AX_BYTES, RecordingSession,
    SidecarClient, SiteAccessDecision, SitePolicy, TabControlState, compile_recording_to_skill_md,
    default_sidecar_socket_path, discover_cef_sidecar_executable, probe_cef_runtime,
    spawn_cef_sidecar, start_browser_engine_server,
};
use pigcode_computer_use::{
    ApprovalGate, ApprovalOutcome, ApprovalPrompt, AuditLogger, BatchRequest, BatchRuntime,
    ComputerAction, DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_LONG_EDGE,
    DEFAULT_MAX_TOOL_RESPONSE_BYTES, DesktopLeaseManager, KillSwitch, PlatformBackend,
    PolicyEngine, RiskLevel,
};
use pigcode_computer_use_native::{
    ExcludedWindowRegistry, HardwareKillSwitchGuard, default_native_backend,
    start_hardware_kill_switch_monitor,
};
use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, McpToolSummary, QuestionItem, QuestionOption, RunId,
    ThreadId,
};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::agents::adapter::{BoxFuture, CancelController, CancelSignal};
use crate::agents::approval::ApprovalBridge;
use crate::agents::mcp_bridge::{
    MAX_MCP_RESPONSE_BODY_BYTES, MCP_PROTOCOL_VERSION, McpBridgeEndpoint, McpBridgeError,
    McpBridgeHandle, McpContentBlock, McpSubrouteHandler, McpToolDescriptor, McpToolOutput,
};
use crate::capabilities::mcp::{McpManager, ToggleableBuiltinMcp};
use crate::storage::StorageHandle;

/// Canonical toggleable built-in MCP ID for OS Computer Use (`builtin:computer-use`).
pub const BUILTIN_COMPUTER_USE_MCP_ID: &str = "builtin:computer-use";

/// Canonical MCP server name exposed to Agents for OS Computer Use.
pub const BUILTIN_COMPUTER_USE_SERVER_NAME: &str = "pigcode-computer-use";

/// Sub-route prefix mounted under `/mcp/<uuid>/computer-use`.
pub const COMPUTER_USE_SUBROUTE_PREFIX: &str = "computer-use";

/// Canonical toggleable built-in MCP ID for Built-in CEF Browser Use (`builtin:browser-use`).
pub const BUILTIN_BROWSER_USE_MCP_ID: &str = "builtin:browser-use";

/// Canonical MCP server name exposed to Agents for Built-in CEF Browser Use.
pub const BUILTIN_BROWSER_USE_SERVER_NAME: &str = "pigcode-browser-use";

/// Sub-route prefix mounted under `/mcp/<uuid>/browser-use`.
pub const BROWSER_USE_SUBROUTE_PREFIX: &str = "browser-use";

/// Bridges `pigcode-computer-use` & `pigcode-browser-engine` approval requests directly onto
/// Phase 0's `ApprovalBridge::request_host_tool_approval` (Desktop + Mobile + APNs, independent of
/// Agent CLI `FullAccess`).
#[derive(Clone)]
pub struct HostApprovalGate {
    approvals: ApprovalBridge,
    cancel: CancelSignal,
}

impl HostApprovalGate {
    #[must_use]
    pub fn new(approvals: ApprovalBridge, cancel: CancelSignal) -> Self {
        Self { approvals, cancel }
    }

    /// Suspends the run using Phase 0's `request_host_question` for interactive human takeover
    /// (login / 2FA / CAPTCHA) inside the built-in CEF browser.
    pub async fn request_human_takeover(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        tab_id: &str,
        reason: &str,
    ) -> Result<bool, String> {
        let questions = vec![QuestionItem {
            id: format!("browser_takeover_{tab_id}"),
            header: Some("需要人工接管内置浏览器".to_owned()),
            question: format!(
                "内置浏览器标签 `{tab_id}` 请求人工接管：{reason}。完成后请选择下一步："
            ),
            multi_select: false,
            options: vec![
                QuestionOption {
                    label: "已完成，交还给 Agent".to_owned(),
                    description: Some("我已在内置浏览器中完成登录或人机验证，继续执行".to_owned()),
                },
                QuestionOption {
                    label: "中止当前浏览操作".to_owned(),
                    description: Some("取消本次浏览步骤并通知 Agent".to_owned()),
                },
            ],
        }];

        let res = self
            .approvals
            .request_host_question(thread_id, run_id, questions, None, &self.cancel)
            .await
            .map_err(|e| e.to_string())?;
        if !res.answered {
            return Ok(false);
        }
        let resumed = res.answers.iter().any(|ans| {
            ans.selected.iter().any(|s| s.contains("交还"))
                || ans
                    .custom_text
                    .as_deref()
                    .is_some_and(|t| t.contains("交还"))
        });
        Ok(resumed)
    }
}

impl ApprovalGate for HostApprovalGate {
    fn request_approval<'a>(
        &'a self,
        prompt: ApprovalPrompt,
    ) -> BoxFuture<'a, Result<ApprovalOutcome, String>> {
        Box::pin(async move {
            let risk_str = match prompt.risk_level {
                RiskLevel::L3HighRisk => "high",
                RiskLevel::L2MediumInteract => "medium",
                RiskLevel::L1LowNav | RiskLevel::L0ReadOnly => "low",
            };
            let payload = ApprovalPayload {
                tool_name: format!("computer_use::{}", prompt.action_kind),
                summary: Some(prompt.summary),
                command: None,
                input: Some(json!({
                    "action": prompt.action_kind,
                    "riskLevel": prompt.risk_level,
                    "appIdentity": prompt.app_identity,
                })),
                risk_level: Some(risk_str.to_owned()),
                allows_session_grant: prompt.can_persist_app_grant,
            };
            let tid = ThreadId(prompt.thread_id);
            let rid = RunId(prompt.run_id);
            let resolution = self
                .approvals
                .request_host_tool_approval(&tid, &rid, payload, None, &self.cancel)
                .await
                .map_err(|e| e.to_string())?;
            Ok(match resolution.decision {
                ApprovalDecision::AllowOnce => ApprovalOutcome::AllowOnce,
                ApprovalDecision::AllowForSession => ApprovalOutcome::AllowForSession,
                ApprovalDecision::Deny => ApprovalOutcome::Deny,
            })
        })
    }
}

impl BrowserApprovalGate for HostApprovalGate {
    fn request_approval<'a>(
        &'a self,
        prompt: BrowserApprovalPrompt,
    ) -> BoxFuture<'a, Result<BrowserApprovalOutcome, String>> {
        Box::pin(async move {
            let payload = ApprovalPayload {
                tool_name: format!("browser_use::{}", prompt.action_kind),
                summary: Some(prompt.reason),
                command: None,
                input: Some(json!({
                    "tabId": prompt.tab_id,
                    "action": prompt.action_kind,
                })),
                risk_level: Some("high".to_owned()),
                allows_session_grant: false,
            };
            let tid = ThreadId(prompt.thread_id);
            let rid = RunId(prompt.run_id);
            let resolution = self
                .approvals
                .request_host_tool_approval(&tid, &rid, payload, None, &self.cancel)
                .await
                .map_err(|e| e.to_string())?;
            Ok(match resolution.decision {
                ApprovalDecision::AllowOnce | ApprovalDecision::AllowForSession => {
                    BrowserApprovalOutcome::Allow
                }
                ApprovalDecision::Deny => BrowserApprovalOutcome::Deny,
            })
        })
    }
}

/// Manages lazy connection (or embedded headless startup) to the `pigcode-browser-engine` Sidecar.
struct BrowserSidecarManager {
    socket_path: PathBuf,
    root_cache_path: PathBuf,
    client: Mutex<Option<SidecarClient>>,
    embedded_server: Mutex<Option<BrowserEngineServerHandle>>,
    owned_cef_child: Mutex<Option<std::process::Child>>,
    runners: Mutex<HashMap<String, Arc<BrowserRunner>>>,
    site_policy: Arc<Mutex<SitePolicy>>,
    approval_gate: Arc<HostApprovalGate>,
}

impl BrowserSidecarManager {
    fn new(
        profile_dir: &Path,
        site_policy: Arc<Mutex<SitePolicy>>,
        approval_gate: Arc<HostApprovalGate>,
    ) -> Self {
        Self {
            socket_path: default_sidecar_socket_path(profile_dir),
            root_cache_path: profile_dir.join("browser-cache"),
            client: Mutex::new(None),
            embedded_server: Mutex::new(None),
            owned_cef_child: Mutex::new(None),
            runners: Mutex::new(HashMap::new()),
            site_policy,
            approval_gate,
        }
    }

    async fn ensure_client(&self) -> Result<SidecarClient, String> {
        let mut connected = self.client.lock().await;
        if let Some(client) = connected.as_ref() {
            return Ok(client.clone());
        }

        // 1. Prefer attaching to an already-running Desktop Sidecar on the profile socket.
        if let Ok(client) = SidecarClient::connect(self.socket_path.clone()).await {
            *connected = Some(client.clone());
            return Ok(client);
        }

        // 2. In live runs, prefer launching the real Chromium (CEF 156) OSR Sidecar if installed.
        if !cfg!(test)
            && let Some(cef_exe) = discover_cef_sidecar_executable()
        {
            let mut child_guard = self.owned_cef_child.lock().await;
            if child_guard.is_none() {
                let child =
                    spawn_cef_sidecar(&cef_exe, &self.socket_path, &self.root_cache_path, true)
                        .map_err(|e| format!("failed to spawn CEF sidecar: {e}"))?;
                *child_guard = Some(child);
            }
            drop(child_guard);

            for _ in 0..160 {
                if let Ok(client) = SidecarClient::connect(self.socket_path.clone()).await {
                    *connected = Some(client.clone());
                    return Ok(client);
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }

        // 3. Fallback for unit/integration tests or headless CI without CEF runtime installed.
        let mut srv_guard = self.embedded_server.lock().await;
        if srv_guard.is_none() {
            let cfg = CefOsrConfig::compliant(self.root_cache_path.clone(), true);
            let handle = start_browser_engine_server(self.socket_path.clone(), cfg)
                .await
                .map_err(|e| format!("failed to start browser sidecar server: {e}"))?;
            *srv_guard = Some(handle);
        }
        drop(srv_guard);

        let client = SidecarClient::connect(self.socket_path.clone())
            .await
            .map_err(|e| format!("failed to connect to browser sidecar: {e}"))?;
        *connected = Some(client.clone());
        Ok(client)
    }

    async fn ensure_tab(
        &self,
        tab_id: &str,
        profile: BrowserProfileKind,
    ) -> Result<(SidecarClient, Arc<BrowserRunner>), String> {
        let client = self.ensure_client().await?;
        let mut runners = self.runners.lock().await;
        if let Some(existing) = runners.get(tab_id) {
            return Ok((client, Arc::clone(existing)));
        }
        let mut events = client.subscribe_events();
        client
            .send_command(BrowserCommand::CreateTab {
                tab_id: tab_id.to_owned(),
                // BrowserRunner authorizes page navigation after the tab exists.
                url: "about:blank".to_owned(),
                profile,
                width: 1280,
                height: 800,
                scale_factor: 2.0,
                visible: true,
                preserve_if_exists: true,
                remote_proxy: None,
            })
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match events.recv().await {
                    Ok(BrowserEvent::NavigationStateChanged { tab_id: ready, .. })
                        if ready == tab_id =>
                    {
                        return Ok(());
                    }
                    Ok(BrowserEvent::Error {
                        tab_id: Some(failed),
                        message,
                    }) if failed == tab_id => return Err(message),
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(err) => {
                        return Err(format!(
                            "browser sidecar disconnected during tab creation: {err}"
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| format!("browser sidecar did not confirm creation of tab {tab_id}"))??;

        let cdp = client.cdp_session(tab_id);
        let policy = self.site_policy.lock().await.clone();
        let hl_client = client.clone();
        let hl_tab = tab_id.to_owned();
        let runner = Arc::new(
            BrowserRunner::new(
                cdp,
                policy,
                Arc::clone(&self.approval_gate) as Arc<dyn BrowserApprovalGate>,
            )
            .with_highlight_sink(Arc::new(move |rect, label| {
                let c = hl_client.clone();
                let tid = hl_tab.clone();
                drop(tokio::spawn(async move {
                    drop(
                        c.send_command(BrowserCommand::SetTargetHighlight {
                            tab_id: tid,
                            rect,
                            label,
                        })
                        .await,
                    );
                }));
            })),
        );
        runners.insert(tab_id.to_owned(), Arc::clone(&runner));
        Ok((client, runner))
    }

    async fn shutdown(&self) {
        self.runners.lock().await.clear();
        let client = self.client.lock().await.take();
        if let Some(mut child) = self.owned_cef_child.lock().await.take() {
            if let Some(client) = client {
                drop(client.send_command(BrowserCommand::Shutdown).await);
            }
            // Give CEF time to flush persistent request contexts before terminating it.
            for _ in 0..80 {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            if matches!(child.try_wait(), Ok(None)) {
                drop(child.kill());
                drop(child.wait());
            }
        }
        let srv = self.embedded_server.lock().await.take();
        if let Some(handle) = srv {
            handle.shutdown().await;
        }
    }
}

/// Optional runtime overrides when mounting [`ComputerUseSubsystem`] (for embedded Desktop sharing
/// or deterministic integration tests).
#[derive(Default)]
pub struct ComputerUseMountOverrides {
    pub backend: Option<Arc<dyn PlatformBackend>>,
    pub kill_switch: Option<KillSwitch>,
    pub excluded_windows: Option<ExcludedWindowRegistry>,
}

/// Live Host subsystem holding Computer Use & Browser Use runtimes, leases, kill-switch, and mounted endpoints.
#[derive(Clone)]
pub struct ComputerUseSubsystem {
    computer_use_endpoint: McpBridgeEndpoint,
    browser_use_endpoint: McpBridgeEndpoint,
    kill_switch: KillSwitch,
    leases: DesktopLeaseManager,
    excluded_windows: ExcludedWindowRegistry,
    backend: Arc<dyn PlatformBackend>,
    browser_sidecar: Arc<BrowserSidecarManager>,
    _kill_switch_guard: Option<Arc<HardwareKillSwitchGuard>>,
    _cancel_controller: Arc<CancelController>,
}

impl std::fmt::Debug for ComputerUseSubsystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputerUseSubsystem")
            .field("computer_use_endpoint", &self.computer_use_endpoint)
            .field("browser_use_endpoint", &self.browser_use_endpoint)
            .field("browser_socket_path", &self.browser_sidecar.socket_path)
            .field("kill_switch_tripped", &self.kill_switch.is_tripped())
            .finish()
    }
}

impl ComputerUseSubsystem {
    /// Mounts both `builtin:computer-use` and `builtin:browser-use` sub-routes onto `mcp_bridge`
    /// and registers them as toggleable built-in capabilities (default disabled) in `mcp_manager`.
    pub fn mount(
        profile_dir: &std::path::Path,
        mcp_bridge: &McpBridgeHandle,
        mcp_manager: &McpManager,
        approvals: ApprovalBridge,
        storage: StorageHandle,
        overrides: ComputerUseMountOverrides,
    ) -> Result<Self, McpBridgeError> {
        let kill_switch = overrides
            .kill_switch
            .unwrap_or_else(|| KillSwitch::new("Ctrl+Shift+Esc"));
        let leases = DesktopLeaseManager::new();
        let excluded_windows = overrides.excluded_windows.unwrap_or_default();
        let audit_path: PathBuf = profile_dir.join("logs").join("computer-use-audit.jsonl");
        let audit_logger = AuditLogger::new(audit_path);

        let is_live_native = overrides.backend.is_none();
        let backend: Arc<dyn PlatformBackend> = overrides
            .backend
            .unwrap_or_else(|| default_native_backend(excluded_windows.clone()));
        let kill_switch_guard = if is_live_native && !cfg!(test) {
            start_hardware_kill_switch_monitor(kill_switch.clone(), Some(leases.clone()))
                .map(Arc::new)
        } else {
            None
        };
        let (cancel_controller, cancel_signal) = CancelSignal::channel();
        let approval_gate = Arc::new(HostApprovalGate::new(approvals, cancel_signal));
        let site_policy = Arc::new(Mutex::new(SitePolicy::default()));
        let browser_sidecar = Arc::new(BrowserSidecarManager::new(
            profile_dir,
            Arc::clone(&site_policy),
            Arc::clone(&approval_gate),
        ));

        let runtime = Arc::new(BatchRuntime::new(
            Arc::clone(&backend),
            PolicyEngine::load_from_disk(profile_dir),
            leases.clone(),
            kill_switch.clone(),
            Arc::clone(&approval_gate) as Arc<dyn ApprovalGate>,
            Some(audit_logger),
        ));

        let cu_handler = Arc::new(ComputerUseMcpSubroute {
            profile_dir: profile_dir.to_path_buf(),
            backend: Arc::clone(&backend),
            runtime,
            storage: storage.clone(),
        });
        let cu_endpoint = mcp_bridge.mount_subroute(COMPUTER_USE_SUBROUTE_PREFIX, cu_handler)?;

        let bu_handler = Arc::new(BrowserUseMcpSubroute {
            site_policy,
            approval_gate,
            sidecar: Arc::clone(&browser_sidecar),
            storage,
        });
        let bu_endpoint = mcp_bridge.mount_subroute(BROWSER_USE_SUBROUTE_PREFIX, bu_handler)?;

        mcp_manager.register_toggleable_builtin(ToggleableBuiltinMcp {
            id: BUILTIN_BROWSER_USE_MCP_ID.to_owned(),
            name: BUILTIN_BROWSER_USE_SERVER_NAME.to_owned(),
            endpoint: bu_endpoint.clone(),
            default_enabled: false,
            tools: browser_use_tool_descriptors()
                .into_iter()
                .map(|d| McpToolSummary {
                    name: d.name,
                    description: Some(d.description),
                })
                .collect(),
        });

        mcp_manager.register_toggleable_builtin(ToggleableBuiltinMcp {
            id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
            name: BUILTIN_COMPUTER_USE_SERVER_NAME.to_owned(),
            endpoint: cu_endpoint.clone(),
            default_enabled: false,
            tools: computer_use_tool_descriptors()
                .into_iter()
                .map(|d| McpToolSummary {
                    name: d.name,
                    description: Some(d.description),
                })
                .collect(),
        });

        Ok(Self {
            computer_use_endpoint: cu_endpoint,
            browser_use_endpoint: bu_endpoint,
            kill_switch,
            leases,
            excluded_windows,
            backend,
            browser_sidecar,
            _kill_switch_guard: kill_switch_guard,
            _cancel_controller: Arc::new(cancel_controller),
        })
    }

    #[must_use]
    pub fn excluded_windows(&self) -> &ExcludedWindowRegistry {
        &self.excluded_windows
    }

    #[must_use]
    pub fn computer_use_endpoint(&self) -> &McpBridgeEndpoint {
        &self.computer_use_endpoint
    }

    #[must_use]
    pub fn browser_use_endpoint(&self) -> &McpBridgeEndpoint {
        &self.browser_use_endpoint
    }

    #[must_use]
    pub fn kill_switch(&self) -> &KillSwitch {
        &self.kill_switch
    }

    #[must_use]
    pub fn leases(&self) -> &DesktopLeaseManager {
        &self.leases
    }

    #[must_use]
    pub fn backend(&self) -> &Arc<dyn PlatformBackend> {
        &self.backend
    }

    #[must_use]
    pub fn browser_socket_path(&self) -> &Path {
        &self.browser_sidecar.socket_path
    }

    pub async fn ensure_browser_client(&self) -> Result<SidecarClient, String> {
        self.browser_sidecar.ensure_client().await
    }

    pub async fn shutdown(&self) {
        self.browser_sidecar.shutdown().await;
    }
}

struct ComputerUseMcpSubroute {
    profile_dir: PathBuf,
    backend: Arc<dyn PlatformBackend>,
    runtime: Arc<BatchRuntime>,
    storage: StorageHandle,
}

impl McpSubrouteHandler for ComputerUseMcpSubroute {
    fn handle<'a>(
        &'a self,
        method: Method,
        _subpath: &'a str,
        _headers: &'a HeaderMap,
        body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async move {
            handle_mcp_jsonrpc_http(
                method,
                body,
                BUILTIN_COMPUTER_USE_SERVER_NAME,
                computer_use_tool_descriptors(),
                |tool_name, args| async move { self.dispatch_tool(&tool_name, args).await },
            )
            .await
        })
    }
}

impl ComputerUseMcpSubroute {
    async fn dispatch_tool(&self, tool_name: &str, args: Value) -> Result<McpToolOutput, String> {
        // Pick up any policy updates written by Desktop Settings -> 桌面与浏览器 immediately.
        self.runtime
            .reload_policy_from_disk(&self.profile_dir)
            .await;
        match tool_name {
            "computer_permissions" => {
                let status = self
                    .backend
                    .check_permissions()
                    .await
                    .map_err(|e| e.to_string())?;
                let json_str = serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?;
                Ok(McpToolOutput::ok(json_str))
            }
            "computer_windows" => {
                let windows = self
                    .backend
                    .list_windows()
                    .await
                    .map_err(|e| e.to_string())?;
                let json_str = serde_json::to_string_pretty(&windows).map_err(|e| e.to_string())?;
                Ok(McpToolOutput::ok(json_str))
            }
            "computer_screenshot" => {
                let window_id = args
                    .get("windowId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let thread_id = args
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "th_cu_direct".to_owned());
                let run_id = args
                    .get("runId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "run_cu_direct".to_owned());
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: "Screenshot".to_owned(),
                        thread_id: thread_id.clone(),
                        run_id,
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![ComputerAction::Screenshot { window_id }],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_ax_snapshot" => {
                let window_id = args.get("windowId").and_then(Value::as_str);
                let max_depth = args
                    .get("maxDepth")
                    .and_then(Value::as_u64)
                    .map_or(10u8, |d| d.clamp(1, 16) as u8);
                let nodes = self
                    .backend
                    .ax_snapshot(window_id, max_depth)
                    .await
                    .map_err(|e| e.to_string())?;
                let json_str = serde_json::to_string_pretty(&json!({
                    "windowId": window_id,
                    "nodeCount": nodes.len(),
                    "nodes": nodes,
                }))
                .map_err(|e| e.to_string())?;
                Ok(McpToolOutput::ok(json_str))
            }
            "computer_appshot" => {
                // Codex Appshots parity: capture active window screenshot + offscreen semantic AX tree together.
                let window_id = args
                    .get("windowId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let thread_id = args
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "th_cu_appshot".to_owned());
                let run_id = args
                    .get("runId")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "run_cu_appshot".to_owned());
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: "Appshot".to_owned(),
                        thread_id,
                        run_id,
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![
                            ComputerAction::Screenshot {
                                window_id: window_id.clone(),
                            },
                            ComputerAction::AxSnapshot {
                                window_id,
                                max_depth: 8,
                            },
                        ],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_open_app" => {
                let app = args
                    .get("app")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `app` name or bundle/AUMID".to_owned())?
                    .to_owned();
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: format!("Open {app}"),
                        thread_id: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or("th_cu_direct")
                            .to_owned(),
                        run_id: args
                            .get("runId")
                            .and_then(Value::as_str)
                            .unwrap_or("run_cu_direct")
                            .to_owned(),
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![ComputerAction::OpenApp { app }],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_focus_app" => {
                let app = args
                    .get("app")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `app` name or title".to_owned())?
                    .to_owned();
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: format!("Focus {app}"),
                        thread_id: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or("th_cu_direct")
                            .to_owned(),
                        run_id: args
                            .get("runId")
                            .and_then(Value::as_str)
                            .unwrap_or("run_cu_direct")
                            .to_owned(),
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![ComputerAction::FocusApp { app }],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_ax_press" => {
                let element_id = args
                    .get("elementId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "missing required `elementId` from computer_ax_snapshot".to_owned()
                    })?
                    .to_owned();
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: format!("AXPress {element_id}"),
                        thread_id: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or("th_cu_direct")
                            .to_owned(),
                        run_id: args
                            .get("runId")
                            .and_then(Value::as_str)
                            .unwrap_or("run_cu_direct")
                            .to_owned(),
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![ComputerAction::AxPress { element_id }],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_ax_set_value" => {
                let element_id = args
                    .get("elementId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        "missing required `elementId` from computer_ax_snapshot".to_owned()
                    })?
                    .to_owned();
                let value = args
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `value` string".to_owned())?
                    .to_owned();
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title: format!("AXSetValue {element_id}"),
                        thread_id: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or("th_cu_direct")
                            .to_owned(),
                        run_id: args
                            .get("runId")
                            .and_then(Value::as_str)
                            .unwrap_or("run_cu_direct")
                            .to_owned(),
                        desktop_target: "direct-host".to_owned(),
                        actions: vec![ComputerAction::AxSetValue { element_id, value }],
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            "computer_run" => {
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Computer Use batch")
                    .to_owned();
                let thread_id = args
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or("th_cu_direct")
                    .to_owned();
                let run_id = args
                    .get("runId")
                    .and_then(Value::as_str)
                    .unwrap_or("run_cu_direct")
                    .to_owned();
                let desktop_target = args
                    .get("desktopTarget")
                    .and_then(Value::as_str)
                    .unwrap_or("direct-host")
                    .to_owned();
                let actions_val = args
                    .get("actions")
                    .cloned()
                    .ok_or_else(|| "missing required `actions` array".to_owned())?;
                let actions: Vec<ComputerAction> = serde_json::from_value(actions_val)
                    .map_err(|e| format!("invalid `actions` payload: {e}"))?;
                let report = self
                    .runtime
                    .execute_batch(BatchRequest {
                        title,
                        thread_id,
                        run_id,
                        desktop_target,
                        actions,
                        max_long_edge: DEFAULT_MAX_LONG_EDGE,
                        max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                    })
                    .await;
                self.format_batch_output(report, args.get("threadId").and_then(Value::as_str))
                    .await
            }
            other => Err(format!("unknown computer-use tool: {other}")),
        }
    }

    async fn format_batch_output(
        &self,
        report: pigcode_computer_use::BatchExecutionReport,
        persist_thread_id: Option<&str>,
    ) -> Result<McpToolOutput, String> {
        let mut blocks = Vec::new();
        let mut step_summaries = Vec::new();

        for step in &report.steps {
            let mut attachment_id: Option<String> = None;
            if let Some(shot) = &step.screenshot {
                if let Some(tid) = persist_thread_id.filter(|s| !s.trim().is_empty())
                    && let Ok(att) = self
                        .storage
                        .save_staging(
                            shot.bytes.clone(),
                            Some(format!("cu-step-{}.png", step.index)),
                            Some(shot.mime_type.clone()),
                            Some(ThreadId(tid.to_owned())),
                        )
                        .await
                {
                    attachment_id = Some(att.id.0);
                }
                blocks.push(McpContentBlock::Image {
                    data_base64: shot.to_base64(),
                    mime_type: shot.mime_type.clone(),
                });
            }
            step_summaries.push(json!({
                "index": step.index,
                "action": step.action_kind,
                "ok": step.ok,
                "skipped": step.skipped,
                "text": step.text,
                "attachmentId": attachment_id,
            }));
        }

        let summary_json = serde_json::to_string_pretty(&json!({
            "title": report.title,
            "totalActions": report.total_actions,
            "succeededActions": report.succeeded_actions,
            "failedActions": report.failed_actions,
            "skippedActions": report.skipped_actions,
            "firstErrorLine": report.first_error_line,
            "steps": step_summaries,
        }))
        .map_err(|e| e.to_string())?;

        blocks.insert(0, McpContentBlock::Text { text: summary_json });
        if report.failed_actions > 0 {
            Ok(McpToolOutput::error_blocks(blocks))
        } else {
            Ok(McpToolOutput::ok_blocks(blocks))
        }
    }
}

struct BrowserUseMcpSubroute {
    site_policy: Arc<Mutex<SitePolicy>>,
    approval_gate: Arc<HostApprovalGate>,
    sidecar: Arc<BrowserSidecarManager>,
    #[allow(dead_code)]
    storage: StorageHandle,
}

impl McpSubrouteHandler for BrowserUseMcpSubroute {
    fn handle<'a>(
        &'a self,
        method: Method,
        _subpath: &'a str,
        _headers: &'a HeaderMap,
        body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async move {
            handle_mcp_jsonrpc_http(
                method,
                body,
                BUILTIN_BROWSER_USE_SERVER_NAME,
                browser_use_tool_descriptors(),
                |tool_name, args| async move { self.dispatch_tool(&tool_name, args).await },
            )
            .await
        })
    }
}

impl BrowserUseMcpSubroute {
    async fn dispatch_tool(&self, tool_name: &str, args: Value) -> Result<McpToolOutput, String> {
        match tool_name {
            "browser_check_url" => {
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `url` string".to_owned())?;
                let decision = {
                    let guard = self.site_policy.lock().await;
                    guard.evaluate_url(url).map_err(|e| e.to_string())?
                };
                let probe = probe_cef_runtime();
                let payload = match decision {
                    SiteAccessDecision::Allow => {
                        json!({ "decision": "allow", "url": url, "cefProbe": probe })
                    }
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        json!({ "decision": "require_confirmation", "url": url, "reason": reason, "cefProbe": probe })
                    }
                    SiteAccessDecision::Deny { reason } => {
                        json!({ "decision": "deny", "url": url, "reason": reason, "cefProbe": probe })
                    }
                };
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?,
                ))
            }
            "browser_open" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser")
                    .to_owned();
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("about:blank")
                    .to_owned();
                if let SiteAccessDecision::Deny { reason } = self
                    .site_policy
                    .lock()
                    .await
                    .evaluate_url(&url)
                    .map_err(|e| e.to_string())?
                {
                    return Err(reason);
                }
                let profile = match args.get("profile").and_then(Value::as_str) {
                    Some("shared") => BrowserProfileKind::UserShared,
                    Some("thread") => BrowserProfileKind::IsolatedThread {
                        thread_slug: args
                            .get("threadId")
                            .and_then(Value::as_str)
                            .unwrap_or("default")
                            .chars()
                            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                            .take(48)
                            .collect(),
                    },
                    _ => BrowserProfileKind::IsolatedMemory,
                };
                let (_, runner) = self.sidecar.ensure_tab(&tab_id, profile).await?;
                if args.get("url").and_then(Value::as_str).is_some() {
                    let report = runner
                        .run_batch(BrowserBatchRequest {
                            thread_id: args
                                .get("threadId")
                                .and_then(Value::as_str)
                                .unwrap_or("th_browser")
                                .to_owned(),
                            run_id: args
                                .get("runId")
                                .and_then(Value::as_str)
                                .unwrap_or("run_browser")
                                .to_owned(),
                            tab_id: tab_id.clone(),
                            actions: vec![BrowserAction::Navigate { url: url.clone() }],
                        })
                        .await;
                    if let Some(failed) = report.steps.into_iter().find(|step| !step.ok) {
                        return Err(failed.summary);
                    }
                }
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "tabId": tab_id,
                        "url": url,
                        "socket": self.sidecar.socket_path,
                    }))
                    .map_err(|e| e.to_string())?,
                ))
            }
            "browser_snapshot" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser");
                let max_bytes = args
                    .get("maxBytes")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_MAX_AX_BYTES, |n| (n as usize).clamp(512, 32_768));
                self.execute_browser_batch(
                    tab_id,
                    args.get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or("th_browser"),
                    args.get("runId")
                        .and_then(Value::as_str)
                        .unwrap_or("run_browser"),
                    vec![BrowserAction::Snapshot { max_bytes }],
                )
                .await
            }
            "browser_screenshot" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser");
                let full_page = args
                    .get("fullPage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.execute_browser_batch(
                    tab_id,
                    args.get("threadId")
                        .and_then(Value::as_str)
                        .unwrap_or("th_browser"),
                    args.get("runId")
                        .and_then(Value::as_str)
                        .unwrap_or("run_browser"),
                    vec![BrowserAction::Screenshot { full_page }],
                )
                .await
            }
            "browser_request_human" => {
                let thread_id = args
                    .get("threadId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `threadId`".to_owned())?;
                let run_id = args
                    .get("runId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `runId`".to_owned())?;
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser");
                let reason = args
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("请完成登录或人机验证");
                if let Ok(client) = self.sidecar.ensure_client().await {
                    drop(
                        client
                            .send_command(BrowserCommand::SetControlState {
                                tab_id: tab_id.to_owned(),
                                state: TabControlState::AwaitingHumanTakeover {
                                    thread_id: thread_id.to_owned(),
                                    reason: reason.to_owned(),
                                },
                            })
                            .await,
                    );
                }
                let resumed = self
                    .approval_gate
                    .request_human_takeover(
                        &ThreadId(thread_id.to_owned()),
                        &RunId(run_id.to_owned()),
                        tab_id,
                        reason,
                    )
                    .await?;
                if let Ok(client) = self.sidecar.ensure_client().await {
                    drop(
                        client
                            .send_command(BrowserCommand::SetControlState {
                                tab_id: tab_id.to_owned(),
                                state: if resumed {
                                    TabControlState::AgentControlled {
                                        thread_id: thread_id.to_owned(),
                                        run_id: run_id.to_owned(),
                                    }
                                } else {
                                    TabControlState::Idle
                                },
                            })
                            .await,
                    );
                }
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "resumed": resumed,
                        "tabId": tab_id,
                    }))
                    .map_err(|e| e.to_string())?,
                ))
            }
            "browser_compile_skill" => {
                let recording: RecordingSession = serde_json::from_value(args)
                    .map_err(|e| format!("invalid RecordingSession payload: {e}"))?;
                let draft = compile_recording_to_skill_md(&recording)?;
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "slug": draft.slug,
                        "parameters": draft.parameters,
                        "markdown": draft.markdown,
                    }))
                    .map_err(|e| e.to_string())?,
                ))
            }
            "browser_list_tabs" => {
                let client = self.sidecar.ensure_client().await?;
                let mut rx = client.subscribe_events();
                client.send_command(BrowserCommand::ListTabs).await?;
                let tabs = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    while let Ok(evt) = rx.recv().await {
                        if let BrowserEvent::TabList { tabs } = evt {
                            return Some(tabs);
                        }
                    }
                    None
                })
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({ "tabs": tabs }))
                        .map_err(|e| e.to_string())?,
                ))
            }
            "browser_close_tab" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing required `tabId`".to_owned())?;
                let client = self.sidecar.ensure_client().await?;
                let mut runners = self.sidecar.runners.lock().await;
                client
                    .send_command(BrowserCommand::CloseTab {
                        tab_id: tab_id.to_owned(),
                    })
                    .await?;
                runners.remove(tab_id);
                client.detach_cdp_session(tab_id);
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({ "closed": tab_id }))
                        .map_err(|e| e.to_string())?,
                ))
            }
            "browser_diagnostics" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser");
                let client = self.sidecar.ensure_client().await?;
                let mut rx = client.subscribe_events();
                let request_id = uuid::Uuid::new_v4().to_string();
                client
                    .send_command(BrowserCommand::DrainDiagnostics {
                        tab_id: tab_id.to_owned(),
                        request_id: Some(request_id.clone()),
                    })
                    .await?;
                let delta = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    loop {
                        match rx.recv().await {
                            Ok(BrowserEvent::DiagnosticsUpdated {
                                tab_id: tid,
                                delta,
                                request_id: Some(reply),
                            }) if tid == tab_id && reply == request_id => return Ok(delta),
                            Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(err) => {
                                return Err(format!(
                                    "browser sidecar disconnected while reading diagnostics: {err}"
                                ));
                            }
                        }
                    }
                })
                .await
                .map_err(|_| "浏览器引擎未响应诊断请求".to_owned())??;
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&json!({
                        "tabId": tab_id,
                        "consoleErrors": delta.console_errors,
                        "networkFailures": delta.network_failures,
                    }))
                    .map_err(|e| e.to_string())?,
                ))
            }
            "browser_run" => {
                let tab_id = args
                    .get("tabId")
                    .and_then(Value::as_str)
                    .unwrap_or("workbench-browser");
                let thread_id = args
                    .get("threadId")
                    .and_then(Value::as_str)
                    .unwrap_or("th_browser");
                let run_id = args
                    .get("runId")
                    .and_then(Value::as_str)
                    .unwrap_or("run_browser");
                let raw_actions = args
                    .get("actions")
                    .cloned()
                    .ok_or_else(|| "missing required `actions` array".to_owned())?;
                let actions: Vec<BrowserAction> = serde_json::from_value(raw_actions)
                    .map_err(|e| format!("invalid browser actions payload: {e}"))?;
                self.execute_browser_batch(tab_id, thread_id, run_id, actions)
                    .await
            }
            other => Err(format!("unknown browser-use tool: {other}")),
        }
    }

    async fn execute_browser_batch(
        &self,
        tab_id: &str,
        thread_id: &str,
        run_id: &str,
        actions: Vec<BrowserAction>,
    ) -> Result<McpToolOutput, String> {
        let (client, runner) = self
            .sidecar
            .ensure_tab(tab_id, BrowserProfileKind::IsolatedMemory)
            .await?;

        drop(
            client
                .send_command(BrowserCommand::SetControlState {
                    tab_id: tab_id.to_owned(),
                    state: TabControlState::AgentControlled {
                        thread_id: thread_id.to_owned(),
                        run_id: run_id.to_owned(),
                    },
                })
                .await,
        );

        let report = runner
            .run_batch(BrowserBatchRequest {
                thread_id: thread_id.to_owned(),
                run_id: run_id.to_owned(),
                tab_id: tab_id.to_owned(),
                actions,
            })
            .await;

        let next_state = if report.awaiting_human {
            TabControlState::AwaitingHumanTakeover {
                thread_id: thread_id.to_owned(),
                reason: "Agent 请求人工接管浏览器".to_owned(),
            }
        } else {
            TabControlState::Idle
        };
        drop(
            client
                .send_command(BrowserCommand::SetControlState {
                    tab_id: tab_id.to_owned(),
                    state: next_state,
                })
                .await,
        );

        let mut blocks = Vec::new();
        let mut steps_json = Vec::with_capacity(report.steps.len());
        for step in report.steps {
            if let Some(b64) = step.screenshot_base64 {
                blocks.push(McpContentBlock::Image {
                    data_base64: b64,
                    mime_type: "image/png".to_owned(),
                });
            }
            steps_json.push(json!({
                "index": step.index,
                "actionKind": step.action_kind,
                "ok": step.ok,
                "summary": step.summary,
                "snapshot": step.snapshot,
                "diagnosticsDelta": step.diagnostics_delta,
                "awaitingHuman": step.awaiting_human,
            }));
        }

        let summary_text = serde_json::to_string_pretty(&json!({
            "tabId": report.tab_id,
            "completed": report.completed,
            "awaitingHuman": report.awaiting_human,
            "steps": steps_json,
        }))
        .map_err(|e| e.to_string())?;
        blocks.insert(0, McpContentBlock::Text { text: summary_text });

        if report.completed {
            Ok(McpToolOutput::ok_blocks(blocks))
        } else {
            Ok(McpToolOutput::error_blocks(blocks))
        }
    }
}

fn computer_use_tool_descriptors() -> Vec<McpToolDescriptor> {
    vec![
        McpToolDescriptor {
            name: "computer_permissions".to_owned(),
            description: "Inspect host OS screen-capture, accessibility, and input-injection permissions.".to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        McpToolDescriptor {
            name: "computer_windows".to_owned(),
            description: "List visible top-level windows with OS-verified application identities.".to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        McpToolDescriptor {
            name: "computer_screenshot".to_owned(),
            description: "Capture a privacy-redacted, resolution-guarded screenshot (returns ImageContent).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "windowId": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                }
            }),
        },
        McpToolDescriptor {
            name: "computer_ax_snapshot".to_owned(),
            description: "Inspect the semantic OS accessibility tree (`AXUIElement` / `IUIAutomation` / `AT-SPI2`) for cursor-free `ax_press` and `ax_set_value`.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "windowId": { "type": "string" },
                    "maxDepth": { "type": "integer" }
                }
            }),
        },
        McpToolDescriptor {
            name: "computer_appshot".to_owned(),
            description: "Capture an Appshot combining a privacy-redacted screenshot (`ImageContent`) and offscreen accessibility text snapshot in one call.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "windowId": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                }
            }),
        },
        McpToolDescriptor {
            name: "computer_open_app".to_owned(),
            description: "Launch or activate a desktop application by name, macOS bundle ID, or Windows AUMID (hard-blocked security apps denied).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                },
                "required": ["app"]
            }),
        },
        McpToolDescriptor {
            name: "computer_focus_app".to_owned(),
            description: "Bring an existing non-blocked desktop application window to the foreground.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "app": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                },
                "required": ["app"]
            }),
        },
        McpToolDescriptor {
            name: "computer_ax_press".to_owned(),
            description: "Invoke a cursor-free semantic OS Accessibility press (`AXPress`) on an `elementId` from `computer_ax_snapshot` (policy & approval gated).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "elementId": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                },
                "required": ["elementId"]
            }),
        },
        McpToolDescriptor {
            name: "computer_ax_set_value".to_owned(),
            description: "Set text directly on a non-password OS Accessibility field (`AXSetValue`) using an `elementId` from `computer_ax_snapshot` (policy & approval gated).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "elementId": { "type": "string" },
                    "value": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" }
                },
                "required": ["elementId", "value"]
            }),
        },
        McpToolDescriptor {
            name: "computer_run".to_owned(),
            description: "Execute an ordered batch of desktop GUI actions with Codex-parity policy, approval, kill-switch, and stop-on-first-failure semantics.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" },
                    "desktopTarget": { "type": "string" },
                    "actions": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["actions"]
            }),
        },
    ]
}

fn browser_use_tool_descriptors() -> Vec<McpToolDescriptor> {
    vec![
        McpToolDescriptor {
            name: "browser_check_url".to_owned(),
            description: "Evaluate a target URL against Pigcode built-in CEF browser site policy and inspect CEF runtime status.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"]
            }),
        },
        McpToolDescriptor {
            name: "browser_open".to_owned(),
            description: "Open or focus a tab inside Pigcode's isolated CEF OSR browser with isolated or shared profile.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabId": { "type": "string" },
                    "url": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" },
                    "profile": { "type": "string", "enum": ["isolated", "thread", "shared"] }
                }
            }),
        },
        McpToolDescriptor {
            name: "browser_snapshot".to_owned(),
            description: "Capture a pruned ARIA accessibility snapshot with deterministic short refs (`e1..eN`) via zero-port CDP.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabId": { "type": "string" },
                    "maxBytes": { "type": "integer" }
                }
            }),
        },
        McpToolDescriptor {
            name: "browser_screenshot".to_owned(),
            description: "Capture a PNG screenshot of the active built-in browser tab via zero-port CDP (returns ImageContent).".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabId": { "type": "string" },
                    "fullPage": { "type": "boolean" }
                }
            }),
        },
        McpToolDescriptor {
            name: "browser_list_tabs".to_owned(),
            description: "List active tabs managed by Pigcode's built-in CEF OSR browser sidecar.".to_owned(),
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        McpToolDescriptor {
            name: "browser_close_tab".to_owned(),
            description: "Close a built-in CEF browser tab by `tabId`.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabId": { "type": "string" } },
                "required": ["tabId"]
            }),
        },
        McpToolDescriptor {
            name: "browser_diagnostics".to_owned(),
            description: "Drain newly captured JavaScript Console errors and HTTP 4xx/5xx network failures for a built-in CEF browser tab.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabId": { "type": "string" } }
            }),
        },
        McpToolDescriptor {
            name: "browser_run".to_owned(),
            description: "Execute a multi-step batch of semantic ARIA/CDP actions inside Pigcode's built-in CEF browser with automatic Console/Network error deltas.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabId": { "type": "string" },
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" },
                    "actions": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["actions"]
            }),
        },
        McpToolDescriptor {
            name: "browser_request_human".to_owned(),
            description: "Pause the active run and hand control of the built-in CEF browser tab to the user for login, 2FA, or CAPTCHA.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "threadId": { "type": "string" },
                    "runId": { "type": "string" },
                    "tabId": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["threadId", "runId"]
            }),
        },
        McpToolDescriptor {
            name: "browser_compile_skill".to_owned(),
            description: "Compile a recorded browser workflow into an open RFC 05 SKILL.md document with sensitive fields redacted.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "displayName": { "type": "string" },
                    "description": { "type": "string" },
                    "startUrl": { "type": "string" },
                    "steps": { "type": "array", "items": { "type": "object" } }
                },
                "required": ["slug", "displayName", "description", "steps"]
            }),
        },
    ]
}

async fn handle_mcp_jsonrpc_http<F, Fut>(
    method: Method,
    body: Bytes,
    server_name: &str,
    descriptors: Vec<McpToolDescriptor>,
    dispatch: F,
) -> Response<Full<Bytes>>
where
    F: FnOnce(String, Value) -> Fut,
    Fut: std::future::Future<Output = Result<McpToolOutput, String>>,
{
    if method != Method::POST {
        return json_response(
            StatusCode::METHOD_NOT_ALLOWED,
            &json!({ "error": "only POST is supported on MCP Streamable HTTP sub-routes" }),
        );
    }

    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(err) => {
            return json_response(
                StatusCode::OK,
                &jsonrpc_error(Value::Null, -32700, format!("parse error: {err}")),
            );
        }
    };

    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let rpc_method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    let payload = match rpc_method {
        "initialize" => jsonrpc_ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": {
                    "name": server_name,
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        ),
        "notifications/initialized" => {
            return Response::builder()
                .status(StatusCode::ACCEPTED)
                .body(Full::new(Bytes::new()))
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
        }
        "tools/list" => {
            let tools: Vec<Value> = descriptors
                .into_iter()
                .map(|d| {
                    json!({
                        "name": d.name,
                        "description": d.description,
                        "inputSchema": d.input_schema,
                    })
                })
                .collect();
            jsonrpc_ok(id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return json_response(
                    StatusCode::OK,
                    &jsonrpc_error(id, -32602, "missing `params.name`".to_owned()),
                );
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match dispatch(name.to_owned(), arguments).await {
                Ok(out) => {
                    let result_val = json!({
                        "content": out.content,
                        "isError": out.is_error,
                    });
                    let candidate = jsonrpc_ok(id.clone(), result_val);
                    let serialized = serde_json::to_vec(&candidate).unwrap_or_default();
                    if serialized.len() > MAX_MCP_RESPONSE_BODY_BYTES {
                        jsonrpc_ok(
                            id,
                            json!({
                                "content": [{
                                    "type": "text",
                                    "text": format!(
                                        "MCP tool output exceeded 4 MiB outbound cap ({} bytes); reduce screenshot resolution or batch size.",
                                        serialized.len()
                                    )
                                }],
                                "isError": true
                            }),
                        )
                    } else {
                        candidate
                    }
                }
                Err(msg) => jsonrpc_ok(
                    id,
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true,
                    }),
                ),
            }
        }
        other => jsonrpc_error(id, -32601, format!("method not found: {other}")),
    };

    json_response(StatusCode::OK, &payload)
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

fn json_response(status: StatusCode, body: &Value) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(bytes)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}
