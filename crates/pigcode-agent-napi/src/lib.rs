//! Thin Node-API v9 (`napi-rs`) wrapper exposing [`pigcode_agents`] as `@pigcode/agent-native`.
//!
//! All CLI/subprocess and blocking I/O run inside an [`AgentRuntime`]-owned dedicated Tokio
//! multi-thread runtime so the Node/Electron event loop is never blocked.

mod dto;
mod error;
mod interaction;

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use napi::Result;
use napi_derive::napi;
use pigcode_agents::acp::AcpAdapter;
use pigcode_agents::claude::ClaudeAdapter;
use pigcode_agents::codex::CodexAdapter;
use pigcode_agents::grok::GrokBuildAdapter;
use pigcode_agents::muse::MuseAdapter;
use pigcode_agents::opencode::OpenCodeAdapter;
use pigcode_agents::pi::PiAdapter;
use pigcode_agents::support::ensure_rustls_ring_provider;
use pigcode_agents::support::fs::{
    build_augmented_path, default_extra_path_dirs, ensure_profile_dir,
};
use pigcode_agents::{
    AgentAdapter, AgentError, AgentLaunchConfig, AgentRegistry, CancelController, CancelSignal,
    CompactTurnRequest, CreateSessionRequest, DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry,
    RunEventSink, SendTurnRequest, SteerTurnRequest,
};
use pigcode_protocol::{RunId, ThreadId};
use tokio::runtime::{Builder as TokioRuntimeBuilder, Runtime as TokioRuntime};
use tokio::sync::watch;
use uuid::Uuid;

use crate::dto::{
    CompactTurnInput, CreateSessionInput, LaunchConfigInput, SendTurnInput, SteerTurnInput,
};
use crate::error::{agent_error_to_napi, internal_error, invalid_config_error};
use crate::interaction::{
    InteractionRegistry, NapiEventSink, NapiInteractionHandler, StringCallback,
};

/// Options passed to `new AgentRuntime(options)`.
#[napi(object)]
#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    /// Private profile directory storing `agent-processes.json`, `runtime/`, and managed homes.
    pub profile_dir: String,
    /// Optional login shell `PATH`; call `captureLoginShellPath()` first in GUI apps when needed.
    pub shell_path: Option<String>,
    /// Automatically sweep orphaned agent process trees left from a prior crash (default `true`).
    pub sweep_orphans_on_start: Option<bool>,
    /// Grace window in milliseconds between `SIGTERM`/`taskkill /T` and forced kill on startup.
    pub orphan_sweep_grace_ms: Option<u32>,
}

/// Static capability metadata describing one registered coding agent adapter.
#[napi(object)]
#[derive(Debug, Clone)]
pub struct AdapterInfo {
    pub id: String,
    pub display_name: String,
    pub handles_images: bool,
    pub features: HashMap<String, bool>,
    pub execution_modes: Vec<String>,
}

/// Summary returned by `sweepOrphanedProcesses`.
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct SweepReport {
    pub terminated_gracefully: Vec<u32>,
    pub killed_forcibly: Vec<u32>,
    pub already_exited: Vec<u32>,
    pub skipped_pid_reused: Vec<u32>,
    pub skipped_protected: Vec<u32>,
    pub failed: Vec<u32>,
    pub recovered_corrupt_snapshot: bool,
}

impl From<pigcode_agents::SweepReport> for SweepReport {
    fn from(report: pigcode_agents::SweepReport) -> Self {
        Self {
            terminated_gracefully: report.terminated_gracefully,
            killed_forcibly: report.killed_forcibly,
            already_exited: report.already_exited,
            skipped_pid_reused: report.skipped_pid_reused,
            skipped_protected: report.skipped_protected,
            failed: report.failed,
            recovered_corrupt_snapshot: report.recovered_corrupt_snapshot,
        }
    }
}

