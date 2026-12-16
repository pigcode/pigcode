//! Comprehensive Real-World Multi-Agent Subagent Audit & Live E2E Suite (`#[ignore]`).
//!
//! Exercises the FULL production `HostRuntime` + `DesktopRpcDispatcher` + `McpBridge` +
//! `DelegationSubsystem` + real `claude`, `codex`, and `opencode` CLIs against a self-contained
//! temporary Rust repository (or an explicit `PIGCODE_LIVE_AUDIT_REPO` checkout), using an
//! optional `PIGCODE_LIVE_AUDIT_MODEL` override.
//!
//! Run explicitly with:
//! ```bash
//! cargo test -p pigcode-host --test live_subagent_audit -- --ignored --nocapture --test-threads=1
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use pigcode_host::storage::ThreadEventsQuery;
use pigcode_host::{HostConfig, HostRuntime, HostStartOptions};
use pigcode_protocol::domain::{
    ApprovalDecision, CommandId, DelegatedTaskStatus, HostEvent, PendingRequestKind,
    PermissionMode, ProjectId, RequestId, ThreadEventPayload, ThreadId, ThreadStatus,
};
use pigcode_protocol::methods::{
    ProjectAddParams, ProjectAddResult, RunInterruptParams, RunRespondApprovalParams,
    RunRespondApprovalResult, RunStartParams, RunStartResult, ThreadCreateParams,
    ThreadCreateResult, ThreadListSubagentsParams, ThreadListSubagentsResult, desktop_only, shared,
};
use pigcode_protocol::rpc::{RpcMessage, RpcRequest};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::sleep;
use uuid::Uuid;

fn configured_test_model() -> Option<String> {
    std::env::var("PIGCODE_LIVE_AUDIT_MODEL")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn prepare_audit_repo() -> (PathBuf, Option<tempfile::TempDir>) {
    if let Ok(custom) = std::env::var("PIGCODE_LIVE_AUDIT_REPO") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let path = PathBuf::from(trimmed);
            reset_audit_repo(&path);
            return (path, None);
        }
    }

    let tmp = tempfile::tempdir().expect("create temp audit repo");
    let repo = tmp.path().to_path_buf();
    std::fs::create_dir_all(repo.join("src")).expect("create src dir");
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"audit-commerce\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        repo.join("src/lib.rs"),
        r#"pub fn calculate_total_cents(prices: &[u32], discount_percent: u32) -> u32 {
    let mut sum = 0u32;
    for p in prices {
        sum += *p;
    }
    sum * (100 - discount_percent) / 100
}

pub fn max_price(prices: &[u32]) -> u32 {
    let mut best = prices[0];
    for p in &prices[1..] {
        if *p > best {
            best = *p;
        }
    }
    best
}
"#,
    )
    .expect("write src/lib.rs");
    run_git(&repo, &["init", "-b", "main"]);
    run_git(&repo, &["config", "user.email", "audit@pigcode.local"]);
    run_git(&repo, &["config", "user.name", "Pigcode Audit"]);
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "initial audit fixture"]);
    (repo, Some(tmp))
}

