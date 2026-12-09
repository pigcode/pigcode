//! End-to-end integration tests for `builtin:computer-use` & `builtin:browser-use` mounted on
//! Phase 0's `McpBridge` + `ApprovalBridge`, plus Base64 SQLite-bloat prevention verification.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Uri, header};
use hyper_util::rt::TokioIo;
use pigcode_computer_use::{
    AppIdentity, AxNode, BackendError, ComputerAction, DisplayInfo, ExecutionTier, PermissionState,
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
                input_monitoring: PermissionState::Granted,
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
            Ok(vec![
                WindowInfo {
                    window_id: "win_notes".to_owned(),
                    pid: 4242,
                    title: "Notes".to_owned(),
                    app_name: "Notes".to_owned(),
                    identity: app.clone(),
                    bounds: RectI32::new(0, 0, 800, 600),
                    is_focused: true,
                    is_minimized: false,
                    is_sensitive_excluded: false,
                    subrole: Some("AXStandardWindow".to_owned()),
                    text_preview: None,
                    is_main: true,
                    onscreen: true,
                },
                WindowInfo {
                    window_id: "atspi:fixture".to_owned(),
                    pid: 4243,
                    title: "Wayland Fixture".to_owned(),
                    app_name: "Notes".to_owned(),
                    identity: app,
                    bounds: RectI32::new(0, 0, 800, 600),
                    is_focused: false,
                    is_minimized: false,
                    is_sensitive_excluded: false,
                    subrole: None,
                    text_preview: None,
                    is_main: false,
                    onscreen: true,
                },
            ])
        })
    }

    fn inspect_target<'a>(
        &'a self,
        _action: &'a ComputerAction,
        window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        let app = self.app.clone();
        Box::pin(async move {
            if window_id.is_some_and(|id| id != "win_notes") {
                return Err(BackendError::NotFound("invalid fixture window".to_owned()));
            }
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
                    subrole: Some("AXStandardWindow".to_owned()),
                    text_preview: None,
                    is_main: true,
                    onscreen: true,
                }),
                ..Default::default()
            })
        })
    }

    fn capture_rgba(
        &self,
        window_id: Option<&str>,
    ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
        let has_frame = window_id != Some("atspi:fixture");
        Box::pin(async move {
            if !has_frame {
                return Err(BackendError::NotConnected {
                    os: "linux",
                    detail: "Fixture window only exposes its AX tree".to_owned(),
                });
            }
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
                freshness: pigcode_computer_use::CaptureFreshness::Unverified,
                scope: pigcode_computer_use::CaptureScope::Window,
            })
        })
    }

    fn ax_snapshot(
        &self,
        window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        let window_only = window_id == Some("atspi:fixture");
        Box::pin(async move {
            Ok(window_only
                .then(|| AxNode {
                    id: "fixture-button".to_owned(),
                    role: "button".to_owned(),
                    name: Some("Wayland fixture button".to_owned()),
                    value: None,
                    bounds: None,
                    enabled: true,
                    focused: false,
                    is_password: false,
                    supports_press: true,
                    supports_set_value: false,
                    checked: None,
                    expanded: None,
                    actions: vec!["AXPress".to_owned()],
                })
                .into_iter()
                .collect())
        })
    }

    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async { Ok([16, 16]) })
    }

    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        _target: &'a TargetContext,
        _magic: u64,
    ) -> BoxFuture<'a, Result<pigcode_computer_use::ActionExecution, BackendError>> {
        let name = action.kind_name().to_owned();
        Box::pin(async move {
            Ok(pigcode_computer_use::ActionExecution::submitted(format!(
                "ok:{name}"
            )))
        })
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

    // 1. Both toggleable built-ins appear in mcp.list (`builtin:browser-use` defaults enabled
    //    because the CEF sidecar is lazy and zero-cost until invoked; `builtin:computer-use`
    //    defaults disabled pending explicit OS permissions); `builtin:pigcode` stays index 0.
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
    assert!(bu_entry.enabled);
    assert!(!cu_entry.enabled);

    // Deleting either built-in is rejected.
    assert!(mcp.delete(BUILTIN_COMPUTER_USE_MCP_ID).is_err());
    assert!(mcp.delete(BUILTIN_BROWSER_USE_MCP_ID).is_err());

    // 2. Toggling browser-use off excludes both; toggling them on changes fingerprint and exposes both!
    let toggled_bu_off = mcp
        .toggle(
            McpToggleParams {
                id: BUILTIN_BROWSER_USE_MCP_ID.to_owned(),
                enabled: false,
                project_id: None,
            },
            None,
        )
        .expect("toggle bu off");
    assert!(!toggled_bu_off.enabled);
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

    let bridge = runtime.mcp_bridge_handle().expect("bridge");
    let (_owner, cancel) = pigcode_host::agents::CancelSignal::channel();
    let ctx = pigcode_host::agents::ToolCallContext {
        host_id: runtime.host_id(),
        thread_id: thread.id.clone(),
        run_id: run.id.clone(),
        bot_id: None,
        initiator_kind: "fixture".into(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: None,
        plan_mode: false,
        workspace_path: Some(dir.path().to_path_buf()),
        cancel,
        activity_heartbeat: None,
    };
    let lease = bridge
        .issue_subroute_session(ctx.clone(), "browser-use")
        .unwrap();
    let computer = bridge
        .issue_subroute_session(ctx.clone(), "computer-use")
        .unwrap();
    let browser_url = &lease.endpoint().url;
    let computer_url = &computer.endpoint().url;
    let permissions = |args| json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"computer_permissions","arguments":args}});
    let public =
        post_mcp_jsonrpc(&cu_sub.computer_use_endpoint().url, permissions(json!({}))).await;
    assert_eq!(public["result"]["isError"], true);
    for args in [
        json!({"threadId":"other"}),
        json!({"runId":"other"}),
        json!({"runId":false}),
    ] {
        let denied = post_mcp_jsonrpc(computer_url, permissions(args)).await;
        assert_eq!(denied["result"]["isError"], true);
    }
    let catalog = post_mcp_jsonrpc(
        computer_url,
        json!({"jsonrpc":"2.0","id":8,"method":"tools/list"}),
    )
    .await;
    for tool in catalog["result"]["tools"].as_array().unwrap() {
        let schema = &tool["inputSchema"];
        for field in ["threadId", "runId"] {
            assert!(schema["properties"].get(field).is_none());
            assert!(
                !schema["required"]
                    .as_array()
                    .is_some_and(|fields| fields.iter().any(|f| f == field))
            );
        }
    }
    // 4. Call `computer_screenshot` over HTTP -> receives multimodal Text + ImageContent PNG!
    let shot_resp = post_mcp_jsonrpc(
        computer_url,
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

    let report: Value = serde_json::from_str(blocks[0]["text"].as_str().unwrap()).unwrap();
    let attachment = pigcode_protocol::AttachmentId(
        report["steps"][0]["attachmentId"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    assert!(
        storage
            .get_attachment(attachment.clone(), Some(thread.id.clone()))
            .await
            .is_ok()
    );
    assert!(storage.get_attachment(attachment, None).await.is_err());
    let audit = std::fs::read_to_string(dir.path().join("logs/computer-use-audit.jsonl")).unwrap();
    let entry: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(entry["threadId"], thread.id.0);
    assert_eq!(entry["runId"], run.id.0);

    // 4b. Call `computer_appshot` over HTTP -> returns screenshot ImageContent + AX snapshot in one batch!
    let appshot_resp = post_mcp_jsonrpc(
        computer_url,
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

    for (tool, actions) in [
        ("computer_appshot", json!(null)),
        (
            "computer_run",
            json!([{ "action": "screenshot" }, { "action": "ax_snapshot" }]),
        ),
    ] {
        let is_appshot = tool == "computer_appshot";
        let response = post_mcp_jsonrpc(
            computer_url,
            json!({
                "jsonrpc": "2.0", "id": 140, "method": "tools/call",
                "params": { "name": tool, "arguments": { "windowId": "atspi:fixture", "actions": actions } }
            }),
        ).await;
        let result = &response["result"];
        assert_eq!(result["isError"], !is_appshot);
        let blocks = result["content"].as_array().expect("structured result");
        assert_eq!(
            blocks.len(),
            1,
            "a scoped failure cannot return a desktop capture"
        );
        let report: Value =
            serde_json::from_str(blocks[0]["text"].as_str().unwrap()).expect("report");
        assert_eq!(report["partialObservation"], is_appshot);
        assert_eq!(report["steps"][0]["ok"], false);
        assert_eq!(report["steps"][1]["skipped"], !is_appshot);
        if is_appshot {
            assert!(
                report["steps"][1]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Wayland fixture button")
            );
        }
    }

    let scoped = post_mcp_jsonrpc(
        computer_url,
        json!({
            "jsonrpc": "2.0", "id": 101, "method": "tools/call",
            "params": {
                "name": "computer_run",
                "arguments": {
                    "windowId": "stale-fixture-window",
                    "actions": [{ "action": "click", "button": "left", "coordinate": [16, 16] }]
                }
            }
        }),
    )
    .await;
    assert_eq!(scoped["result"]["isError"], true);
    let scoped_report: Value = serde_json::from_str(
        scoped["result"]["content"][0]["text"]
            .as_str()
            .expect("scoped report"),
    )
    .expect("scoped report JSON");
    assert_eq!(
        scoped_report["steps"][0]["receipt"]["delivery"],
        "not_delivered"
    );
    assert_eq!(scoped_report["steps"][0]["receipt"]["retry"], "safe");
    assert!(
        scoped["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("invalid fixture window")
    );

    let check = |args| json!({"jsonrpc":"2.0","id":201,"method":"tools/call","params":{"name":"browser_check_url","arguments":args}});
    let public = post_mcp_jsonrpc(
        &cu_sub.browser_use_endpoint().url,
        check(json!({"url":"https://example.com"})),
    )
    .await;
    assert_eq!(public["result"]["isError"], true);
    let mismatched = post_mcp_jsonrpc(
        browser_url,
        check(json!({"url":"https://example.com","runId":"another-run"})),
    )
    .await;
    assert_eq!(mismatched["result"]["isError"], true);
    let verified = post_mcp_jsonrpc(browser_url, check(json!({"url":"https://example.com"}))).await;
    assert_eq!(verified["result"]["isError"], false);
    // 5. Call `browser_compile_skill` over HTTP -> compiles SKILL.md with secret redacted!
    let skill_resp = post_mcp_jsonrpc(
        browser_url,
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

    if pigcode_browser_engine::discover_cef_sidecar_executable().is_some() {
        for (profile, want_error) in [("thread", true), ("shared", false)] {
            let opened = post_mcp_jsonrpc(
            browser_url,
            json!({
                "jsonrpc": "2.0", "id": 23, "method": "tools/call",
                "params": {
                    "name": "browser_open",
                    "arguments": { "tabId": "qa_profile_retry", "threadId": if want_error { "" } else { &thread.id.0 }, "profile": profile }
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
                let body = r#"<!doctype html><title>Live Browser MCP</title><button>Ship It</button>
                    <div onclick="this.textContent='Custom clicked'">Custom widget</div>
                    <label for="notify">Notifications demo</label>
                    <input id="notify" type="checkbox" style="display:none"
                           onchange="document.querySelector('output').textContent='Checked '+this.checked">
                    <output></output><input aria-label="Keyboard fixture" id="editor">
                    <p id="keyState"></p><p id="wheelState"></p>
                    <div id="leftPanel" style="position:absolute;top:75px;left:10px;width:150px;height:80px;overflow:auto"><div style="height:600px"></div></div>
                    <div id="rightPanel" style="position:absolute;top:75px;left:230px;width:150px;height:80px;overflow:auto"><div style="height:600px"><button>Wheel anchor</button></div></div>
                    <script>
                    editor.onkeyup=e=>{if(e.isTrusted&&e.key==="ArrowLeft"&&e.code==="ArrowLeft"&&e.shiftKey)keyState.textContent="Observed Shift ArrowLeft"};
                    rightPanel.onscroll=()=>{if(rightPanel.scrollTop>0&&leftPanel.scrollTop===0)wheelState.textContent="Right panel scrolled"};
                    </script>"#;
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

        let navigation = post_mcp_jsonrpc(
            browser_url,
            json!({"jsonrpc":"2.0","id":26,"method":"tools/call",
            "params":{"name":"browser_run","arguments":{"tabId":"tab_mcp_e2e","actions":[
                {"action":"navigate","url":format!("http://{http_addr}/")},
                {"action":"screenshot","full_page":false}
            ]}}}),
        )
        .await;
        let result = &navigation["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["content"].as_array().unwrap().len(), 1);
        let report: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(report["completed"], false);
        assert_eq!(report["stoppedReason"], "navigation");
        assert_eq!(report["stoppedBeforeAction"], 1);
        assert_eq!(report["completedSteps"], 1);

        let browser_run_resp = post_mcp_jsonrpc(
            browser_url,
            json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "browser_run",
                    "arguments": {
                        "tabId": "tab_mcp_e2e",
                        "stopOnNavigation": false,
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

        let captured: Value = serde_json::from_str(br_blocks[0]["text"].as_str().unwrap()).unwrap();
        let nodes = captured["steps"][1]["snapshot"]["nodes"]
            .as_array()
            .unwrap();
        let widget = nodes
            .iter()
            .find(|n| n["name"] == "Custom widget" && n["source"] == "dom")
            .unwrap();
        let label = nodes
            .iter()
            .find(|n| n["name"] == "Notifications demo" && n["source"] == "label")
            .unwrap();
        assert_eq!(label["checked"], false);
        let after=post_mcp_jsonrpc(browser_url,json!({"jsonrpc":"2.0","id":29,"method":"tools/call",
            "params":{"name":"browser_run","arguments":{"tabId":"tab_mcp_e2e","actions":[
                {"action":"click","ref_id":widget["refId"]},{"action":"click","ref_id":label["refId"]},{"action":"snapshot"}
            ]}}})).await;
        http_task.abort();
        assert_eq!(after["result"]["isError"], false, "{after}");
        let report: Value =
            serde_json::from_str(after["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let observed = &report["steps"][2]["snapshot"];
        assert!(
            observed["compactText"]
                .as_str()
                .unwrap()
                .contains("Custom clicked")
        );
        assert!(
            observed["compactText"]
                .as_str()
                .unwrap()
                .contains("Checked true")
        );
        assert!(
            observed["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n["source"] == "label" && n["checked"] == true)
        );

        let nodes = observed["nodes"].as_array().unwrap();
        let reference = |name: &str| {
            nodes
                .iter()
                .find(|n| n["name"] == name && n["interactive"] == true)
                .unwrap()["refId"]
                .clone()
        };
        let input = post_mcp_jsonrpc(
            browser_url,
            json!({
                "jsonrpc":"2.0","id":30,"method":"tools/call",
                "params":{"name":"browser_run","arguments":{"tabId":"tab_mcp_e2e","actions":[
                    {"action":"type","ref_id":reference("Keyboard fixture"),"text":"abcdef"},
                    {"action":"press_key","key":"Shift+ArrowLeft"},
                    {"action":"scroll","ref_id":reference("Wheel anchor"),"delta_y":160},
                    {"action":"wait","text":"Right panel scrolled","timeout_ms":5000},
                    {"action":"snapshot"}
                ]}}
            }),
        )
        .await;
        assert_eq!(input["result"]["isError"], false, "{input}");
        let effects: Value =
            serde_json::from_str(input["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        let observed = effects["steps"][4]["snapshot"]["compactText"]
            .as_str()
            .unwrap();
        assert!(
            observed.contains("Observed Shift ArrowLeft")
                && observed.contains("Right panel scrolled"),
            "{observed}"
        );

        // 5c. Verify `browser_list_tabs` and `browser_diagnostics` work against the active sidecar tab.
        let list_tabs_resp = post_mcp_jsonrpc(
            browser_url,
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
            browser_url,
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
        // A user who returns from the actual workbench also settles the matching chat card.
        let mut notices = runtime.scheduler().unwrap().subscribe_events();
        let route = browser_url.to_owned();
        let ask = tokio::spawn(async move {
            post_mcp_jsonrpc(&route, json!({"jsonrpc":"2.0","id":220,"method":"tools/call",
                "params":{"name":"browser_request_human","arguments":{"tabId":"tab_mcp_e2e","reason":"fixture"}}})).await
        });
        timeout(Duration::from_secs(8), async {
            loop {
                if matches!(
                    notices.recv().await,
                    Ok(pigcode_protocol::HostEvent::RequestPending { .. })
                ) {
                    break;
                }
            }
        })
        .await
        .expect("card pending");
        let paused = post_mcp_jsonrpc(
            browser_url,
            json!({"jsonrpc":"2.0","id":221,"method":"tools/call",
            "params":{"name":"browser_snapshot","arguments":{"tabId":"tab_mcp_e2e"}}}),
        )
        .await;
        assert_eq!(paused["result"]["isError"], true);
        cu_sub
            .ensure_browser_client()
            .await
            .unwrap()
            .send_command(pigcode_browser_engine::BrowserCommand::ReturnToAgent {
                tab_id: "tab_mcp_e2e".into(),
            })
            .await
            .unwrap();
        let answered = timeout(Duration::from_secs(8), ask)
            .await
            .expect("workbench settled card")
            .unwrap();
        let reply: Value =
            serde_json::from_str(answered["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(reply["resumed"], true);
    } else {
        let unavailable = post_mcp_jsonrpc(
            browser_url,
            json!({"jsonrpc":"2.0","id":25,"method":"tools/call",
            "params":{"name":"browser_open","arguments":{}}}),
        )
        .await;
        assert_eq!(unavailable["result"]["isError"], true);
        assert!(
            unavailable["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("CEF")
        );
    }

    // 6a. Under `PermissionMode::FullAccess`, non-hard-blocked browser_eval
    // and computer_run actions auto-approve immediately without interrupting the user.
    let approvals = runtime.scheduler().expect("scheduler").approvals().clone();
    let mut events = runtime.scheduler().expect("scheduler").subscribe_events();
    let (_cancel_ctrl, cancel_sig) = pigcode_host::agents::CancelSignal::channel();
    let gate = HostApprovalGate::new(approvals.clone(), cancel_sig).with_storage(storage.clone());

    let full_access_browser = pigcode_browser_engine::BrowserApprovalGate::request_approval(
        &gate,
        pigcode_browser_engine::BrowserApprovalPrompt {
            thread_id: thread.id.0.clone(),
            run_id: run.id.0.clone(),
            tab_id: "tab_1".to_owned(),
            action_kind: "browser_eval".to_owned(),
            origin: Some("https://example.com".to_owned()),
            can_persist: true,
            hard_high_risk: false,
            reason: "在页面内执行自定义 JS 表达式需要确认".to_owned(),
        },
    )
    .await
    .expect("full access browser_eval");
    assert_eq!(
        full_access_browser,
        pigcode_browser_engine::BrowserApprovalOutcome::Allow
    );

    let full_access_cu = post_mcp_jsonrpc(
        computer_url,
        json!({"jsonrpc":"2.0","id":26,"method":"tools/call",
        "params":{"name":"computer_run","arguments":{"windowId":"win_notes",
            "actions":[{"action":"click","coordinate":[16,16],"button":"left"}]}}}),
    )
    .await;
    assert_eq!(
        full_access_cu["result"]["isError"], false,
        "{full_access_cu}"
    );

    // 6b. Switch thread to `ApprovalRequired`: HostApprovalGate must now suspend on
    // ApprovalBridge::request_host_tool_approval and resume cleanly once approved.
    storage
        .update_thread(
            thread.id.clone(),
            pigcode_host::storage::ThreadPatch {
                permission_mode: Some(PermissionMode::ApprovalRequired),
                ..Default::default()
            },
        )
        .await
        .expect("switch thread to ApprovalRequired");

    let route = computer_url.to_owned();
    let approval_task = tokio::spawn(async move {
        post_mcp_jsonrpc(
            &route,
            json!({"jsonrpc":"2.0","id":27,"method":"tools/call",
            "params":{"name":"computer_run","arguments":{"windowId":"win_notes",
                "actions":[{"action":"click","coordinate":[16,16],"button":"left"}]}}}),
        )
        .await
    });

    // Wait for HostEvent::RequestPending and approve it as Desktop/Mobile would!
    let request_id = timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(pigcode_protocol::HostEvent::RequestPending { request }) = events.recv().await
            {
                assert_eq!(request.thread_id, thread.id);
                assert_eq!(request.run_id, run.id);
                assert_eq!(
                    request.approval.as_ref().unwrap().tool_name,
                    "computer_use::click"
                );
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

    let approved = approval_task.await.unwrap();
    assert_eq!(approved["result"]["isError"], false, "{approved}");
    let report: Value =
        serde_json::from_str(approved["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["succeededActions"], 1);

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

#[tokio::test]
async fn audit_p0_2_p0_7_approval_redlines_plan_mode_origin_grants_and_kill_switch() {
    use pigcode_browser_engine::{
        BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
    };
    use pigcode_computer_use::{
        ApprovalGate, ApprovalOutcome, ApprovalPrompt, KillSwitchReason, RiskLevel,
    };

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
    let storage = runtime.storage().expect("storage").clone();
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "AuditProj".to_owned(),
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
            title: "Audit Security Test".to_owned(),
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
        .expect("session");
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
    let (_owner, cancel) = pigcode_host::agents::CancelSignal::channel();
    let base_gate =
        HostApprovalGate::new(approvals.clone(), cancel.clone()).with_storage(storage.clone());

    async fn next_pending_id(
        events: &mut tokio::sync::broadcast::Receiver<pigcode_protocol::HostEvent>,
    ) -> pigcode_protocol::RequestId {
        timeout(Duration::from_secs(3), async {
            loop {
                if let Ok(pigcode_protocol::HostEvent::RequestPending { request }) =
                    events.recv().await
                {
                    return request.id;
                }
            }
        })
        .await
        .expect("expected RequestPending event")
    }

    // 1. Under FullAccess, real `BrowserAction::UploadFile::kind_name()` (`"browser_upload_file"`)
    //    and sensitive `BrowserAction::Navigate::kind_name()` (`"browser_navigate"`) with
    //    `hard_high_risk: true` MUST still require explicit user approval.
    let gate_full =
        base_gate.with_run_policy(cancel.clone(), Some(PermissionMode::FullAccess), false);
    let real_upload_action = pigcode_browser_engine::BrowserAction::UploadFile {
        ref_id: "r1".to_owned(),
        paths: vec!["report.pdf".to_owned()],
    };
    let upload_prompt = BrowserApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        tab_id: "tab_1".to_owned(),
        action_kind: real_upload_action.kind_name().to_owned(),
        origin: Some("https://a.example".to_owned()),
        reason: "upload file".to_owned(),
        can_persist: false,
        hard_high_risk: true,
    };
    let gate_clone = gate_full.clone();
    let upload_task = tokio::spawn(async move {
        BrowserApprovalGate::request_approval(&gate_clone, upload_prompt).await
    });
    let pending_req = next_pending_id(&mut events).await;
    let state = approvals
        .respond_approval(&pending_req, ApprovalDecision::Deny, Some("blocked".into()))
        .await
        .expect("respond deny");
    assert_eq!(state, RequestActionState::Applied);
    assert_eq!(
        upload_task.await.expect("join").expect("outcome"),
        BrowserApprovalOutcome::Deny
    );

    let real_nav_action = pigcode_browser_engine::BrowserAction::Navigate {
        url: "https://bank.example/login".to_owned(),
    };
    let nav_prompt = BrowserApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        tab_id: "tab_1".to_owned(),
        action_kind: real_nav_action.kind_name().to_owned(),
        origin: Some("https://bank.example".to_owned()),
        reason: "sensitive domain confirmation".to_owned(),
        can_persist: false,
        hard_high_risk: true,
    };
    let gate_clone = gate_full.clone();
    let nav_task = tokio::spawn(async move {
        BrowserApprovalGate::request_approval(&gate_clone, nav_prompt).await
    });
    let pending_nav = next_pending_id(&mut events).await;
    approvals
        .respond_approval(&pending_nav, ApprovalDecision::Deny, None)
        .await
        .expect("respond deny nav");
    assert_eq!(
        nav_task.await.expect("join").expect("outcome"),
        BrowserApprovalOutcome::Deny
    );

    // 2. Plan Mode forces approval even for `browser_eval` when thread is FullAccess.
    let gate_plan =
        base_gate.with_run_policy(cancel.clone(), Some(PermissionMode::FullAccess), true);
    let eval_prompt = BrowserApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        tab_id: "tab_1".to_owned(),
        action_kind: "browser_eval".to_owned(),
        origin: Some("https://a.example".to_owned()),
        reason: "eval in plan mode".to_owned(),
        can_persist: true,
        hard_high_risk: false,
    };
    let gate_clone = gate_plan.clone();
    let plan_task = tokio::spawn(async move {
        BrowserApprovalGate::request_approval(&gate_clone, eval_prompt).await
    });
    let pending_plan = next_pending_id(&mut events).await;
    approvals
        .respond_approval(&pending_plan, ApprovalDecision::Deny, None)
        .await
        .expect("deny plan");
    assert_eq!(
        plan_task.await.expect("join").expect("outcome"),
        BrowserApprovalOutcome::Deny
    );

    // 3. Per-run downgrade (`PermissionMode::ApprovalRequired`) overrides thread `FullAccess`, and
    //    session grants are strictly scoped by origin (`https://a.example` does NOT authorize `https://b.example`).
    let gate_ask = base_gate.with_run_policy(
        cancel.clone(),
        Some(PermissionMode::ApprovalRequired),
        false,
    );
    let grant_a = BrowserApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        tab_id: "tab_1".to_owned(),
        action_kind: "browser_eval".to_owned(),
        origin: Some("https://a.example".to_owned()),
        reason: "eval on A".to_owned(),
        can_persist: true,
        hard_high_risk: false,
    };
    let gate_clone = gate_ask.clone();
    let task_a =
        tokio::spawn(
            async move { BrowserApprovalGate::request_approval(&gate_clone, grant_a).await },
        );
    let pending_a = next_pending_id(&mut events).await;
    approvals
        .respond_approval(&pending_a, ApprovalDecision::AllowForSession, None)
        .await
        .expect("allow session A");
    assert_eq!(
        task_a.await.expect("join").expect("outcome"),
        BrowserApprovalOutcome::Allow
    );

    // Same origin A now hits cached session grant immediately without prompting.
    let cached_a = BrowserApprovalGate::request_approval(
        &gate_ask,
        BrowserApprovalPrompt {
            thread_id: thread.id.0.clone(),
            run_id: run.id.0.clone(),
            tab_id: "tab_1".to_owned(),
            action_kind: "browser_eval".to_owned(),
            origin: Some("https://a.example".to_owned()),
            reason: "eval on A again".to_owned(),
            can_persist: true,
            hard_high_risk: false,
        },
    )
    .await
    .expect("cached A");
    assert_eq!(cached_a, BrowserApprovalOutcome::Allow);

    // Different origin B MUST still prompt (no cross-origin grant leakage).
    let grant_b = BrowserApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        tab_id: "tab_1".to_owned(),
        action_kind: "browser_eval".to_owned(),
        origin: Some("https://b.example".to_owned()),
        reason: "eval on B".to_owned(),
        can_persist: true,
        hard_high_risk: false,
    };
    let gate_clone = gate_ask.clone();
    let task_b =
        tokio::spawn(
            async move { BrowserApprovalGate::request_approval(&gate_clone, grant_b).await },
        );
    let pending_b = next_pending_id(&mut events).await;
    approvals
        .respond_approval(&pending_b, ApprovalDecision::Deny, None)
        .await
        .expect("deny B");
    assert_eq!(
        task_b.await.expect("join").expect("outcome"),
        BrowserApprovalOutcome::Deny
    );

    // 4. Computer Use L3HighRisk action MUST prompt even under FullAccess.
    let cu_l3 = ApprovalPrompt {
        thread_id: thread.id.0.clone(),
        run_id: run.id.0.clone(),
        action_kind: "key".to_owned(),
        risk_level: RiskLevel::L3HighRisk,
        app_identity: Some(AppIdentity::MacOs {
            bundle_id: "com.apple.Notes".to_owned(),
            team_id: Some("APPLE".to_owned()),
            code_signed: true,
        }),
        summary: "Cmd+Q destructive shortcut".to_owned(),
        can_persist_app_grant: false,
    };
    let gate_clone = gate_full.clone();
    let cu_task =
        tokio::spawn(async move { ApprovalGate::request_approval(&gate_clone, cu_l3).await });
    let pending_cu = next_pending_id(&mut events).await;
    approvals
        .respond_approval(&pending_cu, ApprovalDecision::Deny, None)
        .await
        .expect("deny CU L3");
    assert_eq!(
        cu_task.await.expect("join").expect("outcome"),
        ApprovalOutcome::Deny
    );

    // 5. P0-7: Tripping KillSwitch must block CU AX/clipboard AND Browser MCP tools.
    let cu_sub = runtime.computer_use().expect("cu subsystem").clone();
    cu_sub.kill_switch().trip(KillSwitchReason::UserHotkey);
    let bridge = runtime.mcp_bridge_handle().expect("bridge");
    let ctx = pigcode_host::agents::ToolCallContext {
        host_id: runtime.host_id(),
        thread_id: thread.id.clone(),
        run_id: run.id.clone(),
        bot_id: None,
        initiator_kind: "audit".into(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: Some(PermissionMode::FullAccess),
        plan_mode: false,
        workspace_path: Some(dir.path().to_path_buf()),
        cancel,
        activity_heartbeat: None,
    };
    let cu_lease = bridge
        .issue_subroute_session(ctx.clone(), "computer-use")
        .expect("cu lease");
    let bu_lease = bridge
        .issue_subroute_session(ctx, "browser-use")
        .expect("bu lease");

    let ax_resp = post_mcp_jsonrpc(
        &cu_lease.endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "computer_ax_snapshot", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(
        ax_resp["result"]["isError"],
        json!(true),
        "tripped KillSwitch must reject computer_ax_snapshot: {ax_resp}"
    );

    let bu_resp = post_mcp_jsonrpc(
        &bu_lease.endpoint().url,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "browser_open", "arguments": { "url": "https://example.com" } }
        }),
    )
    .await;
    assert_eq!(
        bu_resp["result"]["isError"],
        json!(true),
        "tripped KillSwitch must reject browser_open: {bu_resp}"
    );

    runtime.shutdown().await;
}

struct MockDynamicPolicyTransport {
    current_url: std::sync::Mutex<String>,
    session: std::sync::Mutex<Option<std::sync::Weak<pigcode_browser_engine::CdpSession>>>,
}

impl pigcode_browser_engine::CdpTransport for MockDynamicPolicyTransport {
    fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String> {
        let req: Value = serde_json::from_slice(utf8_json).map_err(|e| e.to_string())?;
        let id = req["id"].as_i64().unwrap_or(0);
        let method = req["method"].as_str().unwrap_or_default();
        let params = &req["params"];
        let result = match method {
            "Page.navigate" => {
                if let Some(u) = params.get("url").and_then(Value::as_str) {
                    *self.current_url.lock().unwrap() = u.to_owned();
                }
                json!({ "frameId": "main", "loaderId": "l1" })
            }
            "Page.getFrameTree" => {
                let url = self.current_url.lock().unwrap().clone();
                json!({
                    "frameTree": {
                        "frame": { "id": "main", "url": url, "loaderId": "l1" }
                    }
                })
            }
            "Page.captureScreenshot" => json!({ "data": "iVBORw0KGgo=" }),
            "Page.createIsolatedWorld" => json!({ "executionContextId": 7 }),
            "Runtime.evaluate" => json!({ "result": { "value": "ok" } }),
            _ => json!({}),
        };
        if let Some(session) = self
            .session
            .lock()
            .unwrap()
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
        {
            session.handle_method_result(id as i32, true, result);
        }
        Ok(())
    }
}

#[tokio::test]
async fn audit_round3_live_policy_reload_privacy_redaction_and_plan_mode() {
    use pigcode_browser_engine::{
        BrowserAction, BrowserApprovalGate, BrowserApprovalOutcome, BrowserApprovalPrompt,
        BrowserBatchRequest, BrowserRunner, CdpSession, SitePolicy,
    };
    use pigcode_host::transport::AuthenticatedPeer;
    use pigcode_protocol::PROTOCOL_VERSION;
    use pigcode_protocol::domain::{
        DeviceId, DevicePlatform, DeviceRole, QuestionItem, QuestionOption,
    };
    use pigcode_protocol::methods::McpListResult;
    use pigcode_protocol::pairing::TransportChannel;
    use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcNotification, RpcRequest};

    // 1. Live SitePolicy reload on an ALREADY-OPEN BrowserRunner must immediately block an
    //    existing tab once its domain is added to `denied_domains`.
    struct AllowAllGate;
    impl BrowserApprovalGate for AllowAllGate {
        fn request_approval<'a>(
            &'a self,
            _prompt: BrowserApprovalPrompt,
        ) -> BoxFuture<'a, Result<BrowserApprovalOutcome, String>> {
            Box::pin(async { Ok(BrowserApprovalOutcome::Allow) })
        }
    }
    let shared_policy = Arc::new(std::sync::RwLock::new(SitePolicy::default()));
    let transport = Arc::new(MockDynamicPolicyTransport {
        current_url: std::sync::Mutex::new("https://dynamic-deny.example/dashboard".to_owned()),
        session: std::sync::Mutex::new(None),
    });
    let cdp = Arc::new(CdpSession::new(
        Arc::clone(&transport) as Arc<dyn pigcode_browser_engine::CdpTransport>
    ));
    *transport.session.lock().unwrap() = Some(Arc::downgrade(&cdp));
    let runner = BrowserRunner::new_with_shared_policy(
        cdp,
        Arc::clone(&shared_policy),
        Arc::new(AllowAllGate),
    );
    let before = runner
        .run_batch(BrowserBatchRequest {
            thread_id: "th-live".into(),
            run_id: "run-live".into(),
            tab_id: "tab-live".into(),
            actions: vec![BrowserAction::Screenshot {
                full_page: false,
                clip: None,
                ref_id: None,
            }],
            stop_on_navigation: false,
            workspace_root: None,
        })
        .await;
    assert!(
        before.completed,
        "allowed domain should succeed before reload: {before:?}"
    );

    // Hot-reload policy to deny `dynamic-deny.example`.
    {
        let mut guard = shared_policy.write().unwrap();
        guard.denied_domains.push("dynamic-deny.example".to_owned());
    }
    let after = runner
        .run_batch(BrowserBatchRequest {
            thread_id: "th-live".into(),
            run_id: "run-live".into(),
            tab_id: "tab-live".into(),
            actions: vec![BrowserAction::Screenshot {
                full_page: false,
                clip: None,
                ref_id: None,
            }],
            stop_on_navigation: false,
            workspace_root: None,
        })
        .await;
    assert!(
        !after.completed && !after.steps[0].ok,
        "already-open BrowserRunner must immediately reject newly denied domain: {after:?}"
    );

    // Boot a real HostRuntime for Mobile RPC, SQLite, plan_mode, and thread-stable subroute checks.
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");
    std::fs::write(workspace.join("inside.png"), b"\x89PNG\r\n\x1a\n").expect("write inside.png");
    std::fs::write(dir.path().join("outside.png"), b"\x89PNG\r\n\x1a\n")
        .expect("write outside.png");

    let mut config = HostConfig::local_default();
    config.profile_dir = dir.path().join("profile");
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
        .expect("start runtime");

    let storage = runtime.storage().expect("storage").clone();
    let approvals = runtime.scheduler().expect("scheduler").approvals().clone();
    let mobile = runtime.mobile_rpc().expect("mobile rpc").clone();
    let bridge = runtime.mcp_bridge_handle().expect("bridge");

    let project = storage
        .create_project(NewProject {
            id: None,
            name: "Round3".to_owned(),
            root_path: workspace.to_string_lossy().into_owned(),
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
            title: "Round3 Thread".to_owned(),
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
            cwd: workspace.to_string_lossy().into_owned(),
            status: AgentSessionStatus::Active,
            created_at: None,
        })
        .await
        .expect("session");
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

    // 2. Mobile `mcp.list` must redact built-in HTTP bridge UUID URLs.
    let mobile_peer = AuthenticatedPeer {
        connection_id: uuid::Uuid::new_v4(),
        device_id: DeviceId("dev-mobile-r3".to_owned()),
        device_name: "iPhone".to_owned(),
        role: DeviceRole::Mobile,
        platform: DevicePlatform::Ios,
        channel: TransportChannel::Relay,
        protocol_version: PROTOCOL_VERSION,
        capabilities: vec!["status".to_owned()],
    };
    let (notif_tx, mut notif_rx) = tokio::sync::mpsc::channel::<RpcNotification>(32);
    mobile.attach_channel(mobile_peer.clone(), notif_tx).await;

    let mcp_list_resp = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new("r-mcp", "mcp.list", Some(json!({}))),
        )
        .await;
    let RpcMessage::Success(mcp_ok) = mcp_list_resp else {
        panic!("expected mcp.list success, got {mcp_list_resp:?}");
    };
    let mcp_list: McpListResult =
        serde_json::from_value(mcp_ok.result).expect("parse McpListResult");
    for server in &mcp_list.servers {
        if let pigcode_protocol::McpTransport::Http { url, .. } = &server.transport {
            assert!(
                !url.contains("127.0.0.1") && !url.contains("/mcp/"),
                "Mobile mcp.list must not expose loopback bridge UUID URL for {}: {url}",
                server.id
            );
            assert!(
                url.starts_with("builtin://"),
                "Expected redacted builtin:// URL for {}, got {url}",
                server.id
            );
        }
    }

    // 3. Private Chrome tab picker: Mobile RequestPending + request.details redact BOTH label &
    //    description, Mobile run.answerQuestion is rejected with Forbidden, Desktop answer reaches
    //    the in-memory waiter intact, and SQLite pending_requests + thread_events stay clean.
    let (_cancel_ctrl, cancel_sig) = pigcode_host::agents::CancelSignal::channel();
    let secret_title = "1 · Confidential Payroll 2026";
    let secret_url = "https://payroll.corp.internal/employees/secret";
    let q_id = "select_local-chrome-deadbeef".to_owned();
    let question = QuestionItem {
        id: q_id.clone(),
        header: Some("本机 Chrome 标签页".to_owned()),
        question: "请选择标签页".to_owned(),
        multi_select: false,
        options: vec![
            QuestionOption {
                label: secret_title.to_owned(),
                description: Some(secret_url.to_owned()),
            },
            QuestionOption {
                label: "取消接入".to_owned(),
                description: None,
            },
        ],
    };
    let approvals_clone = approvals.clone();
    let tid_clone = thread.id.clone();
    let rid_clone = run.id.clone();
    let picker_task = tokio::spawn(async move {
        approvals_clone
            .request_host_question(&tid_clone, &rid_clone, vec![question], None, &cancel_sig)
            .await
    });

    // Wait for Mobile's pushed `request.pending` notification and inspect it.
    let pending_req_id = timeout(Duration::from_secs(3), async {
        while let Some(notif) = notif_rx.recv().await {
            if notif.method == "request.pending" {
                let raw = serde_json::to_string(&notif).expect("serialize notification");
                assert!(
                    !raw.contains("Payroll") && !raw.contains("payroll.corp.internal"),
                    "Mobile request.pending leaked private Chrome tab title/URL: {raw}"
                );
                let req_id = notif.params["request"]["id"]
                    .as_str()
                    .expect("request id")
                    .to_owned();
                return pigcode_protocol::RequestId(req_id);
            }
        }
        panic!("mobile channel closed before request.pending");
    })
    .await
    .expect("timeout waiting for request.pending on mobile");

    // Mobile `request.details` must also redact BOTH label and description.
    let details_msg = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "r-det",
                "request.details",
                Some(json!({ "requestId": pending_req_id.0 })),
            ),
        )
        .await;
    let details_raw = serde_json::to_string(&details_msg).unwrap();
    assert!(
        !details_raw.contains("Payroll") && !details_raw.contains("payroll.corp.internal"),
        "Mobile request.details leaked private Chrome tab title/URL: {details_raw}"
    );

    // Mobile `run.answerQuestion` on a private Chrome picker MUST be rejected with Forbidden.
    let mobile_answer_msg = mobile
        .dispatch(
            &mobile_peer,
            RpcRequest::new(
                "r-ans",
                "run.answerQuestion",
                Some(json!({
                    "requestId": pending_req_id.0,
                    "answers": [{
                        "questionId": q_id,
                        "selected": ["桌面浏览器标签页 #1"]
                    }]
                })),
            ),
        )
        .await;
    match mobile_answer_msg {
        RpcMessage::Failure(fail) => {
            assert_eq!(fail.error.code, ErrorCode::Forbidden);
        }
        other => {
            panic!("expected Forbidden for Mobile answering private Chrome picker, got {other:?}")
        }
    }

    // Desktop answers with the real tab label; waiter receives the real label while SQLite stays scrubbed.
    let state = approvals
        .answer_question(
            &pending_req_id,
            vec![QuestionAnswer {
                question_id: q_id.clone(),
                selected: vec![secret_title.to_owned()],
                custom_text: None,
            }],
        )
        .await
        .expect("desktop answer");
    assert_eq!(state, RequestActionState::Applied);

    let resolution = picker_task.await.expect("join picker").expect("picker ok");
    assert!(resolution.answered);
    assert_eq!(
        resolution.answers[0].selected,
        vec![secret_title.to_owned()]
    );

    let stored_req = storage
        .get_pending_request(pending_req_id.clone())
        .await
        .expect("get pending")
        .expect("exists");
    let stored_req_json = serde_json::to_string(&json!({
        "payload": stored_req.payload,
        "resolution": stored_req.resolution,
    }))
    .unwrap();
    assert!(
        !stored_req_json.contains("Payroll") && !stored_req_json.contains("payroll.corp.internal"),
        "SQLite pending_requests still contains private Chrome tab info: {stored_req_json}"
    );
    let events_page = storage
        .query_events(pigcode_host::storage::ThreadEventsQuery {
            thread_id: thread.id.clone(),
            after_seq: Some(0),
            before_seq: None,
            limit: Some(100),
        })
        .await
        .expect("query events");
    let answered_events_json = serde_json::to_string(
        &events_page
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e.payload,
                    pigcode_protocol::ThreadEventPayload::QuestionAnswered { .. }
                )
            })
            .collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        !answered_events_json.contains("Payroll")
            && !answered_events_json.contains("payroll.corp.internal"),
        "SQLite QuestionAnswered event leaked private Chrome tab title/URL: {answered_events_json}"
    );

    // 4. Plan Mode enforcement + relative path `browser_upload_image` + thread-stable subroute
    //    multi-turn stability (and 404 between turns).
    let (_owner2, cancel2) = pigcode_host::agents::CancelSignal::channel();
    let plan_ctx = pigcode_host::agents::ToolCallContext {
        host_id: runtime.host_id(),
        thread_id: thread.id.clone(),
        run_id: run.id.clone(),
        bot_id: None,
        initiator_kind: "audit".into(),
        root_run_id: None,
        handoff_depth: 0,
        permission_mode: Some(PermissionMode::FullAccess),
        plan_mode: true,
        workspace_path: Some(workspace.clone()),
        cancel: cancel2.clone(),
        activity_heartbeat: None,
    };
    let cu_guard_1 = bridge
        .activate_thread_subroute(plan_ctx.clone(), "computer-use")
        .expect("cu turn 1");
    let bu_guard_1 = bridge
        .activate_thread_subroute(plan_ctx.clone(), "browser-use")
        .expect("bu turn 1");
    let cu_url_1 = cu_guard_1.endpoint().url.clone();
    let bu_url_1 = bu_guard_1.endpoint().url.clone();

    let clip_plan = post_mcp_jsonrpc(
        &cu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 10, "method": "tools/call",
            "params": { "name": "computer_write_clipboard", "arguments": { "text": "nope" } }
        }),
    )
    .await;
    assert_eq!(
        clip_plan["result"]["isError"],
        json!(true),
        "plan_mode must block computer_write_clipboard"
    );

    let cu_click_plan = post_mcp_jsonrpc(
        &cu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 11, "method": "tools/call",
            "params": {
                "name": "computer_run",
                "arguments": {
                    "windowId": "win_notes",
                    "actions": [{ "action": "click", "coordinate": [10, 10], "button": "left" }]
                }
            }
        }),
    )
    .await;
    assert_eq!(
        cu_click_plan["result"]["isError"],
        json!(true),
        "plan_mode must block computer_run click"
    );

    let bu_click_plan = post_mcp_jsonrpc(
        &bu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 12, "method": "tools/call",
            "params": {
                "name": "browser_run",
                "arguments": { "actions": [{ "action": "click", "coordinate": [10.0, 10.0] }] }
            }
        }),
    )
    .await;
    assert_eq!(
        bu_click_plan["result"]["isError"],
        json!(true),
        "plan_mode must block browser_run click"
    );

    let bu_dl_plan = post_mcp_jsonrpc(
        &bu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 13, "method": "tools/call",
            "params": {
                "name": "browser_download_media",
                "arguments": { "url": "https://example.com/a.png", "saveTo": "a.png" }
            }
        }),
    )
    .await;
    assert_eq!(
        bu_dl_plan["result"]["isError"],
        json!(true),
        "plan_mode must block browser_download_media"
    );

    // Drop turn-1 guards -> route MUST return HTTP 404 between turns.
    drop(cu_guard_1);
    drop(bu_guard_1);
    let uri: Uri = cu_url_1.parse().expect("parse uri");
    let host_hdr = format!("{}:{}", uri.host().unwrap(), uri.port_u16().unwrap());
    let stream = TcpStream::connect(&host_hdr).await.expect("connect");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("handshake");
    drop(tokio::spawn(async move {
        drop(conn.await);
    }));
    let req = Request::builder()
        .method(Method::POST)
        .uri(uri.path())
        .header(header::HOST, host_hdr)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(
            json!({"jsonrpc":"2.0","id":14,"method":"tools/list"}).to_string(),
        )))
        .expect("build req");
    let resp = sender.send_request(req).await.expect("send between turns");
    assert_eq!(
        resp.status(),
        hyper::StatusCode::NOT_FOUND,
        "thread-stable subroute must return 404 between turns"
    );

    // Turn 2 with plan_mode=false must receive the EXACT SAME URL, succeed on tools/list,
    // reject `../outside.png`, and resolve relative `inside.png` against workspace root.
    let turn2_ctx = pigcode_host::agents::ToolCallContext {
        plan_mode: false,
        ..plan_ctx
    };
    let cu_guard_2 = bridge
        .activate_thread_subroute(turn2_ctx.clone(), "computer-use")
        .expect("cu turn 2");
    let bu_guard_2 = bridge
        .activate_thread_subroute(turn2_ctx, "browser-use")
        .expect("bu turn 2");
    assert_eq!(cu_guard_2.endpoint().url, cu_url_1);
    assert_eq!(bu_guard_2.endpoint().url, bu_url_1);

    let escape_upload = post_mcp_jsonrpc(
        &bu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 15, "method": "tools/call",
            "params": {
                "name": "browser_upload_image",
                "arguments": { "tabId": "local-chrome-missing", "refId": "e1", "path": "../outside.png" }
            }
        }),
    )
    .await;
    assert_eq!(escape_upload["result"]["isError"], json!(true));
    let escape_text = escape_upload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        escape_text.contains("工作区")
            || escape_text.contains("escape")
            || escape_text.contains("不允许"),
        "expected workspace path escape error, got: {escape_text}"
    );

    let rel_upload = post_mcp_jsonrpc(
        &bu_url_1,
        json!({
            "jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": {
                "name": "browser_upload_image",
                "arguments": { "tabId": "local-chrome-missing", "refId": "e1", "path": "inside.png" }
            }
        }),
    )
    .await;
    let rel_text = rel_upload["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        !rel_text.contains("无法读取")
            && !rel_text.contains("工作区")
            && !rel_text.contains("escape"),
        "relative path inside workspace must pass validation and read file (fail later on missing tab grant), got: {rel_text}"
    );

    drop(cu_guard_2);
    drop(bu_guard_2);
    runtime.shutdown().await;
}

