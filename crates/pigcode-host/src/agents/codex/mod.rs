//! Pure-Rust native OpenAI Codex adapter driving `codex app-server --stdio` directly
//! (aligned with T3 Code and Orca — zero external `codex-acp` bridge required).

pub mod detect;
pub(crate) mod managed;
pub mod normalize;
pub mod protocol;
pub mod session;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_protocol::{AgentModelOption, PermissionMode, RunId};
use uuid::Uuid;

use crate::agents::adapter::{
    ALL_PERMISSION_MODES, AdapterSessionHandle, AgentAdapter, AgentCompactionSupport,
    AgentDetection, AgentError, AgentFeatures, AgentLaunchConfig, AgentSlashCommand, BoxFuture,
    CompactTurnRequest, CreateSessionRequest, RunEventSink, SendTurnRequest, SteerTurnRequest,
    TurnOutcome,
};
use crate::agents::process_tree::{DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry};

pub use detect::{
    CODEX_TERMINATE_GRACE, CodexAppServerProbeSnapshot, CodexProbeCache,
    DEFAULT_CODEX_DETECT_TIMEOUT, DEFAULT_CODEX_PROBE_TIMEOUT, ResolvedCodexBinary,
    build_codex_command, detect_codex, fallback_codex_models, list_codex_models,
    parse_account_read_response, parse_codex_version_output, parse_model_list_response,
    probe_codex_app_server, probe_codex_version, resolve_codex_binary,
};
pub use normalize::{CodexTurnNormalizer, CodexTurnStatus};
pub use protocol::{
    BOT_CODEX_MCP_PROXY_PREFIX, CodexMcpConfigPlan, CodexPolicyMapping, CodexWireMessage,
    ENV_CODEX_PATH, ENV_OPENAI_API_KEY, InboundCodexServerRequest, MAX_CODEX_LINE_BYTES,
    NativeCodexMcpKind, PIGCODE_CODEX_MCP_ALIAS_PREFIX, build_approval_result_payload,
    build_codex_app_server_args, build_codex_env, build_initialize_request,
    build_initialized_notification, build_permissions_approval_result_payload,
    build_rpc_error_response, build_rpc_notification, build_rpc_request, build_rpc_response,
    build_thread_mcp_config, build_thread_mcp_config_plan, build_thread_mcp_config_with_native,
    build_thread_open_params, build_turn_interrupt_params, build_turn_start_params,
    build_user_input_result_payload, discover_native_codex_mcp_servers,
    is_codex_session_not_found_error, map_permission_policy, parse_server_request,
    parse_wire_message, rpc_id_key,
};
pub use session::CodexSession;

/// Canonical native Codex adapter ID registered in [`crate::agents::AgentRegistry`].
pub const CODEX_ADAPTER_ID: &str = "codex";

/// Human-readable display name shown in UI selectors.
pub const CODEX_DISPLAY_NAME: &str = "Codex";

/// Default grace period for graceful `turn/interrupt` before escalating to process termination.
pub const DEFAULT_CODEX_INTERRUPT_GRACE: Duration = Duration::from_secs(3);

/// Pure-Rust [`AgentAdapter`] driving OpenAI's official `codex app-server --stdio` protocol.
#[derive(Clone)]
pub struct CodexAdapter {
    sessions: Arc<Mutex<HashMap<String, Arc<CodexSession>>>>,
    probe_cache: CodexProbeCache,
    process_tree: Option<ProcessTreeRegistry>,
    detect_timeout: Duration,
    probe_timeout: Duration,
    interrupt_grace: Duration,
    terminate_grace: Duration,
}