/// Captures the user's login shell `PATH` without mutating process environment variables.
/// Returns `null` on Windows or if the probe fails/times out.
#[napi]
pub async fn capture_login_shell_path() -> Option<String> {
    pigcode_agents::support::fs::capture_login_shell_path()
        .await
        .map(|os| os.to_string_lossy().into_owned())
}

/// Sweeps orphaned agent process trees recorded in `<profileDir>/agent-processes.json`.
#[napi]
pub async fn sweep_orphaned_processes(
    profile_dir: String,
    grace_ms: Option<u32>,
) -> Result<SweepReport> {
    if profile_dir.trim().is_empty() {
        return Err(invalid_config_error("profileDir must not be empty"));
    }
    let grace = grace_duration(grace_ms);
    let path = PathBuf::from(profile_dir);
    let report = pigcode_agents::sweep_orphaned_processes_with_grace(&path, grace)
        .await
        .map_err(|err| internal_error(format!("failed to sweep orphaned processes: {err}")))?;
    Ok(report.into())
}

struct SessionRecord {
    adapter: Arc<dyn AgentAdapter>,
    session_id: String,
    default_host_session_id: String,
    default_thread_id: ThreadId,
    default_cwd: PathBuf,
    on_interaction: Arc<Mutex<Option<StringCallback>>>,
}

impl SessionRecord {
    fn close_callback(&self) {
        let _dropped = self
            .on_interaction
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

struct RuntimeInner {
    profile_dir: PathBuf,
    effective_path: OsString,
    registry: AgentRegistry,
    acp_adapter: Arc<AcpAdapter>,
    process_tree: ProcessTreeRegistry,
    interactions: Arc<InteractionRegistry>,
    sessions: Mutex<HashMap<String, Arc<SessionRecord>>>,
    active_runs: Mutex<HashMap<(String, String), CancelController>>,
    shutdown_tx: watch::Sender<bool>,
    ready_rx: watch::Receiver<bool>,
    rt: Mutex<Option<TokioRuntime>>,
}

impl Drop for RuntimeInner {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send_replace(true);
        self.interactions.cancel_all();
        if let Some(rt) = self
            .rt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            // Never block or panic if dropped from an async/Tokio worker thread.
            rt.shutdown_background();
        }
    }
}

impl RuntimeInner {
    fn runtime_handle(&self) -> Result<tokio::runtime::Handle> {
        let guard = self
            .rt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_ref().map(|rt| rt.handle().clone()).ok_or_else(|| {
            agent_error_to_napi(
                &AgentError::Interrupted {
                    reason: "AgentRuntime has already been shut down".to_owned(),
                },
                None,
            )
        })
    }

    async fn wait_ready(&self) {
        let mut rx = self.ready_rx.clone();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    fn adapter(&self, adapter_id: &str) -> Result<Arc<dyn AgentAdapter>> {
        self.registry.get(adapter_id).ok_or_else(|| {
            agent_error_to_napi(
                &AgentError::AdapterNotFound {
                    agent_id: adapter_id.to_owned(),
                },
                None,
            )
        })
    }

    fn parse_launch_config(&self, config_json: &str) -> Result<AgentLaunchConfig> {
        let input = parse_json_or_default::<LaunchConfigInput>(config_json, "configJson")?;
        Ok(input.into_launch_config(&self.profile_dir, &self.effective_path))
    }

    fn register_run(&self, session_id: &str, run_id: &str, ctrl: CancelController) {
        self.active_runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert((session_id.to_owned(), run_id.to_owned()), ctrl);
    }

    fn unregister_run(&self, session_id: &str, run_id: &str) {
        self.active_runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(session_id.to_owned(), run_id.to_owned()));
    }

    fn cancel_session_runs(&self, session_id: &str) {
        let controllers: Vec<CancelController> = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let keys: Vec<(String, String)> = guard
                .keys()
                .filter(|(sid, _)| sid == session_id)
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| guard.remove(&key))
                .collect()
        };
        for ctrl in controllers {
            ctrl.cancel();
        }
    }

    fn cancel_all_runs(&self) {
        let controllers: Vec<CancelController> = {
            let mut guard = self
                .active_runs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, ctrl)| ctrl).collect()
        };
        for ctrl in controllers {
            ctrl.cancel();
        }
    }
}

