//! Concurrent Agent run pool scheduler with strict per-thread serialization, bounded queueing,
//! pause-aware 120s stall detection, `StorageHandle` persistence, `ApprovalBridge` integration,
//! `is_session_not_found` single-retry handoff, and `CheckpointEngine` `baseline`/`final`
//! lifecycle coordination (RFC 02 §5.1 & §4.3).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use pigcode_protocol::methods::{
    RunInterruptResult, RunSteerResult, ThreadCompactResult, ThreadForkResult, ThreadRewindResult,
};
use pigcode_protocol::{
    CheckpointId, CheckpointPhase, ErrorCode, HostEvent, HostId, ImageAttachmentRef,
    MAX_MESSAGE_ATTACHMENTS, NoticeLevel, PermissionMode, ProjectId, RunId, RunStatus, SkillRef,
    ThreadContextUsage, ThreadContextUsageSource, ThreadEventPayload, ThreadId,
};
use thiserror::Error;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{
    AgentAdapter, AgentError, AgentEvent, AgentLaunchConfig, AgentRegistry, BoxFuture,
    CancelController, CancelSignal, CompactSessionRequest, CreateSessionRequest,
    ExecutionPolicySnapshot, RunEventSink, SendTurnRequest, SteerTurnRequest, TurnImageAttachment,
    TurnOutcome, format_prompt_with_attachment_fallback,
};
use crate::agents::approval::{ApprovalBridge, InteractionStateHook, InteractionWaitState};
use crate::agents::handoff::{
    DEFAULT_HANDOFF_TOKEN_BUDGET, FreshSessionHandoffRequest, HandoffConfig,
    MAX_SESSION_NOT_FOUND_RETRIES, build_verbatim_handoff, compose_handoff_prompt,
    estimate_tokens, prepare_fresh_session_handoff, truncate_to_token_budget,
};
use crate::agents::mcp_bridge::McpBridgeEndpoint;
use crate::agents::process_tree::{DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry};
use crate::capabilities::skills::{
    ResolvedTurnSkill, SkillsManager, format_turn_prompt_with_skills,
};
use crate::capabilities::{AgentUsageManager, McpManager};
use crate::git::{
    CaptureCheckpointRequest, CheckpointEngine, FinalizeRunCheckpointRequest, GitError,
    RestoreCheckpointRequest, resolve_repo_layout,
};
use crate::storage::{
    AgentSessionRecord, AgentSessionStatus, HandoffDelivery, HandoffStrategy, ItemAttribution,
    NewAgentSession, NewCheckpoint, NewRun, NewRunUsage, NewThreadEvent, NewThreadHandoff,
    RunStatusUpdate, StorageError, StorageHandle, ThreadPatch,
    resolve_thread_model_context_window,
};

/// Default maximum number of concurrently executing runs across distinct threads (RFC 02 §5.1).
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 4;

/// Default maximum number of queued runs waiting for a concurrency slot or busy thread (RFC 02 §5.1).
pub const DEFAULT_MAX_QUEUED_RUNS: usize = 32;

/// Default inactivity threshold before emitting a `run.stalled` notice (RFC 02 §5.1).
pub const DEFAULT_STALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Default capacity for the real-time [`HostEvent`] broadcast bus owned by [`RunScheduler`].
pub const DEFAULT_EVENT_BUS_CAPACITY: usize = 256;

/// Canonical notice key emitted when a running turn produces no events for `stall_timeout`.
pub const RUN_STALLED_NOTICE_KEY: &str = "run.stalled";

/// Canonical notice key emitted when a missing native session triggers rule-based handoff recovery.
pub const SESSION_HANDOFF_NOTICE_KEY: &str = "agent.session_handoff";

/// Behavior when a new run is submitted for a thread that already has an active or queued run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SameThreadPolicy {
    /// Enqueue the new run in FIFO order and execute it strictly after earlier runs on the same
    /// thread settle (default: guarantees per-thread serialization without blocking other threads).
    #[default]
    Queue,
    /// Immediately reject the submission with [`SchedulerError::ThreadBusy`] (`ErrorCode::ThreadBusy`).
    RejectBusy,
}

/// Configuration knobs for [`RunScheduler`].
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub host_id: HostId,
    pub max_concurrent_runs: usize,
    pub max_queued_runs: usize,
    pub stall_timeout: Duration,
    pub handoff_token_budget: usize,
    pub same_thread_policy: SameThreadPolicy,
    pub event_bus_capacity: usize,
    pub enable_checkpoints_by_default: bool,
    pub shutdown_grace: Duration,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            host_id: HostId("local".to_owned()),
            max_concurrent_runs: DEFAULT_MAX_CONCURRENT_RUNS,
            max_queued_runs: DEFAULT_MAX_QUEUED_RUNS,
            stall_timeout: DEFAULT_STALL_TIMEOUT,
            handoff_token_budget: DEFAULT_HANDOFF_TOKEN_BUDGET,
            same_thread_policy: SameThreadPolicy::Queue,
            event_bus_capacity: DEFAULT_EVENT_BUS_CAPACITY,
            enable_checkpoints_by_default: true,
            shutdown_grace: DEFAULT_TERMINATE_GRACE,
        }
    }
}

/// Errors returned synchronously by [`RunScheduler::start_run`] or control operations.
#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("thread not found: {}", .0.0)]
    ThreadNotFound(ThreadId),

    #[error("project not found: {0}")]
    ProjectNotFound(String),

    #[error("agent adapter not found: {agent_id}")]
    AdapterNotFound { agent_id: String },

    #[error("thread {} already has an active run ({})", thread_id.0, active_run_id.0)]
    ThreadBusy {
        thread_id: ThreadId,
        active_run_id: RunId,
    },

    #[error("run queue is full (limit {limit})")]
    RunQueueFull { limit: usize },

    #[error("scheduler is shutting down")]
    ShuttingDown,

    #[error("invalid run request: {0}")]
    InvalidRequest(String),
}

impl SchedulerError {
    /// Maps this scheduler error onto the canonical wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::Storage(err) => err.to_error_code(),
            Self::ThreadNotFound(_) | Self::ProjectNotFound(_) => ErrorCode::NotFound,
            Self::AdapterNotFound { .. } => ErrorCode::AgentUnavailable,
            Self::ThreadBusy { .. } => ErrorCode::ThreadBusy,
            Self::RunQueueFull { .. } => ErrorCode::RunQueueFull,
            Self::ShuttingDown => ErrorCode::Conflict,
            Self::InvalidRequest(_) => ErrorCode::InvalidParams,
        }
    }
}

/// Request payload for submitting an Agent run to [`RunScheduler::start_run`].
#[derive(Debug, Clone)]
pub struct StartRunRequest {
    /// Optional explicit run ID (defaults to `run_<uuid>`).
    pub run_id: Option<RunId>,
    pub thread_id: ThreadId,
    pub prompt: String,
    /// Optional resolved image attachments committed to this thread.
    pub attachments: Vec<TurnImageAttachment>,
    /// Optional explicit `$skill` references accompanying this user turn.
    pub skill_refs: Vec<SkillRef>,
    /// Optional adapter ID override (defaults to `thread.default_agent_id`).
    pub agent_id: Option<String>,
    /// Optional instance ID override (defaults to `thread.default_instance_id`).
    pub instance_id: Option<String>,
    /// Optional model override (defaults to `thread.last_model_id`).
    pub model_id: Option<String>,
    /// Optional permission mode override (defaults to `thread.permission_mode`).
    pub permission_mode: Option<PermissionMode>,
    /// Optional plan mode override (defaults to `thread.plan_mode`).
    pub plan_mode: Option<bool>,
    /// Optional reasoning effort tier.
    pub effort: Option<String>,
    /// Optional adapter launch configuration (binary path, env, API key, profile dir).
    pub launch_config: Option<AgentLaunchConfig>,
    /// Optional explicit workspace path (defaults to thread's active worktree or project root).
    pub workspace_path: Option<PathBuf>,
    /// Optional per-run override controlling whether Git checkpoints are captured.
    pub enable_checkpoints: Option<bool>,
}

impl StartRunRequest {
    /// Creates a minimal run request for `thread_id` with `prompt`, inheriting defaults from the thread.
    #[must_use]
    pub fn new(thread_id: ThreadId, prompt: impl Into<String>) -> Self {
        Self {
            run_id: None,
            thread_id,
            prompt: prompt.into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            agent_id: None,
            instance_id: None,
            model_id: None,
            permission_mode: None,
            plan_mode: None,
            effort: None,
            launch_config: None,
            workspace_path: None,
            enable_checkpoints: None,
        }
    }
}

/// Input request to steer an actively running Agent turn on an existing thread.
#[derive(Debug, Clone)]
pub struct SteerRunRequest {
    pub thread_id: ThreadId,
    pub run_id: Option<RunId>,
    pub prompt: String,
    pub attachments: Vec<TurnImageAttachment>,
    pub skill_refs: Vec<SkillRef>,
}

impl SteerRunRequest {
    #[must_use]
    pub fn new(thread_id: ThreadId, prompt: impl Into<String>) -> Self {
        Self {
            thread_id,
            run_id: None,
            prompt: prompt.into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
        }
    }
}

/// Immediate admission result returned by [`RunScheduler::start_run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartedRun {
    pub run_id: RunId,
    pub thread_id: ThreadId,
    pub initial_status: RunStatus,
    pub policy: ExecutionPolicySnapshot,
}

/// Terminal execution summary recorded once a run settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCompletionReport {
    pub run_id: RunId,
    pub thread_id: ThreadId,
    pub status: RunStatus,
    pub policy: ExecutionPolicySnapshot,
    pub baseline_checkpoint_id: Option<CheckpointId>,
    pub final_checkpoint_id: Option<CheckpointId>,
    pub shared_worktree: bool,
    pub changed_paths: Option<Vec<String>>,
    pub handoff_retries: u32,
    pub stall_alerts: u32,
    pub error_code: Option<ErrorCode>,
    pub error_message: Option<String>,
}

/// Live snapshot of scheduler occupancy metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SchedulerMetrics {
    pub running_runs: usize,
    pub queued_runs: usize,
    pub max_concurrent_runs: usize,
    pub max_queued_runs: usize,
    pub pending_requests: usize,
}

struct PreparedRunJob {
    run_id: RunId,
    thread_id: ThreadId,
    project_id: ProjectId,
    project_root: Option<PathBuf>,
    agent_id: String,
    instance_id: Option<String>,
    adapter: Arc<dyn AgentAdapter>,
    initial_agent_session_id: String,
    prompt: String,
    attachments: Vec<TurnImageAttachment>,
    skill_refs: Vec<SkillRef>,
    resolved_skills: Vec<ResolvedTurnSkill>,
    policy: ExecutionPolicySnapshot,
    launch_config: AgentLaunchConfig,
    workspace_path: PathBuf,
    enable_checkpoints: bool,
    cancel: CancelSignal,
    cancel_controller: CancelController,
    was_queued: bool,
}

struct ActiveRunEntry {
    thread_id: ThreadId,
    agent_id: String,
    instance_id: Option<String>,
    workspace_path: PathBuf,
    adapter: Arc<dyn AgentAdapter>,
    cancel: CancelController,
    adapter_session_id: Option<String>,
}

struct QueuedRunEntry {
    job: PreparedRunJob,
}

#[derive(Default)]
struct PoolState {
    shutting_down: bool,
    running_runs: HashMap<RunId, ActiveRunEntry>,
    busy_threads: HashMap<ThreadId, RunId>,
    queued: VecDeque<QueuedRunEntry>,
    /// In-flight admission reservations while DB rows are being inserted (prevents TOCTOU races).
    reserved_running: usize,
    reserved_queued: usize,
    reserved_threads: HashMap<ThreadId, RunId>,
    completions: HashMap<RunId, watch::Sender<Option<RunCompletionReport>>>,
    join_handles: HashMap<RunId, JoinHandle<()>>,
}

struct SchedulerInner {
    config: SchedulerConfig,
    storage: StorageHandle,
    checkpoints: CheckpointEngine,
    registry: AgentRegistry,
    approvals: ApprovalBridge,
    events_tx: broadcast::Sender<HostEvent>,
    mcp_endpoint: Mutex<Option<McpBridgeEndpoint>>,
    mcp_manager: Mutex<Option<McpManager>>,
    skills_manager: Mutex<Option<SkillsManager>>,
    agent_usage: Mutex<Option<AgentUsageManager>>,
    process_tree: Option<ProcessTreeRegistry>,
    pool: Mutex<PoolState>,
}

