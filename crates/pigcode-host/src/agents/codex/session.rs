//! Persistent `codex app-server --stdio` child-process session runtime:
//! JSON-RPC request/response multiplexing, `thread/start` / `thread/resume` / `thread/fork`,
//! streaming `turn/start` execution, concurrent bidirectional approval/question handling,
//! graceful `turn/interrupt` escalation, and `ProcessTreeRegistry` tracking.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;
use tracing::{debug, warn};

use crate::agents::adapter::{
    AgentError, AgentEvent, AgentLaunchConfig, ApprovalResolution, CompactTurnRequest,
    CreateSessionRequest, ExecutionPolicySnapshot, QuestionResolution, RunEventSink,
    SendTurnRequest, SteerTurnRequest, TurnOutcome,
};
use crate::agents::codex::detect::{build_codex_command, resolve_codex_binary};
use crate::agents::codex::normalize::{CodexTurnNormalizer, CodexTurnStatus};
use crate::agents::codex::protocol::{
    CodexWireMessage, InboundCodexServerRequest, MAX_CODEX_LINE_BYTES,
    build_approval_result_payload, build_codex_app_server_args, build_dynamic_tool_call_result,
    build_initialize_request, build_initialized_notification,
    build_permissions_approval_result_payload, build_rpc_error_response, build_rpc_request,
    build_rpc_response, build_thread_mcp_config_plan, build_thread_open_params_with_dynamic_tools,
    build_turn_interrupt_params, build_turn_start_params_with_context, build_turn_steer_params,
    build_user_input_result_payload, discover_native_codex_mcp_servers,
    is_codex_session_not_found_error, parse_server_request, parse_wire_message, rpc_id_key,
};
use crate::agents::process_tree::{
    ProcessTreeRegistry, TrackedProcessRecord, capture_process_record, terminate_process_tree,
};

/// Timeout for initial `initialize` + `thread/start|resume|fork` handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Grace window after closing `stdin` during `dispose` before escalating to `process_tree`.
const DISPOSE_EOF_GRACE: Duration = Duration::from_millis(500);

/// Maximum `stderr` lines retained for crash diagnostics.
const MAX_STDERR_TAIL_LINES: usize = 64;

/// Maximum bytes retained per `stderr` line.
const MAX_STDERR_LINE_BYTES: usize = 4096;

/// Inbound server-originated message dispatched from the stdout reader to the active turn.
#[derive(Debug, Clone)]
enum InboundCodexEvent {
    Notification {
        method: String,
        params: Value,
    },
    ServerRequest {
        id: Value,
        method: String,
        params: Value,
    },
    StdoutClosed,
}

type PendingRpcMap = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcCallError>>>>>;
type ActiveTurnTx = Arc<Mutex<Option<mpsc::UnboundedSender<InboundCodexEvent>>>>;

#[derive(Debug, Clone)]
struct RpcCallError {
    code: Option<i64>,
    message: String,
}

/// Live `codex app-server --stdio` child process with JSON-RPC multiplexer.
struct CodexProcess {
    child: AsyncMutex<Child>,
    stdin: Arc<AsyncMutex<Option<ChildStdin>>>,
    next_id: AtomicU64,
    pending: PendingRpcMap,
    active_turn_tx: ActiveTurnTx,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    tracked_record: Option<TrackedProcessRecord>,
    process_tree: Option<ProcessTreeRegistry>,
}

impl CodexProcess {
    async fn spawn(
        binary: &std::path::Path,
        cwd: &std::path::Path,
        launch_config: &AgentLaunchConfig,
        session_tag: &str,
        process_tree: Option<ProcessTreeRegistry>,
    ) -> Result<Arc<Self>, AgentError> {
        let args = build_codex_app_server_args(&launch_config.launch_args);
        let mut cmd = build_codex_command(binary, &args, launch_config);
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|err| AgentError::Process {
            message: format!("启动 codex app-server 失败: {err}"),
        })?;
        let tracked_record = child.id().and_then(|p| {
            capture_process_record(
                p,
                Some(binary.to_string_lossy().into_owned()),
                Some("codex".to_owned()),
                Some(session_tag.to_owned()),
                None,
            )
        });
        if let (Some(pt), Some(rec)) = (process_tree.as_ref(), tracked_record.as_ref())
            && let Err(err) = pt.register_process(rec.clone())
        {
            debug!(error = %err, pid = rec.pid, "failed to register codex process");
        }

        let stdin = child.stdin.take().ok_or_else(|| AgentError::Process {
            message: "无法获取 codex app-server stdin".to_owned(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| AgentError::Process {
            message: "无法获取 codex app-server stdout".to_owned(),
        })?;
        let stderr = child.stderr.take();

        let pending: PendingRpcMap = Arc::new(Mutex::new(HashMap::new()));
        let active_turn_tx: ActiveTurnTx = Arc::new(Mutex::new(None));
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));

