//! End-to-end integration tests for `builtin:computer-use` & `builtin:browser-use` mounted on
//! Phase 0's `McpBridge` + `ApprovalBridge`, plus Base64 SQLite-bloat prevention verification.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Uri, header};
use hyper_util::rt::TokioIo;
use pigcode_computer_use::{
    AppIdentity, AxNode, BackendError, DisplayInfo, ExecutionTier, PermissionState,
    PermissionStatus, PlatformBackend, RectI32, TargetContext, WindowInfo,
    backend::{BoxFuture, RawCaptureFrame},
};
use pigcode_host::agents::codex::normalize::CodexTurnNormalizer;
use pigcode_host::capabilities::mcp::BUILTIN_MCP_ID;
use pigcode_host::capabilities::{McpScanRoots, SkillScanRoots};
use pigcode_host::computer_use::{
    BUILTIN_BROWSER_USE_MCP_ID, BUILTIN_COMPUTER_USE_MCP_ID, HostApprovalGate,
};
use pigcode_host::storage::{AgentSessionStatus, NewAgentSession, NewProject, NewRun, NewThread};
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::methods::McpToggleParams;
use pigcode_protocol::{
    ApprovalDecision, PermissionMode, QuestionAnswer, RequestActionState, RunStatus,
};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::timeout;

struct TestCuBackend {
    app: AppIdentity,
}

impl PlatformBackend for TestCuBackend {
    fn execution_tier(&self) -> ExecutionTier {
        ExecutionTier::DirectHost
    }

    fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
        Box::pin(async {
            Ok(PermissionStatus {
                os: "macos".to_owned(),
                screen_capture: PermissionState::Granted,
                accessibility: PermissionState::Granted,
                input_injection: PermissionState::Granted,
                recommended_tier: ExecutionTier::DirectHost,
                guidance: Vec::new(),
            })
        })
    }

    fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
        let app = self.app.clone();
        Box::pin(async move {
            Ok(vec![WindowInfo {
                window_id: "win_notes".to_owned(),
                pid: 4242,
                title: "Notes".to_owned(),
                app_name: "Notes".to_owned(),
                identity: app,
                bounds: RectI32::new(0, 0, 800, 600),
                is_focused: true,
                is_minimized: false,
                is_sensitive_excluded: false,
            }])
        })
    }

    fn inspect_target(
        &self,
        _coordinate: Option<[i32; 2]>,
    ) -> BoxFuture<'_, Result<TargetContext, BackendError>> {
        let app = self.app.clone();
        Box::pin(async move {
            Ok(TargetContext {
                window: Some(WindowInfo {
                    window_id: "win_notes".to_owned(),
                    pid: 4242,
                    title: "Notes".to_owned(),
                    app_name: "Notes".to_owned(),
                    identity: app,
                    bounds: RectI32::new(0, 0, 800, 600),
                    is_focused: true,
                    is_minimized: false,
                    is_sensitive_excluded: false,
                }),
                ..Default::default()
            })
        })
    }

    fn capture_rgba(
        &self,
        _window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        Box::pin(async {
            Ok(RawCaptureFrame {
                width: 32,
                height: 32,
                rgba: vec![90u8; 32 * 32 * 4],
                display: DisplayInfo {
                    id: "d0".to_owned(),
                    name: "Test".to_owned(),
                    origin_x: 0,
                    origin_y: 0,
                    logical_width: 32,
                    logical_height: 32,
                    physical_width: 32,
                    physical_height: 32,
                    scale_factor: 1.0,
                    is_primary: true,
                },
                sensitive_rects: Vec::new(),
            })
        })
    }

    fn ax_snapshot(
        &self,
        _window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async { Ok([16, 16]) })
    }

    fn execute_action(
        &self,
        action: &pigcode_computer_use::ComputerAction,
        _magic: u64,
    ) -> BoxFuture<'_, Result<String, BackendError>> {
        let name = action.kind_name().to_owned();
        Box::pin(async move { Ok(format!("ok:{name}")) })
    }
}