struct ActiveRunGuard {
    inner: Arc<RuntimeInner>,
    session_id: String,
    run_id: String,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        self.inner.unregister_run(&self.session_id, &self.run_id);
    }
}

/// Owns the dedicated Tokio runtime, registered agent adapters, active sessions, pending
/// interaction waiters, and `agent-processes.json` process-tree tracking for one `profileDir`.
#[napi]
pub struct AgentRuntime {
    inner: Arc<RuntimeInner>,
}

#[napi]
impl AgentRuntime {
    /// Creates a new `AgentRuntime` with all 7 built-in Pigcode agent adapters registered.
    #[napi(constructor)]
    pub fn new(options: RuntimeOptions) -> Result<Self> {
        ensure_rustls_ring_provider();

        let trimmed = options.profile_dir.trim();
        if trimmed.is_empty() {
            return Err(invalid_config_error("profileDir must not be empty"));
        }
        let profile_dir = PathBuf::from(trimmed);
        ensure_profile_dir(&profile_dir)
            .map_err(|err| invalid_config_error(format!("invalid profileDir: {err}")))?;

        let base_path = options
            .shell_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(OsString::from)
            .or_else(|| std::env::var_os("PATH"));
        let home = env_non_empty("HOME")
            .or_else(|| env_non_empty("USERPROFILE"))
            .map(PathBuf::from);
        let effective_path = build_augmented_path(
            base_path.as_deref(),
            &default_extra_path_dirs(home.as_deref()),
        );

        let rt = TokioRuntimeBuilder::new_multi_thread()
            .enable_all()
            .thread_name("pigcode-agent-napi")
            .build()
            .map_err(|err| internal_error(format!("failed to create Tokio runtime: {err}")))?;

        let process_tree = ProcessTreeRegistry::new(&profile_dir);
        let acp_adapter = Arc::new(AcpAdapter::new());
        let registry = AgentRegistry::new();
        registry.register(Arc::new(ClaudeAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::new(CodexAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::clone(&acp_adapter) as Arc<dyn AgentAdapter>);
        registry.register(Arc::new(OpenCodeAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::new(PiAdapter::with_process_tree(process_tree.clone())));
        registry.register(Arc::new(MuseAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::new(GrokBuildAdapter::with_process_tree(
            process_tree.clone(),
        )));

        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let sweep_on_start = options.sweep_orphans_on_start.unwrap_or(true);
        let (ready_tx, ready_rx) = watch::channel(!sweep_on_start);
        if sweep_on_start {
            let sweep_dir = profile_dir.clone();
            let grace = grace_duration(options.orphan_sweep_grace_ms);
            rt.spawn(async move {
                let _sweep =
                    pigcode_agents::sweep_orphaned_processes_with_grace(&sweep_dir, grace).await;
                let _ = ready_tx.send_replace(true);
            });
        }

        Ok(Self {
            inner: Arc::new(RuntimeInner {
                profile_dir,
                effective_path,
                registry,
                acp_adapter,
                process_tree,
                interactions: Arc::new(InteractionRegistry::default()),
                sessions: Mutex::new(HashMap::new()),
                active_runs: Mutex::new(HashMap::new()),
                shutdown_tx,
                ready_rx,
                rt: Mutex::new(Some(rt)),
            }),
        })
    }

    /// Returns static metadata for all registered adapters sorted deterministically by ID.
    #[napi]
    pub fn list_adapters(&self) -> Vec<AdapterInfo> {
        self.inner
            .registry
            .list()
            .into_iter()
            .map(|adapter| AdapterInfo {
                id: adapter.id().to_owned(),
                display_name: adapter.display_name().to_owned(),
                handles_images: adapter.handles_images(),
                features: adapter
                    .features()
                    .as_pairs()
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect(),
                execution_modes: adapter
                    .execution_modes()
                    .into_iter()
                    .filter_map(|mode| {
                        serde_json::to_value(mode)
                            .ok()
                            .and_then(|v| v.as_str().map(str::to_owned))
                    })
                    .collect(),
            })
            .collect()
    }

    /// Probes binary availability, version, and auth status for `adapterId`.
    /// Returns serialized `AgentDetection` JSON.
    #[napi]
    pub async fn detect(&self, adapter_id: String, config_json: String) -> Result<String> {
        let adapter = self.inner.adapter(&adapter_id)?;
        let config = self.inner.parse_launch_config(&config_json)?;
        let handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        handle
            .spawn(async move {
                inner.wait_ready().await;
                let detection = adapter
                    .detect(&config)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;
                to_json_string(&detection, "AgentDetection")
            })
            .await
            .map_err(join_error)?
    }

    /// Lists selectable models for `adapterId`. When `passive` is `true`, performs a
    /// non-interactive read without spawning discovery sessions. Returns `AgentModelOption[]` JSON.
    #[napi]
    pub async fn list_models(
        &self,
        adapter_id: String,
        config_json: String,
        passive: Option<bool>,
    ) -> Result<String> {
        let adapter = self.inner.adapter(&adapter_id)?;
        let config = self.inner.parse_launch_config(&config_json)?;
        let passive = passive.unwrap_or(false);
        let handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        handle
            .spawn(async move {
                inner.wait_ready().await;
                let models = if passive {
                    adapter.passive_models(&config).await
                } else {
                    adapter.list_models(&config).await
                }
                .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;
                to_json_string(&models, "AgentModelOption[]")
            })
            .await
            .map_err(join_error)?
    }

    /// Invalidates cached model catalogs for `adapterId` (or all entries when `configJson` is null).
    #[napi]
    pub fn invalidate_model_cache(
        &self,
        adapter_id: String,
        config_json: Option<String>,
    ) -> Result<()> {
        let adapter = self.inner.adapter(&adapter_id)?;
        let config = match config_json {
            Some(raw) if !raw.trim().is_empty() => Some(self.inner.parse_launch_config(&raw)?),
            _ => None,
        };
        adapter.invalidate_model_cache(config.as_ref());
        Ok(())
    }

    /// Lists slash commands exposed by `adapterId`. Returns `AgentSlashCommand[]` JSON.
    #[napi]
    pub async fn list_commands(&self, adapter_id: String, config_json: String) -> Result<String> {
        let adapter = self.inner.adapter(&adapter_id)?;
        let config = self.inner.parse_launch_config(&config_json)?;
        let handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        handle
            .spawn(async move {
                inner.wait_ready().await;
                let commands = adapter
                    .list_commands(&config)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;
                to_json_string(&commands, "AgentSlashCommand[]")
            })
            .await
            .map_err(join_error)?
    }

    /// Creates or resumes a live agent session for `adapterId`.
    #[napi]
    pub async fn create_session(
        &self,
        adapter_id: String,
        request_json: String,
        #[napi(ts_arg_type = "(requestJson: string) => void")] on_interaction: StringCallback,
    ) -> Result<AgentSession> {
        let adapter = self.inner.adapter(&adapter_id)?;
        let input: CreateSessionInput = parse_json(&request_json, "requestJson")?;
        let host_session_id = input
            .host_session_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4()));
        let thread_id = ThreadId(
            input
                .thread_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("thr_{}", Uuid::new_v4())),
        );
        let cwd = input.cwd;
        let launch_config = input
            .launch_config
            .into_launch_config(&self.inner.profile_dir, &self.inner.effective_path);

        let request = CreateSessionRequest {
            host_session_id: host_session_id.clone(),
            thread_id: thread_id.clone(),
            cwd: cwd.clone(),
            resume_native_session_id: input.resume_native_session_id,
            fork_session: input.fork_session,
            policy: input.policy,
            launch_config,
            mcp_endpoint: input.mcp_endpoint,
            compiled_mcp: input.compiled_mcp,
            claude_settings_json: input.claude_settings_json,
            capabilities_fingerprint: input.capabilities_fingerprint,
        };

        let rt_handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        rt_handle
            .spawn(async move {
                inner.wait_ready().await;
                let session_handle = adapter
                    .create_session(request)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;

                let session_id = session_handle.session_id.clone();
                let record = Arc::new(SessionRecord {
                    adapter,
                    session_id: session_id.clone(),
                    default_host_session_id: host_session_id,
                    default_thread_id: thread_id,
                    default_cwd: cwd,
                    on_interaction: Arc::new(Mutex::new(Some(on_interaction))),
                });

                inner
                    .sessions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(session_id.clone(), Arc::clone(&record));

                Ok(AgentSession {
                    inner,
                    record,
                    adapter_id,
                    session_id,
                    native_session_id: session_handle.native_session_id,
                    live_only: session_handle.live_only,
                })
            })
            .await
            .map_err(join_error)?
    }

    /// Resolves a pending approval or question request pushed via `onInteraction`.
    /// Returns `true` if the response was delivered, or `false` if no matching waiter exists.
    #[napi]
    pub fn resolve_interaction(&self, request_id: String, response_json: String) -> Result<bool> {
        self.inner
            .interactions
            .resolve(&request_id, &response_json)
            .map_err(invalid_config_error)
    }

    /// Gracefully cancels active turns, disposes all live sessions, terminates tracked child
    /// process trees, releases JS callbacks, and shuts down the internal Tokio runtime.
    #[napi]
    pub async fn shutdown(&self, grace_ms: Option<u32>) -> Result<()> {
        let grace = grace_duration(grace_ms);
        let _ = self.inner.shutdown_tx.send_replace(true);
        self.inner.cancel_all_runs();
        self.inner.interactions.cancel_all();

        let sessions: Vec<Arc<SessionRecord>> = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, record)| record)
            .collect();
        for record in &sessions {
            record.close_callback();
        }

