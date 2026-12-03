//! Pure-Rust Claude Code CLI adapter implementing D5 Route A: bidirectional `stream-json`
//! NDJSON transport, `control_request`/`control_response` approval/question/plan-exit/interrupt
//! loop, `process_tree` lifecycle management, and shared `mcp_bridge` wiring (RFC 02 D5 & §5.2).

pub mod control;
pub mod detect;
pub mod launch;
pub mod models;
pub mod normalize;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_protocol::{AgentModelOption, PermissionMode, RunId};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdout};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{
    ALL_PERMISSION_MODES, AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError,
    AgentEvent, AgentFeatures, AgentLaunchConfig, AgentSlashCommand, BoxFuture,
    CreateSessionRequest, ExecutionPolicySnapshot, RunEventSink, SendTurnRequest, TurnOutcome,
};
use crate::agents::mcp_bridge::McpBridgeEndpoint;
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, TrackedProcessRecord, terminate_process_tree,
};
use crate::capabilities::{CompiledMcpServer, McpManager, RuntimeTempFile};

pub use control::{
    ControlDispatchOutcome, DEFAULT_INTERRUPT_GRACE, StdinWriter, TOOL_ASK_USER_QUESTION,
    TOOL_EXIT_PLAN_MODE, build_ask_user_question_updated_input, build_can_use_tool_allow_response,
    build_can_use_tool_deny_response, build_control_response_error, build_control_response_success,
    build_exit_plan_mode_permissions, build_interrupt_request_json,
    build_set_permission_mode_request_json, handle_inbound_control_request,
    parse_ask_user_question_items,
};
pub use detect::{
    BinaryResolution, DEFAULT_DETECT_TIMEOUT, detect_claude, parse_auth_status_json,
    parse_version_output, resolve_claude_binary, resolve_claude_binary_with,
};
pub use launch::{
    CLAUDE_PERMISSION_PROMPT_TOOL, ClaudeLaunchSpec, DEFAULT_SETTING_SOURCES,
    ENV_ANTHROPIC_API_KEY, ENV_CLAUDE_PATH, FilteredLaunchArgs, SpawnedClaudeProcess,
    build_claude_command, build_claude_env, build_initialize_probe_args, build_launch_args,
    filter_user_launch_args, map_non_plan_permission_mode, map_permission_mode,
    parse_claude_permission_mode, spawn_claude_process, spawn_claude_process_with_stderr,
};
pub use models::{
    CLAUDE_FALLBACK_MODELS, ClaudeInitializeInfo, DEFAULT_INITIALIZE_PROBE_TIMEOUT,
    FallbackModelSpec, build_initialize_request_json, discover_commands,
    discover_models_with_fallback, fallback_models, parse_initialize_response,
    parse_slash_command_array, probe_claude_initialize,
};
pub use normalize::{
    ClaudeWireMessage, InboundControlRequest, InboundControlRequestPayload, InboundControlResponse,
    InboundControlResponseBody, LineReadError, MAX_NDJSON_LINE_BYTES, NormalizedAction,
    StreamNormalizer, build_user_message_json, classify_claude_error, extract_todo_plan_steps,
    is_claude_session_not_found_error, matches_session_not_found_message, parse_wire_message,
    read_bounded_line, serialize_ndjson_line, summarize_tool_input,
};

/// Canonical adapter ID registered in [`crate::agents::AgentRegistry`].
pub const CLAUDE_ADAPTER_ID: &str = "claude";

/// Human-readable display name shown in UI selectors.
pub const CLAUDE_DISPLAY_NAME: &str = "Claude Code";

/// Maximum recent `stderr` lines retained per live CLI process for exit diagnostics.
const MAX_STDERR_TAIL_LINES: usize = 64;

/// Maximum bytes accepted per `stderr` line before truncating.
const MAX_STDERR_LINE_BYTES: usize = 4096;

/// Grace window after closing `stdin` during `dispose` before escalating to `process_tree`.
const DISPOSE_EOF_GRACE: Duration = Duration::from_millis(500);

