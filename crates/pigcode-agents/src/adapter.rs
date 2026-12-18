//! Unified [`AgentAdapter`] trait, capability flags, locked execution policy snapshots,
//! normalized adapter events, and interaction callbacks shared by `claude/` (M1-10) and `acp/` (M1-11).

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use pigcode_protocol::{
    AgentInstanceOption, AgentModelOption, AgentUsageWindow, ApprovalDecision, ApprovalPayload,
    DeltaKind, ErrorCode, ImageAttachmentRef, NoticeLevel, PermissionMode, PlanStep,
    QuestionAnswer, QuestionItem, RunId, SkillRef, ThreadId,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::watch;

use crate::mcp::CompiledMcpServer;
use crate::mcp::McpBridgeEndpoint;

/// Dyn-compatible boxed future returned by async [`AgentAdapter`] and callback trait methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Number of boolean capability hint flags exposed by [`AgentFeatures`] (RFC 02 §5.1).
pub const AGENT_FEATURE_FLAG_COUNT: usize = 14;

/// 14 UI and orchestration capability flags declared by each [`AgentAdapter`] (RFC 02 §5.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentFeatures {
    /// Emits incremental assistant text deltas (`DeltaKind::Text`).
    pub streaming_text: bool,
    /// Emits incremental or completed reasoning/thinking blocks.
    pub reasoning: bool,
    /// Emits structured tool start/completion lifecycle events.
    pub tool_calls: bool,
    /// Tracks nested subagent executions linked via `parent_tool_use_id`.
    pub subagents: bool,
    /// Supports independent `plan_mode` toggling and structured plan updates.
    pub plan_mode: bool,
    /// Supports interactive tool execution approval prompts.
    pub tool_approvals: bool,
    /// Supports `allow-for-session` grants (e.g. Claude `updatedPermissions` or ACP session grants).
    pub session_grants: bool,
    /// Supports structured interactive user questions (e.g. `AskUserQuestion` or ACP `interaction_`).
    pub interactive_questions: bool,
    /// Supports graceful protocol-level interruption prior to process-tree signal escalation.
    pub graceful_interrupt: bool,
    /// Supports resuming persisted native CLI/protocol sessions across turns or restarts.
    pub session_resume: bool,
    /// Supports forking an existing native session into a branched conversation.
    pub session_fork: bool,
    /// Supports runtime model discovery and explicit model selection.
    pub model_selection: bool,
    /// Supports configurable reasoning effort tiers.
    pub effort_levels: bool,
    /// Supports local Streamable HTTP MCP bridge injection (falls back to stdio when `false`).
    pub mcp_http: bool,
}

impl AgentFeatures {
    /// Returns an ordered array of all 14 `(flag_name, enabled)` pairs for diagnostics/UI projection.
    #[must_use]
    pub const fn as_pairs(self) -> [(&'static str, bool); AGENT_FEATURE_FLAG_COUNT] {
        [
            ("streamingText", self.streaming_text),
            ("reasoning", self.reasoning),
            ("toolCalls", self.tool_calls),
            ("subagents", self.subagents),
            ("planMode", self.plan_mode),
            ("toolApprovals", self.tool_approvals),
            ("sessionGrants", self.session_grants),
            ("interactiveQuestions", self.interactive_questions),
            ("gracefulInterrupt", self.graceful_interrupt),
            ("sessionResume", self.session_resume),
            ("sessionFork", self.session_fork),
            ("modelSelection", self.model_selection),
            ("effortLevels", self.effort_levels),
            ("mcpHttp", self.mcp_http),
        ]
    }
}

/// Immutable execution policy snapshot locked at the moment a run starts (RFC 02 §5.1).
///
/// Combines the four canonical [`PermissionMode`] tiers (`approval-required`,
/// `auto-accept-edits`, `auto`, `full-access`) with the orthogonal `plan_mode` boolean
/// plus optional model and reasoning effort overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionPolicySnapshot {
    pub permission_mode: PermissionMode,
    pub plan_mode: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// When `true` (used by Bot runs with a Host `RunApprovalPolicy`),
    /// adapters MUST NOT engage blind CLI/ACP bypass modes (`bypassPermissions`,
    /// `--allow-dangerously-skip-permissions`, Codex `approvalPolicy = "never"`, or ACP
    /// local `try_auto_approve_option`). Every tool call routes through Host `ApprovalBridge`
    /// where `RunApprovalPolicy` enforces `excluded_folders` & external action gates and still
    /// auto-allows policy-permitted operations seamlessly.
    #[serde(default)]
    pub enforce_host_approval_hooks: bool,
}

impl ExecutionPolicySnapshot {
    /// Creates a new locked policy snapshot for a run.
    #[must_use]
    pub fn new(permission_mode: PermissionMode, plan_mode: bool) -> Self {
        Self {
            permission_mode,
            plan_mode,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: false,
        }
    }

    /// Attaches an explicit model identifier to this snapshot.
    #[must_use]
    pub fn with_model(mut self, model_id: Option<String>) -> Self {
        self.model_id = model_id;
        self
    }

    /// Attaches an explicit reasoning effort tier to this snapshot.
    #[must_use]
    pub fn with_effort(mut self, effort: Option<String>) -> Self {
        self.effort = effort;
        self
    }

    /// Returns whether this snapshot forbids auto-approving interactive permissions or mode switches.
    #[must_use]
    pub const fn requires_explicit_approval_for_mode_switch(&self) -> bool {
        // RFC 02 §5.3: `plan_mode` and mode transitions are never auto-approved.
        true
    }
}