impl fmt::Debug for CodexAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        f.debug_struct("CodexAdapter")
            .field("active_sessions", &active_sessions)
            .field("detect_timeout", &self.detect_timeout)
            .field("probe_timeout", &self.probe_timeout)
            .field("interrupt_grace", &self.interrupt_grace)
            .field("terminate_grace", &self.terminate_grace)
            .finish()
    }
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexAdapter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            probe_cache: CodexProbeCache::new(),
            process_tree: None,
            detect_timeout: DEFAULT_CODEX_DETECT_TIMEOUT,
            probe_timeout: DEFAULT_CODEX_PROBE_TIMEOUT,
            interrupt_grace: DEFAULT_CODEX_INTERRUPT_GRACE,
            terminate_grace: DEFAULT_TERMINATE_GRACE,
        }
    }

    #[must_use]
    pub fn with_process_tree(process_tree: ProcessTreeRegistry) -> Self {
        Self {
            process_tree: Some(process_tree),
            ..Self::new()
        }
    }

    #[must_use]
    pub fn with_interrupt_grace(mut self, grace: Duration) -> Self {
        self.interrupt_grace = grace;
        self
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> &str {
        CODEX_ADAPTER_ID
    }

    fn display_name(&self) -> &str {
        CODEX_DISPLAY_NAME
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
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
            session_fork: true,
            model_selection: true,
            effort_levels: true,
            mcp_http: true,
        }
    }

    fn execution_modes(&self) -> Vec<PermissionMode> {
        ALL_PERMISSION_MODES.to_vec()
    }

    fn handles_images(&self) -> bool {
        true
    }

    fn detect<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        Box::pin(async move {
            Ok(detect_codex(
                config,
                &self.probe_cache,
                self.detect_timeout,
                self.probe_timeout,
            )
            .await)
        })
    }

    fn list_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(
            async move { list_codex_models(config, &self.probe_cache, self.probe_timeout).await },
        )
    }

    fn invalidate_model_cache(&self, config: Option<&AgentLaunchConfig>) {
        if let Some(id) = config.and_then(|cfg| cfg.instance_id.as_deref()) {
            self.probe_cache.invalidate_instance(id);
        } else {
            self.probe_cache.clear();
        }
    }

    fn list_commands<'a>(
        &'a self,
        _config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async move { Ok(Vec::new()) })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            let host_session_id = request.host_session_id.clone();

            // 1. Reuse an already-warm `codex app-server` session for the same host session when
            //    not forking, avoiding both cold-start latency and Codex's single-writer lock
            //    (`thread <id> already has an active writer`).
            if !request.fork_session {
                let candidates: Vec<(String, Arc<CodexSession>)> = {
                    let guard = self
                        .sessions
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard
                        .iter()
                        .map(|(k, v)| (k.clone(), Arc::clone(v)))
                        .collect()
                };

                let mut stale_ids: Vec<(String, Arc<CodexSession>)> = Vec::new();
                for (existing_id, existing_session) in candidates {
                    if let Some(native_id) = existing_session
                        .warm_native_thread_id_if_reusable(&request)
                        .await
                    {
                        return Ok(AdapterSessionHandle {
                            session_id: existing_id,
                            native_session_id: Some(native_id),
                            live_only: false,
                        });
                    }
                    let same_host = existing_session.host_session_id == request.host_session_id;
                    let matches_native = if same_host {
                        true
                    } else if let Some(expected) = request
                        .resume_native_session_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        existing_session.owns_native_thread(expected).await
                    } else {
                        false
                    };
                    if matches_native {
                        stale_ids.push((existing_id, existing_session));
                    }
                }

                // Dispose any prior resident `codex app-server` holding this thread's writer lock
                // before spawning a fresh process.
                if !stale_ids.is_empty() {
                    {
                        let mut guard = self
                            .sessions
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        for (old_id, _) in &stale_ids {
                            guard.remove(old_id);
                        }
                    }
                    for (_, old_session) in stale_ids {
                        old_session.dispose().await;
                    }
                }
            }
            let session_id = format!("codex_{}", Uuid::new_v4().simple());
            let (session, native_thread_id) = CodexSession::create(
                session_id.clone(),
                request,
                self.process_tree.clone(),
                self.interrupt_grace,
                self.terminate_grace,
            )
            .await?;

            let superseded: Vec<Arc<CodexSession>> = {
                let mut guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let old_keys: Vec<String> = guard
                    .iter()
                    .filter(|(_, s)| s.host_session_id == host_session_id)
                    .map(|(k, _)| k.clone())
                    .collect();
                let mut removed = Vec::with_capacity(old_keys.len());
                for k in old_keys {
                    if let Some(old) = guard.remove(&k) {
                        removed.push(old);
                    }
                }
                guard.insert(session_id.clone(), session);
                removed
            };
            for old in superseded {
                old.dispose().await;
            }

            Ok(AdapterSessionHandle {
                session_id,
                native_session_id: Some(native_thread_id),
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
            let session = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&request.session_id)
                .cloned()
                .ok_or_else(|| AgentError::SessionNotFound {
                    native_session_id: request.native_session_id.clone(),
                    message: format!("未找到活跃的 Codex 会话: {}", request.session_id),
                })?;
            session.send_turn(request, sink).await
        })
    }

    fn interrupt<'a>(
        &'a self,
        session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let session = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(session_id)
                .cloned();
            if let Some(s) = session {
                s.request_interrupt().await;
            }
            Ok(())
        })
    }

    fn steer_turn<'a>(
        &'a self,
        request: SteerTurnRequest,
    ) -> BoxFuture<'a, Result<bool, AgentError>> {
        Box::pin(async move {
            let session = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&request.session_id)
                .cloned();
            let Some(session) = session else {
                return Ok(false);
            };
            session.steer_turn(request).await
        })
    }

    fn compaction_support(&self, _config: &AgentLaunchConfig) -> AgentCompactionSupport {
        AgentCompactionSupport {
            supported: true,
            supports_instructions: false,
        }
    }

    fn compact_turn<'a>(
        &'a self,
        request: CompactTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let session = {
                let guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.get(&request.session_id).cloned().or_else(|| {
                    guard
                        .values()
                        .find(|s| s.host_session_id == request.host_session_id)
                        .cloned()
                })
            };
            let Some(session) = session else {
                return Err(AgentError::SessionNotFound {
                    native_session_id: request.native_session_id,
                    message: format!("unknown codex session `{}`", request.session_id),
                });
            };
            session.compact_turn(request, sink).await
        })
    }

    fn dispose<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let session = {
                let mut guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(session_id).or_else(|| {
                    let key = guard
                        .iter()
                        .find(|(_, s)| s.host_session_id == session_id)
                        .map(|(k, _)| k.clone());
                    key.and_then(|k| guard.remove(&k))
                })
            };
            if let Some(s) = session {
                s.dispose().await;
            }
            Ok(())
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use pigcode_protocol::{ApprovalDecision, DeltaKind, QuestionAnswer, ThreadId};
    use tempfile::TempDir;

    use crate::agents::adapter::{
        AgentEvent, AgentInteractionHandler, ApprovalRequest, ApprovalResolution, CancelSignal,
        ExecutionPolicySnapshot, QuestionRequest, QuestionResolution,
    };

    struct CollectSink {
        events: Mutex<Vec<AgentEvent>>,
    }

    impl CollectSink {
        fn new() -> Self {
            Self {
                events: Mutex::new(Vec::new()),
            }
        }
        fn snapshot(&self) -> Vec<AgentEvent> {
            self.events.lock().unwrap().clone()
        }
    }

    impl RunEventSink for CollectSink {
        fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
            self.events.lock().unwrap().push(event);
            Box::pin(async { Ok(()) })
        }
    }

    struct AutoApproveInteractions {
        approvals: Mutex<Vec<ApprovalRequest>>,
        questions: Mutex<Vec<QuestionRequest>>,
    }

    impl AutoApproveInteractions {
        fn new() -> Self {
            Self {
                approvals: Mutex::new(Vec::new()),
                questions: Mutex::new(Vec::new()),
            }
        }
    }

    impl AgentInteractionHandler for AutoApproveInteractions {
        fn request_approval<'a>(
            &'a self,
            request: ApprovalRequest,
        ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
            self.approvals.lock().unwrap().push(request);
            Box::pin(async {
                Ok(ApprovalResolution {
                    decision: ApprovalDecision::AllowForSession,
                    reason: None,
                    updated_permissions: None,
                    updated_input: None,
                    auto_approved: false,
                })
            })
        }

        fn request_question<'a>(
            &'a self,
            request: QuestionRequest,
        ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
            let first_id = request
                .questions
                .first()
                .map(|q| q.id.clone())
                .unwrap_or_else(|| "q1".into());
            self.questions.lock().unwrap().push(request);
            Box::pin(async move {
                Ok(QuestionResolution::answered(vec![QuestionAnswer {
                    question_id: first_id,
                    selected: vec!["Rust".into()],
                    custom_text: None,
                }]))
            })
        }
    }

    fn write_mock_codex_script(dir: &TempDir) -> std::path::PathBuf {
        let script_path = dir.path().join("codex");
        let script = r#"#!/usr/bin/env python3
import sys, json

if len(sys.argv) >= 2 and sys.argv[1] == "--version":
    print("codex-cli 0.173.0")
    sys.exit(0)

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    rid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {}

    if method == "initialize":
        send({"id": rid, "result": {"userAgent": "pigcode/0.173.0", "codexHome": "/tmp/.codex"}})
    elif method == "initialized":
        continue
    elif method == "account/read":
        send({"id": rid, "result": {"account": {"type": "chatgpt", "email": "dev@pigcode.dev", "planType": "pro"}, "requiresOpenaiAuth": True}})
    elif method == "model/list":
        send({"id": rid, "result": {"data": [
            {"id": "gpt-5.4", "model": "gpt-5.4", "displayName": "GPT-5.4", "isDefault": True, "hidden": False,
             "supportedReasoningEfforts": [{"reasoningEffort": "medium"}, {"reasoningEffort": "high"}], "defaultReasoningEffort": "medium"}
        ]}})
    elif method == "thread/start":
        send({"id": rid, "result": {"thread": {"id": "codex_th_1"}, "model": params.get("model") or "gpt-5.4"}})
    elif method == "thread/resume":
        tid = params.get("threadId")
        if tid == "missing_thread":
            send({"id": rid, "error": {"code": -32004, "message": "thread not found"}})
        else:
            send({"id": rid, "result": {"thread": {"id": tid}, "model": "gpt-5.4"}})
    elif method == "turn/start":
        tid = params.get("threadId", "codex_th_1")
        send({"id": rid, "result": {"turn": {"id": "turn_1", "status": "inProgress"}}})
        send({"method": "turn/started", "params": {"threadId": tid, "turn": {"id": "turn_1"}}})
        send({"method": "item/reasoning/summaryTextDelta", "params": {"threadId": tid, "itemId": "r1", "delta": "Planning fix"}})
        send({"method": "item/started", "params": {"threadId": tid, "item": {"id": "cmd_1", "type": "commandExecution", "command": "ls -la"}}})
        send({"id": "srv_appr_1", "method": "item/commandExecution/requestApproval", "params": {"threadId": tid, "turnId": "turn_1", "itemId": "cmd_1", "command": "ls -la"}})
        # Wait for approval response
        appr_line = sys.stdin.readline()
        appr = json.loads(appr_line)
        assert appr["result"]["decision"] == "acceptForSession", appr
        # Ask a question
        send({"id": "srv_q_1", "method": "item/tool/requestUserInput", "params": {"threadId": tid, "turnId": "turn_1", "questions": [{"id": "lang", "header": "Language", "question": "Pick one", "options": [{"label": "Rust", "description": "Fast"}]}]}})
        q_line = sys.stdin.readline()
        q_resp = json.loads(q_line)
        assert q_resp["result"]["answers"]["lang"]["answers"] == ["Rust"], q_resp
        send({"method": "item/completed", "params": {"threadId": tid, "item": {"id": "cmd_1", "type": "commandExecution", "status": "completed", "exitCode": 0, "aggregatedOutput": "Cargo.toml"}}})
        send({"method": "turn/plan/updated", "params": {"threadId": tid, "turnId": "turn_1", "plan": [{"step": "Run tests", "status": "completed"}]}})
        send({"method": "item/agentMessage/delta", "params": {"threadId": tid, "itemId": "msg_1", "delta": "All done!"}})
        send({"method": "item/completed", "params": {"threadId": tid, "item": {"id": "msg_1", "type": "agentMessage", "text": "All done!"}}})
        send({"method": "thread/tokenUsage/updated", "params": {"threadId": tid, "turnId": "turn_1", "tokenUsage": {"modelContextWindow": 400000, "total": {"inputTokens": 12000, "cachedInputTokens": 8000, "cacheWriteInputTokens": 500, "outputTokens": 300, "reasoningOutputTokens": 100}, "last": {"inputTokens": 12000, "cachedInputTokens": 8000, "cacheWriteInputTokens": 500, "outputTokens": 300, "reasoningOutputTokens": 100}}}})
        send({"method": "account/rateLimits/updated", "params": {"rateLimits": {"planType": "pro", "primary": {"usedPercent": 12, "windowDurationMins": 300, "resetsAt": 1900000000}}}})
        send({"method": "turn/completed", "params": {"threadId": tid, "turn": {"id": "turn_1", "status": "completed"}}})
"#;
        fs::write(&script_path, script).expect("write mock codex");
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).expect("chmod");
        script_path
    }

    #[tokio::test]
    async fn end_to_end_mock_codex_app_server_detect_models_turn_approvals_and_usage() {
        let dir = TempDir::new().expect("tempdir");
        let bin = write_mock_codex_script(&dir);
        let adapter = CodexAdapter::new();
        let cfg = AgentLaunchConfig {
            instance_id: Some("codex".into()),
            binary_path: Some(bin),
            ..AgentLaunchConfig::default()
        };

        let det = adapter.detect(&cfg).await.expect("detect");
        assert!(det.available);
        assert_eq!(det.version.as_deref(), Some("0.173.0"));
        assert_eq!(
            det.auth
                .as_ref()
                .and_then(|a| a.subscription_type.as_deref()),
            Some("pro")
        );

        let models = adapter.list_models(&cfg).await.expect("list_models");
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.4");
        assert_eq!(models[0].efforts.len(), 2);

        let handle = adapter
            .create_session(CreateSessionRequest {
                host_session_id: "hs_1".into(),
                thread_id: ThreadId("th_codex_1".into()),
                cwd: dir.path().to_path_buf(),
                resume_native_session_id: None,
                fork_session: false,
                policy: ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false),
                launch_config: cfg.clone(),
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: "fp_1".into(),
            })
            .await
            .expect("create_session");
        assert_eq!(handle.native_session_id.as_deref(), Some("codex_th_1"));

        let sink = Arc::new(CollectSink::new());
        let interactions = Arc::new(AutoApproveInteractions::new());
        let (_ctrl, cancel) = CancelSignal::channel();
        let outcome = adapter
            .send(
                SendTurnRequest {
                    session_id: handle.session_id.clone(),
                    host_session_id: "hs_1".into(),
                    native_session_id: handle.native_session_id.clone(),
                    thread_id: ThreadId("th_codex_1".into()),
                    run_id: RunId("run_codex_1".into()),
                    cwd: dir.path().to_path_buf(),
                    prompt: "Inspect repo".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                    policy: ExecutionPolicySnapshot::new(PermissionMode::AutoAcceptEdits, false),
                    mcp_endpoint: None,
                    compiled_mcp: Vec::new(),
                    claude_settings_json: None,
                    capabilities_fingerprint: "fp_1".into(),
                    cancel,
                    interactions: interactions.clone(),
                },
                sink.clone(),
            )
            .await
            .expect("send turn");

        assert_eq!(outcome.native_session_id.as_deref(), Some("codex_th_1"));
        let usage = outcome.usage.expect("turn usage");
        assert_eq!(usage.input_tokens, 3500);
        assert_eq!(usage.cached_input_tokens, 8000);
        assert_eq!(usage.cache_creation_tokens, 500);
        assert_eq!(usage.context_used_tokens, Some(12000));
        assert_eq!(usage.context_window, Some(400000));

        assert_eq!(interactions.approvals.lock().unwrap().len(), 1);
        assert_eq!(interactions.questions.lock().unwrap().len(), 1);

        let events = sink.snapshot();
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::Delta {
                kind: DeltaKind::Reasoning,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::MessageAssistant { text, .. } if text == "All done!"
        )));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::PlanUpdated { .. }))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ContextUsageUpdated(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::RateLimitObserved { .. }))
        );

        // Missing thread resume maps to SessionNotFound for Pigcode handoff recovery.
        let missing_err = adapter
            .create_session(CreateSessionRequest {
                host_session_id: "hs_2".into(),
                thread_id: ThreadId("th_codex_1".into()),
                cwd: dir.path().to_path_buf(),
                resume_native_session_id: Some("missing_thread".into()),
                fork_session: false,
                policy: ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false),
                launch_config: cfg,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: "fp_1".into(),
            })
            .await
            .expect_err("missing thread should fail");
        assert!(adapter.is_session_not_found(&missing_err));

        adapter.dispose(&handle.session_id).await.expect("dispose");
        assert_eq!(adapter.active_session_count(), 0);
    }

    #[tokio::test]
    async fn codex_adapter_native_steer_turn_delivers_live_turn_steer_rpc() {
        let dir = TempDir::new().expect("tempdir");
        let mock_path = dir.path().join("codex-steer-mock");
        let script = r#"#!/usr/bin/env python3
import json, sys

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

active_turn = None
for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"id": req_id, "result": {"userAgent": "codex-steer/0.173.0"}})
    elif method == "initialized":
        pass
    elif method == "thread/start":
        send({"id": req_id, "result": {"thread": {"id": "th_steer"}, "model": "gpt-5.4"}})
    elif method == "turn/start":
        active_turn = "turn_live_1"
        send({"id": req_id, "result": {"turn": {"id": active_turn, "status": "inProgress"}}})
        send({"method": "turn/started", "params": {"threadId": "th_steer", "turn": {"id": active_turn}}})
    elif method == "turn/steer":
        assert params.get("threadId") == "th_steer"
        assert params.get("expectedTurnId") == active_turn
        steered_text = params["input"][0]["text"]
        send({"id": req_id, "result": {"turnId": active_turn}})
        send({"method": "item/completed", "params": {
            "threadId": "th_steer",
            "item": {"id": "msg_steer", "type": "agentMessage", "text": f"Steered: {steered_text}"}
        }})
        send({"method": "turn/completed", "params": {
            "threadId": "th_steer",
            "turn": {"id": active_turn, "status": "completed"}
        }})