        let reader_pending = Arc::clone(&pending);
        let reader_turn_tx = Arc::clone(&active_turn_tx);
        let reader_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut buf = Vec::new();
                match reader.read_until(b'\n', &mut buf).await {
                    Ok(0) => break,
                    Ok(n) if n > MAX_CODEX_LINE_BYTES => {
                        warn!(bytes = n, "dropping oversized codex app-server stdout line");
                        continue;
                    }
                    Ok(_) => {
                        let line = String::from_utf8_lossy(&buf);
                        let Some(msg) = parse_wire_message(&line) else {
                            continue;
                        };
                        match msg {
                            CodexWireMessage::Response { id, result } => {
                                let key = rpc_id_key(&id);
                                if let Some(tx) = reader_pending
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&key)
                                {
                                    drop(tx.send(Ok(result)));
                                }
                            }
                            CodexWireMessage::ErrorResponse {
                                id, code, message, ..
                            } => {
                                let key = rpc_id_key(&id);
                                if let Some(tx) = reader_pending
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&key)
                                {
                                    drop(tx.send(Err(RpcCallError { code, message })));
                                }
                            }
                            CodexWireMessage::Notification { method, params } => {
                                let tx_opt = reader_turn_tx
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .clone();
                                if let Some(tx) = tx_opt {
                                    drop(
                                        tx.send(InboundCodexEvent::Notification { method, params }),
                                    );
                                }
                            }
                            CodexWireMessage::ServerRequest { id, method, params } => {
                                let tx_opt = reader_turn_tx
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .clone();
                                if let Some(tx) = tx_opt {
                                    drop(tx.send(InboundCodexEvent::ServerRequest {
                                        id,
                                        method,
                                        params,
                                    }));
                                }
                            }
                        }
                    }
                    Err(err) => {
                        debug!(error = %err, "codex app-server stdout read error");
                        break;
                    }
                }
            }

            // Fail all pending RPC calls and notify active turn on EOF.
            let drained: Vec<_> = reader_pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .drain()
                .collect();
            for (_, tx) in drained {
                drop(tx.send(Err(RpcCallError {
                    code: None,
                    message: "codex app-server 进程已退出".to_owned(),
                })));
            }
            if let Some(tx) = reader_turn_tx
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
            {
                drop(tx.send(InboundCodexEvent::StdoutClosed));
            }
        });

        let stderr_task = stderr.map(|err_stream| {
            let tail_ref = Arc::clone(&stderr_tail);
            tokio::spawn(async move {
                let mut reader = BufReader::new(err_stream);
                loop {
                    let mut buf = Vec::new();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if buf.len() > MAX_STDERR_LINE_BYTES {
                                buf.truncate(MAX_STDERR_LINE_BYTES);
                            }
                            let line = String::from_utf8_lossy(&buf).trim().to_owned();
                            if !line.is_empty() {
                                let mut guard = tail_ref.lock().unwrap_or_else(|p| p.into_inner());
                                if guard.len() >= MAX_STDERR_TAIL_LINES {
                                    guard.pop_front();
                                }
                                guard.push_back(line);
                            }
                        }
                    }
                }
            })
        });

        Ok(Arc::new(Self {
            child: AsyncMutex::new(child),
            stdin: Arc::new(AsyncMutex::new(Some(stdin))),
            next_id: AtomicU64::new(1),
            pending,
            active_turn_tx,
            stderr_tail,
            reader_task: Mutex::new(Some(reader_task)),
            stderr_task: Mutex::new(stderr_task),
            tracked_record,
            process_tree,
        }))
    }

    async fn write_json(&self, value: &Value) -> Result<(), AgentError> {
        let mut line = serde_json::to_string(value).map_err(|err| AgentError::Protocol {
            code: None,
            message: format!("序列化 codex JSON-RPC 失败: {err}"),
        })?;
        line.push('\n');
        let mut guard = self.stdin.lock().await;
        let Some(stdin) = guard.as_mut() else {
            return Err(AgentError::Process {
                message: "codex app-server stdin 已关闭".to_owned(),
            });
        };
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|err| AgentError::Process {
                message: format!("写入 codex app-server stdin 失败: {err}"),
            })?;
        stdin.flush().await.map_err(|err| AgentError::Process {
            message: format!("刷新 codex app-server stdin 失败: {err}"),
        })
    }

    async fn call_rpc(
        &self,
        method: &str,
        params: Value,
        call_timeout: Duration,
    ) -> Result<Value, AgentError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = if method == "initialize" {
            build_initialize_request(id)
        } else {
            build_rpc_request(id, method, params)
        };
        let key = rpc_id_key(&Value::from(id));
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.clone(), tx);

        if let Err(err) = self.write_json(&req).await {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&key);
            return Err(err);
        }

        match timeout(call_timeout, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(rpc_err))) => {
                if is_codex_session_not_found_error(&rpc_err.message) {
                    Err(AgentError::SessionNotFound {
                        native_session_id: None,
                        message: rpc_err.message,
                    })
                } else {
                    Err(AgentError::Protocol {
                        code: rpc_err.code,
                        message: rpc_err.message,
                    })
                }
            }
            Ok(Err(_)) => Err(AgentError::Process {
                message: self.format_exit_error(&format!("codex {method} 等待响应通道关闭")),
            }),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&key);
                Err(AgentError::Timeout {
                    message: format!("codex app-server 调用 {method} 超时"),
                })
            }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), AgentError> {
        let notif = if method == "initialized" {
            build_initialized_notification()
        } else {
            crate::agents::codex::protocol::build_rpc_notification(method, params)
        };
        self.write_json(&notif).await
    }

    fn attach_turn_channel(&self, tx: mpsc::UnboundedSender<InboundCodexEvent>) {
        *self
            .active_turn_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(tx);
    }

    fn clear_turn_channel(&self) {
        *self
            .active_turn_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
    }

    fn format_exit_error(&self, base: &str) -> String {
        let tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .rev()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        if tail.is_empty() {
            base.to_owned()
        } else {
            format!("{base} ({tail})")
        }
    }

    async fn terminate(&self, terminate_grace: Duration) {
        self.clear_turn_channel();
        // Close stdin first to request clean shutdown.
        let _ = self.stdin.lock().await.take();

        let exited_gracefully = {
            let mut child = self.child.lock().await;
            matches!(timeout(DISPOSE_EOF_GRACE, child.wait()).await, Ok(Ok(_)))
        };

        if !exited_gracefully {
            if let Some(rec) = self.tracked_record.as_ref() {
                terminate_process_tree(rec.pid, rec.start_time_secs, rec.pgid, terminate_grace)
                    .await
                    .ok();
            } else {
                let mut child = self.child.lock().await;
                child.kill().await.ok();
            }
            let mut child = self.child.lock().await;
            timeout(Duration::from_secs(1), child.wait()).await.ok();
        }

        if let (Some(pt), Some(rec)) = (self.process_tree.as_ref(), self.tracked_record.as_ref()) {
            pt.unregister_process(rec.pid, rec.start_time_secs).ok();
        }
        if let Some(h) = self
            .reader_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            h.abort();
        }
        if let Some(h) = self
            .stderr_task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            h.abort();
        }
    }
}

