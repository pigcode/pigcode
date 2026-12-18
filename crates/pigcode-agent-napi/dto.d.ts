// Auto-generated from Rust `schemars` definitions via `scripts/export-agent-native-dto.mjs`.
// Do not edit by hand; run `node scripts/export-agent-native-dto.mjs` (or `pnpm run dto`) to regenerate.

/**
 * Authentication state discovered during [`AgentAdapter::detect`].
 */
export interface AgentAuthStatus {
  authMethod?: string | null;
  email?: string | null;
  loggedIn: boolean;
  subscriptionType?: string | null;
}

/**
 * Native `/compact` capability declaration for an [`AgentAdapter`] (aligned with Orca's
 * `AgentSessionCapabilities.compact` & `compactInstructions`).
 */
export interface AgentCompactionSupport {
  /**
   * Whether the Agent supports invoking native context compaction (`compact_turn`).
   */
  supported: boolean;
  /**
   * Whether `/compact <instructions>` passes custom focus text into the native compaction call.
   * Explicitly `false` for Codex (`thread/compact/start` takes no text), OpenCode, and
   * Antigravity (`agy` executes text after `/compact` as a separate turn).
   */
  supportsInstructions: boolean;
}

/**
 * Availability and diagnostic probe returned by [`AgentAdapter::detect`].
 */
export interface AgentDetection {
  auth?: AgentAuthStatus | null;
  available: boolean;
  binaryPath?: string | null;
  reason?: string | null;
  version?: string | null;
}

/**
 * Stable kebab-case error codes mapped from [`AgentError`].
 */
export type AgentErrorCode = "adapter-not-found" | "unavailable" | "session-not-found" | "auth-required" | "interrupted" | "protocol" | "process" | "timeout" | "invalid-config" | "internal";

/**
 * Structured error payload serialized across the N-API boundary.
 */
export interface AgentErrorPayload {
  code: AgentErrorCode;
  message: string;
  nativeSessionId?: string | null;
  protocolCode?: number | null;
  retryable: boolean;
  sessionNotFound: boolean;
}

/**
 * Normalized event emitted by an [`AgentAdapter`] during [`AgentAdapter::send`].
 */
export type AgentEvent = {
  /**
   * Model reported by the adapter's native session, when available.
   */
  modelId?: string | null;
  nativeSessionId: string;
  type: "session-started";
} | {
  modelId: string;
  type: "model-observed";
} | {
  delta: string;
  kind: DeltaKind;
  parentToolUseId?: string | null;
  toolId?: string | null;
  type: "delta";
} | {
  parentToolUseId?: string | null;
  text: string;
  type: "message-assistant";
} | {
  parentToolUseId?: string | null;
  text: string;
  type: "reasoning";
} | {
  input?: unknown;
  parentToolUseId?: string | null;
  summary?: string | null;
  toolId: string;
  toolName: string;
  type: "tool-started";
} | {
  isError: boolean;
  output?: string | null;
  parentToolUseId?: string | null;
  toolId: string;
  toolName: string;
  type: "tool-completed";
} | {
  name?: string | null;
  prompt?: string | null;
  toolId: string;
  type: "subagent-started";
} | {
  isError: boolean;
  summary?: string | null;
  toolId: string;
  type: "subagent-completed";
} | {
  steps: PlanStep[];
  type: "plan-updated";
} | {
  key?: string | null;
  level?: NoticeLevel | null;
  message: string;
  type: "notice";
} | {
  permissionMode?: PermissionMode | null;
  planMode?: boolean | null;
  type: "policy-mode-changed";
} | {
  plan?: string | null;
  type: "rate-limit-observed";
  window: AgentUsageWindow;
} | (TurnUsageStats & {
  type: "context-usage-updated";
}) | {
  postTokens?: number | null;
  preTokens?: number | null;
  summary?: string | null;
  type: "context-compacted";
  /**
   * Whether the provider already emitted a fresh post-compaction `ContextUsageUpdated`
   * during this compaction; when `false` and `post_tokens` is `None`, the host clears stale
   * pre-compaction context occupancy so the ring does not stay stuck at a stale value.
   */
  usageFresh: boolean;
} | {
  type: "activity";
};