/// Cloneable concurrent Agent run scheduler orchestrating adapters, SQLite WAL storage,
/// interactive approvals, 16k-token handoff recovery, stall detection, and Git checkpoints.
#[derive(Clone)]
pub struct RunScheduler {
    inner: Arc<SchedulerInner>,
}

impl fmt::Debug for RunScheduler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let metrics = self.metrics();
        f.debug_struct("RunScheduler")
            .field("running", &metrics.running_runs)
            .field("queued", &metrics.queued_runs)
            .field("max_concurrent", &metrics.max_concurrent_runs)
            .field("max_queued", &metrics.max_queued_runs)
            .finish()
    }
}

impl RunScheduler {
    /// Creates a new [`RunScheduler`] with its own [`ApprovalBridge`] and [`HostEvent`] broadcast bus.
    #[must_use]
    pub fn new(
        storage: StorageHandle,
        checkpoints: CheckpointEngine,
        registry: AgentRegistry,
        config: SchedulerConfig,
    ) -> Self {
        let mut normalized = config;
        if normalized.max_concurrent_runs == 0 {
            normalized.max_concurrent_runs = 1;
        }
        if normalized.event_bus_capacity == 0 {
            normalized.event_bus_capacity = DEFAULT_EVENT_BUS_CAPACITY;
        }
        let (events_tx, _) = broadcast::channel(normalized.event_bus_capacity);
        let approvals = ApprovalBridge::new(storage.clone(), events_tx.clone());
        Self {
            inner: Arc::new(SchedulerInner {
                config: normalized,
                storage,
                checkpoints,
                registry,
                approvals,
                events_tx,
                mcp_endpoint: Mutex::new(None),
                mcp_manager: Mutex::new(None),
                skills_manager: Mutex::new(None),
                agent_usage: Mutex::new(None),
                process_tree: None,
                pool: Mutex::new(PoolState::default()),
            }),
        }
    }

    /// Creates a [`RunScheduler`] wired with an optional [`McpBridgeEndpoint`] and
    /// [`ProcessTreeRegistry`] for full host runtime integration.
    #[must_use]
    pub fn with_runtime_integrations(
        storage: StorageHandle,
        checkpoints: CheckpointEngine,
        registry: AgentRegistry,
        config: SchedulerConfig,
        mcp_endpoint: Option<McpBridgeEndpoint>,
        process_tree: Option<ProcessTreeRegistry>,
    ) -> Self {
        let mut normalized = config;
        if normalized.max_concurrent_runs == 0 {
            normalized.max_concurrent_runs = 1;
        }
        if normalized.event_bus_capacity == 0 {
            normalized.event_bus_capacity = DEFAULT_EVENT_BUS_CAPACITY;
        }
        let (events_tx, _) = broadcast::channel(normalized.event_bus_capacity);
        let approvals = ApprovalBridge::new(storage.clone(), events_tx.clone());
        Self {
            inner: Arc::new(SchedulerInner {
                config: normalized,
                storage,
                checkpoints,
                registry,
                approvals,
                events_tx,
                mcp_endpoint: Mutex::new(mcp_endpoint),
                mcp_manager: Mutex::new(None),
                skills_manager: Mutex::new(None),
                agent_usage: Mutex::new(None),
                process_tree,
                pool: Mutex::new(PoolState::default()),
            }),
        }
    }

    /// Updates or attaches the shared local Streamable HTTP MCP bridge endpoint.
    pub fn set_mcp_endpoint(&self, endpoint: Option<McpBridgeEndpoint>) {
        let mut guard = self
            .inner
            .mcp_endpoint
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = endpoint;
    }

    /// Attaches or replaces the host [`McpManager`] used to compile per-run MCP server sets.
    pub fn set_mcp_manager(&self, manager: Option<McpManager>) {
        let mut guard = self
            .inner
            .mcp_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = manager;
    }