#[derive(Clone)]
struct ActiveCodexTurn {
    process: Arc<CodexProcess>,
    thread_id: String,
    turn_id: String,
}

/// Active state for one Pigcode session bound to a `codex app-server` thread.
pub struct CodexSession {
    pub session_id: String,
    pub host_session_id: String,
    pub cwd: PathBuf,
    pub launch_config: AgentLaunchConfig,
    pub binary_path: PathBuf,
    state: AsyncMutex<CodexSessionInner>,
    active_turn: Arc<Mutex<Option<ActiveCodexTurn>>>,
    process_tree: Option<ProcessTreeRegistry>,
    interrupt_grace: Duration,
    terminate_grace: Duration,
}

struct CodexSessionInner {
    process: Option<Arc<CodexProcess>>,
    native_thread_id: Option<String>,
    effective_model: Option<String>,
    capabilities_fingerprint: String,
    builtin_bridge_server_name: Option<String>,
}

impl CodexSession {
    /// Spawns `codex app-server --stdio`, performs `initialize` + `initialized`, and opens
    /// (`thread/start`, `thread/resume`, or `thread/fork`) the native Codex thread.
    pub async fn create(
        session_id: String,
        request: CreateSessionRequest,
        process_tree: Option<ProcessTreeRegistry>,
        interrupt_grace: Duration,
        terminate_grace: Duration,
    ) -> Result<(Arc<Self>, String), AgentError> {
        let binary_path = resolve_codex_binary(&request.launch_config)?.path;
        let native_mcp = discover_native_codex_mcp_servers(&request.launch_config, &request.cwd);
        let mcp_plan = build_thread_mcp_config_plan(
            request.mcp_endpoint.as_ref(),
            &request.compiled_mcp,
            &native_mcp,
            request.policy.enforce_host_approval_hooks,
        );
        let mcp_config = mcp_plan.config;
        let builtin_bridge_server_name = mcp_plan.builtin_bridge_server_name;

        let process = CodexProcess::spawn(
            &binary_path,
            &request.cwd,
            &request.launch_config,
            &request.host_session_id,
            process_tree.clone(),
        )
        .await?;

        let open_res = open_codex_thread(
            &process,
            &request.cwd,
            &request.policy,
            request.resume_native_session_id.as_deref(),
            request.fork_session,
            mcp_config,
            &request.launch_config.codex_dynamic_tools,
        )
        .await;

        let (native_thread_id, effective_model) = match open_res {
            Ok(pair) => pair,
            Err(err) => {
                process.terminate(terminate_grace).await;
                return Err(err);
            }
        };

        let session = Arc::new(Self {
            session_id,
            host_session_id: request.host_session_id,
            cwd: request.cwd,
            launch_config: request.launch_config,
            binary_path,
            state: AsyncMutex::new(CodexSessionInner {
                process: Some(process),
                native_thread_id: Some(native_thread_id.clone()),
                effective_model,
                capabilities_fingerprint: request.capabilities_fingerprint,
                builtin_bridge_server_name,
            }),
            active_turn: Arc::new(Mutex::new(None)),
            process_tree,
            interrupt_grace,
            terminate_grace,
        });

        Ok((session, native_thread_id))
    }

