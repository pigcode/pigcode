//! Host-side cross-agent subagent delegation subsystem:
//! - [`DelegationService`] executing the 5 MCP orchestration tools (`orchestrator_capabilities`,
//!   `delegate_task`, `task_status`, `task_cancel`, `child_question_respond`)
//! - Strict permission monotonicity, hard nesting depth cap, human-only approval boundary,
//!   isolated Git worktree + Base Drift inspection, and uninterruptible `wait -> always` wake upgrade
//! - [`DelegationReactor`] handling child settlement, cohort-batched parent wakeup, silent/error
//!   failure synthesis, and child question routing
//! - [`DelegationSubsystem`] mounting thread-stable MCP subroutes on [`McpBridgeHandle`]

pub mod instructions;
pub mod mcp_handler;
pub mod policy;
pub mod reactor;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_protocol::{
    DelegatedTaskStatus, DelegatedTaskWorkState, HostEvent, HostId, PendingRequestKind,
    PermissionMode, QuestionAnswer, RequestId, RunId, RunStatus, ThreadEventPayload, ThreadId,
    WorktreeId,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::agents::adapter::{AgentLaunchConfig, BoxFuture};
use crate::agents::mcp_bridge::{
    McpBridgeError, McpBridgeHandle, McpSubrouteHandler, ToolCallContext,
};
use crate::agents::scheduler::{RunScheduler, StartRunRequest};
use crate::git::{
    CreateWorktreeRequest, GitCli, RemoveWorktreeRequest, create_worktree, normalize_git_path,
    remove_worktree,
};
use crate::storage::{
    CompletionWakePolicy, DelegatedTaskPatch, DelegationDeliveryState, NewDelegatedTask, NewThread,
    NewThreadEvent, NewWorktree, PendingRequestStatus, StorageHandle, delegated_task_status_to_str,
};

pub(crate) const ORCHESTRATOR_MCP_SERVER_ID: &str = "builtin:delegation";

pub use instructions::{
    ALL_DELEGATION_TOOLS, CODEX_MAX_ADDITIONAL_CONTEXT_ENTRY_BYTES, DELEGATION_SUBROUTE_ALL,
    ORCHESTRATOR_MCP_SERVER_NAME, TOOL_CHILD_QUESTION_RESPOND, TOOL_DELEGATE_TASK,
    TOOL_ORCHESTRATOR_CAPABILITIES, TOOL_TASK_CANCEL, TOOL_TASK_MESSAGE, TOOL_TASK_STATUS,
    acp_orchestration_prompt_block, acp_orchestration_prompt_block_with_directory,
    claude_orchestration_system_prompt, claude_orchestration_system_prompt_with_directory,
    codex_orchestration_context_entries, codex_orchestration_context_entries_with_directory,
    mcp_orchestration_instructions_with_directory,
};
pub use mcp_handler::{
    DelegationMcpHandler, build_codex_dynamic_tool_specs, dispatch_delegation_tool,
};
pub use policy::{
    ALL_SUBAGENT_BUILTIN_TOOLS, DEFAULT_MAX_DELEGATION_DEPTH, DEFAULT_WAIT_TIMEOUT_MS,
    MAX_WAIT_TIMEOUT_MS, check_delegation_depth, clamp_child_permission, clamp_child_plan_mode,
    compute_disallowed_builtin_tools, compute_disallowed_builtin_tools_for_agent,
    detect_worktree_base_drift, format_child_prompt, parse_permission_mode_arg,
    permission_mode_wire_name, permission_rank, sanitize_subagent_branch_name,
    tool_matches_disallowed,
};
pub use reactor::{DelegationReactor, synthesize_child_summary};

/// Resolved target coding Agent instance discoverable and launchable by [`DelegationService`].
#[derive(Debug, Clone)]
pub struct DelegatedAgentTarget {
    pub instance_id: String,
    pub agent_id: String,
    pub display_name: String,
    pub enabled: bool,
    pub available: bool,
    pub default_model_id: Option<String>,
    pub models: Vec<String>,
    pub supported_permission_modes: Vec<PermissionMode>,
    pub launch_config: AgentLaunchConfig,
}

/// Pluggable host capability resolver supplying live configured Agent instances and their full
/// launch configurations (credentials, isolated config dirs, binary paths) to [`DelegationService`].
pub trait AgentInstanceResolver: Send + Sync {
    /// Settings-backed resolvers scope both discovery and execution to the owning thread.
    fn for_project(&self, _project: &str) -> Option<Arc<dyn AgentInstanceResolver>> {
        None
    }

    /// Lists all configured/auto-discovered Agent instances for `orchestrator_capabilities`.
    fn list_targets<'a>(&'a self) -> BoxFuture<'a, Vec<DelegatedAgentTarget>>;

    /// Resolves a requested target by instance ID, adapter ID, or friendly name.
    fn resolve_target<'a>(
        &'a self,
        requested: &'a str,
    ) -> BoxFuture<'a, Result<DelegatedAgentTarget, String>>;

    /// Lists configured built-in + custom subagent role presets (`Settings -> 子代理`).
    fn list_subagent_profiles<'a>(
        &'a self,
    ) -> BoxFuture<'a, Vec<pigcode_protocol::SubagentProfile>> {
        Box::pin(async { crate::settings::builtin_subagent_profiles() })
    }
}

/// Minimal fallback resolver backed solely by [`crate::agents::AgentRegistry`] (used in unit /
/// integration tests or when no Settings-backed host resolver is attached).
pub struct RegistryFallbackResolver {
    scheduler: RunScheduler,
}

impl RegistryFallbackResolver {
    #[must_use]
    pub fn new(scheduler: RunScheduler) -> Self {
        Self { scheduler }
    }
}

impl AgentInstanceResolver for RegistryFallbackResolver {
    fn list_targets<'a>(&'a self) -> BoxFuture<'a, Vec<DelegatedAgentTarget>> {
        Box::pin(async move {
            self.scheduler
                .registry()
                .list()
                .into_iter()
                .map(|adapter| DelegatedAgentTarget {
                    instance_id: adapter.id().to_owned(),
                    agent_id: adapter.id().to_owned(),
                    display_name: adapter.display_name().to_owned(),
                    enabled: true,
                    available: true,
                    default_model_id: None,
                    models: Vec::new(),
                    supported_permission_modes: adapter.execution_modes(),
                    launch_config: AgentLaunchConfig {
                        instance_id: Some(adapter.id().to_owned()),
                        ..AgentLaunchConfig::default()
                    },
                })
                .collect()
        })
    }

    fn resolve_target<'a>(
        &'a self,
        requested: &'a str,
    ) -> BoxFuture<'a, Result<DelegatedAgentTarget, String>> {
        let req = requested.trim().to_owned();
        Box::pin(async move {
            let targets = self.list_targets().await;
            match_target_by_query(&targets, &req)
        })
    }
}

/// Fuzzy-but-deterministic matching of a target identifier (`"claude"`, `"claude-code"`,
/// `"codex"`, `"opencode-acp"`, or exact `instance_id`) against discovered targets.
pub fn match_target_by_query(
    targets: &[DelegatedAgentTarget],
    query: &str,
) -> Result<DelegatedAgentTarget, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err("target_instance_id or target_agent_id must not be empty".to_owned());
    }
    let normalized = trimmed.to_ascii_lowercase();

    // 1. Exact instance_id match.
    if let Some(found) = targets
        .iter()
        .find(|t| t.instance_id.eq_ignore_ascii_case(trimmed))
    {
        return ensure_target_usable(found.clone());
    }

    // 2. Canonical aliases (`claude-code` -> `claude`, `codex-cli` -> `codex`).
    let alias_agent = match normalized.as_str() {
        "claude-code" | "claudecode" | "claude code" => Some("claude"),
        "codex-cli" | "openai-codex" => Some("codex"),
        _ => None,
    };
    if let Some(agent_key) = alias_agent
        && let Some(found) = targets
            .iter()
            .find(|t| t.enabled && t.available && t.agent_id.eq_ignore_ascii_case(agent_key))
            .or_else(|| {
                targets
                    .iter()
                    .find(|t| t.agent_id.eq_ignore_ascii_case(agent_key))
            })
    {
        return ensure_target_usable(found.clone());
    }

    // 3. Exact `agent_id` match (preferring enabled + available instance).
    if let Some(found) = targets
        .iter()
        .find(|t| t.enabled && t.available && t.agent_id.eq_ignore_ascii_case(trimmed))
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.agent_id.eq_ignore_ascii_case(trimmed))
        })
    {
        return ensure_target_usable(found.clone());
    }

    // 4. Display name match.
    if let Some(found) = targets
        .iter()
        .find(|t| t.enabled && t.available && t.display_name.eq_ignore_ascii_case(trimmed))
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.display_name.eq_ignore_ascii_case(trimmed))
        })
    {
        return ensure_target_usable(found.clone());
    }

    let available_names: Vec<String> = targets
        .iter()
        .filter(|t| t.enabled && t.available)
        .map(|t| format!("{} (agent={})", t.instance_id, t.agent_id))
        .collect();
    Err(format!(
        "Target agent `{trimmed}` was not found. Call `orchestrator_capabilities` to inspect available targets: [{}]",
        available_names.join(", ")
    ))
}