        let maybe_handle = self
            .inner
            .rt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|rt| rt.handle().clone());

        if let Some(handle) = maybe_handle {
            let inner = Arc::clone(&self.inner);
            let _joined = handle
                .spawn(async move {
                    inner.wait_ready().await;
                    for record in sessions {
                        let _disposed = record.adapter.dispose(&record.session_id).await;
                    }
                    inner.acp_adapter.dispose_all().await;
                    let _terminated = inner.process_tree.terminate_all(grace).await;
                })
                .await;
        }

        let maybe_rt = self
            .inner
            .rt
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(rt) = maybe_rt {
            let _shutdown = napi::tokio::task::spawn_blocking(move || {
                rt.shutdown_timeout(grace);
            })
            .await;
        }

        Ok(())
    }
}

/// Live handle to an agent session created by `AgentRuntime.createSession`.
#[napi]
pub struct AgentSession {
    inner: Arc<RuntimeInner>,
    record: Arc<SessionRecord>,
    adapter_id: String,
    session_id: String,
    native_session_id: Option<String>,
    live_only: bool,
}

#[napi]
impl AgentSession {
    #[napi(getter)]
    pub fn session_id(&self) -> String {
        self.session_id.clone()
    }

    #[napi(getter)]
    pub fn adapter_id(&self) -> String {
        self.adapter_id.clone()
    }

