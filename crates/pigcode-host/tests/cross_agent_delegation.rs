//! End-to-end integration tests for Pigcode's cross-agent subagent delegation subsystem:
//! - MCP 5-tool Streamable HTTP subroutes (`delegation`, `delegation-codex`, `delegation-direct`)
//!   with `_meta: { "anthropic/alwaysLoad": true }` and Codex dual-server splitting
//! - Async delegation, cohort-batched parent wakeup, idempotent `client_request_id`, and
//!   bounded `wait` timeout upgrading `completion_wake` to `always`
//! - Permission & `plan_mode` monotonicity, hard nesting depth cap, human-only approval boundary,
//!   child `Question` routing, parent Stop cascade cancel, concurrency deadlock immunity, and
//!   isolated Git worktree creation + Base Drift detection
//! - Strictly additive `delegated_tasks` table preserving `PRAGMA user_version = 1`

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use hyper::Method;
use pigcode_host::agents::delegation::{
    DELEGATION_SUBROUTE_ALL, DELEGATION_SUBROUTE_CODEX_DIRECT, DELEGATION_SUBROUTE_CODEX_MAIN,
    DelegationMcpHandler, DelegationMcpMode, DelegationSubsystem, RegistryFallbackResolver,
};
use pigcode_host::agents::{
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentRegistry, AgentSlashCommand, ApprovalRequest, BoxFuture, CancelSignal,
    CreateSessionRequest, McpBridge, McpSubrouteHandler, QuestionRequest, RunEventSink,
    RunScheduler, SchedulerConfig, SendTurnRequest, ToolCallContext, TurnOutcome,
};
use pigcode_host::git::{CheckpointEngine, GitCli, GitExecOptions};
use pigcode_host::storage::{
    CURRENT_SCHEMA_VERSION, NewProject, NewThread, StorageHandle, ThreadEventsQuery,
};
use pigcode_protocol::{
    AgentModelOption, ApprovalPayload, DelegatedTaskStatus, HostId, PermissionMode,
    QuestionAnswer, QuestionItem, QuestionOption, RunId, ThreadEventPayload, ThreadId,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::timeout;

#[derive(Clone)]
enum MockBehavior {
    ImmediateReply {
        text: String,
        delay_ms: u64,
    },
    AskApprovalThenReply {
        text: String,
    },
    AskQuestionThenReply,
    WaitUntilCancelled,
}

type ObservedPromptLog = Arc<Mutex<Vec<(ThreadId, String, PermissionMode, bool)>>>;

#[derive(Clone)]
struct MockAgentAdapter {
    id: String,
    display_name: String,
    behavior: Arc<Mutex<MockBehavior>>,
    observed_prompts: ObservedPromptLog,
    observed_codex_ctx: Arc<Mutex<Vec<usize>>>,
    observed_claude_append: Arc<Mutex<Vec<Option<String>>>>,
}

impl MockAgentAdapter {
    fn new(id: &str, display_name: &str, behavior: MockBehavior) -> Arc<Self> {
        Arc::new(Self {
            id: id.to_owned(),
            display_name: display_name.to_owned(),
            behavior: Arc::new(Mutex::new(behavior)),
            observed_prompts: Arc::new(Mutex::new(Vec::new())),
            observed_codex_ctx: Arc::new(Mutex::new(Vec::new())),
            observed_claude_append: Arc::new(Mutex::new(Vec::new())),
        })
    }

    fn set_behavior(&self, next: MockBehavior) {
        *self.behavior.lock().unwrap() = next;
    }

    fn prompts(&self) -> Vec<(ThreadId, String, PermissionMode, bool)> {
        self.observed_prompts.lock().unwrap().clone()
    }
}

impl AgentAdapter for MockAgentAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        &self.display_name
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
                version: Some("1.0.0".into()),
                binary_path: Some(PathBuf::from("/usr/bin/mock")),
                auth: None,
                reason: None,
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
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            self.observed_codex_ctx
                .lock()
                .unwrap()
                .push(request.launch_config.codex_additional_context.len());
            self.observed_claude_append
                .lock()
                .unwrap()
                .push(request.launch_config.append_system_prompt.clone());
            Ok(AdapterSessionHandle {
                session_id: format!("sess_{}", request.host_session_id),
                native_session_id: Some(format!("native_{}", request.host_session_id)),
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
            self.observed_prompts.lock().unwrap().push((
                request.thread_id.clone(),
                request.prompt.clone(),
                request.policy.permission_mode,
                request.policy.plan_mode,
            ));
            let behavior = self.behavior.lock().unwrap().clone();
            match behavior {
                MockBehavior::ImmediateReply { text, delay_ms } => {
                    if delay_ms > 0 {
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                            () = request.cancel.cancelled() => {
                                return Err(AgentError::Interrupted { reason: "cancelled".into() });
                            }
                        }
                    }
                    sink.emit(AgentEvent::MessageAssistant {
                        text: text.clone(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(TurnOutcome {
                        native_session_id: request.native_session_id,
                        final_text: Some(text),
                        stop_reason: Some("end_turn".into()),
                        dispose_after_turn: false,
                        usage: None,
                    })
                }
                MockBehavior::AskApprovalThenReply { text } => {
                    let res = request
                        .interactions
                        .request_approval(ApprovalRequest {
                            agent_request_id: None,
                            payload: ApprovalPayload {
                                tool_name: "Bash".into(),
                                summary: Some("Run dangerous command".into()),
                                command: Some("rm -rf /tmp/demo".into()),
                                input: None,
                                risk_level: Some("high".into()),
                                allows_session_grant: false,
                            },
                            permission_suggestions: None,
                            is_mode_switch: false,
                            forbid_auto_approve: false,
                        })
                        .await?;
                    let msg = if res.is_allowed() {
                        text
                    } else {
                        "denied by user".into()
                    };
                    sink.emit(AgentEvent::MessageAssistant {
                        text: msg.clone(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(TurnOutcome {
                        native_session_id: request.native_session_id,
                        final_text: Some(msg),
                        stop_reason: Some("end_turn".into()),
                        dispose_after_turn: false,
                        usage: None,
                    })
                }
                MockBehavior::AskQuestionThenReply => {
                    let res = request
                        .interactions
                        .request_question(QuestionRequest {
                            agent_request_id: None,
                            questions: vec![QuestionItem {
                                id: "q1".into(),
                                header: Some("Target Style".into()),
                                question: "Should we prefer minimal diff?".into(),
                                multi_select: false,
                                options: vec![
                                    QuestionOption {
                                        label: "Yes".into(),
                                        description: None,
                                    },
                                    QuestionOption {
                                        label: "No".into(),
                                        description: None,
                                    },
                                ],
                            }],
                        })
                        .await?;
                    let chosen = res
                        .answers
                        .first()
                        .and_then(|a| a.selected.first())
                        .cloned()
                        .unwrap_or_else(|| "none".into());
                    let msg = format!("Answered with: {chosen}");
                    sink.emit(AgentEvent::MessageAssistant {
                        text: msg.clone(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(TurnOutcome {
                        native_session_id: request.native_session_id,
                        final_text: Some(msg),
                        stop_reason: Some("end_turn".into()),
                        dispose_after_turn: false,
                        usage: None,
                    })
                }
                MockBehavior::WaitUntilCancelled => {
                    request.cancel.cancelled().await;
                    Err(AgentError::Interrupted {
                        reason: "cancelled".into(),
                    })
                }
            }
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

struct TestHarness {
    _tmp: TempDir,
    repo_dir: PathBuf,
    storage: StorageHandle,
    scheduler: RunScheduler,
    bridge: McpBridge,
    subsystem: DelegationSubsystem,
    codex: Arc<MockAgentAdapter>,
    claude: Arc<MockAgentAdapter>,
    parent_thread_id: ThreadId,
    _cancel_controllers: Mutex<Vec<pigcode_host::agents::CancelController>>,
}

impl TestHarness {
    async fn setup(max_concurrent_runs: usize, parent_perm: PermissionMode, parent_plan: bool) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("state.sqlite");
        let repo_dir = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        std::fs::write(repo_dir.join("README.md"), "# Demo Repo\n").unwrap();

        let storage = StorageHandle::open(&db_path).expect("open storage");
        // Verify PRAGMA user_version stays strictly at 1!
        let pragma = storage.inspect_pragmas().await.expect("pragma info");
        assert_eq!(pragma.user_version, CURRENT_SCHEMA_VERSION as i32);

        let git_cli = GitCli::new();
        let checkpoints = CheckpointEngine::new(git_cli.clone());
        let codex = MockAgentAdapter::new(
            "codex",
            "Codex",
            MockBehavior::ImmediateReply {
                text: "Codex wakeup acknowledged".into(),
                delay_ms: 0,
            },
        );
        let claude = MockAgentAdapter::new(
            "claude",
            "Claude Code",
            MockBehavior::ImmediateReply {
                text: "Claude Code review complete: 0 bugs found.".into(),
                delay_ms: 20,
            },
        );

        let registry = AgentRegistry::new();
        registry.register(codex.clone() as Arc<dyn AgentAdapter>);
        registry.register(claude.clone() as Arc<dyn AgentAdapter>);

        let host_id = HostId("host_test".into());
        let cfg = SchedulerConfig {
            host_id: host_id.clone(),
            max_concurrent_runs,
            enable_checkpoints_by_default: false,
            ..SchedulerConfig::default()
        };
        let bridge = McpBridge::start_with_storage(storage.clone(), host_id.clone())
            .await
            .expect("start mcp bridge");
        let scheduler = RunScheduler::with_runtime_integrations(
            storage.clone(),
            checkpoints,
            registry,
            cfg,
            Some(bridge.endpoint()),
            None,
        );
        scheduler.set_mcp_bridge(bridge.handle());

        let resolver = Arc::new(RegistryFallbackResolver::new(scheduler.clone()));
        let subsystem = DelegationSubsystem::mount(
            host_id,
            storage.clone(),
            scheduler.clone(),
            git_cli,
            bridge.handle(),
            resolver,
        )
        .expect("mount delegation subsystem");

        let project = storage
            .create_project(NewProject {
                id: None,
                name: "Demo".into(),
                root_path: repo_dir.to_string_lossy().into_owned(),
                created_at: None,
            })
            .await
            .expect("create project");

        let parent = storage
            .create_thread(NewThread {
                id: None,
                project_id: project.id,
                parent_thread_id: None,
                worktree_id: None,
                title: "Parent Codex Session".into(),
                default_agent_id: "codex".into(),
                default_instance_id: Some("codex".into()),
                permission_mode: parent_perm,
                plan_mode: parent_plan,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create parent thread");

        Self {
            _tmp: tmp,
            repo_dir,
            storage,
            scheduler,
            bridge,
            subsystem,
            codex,
            claude,
            parent_thread_id: parent.id,
            _cancel_controllers: Mutex::new(Vec::new()),
        }
    }

    fn make_ctx(&self, depth: u8, perm: PermissionMode, plan_mode: bool) -> ToolCallContext {
        let (ctrl, cancel) = CancelSignal::channel();
        self._cancel_controllers.lock().unwrap().push(ctrl);
        ToolCallContext {
            host_id: HostId("host_test".into()),
            thread_id: self.parent_thread_id.clone(),
            run_id: RunId("run_parent_1".into()),
            bot_id: None,
            initiator_kind: "agent".into(),
            root_run_id: None,
            handoff_depth: depth,
            permission_mode: Some(perm),
            plan_mode,
            workspace_path: Some(self.repo_dir.clone()),
            cancel,
            activity_heartbeat: None,
        }
    }

    async fn shutdown(self) {
        self.scheduler.shutdown().await;
        self.subsystem.shutdown().await;
        self.bridge.shutdown().await;
        let _ignored = self.storage.shutdown().await;
    }
}

async fn call_mcp_handler(
    handler: &DelegationMcpHandler,
    ctx: &ToolCallContext,
    payload: Value,
) -> Value {
    let body = Bytes::from(serde_json::to_vec(&payload).unwrap());
    let resp = handler.handle_in_session(ctx, Method::POST, body).await;
    assert_eq!(resp.status(), hyper::StatusCode::OK);
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn mcp_dual_routes_always_load_meta_and_depth_filtering() {
    let h = TestHarness::setup(4, PermissionMode::FullAccess, false).await;
    let svc = h.subsystem.service();

    let all_handler = DelegationMcpHandler::new(svc.clone(), DelegationMcpMode::All);
    let codex_main = DelegationMcpHandler::new(svc.clone(), DelegationMcpMode::CodexMain);
    let codex_direct = DelegationMcpHandler::new(svc.clone(), DelegationMcpMode::CodexDirect);

    let ctx_root = h.make_ctx(0, PermissionMode::FullAccess, false);
    let list_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} });

    // All mode exposes all 6 tools (including `task_message`) with `_meta.anthropic/alwaysLoad = true`.
    let all_resp = call_mcp_handler(&all_handler, &ctx_root, list_req.clone()).await;
    let all_tools = all_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(all_tools.len(), 6);
    for tool in all_tools {
        assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], json!(true));
    }

    // Codex main omits `delegate_task`, while Codex direct exposes ONLY `delegate_task`.
    let cm_resp = call_mcp_handler(&codex_main, &ctx_root, list_req.clone()).await;
    let cm_names: Vec<&str> = cm_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(cm_names.len(), 5);
    assert!(!cm_names.contains(&"delegate_task"));
    assert!(cm_names.contains(&"task_message"));

    let cd_resp = call_mcp_handler(&codex_direct, &ctx_root, list_req.clone()).await;
    let cd_names: Vec<&str> = cd_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(cd_names, vec!["delegate_task"]);

    // At depth == max_depth (4), `delegate_task` is hidden from `tools/list` and rejected on call.
    let ctx_max = h.make_ctx(4, PermissionMode::FullAccess, false);
    let depth_resp = call_mcp_handler(&all_handler, &ctx_max, list_req).await;
    let depth_names: Vec<&str> = depth_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(depth_names.len(), 5);
    assert!(!depth_names.contains(&"delegate_task"));

    let call_err = call_mcp_handler(
        &all_handler,
        &ctx_max,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "delegate_task",
                "arguments": { "prompt": "do work", "target_agent_id": "claude" }
            }
        }),
    )
    .await;
    assert_eq!(call_err["result"]["isError"], json!(true));
    assert!(
        call_err["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("depth limit")
    );

    // Ensure subroute constants stay non-empty.
    assert_eq!(DELEGATION_SUBROUTE_ALL, "delegation");
    assert_eq!(DELEGATION_SUBROUTE_CODEX_MAIN, "delegation-codex");
    assert_eq!(DELEGATION_SUBROUTE_CODEX_DIRECT, "delegation-direct");

    h.shutdown().await;
}

#[tokio::test]
async fn async_delegation_wakes_parent_in_cohort_and_supports_idempotency() {
    let h = TestHarness::setup(4, PermissionMode::AutoAcceptEdits, false).await;
    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::AutoAcceptEdits, false);

    // Capabilities lists both Codex and Claude Code.
    let caps = svc.capabilities(&ctx).await;
    assert_eq!(caps["can_delegate"], json!(true));
    assert_eq!(caps["human_only_tool_approvals"], json!(true));
    assert!(caps["agents"].as_array().unwrap().len() >= 2);

    // Launch two parallel async Claude Code child tasks (with client_request_id on the first).
    let res1 = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Audit Auth",
                "prompt": "Inspect auth flow and report issues",
                "target_agent_id": "claude",
                "mode": "async",
                "permission_mode": "full-access",
                "client_request_id": "idem-1"
            }))
            .unwrap(),
        )
        .await
        .expect("delegate 1");
    let task1_id = res1["task_id"].as_str().unwrap().to_owned();
    // Permission monotonicity clamped `full-access` down to parent's `auto-accept-edits`!
    assert_eq!(res1["permission_mode"], json!("auto-accept-edits"));

    // Idempotent retry returns the exact same task without spawning a duplicate.
    let replay = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Audit Auth",
                "prompt": "Inspect auth flow and report issues",
                "target_agent_id": "claude",
                "client_request_id": "idem-1"
            }))
            .unwrap(),
        )
        .await
        .expect("idempotent replay");
    assert_eq!(replay["replayed"], json!(true));
    assert_eq!(replay["task_id"], json!(task1_id));

    let res2 = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Audit Storage",
                "prompt": "Inspect SQLite WAL behavior",
                "target_agent_id": "claude",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .expect("delegate 2");
    let task2_id = res2["task_id"].as_str().unwrap().to_owned();

    // Wait for the cohort-batched wakeup to fire on the parent Codex thread!
    let wake_prompt = timeout(Duration::from_secs(5), async {
        loop {
            let prompts = h.codex.prompts();
            if let Some((_, prompt, _, _)) = prompts
                .into_iter()
                .find(|(tid, _, _, _)| *tid == h.parent_thread_id)
            {
                return prompt;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("parent Codex should wake automatically");

    // Single cohort wakeup mentions BOTH task IDs!
    assert!(wake_prompt.contains(&task1_id));
    assert!(wake_prompt.contains(&task2_id));

    // Parent thread timeline has SubagentStarted + SubagentCompleted with child_thread_id.
    let events = h
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: h.parent_thread_id.clone(),
            after_seq: None,
            before_seq: None,
            limit: Some(100),
        })
        .await
        .unwrap();
    let started_count = events
        .events
        .iter()
        .filter(|e| {
            matches!(
                &e.payload,
                ThreadEventPayload::SubagentStarted {
                    child_thread_id: Some(_),
                    ..
                }
            )
        })
        .count();
    let completed_count = events
        .events
        .iter()
        .filter(|e| {
            matches!(
                &e.payload,
                ThreadEventPayload::SubagentCompleted {
                    child_thread_id: Some(_),
                    is_error: false,
                    ..
                }
            )
        })
        .count();
    assert_eq!(started_count, 2);
    assert_eq!(completed_count, 2);

    // Calling task_status returns the child's result_summary and acknowledges delivery.
    let status = svc.task_status(&ctx, &task1_id).await.expect("task_status");
    assert_eq!(status["status"], json!("completed"));
    assert_eq!(status["work_state"], json!("result_available"));
    assert!(
        status["result_summary"]
            .as_str()
            .unwrap()
            .contains("0 bugs found")
    );

    // Verify Codex wakeup run received experimental additionalContext entries (<4KB each),
    // including the live directory section (3 entries when live directory is non-empty).
    assert!(
        h.codex
            .observed_codex_ctx
            .lock()
            .unwrap()
            .iter()
            .any(|&n| n >= 2)
    );
    // Verify Claude child runs received `--append-system-prompt` orchestration guidance.
    assert!(
        h.claude
            .observed_claude_append
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.is_some())
    );

    h.shutdown().await;
}