async fn post_mcp_jsonrpc(url: &str, body: Value) -> Value {
    let uri: Uri = url.parse().expect("parse MCP URL");
    let authority = uri
        .authority()
        .expect("MCP URL authority")
        .as_str()
        .to_owned();
    let path_and_query = uri
        .path_and_query()
        .map_or("/", hyper::http::uri::PathAndQuery::as_str);

    let stream = TcpStream::connect(&authority)
        .await
        .expect("connect loopback MCP bridge");
    let io = TokioIo::new(stream);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(io)
        .await
        .expect("http1 handshake");
    let conn_task = tokio::spawn(async move {
        drop(conn.await);
    });

    let req = Request::builder()
        .method(Method::POST)
        .uri(path_and_query)
        .header(header::HOST, &authority)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            serde_json::to_vec(&body).expect("serialize request"),
        )))
        .expect("build request");
    let resp = sender.send_request(req).await.expect("HTTP request");
    assert_eq!(resp.status(), hyper::StatusCode::OK);
    let collected = resp.into_body().collect().await.expect("read body");
    conn_task.abort();
    serde_json::from_slice(&collected.to_bytes()).expect("parse jsonrpc response")
}

#[tokio::test]
async fn host_mounts_toggleable_computer_use_and_browser_use_mcp_subroutes_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = HostConfig::local_default();
    config.profile_dir = dir.path().to_path_buf();
    config.db_path = None;
    let mut opts = HostStartOptions::new(config);
    opts.lan_config_override = Some(None);
    opts.mcp_scan_roots_override = Some(McpScanRoots::default());
    opts.skill_scan_roots_override = Some(SkillScanRoots::default());
    opts.computer_use_backend_override = Some(Arc::new(TestCuBackend {
        app: AppIdentity::MacOs {
            bundle_id: "com.apple.Notes".to_owned(),
            team_id: Some("APPLE".to_owned()),
            code_signed: true,
        },
    }));

    let mut runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start host runtime");

    let mcp = runtime.mcp_manager().expect("mcp manager").clone();
    let cu_sub = runtime
        .computer_use()
        .expect("computer_use subsystem")
        .clone();

    // 1. Both toggleable built-ins appear in mcp.list (disabled by default); builtin:pigcode stays index 0.
    let list = mcp.list(None, None, false).expect("mcp list");
    assert_eq!(list.servers[0].id, BUILTIN_MCP_ID);
    assert!(list.servers[0].enabled);

    let bu_entry = list
        .servers
        .iter()
        .find(|s| s.id == BUILTIN_BROWSER_USE_MCP_ID)
        .expect("builtin:browser-use entry");
    let cu_entry = list
        .servers
        .iter()
        .find(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID)
        .expect("builtin:computer-use entry");
    assert!(!bu_entry.enabled);
    assert!(!cu_entry.enabled);

    // Deleting either built-in is rejected.
    assert!(mcp.delete(BUILTIN_COMPUTER_USE_MCP_ID).is_err());
    assert!(mcp.delete(BUILTIN_BROWSER_USE_MCP_ID).is_err());

    // 2. Compiled list excludes both while disabled; toggling them on changes fingerprint and exposes both!
    let (compiled_off, fp_off) = mcp
        .compile_for_session(None, None, None)
        .expect("compile off");
    assert!(compiled_off.is_empty());

    let toggled_cu = mcp
        .toggle(
            McpToggleParams {
                id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
                enabled: true,
                project_id: None,
            },
            None,
        )
        .expect("toggle cu on");
    assert!(toggled_cu.enabled);
    let toggled_bu = mcp
        .toggle(
            McpToggleParams {
                id: BUILTIN_BROWSER_USE_MCP_ID.to_owned(),
                enabled: true,
                project_id: None,
            },
            None,
        )
        .expect("toggle bu on");
    assert!(toggled_bu.enabled);

    let (compiled_on, fp_on) = mcp
        .compile_for_session(None, None, None)
        .expect("compile on");
    assert_eq!(compiled_on.len(), 2);
    assert_ne!(fp_off, fp_on);

    // 3. Live HTTP probe via McpManager::probe hits the real mounted Streamable HTTP sub-routes!
    let cu_probe = mcp
        .probe(BUILTIN_COMPUTER_USE_MCP_ID, None, None, None)
        .await
        .expect("probe cu");
    assert!(cu_probe.ok, "cu probe error: {:?}", cu_probe.error);
    assert!(
        cu_probe
            .tools
            .iter()
            .any(|t| t.name == "computer_screenshot")
    );

    let bu_probe = mcp
        .probe(BUILTIN_BROWSER_USE_MCP_ID, None, None, None)
        .await
        .expect("probe bu");
    assert!(bu_probe.ok, "bu probe error: {:?}", bu_probe.error);
    assert!(
        bu_probe
            .tools
            .iter()
            .any(|t| t.name == "browser_compile_skill")
    );

    // 4. Call `computer_screenshot` over HTTP -> receives multimodal Text + ImageContent PNG!
    let shot_resp = post_mcp_jsonrpc(
        &cu_sub.computer_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "computer_screenshot",
                "arguments": {}
            }
        }),
    )
    .await;
    assert_eq!(shot_resp["result"]["isError"], false);
    let blocks = shot_resp["result"]["content"]
        .as_array()
        .expect("content array");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");
    assert!(!blocks[1]["data"].as_str().unwrap_or("").is_empty());

    // 4b. Call `computer_appshot` over HTTP -> returns screenshot ImageContent + AX snapshot in one batch!
    let appshot_resp = post_mcp_jsonrpc(
        &cu_sub.computer_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 100,
            "method": "tools/call",
            "params": {
                "name": "computer_appshot",
                "arguments": {}
            }
        }),
    )
    .await;
    assert_eq!(appshot_resp["result"]["isError"], false);
    let app_blocks = appshot_resp["result"]["content"]
        .as_array()
        .expect("appshot content blocks");
    assert_eq!(app_blocks.len(), 2);
    assert_eq!(app_blocks[1]["type"], "image");
    assert!(
        app_blocks[0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("\"title\": \"Appshot\"")
    );

    // 5. Call `browser_compile_skill` over HTTP -> compiles SKILL.md with secret redacted!
    let skill_resp = post_mcp_jsonrpc(
        &cu_sub.browser_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "browser_compile_skill",
                "arguments": {
                    "slug": "login-smoke",
                    "displayName": "Login Smoke",
                    "description": "Smoke test",
                    "steps": [
                        { "kind": "input_text", "field_name": "密码", "value": "TopSecret999", "is_sensitive": true }
                    ]
                }
            }
        }),
    )
    .await;
    assert_eq!(skill_resp["result"]["isError"], false);
    let skill_text = skill_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!skill_text.contains("TopSecret999"));
    assert!(skill_text.contains("browser_request_human"));

    // Invalid input is rejected before the Sidecar receives a navigation. A failed tab
    // creation must not report success or prevent a subsequent open with a valid profile.
    let browser_url = &cu_sub.browser_use_endpoint().url;
    let invalid = post_mcp_jsonrpc(
        browser_url,
        json!({
            "jsonrpc": "2.0", "id": 21, "method": "tools/call",
            "params": {
                "name": "browser_open",
                "arguments": { "tabId": "qa_invalid_url", "url": "invalid URL" }
            }
        }),
    )
    .await;
    assert_eq!(invalid["result"]["isError"], true, "{invalid}");
    let listing = post_mcp_jsonrpc(
        browser_url,
        json!({
            "jsonrpc": "2.0", "id": 22, "method": "tools/call",
            "params": { "name": "browser_list_tabs", "arguments": {} }
        }),
    )
    .await;
    assert!(!listing.to_string().contains("qa_invalid_url"));

    for (profile, want_error) in [("thread", true), ("shared", false)] {
        let opened = post_mcp_jsonrpc(
            browser_url,
            json!({
                "jsonrpc": "2.0", "id": 23, "method": "tools/call",
                "params": {
                    "name": "browser_open",
                    "arguments": { "tabId": "qa_profile_retry", "threadId": "", "profile": profile }
                }
            }),
        )
        .await;
        assert_eq!(opened["result"]["isError"], want_error, "{opened}");
    }

    // 5b. Call live `browser_run` (navigate -> snapshot -> screenshot) over HTTP MCP -> zero-port Sidecar IPC!
    let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local test http");
    let http_addr = http_listener.local_addr().expect("local http addr");
    let request_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let requests = Arc::clone(&request_count);
    let http_task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut s, _)) = http_listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 512];
            if s.read(&mut buf).await.is_ok_and(|len| len != 0) {
                requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            let body = "<html><head><title>Live Browser MCP</title></head><body><button>Ship It</button></body></html>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            drop(s.write_all(resp.as_bytes()).await);
        }
    });

    let stopped = post_mcp_jsonrpc(
        browser_url,
        json!({
            "jsonrpc": "2.0", "id": 24, "method": "tools/call",
            "params": {
                "name": "browser_run",
                "arguments": {
                    "tabId": "qa_stopped_before_navigation",
                    "actions": [
                        { "action": "click", "ref_id": "missing" },
                        { "action": "navigate", "url": format!("http://{http_addr}/") }
                    ]
                }
            }
        }),
    )
    .await;
    assert_eq!(stopped["result"]["isError"], true);
    assert_eq!(request_count.load(std::sync::atomic::Ordering::Relaxed), 0);

    let browser_run_resp = post_mcp_jsonrpc(
        &cu_sub.browser_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "browser_run",
                "arguments": {
                    "tabId": "tab_mcp_e2e",
                    "actions": [
                        { "action": "navigate", "url": format!("http://{http_addr}/") },
                        { "action": "snapshot" },
                        { "action": "screenshot", "full_page": false }
                    ]
                }
            }
        }),
    )
    .await;
    http_task.abort();
    assert_eq!(browser_run_resp["result"]["isError"], false);
    let br_blocks = browser_run_resp["result"]["content"]
        .as_array()
        .expect("browser_run content blocks");
    assert_eq!(br_blocks.len(), 2);
    assert!(
        br_blocks[0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("Ship It")
    );
    assert_eq!(br_blocks[1]["type"], "image");
    assert_eq!(br_blocks[1]["mimeType"], "image/png");
    assert!(!br_blocks[1]["data"].as_str().unwrap_or("").is_empty());

    // 5c. Verify `browser_list_tabs` and `browser_diagnostics` work against the active sidecar tab.
    let list_tabs_resp = post_mcp_jsonrpc(
        &cu_sub.browser_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": { "name": "browser_list_tabs", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(list_tabs_resp["result"]["isError"], false);
    assert!(
        list_tabs_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("tab_mcp_e2e")
    );

    let diag_resp = post_mcp_jsonrpc(
        &cu_sub.browser_use_endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": { "name": "browser_diagnostics", "arguments": { "tabId": "tab_mcp_e2e" } }
        }),
    )
    .await;
    assert_eq!(diag_resp["result"]["isError"], false);
    assert!(
        diag_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("networkFailures")
    );

    // 6. Verify HostApprovalGate suspends on ApprovalBridge::request_host_tool_approval and
    // request_host_question (human takeover) and resumes cleanly even in FullAccess mode!
    let storage = runtime.storage().expect("storage").clone();
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "TestProj".to_owned(),
            root_path: dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id.clone(),
            parent_thread_id: None,
            worktree_id: None,
            title: "CU Approval Test".to_owned(),
            default_agent_id: "claude".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread");
    let session = storage
        .create_agent_session(NewAgentSession {
            id: None,
            thread_id: thread.id.clone(),
            agent_id: "claude".to_owned(),
            instance_id: None,
            native_session_id: None,
            cwd: dir.path().to_string_lossy().into_owned(),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("agent session");
    let run = storage
        .create_run(NewRun {
            id: None,
            thread_id: thread.id.clone(),
            agent_session_id: session.id,
            status: RunStatus::Running,
            started_at: None,
        })
        .await
        .expect("run");

    let approvals = runtime.scheduler().expect("scheduler").approvals().clone();
    let mut events = runtime.scheduler().expect("scheduler").subscribe_events();
    let (_cancel_ctrl, cancel_sig) = pigcode_host::agents::CancelSignal::channel();
    let gate = HostApprovalGate::new(approvals.clone(), cancel_sig);

    let approval_task = tokio::spawn({
        let gate = gate.clone();
        let tid = thread.id.0.clone();
        let rid = run.id.0.clone();
        async move {
            pigcode_computer_use::ApprovalGate::request_approval(
                &gate,
                pigcode_computer_use::ApprovalPrompt {
                    thread_id: tid,
                    run_id: rid,
                    action_kind: "key".to_owned(),
                    risk_level: pigcode_computer_use::RiskLevel::L3HighRisk,
                    app_identity: None,
                    summary: "确认高危快捷键 Cmd+Q".to_owned(),
                    can_persist_app_grant: false,
                },
            )
            .await
        }
    });

    // Wait for HostEvent::RequestPending and approve it as Desktop/Mobile would!
    let request_id = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(pigcode_protocol::HostEvent::RequestPending { request }) = events.recv().await
            {
                break request.id;
            }
        }
    })
    .await
    .expect("receive RequestPending event");

    let action_state = approvals
        .respond_approval(&request_id, ApprovalDecision::AllowOnce, None)
        .await
        .expect("respond approval");
    assert_eq!(action_state, RequestActionState::Applied);

    let gate_outcome = approval_task.await.expect("join").expect("gate ok");
    assert_eq!(
        gate_outcome,
        pigcode_computer_use::ApprovalOutcome::AllowOnce
    );

    // 7. Verify Browser Use human takeover suspends on ApprovalBridge::request_host_question!
    let takeover_task = tokio::spawn({
        let gate = gate.clone();
        let tid = thread.id.clone();
        let rid = run.id.clone();
        async move {
            gate.request_human_takeover(&tid, &rid, "tab_1", "请完成登录双因素认证")
                .await
        }
    });

    let q_request_id = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(pigcode_protocol::HostEvent::RequestPending { request }) = events.recv().await
            {
                break request.id;
            }
        }
    })
    .await
    .expect("receive question RequestPending event");

    let q_state = approvals
        .answer_question(
            &q_request_id,
            vec![QuestionAnswer {
                question_id: "browser_takeover_tab_1".to_owned(),
                selected: vec!["已完成，交还给 Agent".to_owned()],
                custom_text: None,
            }],
        )
        .await
        .expect("answer takeover question");
    assert_eq!(q_state, RequestActionState::Applied);
    assert!(
        takeover_task
            .await
            .expect("join takeover")
            .expect("takeover ok")
    );

    runtime.shutdown().await;
}

