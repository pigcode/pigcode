//! End-to-end integration tests for M1-07 (`pigcode_host::agents`):
//! - `AgentAdapter` contract, 14 capability flags, and locked `ExecutionPolicySnapshot`
//! - Concurrent run pool (max 4), bounded queue (32), `RUN_QUEUE_FULL`, per-thread strict
//!   serialization, no head-of-line blocking, `SameThreadPolicy::RejectBusy` (`THREAD_BUSY`),
//!   and queued/active interruption
//! - `ApprovalBridge`: `allow-once`, `allow-for-session` (`updatedPermissions`), `deny`,
//!   `AskUserQuestion`, built-in `thread_read` auto-approval, idempotency, and shutdown rejection
//! - `is_session_not_found` 16k-token rule-based verbatim handoff + single-retry cap + session parking
//! - Pause-aware stall detection (configurable short threshold, pauses during approval wait,
//!   resumes after resolution)
//! - Real child process tree isolation, `SIGTERM -> SIGKILL` escalation, startup orphan sweep,
//!   and PID-reuse protection
//! - Git `baseline`/`final` checkpoints & overlapping `shared_worktree` attribution
//! - Local Streamable HTTP MCP bridge (`127.0.0.1:0`, random UUID path, `thread_read`, strict
//!   `Host`/`Origin` DNS-rebinding defense)

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pigcode_host::agents::{
    AGENT_FEATURE_FLAG_COUNT, AdapterSessionHandle, AgentAdapter, AgentCompactionSupport,
    AgentDetection, AgentError, AgentEvent, AgentFeatures, AgentLaunchConfig, AgentRegistry,
    AgentSlashCommand, ApprovalError, ApprovalRequest, BUILTIN_TOOL_THREAD_READ, BoxFuture,
    CompactThreadRequest, CompactTurnRequest, CreateSessionRequest, ExecutionPolicySnapshot,
    McpBridge, QuestionRequest, RUN_STALLED_NOTICE_KEY, RunEventSink, RunScheduler,
    SESSION_HANDOFF_NOTICE_KEY, SameThreadPolicy, SchedulerConfig, SchedulerError, SendTurnRequest,
    StartRunRequest, SteerRunRequest, SteerTurnRequest, build_instance_option, estimate_tokens,
};
#[cfg(unix)]
use pigcode_host::agents::{
    ProcessTreeRegistry, TrackedProcessRecord, capture_process_record,
    configure_isolated_std_command, query_process_start_time, sweep_orphaned_processes_with_grace,
};
use pigcode_host::git::CheckpointEngine;
use pigcode_host::storage::{
    AgentSessionStatus, HandoffDelivery, HandoffStrategy, NewProject, NewThread, StorageHandle,
    ThreadEventsQuery, ThreadPatch,
};
use pigcode_protocol::{
    AgentModelOption, ApprovalDecision, ApprovalPayload, CheckpointPhase, DeltaKind, ErrorCode,
    HostEvent, HostId, NoticeLevel, PendingRequestKind, PermissionMode, ProjectId, QuestionAnswer,
    QuestionItem, QuestionOption, RequestActionState, RequestId, RunId, RunStatus,
    ThreadEventPayload, ThreadId,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Barrier, Notify, broadcast};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Shared Test Fixtures & Configurable MockAdapter
// ---------------------------------------------------------------------------

type TurnBehaviorFn = Arc<
    dyn Fn(
            SendTurnRequest,
            Arc<dyn RunEventSink>,
        ) -> BoxFuture<'static, Result<pigcode_host::agents::TurnOutcome, AgentError>>
        + Send
        + Sync,
>;

type CreateSessionBehaviorFn = Arc<
    dyn Fn(CreateSessionRequest) -> BoxFuture<'static, Result<AdapterSessionHandle, AgentError>>
        + Send
        + Sync,
>;

type SteerBehaviorFn =
    Arc<dyn Fn(SteerTurnRequest) -> BoxFuture<'static, Result<bool, AgentError>> + Send + Sync>;

type CompactBehaviorFn = Arc<
    dyn Fn(
            CompactTurnRequest,
            Arc<dyn RunEventSink>,
        ) -> BoxFuture<'static, Result<pigcode_host::agents::TurnOutcome, AgentError>>
        + Send
        + Sync,
>;

struct MockAdapter {
    id: String,
    display_name: String,
    features: AgentFeatures,
    create_fn: Option<CreateSessionBehaviorFn>,
    send_fn: TurnBehaviorFn,
    steer_fn: Option<SteerBehaviorFn>,
    compaction_support: AgentCompactionSupport,
    compact_fn: Option<CompactBehaviorFn>,
    interrupted_runs: Arc<Mutex<Vec<(String, RunId)>>>,
    disposed_sessions: Arc<Mutex<Vec<String>>>,
    custom_not_found_code: Option<i64>,
}

impl MockAdapter {
    fn new(id: impl Into<String>, send_fn: TurnBehaviorFn) -> Self {
        let id = id.into();
        Self {
            display_name: format!("Mock {id}"),
            id,
            features: AgentFeatures {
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
            },
            create_fn: None,
            send_fn,
            steer_fn: None,
            compaction_support: AgentCompactionSupport::default(),
            compact_fn: None,
            interrupted_runs: Arc::new(Mutex::new(Vec::new())),
            disposed_sessions: Arc::new(Mutex::new(Vec::new())),
            custom_not_found_code: None,
        }
    }

    fn with_create_session(mut self, f: CreateSessionBehaviorFn) -> Self {
        self.create_fn = Some(f);
        self
    }

    fn with_steer_turn(mut self, f: SteerBehaviorFn) -> Self {
        self.steer_fn = Some(f);
        self
    }

    fn with_compaction(mut self, support: AgentCompactionSupport, f: CompactBehaviorFn) -> Self {
        self.compaction_support = support;
        self.compact_fn = Some(f);
        self
    }

    fn with_custom_not_found_code(mut self, code: i64) -> Self {
        self.custom_not_found_code = Some(code);
        self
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
        self.features
    }

    fn detect<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async {
            Ok(AgentDetection {
                available: true,
                version: Some("mock-1.0.0".to_owned()),
                binary_path: None,
                auth: None,
                reason: None,
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async {
            Ok(vec![AgentModelOption {
                id: "mock-model-v1".to_owned(),
                display_name: "Mock Model v1".to_owned(),
                context_window: Some(200_000),
                efforts: Vec::new(),
                default_effort: None,
            }])
        })
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async {
            Ok(vec![AgentSlashCommand {
                name: "review".to_owned(),
                description: Some("Review changes".to_owned()),
                argument_hint: None,
            }])
        })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        if let Some(ref create_fn) = self.create_fn {
            return create_fn(request);
        }
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: format!("mock_sess_{}", Uuid::new_v4().simple()),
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
    ) -> BoxFuture<'a, Result<pigcode_host::agents::TurnOutcome, AgentError>> {
        (self.send_fn)(request, sink)
    }

    fn steer_turn<'a>(
        &'a self,
        request: SteerTurnRequest,
    ) -> BoxFuture<'a, Result<bool, AgentError>> {
        if let Some(ref steer_fn) = self.steer_fn {
            return steer_fn(request);
        }
        Box::pin(async { Ok(false) })
    }

    fn compaction_support(&self, _config: &AgentLaunchConfig) -> AgentCompactionSupport {
        self.compaction_support
    }

    fn compact_turn<'a>(
        &'a self,
        request: CompactTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<pigcode_host::agents::TurnOutcome, AgentError>> {
        if let Some(ref compact_fn) = self.compact_fn {
            return compact_fn(request, sink);
        }
        Box::pin(async {
            Err(AgentError::Internal {
                message: "mock adapter does not support compaction".to_owned(),
            })
        })
    }

    fn interrupt<'a>(
        &'a self,
        session_id: &'a str,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        let interrupted = Arc::clone(&self.interrupted_runs);
        let sid = session_id.to_owned();
        let rid = run_id.clone();
        Box::pin(async move {
            interrupted.lock().expect("lock").push((sid, rid));
            Ok(())
        })
    }

    fn dispose<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        let disposed = Arc::clone(&self.disposed_sessions);
        let sid = session_id.to_owned();
        Box::pin(async move {
            disposed.lock().expect("lock").push(sid);
            Ok(())
        })
    }

    fn is_session_not_found(&self, error: &AgentError) -> bool {
        if matches!(error, AgentError::SessionNotFound { .. }) {
            return true;
        }
        if let Some(expected) = self.custom_not_found_code
            && let AgentError::Protocol {
                code: Some(actual), ..
            } = error
        {
            return *actual == expected;
        }
        false
    }
}

struct TestHarness {
    _tmp: TempDir,
    workspace_dir: PathBuf,
    storage: StorageHandle,
    checkpoints: CheckpointEngine,
    project_id: ProjectId,
}

impl TestHarness {
    async fn new(init_git: bool) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let profile_dir = tmp.path().join("profile");
        let workspace_dir = tmp.path().join("repo");
        fs::create_dir_all(&profile_dir).expect("create profile_dir");
        fs::create_dir_all(&workspace_dir).expect("create workspace_dir");

        if init_git {
            init_git_repo(&workspace_dir);
        }

        let db_path = profile_dir.join("pigcode.db");
        let storage = StorageHandle::open(&db_path).expect("open sqlite storage");
        let project = storage
            .create_project(NewProject {
                id: None,
                root_path: workspace_dir.to_string_lossy().into_owned(),
                name: "test-project".to_owned(),
                created_at: None,
            })
            .await
            .expect("create project");

        Self {
            _tmp: tmp,
            workspace_dir,
            storage,
            checkpoints: CheckpointEngine::default(),
            project_id: project.id,
        }
    }

    async fn create_thread(
        &self,
        title: &str,
        agent_id: &str,
        permission_mode: PermissionMode,
        plan_mode: bool,
    ) -> ThreadId {
        let thread = self
            .storage
            .create_thread(NewThread {
                id: None,
                project_id: self.project_id.clone(),
                parent_thread_id: None,
                worktree_id: None,
                title: title.to_owned(),
                default_agent_id: agent_id.to_owned(),
                default_instance_id: Some(format!("inst_{agent_id}")),
                permission_mode,
                plan_mode,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create thread");
        thread.id
    }
}

fn init_git_repo(dir: &Path) {
    let run_git = |args: &[&str]| {
        let output = StdCommand::new("git")
            .current_dir(dir)
            .args(args)
            .env("LC_ALL", "C")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    };

    run_git(&["init", "-b", "main"]);
    run_git(&["config", "core.autocrlf", "false"]);
    fs::write(dir.join("hello.txt"), "initial content\n").expect("write initial file");
    run_git(&["add", "-A"]);
    run_git(&["commit", "-m", "initial commit"]);
}

async fn wait_for_pending_request(
    events_rx: &mut broadcast::Receiver<HostEvent>,
    expected_kind: PendingRequestKind,
) -> RequestId {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match events_rx.recv().await {
                Ok(HostEvent::RequestPending { request }) if request.kind == expected_kind => {
                    return request.id;
                }
                Ok(_) => {}
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    panic!("host event bus closed while waiting for pending request");
                }
            }
        }
    })
    .await
    .expect("timed out waiting for RequestPending event")
}