/// Pure-Rust [`AgentAdapter`] driving the local `claude` CLI over bidirectional `stream-json`
/// and `control_request`/`control_response` (D5 Route A).
#[derive(Clone)]
pub struct ClaudeAdapter {
    sessions: Arc<Mutex<HashMap<String, Arc<ClaudeSession>>>>,
    process_tree: Option<ProcessTreeRegistry>,
    detect_timeout: Duration,
    init_probe_timeout: Duration,
    interrupt_grace: Duration,
    terminate_grace: Duration,
}

impl fmt::Debug for ClaudeAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        f.debug_struct("ClaudeAdapter")
            .field("active_sessions", &active_sessions)
            .field("detect_timeout", &self.detect_timeout)
            .field("init_probe_timeout", &self.init_probe_timeout)
            .field("interrupt_grace", &self.interrupt_grace)
            .field("terminate_grace", &self.terminate_grace)
            .finish()
    }
}

impl Default for ClaudeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeAdapter {
    /// Creates a new [`ClaudeAdapter`] with RFC 02 default timeouts (`5s` detect, `10s` initialize
    /// probe, `3s` graceful interrupt timeout, `3s` process-tree escalation grace).
    #[must_use]
    pub fn new() -> Self {
        Self {
            sessions: Arc::new(Mutex::new(HashMap::new())),
            process_tree: None,
            detect_timeout: DEFAULT_DETECT_TIMEOUT,
            init_probe_timeout: DEFAULT_INITIALIZE_PROBE_TIMEOUT,
            interrupt_grace: DEFAULT_INTERRUPT_GRACE,
            terminate_grace: DEFAULT_TERMINATE_GRACE,
        }
    }

    /// Creates a [`ClaudeAdapter`] wired to the host's shared [`ProcessTreeRegistry`].
    #[must_use]
    pub fn with_process_tree(process_tree: ProcessTreeRegistry) -> Self {
        Self {
            process_tree: Some(process_tree),
            ..Self::new()
        }
    }

    /// Overrides the per-command probe timeout used by [`AgentAdapter::detect`].
    #[must_use]
    pub fn with_detect_timeout(mut self, timeout: Duration) -> Self {
        self.detect_timeout = timeout;
        self
    }

    /// Overrides the timeout used for `control_request(initialize)` model/command discovery.
    #[must_use]
    pub fn with_init_probe_timeout(mut self, timeout: Duration) -> Self {
        self.init_probe_timeout = timeout;
        self
    }

    /// Overrides the graceful `control_request(interrupt)` wait window before escalating to
    /// `process_tree` forced termination (defaults to `3s`).
    #[must_use]
    pub fn with_interrupt_grace(mut self, grace: Duration) -> Self {
        self.interrupt_grace = grace;
        self
    }

    /// Overrides the `SIGTERM -> SIGKILL` process-tree escalation grace window.
    #[must_use]
    pub fn with_terminate_grace(mut self, grace: Duration) -> Self {
        self.terminate_grace = grace;
        self
    }

    /// Returns the number of currently tracked adapter sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn get_session(&self, session_id: &str) -> Option<Arc<ClaudeSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(session_id)
            .cloned()
    }
}

struct ClaudeSession {
    session_id: String,
    cwd: PathBuf,
    launch_config: AgentLaunchConfig,
    resume_native_session_id: Mutex<Option<String>>,
    fork_session: bool,
    fork_consumed: Mutex<bool>,
    mcp_endpoint: Option<McpBridgeEndpoint>,
    compiled_mcp: Vec<CompiledMcpServer>,
    claude_settings_json: Option<Value>,
    capabilities_fingerprint: String,
    interrupt_tx: watch::Sender<bool>,
    live: AsyncMutex<Option<LiveClaudeProcess>>,
}

struct LiveClaudeProcess {
    child: Child,
    stdin: StdinWriter,
    stdout: BufReader<ChildStdout>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: JoinHandle<()>,
    tracked: Option<TrackedProcessRecord>,
    registry: Option<ProcessTreeRegistry>,
    active_policy: Arc<Mutex<ExecutionPolicySnapshot>>,
    active_mcp_endpoint: Option<McpBridgeEndpoint>,
    active_claude_settings: Option<Value>,
    active_capabilities_fingerprint: String,
    /// Ephemeral `0o600` `--mcp-config` file under `<profileDir>/runtime/mcp-*.json` automatically
    /// unlinked when this live process drops or restarts.
    _mcp_config_file: Option<RuntimeTempFile>,
    /// Ephemeral `0o600` `--settings` file under `<profileDir>/runtime/claude-settings-*.json`
    /// carrying disabled Claude-native `skillOverrides`, unlinked when this live process drops.
    _claude_settings_file: Option<RuntimeTempFile>,
    active_cwd: PathBuf,
}

