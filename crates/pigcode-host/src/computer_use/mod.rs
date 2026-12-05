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

use std::path::PathBuf;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::{HeaderMap, Method, Response, StatusCode, header};
use pigcode_browser_engine::{
    BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt, RecordingSession,
    SiteAccessDecision, SitePolicy, compile_recording_to_skill_md,
};
use pigcode_computer_use::{
    ApprovalGate, ApprovalOutcome, ApprovalPrompt, AuditLogger, BatchRequest, BatchRuntime,
    ComputerAction, ComputerUseConfig, ComputerUseRequirements, DEFAULT_MAX_IMAGE_BYTES,
    DEFAULT_MAX_LONG_EDGE, DEFAULT_MAX_TOOL_RESPONSE_BYTES, DesktopLeaseManager, KillSwitch,
    PlatformBackend, PolicyEngine, RiskLevel, StubPlatformBackend,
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

/// Live Host subsystem holding Computer Use & Browser Use runtimes, leases, kill-switch, and mounted endpoints.
#[derive(Clone)]
pub struct ComputerUseSubsystem {
    computer_use_endpoint: McpBridgeEndpoint,
    browser_use_endpoint: McpBridgeEndpoint,
    kill_switch: KillSwitch,
    leases: DesktopLeaseManager,
    _cancel_controller: Arc<CancelController>,
}

impl std::fmt::Debug for ComputerUseSubsystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputerUseSubsystem")
            .field("computer_use_endpoint", &self.computer_use_endpoint)
            .field("browser_use_endpoint", &self.browser_use_endpoint)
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
        backend_override: Option<Arc<dyn PlatformBackend>>,
    ) -> Result<Self, McpBridgeError> {
        let kill_switch = KillSwitch::new("Ctrl+Shift+Esc");
        let leases = DesktopLeaseManager::new();
        let audit_path: PathBuf = profile_dir.join("logs").join("computer-use-audit.jsonl");
        let audit_logger = AuditLogger::new(audit_path);

        let backend: Arc<dyn PlatformBackend> =
            backend_override.unwrap_or_else(|| Arc::new(StubPlatformBackend));
        let (cancel_controller, cancel_signal) = CancelSignal::channel();
        let approval_gate = Arc::new(HostApprovalGate::new(approvals, cancel_signal));

        let runtime = Arc::new(BatchRuntime::new(
            Arc::clone(&backend),
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            leases.clone(),
            kill_switch.clone(),
            Arc::clone(&approval_gate) as Arc<dyn ApprovalGate>,
            Some(audit_logger),
        ));

        let cu_handler = Arc::new(ComputerUseMcpSubroute {
            backend,
            runtime,
            storage: storage.clone(),
        });
        let cu_endpoint = mcp_bridge.mount_subroute(COMPUTER_USE_SUBROUTE_PREFIX, cu_handler)?;

        let bu_handler = Arc::new(BrowserUseMcpSubroute {
            site_policy: Arc::new(Mutex::new(SitePolicy::default())),
            approval_gate,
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
            _cancel_controller: Arc::new(cancel_controller),
        })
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
}

struct ComputerUseMcpSubroute {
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
                let payload = match decision {
                    SiteAccessDecision::Allow => json!({ "decision": "allow", "url": url }),
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        json!({ "decision": "require_confirmation", "url": url, "reason": reason })
                    }
                    SiteAccessDecision::Deny { reason } => {
                        json!({ "decision": "deny", "url": url, "reason": reason })
                    }
                };
                Ok(McpToolOutput::ok(
                    serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?,
                ))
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
                let resumed = self
                    .approval_gate
                    .request_human_takeover(
                        &ThreadId(thread_id.to_owned()),
                        &RunId(run_id.to_owned()),
                        tab_id,
                        reason,
                    )
                    .await?;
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
            "browser_run" => Ok(McpToolOutput::error(
                "内置 CEF 浏览器 Sidecar 尚未连接到当前会话；请先在桌面端工作台打开 Browser 标签或连接 CEF Sidecar",
            )),
            other => Err(format!("unknown browser-use tool: {other}")),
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
            description: "Evaluate a target URL against Pigcode built-in CEF browser site policy.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"]
            }),
        },
        McpToolDescriptor {
            name: "browser_run".to_owned(),
            description: "Execute a multi-step batch of semantic ARIA/CDP actions inside Pigcode's built-in CEF browser with automatic Console/Network error deltas.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabId": { "type": "string" },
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