fn ensure_target_usable(target: DelegatedAgentTarget) -> Result<DelegatedAgentTarget, String> {
    if !target.enabled {
        return Err(format!(
            "Target agent instance `{}` is disabled in Pigcode Settings -> Agent.",
            target.instance_id
        ));
    }
    if !target.available {
        return Err(format!(
            "Target agent instance `{}` is not installed or unavailable on this host.",
            target.instance_id
        ));
    }
    Ok(target)
}

/// Parsed arguments for MCP `delegate_task`.
#[derive(Debug, Clone, Deserialize)]
pub struct DelegateTaskInput {
    pub prompt: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(
        default,
        alias = "subagent",
        alias = "subagent_profile",
        alias = "preset"
    )]
    pub profile: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default, alias = "targetInstanceId", alias = "instance_id")]
    pub target_instance_id: Option<String>,
    #[serde(default, alias = "targetAgentId", alias = "agent_id", alias = "agent")]
    pub target_agent_id: Option<String>,
    #[serde(default, alias = "model", alias = "modelId", alias = "targetModelId")]
    pub model_id: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default, alias = "timeoutMs")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub isolation: Option<String>,
    #[serde(default, alias = "permissionMode")]
    pub permission_mode: Option<String>,
    #[serde(default, alias = "planMode")]
    pub plan_mode: Option<bool>,
    #[serde(default, alias = "clientRequestId", alias = "command_id")]
    pub client_request_id: Option<String>,
}

/// Parsed arguments for MCP / Codex `task_message` (multi-turn follow-up on an existing child).
#[derive(Debug, Clone, Deserialize)]
pub struct TaskMessageInput {
    #[serde(alias = "taskId")]
    pub task_id: String,
    pub prompt: String,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default, alias = "timeoutMs")]
    pub timeout_ms: Option<u64>,
}

/// Parsed arguments for MCP `child_question_respond`.
#[derive(Debug, Clone, Deserialize)]
pub struct ChildQuestionRespondInput {
    #[serde(alias = "taskId")]
    pub task_id: String,
    #[serde(alias = "requestId")]
    pub request_id: String,
    pub answers: Vec<QuestionAnswer>,
}

/// RAII Drop Guard ensuring a `mode = "wait"` delegation NEVER leaves `completion_wake` stuck at
/// `settled_only` if the caller disconnects, times out, or drops the future before delivering a
/// terminal result — and immediately rescues any already-settled pending wakeup.
struct WaitWakeUpgradeGuard {
    service: Arc<DelegationService>,
    task_id: String,
    disarmed: bool,
}

impl WaitWakeUpgradeGuard {
    fn new(service: Arc<DelegationService>, task_id: String) -> Self {
        Self {
            service,
            task_id,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for WaitWakeUpgradeGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let service = Arc::clone(&self.service);
        let task_id = self.task_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Ok(Some(parent_tid)) = service
                    .storage
                    .upgrade_delegated_task_wake_to_always(task_id)
                    .await
                {
                    reactor::trigger_cohort_wakeup_if_pending(service, parent_tid);
                }
            });
        }
    }
}

/// Core host orchestration service backing all 5 MCP delegation tools and parent/child lifecycle
/// coordination.
pub struct DelegationService {
    host_id: HostId,
    storage: StorageHandle,
    scheduler: RunScheduler,
    git_cli: GitCli,
    resolver: Arc<dyn AgentInstanceResolver>,
    max_depth: u8,
    wait_timeout_cap_ms: u64,
    /// Tracks queued parent wakeup runs scheduled specifically for child `Question` requests so
    /// if a human answers first, the redundant queued wakeup can be cancelled cleanly.
    pending_question_wakes: Mutex<HashMap<RequestId, (ThreadId, RunId)>>,
}

impl fmt::Debug for DelegationService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DelegationService")
            .field("host_id", &self.host_id)
            .field("max_depth", &self.max_depth)
            .field("wait_timeout_cap_ms", &self.wait_timeout_cap_ms)
            .finish()
    }
}

