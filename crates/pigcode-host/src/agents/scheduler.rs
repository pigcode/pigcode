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
    CheckpointId, CheckpointPhase, DeltaKind, ErrorCode, HostEvent, HostId, ImageAttachmentRef,
    MAX_MESSAGE_ATTACHMENTS, NoticeLevel, PermissionMode, ProjectId, RunId, RunStatus, SkillRef,
    ThreadContextUsage, ThreadContextUsageSource, ThreadEventPayload, ThreadId,
};
use thiserror::Error;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{
    AgentAdapter, AgentError, AgentEvent, AgentInteractionHandler, AgentLaunchConfig,
    AgentRegistry, ApprovalRequest, ApprovalResolution, BoxFuture, CancelController, CancelSignal,
    CompactTurnRequest, CreateSessionRequest, ExecutionPolicySnapshot, QuestionRequest,
    QuestionResolution, RunEventSink, SendTurnRequest, SteerTurnRequest, TurnImageAttachment,
    TurnOutcome, format_compact_command_text, format_prompt_with_attachment_fallback,
};
use crate::agents::approval::{
    ApprovalBridge, InteractionStateHook, InteractionWaitState, RunApprovalPolicy,
};
use crate::agents::delegation::{
    DELEGATION_SUBROUTE_ALL, DelegationService, ORCHESTRATOR_MCP_SERVER_NAME,
    build_codex_dynamic_tool_specs, claude_orchestration_system_prompt_with_directory,
    codex_orchestration_context_entries_with_directory, dispatch_delegation_tool,
    tool_matches_disallowed,
};
use crate::agents::handoff::{
    DEFAULT_HANDOFF_TOKEN_BUDGET, FreshSessionHandoffRequest, HandoffConfig,
    MAX_SESSION_NOT_FOUND_RETRIES, compose_handoff_prompt, prepare_fresh_session_handoff,
};
use crate::agents::mcp_bridge::{McpBridgeEndpoint, McpBridgeHandle, ToolCallContext};
use crate::agents::process_tree::{DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry};
use crate::capabilities::skills::{
    ResolvedTurnSkill, SkillsManager, format_turn_prompt_with_skills,
};
use crate::capabilities::{AgentUsageManager, McpManager};
use crate::git::{
    CaptureCheckpointRequest, CheckpointEngine, FinalizeRunCheckpointRequest, GitError,
    RestoreCheckpointRequest, resolve_repo_layout,
};
use crate::kb::{KnowledgeBaseManager, format_turn_prompt_with_kb_manifest};
use crate::storage::{
    AgentSessionRecord, AgentSessionStatus, HandoffDelivery, HandoffStrategy, ItemAttribution,
    NewAgentSession, NewCheckpoint, NewRun, NewRunUsage, NewThreadEvent, RunInitiatorMetadata,
    RunStatusUpdate, StorageError, StorageHandle, ThreadPatch, resolve_thread_model_context_window,
};

/// Default maximum number of concurrently executing runs across distinct threads (RFC 02 §5.1).
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 4;

/// Default maximum number of concurrently executing delegated child runs (isolated from the root
/// run concurrency pool so waiting parents never deadlock child execution).
pub const DEFAULT_MAX_DELEGATED_CONCURRENT_RUNS: usize = 8;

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
    pub max_delegated_concurrent_runs: usize,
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
            max_delegated_concurrent_runs: DEFAULT_MAX_DELEGATED_CONCURRENT_RUNS,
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
    pub kb_refs: Vec<pigcode_protocol::KbTurnRef>,
    /// Optional skills already resolved by an upstream domain service (e.g. `BotHome`
    /// `bot-skill:<slug>` entries) so `SkillsManager` skips re-resolving their IDs while
    /// preserving `skill_refs` on the persisted user message event.
    pub pre_resolved_skills: Vec<ResolvedTurnSkill>,
    /// Optional adapter ID override (defaults to `thread.default_agent_id`).
    pub agent_id: Option<String>,
    /// Optional instance ID override (defaults to `thread.default_instance_id`).
    pub instance_id: Option<String>,
    /// Optional model override (defaults to `thread.last_model_id` when running on the same agent/instance).
    pub model_id: Option<String>,
    /// When `true`, skips thread-level `default_instance_id` and `last_model_id` fallbacks so
    /// an already-resolved selection (such as a scheduled Bot routine) runs with the exact
    /// `(agent_id, instance_id, model_id, effort)` chosen by the caller.
    pub preserve_explicit_model_selection: bool,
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
    /// Optional per-run Streamable HTTP MCP bridge endpoint override (e.g. session-scoped `/s/<token>`).
    pub mcp_endpoint_override: Option<McpBridgeEndpoint>,
    /// Optional prefix prepended to the adapter's effective prompt ONLY when starting a fresh native
    /// session (`native_session_id.is_none()`), without altering the persisted user message event.
    pub fresh_session_prefix: Option<String>,
    /// Optional external [`CancelController`] linked to the run (allowing callers such as
    /// `BotService` to propagate `interrupt_run` directly into `ToolCallContext.cancel`).
    pub cancel_controller: Option<CancelController>,
    /// Optional provenance metadata persisted atomically on the `runs` row before run admission.
    pub initiator: Option<RunInitiatorMetadata>,
    /// Optional per-run Host approval policy hook evaluated by [`ApprovalBridge`].
    pub approval_policy: Option<Arc<dyn RunApprovalPolicy>>,
    /// Optional per-run rewriter applied to compiled third-party MCP servers before passing them to
    /// CLI/ACP adapters (used by `BotToolRelay` to replace secret-free loopback proxy URLs).
    pub compiled_mcp_rewriter: Option<Arc<dyn CompiledMcpRewriter>>,
    /// Optional per-run live `plan_mode` atomic updated directly by `SchedulerEventSink` whenever
    /// `AgentEvent::PolicyModeChanged { plan_mode: Some(p), .. }` fires mid-turn.
    pub live_plan_mode: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// Optional explicit delegation nesting depth (defaults to walking `delegated_tasks`).
    pub handoff_depth: Option<u8>,
    /// When `true`, schedules this run inside the dedicated delegated child concurrency pool so
    /// parent runs awaiting `delegate_task(mode="wait")` cannot starve or deadlock children.
    pub is_delegated_child: bool,
    /// Optional root run ID propagated across nested delegation hops.
    pub root_run_id: Option<RunId>,
}

/// Pluggable per-run rewriter transforming compiled third-party MCP servers before adapter launch.
pub trait CompiledMcpRewriter: fmt::Debug + Send + Sync {
    fn rewrite(
        &self,
        compiled: Vec<crate::capabilities::CompiledMcpServer>,
    ) -> Vec<crate::capabilities::CompiledMcpServer>;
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
            kb_refs: Vec::new(),
            pre_resolved_skills: Vec::new(),
            agent_id: None,
            instance_id: None,
            model_id: None,
            preserve_explicit_model_selection: false,
            permission_mode: None,
            plan_mode: None,
            effort: None,
            launch_config: None,
            workspace_path: None,
            enable_checkpoints: None,
            mcp_endpoint_override: None,
            fresh_session_prefix: None,
            cancel_controller: None,
            initiator: None,
            approval_policy: None,
            compiled_mcp_rewriter: None,
            live_plan_mode: None,
            handoff_depth: None,
            is_delegated_child: false,
            root_run_id: None,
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
    pub kb_refs: Vec<pigcode_protocol::KbTurnRef>,
    pub pre_resolved_skills: Vec<ResolvedTurnSkill>,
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
            kb_refs: Vec::new(),
            pre_resolved_skills: Vec::new(),
        }
    }
}

