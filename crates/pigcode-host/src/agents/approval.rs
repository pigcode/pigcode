//! Interactive tool approval and user-question bridge (`req_<uuid>` <-> `oneshot::Sender`),
//! built-in read-only `thread_read` auto-approval, and deadlock-free cancellation / host shutdown
//! rejection (RFC 02 §5.1).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use pigcode_protocol::{
    ApprovalDecision, ApprovalPayload, ErrorCode, HostEvent, PendingRequestKind,
    PendingRequestView, QuestionAnswer, QuestionItem, RequestActionState, RequestId, RunId,
    RunStatus, ThreadEventPayload, ThreadId,
};
use serde_json::json;
use thiserror::Error;
use tokio::sync::{broadcast, oneshot};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{
    AgentError, AgentInteractionHandler, ApprovalRequest, ApprovalResolution, BoxFuture,
    CancelSignal, QuestionRequest, QuestionResolution,
};
use crate::agents::delegation::{
    TOOL_CHILD_QUESTION_RESPOND, TOOL_DELEGATE_TASK, TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_TASK_CANCEL, TOOL_TASK_MESSAGE, TOOL_TASK_STATUS,
};
use crate::agents::mcp_bridge::{BUILTIN_TOOL_THREAD_READ, MCP_SERVER_NAME};
use crate::kb::{
    BUILTIN_TOOL_KB_GRAPH_NEIGHBORS, BUILTIN_TOOL_KB_LIST, BUILTIN_TOOL_KB_QUERY_VIEW,
    BUILTIN_TOOL_KB_READ_NOTE, BUILTIN_TOOL_KB_SEARCH,
};
use crate::storage::{
    ItemAttribution, NewPendingRequest, NewThreadEvent, PendingRequestStatus, RunStatusUpdate,
    StorageError, StorageHandle,
};

/// Built-in Host tools automatically approved without user interaction (RFC 02 §5.1).
///
/// Includes `thread_read`, read-only knowledge base tools and Pigcode's cross-agent orchestration control-plane tools
/// (which enforce strict permission monotonicity and human-only child tool approvals on the Host).
pub const BUILTIN_AUTO_APPROVE_TOOLS: &[&str] = &[
    BUILTIN_TOOL_THREAD_READ,
    TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_DELEGATE_TASK,
    TOOL_TASK_MESSAGE,
    TOOL_TASK_STATUS,
    TOOL_TASK_CANCEL,
    TOOL_CHILD_QUESTION_RESPOND,
    BUILTIN_TOOL_KB_LIST,
    BUILTIN_TOOL_KB_SEARCH,
    BUILTIN_TOOL_KB_READ_NOTE,
    BUILTIN_TOOL_KB_GRAPH_NEIGHBORS,
    BUILTIN_TOOL_KB_QUERY_VIEW,
];

const KB_READ_TOOLS: &[&str] = &[
    BUILTIN_TOOL_KB_LIST,
    BUILTIN_TOOL_KB_SEARCH,
    BUILTIN_TOOL_KB_READ_NOTE,
    BUILTIN_TOOL_KB_GRAPH_NEIGHBORS,
    BUILTIN_TOOL_KB_QUERY_VIEW,
];

/// Cross-agent delegation control-plane tools hosted on `pigcode-orchestrator` / Codex `dynamicTools`.
const DELEGATION_AUTO_APPROVE_TOOLS: &[&str] = &[
    TOOL_ORCHESTRATOR_CAPABILITIES,
    TOOL_DELEGATE_TASK,
    TOOL_TASK_MESSAGE,
    TOOL_TASK_STATUS,
    TOOL_TASK_CANCEL,
    TOOL_CHILD_QUESTION_RESPOND,
];

/// Returns `true` if `server` matches the exact trusted built-in MCP bridge wire server name
/// mounted by the Host for the current session (`None` always returns `false`, never falling back
/// to wildcard prefix or shape matching).
#[must_use]
pub fn matches_builtin_mcp_bridge_server(
    server: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    let Some(expected) = trusted_bridge_server
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return false;
    };
    server.trim().eq_ignore_ascii_case(expected)
}

/// Returns `true` if `tool_name` refers specifically to Pigcode's built-in read-only `thread_read`
/// tool bound to the exact Host-mounted built-in MCP bridge identity registered for this session.
///
/// When `trusted_bridge_server` is `None` (no Host bridge mounted or unverified session), this
/// always returns `false` so third-party servers with colliding names can NEVER gain built-in
/// auto-approval.
#[must_use]
pub fn is_thread_read_auto_approved_tool_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    (trusted_bridge_server.is_some_and(|name| !name.trim().is_empty())
        && tool_name
            .trim()
            .eq_ignore_ascii_case(BUILTIN_TOOL_THREAD_READ))
        || is_qualified_thread_read_for_bridge(tool_name, trusted_bridge_server)
}

/// Requires a server-qualified tool identity. Providers with ambiguous tool metadata must use
/// interactive approval for unqualified calls, even when the Host bridge is mounted.
pub(crate) fn is_qualified_thread_read_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    is_qualified_tool_for_server(
        tool_name,
        trusted_bridge_server,
        &["__", ".", "/"],
        |tool| tool == BUILTIN_TOOL_THREAD_READ,
    )
}

pub(crate) fn is_qualified_delegation_tool_for_server(
    tool_name: &str,
    registered_server: Option<&str>,
) -> bool {
    is_qualified_tool_for_server(
        tool_name,
        registered_server,
        &["__", ".", "/", "_"],
        |tool| DELEGATION_AUTO_APPROVE_TOOLS.contains(&tool),
    )
}

fn is_qualified_tool_for_server(
    tool_name: &str,
    registered_server: Option<&str>,
    separators: &[&str],
    allowed_tool: impl Fn(&str) -> bool,
) -> bool {
    let normalized = tool_name.trim().to_ascii_lowercase();
    let (name, separators) = normalized
        .strip_prefix("mcp__")
        .map_or((normalized.as_str(), separators), |name| {
            (name, &["__"][..])
        });
    separators.iter().copied().any(|separator| {
        name.split_once(separator).is_some_and(|(server, tool)| {
            allowed_tool(tool) && matches_builtin_mcp_bridge_server(server, registered_server)
        })
    })
}

/// Convenience wrapper checking `thread_read` strictly against canonical `MCP_SERVER_NAME`
/// (`"pigcode-mcp-bridge"`). Runtime approval gates MUST use
/// [`is_thread_read_auto_approved_tool_for_bridge`] with the current session's registered bridge.
#[must_use]
pub fn is_thread_read_auto_approved_tool(tool_name: &str) -> bool {
    is_thread_read_auto_approved_tool_for_bridge(tool_name, Some(MCP_SERVER_NAME))
}

/// Returns `true` if `tool_name` refers specifically to one of Pigcode's cross-agent delegation
/// control-plane tools (bare Codex `dynamicTools` name or Pigcode's `pigcode-orchestrator` MCP
/// prefixes; arbitrary external MCP server prefixes like `mcp__evil__delegate_task` are rejected).
#[must_use]
pub fn is_delegation_auto_approved_tool(tool_name: &str) -> bool {
    let normalized = tool_name.trim().to_ascii_lowercase();
    DELEGATION_AUTO_APPROVE_TOOLS.iter().any(|builtin| {
        normalized == *builtin
            || normalized == format!("mcp__pigcode-orchestrator__{builtin}")
            || normalized == format!("pigcode-orchestrator__{builtin}")
            || normalized == format!("pigcode-orchestrator.{builtin}")
            || normalized == format!("pigcode-orchestrator/{builtin}")
            || normalized == format!("pigcode-orchestrator_{builtin}")
    })
}

/// Returns `true` if `tool_name` refers to a Host-owned built-in tool eligible for automatic
/// approval bound to the active session's registered built-in MCP bridge (`trusted_bridge_server`).
#[must_use]
pub fn is_auto_approved_tool_for_bridge(
    tool_name: &str,
    trusted_bridge_server: Option<&str>,
) -> bool {
    is_thread_read_auto_approved_tool_for_bridge(tool_name, trusted_bridge_server)
        || (trusted_bridge_server.is_some_and(|name| !name.trim().is_empty())
            && KB_READ_TOOLS.contains(&tool_name.trim().to_ascii_lowercase().as_str()))
        || is_qualified_tool_for_server(
            tool_name,
            trusted_bridge_server,
            &["__", ".", "/"],
            |tool| KB_READ_TOOLS.contains(&tool),
        )
        || is_delegation_auto_approved_tool(tool_name)
}

/// Convenience wrapper checking built-in tools strictly against canonical `MCP_SERVER_NAME`.
/// Runtime approval paths MUST use [`is_auto_approved_tool_for_bridge`] with the session's
/// registered bridge identity.
#[must_use]
pub fn is_auto_approved_tool(tool_name: &str) -> bool {
    is_auto_approved_tool_for_bridge(tool_name, Some(MCP_SERVER_NAME))
}

/// Interactive wait state transitions reported to the scheduler so stall timers pause while
/// waiting for human approval or question answers and resume immediately upon resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionWaitState {
    WaitingApproval,
    WaitingInput,
    Resumed,
}

/// Callback invoked whenever a run enters or leaves an interactive human wait state.
pub type InteractionStateHook = Arc<dyn Fn(InteractionWaitState) + Send + Sync>;

/// Outcome of an optional per-run Host approval policy hook evaluated before raising an
/// interactive approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalPolicyDecision {
    /// Proceed to the normal interactive approval bridge.
    AskUser,
    /// Automatically allow the tool invocation without prompting the user (subject to
    /// `!is_mode_switch && !forbid_auto_approve` defense-in-depth).
    AutoAllow,
    /// Explicitly allow a Host-verified built-in Bot MCP tool or a one-time owner-approved
    /// `bot_action_approvals` ticket even when `forbid_auto_approve` (e.g. Plan Mode) is active,
    /// while still refusing automatic approval of mode switches (`!is_mode_switch`).
    AllowExplicit,
    /// Immediately deny the tool invocation with the supplied reason.
    Deny(String),
}

