//! Agent adapter layer (`AgentAdapter`), concurrent run scheduler, interactive approval bridge,
//! rule-based 16k-token context handoff, zero-`unsafe` process tree cleanup, local Streamable
//! HTTP MCP bridge, and reserved `claude`/`acp` adapter module slots (RFC 02 §5.1).

pub mod acp;
pub mod adapter;
pub mod approval;
pub mod claude;
pub mod codex;
pub mod delegation;
pub mod handoff;
pub mod instances;
pub mod mcp_bridge;
pub mod process_tree;
pub mod scheduler;

pub use adapter::{
    AGENT_FEATURE_FLAG_COUNT, ALL_PERMISSION_MODES, AdapterSessionHandle, AgentAdapter,
    AgentAuthStatus, AgentCompactionSupport, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentInteractionHandler, AgentLaunchConfig, AgentRegistry, AgentSlashCommand, ApprovalRequest,
    ApprovalResolution, BoxFuture, CancelController, CancelSignal, CompactTurnRequest,
    CreateSessionRequest, DEFAULT_IMAGE_ONLY_PROMPT, ExecutionPolicySnapshot, QuestionRequest,
    QuestionResolution, RunEventSink, SendTurnRequest, SteerTurnRequest, TurnImageAttachment,
    TurnOutcome, TurnUsageStats, build_instance_option, format_compact_command_text,
    format_prompt_with_attachment_fallback, normalize_cli_version,
};
pub use approval::{
    ApprovalBridge, ApprovalError, ApprovalPolicyDecision, BUILTIN_AUTO_APPROVE_TOOLS,
    InteractionStateHook, InteractionWaitState, RunApprovalPolicy, is_auto_approved_tool,
};
pub use delegation::{
    AgentInstanceResolver, DEFAULT_MAX_DELEGATION_DEPTH, DELEGATION_SUBROUTE_ALL,
    DelegatedAgentTarget, DelegationService, DelegationSubsystem, ORCHESTRATOR_MCP_SERVER_NAME,
    RegistryFallbackResolver,
};
pub use handoff::{
    DEFAULT_HANDOFF_TOKEN_BUDGET, FreshSessionHandoffRequest, HandoffBundle, HandoffConfig,
    MAX_SESSION_NOT_FOUND_RETRIES, PreparedHandoff, build_verbatim_handoff, compose_handoff_prompt,
    estimate_tokens, prepare_fresh_session_handoff, truncate_to_token_budget,
};
pub use mcp_bridge::{
    BUILTIN_TOOL_THREAD_READ, MAX_MCP_REQUEST_BODY_BYTES, MAX_MCP_RESPONSE_BODY_BYTES,
    MCP_PROTOCOL_VERSION, MCP_SERVER_NAME, McpBridge, McpBridgeEndpoint, McpBridgeError,
    McpBridgeHandle, McpContentBlock, McpSessionLease, McpSubrouteHandler, McpToolDescriptor,
    McpToolEffect, McpToolHandler, McpToolOutput, ThreadReadTool, ToolCallContext,
    validate_dns_rebinding_headers,
};
pub use process_tree::{
    AGENT_PROCESSES_SNAPSHOT_VERSION, AgentProcessesSnapshot, DEFAULT_TERMINATE_GRACE,
    ProcessTreeError, ProcessTreeRegistry, ResolvedWindowsCommand, START_TIME_TOLERANCE_SECS,
    SweepReport, TerminateOutcome, TrackedProcessRecord, capture_process_record,
    configure_isolated_command, configure_isolated_std_command, query_process_start_time,
    resolve_windows_shim_command, start_time_matches, sweep_orphaned_processes,
    sweep_orphaned_processes_with_grace, terminate_process_tree,
};
pub use scheduler::{
    CompactThreadRequest, DEFAULT_EVENT_BUS_CAPACITY, DEFAULT_MAX_CONCURRENT_RUNS,
    DEFAULT_MAX_QUEUED_RUNS, DEFAULT_STALL_TIMEOUT, RUN_STALLED_NOTICE_KEY, RunCompletionReport,
    RunScheduler, SESSION_HANDOFF_NOTICE_KEY, SameThreadPolicy, SchedulerConfig, SchedulerError,
    SchedulerMetrics, StartRunRequest, StartedRun, SteerRunRequest,
};

mod model_cache;
pub mod opencode;
mod probes;
mod runtime;

pub mod pi;

pub mod muse;

pub mod grok;