impl LiveClaudeProcess {
    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn collect_stderr_summary(&self) -> String {
        let guard = self
            .stderr_tail
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.iter().cloned().collect::<Vec<_>>().join("\n")
    }

    fn unregister_process_record(&self) {
        if let (Some(reg), Some(record)) = (&self.registry, &self.tracked)
            && let Err(err) = reg.unregister_process(record.pid, record.start_time_secs)
        {
            debug!(
                pid = record.pid,
                error = %err,
                "failed to unregister exited Claude CLI process from agent-processes.json"
            );
        }
    }

    async fn terminate_and_cleanup(mut self, terminate_grace: Duration, close_stdin_first: bool) {
        if close_stdin_first {
            self.stdin.close().await;
            if tokio::time::timeout(DISPOSE_EOF_GRACE, self.child.wait())
                .await
                .is_ok_and(|res| res.is_ok())
            {
                self.stderr_task.abort();
                self.unregister_process_record();
                return;
            }
        } else {
            self.stdin.close().await;
        }

        if let Some(record) = &self.tracked {
            if let Some(reg) = &self.registry {
                if let Err(err) = reg
                    .terminate_and_unregister(
                        record.pid,
                        record.start_time_secs,
                        record.pgid,
                        terminate_grace,
                    )
                    .await
                {
                    warn!(
                        pid = record.pid,
                        error = %err,
                        "ProcessTreeRegistry::terminate_and_unregister returned error"
                    );
                }
            } else if let Err(err) = terminate_process_tree(
                record.pid,
                record.start_time_secs,
                record.pgid,
                terminate_grace,
            )
            .await
            {
                warn!(
                    pid = record.pid,
                    error = %err,
                    "terminate_process_tree returned error"
                );
            }
        }

        if self.is_alive()
            && let Err(err) = self.child.start_kill()
        {
            debug!(error = %err, "start_kill on Claude CLI child returned error");
        }
        if tokio::time::timeout(Duration::from_secs(1), self.child.wait())
            .await
            .is_err()
        {
            debug!("timed out waiting for killed Claude CLI child to exit");
        }
        self.stderr_task.abort();
        self.unregister_process_record();
    }
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> &str {
        CLAUDE_ADAPTER_ID
    }

    fn display_name(&self) -> &str {
        CLAUDE_DISPLAY_NAME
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
        Box::pin(async move { Ok(detect_claude(config, self.detect_timeout).await) })
    }