/**
 * 14 UI and orchestration capability flags declared by each [`AgentAdapter`] (RFC 02 §5.1).
 */
export interface AgentFeatures {
  /**
   * Supports configurable reasoning effort tiers.
   */
  effortLevels: boolean;
  /**
   * Supports graceful protocol-level interruption prior to process-tree signal escalation.
   */
  gracefulInterrupt: boolean;
  /**
   * Supports structured interactive user questions (e.g. `AskUserQuestion` or ACP `interaction_`).
   */
  interactiveQuestions: boolean;
  /**
   * Supports local Streamable HTTP MCP bridge injection (falls back to stdio when `false`).
   */
  mcpHttp: boolean;
  /**
   * Supports runtime model discovery and explicit model selection.
   */
  modelSelection: boolean;
  /**
   * Supports independent `plan_mode` toggling and structured plan updates.
   */
  planMode: boolean;
  /**
   * Emits incremental or completed reasoning/thinking blocks.
   */
  reasoning: boolean;
  /**
   * Supports forking an existing native session into a branched conversation.
   */
  sessionFork: boolean;
  /**
   * Supports `allow-for-session` grants (e.g. Claude `updatedPermissions` or ACP session grants).
   */
  sessionGrants: boolean;
  /**
   * Supports resuming persisted native CLI/protocol sessions across turns or restarts.
   */
  sessionResume: boolean;
  /**
   * Emits incremental assistant text deltas (`DeltaKind::Text`).
   */
  streamingText: boolean;
  /**
   * Tracks nested subagent executions linked via `parent_tool_use_id`.
   */
  subagents: boolean;
  /**
   * Supports interactive tool execution approval prompts.
   */
  toolApprovals: boolean;
  /**
   * Emits structured tool start/completion lifecycle events.
   */
  toolCalls: boolean;
}

/**
 * Model option offered by a configured agent instance.
 */
export interface AgentModelOption {
  contextWindow?: number | null;
  defaultEffort?: string | null;
  displayName: string;
  efforts?: ModelEffortOption[];
  id: string;
}

/**
 * Slash command metadata advertised by an [`AgentAdapter`].
 */
export interface AgentSlashCommand {
  argumentHint?: string | null;
  description?: string | null;
  name: string;
}

/**
 * A single rate-limit / quota utilization window returned by an Agent CLI or provider API.
 */
export interface AgentUsageWindow {
  id: string;
  kind: AgentUsageWindowKind;
  label: string;
  resetsAtMs?: number | null;
  /**
   * Utilization percentage in `0.0..=100.0` (rounded to 1 decimal place).
   */
  usedPercent: number;
  windowDurationMins?: number | null;
}

/**
 * Time-window category for an Agent subscription / rate-limit usage bucket.
 */
export type AgentUsageWindowKind = "session" | "weekly" | "monthly" | "other";

/**
 * User decision for a pending tool approval request.
 */
export type ApprovalDecision = "allow-once" | "allow-for-session" | "deny";

/**
 * Tool approval details presented to the user.
 */
export interface ApprovalPayload {
  allowsSessionGrant?: boolean;
  command?: string | null;
  input?: unknown;
  riskLevel?: string | null;
  summary?: string | null;
  toolName: string;
}

/**
 * Interactive tool approval request raised by an [`AgentAdapter`] mid-turn.
 */