fn prepare_profile_dir() -> (PathBuf, Option<tempfile::TempDir>) {
    if let Ok(custom) = std::env::var("PIGCODE_LIVE_AUDIT_PROFILE_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return (PathBuf::from(trimmed), None);
        }
    }
    let tmp = tempfile::tempdir().expect("create temp live audit profile dir");
    let dir = tmp.path().to_path_buf();
    (dir, Some(tmp))
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} in {} failed: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn git_status_porcelain(dir: &Path) -> String {
    run_git(dir, &["status", "--porcelain"])
        .lines()
        .map(str::trim)
        // Ignore ambient external Claude plugin state dirs (e.g. ~/.claude oh-my-claudecode hook `.omc/`).
        .filter(|line| !line.is_empty() && !line.ends_with(".omc/") && !line.contains(" .omc/"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn reset_audit_repo(repo: &Path) {
    assert!(
        repo.join("Cargo.toml").exists(),
        "expected audit-commerce repo at {}",
        repo.display()
    );
    // Prune any leftover subagent worktrees from prior runs.
    let wt_list = run_git(repo, &["worktree", "list", "--porcelain"]);
    for line in wt_list.lines() {
        if let Some(path_str) = line.strip_prefix("worktree ") {
            let wt_path = PathBuf::from(path_str.trim());
            if wt_path != repo {
                let _ignored = Command::new("git")
                    .current_dir(repo)
                    .args(["worktree", "remove", "--force", path_str.trim()])
                    .output();
            }
        }
    }
    let branches = run_git(repo, &["branch", "--list", "subagent/*"]);
    for line in branches.lines() {
        let br = line
            .trim()
            .trim_start_matches("* ")
            .trim_start_matches("+ ");
        if !br.is_empty() {
            let _ignored = Command::new("git")
                .current_dir(repo)
                .args(["branch", "-D", br])
                .output();
        }
    }
    let _ = run_git(repo, &["reset", "--hard", "HEAD"]);
    let _ = run_git(repo, &["clean", "-fdx"]);
}

fn seed_audit_profile(profile_dir: &Path, model_override: Option<&str>) {
    let _ignored = std::fs::remove_dir_all(profile_dir);
    std::fs::create_dir_all(profile_dir).expect("create live audit profile dir");

    let mut claude_inst = json!({
        "agentId": "claude",
        "instanceId": "claude",
        "displayName": "Claude Code",
        "enabled": true,
        "env": {},
        "extra": {},
        "launchArgs": []
    });
    let mut codex_inst = json!({
        "agentId": "codex",
        "instanceId": "codex",
        "displayName": "Codex",
        "enabled": true,
        "env": {},
        "extra": {},
        "launchArgs": []
    });
    if let Some(m) = model_override {
        claude_inst["defaultModelId"] = json!(m);
        codex_inst["defaultModelId"] = json!(m);
    }

    let mut reviewer_profile = json!({
        "id": "reviewer",
        "name": "Reviewer",
        "description": "只读代码审查：检查正确性、边界条件、并发安全、性能与可维护性，按严重度分级给出修复建议。",
        "systemPrompt": "You are a read-only code Reviewer subagent. Audit correctness, edge cases, concurrency/security bugs, performance bottlenecks, and missing tests. NEVER modify files, NEVER write plan files, and NEVER call ExitPlanMode. Return your complete review directly as your final response with exact file paths and line numbers.",
        "targetAgentId": "claude",
        "targetInstanceId": "claude",
        "isolation": "shared",
        "readOnly": true,
        "permissionMode": "plan",
        "allowedTools": ["Read", "Grep", "Glob"],
        "enabled": true,
        "builtin": true
    });
    if let Some(m) = model_override {
        reviewer_profile["targetModelId"] = json!(m);
    }

    let settings = json!({
        "agents.instances": [claude_inst, codex_inst],
        "delegation.subagents": [
            {
                "id": "explore",
                "name": "Explore",
                "description": "只读代码探索：快速搜索目录结构、追踪调用链、梳理上下文与风险，绝不修改文件。",
                "systemPrompt": "You are a read-only Explore subagent. Rapidly inspect files, trace call graphs, and gather concrete code evidence with file paths and line numbers. NEVER modify, create, or delete files, and NEVER call ExitPlanMode or write plan files; return a concise, structured summary directly in your final response.",
                "isolation": "shared",
                "readOnly": true,
                "permissionMode": "plan",
                "allowedTools": ["Read", "Grep", "Glob"],
                "enabled": true,
                "builtin": true
            },
            reviewer_profile,
            {
                "id": "general",
                "name": "General",
                "description": "通用执行子代理：独立完成功能实现、重构、测试补全与问题修复，默认使用隔离 Git Worktree。",
                "systemPrompt": "You are an autonomous General subagent. Implement the assigned subtask cleanly, run relevant verification tests, keep changes focused on your scope, and return a clear summary of edits and verification results.",
                "isolation": "worktree",
                "readOnly": false,
                "enabled": true,
                "builtin": true
            },
            {
                "id": "customrustfixer",
                "name": "RustFixer",
                "description": "Rust 缺陷修复与单元测试专家，在独立 Worktree 隔离修改并运行 cargo test",
                "systemPrompt": "You are a Rust engineering specialist in an isolated git worktree. Fix bugs with safe checked arithmetic and clean validation, add comprehensive cargo unit tests, run cargo test to confirm 100% pass, and report exact changes in Chinese.",
                "targetAgentId": "claude",
                "targetInstanceId": "claude",
                "targetModelId": model_override,
                "isolation": "worktree",
                "readOnly": false,
                "permissionMode": "full-access",
                "allowedTools": ["Read", "Grep", "Glob", "Edit", "Write", "Bash", "TodoWrite"],
                "enabled": true,
                "builtin": false
            }
        ]
    });
    std::fs::write(
        profile_dir.join("settings.json"),
        serde_json::to_string_pretty(&settings).unwrap(),
    )
    .expect("write settings.json");
}

async fn rpc_call<P: Serialize, R: DeserializeOwned>(
    runtime: &HostRuntime,
    method: &str,
    params: &P,
) -> R {
    let rpc = runtime.desktop_rpc().expect("desktop rpc");
    let req = RpcRequest::new(
        format!("req_{}", Uuid::new_v4().simple()),
        method,
        Some(serde_json::to_value(params).expect("serialize params")),
    );
    match rpc.dispatch_local(req).await {
        RpcMessage::Success(ok) => {
            serde_json::from_value(ok.result).expect("deserialize rpc success")
        }
        RpcMessage::Failure(fail) => {
            panic!(
                "RPC `{method}` failed: {:?} - {}",
                fail.error.code, fail.error.message
            );
        }
        other => panic!("unexpected RPC reply for `{method}`: {other:?}"),
    }
}

async fn rpc_call_value(runtime: &HostRuntime, method: &str, params: Value) -> Value {
    let rpc = runtime.desktop_rpc().expect("desktop rpc");
    let req = RpcRequest::new(
        format!("req_{}", Uuid::new_v4().simple()),
        method,
        Some(params),
    );
    match rpc.dispatch_local(req).await {
        RpcMessage::Success(ok) => ok.result,
        RpcMessage::Failure(fail) => {
            panic!(
                "RPC `{method}` failed: {:?} - {}",
                fail.error.code, fail.error.message
            );
        }
        other => panic!("unexpected RPC reply for `{method}`: {other:?}"),
    }
}

async fn list_subagents(
    runtime: &HostRuntime,
    thread_id: &ThreadId,
) -> Vec<pigcode_protocol::DelegatedTaskView> {
    let res: ThreadListSubagentsResult = rpc_call(
        runtime,
        shared::THREAD_LIST_SUBAGENTS,
        &ThreadListSubagentsParams {
            thread_id: thread_id.clone(),
        },
    )
    .await;
    res.tasks
}

async fn fetch_all_events(
    runtime: &HostRuntime,
    thread_id: &ThreadId,
) -> Vec<pigcode_protocol::ThreadEvent> {
    let storage = runtime.storage().expect("storage");
    storage
        .query_events(ThreadEventsQuery {
            thread_id: thread_id.clone(),
            before_seq: None,
            after_seq: None,
            limit: Some(500),
        })
        .await
        .expect("query_events")
        .events
}

async fn is_thread_active(runtime: &HostRuntime, thread_id: &ThreadId) -> bool {
    let storage = runtime.storage().expect("storage");
    let Ok(Some(th)) = storage.get_thread(thread_id.clone()).await else {
        return false;
    };
    matches!(
        th.status,
        ThreadStatus::Queued | ThreadStatus::Running | ThreadStatus::WaitingApproval
    )
}

async fn wait_for_thread_and_subagents_settled(
    runtime: &HostRuntime,
    thread_id: &ThreadId,
    min_subagents: usize,
    require_wakeup: bool,
    timeout: Duration,
) -> (
    Vec<pigcode_protocol::DelegatedTaskView>,
    Vec<pigcode_protocol::ThreadEvent>,
) {
    let deadline = Instant::now() + timeout;
    let mut stable_idle_since: Option<Instant> = None;

    loop {
        let tasks = list_subagents(runtime, thread_id).await;
        let events = fetch_all_events(runtime, thread_id).await;

        let parent_active = is_thread_active(runtime, thread_id).await;
        let any_child_active = tasks.iter().any(|t| !t.status.is_terminal());

        let has_enough_subagents = tasks.len() >= min_subagents;
        let has_wakeup_completed = if !require_wakeup {
            true
        } else {
            // Check at least one wakeup user message followed by a completed assistant run.
            let wakeup_seq = events.iter().find_map(|ev| match &ev.payload {
                ThreadEventPayload::MessageUser { text, .. }
                    if text.contains("[子代理完成通知]") =>
                {
                    Some(ev.seq)
                }
                _ => None,
            });
            wakeup_seq.is_some_and(|wseq| {
                events.iter().any(|ev| {
                    ev.seq > wseq && matches!(ev.payload, ThreadEventPayload::RunCompleted { .. })
                })
            })
        };

        let all_settled =
            !parent_active && !any_child_active && has_enough_subagents && has_wakeup_completed;

        if all_settled {
            let now = Instant::now();
            match stable_idle_since {
                Some(since) if now.duration_since(since) >= Duration::from_millis(1200) => {
                    return (tasks, events);
                }
                None => stable_idle_since = Some(now),
                _ => {}
            }
        } else {
            stable_idle_since = None;
        }

        if Instant::now() >= deadline {
            eprintln!(
                "TIMEOUT waiting for thread {} to settle: parent_active={parent_active}, any_child_active={any_child_active}, tasks={}, has_wakeup={has_wakeup_completed}",
                thread_id.0,
                tasks.len()
            );
            for t in &tasks {
                eprintln!(
                    "  task {} ({}) agent={} model={:?} status={:?} err={:?}",
                    t.id, t.title, t.target_agent_id, t.target_model_id, t.status, t.error_message
                );
            }
            return (tasks, events);
        }
        sleep(Duration::from_millis(400)).await;
    }
}

fn extract_last_assistant_text(events: &[pigcode_protocol::ThreadEvent]) -> String {
    events
        .iter()
        .rev()
        .find_map(|ev| match &ev.payload {
            ThreadEventPayload::MessageAssistant { text, .. } if !text.trim().is_empty() => {
                Some(text.clone())
            }
            _ => None,
        })
        .unwrap_or_default()
}

fn count_subagent_timeline_pairs(events: &[pigcode_protocol::ThreadEvent]) -> (usize, usize) {
    let started = events
        .iter()
        .filter(|e| matches!(e.payload, ThreadEventPayload::SubagentStarted { .. }))
        .count();
    let completed = events
        .iter()
        .filter(|e| matches!(e.payload, ThreadEventPayload::SubagentCompleted { .. }))
        .count();
    (started, completed)
}

#[tokio::test]
#[ignore = "Real live multi-agent subagent audit against claude/codex/opencode CLIs"]
async fn real_world_comprehensive_subagent_audit() {
    let test_model = configured_test_model();
    let (repo, _repo_guard) = prepare_audit_repo();
    let (profile_dir, _profile_guard) = prepare_profile_dir();
    seed_audit_profile(&profile_dir, test_model.as_deref());

    let mut cfg = HostConfig::local_default();
    cfg.profile_dir = profile_dir.clone();
    cfg.db_path = None;
    cfg.display_name = "Live Subagent Audit Host".to_owned();
    let mut opts = HostStartOptions::new(cfg);
    opts.orphan_sweep_grace = Duration::from_millis(500);
    opts.shutdown_grace = Duration::from_secs(2);

    let mut runtime = HostRuntime::start_with_options(opts)
        .await
        .expect("start real HostRuntime");

    // Probe installed agents via real Desktop RPC `agent.list`.
    let agent_list = rpc_call_value(&runtime, desktop_only::AGENT_LIST, json!({})).await;
    let agents = agent_list
        .get("instances")
        .or_else(|| agent_list.get("agents"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    println!("=== DISCOVERED AGENTS ({}) ===", agents.len());
    let mut has_opencode = false;
    for a in &agents {
        let id = a.get("id").and_then(Value::as_str).unwrap_or("");
        let aid = a.get("agentId").and_then(Value::as_str).unwrap_or("");
        let enabled = a.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let avail = a.get("available").and_then(Value::as_bool).unwrap_or(false);
        let def_model = a.get("defaultModelId").and_then(Value::as_str);
        println!(
            "  - id={id} agentId={aid} enabled={enabled} available={avail} defaultModel={def_model:?}"
        );
        if (id.contains("opencode") || aid.contains("opencode")) && enabled && avail {
            has_opencode = true;
        }
    }

    // Add real audit-commerce project via Desktop RPC.
    let proj_res: ProjectAddResult = rpc_call(
        &runtime,
        desktop_only::PROJECT_ADD,
        &ProjectAddParams {
            root_path: repo.to_string_lossy().into_owned(),
            name: Some("audit-commerce".to_owned()),
        },
    )
    .await;
    let project_id: ProjectId = proj_res.project.id;
    println!(
        "=== PROJECT READY: {} ({}) ===",
        project_id.0,
        repo.display()
    );

    let start_from: u8 = std::env::var("PIGCODE_AUDIT_FROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);

    let storage = runtime.storage().expect("storage");

    // =========================================================================
    // SCENARIO 1: Plain-language 3-Subagent Parallel Audit (NO @, NO /)
    // =========================================================================
    if start_from <= 1 {
        println!(
            "\n==================== SCENARIO 1: Plain-Language 3-Subagent Parallel Audit ===================="
        );
        let s1_start = Instant::now();
        let s1_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: Some(false),
            text: "使用3个只读子代理（全部使用 profile=\"Explore\" 或 profile=\"Reviewer\"，async 并行模式，不修改任何文件，每个子代理简洁汇报≤150字）分别分析：1）src/lib.rs 导出结构；2）src/pricing.rs 核心缺陷；3）src/ledger.rs 与 src/inventory.rs 核心缺陷。全部完成后简洁汇总给我。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        let (s1_tasks, s1_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s1_thread.thread.id,
            3,
            true,
            Duration::from_secs(240),
        )
        .await;
        let (s1_started, s1_completed) = count_subagent_timeline_pairs(&s1_events);
        let s1_dirty = git_status_porcelain(&repo);
        let s1_answer = extract_last_assistant_text(&s1_events);
        let s1_wakeup_count = s1_events
        .iter()
        .filter(|e| {
            matches!(&e.payload, ThreadEventPayload::MessageUser { text, .. } if text.contains("[子代理完成通知]"))
        })
        .count();
        println!(
            "[S1] elapsed={:.1}s tasks={} wakeups={s1_wakeup_count} timeline=({s1_started} started, {s1_completed} completed) repo_dirty={:?}",
            s1_start.elapsed().as_secs_f32(),
            s1_tasks.len(),
            s1_dirty
        );
        for t in &s1_tasks {
            println!(
                "  - task={} title={:?} agent={} model={:?} status={:?} steps={:?} tokens={:?} dur={:?}ms",
                t.id,
                t.title,
                t.target_agent_id,
                t.target_model_id,
                t.status,
                t.step_count,
                t.total_tokens,
                t.duration_ms
            );
        }
        println!(
            "[S1] final answer snippet: {}",
            s1_answer.chars().take(240).collect::<String>()
        );
        assert!(
            s1_tasks.len() >= 3,
            "S1 expected >= 3 parallel subagents, got {}",
            s1_tasks.len()
        );
        assert_eq!(
            s1_wakeup_count, 1,
            "S1 COHORT BARRIER CHECK: 3 parallel siblings launched in 1 turn must wake parent ONCE (got {s1_wakeup_count})"
        );
        assert!(
            s1_tasks
                .iter()
                .all(|t| t.status == DelegatedTaskStatus::Completed),
            "S1 expected all subagents Completed"
        );
        if let Some(ref expected_model) = test_model {
            assert!(
                s1_tasks
                    .iter()
                    .all(|t| t.target_model_id.as_deref() == Some(expected_model.as_str())),
                "S1 expected all auto-inherited/profile subagents to use {expected_model}"
            );
        }
        assert_eq!(
            s1_started, s1_completed,
            "S1 timeline SubagentStarted/Completed mismatch"
        );
        assert!(
            s1_dirty.is_empty(),
            "S1 HARD READ-ONLY CHECK FAILED: read-only subagents left dirty files in repo: {s1_dirty}"
        );
        assert!(
            !s1_answer.is_empty(),
            "S1 parent must synthesize final report"
        );
        println!("[S1] PASS");
    }

    // =========================================================================
    // SCENARIO 2A & 3: Cross-Agent Claude -> Codex + Multi-Turn `task_message`
    // =========================================================================
    if start_from <= 3 {
        println!(
            "\n==================== SCENARIO 2A: Cross-Agent Claude Code -> Codex ===================="
        );
        let s2a_start = Instant::now();
        let s2a_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::AutoAcceptEdits,
            plan_mode: Some(false),
            text: "请使用 delegate_task 委派给 Codex（target_agent_id=\"codex\", isolation=\"shared\", permission_mode=\"plan\"）只读审查 src/pricing.rs 中的折扣、溢出与税费计算缺陷，请子代理精简输出（≤180字，带行号）。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        let (s2a_tasks, s2a_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s2a_thread.thread.id,
            1,
            true,
            Duration::from_secs(200),
        )
        .await;
        println!(
            "[S2A] elapsed={:.1}s tasks={} answer_snippet={}",
            s2a_start.elapsed().as_secs_f32(),
            s2a_tasks.len(),
            extract_last_assistant_text(&s2a_events)
                .chars()
                .take(200)
                .collect::<String>()
        );
        assert_eq!(s2a_tasks.len(), 1, "S2A expected 1 Codex subagent");
        assert_eq!(s2a_tasks[0].target_agent_id, "codex");
        assert_eq!(s2a_tasks[0].status, DelegatedTaskStatus::Completed);
        let s2a_task_id = s2a_tasks[0].id.clone();
        let s2a_child_tid = s2a_tasks[0].child_thread_id.clone();
        println!(
            "[S2A] PASS (task_id={s2a_task_id}, child_thread={})",
            s2a_child_tid.0
        );

        // Scenario 3: Multi-Turn Follow-up via `task_message` on the SAME Codex subagent in AutoAcceptEdits mode!
        println!(
            "\n==================== SCENARIO 3: Multi-Turn task_message Follow-Up ===================="
        );
        let s3_start = Instant::now();
        let _s3_run: RunStartResult = rpc_call(
        &runtime,
        shared::RUN_START,
        &RunStartParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            thread_id: s2a_thread.thread.id.clone(),
            text: format!(
                "不要新建子代理！请务必调用 task_message(task_id=\"{s2a_task_id}\") 向刚才那个子代理继续追问：请针对它刚才提到的溢出与优惠券上限缺陷，给出 2 个简洁的 #[test] 单元测试函数名与核心断言。"
            ),
            instance_id: Some("claude".to_owned()),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: Some(PermissionMode::AutoAcceptEdits),
            plan_mode: Some(false),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        // Wait until a SECOND `[子代理完成通知]` wakeup completes on s2a_thread!
        let s3_deadline = Instant::now() + Duration::from_secs(150);
        loop {
            let tasks = list_subagents(&runtime, &s2a_thread.thread.id).await;
            let events = fetch_all_events(&runtime, &s2a_thread.thread.id).await;
            let wakeup_seqs: Vec<u64> = events
                .iter()
                .filter_map(|e| match &e.payload {
                    ThreadEventPayload::MessageUser { text, .. }
                        if text.contains("[子代理完成通知]") =>
                    {
                        Some(e.seq)
                    }
                    _ => None,
                })
                .collect();
            let second_done = wakeup_seqs.len() >= 2
                && events.iter().any(|e| {
                    e.seq > wakeup_seqs[1]
                        && matches!(e.payload, ThreadEventPayload::RunCompleted { .. })
                });
            let idle = !is_thread_active(&runtime, &s2a_thread.thread.id).await
                && tasks.iter().all(|t| t.status.is_terminal());
            if second_done && idle {
                let child_events = fetch_all_events(&runtime, &s2a_child_tid).await;
                let child_assistant_msgs = child_events
                    .iter()
                    .filter(|e| matches!(e.payload, ThreadEventPayload::MessageAssistant { .. }))
                    .count();
                let (started, completed) = count_subagent_timeline_pairs(&events);
                println!(
                    "[S3] elapsed={:.1}s tasks={} child_assistant_turns={} timeline=({started} started, {completed} completed)",
                    s3_start.elapsed().as_secs_f32(),
                    tasks.len(),
                    child_assistant_msgs
                );
                assert_eq!(
                    tasks.len(),
                    1,
                    "S3 must reuse existing task without spawning a duplicate"
                );
                assert!(
                    child_assistant_msgs >= 2,
                    "S3 child thread must have >= 2 assistant turns"
                );
                assert_eq!(started, completed, "S3 timeline started/completed mismatch");
                assert!(
                    started >= 2,
                    "S3 follow-up task_message must emit a fresh turn-2 SubagentStarted row"
                );
                break;
            }
            assert!(
                Instant::now() < s3_deadline,
                "S3 timed out waiting for task_message follow-up"
            );
            sleep(Duration::from_millis(400)).await;
        }
        println!("[S3] PASS");
    }

    // =========================================================================
    // SCENARIO 2B: Cross-Agent Codex -> Claude Code (`Reviewer` profile)
    // =========================================================================
    if start_from <= 2 {
        println!(
            "\n==================== SCENARIO 2B: Cross-Agent Codex -> Claude Code ===================="
        );
        let s2b_start = Instant::now();
        let s2b_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "codex".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: Some(false),
            text: "请使用 delegate_task 工具委派给 Claude Code（profile=\"Reviewer\", target_agent_id=\"claude\"）只读审查 src/ledger.rs 的余额溢出、自转与零金额边界缺陷（要求简洁输出≤180字），收到子代理结果后简洁汇总给我。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        let (s2b_tasks, s2b_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s2b_thread.thread.id,
            1,
            true,
            Duration::from_secs(200),
        )
        .await;
        println!(
            "[S2B] elapsed={:.1}s tasks={} answer_snippet={}",
            s2b_start.elapsed().as_secs_f32(),
            s2b_tasks.len(),
            extract_last_assistant_text(&s2b_events)
                .chars()
                .take(200)
                .collect::<String>()
        );
        assert!(
            !s2b_tasks.is_empty(),
            "S2B expected Codex parent to spawn Claude Code child"
        );
        assert_eq!(s2b_tasks[0].target_agent_id, "claude");
        assert_eq!(s2b_tasks[0].status, DelegatedTaskStatus::Completed);
        println!("[S2B] PASS");
    }

    // =========================================================================
    // SCENARIO 4: Isolated Git Worktree Real Code Fix + `cargo test`
    // =========================================================================
    if start_from <= 4 {
        println!(
            "\n==================== SCENARIO 4: Isolated Git Worktree Bugfix & cargo test ===================="
        );
        let s4_start = Instant::now();
        let s4_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: Some(false),
            text: "请使用 delegate_task 委派给 RustFixer（profile=\"RustFixer\", isolation=\"worktree\"）在独立 Git Worktree 中修复 src/pricing.rs（使用饱和/检查算术防止溢出、PercentOff 限制 0..=100、FixedOffCents 上限不超过 subtotal、折后计税并四舍五入）和 src/inventory.rs（校验 qty==0、合并批次中重复 SKU 数量后先验证再扣减确保原子性），补充完整 #[cfg(test)] 单元测试并跑通 cargo test，最后告诉我修改内容与分支名。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        let (s4_tasks, s4_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s4_thread.thread.id,
            1,
            true,
            Duration::from_secs(240),
        )
        .await;
        assert_eq!(s4_tasks.len(), 1, "S4 expected 1 worktree subagent");
        let wt_task = &s4_tasks[0];
        assert_eq!(wt_task.status, DelegatedTaskStatus::Completed);
        assert_eq!(wt_task.isolation, "worktree");
        let wt_branch = wt_task
            .worktree_branch
            .as_deref()
            .expect("S4 worktree_branch must be populated");
        assert!(
            wt_branch.starts_with("subagent/"),
            "expected subagent/* branch, got {wt_branch}"
        );
        let wt_id = wt_task.worktree_id.clone().expect("S4 worktree_id");
        let wt_rec = storage
            .get_worktree(wt_id)
            .await
            .expect("get_worktree")
            .expect("worktree row");
        let wt_dir = PathBuf::from(wt_rec.cwd.unwrap_or(wt_rec.path));
        // Verify main repo stayed 100% CLEAN!
        let main_dirty = git_status_porcelain(&repo);
        assert!(
            main_dirty.is_empty(),
            "S4 ISOLATION VIOLATION: main repo was modified by worktree subagent: {main_dirty}"
        );
        // Verify real code edits + passing `cargo test` inside the isolated worktree!
        let wt_diff = run_git(&wt_dir, &["diff", "--stat"]);
        let wt_log = run_git(&wt_dir, &["log", "-1", "--oneline"]);
        let cargo_test = Command::new("cargo")
            .current_dir(&wt_dir)
            .args(["test", "--", "--nocapture"])
            .output()
            .expect("run cargo test in worktree");
        let wakeup_has_wt_meta = s4_events.iter().any(|e| match &e.payload {
            ThreadEventPayload::MessageUser { text, .. } => {
                text.contains("worktree_branch=\"subagent/") && text.contains("worktree_path=\"")
            }
            _ => false,
        });
        println!(
            "[S4] elapsed={:.1}s branch={wt_branch} dir={} wakeup_has_wt_meta={wakeup_has_wt_meta}\n  diff:\n{wt_diff}  last_commit={wt_log}  cargo_test_ok={}",
            s4_start.elapsed().as_secs_f32(),
            wt_dir.display(),
            cargo_test.status.success()
        );
        assert!(
            wakeup_has_wt_meta,
            "S4 wakeup XML must include worktree_branch and worktree_path"
        );
        assert!(
            !wt_diff.trim().is_empty()
                || wt_log.contains("fix")
                || !git_status_porcelain(&wt_dir).is_empty(),
            "S4 expected real code changes inside isolated worktree"
        );
        assert!(
            cargo_test.status.success(),
            "S4 cargo test in isolated worktree failed:\n{}",
            String::from_utf8_lossy(&cargo_test.stderr)
        );
        println!("[S4] PASS");
    }

    // =========================================================================
    // SCENARIO 5: Bounded `mode = "wait"` Inline Settlement & Timeline Integrity
    // =========================================================================
    if start_from <= 5 {
        println!(
            "\n==================== SCENARIO 5: Bounded Synchronous mode=\"wait\" ===================="
        );
        let s5_start = Instant::now();
        let s5_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: Some(false),
            text: "请使用 delegate_task(mode=\"wait\", timeout_ms=45000, profile=\"Explore\") 同步委派一个只读子代理统计 src/ 下有几个 .rs 文件并列出公开函数名，直接汇总给我。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
        let (s5_tasks, s5_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s5_thread.thread.id,
            1,
            false,
            Duration::from_secs(120),
        )
        .await;
        let (s5_started, s5_completed) = count_subagent_timeline_pairs(&s5_events);
        let s5_wakeup_count = s5_events
        .iter()
        .filter(|e| matches!(&e.payload, ThreadEventPayload::MessageUser { text, .. } if text.contains("[子代理完成通知]")))
        .count();
        println!(
            "[S5] elapsed={:.1}s tasks={} timeline=({s5_started} started, {s5_completed} completed) wakeups={s5_wakeup_count}",
            s5_start.elapsed().as_secs_f32(),
            s5_tasks.len()
        );
        assert_eq!(s5_tasks.len(), 1);
        assert_eq!(s5_tasks[0].status, DelegatedTaskStatus::Completed);
        assert_eq!(
            s5_started, s5_completed,
            "S5 FIX #2 CHECK: mode=wait must emit matching SubagentCompleted so timeline never hangs as spinner!"
        );
        println!("[S5] PASS");
    }

    // =========================================================================
    // SCENARIO 6: Permission Clamping & Human-Only Approval Escalation
    // =========================================================================
    println!(
        "\n==================== SCENARIO 6: Permission Clamping & Approval Escalation ===================="
    );
    let s6_start = Instant::now();
    let mut events_rx = runtime.desktop_rpc().expect("rpc").subscribe_events();
    let s6_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: Some(false),
            text: "请使用 delegate_task（mode=\"async\", target_agent_id=\"claude\", isolation=\"shared\", permission_mode=\"full-access\"，不要传 Explore/Reviewer profile）委派一个子代理在工作区新建文件 `approval_probe.txt`，内容为 `pigcode-approval-verified`，完成后回复结果。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;

    // Watch for a child Approval request and approve it via Desktop RPC (simulating Main-Chat Card!).
    let mut saw_child_approval = false;
    let mut approved_req_id: Option<RequestId> = None;
    let s6_deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < s6_deadline {
        if let Ok(Ok(HostEvent::RequestPending { request })) =
            tokio::time::timeout(Duration::from_millis(400), events_rx.recv()).await
            && request.kind == PendingRequestKind::Approval
        {
            let tasks = list_subagents(&runtime, &s6_thread.thread.id).await;
            if tasks.iter().any(|t| t.child_thread_id == request.thread_id) {
                saw_child_approval = true;
                approved_req_id = Some(request.id.clone());
                assert!(
                    !repo.join("approval_probe.txt").exists(),
                    "S6 SECURITY BOUNDARY: file must NOT exist before human approval!"
                );
                println!(
                    "[S6] Captured child human-only Approval request {} on child thread {}",
                    request.id.0, request.thread_id.0
                );
                let resp: RunRespondApprovalResult = rpc_call(
                    &runtime,
                    shared::RUN_RESPOND_APPROVAL,
                    &RunRespondApprovalParams {
                        request_id: request.id,
                        decision: ApprovalDecision::AllowOnce,
                        reason: None,
                    },
                )
                .await;
                println!("[S6] Approved via Desktop RPC: {:?}", resp.state);
                break;
            }
        }
        let tasks = list_subagents(&runtime, &s6_thread.thread.id).await;
        if !tasks.is_empty() && tasks.iter().all(|t| t.status.is_terminal()) {
            break;
        }
    }
    let (s6_tasks, s6_events) = wait_for_thread_and_subagents_settled(
        &runtime,
        &s6_thread.thread.id,
        1,
        false,
        Duration::from_secs(120),
    )
    .await;
    let child_thread_rec = storage
        .get_thread(s6_tasks[0].child_thread_id.clone())
        .await
        .expect("get child thread")
        .expect("child thread exists");
    let probe_content =
        std::fs::read_to_string(repo.join("approval_probe.txt")).unwrap_or_default();
    println!(
        "[S6] elapsed={:.1}s child_perm={:?} saw_child_approval={saw_child_approval} approved_req={approved_req_id:?} status={:?} probe_written={:?}",
        s6_start.elapsed().as_secs_f32(),
        child_thread_rec.permission_mode,
        s6_tasks[0].status,
        probe_content.trim()
    );
    assert_eq!(
        child_thread_rec.permission_mode,
        PermissionMode::ApprovalRequired,
        "S6 PERMISSION CLAMPING FAILED: child must be clamped to parent's ApprovalRequired!"
    );
    assert!(
        saw_child_approval,
        "S6 HUMAN-ONLY BOUNDARY: child Write under ApprovalRequired must trigger pending Approval!"
    );
    assert!(
        probe_content.contains("pigcode-approval-verified")
            || extract_last_assistant_text(&s6_events).contains("pigcode-approval-verified"),
        "S6 expected file write to succeed after human approval"
    );
    let _ignored = std::fs::remove_file(repo.join("approval_probe.txt"));
    println!("[S6] PASS");

    // =========================================================================
    // SCENARIO 7: Mid-Flight Parent Stop Cascade Cancel
    // =========================================================================
    println!(
        "\n==================== SCENARIO 7: Mid-Flight Cancellation Cascade ===================="
    );
    let s7_start = Instant::now();
    let s7_thread: ThreadCreateResult = rpc_call(
        &runtime,
        shared::THREAD_CREATE,
        &ThreadCreateParams {
            kb_refs: Vec::new(),
            command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
            project_id: project_id.clone(),
            worktree_id: None,
            instance_id: "claude".to_owned(),
            model_id: test_model.clone(),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            plan_mode: Some(false),
            text: "请使用 delegate_task（target_agent_id=\"claude\", isolation=\"shared\"，async 模式）委派一个子代理，在子代理中用 Bash 执行 `sleep 25 && echo never-reached`，你启动后立即结束本轮等待唤醒。".to_owned(),
            attachment_ids: Vec::new(),
            skill_refs: Vec::new(),
        },
    )
    .await;
    // Wait until child task appears and is Running!
    let wait_running_deadline = Instant::now() + Duration::from_secs(45);
    loop {
        let tasks = list_subagents(&runtime, &s7_thread.thread.id).await;
        if tasks.iter().any(|t| {
            matches!(
                t.status,
                DelegatedTaskStatus::Running | DelegatedTaskStatus::Starting
            )
        }) {
            println!(
                "[S7] Child task is Running; issuing parent run.interrupt to cascade-cancel..."
            );
            let _: Value = rpc_call_value(
                &runtime,
                shared::RUN_INTERRUPT,
                serde_json::to_value(&RunInterruptParams {
                    thread_id: s7_thread.thread.id.clone(),
                    run_id: None,
                })
                .unwrap(),
            )
            .await;
            break;
        }
        assert!(
            Instant::now() < wait_running_deadline,
            "S7 child never started running"
        );
        sleep(Duration::from_millis(300)).await;
    }
    sleep(Duration::from_secs(2)).await;
    let s7_tasks = list_subagents(&runtime, &s7_thread.thread.id).await;
    let s7_events = fetch_all_events(&runtime, &s7_thread.thread.id).await;
    let (s7_started, s7_completed) = count_subagent_timeline_pairs(&s7_events);
    println!(
        "[S7] elapsed={:.1}s tasks={} status={:?} timeline=({s7_started} started, {s7_completed} completed)",
        s7_start.elapsed().as_secs_f32(),
        s7_tasks.len(),
        s7_tasks.first().map(|t| t.status)
    );
    assert!(!s7_tasks.is_empty());
    assert!(
        s7_tasks
            .iter()
            .all(|t| t.status == DelegatedTaskStatus::Cancelled
                || t.status == DelegatedTaskStatus::Interrupted),
        "S7 expected cancelled/interrupted child after parent interrupt, got {:?}",
        s7_tasks[0].status
    );
    assert_eq!(
        s7_started, s7_completed,
        "S7 cancelled child must close inline timeline row"
    );
    println!("[S7] PASS");

    // =========================================================================
    // SCENARIO 8 (Optional if OpenCode available): OpenCode ACP Cross-Agent Test
    // =========================================================================
    if has_opencode {
        println!(
            "\n==================== SCENARIO 8: OpenCode (ACP) Cross-Agent Delegation ===================="
        );
        let s8_start = Instant::now();
        let s8_thread: ThreadCreateResult = rpc_call(
            &runtime,
            shared::THREAD_CREATE,
            &ThreadCreateParams {
                kb_refs: Vec::new(),
                command_id: CommandId(format!("cmd_{}", Uuid::new_v4().simple())),
                project_id: project_id.clone(),
                worktree_id: None,
                instance_id: "claude".to_owned(),
                model_id: test_model.clone(),
                effort: None,
                permission_mode: PermissionMode::FullAccess,
                plan_mode: Some(false),
                text: match test_model.as_deref() {
                    Some(m) => format!(
                        "请使用 delegate_task 委派给 OpenCode（target_instance_id=\"opencode-acp\", model_id=\"{m}\", isolation=\"shared\", permission_mode=\"plan\"）只读检查 src/lib.rs 导出了哪些公开类型与函数，并将结论汇总给我。"
                    ),
                    None => "请使用 delegate_task 委派给 OpenCode（target_instance_id=\"opencode-acp\", isolation=\"shared\", permission_mode=\"plan\"）只读检查 src/lib.rs 导出了哪些公开类型与函数，并将结论汇总给我。".to_owned(),
                },
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            },
        )
        .await;
        let (s8_tasks, s8_events) = wait_for_thread_and_subagents_settled(
            &runtime,
            &s8_thread.thread.id,
            1,
            true,
            Duration::from_secs(150),
        )
        .await;
        println!(
            "[S8] elapsed={:.1}s tasks={} status={:?} answer={}",
            s8_start.elapsed().as_secs_f32(),
            s8_tasks.len(),
            s8_tasks.first().map(|t| t.status),
            extract_last_assistant_text(&s8_events)
                .chars()
                .take(180)
                .collect::<String>()
        );
        assert_eq!(s8_tasks.len(), 1);
        assert_eq!(s8_tasks[0].status, DelegatedTaskStatus::Completed);
        println!("[S8] PASS");
    } else {
        println!("\n[S8] SKIPPED (opencode-acp not enabled/available in live audit profile)");
    }

    // Graceful shutdown & cleanup.
    runtime.shutdown().await;
    println!("\n=== ALL REAL-WORLD SUBAGENT AUDIT SCENARIOS COMPLETED CLEANLY ===");
}