/// All four canonical permission modes supported by the Pigcode host kernel.
pub const ALL_PERMISSION_MODES: [PermissionMode; 4] = [
    PermissionMode::ApprovalRequired,
    PermissionMode::AutoAcceptEdits,
    PermissionMode::Auto,
    PermissionMode::FullAccess,
];

/// Configuration passed to an [`AgentAdapter`] when detecting binaries, listing models/commands,
/// or spawning a native Agent session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLaunchConfig {
    /// Configured instance identifier (allows multiple distinct profiles of the same adapter).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Optional explicit executable path overriding `PATH` discovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    /// User-supplied extra CLI arguments (adapters filter managed flags).
    #[serde(default)]
    pub launch_args: Vec<String>,
    /// Explicit environment variables injected ONLY into the child process (never global env).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Ambient host environment variable names explicitly stripped from the child process before
    /// applying [`Self::env`] (used for isolated multi-instance auth profiles such as Antigravity).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_remove: Vec<String>,
    /// Optional explicit API key (only injected when explicitly configured so local login state is preserved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    /// Pre-augmented `PATH` value computed by `HostConfig::effective_path()`.
    #[serde(skip)]
    pub effective_path: Option<OsString>,
    /// Profile directory path used for tracking live child processes in `agent-processes.json`.
    #[serde(skip)]
    pub profile_dir: Option<PathBuf>,
    /// Deterministic fingerprint of the effective Account Pool account for hot-swap restarts.
    #[serde(skip)]
    pub account_fingerprint: Option<String>,
    /// Optional host-supplied system-prompt appendix (e.g. cross-agent orchestration rules passed
    /// to Claude Code via `--append-system-prompt`).
    #[serde(skip)]
    pub append_system_prompt: Option<String>,
    /// Optional Codex `turn/start` `additionalContext` entries (`< 4,000` UTF-8 bytes each).
    #[serde(skip)]
    pub codex_additional_context: BTreeMap<String, String>,
    /// Optional Codex `thread/start` `dynamicTools` specs exposed as top-level `type: "function"` tools.
    #[serde(skip)]
    pub codex_dynamic_tools: Vec<Value>,
    /// Optional built-in tool names explicitly denied for this run (e.g. enforced from a
    /// `SubagentProfile`'s `allowed_tools` allowlist or read-only plan guard).
    #[serde(skip)]
    pub disallowed_tools: Vec<String>,
    /// Adapter-specific configuration payload (e.g. custom ACP command definition).
    #[serde(default)]
    pub extra: Value,
}

/// Authentication state discovered during [`AgentAdapter::detect`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthStatus {
    pub logged_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// Availability and diagnostic probe returned by [`AgentAdapter::detect`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetection {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AgentAuthStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Slash command metadata advertised by an [`AgentAdapter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentSlashCommand {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument_hint: Option<String>,
}

/// Parameters passed to [`AgentAdapter::create_session`].
#[derive(Debug, Clone)]
pub struct CreateSessionRequest {
    /// Host `agent_sessions.id` primary key assigned to this session record.
    pub host_session_id: String,
    pub thread_id: ThreadId,
    /// Working directory where the Agent operates (project root or Git worktree `cwd`).
    pub cwd: PathBuf,
    /// Previously captured native CLI/protocol session ID to resume, if any.
    pub resume_native_session_id: Option<String>,
    /// Whether to fork the resumed native session instead of continuing in place.
    pub fork_session: bool,
    /// Locked execution policy snapshot for this run.
    pub policy: ExecutionPolicySnapshot,
    /// Adapter launch configuration and child-process environment overrides.
    pub launch_config: AgentLaunchConfig,
    /// Optional local Streamable HTTP MCP bridge endpoint for shared host tools.
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    /// Compiled effective MCP servers (managed + external discovered, unsealed in memory).
    pub compiled_mcp: Vec<CompiledMcpServer>,
    /// Optional ephemeral Claude Code `--settings` JSON payload (e.g. disabled native `skillOverrides`).
    pub claude_settings_json: Option<Value>,
    /// Deterministic SHA-256 fingerprint across compiled capabilities for live process hot-restart.
    pub capabilities_fingerprint: String,
}

/// Live adapter session handle returned by [`AgentAdapter::create_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterSessionHandle {
    /// Adapter-internal session handle key passed to `send`, `interrupt`, and `dispose`.
    pub session_id: String,
    /// Native CLI/protocol session identifier if already known during session creation.
    pub native_session_id: Option<String>,
    /// Indicates whether this session can only be reused while the underlying live process
    /// remains resident (e.g. ACP `liveOnly` sessions without persistent disk resume).
    pub live_only: bool,
}

/// Cooperative cancellation signal shared between the scheduler and an active adapter turn.
#[derive(Clone)]
pub struct CancelSignal {
    rx: watch::Receiver<bool>,
}

impl fmt::Debug for CancelSignal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelSignal")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancelSignal {
    /// Creates a new `(CancelController, CancelSignal)` pair.
    #[must_use]
    pub fn channel() -> (CancelController, Self) {
        let (tx, rx) = watch::channel(false);
        (CancelController { tx }, Self { rx })
    }

    /// Returns `true` if cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolves once cancellation is triggered (or immediately if already cancelled).
    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

/// Sender half of [`CancelSignal`] held by the scheduler to interrupt a running turn.
#[derive(Clone)]
pub struct CancelController {
    tx: watch::Sender<bool>,
}

impl fmt::Debug for CancelController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelController")
            .field("cancelled", &*self.tx.borrow())
            .finish()
    }
}

impl CancelController {
    /// Signals cancellation to all holders of the paired [`CancelSignal`].
    pub fn cancel(&self) {
        let _ = self.tx.send_replace(true);
    }

    /// Returns `true` if cancellation was already triggered.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }

    /// Subscribes a new [`CancelSignal`] receiver linked to this controller.
    #[must_use]
    pub fn signal(&self) -> CancelSignal {
        CancelSignal {
            rx: self.tx.subscribe(),
        }
    }
}

/// Interactive tool approval request raised by an [`AgentAdapter`] mid-turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    /// Adapter-native request identifier (e.g. Claude `control_request.request_id` or ACP RPC id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_request_id: Option<String>,
    /// Canonical user-facing tool approval payload.
    pub payload: ApprovalPayload,
    /// Optional adapter-supplied permission update rules returned on `allow-for-session`
    /// (e.g. Claude `permission_suggestions` -> `updatedPermissions`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_suggestions: Option<Value>,
    /// `true` for plan/permission mode transitions (e.g. `ExitPlanMode` / ACP `switch_mode` /
    /// Codex `item/permissions/requestApproval`), which MUST NEVER be auto-approved and are denied
    /// in unattended Bot runs.
    #[serde(default)]
    pub is_mode_switch: bool,
    /// `true` when the active session forbids automatic approval of this tool call (e.g. ACP
    /// `plan_mode` active) without implying the tool itself is a permission mode transition.
    #[serde(default)]
    pub forbid_auto_approve: bool,
}

/// Resolution returned to an [`AgentAdapter`] after an approval callback settles.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResolution {
    pub decision: ApprovalDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Optional permission grants to echo back to the CLI on `allow-for-session`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_permissions: Option<Value>,
    /// Optional rewritten tool input payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_input: Option<Value>,
    /// `true` when satisfied automatically without user intervention (e.g. built-in `thread_read`).
    #[serde(default)]
    pub auto_approved: bool,
}

impl ApprovalResolution {
    /// Constructs an automatic allow-once decision for safe built-in read-only tools.
    #[must_use]
    pub fn auto_allow() -> Self {
        Self {
            decision: ApprovalDecision::AllowOnce,
            reason: None,
            updated_permissions: None,
            updated_input: None,
            auto_approved: true,
        }
    }

    /// Constructs a safe deny resolution with an explanatory reason.
    #[must_use]
    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            decision: ApprovalDecision::Deny,
            reason: Some(reason.into()),
            updated_permissions: None,
            updated_input: None,
            auto_approved: false,
        }
    }

    /// Returns `true` if the tool call was permitted (`allow-once` or `allow-for-session`).
    #[must_use]
    pub const fn is_allowed(&self) -> bool {
        matches!(
            self.decision,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowForSession
        )
    }
}

/// Interactive user question request raised by an [`AgentAdapter`] mid-turn
/// (e.g. Claude `AskUserQuestion` or ACP `interaction_` permission prompt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_request_id: Option<String>,
    pub questions: Vec<QuestionItem>,
}

/// Resolution returned to an [`AgentAdapter`] after a user question callback settles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuestionResolution {
    /// `true` when the user supplied answers; `false` when cancelled/interrupted/shutting down.
    pub answered: bool,
    #[serde(default)]
    pub answers: Vec<QuestionAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl QuestionResolution {
    /// Constructs a fulfilled user answer payload.
    #[must_use]
    pub fn answered(answers: Vec<QuestionAnswer>) -> Self {
        Self {
            answered: true,
            answers,
            reason: None,
        }
    }

    /// Constructs a safe cancelled/unanswered resolution (used on run interrupt or host shutdown).
    #[must_use]
    pub fn cancelled(reason: impl Into<String>) -> Self {
        Self {
            answered: false,
            answers: Vec::new(),
            reason: Some(reason.into()),
        }
    }
}

/// Callback interface injected into [`SendTurnRequest`] allowing adapters to request
/// interactive tool approvals and user questions through the host's `ApprovalBridge`.
pub trait AgentInteractionHandler: Send + Sync {
    /// Requests approval for a tool invocation, blocking until resolved, interrupted, or auto-approved.
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>>;

    /// Presents structured questions to the user, blocking until answered or interrupted.
    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>>;

    /// Registers the exact MCP server wire name under which this active adapter session mounted
    /// Pigcode's Host-owned built-in MCP bridge (`McpBridgeEndpoint`), or `None` when no Host
    /// bridge is mounted. Built-in MCP shortcut auto-approval ONLY trusts tools belonging to the
    /// exact server name registered here for the current run.
    fn register_builtin_mcp_bridge_server(&self, _server_name: Option<String>) {}

    /// Dispatches a Codex `item/tool/call` dynamic tool invocation when registered by the host.
    ///
    /// Returns `Some((text, is_error))` if handled, or `None` if the tool is unknown.
    fn call_dynamic_tool<'a>(
        &'a self,
        _tool_name: &'a str,
        _arguments: Value,
    ) -> BoxFuture<'a, Option<(String, bool)>> {
        Box::pin(async { None })
    }
}

/// Default fallback prompt sent to multimodal agents when the user attaches images without text.
pub const DEFAULT_IMAGE_ONLY_PROMPT: &str = "请查看附带的图片";

/// Resolved image attachment metadata paired with its host-local file path for adapter delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnImageAttachment {
    pub meta: ImageAttachmentRef,
    pub path: PathBuf,
}

/// Formats a prompt with `[Attached image: <path> (<file_name>)]` fallback annotations for
/// adapters that do not natively accept multimodal image content blocks.
#[must_use]
pub fn format_prompt_with_attachment_fallback(
    prompt: &str,
    attachments: &[TurnImageAttachment],
) -> String {
    if attachments.is_empty() {
        return prompt.to_owned();
    }
    let notes: Vec<String> = attachments
        .iter()
        .map(|att| {
            format!(
                "[Attached image: {} ({})]",
                att.path.display(),
                att.meta.file_name
            )
        })
        .collect();
    let suffix = notes.join("\n");
    if prompt.trim().is_empty() {
        format!("{DEFAULT_IMAGE_ONLY_PROMPT}\n{suffix}")
    } else {
        format!("{prompt}\n\n{suffix}")
    }
}