/// Input request for native asynchronous context compaction on an existing thread.
#[derive(Debug, Clone)]
pub struct CompactThreadRequest {
    pub thread_id: ThreadId,
    /// Optional focus instructions passed to `/compact <instructions>` on agents that support it
    /// (e.g. Claude Code). Rejected cleanly when the target agent reports
    /// `supports_instructions == false`.
    pub instructions: Option<String>,
    /// Optional adapter ID override (defaults to active resumable session or thread default).
    pub agent_id: Option<String>,
    /// Optional instance ID override.
    pub instance_id: Option<String>,
    /// Optional model override (defaults to `thread.last_model_id`).
    pub model_id: Option<String>,
    /// Optional adapter launch configuration (binary path, env, API key, profile dir).
    pub launch_config: Option<AgentLaunchConfig>,
    /// Optional explicit workspace path override.
    pub workspace_path: Option<PathBuf>,
    /// Optional explicit run ID (used by `BotService::compact_bot_thread` to bind leases).
    pub run_id: Option<RunId>,
    /// Forces CLI/ACP adapters to route tool invocations through Host approval hooks (Bots).
    pub enforce_host_approval_hooks: bool,
    /// Optional per-run MCP bridge endpoint override (e.g. Bot session-scoped `/s/<token>`).
    pub mcp_endpoint_override: Option<McpBridgeEndpoint>,
    /// Optional per-run Host approval policy (e.g. `BotRunApprovalPolicy`).
    pub approval_policy: Option<Arc<dyn RunApprovalPolicy>>,
    /// Optional per-run compiled MCP rewriter (e.g. `BotToolRelay` zero-secret proxy).
    pub compiled_mcp_rewriter: Option<Arc<dyn CompiledMcpRewriter>>,
    /// Optional pre-wired cancel controller bound to the caller's Bot run lease.
    pub cancel_controller: Option<CancelController>,
    /// Optional per-run live `plan_mode` atomic updated on `AgentEvent::PolicyModeChanged`.
    pub live_plan_mode: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl CompactThreadRequest {
    #[must_use]
    pub fn new(thread_id: ThreadId) -> Self {
        Self {
            thread_id,
            instructions: None,
            agent_id: None,
            instance_id: None,
            model_id: None,
            launch_config: None,
            workspace_path: None,
            run_id: None,
            enforce_host_approval_hooks: false,
            mcp_endpoint_override: None,
            approval_policy: None,
            compiled_mcp_rewriter: None,
            cancel_controller: None,
            live_plan_mode: None,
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

enum PreparedRunMode {
    Prompt,
    Compact {
        instructions: Option<String>,
        prior_context_tokens: Option<u64>,
    },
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
    mode: PreparedRunMode,
    prompt: String,
    attachments: Vec<TurnImageAttachment>,
    skill_refs: Vec<SkillRef>,
    kb_refs: Vec<pigcode_protocol::KbTurnRef>,
    resolved_skills: Vec<ResolvedTurnSkill>,
    policy: ExecutionPolicySnapshot,
    plan_mode_explicit: bool,
    launch_config: AgentLaunchConfig,
    workspace_path: PathBuf,
    enable_checkpoints: bool,
    mcp_endpoint_override: Option<McpBridgeEndpoint>,
    fresh_session_prefix: Option<String>,
    approval_policy: Option<Arc<dyn RunApprovalPolicy>>,
    compiled_mcp_rewriter: Option<Arc<dyn CompiledMcpRewriter>>,
    live_plan_mode: Option<Arc<std::sync::atomic::AtomicBool>>,
    handoff_depth: u8,
    is_delegated_child: bool,
    root_run_id: Option<RunId>,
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
    is_delegated_child: bool,
}

struct QueuedRunEntry {
    job: PreparedRunJob,
}

/// Keep the target selected under the pool lock. Looking it up again after
/// awaiting cleanup could find a different run at the head of the queue.
enum InterruptedRun {
    Executing(RunId),
    Queued(RunId),
    NotFound,
}

impl From<InterruptedRun> for RunInterruptResult {
    fn from(value: InterruptedRun) -> Self {
        let run_id = match value {
            InterruptedRun::Executing(id) | InterruptedRun::Queued(id) => Some(id),
            InterruptedRun::NotFound => None,
        };
        Self {
            interrupted: run_id.is_some(),
            run_id,
        }
    }
}

#[derive(Default)]
struct PoolState {
    shutting_down: bool,
    running_runs: HashMap<RunId, ActiveRunEntry>,
    busy_threads: HashMap<ThreadId, RunId>,
    queued: VecDeque<QueuedRunEntry>,
    /// In-flight admission reservations while DB rows are being inserted (prevents TOCTOU races).
    reserved_running: usize,
    reserved_delegated_running: usize,
    reserved_queued: usize,
    reserved_threads: HashMap<ThreadId, RunId>,
    completions: HashMap<RunId, watch::Sender<Option<RunCompletionReport>>>,
    /// FIFO ring of completed run IDs kept briefly for late `wait_for_run` callers, capped so
    /// long-lived hosts never leak memory across thousands of runs.
    completed_completion_order: VecDeque<RunId>,
    join_handles: HashMap<RunId, JoinHandle<()>>,
}

type UserMcpLeaseCache = (
    u64,
    HashMap<ThreadId, (crate::agents::mcp_bridge::McpSessionLease, u64)>,
);

impl PoolState {
    fn running_count_for(&self, is_delegated_child: bool) -> usize {
        let active = self
            .running_runs
            .values()
            .filter(|e| e.is_delegated_child == is_delegated_child)
            .count();
        let reserved = if is_delegated_child {
            self.reserved_delegated_running
        } else {
            self.reserved_running
        };
        active + reserved
    }
}

struct SchedulerInner {
    config: SchedulerConfig,
    storage: StorageHandle,
    checkpoints: CheckpointEngine,
    registry: AgentRegistry,
    approvals: ApprovalBridge,
    events_tx: broadcast::Sender<HostEvent>,
    mcp_endpoint: Mutex<Option<McpBridgeEndpoint>>,
    mcp_bridge: Mutex<Option<McpBridgeHandle>>,
    /// Stable per-thread non-Bot `/s/<session_token>` leases (with monotonic access sequence for
    /// single-entry LRU eviction) reused across turns and `/compact` so resident ACP sessions do
    /// not churn their MCP endpoint or `capabilities_fingerprint` while `BaseMcp` stays at 401.
    user_mcp_leases: Mutex<UserMcpLeaseCache>,
    mcp_manager: Mutex<Option<McpManager>>,
    skills_manager: Mutex<Option<SkillsManager>>,
    kb_manager: Mutex<Option<KnowledgeBaseManager>>,
    agent_usage: Mutex<Option<AgentUsageManager>>,
    cua_visual_bus: Mutex<Option<Arc<pigcode_computer_use::CuaVisualEventBus>>>,
    delegation_service: Mutex<Option<Arc<DelegationService>>>,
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
        if normalized.max_delegated_concurrent_runs == 0 {
            normalized.max_delegated_concurrent_runs = 1;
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
                mcp_bridge: Mutex::new(None),
                user_mcp_leases: Mutex::new((0, HashMap::new())),
                mcp_manager: Mutex::new(None),
                skills_manager: Mutex::new(None),
                kb_manager: Mutex::new(None),
                agent_usage: Mutex::new(None),
                cua_visual_bus: Mutex::new(None),
                delegation_service: Mutex::new(None),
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
        if normalized.max_delegated_concurrent_runs == 0 {
            normalized.max_delegated_concurrent_runs = 1;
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
                mcp_bridge: Mutex::new(None),
                user_mcp_leases: Mutex::new((0, HashMap::new())),
                mcp_manager: Mutex::new(None),
                skills_manager: Mutex::new(None),
                kb_manager: Mutex::new(None),
                agent_usage: Mutex::new(None),
                cua_visual_bus: Mutex::new(None),
                delegation_service: Mutex::new(None),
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

    /// Attaches or replaces the Host's [`McpBridgeHandle`] so both built-in subroutes (e.g.
    /// browser/computer-use/delegation) and non-Bot `/s/<session_token>` leases share the same bridge.
    pub fn set_mcp_bridge(&self, handle: impl Into<Option<McpBridgeHandle>>) {
        let handle = handle.into();
        let endpoint = handle.as_ref().map(|h| h.endpoint());
        {
            let mut guard = self
                .inner
                .mcp_bridge
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *guard = handle;
        }
        {
            let mut leases = self
                .inner
                .user_mcp_leases
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            leases.1.clear();
        }
        self.set_mcp_endpoint(endpoint);
    }

    /// Revokes and removes any cached non-Bot `/s/<session_token>` lease for `thread_id` (e.g.
    /// when a user thread is archived or deleted).
    pub fn revoke_user_mcp_lease(&self, thread_id: &ThreadId) {
        let mut leases = self
            .inner
            .user_mcp_leases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _removed = leases.1.remove(thread_id);
    }

    fn resolve_or_issue_user_mcp_endpoint(
        &self,
        bridge: &McpBridgeHandle,
        job: &PreparedRunJob,
    ) -> McpBridgeEndpoint {
        const MAX_CACHED_USER_LEASES: usize = 256;
        let thread_id = &job.thread_id;
        let context = ToolCallContext {
            host_id: self.inner.config.host_id.clone(),
            thread_id: thread_id.clone(),
            run_id: job.run_id.clone(),
            bot_id: None,
            initiator_kind: "person".to_owned(),
            root_run_id: job.root_run_id.clone(),
            handoff_depth: job.handoff_depth,
            permission_mode: Some(job.policy.permission_mode),
            plan_mode: job.policy.plan_mode,
            workspace_path: Some(job.workspace_path.clone()),
            cancel: job.cancel.clone(),
            activity_heartbeat: None,
        };
        let base_url = bridge.endpoint().url;
        let mut leases = self
            .inner
            .user_mcp_leases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        leases.0 = leases.0.wrapping_add(1);
        let access_seq = leases.0;
        if let Some((existing, last_used)) = leases.1.get_mut(thread_id)
            && existing.endpoint().url.starts_with(&base_url)
        {
            *last_used = access_seq;
            existing.modify_context(|current| *current = context);
            return existing.endpoint().clone();
        }
        // Evict ONLY the single least-recently-used inactive lease when reaching the cap so warm
        // resident ACP sessions are not mass-evicted at once.
        if leases.1.len() >= MAX_CACHED_USER_LEASES {
            let active_threads: std::collections::HashSet<ThreadId> = {
                let pool = self
                    .inner
                    .pool
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                pool.busy_threads
                    .keys()
                    .chain(pool.reserved_threads.keys())
                    .chain(pool.queued.iter().map(|q| &q.job.thread_id))
                    .cloned()
                    .collect()
            };
            if let Some(evict_tid) = leases
                .1
                .iter()
                .filter(|(tid, _)| !active_threads.contains(*tid))
                .min_by_key(|(_, (_, used))| *used)
                .map(|(tid, _)| tid.clone())
            {
                let _evicted = leases.1.remove(&evict_tid);
            }
        }
        let lease = bridge.issue_session_token_with_gate(context, None);
        let ep = lease.endpoint().clone();
        leases.1.insert(thread_id.clone(), (lease, access_seq));
        ep
    }

    fn mcp_bridge(&self) -> Option<McpBridgeHandle> {
        let guard = self
            .inner
            .mcp_bridge
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.clone()
    }

    /// Attaches or replaces the host [`KnowledgeBaseManager`] used for concise per-run Knowledge
    /// Base manifest injection (`VisibleKBs(run)`).
    pub fn set_kb_manager(&self, manager: Option<KnowledgeBaseManager>) {
        let mut guard = self
            .inner
            .kb_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = manager;
    }

    /// Returns a cloned handle to the attached [`KnowledgeBaseManager`], if configured.
    #[must_use]
    pub fn kb_manager(&self) -> Option<KnowledgeBaseManager> {
        self.inner
            .kb_manager
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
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

    /// Attaches an optional transient [`pigcode_computer_use::CuaVisualEventBus`] so terminal
    /// run events (`RunCompleted`, `RunFailed`, `RunInterrupted`) and thread closures emit
    /// immediate `TurnEnded` / `SessionClosed` signals to the Desktop overlay.
    pub fn set_cua_visual_bus(&self, bus: Option<Arc<pigcode_computer_use::CuaVisualEventBus>>) {
        let mut guard = self
            .inner
            .cua_visual_bus
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = bus;
    }

    /// Attaches or clears the cross-agent [`DelegationService`] used for per-turn MCP orchestration
    /// subroute mounting and parent-stop cascade cancellation.
    pub fn set_delegation_service(&self, service: Option<Arc<DelegationService>>) {
        let mut guard = self
            .inner
            .delegation_service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = service;
    }

    /// Returns the attached [`DelegationService`], if configured.
    #[must_use]
    pub fn delegation_service(&self) -> Option<Arc<DelegationService>> {
        self.inner
            .delegation_service
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Emits [`pigcode_computer_use::CuaVisualEvent::SessionClosed`] for an archived or deleted
    /// thread on the attached visual event bus (if any).
    pub fn emit_cua_session_closed(&self, thread_id: &str) {
        self.emit_cua_visual(thread_id, |thread_id| {
            pigcode_computer_use::CuaVisualEvent::SessionClosed { thread_id }
        });
    }

    fn emit_cua_turn_ended(&self, thread_id: &str) {
        self.emit_cua_visual(thread_id, |thread_id| {
            pigcode_computer_use::CuaVisualEvent::TurnEnded { thread_id }
        });
    }

    fn emit_cua_visual(
        &self,
        thread_id: &str,
        build: impl FnOnce(String) -> pigcode_computer_use::CuaVisualEvent,
    ) {
        let bus = self
            .inner
            .cua_visual_bus
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(bus) = bus {
            bus.emit(build(pigcode_computer_use::normalize_visual_thread_id(
                thread_id,
            )));
        }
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

    /// Returns a cloned handle to the shared [`HostEvent`] broadcast sender.
    #[must_use]
    pub fn event_sender(&self) -> broadcast::Sender<HostEvent> {
        self.inner.events_tx.clone()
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

    async fn bind_kb_refs(
        &self,
        thread: &ThreadId,
        prompt: &str,
        choices: &[pigcode_protocol::KbTurnRef],
    ) -> Result<Vec<pigcode_protocol::KbTurnRef>, SchedulerError> {
        if choices.is_empty() && !prompt.contains('@') {
            return Ok(vec![]);
        }
        let Some(manager) = self.kb_manager() else {
            if choices.is_empty() && crate::kb::parse_kb_prompt_mentions(prompt).is_empty() {
                return Ok(vec![]);
            }
            return Err(SchedulerError::InvalidRequest(
                "主机未启用知识库，无法解析引用。".into(),
            ));
        };
        crate::kb::prompt::bind_turn_references(&manager, thread, prompt, choices)
            .await
            .map_err(|e| {
                SchedulerError::InvalidRequest(
                    e.to_rpc_error(pigcode_protocol::DeviceRole::Mobile).message,
                )
            })
    }

    /// Admits a new run for `request.thread_id`, locking its [`ExecutionPolicySnapshot`]
    /// immediately and either starting it in the concurrency pool or queueing it (up to
    /// `max_queued_runs`) while enforcing strict per-thread serialization.
    pub async fn start_run(&self, request: StartRunRequest) -> Result<StartedRun, SchedulerError> {
        if request.prompt.trim().is_empty()
            && request.attachments.is_empty()
            && request.skill_refs.is_empty()
            && request.kb_refs.is_empty()
            && request.pre_resolved_skills.is_empty()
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
        if thread.is_archived() {
            return Err(SchedulerError::Storage(StorageError::Conflict {
                entity: "thread",
                message: "会话已归档，无法继续运行".to_owned(),
            }));
        }
        let kb_refs = self
            .bind_kb_refs(&thread.id, &request.prompt, &request.kb_refs)
            .await?;
        let owning_project = self
            .inner
            .storage
            .get_project(thread.project_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ProjectNotFound(thread.project_id.0.clone()))?;
        if owning_project.archived_at.is_some() {
            return Err(SchedulerError::Storage(StorageError::Conflict {
                entity: "project",
                message: "所属项目已归档，无法继续运行".to_owned(),
            }));
        }

        let agent_id = request
            .agent_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| thread.default_agent_id.clone());
        let instance_id = if request.preserve_explicit_model_selection {
            request.instance_id.and_then(|s| {
                let trimmed = s.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            })
        } else {
            request.instance_id.or_else(|| {
                if agent_id == thread.default_agent_id {
                    thread.default_instance_id.clone()
                } else {
                    None
                }
            })
        };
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
        let plan_mode_explicit = request.plan_mode.is_some();
        let same_last_target = thread.last_agent_id.as_deref() == Some(agent_id.as_str())
            && match (thread.last_instance_id.as_deref(), instance_id.as_deref()) {
                (Some(prev), Some(cur)) => prev == cur,
                (None, None) => true,
                (None, Some(cur)) => cur == agent_id,
                (Some(prev), None) => prev == agent_id,
            };
        let effective_model_id = if request.preserve_explicit_model_selection {
            request.model_id
        } else {
            request.model_id.or_else(|| {
                same_last_target
                    .then(|| thread.last_model_id.clone())
                    .flatten()
            })
        };
        let policy = ExecutionPolicySnapshot {
            permission_mode: request.permission_mode.unwrap_or(thread.permission_mode),
            plan_mode: request.plan_mode.unwrap_or(thread.plan_mode),
            model_id: effective_model_id,
            effort: normalized_effort,
            enforce_host_approval_hooks: request.approval_policy.is_some(),
        };
        if let Some(ref flag) = request.live_plan_mode {
            flag.store(policy.plan_mode, std::sync::atomic::Ordering::Release);
        }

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

        let mut resolved_skills = request.pre_resolved_skills;
        let unresolved_refs: Vec<SkillRef> = request
            .skill_refs
            .iter()
            .filter(|r| !resolved_skills.iter().any(|pre| pre.id == r.id))
            .cloned()
            .collect();
        if !unresolved_refs.is_empty()
            && let Some(skills_mgr) = self.skills_manager()
        {
            let mut from_mgr = skills_mgr
                .resolve_for_turn(
                    &unresolved_refs,
                    Some(&thread.project_id),
                    project_root.as_deref(),
                )
                .map_err(|err| SchedulerError::InvalidRequest(err.to_string()))?;
            resolved_skills.append(&mut from_mgr);
        }

        let run_id = request
            .run_id
            .unwrap_or_else(|| RunId(format!("run_{}", Uuid::new_v4())));
        let enable_checkpoints = request
            .enable_checkpoints
            .unwrap_or(self.inner.config.enable_checkpoints_by_default);

        let handoff_depth = match request.handoff_depth {
            Some(depth) => depth,
            None => self
                .inner
                .storage
                .compute_thread_delegation_depth(thread.id.clone())
                .await
                .unwrap_or(0),
        };
        let existing_delegated_task = self
            .inner
            .storage
            .get_delegated_task_by_child_thread(thread.id.clone())
            .await
            .ok()
            .flatten();
        let is_delegated_child = request.is_delegated_child || existing_delegated_task.is_some();

        // Phase 1: Atomically reserve either a running slot or a queue slot under the pool mutex.
        let reservation = self.reserve_admission(&thread.id, &run_id, is_delegated_child)?;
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

        if let Some(initiator) = request.initiator {
            self.inner
                .storage
                .tag_run_initiator(
                    &run_id,
                    initiator.initiator_kind,
                    initiator.initiator_ref,
                    initiator.root_run_id,
                    initiator.handoff_depth,
                )
                .await?;
        }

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
        let (cancel_controller, cancel) = match request.cancel_controller {
            Some(ctrl) => {
                let signal = ctrl.signal();
                (ctrl, signal)
            }
            None => CancelSignal::channel(),
        };
        let mut launch_config = request.launch_config.unwrap_or_default();
        if launch_config.instance_id.is_none() {
            launch_config.instance_id = instance_id.clone();
        }
        // Preserve subagent role `allowed_tools` / read-only `plan_mode` tool restrictions even
        // when a run starts directly on a delegated child thread (human retry/follow-up or
        // grandchild wakeup) rather than via `delegate_task` / `task_message`.
        if let Some(ref existing_task) = existing_delegated_task
            && launch_config.disallowed_tools.is_empty()
        {
            launch_config.disallowed_tools = if let Some(delegation) = self.delegation_service() {
                delegation
                    .compute_disallowed_tools_for_child_role(
                        &agent_id,
                        existing_task.role.as_deref(),
                        policy.plan_mode,
                    )
                    .await
            } else {
                crate::agents::delegation::compute_disallowed_builtin_tools_for_agent(
                    &agent_id,
                    &[],
                    policy.plan_mode,
                )
            };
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
            mode: PreparedRunMode::Prompt,
            prompt: if request.kb_refs.is_empty() {
                request.prompt
            } else {
                crate::kb::prompt::turn_body(&request.prompt, &request.kb_refs).to_owned()
            },
            attachments: request.attachments,
            skill_refs: request.skill_refs,
            kb_refs,
            resolved_skills,
            policy: policy.clone(),
            plan_mode_explicit,
            launch_config,
            workspace_path,
            enable_checkpoints,
            mcp_endpoint_override: request.mcp_endpoint_override,
            fresh_session_prefix: request.fresh_session_prefix,
            approval_policy: request.approval_policy,
            compiled_mcp_rewriter: request.compiled_mcp_rewriter,
            live_plan_mode: request.live_plan_mode,
            handoff_depth,
            is_delegated_child,
            root_run_id: request.root_run_id,
            cancel,
            cancel_controller,
            was_queued: initial_status == RunStatus::Queued,
        };

        let actual_status = self.commit_admission(reservation, job).await?;

        // When a user retries or sends a direct follow-up to a delegated child thread (outside
        // `delegate_task` / `task_message`), reactivate the `delegated_tasks` row so the reactor
        // tracks the new run and updates UI status & summary cleanly on completion.
        if !request.is_delegated_child
            && let Some(existing_task) = existing_delegated_task
        {
            let task_status = match actual_status {
                RunStatus::Queued => pigcode_protocol::DelegatedTaskStatus::Queued,
                _ => pigcode_protocol::DelegatedTaskStatus::Running,
            };
            let _ignored = self
                .inner
                .storage
                .reactivate_delegated_task_for_direct_run(
                    thread.id.clone(),
                    run_id.clone(),
                    task_status,
                )
                .await;
            self.emit_thread_changed(&existing_task.parent_thread_id)
                .await;
        }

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

    /// Only a thread-wide stop or a matched executing turn stops delegated work.
    pub async fn interrupt_run(
        &self,
        thread_id: &ThreadId,
        target_run_id: Option<&RunId>,
    ) -> Result<RunInterruptResult, SchedulerError> {
        let stopped = self.interrupt_matching_runs(thread_id, target_run_id).await;
        if (target_run_id.is_none() || matches!(stopped, InterruptedRun::Executing(_)))
            && let Some(delegation) = self.delegation_service()
        {
            delegation
                .cascade_cancel_for_parent(thread_id, "父会话已停止运行")
                .await;
        }
        Ok(stopped.into())
    }

    /// Cancels a queued run ONLY (does not interrupt an already-running turn).
    pub(crate) async fn cancel_queued_run(
        &self,
        thread_id: &ThreadId,
        target_run_id: Option<&RunId>,
    ) -> Result<bool, SchedulerError> {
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
            entry.job.cancel_controller.cancel();
            self.finish_cancelled_queued_run(entry.job, "superseded")
                .await;
            return Ok(true);
        }
        Ok(false)
    }

    /// Internal interrupt without parent->child cascade (used by `DelegationService` to avoid
    /// recursive re-entry while cascading).
    pub(crate) async fn interrupt_run_without_cascade(
        &self,
        thread_id: &ThreadId,
        target_run_id: Option<&RunId>,
    ) -> Result<RunInterruptResult, SchedulerError> {
        Ok(self
            .interrupt_matching_runs(thread_id, target_run_id)
            .await
            .into())
    }

    async fn interrupt_matching_runs(
        &self,
        thread_id: &ThreadId,
        target_run_id: Option<&RunId>,
    ) -> InterruptedRun {
        // 1. Check whether matching run(s) are waiting in the queue.
        //    When `target_run_id` is `Some(rid)`, cancel that exact queued run and return;
        //    when `target_run_id` is `None` (thread-wide stop/archive/delete), drain EVERY queued
        //    run on `thread_id` AND continue to step 2 to interrupt any actively executing run!
        let removed_queued: Vec<QueuedRunEntry> = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(rid) = target_run_id {
                let idx = guard.queued.iter().position(|entry| {
                    entry.job.thread_id == *thread_id && entry.job.run_id == *rid
                });
                idx.and_then(|i| guard.queued.remove(i))
                    .into_iter()
                    .collect()
            } else {
                let mut drained = Vec::new();
                let mut i = 0;
                while i < guard.queued.len() {
                    if guard.queued[i].job.thread_id == *thread_id {
                        if let Some(entry) = guard.queued.remove(i) {
                            drained.push(entry);
                        }
                    } else {
                        i += 1;
                    }
                }
                drained
            }
        };

        let mut first_queued_run_id = None;
        for entry in removed_queued {
            let run_id = entry.job.run_id.clone();
            if first_queued_run_id.is_none() {
                first_queued_run_id = Some(run_id);
            }
            entry.job.cancel_controller.cancel();
            self.finish_cancelled_queued_run(entry.job, "user-interrupted")
                .await;
        }
        if target_run_id.is_some()
            && let Some(run_id) = first_queued_run_id
        {
            return InterruptedRun::Queued(run_id);
        }

        // 2. Check actively running runs on `thread_id`.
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
            return first_queued_run_id.map_or(InterruptedRun::NotFound, InterruptedRun::Queued);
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

        InterruptedRun::Executing(run_id)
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
            && request.kb_refs.is_empty()
            && request.pre_resolved_skills.is_empty()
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

        let mut resolved_skills = request.pre_resolved_skills;
        let unresolved_refs: Vec<SkillRef> = request
            .skill_refs
            .iter()
            .filter(|r| !resolved_skills.iter().any(|pre| pre.id == r.id))
            .cloned()
            .collect();
        if !unresolved_refs.is_empty()
            && let Some(skills_mgr) = self.skills_manager()
        {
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
            let mut from_mgr = skills_mgr
                .resolve_for_turn(
                    &unresolved_refs,
                    thread.as_ref().map(|t| &t.project_id),
                    project_root.as_deref(),
                )
                .map_err(|err| SchedulerError::InvalidRequest(err.to_string()))?;
            resolved_skills.append(&mut from_mgr);
        }
        let text = crate::kb::prompt::turn_body(&request.prompt, &request.kb_refs);
        let effective_prompt = format_turn_prompt_with_skills(text, &resolved_skills);

        let mut refs = self
            .bind_kb_refs(&request.thread_id, &request.prompt, &request.kb_refs)
            .await?;
        let mut staged = None;
        let effective_prompt = if refs.is_empty() {
            effective_prompt
        } else {
            let manager = self.kb_manager().ok_or_else(|| {
                SchedulerError::InvalidRequest("知识库已不可用，请重新选择。".into())
            })?;
            let (entries, hints) =
                crate::kb::prompt::prepare_bound_context(&manager, &request.thread_id, &mut refs)
                    .await
                    .map_err(|e| {
                        SchedulerError::InvalidRequest(
                            e.to_rpc_error(pigcode_protocol::DeviceRole::Mobile).message,
                        )
                    })?;
            staged = Some(
                manager
                    .stage_references(&request.thread_id, &run_id, &refs)
                    .ok_or_else(|| {
                        SchedulerError::InvalidRequest(
                            "原运行已不可用，请保留引用并重新发送。".into(),
                        )
                    })?,
            );
            format_turn_prompt_with_kb_manifest(&effective_prompt, &entries, &hints)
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

        if let Some(guard) = staged {
            guard.accept();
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

    /// Schedules a native asynchronous context compaction turn on `request.thread_id` (aligned with
    /// Orca's native command-turn compaction architecture across Claude, Codex, OpenCode ACP, and
    /// Antigravity ACP).
    ///
    /// Never synthesizes local truncated handoff summaries or kills the native session; wakes/resumes
    /// the thread's real native session, validates `compaction_support` (including rejecting focus
    /// instructions on agents where `supports_instructions == false`), and runs compaction as a
    /// cancellable background [`RunId`] (`run_compact_<uuid>`) without creating a fake user message
    /// bubble or Git checkpoints.
    pub async fn compact_thread(
        &self,
        request: CompactThreadRequest,
    ) -> Result<ThreadCompactResult, SchedulerError> {
        let (result, _run_id) = self.compact_thread_run(request).await?;
        Ok(result)
    }

    /// Same as [`Self::compact_thread`], also returning the spawned compaction [`RunId`] (when one
    /// was scheduled) so callers/tests can deterministically [`Self::wait_for_run`] on it.
    pub async fn compact_thread_run(
        &self,
        request: CompactThreadRequest,
    ) -> Result<(ThreadCompactResult, Option<RunId>), SchedulerError> {
        let thread = self
            .inner
            .storage
            .get_thread(request.thread_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ThreadNotFound(request.thread_id.clone()))?;
        if thread.is_archived() {
            return Err(SchedulerError::Storage(StorageError::Conflict {
                entity: "thread",
                message: "会话已归档，无法继续运行".to_owned(),
            }));
        }
        let owning_project = self
            .inner
            .storage
            .get_project(thread.project_id.clone())
            .await?
            .ok_or_else(|| SchedulerError::ProjectNotFound(thread.project_id.0.clone()))?;
        if owning_project.archived_at.is_some() {
            return Err(SchedulerError::Storage(StorageError::Conflict {
                entity: "project",
                message: "所属项目已归档，无法继续运行".to_owned(),
            }));
        }

        if let Some(active_run_id) = self.busy_run_for_thread(&thread.id) {
            return Err(SchedulerError::ThreadBusy {
                thread_id: thread.id,
                active_run_id,
            });
        }

        let focus = request
            .instructions
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        // Inspect existing non-stopped native sessions on this thread so we target the exact
        // resumable session when the caller did not explicitly override `(agent_id, instance_id)`.
        let all_sessions = self
            .inner
            .storage
            .list_agent_sessions(thread.id.clone())
            .await?;
        let active_native_session = all_sessions
            .iter()
            .rev()
            .find(|s| {
                s.status == AgentSessionStatus::Active
                    && s.native_session_id
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty())
            })
            .or_else(|| {
                all_sessions.iter().rev().find(|s| {
                    s.status != AgentSessionStatus::Stopped
                        && s.native_session_id
                            .as_deref()
                            .is_some_and(|id| !id.trim().is_empty())
                })
            })
            .cloned();

        let agent_id = request
            .agent_id
            .or_else(|| active_native_session.as_ref().map(|s| s.agent_id.clone()))
            .or_else(|| thread.last_agent_id.clone())
            .unwrap_or_else(|| thread.default_agent_id.clone());
        let instance_id = request.instance_id.or_else(|| {
            active_native_session
                .as_ref()
                .filter(|s| s.agent_id == agent_id)
                .and_then(|s| s.instance_id.clone())
                .or_else(|| {
                    if agent_id == thread.default_agent_id {
                        thread.default_instance_id.clone()
                    } else {
                        thread.last_instance_id.clone()
                    }
                })
        });

        let adapter =
            self.inner
                .registry
                .get(&agent_id)
                .ok_or_else(|| SchedulerError::AdapterNotFound {
                    agent_id: agent_id.clone(),
                })?;

        let mut launch_config = request.launch_config.unwrap_or_default();
        if launch_config.instance_id.is_none() {
            launch_config.instance_id = instance_id.clone();
        }

        // Validate adapter compaction capability & focus-instructions gate BEFORE scheduling.
        let support = adapter.compaction_support(&launch_config);
        if !support.supported {
            return Err(SchedulerError::InvalidRequest(
                "当前 Agent 暂不支持原生上下文压缩".to_owned(),
            ));
        }
        if focus.is_some() && !support.supports_instructions {
            return Err(SchedulerError::InvalidRequest(
                "当前 Agent 的原生 /compact 不支持附带保留重点，请直接执行 /compact".to_owned(),
            ));
        }

        // Require an existing resumable native session ID; never open a blank session just to compact.
        let resumable_session = self
            .inner
            .storage
            .find_resumable_agent_session(thread.id.clone(), agent_id.clone(), instance_id.clone())
            .await?
            .filter(|s| {
                s.native_session_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty())
            })
            .or_else(|| {
                active_native_session
                    .filter(|s| s.agent_id == agent_id && s.instance_id == instance_id)
            });

        let Some(session_record) = resumable_session else {
            return Ok((
                ThreadCompactResult {
                    compacted: false,
                    mode: "noop".to_owned(),
                    summary_tokens: None,
                    message: "当前会话尚未建立可压缩的原生上下文，请先发送至少一轮消息。"
                        .to_owned(),
                },
                None,
            ));
        };

        let policy = ExecutionPolicySnapshot {
            permission_mode: thread.permission_mode,
            plan_mode: thread.plan_mode,
            model_id: request.model_id.or_else(|| thread.last_model_id.clone()),
            effort: None,
            enforce_host_approval_hooks: request.enforce_host_approval_hooks
                || request.approval_policy.is_some(),
        };
        if let Some(ref flag) = request.live_plan_mode {
            flag.store(policy.plan_mode, std::sync::atomic::Ordering::Release);
        }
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
        let prior_context_tokens = self
            .inner
            .storage
            .get_thread_context_usage(thread.id.clone())
            .await
            .ok()
            .flatten()
            .map(|u| u.context_used_tokens)
            .filter(|&v| v > 0);

        let run_id = request
            .run_id
            .unwrap_or_else(|| RunId(format!("run_compact_{}", Uuid::new_v4())));
        let reservation = self.reserve_admission(&thread.id, &run_id, false)?;
        let initial_status = if reservation.reserved_as_running {
            RunStatus::Running
        } else {
            RunStatus::Queued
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

        let attribution = ItemAttribution {
            agent_id: Some(agent_id.clone()),
            instance_id: instance_id.clone(),
            agent_session_id: Some(session_record.id.clone()),
        };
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

        let (cancel_controller, cancel) = if let Some(ctrl) = request.cancel_controller {
            let sig = ctrl.signal();
            (ctrl, sig)
        } else {
            CancelSignal::channel()
        };
        let command_text = format_compact_command_text(focus.as_deref());
        let job = PreparedRunJob {
            run_id: run_id.clone(),
            thread_id: thread.id.clone(),
            project_id: thread.project_id.clone(),
            project_root,
            agent_id,
            instance_id,
            adapter,
            initial_agent_session_id: session_record.id,
            mode: PreparedRunMode::Compact {
                instructions: focus.clone(),
                prior_context_tokens,
            },
            prompt: command_text,
            attachments: Vec::new(),
            skill_refs: Vec::new(),
            kb_refs: Vec::new(),
            resolved_skills: Vec::new(),
            policy,
            plan_mode_explicit: false,
            launch_config,
            workspace_path,
            enable_checkpoints: false,
            mcp_endpoint_override: request.mcp_endpoint_override,
            fresh_session_prefix: None,
            approval_policy: request.approval_policy,
            compiled_mcp_rewriter: request.compiled_mcp_rewriter,
            live_plan_mode: request.live_plan_mode,
            handoff_depth: self
                .inner
                .storage
                .compute_thread_delegation_depth(thread.id.clone())
                .await
                .unwrap_or(0),
            is_delegated_child: false,
            root_run_id: None,
            cancel,
            cancel_controller,
            was_queued: initial_status == RunStatus::Queued,
        };

        let _actual_status = self.commit_admission(reservation, job).await?;

        let message = if let Some(ref focus_text) = focus {
            format!("正在按「{focus_text}」调用原生压缩整理上下文…")
        } else {
            "正在调用原生压缩整理上下文…".to_owned()
        };
        Ok((
            ThreadCompactResult {
                compacted: true,
                mode: "native".to_owned(),
                summary_tokens: None,
                message,
            },
            Some(run_id),
        ))
    }

    pub(crate) fn busy_run_for_thread(&self, thread_id: &ThreadId) -> Option<RunId> {
        let guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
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
            })
    }

    /// Returns `true` if the specific `run_id` is currently reserved, queued, or actively running
    /// in this scheduler (including runs paused on an interactive approval waiter).
    pub(crate) fn is_run_active_or_queued(&self, run_id: &RunId) -> bool {
        let guard = self
            .inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.running_runs.contains_key(run_id)
            || guard.busy_threads.values().any(|rid| rid == run_id)
            || guard.reserved_threads.values().any(|rid| rid == run_id)
            || guard.queued.iter().any(|q| q.job.run_id == *run_id)
            || guard
                .completions
                .get(run_id)
                .is_some_and(|tx| tx.borrow().is_none())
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

    fn is_shutting_down(&self) -> bool {
        self.inner
            .pool
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .shutting_down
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

        // 5. Terminate any lingering tracked Agent child process trees and revoke cached leases.
        {
            let mut leases = self
                .inner
                .user_mcp_leases
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            leases.1.clear();
        }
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

        if let Some(worktree_id) = &thread.worktree_id {
            let Some(wt) = self.inner.storage.get_worktree(worktree_id.clone()).await? else {
                return Err(SchedulerError::InvalidRequest(format!(
                    "thread worktree `{}` no longer exists; refusing fallback to project root",
                    worktree_id.0
                )));
            };
            if wt.status != pigcode_protocol::WorktreeStatus::Active {
                return Err(SchedulerError::InvalidRequest(format!(
                    "thread worktree `{}` is not active; refusing fallback to project root",
                    worktree_id.0
                )));
            }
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
        is_delegated_child: bool,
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
        let pool_limit = if is_delegated_child {
            self.inner.config.max_delegated_concurrent_runs
        } else {
            self.inner.config.max_concurrent_runs
        };
        let total_running = guard.running_count_for(is_delegated_child);
        let can_run_now =
            total_running < pool_limit && !thread_currently_running && !thread_has_queued;

        if can_run_now {
            if is_delegated_child {
                guard.reserved_delegated_running += 1;
            } else {
                guard.reserved_running += 1;
            }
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
            is_delegated_child,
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
                if reservation.is_delegated_child {
                    guard.reserved_delegated_running =
                        guard.reserved_delegated_running.saturating_sub(1);
                } else {
                    guard.reserved_running = guard.reserved_running.saturating_sub(1);
                }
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
                let pool_limit = if job.is_delegated_child {
                    self.inner.config.max_delegated_concurrent_runs
                } else {
                    self.inner.config.max_concurrent_runs
                };
                let total_running = guard.running_count_for(job.is_delegated_child);
                let thread_free = !guard.busy_threads.contains_key(&job.thread_id)
                    && !guard.reserved_threads.contains_key(&job.thread_id)
                    && !guard
                        .queued
                        .iter()
                        .any(|q| q.job.thread_id == job.thread_id);
                total_running < pool_limit && thread_free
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
                        is_delegated_child: job.is_delegated_child,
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
            loop {
                // Work-conserving scan: find the oldest queued run whose thread is currently idle
                // AND whose concurrency pool (root vs delegated child) has capacity!
                let next_idx = guard.queued.iter().position(|entry| {
                    let thread_idle = !guard.busy_threads.contains_key(&entry.job.thread_id)
                        && !guard.reserved_threads.contains_key(&entry.job.thread_id);
                    if !thread_idle {
                        return false;
                    }
                    let pool_limit = if entry.job.is_delegated_child {
                        self.inner.config.max_delegated_concurrent_runs
                    } else {
                        self.inner.config.max_concurrent_runs
                    };
                    guard.running_count_for(entry.job.is_delegated_child) < pool_limit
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
                            is_delegated_child: entry.job.is_delegated_child,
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
        } else {
            self.emit_cua_turn_ended(&job.thread_id.0);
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

    async fn execute_run(&self, mut job: PreparedRunJob) {
        let run_id = job.run_id.clone();
        let thread_id = job.thread_id.clone();

        // Always update run status to `running` if it was previously queued, refresh inherited
        // `plan_mode` if an earlier turn on the same thread toggled Plan Mode while queued, and
        // synchronize `live_plan_mode` before the turn begins executing.
        if job.was_queued {
            if !job.plan_mode_explicit
                && let Ok(Some(live_thread)) =
                    self.inner.storage.get_thread(thread_id.clone()).await
            {
                job.policy.plan_mode = live_thread.plan_mode;
            }
            if let Err(err) = self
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
        }
        if let Some(ref flag) = job.live_plan_mode {
            flag.store(job.policy.plan_mode, std::sync::atomic::Ordering::Release);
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
        } else {
            self.emit_cua_turn_ended(&thread_id.0);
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

        if let Some(kb) = self.kb_manager() {
            kb.review_run_changes(&job.project_id, &job.workspace_path, &report)
                .await;
        }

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

        let is_compact_run = matches!(job.mode, PreparedRunMode::Compact { .. });
        if is_compact_run
            && current_session
                .native_session_id
                .as_deref()
                .is_none_or(|id| id.trim().is_empty())
        {
            return Err(RunOutcomeError::Failed {
                code: ErrorCode::Conflict,
                message: "当前会话尚未建立可压缩的原生上下文，无法执行 /compact".to_owned(),
            });
        }

        let prompt_with_fallback =
            if !is_compact_run && !job.adapter.handles_images() && !job.attachments.is_empty() {
                format_prompt_with_attachment_fallback(&job.prompt, &job.attachments)
            } else {
                job.prompt.clone()
            };
        let prompt_with_skills =
            format_turn_prompt_with_skills(&prompt_with_fallback, &job.resolved_skills);
        // Keep file identity guards alive for the entire adapter request, including
        // handoffs and mid-turn steering. Explicit references must fail closed.
        let _kb_guard;
        let base_prompt = if !is_compact_run && let Some(kb_mgr) = self.kb_manager() {
            let mut refs = job.kb_refs.clone();
            match crate::kb::prompt::prepare_bound_context(&kb_mgr, &job.thread_id, &mut refs).await
            {
                Ok((entries, hints)) => {
                    _kb_guard = kb_mgr.hold_references(&job.thread_id, &job.run_id, &refs);
                    format_turn_prompt_with_kb_manifest(&prompt_with_skills, &entries, &hints)
                }
                Err(err) if !refs.is_empty() => {
                    let error = err.to_rpc_error(pigcode_protocol::DeviceRole::Mobile);
                    return Err(RunOutcomeError::Failed {
                        code: error.code,
                        message: error.message,
                    });
                }
                Err(err) => {
                    warn!(run_id = %job.run_id.0,error = %err,"failed building optional KB manifest");
                    prompt_with_skills
                }
            }
        } else if !job.kb_refs.is_empty() {
            return Err(RunOutcomeError::Failed {
                code: ErrorCode::Conflict,
                message: "知识库已不可用，请重新选择。".into(),
            });
        } else {
            prompt_with_skills
        };
        let mut effective_prompt = base_prompt.clone();

        // When starting a brand-new native session (`native_session_id` absent or empty) on a
        // thread that already has a pending compacted handoff or prior timeline items (e.g. after
        // Rewind, Fork, or mid-thread Agent switch), inject the clean context automatically so
        // every Agent adapter seamlessly inherits the exact truncated conversation state.
        let has_native_session = current_session
            .native_session_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty());
        if !is_compact_run && !has_native_session {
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
            effective_prompt =
                prepend_fresh_session_prefix(job.fresh_session_prefix.as_deref(), effective_prompt);
        }
        let mcp_endpoint = if let Some(ep) = job.mcp_endpoint_override.clone() {
            Some(ep)
        } else if let Some(bridge) = self.mcp_bridge() {
            // Re-verify the thread was not archived while this run was queued/starting so we never
            // re-insert a fresh MCP lease into `user_mcp_leases` after archive revocation.
            let is_archived_or_missing = self
                .inner
                .storage
                .get_thread(job.thread_id.clone())
                .await
                .map(|opt| opt.is_none_or(|t| t.is_archived()))
                .unwrap_or(false);
            if is_archived_or_missing {
                return Err(RunOutcomeError::Interrupted("会话已归档".to_owned()));
            }
            Some(self.resolve_or_issue_user_mcp_endpoint(&bridge, job))
        } else {
            let guard = self
                .inner
                .mcp_endpoint
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };

        let (mut compiled_mcp, mcp_fingerprint) = if let Some(mgr) = self.mcp_manager() {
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
        if let Some(ref rewriter) = job.compiled_mcp_rewriter {
            compiled_mcp = rewriter.rewrite(compiled_mcp);
        }

        // Bind each enabled UI surface to a thread-stable subroute URL whose active run context is
        // switched per turn via an RAII turn guard. Keeping the URL stable preserves persistent
        // Claude/Codex/ACP subprocess reuse across turns while closing the route between runs.
        let bridge = self
            .inner
            .mcp_bridge
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let mut _surface_guards = Vec::new();
        for server in &mut compiled_mcp {
            let prefix = match server.id.as_str() {
                crate::computer_use::BUILTIN_BROWSER_USE_MCP_ID => {
                    crate::computer_use::BROWSER_USE_SUBROUTE_PREFIX
                }
                crate::computer_use::BUILTIN_COMPUTER_USE_MCP_ID => {
                    crate::computer_use::COMPUTER_USE_SUBROUTE_PREFIX
                }
                _ => continue,
            };
            let bridge = bridge.as_ref().ok_or_else(|| RunOutcomeError::Failed {
                code: ErrorCode::InternalError,
                message: format!("{} 缺少宿主运行上下文", server.id),
            })?;
            let hb_tx = stall_tx.clone();
            let guard = bridge
                .activate_thread_subroute(
                    ToolCallContext {
                        host_id: self.inner.config.host_id.clone(),
                        thread_id: job.thread_id.clone(),
                        run_id: job.run_id.clone(),
                        bot_id: None,
                        initiator_kind: "agent".into(),
                        root_run_id: job.root_run_id.clone(),
                        handoff_depth: job.handoff_depth,
                        permission_mode: Some(job.policy.permission_mode),
                        plan_mode: job.policy.plan_mode,
                        workspace_path: Some(job.workspace_path.clone()),
                        cancel: job.cancel.clone(),
                        activity_heartbeat: Some(Arc::new(move || {
                            hb_tx.send_modify(|state| {
                                state.activity_seq = state.activity_seq.wrapping_add(1);
                            });
                        })),
                    },
                    prefix,
                )
                .map_err(|err| RunOutcomeError::Failed {
                    code: ErrorCode::InternalError,
                    message: err.to_string(),
                })?;
            server.transport = crate::capabilities::CompiledMcpTransport::Http {
                url: guard.endpoint().url.clone(),
                headers: Default::default(),
            };
            _surface_guards.push(guard);
        }

        // Bind cross-agent delegation tools + agent-specific orchestration instructions.
        // Policy-governed runs (e.g. Bot runs enforcing `BotRunApprovalPolicy`, folder exclusions,
        // `BotToolRelay`, and ESTOP) MUST NOT mount delegation tools so Bots cannot spawn
        // ungoverned child runs outside their security boundary.
        let mut effective_launch_config = job.launch_config.clone();
        let mut delegation_dynamic_binding: Option<(Arc<DelegationService>, ToolCallContext)> =
            None;
        if job.approval_policy.is_none()
            && let Some(delegation) = self.delegation_service()
        {
            let can_delegate = job.handoff_depth < delegation.max_depth();
            let make_delegation_ctx = || {
                let hb_tx = stall_tx.clone();
                ToolCallContext {
                    host_id: self.inner.config.host_id.clone(),
                    thread_id: job.thread_id.clone(),
                    run_id: job.run_id.clone(),
                    bot_id: None,
                    initiator_kind: "agent".into(),
                    root_run_id: job.root_run_id.clone(),
                    handoff_depth: job.handoff_depth,
                    permission_mode: Some(job.policy.permission_mode),
                    plan_mode: job.policy.plan_mode,
                    workspace_path: Some(job.workspace_path.clone()),
                    cancel: job.cancel.clone(),
                    activity_heartbeat: Some(Arc::new(move || {
                        hb_tx.send_modify(|state| {
                            state.activity_seq = state.activity_seq.wrapping_add(1);
                        });
                    })),
                }
            };

            let live_dir = if can_delegate {
                delegation
                    .directory_for_project(Some(&job.project_id.0))
                    .await
            } else {
                None
            };

            if job.agent_id == "codex" {
                // Expose the cross-agent orchestration tools to Codex as native top-level
                // `dynamicTools` (`type: "function"`) so they bypass Code Mode, tool search, and
                // `type: "namespace"` MCP wrappers across both official OpenAI & proxy gateways.
                effective_launch_config.codex_dynamic_tools =
                    build_codex_dynamic_tool_specs(can_delegate);
                effective_launch_config.codex_additional_context =
                    codex_orchestration_context_entries_with_directory(
                        can_delegate,
                        live_dir.as_deref(),
                    );
                delegation_dynamic_binding = Some((delegation, make_delegation_ctx()));
            } else {
                if let Some(bridge_ref) = bridge.as_ref()
                    && let Ok(all_guard) = bridge_ref
                        .activate_thread_subroute(make_delegation_ctx(), DELEGATION_SUBROUTE_ALL)
                {
                    compiled_mcp.push(crate::capabilities::CompiledMcpServer {
                        id: super::delegation::ORCHESTRATOR_MCP_SERVER_ID.to_owned(),
                        name: ORCHESTRATOR_MCP_SERVER_NAME.to_owned(),
                        transport: crate::capabilities::CompiledMcpTransport::Http {
                            url: all_guard.endpoint().url.clone(),
                            headers: Default::default(),
                        },
                    });
                    _surface_guards.push(all_guard);
                }
                if job.agent_id == "claude" {
                    effective_launch_config.append_system_prompt =
                        Some(claude_orchestration_system_prompt_with_directory(
                            can_delegate,
                            live_dir.as_deref(),
                        ));
                }
                // ACP agents receive orchestration instructions directly through the mounted
                // `pigcode-orchestrator` MCP server's `initialize.result.instructions` and tool
                // descriptions without mutating the user's raw prompt text.
            }
        }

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

        let mut fp_parts = Vec::with_capacity(7);
        fp_parts.push(mcp_fingerprint);
        // Include rewritten compiled MCP URLs (e.g. per-run `BotToolRelay` grant tokens),
        // the active `mcp_endpoint` URL (per-run `/s/<session_token>`), `enforce_host_approval_hooks`,
        // and stripped env keys so persistent CLI sessions (especially Codex `app-server`) ALWAYS
        // hot-restart when a Bot's security posture or single-run relay lease changes.
        if !compiled_mcp.is_empty() || job.compiled_mcp_rewriter.is_some() {
            let rewritten_fp = compute_rewritten_mcp_fingerprint(&compiled_mcp);
            fp_parts.push(format!("mcp_eff:{rewritten_fp}"));
        }
        if let Some(ref ep) = mcp_endpoint {
            fp_parts.push(format!("bridge:{}", ep.url));
        }
        if job.policy.enforce_host_approval_hooks {
            fp_parts.push("hooks:1".to_owned());
        }
        if !job.launch_config.env_remove.is_empty() {
            let mut removed = job.launch_config.env_remove.clone();
            removed.sort();
            removed.dedup();
            fp_parts.push(format!("env_rm:{}", removed.join(",")));
        }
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
        // A fresh native session can retry the same run. Clients deduplicate by
        // (run_id, revision), so the counter must survive replacement of the sink.
        let delta_revision = Arc::new(AtomicU64::new(0));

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
                launch_config: effective_launch_config.clone(),
                mcp_endpoint: mcp_endpoint.clone(),
                compiled_mcp: compiled_mcp.clone(),
                claude_settings_json: claude_settings_json.clone(),
                capabilities_fingerprint: capabilities_fingerprint.clone(),
            };

            type TurnAttemptResult = Result<
                (
                    String,
                    TurnOutcome,
                    Option<String>,
                    Option<u64>,
                    Option<ThreadContextUsage>,
                ),
                (Option<String>, AgentError),
            >;
            let mut active_sink: Option<Arc<SchedulerEventSink>> = None;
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

                    let base_interactions: Arc<dyn AgentInteractionHandler> =
                        self.inner.approvals.for_run_with_policy(
                            job.thread_id.clone(),
                            job.run_id.clone(),
                            attribution.clone(),
                            job.cancel.clone(),
                            Some(Arc::clone(interaction_hook)),
                            job.approval_policy.clone(),
                        );
                    let interactions: Arc<dyn AgentInteractionHandler> =
                        if delegation_dynamic_binding.is_some()
                            || !effective_launch_config.disallowed_tools.is_empty()
                        {
                            Arc::new(DelegationInteractionHandler {
                                inner: base_interactions,
                                delegation_binding: delegation_dynamic_binding.clone(),
                                disallowed_tools: effective_launch_config.disallowed_tools.clone(),
                            })
                        } else {
                            base_interactions
                        };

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
                        delta_revision: Arc::clone(&delta_revision),
                        emitted_assistant_message: Mutex::new(false),
                        observed_model_id: Mutex::new(None),
                        compacted_context_used: Mutex::new(None),
                        policy_model_id: job.policy.model_id.clone(),
                        prior_context_usage: prior_context_usage.clone(),
                        dispatched_inbound_event_id: Mutex::new(None),
                        had_tool_execution: std::sync::atomic::AtomicBool::new(false),
                        live_plan_mode: job.live_plan_mode.clone(),
                    });
                    active_sink = Some(Arc::clone(&sink));

                    match &job.mode {
                        PreparedRunMode::Compact {
                            instructions,
                            prior_context_tokens,
                        } => {
                            let compact_req = CompactTurnRequest {
                                session_id: handle.session_id.clone(),
                                host_session_id: current_session.id.clone(),
                                native_session_id: current_session.native_session_id.clone(),
                                thread_id: job.thread_id.clone(),
                                run_id: job.run_id.clone(),
                                cwd: job.workspace_path.clone(),
                                instructions: instructions.clone(),
                                prior_context_tokens: *prior_context_tokens,
                                policy: job.policy.clone(),
                                mcp_endpoint: mcp_endpoint.clone(),
                                compiled_mcp: compiled_mcp.clone(),
                                claude_settings_json: claude_settings_json.clone(),
                                capabilities_fingerprint: capabilities_fingerprint.clone(),
                                cancel: job.cancel.clone(),
                                interactions,
                            };

                            match job.adapter.compact_turn(compact_req, sink.clone()).await {
                                Ok(outcome) => Ok((
                                    handle.session_id,
                                    outcome,
                                    sink.observed_model_id(),
                                    sink.compacted_context_used(),
                                    prior_context_usage,
                                )),
                                Err(err) => Err((Some(handle.session_id), err)),
                            }
                        }
                        PreparedRunMode::Prompt => {
                            let send_req = SendTurnRequest {
                                session_id: handle.session_id.clone(),
                                host_session_id: current_session.id.clone(),
                                native_session_id: current_session.native_session_id.clone(),
                                thread_id: job.thread_id.clone(),
                                run_id: job.run_id.clone(),
                                cwd: job.workspace_path.clone(),
                                prompt: effective_prompt.clone(),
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

                            if job.cancel.is_cancelled() || self.is_shutting_down() {
                                let reason = if self.is_shutting_down() {
                                    "host-shutdown".to_owned()
                                } else {
                                    "run interrupted".to_owned()
                                };
                                Err((Some(handle.session_id), AgentError::Interrupted { reason }))
                            } else {
                                // Round-8 P1-1: durable at-most-once commit point for non-idempotent
                                // external CLI Agents sits strictly AFTER pre-send cancel/shutdown
                                // checks and immediately BEFORE `adapter.send(...)`, failing closed
                                // on storage error so a crash inside `adapter.send` (even before the
                                // first progress event) never re-dispatches the same inbound twice.
                                let dispatch_stamp_result = if job.mcp_endpoint_override.is_some() {
                                    self.inner
                                        .storage
                                        .mark_bot_connector_inbound_dispatched(&job.run_id)
                                        .await
                                } else {
                                    Ok(None)
                                };
                                match dispatch_stamp_result {
                                    Err(err) => {
                                        warn!(
                                            run_id = %job.run_id.0,
                                            error = %err,
                                            "failed to stamp bot connector inbound dispatched_at; refusing adapter dispatch"
                                        );
                                        Err((
                                            Some(handle.session_id),
                                            AgentError::Internal {
                                                message: format!(
                                                    "failed to persist connector inbound dispatch state: {err}"
                                                ),
                                            },
                                        ))
                                    }
                                    Ok(stamped_event_id) => {
                                        if let Some(eid) = stamped_event_id {
                                            sink.set_dispatched_inbound_event(eid);
                                        }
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
                                                    self.broadcast_event(HostEvent::ThreadEvent {
                                                        event,
                                                    });
                                                }
                                                Ok((
                                                    handle.session_id,
                                                    outcome,
                                                    sink.observed_model_id(),
                                                    sink.compacted_context_used(),
                                                    prior_context_usage,
                                                ))
                                            }
                                            Err(err) => Err((Some(handle.session_id), err)),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Err(err) => Err((None, err)),
            };

            match turn_result {
                Ok((
                    adapter_session_id,
                    outcome,
                    observed_model_id,
                    compacted_context_used,
                    prior_context_usage,
                )) => {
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
                    let prompt_cache_expires_at_ms = outcome
                        .usage
                        .as_ref()
                        .and_then(|u| u.prompt_cache_expires_at_ms);
                    if is_compact_run {
                        // Persist the post-compaction context size (real post_tokens or 0 when
                        // stale usage was cleared) as a zero-spend `run_usage` row so thread
                        // reloads/switches never revert to pre-compaction context occupancy.
                        if let Some(new_ctx_used) = compacted_context_used {
                            let effective_instance_id = job
                                .instance_id
                                .clone()
                                .unwrap_or_else(|| job.agent_id.clone());
                            let effective_model_id = observed_model_id
                                .or_else(|| job.policy.model_id.clone())
                                .or_else(|| {
                                    prior_context_usage
                                        .as_ref()
                                        .and_then(|p| p.model_id.clone())
                                });
                            let effective_context_window = prior_context_usage
                                .as_ref()
                                .and_then(|p| p.context_window)
                                .or_else(|| {
                                    let cands: Vec<&str> =
                                        effective_model_id.as_deref().into_iter().collect();
                                    let extra_dir = job
                                        .launch_config
                                        .env
                                        .get("CODEX_HOME")
                                        .or_else(|| {
                                            job.launch_config.env.get("OPENCODE_CONFIG_DIR")
                                        })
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
                                    input_tokens: 0,
                                    output_tokens: 0,
                                    cached_input_tokens: 0,
                                    cache_creation_tokens: 0,
                                    reasoning_tokens: 0,
                                    context_used_tokens: Some(new_ctx_used),
                                    context_window: effective_context_window,
                                    last_input_tokens: Some(new_ctx_used),
                                    last_cache_read_tokens: Some(0),
                                    last_cache_creation_tokens: Some(0),
                                    last_output_tokens: Some(0),
                                    last_reasoning_tokens: Some(0),
                                    cost_usd: None,
                                    created_at_ms: Utc::now().timestamp_millis(),
                                })
                                .await
                            {
                                warn!(
                                    run_id = %job.run_id.0,
                                    error = %err,
                                    "failed to persist post-compaction context usage row"
                                );
                            }
                        }
                    } else if let Some(usage) = outcome.usage
                        && usage.has_data()
                    {
                        if let Some(usage_model) = usage
                            .model_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|m| !m.is_empty())
                            && observed_model_id.as_deref() != Some(usage_model)
                        {
                            match self
                                .inner
                                .storage
                                .update_thread(
                                    job.thread_id.clone(),
                                    ThreadPatch {
                                        last_model_id: Some(Some(usage_model.to_owned())),
                                        observed_model_id: Some(Some(usage_model.to_owned())),
                                        observed_model_run_id: Some(Some(job.run_id.clone())),
                                        ..ThreadPatch::default()
                                    },
                                )
                                .await
                            {
                                Ok(updated) => {
                                    self.broadcast_event(HostEvent::ThreadChanged {
                                        thread: updated
                                            .into_summary(self.inner.config.host_id.clone()),
                                    });
                                }
                                Err(err) => {
                                    debug!(
                                        thread_id = %job.thread_id.0,
                                        error = %err,
                                        "best-effort observed_model_id update from TurnOutcome.usage failed"
                                    );
                                }
                            }
                        }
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
                    if let Ok(Some(mut usage)) = self
                        .inner
                        .storage
                        .get_thread_context_usage(job.thread_id.clone())
                        .await
                    {
                        if !is_compact_run && job.agent_id == "claude" {
                            usage.prompt_cache_expires_at_ms = prompt_cache_expires_at_ms;
                        }
                        if self
                            .inner
                            .events_tx
                            .send(HostEvent::ThreadContextUsageUpdated {
                                thread_id: job.thread_id.clone(),
                                usage,
                            })
                            .is_err()
                        {
                            debug!("no subscribers for final thread context usage");
                        }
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
                    if let Some(event_id) = active_sink
                        .as_ref()
                        .and_then(|s| s.take_dispatched_inbound_event())
                        && let Err(err) = self
                            .inner
                            .storage
                            .confirm_bot_connector_inbound_progress(&event_id)
                            .await
                    {
                        warn!(
                            run_id = %job.run_id.0,
                            error = %err,
                            "failed to confirm connector inbound progress after turn completion"
                        );
                    }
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
                        // On graceful Host shutdown before any confirmed progress event, keep
                        // `detail_status = 'dispatching'` + `replay_prompt` intact so startup
                        // recovery surfaces a `NeedsYou` manual-review item (zero blind duplicate
                        // execution AND zero silent loss). On explicit user cancellation, clear it.
                        if !self.is_shutting_down()
                            && let Some(event_id) = active_sink
                                .as_ref()
                                .and_then(|s| s.take_dispatched_inbound_event())
                            && let Err(clear_err) = self
                                .inner
                                .storage
                                .confirm_bot_connector_inbound_progress(&event_id)
                                .await
                        {
                            warn!(
                                run_id = %job.run_id.0,
                                error = %clear_err,
                                "failed to clear connector inbound dispatching state after cancel"
                            );
                        }
                        let reason = if self.is_shutting_down() {
                            "host-shutdown".to_owned()
                        } else {
                            match err {
                                AgentError::Interrupted { reason } => reason,
                                _ => "run interrupted".to_owned(),
                            }
                        };
                        return Err(RunOutcomeError::Interrupted(reason));
                    }

                    // Single-retry rule-based 16k-token handoff on `is_session_not_found` OR
                    // unrecoverable poisoned/context-overflow native CLI sessions.
                    // Never handoff-retry a compaction turn into an empty fresh session, never
                    // handoff-retry an already-fresh session (`native_session_id.is_none()`), and
                    // never auto-replay a turn that already executed side-effecting tools.
                    let session_missing = job.adapter.is_session_not_found(&err);
                    let session_poisoned = !session_missing
                        && current_session.native_session_id.is_some()
                        && is_poisoned_session_error(&err);
                    let attempt_ran_tools =
                        active_sink.as_ref().is_some_and(|s| s.had_tool_execution());
                    if session_poisoned && attempt_ran_tools {
                        // Retire the poisoned native session for future turns, but fail this
                        // turn cleanly without replaying already-executed tool side effects.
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
                                "failed to mark mid-turn poisoned native session as stopped"
                            );
                        }
                    }
                    if !is_compact_run
                        && (session_missing || (session_poisoned && !attempt_ran_tools))
                        && *handoff_retries < MAX_SESSION_NOT_FOUND_RETRIES
                    {
                        if let Some(event_id) = active_sink
                            .as_ref()
                            .and_then(|s| s.take_dispatched_inbound_event())
                            && let Err(revert_err) = self
                                .inner
                                .storage
                                .revert_bot_connector_inbound_dispatched(&event_id)
                                .await
                        {
                            warn!(
                                run_id = %job.run_id.0,
                                error = %revert_err,
                                "failed to revert connector inbound dispatched_at before session handoff"
                            );
                        }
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
                                "failed to mark retired native session as stopped"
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

                        effective_prompt = prepend_fresh_session_prefix(
                            job.fresh_session_prefix.as_deref(),
                            prepared.effective_prompt,
                        );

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

                        let notice_message = if session_poisoned {
                            format!(
                                "原原生会话上下文超限或状态损坏，已自动退役旧会话并携带 {} 条关键历史记录开启新会话重试。",
                                prepared.bundle.selected_item_ids.len()
                            )
                        } else {
                            format!(
                                "Previous native session was not found; retrying once in a fresh session with {} verbatim timeline item(s).",
                                prepared.bundle.selected_item_ids.len()
                            )
                        };
                        if let Ok(notice_event) = self
                            .inner
                            .storage
                            .append_event(
                                NewThreadEvent::new(
                                    job.thread_id.clone(),
                                    Some(job.run_id.clone()),
                                    ThreadEventPayload::Notice {
                                        key: Some(SESSION_HANDOFF_NOTICE_KEY.to_owned()),
                                        message: notice_message,
                                        level: Some(NoticeLevel::Info),
                                    },
                                )
                                .with_attribution(
                                    ItemAttribution {
                                        agent_id: Some(job.agent_id.clone()),
                                        instance_id: job.instance_id.clone(),
                                        agent_session_id: Some(current_session.id.clone()),
                                    },
                                ),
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

                    if let Some(event_id) = active_sink
                        .as_ref()
                        .and_then(|s| s.take_dispatched_inbound_event())
                        && let Err(clear_err) = self
                            .inner
                            .storage
                            .confirm_bot_connector_inbound_progress(&event_id)
                            .await
                    {
                        warn!(
                            run_id = %job.run_id.0,
                            error = %clear_err,
                            "failed to clear connector inbound dispatching state after failure"
                        );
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
                        let message = format_run_stalled_notice(stall_timeout);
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
        const MAX_RETAINED_COMPLETED_RUNS: usize = 256;
        let sender = {
            let mut guard = self
                .inner
                .pool
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tx = guard.completions.get(run_id).cloned();
            if tx.is_some() {
                guard.completed_completion_order.push_back(run_id.clone());
                while guard.completed_completion_order.len() > MAX_RETAINED_COMPLETED_RUNS {
                    if let Some(evicted) = guard.completed_completion_order.pop_front()
                        && !guard.running_runs.contains_key(&evicted)
                    {
                        guard.completions.remove(&evicted);
                    }
                }
            }
            tx
        };
        if let Some(tx) = sender {
            let _ = tx.send_replace(Some(report));
        }
    }

    pub(crate) async fn emit_thread_changed(&self, thread_id: &ThreadId) {
        if self
            .inner
            .storage
            .is_bot_channel_thread(thread_id)
            .await
            .unwrap_or(false)
        {
            return;
        }
        if let Ok(Some(summary)) = self
            .inner
            .storage
            .get_thread_summary(thread_id.clone(), self.inner.config.host_id.clone())
            .await
        {
            self.broadcast_event(HostEvent::ThreadChanged { thread: summary });
        }
    }

    pub(crate) fn broadcast_event(&self, event: HostEvent) {
        if let HostEvent::ThreadEvent { event: ref te } = event
            && matches!(
                te.payload,
                ThreadEventPayload::RunCompleted { .. }
                    | ThreadEventPayload::RunFailed { .. }
                    | ThreadEventPayload::RunInterrupted { .. }
            )
        {
            self.emit_cua_turn_ended(&te.thread_id.0);
        }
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
    is_delegated_child: bool,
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
            if self.is_delegated_child {
                guard.reserved_delegated_running =
                    guard.reserved_delegated_running.saturating_sub(1);
            } else {
                guard.reserved_running = guard.reserved_running.saturating_sub(1);
            }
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
    delta_revision: Arc<AtomicU64>,
    emitted_assistant_message: Mutex<bool>,
    observed_model_id: Mutex<Option<String>>,
    compacted_context_used: Mutex<Option<u64>>,
    policy_model_id: Option<String>,
    prior_context_usage: Option<ThreadContextUsage>,
    dispatched_inbound_event_id: Mutex<Option<pigcode_protocol::BotConnectorEventId>>,
    had_tool_execution: std::sync::atomic::AtomicBool,
    live_plan_mode: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl SchedulerEventSink {
    fn had_tool_execution(&self) -> bool {
        self.had_tool_execution
            .load(std::sync::atomic::Ordering::Acquire)
    }
    fn set_dispatched_inbound_event(&self, event_id: pigcode_protocol::BotConnectorEventId) {
        let mut guard = self
            .dispatched_inbound_event_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(event_id);
    }

    fn take_dispatched_inbound_event(&self) -> Option<pigcode_protocol::BotConnectorEventId> {
        let mut guard = self
            .dispatched_inbound_event_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.take()
    }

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

    async fn record_observed_model(&self, raw_model: &str) {
        let model = raw_model.trim();
        if model.is_empty() {
            return;
        }
        let changed = {
            let mut guard = self
                .observed_model_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.as_deref() == Some(model) {
                false
            } else {
                *guard = Some(model.to_owned());
                true
            }
        };
        if !changed {
            return;
        }
        match self
            .inner
            .storage
            .update_thread(
                self.thread_id.clone(),
                ThreadPatch {
                    last_model_id: Some(Some(model.to_owned())),
                    observed_model_id: Some(Some(model.to_owned())),
                    observed_model_run_id: Some(Some(self.run_id.clone())),
                    ..ThreadPatch::default()
                },
            )
            .await
        {
            Ok(updated) => {
                if self
                    .inner
                    .events_tx
                    .send(HostEvent::ThreadChanged {
                        thread: updated.into_summary(self.inner.config.host_id.clone()),
                    })
                    .is_err()
                {
                    debug!("no subscribers for observed_model_id thread update");
                }
            }
            Err(err) => {
                debug!(
                    thread_id = %self.thread_id.0,
                    error = %err,
                    "best-effort observed_model_id update failed"
                );
            }
        }
    }

    fn compacted_context_used(&self) -> Option<u64> {
        *self
            .compacted_context_used
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl RunEventSink for SchedulerEventSink {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            self.touch_activity();
            if matches!(
                event,
                AgentEvent::ToolStarted { .. }
                    | AgentEvent::ToolCompleted { .. }
                    | AgentEvent::SubagentStarted { .. }
                    | AgentEvent::SubagentCompleted { .. }
            ) {
                self.had_tool_execution
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            let confirms_inbound_progress = matches!(
                event,
                AgentEvent::Delta { .. }
                    | AgentEvent::MessageAssistant { .. }
                    | AgentEvent::Reasoning { .. }
                    | AgentEvent::ToolStarted { .. }
                    | AgentEvent::ToolCompleted { .. }
                    | AgentEvent::SubagentStarted { .. }
                    | AgentEvent::SubagentCompleted { .. }
                    | AgentEvent::PlanUpdated { .. }
            );
            if confirms_inbound_progress
                && let Some(event_id) = self.take_dispatched_inbound_event()
                && let Err(err) = self
                    .inner
                    .storage
                    .confirm_bot_connector_inbound_progress(&event_id)
                    .await
            {
                warn!(
                    run_id = %self.run_id.0,
                    error = %err,
                    "failed to confirm connector inbound progress on first adapter event"
                );
            }

            match event {
                AgentEvent::Activity => Ok(()),
                AgentEvent::ModelObserved { model_id } => {
                    self.record_observed_model(&model_id).await;
                    Ok(())
                }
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
                        self.record_observed_model(&model).await;
                    }
                    Ok(())
                }
                AgentEvent::Delta {
                    kind,
                    delta,
                    tool_id,
                    parent_tool_use_id,
                } => {
                    // ThreadDelta v1 has no parent identifier. Publishing nested
                    // prose here would append it to the main answer. The completed
                    // child events retain their parent ids in the durable timeline.
                    if matches!(kind, DeltaKind::Text | DeltaKind::Reasoning)
                        && parent_tool_use_id
                            .as_deref()
                            .is_some_and(|id| !id.is_empty())
                    {
                        return Ok(());
                    }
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
                    mut permission_mode,
                    mut plan_mode,
                } => {
                    // R8-P1-5 defense-in-depth: On Bot threads, never let a mid-turn mode update
                    // widen `permission_mode` past the Bot's `permission_level` ceiling or exit
                    // Plan Mode during an unattended (`initiator != Person`) run.
                    if let Ok(Some(bot)) =
                        self.inner.storage.get_bot_by_thread(&self.thread_id).await
                    {
                        if let Some(pm) = permission_mode {
                            let ceiling = crate::storage::bots::permission_level_to_thread_mode(
                                bot.permission_level,
                            );
                            let clamped = crate::bots::channels::min_permission_mode(pm, ceiling);
                            if clamped != pm {
                                warn!(
                                    thread_id = %self.thread_id.0,
                                    run_id = %self.run_id.0,
                                    requested = ?pm,
                                    ceiling = ?ceiling,
                                    "clamped mid-turn PolicyModeChanged to Bot permission ceiling"
                                );
                                permission_mode = Some(clamped);
                            }
                        }
                        if plan_mode == Some(false) {
                            let is_unattended = self
                                .inner
                                .storage
                                .get_run_initiator(&self.run_id)
                                .await
                                .ok()
                                .flatten()
                                .is_some_and(|meta| {
                                    meta.initiator_kind != pigcode_protocol::InitiatorKind::Person
                                });
                            if is_unattended {
                                warn!(
                                    thread_id = %self.thread_id.0,
                                    run_id = %self.run_id.0,
                                    "blocked mid-turn Plan Mode exit on unattended Bot run"
                                );
                                plan_mode = None;
                            }
                        }
                    }
                    if let Some(live_plan) = plan_mode
                        && let Some(ref flag) = self.live_plan_mode
                    {
                        flag.store(live_plan, std::sync::atomic::Ordering::Release);
                    }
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
                        if let Some(bridge) = self
                            .inner
                            .mcp_bridge
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone()
                        {
                            if let Some((lease, _)) = self
                                .inner
                                .user_mcp_leases
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .1
                                .get(&self.thread_id)
                            {
                                lease.modify_context(|ctx| {
                                    if ctx.run_id == self.run_id {
                                        if let Some(plan) = plan_mode {
                                            ctx.plan_mode = plan;
                                        }
                                        if let Some(mode) = permission_mode {
                                            ctx.permission_mode = Some(mode);
                                        }
                                    }
                                });
                            }
                            bridge.update_thread_subroute_policy(
                                &self.thread_id,
                                permission_mode,
                                plan_mode,
                            );
                        }
                        if !self
                            .inner
                            .storage
                            .is_bot_channel_thread(&self.thread_id)
                            .await
                            .unwrap_or(false)
                            && let Ok(Some(summary)) = self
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
                        child_thread_id: None,
                        target_agent_id: None,
                        target_model_id: None,
                        isolation: None,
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
                        child_thread_id: None,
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
                AgentEvent::ContextCompacted {
                    pre_tokens,
                    post_tokens,
                    summary,
                    usage_fresh,
                } => {
                    let message = format_context_compacted_notice(
                        pre_tokens,
                        post_tokens,
                        summary.as_deref(),
                    );
                    self.persist_payload(ThreadEventPayload::Notice {
                        key: Some("context-compacted".to_owned()),
                        message,
                        level: Some(NoticeLevel::Info),
                    })
                    .await?;

                    let updated_context_used = match (post_tokens, usage_fresh) {
                        (Some(post), _) => Some(post),
                        (None, false) => Some(0),
                        (None, true) => None,
                    };
                    if let Some(new_ctx_used) = updated_context_used {
                        {
                            let mut slot = self
                                .compacted_context_used
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            *slot = Some(new_ctx_used);
                        }
                        let prior = self.prior_context_usage.as_ref();
                        let model_id = self
                            .observed_model_id()
                            .or_else(|| self.policy_model_id.clone())
                            .or_else(|| prior.and_then(|p| p.model_id.clone()));
                        let context_window = prior.and_then(|p| p.context_window).or_else(|| {
                            let cands: Vec<&str> = model_id.as_deref().into_iter().collect();
                            resolve_thread_model_context_window(
                                &cands,
                                self.attribution.agent_id.as_deref(),
                                None,
                            )
                        });
                        let usage = ThreadContextUsage {
                            prompt_cache_expires_at_ms: None,
                            context_used_tokens: new_ctx_used,
                            context_window,
                            last_input_tokens: new_ctx_used,
                            last_cache_read_tokens: 0,
                            last_cache_creation_tokens: 0,
                            last_output_tokens: 0,
                            last_reasoning_tokens: 0,
                            turn_count: prior.map_or(0, |p| p.turn_count),
                            total_input_tokens: prior.map_or(0, |p| p.total_input_tokens),
                            total_output_tokens: prior.map_or(0, |p| p.total_output_tokens),
                            total_cost_usd: prior.and_then(|p| p.total_cost_usd),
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
                            debug!("no subscribers for compacted thread context usage");
                        }
                    }
                    Ok(())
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
                    if let Some(ref model) = stats.model_id {
                        self.record_observed_model(model).await;
                    }
                    let prior = self.prior_context_usage.as_ref();
                    let last_input = stats.last_input_tokens.unwrap_or(stats.input_tokens);
                    let last_cache_creation = stats
                        .last_cache_creation_tokens
                        .unwrap_or(stats.cache_creation_tokens);
                    let last_cache_read = stats.last_cache_read_tokens.unwrap_or_else(|| {
                        stats
                            .cached_input_tokens
                            .saturating_sub(last_cache_creation)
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
                        prompt_cache_expires_at_ms: stats.prompt_cache_expires_at_ms,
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

fn prepend_fresh_session_prefix(prefix: Option<&str>, prompt: String) -> String {
    match prefix.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => format!("{p}\n\n{prompt}"),
        None => prompt,
    }
}

/// Detects unrecoverable native CLI/API session errors (context window overflow or corrupted
/// tool-use/message transcript state) where retrying the same `native_session_id` will always fail,
/// so the scheduler can automatically retire the poisoned session (`Stopped`) and hand off once to
/// a fresh session with a bounded 16k-token timeline summary.
pub(crate) fn is_poisoned_session_error(err: &AgentError) -> bool {
    let msg = match err {
        AgentError::Protocol { message, .. }
        | AgentError::Process { message }
        | AgentError::Internal { message } => message.to_ascii_lowercase(),
        _ => return false,
    };
    // Never misclassify rate-limit / tokens-per-minute (TPM) throttling as a poisoned session.
    const RATE_LIMIT_EXCLUSIONS: &[&str] = &[
        "tokens per min",
        "tpm",
        "rate limit",
        "rate_limit",
        "requests per min",
        "rpm",
    ];
    if RATE_LIMIT_EXCLUSIONS.iter().any(|p| msg.contains(p)) {
        return false;
    }
    const POISON_PATTERNS: &[&str] = &[
        "prompt is too long",
        "context length exceeded",
        "maximum context length",
        "context_length_exceeded",
        "exceeds the model's maximum context",
        "input is too long",
        "request too large",
        "tool_use ids were found without tool_result",
        "unexpected tool_use_id",
        "unexpected `tool_use_id`",
        "corrupted session",
        "session is corrupted",
        "invalid conversation history",
    ];
    POISON_PATTERNS.iter().any(|p| msg.contains(p))
}

fn compute_rewritten_mcp_fingerprint(
    compiled: &[crate::capabilities::CompiledMcpServer],
) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for srv in compiled {
        hasher.update(srv.id.as_bytes());
        hasher.update(b"\0");
        hasher.update(srv.name.as_bytes());
        hasher.update(b"\0");
        match &srv.transport {
            crate::capabilities::CompiledMcpTransport::Http { url, headers } => {
                hasher.update(b"http:");
                hasher.update(url.as_bytes());
                for (k, v) in headers {
                    hasher.update(b"|");
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                }
            }
            crate::capabilities::CompiledMcpTransport::Sse { url, headers } => {
                hasher.update(b"sse:");
                hasher.update(url.as_bytes());
                for (k, v) in headers {
                    hasher.update(b"|");
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                }
            }
            crate::capabilities::CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                hasher.update(b"stdio:");
                hasher.update(command.as_bytes());
                for a in args {
                    hasher.update(b" ");
                    hasher.update(a.as_bytes());
                }
                if let Some(dir) = cwd {
                    hasher.update(b"@");
                    hasher.update(dir.as_bytes());
                }
                for (k, v) in env {
                    hasher.update(b"|");
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                }
            }
        }
        hasher.update(b"\n");
    }
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.2}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn format_run_stalled_notice(stall_timeout: Duration) -> String {
    let secs = stall_timeout.as_secs();
    if secs >= 60 && secs.is_multiple_of(60) {
        format!(
            "当前任务已超过 {} 分钟无新进展，可能正在等待响应或系统权限确认。",
            secs / 60
        )
    } else if secs > 0 {
        format!("当前任务已超过 {secs} 秒无新进展，可能正在等待响应或系统权限确认。")
    } else {
        format!("当前任务已超过 {}ms 无新进展。", stall_timeout.as_millis())
    }
}

fn format_context_compacted_notice(
    pre_tokens: Option<u64>,
    post_tokens: Option<u64>,
    summary: Option<&str>,
) -> String {
    match (pre_tokens, post_tokens) {
        (Some(pre), Some(post)) => format!(
            "已压缩上下文（{} → {} tokens）",
            format_compact_tokens(pre),
            format_compact_tokens(post),
        ),
        (None, Some(post)) => format!(
            "已压缩上下文（当前约 {} tokens）",
            format_compact_tokens(post),
        ),
        (Some(pre), None) => format!(
            "已压缩上下文（压缩前 {} tokens）",
            format_compact_tokens(pre),
        ),
        (None, None) => summary
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "已压缩上下文".to_owned()),
    }
}

struct DelegationInteractionHandler {
    inner: Arc<dyn AgentInteractionHandler>,
    delegation_binding: Option<(Arc<DelegationService>, ToolCallContext)>,
    disallowed_tools: Vec<String>,
}

impl AgentInteractionHandler for DelegationInteractionHandler {
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        if tool_matches_disallowed(&request.payload.tool_name, &self.disallowed_tools) {
            let tool = request.payload.tool_name;
            return Box::pin(async move {
                Ok(ApprovalResolution {
                    decision: pigcode_protocol::ApprovalDecision::Deny,
                    reason: Some(format!(
                        "Tool `{tool}` is blocked by this subagent's read-only / allowed_tools policy."
                    )),
                    updated_permissions: None,
                    updated_input: None,
                    auto_approved: false,
                })
            });
        }
        self.inner.request_approval(request)
    }

    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        self.inner.request_question(request)
    }

    fn call_dynamic_tool<'a>(
        &'a self,
        tool_name: &'a str,
        arguments: serde_json::Value,
    ) -> BoxFuture<'a, Option<(String, bool)>> {
        Box::pin(async move {
            let (delegation, ctx) = self.delegation_binding.as_ref()?;
            if !crate::agents::delegation::ALL_DELEGATION_TOOLS.contains(&tool_name) {
                return None;
            }
            ctx.touch_activity();
            let outcome = dispatch_delegation_tool(delegation, ctx, tool_name, arguments).await;
            ctx.touch_activity();
            Some(outcome)
        })
    }
}