    fn list_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        Box::pin(async move {
            Ok(discover_models_with_fallback(
                config,
                self.init_probe_timeout,
                self.process_tree.as_ref(),
            )
            .await)
        })
    }

    fn list_commands<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        Box::pin(async move {
            Ok(
                discover_commands(config, self.init_probe_timeout, self.process_tree.as_ref())
                    .await,
            )
        })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            if let BinaryResolution::NotFound { reason } =
                resolve_claude_binary(&request.launch_config)
            {
                return Err(AgentError::Unavailable { message: reason });
            }

            let session_id = format!("claude_{}", Uuid::new_v4().simple());
            let (interrupt_tx, _interrupt_rx) = watch::channel(false);

            let session = Arc::new(ClaudeSession {
                session_id: session_id.clone(),
                cwd: request.cwd,
                launch_config: request.launch_config,
                resume_native_session_id: Mutex::new(request.resume_native_session_id.clone()),
                fork_session: request.fork_session,
                fork_consumed: Mutex::new(false),
                mcp_endpoint: request.mcp_endpoint,
                compiled_mcp: request.compiled_mcp,
                claude_settings_json: request.claude_settings_json,
                capabilities_fingerprint: request.capabilities_fingerprint,
                interrupt_tx,
                live: AsyncMutex::new(None),
            });

            {
                let mut guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.insert(session_id.clone(), session);
            }

            Ok(AdapterSessionHandle {
                session_id,
                native_session_id: request.resume_native_session_id,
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
            if request.cancel.is_cancelled() {
                return Err(AgentError::Interrupted {
                    reason: "run interrupted before turn started".to_owned(),
                });
            }

            let session =
                self.get_session(&request.session_id)
                    .ok_or_else(|| AgentError::Process {
                        message: format!(
                            "unknown Claude adapter session handle `{}`",
                            request.session_id
                        ),
                    })?;

            // Reset session-level interrupt latch for this fresh turn.
            let _ = session.interrupt_tx.send_replace(false);
            let mut interrupt_rx = session.interrupt_tx.subscribe();

            let mut live_guard = session.live.lock().await;
            let mut retried_stale_reuse = false;

            'turn_attempt: loop {
                let effective_mcp = request
                    .mcp_endpoint
                    .clone()
                    .or_else(|| session.mcp_endpoint.clone());
                let effective_compiled_mcp = if !request.compiled_mcp.is_empty()
                    || !request.capabilities_fingerprint.is_empty()
                {
                    &request.compiled_mcp
                } else {
                    &session.compiled_mcp
                };
                let effective_fingerprint = if !request.capabilities_fingerprint.is_empty() {
                    request.capabilities_fingerprint.as_str()
                } else {
                    session.capabilities_fingerprint.as_str()
                };
                let effective_claude_settings = if request.claude_settings_json.is_some()
                    || !request.capabilities_fingerprint.is_empty()
                {
                    request.claude_settings_json.as_ref()
                } else {
                    session.claude_settings_json.as_ref()
                };
                let effective_cwd = if request.cwd.as_os_str().is_empty() {
                    session.cwd.clone()
                } else {
                    request.cwd.clone()
                };

                // Reuse live resident process ONLY if still alive AND its active policy, MCP
                // endpoint, disabled-skill settings, capabilities fingerprint, and working
                // directory all match the incoming turn.
                let needs_spawn = match live_guard.as_mut() {
                    Some(existing) => {
                        let policy_matches = existing
                            .active_policy
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .eq(&request.policy);
                        !existing.is_alive()
                            || !policy_matches
                            || existing.active_mcp_endpoint != effective_mcp
                            || existing.active_claude_settings.as_ref() != effective_claude_settings
                            || existing.active_capabilities_fingerprint != effective_fingerprint
                            || existing.active_cwd != effective_cwd
                    }
                    None => true,
                };
                let reused_existing = !needs_spawn;

                let stored_resume = session
                    .resume_native_session_id
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                let effective_resume_id =
                    stored_resume.or_else(|| request.native_session_id.clone());

                let mut spawned_with_fork = false;
                if needs_spawn {
                    if let Some(stale) = live_guard.take() {
                        stale
                            .terminate_and_cleanup(self.terminate_grace, true)
                            .await;
                    }

                    let binary_path = match resolve_claude_binary(&session.launch_config) {
                        BinaryResolution::Found(path) => path,
                        BinaryResolution::NotFound { reason } => {
                            return Err(AgentError::Unavailable { message: reason });
                        }
                    };

                    let fork_already_consumed = *session
                        .fork_consumed
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let should_fork = session.fork_session
                        && effective_resume_id.is_some()
                        && !fork_already_consumed;
                    spawned_with_fork = should_fork;

                    let runtime_root = session
                        .launch_config
                        .profile_dir
                        .clone()
                        .unwrap_or_else(|| std::env::temp_dir().join("pigcode-claude-runtime"));

                    let mcp_config_file =
                        if effective_mcp.is_some() || !effective_compiled_mcp.is_empty() {
                            let payload = McpManager::build_claude_mcp_config_json(
                                effective_mcp.as_ref(),
                                effective_compiled_mcp,
                            );
                            let file = RuntimeTempFile::create_json(&runtime_root, "mcp", &payload)
                            .map_err(|err| AgentError::Internal {
                                message: format!(
                                    "failed to create 0o600 Claude --mcp-config temp file: {err}"
                                ),
                            })?;
                            Some(file)
                        } else {
                            None
                        };

                    let claude_settings_file =
                        if let Some(settings_json) = effective_claude_settings {
                            let file = RuntimeTempFile::create_json(
                                &runtime_root,
                                "claude-settings",
                                settings_json,
                            )
                            .map_err(|err| AgentError::Internal {
                                message: format!(
                                    "failed to create 0o600 Claude --settings temp file: {err}"
                                ),
                            })?;
                            Some(file)
                        } else {
                            None
                        };

                    let args = build_launch_args(&ClaudeLaunchSpec {
                        policy: &request.policy,
                        resume_native_session_id: effective_resume_id.as_deref(),
                        fork_session: should_fork,
                        mcp_endpoint: if mcp_config_file.is_some() {
                            None
                        } else {
                            effective_mcp.as_ref()
                        },
                        mcp_config_path: mcp_config_file.as_ref().map(RuntimeTempFile::path),
                        strict_mcp_config: mcp_config_file.is_some(),
                        settings_path: claude_settings_file.as_ref().map(RuntimeTempFile::path),
                        user_launch_args: &session.launch_config.launch_args,
                    })?;

                    let mut spawned = spawn_claude_process(
                        &binary_path,
                        &args,
                        Some(&effective_cwd),
                        &session.launch_config,
                        self.process_tree.as_ref(),
                        Some(&session.session_id),
                        Some(&request.run_id.0),
                    )?;

                    let Some(stdin_pipe) = spawned.child.stdin.take() else {
                        return Err(AgentError::Process {
                            message: "spawned Claude Code CLI missing piped stdin".to_owned(),
                        });
                    };
                    let Some(stdout_pipe) = spawned.child.stdout.take() else {
                        return Err(AgentError::Process {
                            message: "spawned Claude Code CLI missing piped stdout".to_owned(),
                        });
                    };
                    let stderr_pipe = spawned.child.stderr.take();
                    let stderr_tail =
                        Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_TAIL_LINES)));
                    let stderr_task = spawn_stderr_collector(stderr_pipe, Arc::clone(&stderr_tail));

                    *live_guard = Some(LiveClaudeProcess {
                        child: spawned.child,
                        stdin: StdinWriter::new(stdin_pipe),
                        stdout: BufReader::new(stdout_pipe),
                        stderr_tail,
                        stderr_task,
                        tracked: spawned.tracked,
                        registry: spawned.registry,
                        active_policy: Arc::new(Mutex::new(request.policy.clone())),
                        active_mcp_endpoint: effective_mcp,
                        active_claude_settings: effective_claude_settings.cloned(),
                        active_capabilities_fingerprint: effective_fingerprint.to_owned(),
                        _mcp_config_file: mcp_config_file,
                        _claude_settings_file: claude_settings_file,
                        active_cwd: effective_cwd,
                    });
                }

                let Some(live) = live_guard.as_mut() else {
                    return Err(AgentError::Internal {
                        message: "live Claude process unexpectedly absent after spawn".to_owned(),
                    });
                };

                // Transmit the user turn payload over bidirectional `stream-json` stdin.
                let user_msg = if request.attachments.is_empty() {
                    build_user_message_json(&request.prompt, &[])?
                } else {
                    let prompt_owned = request.prompt.clone();
                    let attachments_owned = request.attachments.clone();
                    tokio::task::spawn_blocking(move || {
                        build_user_message_json(&prompt_owned, &attachments_owned)
                    })
                    .await
                    .map_err(|err| AgentError::Internal {
                        message: format!("attachment encoding task failed: {err}"),
                    })??
                };
                if let Err(write_err) = live.stdin.write_json(&user_msg).await {
                    if let Some(dead) = live_guard.take() {
                        let stderr_text = dead.collect_stderr_summary();
                        dead.terminate_and_cleanup(self.terminate_grace, false)
                            .await;
                        if reused_existing && !retried_stale_reuse && !request.cancel.is_cancelled()
                        {
                            debug!(
                                error = %write_err,
                                "reused resident Claude process closed stdin; respawning once"
                            );
                            retried_stale_reuse = true;
                            continue 'turn_attempt;
                        }
                        if matches_session_not_found_message(&stderr_text) {
                            return Err(AgentError::SessionNotFound {
                                native_session_id: effective_resume_id,
                                message: stderr_text,
                            });
                        }
                    }
                    return Err(write_err);
                }

                let mut normalizer = StreamNormalizer::new(effective_resume_id.clone());
                let mut control_tasks: JoinSet<()> = JoinSet::new();
                let mut interrupt_requested = false;
                let mut interrupt_deadline: Option<tokio::time::Instant> = None;
                let mut received_any_frame = false;

                enum TurnEvent {
                    StdoutLine(Result<Option<String>, LineReadError>),
                    TriggerInterrupt,
                    InterruptTimeout,
                }

                loop {
                    // Reap any completed background control-request tasks to prevent unbounded growth.
                    while control_tasks.try_join_next().is_some() {}

                    if !interrupt_requested
                        && (request.cancel.is_cancelled() || *interrupt_rx.borrow())
                    {
                        interrupt_requested = true;
                        interrupt_deadline =
                            Some(tokio::time::Instant::now() + self.interrupt_grace);
                        send_graceful_interrupt(&live.stdin).await;
                        continue;
                    }

                    let next_event = tokio::select! {
                        biased;
                        () = async {
                            if let Some(deadline) = interrupt_deadline {
                                tokio::time::sleep_until(deadline).await;
                            } else {
                                std::future::pending::<()>().await;
                            }
                        }, if interrupt_deadline.is_some() => TurnEvent::InterruptTimeout,
                        () = request.cancel.cancelled(), if !interrupt_requested => TurnEvent::TriggerInterrupt,
                        changed = interrupt_rx.changed(), if !interrupt_requested => {
                            if changed.is_ok() && *interrupt_rx.borrow() {
                                TurnEvent::TriggerInterrupt
                            } else {
                                continue;
                            }
                        }
                        line_res = read_bounded_line(&mut live.stdout, MAX_NDJSON_LINE_BYTES) => {
                            TurnEvent::StdoutLine(line_res)
                        }
                    };

                    match next_event {
                        TurnEvent::TriggerInterrupt => {
                            interrupt_requested = true;
                            interrupt_deadline =
                                Some(tokio::time::Instant::now() + self.interrupt_grace);
                            send_graceful_interrupt(&live.stdin).await;
                        }
                        TurnEvent::InterruptTimeout => {
                            control_tasks.abort_all();
                            if let Some(stuck) = live_guard.take() {
                                stuck
                                    .terminate_and_cleanup(self.terminate_grace, false)
                                    .await;
                            }
                            return Err(AgentError::Interrupted {
                                reason: "run interrupted (process tree force-terminated after graceful interrupt timeout)".to_owned(),
                            });
                        }
                        TurnEvent::StdoutLine(Ok(Some(raw_line))) => {
                            let trimmed = raw_line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }

                            let wire_msg = match parse_wire_message(trimmed) {
                                Ok(msg) => msg,
                                Err(err) => {
                                    debug!(
                                        error = %err,
                                        "ignoring non-JSON diagnostic line on Claude CLI stdout"
                                    );
                                    continue;
                                }
                            };
                            received_any_frame = true;

                            match normalizer.normalize_message(wire_msg) {
                                NormalizedAction::Events(events) => {
                                    for event in events {
                                        if let AgentEvent::SessionStarted {
                                            ref native_session_id,
                                            ..
                                        } = event
                                        {
                                            update_session_native_id(&session, native_session_id);
                                            if spawned_with_fork {
                                                mark_fork_consumed(&session);
                                            }
                                        }
                                        sink.emit(event).await?;
                                    }
                                }
                                NormalizedAction::ControlRequest(ctrl_req) => {
                                    let stdin_clone = live.stdin.clone();
                                    let active_policy_handle = Arc::clone(&live.active_policy);
                                    let policy_snapshot = active_policy_handle
                                        .lock()
                                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                                        .clone();
                                    let interactions_clone = Arc::clone(&request.interactions);
                                    let sink_clone = Arc::clone(&sink);

                                    control_tasks.spawn(async move {
                                        let outcome = handle_inbound_control_request(
                                            ctrl_req,
                                            &policy_snapshot,
                                            interactions_clone.as_ref(),
                                        )
                                        .await;

                                        for post_event in outcome.post_events {
                                            if let AgentEvent::PolicyModeChanged {
                                                permission_mode,
                                                plan_mode,
                                            } = post_event
                                            {
                                                let mut policy_guard = active_policy_handle
                                                    .lock()
                                                    .unwrap_or_else(|poisoned| {
                                                        poisoned.into_inner()
                                                    });
                                                if let Some(pm) = permission_mode {
                                                    policy_guard.permission_mode = pm;
                                                }
                                                if let Some(plan) = plan_mode {
                                                    policy_guard.plan_mode = plan;
                                                }
                                            }
                                            if let Err(err) = sink_clone.emit(post_event).await {
                                                debug!(
                                                    error = %err,
                                                    "failed to emit post-control event to sink"
                                                );
                                            }
                                        }

                                        if let Err(err) =
                                            stdin_clone.write_json(&outcome.response_json).await
                                        {
                                            debug!(
                                                error = %err,
                                                "failed writing control_response to Claude CLI stdin"
                                            );
                                        }
                                    });
                                }
                                NormalizedAction::ControlResponse(ctrl_resp) => {
                                    debug!(
                                        response = ?ctrl_resp.response,
                                        "received Claude CLI control_response"
                                    );
                                }
                                NormalizedAction::Completed { events, outcome } => {
                                    control_tasks.abort_all();
                                    if let Some(ref native_id) = outcome.native_session_id {
                                        update_session_native_id(&session, native_id);
                                        if spawned_with_fork {
                                            mark_fork_consumed(&session);
                                        }
                                    }
                                    if interrupt_requested {
                                        return Err(AgentError::Interrupted {
                                            reason: "run interrupted".to_owned(),
                                        });
                                    }
                                    for event in events {
                                        sink.emit(event).await?;
                                    }
                                    return Ok(outcome);
                                }
                                NormalizedAction::Failed { events, error } => {
                                    control_tasks.abort_all();
                                    for event in events {
                                        sink.emit(event).await?;
                                    }
                                    if interrupt_requested {
                                        return Err(AgentError::Interrupted {
                                            reason: "run interrupted".to_owned(),
                                        });
                                    }
                                    return Err(error);
                                }
                            }
                        }
                        TurnEvent::StdoutLine(Ok(None)) => {
                            control_tasks.abort_all();
                            let (exit_code, stderr_text) = if let Some(mut exited) =
                                live_guard.take()
                            {
                                let status = tokio::time::timeout(
                                    Duration::from_secs(2),
                                    exited.child.wait(),
                                )
                                .await
                                .ok()
                                .and_then(Result::ok);
                                // Allow stderr collector a brief moment to flush remaining lines.
                                if tokio::time::timeout(
                                    Duration::from_millis(150),
                                    &mut exited.stderr_task,
                                )
                                .await
                                .is_err()
                                {
                                    debug!("stderr collector did not drain within 150ms on EOF");
                                }
                                exited.stderr_task.abort();
                                let stderr_summary = exited.collect_stderr_summary();
                                if status.is_some() {
                                    exited.unregister_process_record();
                                } else {
                                    // Child did not exit within 2s of stdout EOF: terminate its
                                    // entire process tree so no lingering child/grandchild survives.
                                    exited
                                        .terminate_and_cleanup(self.terminate_grace, false)
                                        .await;
                                }
                                (status.and_then(|s| s.code()), stderr_summary)
                            } else {
                                (None, String::new())
                            };

                            if interrupt_requested {
                                return Err(AgentError::Interrupted {
                                    reason: "run interrupted".to_owned(),
                                });
                            }

                            // If a reused resident process exited between turns before emitting any
                            // frame for this turn, respawn cleanly once (avoiding TOCTOU race).
                            if reused_existing
                                && !retried_stale_reuse
                                && !received_any_frame
                                && !request.cancel.is_cancelled()
                            {
                                debug!(
                                    exit_code = ?exit_code,
                                    "reused resident Claude process exited before emitting turn frames; respawning once"
                                );
                                retried_stale_reuse = true;
                                continue 'turn_attempt;
                            }

                            let detail = if !stderr_text.trim().is_empty() {
                                stderr_text.trim().to_owned()
                            } else if let Some(code) = exit_code {
                                format!(
                                    "Claude Code CLI exited with status {code} before emitting terminal result"
                                )
                            } else {
                                "Claude Code CLI closed stdout before emitting terminal result"
                                    .to_owned()
                            };

                            return Err(classify_claude_error(
                                &detail,
                                normalizer.native_session_id().map(ToOwned::to_owned),
                                None,
                            ));
                        }
                        TurnEvent::StdoutLine(Err(line_err)) => {
                            control_tasks.abort_all();
                            if let Some(bad) = live_guard.take() {
                                bad.terminate_and_cleanup(self.terminate_grace, false).await;
                            }
                            return Err(AgentError::Protocol {
                                code: None,
                                message: line_err.to_string(),
                            });
                        }
                    }
                }
            }
        })
    }

    fn interrupt<'a>(
        &'a self,
        session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let Some(session) = self.get_session(session_id) else {
                return Ok(());
            };
            let _ = session.interrupt_tx.send_replace(true);

            // If no active `send()` turn currently owns `session.live`, forward an interrupt
            // control request directly to any resident idle child process.
            if let Ok(live_guard) = session.live.try_lock()
                && let Some(live) = live_guard.as_ref()
            {
                send_graceful_interrupt(&live.stdin).await;
            }
            Ok(())
        })
    }

    fn dispose<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            let removed = {
                let mut guard = self
                    .sessions
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.remove(session_id)
            };

            if let Some(session) = removed {
                let _ = session.interrupt_tx.send_replace(true);
                let mut live_guard = session.live.lock().await;
                if let Some(live) = live_guard.take() {
                    live.terminate_and_cleanup(self.terminate_grace, true).await;
                }
            }
            Ok(())
        })
    }

    fn is_session_not_found(&self, error: &AgentError) -> bool {
        is_claude_session_not_found_error(error)
    }
}