    /// Executes one turn on this session, streaming normalized events into `sink`.
    pub async fn send_turn(
        &self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> Result<TurnOutcome, AgentError> {
        let mut inner = self.state.lock().await;

        // Hot-restart process if MCP / capabilities fingerprint changed or process exited.
        let needs_restart = inner.process.is_none()
            || inner.capabilities_fingerprint != request.capabilities_fingerprint;
        if needs_restart {
            if let Some(old) = inner.process.take() {
                old.terminate(self.terminate_grace).await;
            }
            let native_mcp = discover_native_codex_mcp_servers(&self.launch_config, &request.cwd);
            let mcp_plan = build_thread_mcp_config_plan(
                request.mcp_endpoint.as_ref(),
                &request.compiled_mcp,
                &native_mcp,
                request.policy.enforce_host_approval_hooks,
            );
            let mcp_config = mcp_plan.config;
            let restarted_bridge_name = mcp_plan.builtin_bridge_server_name;
            let proc = CodexProcess::spawn(
                &self.binary_path,
                &request.cwd,
                &self.launch_config,
                &self.host_session_id,
                self.process_tree.clone(),
            )
            .await?;
            let resume_id = inner
                .native_thread_id
                .clone()
                .or_else(|| request.native_session_id.clone());
            match open_codex_thread(
                &proc,
                &request.cwd,
                &request.policy,
                resume_id.as_deref(),
                false,
                mcp_config,
                &self.launch_config.codex_dynamic_tools,
            )
            .await
            {
                Ok((tid, model)) => {
                    inner.native_thread_id = Some(tid);
                    if model.is_some() {
                        inner.effective_model = model;
                    }
                    inner.capabilities_fingerprint = request.capabilities_fingerprint.clone();
                    inner.builtin_bridge_server_name = restarted_bridge_name;
                    inner.process = Some(proc);
                }
                Err(err) => {
                    proc.terminate(self.terminate_grace).await;
                    return Err(err);
                }
            }
        }

        request
            .interactions
            .register_builtin_mcp_bridge_server(inner.builtin_bridge_server_name.clone());

        let process = Arc::clone(inner.process.as_ref().expect("process initialized"));
        let thread_id = inner
            .native_thread_id
            .clone()
            .or_else(|| request.native_session_id.clone())
            .ok_or_else(|| AgentError::Internal {
                message: "Codex 会话缺少 native threadId".to_owned(),
            })?;
        let effective_model = request
            .policy
            .model_id
            .clone()
            .or_else(|| inner.effective_model.clone());

        let (tx, mut rx) = mpsc::unbounded_channel();
        process.attach_turn_channel(tx);

        // Emit SessionStarted so host records native_session_id & active model.
        sink.emit(AgentEvent::SessionStarted {
            native_session_id: thread_id.clone(),
            model_id: effective_model.clone(),
        })
        .await?;

        let turn_params = build_turn_start_params_with_context(
            &thread_id,
            &request.cwd,
            &request.prompt,
            &request.attachments,
            &request.skill_refs,
            &request.policy,
            effective_model.as_deref(),
            &self.launch_config.codex_additional_context,
        );
        let turn_start_res = match process
            .call_rpc("turn/start", turn_params, HANDSHAKE_TIMEOUT)
            .await
        {
            Ok(v) => v,
            Err(err) => {
                process.clear_turn_channel();
                return Err(err);
            }
        };

        let mut normalizer = CodexTurnNormalizer::new(thread_id.clone(), effective_model.clone());
        if let Some(turn_id) = turn_start_res
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
        {
            normalizer.set_active_turn_id(turn_id.to_owned());
            *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActiveCodexTurn {
                process: Arc::clone(&process),
                thread_id: thread_id.clone(),
                turn_id: turn_id.to_owned(),
            });
        }

        let mut pending_requests: JoinSet<()> = JoinSet::new();
        let mut interrupt_sent = false;
        let mut interrupt_deadline: Option<tokio::time::Instant> = None;

        let turn_result: Result<TurnOutcome, AgentError> = loop {
            if let Some(status) = normalizer.terminal_status() {
                break match status {
                    CodexTurnStatus::Completed => Ok(TurnOutcome {
                        native_session_id: Some(thread_id.clone()),
                        final_text: normalizer.fallback_final_text(),
                        stop_reason: Some("completed".to_owned()),
                        dispose_after_turn: true,
                        usage: normalizer.final_usage(),
                    }),
                    CodexTurnStatus::Interrupted => Err(AgentError::Interrupted {
                        reason: "Codex 回合已中断".to_owned(),
                    }),
                    CodexTurnStatus::Failed(msg) => Err(AgentError::Process {
                        message: msg.clone(),
                    }),
                };
            }

            let deadline_fut = async {
                if let Some(dl) = interrupt_deadline {
                    tokio::time::sleep_until(dl).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = request.cancel.cancelled(), if !interrupt_sent => {
                    interrupt_sent = true;
                    interrupt_deadline = Some(tokio::time::Instant::now() + self.interrupt_grace);
                    if let Some(turn_id) = normalizer.active_turn_id() {
                        let proc_ref = Arc::clone(&process);
                        let tid = thread_id.clone();
                        let turn_owned = turn_id.to_owned();
                        tokio::spawn(async move {
                            proc_ref
                                .call_rpc(
                                    "turn/interrupt",
                                    build_turn_interrupt_params(&tid, &turn_owned),
                                    Duration::from_secs(2),
                                )
                                .await
                                .ok();
                        });
                    }
                }
                _ = deadline_fut => {
                    // Graceful interrupt timed out; escalate to process-tree termination.
                    break Err(AgentError::Interrupted {
                        reason: "Codex 优雅中断超时，已强制终止子进程".to_owned(),
                    });
                }
                Some(_) = pending_requests.join_next(), if !pending_requests.is_empty() => {}
                maybe_msg = rx.recv() => {
                    match maybe_msg {
                        Some(InboundCodexEvent::Notification { method, params }) => {
                            let events = normalizer.handle_notification(&method, &params);
                            if let Some(tid) = normalizer.active_turn_id() {
                                *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(ActiveCodexTurn {
                                        process: Arc::clone(&process),
                                        thread_id: thread_id.clone(),
                                        turn_id: tid.to_owned(),
                                    });
                            }
                            for ev in events {
                                if sink.emit(ev).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Some(InboundCodexEvent::ServerRequest { id, method, params }) => {
                            let enriched_paths = lookup_file_change_paths(&normalizer, &method, &params);
                            let proc_ref = Arc::clone(&process);
                            let active_turn_ref = Arc::clone(&self.active_turn);
                            let interactions = Arc::clone(&request.interactions);
                            let cancel = request.cancel.clone();
                            let enforce_hooks = request.policy.enforce_host_approval_hooks;
                            let plan_mode = request.policy.plan_mode;
                            pending_requests.spawn(async move {
                                handle_codex_server_request(
                                    &proc_ref,
                                    &active_turn_ref,
                                    &id,
                                    &method,
                                    &params,
                                    enriched_paths,
                                    enforce_hooks,
                                    plan_mode,
                                    interactions,
                                    cancel,
                                )
                                .await;
                            });
                        }
                        Some(InboundCodexEvent::StdoutClosed) | None => {
                            if request.cancel.is_cancelled() || interrupt_sent {
                                break Err(AgentError::Interrupted {
                                    reason: "Codex 回合已中断".to_owned(),
                                });
                            }
                            break Err(AgentError::Process {
                                message: process.format_exit_error("codex app-server 在回合完成前退出"),
                            });
                        }
                    }
                }
            }
        };

        pending_requests.abort_all();
        process.clear_turn_channel();
        *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) = None;

        // If the process died or we escalated past graceful interrupt, tear down & clear
        // so the next turn respawns cleanly and resumes the thread.
        let should_drop_process = match &turn_result {
            Err(AgentError::Interrupted { .. })
                if interrupt_deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl) =>
            {
                true
            }
            Err(AgentError::Process { .. }) => true,
            _ => false,
        };
        if should_drop_process && let Some(dead) = inner.process.take() {
            dead.terminate(self.terminate_grace).await;
        }

        turn_result
    }

    /// Attempts to inject a live mid-turn steering message into the active Codex turn via
    /// `turn/steer` without holding `self.state` (avoiding contention with `send_turn`).
    pub async fn steer_turn(&self, request: SteerTurnRequest) -> Result<bool, AgentError> {
        let target = self
            .active_turn
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(target) = target else {
            return Ok(false);
        };
        let params = build_turn_steer_params(
            &target.thread_id,
            &target.turn_id,
            &request.prompt,
            &request.attachments,
        );
        match target
            .process
            .call_rpc("turn/steer", params, HANDSHAKE_TIMEOUT)
            .await
        {
            Ok(_) => Ok(true),
            Err(err) => {
                debug!(
                    thread_id = %target.thread_id,
                    turn_id = %target.turn_id,
                    error = %err,
                    "codex turn/steer failed; caller may fall back to interrupt-and-resume"
                );
                Ok(false)
            }
        }
    }

    /// Best-effort graceful `turn/interrupt` triggered via [`AgentAdapter::interrupt`].
    pub async fn request_interrupt(&self) {
        let target = self
            .active_turn
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(target) = target else {
            return;
        };
        target
            .process
            .call_rpc(
                "turn/interrupt",
                build_turn_interrupt_params(&target.thread_id, &target.turn_id),
                Duration::from_secs(2),
            )
            .await
            .ok();
    }

    /// Executes a real asynchronous Codex native context compaction turn via `thread/compact/start`,
    /// waking/resuming the `codex app-server` thread if needed, and waiting until `turn/completed`
    /// settles (exact parity with Orca `compactCodexStructuredSession` + `CodexJournalCompactions`).
    pub async fn compact_turn(
        &self,
        request: CompactTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> Result<TurnOutcome, AgentError> {
        let mut inner = self.state.lock().await;

        let needs_restart = inner.process.is_none()
            || inner.capabilities_fingerprint != request.capabilities_fingerprint;
        if needs_restart {
            if let Some(old) = inner.process.take() {
                old.terminate(self.terminate_grace).await;
            }
            let native_mcp = discover_native_codex_mcp_servers(&self.launch_config, &request.cwd);
            let mcp_plan = build_thread_mcp_config_plan(
                request.mcp_endpoint.as_ref(),
                &request.compiled_mcp,
                &native_mcp,
                request.policy.enforce_host_approval_hooks,
            );
            let mcp_config = mcp_plan.config;
            let restarted_bridge_name = mcp_plan.builtin_bridge_server_name;
            let proc = CodexProcess::spawn(
                &self.binary_path,
                &request.cwd,
                &self.launch_config,
                &self.host_session_id,
                self.process_tree.clone(),
            )
            .await?;
            let resume_id = inner
                .native_thread_id
                .clone()
                .or_else(|| request.native_session_id.clone());
            match open_codex_thread(
                &proc,
                &request.cwd,
                &request.policy,
                resume_id.as_deref(),
                false,
                mcp_config,
                &self.launch_config.codex_dynamic_tools,
            )
            .await
            {
                Ok((tid, model)) => {
                    inner.native_thread_id = Some(tid);
                    if model.is_some() {
                        inner.effective_model = model;
                    }
                    inner.capabilities_fingerprint = request.capabilities_fingerprint.clone();
                    inner.builtin_bridge_server_name = restarted_bridge_name;
                    inner.process = Some(proc);
                }
                Err(err) => {
                    proc.terminate(self.terminate_grace).await;
                    return Err(err);
                }
            }
        }

        request
            .interactions
            .register_builtin_mcp_bridge_server(inner.builtin_bridge_server_name.clone());

        let process = Arc::clone(inner.process.as_ref().expect("process initialized"));
        let thread_id = inner
            .native_thread_id
            .clone()
            .or_else(|| request.native_session_id.clone())
            .ok_or_else(|| AgentError::Internal {
                message: "Codex 会话缺少 native threadId".to_owned(),
            })?;
        let effective_model = request
            .policy
            .model_id
            .clone()
            .or_else(|| inner.effective_model.clone());

        let (tx, mut rx) = mpsc::unbounded_channel();
        process.attach_turn_channel(tx);

        sink.emit(AgentEvent::SessionStarted {
            native_session_id: thread_id.clone(),
            model_id: effective_model.clone(),
        })
        .await?;

        let start_res = match process
            .call_rpc(
                "thread/compact/start",
                serde_json::json!({ "threadId": thread_id }),
                HANDSHAKE_TIMEOUT,
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                process.clear_turn_channel();
                return Err(err);
            }
        };

        let mut normalizer = CodexTurnNormalizer::new_compact(
            thread_id.clone(),
            effective_model.clone(),
            request.prior_context_tokens,
        );
        if let Some(turn_id) = start_res
            .get("turn")
            .and_then(|t| t.get("id"))
            .and_then(Value::as_str)
            .or_else(|| start_res.get("turnId").and_then(Value::as_str))
        {
            normalizer.set_active_turn_id(turn_id.to_owned());
            *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActiveCodexTurn {
                process: Arc::clone(&process),
                thread_id: thread_id.clone(),
                turn_id: turn_id.to_owned(),
            });
        }

        let mut pending_requests: JoinSet<()> = JoinSet::new();
        let mut interrupt_sent = false;
        let mut interrupt_deadline: Option<tokio::time::Instant> = None;

        let turn_result: Result<TurnOutcome, AgentError> = loop {
            if let Some(status) = normalizer.terminal_status() {
                break match status {
                    CodexTurnStatus::Completed => {
                        if !normalizer.saw_compaction()
                            && let Err(err) = sink
                                .emit(AgentEvent::Notice {
                                    key: Some("context-compact-skipped".to_owned()),
                                    message: "Codex 未产生压缩边界（可能当前上下文较少，无需压缩）"
                                        .to_owned(),
                                    level: Some(pigcode_protocol::NoticeLevel::Warning),
                                })
                                .await
                        {
                            debug!(error = %err, "failed to emit Codex compact skipped notice");
                        }
                        Ok(TurnOutcome {
                            native_session_id: Some(thread_id.clone()),
                            final_text: None,
                            stop_reason: Some(if normalizer.saw_compaction() {
                                "compacted".to_owned()
                            } else {
                                "compact_skipped".to_owned()
                            }),
                            dispose_after_turn: true,
                            // Never let the summarization call's raw spend overwrite post-compaction usage.
                            usage: None,
                        })
                    }
                    CodexTurnStatus::Interrupted => Err(AgentError::Interrupted {
                        reason: "Codex 上下文压缩已中断".to_owned(),
                    }),
                    CodexTurnStatus::Failed(msg) => Err(AgentError::Process {
                        message: msg.clone(),
                    }),
                };
            }

            let deadline_fut = async {
                if let Some(dl) = interrupt_deadline {
                    tokio::time::sleep_until(dl).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = request.cancel.cancelled(), if !interrupt_sent => {
                    interrupt_sent = true;
                    interrupt_deadline = Some(tokio::time::Instant::now() + self.interrupt_grace);
                    if let Some(turn_id) = normalizer.active_turn_id() {
                        let proc_ref = Arc::clone(&process);
                        let tid = thread_id.clone();
                        let turn_owned = turn_id.to_owned();
                        tokio::spawn(async move {
                            proc_ref
                                .call_rpc(
                                    "turn/interrupt",
                                    build_turn_interrupt_params(&tid, &turn_owned),
                                    Duration::from_secs(2),
                                )
                                .await
                                .ok();
                        });
                    }
                }
                _ = deadline_fut => {
                    break Err(AgentError::Interrupted {
                        reason: "Codex 压缩中断超时，已强制终止子进程".to_owned(),
                    });
                }
                Some(_) = pending_requests.join_next(), if !pending_requests.is_empty() => {}
                maybe_msg = rx.recv() => {
                    match maybe_msg {
                        Some(InboundCodexEvent::Notification { method, params }) => {
                            let events = normalizer.handle_notification(&method, &params);
                            if let Some(tid) = normalizer.active_turn_id() {
                                *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) =
                                    Some(ActiveCodexTurn {
                                        process: Arc::clone(&process),
                                        thread_id: thread_id.clone(),
                                        turn_id: tid.to_owned(),
                                    });
                            }
                            for ev in events {
                                if sink.emit(ev).await.is_err() {
                                    break;
                                }
                            }
                        }
                        Some(InboundCodexEvent::ServerRequest { id, method, params }) => {
                            let enriched_paths = lookup_file_change_paths(&normalizer, &method, &params);
                            let proc_ref = Arc::clone(&process);
                            let active_turn_ref = Arc::clone(&self.active_turn);
                            let interactions = Arc::clone(&request.interactions);
                            let cancel = request.cancel.clone();
                            let enforce_hooks = request.policy.enforce_host_approval_hooks;
                            let plan_mode = request.policy.plan_mode;
                            pending_requests.spawn(async move {
                                handle_codex_server_request(
                                    &proc_ref,
                                    &active_turn_ref,
                                    &id,
                                    &method,
                                    &params,
                                    enriched_paths,
                                    enforce_hooks,
                                    plan_mode,
                                    interactions,
                                    cancel,
                                )
                                .await;
                            });
                        }
                        Some(InboundCodexEvent::StdoutClosed) | None => {
                            if request.cancel.is_cancelled() || interrupt_sent {
                                break Err(AgentError::Interrupted {
                                    reason: "Codex 上下文压缩已中断".to_owned(),
                                });
                            }
                            break Err(AgentError::Process {
                                message: process.format_exit_error("codex app-server 在压缩完成前退出"),
                            });
                        }
                    }
                }
            }
        };

        pending_requests.abort_all();
        process.clear_turn_channel();
        *self.active_turn.lock().unwrap_or_else(|p| p.into_inner()) = None;

        let should_drop_process = match &turn_result {
            Err(AgentError::Interrupted { .. })
                if interrupt_deadline.is_some_and(|dl| tokio::time::Instant::now() >= dl) =>
            {
                true
            }
            Err(AgentError::Process { .. }) => true,
            _ => false,
        };
        if should_drop_process && let Some(dead) = inner.process.take() {
            dead.terminate(self.terminate_grace).await;
        }

        turn_result
    }