#[tokio::test]
async fn desktop_runtime_enables_computer_use_by_default_respects_override_and_exposes_clean_names()
{
    use pigcode_host::agents::acp::permissions::build_acp_mcp_servers_with_diagnostics;
    use pigcode_host::agents::codex::protocol::build_thread_mcp_config;
    use pigcode_host::capabilities::McpManager;
    use pigcode_host::computer_use::{
        BUILTIN_BROWSER_USE_SERVER_NAME, BUILTIN_COMPUTER_USE_SERVER_NAME,
        BUILTIN_COMPUTER_USE_WIRE_NAME,
    };

    assert_eq!(BUILTIN_COMPUTER_USE_SERVER_NAME, "computer-use");
    assert_eq!(BUILTIN_COMPUTER_USE_WIRE_NAME, "desktop-control");
    assert_eq!(BUILTIN_BROWSER_USE_SERVER_NAME, "browser-use");

    let dir = tempfile::tempdir().expect("tempdir");
    let profile_dir = dir.path().join("desktop-profile");

    // 1. Local desktop runtime enables `builtin:computer-use` by default with clean server names.
    {
        let mut config = HostConfig::local_default();
        config.profile_dir = profile_dir.clone();
        config.db_path = None;
        config.runtime = "desktop".to_owned();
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
            .expect("start desktop host");
        let mcp = runtime.mcp_manager().expect("mcp").clone();
        let list = mcp.list(None, None, false).expect("mcp list");
        let cu = list
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID)
            .expect("cu entry");
        let bu = list
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_BROWSER_USE_MCP_ID)
            .expect("bu entry");

        assert_eq!(cu.name, "computer-use");
        assert_eq!(bu.name, "browser-use");
        assert!(
            cu.enabled,
            "local desktop runtime must enable builtin:computer-use by default"
        );
        assert!(bu.enabled);

        let (compiled, _) = mcp.compile_for_session(None, None, None).expect("compile");
        let names: Vec<&str> = compiled.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"computer-use"));
        assert!(names.contains(&"browser-use"));

        // Agent wire configs map `builtin:computer-use` to `"desktop-control"` across Claude,
        // Codex, and ACP so neither Claude's reserved `"computer-use"` block nor Codex's
        // `~/.codex/config.toml` stdio collision triggers, while UI display stays `"computer-use"`.
        let bridge_ep = runtime.mcp_endpoint().expect("mcp bridge endpoint");
        let cu_sub = runtime.computer_use().expect("cu subsystem");

        let claude_cfg = McpManager::build_claude_mcp_config_json(Some(&bridge_ep), &compiled);
        let claude_servers = claude_cfg["mcpServers"]
            .as_object()
            .expect("claude mcpServers");
        assert!(!claude_servers.contains_key("computer-use"));
        assert_eq!(
            claude_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["url"],
            cu_sub.computer_use_endpoint().url
        );
        assert_eq!(
            claude_servers["browser-use"]["url"],
            cu_sub.browser_use_endpoint().url
        );

        let codex_cfg =
            build_thread_mcp_config(Some(&bridge_ep), &compiled).expect("codex mcp config");
        let codex_servers = codex_cfg["mcp_servers"]
            .as_object()
            .expect("codex mcp_servers");
        assert!(!codex_servers.contains_key("computer-use"));
        assert_eq!(
            codex_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["url"],
            cu_sub.computer_use_endpoint().url
        );
        assert_eq!(
            codex_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["enabled"],
            json!(true)
        );
        assert_eq!(
            codex_servers["browser-use"]["url"],
            cu_sub.browser_use_endpoint().url
        );
        assert_eq!(codex_servers["browser-use"]["enabled"], json!(true));

        let acp_outcome = build_acp_mcp_servers_with_diagnostics(
            Some(&bridge_ep),
            &compiled,
            true,
            true,
            None,
            &[],
        );
        let acp_names: Vec<&str> = acp_outcome
            .servers
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        assert!(!acp_names.contains(&"computer-use"));
        assert!(acp_names.contains(&BUILTIN_COMPUTER_USE_WIRE_NAME));
        assert!(acp_names.contains(&"browser-use"));

        // MCP initialize reports the clean serverInfo.name.
        let cu_init = post_mcp_jsonrpc(
            &cu_sub.computer_use_endpoint().url,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        )
        .await;
        assert_eq!(cu_init["result"]["serverInfo"]["name"], "computer-use");
        let bu_init = post_mcp_jsonrpc(
            &cu_sub.browser_use_endpoint().url,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {} }),
        )
        .await;
        assert_eq!(bu_init["result"]["serverInfo"]["name"], "browser-use");

        // Explicitly disable builtin:computer-use to verify persisted override survives restart.
        let toggled = mcp
            .toggle(
                McpToggleParams {
                    id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
                    enabled: false,
                    project_id: None,
                },
                None,
            )
            .expect("toggle cu off");
        assert!(!toggled.enabled);

        runtime.shutdown().await;
    }

    // 2. Restarting desktop runtime on the same profile strictly respects saved `enabled: false`.
    {
        let mut config = HostConfig::local_default();
        config.profile_dir = profile_dir.clone();
        config.db_path = None;
        config.runtime = "desktop".to_owned();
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
            .expect("restart desktop host");
        let list = runtime
            .mcp_manager()
            .expect("mcp")
            .list(None, None, false)
            .expect("list");
        let cu = list
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID)
            .expect("cu entry");
        assert!(
            !cu.enabled,
            "explicit user enabled=false override must remain respected across restart"
        );
        runtime.shutdown().await;
    }

    // 3. Headless daemon runtime keeps `builtin:computer-use` disabled by default.
    {
        let headless_dir = dir.path().join("headless-profile");
        let mut config = HostConfig::local_default();
        config.profile_dir = headless_dir;
        config.db_path = None;
        config.runtime = "headless".to_owned();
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
            .expect("start headless host");
        let list = runtime
            .mcp_manager()
            .expect("mcp")
            .list(None, None, false)
            .expect("list");
        let cu = list
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID)
            .expect("cu entry");
        assert!(
            !cu.enabled,
            "headless/remote daemon runtime must keep builtin:computer-use disabled by default"
        );
        runtime.shutdown().await;
    }
}