#[test]
fn codex_normalizer_strips_base64_image_blobs_from_mcp_tool_results() {
    let mut normalizer = CodexTurnNormalizer::default();
    let huge_b64 = "A".repeat(400_000);
    let events = normalizer.handle_notification(
        "item/completed",
        &json!({
            "item": {
                "id": "call_1",
                "type": "mcpToolCall",
                "server": "pigcode-computer-use",
                "tool": "computer_screenshot",
                "status": "completed",
                "result": {
                    "content": [
                        { "type": "text", "text": "captured 1280x800 screenshot" },
                        { "type": "image", "mimeType": "image/png", "data": huge_b64 }
                    ]
                }
            }
        }),
    );

    assert_eq!(events.len(), 1);
    match &events[0] {
        pigcode_host::agents::AgentEvent::ToolCompleted { output, .. } => {
            let text = output.as_deref().expect("output present");
            assert!(
                text.len() < 256,
                "raw base64 leaked into SQLite output: len={}",
                text.len()
            );
            assert!(text.contains("captured 1280x800 screenshot"));
            assert!(text.contains("[image: image/png"));
            assert!(!text.contains("AAAAAAAAAA"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn claude_normalizer_formats_image_placeholder_without_raw_base64() {
    use pigcode_host::agents::claude::normalize::{
        NormalizedAction, StreamNormalizer, parse_wire_message,
    };

    let mut norm = StreamNormalizer::new(None);
    let huge_b64 = "B".repeat(300_000);
    let line = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "toolu_cu_1",
                    "content": [
                        { "type": "text", "text": "screenshot ok" },
                        {
                            "type": "image",
                            "source": {
                                "type": "base64",
                                "media_type": "image/png",
                                "data": huge_b64
                            }
                        }
                    ]
                }
            ]
        }
    })
    .to_string();

    let wire = parse_wire_message(&line).expect("parse claude wire msg");
    let NormalizedAction::Events(events) = norm.normalize_message(wire) else {
        panic!("expected Events action");
    };
    assert_eq!(events.len(), 1);
    match &events[0] {
        pigcode_host::agents::AgentEvent::ToolCompleted { output, .. } => {
            let text = output.as_deref().expect("output present");
            assert!(text.len() < 256, "base64 leaked: len={}", text.len());
            assert!(text.contains("screenshot ok"));
            assert!(text.contains("[image: image/png"));
            assert!(!text.contains("BBBBBBBBBB"));
        }
        other => panic!("unexpected event: {other:?}"),
    }
}

#[test]
fn acp_normalizer_formats_image_placeholder_without_raw_base64() {
    use pigcode_host::agents::acp::turn::TurnNormalizer;

    let mut norm = TurnNormalizer::new();
    let huge_b64 = "C".repeat(300_000);
    let update = norm.handle_session_update(&json!({
        "update": {
            "sessionUpdate": "tool_call",
            "toolCallId": "acp_cu_1",
            "title": "computer_screenshot",
            "status": "completed",
            "content": [
                { "type": "content", "content": { "type": "text", "text": "captured window" } },
                {
                    "type": "content",
                    "content": {
                        "type": "image",
                        "mimeType": "image/png",
                        "data": huge_b64
                    }
                }
            ]
        }
    }));

    let completed = update
        .events
        .iter()
        .find_map(|evt| match evt {
            pigcode_host::agents::AgentEvent::ToolCompleted { output, .. } => output.as_deref(),
            _ => None,
        })
        .expect("ToolCompleted with output");
    assert!(
        completed.len() < 256,
        "base64 leaked: len={}",
        completed.len()
    );
    assert!(completed.contains("captured window"));
    assert!(completed.contains("[image: image/png"));
    assert!(!completed.contains("CCCCCCCCCC"));
}