#[tokio::test]
async fn wait_mode_timeout_upgrades_to_wake_and_avoids_concurrency_deadlock() {
    // Only 1 root concurrency slot — if children shared the root pool, wait mode would deadlock!
    let h = TestHarness::setup(1, PermissionMode::FullAccess, false).await;
    h.claude.set_behavior(MockBehavior::ImmediateReply {
        text: "Finished after 900ms".into(),
        delay_ms: 900,
    });
    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::FullAccess, false);

    // Bounded wait of 500ms times out while child runs for 900ms.
    let wait_res = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Slow Child",
                "prompt": "Take 900ms",
                "target_agent_id": "claude",
                "mode": "wait",
                "timeout_ms": 500
            }))
            .unwrap(),
        )
        .await
        .expect("wait delegate");
    assert_eq!(wait_res["still_running"], json!(true));
    assert_eq!(wait_res["wait_ended_reason"], json!("timeout"));
    let task_id = wait_res["task_id"].as_str().unwrap().to_owned();

    // Even though wait timed out, `completion_wake` was upgraded to `always` and wakes parent!
    let wake_prompt = timeout(Duration::from_secs(5), async {
        loop {
            let prompts = h.codex.prompts();
            if let Some((_, prompt, _, _)) = prompts
                .into_iter()
                .find(|(tid, _, _, _)| *tid == h.parent_thread_id)
            {
                return prompt;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("parent must still wake after wait timeout upgrade");
    assert!(wake_prompt.contains(&task_id));

    h.shutdown().await;
}

#[tokio::test]
async fn human_only_approval_boundary_and_child_question_routing() {
    let h = TestHarness::setup(4, PermissionMode::ApprovalRequired, false).await;
    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::ApprovalRequired, false);

    // 1. Child requests a tool APPROVAL -> parent MUST NOT be allowed to approve it!
    h.claude.set_behavior(MockBehavior::AskApprovalThenReply {
        text: "Approved by human".into(),
    });
    let app_task = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Needs Approval",
                "prompt": "Run command",
                "target_agent_id": "claude",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let app_task_id = app_task["task_id"].as_str().unwrap().to_owned();
    let app_child_tid = ThreadId(app_task["child_thread_id"].as_str().unwrap().to_owned());

    let approval_req_id = timeout(Duration::from_secs(3), async {
        loop {
            let pending = h
                .storage
                .list_pending_requests(Some(app_child_tid.clone()), None)
                .await
                .unwrap();
            if let Some(req) = pending.first() {
                return req.id.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("approval pending");

    // Parent attempts to abuse `child_question_respond` on an Approval -> REJECTED!
    let err = svc
        .child_question_respond(
            &ctx,
            pigcode_host::agents::delegation::ChildQuestionRespondInput {
                task_id: app_task_id.clone(),
                request_id: approval_req_id.0.clone(),
                answers: vec![],
            },
        )
        .await
        .unwrap_err();
    assert!(err.contains("human user"));

    // Cleanly cancel the approval-waiting task.
    svc.task_cancel(&ctx, &app_task_id, Some("done testing approval"))
        .await
        .unwrap();

    // 2. Child asks a clarifying QUESTION -> parent wakes up & answers via `child_question_respond`.
    h.claude.set_behavior(MockBehavior::AskQuestionThenReply);
    let q_task = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Needs Question",
                "prompt": "Ask clarifying question",
                "target_agent_id": "claude",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let q_task_id = q_task["task_id"].as_str().unwrap().to_owned();
    let q_child_tid = ThreadId(q_task["child_thread_id"].as_str().unwrap().to_owned());

    let q_req_id = timeout(Duration::from_secs(3), async {
        loop {
            let pending = h
                .storage
                .list_pending_requests(Some(q_child_tid.clone()), None)
                .await
                .unwrap();
            if let Some(req) = pending.first() {
                return req.id.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("question pending");

    svc.child_question_respond(
        &ctx,
        pigcode_host::agents::delegation::ChildQuestionRespondInput {
            task_id: q_task_id.clone(),
            request_id: q_req_id.0,
            answers: vec![QuestionAnswer {
                question_id: "q1".into(),
                selected: vec!["Yes".into()],
                custom_text: None,
            }],
        },
    )
    .await
    .expect("parent answers child question");

    let final_status = timeout(Duration::from_secs(3), async {
        loop {
            let st = svc.task_status(&ctx, &q_task_id).await.unwrap();
            if st["status"] == json!("completed") {
                return st;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("child should finish after question answered");
    assert!(
        final_status["result_summary"]
            .as_str()
            .unwrap()
            .contains("Answered with: Yes")
    );

    h.shutdown().await;
}

#[tokio::test]
async fn parent_stop_cascades_cancel_to_active_children() {
    let h = TestHarness::setup(4, PermissionMode::FullAccess, false).await;
    h.claude.set_behavior(MockBehavior::WaitUntilCancelled);
    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::FullAccess, false);

    let res = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Long Worker",
                "prompt": "Work forever",
                "target_agent_id": "claude",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let task_id = res["task_id"].as_str().unwrap().to_owned();

    // User clicks Stop on the parent thread -> cascades cancellation to child!
    h.scheduler
        .interrupt_run(&h.parent_thread_id, None)
        .await
        .unwrap();

    let updated = h
        .storage
        .get_delegated_task(task_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.status, DelegatedTaskStatus::Cancelled);

    h.shutdown().await;
}

#[tokio::test]
async fn worktree_isolation_creates_isolated_git_branch() {
    let h = TestHarness::setup(4, PermissionMode::FullAccess, false).await;
    // Initialize a real git repo in `h.repo_dir`.
    let git = GitCli::new();
    let opts = GitExecOptions::new(Duration::from_secs(10));
    git.run_checked(Some(&h.repo_dir), ["init", "-b", "main"], &opts)
        .await
        .unwrap();
    git.run_checked(
        Some(&h.repo_dir),
        ["config", "user.email", "test@pigcode.local"],
        &opts,
    )
    .await
    .unwrap();
    git.run_checked(
        Some(&h.repo_dir),
        ["config", "user.name", "Pigcode Test"],
        &opts,
    )
    .await
    .unwrap();
    git.run_checked(Some(&h.repo_dir), ["add", "."], &opts)
        .await
        .unwrap();
    git.run_checked(Some(&h.repo_dir), ["commit", "-m", "initial"], &opts)
        .await
        .unwrap();

    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::FullAccess, false);
    let res = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Isolated Refactor",
                "prompt": "Refactor in own worktree",
                "target_agent_id": "claude",
                "isolation": "worktree",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .expect("worktree delegation");
    assert_eq!(res["isolation"], json!("worktree"));
    assert!(res["worktree_id"].as_str().is_some());

    // Confirm `thread.listSubagents` storage query hydrates the view cleanly.
    let views = h
        .storage
        .list_delegated_task_views_for_parent(h.parent_thread_id.clone())
        .await
        .unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].isolation, "worktree");
    assert!(views[0].worktree_id.is_some());

    // Also silence unused import check on HashMap if unused.
    let _check: HashMap<String, String> = HashMap::new();
    h.shutdown().await;
}

#[tokio::test]
async fn profile_preset_inline_wakeup_and_task_message_follow_up() {
    let h = TestHarness::setup(4, PermissionMode::FullAccess, false).await;
    h.claude.set_behavior(MockBehavior::ImmediateReply {
        delay_ms: 40,
        text: "Explore initial finding: auth lives in src/auth.rs".into(),
    });
    h.codex.set_behavior(MockBehavior::ImmediateReply {
        delay_ms: 20,
        text: "Parent synthesized directly from inline wakeup!".into(),
    });

    let svc = h.subsystem.service();
    let ctx = h.make_ctx(0, PermissionMode::FullAccess, false);

    // 1. Delegate with built-in read-only `Explore` preset -> enforces plan_mode=true & shared isolation.
    let delegated = svc
        .delegate_task(
            &ctx,
            serde_json::from_value(json!({
                "title": "Trace Auth Flow",
                "profile": "Explore",
                "prompt": "Find authentication entrypoint",
                "target_agent_id": "claude",
                "mode": "async"
            }))
            .unwrap(),
        )
        .await
        .expect("delegate with Explore profile");
    assert_eq!(delegated["plan_mode"], json!(true));
    assert_eq!(delegated["isolation"], json!("shared"));
    let task_id = delegated["task_id"].as_str().unwrap().to_owned();
    let child_tid = delegated["child_thread_id"].as_str().unwrap().to_owned();

    // 2. Wait for automatic parent wakeup and verify inline `<subagent_result>` payload!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !h.codex.prompts().is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for parent inline wakeup"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let wake_prompts = h.codex.prompts();
    assert!(wake_prompts[0].1.contains("[子代理完成通知]"));
    assert!(wake_prompts[0].1.contains("<subagent_result"));
    assert!(wake_prompts[0].1.contains("Explore initial finding: auth lives in src/auth.rs"));

    // 3. Multi-turn follow-up via `task_message` reuses the exact same `child_thread_id`.
    h.claude.set_behavior(MockBehavior::ImmediateReply {
        delay_ms: 40,
        text: "Follow-up finding: token refresh is in src/auth/refresh.rs".into(),
    });
    let follow_up = svc
        .task_message(
            &ctx,
            serde_json::from_value(json!({
                "task_id": task_id,
                "prompt": "Now locate token refresh logic too",
                "mode": "wait",
                "timeout_ms": 5000
            }))
            .unwrap(),
        )
        .await
        .expect("task_message follow-up");
    assert_eq!(follow_up["child_thread_id"], json!(child_tid));
    assert_eq!(follow_up["status"], json!("completed"));
    assert_eq!(
        follow_up["result_summary"],
        json!("Follow-up finding: token refresh is in src/auth/refresh.rs")
    );
    let child_prompts = h.claude.prompts();
    assert_eq!(child_prompts.len(), 2);
    assert_eq!(child_prompts[0].0.0, child_tid);
    assert_eq!(child_prompts[1].0.0, child_tid);
    assert!(child_prompts[0].3, "Explore preset must enforce plan_mode");

    h.shutdown().await;
}