/// Optional per-run approval policy hook (used by `BotService` to enforce Bot folder boundaries,
/// unattended execution policies, ESTOP, and Host-verified built-in Bot MCP auto-approval without
/// coupling `ApprovalBridge` directly to Bot domain types).
pub trait RunApprovalPolicy: fmt::Debug + Send + Sync {
    fn evaluate<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        run_id: &'a RunId,
        request: &'a ApprovalRequest,
    ) -> BoxFuture<'a, ApprovalPolicyDecision>;

    /// Checks whether this run may suspend on an interactive user question (`AskUserQuestion` /
    /// ACP `interaction_` / Codex `item/tool/requestUserInput`). Unattended Bot runs return `Err`
    /// so they fail fast instead of hanging indefinitely waiting for a human prompt.
    fn allow_interactive_questions<'a>(
        &'a self,
        _thread_id: &'a ThreadId,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
}

/// Errors returned by [`ApprovalBridge`] operations.
#[derive(Debug, Error)]
pub enum ApprovalError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("pending request not found: {}", .0.0)]
    NotFound(RequestId),

    #[error(
        "pending request {} has kind {found:?}, expected {expected:?}",
        request_id.0
    )]
    KindMismatch {
        request_id: RequestId,
        expected: PendingRequestKind,
        found: PendingRequestKind,
    },

    #[error("approval bridge is shutting down")]
    ShuttingDown,
}

impl ApprovalError {
    /// Maps this error onto the canonical wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::Storage(err) => err.to_error_code(),
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::KindMismatch { .. } => ErrorCode::InvalidParams,
            Self::ShuttingDown => ErrorCode::Conflict,
        }
    }
}

enum WaiterSender {
    Approval(oneshot::Sender<ApprovalResolution>),
    Question(oneshot::Sender<QuestionResolution>),
}

struct PendingWaiter {
    thread_id: ThreadId,
    run_id: RunId,
    permission_suggestions: Option<serde_json::Value>,
    scrub_options_on_finish: bool,
    allows_session_grant: bool,
    sender: WaiterSender,
}

enum WaiterSlot {
    Pending(PendingWaiter),
    InFlight { run_id: RunId, cancelled: bool },
}

#[derive(Default)]
struct BridgeState {
    shutting_down: bool,
    waiters: HashMap<RequestId, WaiterSlot>,
    /// Active per-run stall-pause hooks registered via [`ApprovalBridge::for_run`] so Host-side
    /// tool approvals (`request_host_tool_approval` / `request_host_question`) pause the run's
    /// 120s stall detector automatically while awaiting user confirmation.
    run_hooks: HashMap<RunId, InteractionStateHook>,
    /// Active per-run approval policy hooks registered via [`ApprovalBridge::for_run_with_policy`].
    run_policies: HashMap<RunId, Arc<dyn RunApprovalPolicy>>,
    /// Exact Host-mounted built-in MCP bridge wire server name registered per active run by the
    /// adapter that launched the session (never inferred from tool-name shape).
    run_builtin_mcp_servers: HashMap<RunId, String>,
}

/// Central bridge mapping persisted `pending_requests.id` (`req_<uuid>`) rows to in-flight
/// `tokio::sync::oneshot` channels for interactive tool approvals and `AskUserQuestion` flows.
#[derive(Clone)]
pub struct ApprovalBridge {
    storage: StorageHandle,
    events_tx: broadcast::Sender<HostEvent>,
    state: Arc<Mutex<BridgeState>>,
}

impl fmt::Debug for ApprovalBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (shutting_down, pending_count) = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (guard.shutting_down, guard.waiters.len())
        };
        f.debug_struct("ApprovalBridge")
            .field("shutting_down", &shutting_down)
            .field("pending_waiters", &pending_count)
            .finish()
    }
}

struct InFlightWaiterGuard {
    state: Arc<Mutex<BridgeState>>,
    request_id: RequestId,
    armed: bool,
}

impl InFlightWaiterGuard {
    fn new(state: Arc<Mutex<BridgeState>>, request_id: RequestId) -> Self {
        Self {
            state,
            request_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn release_now(&mut self) {
        if self.armed {
            self.armed = false;
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if matches!(
                guard.waiters.get(&self.request_id),
                Some(WaiterSlot::InFlight { .. })
            ) {
                guard.waiters.remove(&self.request_id);
            }
        }
    }
}

impl Drop for InFlightWaiterGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

struct InteractionWaitGuard<'a> {
    state: Arc<Mutex<BridgeState>>,
    request_id: RequestId,
    state_hook: Option<&'a InteractionStateHook>,
    waiter_armed: bool,
    hook_armed: bool,
}

impl<'a> InteractionWaitGuard<'a> {
    fn new(
        state: Arc<Mutex<BridgeState>>,
        request_id: RequestId,
        state_hook: Option<&'a InteractionStateHook>,
    ) -> Self {
        Self {
            state,
            request_id,
            state_hook,
            waiter_armed: true,
            hook_armed: false,
        }
    }

    fn arm_hook(&mut self) {
        self.hook_armed = true;
    }

    fn disarm_waiter(&mut self) {
        self.waiter_armed = false;
    }

    fn disarm_hook(&mut self) {
        self.hook_armed = false;
    }

    fn remove_pending_now(&mut self) -> bool {
        if !self.waiter_armed {
            return false;
        }
        self.waiter_armed = false;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.waiters.get_mut(&self.request_id) {
            Some(WaiterSlot::Pending(_)) => {
                guard.waiters.remove(&self.request_id);
                true
            }
            Some(WaiterSlot::InFlight { cancelled, .. }) => {
                *cancelled = true;
                false
            }
            None => false,
        }
    }

    fn resume_now(&mut self) {
        if self.hook_armed {
            self.hook_armed = false;
            if let Some(hook) = self.state_hook {
                hook(InteractionWaitState::Resumed);
            }
        }
    }
}

impl Drop for InteractionWaitGuard<'_> {
    fn drop(&mut self) {
        let _ = self.remove_pending_now();
        self.resume_now();
    }
}

impl ApprovalBridge {
    /// Creates a new [`ApprovalBridge`] backed by `storage` and broadcasting lifecycle updates
    /// onto `events_tx`.
    #[must_use]
    pub fn new(storage: StorageHandle, events_tx: broadcast::Sender<HostEvent>) -> Self {
        Self {
            storage,
            events_tx,
            state: Arc::new(Mutex::new(BridgeState::default())),
        }
    }

    /// Returns the number of currently blocked in-memory approval/question waiters.
    #[must_use]
    pub fn pending_waiter_count(&self) -> usize {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .waiters
            .values()
            .filter(|slot| matches!(slot, WaiterSlot::Pending(_)))
            .count()
    }