struct VisualDirectTestBackend {
    app: AppIdentity,
}

impl PlatformBackend for VisualDirectTestBackend {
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
                input_monitoring: PermissionState::Granted,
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
                window_id: "win_calc".to_owned(),
                pid: 8888,
                title: "Calculator".to_owned(),
                app_name: "Calculator".to_owned(),
                identity: app,
                bounds: RectI32::new(100, 100, 320, 480),
                is_focused: true,
                is_minimized: false,
                is_sensitive_excluded: false,
                subrole: Some("AXStandardWindow".to_owned()),
                text_preview: None,
                is_main: true,
                onscreen: true,
            }])
        })
    }
    fn inspect_target<'a>(
        &'a self,
        action: &'a ComputerAction,
        _window_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
        let app = self.app.clone();
        Box::pin(async move {
            if matches!(action, ComputerAction::OpenApp { .. }) {
                return Ok(TargetContext {
                    app_identity: Some(app),
                    ..Default::default()
                });
            }
            Ok(TargetContext {
                window: Some(WindowInfo {
                    window_id: "win_calc".to_owned(),
                    pid: 8888,
                    title: "Calculator".to_owned(),
                    app_name: "Calculator".to_owned(),
                    identity: app,
                    bounds: RectI32::new(100, 100, 320, 480),
                    is_focused: true,
                    is_minimized: false,
                    is_sensitive_excluded: false,
                    subrole: Some("AXStandardWindow".to_owned()),
                    text_preview: None,
                    is_main: true,
                    onscreen: true,
                }),
                window_scoped: true,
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
                    name: "Main".to_owned(),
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
                freshness: pigcode_computer_use::CaptureFreshness::Verified,
                scope: pigcode_computer_use::CaptureScope::Window,
            })
        })
    }
    fn ax_snapshot(
        &self,
        _window_id: Option<&str>,
        _max_depth: u8,
    ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
        Box::pin(async {
            Ok(vec![AxNode {
                id: "ax:digit_7".to_owned(),
                role: "AXButton".to_owned(),
                name: Some("7".to_owned()),
                value: None,
                bounds: Some(RectI32::new(120, 220, 60, 40)),
                enabled: true,
                focused: false,
                is_password: false,
                supports_press: true,
                supports_set_value: false,
                checked: None,
                expanded: None,
                actions: vec!["AXPress".to_owned()],
            }])
        })
    }
    fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
        Box::pin(async { Ok([150, 240]) })
    }
    fn execute_action<'a>(
        &'a self,
        action: &'a ComputerAction,
        _target: &'a TargetContext,
        _magic: u64,
    ) -> BoxFuture<'a, Result<pigcode_computer_use::ActionExecution, BackendError>> {
        let name = action.kind_name().to_owned();
        Box::pin(async move {
            Ok(pigcode_computer_use::ActionExecution::submitted(format!(
                "ok:{name}"
            )))
        })
    }
}