impl DelegationService {
    #[must_use]
    pub fn new(
        host_id: HostId,
        storage: StorageHandle,
        scheduler: RunScheduler,
        git_cli: GitCli,
        resolver: Arc<dyn AgentInstanceResolver>,
    ) -> Self {
        Self {
            host_id,
            storage,
            scheduler,
            git_cli,
            resolver,
            max_depth: DEFAULT_MAX_DELEGATION_DEPTH,
            wait_timeout_cap_ms: MAX_WAIT_TIMEOUT_MS,
            pending_question_wakes: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn with_max_depth(mut self, max_depth: u8) -> Self {
        self.max_depth = max_depth;
        self
    }

    #[must_use]
    pub const fn max_depth(&self) -> u8 {
        self.max_depth
    }

    #[must_use]
    pub fn storage(&self) -> &StorageHandle {
        &self.storage
    }

    #[must_use]
    pub fn scheduler(&self) -> &RunScheduler {
        &self.scheduler
    }

    #[must_use]
    pub fn resolver(&self) -> &Arc<dyn AgentInstanceResolver> {
        &self.resolver
    }

    fn project_resolver(&self, project: Option<&str>) -> Arc<dyn AgentInstanceResolver> {
        project
            .and_then(|id| self.resolver.for_project(id))
            .unwrap_or_else(|| Arc::clone(&self.resolver))
    }

    async fn thread_project(&self, thread_id: &ThreadId) -> Option<String> {
        self.storage
            .get_thread(thread_id.clone())
            .await
            .ok()
            .flatten()
            .map(|thread| thread.project_id.0)
    }

    /// Builds a compact (`< 1 KB`) pre-injected directory of currently ready target Agents and
    /// enabled Subagent role presets so the parent can call `delegate_task` in 1 step without a
    /// redundant `orchestrator_capabilities` discovery round-trip.
    pub async fn live_directory_prompt_section(&self) -> Option<String> {
        self.directory_for_project(None).await
    }

    pub(crate) async fn directory_for_project(&self, project: Option<&str>) -> Option<String> {
        let resolver = self.project_resolver(project);
        let targets = tokio::time::timeout(Duration::from_millis(800), resolver.list_targets())
            .await
            .ok()
            .unwrap_or_default();
        let profiles = self.resolver.list_subagent_profiles().await;

        let mut lines = Vec::new();
        let ready: Vec<&DelegatedAgentTarget> = targets
            .iter()
            .filter(|t| t.enabled && t.available)
            .collect();
        if !ready.is_empty() {
            lines.push("Available Pigcode delegation targets (ready now):".to_owned());
            for t in ready.into_iter().take(8) {
                let model_hint = t
                    .default_model_id
                    .as_deref()
                    .map(|m| format!(", default_model: `{m}`"))
                    .unwrap_or_default();
                lines.push(format!(
                    "- target_instance_id=`{}` (agent=`{}`, name={}{})",
                    t.instance_id, t.agent_id, t.display_name, model_hint
                ));
            }
        }
        let enabled_profiles: Vec<&pigcode_protocol::SubagentProfile> = profiles
            .iter()
            .filter(|p| {
                p.enabled
                    && p.target_instance_id.as_deref().is_none_or(|id| {
                        targets
                            .iter()
                            .any(|target| target.instance_id == id && target.enabled)
                    })
            })
            .collect();
        if !enabled_profiles.is_empty() {
            lines.push(
                "Configured Subagent presets (pass `profile=\"<id>\"` in `delegate_task`):"
                    .to_owned(),
            );
            for p in enabled_profiles.into_iter().take(10) {
                let ro = if p.read_only { "read-only, " } else { "" };
                let bound = p
                    .target_instance_id
                    .as_deref()
                    .or(p.target_agent_id.as_deref())
                    .map(|a| format!(", bound_agent=`{a}`"))
                    .unwrap_or_default();
                let bound_model = p
                    .target_model_id
                    .as_deref()
                    .map(|m| format!(", model=`{m}`"))
                    .unwrap_or_default();
                let desc_short: String = p.description.chars().take(48).collect();
                lines.push(format!(
                    "- `{}` ({}): [{}{}{}{}] {}",
                    p.id, p.name, ro, p.isolation, bound, bound_model, desc_short
                ));
            }
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.join("\n"))
        }
    }

    /// `orchestrator_capabilities` tool implementation.
    pub async fn capabilities(&self, ctx: &ToolCallContext) -> Value {
        let project = self.thread_project(&ctx.thread_id).await;
        let targets = self
            .project_resolver(project.as_deref())
            .list_targets()
            .await;
        let profiles = self.resolver.list_subagent_profiles().await;
        let can_delegate = ctx.handoff_depth < self.max_depth;
        let parent_perm = ctx
            .permission_mode
            .unwrap_or(PermissionMode::ApprovalRequired);

        let agents_json: Vec<Value> = targets
            .into_iter()
            .map(|t| {
                let modes: Vec<&str> = t
                    .supported_permission_modes
                    .iter()
                    .copied()
                    .map(permission_mode_wire_name)
                    .collect();
                json!({
                    "instance_id": t.instance_id,
                    "agent_id": t.agent_id,
                    "display_name": t.display_name,
                    "enabled": t.enabled,
                    "available": t.available,
                    "default_model_id": t.default_model_id,
                    "models": t.models,
                    "supported_permission_modes": modes,
                })
            })
            .collect();
        let profiles_json: Vec<Value> = profiles
            .into_iter()
            .filter(|p| p.enabled)
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "description": p.description,
                    "target_agent_id": p.target_agent_id,
                    "target_instance_id": p.target_instance_id,
                    "target_model_id": p.target_model_id,
                    "isolation": p.isolation,
                    "read_only": p.read_only,
                    "permission_mode": p.permission_mode,
                    "allowed_tools": p.allowed_tools,
                })
            })
            .collect();

        json!({
            "can_delegate": can_delegate,
            "current_depth": ctx.handoff_depth,
            "max_depth": self.max_depth,
            "inherited_permission_mode": permission_mode_wire_name(parent_perm),
            "inherited_plan_mode": ctx.plan_mode,
            "supported_modes": ["async", "wait"],
            "max_wait_timeout_ms": self.wait_timeout_cap_ms,
            "supported_isolations": ["shared", "worktree"],
            "human_only_tool_approvals": true,
            "agents": agents_json,
            "subagent_profiles": profiles_json,
        })
    }

    /// `delegate_task` tool implementation.
    pub async fn delegate_task(
        self: &Arc<Self>,
        ctx: &ToolCallContext,
        input: DelegateTaskInput,
    ) -> Result<Value, String> {
        let next_depth = check_delegation_depth(ctx.handoff_depth, self.max_depth)?;
        let prompt_trimmed = input.prompt.trim();
        if prompt_trimmed.is_empty() {
            return Err("prompt must not be empty".to_owned());
        }

        // 1. Idempotent replay check via `client_request_id` -> `command_id`.
        let command_id = input
            .client_request_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref cmd_id) = command_id
            && let Some(existing) = self
                .storage
                .get_delegated_task_by_command_id(ctx.thread_id.clone(), cmd_id.clone())
                .await
                .map_err(|e| format!("failed to check delegated task idempotency: {e}"))?
        {
            return Ok(json!({
                "replayed": true,
                "task_id": existing.id,
                "child_thread_id": existing.child_thread_id.0,
                "child_run_id": existing.child_run_id.as_ref().map(|r| r.0.as_str()),
                "status": delegated_task_status_to_str(existing.status),
                "target_agent_id": existing.target_agent_id,
                "target_instance_id": existing.target_instance_id,
                "target_model_id": existing.target_model_id,
                "isolation": existing.isolation,
                "depth": existing.depth,
                "next_step": "Delegated task already exists. End your turn and wait for automatic wakeup, or call task_status once notified."
            }));
        }

        // 2. Load parent thread & project metadata.
        let parent_thread = self
            .storage
            .get_thread(ctx.thread_id.clone())
            .await
            .map_err(|e| format!("failed to load parent thread: {e}"))?
            .ok_or_else(|| format!("parent thread `{}` not found", ctx.thread_id.0))?;
        let project = self
            .storage
            .get_project(parent_thread.project_id.clone())
            .await
            .map_err(|e| format!("failed to load project: {e}"))?
            .ok_or_else(|| format!("project `{}` not found", parent_thread.project_id.0))?;

        // 2b. Optional SubagentProfile preset resolution (`profile` or matching `role`).
        let profile_query = input
            .profile
            .as_deref()
            .or(input.role.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let matched_profile = if let Some(pq) = profile_query {
            self.resolver
                .list_subagent_profiles()
                .await
                .into_iter()
                .find(|p| {
                    p.enabled && (p.id.eq_ignore_ascii_case(pq) || p.name.eq_ignore_ascii_case(pq))
                })
        } else {
            None
        };

        // 3. Resolve target agent/instance (explicit caller args > profile binding > parent default).
        let requested_target = input
            .target_instance_id
            .as_deref()
            .or(input.target_agent_id.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                matched_profile.as_ref().and_then(|p| {
                    p.target_instance_id
                        .clone()
                        .or_else(|| p.target_agent_id.clone())
                })
            })
            .or_else(|| parent_thread.default_instance_id.clone())
            .unwrap_or_else(|| parent_thread.default_agent_id.clone());

        let target = self
            .project_resolver(Some(&parent_thread.project_id.0))
            .resolve_target(&requested_target)
            .await?;
        let explicitly_bound = input.target_instance_id.is_some()
            || (input.target_agent_id.is_none()
                && matched_profile
                    .as_ref()
                    .is_some_and(|p| p.target_instance_id.is_some()))
            || (input.target_agent_id.is_none()
                && matched_profile
                    .as_ref()
                    .is_none_or(|p| p.target_agent_id.is_none())
                && parent_thread.default_instance_id.is_some());
        if !target.enabled || (explicitly_bound && requested_target != target.instance_id) {
            return Err(format!(
                "Agent instance '{requested_target}' is unavailable for this project"
            ));
        }

        // 4. Enforce strict permission monotonicity & plan_mode monotonicity (honoring ZCode
        //    profile `permission_mode` while strictly clamping `child_perm <= parent_perm`).
        let parent_perm = ctx.permission_mode.unwrap_or(parent_thread.permission_mode);
        let profile_perm_raw = matched_profile
            .as_ref()
            .and_then(|p| p.permission_mode.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"));
        let profile_forces_plan =
            profile_perm_raw.is_some_and(|raw| raw.eq_ignore_ascii_case("plan"));
        let input_perm_raw = input
            .permission_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("inherit"));
        let input_forces_plan = input_perm_raw.is_some_and(|raw| {
            raw.eq_ignore_ascii_case("plan")
                || raw.eq_ignore_ascii_case("read-only")
                || raw.eq_ignore_ascii_case("readonly")
        });
        let requested_perm = match input_perm_raw {
            Some(raw) if raw.eq_ignore_ascii_case("plan") => None,
            Some(raw) => Some(parse_permission_mode_arg(raw).ok_or_else(|| {
                format!(
                    "invalid permission_mode `{raw}`; expected one of plan, approval-required, auto-accept-edits, auto, full-access"
                )
            })?),
            None => profile_perm_raw
                .filter(|raw| !raw.eq_ignore_ascii_case("plan"))
                .and_then(parse_permission_mode_arg),
        };
        let child_perm = clamp_child_permission(
            parent_perm,
            requested_perm,
            &target.supported_permission_modes,
        );
        let requested_plan_mode = match (
            input.plan_mode,
            input_forces_plan
                || matched_profile
                    .as_ref()
                    .is_some_and(|p| p.read_only || profile_forces_plan),
        ) {
            (Some(true), _) | (_, true) => Some(true),
            (other, false) => other,
        };
        let child_plan_mode = clamp_child_plan_mode(
            ctx.plan_mode || parent_thread.plan_mode,
            requested_plan_mode,
        );

        // 5. Parse execution mode & isolation.
        let mode_str = input
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("async")
            .to_ascii_lowercase();
        if mode_str != "async" && mode_str != "wait" {
            return Err(format!(
                "invalid mode `{mode_str}`; expected `async` or `wait`"
            ));
        }
        let is_wait_mode = mode_str == "wait";
        let wait_timeout_ms = input
            .timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(500, self.wait_timeout_cap_ms);

        let isolation = input
            .isolation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| matched_profile.as_ref().map(|p| p.isolation.as_str()))
            .unwrap_or("shared")
            .to_ascii_lowercase();
        if isolation != "shared" && isolation != "worktree" {
            return Err(format!(
                "invalid isolation `{isolation}`; expected `shared` or `worktree`"
            ));
        }

        // 6. Derive title & model:
        //    explicit caller model > profile model > parent thread's active model (when delegating
        //    to the same agent family so switching the parent thread's model naturally carries over
        //    to auto-inherited subagents) > target instance default model.
        let title = derive_task_title(input.title.as_deref(), prompt_trimmed);
        let same_agent_parent_model = if target
            .agent_id
            .eq_ignore_ascii_case(&parent_thread.default_agent_id)
        {
            parent_thread
                .last_model_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
                .map(ToOwned::to_owned)
        } else {
            None
        };
        let child_model = input
            .model_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
            .map(ToOwned::to_owned)
            .or_else(|| {
                matched_profile
                    .as_ref()
                    .and_then(|p| p.target_model_id.clone())
            })
            .or(same_agent_parent_model)
            .or_else(|| target.default_model_id.clone());

        // 7. Resolve workspace isolation (`shared` inherits parent worktree; `worktree` creates
        //    an isolated Git worktree and inspects Base Drift).
        struct ChildWorkspaceResolution {
            worktree_id: Option<WorktreeId>,
            worktree_branch: Option<String>,
            workspace_override: Option<PathBuf>,
            cleanup: Option<(PathBuf, PathBuf, WorktreeId)>,
            base_drift_note: Option<String>,
        }
        let ws = if isolation == "worktree" {
            let root_path = project.root_path.as_deref().ok_or_else(|| {
                "project has no root_path; cannot create isolated git worktree".to_owned()
            })?;
            let project_root_buf = PathBuf::from(root_path);
            let branch = sanitize_subagent_branch_name(&title);
            let created = create_worktree(
                &self.git_cli,
                &CreateWorktreeRequest {
                    project_path: project_root_buf.clone(),
                    branch,
                    base_ref: None,
                },
            )
            .await
            .map_err(|e| format!("failed to create isolated subagent worktree: {e}"))?;

            let stored_wt = self
                .storage
                .create_worktree(NewWorktree {
                    id: None,
                    project_id: project.id.clone(),
                    thread_id: None,
                    path: normalize_git_path(&created.path),
                    branch: Some(created.branch.clone()),
                    cwd: Some(normalize_git_path(&created.cwd)),
                    external: false,
                    created_at: None,
                })
                .await
                .map_err(|e| format!("failed to persist subagent worktree: {e}"))?;

            let drift = detect_worktree_base_drift(&self.git_cli, &created.cwd).await;
            ChildWorkspaceResolution {
                worktree_id: Some(stored_wt.id.clone()),
                worktree_branch: Some(created.branch.clone()),
                workspace_override: Some(created.cwd.clone()),
                cleanup: Some((project_root_buf, created.path, stored_wt.id)),
                base_drift_note: drift,
            }
        } else {
            ChildWorkspaceResolution {
                worktree_id: parent_thread.worktree_id.clone(),
                worktree_branch: None,
                workspace_override: ctx.workspace_path.clone(),
                cleanup: None,
                base_drift_note: None,
            }
        };
        let child_worktree_id = ws.worktree_id;
        let child_worktree_branch = ws.worktree_branch;
        let child_workspace_override = ws.workspace_override;
        let created_worktree_cleanup = ws.cleanup;
        let base_drift_note = ws.base_drift_note;
        let child_worktree_path_str = if isolation == "worktree" {
            child_workspace_override
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
        } else {
            None
        };

        // 8. Create child Thread (`parent_thread_id = Some(parent)`).
        let child_thread = match self
            .storage
            .create_thread(NewThread {
                id: None,
                project_id: parent_thread.project_id.clone(),
                parent_thread_id: Some(ctx.thread_id.clone()),
                worktree_id: child_worktree_id.clone(),
                title: title.clone(),
                default_agent_id: target.agent_id.clone(),
                default_instance_id: Some(target.instance_id.clone()),
                permission_mode: child_perm,
                plan_mode: child_plan_mode,
                pinned: false,
                created_at: None,
            })
            .await
        {
            Ok(thread) => thread,
            Err(e) => {
                self.cleanup_unused_worktree(created_worktree_cleanup).await;
                return Err(format!("failed to create delegated child thread: {e}"));
            }
        };

        if let Some(ref wt_id) = child_worktree_id
            && isolation == "worktree"
        {
            let _ignored = self
                .storage
                .set_worktree_origin_thread(wt_id.clone(), Some(child_thread.id.clone()))
                .await;
        }

        let task_id = format!("task_{}", Uuid::new_v4().simple());
        let tool_call_id = format!("delegate_{task_id}");
        let completion_wake = if is_wait_mode {
            CompletionWakePolicy::SettledOnly
        } else {
            CompletionWakePolicy::Always
        };
        let persisted_role = input
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| matched_profile.as_ref().map(|p| p.id.clone()));

        // 9. Persist `delegated_tasks` row BEFORE broadcasting `ThreadChanged` or starting child
        //    run so `ThreadSummary.parent_thread_id` and `DelegationReactor` see it immediately.
        let task = match self
            .storage
            .create_delegated_task(NewDelegatedTask {
                id: Some(task_id.clone()),
                parent_thread_id: ctx.thread_id.clone(),
                parent_run_id: ctx.run_id.clone(),
                child_thread_id: child_thread.id.clone(),
                child_run_id: None,
                tool_call_id: tool_call_id.clone(),
                command_id,
                title: title.clone(),
                role: persisted_role,
                target_agent_id: target.agent_id.clone(),
                target_instance_id: Some(target.instance_id.clone()),
                target_model_id: child_model.clone(),
                isolation: isolation.clone(),
                worktree_id: child_worktree_id.clone(),
                depth: u32::from(next_depth),
                status: DelegatedTaskStatus::Starting,
                completion_wake,
            })
            .await
        {
            Ok(task) => task,
            Err(e) => {
                self.cleanup_unused_worktree(created_worktree_cleanup).await;
                return Err(format!("failed to persist delegated task: {e}"));
            }
        };
        self.scheduler.emit_thread_changed(&child_thread.id).await;

        // 10. Emit inline `SubagentStarted` card on parent thread timeline.
        if let Ok(event) = self
            .storage
            .append_event(NewThreadEvent::new(
                ctx.thread_id.clone(),
                Some(ctx.run_id.clone()),
                ThreadEventPayload::SubagentStarted {
                    tool_id: tool_call_id.clone(),
                    name: Some(format!("{} · {}", target.display_name, title)),
                    prompt: Some(prompt_trimmed.to_owned()),
                    child_thread_id: Some(child_thread.id.clone()),
                    target_agent_id: Some(target.agent_id.clone()),
                    target_model_id: child_model.clone(),
                    isolation: Some(isolation.clone()),
                },
            ))
            .await
        {
            self.scheduler
                .broadcast_event(HostEvent::ThreadEvent { event });
        }
        self.scheduler.emit_thread_changed(&ctx.thread_id).await;

        // 11. Dispatch child run onto scheduler's dedicated delegated child pool (deadlock-free!).
        let effective_role = input
            .role
            .as_deref()
            .or_else(|| matched_profile.as_ref().map(|p| p.name.as_str()));
        let mut prompt_sections: Vec<String> = Vec::new();
        if let Some(ref profile) = matched_profile {
            let sys = profile.system_prompt.trim();
            if !sys.is_empty() {
                prompt_sections.push(format!(
                    "[Subagent Preset Instructions: {}]\n{sys}",
                    profile.name
                ));
            }
            if !profile.allowed_tools.is_empty() {
                let is_codex_read_only = target.agent_id.eq_ignore_ascii_case("codex")
                    && profile.allowed_tools.iter().any(|t| {
                        let n = t.trim();
                        n.eq_ignore_ascii_case("Read")
                            || n.eq_ignore_ascii_case("Grep")
                            || n.eq_ignore_ascii_case("Glob")
                    })
                    && !profile.allowed_tools.iter().any(|t| {
                        t.trim().eq_ignore_ascii_case("Edit")
                            || t.trim().eq_ignore_ascii_case("Write")
                    });
                if is_codex_read_only {
                    prompt_sections.push(
                        "[Subagent Tool Scope]\nRead-only inspection scope: inspect files freely via read-only shell commands (`ls`, `rg`, `cat`, `sed`). NEVER modify, create, or delete files."
                            .to_owned(),
                    );
                } else {
                    prompt_sections.push(format!(
                        "[Subagent Tool Scope]\nPermitted tools: {}. Do NOT invoke tools outside this allowlist.",
                        profile.allowed_tools.join(", ")
                    ));
                }
            }
        }
        if child_plan_mode {
            prompt_sections.push(
                "[Read-Only Subagent Guard]\nStrictly read-only analysis mode. NEVER modify repository files, NEVER write plan files, and NEVER call ExitPlanMode; return your complete findings directly in your final response.".to_owned(),
            );
        }
        prompt_sections.push(prompt_trimmed.to_owned());
        let combined_prompt = prompt_sections.join("\n\n");
        let child_prompt =
            format_child_prompt(&combined_prompt, effective_role, base_drift_note.as_deref());
        let mut child_launch_config = target.launch_config.clone();
        child_launch_config.disallowed_tools = compute_disallowed_builtin_tools_for_agent(
            &target.agent_id,
            matched_profile
                .as_ref()
                .map_or(&[], |p| p.allowed_tools.as_slice()),
            child_plan_mode,
        );
        let mut start_req = StartRunRequest::new(child_thread.id.clone(), child_prompt);
        start_req.agent_id = Some(target.agent_id.clone());
        start_req.instance_id = Some(target.instance_id.clone());
        start_req.model_id = child_model.clone();
        start_req.effort = input.effort.clone();
        start_req.permission_mode = Some(child_perm);
        start_req.plan_mode = Some(child_plan_mode);
        start_req.launch_config = Some(child_launch_config);
        start_req.workspace_path = child_workspace_override;
        start_req.handoff_depth = Some(next_depth);
        start_req.is_delegated_child = true;
        start_req.root_run_id = ctx.root_run_id.clone().or_else(|| Some(ctx.run_id.clone()));

        let started = match self.scheduler.start_run(start_req).await {
            Ok(started) => started,
            Err(err) => {
                // Best-effort cleanup of freshly created unused worktree so launch errors never
                // leave orphan directories or branches behind.
                self.cleanup_unused_worktree(created_worktree_cleanup).await;
                let err_msg = format!("启动子代理运行失败: {err}");
                let _ignored = self
                    .storage
                    .update_delegated_task(
                        task_id.clone(),
                        DelegatedTaskPatch {
                            status: Some(DelegatedTaskStatus::Failed),
                            delivery_state: Some(DelegationDeliveryState::Disposed),
                            error_message: Some(Some(err_msg.clone())),
                            completed_at: Some(Some(chrono::Utc::now().to_rfc3339())),
                            ..DelegatedTaskPatch::default()
                        },
                    )
                    .await;
                if let Ok(event) = self
                    .storage
                    .append_event(NewThreadEvent::new(
                        ctx.thread_id.clone(),
                        Some(ctx.run_id.clone()),
                        ThreadEventPayload::SubagentCompleted {
                            tool_id: tool_call_id,
                            is_error: true,
                            summary: Some(err_msg.clone()),
                            child_thread_id: Some(child_thread.id.clone()),
                        },
                    ))
                    .await
                {
                    self.scheduler
                        .broadcast_event(HostEvent::ThreadEvent { event });
                }
                self.scheduler.emit_thread_changed(&ctx.thread_id).await;
                // If this failed launch was the last active sibling in the batch, unblock any
                // already-finished siblings waiting on the cohort barrier.
                let remaining_siblings = self
                    .storage
                    .count_active_siblings_in_run(ctx.thread_id.clone(), ctx.run_id.clone())
                    .await
                    .unwrap_or(0);
                if remaining_siblings == 0 {
                    reactor::trigger_cohort_wakeup_if_pending(
                        Arc::clone(self),
                        ctx.thread_id.clone(),
                    );
                }
                return Err(err_msg);
            }
        };

        let initial_task_status = match started.initial_status {
            RunStatus::Queued => DelegatedTaskStatus::Queued,
            _ => DelegatedTaskStatus::Running,
        };
        let _ignored = self
            .storage
            .update_delegated_task_if_non_terminal(
                task_id.clone(),
                started.run_id.clone(),
                initial_task_status,
            )
            .await;

        info!(
            task_id = %task_id,
            parent_thread_id = %ctx.thread_id.0,
            child_thread_id = %child_thread.id.0,
            target_agent = %target.agent_id,
            target_instance = %target.instance_id,
            mode = %mode_str,
            isolation = %isolation,
            depth = next_depth,
            "delegated cross-agent child task started"
        );

        if !is_wait_mode {
            return Ok(json!({
                "task_id": task.id,
                "child_thread_id": child_thread.id.0,
                "child_run_id": started.run_id.0,
                "title": title,
                "status": delegated_task_status_to_str(initial_task_status),
                "work_state": "working",
                "target_agent_id": target.agent_id,
                "target_instance_id": target.instance_id,
                "target_model_id": child_model,
                "permission_mode": permission_mode_wire_name(child_perm),
                "plan_mode": child_plan_mode,
                "isolation": isolation,
                "worktree_id": child_worktree_id.as_ref().map(|w| w.0.as_str()),
                "worktree_branch": child_worktree_branch,
                "worktree_path": child_worktree_path_str,
                "depth": next_depth,
                "mode": "async",
                "next_step": "Task launched asynchronously. End your turn now without polling; Pigcode will automatically wake your thread when it completes."
            }));
        }

        // 12. Bounded `mode = "wait"` with uninterruptible Drop Guard upgrading `completion_wake`
        //     to `always` whenever this call exits without returning a settled terminal result.
        let mut wake_guard = WaitWakeUpgradeGuard::new(Arc::clone(self), task_id.clone());
        let mut events_rx = self.scheduler.subscribe_events();
        let wait_fut = self.scheduler.wait_for_run(&started.run_id);
        tokio::pin!(wait_fut);
        let timeout_fut = tokio::time::sleep(Duration::from_millis(wait_timeout_ms));
        tokio::pin!(timeout_fut);

        let mut hit_pending_interaction = false;
        let mut settled_report = None;

        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => {
                    break;
                }
                report = &mut wait_fut => {
                    settled_report = report;
                    break;
                }
                () = &mut timeout_fut => {
                    break;
                }
                ev = events_rx.recv() => {
                    if let Ok(HostEvent::RequestPending { request }) = ev
                        && request.thread_id == child_thread.id
                    {
                        hit_pending_interaction = true;
                        break;
                    }
                }
            }
        }

        if let Some(report) = settled_report {
            // Confirm child has no active sub-delegations (`waiting_for_children`).
            let active_grand = self
                .storage
                .count_active_delegated_children(child_thread.id.clone())
                .await
                .unwrap_or(0);
            if active_grand == 0 {
                let summary = reactor::resolve_child_summary_for_report(
                    &self.storage,
                    &child_thread.id,
                    Some(&report.run_id),
                    report.status,
                    report.error_message.as_deref(),
                )
                .await;
                let final_status = match report.status {
                    RunStatus::Completed => DelegatedTaskStatus::Completed,
                    RunStatus::Interrupted => DelegatedTaskStatus::Interrupted,
                    _ => DelegatedTaskStatus::Failed,
                };
                let transitioned = self
                    .storage
                    .settle_delegated_task_atomic(
                        task_id.clone(),
                        final_status,
                        Some(DelegationDeliveryState::Acknowledged),
                        Some(summary.clone()),
                        report.error_message.clone(),
                    )
                    .await
                    .unwrap_or(false);
                if !transitioned {
                    // Reactor settled first; still mark Acknowledged so no redundant wakeup fires.
                    let _ignored = self
                        .storage
                        .mark_delegated_tasks_delivery_state(
                            vec![task_id.clone()],
                            None,
                            DelegationDeliveryState::Acknowledged,
                        )
                        .await;
                } else {
                    if let Ok(event) = self
                        .storage
                        .append_event(NewThreadEvent::new(
                            ctx.thread_id.clone(),
                            Some(ctx.run_id.clone()),
                            ThreadEventPayload::SubagentCompleted {
                                tool_id: tool_call_id.clone(),
                                is_error: final_status != DelegatedTaskStatus::Completed,
                                summary: Some(summary.clone()),
                                child_thread_id: Some(child_thread.id.clone()),
                            },
                        ))
                        .await
                    {
                        self.scheduler
                            .broadcast_event(HostEvent::ThreadEvent { event });
                    }
                    self.scheduler.emit_thread_changed(&ctx.thread_id).await;
                }
                wake_guard.disarm();
                return Ok(json!({
                    "task_id": task.id,
                    "child_thread_id": child_thread.id.0,
                    "child_run_id": started.run_id.0,
                    "title": title,
                    "status": delegated_task_status_to_str(final_status),
                    "work_state": "result_available",
                    "still_running": false,
                    "target_agent_id": target.agent_id,
                    "target_instance_id": target.instance_id,
                    "target_model_id": child_model,
                    "isolation": isolation,
                    "worktree_id": child_worktree_id.as_ref().map(|w| w.0.as_str()),
                    "worktree_branch": child_worktree_branch,
                    "worktree_path": child_worktree_path_str,
                    "result_summary": summary,
                    "error_message": report.error_message,
                }));
            }
        }

        // Did not settle cleanly within `timeout_ms` (or hit pending approval/question or
        // grandchildren still running): irrevocably upgrade to `completion_wake = always` and
        // immediately rescue any wakeup if the task settled while upgrading.
        if let Ok(Some(parent_tid)) = self
            .storage
            .upgrade_delegated_task_wake_to_always(task_id.clone())
            .await
        {
            reactor::trigger_cohort_wakeup_if_pending(Arc::clone(self), parent_tid);
        }
        wake_guard.disarm();

        let status_view = self
            .build_task_status_payload(&task_id, false)
            .await
            .unwrap_or_else(|_| {
                json!({
                    "task_id": task.id,
                    "child_thread_id": child_thread.id.0,
                    "status": "running",
                    "work_state": "working",
                })
            });
        let mut obj = status_view.as_object().cloned().unwrap_or_default();
        obj.insert("still_running".to_owned(), json!(true));
        obj.insert(
            "wait_ended_reason".to_owned(),
            json!(if hit_pending_interaction {
                "pending_interaction"
            } else if ctx.cancel.is_cancelled() {
                "cancelled"
            } else {
                "timeout"
            }),
        );
        obj.insert(
            "next_step".to_owned(),
            json!("Child task is still running asynchronously. End your turn now without polling; Pigcode will automatically wake your thread when it finishes."),
        );
        Ok(Value::Object(obj))
    }

    /// `task_message` tool implementation: sends a follow-up turn to an existing delegated child
    /// thread while preserving its full conversation context and re-arming parent wakeup.
    pub async fn task_message(
        self: &Arc<Self>,
        ctx: &ToolCallContext,
        input: TaskMessageInput,
    ) -> Result<Value, String> {
        let task_id = input.task_id.trim();
        let prompt_trimmed = input.prompt.trim();
        if task_id.is_empty() {
            return Err("task_id must not be empty".to_owned());
        }
        if prompt_trimmed.is_empty() {
            return Err("prompt must not be empty".to_owned());
        }

        let task = self
            .storage
            .get_delegated_task(task_id.to_owned())
            .await
            .map_err(|e| format!("failed to load delegated task: {e}"))?
            .ok_or_else(|| format!("delegated task `{task_id}` not found"))?;
        if task.parent_thread_id != ctx.thread_id {
            return Err(format!(
                "delegated task `{task_id}` does not belong to current thread"
            ));
        }
        if !task.status.is_terminal() {
            return Err(format!(
                "delegated task `{task_id}` is currently `{}`; wait for it to finish before sending a follow-up message",
                delegated_task_status_to_str(task.status)
            ));
        }

        let mode_str = input
            .mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("async")
            .to_ascii_lowercase();
        if mode_str != "async" && mode_str != "wait" {
            return Err(format!(
                "invalid mode `{mode_str}`; expected `async` or `wait`"
            ));
        }
        let is_wait_mode = mode_str == "wait";
        let wait_timeout_ms = input
            .timeout_ms
            .unwrap_or(DEFAULT_WAIT_TIMEOUT_MS)
            .clamp(500, self.wait_timeout_cap_ms);

        let parent_thread = self
            .storage
            .get_thread(ctx.thread_id.clone())
            .await
            .map_err(|e| format!("failed to load parent thread: {e}"))?
            .ok_or_else(|| format!("parent thread `{}` not found", ctx.thread_id.0))?;
        let child_thread = self
            .storage
            .get_thread(task.child_thread_id.clone())
            .await
            .map_err(|e| format!("failed to load child thread: {e}"))?
            .ok_or_else(|| format!("child thread `{}` not found", task.child_thread_id.0))?;

        let target_query = task
            .target_instance_id
            .as_deref()
            .unwrap_or(&task.target_agent_id);
        let target = self
            .project_resolver(Some(&child_thread.project_id.0))
            .resolve_target(target_query)
            .await?;
        if !target.enabled
            || (task.target_instance_id.is_some() && target_query != target.instance_id)
        {
            return Err(format!(
                "Agent instance '{target_query}' is unavailable for this project"
            ));
        }

        // Re-enforce monotonic permission & plan ceilings in case the parent thread was downgraded
        // between the initial delegation and this follow-up message.
        let parent_perm = ctx.permission_mode.unwrap_or(parent_thread.permission_mode);
        let clamped_perm = clamp_child_permission(
            parent_perm,
            Some(child_thread.permission_mode),
            &target.supported_permission_modes,
        );
        let clamped_plan_mode = clamp_child_plan_mode(
            ctx.plan_mode || parent_thread.plan_mode,
            Some(child_thread.plan_mode),
        );
        let matched_profile = if let Some(role_name) = task
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.resolver
                .list_subagent_profiles()
                .await
                .into_iter()
                .find(|p| {
                    p.enabled
                        && (p.id.eq_ignore_ascii_case(role_name)
                            || p.name.eq_ignore_ascii_case(role_name))
                })
        } else {
            None
        };

        let followup_tool_call_id = format!(
            "delegate_msg_{}_{}",
            task.id,
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let completion_wake = if is_wait_mode {
            CompletionWakePolicy::SettledOnly
        } else {
            CompletionWakePolicy::Always
        };
        let _ignored = self
            .storage
            .update_delegated_task(
                task.id.clone(),
                DelegatedTaskPatch {
                    parent_run_id: Some(ctx.run_id.clone()),
                    tool_call_id: Some(followup_tool_call_id.clone()),
                    status: Some(DelegatedTaskStatus::Queued),
                    completion_wake: Some(completion_wake),
                    delivery_state: Some(DelegationDeliveryState::Pending),
                    error_message: Some(None),
                    completed_at: Some(None),
                    ..DelegatedTaskPatch::default()
                },
            )
            .await;

        let effective_model = task
            .target_model_id
            .clone()
            .or_else(|| child_thread.last_model_id.clone())
            .or_else(|| target.default_model_id.clone());

        if let Ok(event) = self
            .storage
            .append_event(NewThreadEvent::new(
                ctx.thread_id.clone(),
                Some(ctx.run_id.clone()),
                ThreadEventPayload::SubagentStarted {
                    tool_id: followup_tool_call_id.clone(),
                    name: Some(format!("{} · {}（追问）", target.display_name, task.title)),
                    prompt: Some(prompt_trimmed.to_owned()),
                    child_thread_id: Some(task.child_thread_id.clone()),
                    target_agent_id: Some(target.agent_id.clone()),
                    target_model_id: effective_model.clone(),
                    isolation: Some(task.isolation.clone()),
                },
            ))
            .await
        {
            self.scheduler
                .broadcast_event(HostEvent::ThreadEvent { event });
        }

        let mut child_launch_config = target.launch_config.clone();
        child_launch_config.disallowed_tools = compute_disallowed_builtin_tools_for_agent(
            &target.agent_id,
            matched_profile
                .as_ref()
                .map_or(&[], |p| p.allowed_tools.as_slice()),
            clamped_plan_mode,
        );

        let mut start_req =
            StartRunRequest::new(task.child_thread_id.clone(), prompt_trimmed.to_owned());
        start_req.agent_id = Some(target.agent_id.clone());
        start_req.instance_id = Some(target.instance_id.clone());
        start_req.model_id = effective_model;
        start_req.permission_mode = Some(clamped_perm);
        start_req.plan_mode = Some(clamped_plan_mode);
        start_req.launch_config = Some(child_launch_config);
        if task.isolation == "shared" && task.worktree_id.is_none() {
            start_req.workspace_path = ctx.workspace_path.clone();
        }
        start_req.handoff_depth = Some(u8::try_from(task.depth).unwrap_or(u8::MAX));
        start_req.is_delegated_child = true;
        start_req.root_run_id = ctx.root_run_id.clone().or_else(|| Some(ctx.run_id.clone()));

        let started = match self.scheduler.start_run(start_req).await {
            Ok(started) => started,
            Err(err) => {
                let err_msg = format!("启动子代理追问运行失败: {err}");
                let _ignored = self
                    .storage
                    .update_delegated_task(
                        task.id.clone(),
                        DelegatedTaskPatch {
                            status: Some(DelegatedTaskStatus::Failed),
                            delivery_state: Some(DelegationDeliveryState::Disposed),
                            error_message: Some(Some(err_msg.clone())),
                            completed_at: Some(Some(chrono::Utc::now().to_rfc3339())),
                            ..DelegatedTaskPatch::default()
                        },
                    )
                    .await;
                if let Ok(event) = self
                    .storage
                    .append_event(NewThreadEvent::new(
                        ctx.thread_id.clone(),
                        Some(ctx.run_id.clone()),
                        ThreadEventPayload::SubagentCompleted {
                            tool_id: followup_tool_call_id,
                            is_error: true,
                            summary: Some(err_msg.clone()),
                            child_thread_id: Some(task.child_thread_id.clone()),
                        },
                    ))
                    .await
                {
                    self.scheduler
                        .broadcast_event(HostEvent::ThreadEvent { event });
                }
                self.scheduler.emit_thread_changed(&ctx.thread_id).await;
                let remaining_siblings = self
                    .storage
                    .count_active_siblings_in_run(ctx.thread_id.clone(), ctx.run_id.clone())
                    .await
                    .unwrap_or(0);
                if remaining_siblings == 0 {
                    reactor::trigger_cohort_wakeup_if_pending(
                        Arc::clone(self),
                        ctx.thread_id.clone(),
                    );
                }
                return Err(err_msg);
            }
        };

        let initial_task_status = match started.initial_status {
            RunStatus::Queued => DelegatedTaskStatus::Queued,
            _ => DelegatedTaskStatus::Running,
        };
        let _ignored = self
            .storage
            .update_delegated_task_if_non_terminal(
                task.id.clone(),
                started.run_id.clone(),
                initial_task_status,
            )
            .await;
        self.scheduler.emit_thread_changed(&ctx.thread_id).await;

        if !is_wait_mode {
            return Ok(json!({
                "task_id": task.id,
                "child_thread_id": task.child_thread_id.0,
                "child_run_id": started.run_id.0,
                "status": delegated_task_status_to_str(initial_task_status),
                "mode": "async",
                "next_step": "Follow-up message dispatched to existing subagent. End your turn now without polling; Pigcode will automatically wake your thread when it completes."
            }));
        }

        let mut wake_guard = WaitWakeUpgradeGuard::new(Arc::clone(self), task.id.clone());
        let mut events_rx = self.scheduler.subscribe_events();
        let wait_fut = self.scheduler.wait_for_run(&started.run_id);
        tokio::pin!(wait_fut);
        let timeout_fut = tokio::time::sleep(Duration::from_millis(wait_timeout_ms));
        tokio::pin!(timeout_fut);

        let mut hit_pending_interaction = false;
        let mut settled_report = None;
        loop {
            tokio::select! {
                biased;
                () = ctx.cancel.cancelled() => break,
                report = &mut wait_fut => {
                    settled_report = report;
                    break;
                }
                () = &mut timeout_fut => break,
                ev = events_rx.recv() => {
                    if let Ok(HostEvent::RequestPending { request }) = ev
                        && request.thread_id == task.child_thread_id
                    {
                        hit_pending_interaction = true;
                        break;
                    }
                }
            }
        }

        if let Some(report) = settled_report {
            let active_grand = self
                .storage
                .count_active_delegated_children(task.child_thread_id.clone())
                .await
                .unwrap_or(0);
            if active_grand == 0 {
                let summary = reactor::resolve_child_summary_for_report(
                    &self.storage,
                    &task.child_thread_id,
                    Some(&report.run_id),
                    report.status,
                    report.error_message.as_deref(),
                )
                .await;
                let final_status = match report.status {
                    RunStatus::Completed => DelegatedTaskStatus::Completed,
                    RunStatus::Interrupted => DelegatedTaskStatus::Interrupted,
                    _ => DelegatedTaskStatus::Failed,
                };
                let transitioned = self
                    .storage
                    .settle_delegated_task_atomic(
                        task.id.clone(),
                        final_status,
                        Some(DelegationDeliveryState::Acknowledged),
                        Some(summary.clone()),
                        report.error_message.clone(),
                    )
                    .await
                    .unwrap_or(false);
                if !transitioned {
                    let _ignored = self
                        .storage
                        .mark_delegated_tasks_delivery_state(
                            vec![task.id.clone()],
                            None,
                            DelegationDeliveryState::Acknowledged,
                        )
                        .await;
                } else {
                    if let Ok(event) = self
                        .storage
                        .append_event(NewThreadEvent::new(
                            ctx.thread_id.clone(),
                            Some(ctx.run_id.clone()),
                            ThreadEventPayload::SubagentCompleted {
                                tool_id: followup_tool_call_id.clone(),
                                is_error: final_status != DelegatedTaskStatus::Completed,
                                summary: Some(summary.clone()),
                                child_thread_id: Some(task.child_thread_id.clone()),
                            },
                        ))
                        .await
                    {
                        self.scheduler
                            .broadcast_event(HostEvent::ThreadEvent { event });
                    }
                    self.scheduler.emit_thread_changed(&ctx.thread_id).await;
                }
                wake_guard.disarm();
                return Ok(json!({
                    "task_id": task.id,
                    "child_thread_id": task.child_thread_id.0,
                    "child_run_id": report.run_id.0,
                    "status": delegated_task_status_to_str(final_status),
                    "still_running": false,
                    "result_summary": summary,
                    "error_message": report.error_message,
                }));
            }
        }

        if let Ok(Some(parent_tid)) = self
            .storage
            .upgrade_delegated_task_wake_to_always(task.id.clone())
            .await
        {
            reactor::trigger_cohort_wakeup_if_pending(Arc::clone(self), parent_tid);
        }
        wake_guard.disarm();
        let mut status_json = self.build_task_status_payload(&task.id, false).await?;
        if let Some(obj) = status_json.as_object_mut() {
            obj.insert("still_running".to_owned(), json!(true));
            obj.insert(
                "hit_pending_interaction".to_owned(),
                json!(hit_pending_interaction),
            );
            obj.insert(
                "next_step".to_owned(),
                json!("Subagent follow-up is still running; stop polling and end your turn to wait for automatic wakeup."),
            );
        }
        Ok(status_json)
    }

    /// `task_status` tool implementation.
    pub async fn task_status(&self, ctx: &ToolCallContext, task_id: &str) -> Result<Value, String> {
        let task = self
            .storage
            .get_delegated_task(task_id.trim().to_owned())
            .await
            .map_err(|e| format!("failed to load task: {e}"))?
            .ok_or_else(|| format!("delegated task `{task_id}` not found"))?;
        if task.parent_thread_id != ctx.thread_id {
            return Err(format!(
                "delegated task `{task_id}` does not belong to this thread"
            ));
        }
        self.build_task_status_payload(&task.id, true).await
    }

    async fn build_task_status_payload(
        &self,
        task_id: &str,
        acknowledge_if_terminal: bool,
    ) -> Result<Value, String> {
        let view = self
            .storage
            .get_delegated_task_view(task_id.to_owned())
            .await
            .map_err(|e| format!("failed to hydrate task view: {e}"))?
            .ok_or_else(|| format!("delegated task `{task_id}` not found"))?;

        if acknowledge_if_terminal && view.work_state == DelegatedTaskWorkState::ResultAvailable {
            let _ignored = self
                .storage
                .mark_delegated_tasks_delivery_state(
                    vec![view.id.clone()],
                    None,
                    DelegationDeliveryState::Acknowledged,
                )
                .await;
        }

        let pending = self
            .storage
            .list_pending_requests(
                Some(view.child_thread_id.clone()),
                Some(PendingRequestStatus::Pending),
            )
            .await
            .unwrap_or_default();

        let mut pending_questions = Vec::new();
        let mut awaiting_human_approval = false;
        for req in pending {
            if let Ok(req_view) = req.to_view() {
                match req_view.kind {
                    PendingRequestKind::Question => {
                        pending_questions.push(json!({
                            "request_id": req_view.id.0,
                            "questions": req_view.questions,
                        }));
                    }
                    PendingRequestKind::Approval => {
                        awaiting_human_approval = true;
                    }
                }
            }
        }

        let work_state_str = match view.work_state {
            DelegatedTaskWorkState::Working => "working",
            DelegatedTaskWorkState::WaitingForChildren => "waiting_for_children",
            DelegatedTaskWorkState::ResultAvailable => "result_available",
        };

        let worktree_path = if let Some(ref wt_id) = view.worktree_id {
            self.storage
                .get_worktree(wt_id.clone())
                .await
                .ok()
                .flatten()
                .map(|wt| wt.cwd.unwrap_or(wt.path))
        } else {
            None
        };

        Ok(json!({
            "task_id": view.id,
            "child_thread_id": view.child_thread_id.0,
            "child_run_id": view.child_run_id.as_ref().map(|r| r.0.as_str()),
            "title": view.title,
            "role": view.role,
            "target_agent_id": view.target_agent_id,
            "target_instance_id": view.target_instance_id,
            "target_model_id": view.target_model_id,
            "isolation": view.isolation,
            "worktree_id": view.worktree_id.as_ref().map(|w| w.0.as_str()),
            "worktree_branch": view.worktree_branch,
            "worktree_path": worktree_path,
            "depth": view.depth,
            "status": delegated_task_status_to_str(view.status),
            "work_state": work_state_str,
            "awaiting_human_approval": awaiting_human_approval,
            "pending_questions": pending_questions,
            "result_summary": view.result_summary,
            "error_message": view.error_message,
            "created_at": view.created_at,
            "updated_at": view.updated_at,
            "completed_at": view.completed_at,
        }))
    }

    /// `task_cancel` tool implementation.
    pub async fn task_cancel(
        self: &Arc<Self>,
        ctx: &ToolCallContext,
        task_id: &str,
        reason: Option<&str>,
    ) -> Result<Value, String> {
        let task = self
            .storage
            .get_delegated_task(task_id.trim().to_owned())
            .await
            .map_err(|e| format!("failed to load task: {e}"))?
            .ok_or_else(|| format!("delegated task `{task_id}` not found"))?;
        if task.parent_thread_id != ctx.thread_id {
            return Err(format!(
                "delegated task `{task_id}` does not belong to this thread"
            ));
        }
        let reason_str = reason
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("父会话已取消该子代理任务");
        self.cancel_task_recursive(&task.id, reason_str).await?;
        // If cancelling this task resolved the last active sibling in its batch, rescue any
        // already-completed sibling tasks waiting on the cohort barrier!
        let remaining_siblings = self
            .storage
            .count_active_siblings_in_run(task.parent_thread_id.clone(), task.parent_run_id.clone())
            .await
            .unwrap_or(0);
        if remaining_siblings == 0 {
            reactor::trigger_cohort_wakeup_if_pending(
                Arc::clone(self),
                task.parent_thread_id.clone(),
            );
        }
        Ok(json!({
            "cancelled": true,
            "task_id": task.id,
            "child_thread_id": task.child_thread_id.0,
            "reason": reason_str,
        }))
    }

    /// Recursively cancels a delegated task and all of its active descendants.
    pub fn cancel_task_recursive<'a>(
        &'a self,
        task_id: &'a str,
        reason: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(task) = self
                .storage
                .get_delegated_task(task_id.to_owned())
                .await
                .map_err(|e| format!("failed to load delegated task: {e}"))?
            else {
                return Ok(());
            };

            // 1. Cancel any active grandchildren first.
            let children = self
                .storage
                .list_active_delegated_tasks_for_parent(task.child_thread_id.clone())
                .await
                .unwrap_or_default();
            for child in children {
                let _ignored = self.cancel_task_recursive(&child.id, reason).await;
            }

            // 2. Atomically transition task to Cancelled & Disposed BEFORE interrupting so
            //    reactor skips wakeup and never emits a duplicate `SubagentCompleted`.
            let transitioned = self
                .storage
                .settle_delegated_task_atomic(
                    task.id.clone(),
                    DelegatedTaskStatus::Cancelled,
                    Some(DelegationDeliveryState::Disposed),
                    None,
                    Some(reason.to_owned()),
                )
                .await
                .unwrap_or(false);

            // 3. Cancel any queued runs on the child thread, then interrupt the active run (if any).
            while self
                .scheduler
                .cancel_queued_run(&task.child_thread_id, None)
                .await
                .unwrap_or(false)
            {}
            let _ignored = self
                .scheduler
                .interrupt_run_without_cascade(&task.child_thread_id, None)
                .await;

            // 4. Close the parent's inline Subagent card if this call won the terminal transition.
            if transitioned {
                if let Ok(event) = self
                    .storage
                    .append_event(NewThreadEvent::new(
                        task.parent_thread_id.clone(),
                        Some(task.parent_run_id.clone()),
                        ThreadEventPayload::SubagentCompleted {
                            tool_id: task.tool_call_id.clone(),
                            is_error: true,
                            summary: Some(reason.to_owned()),
                            child_thread_id: Some(task.child_thread_id.clone()),
                        },
                    ))
                    .await
                {
                    self.scheduler
                        .broadcast_event(HostEvent::ThreadEvent { event });
                }
                self.scheduler
                    .emit_thread_changed(&task.parent_thread_id)
                    .await;
            }
            self.scheduler
                .emit_thread_changed(&task.child_thread_id)
                .await;
            Ok(())
        })
    }

    /// Cascades cancellation to all active delegated child tasks owned by `parent_thread_id`
    /// (invoked automatically when the user stops a parent thread).
    pub async fn cascade_cancel_for_parent(&self, parent_thread_id: &ThreadId, reason: &str) {
        let active = self
            .storage
            .list_active_delegated_tasks_for_parent(parent_thread_id.clone())
            .await
            .unwrap_or_default();
        if active.is_empty() {
            return;
        }
        debug!(
            parent_thread_id = %parent_thread_id.0,
            active_children = active.len(),
            "cascading parent interrupt to active delegated subagents"
        );
        for task in active {
            if let Err(err) = self.cancel_task_recursive(&task.id, reason).await {
                warn!(
                    task_id = %task.id,
                    error = %err,
                    "failed to cascade-cancel delegated child task"
                );
            }
        }
    }

    /// `child_question_respond` tool implementation — strictly rejects `Approval` requests to
    /// preserve the human-only tool approval security boundary!
    pub async fn child_question_respond(
        &self,
        ctx: &ToolCallContext,
        input: ChildQuestionRespondInput,
    ) -> Result<Value, String> {
        let task = self
            .storage
            .get_delegated_task(input.task_id.trim().to_owned())
            .await
            .map_err(|e| format!("failed to load delegated task: {e}"))?
            .ok_or_else(|| format!("delegated task `{}` not found", input.task_id))?;

        if task.parent_thread_id != ctx.thread_id {
            return Err(format!(
                "delegated task `{}` does not belong to this thread",
                input.task_id
            ));
        }

        let request_id = RequestId(input.request_id.trim().to_owned());
        let pending = self
            .storage
            .get_pending_request(request_id.clone())
            .await
            .map_err(|e| format!("failed to load pending request: {e}"))?
            .ok_or_else(|| format!("pending request `{}` not found", request_id.0))?;

        if pending.thread_id != task.child_thread_id {
            return Err(format!(
                "pending request `{}` does not belong to delegated task `{}`",
                request_id.0, task.id
            ));
        }

        if pending.kind != PendingRequestKind::Question {
            return Err(
                "Permission approvals can only be decided by the human user in Pigcode Desktop or Mobile; parent agents cannot approve child tool calls."
                    .to_owned(),
            );
        }

        let state = self
            .scheduler
            .approvals()
            .answer_question(&request_id, input.answers)
            .await
            .map_err(|e| format!("failed to answer child question: {e}"))?;

        Ok(json!({
            "answered": true,
            "task_id": task.id,
            "request_id": request_id.0,
            "state": format!("{state:?}"),
        }))
    }

    pub(crate) fn record_pending_question_wake(
        &self,
        request_id: RequestId,
        parent_thread_id: ThreadId,
        wake_run_id: RunId,
    ) {
        let mut guard = self
            .pending_question_wakes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(request_id, (parent_thread_id, wake_run_id));
    }

    pub(crate) fn take_pending_question_wake(
        &self,
        request_id: &RequestId,
    ) -> Option<(ThreadId, RunId)> {
        let mut guard = self
            .pending_question_wakes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(request_id)
    }

    async fn cleanup_unused_worktree(&self, cleanup: Option<(PathBuf, PathBuf, WorktreeId)>) {
        if let Some((proj_root, wt_path, wt_id)) = cleanup {
            let _ignored = remove_worktree(
                &self.git_cli,
                &RemoveWorktreeRequest {
                    project_path: proj_root,
                    worktree_path: wt_path,
                    external: false,
                    force: true,
                },
            )
            .await;
            let _ignored = self.storage.mark_worktree_deleted(wt_id).await;
        }
    }

    /// Computes built-in `disallowed_tools` for a delegated child run based on its persisted
    /// `role` preset and effective `plan_mode` (used when direct follow-ups, retries, or grandchild
    /// wakeups start a run on a delegated child thread outside `delegate_task` / `task_message`).
    pub(crate) async fn compute_disallowed_tools_for_child_role(
        &self,
        agent_id: &str,
        role: Option<&str>,
        plan_mode: bool,
    ) -> Vec<String> {
        let allowed_tools = if let Some(role_name) = role.map(str::trim).filter(|s| !s.is_empty()) {
            self.resolver
                .list_subagent_profiles()
                .await
                .into_iter()
                .find(|p| {
                    p.enabled
                        && (p.id.eq_ignore_ascii_case(role_name)
                            || p.name.eq_ignore_ascii_case(role_name))
                })
                .map(|p| p.allowed_tools)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        compute_disallowed_builtin_tools_for_agent(agent_id, &allowed_tools, plan_mode)
    }

    /// Helper used by [`DelegationReactor`] to load a parent thread's resolved [`AgentLaunchConfig`]
    /// so automatic wakeup runs reuse the parent's warm CLI process without config drift.
    pub(crate) async fn resolve_parent_launch_config(
        &self,
        project_id: &str,
        agent_id: &str,
        instance_id: Option<&str>,
    ) -> Option<AgentLaunchConfig> {
        let query = instance_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(agent_id);
        self.project_resolver(Some(project_id))
            .resolve_target(query)
            .await
            .ok()
            .filter(|t| {
                t.enabled
                    && t.agent_id == agent_id
                    && instance_id.is_none_or(|id| id == t.instance_id)
            })
            .map(|t| t.launch_config)
    }
}

