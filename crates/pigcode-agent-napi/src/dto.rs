//! JSON-first wire DTOs shared between the N-API binding (`lib.rs`) and the `schemars`
//! TypeScript schema exporter (`src/bin/export_dto_schema.rs`).
//!
//! This module intentionally has zero `napi` imports so the schema exporter binary compiles and
//! runs unit tests without linking Node-API host symbols.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use pigcode_agents::mcp::{CompiledMcpServer, McpBridgeEndpoint};
use pigcode_agents::{
    AgentAuthStatus, AgentCompactionSupport, AgentDetection, AgentError, AgentEvent, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, ApprovalRequest, ApprovalResolution,
    ExecutionPolicySnapshot, QuestionRequest, QuestionResolution, TurnImageAttachment, TurnOutcome,
    TurnUsageStats,
};
use pigcode_protocol::{AgentModelOption, PermissionMode, SkillRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Marker prefix embedded in N-API error messages so `@pigcode/agent-native` can reliably
/// reconstruct structured [`AgentErrorPayload`] values into `PigcodeAgentError`.
pub const ERROR_PREFIX: &str = "PIGCODE_AGENT_ERROR:";

/// Structured error payload serialized across the N-API boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentErrorPayload {
    pub code: AgentErrorCode,
    pub message: String,
    pub retryable: bool,
    pub session_not_found: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_code: Option<i64>,
}

/// Stable kebab-case error codes mapped from [`AgentError`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AgentErrorCode {
    AdapterNotFound,
    Unavailable,
    SessionNotFound,
    AuthRequired,
    Interrupted,
    Protocol,
    Process,
    Timeout,
    InvalidConfig,
    Internal,
}

/// Converts an [`AgentError`] into a structured [`AgentErrorPayload`].
#[must_use]
pub fn agent_error_to_payload(err: &AgentError, session_not_found: bool) -> AgentErrorPayload {
    let (code, message, retryable, native_session_id, protocol_code) = match err {
        AgentError::AdapterNotFound { agent_id } => (
            AgentErrorCode::AdapterNotFound,
            format!("agent adapter not found: {agent_id}"),
            false,
            None,
            None,
        ),
        AgentError::Unavailable { message } => (
            AgentErrorCode::Unavailable,
            message.clone(),
            true,
            None,
            None,
        ),
        AgentError::SessionNotFound {
            native_session_id,
            message,
        } => (
            AgentErrorCode::SessionNotFound,
            message.clone(),
            false,
            native_session_id.clone(),
            None,
        ),
        AgentError::AuthRequired { message } => (
            AgentErrorCode::AuthRequired,
            message.clone(),
            false,
            None,
            None,
        ),
        AgentError::Interrupted { reason } => (
            AgentErrorCode::Interrupted,
            reason.clone(),
            false,
            None,
            None,
        ),
        AgentError::Protocol { code, message } => (
            AgentErrorCode::Protocol,
            message.clone(),
            false,
            None,
            *code,
        ),
        AgentError::Process { message } => {
            (AgentErrorCode::Process, message.clone(), true, None, None)
        }
        AgentError::Timeout { message } => {
            (AgentErrorCode::Timeout, message.clone(), true, None, None)
        }
        AgentError::InvalidConfig { message } => (
            AgentErrorCode::InvalidConfig,
            message.clone(),
            false,
            None,
            None,
        ),
        AgentError::Internal { message } => {
            (AgentErrorCode::Internal, message.clone(), false, None, None)
        }
    };

    AgentErrorPayload {
        code,
        message,
        retryable,
        session_not_found: session_not_found || matches!(err, AgentError::SessionNotFound { .. }),
        native_session_id,
        protocol_code,
    }
}

/// JSON-deserializable launch configuration passed into `detect`, `listModels`, `listCommands`,
/// `invalidateModelCache`, and `createSession`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LaunchConfigInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default)]
    pub launch_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_remove: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub append_system_prompt: Option<String>,
    #[serde(default)]
    pub codex_additional_context: BTreeMap<String, String>,
    #[serde(default)]
    pub codex_dynamic_tools: Vec<Value>,
    #[serde(default)]
    pub disallowed_tools: Vec<String>,
    #[serde(default)]
    pub extra: Value,
}