    #[napi(getter)]
    pub fn native_session_id(&self) -> Option<String> {
        self.native_session_id.clone()
    }

    #[napi(getter)]
    pub fn live_only(&self) -> bool {
        self.live_only
    }

    /// Executes one turn on this session, streaming serialized `AgentEvent` JSON to `onEvent`.
    /// Returns serialized `TurnOutcome` JSON.
    #[napi]
    pub async fn send(
        &self,
        request_json: String,
        #[napi(ts_arg_type = "(eventJson: string) => void")] on_event: StringCallback,
    ) -> Result<String> {
        let input: SendTurnInput = parse_json(&request_json, "requestJson")?;
        let run_id_str = input
            .run_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("run_{}", Uuid::new_v4()));
        let (cancel_ctrl, cancel_sig) = CancelSignal::channel();
        let interactions = Arc::new(NapiInteractionHandler::new(
            Arc::clone(&self.inner.interactions),
            Arc::clone(&self.record.on_interaction),
            self.session_id.clone(),
            run_id_str.clone(),
            cancel_sig.clone(),
            self.inner.shutdown_tx.subscribe(),
        ));
        let request = SendTurnRequest {
            session_id: self.session_id.clone(),
            host_session_id: input
                .host_session_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.record.default_host_session_id.clone()),
            native_session_id: input.native_session_id,
            thread_id: input
                .thread_id
                .filter(|s| !s.trim().is_empty())
                .map(ThreadId)
                .unwrap_or_else(|| self.record.default_thread_id.clone()),
            run_id: RunId(run_id_str.clone()),
            cwd: input.cwd.unwrap_or_else(|| self.record.default_cwd.clone()),
            prompt: input.prompt,
            attachments: input.attachments,
            skill_refs: input.skill_refs,
            policy: input.policy,
            mcp_endpoint: input.mcp_endpoint,
            compiled_mcp: input.compiled_mcp,
            claude_settings_json: input.claude_settings_json,
            capabilities_fingerprint: input.capabilities_fingerprint,
            cancel: cancel_sig,
            interactions,
        };

        let sink: Arc<dyn RunEventSink> = Arc::new(NapiEventSink::new(on_event));
        let rt_handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        let adapter = Arc::clone(&self.record.adapter);
        let session_id = self.session_id.clone();

        inner.register_run(&session_id, &run_id_str, cancel_ctrl);
        let guard = ActiveRunGuard {
            inner: Arc::clone(&inner),
            session_id,
            run_id: run_id_str,
        };

        rt_handle
            .spawn(async move {
                let _guard = guard;
                let outcome = adapter
                    .send(request, sink)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;
                to_json_string(&outcome, "TurnOutcome")
            })
            .await
            .map_err(join_error)?
    }

    /// Requests cancellation of an active turn identified by `runId`.
    #[napi]
    pub async fn interrupt(&self, run_id: String) -> Result<()> {
        if let Some(ctrl) = self
            .inner
            .active_runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&(self.session_id.clone(), run_id.clone()))
            .cloned()
        {
            ctrl.cancel();
        }
        let rt_handle = self.inner.runtime_handle()?;
        let adapter = Arc::clone(&self.record.adapter);
        let session_id = self.session_id.clone();
        rt_handle
            .spawn(async move {
                adapter
                    .interrupt(&session_id, &RunId(run_id))
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))
            })
            .await
            .map_err(join_error)?
    }

    /// Injects a mid-turn follow-up message when supported natively by the adapter.
    #[napi]
    pub async fn steer(&self, request_json: String) -> Result<bool> {
        let input: SteerTurnInput = parse_json(&request_json, "requestJson")?;
        let request = SteerTurnRequest {
            session_id: self.session_id.clone(),
            run_id: RunId(input.run_id),
            cwd: input.cwd.unwrap_or_else(|| self.record.default_cwd.clone()),
            prompt: input.prompt,
            attachments: input.attachments,
            skill_refs: input.skill_refs,
        };
        let rt_handle = self.inner.runtime_handle()?;
        let adapter = Arc::clone(&self.record.adapter);
        rt_handle
            .spawn(async move {
                adapter
                    .steer_turn(request)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))
            })
            .await
            .map_err(join_error)?
    }

    /// Runs a native context compaction turn, streaming serialized `AgentEvent` JSON to `onEvent`.
    /// Returns serialized `TurnOutcome` JSON.
    #[napi]
    pub async fn compact(
        &self,
        request_json: String,
        #[napi(ts_arg_type = "(eventJson: string) => void")] on_event: StringCallback,
    ) -> Result<String> {
        let input: CompactTurnInput = parse_json(&request_json, "requestJson")?;
        let run_id_str = input
            .run_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("cmp_{}", Uuid::new_v4()));
        let (cancel_ctrl, cancel_sig) = CancelSignal::channel();
        let interactions = Arc::new(NapiInteractionHandler::new(
            Arc::clone(&self.inner.interactions),
            Arc::clone(&self.record.on_interaction),
            self.session_id.clone(),
            run_id_str.clone(),
            cancel_sig.clone(),
            self.inner.shutdown_tx.subscribe(),
        ));
        let request = CompactTurnRequest {
            session_id: self.session_id.clone(),
            host_session_id: input
                .host_session_id
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| self.record.default_host_session_id.clone()),
            native_session_id: input.native_session_id,
            thread_id: input
                .thread_id
                .filter(|s| !s.trim().is_empty())
                .map(ThreadId)
                .unwrap_or_else(|| self.record.default_thread_id.clone()),
            run_id: RunId(run_id_str.clone()),
            cwd: input.cwd.unwrap_or_else(|| self.record.default_cwd.clone()),
            instructions: input.instructions,
            prior_context_tokens: input.prior_context_tokens,
            policy: input.policy,
            mcp_endpoint: input.mcp_endpoint,
            compiled_mcp: input.compiled_mcp,
            claude_settings_json: input.claude_settings_json,
            capabilities_fingerprint: input.capabilities_fingerprint,
            cancel: cancel_sig,
            interactions,
        };

        let sink: Arc<dyn RunEventSink> = Arc::new(NapiEventSink::new(on_event));
        let rt_handle = self.inner.runtime_handle()?;
        let inner = Arc::clone(&self.inner);
        let adapter = Arc::clone(&self.record.adapter);
        let session_id = self.session_id.clone();

        inner.register_run(&session_id, &run_id_str, cancel_ctrl);
        let guard = ActiveRunGuard {
            inner: Arc::clone(&inner),
            session_id,
            run_id: run_id_str,
        };

        rt_handle
            .spawn(async move {
                let _guard = guard;
                let outcome = adapter
                    .compact_turn(request, sink)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))?;
                to_json_string(&outcome, "TurnOutcome")
            })
            .await
            .map_err(join_error)?
    }

    /// Disposes this session, cancels any pending turns/interactions, and releases `onInteraction`.
    #[napi]
    pub async fn dispose(&self) -> Result<()> {
        let removed = self
            .inner
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.session_id);
        self.record.close_callback();
        self.inner.cancel_session_runs(&self.session_id);
        self.inner.interactions.cancel_session(&self.session_id);

        if removed.is_none() {
            return Ok(());
        }
        let Ok(rt_handle) = self.inner.runtime_handle() else {
            return Ok(());
        };
        let adapter = Arc::clone(&self.record.adapter);
        let session_id = self.session_id.clone();
        rt_handle
            .spawn(async move {
                adapter
                    .dispose(&session_id)
                    .await
                    .map_err(|err| agent_error_to_napi(&err, Some(adapter.as_ref())))
            })
            .await
            .map_err(join_error)?
    }
}

fn grace_duration(grace_ms: Option<u32>) -> Duration {
    grace_ms
        .map(|ms| Duration::from_millis(u64::from(ms)))
        .unwrap_or(DEFAULT_TERMINATE_GRACE)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn parse_json<T: serde::de::DeserializeOwned>(raw: &str, label: &str) -> Result<T> {
    serde_json::from_str(raw).map_err(|err| invalid_config_error(format!("invalid {label}: {err}")))
}

fn parse_json_or_default<T: serde::de::DeserializeOwned + Default>(
    raw: &str,
    label: &str,
) -> Result<T> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(T::default());
    }
    parse_json(trimmed, label)
}

fn to_json_string<T: serde::Serialize>(value: &T, label: &str) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|err| internal_error(format!("failed to serialize {label}: {err}")))
}

fn join_error(err: tokio::task::JoinError) -> napi::Error {
    internal_error(format!("agent runtime worker task failed: {err}"))
}