    /// Returns `true` if [`Self::shutdown_reject_all`] has been called.
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.shutting_down
    }

    /// Looks up a persisted pending request and projects it into [`PendingRequestView`].
    pub async fn get_request_view(
        &self,
        request_id: &RequestId,
    ) -> Result<Option<PendingRequestView>, ApprovalError> {
        let record = self.storage.get_pending_request(request_id.clone()).await?;
        record
            .map(|rec| rec.to_view())
            .transpose()
            .map_err(Into::into)
    }

    /// Creates a per-run [`AgentInteractionHandler`] bound to `(thread_id, run_id)` that pauses
    /// stall tracking during interactive waits and automatically resolves cleanly on cancellation.
    #[must_use]
    pub fn for_run(
        &self,
        thread_id: ThreadId,
        run_id: RunId,
        attribution: ItemAttribution,
        cancel: CancelSignal,
        state_hook: Option<InteractionStateHook>,
    ) -> Arc<dyn AgentInteractionHandler> {
        self.for_run_with_policy(thread_id, run_id, attribution, cancel, state_hook, None)
    }

    /// Registers the exact Host-mounted built-in MCP bridge wire server name for `run_id`,
    /// or clears it when `server_name` is `None`/blank.
    pub fn register_builtin_mcp_bridge_server(&self, run_id: &RunId, server_name: Option<String>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match server_name
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
        {
            Some(name) => {
                guard.run_builtin_mcp_servers.insert(run_id.clone(), name);
            }
            None => {
                guard.run_builtin_mcp_servers.remove(run_id);
            }
        }
    }

    /// Returns the exact Host-mounted built-in MCP bridge wire server name registered for `run_id`
    /// by the active adapter session, or `None` if no Host bridge was registered.
    #[must_use]
    pub fn builtin_mcp_bridge_server_for_run(&self, run_id: &RunId) -> Option<String> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.run_builtin_mcp_servers.get(run_id).cloned()
    }

    /// Creates a per-run [`AgentInteractionHandler`] with an optional [`RunApprovalPolicy`] hook.
    #[must_use]
    pub fn for_run_with_policy(
        &self,
        thread_id: ThreadId,
        run_id: RunId,
        attribution: ItemAttribution,
        cancel: CancelSignal,
        state_hook: Option<InteractionStateHook>,
        approval_policy: Option<Arc<dyn RunApprovalPolicy>>,
    ) -> Arc<dyn AgentInteractionHandler> {
        if state_hook.is_some() || approval_policy.is_some() {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(ref hook) = state_hook {
                guard.run_hooks.insert(run_id.clone(), Arc::clone(hook));
            }
            if let Some(ref policy) = approval_policy {
                guard
                    .run_policies
                    .insert(run_id.clone(), Arc::clone(policy));
            }
        }
        Arc::new(RunInteractionHandle {
            bridge: self.clone(),
            thread_id,
            run_id,
            attribution,
            cancel,
            state_hook,
            has_policy: approval_policy.is_some(),
        })
    }

    /// Raises a Host-side interactive tool approval card on Desktop + Mobile (and offline APNs
    /// push) directly from built-in Host tools (e.g. `builtin:browser-use`, `builtin:computer-use`,
    /// or Bot external high-risk actions), even when the underlying CLI runs in `FullAccess` mode.
    ///
    /// Automatically pauses the active run's stall timer when a hook is registered for `run_id`.
    pub async fn request_host_tool_approval(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        payload: ApprovalPayload,
        attribution: Option<ItemAttribution>,
        cancel: &CancelSignal,
    ) -> Result<ApprovalResolution, ApprovalError> {
        let hook = self.lookup_run_hook(run_id);
        let attr = attribution.unwrap_or_default();
        // Host-originated interactive approvals (e.g. `BotToolRelay` external actions after
        // `BotService::check_external_relay_tool_policy` already decided `AskInteractive`) MUST
        // NOT re-enter `run_policies`, preventing `BotRunApprovalPolicy` from auto-allowing or
        // double-auditing the request.
        self.request_approval_inner(
            thread_id,
            run_id,
            &attr,
            ApprovalRequest {
                agent_request_id: None,
                payload,
                permission_suggestions: None,
                is_mode_switch: false,
                forbid_auto_approve: false,
            },
            cancel,
            hook.as_ref(),
            true,
        )
        .await
    }

    /// Raises a Host-side interactive user question card on Desktop + Mobile directly from
    /// built-in Host tools or Bots, suspending until answered, cancelled, or host shutdown.
    ///
    /// Automatically pauses the active run's stall timer when a hook is registered for `run_id`.
    pub async fn request_host_question(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        questions: Vec<QuestionItem>,
        attribution: Option<ItemAttribution>,
        cancel: &CancelSignal,
    ) -> Result<QuestionResolution, ApprovalError> {
        let hook = self.lookup_run_hook(run_id);
        let attr = attribution.unwrap_or_default();
        self.request_question(
            thread_id,
            run_id,
            &attr,
            QuestionRequest {
                agent_request_id: None,
                questions,
            },
            cancel,
            hook.as_ref(),
        )
        .await
    }

    /// A trusted workbench gesture can resolve the same card as the chat client.
    pub(crate) async fn request_browser_handoff(
        &self,
        thread: &ThreadId,
        run: &RunId,
        question: QuestionItem,
        cancel: &CancelSignal,
        workbench_answer: Option<BoxFuture<'_, Option<Vec<QuestionAnswer>>>>,
    ) -> Result<QuestionResolution, ApprovalError> {
        let hook = self.lookup_run_hook(run);
        self.request_question_inner(
            thread,
            run,
            &ItemAttribution::default(),
            QuestionRequest {
                agent_request_id: None,
                questions: vec![question],
            },
            cancel,
            hook.as_ref(),
            true,
            workbench_answer,
        )
        .await
    }

    /// Shows sensitive choices on the pending-request card without copying them to thread history.
    pub(crate) async fn request_host_private_question(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        question: QuestionItem,
        cancel: &CancelSignal,
    ) -> Result<QuestionResolution, ApprovalError> {
        let hook = self.lookup_run_hook(run_id);
        self.request_question_inner(
            thread_id,
            run_id,
            &ItemAttribution::default(),
            QuestionRequest {
                agent_request_id: None,
                questions: vec![question],
            },
            cancel,
            hook.as_ref(),
            false,
            None,
        )
        .await
    }

    fn lookup_run_hook(&self, run_id: &RunId) -> Option<InteractionStateHook> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.run_hooks.get(run_id).cloned()
    }

    fn lookup_run_policy(&self, run_id: &RunId) -> Option<Arc<dyn RunApprovalPolicy>> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.run_policies.get(run_id).cloned()
    }

    /// Suspends an adapter turn until the user approves/denies the tool call, the tool is
    /// auto-approved (`thread_read`), the run is cancelled, or the host shuts down.
    pub async fn request_approval(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: ApprovalRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
    ) -> Result<ApprovalResolution, ApprovalError> {
        self.request_approval_inner(
            thread_id,
            run_id,
            attribution,
            request,
            cancel,
            state_hook,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_approval_inner(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: ApprovalRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
        skip_run_policy: bool,
    ) -> Result<ApprovalResolution, ApprovalError> {
        if cancel.is_cancelled() {
            return Ok(ApprovalResolution::denied("run interrupted"));
        }
        if self.is_shutting_down() {
            return Ok(ApprovalResolution::denied("host shutting down"));
        }

        // Evaluate optional per-run policy hook (e.g. Bot folder exclusions, unattended policy,
        // ESTOP, mode-switch denial on unattended runs, and Host-verified built-in Bot MCP
        // auto-approval) BEFORE built-in auto-approval or interactive suspension. Mode switches
        // and `forbid_auto_approve` requests are STILL evaluated (so ESTOP / pause / excluded
        // folders / unattended denials always run), while any `AutoAllow` verdict is downgraded
        // to `AskUser` as defense-in-depth.
        let has_run_policy =
            if !skip_run_policy && let Some(policy) = self.lookup_run_policy(run_id) {
                let decision = policy.evaluate(thread_id, run_id, &request).await;
                if cancel.is_cancelled() {
                    return Ok(ApprovalResolution::denied("run interrupted"));
                }
                if self.is_shutting_down() {
                    return Ok(ApprovalResolution::denied("host shutting down"));
                }
                match decision {
                    ApprovalPolicyDecision::AutoAllow
                        if !request.is_mode_switch && !request.forbid_auto_approve =>
                    {
                        return Ok(ApprovalResolution::auto_allow());
                    }
                    ApprovalPolicyDecision::AllowExplicit if !request.is_mode_switch => {
                        return Ok(ApprovalResolution::auto_allow());
                    }
                    ApprovalPolicyDecision::AutoAllow
                    | ApprovalPolicyDecision::AllowExplicit
                    | ApprovalPolicyDecision::AskUser => {}
                    ApprovalPolicyDecision::Deny(reason) => {
                        return Ok(ApprovalResolution::denied(reason));
                    }
                }
                true
            } else {
                false
            };

        // Built-in read-only tools (`thread_read`) auto-approve on non-policy runs ONLY when the
        // tool matches the exact Host-mounted built-in MCP bridge registered for this session
        // (never by tool-name shape alone), unless this is a mode switch, plan-mode
        // forbid-auto-approve request, or an explicit Host-originated interactive approval.
        let trusted_bridge = self.builtin_mcp_bridge_server_for_run(run_id);
        if !skip_run_policy
            && !has_run_policy
            && !request.is_mode_switch
            && !request.forbid_auto_approve
            && is_auto_approved_tool_for_bridge(
                &request.payload.tool_name,
                trusted_bridge.as_deref(),
            )
        {
            return Ok(ApprovalResolution::auto_allow());
        }

        let mut sanitized_payload = request.payload;
        if let Some(input) = sanitized_payload.input.take() {
            sanitized_payload.input = Some(
                crate::agents::claude::normalize::strip_large_base64_fields(&input),
            );
        }

        let request_id = RequestId(format!("req_{}", Uuid::new_v4()));
        let mut new_req = NewPendingRequest::approval(
            thread_id.clone(),
            run_id.clone(),
            request.agent_request_id.clone(),
            &sanitized_payload,
        )?;
        new_req.id = Some(request_id.clone());

        // R8-P1-6: Register `WaiterSlot::Pending` BEFORE inserting the `pending_requests` row so a
        // concurrent `respond_approval` observing SQLite can never hit `ClaimResult::Missing` and
        // permanently deadlock the run.
        let (tx, rx) = oneshot::channel();
        let registered = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.shutting_down || cancel.is_cancelled() {
                false
            } else {
                guard.waiters.insert(
                    request_id.clone(),
                    WaiterSlot::Pending(PendingWaiter {
                        thread_id: thread_id.clone(),
                        run_id: run_id.clone(),
                        permission_suggestions: request.permission_suggestions.clone(),
                        scrub_options_on_finish: false,
                        allows_session_grant: sanitized_payload.allows_session_grant,
                        sender: WaiterSender::Approval(tx),
                    }),
                );
                true
            }
        };

        if !registered {
            let reason = if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            };
            return Ok(ApprovalResolution::denied(reason));
        }

        let mut wait_guard =
            InteractionWaitGuard::new(Arc::clone(&self.state), request_id.clone(), state_hook);

        let record = self.storage.create_pending_request(new_req).await?;

        // R9-P2-1: If cancellation or shutdown raced while `create_pending_request` was queued on
        // the SQLite actor thread, expire the newly inserted row immediately and never transition
        // the run to `WaitingApproval` or broadcast a ghost `RequestPending` card.
        if cancel.is_cancelled() || self.is_shutting_down() {
            wait_guard.remove_pending_now();
            let reason = if self.is_shutting_down() {
                "host-shutting-down"
            } else {
                "run-interrupted"
            };
            self.expire_request_in_storage(
                &request_id,
                thread_id,
                run_id,
                json!({ "decision": ApprovalDecision::Deny, "reason": reason }),
            )
            .await;
            return Ok(ApprovalResolution::denied(if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            }));
        }

        // Pause stall timer and transition run status to `waiting-approval`.
        if let Some(hook) = state_hook {
            hook(InteractionWaitState::WaitingApproval);
            wait_guard.arm_hook();
        }
        self.update_run_status_best_effort(run_id, RunStatus::WaitingApproval)
            .await;

        let event = match self
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::ApprovalRequested {
                        request_id: request_id.clone(),
                        approval: sanitized_payload,
                    },
                )
                .with_attribution(attribution.clone()),
            )
            .await
        {
            Ok(event) => event,
            Err(err) => {
                let removed = wait_guard.remove_pending_now();
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "decision": ApprovalDecision::Deny, "reason": "append-event-failed" }),
                    )
                    .await;
                }
                if !cancel.is_cancelled() && !self.is_shutting_down() {
                    self.update_run_status_best_effort(run_id, RunStatus::Running)
                        .await;
                }
                wait_guard.resume_now();
                return Err(err.into());
            }
        };
        self.broadcast_event(HostEvent::ThreadEvent { event });
        if let Ok(view) = record.to_view() {
            self.broadcast_event(HostEvent::RequestPending { request: view });
        }

        let resolution = tokio::select! {
            biased;
            res = rx => {
                wait_guard.disarm_waiter();
                if cancel.is_cancelled() {
                    ApprovalResolution::denied("run interrupted")
                } else if self.is_shutting_down() {
                    ApprovalResolution::denied("host shutting down")
                } else {
                    match res {
                        Ok(decision) => decision,
                        Err(_) => ApprovalResolution::denied("approval channel closed"),
                    }
                }
            }
            () = cancel.cancelled() => {
                let removed = wait_guard.remove_pending_now();
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "decision": ApprovalDecision::Deny, "reason": "run-interrupted" }),
                    )
                    .await;
                }
                ApprovalResolution::denied("run interrupted")
            }
        };

        // Resume stall timer and restore `running` status if run is still active.
        if !cancel.is_cancelled() && !self.is_shutting_down() {
            self.update_run_status_best_effort(run_id, RunStatus::Running)
                .await;
            wait_guard.resume_now();
        } else {
            wait_guard.disarm_hook();
        }

        Ok(resolution)
    }

    /// Suspends an adapter turn until the user answers the interactive question prompt,
    /// the run is cancelled, or the host shuts down.
    pub async fn request_question(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: QuestionRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
    ) -> Result<QuestionResolution, ApprovalError> {
        self.request_question_inner(
            thread_id,
            run_id,
            attribution,
            request,
            cancel,
            state_hook,
            true,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_question_inner(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: QuestionRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
        record_options: bool,
        workbench_answer: Option<BoxFuture<'_, Option<Vec<QuestionAnswer>>>>,
    ) -> Result<QuestionResolution, ApprovalError> {
        if cancel.is_cancelled() {
            return Ok(QuestionResolution::cancelled("run interrupted"));
        }
        if self.is_shutting_down() {
            return Ok(QuestionResolution::cancelled("host shutting down"));
        }
        if let Some(policy) = self.lookup_run_policy(run_id) {
            let allowed = policy.allow_interactive_questions(thread_id, run_id).await;
            if cancel.is_cancelled() {
                return Ok(QuestionResolution::cancelled("run interrupted"));
            }
            if self.is_shutting_down() {
                return Ok(QuestionResolution::cancelled("host shutting down"));
            }
            if let Err(reason) = allowed {
                return Ok(QuestionResolution::cancelled(reason));
            }
        }

        let request_id = RequestId(format!("req_{}", Uuid::new_v4()));
        let mut new_req = NewPendingRequest::question(
            thread_id.clone(),
            run_id.clone(),
            request.agent_request_id.clone(),
            &request.questions,
        )?;
        new_req.id = Some(request_id.clone());

        let (tx, mut rx) = oneshot::channel();
        let registered = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.shutting_down || cancel.is_cancelled() {
                false
            } else {
                guard.waiters.insert(
                    request_id.clone(),
                    WaiterSlot::Pending(PendingWaiter {
                        thread_id: thread_id.clone(),
                        run_id: run_id.clone(),
                        permission_suggestions: None,
                        scrub_options_on_finish: !record_options,
                        allows_session_grant: false,
                        sender: WaiterSender::Question(tx),
                    }),
                );
                true
            }
        };

        if !registered {
            let reason = if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            };
            return Ok(QuestionResolution::cancelled(reason));
        }

        let mut wait_guard =
            InteractionWaitGuard::new(Arc::clone(&self.state), request_id.clone(), state_hook);

        let record = self.storage.create_pending_request(new_req).await?;

        // R9-P2-1: Expire immediately if cancellation or shutdown raced with DB insert so no ghost
        // `pending` question row or `RequestPending` broadcast leaks.
        if cancel.is_cancelled() || self.is_shutting_down() {
            wait_guard.remove_pending_now();
            let reason = if self.is_shutting_down() {
                "host-shutting-down"
            } else {
                "run-interrupted"
            };
            self.expire_request_in_storage(
                &request_id,
                thread_id,
                run_id,
                json!({ "answered": false, "reason": reason }),
            )
            .await;
            if !record_options
                && let Err(err) = self
                    .storage
                    .scrub_pending_request_question_options(request_id.clone())
                    .await
            {
                debug!(request_id = %request_id.0, error = %err, "scrub private question options failed");
            }
            return Ok(QuestionResolution::cancelled(if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            }));
        }

        if let Some(hook) = state_hook {
            hook(InteractionWaitState::WaitingInput);
            wait_guard.arm_hook();
        }
        self.update_run_status_best_effort(run_id, RunStatus::WaitingInput)
            .await;

        let mut questions = request.questions;
        if !record_options {
            for question in &mut questions {
                question.options.clear();
            }
        }
        let event = match self
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::QuestionRequested {
                        request_id: request_id.clone(),
                        questions,
                    },
                )
                .with_attribution(attribution.clone()),
            )
            .await
        {
            Ok(event) => event,
            Err(err) => {
                let removed = wait_guard.remove_pending_now();
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "answered": false, "reason": "append-event-failed" }),
                    )
                    .await;
                }
                if !cancel.is_cancelled() && !self.is_shutting_down() {
                    self.update_run_status_best_effort(run_id, RunStatus::Running)
                        .await;
                }
                wait_guard.resume_now();
                return Err(err.into());
            }
        };
        self.broadcast_event(HostEvent::ThreadEvent { event });
        if let Ok(view) = record.to_view() {
            self.broadcast_event(HostEvent::RequestPending { request: view });
        }

        let resolution = tokio::select! {
            biased;
            res = &mut rx => {
                wait_guard.disarm_waiter();
                if cancel.is_cancelled() {
                    QuestionResolution::cancelled("run interrupted")
                } else if self.is_shutting_down() {
                    QuestionResolution::cancelled("host shutting down")
                } else {
                    match res {
                        Ok(answer) => answer,
                        Err(_) => QuestionResolution::cancelled("question channel closed"),
                    }
                }
            }
            Some(answers) = async {
                match workbench_answer {
                    Some(answer) => answer.await,
                    None => std::future::pending().await,
                }
            } => {
                self.answer_question(&request_id, answers).await?;
                rx.await.unwrap_or_else(|_| QuestionResolution::cancelled("question channel closed"))
            }
            () = cancel.cancelled() => {
                let removed = wait_guard.remove_pending_now();
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "answered": false, "reason": "run-interrupted" }),
                    )
                    .await;
                    if !record_options
                        && let Err(err) = self
                            .storage
                            .scrub_pending_request_question_options(request_id.clone())
                            .await
                    {
                        debug!(request_id = %request_id.0, error = %err, "scrub private question options failed");
                    }
                }
                QuestionResolution::cancelled("run interrupted")
            }
        };

        if !cancel.is_cancelled() && !self.is_shutting_down() {
            self.update_run_status_best_effort(run_id, RunStatus::Running)
                .await;
            wait_guard.resume_now();
        } else {
            wait_guard.disarm_hook();
        }

        Ok(resolution)
    }

    /// Resolves a pending tool approval request (`allow-once`, `allow-for-session`, or `deny`)
    /// and delivers the resolution to the waiting Agent turn.
    pub async fn respond_approval(
        &self,
        request_id: &RequestId,
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> Result<RequestActionState, ApprovalError> {
        self.respond_approval_with_input(request_id, decision, reason, None)
            .await
    }

    /// Resolves a pending tool approval request with an optional structured `updated_input`
    /// payload (e.g. `{ "excludedIndices": [1] }` for partial-exclusion KB batch diff approval).
    ///
    /// If `updated_input` is `None` and `reason` is a JSON object containing `excludedIndices`
    /// (or `updatedInput`), that structured payload is extracted automatically so clients bound to
    /// generated `RunRespondApprovalParams` remain 100% compatible without protocol breakage.
    pub async fn respond_approval_with_input(
        &self,
        request_id: &RequestId,
        decision: ApprovalDecision,
        reason: Option<String>,
        updated_input: Option<serde_json::Value>,
    ) -> Result<RequestActionState, ApprovalError> {
        let existing = self
            .storage
            .get_pending_request(request_id.clone())
            .await?
            .ok_or_else(|| ApprovalError::NotFound(request_id.clone()))?;

        if existing.kind != PendingRequestKind::Approval {
            return Err(ApprovalError::KindMismatch {
                request_id: request_id.clone(),
                expected: PendingRequestKind::Approval,
                found: existing.kind,
            });
        }

        if existing.status != PendingRequestStatus::Pending {
            return Ok(if existing.status == PendingRequestStatus::Orphaned {
                RequestActionState::Expired
            } else {
                RequestActionState::AlreadyHandled
            });
        }

        // Atomically transition `Pending -> InFlight` before mutating SQLite so:
        // 1. Concurrent double-responds immediately observe `InFlight` and return `AlreadyHandled`
        //    instead of racing into `expire_request_in_storage` and turning `Allow` into `Deny`.
        // 2. Transient `resolve_pending_request` errors can restore the live waiter without
        //    prematurely dropping `tx` and denying the waiting Agent.
        enum ClaimResult {
            Claimed(PendingWaiter),
            InFlight,
            Missing,
        }
        let claim = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.waiters.get_mut(request_id) {
                None => ClaimResult::Missing,
                Some(WaiterSlot::InFlight { .. }) => ClaimResult::InFlight,
                Some(slot @ WaiterSlot::Pending(_)) => {
                    let kind_ok = matches!(
                        slot,
                        WaiterSlot::Pending(PendingWaiter {
                            sender: WaiterSender::Approval(_),
                            ..
                        })
                    );
                    if !kind_ok {
                        return Err(ApprovalError::KindMismatch {
                            request_id: request_id.clone(),
                            expected: PendingRequestKind::Approval,
                            found: PendingRequestKind::Question,
                        });
                    }
                    let run_id = match slot {
                        WaiterSlot::Pending(w) => w.run_id.clone(),
                        WaiterSlot::InFlight { .. } => unreachable!(),
                    };
                    let prev = std::mem::replace(
                        slot,
                        WaiterSlot::InFlight {
                            run_id,
                            cancelled: false,
                        },
                    );
                    match prev {
                        WaiterSlot::Pending(w) => ClaimResult::Claimed(w),
                        WaiterSlot::InFlight { .. } => unreachable!(),
                    }
                }
            }
        };
        let waiter = match claim {
            ClaimResult::InFlight => return Ok(RequestActionState::AlreadyHandled),
            ClaimResult::Missing => {
                let after = self.storage.get_pending_request(request_id.clone()).await?;
                if let Some(rec) = after
                    && rec.status != PendingRequestStatus::Pending
                {
                    return Ok(if rec.status == PendingRequestStatus::Orphaned {
                        RequestActionState::Expired
                    } else {
                        RequestActionState::AlreadyHandled
                    });
                }
                self.expire_request_in_storage(
                    request_id,
                    &existing.thread_id,
                    &existing.run_id,
                    json!({ "decision": ApprovalDecision::Deny, "reason": "waiter no longer active" }),
                )
                .await;
                return Ok(RequestActionState::Expired);
            }
            ClaimResult::Claimed(w) => w,
        };
        let mut inflight_guard =
            InFlightWaiterGuard::new(Arc::clone(&self.state), request_id.clone());
        let is_closed = matches!(
            waiter.sender,
            WaiterSender::Approval(ref tx) if tx.is_closed()
        );
        if is_closed {
            inflight_guard.release_now();
            self.expire_request_in_storage(
                request_id,
                &existing.thread_id,
                &existing.run_id,
                json!({ "decision": ApprovalDecision::Deny, "reason": "waiter receiver dropped" }),
            )
            .await;
            return Ok(RequestActionState::Expired);
        }

        let payload_allows_session_grant = existing
            .to_view()
            .ok()
            .and_then(|v| v.approval)
            .map(|a| a.allows_session_grant)
            .unwrap_or(false);
        let final_decision = if decision == ApprovalDecision::AllowForSession
            && (!payload_allows_session_grant || !waiter.allows_session_grant)
        {
            ApprovalDecision::AllowOnce
        } else {
            decision
        };

        // Only a KB batch card accepts exclusions. A JSON-looking comment on an
        // unrelated approval must never replace the tool's input.
        let effective_updated_input = existing
            .to_view()
            .ok()
            .and_then(|v| v.approval)
            .filter(|approval| approval.tool_name == crate::kb::BUILTIN_TOOL_KB_PROPOSE_BATCH)
            .and_then(|_| {
                updated_input
                    .filter(|v| !v.is_null())
                    .or_else(|| extract_updated_input_from_reason(reason.as_deref()))
            });
        let mut persisted_resolution = json!({
            "decision": final_decision,
            "reason": reason,
        });
        if let Some(ref updated) = effective_updated_input {
            persisted_resolution["updatedInput"] = updated.clone();
        }
        let (outcome, still_active) = match self
            .storage
            .resolve_pending_request(request_id.clone(), persisted_resolution)
            .await
        {
            Ok(outcome) => {
                let waiter_closed = matches!(
                    waiter.sender,
                    WaiterSender::Approval(ref tx) if tx.is_closed()
                );
                let active = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let removed_active = matches!(
                        guard.waiters.remove(request_id),
                        Some(WaiterSlot::InFlight {
                            cancelled: false,
                            ..
                        })
                    );
                    !guard.shutting_down && removed_active && !waiter_closed
                };
                inflight_guard.disarm();
                (outcome, active)
            }
            Err(err) => {
                let waiter_closed = matches!(
                    waiter.sender,
                    WaiterSender::Approval(ref tx) if tx.is_closed()
                );
                let restored = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !guard.shutting_down
                        && !waiter_closed
                        && matches!(
                            guard.waiters.get(request_id),
                            Some(WaiterSlot::InFlight {
                                cancelled: false,
                                ..
                            })
                        )
                    {
                        guard
                            .waiters
                            .insert(request_id.clone(), WaiterSlot::Pending(waiter));
                        true
                    } else {
                        if matches!(
                            guard.waiters.get(request_id),
                            Some(WaiterSlot::InFlight { .. })
                        ) {
                            guard.waiters.remove(request_id);
                        }
                        false
                    }
                };
                inflight_guard.disarm();
                if !restored && waiter_closed {
                    self.expire_request_in_storage(
                        request_id,
                        &existing.thread_id,
                        &existing.run_id,
                        json!({ "decision": ApprovalDecision::Deny, "reason": "waiter receiver dropped" }),
                    )
                    .await;
                }
                return Err(err.into());
            }
        };

        if outcome.state != RequestActionState::Applied {
            return Ok(outcome.state);
        }
        if !still_active {
            // Shutdown or `cancel_run_requests` evicted the `InFlight` slot while DB commit was in
            // flight; never deliver an `Allow` decision to a cancelling/shutting-down turn.
            self.broadcast_event(HostEvent::RequestResolved {
                request_id: request_id.clone(),
                thread_id: outcome.record.thread_id.clone(),
                run_id: outcome.record.run_id.clone(),
                state: RequestActionState::Expired,
            });
            return Ok(RequestActionState::Expired);
        }

        let updated_permissions =
            if final_decision == ApprovalDecision::AllowForSession && waiter.allows_session_grant {
                waiter.permission_suggestions
            } else {
                None
            };
        let resolution = ApprovalResolution {
            decision: final_decision,
            reason,
            updated_permissions,
            updated_input: effective_updated_input,
            auto_approved: false,
        };
        let WaiterSender::Approval(tx) = waiter.sender else {
            unreachable!("validated approval waiter kind under lock");
        };
        if tx.send(resolution).is_err() {
            debug!(
                request_id = %request_id.0,
                "approval waiter receiver already dropped before response delivery"
            );
            self.broadcast_event(HostEvent::RequestResolved {
                request_id: request_id.clone(),
                thread_id: outcome.record.thread_id.clone(),
                run_id: outcome.record.run_id.clone(),
                state: RequestActionState::Expired,
            });
            return Ok(RequestActionState::Expired);
        }

        match self
            .storage
            .append_event(NewThreadEvent::new(
                outcome.record.thread_id.clone(),
                Some(outcome.record.run_id.clone()),
                ThreadEventPayload::ApprovalResolved {
                    request_id: request_id.clone(),
                    decision: final_decision,
                },
            ))
            .await
        {
            Ok(event) => self.broadcast_event(HostEvent::ThreadEvent { event }),
            Err(err) => warn!(
                request_id = %request_id.0,
                error = %err,
                "failed to append ApprovalResolved thread event after committing pending_request"
            ),
        }
        self.broadcast_event(HostEvent::RequestResolved {
            request_id: request_id.clone(),
            thread_id: outcome.record.thread_id.clone(),
            run_id: outcome.record.run_id.clone(),
            state: RequestActionState::Applied,
        });

        Ok(RequestActionState::Applied)
    }

    /// Resolves a pending interactive question request (`AskUserQuestion`) and delivers the
    /// user's structured answers to the waiting Agent turn.
    pub async fn answer_question(
        &self,
        request_id: &RequestId,
        answers: Vec<QuestionAnswer>,
    ) -> Result<RequestActionState, ApprovalError> {
        let existing = self
            .storage
            .get_pending_request(request_id.clone())
            .await?
            .ok_or_else(|| ApprovalError::NotFound(request_id.clone()))?;

        if existing.kind != PendingRequestKind::Question {
            return Err(ApprovalError::KindMismatch {
                request_id: request_id.clone(),
                expected: PendingRequestKind::Question,
                found: existing.kind,
            });
        }

        if existing.status != PendingRequestStatus::Pending {
            return Ok(if existing.status == PendingRequestStatus::Orphaned {
                RequestActionState::Expired
            } else {
                RequestActionState::AlreadyHandled
            });
        }

        enum ClaimResult {
            Claimed(PendingWaiter),
            InFlight,
            Missing,
        }
        let claim = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.waiters.get_mut(request_id) {
                None => ClaimResult::Missing,
                Some(WaiterSlot::InFlight { .. }) => ClaimResult::InFlight,
                Some(slot @ WaiterSlot::Pending(_)) => {
                    let kind_ok = matches!(
                        slot,
                        WaiterSlot::Pending(PendingWaiter {
                            sender: WaiterSender::Question(_),
                            ..
                        })
                    );
                    if !kind_ok {
                        return Err(ApprovalError::KindMismatch {
                            request_id: request_id.clone(),
                            expected: PendingRequestKind::Question,
                            found: PendingRequestKind::Approval,
                        });
                    }
                    let run_id = match slot {
                        WaiterSlot::Pending(w) => w.run_id.clone(),
                        WaiterSlot::InFlight { .. } => unreachable!(),
                    };
                    let prev = std::mem::replace(
                        slot,
                        WaiterSlot::InFlight {
                            run_id,
                            cancelled: false,
                        },
                    );
                    match prev {
                        WaiterSlot::Pending(w) => ClaimResult::Claimed(w),
                        WaiterSlot::InFlight { .. } => unreachable!(),
                    }
                }
            }
        };
        let waiter = match claim {
            ClaimResult::InFlight => return Ok(RequestActionState::AlreadyHandled),
            ClaimResult::Missing => {
                let after = self.storage.get_pending_request(request_id.clone()).await?;
                if let Some(rec) = after
                    && rec.status != PendingRequestStatus::Pending
                {
                    return Ok(if rec.status == PendingRequestStatus::Orphaned {
                        RequestActionState::Expired
                    } else {
                        RequestActionState::AlreadyHandled
                    });
                }
                self.expire_request_in_storage(
                    request_id,
                    &existing.thread_id,
                    &existing.run_id,
                    json!({ "answered": false, "reason": "waiter no longer active" }),
                )
                .await;
                return Ok(RequestActionState::Expired);
            }
            ClaimResult::Claimed(w) => w,
        };
        let mut inflight_guard =
            InFlightWaiterGuard::new(Arc::clone(&self.state), request_id.clone());
        let is_closed = matches!(
            waiter.sender,
            WaiterSender::Question(ref tx) if tx.is_closed()
        );
        if is_closed {
            inflight_guard.release_now();
            self.expire_request_in_storage(
                request_id,
                &existing.thread_id,
                &existing.run_id,
                json!({ "answered": false, "reason": "waiter receiver dropped" }),
            )
            .await;
            return Ok(RequestActionState::Expired);
        }

        let is_private_picker = waiter.scrub_options_on_finish
            || crate::storage::payload_has_private_chrome_picker(&existing.payload)
            || answers
                .iter()
                .any(|a| crate::storage::is_private_chrome_picker_question_id(&a.question_id));

        // Never persist or broadcast host Chrome tab titles/URLs selected by the user; keep the
        // real selection strictly in memory for the waiting desktop picker.
        let persisted_answers: Vec<QuestionAnswer> = if is_private_picker {
            answers
                .iter()
                .map(|a| QuestionAnswer {
                    question_id: a.question_id.clone(),
                    selected: a
                        .selected
                        .iter()
                        .map(|choice| {
                            if choice == "取消接入" {
                                choice.clone()
                            } else {
                                "已选择桌面浏览器标签页".to_owned()
                            }
                        })
                        .collect(),
                    custom_text: None,
                })
                .collect()
        } else {
            answers.clone()
        };

        let (outcome, still_active) = match self
            .storage
            .resolve_pending_request(
                request_id.clone(),
                json!({
                    "answered": true,
                    "answers": persisted_answers,
                }),
            )
            .await
        {
            Ok(outcome) => {
                let waiter_closed = matches!(
                    waiter.sender,
                    WaiterSender::Question(ref tx) if tx.is_closed()
                );
                let active = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    let removed_active = matches!(
                        guard.waiters.remove(request_id),
                        Some(WaiterSlot::InFlight {
                            cancelled: false,
                            ..
                        })
                    );
                    !guard.shutting_down && removed_active && !waiter_closed
                };
                inflight_guard.disarm();
                (outcome, active)
            }
            Err(err) => {
                let waiter_closed = matches!(
                    waiter.sender,
                    WaiterSender::Question(ref tx) if tx.is_closed()
                );
                let restored = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if !guard.shutting_down
                        && !waiter_closed
                        && matches!(
                            guard.waiters.get(request_id),
                            Some(WaiterSlot::InFlight {
                                cancelled: false,
                                ..
                            })
                        )
                    {
                        guard
                            .waiters
                            .insert(request_id.clone(), WaiterSlot::Pending(waiter));
                        true
                    } else {
                        if matches!(
                            guard.waiters.get(request_id),
                            Some(WaiterSlot::InFlight { .. })
                        ) {
                            guard.waiters.remove(request_id);
                        }
                        false
                    }
                };
                inflight_guard.disarm();
                if !restored && waiter_closed {
                    self.expire_request_in_storage(
                        request_id,
                        &existing.thread_id,
                        &existing.run_id,
                        json!({ "answered": false, "reason": "waiter receiver dropped" }),
                    )
                    .await;
                }
                return Err(err.into());
            }
        };

        if outcome.state != RequestActionState::Applied {
            return Ok(outcome.state);
        }
        if !still_active {
            self.broadcast_event(HostEvent::RequestResolved {
                request_id: request_id.clone(),
                thread_id: outcome.record.thread_id.clone(),
                run_id: outcome.record.run_id.clone(),
                state: RequestActionState::Expired,
            });
            return Ok(RequestActionState::Expired);
        }

        let WaiterSender::Question(tx) = waiter.sender else {
            unreachable!("validated question waiter kind under lock");
        };
        if tx
            .send(QuestionResolution::answered(answers.clone()))
            .is_err()
        {
            debug!(
                request_id = %request_id.0,
                "question waiter receiver already dropped before answer delivery"
            );
            self.broadcast_event(HostEvent::RequestResolved {
                request_id: request_id.clone(),
                thread_id: outcome.record.thread_id.clone(),
                run_id: outcome.record.run_id.clone(),
                state: RequestActionState::Expired,
            });
            return Ok(RequestActionState::Expired);
        }

        if is_private_picker
            && let Err(err) = self
                .storage
                .scrub_pending_request_question_options(request_id.clone())
                .await
        {
            debug!(request_id = %request_id.0, error = %err, "scrub private question options failed");
        }

        match self
            .storage
            .append_event(NewThreadEvent::new(
                outcome.record.thread_id.clone(),
                Some(outcome.record.run_id.clone()),
                ThreadEventPayload::QuestionAnswered {
                    request_id: request_id.clone(),
                    answers: persisted_answers,
                },
            ))
            .await
        {
            Ok(event) => self.broadcast_event(HostEvent::ThreadEvent { event }),
            Err(err) => warn!(
                request_id = %request_id.0,
                error = %err,
                "failed to append QuestionAnswered thread event after committing pending_request"
            ),
        }
        self.broadcast_event(HostEvent::RequestResolved {
            request_id: request_id.clone(),
            thread_id: outcome.record.thread_id.clone(),
            run_id: outcome.record.run_id.clone(),
            state: RequestActionState::Applied,
        });

        Ok(RequestActionState::Applied)
    }

    /// Safely rejects and unblocks all pending approval/question requests belonging to `run_id`.
    pub async fn cancel_run_requests(&self, run_id: &RunId, reason: &str) -> usize {
        let drained: Vec<(RequestId, PendingWaiter)> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matching_ids: Vec<RequestId> = guard
                .waiters
                .iter()
                .filter(|(_, slot)| match slot {
                    WaiterSlot::Pending(w) => w.run_id == *run_id,
                    WaiterSlot::InFlight { run_id: rid, .. } => *rid == *run_id,
                })
                .map(|(id, _)| id.clone())
                .collect();
            let mut removed = Vec::with_capacity(matching_ids.len());
            for id in matching_ids {
                if let Some(WaiterSlot::Pending(waiter)) = guard.waiters.remove(&id) {
                    removed.push((id, waiter));
                }
            }
            removed
        };

        let count = drained.len();
        self.reject_drained_waiters(drained, reason).await;
        count
    }

    /// Marks the bridge as shutting down and immediately rejects ALL pending approval/question
    /// requests across the entire host so no Agent turn can hang during shutdown (RFC 02 §6).
    pub async fn shutdown_reject_all(&self, reason: &str) -> usize {
        let drained: Vec<(RequestId, PendingWaiter)> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.shutting_down = true;
            guard
                .waiters
                .drain()
                .filter_map(|(id, slot)| match slot {
                    WaiterSlot::Pending(w) => Some((id, w)),
                    WaiterSlot::InFlight { .. } => None,
                })
                .collect()
        };

        let count = drained.len();
        self.reject_drained_waiters(drained, reason).await;
        count
    }

    async fn reject_drained_waiters(&self, drained: Vec<(RequestId, PendingWaiter)>, reason: &str) {
        // Wake all blocked oneshot receivers BEFORE performing any async storage updates so
        // waiting Agent tasks unblock immediately with zero risk of stalling on DB I/O.
        let mut to_expire = Vec::with_capacity(drained.len());
        for (request_id, waiter) in drained {
            let resolution_json = match waiter.sender {
                WaiterSender::Approval(tx) => {
                    if tx.send(ApprovalResolution::denied(reason)).is_err() {
                        debug!(
                            request_id = %request_id.0,
                            "approval waiter already dropped during rejection"
                        );
                    }
                    json!({ "decision": ApprovalDecision::Deny, "reason": reason })
                }
                WaiterSender::Question(tx) => {
                    if tx.send(QuestionResolution::cancelled(reason)).is_err() {
                        debug!(
                            request_id = %request_id.0,
                            "question waiter already dropped during rejection"
                        );
                    }
                    json!({ "answered": false, "reason": reason })
                }
            };
            to_expire.push((
                request_id,
                waiter.thread_id,
                waiter.run_id,
                resolution_json,
                waiter.scrub_options_on_finish,
            ));
        }

        for (request_id, thread_id, run_id, resolution_json, scrub_options) in to_expire {
            self.expire_request_in_storage(&request_id, &thread_id, &run_id, resolution_json)
                .await;
            if scrub_options
                && let Err(err) = self
                    .storage
                    .scrub_pending_request_question_options(request_id.clone())
                    .await
            {
                debug!(request_id = %request_id.0, error = %err, "scrub private question options failed");
            }
        }
    }

    async fn expire_request_in_storage(
        &self,
        request_id: &RequestId,
        thread_id: &ThreadId,
        run_id: &RunId,
        resolution_json: serde_json::Value,
    ) {
        match self
            .storage
            .resolve_pending_request(request_id.clone(), resolution_json)
            .await
        {
            Ok(outcome) if outcome.state == RequestActionState::Applied => {
                self.broadcast_event(HostEvent::RequestResolved {
                    request_id: request_id.clone(),
                    thread_id: thread_id.clone(),
                    run_id: run_id.clone(),
                    state: RequestActionState::Expired,
                });
            }
            Ok(_) => {}
            Err(err) => {
                debug!(
                    request_id = %request_id.0,
                    error = %err,
                    "best-effort pending_request cleanup failed"
                );
            }
        }
    }

    async fn update_run_status_best_effort(&self, run_id: &RunId, status: RunStatus) {
        if let Err(err) = self
            .storage
            .update_run_status(
                run_id.clone(),
                RunStatusUpdate {
                    status,
                    completed_at: None,
                    error_code: None,
                    error_message: None,
                    checkpoint_id: None,
                },
            )
            .await
        {
            warn!(
                run_id = %run_id.0,
                status = ?status,
                error = %err,
                "failed to persist run status transition around pending request"
            );
        }
    }

    fn broadcast_event(&self, event: HostEvent) {
        if self.events_tx.send(event).is_err() {
            debug!("no active host event subscribers for approval bridge event");
        }
    }
}