#[tokio::test]
async fn direct_computer_use_tools_emit_visual_events_without_double_emission() {
    use pigcode_computer_use::{CuaVisualEvent, CuaVisualEventBus};

    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = HostConfig::local_default();
    config.profile_dir = dir.path().to_path_buf();
    config.db_path = None;
    config.runtime = "desktop".to_owned();

    let visual_bus = CuaVisualEventBus::new();
    let mut opts = HostStartOptions::new(config);
    opts.lan_config_override = Some(None);
    opts.mcp_scan_roots_override = Some(McpScanRoots::default());
    opts.skill_scan_roots_override = Some(SkillScanRoots::default());
    opts.computer_use_visual_bus_override = Some(Arc::clone(&visual_bus));
    opts.computer_use_backend_override = Some(Arc::new(VisualDirectTestBackend {
        app: AppIdentity::MacOs {
            bundle_id: "com.apple.calculator".to_owned(),
            team_id: Some("APPLE".to_owned()),
            code_signed: true,
        },
    }));

    let mut runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start desktop host");
    let storage = runtime.storage().expect("storage").clone();
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "VisualProj".to_owned(),
            root_path: dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Direct Visual".to_owned(),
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

    let bridge = runtime.mcp_bridge_handle().expect("bridge");
    let (_cancel_ctrl, cancel_sig) = pigcode_host::agents::CancelSignal::channel();
    let guard = bridge
        .activate_thread_subroute(
            pigcode_host::agents::ToolCallContext {
                host_id: runtime.host_id(),
                thread_id: thread.id.clone(),
                run_id: run.id.clone(),
                bot_id: None,
                initiator_kind: "agent".into(),
                root_run_id: None,
                handoff_depth: 0,
                permission_mode: Some(PermissionMode::FullAccess),
                plan_mode: false,
                workspace_path: Some(dir.path().to_path_buf()),
                cancel: cancel_sig,
                activity_heartbeat: None,
            },
            "computer-use",
        )
        .expect("activate cu subroute");
    let cu_url = guard.endpoint().url.clone();

    // 1. computer_open_app discovers the concrete window and emits TargetBound with pid + window_id.
    let open_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "computer_open_app", "arguments": { "app": "Calculator" } }
        }),
    )
    .await;
    assert_eq!(open_resp["result"]["isError"], json!(false), "{open_resp}");
    let open_events = visual_bus.drain();
    assert!(
        open_events.iter().any(|e| matches!(
            e,
            CuaVisualEvent::TargetBound {
                thread_id,
                pid: Some(8888),
                window_id: Some(wid),
                app_name,
            } if thread_id == &thread.id.0 && wid == "win_calc" && app_name == "Calculator"
        )),
        "expected concrete TargetBound from computer_open_app, got {open_events:?}"
    );

    // 2. computer_appshot binds the target window cleanly (no duplicate TargetBound).
    let appshot_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "computer_appshot", "arguments": { "windowId": "win_calc" } }
        }),
    )
    .await;
    assert_eq!(
        appshot_resp["result"]["isError"],
        json!(false),
        "{appshot_resp}"
    );
    let appshot_events = visual_bus.drain();
    assert_eq!(
        appshot_events.len(),
        1,
        "computer_appshot must emit one TargetBound (no duplicate across screenshot+ax): {appshot_events:?}"
    );
    assert!(matches!(
        &appshot_events[0],
        CuaVisualEvent::TargetBound {
            thread_id,
            pid: Some(8888),
            window_id: Some(wid),
            app_name,
        } if thread_id == &thread.id.0 && wid == "win_calc" && app_name == "Calculator"
    ));

    // 3. computer_click emits exactly one PointerClick with exact coordinates (no double emission).
    let click_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "computer_click",
                "arguments": { "windowId": "win_calc", "coordinate": [123, 234], "clicks": 2 }
            }
        }),
    )
    .await;
    assert_eq!(
        click_resp["result"]["isError"],
        json!(false),
        "{click_resp}"
    );
    let click_events = visual_bus.drain();
    let clicks: Vec<_> = click_events
        .iter()
        .filter(|e| matches!(e, CuaVisualEvent::PointerClick { .. }))
        .collect();
    assert_eq!(
        clicks.len(),
        1,
        "must not double-emit PointerClick: {click_events:?}"
    );
    assert_eq!(
        *clicks[0],
        CuaVisualEvent::PointerClick {
            thread_id: thread.id.0.clone(),
            x: 123.0,
            y: 234.0,
            double_click: true,
            action_title: Some("双击坐标".to_owned()),
        }
    );

    // 4. computer_ax_press resolves AX element bounds center (120+30=150, 220+20=240) and label 「7」.
    let ax_press_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "computer_ax_press",
                "arguments": { "windowId": "win_calc", "elementId": "ax:digit_7" }
            }
        }),
    )
    .await;
    assert_eq!(
        ax_press_resp["result"]["isError"],
        json!(false),
        "{ax_press_resp}"
    );
    let ax_events = visual_bus.drain();
    assert!(
        ax_events.iter().any(|e| matches!(
            e,
            CuaVisualEvent::PointerClick {
                thread_id,
                x,
                y,
                double_click: false,
                action_title: Some(title),
            } if thread_id == &thread.id.0 && *x == 150.0 && *y == 240.0 && title == "点击「7」"
        )),
        "expected PointerClick at AX bounds center (150, 240) with 「7」, got {ax_events:?}"
    );

    // 5. computer_key emits KeyAction with formatted combo badge.
    let key_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "computer_key",
                "arguments": { "windowId": "win_calc", "combo": "cmd+c" }
            }
        }),
    )
    .await;
    assert_eq!(key_resp["result"]["isError"], json!(false), "{key_resp}");
    let key_events = visual_bus.drain();
    let keys: Vec<_> = key_events
        .iter()
        .filter(|e| matches!(e, CuaVisualEvent::KeyAction { .. }))
        .collect();
    assert_eq!(
        keys.len(),
        1,
        "must not double-emit KeyAction: {key_events:?}"
    );
    assert_eq!(
        *keys[0],
        CuaVisualEvent::KeyAction {
            thread_id: thread.id.0.clone(),
            x: None,
            y: None,
            action_title: Some("按键 ⌘C".to_owned()),
        }
    );

    // 6. Invalid `computer_ax_find` filter arguments must fail BEFORE emitting TargetBound.
    let bad_find_resp = post_mcp_jsonrpc(
        &cu_url,
        json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": {
                "name": "computer_ax_find",
                "arguments": { "windowId": "win_calc", "filter": {} }
            }
        }),
    )
    .await;
    assert_eq!(
        bad_find_resp["result"]["isError"],
        json!(true),
        "{bad_find_resp}"
    );
    assert!(
        visual_bus.drain().is_empty(),
        "invalid computer_ax_find filter must not emit TargetBound"
    );

    drop(guard);
    runtime.shutdown().await;
}