export interface ApprovalRequest {
  /**
   * Adapter-native request identifier (e.g. Claude `control_request.request_id` or ACP RPC id).
   */
  agentRequestId?: string | null;
  /**
   * `true` when the active session forbids automatic approval of this tool call (e.g. ACP
   * `plan_mode` active) without implying the tool itself is a permission mode transition.
   */
  forbidAutoApprove?: boolean;
  /**
   * `true` for plan/permission mode transitions (e.g. `ExitPlanMode` / ACP `switch_mode` /
   * Codex `item/permissions/requestApproval`), which MUST NEVER be auto-approved and are denied
   * in unattended Bot runs.
   */
  isModeSwitch?: boolean;
  /**
   * Canonical user-facing tool approval payload.
   */
  payload: ApprovalPayload;
  /**
   * Optional adapter-supplied permission update rules returned on `allow-for-session`
   * (e.g. Claude `permission_suggestions` -> `updatedPermissions`).
   */
  permissionSuggestions?: unknown;
}

/**
 * Resolution returned to an [`AgentAdapter`] after an approval callback settles.
 */
export interface ApprovalResolution {
  /**
   * `true` when satisfied automatically without user intervention (e.g. built-in `thread_read`).
   */
  autoApproved?: boolean;
  decision: ApprovalDecision;
  reason?: string | null;
  /**
   * Optional rewritten tool input payload.
   */
  updatedInput?: unknown;
  /**
   * Optional permission grants to echo back to the CLI on `allow-for-session`.
   */
  updatedPermissions?: unknown;
}

/**
 * Strongly-typed image Attachment identifier.
 */
export type AttachmentId = string;

/**
 * JSON payload accepted by `AgentSession.compact`.
 */
export interface CompactTurnInput {
  capabilitiesFingerprint?: string;
  claudeSettingsJson?: unknown;
  compiledMcp?: CompiledMcpServer[];
  cwd?: string | null;
  hostSessionId?: string | null;
  instructions?: string | null;
  mcpEndpoint?: McpBridgeEndpoint | null;
  nativeSessionId?: string | null;
  policy?: ExecutionPolicySnapshot;
  priorContextTokens?: number | null;
  runId?: string | null;
  threadId?: string | null;
}

/**
 * One resolved, enabled MCP server compiled for an Agent session/turn.
 */
export interface CompiledMcpServer {
  id: string;
  name: string;
  transport: CompiledMcpTransport;
  /**
   * Optional wire-level server key sent to coding agents instead of `name` (e.g. when a CLI
   * reserves the user-facing display name such as `computer-use` -> `desktop-control`).
   */
  wireName?: string | null;
}

/**
 * Unsealed, runtime-ready MCP transport compiled in memory for Agent launch.
 * Custom `Debug` redacts `env` and `headers` values so secrets never leak to tracing logs.
 */
export type CompiledMcpTransport = {
  args?: string[];
  command: string;
  cwd?: string | null;
  env?: Record<string, string>;
  kind: "stdio";
} | {
  headers?: Record<string, string>;
  kind: "http";
  url: string;
} | {
  headers?: Record<string, string>;
  kind: "sse";
  url: string;
};

/**
 * JSON payload accepted by `AgentRuntime.createSession`.
 */
export interface CreateSessionInput {
  capabilitiesFingerprint?: string;
  claudeSettingsJson?: unknown;
  compiledMcp?: CompiledMcpServer[];
  cwd: string;
  forkSession?: boolean;
  hostSessionId?: string | null;
  launchConfig?: LaunchConfigInput;
  mcpEndpoint?: McpBridgeEndpoint | null;
  policy?: ExecutionPolicySnapshot;
  resumeNativeSessionId?: string | null;
  threadId?: string | null;
}

/**
 * Stream delta category carried by `thread.delta` notifications.
 */
export type DeltaKind = "text" | "reasoning" | "tool";

/**
 * Immutable execution policy snapshot locked at the moment a run starts (RFC 02 §5.1).
 * 
 * Combines the four canonical [`PermissionMode`] tiers (`approval-required`,
 * `auto-accept-edits`, `auto`, `full-access`) with the orthogonal `plan_mode` boolean
 * plus optional model and reasoning effort overrides.
 */