/// Extracts an optional structured `updatedInput` JSON object when encoded inside a JSON `reason`
/// string (e.g. `{"excludedIndices":[1]}` or `{"updatedInput":{"excludedIndices":[1]}}`),
/// enabling strongly-typed `RunRespondApprovalParams` clients to pass partial batch exclusions
/// without mutating the wire schema.
fn extract_updated_input_from_reason(reason: Option<&str>) -> Option<serde_json::Value> {
    let trimmed = reason?.trim();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    let obj = parsed.as_object()?;
    if let Some(nested) = obj.get("updatedInput").or_else(|| obj.get("updated_input"))
        && nested.is_object()
    {
        return Some(nested.clone());
    }
    if obj.contains_key("excludedIndices") || obj.contains_key("excluded_indices") {
        return Some(parsed);
    }
    None
}

struct RunInteractionHandle {
    bridge: ApprovalBridge,
    thread_id: ThreadId,
    run_id: RunId,
    attribution: ItemAttribution,
    cancel: CancelSignal,
    state_hook: Option<InteractionStateHook>,
    has_policy: bool,
}

impl Drop for RunInteractionHandle {
    fn drop(&mut self) {
        let mut guard = self
            .bridge
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.state_hook.is_some() {
            guard.run_hooks.remove(&self.run_id);
        }
        if self.has_policy {
            guard.run_policies.remove(&self.run_id);
        }
        guard.run_builtin_mcp_servers.remove(&self.run_id);
    }
}