async fn send_graceful_interrupt(stdin: &StdinWriter) {
    let req_id = format!("int_{}", Uuid::new_v4().simple());
    let payload = build_interrupt_request_json(&req_id);
    if let Err(err) = stdin.write_json(&payload).await {
        debug!(
            request_id = %req_id,
            error = %err,
            "failed sending graceful interrupt control_request to Claude CLI stdin"
        );
    }
}

fn update_session_native_id(session: &ClaudeSession, native_id: &str) {
    let trimmed = native_id.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut guard = session
        .resume_native_session_id
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(trimmed.to_owned());
}

fn mark_fork_consumed(session: &ClaudeSession) {
    let mut guard = session
        .fork_consumed
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = true;
}

fn spawn_stderr_collector(
    stderr: Option<tokio::process::ChildStderr>,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Some(pipe) = stderr else {
            return;
        };
        let mut reader = BufReader::new(pipe);
        loop {
            match read_truncated_line(&mut reader, MAX_STDERR_LINE_BYTES).await {
                Ok(None) | Err(_) => break,
                Ok(Some(raw_line)) => {
                    let line = raw_line.trim().to_owned();
                    if line.is_empty() {
                        continue;
                    }
                    debug!(target: "pigcode_host::agents::claude::stderr", line = %line);
                    let mut guard = tail.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if guard.len() >= MAX_STDERR_TAIL_LINES {
                        guard.pop_front();
                    }
                    guard.push_back(line);
                }
            }
        }
    })
}

async fn read_truncated_line<R>(reader: &mut R, max_bytes: usize) -> std::io::Result<Option<String>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    let mut saw_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            if !saw_any {
                return Ok(None);
            }
            break;
        }
        saw_any = true;
        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let remaining_cap = max_bytes.saturating_sub(buf.len());
            let copy_len = newline_pos.min(remaining_cap);
            buf.extend_from_slice(&available[..copy_len]);
            reader.consume(newline_pos + 1);
            break;
        }
        let chunk_len = available.len();
        let remaining_cap = max_bytes.saturating_sub(buf.len());
        let copy_len = chunk_len.min(remaining_cap);
        buf.extend_from_slice(&available[..copy_len]);
        reader.consume(chunk_len);
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}