// ---------------------------------------------------------------------------
// 1. AgentAdapter capability contract & locked ExecutionPolicySnapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn adapter_features_and_locked_execution_policy_snapshot_are_preserved() {
    let harness = TestHarness::new(false).await;
    let captured_policy = Arc::new(Mutex::new(None::<ExecutionPolicySnapshot>));
    let started_notify = Arc::new(Notify::new());
    let release_notify = Arc::new(Notify::new());

    let captured_clone = Arc::clone(&captured_policy);
    let started_clone = Arc::clone(&started_notify);
    let release_clone = Arc::clone(&release_notify);

    let adapter = Arc::new(MockAdapter::new(
        "mock-policy",
        Arc::new(move |req, sink| {
            let captured = Arc::clone(&captured_clone);
            let started = Arc::clone(&started_clone);
            let release = Arc::clone(&release_clone);
            Box::pin(async move {
                *captured.lock().expect("lock") = Some(req.policy.clone());
                started.notify_one();
                release.notified().await;
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "locked".to_owned(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                sink.emit(AgentEvent::MessageAssistant {
                    text: "policy snapshot verified".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    // Verify 14 UI feature flags and instance option projection.
    assert_eq!(
        adapter.features().as_pairs().len(),
        AGENT_FEATURE_FLAG_COUNT
    );
    let det = adapter
        .detect(&AgentLaunchConfig::default())
        .await
        .expect("detect");
    let models = adapter
        .list_models(&AgentLaunchConfig::default())
        .await
        .expect("models");
    let option = build_instance_option(
        adapter.as_ref(),
        "inst_mock",
        None,
        &det,
        models,
        Some("mock-model-v1".to_owned()),
    );
    assert!(option.available);
    assert!(option.supports_plan_mode);
    assert_eq!(option.supported_permission_modes.len(), 4);

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );

    let thread_id = harness
        .create_thread(
            "policy test",
            "mock-policy",
            PermissionMode::AutoAcceptEdits,
            true,
        )
        .await;

    let mut req = StartRunRequest::new(thread_id.clone(), "verify locked policy");
    req.model_id = Some("mock-model-v1".to_owned());
    req.effort = Some("high".to_owned());

    let started = scheduler.start_run(req).await.expect("start_run");
    assert_eq!(
        started.policy.permission_mode,
        PermissionMode::AutoAcceptEdits
    );
    assert!(started.policy.plan_mode);

    started_notify.notified().await;

    // Mutate thread permissions in SQLite mid-run; the in-flight run must keep its locked snapshot!
    harness
        .storage
        .update_thread(
            thread_id.clone(),
            ThreadPatch {
                permission_mode: Some(PermissionMode::FullAccess),
                plan_mode: Some(false),
                ..ThreadPatch::default()
            },
        )
        .await
        .expect("mutate thread");

    release_notify.notify_one();
    let report = scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("completion report");
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(
        report.policy.permission_mode,
        PermissionMode::AutoAcceptEdits
    );
    assert!(report.policy.plan_mode);
    assert_eq!(
        captured_policy.lock().expect("lock").clone(),
        Some(started.policy)
    );

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 2. Single-thread strict serialization, cross-thread pool (4), queue (32),
//    no head-of-line blocking, RejectBusy, and interrupt handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn single_thread_serializes_without_blocking_other_threads_and_enforces_pool_and_queue_caps()
{
    let harness = TestHarness::new(false).await;

    let in_flight_global = Arc::new(AtomicUsize::new(0));
    let max_in_flight_global = Arc::new(AtomicUsize::new(0));
    let per_thread_in_flight: Arc<Mutex<HashMap<ThreadId, usize>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let per_thread_overlap = Arc::new(AtomicUsize::new(0));
    type RunTimeline = Arc<Mutex<Vec<(RunId, &'static str, Instant)>>>;
    let timeline: RunTimeline = Arc::new(Mutex::new(Vec::new()));
    let gates: Arc<Mutex<HashMap<RunId, Arc<Notify>>>> = Arc::new(Mutex::new(HashMap::new()));
    let started_notify = Arc::new(Notify::new());

    let global_cur = Arc::clone(&in_flight_global);
    let global_max = Arc::clone(&max_in_flight_global);
    let per_thread_cur = Arc::clone(&per_thread_in_flight);
    let overlap_cnt = Arc::clone(&per_thread_overlap);
    let tl = Arc::clone(&timeline);
    let gates_map = Arc::clone(&gates);
    let started_sig = Arc::clone(&started_notify);

    let adapter = Arc::new(MockAdapter::new(
        "mock-pool",
        Arc::new(move |req, sink| {
            let global_cur = Arc::clone(&global_cur);
            let global_max = Arc::clone(&global_max);
            let per_thread_cur = Arc::clone(&per_thread_cur);
            let overlap_cnt = Arc::clone(&overlap_cnt);
            let tl = Arc::clone(&tl);
            let gates_map = Arc::clone(&gates_map);
            let started_sig = Arc::clone(&started_sig);

            Box::pin(async move {
                let active_now = global_cur.fetch_add(1, Ordering::AcqRel) + 1;
                global_max.fetch_max(active_now, Ordering::AcqRel);

                {
                    let mut map = per_thread_cur.lock().expect("lock");
                    let count = map.entry(req.thread_id.clone()).or_insert(0);
                    *count += 1;
                    if *count > 1 {
                        overlap_cnt.fetch_add(1, Ordering::AcqRel);
                    }
                }
                tl.lock()
                    .expect("lock")
                    .push((req.run_id.clone(), "start", Instant::now()));
                started_sig.notify_waiters();

                let gate = gates_map.lock().expect("lock").get(&req.run_id).cloned();
                if let Some(notify) = gate {
                    tokio::select! {
                        () = notify.notified() => {}
                        () = req.cancel.cancelled() => {
                            global_cur.fetch_sub(1, Ordering::AcqRel);
                            let mut map = per_thread_cur.lock().expect("lock");
                            if let Some(c) = map.get_mut(&req.thread_id) {
                                *c -= 1;
                            }
                            return Err(AgentError::Interrupted { reason: "cancelled".to_owned() });
                        }
                    }
                }

                sink.emit(AgentEvent::MessageAssistant {
                    text: format!("done: {}", req.prompt),
                    parent_tool_use_id: None,
                })
                .await?;

                tl.lock()
                    .expect("lock")
                    .push((req.run_id.clone(), "end", Instant::now()));
                global_cur.fetch_sub(1, Ordering::AcqRel);
                {
                    let mut map = per_thread_cur.lock().expect("lock");
                    if let Some(c) = map.get_mut(&req.thread_id) {
                        *c -= 1;
                    }
                }

                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(), // concurrency 4, queue 32, SameThreadPolicy::Queue
    );

    // --- Part A: Per-thread strict serialization + no head-of-line blocking ---
    let t1 = harness
        .create_thread("thread-1", "mock-pool", PermissionMode::FullAccess, false)
        .await;
    let t2 = harness
        .create_thread("thread-2", "mock-pool", PermissionMode::FullAccess, false)
        .await;

    let r1_id = RunId("run_t1_first".to_owned());
    let r2_id = RunId("run_t1_second".to_owned());
    let r3_id = RunId("run_t2_parallel".to_owned());

    let g1 = Arc::new(Notify::new());
    let g3 = Arc::new(Notify::new());
    {
        let mut map = gates.lock().expect("lock");
        map.insert(r1_id.clone(), Arc::clone(&g1));
        map.insert(r3_id.clone(), Arc::clone(&g3));
    }

    let mut req1 = StartRunRequest::new(t1.clone(), "first on t1");
    req1.run_id = Some(r1_id.clone());
    let s1 = scheduler.start_run(req1).await.expect("start r1");
    assert_eq!(s1.initial_status, RunStatus::Running);

    // Second run on SAME thread must queue even though 3 pool slots are free!
    let mut req2 = StartRunRequest::new(t1.clone(), "second on t1");
    req2.run_id = Some(r2_id.clone());
    let s2 = scheduler.start_run(req2).await.expect("start r2");
    assert_eq!(s2.initial_status, RunStatus::Queued);

    // Run on DIFFERENT thread must start immediately without being head-of-line blocked by r2!
    let mut req3 = StartRunRequest::new(t2.clone(), "parallel on t2");
    req3.run_id = Some(r3_id.clone());
    let s3 = scheduler.start_run(req3).await.expect("start r3");
    assert_eq!(s3.initial_status, RunStatus::Running);

    // Wait until r1 and r3 are both inside `send`.
    tokio::time::timeout(Duration::from_secs(3), async {
        while in_flight_global.load(Ordering::Acquire) < 2 {
            started_notify.notified().await;
        }
    })
    .await
    .expect("both r1 and r3 should be executing in parallel");

    assert_eq!(scheduler.metrics().running_runs, 2);
    assert_eq!(scheduler.metrics().queued_runs, 1);

    // Release r3 first, verify r2 STILL waits because r1 on t1 hasn't finished yet.
    g3.notify_one();
    let rep3 = scheduler.wait_for_run(&r3_id).await.expect("rep3");
    assert_eq!(rep3.status, RunStatus::Completed);
    assert_eq!(scheduler.metrics().running_runs, 1);
    assert_eq!(scheduler.metrics().queued_runs, 1);

    // Now release r1 -> r2 runs immediately after r1 settles.
    g1.notify_one();
    let rep1 = scheduler.wait_for_run(&r1_id).await.expect("rep1");
    let rep2 = scheduler.wait_for_run(&r2_id).await.expect("rep2");
    assert_eq!(rep1.status, RunStatus::Completed);
    assert_eq!(rep2.status, RunStatus::Completed);
    assert_eq!(per_thread_overlap.load(Ordering::Acquire), 0);

    // Verify strict chronological ordering: r1 ended before r2 started.
    {
        let events = timeline.lock().expect("lock");
        let r1_end = events
            .iter()
            .find(|(id, phase, _)| *id == r1_id && *phase == "end")
            .map(|(_, _, ts)| *ts)
            .expect("r1 end");
        let r2_start = events
            .iter()
            .find(|(id, phase, _)| *id == r2_id && *phase == "start")
            .map(|(_, _, ts)| *ts)
            .expect("r2 start");
        assert!(r1_end <= r2_start, "r2 must not start before r1 finishes");
    }

    // --- Part B: Default pool cap (4) + queue cap (32) + 37th rejected with RunQueueFull ---
    max_in_flight_global.store(0, Ordering::Release);
    let mut threads = Vec::with_capacity(37);
    for idx in 0..37 {
        threads.push(
            harness
                .create_thread(
                    &format!("pool-thread-{idx}"),
                    "mock-pool",
                    PermissionMode::FullAccess,
                    false,
                )
                .await,
        );
    }

    let mut run_ids = Vec::with_capacity(36);
    let mut active_gates = Vec::with_capacity(4);
    for (idx, tid) in threads.iter().take(36).enumerate() {
        let rid = RunId(format!("run_pool_{idx}"));
        if idx < 4 {
            let gate = Arc::new(Notify::new());
            gates
                .lock()
                .expect("lock")
                .insert(rid.clone(), Arc::clone(&gate));
            active_gates.push(gate);
        }
        let mut req = StartRunRequest::new(tid.clone(), format!("prompt {idx}"));
        req.run_id = Some(rid.clone());
        let started = scheduler.start_run(req).await.expect("admit run");
        if idx < 4 {
            assert_eq!(started.initial_status, RunStatus::Running);
        } else {
            assert_eq!(started.initial_status, RunStatus::Queued);
        }
        run_ids.push(rid);
    }

    assert_eq!(scheduler.metrics().running_runs, 4);
    assert_eq!(scheduler.metrics().queued_runs, 32);

    // 37th submission MUST fail with `RunQueueFull` (`ErrorCode::RunQueueFull`).
    let overflow_err = scheduler
        .start_run(StartRunRequest::new(threads[36].clone(), "overflow"))
        .await
        .expect_err("37th run should be rejected when queue is full");
    assert!(matches!(
        overflow_err,
        SchedulerError::RunQueueFull { limit: 32 }
    ));
    assert_eq!(overflow_err.to_error_code(), ErrorCode::RunQueueFull);

    // Wait for all 4 active slots to enter `send`, then release them and drain all 36 runs.
    tokio::time::timeout(Duration::from_secs(3), async {
        while in_flight_global.load(Ordering::Acquire) < 4 {
            started_notify.notified().await;
        }
    })
    .await
    .expect("all 4 pool slots should run concurrently");

    for gate in active_gates {
        gate.notify_one();
    }

    for rid in &run_ids {
        let rep = scheduler.wait_for_run(rid).await.expect("run report");
        assert_eq!(rep.status, RunStatus::Completed);
    }
    assert!(
        max_in_flight_global.load(Ordering::Acquire) <= 4,
        "global concurrency must never exceed 4"
    );
    assert_eq!(max_in_flight_global.load(Ordering::Acquire), 4);
    assert_eq!(per_thread_overlap.load(Ordering::Acquire), 0);

    harness.storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn reject_busy_policy_and_run_interrupt_work_cleanly() {
    let harness = TestHarness::new(false).await;
    let started_notify = Arc::new(Notify::new());
    let started_clone = Arc::clone(&started_notify);

    let adapter = Arc::new(MockAdapter::new(
        "mock-busy",
        Arc::new(move |req, _sink| {
            let started = Arc::clone(&started_clone);
            Box::pin(async move {
                started.notify_one();
                req.cancel.cancelled().await;
                Err(AgentError::Interrupted {
                    reason: "user-cancelled".to_owned(),
                })
            })
        }),
    ));
    let interrupted_records = Arc::clone(&adapter.interrupted_runs);

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let cfg = SchedulerConfig {
        same_thread_policy: SameThreadPolicy::RejectBusy,
        ..SchedulerConfig::default()
    };
    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        cfg,
    );

    let tid = harness
        .create_thread(
            "busy-thread",
            "mock-busy",
            PermissionMode::FullAccess,
            false,
        )
        .await;

    let first = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "long run"))
        .await
        .expect("start first");
    started_notify.notified().await;

    let err = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "duplicate run"))
        .await
        .expect_err("second run must fail with ThreadBusy");
    assert!(matches!(err, SchedulerError::ThreadBusy { .. }));
    assert_eq!(err.to_error_code(), ErrorCode::ThreadBusy);

    let interrupt_res = scheduler
        .interrupt_run(&tid, Some(&first.run_id))
        .await
        .expect("interrupt");
    assert!(interrupt_res.interrupted);
    assert_eq!(interrupt_res.run_id.as_ref(), Some(&first.run_id));

    let report = scheduler
        .wait_for_run(&first.run_id)
        .await
        .expect("completion report");
    assert_eq!(report.status, RunStatus::Interrupted);
    assert_eq!(interrupted_records.lock().expect("lock").len(), 1);

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 3. ApprovalBridge: allow-once, allow-for-session, deny, AskUserQuestion,
//    thread_read auto-approval, and host shutdown anti-hang rejection
// ---------------------------------------------------------------------------

#[tokio::test]
async fn approval_bridge_handles_auto_approve_decisions_questions_and_host_shutdown() {
    let harness = TestHarness::new(false).await;
    let recorded_outcomes = Arc::new(Mutex::new(Vec::<String>::new()));
    let outcomes_clone = Arc::clone(&recorded_outcomes);

    let adapter = Arc::new(MockAdapter::new(
        "mock-approval",
        Arc::new(move |req, sink| {
            let outcomes = Arc::clone(&outcomes_clone);
            Box::pin(async move {
                // 1. Register this session's mounted Host built-in MCP bridge identity (P1-3),
                //    then built-in `thread_read` (bare and bound MCP server) MUST auto-approve!
                req.interactions.register_builtin_mcp_bridge_server(Some(
                    pigcode_host::agents::MCP_SERVER_NAME.to_owned(),
                ));
                let auto1 = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("a-auto-1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: BUILTIN_TOOL_THREAD_READ.to_owned(),
                            summary: Some("read thread".to_owned()),
                            command: None,
                            input: None,
                            risk_level: Some("low".to_owned()),
                            allows_session_grant: false,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                assert!(auto1.auto_approved && auto1.is_allowed());

                let auto2 = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("a-auto-2".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: format!(
                                "mcp__{}__{}",
                                pigcode_host::agents::MCP_SERVER_NAME,
                                BUILTIN_TOOL_THREAD_READ
                            ),
                            summary: None,
                            command: None,
                            input: None,
                            risk_level: None,
                            allows_session_grant: false,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                assert!(auto2.auto_approved && auto2.is_allowed());

                // 2. Interactive `allow-for-session` with `permission_suggestions` passthrough.
                let perm_res = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("a-bash-1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: "bash".to_owned(),
                            summary: Some("run cargo test".to_owned()),
                            command: Some("cargo test".to_owned()),
                            input: Some(json!({ "command": "cargo test" })),
                            risk_level: Some("medium".to_owned()),
                            allows_session_grant: true,
                        },
                        permission_suggestions: Some(
                            json!([{ "type": "addRules", "tool": "bash" }]),
                        ),
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                outcomes.lock().expect("lock").push(format!(
                    "approval1:{:?}:has_perms={}",
                    perm_res.decision,
                    perm_res.updated_permissions.is_some()
                ));

                // 3. Interactive `deny`.
                let deny_res = req
                    .interactions
                    .request_approval(ApprovalRequest {
                        agent_request_id: Some("a-rm-1".to_owned()),
                        payload: ApprovalPayload {
                            tool_name: "bash".to_owned(),
                            summary: Some("delete files".to_owned()),
                            command: Some("rm -rf /tmp/x".to_owned()),
                            input: None,
                            risk_level: Some("high".to_owned()),
                            allows_session_grant: false,
                        },
                        permission_suggestions: None,
                        is_mode_switch: false,
                        forbid_auto_approve: false,
                    })
                    .await?;
                outcomes
                    .lock()
                    .expect("lock")
                    .push(format!("approval2:{:?}", deny_res.decision));

                // 4. Interactive `AskUserQuestion`.
                let q_res = req
                    .interactions
                    .request_question(QuestionRequest {
                        agent_request_id: Some("q-1".to_owned()),
                        questions: vec![QuestionItem {
                            id: "env".to_owned(),
                            header: Some("Target".to_owned()),
                            question: "Which environment?".to_owned(),
                            multi_select: false,
                            options: vec![
                                QuestionOption {
                                    label: "staging".to_owned(),
                                    description: Some("Staging cluster".to_owned()),
                                },
                                QuestionOption {
                                    label: "prod".to_owned(),
                                    description: Some("Production".to_owned()),
                                },
                            ],
                        }],
                    })
                    .await?;
                outcomes.lock().expect("lock").push(format!(
                    "question:answered={}:selected={:?}",
                    q_res.answered,
                    q_res
                        .answers
                        .first()
                        .map(|a| a.selected.clone())
                        .unwrap_or_default()
                ));

                sink.emit(AgentEvent::MessageAssistant {
                    text: "interactive turn finished".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );
    let mut events_rx = scheduler.subscribe_events();

    let tid = harness
        .create_thread(
            "approval-thread",
            "mock-approval",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;
    let started = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "do interactive work"))
        .await
        .expect("start");

    // Step 2: Respond `allow-for-session` (and verify idempotent duplicate returns AlreadyHandled).
    let req1_id = wait_for_pending_request(&mut events_rx, PendingRequestKind::Approval).await;
    assert!(req1_id.0.starts_with("req_"));
    let view1 = scheduler
        .approvals()
        .get_request_view(&req1_id)
        .await
        .expect("get view")
        .expect("view exists");
    assert_eq!(view1.kind, PendingRequestKind::Approval);

    // Calling `answer_question` on an approval request must fail with KindMismatch.
    let mismatch = scheduler
        .approvals()
        .answer_question(&req1_id, vec![])
        .await
        .expect_err("kind mismatch");
    assert!(matches!(mismatch, ApprovalError::KindMismatch { .. }));

    let st1 = scheduler
        .approvals()
        .respond_approval(&req1_id, ApprovalDecision::AllowForSession, None)
        .await
        .expect("respond allow-for-session");
    assert_eq!(st1, RequestActionState::Applied);

    let dup = scheduler
        .approvals()
        .respond_approval(&req1_id, ApprovalDecision::Deny, None)
        .await
        .expect("duplicate response");
    assert_eq!(dup, RequestActionState::AlreadyHandled);

    // Step 3: Respond `deny`.
    let req2_id = wait_for_pending_request(&mut events_rx, PendingRequestKind::Approval).await;
    let st2 = scheduler
        .approvals()
        .respond_approval(
            &req2_id,
            ApprovalDecision::Deny,
            Some("too destructive".to_owned()),
        )
        .await
        .expect("respond deny");
    assert_eq!(st2, RequestActionState::Applied);

    // Step 4: Answer `AskUserQuestion`.
    let q_id = wait_for_pending_request(&mut events_rx, PendingRequestKind::Question).await;
    let st_q = scheduler
        .approvals()
        .answer_question(
            &q_id,
            vec![QuestionAnswer {
                question_id: "env".to_owned(),
                selected: vec!["staging".to_owned()],
                custom_text: None,
            }],
        )
        .await
        .expect("answer question");
    assert_eq!(st_q, RequestActionState::Applied);

    let report = scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("report");
    assert_eq!(report.status, RunStatus::Completed);

    assert_eq!(
        *recorded_outcomes.lock().expect("lock"),
        vec![
            "approval1:AllowForSession:has_perms=true".to_owned(),
            "approval2:Deny".to_owned(),
            "question:answered=true:selected=[\"staging\"]".to_owned(),
        ]
    );

    // --- Part B: Host shutdown rejects blocked approval & question with zero hanging ---
    let shutdown_outcomes = Arc::new(Mutex::new(Vec::<String>::new()));
    let shut_clone = Arc::clone(&shutdown_outcomes);
    let blocking_adapter = Arc::new(MockAdapter::new(
        "mock-block-shutdown",
        Arc::new(move |req, _sink| {
            let shut = Arc::clone(&shut_clone);
            Box::pin(async move {
                if req.prompt == "wait-approval" {
                    let res = req
                        .interactions
                        .request_approval(ApprovalRequest {
                            agent_request_id: None,
                            payload: ApprovalPayload {
                                tool_name: "bash".to_owned(),
                                summary: Some("blocked until shutdown".to_owned()),
                                command: None,
                                input: None,
                                risk_level: None,
                                allows_session_grant: false,
                            },
                            permission_suggestions: None,
                            is_mode_switch: false,
                            forbid_auto_approve: false,
                        })
                        .await?;
                    shut.lock()
                        .expect("lock")
                        .push(format!("approval:{:?}", res.decision));
                } else {
                    let res = req
                        .interactions
                        .request_question(QuestionRequest {
                            agent_request_id: None,
                            questions: vec![QuestionItem {
                                id: "q".to_owned(),
                                header: None,
                                question: "blocked?".to_owned(),
                                multi_select: false,
                                options: vec![],
                            }],
                        })
                        .await?;
                    shut.lock()
                        .expect("lock")
                        .push(format!("question:answered={}", res.answered));
                }
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));
    scheduler.registry().register(blocking_adapter);

    let t_a = harness
        .create_thread(
            "shut-a",
            "mock-block-shutdown",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;
    let t_q = harness
        .create_thread(
            "shut-q",
            "mock-block-shutdown",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;

    let mut rx_shut = scheduler.subscribe_events();
    let _ra = scheduler
        .start_run(StartRunRequest::new(t_a, "wait-approval"))
        .await
        .expect("start a");
    let _rq = scheduler
        .start_run(StartRunRequest::new(t_q, "wait-question"))
        .await
        .expect("start q");

    let mut seen_a = false;
    let mut seen_q = false;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(seen_a && seen_q) {
            if let Ok(HostEvent::RequestPending { request }) = rx_shut.recv().await {
                match request.kind {
                    PendingRequestKind::Approval => seen_a = true,
                    PendingRequestKind::Question => seen_q = true,
                }
            }
        }
    })
    .await
    .expect("both pending requests registered");
    assert_eq!(scheduler.approvals().pending_waiter_count(), 2);

    // Host shutdown MUST unblock both turns immediately without hanging.
    tokio::time::timeout(Duration::from_secs(3), scheduler.shutdown())
        .await
        .expect("scheduler.shutdown must complete promptly without hanging");

    assert_eq!(scheduler.approvals().pending_waiter_count(), 0);
    let mut final_shut = shutdown_outcomes.lock().expect("lock").clone();
    final_shut.sort();
    assert_eq!(
        final_shut,
        vec![
            "approval:Deny".to_owned(),
            "question:answered=false".to_owned(),
        ]
    );

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 4. `is_session_not_found` rule-based 16k handoff, single-retry cap, & parking
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_not_found_triggers_16k_verbatim_handoff_once_and_never_loops_infinitely() {
    let harness = TestHarness::new(false).await;
    let received_prompts = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
    let prompts_clone = Arc::clone(&received_prompts);
    let fail_on_resume_id = Arc::new(Mutex::new(Some("native-stale-1".to_owned())));
    let fail_id_clone = Arc::clone(&fail_on_resume_id);

    let adapter = Arc::new(
        MockAdapter::new(
            "mock-handoff",
            Arc::new(move |req, sink| {
                let prompts = Arc::clone(&prompts_clone);
                Box::pin(async move {
                    prompts
                        .lock()
                        .expect("lock")
                        .push((req.native_session_id.clone(), req.prompt.clone()));
                    let native_id = req
                        .native_session_id
                        .clone()
                        .unwrap_or_else(|| "native-fresh-2".to_owned());
                    sink.emit(AgentEvent::SessionStarted {
                        native_session_id: native_id.clone(),
                        model_id: Some("mock-model-v1".to_owned()),
                    })
                    .await?;
                    sink.emit(AgentEvent::MessageAssistant {
                        text: format!("handled with {native_id}"),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(pigcode_host::agents::TurnOutcome {
                        native_session_id: Some(native_id),
                        ..Default::default()
                    })
                })
            }),
        )
        .with_create_session(Arc::new(move |req| {
            let fail_id = Arc::clone(&fail_id_clone);
            Box::pin(async move {
                let stale = fail_id.lock().expect("lock").clone();
                if stale.is_some() && req.resume_native_session_id == stale {
                    return Err(AgentError::SessionNotFound {
                        native_session_id: req.resume_native_session_id,
                        message: "remote session expired".to_owned(),
                    });
                }
                let next_native = req
                    .resume_native_session_id
                    .unwrap_or_else(|| "native-fresh-2".to_owned());
                Ok(AdapterSessionHandle {
                    session_id: format!("sess_{}", Uuid::new_v4().simple()),
                    native_session_id: Some(next_native),
                    live_only: false,
                })
            })
        })),
    );

    // Second adapter that ALWAYS fails with ACP-style `-32002` session-not-found to prove single-retry cap.
    let always_missing_attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = Arc::clone(&always_missing_attempts);
    let always_missing_adapter = Arc::new(
        MockAdapter::new(
            "mock-always-missing",
            Arc::new(move |_req, _sink| {
                let attempts = Arc::clone(&attempts_clone);
                Box::pin(async move {
                    attempts.fetch_add(1, Ordering::AcqRel);
                    Err(AgentError::Protocol {
                        code: Some(-32002),
                        message: "session not found".to_owned(),
                    })
                })
            }),
        )
        .with_custom_not_found_code(-32002),
    );

    let registry = AgentRegistry::new();
    registry.register(adapter);
    registry.register(always_missing_adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(), // 16k token handoff budget
    );

    let tid = harness
        .create_thread(
            "handoff-thread",
            "mock-handoff",
            PermissionMode::FullAccess,
            false,
        )
        .await;

    // Seed an earlier run so `thread_items` has verbatim history and `agent_sessions` holds `"native-stale-1"`.
    let seed_session = harness
        .storage
        .create_agent_session(pigcode_host::storage::NewAgentSession {
            id: None,
            thread_id: tid.clone(),
            agent_id: "mock-handoff".to_owned(),
            instance_id: Some("inst_mock-handoff".to_owned()),
            native_session_id: Some("native-stale-1".to_owned()),
            cwd: harness.workspace_dir.to_string_lossy().into_owned(),
            status: AgentSessionStatus::Orphaned,
            created_at: None,
        })
        .await
        .expect("seed session");

    harness
        .storage
        .append_event(pigcode_host::storage::NewThreadEvent::new(
            tid.clone(),
            None,
            ThreadEventPayload::MessageUser {
                text: "Implement the parser module".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("seed user");
    harness
        .storage
        .append_event(pigcode_host::storage::NewThreadEvent::new(
            tid.clone(),
            None,
            ThreadEventPayload::MessageAssistant {
                text: "Parser module implemented and verified.".to_owned(),
                parent_tool_use_id: None,
            },
        ))
        .await
        .expect("seed assistant");

    // Run 1: resumes `native-stale-1` -> hits `SessionNotFound` -> auto-handoff & retry once!
    let started = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "Now add edge-case tests"))
        .await
        .expect("start run");
    let report = scheduler
        .wait_for_run(&started.run_id)
        .await
        .expect("report");
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.handoff_retries, 1);

    // Verify old session became `stopped` and new session became `active` with `native-fresh-2`.
    let sessions = harness
        .storage
        .list_agent_sessions(tid.clone())
        .await
        .expect("list sessions");
    assert_eq!(sessions.len(), 2);
    let old = sessions
        .iter()
        .find(|s| s.id == seed_session.id)
        .expect("old session");
    assert_eq!(old.status, AgentSessionStatus::Stopped);
    let fresh = sessions
        .iter()
        .find(|s| s.id != seed_session.id)
        .expect("fresh session");
    assert_eq!(fresh.status, AgentSessionStatus::Active);
    assert_eq!(fresh.native_session_id.as_deref(), Some("native-fresh-2"));

    // Verify `thread_handoffs` audit record and verbatim content within 16k budget.
    let handoffs = harness
        .storage
        .list_thread_handoffs(tid.clone(), Some(HandoffDelivery::Injected))
        .await
        .expect("list handoffs");
    assert_eq!(handoffs.len(), 1);
    assert_eq!(handoffs[0].strategy, HandoffStrategy::FreshSession);
    assert_eq!(handoffs[0].target_run_id.as_ref(), Some(&started.run_id));
    assert_eq!(handoffs[0].selected_item_ids.len(), 2);
    assert!(estimate_tokens(&handoffs[0].text) <= 16_000);
    assert!(handoffs[0].text.contains("Implement the parser module"));
    assert!(
        handoffs[0]
            .text
            .contains("Parser module implemented and verified.")
    );

    // Verify composed prompt sent on retry contains both handoff and current request.
    {
        let prompts = received_prompts.lock().expect("lock");
        assert_eq!(prompts.len(), 1);
        assert!(prompts[0].1.contains("<pigcode_context_handoff>"));
        assert!(prompts[0].1.contains("Implement the parser module"));
        assert!(
            prompts[0]
                .1
                .contains("<current_user_request>\nNow add edge-case tests")
        );
    }

    // Verify `agent.session_handoff` notice event was recorded.
    let page = harness
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: tid.clone(),
            before_seq: None,
            after_seq: None,
            limit: Some(100),
        })
        .await
        .expect("events");
    assert!(page.events.iter().any(|e| matches!(
        &e.payload,
        ThreadEventPayload::Notice { key: Some(k), .. } if k == SESSION_HANDOFF_NOTICE_KEY
    )));

    // --- Part B: Switching to `mock-always-missing` parks `fresh` session & caps retries at 1 ---
    let mut switch_req = StartRunRequest::new(tid.clone(), "trigger persistent not found");
    switch_req.agent_id = Some("mock-always-missing".to_owned());
    let started_fail = scheduler
        .start_run(switch_req)
        .await
        .expect("start failing");
    let fail_report = scheduler
        .wait_for_run(&started_fail.run_id)
        .await
        .expect("fail report");
    assert_eq!(fail_report.status, RunStatus::Failed);
    assert_eq!(fail_report.handoff_retries, 1);
    assert_eq!(
        always_missing_attempts.load(Ordering::Acquire),
        2,
        "must execute initial attempt + strictly 1 retry (never infinite loop)"
    );

    // Previous active session for `mock-handoff` must now be `parked` with `native_session_id` preserved!
    let updated_fresh = harness
        .storage
        .get_agent_session(fresh.id.clone())
        .await
        .expect("get fresh")
        .expect("exists");
    assert_eq!(updated_fresh.status, AgentSessionStatus::Parked);
    assert_eq!(
        updated_fresh.native_session_id.as_deref(),
        Some("native-fresh-2")
    );

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 5. Stall detection (short test threshold, pauses while awaiting approval,
//    resumes timer upon state change)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stall_detector_fires_on_inactivity_and_pauses_during_approval_wait() {
    let harness = TestHarness::new(false).await;

    let adapter = Arc::new(MockAdapter::new(
        "mock-stall",
        Arc::new(|req, sink| {
            Box::pin(async move {
                match req.prompt.as_str() {
                    "pure-stall" => {
                        // Stay silent longer than 100ms stall threshold.
                        tokio::time::sleep(Duration::from_millis(220)).await;
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "finally woke up".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                    "approval-pause-no-stall" => {
                        let _ = req
                            .interactions
                            .request_approval(ApprovalRequest {
                                agent_request_id: None,
                                payload: ApprovalPayload {
                                    tool_name: "bash".to_owned(),
                                    summary: Some("wait for human".to_owned()),
                                    command: None,
                                    input: None,
                                    risk_level: None,
                                    allows_session_grant: false,
                                },
                                permission_suggestions: None,
                                is_mode_switch: false,
                                forbid_auto_approve: false,
                            })
                            .await?;
                        // After resuming from approval, finish promptly before stall_timeout.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "completed promptly after approval".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                    "approval-pause-then-stall" => {
                        let _ = req
                            .interactions
                            .request_approval(ApprovalRequest {
                                agent_request_id: None,
                                payload: ApprovalPayload {
                                    tool_name: "bash".to_owned(),
                                    summary: Some("wait then hang".to_owned()),
                                    command: None,
                                    input: None,
                                    risk_level: None,
                                    allows_session_grant: false,
                                },
                                permission_suggestions: None,
                                is_mode_switch: false,
                                forbid_auto_approve: false,
                            })
                            .await?;
                        // After approval resolves, hang silently longer than stall_timeout!
                        tokio::time::sleep(Duration::from_millis(220)).await;
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "stalled after resume".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                    _ => {}
                }
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig {
            stall_timeout: Duration::from_millis(100),
            ..SchedulerConfig::default()
        },
    );

    // Case A: Pure inactivity triggers `run.stalled`.
    let t1 = harness
        .create_thread(
            "stall-1",
            "mock-stall",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;
    let s1 = scheduler
        .start_run(StartRunRequest::new(t1.clone(), "pure-stall"))
        .await
        .expect("start pure-stall");
    let r1 = scheduler.wait_for_run(&s1.run_id).await.expect("r1");
    assert_eq!(r1.status, RunStatus::Completed);
    assert_eq!(r1.stall_alerts, 1);

    let events1 = harness
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: t1,
            before_seq: None,
            after_seq: None,
            limit: Some(50),
        })
        .await
        .expect("events1");
    assert!(events1.events.iter().any(|e| matches!(
        &e.payload,
        ThreadEventPayload::Notice {
            key: Some(k),
            level: Some(NoticeLevel::Warning),
            ..
        } if k == RUN_STALLED_NOTICE_KEY
    )));

    // Case B: Wait 300ms (3x stall_timeout!) in approval state -> ZERO stall alerts!
    let t2 = harness
        .create_thread(
            "stall-2",
            "mock-stall",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;
    let mut rx2 = scheduler.subscribe_events();
    let s2 = scheduler
        .start_run(StartRunRequest::new(t2, "approval-pause-no-stall"))
        .await
        .expect("start pause-no-stall");
    let req2 = wait_for_pending_request(&mut rx2, PendingRequestKind::Approval).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    scheduler
        .approvals()
        .respond_approval(&req2, ApprovalDecision::AllowOnce, None)
        .await
        .expect("approve");
    let r2 = scheduler.wait_for_run(&s2.run_id).await.expect("r2");
    assert_eq!(r2.status, RunStatus::Completed);
    assert_eq!(
        r2.stall_alerts, 0,
        "stall timer must remain paused while waiting for approval"
    );

    // Case C: Wait 250ms in approval state (paused -> 0 alerts), then stall 220ms after resume -> 1 alert!
    let t3 = harness
        .create_thread(
            "stall-3",
            "mock-stall",
            PermissionMode::ApprovalRequired,
            false,
        )
        .await;
    let mut rx3 = scheduler.subscribe_events();
    let s3 = scheduler
        .start_run(StartRunRequest::new(t3, "approval-pause-then-stall"))
        .await
        .expect("start pause-then-stall");
    let req3 = wait_for_pending_request(&mut rx3, PendingRequestKind::Approval).await;
    tokio::time::sleep(Duration::from_millis(250)).await;
    scheduler
        .approvals()
        .respond_approval(&req3, ApprovalDecision::AllowOnce, None)
        .await
        .expect("approve");
    let r3 = scheduler.wait_for_run(&s3.run_id).await.expect("r3");
    assert_eq!(r3.status, RunStatus::Completed);
    assert_eq!(
        r3.stall_alerts, 1,
        "stall timer must resume counting once approval settles"
    );

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 6. Real child process tree orphan sweep, SIGKILL escalation, & PID reuse guard
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn real_process_tree_orphan_sweep_kills_tree_escalates_sigkill_and_guards_pid_reuse() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    let tmp = tempfile::tempdir().expect("tempdir");
    let profile_dir = tmp.path().join("profile");
    fs::create_dir_all(&profile_dir).expect("mkdir");
    let registry = ProcessTreeRegistry::new(&profile_dir);

    // --- Part A: Root + grandchild process tree terminated cleanly ---
    let mut tree_cmd = StdCommand::new("sh");
    tree_cmd
        .args(["-c", "sleep 60 & echo $!; wait"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_isolated_std_command(&mut tree_cmd);
    let mut tree_child = tree_cmd.spawn().expect("spawn process tree");
    let root_pid = tree_child.id();

    let mut reader = BufReader::new(tree_child.stdout.take().expect("stdout"));
    let mut grandchild_line = String::new();
    reader
        .read_line(&mut grandchild_line)
        .expect("read grandchild pid");
    let grandchild_pid: u32 = grandchild_line
        .trim()
        .parse()
        .expect("parse grandchild pid");

    let record = capture_process_record(
        root_pid,
        Some("sh".to_owned()),
        Some("claude".to_owned()),
        Some("sess_orphan".to_owned()),
        Some("run_orphan".to_owned()),
    )
    .expect("capture root process start_time");
    registry.register_process(record).expect("register process");

    // Verify `agent-processes.json` has POSIX 0o600 permissions.
    let mode = fs::metadata(registry.snapshot_path())
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    // --- Part B: SIGTERM-ignoring process escalates to SIGKILL ---
    let mut stubborn_cmd = StdCommand::new("sh");
    stubborn_cmd
        .args(["-c", "trap '' TERM; echo ready; sleep 60"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_isolated_std_command(&mut stubborn_cmd);
    let mut stubborn_child = stubborn_cmd.spawn().expect("spawn stubborn process");
    let stubborn_pid = stubborn_child.id();

    let mut stubborn_reader = BufReader::new(stubborn_child.stdout.take().expect("stdout"));
    let mut ready_line = String::new();
    stubborn_reader
        .read_line(&mut ready_line)
        .expect("read ready");
    assert_eq!(ready_line.trim(), "ready");

    let stubborn_record = capture_process_record(
        stubborn_pid,
        Some("sh".to_owned()),
        Some("acp".to_owned()),
        None,
        None,
    )
    .expect("capture stubborn start_time");
    registry
        .register_process(stubborn_record)
        .expect("register stubborn");

    // --- Part C: Live unrelated process with mismatched start_time MUST NOT be killed ---
    let mut bystander_cmd = StdCommand::new("sleep");
    bystander_cmd
        .arg("60")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_isolated_std_command(&mut bystander_cmd);
    let mut bystander_child = bystander_cmd.spawn().expect("spawn bystander");
    let bystander_pid = bystander_child.id();
    let real_bystander_start =
        query_process_start_time(bystander_pid).expect("bystander start_time");
    let fake_reused_record =
        TrackedProcessRecord::new(bystander_pid, real_bystander_start.saturating_sub(300));
    registry
        .register_process(fake_reused_record)
        .expect("register mismatched start_time");

    // Run orphan sweep with fast 200ms escalation grace period.
    let report = sweep_orphaned_processes_with_grace(&profile_dir, Duration::from_millis(200))
        .await
        .expect("sweep orphans");

    assert!(
        report.terminated_gracefully.contains(&root_pid)
            || report.killed_forcibly.contains(&root_pid),
        "root orphan pid {root_pid} must be terminated: {report:?}"
    );
    assert!(
        report.killed_forcibly.contains(&stubborn_pid),
        "SIGTERM-ignoring pid {stubborn_pid} must escalate to SIGKILL: {report:?}"
    );
    assert!(
        report.skipped_pid_reused.contains(&bystander_pid),
        "mismatched start_time pid {bystander_pid} must be skipped: {report:?}"
    );

    // Reap our own spawned children and verify grandchild is gone too!
    tree_child.wait().expect("reap tree child");
    stubborn_child.wait().expect("reap stubborn child");

    // Give init/launchd a brief moment to reap the reparented grandchild.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && query_process_start_time(grandchild_pid).is_some() {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        query_process_start_time(grandchild_pid).is_none(),
        "grandchild pid {grandchild_pid} must not survive orphan sweep"
    );

    // Bystander with mismatched start_time MUST still be alive!
    assert!(
        bystander_child.try_wait().expect("try_wait").is_none(),
        "bystander process must remain alive when start_time mismatches (PID reuse guard)"
    );
    bystander_child.kill().expect("cleanup bystander");
    bystander_child.wait().expect("reap bystander");

    // Snapshot file must now be empty.
    assert!(registry.list_tracked().expect("list").is_empty());
}

// ---------------------------------------------------------------------------
// 7. Git baseline/final checkpoint coordination & shared_worktree tracking
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scheduler_captures_baseline_and_final_checkpoints_and_tracks_shared_worktree() {
    let harness = TestHarness::new(true).await;

    // --- Part A: Unshared run computes exact changed_paths without polluting HEAD ---
    let head_before = String::from_utf8_lossy(
        &StdCommand::new("git")
            .current_dir(&harness.workspace_dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse HEAD")
            .stdout,
    )
    .trim()
    .to_owned();

    let adapter = Arc::new(MockAdapter::new(
        "mock-git",
        Arc::new(|req, sink| {
            Box::pin(async move {
                fs::write(req.cwd.join("hello.txt"), "modified by agent\n").expect("modify file");
                fs::write(req.cwd.join("created.txt"), "brand new file\n").expect("create file");
                sink.emit(AgentEvent::MessageAssistant {
                    text: "edited workspace files".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );

    let t1 = harness
        .create_thread("git-single", "mock-git", PermissionMode::FullAccess, false)
        .await;
    let started = scheduler
        .start_run(StartRunRequest::new(t1.clone(), "edit files"))
        .await
        .expect("start");
    let report = scheduler.wait_for_run(&started.run_id).await.expect("rep");

    assert_eq!(report.status, RunStatus::Completed);
    assert!(report.baseline_checkpoint_id.is_some());
    assert!(report.final_checkpoint_id.is_some());
    assert!(!report.shared_worktree);
    let changed = report
        .changed_paths
        .expect("changed_paths for unshared run");
    assert!(changed.contains(&"hello.txt".to_owned()));
    assert!(changed.contains(&"created.txt".to_owned()));

    // Verify DB `checkpoints` and `runs.checkpoint_id`.
    let cps = harness
        .storage
        .list_checkpoints_for_run(t1.clone(), started.run_id.clone())
        .await
        .expect("list checkpoints");
    assert_eq!(cps.len(), 2);
    assert_eq!(cps[0].phase, CheckpointPhase::Baseline);
    assert_eq!(cps[1].phase, CheckpointPhase::Final);
    let run_row = harness
        .storage
        .get_run(started.run_id.clone())
        .await
        .expect("get run")
        .expect("run row");
    assert_eq!(run_row.checkpoint_id, report.final_checkpoint_id);

    // HEAD must remain completely untouched!
    let head_after = String::from_utf8_lossy(
        &StdCommand::new("git")
            .current_dir(&harness.workspace_dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("git rev-parse HEAD")
            .stdout,
    )
    .trim()
    .to_owned();
    assert_eq!(head_before, head_after);

    // --- Part B: Two concurrent runs on the SAME worktree mark `shared_worktree = true` ---
    let overlap_barrier = Arc::new(Barrier::new(2));
    let barrier_clone = Arc::clone(&overlap_barrier);
    let shared_adapter = Arc::new(MockAdapter::new(
        "mock-git-shared",
        Arc::new(move |req, sink| {
            let barrier = Arc::clone(&barrier_clone);
            Box::pin(async move {
                barrier.wait().await;
                fs::write(
                    req.cwd.join(format!("{}.txt", req.run_id.0)),
                    "concurrent edit\n",
                )
                .expect("write");
                sink.emit(AgentEvent::MessageAssistant {
                    text: "concurrent edit done".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));
    scheduler.registry().register(shared_adapter);

    let ta = harness
        .create_thread(
            "git-shared-a",
            "mock-git-shared",
            PermissionMode::FullAccess,
            false,
        )
        .await;
    let tb = harness
        .create_thread(
            "git-shared-b",
            "mock-git-shared",
            PermissionMode::FullAccess,
            false,
        )
        .await;

    let sa = scheduler
        .start_run(StartRunRequest::new(ta, "concurrent a"))
        .await
        .expect("start a");
    let sb = scheduler
        .start_run(StartRunRequest::new(tb, "concurrent b"))
        .await
        .expect("start b");

    let (ra, rb) = tokio::join!(
        scheduler.wait_for_run(&sa.run_id),
        scheduler.wait_for_run(&sb.run_id)
    );
    let ra = ra.expect("ra");
    let rb = rb.expect("rb");
    assert_eq!(ra.status, RunStatus::Completed);
    assert_eq!(rb.status, RunStatus::Completed);
    assert!(
        ra.shared_worktree,
        "overlapping run A must be marked shared_worktree"
    );
    assert!(
        rb.shared_worktree,
        "overlapping run B must be marked shared_worktree"
    );
    assert!(
        ra.changed_paths.is_none() && rb.changed_paths.is_none(),
        "shared_worktree runs must skip single-run changed_paths attribution"
    );

    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 8. Local Streamable HTTP MCP bridge: valid JSON-RPC + DNS rebinding defense
// ---------------------------------------------------------------------------

async fn send_raw_http_request(addr: std::net::SocketAddr, raw_request: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("connect to local MCP bridge");
    stream
        .write_all(raw_request.as_bytes())
        .await
        .expect("write HTTP request");
    stream.shutdown().await.expect("shutdown write half");

    let mut buf = Vec::new();
    stream
        .read_to_end(&mut buf)
        .await
        .expect("read HTTP response");
    let raw_resp = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = raw_resp
        .split_once("\r\n\r\n")
        .expect("valid HTTP response with header separator");
    let status_line = head.lines().next().expect("status line");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code token")
        .parse()
        .expect("numeric status code");
    (status_code, body.to_owned())
}

#[tokio::test]
async fn mcp_http_bridge_serves_thread_read_and_blocks_dns_rebinding_headers() {
    let harness = TestHarness::new(false).await;
    let tid = harness
        .create_thread("mcp-thread", "claude", PermissionMode::FullAccess, false)
        .await;
    harness
        .storage
        .append_event(pigcode_host::storage::NewThreadEvent::new(
            tid.clone(),
            None,
            ThreadEventPayload::MessageUser {
                text: "Read me via MCP".to_owned(),
                attachments: Vec::new(),
                skill_refs: Vec::new(),
            },
        ))
        .await
        .expect("append user event");

    let bridge = McpBridge::start_with_storage(harness.storage.clone(), HostId("local".to_owned()))
        .await
        .expect("start MCP bridge");
    let ep = bridge.endpoint();

    // Must bind strictly to loopback 127.0.0.1 with an ephemeral port and random UUID path.
    assert_eq!(
        ep.addr.ip(),
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
    );
    assert_ne!(ep.addr.port(), 0);
    assert!(ep.path.starts_with("/mcp/"));
    let uuid_part = ep.path.trim_start_matches("/mcp/");
    assert!(Uuid::parse_str(uuid_part).is_ok());

    let claude_cfg = ep.claude_mcp_config_json("pigcode");
    assert_eq!(claude_cfg["mcpServers"]["pigcode"]["url"], ep.url);
    let acp_cfg = ep.acp_mcp_server_json("pigcode");
    assert_eq!(acp_cfg["url"], ep.url);

    let valid_host = format!("127.0.0.1:{}", ep.addr.port());

    // 1. Valid `initialize` without `Origin` (typical CLI client).
    let init_body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    })
    .to_string();
    let (status, resp_body) = send_raw_http_request(
        ep.addr,
        &format!(
            "POST {} HTTP/1.1\r\nHost: {valid_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{init_body}",
            ep.path,
            init_body.len()
        ),
    )
    .await;
    assert_eq!(status, 200);
    let init_json: Value = serde_json::from_str(&resp_body).expect("parse init json");
    assert_eq!(
        init_json["result"]["serverInfo"]["name"],
        "pigcode-mcp-bridge"
    );

    // 2. Valid notification returns HTTP 202 Accepted.
    let notif_body = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    })
    .to_string();
    let (status, _) = send_raw_http_request(
        ep.addr,
        &format!(
            "POST {} HTTP/1.1\r\nHost: {valid_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{notif_body}",
            ep.path,
            notif_body.len()
        ),
    )
    .await;
    assert_eq!(status, 202);

    // 3. Valid `tools/list` and `tools/call` (`thread_read`) with matching loopback `Origin`.
    let list_body = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list"
    })
    .to_string();
    let (status, list_resp) = send_raw_http_request(
        ep.addr,
        &format!(
            "POST {} HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: http://{valid_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
            ep.path,
            list_body.len()
        ),
    )
    .await;
    assert_eq!(status, 200);
    let list_json: Value = serde_json::from_str(&list_resp).expect("parse tools/list");
    assert_eq!(
        list_json["result"]["tools"][0]["name"],
        BUILTIN_TOOL_THREAD_READ
    );

    let call_body = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": BUILTIN_TOOL_THREAD_READ,
            "arguments": { "threadId": tid.0 }
        }
    })
    .to_string();
    let (status, call_resp) = send_raw_http_request(
        ep.addr,
        &format!(
            "POST {} HTTP/1.1\r\nHost: {valid_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{call_body}",
            ep.path,
            call_body.len()
        ),
    )
    .await;
    assert_eq!(status, 200);
    let call_json: Value = serde_json::from_str(&call_resp).expect("parse tools/call");
    assert_eq!(call_json["result"]["isError"], false);
    let tool_text = call_json["result"]["content"][0]["text"]
        .as_str()
        .expect("tool text");
    assert!(tool_text.contains("Read me via MCP"));

    // 4. DNS rebinding attacks: evil `Host`, mismatched port, evil `Origin`, and `null` `Origin` -> 403!
    let evil_host_cases = [
        format!("evil.example.com:{}", ep.addr.port()),
        format!("127.0.0.1.evil.com:{}", ep.addr.port()),
        "127.0.0.1:9999".to_owned(),
        "localhost:9999".to_owned(),
    ];
    for bad_host in evil_host_cases {
        let (code, _) = send_raw_http_request(
            ep.addr,
            &format!(
                "POST {} HTTP/1.1\r\nHost: {bad_host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
                ep.path,
                list_body.len()
            ),
        )
        .await;
        assert_eq!(code, 403, "expected 403 Forbidden for Host: {bad_host}");
    }

    let evil_origin_cases = [
        "http://evil.example.com",
        "https://evil.example.com",
        "http://127.0.0.1:9999",
        "http://localhost:3000",
        "null",
    ];
    for bad_origin in evil_origin_cases {
        let (code, _) = send_raw_http_request(
            ep.addr,
            &format!(
                "POST {} HTTP/1.1\r\nHost: {valid_host}\r\nOrigin: {bad_origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
                ep.path,
                list_body.len()
            ),
        )
        .await;
        assert_eq!(code, 403, "expected 403 Forbidden for Origin: {bad_origin}");
    }

    // 5. Wrong UUID path -> 404 Not Found; GET method -> 405 Method Not Allowed.
    let (wrong_path_code, _) = send_raw_http_request(
        ep.addr,
        &format!(
            "POST /mcp/00000000-0000-0000-0000-000000000000 HTTP/1.1\r\nHost: {valid_host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{list_body}",
            list_body.len()
        ),
    )
    .await;
    assert_eq!(wrong_path_code, 404);

    let (get_code, _) = send_raw_http_request(
        ep.addr,
        &format!(
            "GET {} HTTP/1.1\r\nHost: {valid_host}\r\nConnection: close\r\n\r\n",
            ep.path
        ),
    )
    .await;
    assert_eq!(get_code, 405);

    bridge.shutdown().await;
    harness.storage.shutdown().await.expect("shutdown db");
}

// ---------------------------------------------------------------------------
// 9. Queued run interrupt, mode-switch non-auto-approval, MCP endpoint wiring,
//    and full 16k-token budget truncation through RunScheduler
// ---------------------------------------------------------------------------

#[tokio::test]
async fn queued_run_interrupt_mode_switch_guard_mcp_wiring_and_16k_budget_trimming() {
    let harness = TestHarness::new(false).await;
    let bridge = McpBridge::start_with_storage(harness.storage.clone(), HostId("local".to_owned()))
        .await
        .expect("start MCP bridge");
    let expected_url = bridge.endpoint().url;

    let gate = Arc::new(Notify::new());
    let started = Arc::new(Notify::new());
    let seen_mcp_url = Arc::new(Mutex::new(None::<String>));
    let mode_switch_waited = Arc::new(Mutex::new(false));

    let gate_clone = Arc::clone(&gate);
    let started_clone = Arc::clone(&started);
    let seen_url_clone = Arc::clone(&seen_mcp_url);
    let mode_clone = Arc::clone(&mode_switch_waited);

    let adapter = Arc::new(MockAdapter::new(
        "mock-extra",
        Arc::new(move |req, sink| {
            let gate = Arc::clone(&gate_clone);
            let started = Arc::clone(&started_clone);
            let seen_url = Arc::clone(&seen_url_clone);
            let mode_flag = Arc::clone(&mode_clone);
            Box::pin(async move {
                *seen_url.lock().expect("lock") = req.mcp_endpoint.as_ref().map(|e| e.url.clone());

                if req.prompt == "hold-then-mode-switch" {
                    started.notify_one();
                    gate.notified().await;

                    // Even if tool name is `thread_read`, `is_mode_switch = true` MUST NOT auto-approve!
                    let res = req
                        .interactions
                        .request_approval(ApprovalRequest {
                            agent_request_id: Some("mode-switch-1".to_owned()),
                            payload: ApprovalPayload {
                                tool_name: BUILTIN_TOOL_THREAD_READ.to_owned(),
                                summary: Some("Exit plan mode".to_owned()),
                                command: None,
                                input: None,
                                risk_level: Some("medium".to_owned()),
                                allows_session_grant: false,
                            },
                            permission_suggestions: None,
                            is_mode_switch: true,
                            forbid_auto_approve: true,
                        })
                        .await?;
                    assert!(!res.auto_approved);
                    assert_eq!(res.decision, ApprovalDecision::AllowOnce);
                    *mode_flag.lock().expect("lock") = true;
                }

                sink.emit(AgentEvent::MessageAssistant {
                    text: "extra done".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(adapter);

    let scheduler = RunScheduler::with_runtime_integrations(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
        Some(bridge.endpoint()),
        None,
    );
    let mut events_rx = scheduler.subscribe_events();

    let tid = harness
        .create_thread(
            "extra-thread",
            "mock-extra",
            PermissionMode::FullAccess,
            true,
        )
        .await;

    let r1 = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "hold-then-mode-switch"))
        .await
        .expect("start r1");
    assert_eq!(r1.initial_status, RunStatus::Running);
    started.notified().await;

    // Submit a second run on the same thread -> queued; then interrupt it while STILL queued!
    let r2 = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "cancel-while-queued"))
        .await
        .expect("start r2");
    assert_eq!(r2.initial_status, RunStatus::Queued);

    let subscribed = harness
        .storage
        .get_active_run_for_thread(tid.clone())
        .await
        .unwrap()
        .unwrap();
    let queued_summary = harness
        .storage
        .get_thread(tid.clone())
        .await
        .unwrap()
        .unwrap();

    let intr = scheduler
        .interrupt_run(&tid, Some(&r2.run_id))
        .await
        .expect("interrupt queued run");
    assert!(intr.interrupted);
    assert_eq!(intr.run_id.as_ref(), Some(&r2.run_id));

    let rep2 = scheduler.wait_for_run(&r2.run_id).await.expect("rep2");
    assert_eq!(rep2.status, RunStatus::Interrupted);

    let after_cancel = harness
        .storage
        .get_thread(tid.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        subscribed.id, r1.run_id,
        "a reconnect must target the run that is executing"
    );
    assert_eq!(
        queued_summary.status,
        pigcode_protocol::ThreadStatus::Running
    );
    assert_eq!(after_cancel.status, pigcode_protocol::ThreadStatus::Running);
    assert_eq!(after_cancel.last_run_id.as_ref(), Some(&r1.run_id));

    // Release r1 to hit the `is_mode_switch = true` approval prompt and approve it explicitly.
    gate.notify_one();
    let mode_req_id = wait_for_pending_request(&mut events_rx, PendingRequestKind::Approval).await;
    let st = scheduler
        .approvals()
        .respond_approval(&mode_req_id, ApprovalDecision::AllowOnce, None)
        .await
        .expect("approve mode switch");
    assert_eq!(st, RequestActionState::Applied);

    let rep1 = scheduler.wait_for_run(&r1.run_id).await.expect("rep1");
    assert_eq!(rep1.status, RunStatus::Completed);
    assert!(*mode_switch_waited.lock().expect("lock"));
    assert_eq!(
        seen_mcp_url.lock().expect("lock").as_deref(),
        Some(expected_url.as_str())
    );

    // Verify full 16k-token budget truncation on a large thread via `prepare_fresh_session_handoff`.
    let big_tid = harness
        .create_thread(
            "big-16k-thread",
            "mock-extra",
            PermissionMode::FullAccess,
            false,
        )
        .await;
    let big_chunk = "architecture-context-token-block ".repeat(200); // ~1,650 tokens each
    for i in 0..20 {
        harness
            .storage
            .append_event(pigcode_host::storage::NewThreadEvent::new(
                big_tid.clone(),
                None,
                if i % 2 == 0 {
                    ThreadEventPayload::MessageUser {
                        text: format!("Big turn {i}: {big_chunk}"),
                        attachments: Vec::new(),
                        skill_refs: Vec::new(),
                    }
                } else {
                    ThreadEventPayload::MessageAssistant {
                        text: format!("Big reply {i}: {big_chunk}"),
                        parent_tool_use_id: None,
                    }
                },
            ))
            .await
            .expect("append big event");
    }

    let prepared = pigcode_host::agents::prepare_fresh_session_handoff(
        &harness.storage,
        &pigcode_host::agents::FreshSessionHandoffRequest {
            thread_id: big_tid,
            run_id: RunId("run_big_handoff".to_owned()),
            to_instance_id: Some("inst_mock-extra".to_owned()),
            user_prompt: "Continue work".to_owned(),
            strategy: HandoffStrategy::FreshSession,
            config: pigcode_host::agents::HandoffConfig::default(), // 16,000 token budget
        },
    )
    .await
    .expect("prepare 16k handoff");

    assert!(prepared.bundle.estimated_tokens <= 16_000);
    assert!(prepared.bundle.omitted_count > 0);
    assert!(prepared.bundle.text.contains("Big reply 19:"));
    assert!(!prepared.bundle.text.contains("Big turn 0:"));

    bridge.shutdown().await;
    harness.storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn run_scheduler_steer_run_supports_native_steer_and_non_steerable_fallback() {
    let harness = TestHarness::new(false).await;

    let started_native = Arc::new(Notify::new());
    let gate_native = Arc::new(Notify::new());
    let steered_prompts = Arc::new(Mutex::new(Vec::<String>::new()));

    let started_native_clone = Arc::clone(&started_native);
    let gate_native_clone = Arc::clone(&gate_native);
    let steered_prompts_clone = Arc::clone(&steered_prompts);

    let native_adapter = Arc::new(
        MockAdapter::new(
            "mock-steerable",
            Arc::new(move |_req, sink| {
                let started = Arc::clone(&started_native_clone);
                let gate = Arc::clone(&gate_native_clone);
                Box::pin(async move {
                    started.notify_one();
                    gate.notified().await;
                    sink.emit(AgentEvent::MessageAssistant {
                        text: "steered reply".to_owned(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(pigcode_host::agents::TurnOutcome::default())
                })
            }),
        )
        .with_steer_turn(Arc::new(move |req| {
            let prompts = Arc::clone(&steered_prompts_clone);
            Box::pin(async move {
                prompts.lock().expect("lock").push(req.prompt);
                Ok(true)
            })
        })),
    );

    let started_plain = Arc::new(Notify::new());
    let gate_plain = Arc::new(Notify::new());
    let started_plain_clone = Arc::clone(&started_plain);
    let gate_plain_clone = Arc::clone(&gate_plain);

    let plain_adapter = Arc::new(MockAdapter::new(
        "mock-plain",
        Arc::new(move |_req, sink| {
            let started = Arc::clone(&started_plain_clone);
            let gate = Arc::clone(&gate_plain_clone);
            Box::pin(async move {
                started.notify_one();
                gate.notified().await;
                sink.emit(AgentEvent::MessageAssistant {
                    text: "plain reply".to_owned(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(pigcode_host::agents::TurnOutcome::default())
            })
        }),
    ));

    let registry = AgentRegistry::new();
    registry.register(native_adapter);
    registry.register(plain_adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );
    let mut events_rx = scheduler.subscribe_events();

    let native_tid = harness
        .create_thread(
            "steer-native",
            "mock-steerable",
            PermissionMode::FullAccess,
            false,
        )
        .await;
    let plain_tid = harness
        .create_thread(
            "steer-plain",
            "mock-plain",
            PermissionMode::FullAccess,
            false,
        )
        .await;

    // 1. Steering an idle thread returns `steered: false, run_id: None`.
    let idle_res = scheduler
        .steer_run(SteerRunRequest::new(native_tid.clone(), "too early"))
        .await
        .expect("idle steer");
    assert!(!idle_res.steered);
    assert!(idle_res.run_id.is_none());

    // 2. Native steerable adapter delivers mid-turn prompt and broadcasts `MessageUser`.
    let r_native = scheduler
        .start_run(StartRunRequest::new(native_tid.clone(), "initial task"))
        .await
        .expect("start native run");
    started_native.notified().await;

    let steer_ok = scheduler
        .steer_run(SteerRunRequest::new(
            native_tid.clone(),
            "switch to plan B now",
        ))
        .await
        .expect("native steer");
    assert!(steer_ok.steered);
    assert_eq!(steer_ok.run_id.as_ref(), Some(&r_native.run_id));
    assert_eq!(
        steered_prompts.lock().expect("lock").as_slice(),
        &["switch to plan B now".to_owned()]
    );

    // Wait for broadcasted `MessageUser` event for the steered message.
    let mut saw_steered_user_event = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(HostEvent::ThreadEvent { event })) =
            tokio::time::timeout(Duration::from_millis(200), events_rx.recv()).await
            && event.thread_id == native_tid
            && matches!(
                event.payload,
                ThreadEventPayload::MessageUser { ref text, .. }
                    if text == "switch to plan B now"
            )
        {
            saw_steered_user_event = true;
            break;
        }
    }
    assert!(
        saw_steered_user_event,
        "native steer must persist & broadcast MessageUser"
    );

    gate_native.notify_one();
    let rep_native = scheduler
        .wait_for_run(&r_native.run_id)
        .await
        .expect("native completion");
    assert_eq!(rep_native.status, RunStatus::Completed);

    // 3. Non-steerable adapter returns `steered: false` with active `run_id` and no extra user event.
    let r_plain = scheduler
        .start_run(StartRunRequest::new(plain_tid.clone(), "plain initial"))
        .await
        .expect("start plain run");
    started_plain.notified().await;

    let steer_fallback = scheduler
        .steer_run(SteerRunRequest::new(plain_tid.clone(), "fallback steer"))
        .await
        .expect("plain steer");
    assert!(!steer_fallback.steered);
    assert_eq!(steer_fallback.run_id.as_ref(), Some(&r_plain.run_id));

    gate_plain.notify_one();
    let rep_plain = scheduler
        .wait_for_run(&r_plain.run_id)
        .await
        .expect("plain completion");
    assert_eq!(rep_plain.status, RunStatus::Completed);

    let plain_events = harness
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: plain_tid,
            after_seq: None,
            before_seq: None,
            limit: Some(50),
        })
        .await
        .expect("list plain events");
    let plain_user_texts: Vec<&str> = plain_events
        .events
        .iter()
        .filter_map(|e| match &e.payload {
            ThreadEventPayload::MessageUser { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(plain_user_texts, vec!["plain initial"]);

    harness.storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn run_scheduler_rewind_fork_and_compact_sync_workspace_timeline_and_agent_context() {
    let harness = TestHarness::new(true).await;
    let seen_prompts = Arc::new(Mutex::new(Vec::<(Option<String>, String)>::new()));
    let seen_prompts_clone = Arc::clone(&seen_prompts);

    let seen_compactions = Arc::new(Mutex::new(Vec::<(Option<String>, Option<String>)>::new()));
    let seen_compactions_clone = Arc::clone(&seen_compactions);

    let adapter = Arc::new(
        MockAdapter::new(
            "mock-p02",
            Arc::new(move |req, sink| {
                let seen = Arc::clone(&seen_prompts_clone);
                Box::pin(async move {
                    seen.lock()
                        .expect("lock")
                        .push((req.native_session_id.clone(), req.prompt.clone()));
                    if req.prompt.contains("WRITE_V1") {
                        fs::write(req.cwd.join("demo.txt"), "version-1\n").expect("write v1");
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "Done writing version-1".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    } else if req.prompt.contains("WRITE_V2_BAD") {
                        fs::write(req.cwd.join("demo.txt"), "version-2-bad\n").expect("write v2");
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "Done writing version-2-bad".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    } else {
                        sink.emit(AgentEvent::MessageAssistant {
                            text: format!(
                                "Handled: {}",
                                req.prompt.chars().take(40).collect::<String>()
                            ),
                            parent_tool_use_id: None,
                        })
                        .await?;
                    }
                    Ok(pigcode_host::agents::TurnOutcome::default())
                })
            }),
        )
        .with_compaction(
            AgentCompactionSupport {
                supported: true,
                supports_instructions: true,
            },
            Arc::new(move |req, sink| {
                let seen = Arc::clone(&seen_compactions_clone);
                Box::pin(async move {
                    seen.lock()
                        .expect("lock")
                        .push((req.native_session_id.clone(), req.instructions.clone()));
                    sink.emit(AgentEvent::ContextCompacted {
                        pre_tokens: Some(48_000),
                        post_tokens: Some(9_200),
                        summary: None,
                        usage_fresh: true,
                    })
                    .await?;
                    Ok(pigcode_host::agents::TurnOutcome {
                        native_session_id: req.native_session_id,
                        final_text: None,
                        stop_reason: Some("compacted".to_owned()),
                        dispose_after_turn: false,
                        usage: None,
                    })
                })
            }),
        ),
    );

    let no_focus_adapter = Arc::new(
        MockAdapter::new(
            "mock-no-focus",
            Arc::new(|_req, sink| {
                Box::pin(async move {
                    sink.emit(AgentEvent::MessageAssistant {
                        text: "ready".to_owned(),
                        parent_tool_use_id: None,
                    })
                    .await?;
                    Ok(pigcode_host::agents::TurnOutcome::default())
                })
            }),
        )
        .with_compaction(
            AgentCompactionSupport {
                supported: true,
                supports_instructions: false,
            },
            Arc::new(|req, sink| {
                Box::pin(async move {
                    sink.emit(AgentEvent::ContextCompacted {
                        pre_tokens: None,
                        post_tokens: None,
                        summary: None,
                        usage_fresh: false,
                    })
                    .await?;
                    Ok(pigcode_host::agents::TurnOutcome {
                        native_session_id: req.native_session_id,
                        ..Default::default()
                    })
                })
            }),
        ),
    );

    let registry = AgentRegistry::new();
    registry.register(adapter);
    registry.register(no_focus_adapter);

    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );
    let mut events_rx = scheduler.subscribe_events();

    let tid = harness
        .create_thread("p02-thread", "mock-p02", PermissionMode::FullAccess, false)
        .await;

    // 1. Turn 1 writes `version-1`; Turn 2 writes `version-2-bad`.
    let r1 = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "Step 1: WRITE_V1"))
        .await
        .expect("start r1");
    assert_eq!(
        scheduler.wait_for_run(&r1.run_id).await.unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(
        fs::read_to_string(harness.workspace_dir.join("demo.txt")).unwrap(),
        "version-1\n"
    );

    let r2 = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "Step 2: WRITE_V2_BAD"))
        .await
        .expect("start r2");
    assert_eq!(
        scheduler.wait_for_run(&r2.run_id).await.unwrap().status,
        RunStatus::Completed
    );
    assert_eq!(
        fs::read_to_string(harness.workspace_dir.join("demo.txt")).unwrap(),
        "version-2-bad\n"
    );

    let events_before = harness
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: tid.clone(),
            after_seq: None,
            before_seq: None,
            limit: Some(100),
        })
        .await
        .expect("query events");
    let turn2_user_seq = events_before
        .events
        .iter()
        .find_map(|ev| match &ev.payload {
            ThreadEventPayload::MessageUser { text, .. } if text.contains("WRITE_V2_BAD") => {
                Some(ev.seq)
            }
            _ => None,
        })
        .expect("turn 2 user seq");

    // 2. Rewind before Turn 2 with `restore_code = true` -> restores disk to `version-1`,
    //    truncates events/items, stops stale session, and broadcasts `HostEvent::ThreadRewound`.
    let rewind_res = scheduler
        .rewind_thread(&tid, turn2_user_seq, true, None)
        .await
        .expect("rewind thread");
    assert!(rewind_res.rewound);
    assert!(rewind_res.code_restored);
    assert!(rewind_res.removed_events > 0);
    assert!(rewind_res.latest_seq < turn2_user_seq);
    assert_eq!(
        fs::read_to_string(harness.workspace_dir.join("demo.txt")).unwrap(),
        "version-1\n",
        "workspace file must roll back to pre-Turn-2 baseline checkpoint"
    );

    let mut saw_rewound_event = false;
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(
            ev,
            HostEvent::ThreadRewound { ref thread_id, before_seq, .. }
                if thread_id == &tid && before_seq == turn2_user_seq
        ) {
            saw_rewound_event = true;
        }
    }
    assert!(saw_rewound_event, "must broadcast HostEvent::ThreadRewound");

    let sessions_after_rewind = harness
        .storage
        .list_agent_sessions(tid.clone())
        .await
        .expect("list sessions");
    assert!(
        sessions_after_rewind
            .iter()
            .all(|s| s.status == AgentSessionStatus::Stopped),
        "all stale native sessions must be stopped after rewind"
    );

    // 3. Sending a revised Turn 2 starts a brand-new native session with clean Turn 1 handoff
    //    and ZERO mention of the rewound `WRITE_V2_BAD` turn!
    let r2_revised = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "Step 2 revised clean"))
        .await
        .expect("start r2 revised");
    assert_eq!(
        scheduler
            .wait_for_run(&r2_revised.run_id)
            .await
            .unwrap()
            .status,
        RunStatus::Completed
    );
    {
        let prompts = seen_prompts.lock().expect("lock");
        let (_, revised_prompt) = prompts.last().expect("revised prompt recorded");
        assert!(
            revised_prompt.contains("Done writing version-1"),
            "fresh post-rewind session must automatically inherit Turn 1 context"
        );
        assert!(
            !revised_prompt.contains("WRITE_V2_BAD"),
            "fresh post-rewind session must NOT see rewound Turn 2"
        );
    }

    // 4. Fork thread through Turn 1 only -> child thread inherits Turn 1 and omits Turn 2 revised.
    let fork_res = scheduler
        .fork_thread(&tid, Some(turn2_user_seq - 1), Some("实验分支".into()))
        .await
        .expect("fork thread");
    assert_eq!(fork_res.thread.title, "实验分支");
    assert!(fork_res.copied_events > 0);
    let forked_tid = fork_res.thread.id.clone();
    let r_fork = scheduler
        .start_run(StartRunRequest::new(
            forked_tid.clone(),
            "Try alternative B",
        ))
        .await
        .expect("start forked run");
    assert_eq!(
        scheduler.wait_for_run(&r_fork.run_id).await.unwrap().status,
        RunStatus::Completed
    );
    {
        let prompts = seen_prompts.lock().expect("lock");
        let (_, fork_prompt) = prompts.last().expect("fork prompt recorded");
        assert!(fork_prompt.contains("Done writing version-1"));
        assert!(!fork_prompt.contains("Step 2 revised clean"));
    }

    // 5. Native asynchronous compaction (`compact_thread_run`):
    //    invokes `adapter.compact_turn` against the existing native session ID (never kills it),
    //    emits `context-compacted` notice with pre -> post tokens, persists reduced context usage,
    //    and creates ZERO fake user bubbles or Git checkpoints!
    let native_id_before_compact = harness
        .storage
        .list_agent_sessions(tid.clone())
        .await
        .expect("list sessions")
        .into_iter()
        .rev()
        .find(|s| s.status == AgentSessionStatus::Active)
        .and_then(|s| s.native_session_id)
        .expect("active native session before compact");

    let mut compact_req = CompactThreadRequest::new(tid.clone());
    compact_req.instructions = Some("只保留 demo.txt 的变更结论".into());
    let (compact_res, compact_run_id) = scheduler
        .compact_thread_run(compact_req)
        .await
        .expect("compact thread");
    assert!(compact_res.compacted);
    assert_eq!(compact_res.mode, "native");
    let compact_run_id = compact_run_id.expect("native compaction must spawn an async run");
    assert!(compact_run_id.0.starts_with("run_compact_"));

    let compact_report = scheduler
        .wait_for_run(&compact_run_id)
        .await
        .expect("compact run completion");
    assert_eq!(compact_report.status, RunStatus::Completed);
    assert!(
        compact_report.baseline_checkpoint_id.is_none()
            && compact_report.final_checkpoint_id.is_none(),
        "compaction run must NOT capture Git checkpoints"
    );
    {
        let calls = seen_compactions.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].0.as_deref(),
            Some(native_id_before_compact.as_str())
        );
        assert_eq!(calls[0].1.as_deref(), Some("只保留 demo.txt 的变更结论"));
    }

    let post_compact_events = harness
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: tid.clone(),
            after_seq: None,
            before_seq: None,
            limit: Some(200),
        })
        .await
        .expect("query events after compact");
    assert!(
        post_compact_events.events.iter().any(|ev| {
            ev.run_id.as_ref() == Some(&compact_run_id)
                && matches!(
                    &ev.payload,
                    ThreadEventPayload::Notice {
                        key: Some(k),
                        message,
                        ..
                    } if k == "context-compacted" && message.contains("48.0K → 9.2K tokens")
                )
        }),
        "native compaction must persist context-compacted notice with real token delta"
    );
    assert!(
        !post_compact_events.events.iter().any(|ev| {
            ev.run_id.as_ref() == Some(&compact_run_id)
                && matches!(ev.payload, ThreadEventPayload::MessageUser { .. })
        }),
        "compaction run must NOT insert a fake user message bubble"
    );

    let post_compact_usage = harness
        .storage
        .get_thread_context_usage(tid.clone())
        .await
        .expect("get context usage")
        .expect("persisted post-compaction context usage");
    assert_eq!(post_compact_usage.context_used_tokens, 9_200);

    // Next normal prompt turn continues on the EXACT SAME native session ID!
    let r_after_compact = scheduler
        .start_run(StartRunRequest::new(tid.clone(), "Continue after compact"))
        .await
        .expect("start after compact");
    assert_eq!(
        scheduler
            .wait_for_run(&r_after_compact.run_id)
            .await
            .unwrap()
            .status,
        RunStatus::Completed
    );
    {
        let prompts = seen_prompts.lock().expect("lock");
        let (resumed_native_id, _) = prompts.last().expect("post-compact prompt");
        assert_eq!(
            resumed_native_id.as_deref(),
            Some(native_id_before_compact.as_str()),
            "native compaction must preserve the native session instead of killing it"
        );
    }

    // 6. Agents where `supports_instructions == false` (Codex / OpenCode / Antigravity) must
    //    reject focus instructions cleanly while succeeding on bare `/compact` (and clearing stale usage).
    let no_focus_tid = harness
        .create_thread(
            "no-focus-thread",
            "mock-no-focus",
            PermissionMode::FullAccess,
            false,
        )
        .await;
    let noop_res = scheduler
        .compact_thread(CompactThreadRequest::new(no_focus_tid.clone()))
        .await
        .expect("noop compact before session exists");
    assert!(!noop_res.compacted);
    assert_eq!(noop_res.mode, "noop");

    let nf_turn = scheduler
        .start_run(StartRunRequest::new(no_focus_tid.clone(), "hello"))
        .await
        .expect("start nf turn");
    assert_eq!(
        scheduler
            .wait_for_run(&nf_turn.run_id)
            .await
            .unwrap()
            .status,
        RunStatus::Completed
    );
    let mut bad_focus_req = CompactThreadRequest::new(no_focus_tid.clone());
    bad_focus_req.instructions = Some("should be rejected".into());
    let focus_err = scheduler
        .compact_thread(bad_focus_req)
        .await
        .expect_err("must reject focus instructions when supports_instructions == false");
    assert!(matches!(focus_err, SchedulerError::InvalidRequest(_)));

    let (ok_nf, ok_nf_run) = scheduler
        .compact_thread_run(CompactThreadRequest::new(no_focus_tid.clone()))
        .await
        .expect("bare compact on no-focus adapter");
    assert!(ok_nf.compacted);
    let ok_nf_run = ok_nf_run.expect("run id");
    assert_eq!(
        scheduler.wait_for_run(&ok_nf_run).await.unwrap().status,
        RunStatus::Completed
    );
    let cleared_usage = harness
        .storage
        .get_thread_context_usage(no_focus_tid)
        .await
        .expect("get cleared usage")
        .expect("cleared usage row");
    assert_eq!(cleared_usage.context_used_tokens, 0);

    harness.storage.shutdown().await.expect("shutdown db");
}

#[tokio::test]
async fn desktop_and_browser_endpoints_are_issued_by_the_scheduler_and_expire_with_the_turn() {
    use pigcode_host::capabilities::{CompiledMcpTransport, McpScanRoots, SkillScanRoots};
    use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
    use pigcode_protocol::methods::McpToggleParams;

    let dir = tempfile::tempdir().unwrap();
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = dir.path().join("profile");
    cfg.db_path = None;
    let mut options = HostStartOptions::new(cfg);
    options.lan_config_override = Some(None);
    options.mcp_scan_roots_override = Some(McpScanRoots::default());
    options.skill_scan_roots_override = Some(SkillScanRoots::default());
    let (tx, mut turns) = tokio::sync::mpsc::unbounded_channel();
    let resume = Arc::new(tokio::sync::Notify::new());
    let release = Arc::clone(&resume);
    let adapter = MockAdapter::new(
        "fixture-browser",
        Arc::new(move |_, _| {
            let release = release.clone();
            Box::pin(async move {
                release.notified().await;
                Ok(Default::default())
            })
        }),
    )
    .with_create_session(Arc::new(move |request| {
        let endpoints = ["builtin:browser-use", "builtin:computer-use"].map(|id| {
            let server = request
                .compiled_mcp
                .iter()
                .find(|server| server.id == id)
                .unwrap();
            let CompiledMcpTransport::Http { url, .. } = &server.transport else {
                panic!("expected HTTP transport")
            };
            url.clone()
        });
        tx.send(endpoints).unwrap();
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: request.host_session_id,
                native_session_id: None,
                live_only: false,
            })
        })
    }));
    options.extra_adapters.push(Arc::new(adapter));
    options.computer_use_backend_override =
        Some(Arc::new(pigcode_computer_use::StubPlatformBackend));
    let mut host = HostRuntime::start_with_options(options).await.unwrap();
    for id in ["builtin:browser-use", "builtin:computer-use"] {
        host.mcp_manager()
            .unwrap()
            .toggle(
                McpToggleParams {
                    id: id.into(),
                    enabled: true,
                    project_id: None,
                },
                None,
            )
            .unwrap();
    }
    let storage = host.storage().unwrap();
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "Browser".into(),
            root_path: dir.path().display().to_string(),
            created_at: None,
        })
        .await
        .unwrap();
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "Browser".into(),
            default_agent_id: "fixture-browser".into(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap();
    let scheduler = host.scheduler().unwrap();
    let mut req = StartRunRequest::new(thread.id.clone(), "test run context");
    req.enable_checkpoints = Some(false);
    let started = scheduler.start_run(req).await.unwrap();
    let [endpoint, desktop] = tokio::time::timeout(Duration::from_secs(10), turns.recv())
        .await
        .unwrap()
        .unwrap();
    let url = url::Url::parse(&endpoint).unwrap();
    let addr = host.mcp_endpoint().unwrap().addr;
    let body=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"browser_check_url","arguments":{"url":"https://example.com","threadId":thread.id,"runId":started.run_id}}}).to_string();
    let request = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",
        url.path(),
        addr,
        body.len(),
        body
    );
    let (status, body) = send_raw_http_request(addr, &request).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["result"]["isError"],
        false
    );
    let other_route = request.replace(url.path(), url.path().strip_suffix("/browser-use").unwrap());
    assert_eq!(send_raw_http_request(addr, &other_route).await.0, 404);
    let desktop_url = url::Url::parse(&desktop).unwrap();
    let desktop_body=json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"computer_permissions","arguments":{}}}).to_string();
    let desktop_request = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",
        desktop_url.path(),
        addr,
        desktop_body.len(),
        desktop_body
    );
    let (code, response) = send_raw_http_request(addr, &desktop_request).await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&response).unwrap()["result"]["isError"],
        false
    );
    for (path, bad) in [
        (desktop_url.path(), "browser-use"),
        (url.path(), "computer-use"),
    ] {
        let base = path.rsplit_once('/').unwrap().0;
        let wrong = desktop_request.replace(desktop_url.path(), &format!("{base}/{bad}"));
        assert_eq!(send_raw_http_request(addr, &wrong).await.0, 404);
    }
    // Finish the adapter turn while a real desktop batch owns the desktop lease.
    let batch=json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"computer_run",
        "arguments":{"actions":[{"action":"wait","duration_ms":1},{"action":"wait","duration_ms":30000},
            {"action":"cursor_position"}]}}}).to_string();
    let pending = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{}",
        desktop_url.path(),
        addr,
        batch.len(),
        batch
    );
    let pending = tokio::spawn(async move { send_raw_http_request(addr, &pending).await });
    let audit = dir.path().join("profile/logs/computer-use-audit.jsonl");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !std::fs::read_to_string(&audit)
            .unwrap_or_default()
            .contains("\"wait\"")
        {
            assert!(!pending.is_finished(), "batch exited before first action");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("first step audited");
    resume.notify_one();
    scheduler.wait_for_run(&started.run_id).await.unwrap();
    let (status, _) = tokio::time::timeout(Duration::from_secs(3), pending)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, 403);
    assert!(
        !std::fs::read_to_string(audit)
            .unwrap()
            .contains("cursor_position")
    );
    assert_eq!(send_raw_http_request(addr, &request).await.0, 404);
    assert_eq!(send_raw_http_request(addr, &desktop_request).await.0, 404);
    // A client can send valid headers and its JSON body in separate writes.
    // It must still receive the expired-route response on a closing connection.
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (headers, body) = desktop_request.split_once("\r\n\r\n").unwrap();
        let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
        socket
            .write_all(format!("{headers}\r\n\r\n").as_bytes())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), socket.readable())
                .await
                .is_err()
        );
        socket.write_all(body.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(Duration::from_secs(3), socket.read_to_string(&mut response))
            .await
            .unwrap()
            .unwrap();
        assert!(response.starts_with("HTTP/1.1 404 Not Found"));
    }
    host.shutdown().await;
}

#[tokio::test]
async fn disabled_builtin_ui_mcp_cannot_be_mounted_via_prompt_substring_and_enabled_reuses_fingerprint()
 {
    use pigcode_host::capabilities::{McpScanRoots, SkillScanRoots};
    use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
    use pigcode_protocol::methods::McpToggleParams;

    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = dir.path().join("profile");
    cfg.db_path = None;
    let mut options = HostStartOptions::new(cfg);
    options.lan_config_override = Some(None);
    options.mcp_scan_roots_override = Some(McpScanRoots::default());
    options.skill_scan_roots_override = Some(SkillScanRoots::default());

    let (tx, mut seen) =
        tokio::sync::mpsc::unbounded_channel::<(Vec<String>, String, Option<String>)>();
    let adapter = MockAdapter::new(
        "fixture-skill-bu",
        Arc::new(move |_, _| Box::pin(async move { Ok(Default::default()) })),
    )
    .with_create_session(Arc::new(move |request| {
        let ids: Vec<String> = request
            .compiled_mcp
            .iter()
            .map(|server| server.id.clone())
            .collect();
        let browser_url = request
            .compiled_mcp
            .iter()
            .find(|s| s.id == "builtin:browser-use")
            .and_then(|s| match &s.transport {
                pigcode_host::capabilities::CompiledMcpTransport::Http { url, .. } => {
                    Some(url.clone())
                }
                _ => None,
            });
        drop(tx.send((ids, request.capabilities_fingerprint.clone(), browser_url)));
        Box::pin(async move {
            Ok(AdapterSessionHandle {
                session_id: request.host_session_id,
                native_session_id: None,
                live_only: false,
            })
        })
    }));
    options.extra_adapters.push(Arc::new(adapter));
    options.computer_use_backend_override =
        Some(Arc::new(pigcode_computer_use::StubPlatformBackend));
    let mut host = HostRuntime::start_with_options(options).await.unwrap();

    // Explicitly toggle builtin:browser-use OFF (builtin:computer-use is OFF by default).
    host.mcp_manager()
        .unwrap()
        .toggle(
            McpToggleParams {
                id: "builtin:browser-use".into(),
                enabled: false,
                project_id: None,
            },
            None,
        )
        .unwrap();

    let storage = host.storage().unwrap();
    let project = storage
        .create_project(NewProject {
            id: None,
            name: "SkillAutoMount".into(),
            root_path: dir.path().display().to_string(),
            created_at: None,
        })
        .await
        .unwrap();
    let thread = storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: None,
            title: "SkillAutoMount".into(),
            default_agent_id: "fixture-skill-bu".into(),
            default_instance_id: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: false,
            pinned: false,
            created_at: None,
        })
        .await
        .unwrap();

    let scheduler = host.scheduler().unwrap();
    // P0-6: Raw prompt substrings MUST NOT bypass Host MCP disable settings.
    let mut req = StartRunRequest::new(
        thread.id.clone(),
        "请使用 $browser-use 和 $computer-use 以及 $pigcode-browser-use 和 $pigcode-computer-use 打开 https://example.com",
    );
    req.enable_checkpoints = Some(false);
    let started = scheduler.start_run(req).await.unwrap();
    scheduler.wait_for_run(&started.run_id).await.unwrap();

    let (mounted, _, _) = seen.recv().await.expect("adapter create_session called");
    assert!(
        !mounted
            .iter()
            .any(|id| id == "builtin:browser-use" || id == "builtin:computer-use"),
        "disabled built-in UI MCP must never be mounted via prompt substring, got {mounted:?}"
    );

    // P1 3.1.1: Once explicitly enabled, consecutive runs on the same thread must preserve both
    // the thread-stable subroute URL and `mcp_fingerprint` (no per-run `|ui-run:` cache busting).
    host.mcp_manager()
        .unwrap()
        .toggle(
            McpToggleParams {
                id: "builtin:browser-use".into(),
                enabled: true,
                project_id: None,
            },
            None,
        )
        .unwrap();

    let mut req1 = StartRunRequest::new(thread.id.clone(), "turn 1");
    req1.enable_checkpoints = Some(false);
    let r1 = scheduler.start_run(req1).await.unwrap();
    scheduler.wait_for_run(&r1.run_id).await.unwrap();
    let (m1, fp1, url1) = seen.recv().await.expect("turn 1 session");
    assert!(m1.iter().any(|id| id == "builtin:browser-use"));
    assert!(
        !fp1.contains("|ui-run:"),
        "fingerprint must not contain run_id: {fp1}"
    );
    assert!(url1.is_some());

    let mut req2 = StartRunRequest::new(thread.id.clone(), "turn 2");
    req2.enable_checkpoints = Some(false);
    let r2 = scheduler.start_run(req2).await.unwrap();
    scheduler.wait_for_run(&r2.run_id).await.unwrap();
    let (m2, fp2, url2) = seen.recv().await.expect("turn 2 session");
    assert!(m2.iter().any(|id| id == "builtin:browser-use"));
    assert_eq!(fp1, fp2, "mcp_fingerprint must remain stable across turns");
    assert_eq!(
        url1, url2,
        "thread-scoped browser subroute URL must remain stable across turns"
    );

    host.shutdown().await;
}

#[tokio::test]
async fn stream_handoff_keeps_run_revisions_and_separates_subagent_output() {
    let harness = TestHarness::new(false).await;
    let registry = AgentRegistry::new();
    let attempts = AtomicUsize::new(0);
    registry.register(Arc::new(MockAdapter::new(
        "stream",
        Arc::new(move |_, sink| {
            let first = attempts.fetch_add(1, Ordering::Relaxed) == 0;
            Box::pin(async move {
                if first {
                    sink.emit(AgentEvent::Delta {
                        kind: DeltaKind::Reasoning,
                        delta: "first".into(),
                        tool_id: None,
                        parent_tool_use_id: None,
                    })
                    .await?;
                    return Err(AgentError::SessionNotFound {
                        native_session_id: None,
                        message: "resume failed".into(),
                    });
                }
                sink.emit(AgentEvent::Delta {
                    kind: DeltaKind::Text,
                    delta: "parent".into(),
                    tool_id: None,
                    parent_tool_use_id: None,
                })
                .await?;
                for kind in [DeltaKind::Text, DeltaKind::Reasoning] {
                    sink.emit(AgentEvent::Delta {
                        kind,
                        delta: "nested".into(),
                        tool_id: None,
                        parent_tool_use_id: Some("child".into()),
                    })
                    .await?;
                }
                sink.emit(AgentEvent::MessageAssistant {
                    text: "child reply".into(),
                    parent_tool_use_id: Some("child".into()),
                })
                .await?;
                sink.emit(AgentEvent::MessageAssistant {
                    text: "parent reply".into(),
                    parent_tool_use_id: None,
                })
                .await?;
                Ok(Default::default())
            })
        }),
    )));
    let scheduler = RunScheduler::new(
        harness.storage.clone(),
        harness.checkpoints.clone(),
        registry,
        SchedulerConfig::default(),
    );
    let thread = harness
        .create_thread("handoff", "stream", PermissionMode::ApprovalRequired, false)
        .await;
    let mut events = scheduler.subscribe_events();
    let run = scheduler
        .start_run(StartRunRequest::new(thread.clone(), "stream"))
        .await
        .unwrap();
    let report = scheduler.wait_for_run(&run.run_id).await.unwrap();
    assert_eq!(report.status, RunStatus::Completed);
    assert_eq!(report.handoff_retries, 1);
    let mut chunks = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let HostEvent::ThreadDelta {
            revision,
            delta,
            run_id,
            ..
        } = event
        {
            assert_eq!(run_id, run.run_id);
            chunks.push((revision, delta));
        }
    }
    assert_eq!(chunks, [(1, "first".to_owned()), (2, "parent".to_owned())]);
    let history = harness
        .storage
        .history_events(thread, None, None)
        .await
        .unwrap();
    assert!(history.events.iter().any(|event| matches!(
        &event.payload, ThreadEventPayload::MessageAssistant {text, parent_tool_use_id: Some(id)}
        if text == "child reply" && id == "child"
    )));
    harness.storage.shutdown().await.unwrap();
}

#[tokio::test]
async fn thread_reports_waiting_run_before_fifo_queue_even_with_identical_timestamps() {
    use pigcode_host::storage::{NewRun, RunStatusUpdate};

    let harness = TestHarness::new(false).await;
    let thread = harness
        .create_thread("queued", "mock", PermissionMode::ApprovalRequired, false)
        .await;
    let db = &harness.storage;
    for (name, status) in [
        ("running", RunStatus::WaitingApproval),
        ("q1", RunStatus::Queued),
        ("q2", RunStatus::Queued),
    ] {
        db.create_run(NewRun {
            id: Some(RunId(name.into())),
            thread_id: thread.clone(),
            agent_session_id: "mock".into(),
            status,
            started_at: Some("2026-12-01T12:00:00Z".into()),
        })
        .await
        .unwrap();
    }
    for name in ["running", "q1", "q2"] {
        let active = db
            .get_active_run_for_thread(thread.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(active.id.0, name);
        let summary = db.get_thread(thread.clone()).await.unwrap().unwrap();
        assert_eq!(summary.last_run_id.as_ref(), Some(&active.id));
        assert_eq!(summary.status, active.status.to_thread_status());
        db.update_run_status(
            active.id,
            RunStatusUpdate {
                status: RunStatus::Interrupted,
                completed_at: None,
                error_code: None,
                error_message: None,
                checkpoint_id: None,
            },
        )
        .await
        .unwrap();
    }
    assert!(
        db.get_active_run_for_thread(thread)
            .await
            .unwrap()
            .is_none()
    );
    harness.storage.shutdown().await.unwrap();
}