impl LaunchConfigInput {
    /// Converts this JSON DTO into [`AgentLaunchConfig`], filling `profile_dir` and
    /// `effective_path` from the owning runtime when omitted.
    #[must_use]
    pub fn into_launch_config(
        self,
        default_profile_dir: &Path,
        default_effective_path: &OsString,
    ) -> AgentLaunchConfig {
        AgentLaunchConfig {
            instance_id: self.instance_id,
            binary_path: self.binary_path,
            launch_args: self.launch_args,
            env: self.env,
            env_remove: self.env_remove,
            api_key: self.api_key,
            effective_path: Some(
                self.effective_path
                    .map(OsString::from)
                    .unwrap_or_else(|| default_effective_path.clone()),
            ),
            profile_dir: Some(
                self.profile_dir
                    .unwrap_or_else(|| default_profile_dir.to_path_buf()),
            ),
            account_fingerprint: self.account_fingerprint,
            append_system_prompt: self.append_system_prompt,
            codex_additional_context: self.codex_additional_context,
            codex_dynamic_tools: self.codex_dynamic_tools,
            disallowed_tools: self.disallowed_tools,
            extra: self.extra,
        }
    }
}

/// JSON payload accepted by `AgentRuntime.createSession`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CreateSessionInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_native_session_id: Option<String>,
    #[serde(default)]
    pub fork_session: bool,
    #[serde(default)]
    pub policy: ExecutionPolicySnapshot,
    #[serde(default)]
    pub launch_config: LaunchConfigInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    #[serde(default)]
    pub compiled_mcp: Vec<CompiledMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_settings_json: Option<Value>,
    #[serde(default)]
    pub capabilities_fingerprint: String,
}

/// JSON payload accepted by `AgentSession.send`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SendTurnInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    pub prompt: String,
    #[serde(default)]
    pub attachments: Vec<TurnImageAttachment>,
    #[serde(default)]
    pub skill_refs: Vec<SkillRef>,
    #[serde(default)]
    pub policy: ExecutionPolicySnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    #[serde(default)]
    pub compiled_mcp: Vec<CompiledMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_settings_json: Option<Value>,
    #[serde(default)]
    pub capabilities_fingerprint: String,
}

/// JSON payload accepted by `AgentSession.steer`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SteerTurnInput {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    pub prompt: String,
    #[serde(default)]
    pub attachments: Vec<TurnImageAttachment>,
    #[serde(default)]
    pub skill_refs: Vec<SkillRef>,
}

/// JSON payload accepted by `AgentSession.compact`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CompactTurnInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_context_tokens: Option<u64>,
    #[serde(default)]
    pub policy: ExecutionPolicySnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    #[serde(default)]
    pub compiled_mcp: Vec<CompiledMcpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_settings_json: Option<Value>,
    #[serde(default)]
    pub capabilities_fingerprint: String,
}

/// Envelope delivered to `AgentRuntime.createSession`'s `onInteraction` callback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum InteractionRequestEnvelope {
    Approval {
        request_id: String,
        session_id: String,
        run_id: String,
        payload: ApprovalRequest,
    },
    Question {
        request_id: String,
        session_id: String,
        run_id: String,
        payload: QuestionRequest,
    },
}

/// Root bundle collecting every DTO exported by `export_agent_napi_schema` into `dto.d.ts`.
#[allow(dead_code)]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AgentNativeDtoBundle {
    pub agent_error_payload: AgentErrorPayload,
    pub agent_auth_status: AgentAuthStatus,
    pub agent_compaction_support: AgentCompactionSupport,
    pub agent_detection: AgentDetection,
    pub agent_event: AgentEvent,
    pub agent_features: AgentFeatures,
    pub agent_model_option: AgentModelOption,
    pub agent_slash_command: AgentSlashCommand,
    pub approval_request: ApprovalRequest,
    pub approval_resolution: ApprovalResolution,
    pub compact_turn_input: CompactTurnInput,
    pub compiled_mcp_server: CompiledMcpServer,
    pub create_session_input: CreateSessionInput,
    pub execution_policy_snapshot: ExecutionPolicySnapshot,
    pub interaction_request_envelope: InteractionRequestEnvelope,
    pub launch_config_input: LaunchConfigInput,
    pub mcp_bridge_endpoint: McpBridgeEndpoint,
    pub permission_mode: PermissionMode,
    pub question_request: QuestionRequest,
    pub question_resolution: QuestionResolution,
    pub send_turn_input: SendTurnInput,
    pub steer_turn_input: SteerTurnInput,
    pub turn_outcome: TurnOutcome,
    pub turn_usage_stats: TurnUsageStats,
}
