//! Headless coding agent adapter layer (`AgentAdapter`), zero-`unsafe` process tree isolation,
//! passive model-inventory probe deduplication, and minimal runtime support helpers shared by
//! `pigcode-host` and external consumers.

pub mod acp;
pub mod adapter;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod mcp;
mod model_cache;
pub mod muse;
pub mod opencode;
pub mod pi;
pub mod probes;
pub mod process_tree;
mod runtime;
pub mod support;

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
pub use mcp::{
    ALL_DELEGATION_TOOLS, BUILTIN_AUTO_APPROVE_TOOLS, BUILTIN_TOOL_THREAD_READ, CompiledMcpServer,
    CompiledMcpTransport, MCP_SERVER_NAME, McpBridgeEndpoint, ORCHESTRATOR_MCP_SERVER_ID,
    ORCHESTRATOR_MCP_SERVER_NAME, TOOL_CHILD_QUESTION_RESPOND, TOOL_DELEGATE_TASK,
    TOOL_ORCHESTRATOR_CAPABILITIES, TOOL_TASK_CANCEL, TOOL_TASK_MESSAGE, TOOL_TASK_STATUS,
    build_claude_mcp_config_json, compute_mcp_fingerprint, is_auto_approved_tool,
    is_auto_approved_tool_for_bridge, is_delegation_auto_approved_tool,
    is_qualified_delegation_tool_for_server, is_qualified_thread_read_for_bridge,
    is_thread_read_auto_approved_tool, is_thread_read_auto_approved_tool_for_bridge,
    matches_builtin_mcp_bridge_server,
};
pub use probes::{AgentProbes, ProbeSnapshotStore};
pub use process_tree::{
    AGENT_PROCESSES_SNAPSHOT_VERSION, AgentProcessesSnapshot, DEFAULT_TERMINATE_GRACE,
    ProcessTreeError, ProcessTreeRegistry, ResolvedWindowsCommand, START_TIME_TOLERANCE_SECS,
    SweepReport, TerminateOutcome, TrackedProcessRecord, capture_process_record,
    configure_isolated_command, configure_isolated_std_command, query_process_start_time,
    resolve_windows_shim_command, start_time_matches, sweep_orphaned_processes,
    sweep_orphaned_processes_with_grace, terminate_process_tree,
};