/// Native `/compact` capability declaration for an [`AgentAdapter`] (aligned with Orca's
/// `AgentSessionCapabilities.compact` & `compactInstructions`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentCompactionSupport {
    /// Whether the Agent supports invoking native context compaction (`compact_turn`).
    pub supported: bool,
    /// Whether `/compact <instructions>` passes custom focus text into the native compaction call.
    /// Explicitly `false` for Codex (`thread/compact/start` takes no text), OpenCode, and
    /// Antigravity (`agy` executes text after `/compact` as a separate turn).
    pub supports_instructions: bool,
}

/// Formats a text-driven native `/compact` prompt (exact match to Orca `agentSessionCompactCommandText`).
#[must_use]
pub fn format_compact_command_text(instructions: Option<&str>) -> String {
    match instructions.map(str::trim).filter(|s| !s.is_empty()) {
        Some(focus) => format!("/compact {focus}"),
        None => "/compact".to_owned(),
    }
}

/// Parameters passed to [`AgentAdapter::compact_turn`] to execute an asynchronous native context
/// compaction turn on an active (or resumed) Agent session.
pub struct CompactTurnRequest {
    /// Adapter session handle ID returned by [`AgentAdapter::create_session`].
    pub session_id: String,
    /// Host `agent_sessions.id` record identifier.
    pub host_session_id: String,
    /// Native CLI/protocol session ID to compact.
    pub native_session_id: Option<String>,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub cwd: PathBuf,
    /// Optional user focus instructions (only populated when `compaction_support().supports_instructions`).
    pub instructions: Option<String>,
    /// Last known pre-compaction context occupancy (tokens) for providers such as Codex that
    /// report post-compaction usage without repeating the pre-compaction baseline after resume.
    pub prior_context_tokens: Option<u64>,
    /// Locked execution policy snapshot for this run.
    pub policy: ExecutionPolicySnapshot,
    /// Optional local Streamable HTTP MCP bridge endpoint.
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    /// Compiled effective MCP servers.
    pub compiled_mcp: Vec<CompiledMcpServer>,
    /// Optional ephemeral Claude Code `--settings` JSON payload.
    pub claude_settings_json: Option<Value>,
    /// Deterministic SHA-256 fingerprint across compiled capabilities for live process hot-restart.
    pub capabilities_fingerprint: String,
    /// Cooperative cancellation token triggered on user interrupt or host shutdown.
    pub cancel: CancelSignal,
    /// Interactive approval and question callback bridge.
    pub interactions: Arc<dyn AgentInteractionHandler>,
}

impl fmt::Debug for CompactTurnRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompactTurnRequest")
            .field("session_id", &self.session_id)
            .field("host_session_id", &self.host_session_id)
            .field("native_session_id", &self.native_session_id)
            .field("thread_id", &self.thread_id)
            .field("run_id", &self.run_id)
            .field("cwd", &self.cwd)
            .field("has_instructions", &self.instructions.is_some())
            .field("prior_context_tokens", &self.prior_context_tokens)
            .field("policy", &self.policy)
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

/// Parameters passed to [`AgentAdapter::steer_turn`] to inject a mid-turn follow-up message
/// into an actively running Agent turn without interrupting it.
#[derive(Debug, Clone)]
pub struct SteerTurnRequest {
    pub session_id: String,
    pub run_id: RunId,
    pub cwd: PathBuf,
    pub prompt: String,
    pub attachments: Vec<TurnImageAttachment>,
    pub skill_refs: Vec<SkillRef>,
}

/// Parameters passed to [`AgentAdapter::send`] to execute one turn on a session.
pub struct SendTurnRequest {
    /// Adapter session handle ID returned by [`AgentAdapter::create_session`].
    pub session_id: String,
    /// Host `agent_sessions.id` record identifier.
    pub host_session_id: String,
    /// Native CLI/protocol session ID if already known.
    pub native_session_id: Option<String>,
    pub thread_id: ThreadId,
    pub run_id: RunId,
    pub cwd: PathBuf,
    /// Effective prompt text (either original user prompt or handoff-augmented prompt).
    pub prompt: String,
    /// Resolved image attachments accompanying this user turn.
    pub attachments: Vec<TurnImageAttachment>,
    /// Explicit `$skill` references accompanying this user turn.
    pub skill_refs: Vec<SkillRef>,
    /// Locked execution policy snapshot for this run.
    pub policy: ExecutionPolicySnapshot,
    /// Optional local Streamable HTTP MCP bridge endpoint.
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    /// Compiled effective MCP servers (managed + external discovered, unsealed in memory).
    pub compiled_mcp: Vec<CompiledMcpServer>,
    /// Optional ephemeral Claude Code `--settings` JSON payload (e.g. disabled native `skillOverrides`).
    pub claude_settings_json: Option<Value>,
    /// Deterministic SHA-256 fingerprint across compiled capabilities for live process hot-restart.
    pub capabilities_fingerprint: String,
    /// Cooperative cancellation token triggered on user interrupt or host shutdown.
    pub cancel: CancelSignal,
    /// Interactive approval and question callback bridge.
    pub interactions: Arc<dyn AgentInteractionHandler>,
}