    /// Returns a cloned handle to the attached [`McpManager`], if configured.
    #[must_use]
    pub fn mcp_manager(&self) -> Option<McpManager> {
        self.inner
            .mcp_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Attaches or replaces the host [`SkillsManager`] used for turn-level `$skill` resolution
    /// and Claude Code disabled-skill `--settings` overrides.
    pub fn set_skills_manager(&self, manager: Option<SkillsManager>) {
        let mut guard = self
            .inner
            .skills_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = manager;
    }

    /// Returns a cloned handle to the attached [`SkillsManager`], if configured.
    #[must_use]
    pub fn skills_manager(&self) -> Option<SkillsManager> {
        self.inner
            .skills_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Attaches or replaces the host [`AgentUsageManager`] used to ingest live rate-limit windows
    /// emitted during active Agent runs.
    pub fn set_agent_usage(&self, manager: Option<AgentUsageManager>) {
        let mut guard = self
            .inner
            .agent_usage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = manager;
    }

    /// Returns a cloned handle to the attached [`AgentUsageManager`], if configured.
    #[must_use]
    pub fn agent_usage(&self) -> Option<AgentUsageManager> {
        self.inner
            .agent_usage
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Returns `true` if any currently running or queued run targets `instance_id`.
    #[must_use]
    pub fn has_active_run_for_instance(&self, instance_id: &str) -> bool {
        let trimmed = instance_id.trim();
        if trimmed.is_empty() {
            return false;
        }
        let guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .running_runs
            .values()
            .any(|entry| entry.instance_id.as_deref() == Some(trimmed))
            || guard
                .queued
                .iter()
                .any(|entry| entry.job.instance_id.as_deref() == Some(trimmed))
    }

    /// Returns the shared [`ApprovalBridge`].
    #[must_use]
    pub fn approvals(&self) -> &ApprovalBridge {
        &self.inner.approvals
    }

    /// Returns the underlying [`AgentRegistry`].
    #[must_use]
    pub fn registry(&self) -> &AgentRegistry {
        &self.inner.registry
    }

    /// Returns the underlying [`StorageHandle`].
    #[must_use]
    pub fn storage(&self) -> &StorageHandle {
        &self.inner.storage
    }

    /// Returns the underlying [`CheckpointEngine`].
    #[must_use]
    pub fn checkpoints(&self) -> &CheckpointEngine {
        &self.inner.checkpoints
    }

    /// Subscribes to real-time [`HostEvent`] notifications emitted by the scheduler and approval bridge.
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.inner.events_tx.subscribe()
    }

    /// Returns a point-in-time snapshot of active/queued run counts and pending requests.
    #[must_use]
    pub fn metrics(&self) -> SchedulerMetrics {
        let guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        SchedulerMetrics {
            running_runs: guard.running_runs.len(),
            queued_runs: guard.queued.len(),
            max_concurrent_runs: self.inner.config.max_concurrent_runs,
            max_queued_runs: self.inner.config.max_queued_runs,
            pending_requests: self.inner.approvals.pending_waiter_count(),
        }
    }

    /// Returns `true` if `thread_id` currently has a running or queued run.
    #[must_use]
    pub fn is_thread_busy(&self, thread_id: &ThreadId) -> bool {
        let guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.busy_threads.contains_key(thread_id)
            || guard.reserved_threads.contains_key(thread_id)
            || guard.queued.iter().any(|q| q.job.thread_id == *thread_id)
    }

    /// Admits a new run for `request.thread_id`, locking its [`ExecutionPolicySnapshot`]
    /// immediately and either starting it in the concurrency pool or queueing it (up to
    /// `max_queued_runs`) while enforcing strict per-thread serialization.
    pub async fn start_run(&self, request: StartRunRequest) -> Result<StartedRun, SchedulerError> {
        if request.prompt.trim().is_empty()
            && request.attachments.is_empty()
            && request.skill_refs.is_empty()
        {
            return Err(SchedulerError::InvalidRequest(
                "run prompt or attachments must not be empty".to_owned(),
            ));
        }
        if request.attachments.len() > MAX_MESSAGE_ATTACHMENTS {
            return Err(SchedulerError::InvalidRequest(format!(
                "too many attachments: {} exceeds maximum {MAX_MESSAGE_ATTACHMENTS}",
                request.attachments.len()
            )));
        }

        let thread = self
            .inner
            .storage
            .get_thread(request.thread_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ThreadNotFound(request.thread_id.clone()))?;

        let agent_id = request
            .agent_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| thread.default_agent_id.clone());
        let instance_id = request.instance_id.or_else(|| {
            if agent_id == thread.default_agent_id {
                thread.default_instance_id.clone()
            } else {
                None
            }
        });
        let adapter =
            self.inner
                .registry
                .get(&agent_id)
                .ok_or_else(|| SchedulerError::AdapterNotFound {
                    agent_id: agent_id.clone(),
                })?;

        let normalized_effort = request.effort.and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                None
            } else {
                Some(trimmed.to_owned())
            }
        });
        let policy = ExecutionPolicySnapshot {
            permission_mode: request.permission_mode.unwrap_or(thread.permission_mode),
            plan_mode: request.plan_mode.unwrap_or(thread.plan_mode),
            model_id: request.model_id.or_else(|| thread.last_model_id.clone()),
            effort: normalized_effort,
        };

        let workspace_path = self
            .resolve_workspace_path(&thread, request.workspace_path)
            .await?;
        let project_root = self
            .inner
            .storage
            .get_project(thread.project_id.clone())
            .await?
            .and_then(|p| p.root_path)
            .map(PathBuf::from);

        let resolved_skills = if request.skill_refs.is_empty() {
            Vec::new()
        } else if let Some(skills_mgr) = self.skills_manager() {
            skills_mgr
                .resolve_for_turn(
                    &request.skill_refs,
                    Some(&thread.project_id),
                    project_root.as_deref(),
                )
                .map_err(|err| SchedulerError::InvalidRequest(err.to_string()))?
        } else {
            Vec::new()
        };

        let run_id = request
            .run_id
            .unwrap_or_else(|| RunId(format!("run_{}", Uuid::new_v4())));
        let enable_checkpoints = request
            .enable_checkpoints
            .unwrap_or(self.inner.config.enable_checkpoints_by_default);

        // Phase 1: Atomically reserve either a running slot or a queue slot under the pool mutex.
        let reservation = self.reserve_admission(&thread.id, &run_id)?;
        let initial_status = if reservation.reserved_as_running {
            RunStatus::Running
        } else {
            RunStatus::Queued
        };

        // Phase 2: Persist initial DB rows (`agent_sessions`, `runs`, `message-user`, and
        // `run-queued` if queued). If any DB call fails, `reservation` rolls back on drop!
        let cwd_string = workspace_path.to_string_lossy().into_owned();
        let session_record = match self
            .inner
            .storage
            .find_resumable_agent_session(thread.id.clone(), agent_id.clone(), instance_id.clone())
            .await?
        {
            Some(existing) => existing,
            None => {
                self.inner
                    .storage
                    .create_agent_session(NewAgentSession {
                        id: None,
                        thread_id: thread.id.clone(),
                        agent_id: agent_id.clone(),
                        instance_id: instance_id.clone(),
                        native_session_id: None,
                        cwd: cwd_string,
                        status: AgentSessionStatus::Active,
                        created_at: None,
                    })
                    .await?
            }
        };

        let attribution = ItemAttribution {
            agent_id: Some(agent_id.clone()),
            instance_id: instance_id.clone(),
            agent_session_id: Some(session_record.id.clone()),
        };

        let _run_record = self
            .inner
            .storage
            .create_run(NewRun {
                id: Some(run_id.clone()),
                thread_id: thread.id.clone(),
                agent_session_id: session_record.id.clone(),
                status: initial_status,
                started_at: None,
            })
            .await?;

        let attachment_refs: Vec<ImageAttachmentRef> = request
            .attachments
            .iter()
            .map(|att| att.meta.clone())
            .collect();
        let user_event = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread.id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::MessageUser {
                        text: request.prompt.clone(),
                        attachments: attachment_refs,
                        skill_refs: request.skill_refs.clone(),
                    },
                )
                .with_attribution(attribution.clone()),
            )
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event: user_event });

        if initial_status == RunStatus::Queued {
            let queued_event = self
                .inner
                .storage
                .append_event(
                    NewThreadEvent::new(
                        thread.id.clone(),
                        Some(run_id.clone()),
                        ThreadEventPayload::RunQueued {
                            agent_id: Some(agent_id.clone()),
                            instance_id: instance_id.clone(),
                            model_id: policy.model_id.clone(),
                        },
                    )
                    .with_attribution(attribution),
                )
                .await?;
            self.broadcast_event(HostEvent::ThreadEvent {
                event: queued_event,
            });
            self.emit_thread_changed(&thread.id).await;
        }

        // Phase 3: Commit reservation into live running or queued state and spawn if ready.
        let (cancel_controller, cancel) = CancelSignal::channel();
        let mut launch_config = request.launch_config.unwrap_or_default();
        if launch_config.instance_id.is_none() {
            launch_config.instance_id = instance_id.clone();
        }
        let job = PreparedRunJob {
            run_id: run_id.clone(),
            thread_id: thread.id.clone(),
            project_id: thread.project_id.clone(),
            project_root,
            agent_id,
            instance_id,
            adapter,
            initial_agent_session_id: session_record.id,
            prompt: request.prompt,
            attachments: request.attachments,
            skill_refs: request.skill_refs,
            resolved_skills,
            policy: policy.clone(),
            launch_config,
            workspace_path,
            enable_checkpoints,
            cancel,
            cancel_controller,
            was_queued: initial_status == RunStatus::Queued,
        };

        let actual_status = self.commit_admission(reservation, job).await?;

        Ok(StartedRun {
            run_id,
            thread_id: thread.id,
            initial_status: actual_status,
            policy,
        })
    }

    /// Awaits completion of `run_id`, returning its [`RunCompletionReport`] (or `None` if unknown).
    pub async fn wait_for_run(&self, run_id: &RunId) -> Option<RunCompletionReport> {
        let mut rx = {
            let guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.completions.get(run_id).map(watch::Sender::subscribe)
        }?;

        loop {
            if let Some(report) = rx.borrow().clone() {
                return Some(report);
            }
            if rx.changed().await.is_err() {
                return rx.borrow().clone();
            }
        }
    }

    /// Interrupts a queued or actively running turn on `thread_id` (optionally matching `run_id`).
    pub async fn interrupt_run(
        &self,
        thread_id: &ThreadId,
        target_run_id: Option<&RunId>,
    ) -> Result<RunInterruptResult, SchedulerError> {
        // 1. Check whether the target run is waiting in the queue.
        let removed_queued = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let idx = guard.queued.iter().position(|entry| {
                entry.job.thread_id == *thread_id
                    && target_run_id.is_none_or(|rid| entry.job.run_id == *rid)
            });
            idx.and_then(|i| guard.queued.remove(i))
        };

        if let Some(entry) = removed_queued {
            let run_id = entry.job.run_id.clone();
            entry.job.cancel_controller.cancel();
            self.finish_cancelled_queued_run(entry.job, "user-interrupted")
                .await;
            return Ok(RunInterruptResult {
                interrupted: true,
                run_id: Some(run_id),
            });
        }

        // 2. Otherwise check actively running runs on `thread_id`.
        let active_target = {
            let guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let candidate_id = match target_run_id {
                Some(rid) => Some(rid.clone()),
                None => guard.busy_threads.get(thread_id).cloned(),
            };
            candidate_id.and_then(|rid| {
                guard
                    .running_runs
                    .get(&rid)
                    .filter(|entry| entry.thread_id == *thread_id)
                    .map(|entry| {
                        (
                            rid,
                            Arc::clone(&entry.adapter),
                            entry.cancel.clone(),
                            entry.adapter_session_id.clone(),
                        )
                    })
            })
        };

        let Some((run_id, adapter, cancel_controller, adapter_session_id)) = active_target else {
            return Ok(RunInterruptResult {
                interrupted: false,
                run_id: None,
            });
        };

        cancel_controller.cancel();
        let _ = self
            .inner
            .approvals
            .cancel_run_requests(&run_id, "run interrupted")
            .await;

        if let Some(session_id) = adapter_session_id
            && let Err(err) = adapter.interrupt(&session_id, &run_id).await
        {
            debug!(
                run_id = %run_id.0,
                session_id = %session_id,
                error = %err,
                "adapter.interrupt returned error during user interrupt"
            );
        }

        Ok(RunInterruptResult {
            interrupted: true,
            run_id: Some(run_id),
        })
    }

    /// Attempts to inject a live mid-turn steering message into an actively running turn on
    /// `request.thread_id` (e.g. Codex `turn/steer`). Returns `steered: true` when accepted
    /// natively (also persisting & broadcasting `MessageUser` on the thread timeline), or
    /// `steered: false` when no live-steerable turn is active so callers can gracefully fall back
    /// to interrupt-and-resume.
    pub async fn steer_run(
        &self,
        request: SteerRunRequest,
    ) -> Result<RunSteerResult, SchedulerError> {
        if request.prompt.trim().is_empty()
            && request.attachments.is_empty()
            && request.skill_refs.is_empty()
        {
            return Err(SchedulerError::InvalidRequest(
                "steer prompt or attachments must not be empty".to_owned(),
            ));
        }

        let active_target = {
            let guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let candidate_id = match request.run_id.as_ref() {
                Some(rid) => Some(rid.clone()),
                None => guard.busy_threads.get(&request.thread_id).cloned(),
            };
            candidate_id.and_then(|rid| {
                guard
                    .running_runs
                    .get(&rid)
                    .filter(|entry| entry.thread_id == request.thread_id)
                    .map(|entry| {
                        (
                            rid,
                            entry.agent_id.clone(),
                            entry.instance_id.clone(),
                            entry.workspace_path.clone(),
                            Arc::clone(&entry.adapter),
                            entry.adapter_session_id.clone(),
                        )
                    })
            })
        };

        let Some((run_id, agent_id, instance_id, workspace_path, adapter, Some(session_id))) =
            active_target
        else {
            return Ok(RunSteerResult {
                steered: false,
                run_id: None,
            });
        };

        let effective_prompt = if request.skill_refs.is_empty() {
            request.prompt.clone()
        } else if let Some(skills_mgr) = self.skills_manager() {
            let thread = self
                .inner
                .storage
                .get_thread(request.thread_id.clone())
                .await?;
            let project_root = if let Some(ref th) = thread {
                self.inner
                    .storage
                    .get_project(th.project_id.clone())
                    .await?
                    .and_then(|p| p.root_path)
                    .map(PathBuf::from)
            } else {
                None
            };
            let resolved = skills_mgr
                .resolve_for_turn(
                    &request.skill_refs,
                    thread.as_ref().map(|t| &t.project_id),
                    project_root.as_deref(),
                )
                .map_err(|err| SchedulerError::InvalidRequest(err.to_string()))?;
            format_turn_prompt_with_skills(&request.prompt, &resolved)
        } else {
            request.prompt.clone()
        };

        let steered = adapter
            .steer_turn(SteerTurnRequest {
                session_id,
                run_id: run_id.clone(),
                cwd: workspace_path,
                prompt: effective_prompt,
                attachments: request.attachments.clone(),
                skill_refs: request.skill_refs.clone(),
            })
            .await
            .unwrap_or(false);

        if !steered {
            return Ok(RunSteerResult {
                steered: false,
                run_id: Some(run_id),
            });
        }

        let attachment_refs: Vec<ImageAttachmentRef> = request
            .attachments
            .iter()
            .map(|att| att.meta.clone())
            .collect();
        let attribution = ItemAttribution {
            agent_id: Some(agent_id),
            instance_id,
            agent_session_id: None,
        };
        let user_event = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(
                    request.thread_id,
                    Some(run_id.clone()),
                    ThreadEventPayload::MessageUser {
                        text: request.prompt,
                        attachments: attachment_refs,
                        skill_refs: request.skill_refs,
                    },
                )
                .with_attribution(attribution),
            )
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event: user_event });

        Ok(RunSteerResult {
            steered: true,
            run_id: Some(run_id),
        })
    }

    /// Rewinds `thread_id` strictly before `before_seq`: optionally restores the workspace from
    /// the turn's `baseline` Git checkpoint, atomically truncates `thread_events` / `thread_items`
    /// / affected runs, stops & disposes stale native agent sessions, and broadcasts
    /// [`HostEvent::ThreadRewound`] + [`HostEvent::ThreadChanged`].
    pub async fn rewind_thread(
        &self,
        thread_id: &ThreadId,
        before_seq: u64,
        restore_code: bool,
        explicit_checkpoint_id: Option<CheckpointId>,
    ) -> Result<ThreadRewindResult, SchedulerError> {
        if before_seq == 0 {
            return Err(SchedulerError::InvalidRequest(
                "beforeSeq must be >= 1".to_owned(),
            ));
        }
        let thread = self
            .inner
            .storage
            .get_thread(thread_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ThreadNotFound(thread_id.clone()))?;

        if self.is_thread_busy(thread_id) {
            return Err(SchedulerError::ThreadBusy {
                thread_id: thread_id.clone(),
                active_run_id: RunId(String::new()),
            });
        }

        let mut code_restored = false;
        let mut restored_checkpoint_id = None;
        if restore_code {
            let workspace_path = self.resolve_workspace_path(&thread, None).await?;
            if self.inner.checkpoints.active_run_count(&workspace_path) > 0 {
                return Err(SchedulerError::ThreadBusy {
                    thread_id: thread_id.clone(),
                    active_run_id: RunId(String::new()),
                });
            }
            let target_cp_id = match explicit_checkpoint_id {
                Some(id) => Some(id),
                None => {
                    self.inner
                        .storage
                        .find_first_baseline_checkpoint_from_seq(thread_id.clone(), before_seq)
                        .await?
                }
            };
            if let Some(cp_id) = target_cp_id
                && let Some(cp) = self.inner.storage.get_checkpoint(cp_id.clone()).await?
                && cp.thread_id == *thread_id
            {
                let source_rev = cp
                    .commit_sha
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&cp.git_ref)
                    .to_owned();
                self.inner
                    .checkpoints
                    .restore_checkpoint(&RestoreCheckpointRequest {
                        workspace_path,
                        source_rev,
                        timeout: None,
                    })
                    .await
                    .map_err(|err| SchedulerError::InvalidRequest(err.to_string()))?;
                code_restored = true;
                restored_checkpoint_id = Some(cp.id);
            }
        }

        let outcome = self
            .inner
            .storage
            .rewind_thread_before_seq(thread_id.clone(), before_seq)
            .await?;

        self.dispose_stopped_sessions(&outcome.stopped_sessions)
            .await;

        self.broadcast_event(HostEvent::ThreadRewound {
            thread_id: thread_id.clone(),
            before_seq,
            latest_seq: outcome.latest_seq,
        });
        self.emit_thread_changed(thread_id).await;

        Ok(ThreadRewindResult {
            rewound: outcome.removed_events > 0 || code_restored,
            removed_events: outcome.removed_events,
            code_restored,
            restored_checkpoint_id,
            latest_seq: outcome.latest_seq,
        })
    }

    /// Forks `source_thread_id` up through `through_seq` (or the entire thread when `None`) into a
    /// brand-new child thread and broadcasts [`HostEvent::ThreadChanged`].
    pub async fn fork_thread(
        &self,
        source_thread_id: &ThreadId,
        through_seq: Option<u64>,
        title: Option<String>,
    ) -> Result<ThreadForkResult, SchedulerError> {
        let (thread, copied_events) = self
            .inner
            .storage
            .fork_thread(
                source_thread_id.clone(),
                through_seq,
                title,
                self.inner.config.host_id.clone(),
            )
            .await?;

        self.broadcast_event(HostEvent::ThreadChanged {
            thread: thread.clone(),
        });

        Ok(ThreadForkResult {
            thread,
            copied_events,
        })
    }

    /// Compacts the active conversation context for `thread_id`. Attempts native compaction (e.g.
    /// Codex `thread/compact/start`) when available and no custom focus instructions were given;
    /// otherwise builds a tight 6k-token verbatim handoff summary, stops stale native sessions,
    /// appends an informational `context-compacted` notice, and updates live context usage.
    pub async fn compact_thread(
        &self,
        thread_id: &ThreadId,
        instructions: Option<String>,
    ) -> Result<ThreadCompactResult, SchedulerError> {
        let thread = self
            .inner
            .storage
            .get_thread(thread_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ThreadNotFound(thread_id.clone()))?;

        if self.is_thread_busy(thread_id) {
            return Err(SchedulerError::ThreadBusy {
                thread_id: thread_id.clone(),
                active_run_id: RunId(String::new()),
            });
        }

        let focus = instructions
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        // 1. Try native adapter compaction when no custom focus instructions override it.
        if focus.is_none() {
            let sessions = self
                .inner
                .storage
                .list_agent_sessions(thread_id.clone())
                .await?;
            if let Some(active_sess) = sessions
                .iter()
                .rev()
                .find(|s| s.status != AgentSessionStatus::Stopped && s.native_session_id.is_some())
                && let Some(adapter) = self.inner.registry.get(&active_sess.agent_id)
                && let Some(ref native_id) = active_sess.native_session_id
                && adapter
                    .compact_session(CompactSessionRequest {
                        host_session_id: active_sess.id.clone(),
                        thread_id: thread_id.clone(),
                        native_session_id: native_id.clone(),
                    })
                    .await
                    .unwrap_or(false)
            {
                let msg = "已通过原生上下文压缩整理当前会话。".to_owned();
                let notice = self
                    .inner
                    .storage
                    .append_event(NewThreadEvent::new(
                        thread_id.clone(),
                        None,
                        ThreadEventPayload::Notice {
                            key: Some("context-compacted".to_owned()),
                            message: msg.clone(),
                            level: Some(NoticeLevel::Info),
                        },
                    ))
                    .await?;
                self.broadcast_event(HostEvent::ThreadEvent { event: notice });
                self.emit_thread_changed(thread_id).await;
                return Ok(ThreadCompactResult {
                    compacted: true,
                    mode: "native".to_owned(),
                    summary_tokens: None,
                    message: msg,
                });
            }
        }

        // 2. Deterministic universal handoff compaction (works across Claude, Codex, OpenCode, Antigravity).
        let items = self
            .inner
            .storage
            .list_thread_items(thread_id.clone())
            .await?;
        if items.is_empty() {
            return Ok(ThreadCompactResult {
                compacted: false,
                mode: "noop".to_owned(),
                summary_tokens: Some(0),
                message: "当前会话暂无可压缩的历史上下文".to_owned(),
            });
        }

        const COMPACT_TOKEN_BUDGET: usize = 6_000;
        let bundle = build_verbatim_handoff(&items, &HandoffConfig::with_token_budget(COMPACT_TOKEN_BUDGET));
        let final_text = if let Some(ref focus_text) = focus {
            let combined = format!(
                "[用户指定的压缩保留重点]\n{focus_text}\n\n{}",
                bundle.text
            );
            truncate_to_token_budget(&combined, COMPACT_TOKEN_BUDGET)
        } else {
            bundle.text.clone()
        };
        let summary_tokens = estimate_tokens(&final_text) as u64;

        let _ = self
            .inner
            .storage
            .supersede_pending_handoffs(thread_id.clone())
            .await?;
        let _ = self
            .inner
            .storage
            .create_thread_handoff(NewThreadHandoff {
                id: None,
                thread_id: thread_id.clone(),
                strategy: HandoffStrategy::FreshSession,
                from_instance_ids: bundle.from_instance_ids.clone(),
                to_instance_id: thread
                    .last_instance_id
                    .clone()
                    .or(thread.default_instance_id.clone()),
                covered_from: bundle.covered_from,
                covered_to: bundle.covered_to,
                selected_item_ids: bundle.selected_item_ids.clone(),
                omitted_count: bundle.omitted_count,
                text: final_text,
                delivery: HandoffDelivery::Pending,
                target_run_id: None,
                created_at: None,
            })
            .await?;

        let stopped = self
            .inner
            .storage
            .stop_all_agent_sessions(thread_id.clone())
            .await?;
        self.dispose_stopped_sessions(&stopped).await;

        let token_label = if summary_tokens >= 1_000 {
            format!("{:.1}K", summary_tokens as f64 / 1_000.0)
        } else {
            summary_tokens.to_string()
        };
        let msg = if let Some(focus_text) = focus {
            format!(
                "已按「{focus_text}」压缩上下文（保留约 {token_label} tokens 核心摘要），下一轮将自动在全新轻量会话中无缝衔接。"
            )
        } else {
            format!(
                "已压缩上下文（保留约 {token_label} tokens 核心摘要），下一轮将自动在全新轻量会话中无缝衔接。"
            )
        };
        let notice = self
            .inner
            .storage
            .append_event(NewThreadEvent::new(
                thread_id.clone(),
                None,
                ThreadEventPayload::Notice {
                    key: Some("context-compacted".to_owned()),
                    message: msg.clone(),
                    level: Some(NoticeLevel::Info),
                },
            ))
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event: notice });

        // Immediately reflect the compacted token budget in live context usage ring.
        let prior = self
            .inner
            .storage
            .get_thread_context_usage(thread_id.clone())
            .await
            .ok()
            .flatten();
        let model_id = prior
            .as_ref()
            .and_then(|p| p.model_id.clone())
            .or_else(|| thread.last_model_id.clone());
        let context_window = prior.as_ref().and_then(|p| p.context_window).or_else(|| {
            let cands: Vec<&str> = model_id.as_deref().into_iter().collect();
            resolve_thread_model_context_window(
                &cands,
                thread
                    .last_agent_id
                    .as_deref()
                    .or(Some(thread.default_agent_id.as_str())),
                None,
            )
        });
        let updated_usage = ThreadContextUsage {
            context_used_tokens: summary_tokens,
            context_window,
            last_input_tokens: summary_tokens,
            last_cache_read_tokens: 0,
            last_cache_creation_tokens: 0,
            last_output_tokens: 0,
            last_reasoning_tokens: 0,
            turn_count: prior.as_ref().map_or(1, |p| p.turn_count),
            total_input_tokens: prior.as_ref().map_or(0, |p| p.total_input_tokens),
            total_output_tokens: prior.as_ref().map_or(0, |p| p.total_output_tokens),
            total_cost_usd: prior.as_ref().and_then(|p| p.total_cost_usd),
            model_id,
            source: ThreadContextUsageSource::Live,
            updated_at_ms: Some(Utc::now().timestamp_millis()),
        };
        self.broadcast_event(HostEvent::ThreadContextUsageUpdated {
            thread_id: thread_id.clone(),
            usage: updated_usage,
        });
        self.emit_thread_changed(thread_id).await;

        Ok(ThreadCompactResult {
            compacted: true,
            mode: "handoff".to_owned(),
            summary_tokens: Some(summary_tokens),
            message: msg,
        })
    }

    async fn dispose_stopped_sessions(&self, stopped: &[(String, String)]) {
        for (agent_id, host_session_id) in stopped {
            if let Some(adapter) = self.inner.registry.get(agent_id)
                && let Err(err) = adapter.dispose(host_session_id).await
            {
                debug!(
                    agent_id = %agent_id,
                    host_session_id = %host_session_id,
                    error = %err,
                    "best-effort adapter.dispose after rewind/compact returned error"
                );
            }
        }
    }

    /// Gracefully shuts down the scheduler (RFC 02 §6):
    /// 1. Rejects new submissions and cancels all queued runs.
    /// 2. Immediately rejects all pending `ApprovalBridge` requests so no turn hangs.
    /// 3. Cancels & interrupts all running turns and awaits task settlement.
    /// 4. Terminates any remaining tracked Agent process trees if a `ProcessTreeRegistry` is attached.
    pub async fn shutdown(&self) {
        struct ActiveShutdownTarget {
            run_id: RunId,
            adapter: Arc<dyn AgentAdapter>,
            cancel: CancelController,
            session_id: Option<String>,
        }

        let (queued_jobs, active_targets, handles) = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.shutting_down = true;
            let queued_jobs: Vec<PreparedRunJob> = guard.queued.drain(..).map(|q| q.job).collect();
            let active_targets: Vec<ActiveShutdownTarget> = guard
                .running_runs
                .iter()
                .map(|(rid, entry)| ActiveShutdownTarget {
                    run_id: rid.clone(),
                    adapter: Arc::clone(&entry.adapter),
                    cancel: entry.cancel.clone(),
                    session_id: entry.adapter_session_id.clone(),
                })
                .collect();
            let handles: Vec<JoinHandle<()>> = guard.join_handles.drain().map(|(_, h)| h).collect();
            (queued_jobs, active_targets, handles)
        };

        // 1. Immediately unblock all pending approval/question waiters.
        let _ = self
            .inner
            .approvals
            .shutdown_reject_all("host shutting down")
            .await;

        // 2. Cancel every queued run cleanly.
        for job in queued_jobs {
            job.cancel_controller.cancel();
            self.finish_cancelled_queued_run(job, "host-shutdown").await;
        }

        // 3. Signal cancellation + graceful interrupt on every active adapter turn.
        for target in active_targets {
            target.cancel.cancel();
            if let Some(sid) = target.session_id {
                if let Err(err) = target.adapter.interrupt(&sid, &target.run_id).await {
                    debug!(
                        run_id = %target.run_id.0,
                        session_id = %sid,
                        error = %err,
                        "adapter.interrupt returned error during host shutdown"
                    );
                }
                if let Err(err) = target.adapter.dispose(&sid).await {
                    debug!(
                        run_id = %target.run_id.0,
                        session_id = %sid,
                        error = %err,
                        "adapter.dispose returned error during host shutdown"
                    );
                }
            }
        }

        // 4. Await active run worker tasks within a bounded shutdown window.
        let wait_all = async {
            for handle in handles {
                if let Err(err) = handle.await {
                    debug!(error = %err, "scheduler worker task ended with join error on shutdown");
                }
            }
        };
        if tokio::time::timeout(
            self.inner.config.shutdown_grace + Duration::from_secs(2),
            wait_all,
        )
        .await
        .is_err()
        {
            warn!("timed out waiting for active scheduler worker tasks during shutdown");
        }

        // 5. Terminate any lingering tracked Agent child process trees.
        if let Some(process_tree) = &self.inner.process_tree
            && let Err(err) = process_tree
                .terminate_all(self.inner.config.shutdown_grace)
                .await
        {
            warn!(
                error = %err,
                "failed to terminate tracked Agent process trees during scheduler shutdown"
            );
        }
    }

    async fn resolve_workspace_path(
        &self,
        thread: &crate::storage::ThreadRecord,
        explicit: Option<PathBuf>,
    ) -> Result<PathBuf, SchedulerError> {
        if let Some(path) = explicit {
            return Ok(path);
        }

        if let Some(worktree_id) = &thread.worktree_id
            && let Some(wt) = self.inner.storage.get_worktree(worktree_id.clone()).await?
        {
            let dir = wt.cwd.unwrap_or(wt.path);
            return Ok(PathBuf::from(dir));
        }

        let project = self
            .inner
            .storage
            .get_project(thread.project_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ProjectNotFound(thread.project_id.0.clone()))?;

        let root_path = project.root_path.ok_or_else(|| {
            SchedulerError::InvalidRequest(format!(
                "project {} has no root_path configured",
                project.id.0
            ))
        })?;
        Ok(PathBuf::from(root_path))
    }

    fn reserve_admission(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
    ) -> Result<AdmissionReservation, SchedulerError> {
        let mut guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.shutting_down {
            return Err(SchedulerError::ShuttingDown);
        }

        let active_for_thread = guard
            .busy_threads
            .get(thread_id)
            .cloned()
            .or_else(|| guard.reserved_threads.get(thread_id).cloned())
            .or_else(|| {
                guard
                    .queued
                    .iter()
                    .find(|q| q.job.thread_id == *thread_id)
                    .map(|q| q.job.run_id.clone())
            });

        if self.inner.config.same_thread_policy == SameThreadPolicy::RejectBusy
            && let Some(active_run_id) = active_for_thread
        {
            return Err(SchedulerError::ThreadBusy {
                thread_id: thread_id.clone(),
                active_run_id,
            });
        }

        let thread_currently_running = guard.busy_threads.contains_key(thread_id)
            || guard.reserved_threads.contains_key(thread_id);
        let thread_has_queued = guard.queued.iter().any(|q| q.job.thread_id == *thread_id);
        let total_running = guard.running_runs.len() + guard.reserved_running;
        let can_run_now = total_running < self.inner.config.max_concurrent_runs
            && !thread_currently_running
            && !thread_has_queued;

        if can_run_now {
            guard.reserved_running += 1;
            guard
                .reserved_threads
                .insert(thread_id.clone(), run_id.clone());
        } else {
            let total_queued = guard.queued.len() + guard.reserved_queued;
            if total_queued >= self.inner.config.max_queued_runs {
                return Err(SchedulerError::RunQueueFull {
                    limit: self.inner.config.max_queued_runs,
                });
            }
            guard.reserved_queued += 1;
        }

        let (tx, _) = watch::channel(None);
        guard.completions.insert(run_id.clone(), tx);

        Ok(AdmissionReservation {
            inner: Arc::clone(&self.inner),
            thread_id: thread_id.clone(),
            run_id: run_id.clone(),
            reserved_as_running: can_run_now,
            active: true,
        })
    }

    async fn commit_admission(
        &self,
        mut reservation: AdmissionReservation,
        mut job: PreparedRunJob,
    ) -> Result<RunStatus, SchedulerError> {
        let job_to_spawn = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            reservation.active = false;
            if reservation.reserved_as_running {
                guard.reserved_running = guard.reserved_running.saturating_sub(1);
                if guard.reserved_threads.get(&reservation.thread_id) == Some(&reservation.run_id) {
                    guard.reserved_threads.remove(&reservation.thread_id);
                }
            } else {
                guard.reserved_queued = guard.reserved_queued.saturating_sub(1);
            }

            if guard.shutting_down {
                guard.completions.remove(&reservation.run_id);
                return Err(SchedulerError::ShuttingDown);
            }

            let can_start_now = if reservation.reserved_as_running {
                true
            } else {
                let total_running = guard.running_runs.len() + guard.reserved_running;
                let thread_free = !guard.busy_threads.contains_key(&job.thread_id)
                    && !guard.reserved_threads.contains_key(&job.thread_id)
                    && !guard
                        .queued
                        .iter()
                        .any(|q| q.job.thread_id == job.thread_id);
                total_running < self.inner.config.max_concurrent_runs && thread_free
            };

            if can_start_now {
                guard
                    .busy_threads
                    .insert(job.thread_id.clone(), job.run_id.clone());
                guard.running_runs.insert(
                    job.run_id.clone(),
                    ActiveRunEntry {
                        thread_id: job.thread_id.clone(),
                        agent_id: job.agent_id.clone(),
                        instance_id: job.instance_id.clone(),
                        workspace_path: job.workspace_path.clone(),
                        adapter: Arc::clone(&job.adapter),
                        cancel: job.cancel_controller.clone(),
                        adapter_session_id: None,
                    },
                );
                Some(job)
            } else {
                job.was_queued = true;
                guard.queued.push_back(QueuedRunEntry { job });
                None
            }
        };

        if let Some(job) = job_to_spawn {
            let run_id = job.run_id.clone();
            let scheduler = self.clone();
            let handle = tokio::spawn(async move {
                scheduler.execute_run(job).await;
            });
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.running_runs.contains_key(&run_id) {
                guard.join_handles.insert(run_id, handle);
            }
            Ok(RunStatus::Running)
        } else {
            Ok(RunStatus::Queued)
        }
    }

    fn dispatch_next_eligible(&self) {
        let to_spawn: Vec<PreparedRunJob> = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.shutting_down {
                return;
            }

            let mut ready = Vec::new();
            while guard.running_runs.len() + guard.reserved_running
                < self.inner.config.max_concurrent_runs
            {
                // Work-conserving scan: find the oldest queued run whose thread is currently idle
                // so a busy thread NEVER head-of-line blocks unrelated threads!
                let next_idx = guard.queued.iter().position(|entry| {
                    !guard.busy_threads.contains_key(&entry.job.thread_id)
                        && !guard.reserved_threads.contains_key(&entry.job.thread_id)
                });
                let Some(idx) = next_idx else {
                    break;
                };
                if let Some(entry) = guard.queued.remove(idx) {
                    guard
                        .busy_threads
                        .insert(entry.job.thread_id.clone(), entry.job.run_id.clone());
                    guard.running_runs.insert(
                        entry.job.run_id.clone(),
                        ActiveRunEntry {
                            thread_id: entry.job.thread_id.clone(),
                            agent_id: entry.job.agent_id.clone(),
                            instance_id: entry.job.instance_id.clone(),
                            workspace_path: entry.job.workspace_path.clone(),
                            adapter: Arc::clone(&entry.job.adapter),
                            cancel: entry.job.cancel_controller.clone(),
                            adapter_session_id: None,
                        },
                    );
                    ready.push(entry.job);
                }
            }
            ready
        };

        for job in to_spawn {
            let run_id = job.run_id.clone();
            let scheduler = self.clone();
            let handle = tokio::spawn(async move {
                scheduler.execute_run(job).await;
            });
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.running_runs.contains_key(&run_id) {
                guard.join_handles.insert(run_id, handle);
            }
        }
    }

    async fn finish_cancelled_queued_run(&self, job: PreparedRunJob, reason: &str) {
        let attribution = ItemAttribution {
            agent_id: Some(job.agent_id.clone()),
            instance_id: job.instance_id.clone(),
            agent_session_id: Some(job.initial_agent_session_id.clone()),
        };

        if let Err(err) = self
            .inner
            .storage
            .update_run_status(
                job.run_id.clone(),
                RunStatusUpdate {
                    status: RunStatus::Interrupted,
                    completed_at: None,
                    error_code: None,
                    error_message: Some(reason.to_owned()),
                    checkpoint_id: None,
                },
            )
            .await
        {
            warn!(
                run_id = %job.run_id.0,
                error = %err,
                "failed to mark cancelled queued run as interrupted"
            );
        }

        if let Ok(event) = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(
                    job.thread_id.clone(),
                    Some(job.run_id.clone()),
                    ThreadEventPayload::RunInterrupted {
                        reason: Some(reason.to_owned()),
                    },
                )
                .with_attribution(attribution),
            )
            .await
        {
            self.broadcast_event(HostEvent::ThreadEvent { event });
        }
        self.emit_thread_changed(&job.thread_id).await;

        let report = RunCompletionReport {
            run_id: job.run_id.clone(),
            thread_id: job.thread_id,
            status: RunStatus::Interrupted,
            policy: job.policy,
            baseline_checkpoint_id: None,
            final_checkpoint_id: None,
            shared_worktree: false,
            changed_paths: None,
            handoff_retries: 0,
            stall_alerts: 0,
            error_code: None,
            error_message: Some(reason.to_owned()),
        };
        self.publish_completion(&job.run_id, report);
    }

    async fn execute_run(&self, job: PreparedRunJob) {
        let run_id = job.run_id.clone();
        let thread_id = job.thread_id.clone();

        // Always update run status to `running` if it was previously queued, and emit `run-started`.
        if job.was_queued
            && let Err(err) = self
                .inner
                .storage
                .update_run_status(
                    run_id.clone(),
                    RunStatusUpdate {
                        status: RunStatus::Running,
                        completed_at: None,
                        error_code: None,
                        error_message: None,
                        checkpoint_id: None,
                    },
                )
                .await
        {
            warn!(run_id = %run_id.0, error = %err, "failed to transition queued run to running");
        }

        let initial_attribution = ItemAttribution {
            agent_id: Some(job.agent_id.clone()),
            instance_id: job.instance_id.clone(),
            agent_session_id: Some(job.initial_agent_session_id.clone()),
        };
        if let Ok(event) = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::RunStarted {
                        agent_id: Some(job.agent_id.clone()),
                        instance_id: job.instance_id.clone(),
                        model_id: job.policy.model_id.clone(),
                    },
                )
                .with_attribution(initial_attribution.clone()),
            )
            .await
        {
            self.broadcast_event(HostEvent::ThreadEvent { event });
        }
        self.emit_thread_changed(&thread_id).await;

        // 1. Capture baseline Git checkpoint & acquire `WorkspaceRunGuard` (tracks `shared_worktree`).
        let mut workspace_guard = None;
        let mut baseline_checkpoint_id: Option<CheckpointId> = None;
        let mut baseline_commit_sha: Option<String> = None;

        if job.enable_checkpoints {
            match resolve_repo_layout(self.inner.checkpoints.cli(), &job.workspace_path).await {
                Ok(layout) => {
                    let guard = self
                        .inner
                        .checkpoints
                        .begin_run(&layout.repo_root, &run_id.0);
                    let capture_req = CaptureCheckpointRequest {
                        workspace_path: job.workspace_path.clone(),
                        thread_id: thread_id.clone(),
                        run_id: Some(run_id.clone()),
                        phase: CheckpointPhase::Baseline,
                        label: Some("before run".to_owned()),
                        timeout: None,
                    };
                    match self
                        .inner
                        .checkpoints
                        .capture_checkpoint(&capture_req)
                        .await
                    {
                        Ok(captured) => {
                            baseline_commit_sha = Some(captured.commit_sha.clone());
                            match self
                                .inner
                                .storage
                                .create_checkpoint(NewCheckpoint {
                                    id: None,
                                    thread_id: thread_id.clone(),
                                    run_id: Some(run_id.clone()),
                                    phase: CheckpointPhase::Baseline,
                                    git_ref: captured.git_ref,
                                    commit_sha: Some(captured.commit_sha),
                                    label: Some("before run".to_owned()),
                                    created_at: None,
                                })
                                .await
                            {
                                Ok(summary) => {
                                    baseline_checkpoint_id = Some(summary.id.clone());
                                    if let Ok(evt) = self
                                        .inner
                                        .storage
                                        .append_event(
                                            NewThreadEvent::new(
                                                thread_id.clone(),
                                                Some(run_id.clone()),
                                                ThreadEventPayload::CheckpointCreated {
                                                    checkpoint_id: summary.id,
                                                    phase: CheckpointPhase::Baseline,
                                                    label: Some("before run".to_owned()),
                                                },
                                            )
                                            .with_attribution(initial_attribution.clone()),
                                        )
                                        .await
                                    {
                                        self.broadcast_event(HostEvent::ThreadEvent { event: evt });
                                    }
                                }
                                Err(err) => {
                                    warn!(
                                        run_id = %run_id.0,
                                        error = %err,
                                        "failed to persist baseline checkpoint metadata"
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            warn!(
                                run_id = %run_id.0,
                                error = %err,
                                "failed to capture baseline checkpoint; continuing run without baseline"
                            );
                        }
                    }
                    workspace_guard = Some(guard);
                }
                Err(GitError::NotAGitRepository { .. }) => {
                    debug!(
                        run_id = %run_id.0,
                        workspace = %job.workspace_path.display(),
                        "workspace is not a Git repository; skipping checkpoints"
                    );
                }
                Err(err) => {
                    warn!(
                        run_id = %run_id.0,
                        error = %err,
                        "unable to inspect workspace Git layout; skipping checkpoints"
                    );
                }
            }
        }

        // 2. Start pause-aware stall detector (`120s` default; pauses during approval/question waits).
        let (stall_tx, stall_rx) = watch::channel(StallState {
            activity_seq: 0,
            paused: false,
            finished: false,
        });
        let stall_alerts = Arc::new(AtomicU32::new(0));
        let stall_monitor_handle = self.spawn_stall_monitor(
            thread_id.clone(),
            run_id.clone(),
            stall_rx,
            Arc::clone(&stall_alerts),
        );

        let interaction_hook: InteractionStateHook = {
            let hook_stall_tx = stall_tx.clone();
            Arc::new(move |wait_state| {
                hook_stall_tx.send_modify(|state| match wait_state {
                    InteractionWaitState::WaitingApproval | InteractionWaitState::WaitingInput => {
                        state.paused = true;
                    }
                    InteractionWaitState::Resumed => {
                        state.paused = false;
                        state.activity_seq = state.activity_seq.wrapping_add(1);
                    }
                });
            })
        };

        // 3. Execute adapter turn with native session resume & single-retry `is_session_not_found` handoff.
        let mut handoff_retries = 0u32;
        let execution_result = self
            .execute_adapter_with_handoff(&job, &stall_tx, &interaction_hook, &mut handoff_retries)
            .await;

        // 4. Stop stall monitor immediately once adapter turn settles.
        stall_tx.send_modify(|state| {
            state.finished = true;
        });
        if let Err(err) = stall_monitor_handle.await {
            debug!(run_id = %run_id.0, error = %err, "stall monitor task ended with join error");
        }

        // 5. Cancel any lingering pending approval/question requests for this run.
        let _ = self
            .inner
            .approvals
            .cancel_run_requests(&run_id, "run settled")
            .await;

        // 6. Capture `final` Git checkpoint & compute `shared_worktree` / `changed_paths`
        //    BEFORE releasing `workspace_guard`.
        let mut final_checkpoint_id: Option<CheckpointId> = None;
        let mut shared_worktree = false;
        let mut changed_paths: Option<Vec<String>> = None;

        if let Some(guard) = workspace_guard {
            shared_worktree = guard.is_shared_worktree();
            let finalize_req = FinalizeRunCheckpointRequest {
                workspace_path: job.workspace_path.clone(),
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                baseline_commit_sha: baseline_commit_sha.clone(),
                label: Some("after run".to_owned()),
                timeout: None,
            };
            match self
                .inner
                .checkpoints
                .finalize_run_checkpoint(&guard, &finalize_req)
                .await
            {
                Ok(finalized) => {
                    shared_worktree = finalized.shared_worktree;
                    changed_paths = finalized.changed_paths;
                    match self
                        .inner
                        .storage
                        .create_checkpoint(NewCheckpoint {
                            id: None,
                            thread_id: thread_id.clone(),
                            run_id: Some(run_id.clone()),
                            phase: CheckpointPhase::Final,
                            git_ref: finalized.checkpoint.git_ref,
                            commit_sha: Some(finalized.checkpoint.commit_sha),
                            label: Some("after run".to_owned()),
                            created_at: None,
                        })
                        .await
                    {
                        Ok(summary) => {
                            final_checkpoint_id = Some(summary.id.clone());
                            if let Ok(evt) = self
                                .inner
                                .storage
                                .append_event(
                                    NewThreadEvent::new(
                                        thread_id.clone(),
                                        Some(run_id.clone()),
                                        ThreadEventPayload::CheckpointCreated {
                                            checkpoint_id: summary.id,
                                            phase: CheckpointPhase::Final,
                                            label: Some("after run".to_owned()),
                                        },
                                    )
                                    .with_attribution(initial_attribution.clone()),
                                )
                                .await
                            {
                                self.broadcast_event(HostEvent::ThreadEvent { event: evt });
                            }
                        }
                        Err(err) => {
                            warn!(
                                run_id = %run_id.0,
                                error = %err,
                                "failed to persist final checkpoint metadata"
                            );
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        run_id = %run_id.0,
                        error = %err,
                        "failed to capture final checkpoint"
                    );
                }
            }
            drop(guard);
        }

        // 7. Persist terminal run status & timeline event.
        let (final_status, error_code, error_message, terminal_payload) = match execution_result {
            Ok(()) => (
                RunStatus::Completed,
                None,
                None,
                ThreadEventPayload::RunCompleted {
                    checkpoint_id: final_checkpoint_id.clone(),
                },
            ),
            Err(RunOutcomeError::Interrupted(reason)) => (
                RunStatus::Interrupted,
                None,
                Some(reason.clone()),
                ThreadEventPayload::RunInterrupted {
                    reason: Some(reason),
                },
            ),
            Err(RunOutcomeError::Failed { code, message }) => (
                RunStatus::Failed,
                Some(code),
                Some(message.clone()),
                ThreadEventPayload::RunFailed {
                    error_code: Some(code),
                    message,
                },
            ),
        };

        if let Err(err) = self
            .inner
            .storage
            .update_run_status(
                run_id.clone(),
                RunStatusUpdate {
                    status: final_status,
                    completed_at: None,
                    error_code,
                    error_message: error_message.clone(),
                    checkpoint_id: final_checkpoint_id.clone(),
                },
            )
            .await
        {
            warn!(
                run_id = %run_id.0,
                status = ?final_status,
                error = %err,
                "failed to persist terminal run status"
            );
        }

        if let Ok(event) = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(thread_id.clone(), Some(run_id.clone()), terminal_payload)
                    .with_attribution(initial_attribution),
            )
            .await
        {
            self.broadcast_event(HostEvent::ThreadEvent { event });
        }
        self.emit_thread_changed(&thread_id).await;

        let report = RunCompletionReport {
            run_id: run_id.clone(),
            thread_id: thread_id.clone(),
            status: final_status,
            policy: job.policy,
            baseline_checkpoint_id,
            final_checkpoint_id,
            shared_worktree,
            changed_paths,
            handoff_retries,
            stall_alerts: stall_alerts.load(Ordering::Acquire),
            error_code,
            error_message,
        };

        // 8. Release pool slot, publish completion report, and immediately dispatch next eligible queued run(s).
        {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.running_runs.remove(&run_id);
            if guard.busy_threads.get(&thread_id) == Some(&run_id) {
                guard.busy_threads.remove(&thread_id);
            }
            guard.join_handles.remove(&run_id);
        }

        self.publish_completion(&run_id, report);
        self.dispatch_next_eligible();
    }

    async fn execute_adapter_with_handoff(
        &self,
        job: &PreparedRunJob,
        stall_tx: &watch::Sender<StallState>,
        interaction_hook: &InteractionStateHook,
        handoff_retries: &mut u32,
    ) -> Result<(), RunOutcomeError> {
        if job.cancel.is_cancelled() {
            return Err(RunOutcomeError::Interrupted("run interrupted".to_owned()));
        }

        // Park any other active sessions belonging to a different `(agent_id, instance_id)` on this thread
        // while strictly preserving their `native_session_id` (RFC 02 §5.1).
        self.park_other_active_sessions(&job.thread_id, &job.agent_id, job.instance_id.as_deref())
            .await;

        // Re-query the freshest resumable session at actual execution time (in case an earlier
        // queued run on the same thread populated or replaced `native_session_id`).
        let mut current_session =
            self.load_or_activate_session(job)
                .await
                .map_err(|err| RunOutcomeError::Failed {
                    code: err.to_error_code(),
                    message: err.to_string(),
                })?;

        let base_prompt = format_turn_prompt_with_skills(&job.prompt, &job.resolved_skills);
        let mut effective_prompt = base_prompt.clone();

        // When starting a brand-new native session (`native_session_id == None`) on a thread that
        // already has a pending compacted handoff or prior timeline items (e.g. after Rewind,
        // Fork, Compact, or mid-thread Agent switch), inject the clean context automatically so
        // every Agent adapter seamlessly inherits the exact truncated conversation state.
        if current_session.native_session_id.is_none() {
            let pending_handoffs = self
                .inner
                .storage
                .list_thread_handoffs(job.thread_id.clone(), Some(HandoffDelivery::Pending))
                .await
                .unwrap_or_default();
            if let Some(latest_pending) = pending_handoffs.last() {
                effective_prompt = compose_handoff_prompt(&latest_pending.text, &base_prompt);
                if let Err(err) = self
                    .inner
                    .storage
                    .update_thread_handoff_delivery(
                        latest_pending.id.clone(),
                        HandoffDelivery::Injected,
                        Some(job.run_id.clone()),
                    )
                    .await
                {
                    warn!(
                        handoff_id = %latest_pending.id,
                        error = %err,
                        "failed to mark pending handoff as injected"
                    );
                }
                for older in &pending_handoffs[..pending_handoffs.len().saturating_sub(1)] {
                    if let Err(err) = self
                        .inner
                        .storage
                        .update_thread_handoff_delivery(
                            older.id.clone(),
                            HandoffDelivery::Superseded,
                            None,
                        )
                        .await
                    {
                        debug!(
                            handoff_id = %older.id,
                            error = %err,
                            "failed to mark older pending handoff as superseded"
                        );
                    }
                }
            } else {
                let prior_items = self
                    .inner
                    .storage
                    .list_thread_items(job.thread_id.clone())
                    .await
                    .unwrap_or_default();
                let has_prior_turn_items = prior_items
                    .iter()
                    .any(|item| item.run_id.as_ref() != Some(&job.run_id));
                if has_prior_turn_items {
                    let mut handoff_cfg =
                        HandoffConfig::with_token_budget(self.inner.config.handoff_token_budget);
                    handoff_cfg.exclude_run_id = Some(job.run_id.clone());
                    if let Ok(prepared) = prepare_fresh_session_handoff(
                        &self.inner.storage,
                        &FreshSessionHandoffRequest {
                            thread_id: job.thread_id.clone(),
                            run_id: job.run_id.clone(),
                            to_instance_id: job.instance_id.clone(),
                            user_prompt: base_prompt.clone(),
                            strategy: HandoffStrategy::FreshSession,
                            config: handoff_cfg,
                        },
                    )
                    .await
                    {
                        effective_prompt = prepared.effective_prompt;
                    }
                }
            }
        }
        let mcp_endpoint = {
            let guard = self
                .inner
                .mcp_endpoint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };

        let (compiled_mcp, mcp_fingerprint) = if let Some(mgr) = self.mcp_manager() {
            match mgr.compile_for_session(
                Some(&job.project_id),
                job.project_root.as_deref(),
                job.instance_id.as_deref(),
            ) {
                Ok(compiled) => compiled,
                Err(err) => {
                    warn!(
                        run_id = %job.run_id.0,
                        error = %err,
                        "failed to compile MCP servers for run; continuing with built-in bridge only"
                    );
                    (Vec::new(), String::new())
                }
            }
        } else {
            (Vec::new(), String::new())
        };

        let (claude_settings_json, claude_skills_fp) = if job.agent_id == "claude" {
            if let Some(skills_mgr) = self.skills_manager() {
                let settings = match skills_mgr.build_claude_disabled_skills_settings(
                    Some(&job.project_id),
                    job.project_root.as_deref(),
                ) {
                    Ok(s) => s,
                    Err(err) => {
                        warn!(
                            run_id = %job.run_id.0,
                            error = %err,
                            "failed to compute Claude disabled skills --settings payload"
                        );
                        None
                    }
                };
                let fp = match skills_mgr.compute_claude_skills_fingerprint(
                    Some(&job.project_id),
                    job.project_root.as_deref(),
                ) {
                    Ok(fp) => fp,
                    Err(err) => {
                        warn!(
                            run_id = %job.run_id.0,
                            error = %err,
                            "failed to compute Claude disabled skills fingerprint"
                        );
                        String::new()
                    }
                };
                (settings, fp)
            } else {
                (None, String::new())
            }
        } else {
            (None, String::new())
        };

        let mut fp_parts = Vec::with_capacity(3);
        fp_parts.push(mcp_fingerprint);
        if !claude_skills_fp.is_empty() {
            fp_parts.push(format!("skills:{claude_skills_fp}"));
        }
        if let Some(acct_fp) = job
            .launch_config
            .account_fingerprint
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            fp_parts.push(format!("acct:{acct_fp}"));
        }
        let capabilities_fingerprint = fp_parts.join("|");

        loop {
            if job.cancel.is_cancelled() {
                return Err(RunOutcomeError::Interrupted("run interrupted".to_owned()));
            }

            let attribution = ItemAttribution {
                agent_id: Some(job.agent_id.clone()),
                instance_id: job.instance_id.clone(),
                agent_session_id: Some(current_session.id.clone()),
            };

            let create_req = CreateSessionRequest {
                host_session_id: current_session.id.clone(),
                thread_id: job.thread_id.clone(),
                cwd: job.workspace_path.clone(),
                resume_native_session_id: current_session.native_session_id.clone(),
                fork_session: false,
                policy: job.policy.clone(),
                launch_config: job.launch_config.clone(),
                mcp_endpoint: mcp_endpoint.clone(),
                compiled_mcp: compiled_mcp.clone(),
                claude_settings_json: claude_settings_json.clone(),
                capabilities_fingerprint: capabilities_fingerprint.clone(),
            };

            type TurnAttemptResult =
                Result<(String, TurnOutcome, Option<String>), (Option<String>, AgentError)>;
            let turn_result: TurnAttemptResult = match job.adapter.create_session(create_req).await
            {
                Ok(handle) => {
                    self.set_active_adapter_session(&job.run_id, Some(handle.session_id.clone()));

                    if let Some(native_id) = &handle.native_session_id
                        && current_session.native_session_id.as_deref() != Some(native_id.as_str())
                        && let Ok(updated) = self
                            .inner
                            .storage
                            .update_agent_session_native_id(
                                current_session.id.clone(),
                                native_id.clone(),
                            )
                            .await
                    {
                        current_session = updated;
                    }

                    let interactions = self.inner.approvals.for_run(
                        job.thread_id.clone(),
                        job.run_id.clone(),
                        attribution.clone(),
                        job.cancel.clone(),
                        Some(Arc::clone(interaction_hook)),
                    );

                    let prior_context_usage = self
                        .inner
                        .storage
                        .get_thread_context_usage(job.thread_id.clone())
                        .await
                        .ok()
                        .flatten();

                    let sink = Arc::new(SchedulerEventSink {
                        inner: Arc::clone(&self.inner),
                        thread_id: job.thread_id.clone(),
                        run_id: job.run_id.clone(),
                        host_session_id: current_session.id.clone(),
                        attribution: attribution.clone(),
                        stall_tx: stall_tx.clone(),
                        delta_revision: AtomicU64::new(0),
                        emitted_assistant_message: Mutex::new(false),
                        observed_model_id: Mutex::new(None),
                        policy_model_id: job.policy.model_id.clone(),
                        prior_context_usage,
                    });

                    let send_prompt = if !job.adapter.handles_images()
                        && !job.attachments.is_empty()
                    {
                        format_prompt_with_attachment_fallback(&effective_prompt, &job.attachments)
                    } else {
                        effective_prompt.clone()
                    };

                    let send_req = SendTurnRequest {
                        session_id: handle.session_id.clone(),
                        host_session_id: current_session.id.clone(),
                        native_session_id: current_session.native_session_id.clone(),
                        thread_id: job.thread_id.clone(),
                        run_id: job.run_id.clone(),
                        cwd: job.workspace_path.clone(),
                        prompt: send_prompt,
                        attachments: job.attachments.clone(),
                        skill_refs: job.skill_refs.clone(),
                        policy: job.policy.clone(),
                        mcp_endpoint: mcp_endpoint.clone(),
                        compiled_mcp: compiled_mcp.clone(),
                        claude_settings_json: claude_settings_json.clone(),
                        capabilities_fingerprint: capabilities_fingerprint.clone(),
                        cancel: job.cancel.clone(),
                        interactions,
                    };

                    match job.adapter.send(send_req, sink.clone()).await {
                        Ok(outcome) => {
                            // If the adapter returned a final text summary without emitting
                            // an explicit `MessageAssistant` event, persist it now.
                            if let Some(ref final_text) = outcome.final_text
                                && !final_text.trim().is_empty()
                                && !sink.has_emitted_assistant_message()
                                && let Ok(event) = self
                                    .inner
                                    .storage
                                    .append_event(
                                        NewThreadEvent::new(
                                            job.thread_id.clone(),
                                            Some(job.run_id.clone()),
                                            ThreadEventPayload::MessageAssistant {
                                                text: final_text.clone(),
                                                parent_tool_use_id: None,
                                            },
                                        )
                                        .with_attribution(attribution.clone()),
                                    )
                                    .await
                            {
                                self.broadcast_event(HostEvent::ThreadEvent { event });
                            }
                            Ok((handle.session_id, outcome, sink.observed_model_id()))
                        }
                        Err(err) => Err((Some(handle.session_id), err)),
                    }
                }
                Err(err) => Err((None, err)),
            };

            match turn_result {
                Ok((adapter_session_id, outcome, observed_model_id)) => {
                    if let Some(native_id) = outcome.native_session_id
                        && let Err(err) = self
                            .inner
                            .storage
                            .update_agent_session_native_id(current_session.id.clone(), native_id)
                            .await
                    {
                        warn!(
                            session_id = %current_session.id,
                            error = %err,
                            "failed to persist final native_session_id"
                        );
                    }
                    if let Some(usage) = outcome.usage
                        && usage.has_data()
                    {
                        let effective_instance_id = job
                            .instance_id
                            .clone()
                            .unwrap_or_else(|| job.agent_id.clone());
                        let effective_model_id = usage
                            .model_id
                            .clone()
                            .or(observed_model_id)
                            .or_else(|| job.policy.model_id.clone());
                        let effective_context_used = usage.effective_context_used();
                        let effective_context_window = usage.context_window.or_else(|| {
                            let mut cands: Vec<&str> = Vec::with_capacity(2);
                            if let Some(ref pm) = job.policy.model_id
                                && pm.contains('/')
                            {
                                cands.push(pm.as_str());
                            }
                            if let Some(ref em) = effective_model_id
                                && !cands.contains(&em.as_str())
                            {
                                cands.push(em.as_str());
                            }
                            let extra_dir = job
                                .launch_config
                                .env
                                .get("CODEX_HOME")
                                .or_else(|| job.launch_config.env.get("OPENCODE_CONFIG_DIR"))
                                .map(std::path::Path::new);
                            resolve_thread_model_context_window(
                                &cands,
                                Some(job.agent_id.as_str()),
                                extra_dir,
                            )
                        });
                        if let Err(err) = self
                            .inner
                            .storage
                            .record_run_usage(NewRunUsage {
                                run_id: job.run_id.clone(),
                                thread_id: job.thread_id.clone(),
                                instance_id: effective_instance_id,
                                agent_id: job.agent_id.clone(),
                                model_id: effective_model_id,
                                input_tokens: usage.input_tokens,
                                output_tokens: usage.output_tokens,
                                cached_input_tokens: usage.cached_input_tokens,
                                cache_creation_tokens: usage.cache_creation_tokens,
                                reasoning_tokens: usage.reasoning_tokens,
                                context_used_tokens: (effective_context_used > 0)
                                    .then_some(effective_context_used),
                                context_window: effective_context_window,
                                last_input_tokens: usage.last_input_tokens,
                                last_cache_read_tokens: usage.last_cache_read_tokens,
                                last_cache_creation_tokens: usage.last_cache_creation_tokens,
                                last_output_tokens: usage.last_output_tokens,
                                last_reasoning_tokens: usage.last_reasoning_tokens,
                                cost_usd: usage.cost_usd,
                                created_at_ms: Utc::now().timestamp_millis(),
                            })
                            .await
                        {
                            warn!(
                                run_id = %job.run_id.0,
                                error = %err,
                                "failed to persist per-run usage telemetry"
                            );
                        }
                    }
                    if let Ok(Some(ctx_usage)) = self
                        .inner
                        .storage
                        .get_thread_context_usage(job.thread_id.clone())
                        .await
                        && self
                            .inner
                            .events_tx
                            .send(HostEvent::ThreadContextUsageUpdated {
                                thread_id: job.thread_id.clone(),
                                usage: ctx_usage,
                            })
                            .is_err()
                    {
                        debug!("no subscribers for final thread context usage");
                    }
                    if outcome.dispose_after_turn
                        && let Err(err) = job.adapter.dispose(&adapter_session_id).await
                    {
                        debug!(
                            session_id = %adapter_session_id,
                            error = %err,
                            "adapter.dispose after turn returned error"
                        );
                    }
                    self.set_active_adapter_session(&job.run_id, None);
                    return Ok(());
                }
                Err((maybe_adapter_session_id, err)) => {
                    if let Some(sid) = maybe_adapter_session_id
                        && let Err(dispose_err) = job.adapter.dispose(&sid).await
                    {
                        debug!(
                            session_id = %sid,
                            error = %dispose_err,
                            "adapter.dispose after failed turn returned error"
                        );
                    }
                    self.set_active_adapter_session(&job.run_id, None);

                    if job.cancel.is_cancelled() || err.is_interrupted() {
                        let reason = match err {
                            AgentError::Interrupted { reason } => reason,
                            _ => "run interrupted".to_owned(),
                        };
                        return Err(RunOutcomeError::Interrupted(reason));
                    }

                    // Single-retry rule-based 16k-token handoff on `is_session_not_found`.
                    if job.adapter.is_session_not_found(&err)
                        && *handoff_retries < MAX_SESSION_NOT_FOUND_RETRIES
                    {
                        *handoff_retries += 1;
                        if let Err(stop_err) = self
                            .inner
                            .storage
                            .update_agent_session_status(
                                current_session.id.clone(),
                                AgentSessionStatus::Stopped,
                            )
                            .await
                        {
                            warn!(
                                session_id = %current_session.id,
                                error = %stop_err,
                                "failed to mark missing native session as stopped"
                            );
                        }

                        let mut handoff_cfg = HandoffConfig::with_token_budget(
                            self.inner.config.handoff_token_budget,
                        );
                        handoff_cfg.exclude_run_id = Some(job.run_id.clone());

                        let prepared = prepare_fresh_session_handoff(
                            &self.inner.storage,
                            &FreshSessionHandoffRequest {
                                thread_id: job.thread_id.clone(),
                                run_id: job.run_id.clone(),
                                to_instance_id: job.instance_id.clone(),
                                user_prompt: base_prompt.clone(),
                                strategy: HandoffStrategy::FreshSession,
                                config: handoff_cfg,
                            },
                        )
                        .await
                        .map_err(|storage_err| {
                            RunOutcomeError::Failed {
                                code: storage_err.to_error_code(),
                                message: storage_err.to_string(),
                            }
                        })?;

                        effective_prompt = prepared.effective_prompt;

                        // Open a clean replacement native session record.
                        current_session = self
                            .inner
                            .storage
                            .create_agent_session(NewAgentSession {
                                id: None,
                                thread_id: job.thread_id.clone(),
                                agent_id: job.agent_id.clone(),
                                instance_id: job.instance_id.clone(),
                                native_session_id: None,
                                cwd: job.workspace_path.to_string_lossy().into_owned(),
                                status: AgentSessionStatus::Active,
                                created_at: None,
                            })
                            .await
                            .map_err(|storage_err| RunOutcomeError::Failed {
                                code: storage_err.to_error_code(),
                                message: storage_err.to_string(),
                            })?;

                        if let Ok(notice_event) = self
                            .inner
                            .storage
                            .append_event(
                                NewThreadEvent::new(
                                    job.thread_id.clone(),
                                    Some(job.run_id.clone()),
                                    ThreadEventPayload::Notice {
                                        key: Some(SESSION_HANDOFF_NOTICE_KEY.to_owned()),
                                        message: format!(
                                            "Previous native session was not found; retrying once in a fresh session with {} verbatim timeline item(s).",
                                            prepared.bundle.selected_item_ids.len()
                                        ),
                                        level: Some(NoticeLevel::Info),
                                    },
                                )
                                .with_attribution(ItemAttribution {
                                    agent_id: Some(job.agent_id.clone()),
                                    instance_id: job.instance_id.clone(),
                                    agent_session_id: Some(current_session.id.clone()),
                                }),
                            )
                            .await
                        {
                            self.broadcast_event(HostEvent::ThreadEvent {
                                event: notice_event,
                            });
                        }

                        // Reset stall timer before starting the single retry attempt.
                        stall_tx.send_modify(|state| {
                            state.paused = false;
                            state.activity_seq = state.activity_seq.wrapping_add(1);
                        });
                        continue;
                    }

                    return Err(RunOutcomeError::Failed {
                        code: err.to_error_code(),
                        message: err.to_string(),
                    });
                }
            }
        }
    }

    async fn park_other_active_sessions(
        &self,
        thread_id: &ThreadId,
        target_agent_id: &str,
        target_instance_id: Option<&str>,
    ) {
        let Ok(sessions) = self
            .inner
            .storage
            .list_agent_sessions(thread_id.clone())
            .await
        else {
            return;
        };
        for session in sessions {
            if session.status == AgentSessionStatus::Active
                && (session.agent_id != target_agent_id
                    || session.instance_id.as_deref() != target_instance_id)
                && let Err(err) = self
                    .inner
                    .storage
                    .update_agent_session_status(session.id.clone(), AgentSessionStatus::Parked)
                    .await
            {
                warn!(
                    session_id = %session.id,
                    error = %err,
                    "failed to park previous active agent session"
                );
            }
        }
    }

    async fn load_or_activate_session(
        &self,
        job: &PreparedRunJob,
    ) -> Result<AgentSessionRecord, StorageError> {
        if let Some(existing) = self
            .inner
            .storage
            .find_resumable_agent_session(
                job.thread_id.clone(),
                job.agent_id.clone(),
                job.instance_id.clone(),
            )
            .await?
        {
            if existing.status != AgentSessionStatus::Active {
                return self
                    .inner
                    .storage
                    .update_agent_session_status(existing.id, AgentSessionStatus::Active)
                    .await;
            }
            return Ok(existing);
        }

        self.inner
            .storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: job.thread_id.clone(),
                agent_id: job.agent_id.clone(),
                instance_id: job.instance_id.clone(),
                native_session_id: None,
                cwd: job.workspace_path.to_string_lossy().into_owned(),
                status: AgentSessionStatus::Active,
                created_at: None,
            })
            .await
    }

    fn set_active_adapter_session(&self, run_id: &RunId, session_id: Option<String>) {
        let mut guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.running_runs.get_mut(run_id) {
            entry.adapter_session_id = session_id;
        }
    }

    fn spawn_stall_monitor(
        &self,
        thread_id: ThreadId,
        run_id: RunId,
        mut rx: watch::Receiver<StallState>,
        stall_alerts: Arc<AtomicU32>,
    ) -> JoinHandle<()> {
        let inner = Arc::clone(&self.inner);
        let stall_timeout = inner.config.stall_timeout;

        tokio::spawn(async move {
            if stall_timeout.is_zero() {
                return;
            }

            loop {
                let current = *rx.borrow_and_update();
                if current.finished {
                    return;
                }
                if current.paused {
                    if rx.changed().await.is_err() {
                        return;
                    }
                    continue;
                }

                let sleep = tokio::time::sleep(stall_timeout);
                tokio::pin!(sleep);

                tokio::select! {
                    biased;
                    changed = rx.changed() => {
                        if changed.is_err() {
                            return;
                        }
                    }
                    () = &mut sleep => {
                        let latest = *rx.borrow();
                        if latest.finished
                            || latest.paused
                            || latest.activity_seq != current.activity_seq
                        {
                            continue;
                        }

                        stall_alerts.fetch_add(1, Ordering::AcqRel);
                        let secs = stall_timeout.as_secs();
                        let message = if secs > 0 {
                            format!("Run {} has produced no events for {secs}s.", run_id.0)
                        } else {
                            format!(
                                "Run {} has produced no events for {}ms.",
                                run_id.0,
                                stall_timeout.as_millis()
                            )
                        };
                        if let Ok(event) = inner
                            .storage
                            .append_event(NewThreadEvent::new(
                                thread_id.clone(),
                                Some(run_id.clone()),
                                ThreadEventPayload::Notice {
                                    key: Some(RUN_STALLED_NOTICE_KEY.to_owned()),
                                    message,
                                    level: Some(NoticeLevel::Warning),
                                },
                            ))
                            .await
                            && inner.events_tx.send(HostEvent::ThreadEvent { event }).is_err()
                        {
                            debug!(run_id = %run_id.0, "no subscribers for run.stalled notice");
                        }

                        // Wait until activity resumes, approval wait starts, or run finishes.
                        loop {
                            if rx.changed().await.is_err() {
                                return;
                            }
                            let next = *rx.borrow_and_update();
                            if next.finished
                                || next.paused
                                || next.activity_seq != current.activity_seq
                            {
                                break;
                            }
                        }
                    }
                }
            }
        })
    }

    fn publish_completion(&self, run_id: &RunId, report: RunCompletionReport) {
        let sender = {
            let guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.completions.get(run_id).cloned()
        };
        if let Some(tx) = sender {
            let _ = tx.send_replace(Some(report));
        }
    }

    async fn emit_thread_changed(&self, thread_id: &ThreadId) {
        if let Ok(Some(summary)) = self
            .inner
            .storage
            .get_thread_summary(thread_id.clone(), self.inner.config.host_id.clone())
            .await
        {
            self.broadcast_event(HostEvent::ThreadChanged { thread: summary });
        }
    }

    fn broadcast_event(&self, event: HostEvent) {
        if self.inner.events_tx.send(event).is_err() {
            debug!("no active host event subscribers for scheduler event");
        }
    }
}