export interface ExecutionPolicySnapshot {
  effort?: string | null;
  /**
   * When `true` (used by Bot runs with a Host `RunApprovalPolicy`),
   * adapters MUST NOT engage blind CLI/ACP bypass modes (`bypassPermissions`,
   * `--allow-dangerously-skip-permissions`, Codex `approvalPolicy = "never"`, or ACP
   * local `try_auto_approve_option`). Every tool call routes through Host `ApprovalBridge`
   * where `RunApprovalPolicy` enforces `excluded_folders` & external action gates and still
   * auto-allows policy-permitted operations seamlessly.
   */
  enforceHostApprovalHooks?: boolean;
  modelId?: string | null;
  permissionMode: PermissionMode;
  planMode: boolean;
}

/**
 * Lightweight image attachment metadata carried in thread events and RPC responses
 * (never exposes host-local filesystem absolute paths).
 */
export interface ImageAttachmentRef {
  fileName: string;
  height?: number | null;
  id: AttachmentId;
  mimeType: string;
  sizeBytes: number;
  width?: number | null;
}

/**
 * Envelope delivered to `AgentRuntime.createSession`'s `onInteraction` callback.
 */
export type InteractionRequestEnvelope = {
  kind: "approval";
  payload: ApprovalRequest;
  requestId: string;
  runId: string;
  sessionId: string;
} | {
  kind: "question";
  payload: QuestionRequest;
  requestId: string;
  runId: string;
  sessionId: string;
};

/**
 * JSON-deserializable launch configuration passed into `detect`, `listModels`, `listCommands`,
 * `invalidateModelCache`, and `createSession`.
 */
export interface LaunchConfigInput {
  accountFingerprint?: string | null;
  apiKey?: string | null;
  appendSystemPrompt?: string | null;
  binaryPath?: string | null;
  codexAdditionalContext?: Record<string, string>;
  codexDynamicTools?: unknown[];
  disallowedTools?: string[];
  effectivePath?: string | null;
  env?: Record<string, string>;
  envRemove?: string[];
  extra?: unknown;
  instanceId?: string | null;
  launchArgs?: string[];
  profileDir?: string | null;
}

/**
 * Public connection metadata for a running local Streamable HTTP MCP bridge.
 */
export interface McpBridgeEndpoint {
  /**
   * Bound loopback socket address (`127.0.0.1:<ephemeral_port>`).
   */
  addr: string;
  /**
   * Random UUID endpoint path (`/mcp/<uuid>`).
   */
  path: string;
  /**
   * Full Streamable HTTP endpoint URL (`http://127.0.0.1:<port>/mcp/<uuid>`).
   */
  url: string;
}

/**
 * Selectable reasoning effort level supported by a specific model.
 */
export interface ModelEffortOption {
  label: string;
  value: string;
}

/**
 * Severity level for system notices appended to a thread timeline.
 */
export type NoticeLevel = "info" | "warning" | "error";

/**
 * Execution permission tier applied to an agent run (defaults to `full-access` for new threads).
 */
export type PermissionMode = "approval-required" | "auto-accept-edits" | "auto" | "full-access";

/**
 * Single step in an agent plan update.
 */
export interface PlanStep {
  id?: string | null;
  status: PlanStepStatus;
  title: string;
}

/**
 * Status of an individual step in an agent's plan.
 */
export type PlanStepStatus = "pending" | "in-progress" | "completed" | "skipped";

/**
 * User answer submitted for a single [`QuestionItem`].
 */
export interface QuestionAnswer {
  customText?: string | null;
  questionId: string;
  selected?: string[];
}

/**
 * Structured question item presented by an agent (e.g. `AskUserQuestion`).
 */
export interface QuestionItem {
  header?: string | null;
  id: string;
  multiSelect?: boolean;
  options?: QuestionOption[];
  question: string;
}

/**
 * Selectable choice within an interactive agent question.
 */
export interface QuestionOption {
  description?: string | null;
  label: string;
}

/**
 * Interactive user question request raised by an [`AgentAdapter`] mid-turn
 * (e.g. Claude `AskUserQuestion` or ACP `interaction_` permission prompt).
 */