    /// Returns the warm native Codex thread ID if this session's resident `codex app-server`
    /// process can be reused directly for `request` without spawning a second writer process.
    pub async fn warm_native_thread_id_if_reusable(
        &self,
        request: &CreateSessionRequest,
    ) -> Option<String> {
        if request.fork_session
            || self.host_session_id != request.host_session_id
            || self.cwd != request.cwd
            || self.launch_config.account_fingerprint != request.launch_config.account_fingerprint
            || self.launch_config.binary_path != request.launch_config.binary_path
            || self.launch_config.env != request.launch_config.env
            || self.launch_config.codex_dynamic_tools != request.launch_config.codex_dynamic_tools
            || self.launch_config.codex_additional_context
                != request.launch_config.codex_additional_context
        {
            return None;
        }
        let inner = self.state.lock().await;
        if inner.process.is_none()
            || inner.capabilities_fingerprint != request.capabilities_fingerprint
        {
            return None;
        }
        let native_id = inner.native_thread_id.as_ref()?;
        if let Some(expected) = request
            .resume_native_session_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            && native_id != expected
        {
            return None;
        }
        Some(native_id.clone())
    }

    /// Returns `true` if this session currently owns the given native Codex thread ID.
    pub async fn owns_native_thread(&self, native_id: &str) -> bool {
        let inner = self.state.lock().await;
        inner.native_thread_id.as_deref() == Some(native_id)
    }