"#;
        fs::write(&mock_path, script).expect("write steer mock");
        let mut perms = fs::metadata(&mock_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_path, perms).unwrap();

        let adapter = Arc::new(CodexAdapter::new());
        let cfg = AgentLaunchConfig {
            binary_path: Some(mock_path),
            ..AgentLaunchConfig::default()
        };
        let handle = adapter
            .create_session(CreateSessionRequest {
                host_session_id: "hs_steer".into(),
                thread_id: ThreadId("th_steer_1".into()),
                cwd: dir.path().to_path_buf(),
                resume_native_session_id: None,
                fork_session: false,
                policy: ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false),
                launch_config: cfg,
                mcp_endpoint: None,
                compiled_mcp: Vec::new(),
                claude_settings_json: None,
                capabilities_fingerprint: "fp_steer".into(),
            })
            .await
            .expect("create_session");

        let sink = Arc::new(CollectSink::new());
        let interactions = Arc::new(AutoApproveInteractions::new());
        let (_ctrl, cancel) = CancelSignal::channel();

        let adapter_turn = Arc::clone(&adapter);
        let sid_turn = handle.session_id.clone();
        let cwd_turn = dir.path().to_path_buf();
        let sink_turn = Arc::clone(&sink);
        let turn_handle = tokio::spawn(async move {
            adapter_turn
                .send(
                    SendTurnRequest {
                        session_id: sid_turn,
                        host_session_id: "hs_steer".into(),
                        native_session_id: Some("th_steer".into()),
                        thread_id: ThreadId("th_steer_1".into()),
                        run_id: RunId("run_steer_1".into()),
                        cwd: cwd_turn,
                        prompt: "Start long task".into(),
                        attachments: Vec::new(),
                        skill_refs: Vec::new(),
                        policy: ExecutionPolicySnapshot::new(PermissionMode::FullAccess, false),
                        mcp_endpoint: None,
                        compiled_mcp: Vec::new(),
                        claude_settings_json: None,
                        capabilities_fingerprint: "fp_steer".into(),
                        cancel,
                        interactions,
                    },
                    sink_turn,
                )
                .await
        });

        // Poll briefly until `active_turn` is registered and `steer_turn` returns `Ok(true)`.
        let mut steered = false;
        for _ in 0..40 {
            if adapter
                .steer_turn(SteerTurnRequest {
                    session_id: handle.session_id.clone(),
                    run_id: RunId("run_steer_1".into()),
                    cwd: dir.path().to_path_buf(),
                    prompt: "Focus on unit tests".into(),
                    attachments: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .await
                .expect("steer_turn")
            {
                steered = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(steered, "expected live Codex turn/steer to succeed");

        let outcome = turn_handle.await.expect("turn join").expect("turn outcome");
        assert_eq!(outcome.stop_reason.as_deref(), Some("completed"));
        let events = sink.snapshot();
        assert!(events.iter().any(|e| matches!(
            e,
            AgentEvent::MessageAssistant { text, .. } if text == "Steered: Focus on unit tests"
        )));

        adapter.dispose(&handle.session_id).await.expect("dispose");
    }
}