impl fmt::Debug for SendTurnRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendTurnRequest")
            .field("session_id", &self.session_id)
            .field("host_session_id", &self.host_session_id)
            .field("native_session_id", &self.native_session_id)
            .field("thread_id", &self.thread_id)
            .field("run_id", &self.run_id)
            .field("cwd", &self.cwd)
            .field("attachments_count", &self.attachments.len())
            .field("skill_refs_count", &self.skill_refs.len())
            .field("compiled_mcp_count", &self.compiled_mcp.len())
            .field("capabilities_fingerprint", &self.capabilities_fingerprint)
            .field("policy", &self.policy)
            .field("has_mcp_endpoint", &self.mcp_endpoint.is_some())
            .field("cancelled", &self.cancel.is_cancelled())
            .finish()
    }
}

/// Normalized event emitted by an [`AgentAdapter`] during [`AgentAdapter::send`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum AgentEvent {
    /// Emitted as soon as the native CLI/protocol assigns or confirms a session ID.
    SessionStarted {
        native_session_id: String,
        /// Model reported by the adapter's native session, when available.
        model_id: Option<String>,
    },
    /// The native runtime reported which model it selected for the current turn.
    ModelObserved { model_id: String },
    /// Ephemeral streaming delta forwarded via `HostEvent::ThreadDelta` (not persisted per chunk).
    Delta {
        kind: DeltaKind,
        delta: String,
        tool_id: Option<String>,
        parent_tool_use_id: Option<String>,
    },
    /// Completed assistant message persisted to `thread_events` and projected into `thread_items`.
    MessageAssistant {
        text: String,
        parent_tool_use_id: Option<String>,
    },
    /// Completed reasoning block persisted to `thread_events`.
    Reasoning {
        text: String,
        parent_tool_use_id: Option<String>,
    },
    /// Structured tool invocation start.
    ToolStarted {
        tool_id: String,
        tool_name: String,
        summary: Option<String>,
        input: Option<Value>,
        parent_tool_use_id: Option<String>,
    },
    /// Structured tool invocation completion.
    ToolCompleted {
        tool_id: String,
        tool_name: String,
        is_error: bool,
        output: Option<String>,
        parent_tool_use_id: Option<String>,
    },
    /// Nested subagent task start.
    SubagentStarted {
        tool_id: String,
        name: Option<String>,
        prompt: Option<String>,
    },
    /// Nested subagent task completion.
    SubagentCompleted {
        tool_id: String,
        is_error: bool,
        summary: Option<String>,
    },
    /// Structured plan step list update.
    PlanUpdated { steps: Vec<PlanStep> },
    /// Informational, warning, or error notice persisted to `thread_events`.
    Notice {
        key: Option<String>,
        message: String,
        level: Option<NoticeLevel>,
    },
    /// Reports an agent-initiated execution mode transition (e.g. `ExitPlanMode`).
    PolicyModeChanged {
        permission_mode: Option<PermissionMode>,
        plan_mode: Option<bool>,
    },
    /// Live subscription rate-limit utilization window observed during a turn (e.g. Claude
    /// `rate_limit_event`), forwarded into `AgentUsageManager`.
    RateLimitObserved {
        window: AgentUsageWindow,
        plan: Option<String>,
    },
    /// Ephemeral live context window occupancy & token breakdown observed mid-turn
    /// (e.g. Claude `assistant.message.usage` or ACP `usage_update`), forwarded via
    /// `HostEvent::ThreadContextUsageUpdated`. This event's `cached_input_tokens`
    /// includes cache reads and writes. The `last_*` fields remain separate.
    ContextUsageUpdated(TurnUsageStats),
    /// Native context compaction boundary observed (either manual `/compact` or passive
    /// auto-compaction by the underlying Agent).
    ContextCompacted {
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        summary: Option<String>,
        /// Whether the provider already emitted a fresh post-compaction `ContextUsageUpdated`
        /// during this compaction; when `false` and `post_tokens` is `None`, the host clears stale
        /// pre-compaction context occupancy so the ring does not stay stuck at a stale value.
        usage_fresh: bool,
    },
    /// Non-visible liveness pulse resetting the run stall timer.
    Activity,
}

/// Token & cost telemetry captured during or on completion of an agent turn.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnUsageStats {
    pub prompt_cache_expires_at_ms: Option<i64>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    /// Cache creation (write) token portion when reported separately.
    pub cache_creation_tokens: u64,
    /// Reasoning / thinking token portion when reported separately.
    pub reasoning_tokens: u64,
    /// Exact single-request context window occupancy (`input + cache_read + cache_creation`
    /// of the latest main-thread API turn, or ACP `usage_update.used`).
    pub context_used_tokens: Option<u64>,
    /// Model context window limit in tokens reported by the adapter (`modelUsage.contextWindow`
    /// or ACP `usage_update.size`).
    pub context_window: Option<u64>,
    /// Fresh input tokens of the most recent single API request in this turn.
    pub last_input_tokens: Option<u64>,
    /// Cache read tokens of the most recent single API request in this turn.
    pub last_cache_read_tokens: Option<u64>,
    /// Cache creation tokens of the most recent single API request in this turn.
    pub last_cache_creation_tokens: Option<u64>,
    /// Output tokens of the most recent single API request in this turn.
    pub last_output_tokens: Option<u64>,
    /// Reasoning tokens of the most recent single API request in this turn.
    pub last_reasoning_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub model_id: Option<String>,
}

impl TurnUsageStats {
    /// Returns `true` when at least one non-zero token counter or cost value was reported.
    #[must_use]
    pub fn has_data(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cached_input_tokens > 0
            || self.cache_creation_tokens > 0
            || self.reasoning_tokens > 0
            || self.context_used_tokens.is_some_and(|v| v > 0)
            || self.cost_usd.is_some()
    }