impl AgentInteractionHandler for RunInteractionHandle {
    fn register_builtin_mcp_bridge_server(&self, server_name: Option<String>) {
        self.bridge
            .register_builtin_mcp_bridge_server(&self.run_id, server_name);
    }

    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async move {
            self.bridge
                .request_approval(
                    &self.thread_id,
                    &self.run_id,
                    &self.attribution,
                    request,
                    &self.cancel,
                    self.state_hook.as_ref(),
                )
                .await
                .map_err(|err| AgentError::Internal {
                    message: err.to_string(),
                })
        })
    }

    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async move {
            self.bridge
                .request_question(
                    &self.thread_id,
                    &self.run_id,
                    &self.attribution,
                    request,
                    &self.cancel,
                    self.state_hook.as_ref(),
                )
                .await
                .map_err(|err| AgentError::Internal {
                    message: err.to_string(),
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_approved_tool_matcher_accepts_thread_read_variants_and_rejects_others() {
        // Without a registered session bridge (`None`), NO `thread_read` variant auto-approves!
        assert!(!is_auto_approved_tool_for_bridge("thread_read", None));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode-mcp-bridge__thread_read",
            None
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode_bot_pigcode-mcp-bridge__thread_read",
            None
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode_mcp_pigcode-mcp-bridge__thread_read",
            None
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode__thread_read",
            None
        ));

        // With canonical `pigcode-mcp-bridge` registered (Claude / ACP / non-colliding Codex):
        // ONLY exact canonical server matches; Codex alias shapes and legacy `pigcode` are rejected!
        assert!(is_auto_approved_tool("thread_read"));
        assert!(is_auto_approved_tool("THREAD_READ"));
        assert!(is_auto_approved_tool(
            "mcp__pigcode-mcp-bridge__thread_read"
        ));
        assert!(!is_auto_approved_tool("mcp__pigcode__thread_read"));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode_bot_pigcode-mcp-bridge__thread_read"
        ));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode_mcp_pigcode-mcp-bridge__thread_read"
        ));
        assert!(!is_auto_approved_tool("mcp__evil__thread_read"));
        assert!(!is_auto_approved_tool("mcp__third_party__thread_read"));

        // With a Codex collision-isolated alias registered (`pigcode_bot_pigcode-mcp-bridge_2`):
        // ONLY that exact registered alias auto-approves; colliding canonical & `_1` names are rejected!
        let codex_alias = Some("pigcode_bot_pigcode-mcp-bridge_2");
        assert!(is_auto_approved_tool_for_bridge(
            "mcp__pigcode_bot_pigcode-mcp-bridge_2__thread_read",
            codex_alias
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode-mcp-bridge__thread_read",
            codex_alias
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode_bot_pigcode-mcp-bridge__thread_read",
            codex_alias
        ));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode_mcp_pigcode-mcp-bridge__thread_read",
            codex_alias
        ));

        assert!(is_auto_approved_tool("delegate_task"));
        assert!(is_auto_approved_tool(
            "mcp__pigcode-orchestrator__delegate_task"
        ));
        assert!(is_auto_approved_tool(
            "pigcode-orchestrator/orchestrator_capabilities"
        ));
        assert!(!is_auto_approved_tool("mcp__evil__delegate_task"));
        assert!(!is_auto_approved_tool("evil.delegate_task"));
        assert!(!is_auto_approved_tool("evil/task_status"));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode-mcp-bridge__bot_item_ask"
        ));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode-mcp-bridge__bot_routine_manage"
        ));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode-mcp-bridge__bot_memory_propose"
        ));
        assert!(!is_auto_approved_tool("mcp__evil__bot_item_ask"));
        assert!(!is_auto_approved_tool("bot_item_ask"));
        assert!(is_auto_approved_tool("kb_list"));
        assert!(is_auto_approved_tool("kb_search"));
        assert!(is_auto_approved_tool("kb_read_note"));
        assert!(is_auto_approved_tool("kb_graph_neighbors"));
        assert!(is_auto_approved_tool("kb_query_view"));
        assert!(is_auto_approved_tool("mcp__pigcode-mcp-bridge__kb_search"));
        assert!(!is_auto_approved_tool("mcp__pigcode__kb_search"));
        assert!(!is_auto_approved_tool_for_bridge("kb_search", None));
        assert!(!is_auto_approved_tool_for_bridge(
            "mcp__pigcode-mcp-bridge__kb_search",
            codex_alias
        ));
        assert!(is_auto_approved_tool_for_bridge(
            "mcp__pigcode_bot_pigcode-mcp-bridge_2__kb_search",
            codex_alias
        ));
        assert!(!is_auto_approved_tool(
            "mcp__pigcode-mcp-bridge__kb_write_note"
        ));
        assert!(!is_auto_approved_tool("kb_write_note"));
        assert!(!is_auto_approved_tool("kb_propose_batch"));
        assert!(!is_auto_approved_tool("kb_rename_note"));
        assert!(!is_auto_approved_tool("kb_delete_note"));
        assert!(!is_auto_approved_tool("kb_upsert_schema"));
        assert!(!is_auto_approved_tool("bash"));
        assert!(!is_auto_approved_tool("thread_read_write"));
        assert!(!is_auto_approved_tool("read_file"));
        assert!(!is_auto_approved_tool("builtin:computer-use"));
        assert!(!is_auto_approved_tool("builtin:browser-use"));
    }

    #[tokio::test]
    async fn host_tool_approval_and_question_bridge_end_to_end_and_pause_run_hook() {
        use crate::storage::{NewAgentSession, NewProject, NewRun, NewThread};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let storage = StorageHandle::open(":memory:").expect("open in-memory db");
        let project = storage
            .create_project(NewProject {
                id: None,
                name: "p0".to_owned(),
                root_path: "/tmp".to_owned(),
                created_at: None,
            })
            .await
            .expect("create project");
        let thread = storage
            .create_thread(NewThread {
                id: None,
                project_id: project.id,
                parent_thread_id: None,
                worktree_id: None,
                title: "host-approval".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: pigcode_protocol::PermissionMode::FullAccess,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create thread");
        let sess = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: thread.id.clone(),
                agent_id: "claude".to_owned(),
                instance_id: None,
                native_session_id: None,
                cwd: "/tmp".to_owned(),
                status: crate::storage::AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .expect("create session");
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: thread.id.clone(),
                agent_session_id: sess.id,
                status: RunStatus::Running,
                started_at: None,
            })
            .await
            .expect("create run");

        let (events_tx, mut events_rx) = broadcast::channel(32);
        let bridge = ApprovalBridge::new(storage.clone(), events_tx);
        let (_ctrl, cancel) = CancelSignal::channel();
        let pause_count = Arc::new(AtomicUsize::new(0));
        let resume_count = Arc::new(AtomicUsize::new(0));
        let hook_p = Arc::clone(&pause_count);
        let hook_r = Arc::clone(&resume_count);
        let _run_handle = bridge.for_run(
            thread.id.clone(),
            run.id.clone(),
            ItemAttribution::default(),
            cancel.clone(),
            Some(Arc::new(move |state| match state {
                InteractionWaitState::WaitingApproval | InteractionWaitState::WaitingInput => {
                    hook_p.fetch_add(1, Ordering::AcqRel);
                }
                InteractionWaitState::Resumed => {
                    hook_r.fetch_add(1, Ordering::AcqRel);
                }
            })),
        );

        // 1. Host tool approval card works even when thread is in `FullAccess`.
        let bridge_a = bridge.clone();
        let tid_a = thread.id.clone();
        let rid_a = run.id.clone();
        let cancel_a = cancel.clone();
        let waiter = tokio::spawn(async move {
            bridge_a
                .request_host_tool_approval(
                    &tid_a,
                    &rid_a,
                    ApprovalPayload {
                        tool_name: "builtin:computer-use".to_owned(),
                        summary: Some("点击系统弹窗按钮".to_owned()),
                        command: None,
                        input: Some(json!({ "action": "click", "x": 120, "y": 240 })),
                        risk_level: Some("high".to_owned()),
                        allows_session_grant: false,
                    },
                    None,
                    &cancel_a,
                )
                .await
        });

        let req_id = loop {
            match events_rx.recv().await.expect("recv event") {
                HostEvent::RequestPending { request } => break request.id,
                _ => continue,
            }
        };
        let state = bridge
            .respond_approval(&req_id, ApprovalDecision::AllowOnce, None)
            .await
            .expect("respond approval");
        assert_eq!(state, RequestActionState::Applied);
        let res = waiter.await.expect("join").expect("approval ok");
        assert_eq!(res.decision, ApprovalDecision::AllowOnce);
        assert!(!res.auto_approved);

        // 2. Host question card works through the exact same bridge & pauses stall hook.
        let bridge_q = bridge.clone();
        let tid_q = thread.id.clone();
        let rid_q = run.id.clone();
        let cancel_q = cancel.clone();
        let q_waiter = tokio::spawn(async move {
            bridge_q
                .request_host_question(
                    &tid_q,
                    &rid_q,
                    vec![QuestionItem {
                        id: "q1".to_owned(),
                        question: "确认继续提交表单吗？".to_owned(),
                        header: Some("确认".to_owned()),
                        multi_select: false,
                        options: Vec::new(),
                    }],
                    None,
                    &cancel_q,
                )
                .await
        });
        let q_req_id = loop {
            match events_rx.recv().await.expect("recv event") {
                HostEvent::RequestPending { request } => break request.id,
                _ => continue,
            }
        };
        let q_state = bridge
            .answer_question(
                &q_req_id,
                vec![QuestionAnswer {
                    question_id: "q1".to_owned(),
                    selected: vec!["确认".to_owned()],
                    custom_text: None,
                }],
            )
            .await
            .expect("answer question");
        assert_eq!(q_state, RequestActionState::Applied);
        let q_res = q_waiter.await.expect("join").expect("question ok");
        assert_eq!(q_res.answers.len(), 1);
        assert_eq!(pause_count.load(Ordering::Acquire), 2);
        assert_eq!(resume_count.load(Ordering::Acquire), 2);

        storage.shutdown().await.expect("shutdown storage");
    }

    #[tokio::test]
    async fn round10_approval_post_insert_cancel_race_and_dropped_waiter_delivery() {
        use crate::storage::{NewAgentSession, NewProject, NewRun, NewThread};

        let storage = StorageHandle::open(":memory:").expect("open in-memory storage");
        let project = storage
            .create_project(NewProject {
                id: None,
                name: "r10-approval".to_owned(),
                root_path: "/tmp".to_owned(),
                created_at: None,
            })
            .await
            .expect("create project");
        let thread = storage
            .create_thread(NewThread {
                id: None,
                project_id: project.id,
                parent_thread_id: None,
                worktree_id: None,
                title: "r10-approval".to_owned(),
                default_agent_id: "claude".to_owned(),
                default_instance_id: None,
                permission_mode: pigcode_protocol::PermissionMode::ApprovalRequired,
                plan_mode: false,
                pinned: false,
                created_at: None,
            })
            .await
            .expect("create thread");
        let sess = storage
            .create_agent_session(NewAgentSession {
                id: None,
                thread_id: thread.id.clone(),
                agent_id: "claude".to_owned(),
                instance_id: None,
                native_session_id: None,
                cwd: "/tmp".to_owned(),
                status: crate::storage::AgentSessionStatus::Active,
                created_at: None,
            })
            .await
            .expect("create session");
        let run = storage
            .create_run(NewRun {
                id: None,
                thread_id: thread.id.clone(),
                agent_session_id: sess.id,
                status: RunStatus::Running,
                started_at: None,
            })
            .await
            .expect("create run");

        let (events_tx, mut events_rx) = broadcast::channel(32);
        let bridge = ApprovalBridge::new(storage.clone(), events_tx);

        // 1. R9-P2-1 / R10-P2-10: Post-`create_pending_request` cancel race!
        // Hold the SQLite actor thread busy while `request_approval` queues `create_pending_request`,
        // cancel the signal BEFORE releasing the barrier so `create_pending_request` succeeds while
        // `cancel.is_cancelled() == true`, directly exercising lines 615-634.
        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let storage_barrier = storage.clone();
        let barrier_task = tokio::spawn(async move {
            storage_barrier
                .run(move |_conn| {
                    entered_tx.send(()).expect("signal barrier entered");
                    release_rx.recv().expect("wait barrier release");
                    Ok(())
                })
                .await
                .expect("barrier run");
        });
        // Wait until the SQLite actor is definitely inside the barrier closure.
        tokio::task::spawn_blocking(move || entered_rx.recv().expect("entered barrier"))
            .await
            .expect("join entered");

        let (cancel_ctrl, cancel_sig) = CancelSignal::channel();
        let handler = bridge.for_run(
            thread.id.clone(),
            run.id.clone(),
            ItemAttribution::default(),
            cancel_sig,
            None,
        );
        let req_task = tokio::spawn(async move {
            handler
                .request_approval(ApprovalRequest {
                    agent_request_id: None,
                    payload: ApprovalPayload {
                        tool_name: "Bash".to_owned(),
                        summary: Some("echo r10".to_owned()),
                        command: Some("echo r10".to_owned()),
                        input: None,
                        risk_level: Some("high".to_owned()),
                        allows_session_grant: false,
                    },
                    permission_suggestions: None,
                    is_mode_switch: false,
                    forbid_auto_approve: true,
                })
                .await
        });
        // Give `req_task` a beat to pass the pre-insert `cancel.is_cancelled()` check and enqueue
        // `create_pending_request` behind our SQLite actor barrier.
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        cancel_ctrl.cancel();
        release_tx.send(()).expect("release barrier");
        barrier_task.await.expect("barrier done");
        let res = req_task.await.expect("join req").expect("approval result");
        assert!(
            !res.is_allowed(),
            "R9-P2-1: cancelled approval must return Deny"
        );
        let mut saw_pending_broadcast = false;
        while let Ok(evt) = events_rx.try_recv() {
            if matches!(evt, HostEvent::RequestPending { .. }) {
                saw_pending_broadcast = true;
            }
        }
        assert!(
            !saw_pending_broadcast,
            "R9-P2-1: post-insert cancel guard must NEVER broadcast RequestPending"
        );
        let remaining_pending = storage
            .list_pending_requests(Some(thread.id.clone()), Some(PendingRequestStatus::Pending))
            .await
            .expect("list pending");
        assert!(
            remaining_pending.is_empty(),
            "R9-P2-1: post-insert cancel guard must expire the SQLite row immediately"
        );
        let run_after = storage
            .get_run(run.id.clone())
            .await
            .expect("get run")
            .expect("run exists");
        assert_ne!(
            run_after.status,
            RunStatus::WaitingApproval,
            "R9-P2-1: cancelled approval must not flip run status to WaitingApproval"
        );

        // 2. R9-P2-1 / R10-P2-10: Dropped waiter receiver in `respond_approval` and `answer_question`
        //    must return `Expired`, broadcast `RequestResolved { state: Expired }`, and NOT append
        //    `ApprovalResolved` / `QuestionAnswered` thread events.
        let dropped_approval = storage
            .create_pending_request(NewPendingRequest {
                id: Some(RequestId("req_r10_dropped_approval".to_owned())),
                thread_id: thread.id.clone(),
                run_id: run.id.clone(),
                agent_request_id: None,
                kind: PendingRequestKind::Approval,
                payload: serde_json::to_value(&ApprovalPayload {
                    tool_name: "Bash".to_owned(),
                    summary: None,
                    command: Some("echo hi".to_owned()),
                    input: None,
                    risk_level: None,
                    allows_session_grant: false,
                })
                .unwrap(),
                created_at: None,
            })
            .await
            .expect("create approval row");
        {
            let (tx, rx) = oneshot::channel();
            drop(rx);
            let mut guard = bridge.state.lock().unwrap();
            guard.waiters.insert(
                dropped_approval.id.clone(),
                WaiterSlot::Pending(PendingWaiter {
                    thread_id: thread.id.clone(),
                    run_id: run.id.clone(),
                    permission_suggestions: None,
                    scrub_options_on_finish: false,
                    allows_session_grant: false,
                    sender: WaiterSender::Approval(tx),
                }),
            );
        }
        let events_before = storage
            .history_events(thread.id.clone(), None, Some(100))
            .await
            .expect("events before")
            .events
            .len();
        let app_state = bridge
            .respond_approval(&dropped_approval.id, ApprovalDecision::AllowOnce, None)
            .await
            .expect("respond dropped approval");
        assert_eq!(
            app_state,
            RequestActionState::Expired,
            "R9-P2-1: respond_approval with dropped waiter receiver must return Expired, not Applied"
        );
        let events_after_app = storage
            .history_events(thread.id.clone(), None, Some(100))
            .await
            .expect("events after")
            .events
            .len();
        assert_eq!(
            events_before, events_after_app,
            "R9-P2-1: respond_approval with dropped waiter must NOT append ApprovalResolved event"
        );

        let dropped_question = storage
            .create_pending_request(NewPendingRequest {
                id: Some(RequestId("req_r10_dropped_question".to_owned())),
                thread_id: thread.id.clone(),
                run_id: run.id.clone(),
                agent_request_id: None,
                kind: PendingRequestKind::Question,
                payload: serde_json::to_value(vec![QuestionItem {
                    id: "q1".to_owned(),
                    question: "继续吗？".to_owned(),
                    header: None,
                    multi_select: false,
                    options: Vec::new(),
                }])
                .unwrap(),
                created_at: None,
            })
            .await
            .expect("create question row");
        {
            let (tx, rx) = oneshot::channel();
            drop(rx);
            let mut guard = bridge.state.lock().unwrap();
            guard.waiters.insert(
                dropped_question.id.clone(),
                WaiterSlot::Pending(PendingWaiter {
                    thread_id: thread.id.clone(),
                    run_id: run.id.clone(),
                    permission_suggestions: None,
                    scrub_options_on_finish: false,
                    allows_session_grant: false,
                    sender: WaiterSender::Question(tx),
                }),
            );
        }
        let q_state = bridge
            .answer_question(
                &dropped_question.id,
                vec![QuestionAnswer {
                    question_id: "q1".to_owned(),
                    selected: vec!["是".to_owned()],
                    custom_text: None,
                }],
            )
            .await
            .expect("answer dropped question");
        assert_eq!(
            q_state,
            RequestActionState::Expired,
            "R9-P2-1: answer_question with dropped waiter receiver must return Expired, not Applied"
        );
        let events_after_q = storage
            .history_events(thread.id.clone(), None, Some(100))
            .await
            .expect("events after q")
            .events
            .len();
        assert_eq!(
            events_before, events_after_q,
            "R9-P2-1: answer_question with dropped waiter must NOT append QuestionAnswered event"
        );
        let mut saw_expired_app = false;
        let mut saw_expired_q = false;
        while let Ok(evt) = events_rx.try_recv() {
            if let HostEvent::RequestResolved {
                request_id, state, ..
            } = evt
            {
                if request_id == dropped_approval.id && state == RequestActionState::Expired {
                    saw_expired_app = true;
                }
                if request_id == dropped_question.id && state == RequestActionState::Expired {
                    saw_expired_q = true;
                }
            }
        }
        assert!(
            saw_expired_app && saw_expired_q,
            "R9-P2-1: both dropped-waiter deliveries must broadcast RequestResolved(Expired)"
        );

        storage.shutdown().await.expect("shutdown storage");
    }
}