    /// Disposes the underlying `codex app-server` child process and clears tracking.
    pub async fn dispose(&self) {
        let mut inner = self.state.lock().await;
        if let Some(proc) = inner.process.take() {
            proc.terminate(self.terminate_grace).await;
        }
    }
}

async fn open_codex_thread(
    process: &CodexProcess,
    cwd: &std::path::Path,
    policy: &ExecutionPolicySnapshot,
    resume_id: Option<&str>,
    fork_session: bool,
    mcp_config: Option<Value>,
    dynamic_tools: &[Value],
) -> Result<(String, Option<String>), AgentError> {
    let _init = process
        .call_rpc("initialize", Value::Null, HANDSHAKE_TIMEOUT)
        .await?;
    process.notify("initialized", Value::Null).await?;

    let (method, params) = match (resume_id.filter(|s| !s.trim().is_empty()), fork_session) {
        (Some(tid), true) => (
            "thread/fork",
            build_thread_open_params_with_dynamic_tools(
                cwd,
                policy,
                Some(tid),
                mcp_config,
                dynamic_tools,
            ),
        ),
        (Some(tid), false) => (
            "thread/resume",
            build_thread_open_params_with_dynamic_tools(
                cwd,
                policy,
                Some(tid),
                mcp_config,
                dynamic_tools,
            ),
        ),
        (None, _) => (
            "thread/start",
            build_thread_open_params_with_dynamic_tools(
                cwd,
                policy,
                None,
                mcp_config,
                dynamic_tools,
            ),
        ),
    };

    let res = process
        .call_rpc(method, params, HANDSHAKE_TIMEOUT)
        .await
        .map_err(|err| format_codex_open_error(err, resume_id))?;

    let thread_id = res
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| AgentError::Protocol {
            code: None,
            message: format!("codex {method} 响应缺少 thread.id"),
        })?;

    let effective_model = res
        .get("model")
        .or_else(|| res.get("thread").and_then(|t| t.get("model")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok((thread_id, effective_model))
}

fn format_codex_open_error(err: AgentError, resume_id: Option<&str>) -> AgentError {
    match err {
        AgentError::SessionNotFound { message, .. } => AgentError::SessionNotFound {
            native_session_id: resume_id.map(str::to_owned),
            message,
        },
        AgentError::Protocol { code, message } => {
            let lower = message.to_ascii_lowercase();
            let enriched = if lower.contains("url is not supported for stdio") {
                format!(
                    "Codex MCP 配置存在传输类型冲突（stdio 与 HTTP URL 混用）：请检查 ~/.codex/config.toml 或项目 .codex/config.toml 中的 [mcp_servers.*] 条目，移除冲突的 command/url 字段或改名后重试（原始错误：{message}）"
                )
            } else if lower.contains("failed to load configuration") {
                format!(
                    "Codex 会话加载配置失败，请检查 ~/.codex/config.toml 或项目 .codex/config.toml 中的语法与 [mcp_servers.*] 配置是否有效，修复后重试（原始错误：{message}）"
                )
            } else if lower.contains("not logged in")
                || lower.contains("unauthorized")
                || lower.contains("authentication")
            {
                format!(
                    "Codex 账号未登录或凭据已失效，请前往「设置 → Agent」重新登录后重试（原始错误：{message}）"
                )
            } else {
                message
            };
            AgentError::Protocol {
                code,
                message: enriched,
            }
        }
        other => other,
    }
}

fn lookup_file_change_paths(
    normalizer: &CodexTurnNormalizer,
    method: &str,
    params: &Value,
) -> Vec<String> {
    if method != "item/fileChange/requestApproval" {
        return Vec::new();
    }
    params
        .get("itemId")
        .or_else(|| params.get("item_id"))
        .and_then(Value::as_str)
        .and_then(|item_id| normalizer.file_change_paths(item_id))
        .map(<[String]>::to_vec)
        .unwrap_or_default()
}

#[allow(clippy::too_many_arguments)]
async fn handle_codex_server_request(
    process: &CodexProcess,
    active_turn: &Arc<Mutex<Option<ActiveCodexTurn>>>,
    id: &Value,
    method: &str,
    params: &Value,
    enriched_file_change_paths: Vec<String>,
    enforce_host_approval_hooks: bool,
    plan_mode: bool,
    interactions: Arc<dyn crate::agents::adapter::AgentInteractionHandler>,
    cancel: crate::agents::adapter::CancelSignal,
) {
    let mut parsed = parse_server_request(id, method, params);
    if !enriched_file_change_paths.is_empty()
        && let InboundCodexServerRequest::FileChangeApproval {
            ref mut request, ..
        } = parsed
    {
        let input_obj = request
            .payload
            .input
            .get_or_insert_with(|| serde_json::json!({}));
        if let Some(obj) = input_obj.as_object_mut()
            && !obj.contains_key("paths")
            && !obj.contains_key("changes")
            && !obj.contains_key("fileChanges")
        {
            obj.insert(
                "paths".to_owned(),
                serde_json::json!(enriched_file_change_paths),
            );
        }
        if request.payload.summary.as_deref() == Some("修改工作区文件") {
            request.payload.summary = Some(format!(
                "修改文件: {}",
                enriched_file_change_paths.join(", ")
            ));
        }
    }
    let mut deny_feedback: Option<String> = None;
    let downgrade_session_grant = |mut res: ApprovalResolution| {
        if (enforce_host_approval_hooks || plan_mode)
            && res.decision == pigcode_protocol::ApprovalDecision::AllowForSession
        {
            res.decision = pigcode_protocol::ApprovalDecision::AllowOnce;
        }
        res
    };
    let reply = match parsed {
        InboundCodexServerRequest::CommandApproval {
            legacy_v1,
            mut request,
        }
        | InboundCodexServerRequest::FileChangeApproval {
            legacy_v1,
            mut request,
        } => {
            if enforce_host_approval_hooks || plan_mode {
                request.payload.allows_session_grant = false;
            }
            if plan_mode {
                request.forbid_auto_approve = true;
            }
            let resolution = downgrade_session_grant(tokio::select! {
                _ = cancel.cancelled() => ApprovalResolution::denied("run interrupted"),
                res = interactions.request_approval(request) => {
                    res.unwrap_or_else(|e| ApprovalResolution::denied(e.to_string()))
                }
            });
            deny_feedback = extract_user_deny_feedback(&resolution);
            build_rpc_response(id, build_approval_result_payload(legacy_v1, &resolution))
        }
        InboundCodexServerRequest::FileReadApproval { mut request } => {
            if enforce_host_approval_hooks || plan_mode {
                request.payload.allows_session_grant = false;
            }
            if plan_mode {
                request.forbid_auto_approve = true;
            }
            let resolution = downgrade_session_grant(tokio::select! {
                _ = cancel.cancelled() => ApprovalResolution::denied("run interrupted"),
                res = interactions.request_approval(request) => {
                    res.unwrap_or_else(|e| ApprovalResolution::denied(e.to_string()))
                }
            });
            deny_feedback = extract_user_deny_feedback(&resolution);
            build_rpc_response(id, build_approval_result_payload(false, &resolution))
        }
        InboundCodexServerRequest::PermissionsApproval {
            requested_permissions,
            mut request,
        } => {
            if enforce_host_approval_hooks || plan_mode {
                request.payload.allows_session_grant = false;
            }
            let resolution = downgrade_session_grant(tokio::select! {
                _ = cancel.cancelled() => ApprovalResolution::denied("run interrupted"),
                res = interactions.request_approval(request) => {
                    res.unwrap_or_else(|e| ApprovalResolution::denied(e.to_string()))
                }
            });
            deny_feedback = extract_user_deny_feedback(&resolution);
            build_rpc_response(
                id,
                build_permissions_approval_result_payload(&requested_permissions, &resolution),
            )
        }
        InboundCodexServerRequest::UserInput { request } => {
            let resolution = tokio::select! {
                _ = cancel.cancelled() => QuestionResolution::cancelled("run interrupted"),
                res = interactions.request_question(request) => {
                    res.unwrap_or_else(|e| QuestionResolution::cancelled(e.to_string()))
                }
            };
            build_rpc_response(id, build_user_input_result_payload(&resolution))
        }
        InboundCodexServerRequest::DynamicToolCall {
            call_id: _,
            tool,
            arguments,
        } => {
            let outcome = tokio::select! {
                _ = cancel.cancelled() => Some(("运行已中断".to_owned(), true)),
                res = interactions.call_dynamic_tool(&tool, arguments) => res,
            };
            match outcome {
                Some((text, is_error)) => {
                    build_rpc_response(id, build_dynamic_tool_call_result(&text, !is_error))
                }
                None => build_rpc_response(
                    id,
                    build_dynamic_tool_call_result(&format!("unknown dynamic tool: {tool}"), false),
                ),
            }
        }
        InboundCodexServerRequest::Unsupported { method } => build_rpc_error_response(
            id,
            -32601,
            &format!("unsupported codex server request: {method}"),
        ),
    };

    if let Err(err) = process.write_json(&reply).await {
        debug!(error = %err, method, "failed to write codex server-request response");
        return;
    }

    // Codex v2 approval responses accept `"decline"` without a reason field; forward explicit
    // user denial feedback directly into the active turn via best-effort `turn/steer`.
    if let Some(feedback) = deny_feedback {
        let target = active_turn
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(target) = target {
            let steer_text = format!("用户拒绝了上述操作并给出反馈：{feedback}");
            let steer_params =
                build_turn_steer_params(&target.thread_id, &target.turn_id, &steer_text, &[]);
            target
                .process
                .call_rpc("turn/steer", steer_params, Duration::from_secs(3))
                .await
                .ok();
        }
    }
}

fn extract_user_deny_feedback(resolution: &ApprovalResolution) -> Option<String> {
    if resolution.is_allowed() {
        return None;
    }
    let trimmed = resolution.reason.as_deref()?.trim();
    if trimmed.is_empty()
        || matches!(
            trimmed,
            "run interrupted" | "run-interrupted" | "host shutting down"
        )
    {
        return None;
    }
    Some(trimmed.to_owned())
}