    fn single_request_tokens(&self) -> Option<u64> {
        self.context_used_tokens.or_else(|| {
            (self.last_input_tokens.is_some()
                || self.last_cache_read_tokens.is_some()
                || self.last_cache_creation_tokens.is_some())
            .then(|| {
                self.last_input_tokens
                    .unwrap_or(0)
                    .saturating_add(self.last_cache_read_tokens.unwrap_or(0))
                    .saturating_add(self.last_cache_creation_tokens.unwrap_or(0))
            })
        })
    }

    /// Final v1 records from adapters reporting cache reads and writes
    /// separately must include writes when only the totals are known.
    #[must_use]
    pub(super) fn with_split_cache_fallback(mut self) -> Self {
        if self.cache_creation_tokens > 0 && self.single_request_tokens().is_none() {
            self.context_used_tokens = Some(
                self.input_tokens
                    .saturating_add(self.cached_input_tokens)
                    .saturating_add(self.cache_creation_tokens),
            );
        }
        self
    }

    /// Returns the effective current context occupancy in tokens.
    #[must_use]
    pub fn effective_context_used(&self) -> u64 {
        self.single_request_tokens()
            .unwrap_or_else(|| self.input_tokens.saturating_add(self.cached_input_tokens))
    }
}

/// Async sink passed to [`AgentAdapter::send`] to receive normalized [`AgentEvent`]s.
pub trait RunEventSink: Send + Sync {
    /// Emits a normalized event to the host scheduler and persistence layer.
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>>;
}

/// Terminal summary returned by [`AgentAdapter::send`] when a turn completes normally.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TurnOutcome {
    /// Final native session ID (if created or updated during the turn).
    pub native_session_id: Option<String>,
    /// Final assistant response text if not already emitted as a `MessageAssistant` event.
    pub final_text: Option<String>,
    /// Optional stop/finish reason reported by the CLI/protocol.
    pub stop_reason: Option<String>,
    /// Whether the underlying adapter session should be disposed after this turn
    /// rather than kept alive for immediate reuse.
    pub dispose_after_turn: bool,
    /// Optional token & cost telemetry reported by the adapter on turn completion.
    pub usage: Option<TurnUsageStats>,
}

/// Structured error type returned by [`AgentAdapter`] implementations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AgentError {
    #[error("agent adapter not found: {agent_id}")]
    AdapterNotFound { agent_id: String },

    #[error("agent unavailable: {message}")]
    Unavailable { message: String },

    #[error("native agent session not found: {message}")]
    SessionNotFound {
        native_session_id: Option<String>,
        message: String,
    },

    #[error("agent authentication required: {message}")]
    AuthRequired { message: String },

    #[error("agent run interrupted: {reason}")]
    Interrupted { reason: String },

    #[error("agent protocol error (code {code:?}): {message}")]
    Protocol { code: Option<i64>, message: String },

    #[error("agent process error: {message}")]
    Process { message: String },

    #[error("agent operation timed out: {message}")]
    Timeout { message: String },

    #[error("invalid agent configuration: {message}")]
    InvalidConfig { message: String },

    #[error("internal agent error: {message}")]
    Internal { message: String },
}

impl AgentError {
    /// Maps this adapter error onto the canonical wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::AdapterNotFound { .. } | Self::Unavailable { .. } | Self::AuthRequired { .. } => {
                ErrorCode::AgentUnavailable
            }
            Self::InvalidConfig { .. } => ErrorCode::InvalidParams,
            Self::SessionNotFound { .. }
            | Self::Interrupted { .. }
            | Self::Protocol { .. }
            | Self::Process { .. }
            | Self::Timeout { .. }
            | Self::Internal { .. } => ErrorCode::InternalError,
        }
    }

    /// Returns `true` if this error represents user or host interruption.
    #[must_use]
    pub const fn is_interrupted(&self) -> bool {
        matches!(self, Self::Interrupted { .. })
    }
}

/// Unified Agent adapter contract implemented by `ClaudeAdapter` (M1-10), `AcpAdapter` (M1-11),
/// and test mock adapters (RFC 02 §5.1).
pub trait AgentAdapter: Send + Sync {
    /// Stable adapter identifier (e.g. `"claude"`, `"acp"`).
    fn id(&self) -> &str;

    /// Human-readable display name shown in UI selectors.
    fn display_name(&self) -> &str;

    /// 14 UI and orchestration capability hint flags.
    fn features(&self) -> AgentFeatures;

    /// Permission modes supported by this adapter.
    fn execution_modes(&self) -> Vec<PermissionMode> {
        ALL_PERMISSION_MODES.to_vec()
    }

    /// First-party ACP clients can expose fewer modes than the generic transport.
    fn instance_modes(
        &self,
        _config: &AgentLaunchConfig,
        _version: Option<&str>,
    ) -> Vec<PermissionMode> {
        self.execution_modes()
    }

    /// Key identifying whether two runs can reuse the same native session continuation.
    fn continuation_key(&self, config: &AgentLaunchConfig) -> String {
        match config.instance_id.as_deref() {
            Some(instance_id) if !instance_id.trim().is_empty() => {
                format!("{}:{instance_id}", self.id())
            }
            _ => self.id().to_owned(),
        }
    }

    /// Returns `true` if this adapter natively accepts image attachments.
    fn handles_images(&self) -> bool {
        false
    }

    /// Probes binary availability, version, and authentication state.
    fn detect<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>>;

    /// Lists selectable models exposed by this adapter.
    fn list_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>>;