fn derive_task_title(explicit: Option<&str>, prompt: &str) -> String {
    if let Some(t) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return truncate_chars(t, 72);
    }
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("子代理任务");
    truncate_chars(first_line, 72)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Mounted cross-agent delegation subsystem owned by `HostRuntime`.
pub struct DelegationSubsystem {
    service: Arc<DelegationService>,
    shutdown_tx: watch::Sender<bool>,
    reactor_task: Option<JoinHandle<()>>,
    bridge: McpBridgeHandle,
}

impl fmt::Debug for DelegationSubsystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DelegationSubsystem")
            .field("service", &self.service)
            .finish()
    }
}

impl DelegationSubsystem {
    /// Mounts the delegation MCP subroute (`delegation`), attaches the service to `scheduler` for
    /// cascade-cancel & per-turn subroute / Codex `dynamicTools` activation, and spawns the
    /// background [`DelegationReactor`].
    pub fn mount(
        host_id: HostId,
        storage: StorageHandle,
        scheduler: RunScheduler,
        git_cli: GitCli,
        bridge: McpBridgeHandle,
        resolver: Arc<dyn AgentInstanceResolver>,
    ) -> Result<Self, McpBridgeError> {
        let service = Arc::new(DelegationService::new(
            host_id,
            storage,
            scheduler.clone(),
            git_cli,
            resolver,
        ));

        let all_handler: Arc<dyn McpSubrouteHandler> =
            Arc::new(DelegationMcpHandler::new(Arc::clone(&service)));

        bridge.mount_subroute(DELEGATION_SUBROUTE_ALL, all_handler)?;

        scheduler.set_delegation_service(Some(Arc::clone(&service)));

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let reactor_task = DelegationReactor::spawn(Arc::clone(&service), shutdown_rx);

        Ok(Self {
            service,
            shutdown_tx,
            reactor_task: Some(reactor_task),
            bridge,
        })
    }

    #[must_use]
    pub fn service(&self) -> Arc<DelegationService> {
        Arc::clone(&self.service)
    }

    /// Gracefully stops the background reactor and unmounts the MCP subroute.
    pub async fn shutdown(mut self) {
        let _ignored = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.reactor_task.take() {
            let _ignored = handle.await;
        }
        self.bridge.unmount_subroute(DELEGATION_SUBROUTE_ALL);
    }
}

impl Drop for DelegationSubsystem {
    fn drop(&mut self) {
        let _ignored = self.shutdown_tx.send_replace(true);
        if let Some(handle) = self.reactor_task.take() {
            handle.abort();
        }
    }
}