struct AdmissionReservation {
    inner: Arc<SchedulerInner>,
    thread_id: ThreadId,
    run_id: RunId,
    reserved_as_running: bool,
    active: bool,
}

impl Drop for AdmissionReservation {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.reserved_as_running {
            guard.reserved_running = guard.reserved_running.saturating_sub(1);
            if guard.reserved_threads.get(&self.thread_id) == Some(&self.run_id) {
                guard.reserved_threads.remove(&self.thread_id);
            }
        } else {
            guard.reserved_queued = guard.reserved_queued.saturating_sub(1);
        }
        guard.completions.remove(&self.run_id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StallState {
    activity_seq: u64,
    paused: bool,
    finished: bool,
}

enum RunOutcomeError {
    Interrupted(String),
    Failed { code: ErrorCode, message: String },
}

struct SchedulerEventSink {
    inner: Arc<SchedulerInner>,
    thread_id: ThreadId,
    run_id: RunId,
    host_session_id: String,
    attribution: ItemAttribution,
    stall_tx: watch::Sender<StallState>,
    delta_revision: AtomicU64,
    emitted_assistant_message: Mutex<bool>,
    observed_model_id: Mutex<Option<String>>,
    policy_model_id: Option<String>,
    prior_context_usage: Option<ThreadContextUsage>,
}

impl SchedulerEventSink {
    fn touch_activity(&self) {
        self.stall_tx.send_modify(|state| {
            state.activity_seq = state.activity_seq.wrapping_add(1);
        });
    }

    fn has_emitted_assistant_message(&self) -> bool {
        *self
            .emitted_assistant_message
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn observed_model_id(&self) -> Option<String> {
        self.observed_model_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl RunEventSink for SchedulerEventSink {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            self.touch_activity();

            match event {
                AgentEvent::Activity => Ok(()),
                AgentEvent::SessionStarted {
                    native_session_id,
                    model_id,
                } => {
                    self.inner
                        .storage
                        .update_agent_session_native_id(
                            self.host_session_id.clone(),
                            native_session_id,
                        )
                        .await
                        .map_err(|err| AgentError::Internal {
                            message: err.to_string(),
                        })?;
                    if let Some(model) = model_id {
                        {
                            let mut guard = self
                                .observed_model_id
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *guard = Some(model.clone());
                        }
                        if let Err(err) = self
                            .inner
                            .storage
                            .update_thread(
                                self.thread_id.clone(),
                                ThreadPatch {
                                    last_model_id: Some(Some(model)),
                                    ..ThreadPatch::default()
                                },
                            )
                            .await
                        {
                            debug!(
                                thread_id = %self.thread_id.0,
                                error = %err,
                                "best-effort last_model_id update failed"
                            );
                        }
                    }
                    Ok(())
                }
                AgentEvent::Delta {
                    kind,
                    delta,
                    tool_id,
                    parent_tool_use_id: _,
                } => {
                    let revision = self.delta_revision.fetch_add(1, Ordering::AcqRel) + 1;
                    if self
                        .inner
                        .events_tx
                        .send(HostEvent::ThreadDelta {
                            thread_id: self.thread_id.clone(),
                            run_id: self.run_id.clone(),
                            revision,
                            kind,
                            delta,
                            tool_id,
                        })
                        .is_err()
                    {
                        debug!("no subscribers for thread delta");
                    }
                    Ok(())
                }
                AgentEvent::PolicyModeChanged {
                    permission_mode,
                    plan_mode,
                } => {
                    if permission_mode.is_some() || plan_mode.is_some() {
                        self.inner
                            .storage
                            .update_thread(
                                self.thread_id.clone(),
                                ThreadPatch {
                                    permission_mode,
                                    plan_mode,
                                    ..ThreadPatch::default()
                                },
                            )
                            .await
                            .map_err(|err| AgentError::Internal {
                                message: err.to_string(),
                            })?;
                        if let Ok(Some(summary)) = self
                            .inner
                            .storage
                            .get_thread_summary(
                                self.thread_id.clone(),
                                self.inner.config.host_id.clone(),
                            )
                            .await
                            && self
                                .inner
                                .events_tx
                                .send(HostEvent::ThreadChanged { thread: summary })
                                .is_err()
                        {
                            debug!("no subscribers for policy mode change");
                        }
                    }
                    Ok(())
                }
                AgentEvent::MessageAssistant {
                    text,
                    parent_tool_use_id,
                } => {
                    {
                        let mut flag = self
                            .emitted_assistant_message
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        *flag = true;
                    }
                    self.persist_payload(ThreadEventPayload::MessageAssistant {
                        text,
                        parent_tool_use_id,
                    })
                    .await
                }
                AgentEvent::Reasoning {
                    text,
                    parent_tool_use_id,
                } => {
                    self.persist_payload(ThreadEventPayload::Reasoning {
                        text,
                        parent_tool_use_id,
                    })
                    .await
                }
                AgentEvent::ToolStarted {
                    tool_id,
                    tool_name,
                    summary,
                    input,
                    parent_tool_use_id,
                } => {
                    self.persist_payload(ThreadEventPayload::ToolStarted {
                        tool_id,
                        tool_name,
                        summary,
                        input,
                        parent_tool_use_id,
                    })
                    .await
                }
                AgentEvent::ToolCompleted {
                    tool_id,
                    tool_name,
                    is_error,
                    output,
                    parent_tool_use_id,
                } => {
                    self.persist_payload(ThreadEventPayload::ToolCompleted {
                        tool_id,
                        tool_name,
                        is_error,
                        output,
                        parent_tool_use_id,
                    })
                    .await
                }
                AgentEvent::SubagentStarted {
                    tool_id,
                    name,
                    prompt,
                } => {
                    self.persist_payload(ThreadEventPayload::SubagentStarted {
                        tool_id,
                        name,
                        prompt,
                    })
                    .await
                }
                AgentEvent::SubagentCompleted {
                    tool_id,
                    is_error,
                    summary,
                } => {
                    self.persist_payload(ThreadEventPayload::SubagentCompleted {
                        tool_id,
                        is_error,
                        summary,
                    })
                    .await
                }
                AgentEvent::PlanUpdated { steps } => {
                    self.persist_payload(ThreadEventPayload::PlanUpdated { steps })
                        .await
                }
                AgentEvent::Notice {
                    key,
                    message,
                    level,
                } => {
                    self.persist_payload(ThreadEventPayload::Notice {
                        key,
                        message,
                        level,
                    })
                    .await
                }
                AgentEvent::RateLimitObserved { window, plan } => {
                    let maybe_mgr = self
                        .inner
                        .agent_usage
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    if let Some(mgr) = maybe_mgr
                        && let Some(instance_id) = self
                            .attribution
                            .instance_id
                            .as_deref()
                            .or(self.attribution.agent_id.as_deref())
                    {
                        mgr.ingest_live_rate_limit(instance_id, window, plan);
                    }
                    Ok(())
                }
                AgentEvent::ContextUsageUpdated(stats) => {
                    let prior = self.prior_context_usage.as_ref();
                    let last_input = stats.last_input_tokens.unwrap_or(stats.input_tokens);
                    let last_cache_creation = stats
                        .last_cache_creation_tokens
                        .unwrap_or(stats.cache_creation_tokens);
                    let last_cache_read = stats.last_cache_read_tokens.unwrap_or_else(|| {
                        stats.cached_input_tokens.saturating_sub(last_cache_creation)
                    });
                    let last_output = stats.last_output_tokens.unwrap_or(stats.output_tokens);
                    let last_reasoning = stats
                        .last_reasoning_tokens
                        .unwrap_or(stats.reasoning_tokens);
                    let context_used_tokens = stats.effective_context_used();
                    let model_id = stats
                        .model_id
                        .clone()
                        .or_else(|| self.observed_model_id())
                        .or_else(|| self.policy_model_id.clone())
                        .or_else(|| prior.and_then(|p| p.model_id.clone()));
                    let context_window = stats
                        .context_window
                        .or_else(|| prior.and_then(|p| p.context_window))
                        .or_else(|| {
                            let mut cands: Vec<&str> = Vec::with_capacity(2);
                            if let Some(ref pm) = self.policy_model_id
                                && pm.contains('/')
                            {
                                cands.push(pm.as_str());
                            }
                            if let Some(ref m) = model_id
                                && !cands.contains(&m.as_str())
                            {
                                cands.push(m.as_str());
                            }
                            resolve_thread_model_context_window(
                                &cands,
                                self.attribution.agent_id.as_deref(),
                                None,
                            )
                        });
                    let total_cost_usd = match (
                        prior.and_then(|p| p.total_cost_usd),
                        stats.cost_usd.filter(|c| c.is_finite() && *c >= 0.0),
                    ) {
                        (Some(a), Some(b)) => Some(a + b),
                        (Some(a), None) => Some(a),
                        (None, Some(b)) => Some(b),
                        (None, None) => None,
                    };
                    let usage = ThreadContextUsage {
                        context_used_tokens,
                        context_window,
                        last_input_tokens: last_input,
                        last_cache_read_tokens: last_cache_read,
                        last_cache_creation_tokens: last_cache_creation,
                        last_output_tokens: last_output,
                        last_reasoning_tokens: last_reasoning,
                        turn_count: prior.map_or(1, |p| p.turn_count.saturating_add(1)),
                        total_input_tokens: prior
                            .map_or(0, |p| p.total_input_tokens)
                            .saturating_add(stats.input_tokens)
                            .saturating_add(stats.cached_input_tokens),
                        total_output_tokens: prior
                            .map_or(0, |p| p.total_output_tokens)
                            .saturating_add(stats.output_tokens),
                        total_cost_usd,
                        model_id,
                        source: ThreadContextUsageSource::Live,
                        updated_at_ms: Some(Utc::now().timestamp_millis()),
                    };
                    if self
                        .inner
                        .events_tx
                        .send(HostEvent::ThreadContextUsageUpdated {
                            thread_id: self.thread_id.clone(),
                            usage,
                        })
                        .is_err()
                    {
                        debug!("no subscribers for live thread context usage");
                    }
                    Ok(())
                }
            }
        })
    }
}

impl SchedulerEventSink {
    async fn persist_payload(&self, payload: ThreadEventPayload) -> Result<(), AgentError> {
        let persisted = self
            .inner
            .storage
            .append_event(
                NewThreadEvent::new(self.thread_id.clone(), Some(self.run_id.clone()), payload)
                    .with_attribution(self.attribution.clone()),
            )
            .await
            .map_err(|err| AgentError::Internal {
                message: err.to_string(),
            })?;
        if self
            .inner
            .events_tx
            .send(HostEvent::ThreadEvent { event: persisted })
            .is_err()
        {
            debug!("no subscribers for persisted thread event");
        }
        Ok(())
    }
}