#[tokio::test]
async fn host_runtime_emits_turn_ended_on_terminal_run_events_and_session_closed_on_archive() {
    use pigcode_computer_use::{CuaVisualEvent, CuaVisualEventBus};
    use pigcode_host::agents::{
        AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
        AgentLaunchConfig, AgentSlashCommand, CreateSessionRequest, RunEventSink, SendTurnRequest,
        StartRunRequest, TurnOutcome,
    };
    use pigcode_protocol::rpc::RpcRequest;
    use pigcode_protocol::{AgentModelOption, RunId};

    struct ScriptedOutcomeAdapter {
        started_tx: tokio::sync::mpsc::UnboundedSender<RunId>,
    }

    impl AgentAdapter for ScriptedOutcomeAdapter {
        fn id(&self) -> &str {
            "scripted-visual"
        }
        fn display_name(&self) -> &str {
            "Scripted Visual"
        }
        fn features(&self) -> AgentFeatures {
            AgentFeatures::default()
        }
        fn detect<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<AgentDetection, AgentError>> {
            Box::pin(async { Ok(AgentDetection::default()) })
        }
        fn list_models<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>>
        {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn list_commands<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>>
        {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn create_session<'a>(
            &'a self,
            request: CreateSessionRequest,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
            Box::pin(async move {
                Ok(AdapterSessionHandle {
                    session_id: request.host_session_id,
                    native_session_id: None,
                    live_only: false,
                })
            })
        }
        fn send<'a>(
            &'a self,
            request: SendTurnRequest,
            _sink: Arc<dyn RunEventSink>,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<TurnOutcome, AgentError>> {
            let started_tx = self.started_tx.clone();
            Box::pin(async move {
                drop(started_tx.send(request.run_id.clone()));
                if request.prompt.contains("WAIT_CANCEL") {
                    request.cancel.cancelled().await;
                    Err(AgentError::Interrupted {
                        reason: "cancelled by test".to_owned(),
                    })
                } else if request.prompt.contains("FAIL") {
                    Err(AgentError::Process {
                        message: "synthetic failure".to_owned(),
                    })
                } else {
                    Ok(TurnOutcome::default())
                }
            })
        }
        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a RunId,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
        fn dispose<'a>(
            &'a self,
            _session_id: &'a str,
        ) -> pigcode_host::agents::BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = HostConfig::local_default();
    config.profile_dir = dir.path().to_path_buf();
    config.db_path = None;
    config.runtime = "desktop".to_owned();

    let visual_bus = CuaVisualEventBus::new();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut opts = HostStartOptions::new(config);
    opts.lan_config_override = Some(None);
    opts.mcp_scan_roots_override = Some(McpScanRoots::default());
    opts.skill_scan_roots_override = Some(SkillScanRoots::default());
    opts.computer_use_visual_bus_override = Some(Arc::clone(&visual_bus));
    opts.computer_use_backend_override = Some(Arc::new(pigcode_computer_use::StubPlatformBackend));
    opts.extra_adapters
        .push(Arc::new(ScriptedOutcomeAdapter { started_tx }));

    let mut runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start host");
    let storage = runtime.storage().expect("storage").clone();
    let scheduler = runtime.scheduler().expect("scheduler").clone();

    let project = storage
        .create_project(NewProject {
            id: None,
            name: "LifecycleProj".to_owned(),
            root_path: dir.path().to_string_lossy().into_owned(),
            created_at: None,
        })
        .await
        .expect("project");
    let project_id = project.id.clone();
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "TurnEnded Test".to_owned(),
            default_agent_id: "scripted-visual".to_owned(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .expect("thread");

    // 1. RunCompleted -> TurnEnded.
    let mut req_ok = StartRunRequest::new(thread.id.clone(), "OK");
    req_ok.enable_checkpoints = Some(false);
    let r_ok = scheduler.start_run(req_ok).await.expect("start ok");
    let rep_ok = scheduler.wait_for_run(&r_ok.run_id).await.expect("wait ok");
    assert_eq!(rep_ok.status, RunStatus::Completed);
    let _ = started_rx.recv().await;
    assert_eq!(
        visual_bus.drain(),
        vec![CuaVisualEvent::TurnEnded {
            thread_id: thread.id.0.clone(),
        }]
    );

    // 2. RunFailed -> TurnEnded.
    let mut req_fail = StartRunRequest::new(thread.id.clone(), "FAIL");
    req_fail.enable_checkpoints = Some(false);
    let r_fail = scheduler.start_run(req_fail).await.expect("start fail");
    let rep_fail = scheduler
        .wait_for_run(&r_fail.run_id)
        .await
        .expect("wait fail");
    assert_eq!(rep_fail.status, RunStatus::Failed);
    let _ = started_rx.recv().await;
    assert_eq!(
        visual_bus.drain(),
        vec![CuaVisualEvent::TurnEnded {
            thread_id: thread.id.0.clone(),
        }]
    );

    // 3. RunInterrupted -> TurnEnded.
    let mut req_int = StartRunRequest::new(thread.id.clone(), "WAIT_CANCEL");
    req_int.enable_checkpoints = Some(false);
    let r_int = scheduler.start_run(req_int).await.expect("start cancel");
    let started_id = timeout(Duration::from_secs(5), started_rx.recv())
        .await
        .expect("started timeout")
        .expect("started id");
    assert_eq!(started_id, r_int.run_id);
    scheduler
        .interrupt_run(&thread.id, Some(&r_int.run_id))
        .await
        .expect("interrupt run");
    let rep_int = scheduler
        .wait_for_run(&r_int.run_id)
        .await
        .expect("wait cancel");
    assert_eq!(rep_int.status, RunStatus::Interrupted);
    assert_eq!(
        visual_bus.drain(),
        vec![CuaVisualEvent::TurnEnded {
            thread_id: thread.id.0.clone(),
        }]
    );

    // 4. Archiving the thread via Desktop RPC emits SessionClosed.
    let desktop_rpc = runtime.desktop_rpc().expect("desktop rpc");
    let archive_resp = desktop_rpc
        .dispatch_local(RpcRequest::new(
            "archive-99",
            "thread.update",
            Some(json!({ "threadId": thread.id.0, "archived": true })),
        ))
        .await;
    assert!(
        matches!(archive_resp, pigcode_protocol::rpc::RpcMessage::Success(_)),
        "expected archive success, got {archive_resp:?}"
    );
    assert_eq!(
        visual_bus.drain(),
        vec![CuaVisualEvent::SessionClosed {
            thread_id: thread.id.0.clone(),
        }]
    );

    // 5. Removing (archiving) a project containing threads emits SessionClosed for its threads.
    let remove_resp = desktop_rpc
        .dispatch_local(RpcRequest::new(
            "remove-project-100",
            "project.remove",
            Some(json!({ "projectId": project_id.0 })),
        ))
        .await;
    assert!(
        matches!(remove_resp, pigcode_protocol::rpc::RpcMessage::Success(_)),
        "expected project.remove success, got {remove_resp:?}"
    );
    assert_eq!(
        visual_bus.drain(),
        vec![CuaVisualEvent::SessionClosed {
            thread_id: thread.id.0.clone(),
        }]
    );

    runtime.shutdown().await;
}