    /// Noninteractive model listing for background status and draft options.
    fn passive_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        self.list_models(config)
    }

    /// Invalidates any cached model catalog for `config` (or all cached entries when `None`).
    fn invalidate_model_cache(&self, _config: Option<&AgentLaunchConfig>) {}

    /// Lists slash commands exposed by this adapter.
    fn list_commands<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>>;

    /// Creates or resumes a native Agent session.
    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>>;

    /// Executes one turn on an active session, streaming normalized events to `sink`.
    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>>;

    /// Requests graceful interruption of an in-flight turn.
    fn interrupt<'a>(
        &'a self,
        session_id: &'a str,
        run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>>;

    /// Attempts to inject a live mid-turn steering message into an active turn without
    /// interrupting it (for adapters that support native steering such as `codex app-server`'s
    /// `turn/steer`). Returns `Ok(true)` when accepted natively, or `Ok(false)` when unsupported
    /// so the caller can fall back to interrupt-and-resume.
    fn steer_turn<'a>(
        &'a self,
        _request: SteerTurnRequest,
    ) -> BoxFuture<'a, Result<bool, AgentError>> {
        Box::pin(async { Ok(false) })
    }

    /// Declares native `/compact` capability for this adapter and launch config.
    fn compaction_support(&self, _config: &AgentLaunchConfig) -> AgentCompactionSupport {
        AgentCompactionSupport::default()
    }

    /// Executes an asynchronous native context compaction turn on an active/resumed session
    /// (e.g. Claude `/compact`, Codex `thread/compact/start`, OpenCode/Antigravity ACP `/compact`).
    fn compact_turn<'a>(
        &'a self,
        _request: CompactTurnRequest,
        _sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async {
            Err(AgentError::InvalidConfig {
                message: "当前 Agent 暂不支持原生上下文压缩".to_owned(),
            })
        })
    }

    /// Releases live resources associated with an adapter session.
    fn dispose<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>>;

    /// Detects whether an error indicates that a resumed native session no longer exists,
    /// triggering rule-based 16k-token handoff recovery and a single fresh-session retry.
    fn is_session_not_found(&self, error: &AgentError) -> bool {
        matches!(error, AgentError::SessionNotFound { .. })
    }
}

/// Projects an [`AgentAdapter`] plus probe results into the wire [`AgentInstanceOption`] DTO.
#[must_use]
pub fn build_instance_option(
    adapter: &dyn AgentAdapter,
    instance_id: impl Into<String>,
    display_name: Option<String>,
    detection: &AgentDetection,
    models: Vec<AgentModelOption>,
    default_model_id: Option<String>,
) -> AgentInstanceOption {
    let auth_summary = detection.auth.as_ref().map(format_detection_auth_summary);
    let filtered_default_model = default_model_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"));

    AgentInstanceOption {
        driver_kind: None,
        id: instance_id.into(),
        agent_id: adapter.id().to_owned(),
        display_name: display_name.unwrap_or_else(|| adapter.display_name().to_owned()),
        available: detection.available,
        enabled: true,
        origin: None,
        version: detection.version.clone(),
        status_message: detection.reason.clone(),
        auth_state: None,
        auth_summary,
        can_sign_in: false,
        can_sign_out: false,
        accent_color: None,
        preset_id: None,
        registry_id: None,
        registry_version: None,
        models,
        default_model_id: filtered_default_model,
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        customized: false,
        supported_permission_modes: adapter.execution_modes(),
        supports_plan_mode: adapter.features().plan_mode,
        config_summary: None,
        version_info: None,
        usage_limits: None,
    }
}

/// Formats an [`AgentAuthStatus`] into a concise human-readable summary string.
#[must_use]
pub fn format_detection_auth_summary(auth: &AgentAuthStatus) -> String {
    if !auth.logged_in {
        return "未登录".to_owned();
    }
    match auth.auth_method.as_deref() {
        Some("api_gateway") => "API 中转".to_owned(),
        Some("api_key") => "API Key".to_owned(),
        _ => {
            let plan = auth
                .subscription_type
                .as_deref()
                .or(auth.auth_method.as_deref());
            match (plan, auth.email.as_deref()) {
                (Some(p), Some(e)) => format!("已登录 · {p} · {e}"),
                (Some(p), None) => format!("已登录 · {p}"),
                (None, Some(e)) => format!("已登录 · {e}"),
                (None, None) => "已登录".to_owned(),
            }
        }
    }
}

/// Thread-safe registry of installed [`AgentAdapter`] implementations keyed by `adapter.id()`.
#[derive(Clone, Default)]
pub struct AgentRegistry {
    pub probes: Arc<super::probes::AgentProbes>,
    adapters: Arc<RwLock<HashMap<String, Arc<dyn AgentAdapter>>>>,
}

impl fmt::Debug for AgentRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ids: Vec<String> = self
            .adapters
            .read()
            .map(|guard| {
                let mut keys: Vec<String> = guard.keys().cloned().collect();
                keys.sort();
                keys
            })
            .unwrap_or_default();
        f.debug_struct("AgentRegistry")
            .field("adapters", &ids)
            .finish()
    }
}

impl AgentRegistry {
    /// Creates an empty [`AgentRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an [`AgentAdapter`], replacing any previously registered adapter with the same ID.
    pub fn register(&self, adapter: Arc<dyn AgentAdapter>) {
        let id = adapter.id().to_owned();
        if let Ok(mut guard) = self.adapters.write() {
            guard.insert(id, adapter);
        } else {
            let mut guard = self
                .adapters
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(id, adapter);
        }
    }

    /// Looks up an adapter by its canonical `agent_id`.
    #[must_use]
    pub fn get(&self, agent_id: &str) -> Option<Arc<dyn AgentAdapter>> {
        let guard = self
            .adapters
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(agent_id).cloned()
    }