export interface QuestionRequest {
  agentRequestId?: string | null;
  questions: QuestionItem[];
}

/**
 * Resolution returned to an [`AgentAdapter`] after a user question callback settles.
 */
export interface QuestionResolution {
  /**
   * `true` when the user supplied answers; `false` when cancelled/interrupted/shutting down.
   */
  answered: boolean;
  answers?: QuestionAnswer[];
  reason?: string | null;
}

/**
 * JSON payload accepted by `AgentSession.send`.
 */
export interface SendTurnInput {
  attachments?: TurnImageAttachment[];
  capabilitiesFingerprint?: string;
  claudeSettingsJson?: unknown;
  compiledMcp?: CompiledMcpServer[];
  cwd?: string | null;
  hostSessionId?: string | null;
  mcpEndpoint?: McpBridgeEndpoint | null;
  nativeSessionId?: string | null;
  policy?: ExecutionPolicySnapshot;
  prompt: string;
  runId?: string | null;
  skillRefs?: SkillRef[];
  threadId?: string | null;
}

/**
 * Compact reference to an invoked Skill attached to `ThreadCreateParams` / `RunStartParams` and
 * persisted in `ThreadEventPayload::MessageUser` for inline Skill pill replay.
 */
export interface SkillRef {
  id: string;
  name: string;
}

/**
 * JSON payload accepted by `AgentSession.steer`.
 */
export interface SteerTurnInput {
  attachments?: TurnImageAttachment[];
  cwd?: string | null;
  prompt: string;
  runId: string;
  skillRefs?: SkillRef[];
}

/**
 * Resolved image attachment metadata paired with its host-local file path for adapter delivery.
 */
export interface TurnImageAttachment {
  meta: ImageAttachmentRef;
  path: string;
}

/**
 * Terminal summary returned by [`AgentAdapter::send`] when a turn completes normally.
 */
export interface TurnOutcome {
  /**
   * Whether the underlying adapter session should be disposed after this turn
   * rather than kept alive for immediate reuse.
   */
  disposeAfterTurn: boolean;
  /**
   * Final assistant response text if not already emitted as a `MessageAssistant` event.
   */
  finalText?: string | null;
  /**
   * Final native session ID (if created or updated during the turn).
   */
  nativeSessionId?: string | null;
  /**
   * Optional stop/finish reason reported by the CLI/protocol.
   */
  stopReason?: string | null;
  /**
   * Optional token & cost telemetry reported by the adapter on turn completion.
   */
  usage?: TurnUsageStats | null;
}

/**
 * Token & cost telemetry captured during or on completion of an agent turn.
 */
export interface TurnUsageStats {
  /**
   * Cache creation (write) token portion when reported separately.
   */
  cacheCreationTokens: number;
  cachedInputTokens: number;
  /**
   * Exact single-request context window occupancy (`input + cache_read + cache_creation`
   * of the latest main-thread API turn, or ACP `usage_update.used`).
   */
  contextUsedTokens?: number | null;
  /**
   * Model context window limit in tokens reported by the adapter (`modelUsage.contextWindow`
   * or ACP `usage_update.size`).
   */
  contextWindow?: number | null;
  costUsd?: number | null;
  inputTokens: number;
  /**
   * Cache creation tokens of the most recent single API request in this turn.
   */
  lastCacheCreationTokens?: number | null;
  /**
   * Cache read tokens of the most recent single API request in this turn.
   */
  lastCacheReadTokens?: number | null;
  /**
   * Fresh input tokens of the most recent single API request in this turn.
   */
  lastInputTokens?: number | null;
  /**
   * Output tokens of the most recent single API request in this turn.
   */
  lastOutputTokens?: number | null;
  /**
   * Reasoning tokens of the most recent single API request in this turn.
   */
  lastReasoningTokens?: number | null;
  modelId?: string | null;
  outputTokens: number;
  promptCacheExpiresAtMs?: number | null;
  /**
   * Reasoning / thinking token portion when reported separately.
   */
  reasoningTokens: number;
}