    /// Returns `true` if an adapter with `agent_id` is registered.
    #[must_use]
    pub fn contains(&self, agent_id: &str) -> bool {
        let guard = self
            .adapters
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(agent_id)
    }

    /// Returns all registered adapters sorted deterministically by `id()`.
    #[must_use]
    pub fn list(&self) -> Vec<Arc<dyn AgentAdapter>> {
        let guard = self
            .adapters
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<Arc<dyn AgentAdapter>> = guard.values().cloned().collect();
        items.sort_by(|a, b| a.id().cmp(b.id()));
        items
    }
}

/// Normalizes a raw CLI `--version` banner into a clean version token without leading `v`/`V`
/// or binary/product name wrappers (e.g. `"opencode v2.4.4"` -> `"2.4.4"`,
/// `"2.1.335 (Claude Code)"` -> `"2.1.335"`, `"v1.5.23"` -> `"1.5.23"`, `"1.5.23"` -> `"1.5.23"`).
///
/// Falls back to trimming leading `v`/`V` on the first non-empty line if no semver-like token
/// is found.
#[must_use]
pub fn normalize_cli_version(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;

    let mut two_part_match: Option<&str> = None;
    for raw_token in first_line.split_whitespace() {
        let stripped =
            raw_token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';'));
        if stripped.is_empty() {
            continue;
        }
        let mut candidates = [stripped, ""];
        let count = if let Some((_, tail)) = stripped.rsplit_once('/') {
            candidates[1] = tail;
            2
        } else {
            1
        };
        for cand in &candidates[..count] {
            let trimmed_v = cand.trim_start_matches(['v', 'V']);
            if let Some(parts) = semver_numeric_part_count(trimmed_v) {
                if parts >= 3 {
                    return Some(trimmed_v.to_owned());
                }
                if two_part_match.is_none() {
                    two_part_match = Some(trimmed_v);
                }
            }
        }
    }

    if let Some(matched) = two_part_match {
        return Some(matched.to_owned());
    }

    if first_line
        .split_whitespace()
        .next()
        .is_some_and(|w| w.eq_ignore_ascii_case("version"))
    {
        return Some(first_line.to_owned());
    }

    let fallback = first_line.trim_start_matches(['v', 'V']).trim();
    if fallback.is_empty() {
        Some(first_line.to_owned())
    } else {
        Some(fallback.to_owned())
    }
}

fn semver_numeric_part_count(token: &str) -> Option<usize> {
    if !token.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let (core, suffix) = match token.find(['-', '+']) {
        Some(idx) => (&token[..idx], Some(&token[idx + 1..])),
        None => (token, None),
    };
    let mut parts = 0usize;
    for seg in core.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        parts += 1;
    }
    if parts < 2 {
        return None;
    }
    if let Some(rest) = suffix
        && (rest.is_empty()
            || !rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'_')))
    {
        return None;
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_cache_fallback_preserves_measured_context_and_saturates_totals() {
        let mut stats = TurnUsageStats {
            input_tokens: 4,
            cached_input_tokens: u64::MAX - 5,
            cache_creation_tokens: 10,
            ..Default::default()
        };
        assert_eq!(
            stats
                .clone()
                .with_split_cache_fallback()
                .effective_context_used(),
            u64::MAX
        );
        stats.last_cache_read_tokens = Some(7);
        stats.last_cache_creation_tokens = Some(3);
        assert_eq!(
            stats
                .clone()
                .with_split_cache_fallback()
                .effective_context_used(),
            10
        );
        stats.context_used_tokens = Some(5);
        assert_eq!(
            stats.with_split_cache_fallback().effective_context_used(),
            5
        );
    }

    #[test]
    fn normalize_cli_version_extracts_clean_semver_and_fallbacks() {
        assert_eq!(
            normalize_cli_version("opencode v2.4.4"),
            Some("2.4.4".to_owned())
        );
        assert_eq!(
            normalize_cli_version("opencode 2.5.0\nextra info"),
            Some("2.5.0".to_owned())
        );
        assert_eq!(
            normalize_cli_version("2.1.335 (Claude Code)"),
            Some("2.1.335".to_owned())
        );
        assert_eq!(normalize_cli_version("v1.5.23"), Some("1.5.23".to_owned()));
        assert_eq!(normalize_cli_version("V1.5.23"), Some("1.5.23".to_owned()));
        assert_eq!(normalize_cli_version("1.5.23"), Some("1.5.23".to_owned()));
        assert_eq!(
            normalize_cli_version("agy v1.5.23-beta.1+build.42"),
            Some("1.5.23-beta.1+build.42".to_owned())
        );
        assert_eq!(
            normalize_cli_version("claude/2.1.335 darwin-arm64"),
            Some("2.1.335".to_owned())
        );
        assert_eq!(
            normalize_cli_version("codex-acp 0.4.0"),
            Some("0.4.0".to_owned())
        );
        assert_eq!(
            normalize_cli_version("my-cli 2026.04"),
            Some("2026.04".to_owned())
        );
        // Non-semver fallback trims leading `v`/`V` while preserving non-ASCII / `"version ..."`.
        assert_eq!(
            normalize_cli_version("v20260401"),
            Some("20260401".to_owned())
        );
        assert_eq!(
            normalize_cli_version("Vnightly"),
            Some("nightly".to_owned())
        );
        assert_eq!(
            normalize_cli_version("custom-dev"),
            Some("custom-dev".to_owned())
        );
        assert_eq!(
            normalize_cli_version("version unknown"),
            Some("version unknown".to_owned())
        );
        assert_eq!(
            normalize_cli_version("版本测试"),
            Some("版本测试".to_owned())
        );
        assert_eq!(normalize_cli_version("  \n\t  "), None);
    }
}
