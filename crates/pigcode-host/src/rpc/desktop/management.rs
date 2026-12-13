//! Desktop host, relay, pairing, device, and Agent management RPC handlers.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::future::join_all;
use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::bots::BotWorkspaceParams;
use pigcode_protocol::domain::{
    AcpProbeCapabilities, AcpProbeResult, AgentAuthPhase, AgentAuthState, AgentConfigSummary,
    AgentDefaultsConfig, AgentFallbackNotice, AgentInstallMethod, AgentInstanceOption,
    AgentInstanceOrigin, AgentModelOption, AgentModelSelection, AgentUsageWindow,
    AgentVersionStatus, CapabilityChangeKind, DefaultAgentSlot, HostEvent,
};
use pigcode_protocol::methods::{
    AgentAuthCancelParams, AgentAuthLogoutParams, AgentAuthRespondParams, AgentAuthStartParams,
    AgentAuthStatusParams, AgentConfigureParams, AgentConfigureResult, AgentDefaultsGetResult,
    AgentDefaultsSetParams, AgentDefaultsSetResult, AgentDeleteParams, AgentDeleteResult,
    AgentListResult, AgentProbeParams, AgentProbeResult, AgentUsageCheckParams,
    AgentUsageCheckResult, AgentVersionCheckParams, AgentVersionCheckResult,
    AgentVersionUpdateParams, AgentVersionUpdateResult, DevicesRevokeParams, HostSetNameParams,
    HostStatusResult, PairingCancelParams, PairingConfirmParams, PairingStartParams,
    PushRegisterParams, PushRegisterResult, PushUnregisterParams, PushUnregisterResult,
    RelayAcknowledgeParams, RelayAcknowledgeResult, RelayTestAndSaveParams, TerminalCloseParams,
    TerminalCloseResult, TerminalOpenParams, TerminalResizeParams, TerminalResizeResult,
    TerminalWriteParams, TerminalWriteResult, UsageSummaryParams,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::warn;
use uuid::Uuid;

use crate::agents::acp::{ACP_ADAPTER_ID, AcpAgentPreset, find_acp_preset, probe_acp_launch};
use crate::agents::claude::CLAUDE_ADAPTER_ID;
use crate::agents::claude::detect::detect_claude;
use crate::agents::claude::models::probe_claude_initialize;
use crate::agents::codex::CODEX_ADAPTER_ID;
use crate::agents::codex::detect::{
    CodexProbeCache, DEFAULT_CODEX_DETECT_TIMEOUT, DEFAULT_CODEX_PROBE_TIMEOUT, detect_codex,
    probe_codex_app_server,
};
use crate::agents::delegation::{
    AgentInstanceResolver, DelegatedAgentTarget, match_target_by_query,
};
use crate::agents::{
    AgentAdapter, AgentDetection, AgentLaunchConfig, BoxFuture, build_instance_option,
};
use crate::capabilities::instance_auth::find_executable_in_path;
use crate::capabilities::{
    AgentInstallDetectInput, AgentUsageProbeTarget, AgentVersionError, AgentVersionManager,
    InstalledRegistryAgent, InstalledRegistryInfo, InstanceAuthStartTarget,
    InstanceLaunchAuthInput, InstanceLogoutTarget, InstanceProviderKind,
    ResolvedInstanceLaunchAuth, UsageSyncTarget, compare_semver, detect_agent_install_method,
    detect_instance_provider, expand_tilde_path, extract_installed_registry_info,
    remove_managed_instance_dir_safely, validate_target_version,
};
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result, map_storage_error, map_transport_error,
};
use crate::storage::UsageInstanceMeta;

pub use crate::agents::instances::{KEY_AGENT_DEFAULTS, KEY_AGENT_INSTANCES};

const MAX_CUSTOM_MODELS: usize = 64;
const MAX_MODEL_ID_LEN: usize = 128;

const fn default_true() -> bool {
    true
}

/// Persisted configuration for one configured Agent instance inside `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentInstanceConfig {
    pub instance_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<PathBuf>,
    /// Optional Codex Shadow Home path sharing sessions/config while keeping `auth.json` isolated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_home: Option<PathBuf>,
    /// Optional Antigravity Enterprise/Vertex GCP project ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcp_project: Option<String>,
    /// Optional Antigravity Enterprise/Vertex GCP location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gcp_location: Option<String>,
    #[serde(default)]
    pub launch_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_models: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_models: Vec<String>,
    /// Slot ID under `<profileDir>/agents/.secrets/<slot_id>` holding the `local:v1:`-sealed API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_slot_id: Option<String>,
    /// Slot ID under `<profileDir>/capabilities/.secrets/<slot_id>` holding `local:v1:`-sealed
    /// multi-key `secretEnv` entries (RFC 05 §4.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env_slot_id: Option<String>,
    /// Sorted list of key names present inside `secret_env_slot_id` (names only, never values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env_keys: Vec<String>,
    #[serde(default)]
    pub extra: Value,
    /// Older hosts must round-trip fields from newer host versions on unrelated edits.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

/// Host [`AgentInstanceResolver`] backed by `DesktopRpcInner`, reusing the exact same
/// configured-instance, credential, and ACP-preset resolution path as `thread.create`.
pub(crate) struct DesktopDelegationResolver {
    inner: Arc<DesktopRpcInner>,
    project: Option<String>,
}

impl DesktopDelegationResolver {
    pub(crate) fn new(inner: Arc<DesktopRpcInner>) -> Self {
        Self {
            inner,
            project: None,
        }
    }
}

impl AgentInstanceResolver for DesktopDelegationResolver {
    fn for_project(&self, project: &str) -> Option<Arc<dyn AgentInstanceResolver>> {
        Some(Arc::new(Self {
            inner: Arc::clone(&self.inner),
            project: Some(project.to_owned()),
        }))
    }

    fn list_targets<'a>(&'a self) -> BoxFuture<'a, Vec<DelegatedAgentTarget>> {
        Box::pin(async move {
            let Ok(defaults) = load_agent_defaults(&self.inner) else {
                return Vec::new();
            };
            let project = self.project.as_deref().map(|id| (&defaults, id));
            let options = collect_for_project(&self.inner, project)
                .await
                .unwrap_or_default();
            let mut targets = Vec::with_capacity(options.len());
            for opt in options {
                let Ok(resolved) =
                    resolve_for_project(&self.inner, &opt.id, self.project.as_deref())
                else {
                    continue;
                };
                let available = opt.is_selectable();
                let launch_config = resolved.launch_config;
                let models = opt.models.into_iter().map(|m| m.id).collect();
                targets.push(DelegatedAgentTarget {
                    instance_id: opt.id,
                    agent_id: opt.agent_id,
                    display_name: opt.display_name,
                    enabled: resolved.enabled,
                    available,
                    default_model_id: opt.default_model_id,
                    models,
                    supported_permission_modes: opt.supported_permission_modes,
                    launch_config,
                });
            }
            targets
        })
    }

    fn resolve_target<'a>(
        &'a self,
        requested: &'a str,
    ) -> BoxFuture<'a, Result<DelegatedAgentTarget, String>> {
        let query = requested.trim().to_owned();
        Box::pin(async move {
            // Fast path: direct instance / preset / native adapter resolution (zero probe latency).
            let canonical_fast = match query.to_ascii_lowercase().as_str() {
                "claude-code" | "claudecode" | "claude code" => "claude",
                "codex-cli" | "openai-codex" => "codex",
                _ => query.as_str(),
            };
            let resolve = |id: &str| resolve_for_project(&self.inner, id, self.project.as_deref());
            // An exact saved id always wins over a provider alias.
            if let Ok(resolved) = resolve(&query).or_else(|err| {
                if canonical_fast == query {
                    Err(err)
                } else {
                    resolve(canonical_fast)
                }
            }) {
                if !resolved.enabled {
                    return Err(format!(
                        "Target agent instance `{}` is disabled in Pigcode Settings -> Agent.",
                        resolved.instance_id
                    ));
                }
                let registry = self.inner.deps.scheduler.registry();
                let adapter = registry.get(&resolved.agent_id);
                let (display_name, supported_permission_modes) = adapter
                    .as_ref()
                    .map(|a| {
                        (
                            a.display_name().to_owned(),
                            a.instance_modes(&resolved.launch_config, None),
                        )
                    })
                    .unwrap_or_else(|| {
                        (
                            resolved.instance_id.clone(),
                            crate::agents::ALL_PERMISSION_MODES.to_vec(),
                        )
                    });
                let default_model_id = if resolved.default_model_id.is_some() {
                    resolved.default_model_id
                } else if let Some(adapter) = adapter {
                    adapter
                        .passive_models(&resolved.launch_config)
                        .await
                        .ok()
                        .and_then(|models| models.first().map(|m| m.id.clone()))
                } else {
                    None
                };
                return Ok(DelegatedAgentTarget {
                    instance_id: resolved.instance_id,
                    agent_id: resolved.agent_id,
                    display_name,
                    enabled: resolved.enabled,
                    available: true,
                    default_model_id,
                    models: Vec::new(),
                    supported_permission_modes,
                    launch_config: resolved.launch_config,
                });
            }

            // Fallback: scan discovered/configured instances by display name or fuzzy match.
            let targets = self.list_targets().await;
            match_target_by_query(&targets, &query)
        })
    }

    fn list_subagent_profiles<'a>(
        &'a self,
    ) -> BoxFuture<'a, Vec<pigcode_protocol::SubagentProfile>> {
        Box::pin(async move {
            load_subagent_profiles(&self.inner)
                .unwrap_or_else(|_| crate::settings::builtin_subagent_profiles())
        })
    }
}

/// Resolved Agent launch parameters for `thread.create` and `run.start`.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedAgentInstance {
    pub agent_id: String,
    pub instance_id: String,
    pub enabled: bool,
    pub default_model_id: Option<String>,
    pub launch_config: AgentLaunchConfig,
}

/// `host.status` — reports host identity, runtime, active run count, and pending request count.
pub(crate) async fn host_status(inner: &DesktopRpcInner, ctx: &CallContext) -> RpcResult {
    let active_runs = inner
        .deps
        .storage
        .count_active_runs()
        .await
        .map_err(map_storage_error)?;
    let pending_requests = inner
        .deps
        .storage
        .count_pending_requests()
        .await
        .map_err(map_storage_error)?;

    let (apns_enabled, apns_environments) = inner.deps.transport.negotiated_apns_info();
    encode_result(&HostStatusResult {
        host_id: inner.host_id(),
        host_name: inner.deps.transport.host_name(),
        device_id: ctx.device_id.clone(),
        runtime: inner.deps.runtime.clone(),
        protocol_version: PROTOCOL_VERSION,
        active_runs,
        pending_requests,
        apns_enabled,
        apns_environments,
        remote_terminal_enabled: true,
    })
}

/// `push.register` — persists APNs device token strictly for the authenticated remote peer device.
pub(crate) async fn push_register(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: PushRegisterParams = decode_required_params(params)?;
    let Some(device_id) = ctx.device_id.clone() else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "push.register requires an authenticated remote peer device",
        ));
    };
    let device_token = crate::transport::validate_apns_device_token(&parsed.device_token)
        .map_err(|err| RpcError::new(ErrorCode::InvalidParams, err.to_string()))?;
    let bundle_id = parsed
        .bundle_id
        .as_deref()
        .map(crate::transport::validate_apns_bundle_id)
        .transpose()
        .map_err(|err| RpcError::new(ErrorCode::InvalidParams, err.to_string()))?;
    let registration = crate::transport::StoredApnsRegistration {
        device_token,
        environment: parsed.environment,
        bundle_id,
        notify_approvals: parsed.notify_approvals.unwrap_or(true),
        notify_run_completed: parsed.notify_run_completed.unwrap_or(true),
        notify_run_failed: parsed.notify_run_failed.unwrap_or(true),
        updated_at: Utc::now().to_rfc3339(),
    };
    let store = Arc::clone(inner.deps.transport.device_store());
    tokio::task::spawn_blocking(move || store.register_device_apns(&device_id, registration))
        .await
        .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?
        .map_err(|err| map_transport_error(err.into()))?;
    let (apns_enabled, environments) = inner.deps.transport.negotiated_apns_info();
    encode_result(&PushRegisterResult {
        registered: true,
        apns_enabled,
        environments,
    })
}

/// `push.unregister` — removes APNs registration for the authenticated remote peer device.
pub(crate) async fn push_unregister(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let _parsed: PushUnregisterParams = decode_optional_params(params)?;
    let Some(device_id) = ctx.device_id.clone() else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "push.unregister requires an authenticated remote peer device",
        ));
    };
    let store = Arc::clone(inner.deps.transport.device_store());
    let unregistered =
        tokio::task::spawn_blocking(move || store.unregister_device_apns(&device_id))
            .await
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?
            .map_err(|err| map_transport_error(err.into()))?;
    encode_result(&PushUnregisterResult { unregistered })
}

/// `terminal.open` — opens a sandboxed remote terminal for a connected remote peer.
pub(crate) async fn terminal_open(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: TerminalOpenParams = decode_required_params(params)?;
    open_remote_terminal(inner, ctx, parsed, None).await
}

pub(crate) async fn bot_terminal_open(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: pigcode_protocol::methods::BotTerminalOpenParams = decode_required_params(params)?;
    let workspace = super::bots::require_bot_service(inner)?
        .workspace_directories(BotWorkspaceParams {
            bot_id: parsed.bot_id,
            thread_id: parsed.thread_id.clone(),
        })
        .await
        .map_err(super::bots::map_bot_error)?;
    let storage = &inner.deps.storage;
    let thread = storage
        .get_thread(parsed.thread_id)
        .await
        .map_err(map_storage_error)?
        .filter(|thread| thread.archived_at.is_none())
        .ok_or_else(|| RpcError::new(ErrorCode::Conflict, "归档话题只能只读查看"))?;
    open_remote_terminal(
        inner,
        ctx,
        TerminalOpenParams {
            project_id: thread.project_id,
            worktree_id: thread.worktree_id,
            cols: parsed.cols,
            rows: parsed.rows,
        },
        Some((
            thread.id,
            PathBuf::from(workspace.topic_dir.unwrap_or(workspace.home_dir)),
        )),
    )
    .await
}

async fn open_remote_terminal(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    parsed: TerminalOpenParams,
    assistant_workspace: Option<(pigcode_protocol::ThreadId, PathBuf)>,
) -> RpcResult {
    let (Some(conn_id), Some(device_id)) = (ctx.peer_connection_id, ctx.device_id.clone()) else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "terminal.open requires an authenticated remote peer session",
        ));
    };
    let Some(sink) = inner.terminal_sink_for_peer(conn_id) else {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "peer connection is not attached to receive terminal notifications",
        ));
    };
    let result = inner
        .deps
        .terminals
        .open_session_in_workspace(
            &inner.deps.storage,
            conn_id,
            device_id.clone(),
            parsed.project_id,
            parsed.worktree_id,
            parsed.cols,
            parsed.rows,
            sink,
            assistant_workspace,
        )
        .await
        .map_err(|err| err.to_rpc_error())?;
    if inner.terminal_sink_for_peer(conn_id).is_none() {
        let _closed = inner
            .deps
            .terminals
            .close_session(conn_id, &device_id, &result.session_id);
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "peer connection disconnected while opening terminal",
        ));
    }
    encode_result(&result)
}

/// `terminal.write` — writes UTF-8 input into a remote terminal owned by the caller session.
pub(crate) async fn terminal_write(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: TerminalWriteParams = decode_required_params(params)?;
    let (Some(conn_id), Some(device_id)) = (ctx.peer_connection_id, ctx.device_id.clone()) else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "terminal.write requires an authenticated remote peer session",
        ));
    };
    let terminals = inner.deps.terminals.clone();
    if let Some(thread_id) = terminals
        .assistant_topic_for_session(conn_id, &device_id, &parsed.session_id)
        .map_err(|err| err.to_rpc_error())?
        && inner
            .deps
            .storage
            .get_thread(thread_id)
            .await
            .map_err(map_storage_error)?
            .is_none_or(|thread| thread.archived_at.is_some())
    {
        drop(terminals.close_session(conn_id, &device_id, &parsed.session_id));
        return Err(RpcError::new(ErrorCode::Conflict, "归档话题的终端已关闭"));
    }
    tokio::task::spawn_blocking(move || {
        terminals.write_session(conn_id, &device_id, &parsed.session_id, &parsed.data)
    })
    .await
    .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?
    .map_err(|err| err.to_rpc_error())?;
    encode_result(&TerminalWriteResult { accepted: true })
}

/// `terminal.resize` — resizes an owned remote terminal (clamped to `20..=240` x `5..=100`).
pub(crate) fn terminal_resize(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: TerminalResizeParams = decode_required_params(params)?;
    let (Some(conn_id), Some(device_id)) = (ctx.peer_connection_id, ctx.device_id.as_ref()) else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "terminal.resize requires an authenticated remote peer session",
        ));
    };
    let (cols, rows) = inner
        .deps
        .terminals
        .resize_session(
            conn_id,
            device_id,
            &parsed.session_id,
            parsed.cols,
            parsed.rows,
        )
        .map_err(|err| err.to_rpc_error())?;
    encode_result(&TerminalResizeResult { cols, rows })
}

/// `terminal.close` — closes and cleans up an owned remote terminal.
pub(crate) fn terminal_close(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: TerminalCloseParams = decode_required_params(params)?;
    let (Some(conn_id), Some(device_id)) = (ctx.peer_connection_id, ctx.device_id.as_ref()) else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "terminal.close requires an authenticated remote peer session",
        ));
    };
    let closed = inner
        .deps
        .terminals
        .close_session(conn_id, device_id, &parsed.session_id)
        .map_err(|err| err.to_rpc_error())?;
    encode_result(&TerminalCloseResult { closed })
}

/// `host.setName` — persists a new display name for this Host.
pub(crate) fn host_set_name(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: HostSetNameParams = decode_required_params(params)?;
    let result = inner
        .deps
        .transport
        .set_host_name(parsed)
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `relay.acknowledge` — records that a remote peer persisted the latest `relayRevision`.
pub(crate) fn relay_acknowledge(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: RelayAcknowledgeParams = decode_required_params(params)?;
    if parsed.relay_revision.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "relayRevision must not be empty",
        ));
    }

    if let Some(device_id) = &ctx.device_id {
        let result = inner
            .deps
            .transport
            .relay_acknowledge(device_id, parsed)
            .map_err(map_transport_error)?;
        return encode_result(&result);
    }

    encode_result(&RelayAcknowledgeResult {
        acknowledged: true,
        relay_revision: parsed.relay_revision.trim().to_owned(),
    })
}

/// `relay.view` — returns sanitized Relay configuration and live connection state.
pub(crate) fn relay_view(inner: &DesktopRpcInner) -> RpcResult {
    encode_result(&inner.deps.transport.relay_view())
}

/// `relay.testAndSave` — probes a candidate Relay endpoint, seals credentials via `local:v1:`,
/// persists them, and reconnects the live Relay connector.
pub(crate) async fn relay_test_and_save(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: RelayTestAndSaveParams = decode_required_params(params)?;
    let result = inner
        .deps
        .transport
        .relay_test_and_save(parsed)
        .await
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `relay.clear` — disconnects the Relay connector and removes persisted Relay credentials.
pub(crate) async fn relay_clear(inner: &DesktopRpcInner) -> RpcResult {
    let result = inner
        .deps
        .transport
        .relay_clear()
        .await
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `pairing.view` — returns the active pairing invitation status and 6-digit verification code (if any).
pub(crate) fn pairing_view(inner: &DesktopRpcInner) -> RpcResult {
    encode_result(&inner.deps.transport.pairing_view())
}

/// `pairing.start` — starts a new Mobile or Desktop pairing invitation (`role: mobile | desktop`).
pub(crate) fn pairing_start(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: PairingStartParams = decode_required_params(params)?;
    let result = inner
        .deps
        .transport
        .pairing_start(parsed)
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `pairing.confirm` — verifies the 6-digit confirmation code and approves the pending peer device.
pub(crate) fn pairing_confirm(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: PairingConfirmParams = decode_required_params(params)?;
    let result = inner
        .deps
        .transport
        .pairing_confirm(parsed)
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `pairing.cancel` — cancels the active pairing invitation and rejects any waiting peer.
pub(crate) fn pairing_cancel(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: PairingCancelParams = decode_optional_params(params)?;
    let result = inner
        .deps
        .transport
        .pairing_cancel(parsed)
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `devices.list` — lists all paired devices with live `online` status.
pub(crate) fn devices_list(inner: &DesktopRpcInner) -> RpcResult {
    encode_result(&inner.deps.transport.devices_list())
}

/// `devices.revoke` — revokes a paired device and disconnects all its active sessions.
pub(crate) fn devices_revoke(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: DevicesRevokeParams = decode_required_params(params)?;
    if parsed.device_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "deviceId must not be empty",
        ));
    }
    let result = inner
        .deps
        .transport
        .devices_revoke(parsed)
        .map_err(map_transport_error)?;
    encode_result(&result)
}

/// `agent.list` — lists configured, built-in native, and auto-discovered Agent instances with
/// live availability, models, and account-pool metadata (RFC 06 §4.1).
pub(crate) async fn agent_list(inner: &DesktopRpcInner) -> RpcResult {
    let instances = collect_agent_instances(inner).await?;
    encode_result(&AgentListResult { instances })
}

/// `agent.configure` — creates or incrementally updates a configured Agent instance in
/// `settings.json` (lossless partial-patch semantics), sealing secrets via `local:v1:`, and
/// returns its freshly probed [`AgentInstanceOption`] (RFC 06 §4.4).
pub(crate) async fn agent_configure(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentConfigureParams = decode_required_params(params)?;
    let agent_id = parsed.agent_id.trim().to_owned();
    if agent_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "agentId must not be empty",
        ));
    }

    let adapter = inner
        .deps
        .scheduler
        .registry()
        .get(&agent_id)
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::AgentUnavailable,
                format!("agent adapter `{agent_id}` is not registered"),
            )
        })?;

    let Some(config_map) = parsed.config.as_object() else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "agent.configure `config` must be a JSON object",
        ));
    };

    if config_map.contains_key("resetToDefault") {
        let slot = parsed
            .instance_id
            .as_deref()
            .map(str::trim)
            .and_then(DefaultAgentSlot::find)
            .filter(|slot| {
                slot.agent_id == agent_id
                    && config_map.len() == 1
                    && config_map.get("resetToDefault") == Some(&Value::Bool(true))
                    && parsed
                        .display_name
                        .as_deref()
                        .is_none_or(|name| name.trim().is_empty())
            })
            .ok_or_else(|| {
                catalog::invalid("resetToDefault requires a matching built-in Agent slot")
            })?;
        return reset_default_agent(inner, slot, adapter.as_ref()).await;
    }
    let refs = references::References::load(inner).await?;
    let stored = write::save(inner, parsed, None, refs)?;
    let (launch_cfg, resolved_auth) = build_launch_config_with_auth(inner, &stored)?;
    // Metadata-only edits must retain the last successful inventory.
    inner
        .deps
        .agent_usage
        .invalidate_instance(&stored.instance_id);
    let option = build_probed_stored_option_inner(
        inner,
        adapter.as_ref(),
        &stored,
        &launch_cfg,
        Some(resolved_auth),
    )
    .await;

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    encode_result(&AgentConfigureResult { instance: option })
}

/// `agent.delete` — deletes a custom or registry instance with its managed configuration.
pub(crate) async fn agent_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentDeleteParams = decode_required_params(params)?;
    let (deleted, removed_registry_files) =
        delete_agent_instance_inner(inner, &parsed.instance_id, parsed.remove_registry_files)
            .await?;
    encode_result(&AgentDeleteResult {
        deleted,
        removed_registry_files,
    })
}

async fn reset_default_agent(
    inner: &DesktopRpcInner,
    slot: DefaultAgentSlot,
    adapter: &dyn AgentAdapter,
) -> RpcResult {
    let refs = references::References::load(inner).await?;
    let record =
        lifecycle::reset(inner, slot.id, None, refs)?.unwrap_or_else(|| default_agent_record(slot));
    let (launch, auth) = build_launch_config_with_auth(inner, &record)?;
    adapter.invalidate_model_cache(Some(&launch));
    inner.deps.agent_usage.invalidate_instance(slot.id);
    let mut instance =
        build_probed_stored_option_inner(inner, adapter, &record, &launch, Some(auth)).await;
    instance.customized = slot.id.ends_with("-acp");
    attach_cached_version_info(inner, &mut instance);
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&AgentConfigureResult { instance })
}

/// Shared deletion helper used by both `agent.delete` and `acp.registry.uninstall`.
pub(crate) async fn delete_agent_instance_inner(
    inner: &DesktopRpcInner,
    raw_instance_id: &str,
    remove_registry_files: bool,
) -> Result<(bool, bool), RpcError> {
    let instance_id = raw_instance_id.trim();
    if instance_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }
    if DefaultAgentSlot::find(instance_id).is_some() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("cannot delete built-in default agent instance `{instance_id}`"),
        ));
    }
    let _install_guard = if remove_registry_files {
        Some(inner.prepared_agents.installing.lock().await)
    } else {
        None
    };
    let refs = references::References::load(inner).await?;
    let removed = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut instances = load_stored_instances(inner)?;
        let Some(pos) = instances
            .iter()
            .position(|item| item.instance_id == instance_id)
        else {
            return Ok((false, false));
        };
        if catalog::is_default(&instances[pos]) {
            return Err(catalog::invalid("默认实例只能重置，不能删除"));
        }
        lifecycle::ensure_idle(inner, instance_id)?;
        refs.with_settings(inner)?.guard_removal(instance_id)?;
        if remove_registry_files
            && let Some(installed) =
                extract_installed_registry_info(&instances[pos].instance_id, &instances[pos].extra)
            && instances.iter().enumerate().any(|(index, entry)| {
                index != pos
                    && extract_installed_registry_info(&entry.instance_id, &entry.extra)
                        .is_some_and(|info| info.registry_id == installed.registry_id)
            })
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "此运行时仍被其他实例使用，可以单独删除实例",
            ));
        }
        let removed = instances.remove(pos);
        inner
            .deps
            .settings_store
            .try_update(|doc| {
                let mut defaults = doc
                    .get_typed::<AgentDefaultsConfig>(KEY_AGENT_DEFAULTS)?
                    .unwrap_or_default();
                defaults.forget_instance_switches(instance_id);
                doc.set_typed(KEY_AGENT_DEFAULTS, &defaults)?;
                doc.set_typed(KEY_AGENT_INSTANCES, &instances)
            })
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to persist agent deletion: {err}"),
                )
            })?;

        lifecycle::retire(inner, &removed, &instances);
        removed
    };
    inner.deps.agent_usage.invalidate_instance(instance_id);
    let mut removed_registry_files = false;
    if remove_registry_files
        && let Some(info) = extract_installed_registry_info(&removed.instance_id, &removed.extra)
    {
        removed_registry_files = inner
            .deps
            .acp_registry
            .uninstall_registry_files(&info.registry_id)
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!(
                        "failed to remove ACP registry files for `{}`: {err}",
                        info.registry_id
                    ),
                )
            })?;
    }
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    Ok((true, removed_registry_files))
}

// ---------------------------------------------------------------------------
// Per-Instance Agent Authentication RPC Handlers (Desktop-only)
// ---------------------------------------------------------------------------

/// `agent.authStart` — starts an interactive per-instance sign-in flow (Antigravity isolated
/// `SSH_CONNECTION` Google OAuth with callback code, Claude OAuth, or Codex OAuth).
pub(crate) async fn agent_auth_start(
    inner: &Arc<DesktopRpcInner>,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AgentAuthStartParams = decode_required_params(params)?;
    let instance_id = parsed.instance_id.trim().to_owned();
    if instance_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }

    let (target, persisted_allocation) = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut instances = load_stored_instances(inner)?;
        lifecycle::check_account(&instances, &instance_id)?;
        let existing_pos = instances
            .iter()
            .position(|item| item.instance_id == instance_id);

        let Some(pos) = existing_pos else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("agent instance `{instance_id}` not found"),
            ));
        };
        let mut record = instances[pos].clone();

        let provider = detect_instance_provider(
            &record.agent_id,
            &record.instance_id,
            extract_preset_id(&record.extra).as_deref(),
            record.binary_path.as_deref(),
            &record.extra,
        );

        let mut persisted = false;
        if provider == InstanceProviderKind::Antigravity && record.config_dir.is_none() {
            record.config_dir = Some(
                inner
                    .deps
                    .instance_auth
                    .allocate_instance_dir(provider, &instance_id),
            );
            instances[pos] = record.clone();
            let (save_res, _) = inner
                .deps
                .settings_store
                .update(|doc| doc.set_typed(KEY_AGENT_INSTANCES, &instances))
                .map_err(|err| {
                    RpcError::new(
                        ErrorCode::InternalError,
                        format!("failed to persist allocated Antigravity configDir: {err}"),
                    )
                })?;
            save_res.map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to serialize allocated Antigravity configDir: {err}"),
                )
            })?;
            persisted = true;
        }

        let auth_method_id = record
            .extra
            .as_object()
            .and_then(|o| o.get("authMethodId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let target = InstanceAuthStartTarget {
            managed_codex: catalog::managed_codex(&record),
            instance_id: record.instance_id,
            agent_id: record.agent_id,
            provider,
            binary_path: record.binary_path,
            config_dir: record.config_dir,
            shadow_home: record.shadow_home,
            auth_method_id,
            gcp_project: record.gcp_project,
            gcp_location: record.gcp_location,
        };
        (target, persisted)
    };

    if persisted_allocation {
        inner.deps.agent_usage.invalidate_instance(&instance_id);
        lifecycle::invalidate_models(inner, &instance_id);
        inner.emit_host_event(HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Agents,
            project_id: None,
        });
    }

    let inner_cb = Arc::clone(inner);
    let result = inner
        .deps
        .instance_auth
        .start_auth(
            target,
            Some(Arc::new(move |inst_id| {
                inner_cb.deps.agent_usage.invalidate_instance(inst_id);
                lifecycle::invalidate_models(&inner_cb, inst_id);
                inner_cb.emit_host_event(HostEvent::CapabilitiesChanged {
                    kind: CapabilityChangeKind::Agents,
                    project_id: None,
                });
            })),
        )
        .await
        .map_err(super::capabilities::map_instance_auth_error)?;
    encode_result(&result)
}

/// `agent.authStatus` — polls the current phase/URL/outcome of a per-instance login session.
pub(crate) fn agent_auth_status(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentAuthStatusParams = decode_required_params(params)?;
    let result = inner
        .deps
        .instance_auth
        .auth_status(&parsed.login_session_id)
        .map_err(super::capabilities::map_instance_auth_error)?;
    encode_result(&result)
}

/// `agent.authRespond` — submits a validated authorization code or callback URL to a pending
/// Antigravity isolated login session.
pub(crate) async fn agent_auth_respond(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AgentAuthRespondParams = decode_required_params(params)?;
    let result = inner
        .deps
        .instance_auth
        .respond_auth(&parsed.login_session_id, &parsed.code)
        .await
        .map_err(super::capabilities::map_instance_auth_error)?;
    if result.phase == AgentAuthPhase::Succeeded {
        inner
            .deps
            .agent_usage
            .invalidate_instance(&result.instance_id);
        lifecycle::invalidate_models(inner, &result.instance_id);
    }
    encode_result(&result)
}

/// `agent.authCancel` — cancels a running per-instance login session and terminates its subprocess.
pub(crate) async fn agent_auth_cancel(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentAuthCancelParams = decode_required_params(params)?;
    let result = inner
        .deps
        .instance_auth
        .cancel_auth(&parsed.login_session_id)
        .await
        .map_err(super::capabilities::map_instance_auth_error)?;
    encode_result(&result)
}

/// `agent.authLogout` — clears isolated auth token/credential files for a single Agent instance
/// and immediately busts cached models & broadcasts `CapabilityChangeKind::Agents`.
pub(crate) async fn agent_auth_logout(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentAuthLogoutParams = decode_required_params(params)?;
    let instance_id = parsed.instance_id.trim().to_owned();
    if instance_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }

    let target = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let instances = load_stored_instances(inner)?;
        lifecycle::check_account(&instances, &instance_id)?;
        let record = instances
            .into_iter()
            .find(|item| item.instance_id == instance_id)
            .ok_or_else(|| {
                RpcError::new(
                    ErrorCode::NotFound,
                    format!("agent instance `{instance_id}` not found"),
                )
            })?;
        let provider = detect_instance_provider(
            &record.agent_id,
            &record.instance_id,
            extract_preset_id(&record.extra).as_deref(),
            record.binary_path.as_deref(),
            &record.extra,
        );
        InstanceLogoutTarget {
            instance_id: record.instance_id,
            provider,
            config_dir: record.config_dir,
            shadow_home: record.shadow_home,
        }
    };

    let result = inner
        .deps
        .instance_auth
        .logout_instance(&target)
        .await
        .map_err(super::capabilities::map_instance_auth_error)?;

    inner.deps.agent_usage.invalidate_instance(&instance_id);
    lifecycle::invalidate_models(inner, &instance_id);
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&result)
}

fn map_agent_version_error(err: AgentVersionError) -> RpcError {
    let code = match &err {
        AgentVersionError::InvalidParams(_) => ErrorCode::InvalidParams,
        AgentVersionError::NotFound(_) => ErrorCode::NotFound,
        AgentVersionError::Unavailable(_) => ErrorCode::AgentUnavailable,
        AgentVersionError::UpdateFailed(_) => ErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

fn detect_input_from_option<'a>(
    opt: &'a AgentInstanceOption,
    binary_buf: &'a mut Option<PathBuf>,
) -> AgentInstallDetectInput<'a> {
    *binary_buf = opt
        .config_summary
        .as_ref()
        .and_then(|c| c.resolved_binary_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    AgentInstallDetectInput {
        driver_kind: opt.driver_kind.as_deref(),
        instance_id: &opt.id,
        agent_id: &opt.agent_id,
        preset_id: opt.preset_id.as_deref(),
        origin: opt.origin,
        registry_id: opt.registry_id.as_deref(),
        binary_path: binary_buf.as_deref(),
        current_version: opt.version.as_deref().or(opt.registry_version.as_deref()),
    }
}

fn attach_cached_version_info(inner: &DesktopRpcInner, opt: &mut AgentInstanceOption) {
    let mut binary_buf = None;
    let input = detect_input_from_option(opt, &mut binary_buf);
    opt.version_info = Some(inner.deps.agent_versions.build_cached_version_info(&input));
}

fn attach_cached_usage_limits(inner: &DesktopRpcInner, opt: &mut AgentInstanceOption) {
    opt.usage_limits = inner.deps.agent_usage.get_cached_limits(&opt.id, None);
}

/// `agent.versionCheck` — checks upstream latest versions and available release lists for one
/// or all Agent instances (using a deduplicated 1h TTL cache unless `forceRefresh: true`).
pub(crate) async fn agent_version_check(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AgentVersionCheckParams = decode_optional_params(params)?;
    let requested_id = parsed
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let all_instances = collect_agent_instances(inner).await?;
    let target_options: Vec<AgentInstanceOption> = if let Some(ref wanted) = requested_id {
        let Some(found) = all_instances.into_iter().find(|opt| opt.id == *wanted) else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("agent instance `{wanted}` not found"),
            ));
        };
        vec![found]
    } else {
        all_instances
    };

    let mut binary_bufs: Vec<Option<PathBuf>> = vec![None; target_options.len()];
    let inputs: Vec<AgentInstallDetectInput<'_>> = target_options
        .iter()
        .zip(binary_bufs.iter_mut())
        .filter(|(item, _)| {
            item.enabled
                && item
                    .config_summary
                    .as_ref()
                    .is_none_or(|s| s.server_url.is_none())
        })
        .filter(|(item, _)| !item.customized || item.config_summary.is_some())
        .filter(|(item, _)| {
            item.config_summary
                .as_ref()
                .and_then(|s| s.setup_mode.as_deref())
                != Some("managed")
        })
        .map(|(opt, buf)| detect_input_from_option(opt, buf))
        .collect();

    let (versions, checked_at_ms) = inner
        .deps
        .agent_versions
        .check_versions(&inputs, &inner.deps.acp_registry, parsed.force_refresh)
        .await;

    encode_result(&AgentVersionCheckResult {
        versions,
        checked_at_ms,
    })
}

/// `agent.versionUpdate` — upgrades or pins/rolls back an Agent instance's CLI binary (serialized
/// per shared runtime lock key), refreshes model/version caches, and broadcasts
/// `CapabilityChangeKind::Agents`.
pub(crate) async fn agent_version_update(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AgentVersionUpdateParams = decode_required_params(params)?;
    let instance_id = parsed.instance_id.trim().to_owned();
    if instance_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }
    if load_stored_instances(inner)?
        .iter()
        .any(|r| r.instance_id == instance_id && catalog::managed_codex(r))
    {
        return Err(catalog::invalid(
            "托管 Codex 由主机单独管理，不会更新系统 CLI",
        ));
    }
    let validated_target = parsed
        .target_version
        .as_deref()
        .map(validate_target_version)
        .transpose()
        .map_err(map_agent_version_error)?;

    let all_instances = collect_agent_instances(inner).await?;
    let Some(target_opt) = all_instances.into_iter().find(|opt| opt.id == instance_id) else {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("agent instance `{instance_id}` not found"),
        ));
    };

    if target_opt
        .config_summary
        .as_ref()
        .is_some_and(|s| s.server_url.is_some())
    {
        return Err(catalog::invalid("外部 OpenCode 服务由服务端管理"));
    }
    if target_opt.customized && target_opt.config_summary.is_none() {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            "此主机缺少对应驱动",
        ));
    }
    let previous_version = target_opt
        .version
        .clone()
        .or_else(|| target_opt.registry_version.clone());

    let detected = {
        let mut binary_buf = None;
        let input = detect_input_from_option(&target_opt, &mut binary_buf);
        detect_agent_install_method(&input)
    };

    // Serialize the preflight together with the update for shared runtimes.
    let _runtime_lock = inner
        .deps
        .agent_versions
        .acquire_update_lock(&detected.lock_key)
        .await;
    let mut runtime_target = validated_target.clone();
    if detected.provider == InstanceProviderKind::OpenCode
        && detected.install_method != AgentInstallMethod::AcpRegistry
    {
        if let Some(target) = runtime_target.as_deref() {
            if !crate::capabilities::agent_versions::open_code_compatible(
                previous_version.as_deref(),
                target,
            ) {
                return Err(catalog::invalid(
                    "该 OpenCode 版本不兼容，跨主版本迁移请在主机上完成",
                ));
            }
        } else if detected.can_update {
            let mut binary = None;
            let input = detect_input_from_option(&target_opt, &mut binary);
            let (mut entries, _) = inner
                .deps
                .agent_versions
                .check_versions(
                    &[input],
                    &inner.deps.acp_registry,
                    !detected.supports_version_pinning,
                )
                .await;
            let candidate = entries
                .remove(&instance_id)
                .filter(|v| v.can_update)
                .and_then(|v| v.latest_version)
                .ok_or_else(|| {
                    catalog::invalid("无法确定同一主版本的 OpenCode 更新，请先检查版本")
                })?;
            if previous_version
                .as_deref()
                .and_then(|v| compare_semver(v, &candidate))
                .is_some_and(|o| o.is_gt())
            {
                return Err(catalog::invalid(
                    "当前 OpenCode 已高于可用版本，不会自动降级",
                ));
            }
            if detected.supports_version_pinning {
                runtime_target = Some(candidate);
            }
        }
    }
    let cli_plan = if detected.install_method == AgentInstallMethod::AcpRegistry {
        if validated_target.is_some() {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "安装方式「{}」不支持指定版本切换或回滚",
                    detected.install_method_label
                ),
            ));
        }
        None
    } else {
        Some(
            AgentVersionManager::plan_cli_update_command(&detected, runtime_target.as_deref())
                .map_err(map_agent_version_error)?,
        )
    };

    if detected.install_method == AgentInstallMethod::AcpRegistry {
        let _install_guard = inner.prepared_agents.installing.lock().await;
        let registry_id = detected
            .registry_id
            .as_deref()
            .ok_or_else(|| RpcError::new(ErrorCode::InternalError, "missing ACP registry ID"))?;
        let _refreshed = inner.deps.acp_registry.list(true, &[]).await;
        let installed = inner
            .deps
            .acp_registry
            .prepare(registry_id)
            .await
            .map_err(super::capabilities::map_acp_registry_error)?;
        let _upserted = upsert_registry_installed_instance(
            inner,
            installed,
            Some(instance_id.clone()),
            Some(target_opt.display_name.clone()),
        )
        .await?;
    } else if let Some(ref plan) = cli_plan {
        inner
            .deps
            .agent_versions
            .run_cli_update_command(&instance_id, plan)
            .await
            .map_err(map_agent_version_error)?;
    }

    // Invalidate model caches so newly added/changed models are discovered on next probe.
    lifecycle::invalidate_models(inner, &instance_id);
    inner.deps.agent_versions.invalidate_cache_for(&detected);

    // Re-probe actual binary version and refresh upstream cache entry.
    let refreshed_opt = collect_agent_instances(inner)
        .await?
        .into_iter()
        .find(|opt| opt.id == instance_id)
        .unwrap_or(target_opt);
    let current_version = refreshed_opt
        .version
        .clone()
        .or_else(|| refreshed_opt.registry_version.clone());

    let mut fresh_bin_buf = None;
    let fresh_input = detect_input_from_option(&refreshed_opt, &mut fresh_bin_buf);
    let (mut checked_map, _) = inner
        .deps
        .agent_versions
        .check_versions(&[fresh_input], &inner.deps.acp_registry, true)
        .await;
    let version_info = checked_map.remove(&instance_id).unwrap_or_else(|| {
        let mut fallback_buf = None;
        let fallback_input = detect_input_from_option(&refreshed_opt, &mut fallback_buf);
        inner
            .deps
            .agent_versions
            .build_cached_version_info(&fallback_input)
    });

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    let updated = previous_version != current_version;
    let message = match (
        updated,
        validated_target.as_deref(),
        current_version.as_deref(),
    ) {
        (true, Some(_), Some(cur)) => format!("已切换至 v{cur}"),
        (true, Some(target), None) => format!("已切换至 v{target}"),
        (true, None, Some(cur)) => format!("已更新至 v{cur}"),
        (true, None, None) => "已完成更新".to_owned(),
        (false, Some(target), Some(cur)) => {
            if compare_semver(cur, target) == Some(std::cmp::Ordering::Equal) {
                format!("当前已是目标版本 v{cur}")
            } else {
                format!("更新命令已执行，但当前版本仍为 v{cur}（目标 v{target}）")
            }
        }
        (false, Some(target), None) => {
            format!("更新命令已执行，但未能确认版本已切换至 v{target}")
        }
        (false, None, Some(cur)) => {
            if version_info.status == AgentVersionStatus::UpdateAvailable {
                match version_info.latest_version.as_deref() {
                    Some(lat) => format!("更新命令已执行，但当前版本仍为 v{cur}（最新 v{lat}）"),
                    None => format!("更新命令已执行，但当前版本仍为 v{cur}"),
                }
            } else {
                format!("当前已是最新版本 v{cur}")
            }
        }
        (false, None, None) => "已完成更新检查".to_owned(),
    };

    encode_result(&AgentVersionUpdateResult {
        instance_id,
        previous_version,
        current_version,
        updated,
        message,
        version_info,
    })
}

fn has_non_empty_env_key(env: &BTreeMap<String, String>, keys: &[&str]) -> bool {
    keys.iter().any(|k| {
        env.iter()
            .any(|(ek, ev)| ek.eq_ignore_ascii_case(k) && !ev.trim().is_empty())
    })
}

fn build_usage_probe_target(
    inner: &DesktopRpcInner,
    opt: &AgentInstanceOption,
    stored_instances: &[StoredAgentInstanceConfig],
) -> AgentUsageProbeTarget {
    let synthetic_record = stored_instances
        .iter()
        .find(|item| item.instance_id == opt.id)
        .cloned()
        .map(effective_agent_record)
        .or_else(|| DefaultAgentSlot::find(&opt.id).map(default_agent_record));

    let resolved_binary = opt
        .config_summary
        .as_ref()
        .and_then(|c| c.resolved_binary_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let auth_method_id = opt
        .config_summary
        .as_ref()
        .and_then(|c| c.auth_method_id.clone());

    if let Some(record) = synthetic_record {
        let binary_path = resolved_binary.or_else(|| record.binary_path.clone());
        let config_dir = record
            .config_dir
            .as_deref()
            .map(|p| expand_tilde_path(&p.to_string_lossy()));
        let shadow_home = record
            .shadow_home
            .as_deref()
            .map(|p| expand_tilde_path(&p.to_string_lossy()));
        let extra_preset_id = extract_preset_id(&record.extra);
        let fallback_provider = detect_instance_provider(
            &record.agent_id,
            &record.instance_id,
            opt.preset_id.as_deref().or(extra_preset_id.as_deref()),
            binary_path.as_deref(),
            &record.extra,
        );
        match build_launch_config_with_auth(inner, &record) {
            Ok((launch_cfg, resolved_auth)) => {
                let provider = resolved_auth.provider;
                let has_api_key_auth = opt.auth_state == Some(AgentAuthState::Configured)
                    || launch_cfg.api_key.is_some()
                    || match provider {
                        InstanceProviderKind::Claude => has_non_empty_env_key(
                            &launch_cfg.env,
                            &[
                                "ANTHROPIC_API_KEY",
                                "ANTHROPIC_AUTH_TOKEN",
                                "ANTHROPIC_BASE_URL",
                                "CLAUDE_CODE_USE_BEDROCK",
                                "CLAUDE_CODE_USE_VERTEX",
                                "CLAUDE_CODE_USE_FOUNDRY",
                            ],
                        ),
                        InstanceProviderKind::Codex => has_non_empty_env_key(
                            &launch_cfg.env,
                            &["OPENAI_API_KEY", "CODEX_API_KEY"],
                        ),
                        InstanceProviderKind::Antigravity => {
                            has_non_empty_env_key(
                                &launch_cfg.env,
                                &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
                            ) || matches!(
                                auth_method_id.as_deref(),
                                Some("gemini-api-key" | "agent-platform")
                            )
                        }
                        InstanceProviderKind::OpenCode
                        | InstanceProviderKind::GrokBuild
                        | InstanceProviderKind::Other => false,
                    };
                return AgentUsageProbeTarget {
                    instance_id: opt.id.clone(),
                    agent_id: opt.agent_id.clone(),
                    provider,
                    binary_path,
                    config_dir,
                    shadow_home,
                    auth_method_id,
                    auth_state: opt.auth_state,
                    auth_fingerprint: resolved_auth.auth_fingerprint,
                    env: launch_cfg.env,
                    env_remove: launch_cfg.env_remove,
                    has_api_key_auth,
                };
            }
            Err(_) => {
                return AgentUsageProbeTarget {
                    instance_id: opt.id.clone(),
                    agent_id: opt.agent_id.clone(),
                    provider: fallback_provider,
                    binary_path,
                    config_dir,
                    shadow_home,
                    auth_method_id,
                    auth_state: opt.auth_state,
                    auth_fingerprint: String::new(),
                    env: record.env,
                    env_remove: Vec::new(),
                    has_api_key_auth: opt.auth_state == Some(AgentAuthState::Configured),
                };
            }
        }
    }

    let empty_extra = Value::Object(Map::new());
    let provider = detect_instance_provider(
        &opt.agent_id,
        &opt.id,
        opt.preset_id.as_deref(),
        resolved_binary.as_deref(),
        &empty_extra,
    );
    AgentUsageProbeTarget {
        instance_id: opt.id.clone(),
        agent_id: opt.agent_id.clone(),
        provider,
        binary_path: resolved_binary,
        config_dir: opt
            .config_summary
            .as_ref()
            .and_then(|c| c.config_dir.as_deref())
            .map(expand_tilde_path),
        shadow_home: opt
            .config_summary
            .as_ref()
            .and_then(|c| c.shadow_home.as_deref())
            .map(expand_tilde_path),
        auth_method_id,
        auth_state: opt.auth_state,
        auth_fingerprint: String::new(),
        env: opt
            .config_summary
            .as_ref()
            .map(|c| c.env.clone())
            .unwrap_or_default(),
        env_remove: Vec::new(),
        has_api_key_auth: opt.auth_state == Some(AgentAuthState::Configured)
            || opt.config_summary.as_ref().is_some_and(|c| c.has_api_key),
    }
}

/// `agent.usageCheck` — probes remote subscription rate-limit windows (with 2m TTL cache unless
/// `forceRefresh: true`) and aggregates local token/cost telemetry from SQLite `run_usage`
/// (plus bounded Claude local `.jsonl` session logs).
pub(crate) async fn agent_usage_check(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentUsageCheckParams = decode_optional_params(params)?;
    let requested_id = parsed
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let all_instances = collect_agent_instances(inner).await?;
    let target_options: Vec<AgentInstanceOption> = if let Some(ref wanted) = requested_id {
        let Some(found) = all_instances.into_iter().find(|opt| opt.id == *wanted) else {
            return Err(RpcError::new(
                ErrorCode::NotFound,
                format!("agent instance `{wanted}` not found"),
            ));
        };
        vec![found]
    } else {
        all_instances
    };

    let stored_instances = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };

    let targets: Vec<AgentUsageProbeTarget> = target_options
        .iter()
        .filter(|item| {
            item.enabled
                && (!item.customized || item.config_summary.is_some())
                && item
                    .config_summary
                    .as_ref()
                    .is_none_or(|s| s.server_url.is_none())
        })
        .map(|opt| build_usage_probe_target(inner, opt, &stored_instances))
        .collect();

    let (usage, checked_at_ms) = inner
        .deps
        .agent_usage
        .check_usage(&targets, &inner.deps.storage, parsed.force_refresh)
        .await;

    encode_result(&AgentUsageCheckResult {
        usage,
        checked_at_ms,
    })
}

fn provider_kind_wire_slug(kind: InstanceProviderKind) -> &'static str {
    match kind {
        InstanceProviderKind::Claude => "claude",
        InstanceProviderKind::Codex => "codex",
        InstanceProviderKind::OpenCode => "opencode",
        InstanceProviderKind::Antigravity => "antigravity",
        InstanceProviderKind::GrokBuild => "cursor",
        InstanceProviderKind::Other => "other",
    }
}

/// `usage.summary` — incrementally synchronizes external CLI session logs (Claude `.jsonl`,
/// OpenCode `opencode.db`, Codex `sessions/**/*.jsonl`) into SQLite cache and returns merged
/// KPIs, time-series buckets, per-instance & per-model breakdowns, and recent invocation logs.
pub(crate) async fn usage_summary(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: UsageSummaryParams = decode_optional_params(params)?;
    let all_instances = collect_agent_instances(inner).await?;
    let stored_instances = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };

    let mut sync_targets = Vec::with_capacity(all_instances.len());
    let mut instance_metas = Vec::with_capacity(all_instances.len());
    for opt in &all_instances {
        let probe_target = build_usage_probe_target(inner, opt, &stored_instances);
        let is_default_slot = matches!(opt.origin, Some(AgentInstanceOrigin::BuiltinDefault));
        instance_metas.push(UsageInstanceMeta {
            instance_id: opt.id.clone(),
            display_name: opt.display_name.clone(),
            provider_kind: provider_kind_wire_slug(probe_target.provider).to_owned(),
            accent_color: opt.accent_color.clone(),
        });
        sync_targets.push(UsageSyncTarget {
            instance_id: probe_target.instance_id,
            provider: probe_target.provider,
            config_dir: probe_target.config_dir,
            shadow_home: probe_target.shadow_home,
            env: probe_target.env,
            is_default_slot,
        });
    }

    let synced_at_ms = inner
        .deps
        .agent_usage
        .sync_external_usage(&sync_targets, &inner.deps.storage, parsed.force_sync)
        .await;

    let now_ms = Utc::now().timestamp_millis();
    let result = inner
        .deps
        .storage
        .query_usage_summary(parsed, instance_metas, now_ms, synced_at_ms)
        .await
        .map_err(map_storage_error)?;

    encode_result(&result)
}

/// Loads persisted global/project default Agent selection and quota-exhaustion fallback config.
pub(crate) fn load_agent_defaults(
    inner: &DesktopRpcInner,
) -> Result<AgentDefaultsConfig, RpcError> {
    let outcome = inner.deps.settings_store.load().map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to load settings.json: {err}"),
        )
    })?;
    outcome
        .document
        .get_typed::<AgentDefaultsConfig>(KEY_AGENT_DEFAULTS)
        .map(|opt| opt.unwrap_or_default())
        .map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to decode agents.defaults: {err}"),
            )
        })
}

fn save_agent_defaults(
    inner: &DesktopRpcInner,
    defaults: &AgentDefaultsConfig,
) -> Result<(), RpcError> {
    let encoded = serde_json::to_value(defaults).map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to encode agents.defaults: {err}"),
        )
    })?;
    inner
        .deps
        .settings_store
        .update(|doc| {
            doc.set_raw(KEY_AGENT_DEFAULTS, encoded);
        })
        .map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to persist agents.defaults: {err}"),
            )
        })?;
    Ok(())
}

fn sanitize_model_selection(sel: AgentModelSelection) -> Result<AgentModelSelection, RpcError> {
    let instance_id = sel.instance_id.trim().to_owned();
    if instance_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "selection.instanceId must not be empty",
        ));
    }
    let model_id = sel
        .model_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    Ok(AgentModelSelection {
        instance_id,
        model_id,
    })
}

/// `agent.defaultsGet` — returns persisted global/project default Agent & fallback config.
pub(crate) fn agent_defaults_get(inner: &DesktopRpcInner) -> RpcResult {
    let defaults = load_agent_defaults(inner)?;
    encode_result(&AgentDefaultsGetResult { defaults })
}

/// `agent.defaultsSet` — updates global default selection, fallback selection, and/or per-project
/// override, persists to `settings.json`, and broadcasts `capabilities.changed(agents)`.
pub(crate) async fn agent_defaults_set(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AgentDefaultsSetParams = decode_required_params(params)?;
    let mut changed_project = parsed.project_id.clone();
    if let Some(patch) = &parsed.project_availability {
        if parsed.project_id.is_some() || parsed.project_selection.is_some() {
            return Err(catalog::invalid("项目开关与默认模型需分别设置"));
        }
        if patch.project_id.0.trim().is_empty() || patch.instance_id.trim().is_empty() {
            return Err(catalog::invalid("请选择项目和实例"));
        }
        let project = inner
            .deps
            .storage
            .get_project(patch.project_id.clone())
            .await
            .map_err(map_storage_error)?
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "未找到项目"))?;
        if inner
            .deps
            .storage
            .is_project_bot_home(&project.id)
            .await
            .map_err(map_storage_error)?
            == Some(true)
        {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "不能单独配置 Bot 内部目录",
            ));
        }
        changed_project = Some(project.id);
    }
    let defaults = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut defaults = load_agent_defaults(inner)?;
        if let Some(patch) = parsed.project_availability {
            let visible = visible_agent_records(load_stored_instances(inner)?);
            if patch.enabled.is_some()
                && !visible.iter().any(|(item, _)| {
                    item.instance_id == patch.instance_id
                        && catalog::known_definition(item)
                        && inner.deps.scheduler.registry().contains(&item.agent_id)
                })
            {
                return Err(RpcError::new(
                    ErrorCode::AgentUnavailable,
                    "当前主机没有此 Agent 实例",
                ));
            }
            defaults.set_instance_enabled(&patch.project_id.0, &patch.instance_id, patch.enabled);
        }
        if let Some(next_default) = parsed.default_selection {
            defaults.default_selection = match next_default {
                Some(sel) => Some(sanitize_model_selection(sel)?),
                None => None,
            };
        }
        if let Some(next_fallback) = parsed.fallback_selection {
            defaults.fallback_selection = match next_fallback {
                Some(sel) => Some(sanitize_model_selection(sel)?),
                None => None,
            };
        }
        if let Some(ref project_id) = parsed.project_id {
            let pid = project_id.0.trim();
            if pid.is_empty() {
                return Err(RpcError::new(
                    ErrorCode::InvalidParams,
                    "projectId must not be empty",
                ));
            }
            match parsed.project_selection {
                Some(sel) => {
                    defaults
                        .project_overrides
                        .insert(pid.to_owned(), sanitize_model_selection(sel)?);
                }
                None => {
                    defaults.project_overrides.remove(pid);
                }
            }
        }
        save_agent_defaults(inner, &defaults)?;
        defaults
    };

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: changed_project,
    });

    encode_result(&AgentDefaultsSetResult { defaults })
}

/// Loads merged subagent role presets (built-in + custom) from `settings.json`.
pub(crate) fn load_subagent_profiles(
    inner: &DesktopRpcInner,
) -> Result<Vec<pigcode_protocol::SubagentProfile>, RpcError> {
    let loaded = inner
        .deps
        .settings_store
        .load()
        .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
    loaded
        .document
        .subagent_profiles()
        .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))
}

/// `subagent.list` — lists all built-in and custom subagent role presets.
pub(crate) fn subagent_list(inner: &DesktopRpcInner) -> RpcResult {
    let profiles = load_subagent_profiles(inner)?;
    encode_result(&pigcode_protocol::methods::SubagentListResult { profiles })
}

/// `subagent.upsert` — creates or updates a custom or built-in subagent role preset.
pub(crate) fn subagent_upsert(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: pigcode_protocol::methods::SubagentUpsertParams = decode_required_params(params)?;
    let mut profile = parsed.profile;
    profile.name = profile.name.trim().to_owned();
    profile.description = profile.description.trim().to_owned();
    profile.system_prompt = profile.system_prompt.trim().to_owned();
    if profile.name.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "子代理名称不能为空",
        ));
    }
    let slug = sanitize_subagent_profile_id(&profile.id, &profile.name);
    profile.id = slug;
    profile.isolation = match profile.isolation.trim().to_ascii_lowercase().as_str() {
        "worktree" => "worktree".to_owned(),
        _ => "shared".to_owned(),
    };
    profile.target_agent_id = profile
        .target_agent_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    profile.target_instance_id = profile
        .target_instance_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    profile.target_model_id = profile
        .target_model_id
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    profile.permission_mode = profile
        .permission_mode
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| {
            matches!(
                s.as_str(),
                "approval-required" | "auto-accept-edits" | "auto" | "full-access" | "plan"
            )
        });
    if profile.permission_mode.as_deref() == Some("plan") {
        profile.read_only = true;
    } else if profile.read_only && profile.permission_mode.is_none() {
        profile.permission_mode = Some("plan".to_owned());
    }
    let mut dedup_tools = Vec::new();
    for tool in profile.allowed_tools {
        let trimmed = tool.trim();
        if !trimmed.is_empty()
            && !dedup_tools
                .iter()
                .any(|t: &String| t.eq_ignore_ascii_case(trimmed))
        {
            dedup_tools.push(trimmed.to_owned());
        }
    }
    profile.allowed_tools = dedup_tools;

    let (saved_profile, profiles) = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = inner
            .deps
            .settings_store
            .load()
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
        let builtins = crate::settings::builtin_subagent_profiles();
        let is_builtin = builtins
            .iter()
            .any(|b| b.id.eq_ignore_ascii_case(&profile.id));
        profile.builtin = is_builtin;

        let mut list = loaded
            .document
            .subagent_profiles()
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
        if let Some(existing) = list
            .iter_mut()
            .find(|p| p.id.eq_ignore_ascii_case(&profile.id))
        {
            *existing = profile.clone();
        } else {
            list.push(profile.clone());
        }
        let (merged, _) = inner
            .deps
            .settings_store
            .try_update(|doc| {
                doc.set_subagent_profiles(&list)?;
                doc.subagent_profiles()
            })
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
        (profile, merged)
    };

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&pigcode_protocol::methods::SubagentUpsertResult {
        profile: saved_profile,
        profiles,
    })
}

/// `subagent.delete` — removes a custom subagent profile (or resets a built-in override to default).
pub(crate) fn subagent_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: pigcode_protocol::methods::SubagentDeleteParams = decode_required_params(params)?;
    let target_id = parsed.id.trim().to_owned();
    if target_id.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "id must not be empty",
        ));
    }

    let (removed, profiles) = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let loaded = inner
            .deps
            .settings_store
            .load()
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
        let mut raw: Vec<pigcode_protocol::SubagentProfile> = loaded
            .document
            .get_typed(crate::settings::KEY_SUBAGENT_PROFILES)
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?
            .unwrap_or_default();
        let before = raw.len();
        raw.retain(|p| !p.id.eq_ignore_ascii_case(&target_id));
        let removed = raw.len() != before;
        let (merged, _) = inner
            .deps
            .settings_store
            .try_update(|doc| {
                doc.set_subagent_profiles(&raw)?;
                doc.subagent_profiles()
            })
            .map_err(|err| RpcError::new(ErrorCode::InternalError, err.to_string()))?;
        (removed, merged)
    };

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&pigcode_protocol::methods::SubagentDeleteResult { removed, profiles })
}

fn sanitize_subagent_profile_id(raw_id: &str, name: &str) -> String {
    let src = if raw_id.trim().is_empty() {
        name.trim()
    } else {
        raw_id.trim()
    };
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in src.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if (ch == '-' || ch == '_' || ch.is_whitespace()) && !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        format!(
            "subagent-{}",
            uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(8)
                .collect::<String>()
        )
    } else {
        trimmed
    }
}

/// Output of [`resolve_new_thread_selection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDraftSelection {
    pub instance_id: Option<String>,
    pub model_id: Option<String>,
    pub fallback_notice: Option<AgentFallbackNotice>,
}

/// Returns the first currently-exhausted (`used_percent >= 100.0` and unexpired) quota window on
/// `inst` that applies to `model_id`. For OpenCode instances, `go_*` windows only count as
/// exhausted when `model_id` targets an `opencode-go/` model (matching T3 Code Nightly).
pub(crate) fn exhausted_usage_window<'a>(
    inst: &'a AgentInstanceOption,
    model_id: Option<&str>,
    now_ms: i64,
) -> Option<&'a AgentUsageWindow> {
    let limits = inst.usage_limits.as_ref()?;
    let is_opencode = inst.preset_id.as_deref() == Some("opencode-acp")
        || inst.id.to_ascii_lowercase().contains("opencode");
    let is_opencode_go_model = model_id
        .map(str::trim)
        .is_some_and(|m| m.to_ascii_lowercase().starts_with("opencode-go/"));

    limits.windows.iter().find(|w| {
        if w.used_percent < 100.0 {
            return false;
        }
        if let Some(resets) = w.resets_at_ms
            && resets <= now_ms
        {
            return false;
        }
        !(is_opencode && w.id.starts_with("go_") && !is_opencode_go_model)
    })
}

/// Resolves the effective `(instance_id, model_id, fallback_notice)` for a new thread draft:
/// 1. Project override (`defaults.project_overrides[project_id]`) -> global `defaults.default_selection`
///    -> first selectable default slot or configured instance.
/// 2. If the primary instance has an exhausted quota window and `defaults.fallback_selection`
///    points to a distinct `enabled && available` non-exhausted instance, switches to it and emits
///    an [`AgentFallbackNotice`].
#[must_use]
pub(crate) fn resolve_new_thread_selection(
    instances: &[AgentInstanceOption],
    defaults: &AgentDefaultsConfig,
    project_id: Option<&str>,
    now_ms: i64,
) -> ResolvedDraftSelection {
    let project = project_id.and_then(|id| defaults.project_overrides.get(id.trim()));
    let primary_pair = [project, defaults.default_selection.as_ref()]
        .into_iter()
        .flatten()
        .find_map(|selection| {
            let instance = instances.iter().find(|instance| {
                instance.id == selection.instance_id && instance.is_selectable()
            })?;
            let model = selection
                .model_id
                .clone()
                .or_else(|| instance.default_model_id.clone());
            Some((instance, model))
        })
        .or_else(|| {
            DefaultAgentSlot::ALL
                .into_iter()
                .filter(|slot| slot.enabled_by_default)
                .find_map(|slot| {
                    instances
                        .iter()
                        .find(|instance| instance.id == slot.id && instance.is_selectable())
                })
                .or_else(|| instances.iter().find(|instance| instance.is_selectable()))
                .map(|instance| (instance, instance.default_model_id.clone()))
        });

    let Some((primary, primary_model)) = primary_pair else {
        return ResolvedDraftSelection {
            instance_id: None,
            model_id: None,
            fallback_notice: None,
        };
    };

    if let Some(exhausted_win) = exhausted_usage_window(primary, primary_model.as_deref(), now_ms)
        && let Some(fb_sel) = defaults.fallback_selection.as_ref()
        && let Some(fb_inst) = instances.iter().find(|inst| {
            inst.id == fb_sel.instance_id && inst.id != primary.id && inst.is_selectable()
        })
    {
        let fb_model = fb_sel
            .model_id
            .clone()
            .or_else(|| fb_inst.default_model_id.clone());
        if exhausted_usage_window(fb_inst, fb_model.as_deref(), now_ms).is_none() {
            return ResolvedDraftSelection {
                instance_id: Some(fb_inst.id.clone()),
                model_id: fb_model,
                fallback_notice: Some(AgentFallbackNotice {
                    from_instance_id: primary.id.clone(),
                    from_display_name: primary.display_name.clone(),
                    to_instance_id: fb_inst.id.clone(),
                    to_display_name: fb_inst.display_name.clone(),
                    window_label: exhausted_win.label.clone(),
                }),
            };
        }
    }

    ResolvedDraftSelection {
        instance_id: Some(primary.id.clone()),
        model_id: primary_model,
        fallback_notice: None,
    }
}

/// `agent.probe` — executes a live probe against BOTH Claude Code and ACP instances (either saved
/// `instanceId` or unsaved `draftConfig`) carrying effective Account Pool & instance env (RFC 06 §3.3).
pub(crate) async fn agent_probe(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentProbeParams = decode_required_params(params)?;
    let requested_instance_id = parsed
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let is_draft_probe = parsed.draft_config.is_some();
    let (target_agent_id, launch_cfg) = if let Some(draft_val) = parsed.draft_config {
        if requested_instance_id
            .as_deref()
            .and_then(DefaultAgentSlot::find)
            .is_some()
        {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "默认实例跟随主机 CLI",
            ));
        }
        let Some(draft_map) = draft_val.as_object() else {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "agent.probe `draftConfig` must be a JSON object",
            ));
        };

        let existing_record = if let Some(ref inst_id) = requested_instance_id {
            let stored = {
                let _lock = inner
                    .agent_config_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                load_stored_instances(inner)?
            };
            stored
                .into_iter()
                .find(|item| item.instance_id == *inst_id)
                .or_else(|| {
                    find_acp_preset(inst_id)
                        .filter(|p| p.id == *inst_id)
                        .map(|p| stored_record_from_preset(&p))
                })
        } else {
            None
        };

        if let Some(record) = existing_record.as_ref() {
            catalog::require_known(record)?;
        }
        if existing_record.as_ref().is_some_and(catalog::managed_codex) {
            return Err(catalog::invalid("请直接探测托管 Codex，不能覆盖其启动参数"));
        }
        let target_agent = parsed
            .agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| existing_record.as_ref().map(|r| r.agent_id.clone()))
            .or_else(|| {
                requested_instance_id
                    .as_deref()
                    .and_then(DefaultAgentSlot::find)
                    .map(|slot| slot.agent_id.to_owned())
            })
            .unwrap_or_else(|| ACP_ADAPTER_ID.to_owned());

        if !inner.deps.scheduler.registry().contains(&target_agent) {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                "当前主机不支持此执行器",
            ));
        }
        let parsed_patch = parse_agent_config_patch(draft_map)?;
        let requested_preset = if target_agent == ACP_ADAPTER_ID {
            extract_preset_id(&Value::Object(parsed_patch.extra_patch.clone()))
                .and_then(|pid| find_acp_preset(&pid))
        } else {
            None
        };
        let existing_record = existing_record.or_else(|| {
            requested_preset.as_ref().map(|preset| {
                let mut seeded = stored_record_from_preset(preset);
                if let Some(ref inst_id) = requested_instance_id {
                    seeded.instance_id = inst_id.clone();
                }
                seeded
            })
        });

        let mut merged_extra = existing_record
            .as_ref()
            .and_then(|r| r.extra.as_object())
            .cloned()
            .unwrap_or_default();
        for (k, v) in parsed_patch.extra_patch {
            if v.is_null() {
                merged_extra.remove(&k);
            } else {
                merged_extra.insert(k, v);
            }
        }
        // Normalize `presetId` to the canonical built-in preset ID when referenced by alias.
        if let Some(ref preset) = requested_preset {
            merged_extra.insert("presetId".to_owned(), Value::String(preset.id.clone()));
            merged_extra.remove("preset");
        }

        let binary_path = parsed_patch
            .binary_path
            .apply(existing_record.as_ref().and_then(|r| r.binary_path.clone()));
        if parsed_patch.command_updated {
            match &binary_path {
                Some(p) => {
                    merged_extra.insert(
                        "command".to_owned(),
                        Value::String(p.to_string_lossy().into_owned()),
                    );
                }
                None => {
                    merged_extra.remove("command");
                }
            }
        }
        let launch_args = match parsed_patch.launch_args {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.launch_args.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => Vec::new(),
            FieldPatch::Set(args) => args,
        };
        if parsed_patch.args_updated || !launch_args.is_empty() {
            merged_extra.remove("args");
        }
        let config_dir = parsed_patch
            .config_dir
            .apply(existing_record.as_ref().and_then(|r| r.config_dir.clone()));
        let shadow_home = parsed_patch
            .shadow_home
            .apply(existing_record.as_ref().and_then(|r| r.shadow_home.clone()));
        let gcp_project = parsed_patch
            .gcp_project
            .apply(existing_record.as_ref().and_then(|r| r.gcp_project.clone()));
        let gcp_location = parsed_patch.gcp_location.apply(
            existing_record
                .as_ref()
                .and_then(|r| r.gcp_location.clone()),
        );

        let extra_value = Value::Object(merged_extra);

        let instance_plain_env = match parsed_patch.env {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.env.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => BTreeMap::new(),
            FieldPatch::Set(map) => map,
        };

        // Preserve existing sealed `secretEnv` unless overridden or cleared in `draftConfig.secretEnv`.
        let existing_secret_env = match existing_record
            .as_ref()
            .and_then(|item| item.secret_env_slot_id.as_deref())
        {
            Some(slot_id) => inner
                .deps
                .capability_secret_store
                .unseal_map(slot_id)
                .unwrap_or_default(),
            None => BTreeMap::new(),
        };
        let effective_secret_env = match parsed_patch.secret_env_update {
            SecretEnvUpdate::Preserve => existing_secret_env,
            SecretEnvUpdate::Clear => BTreeMap::new(),
            SecretEnvUpdate::Patch(patch) => {
                let mut merged = existing_secret_env;
                for (k, maybe_v) in patch {
                    match maybe_v {
                        Some(v) => {
                            merged.insert(k, v);
                        }
                        None => {
                            merged.remove(&k);
                        }
                    }
                }
                merged
            }
        };

        let api_key = match parsed_patch.api_key_update {
            ApiKeyUpdate::Set(k) => Some(k),
            ApiKeyUpdate::Clear => None,
            ApiKeyUpdate::Preserve => match existing_record
                .as_ref()
                .and_then(|r| r.secret_slot_id.as_deref())
            {
                Some(slot) => inner
                    .deps
                    .secret_store
                    .unseal_slot_str(slot)
                    .ok()
                    .flatten()
                    .map(|s| (*s).clone()),
                None => None,
            },
        };

        let resolved_auth = inner
            .deps
            .instance_auth
            .resolve_instance_launch(&InstanceLaunchAuthInput {
                agent_id: &target_agent,
                instance_id: requested_instance_id.as_deref().unwrap_or(&target_agent),
                binary_path: binary_path.as_deref(),
                launch_args: &launch_args,
                config_dir: config_dir.as_deref(),
                shadow_home: shadow_home.as_deref(),
                gcp_project: gcp_project.as_deref(),
                gcp_location: gcp_location.as_deref(),
                plain_env: &instance_plain_env,
                secret_env: &effective_secret_env,
                legacy_api_key: api_key.as_deref(),
                extra: &extra_value,
            })
            .map_err(super::capabilities::map_instance_auth_error)?;

        let cfg = AgentLaunchConfig {
            instance_id: requested_instance_id.clone(),
            binary_path,
            launch_args: resolved_auth.launch_args,
            env: resolved_auth.env,
            env_remove: resolved_auth.env_remove,
            api_key: if resolved_auth.suppress_legacy_api_key {
                None
            } else {
                api_key
            },
            effective_path: inner.deps.effective_path.clone(),
            profile_dir: Some(inner.deps.profile_dir.clone()),
            account_fingerprint: Some(resolved_auth.auth_fingerprint),
            extra: extra_value,
            ..AgentLaunchConfig::default()
        };
        (target_agent, cfg)
    } else if let Some(ref inst_id) = requested_instance_id {
        let resolved = resolve_agent_instance(inner, inst_id)?;
        (resolved.agent_id, resolved.launch_config)
    } else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "agent.probe requires either `instanceId` or `draftConfig`",
        ));
    };

    let probes = &inner.deps.scheduler.registry().probes;
    let ticket = requested_instance_id
        .as_deref()
        .filter(|_| !is_draft_probe)
        .map(|id| probes.start(id));
    let mut snapshot = Vec::new();
    let probe = if target_agent_id == CLAUDE_ADAPTER_ID {
        probe_claude_instance(inner, &launch_cfg).await
    } else if target_agent_id == CODEX_ADAPTER_ID {
        let codex_adapter = inner.deps.scheduler.registry().get(CODEX_ADAPTER_ID);
        if !is_draft_probe && let Some(ref adapter) = codex_adapter {
            adapter.invalidate_model_cache(Some(&launch_cfg));
        }
        let res = probe_codex_instance(&launch_cfg).await;
        if !is_draft_probe
            && res.ok
            && requested_instance_id.is_some()
            && let Some(ref adapter) = codex_adapter
            && let Err(err) = adapter.list_models(&launch_cfg).await
        {
            warn!(
                instance_id = ?requested_instance_id,
                error = %err,
                "Codex model discovery refresh after agent.probe failed"
            );
        }
        res
    } else if target_agent_id != ACP_ADAPTER_ID {
        let adapter = inner
            .deps
            .scheduler
            .registry()
            .get(&target_agent_id)
            .ok_or_else(|| RpcError::new(ErrorCode::AgentUnavailable, "当前主机不支持此执行器"))?;
        let started = Instant::now();
        if !is_draft_probe {
            adapter.invalidate_model_cache(Some(&launch_cfg));
        }
        let detection = adapter
            .detect(&launch_cfg)
            .await
            .unwrap_or_else(|err| AgentDetection {
                available: false,
                reason: Some(err.to_string()),
                ..Default::default()
            });
        let error = if detection.available {
            match adapter.list_models(&launch_cfg).await {
                Ok(models) => {
                    snapshot = models;
                    None
                }
                Err(e) => Some(e.to_string()),
            }
        } else {
            detection.reason.or_else(|| Some("此实例当前不可用".into()))
        };
        AcpProbeResult {
            ok: error.is_none(),
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            protocol_version: None,
            agent_name: Some(adapter.display_name().to_owned()),
            agent_version: detection.version,
            capabilities: AcpProbeCapabilities {
                resume_session: adapter.features().session_resume,
                mcp_http: adapter.features().mcp_http,
                image_prompt: adapter.handles_images(),
                ..Default::default()
            },
            auth_methods: Vec::new(),
            error,
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        }
    } else {
        let acp_adapter = inner.deps.scheduler.registry().get(ACP_ADAPTER_ID);
        if !is_draft_probe && let Some(ref adapter) = acp_adapter {
            adapter.invalidate_model_cache(Some(&launch_cfg));
        }
        let res = probe_acp_launch(&launch_cfg, None, None).await;
        if !is_draft_probe
            && res.ok
            && let Some(ref adapter) = acp_adapter
        {
            match adapter.list_models(&launch_cfg).await {
                Ok(models) => snapshot = models,
                Err(err) => warn!(instance_id=?requested_instance_id,error=%err,
                    "ACP model discovery refresh after agent.probe failed"),
            }
        }
        res
    };

    if let Some(ticket) = ticket {
        if !probes.finish(&ticket, &launch_cfg, probe.agent_version.clone(), snapshot) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "实例配置已变化，已忽略较早的探测结果",
            ));
        }
        if probe.ok {
            inner.emit_host_event(HostEvent::CapabilitiesChanged {
                kind: CapabilityChangeKind::Agents,
                project_id: None,
            });
        }
    }

    encode_result(&AgentProbeResult {
        instance_id: requested_instance_id,
        probe,
    })
}

async fn probe_claude_instance(
    inner: &DesktopRpcInner,
    launch_cfg: &AgentLaunchConfig,
) -> AcpProbeResult {
    let started = Instant::now();
    let det = detect_claude(launch_cfg, Duration::from_secs(5)).await;
    if !det.available {
        return AcpProbeResult {
            ok: false,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            protocol_version: None,
            agent_name: Some("Claude Code".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities::default(),
            auth_methods: Vec::new(),
            error: det
                .reason
                .or_else(|| Some("Claude Code CLI unavailable".to_owned())),
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        };
    }

    let init_res = probe_claude_initialize(
        launch_cfg,
        Duration::from_secs(8),
        Some(&inner.deps.process_tree),
    )
    .await;

    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match init_res {
        Ok(_) => AcpProbeResult {
            ok: true,
            latency_ms,
            protocol_version: Some("claude-stream-json".to_owned()),
            agent_name: Some("Claude Code".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities {
                load_session: true,
                resume_session: true,
                mcp_http: true,
                mcp_sse: true,
                image_prompt: true,
            },
            auth_methods: Vec::new(),
            error: None,
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        },
        Err(err) => AcpProbeResult {
            ok: false,
            latency_ms,
            protocol_version: None,
            agent_name: Some("Claude Code".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities::default(),
            auth_methods: Vec::new(),
            error: Some(err.to_string()),
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        },
    }
}

async fn probe_codex_instance(launch_cfg: &AgentLaunchConfig) -> AcpProbeResult {
    let started = Instant::now();
    let cache = CodexProbeCache::new();
    let det = detect_codex(
        launch_cfg,
        &cache,
        DEFAULT_CODEX_DETECT_TIMEOUT,
        DEFAULT_CODEX_PROBE_TIMEOUT,
    )
    .await;
    if !det.available {
        return AcpProbeResult {
            ok: false,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            protocol_version: None,
            agent_name: Some("Codex".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities::default(),
            auth_methods: Vec::new(),
            error: det
                .reason
                .or_else(|| Some("Codex CLI unavailable".to_owned())),
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        };
    }

    let Some(binary) = det.binary_path.as_deref() else {
        return AcpProbeResult {
            ok: false,
            latency_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            protocol_version: None,
            agent_name: Some("Codex".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities::default(),
            auth_methods: Vec::new(),
            error: Some("Codex binary path unresolved".to_owned()),
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        };
    };

    let probe_res = probe_codex_app_server(binary, launch_cfg, DEFAULT_CODEX_PROBE_TIMEOUT).await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    match probe_res {
        Ok(_) => AcpProbeResult {
            ok: true,
            latency_ms,
            protocol_version: Some("codex-app-server-v2".to_owned()),
            agent_name: Some("Codex".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities {
                load_session: true,
                resume_session: true,
                mcp_http: true,
                mcp_sse: true,
                image_prompt: true,
            },
            auth_methods: Vec::new(),
            error: None,
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        },
        Err(err) => AcpProbeResult {
            ok: false,
            latency_ms,
            protocol_version: None,
            agent_name: Some("Codex".to_owned()),
            agent_version: det.version,
            capabilities: AcpProbeCapabilities::default(),
            auth_methods: Vec::new(),
            error: Some(err.to_string()),
            stderr_tail: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        },
    }
}

/// Returns installed ACP Registry metadata from `settings.json["agents.instances"]`.
pub(crate) fn load_installed_registry_infos(
    inner: &DesktopRpcInner,
) -> Result<Vec<InstalledRegistryInfo>, RpcError> {
    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };
    Ok(stored
        .iter()
        .filter_map(|rec| extract_installed_registry_info(&rec.instance_id, &rec.extra))
        .collect())
}

/// Persists (or upgrades in place) a managed `acp` instance created from an official ACP Registry
/// installation, returning the saved record and its resolved [`AgentLaunchConfig`].
pub(crate) async fn upsert_registry_installed_instance(
    inner: &DesktopRpcInner,
    mut prepared: crate::capabilities::acp_registry::PreparedRegistryAgent,
    requested_instance_id: Option<String>,
    requested_display_name: Option<String>,
) -> Result<(StoredAgentInstanceConfig, AgentLaunchConfig), RpcError> {
    let refs = references::References::load(inner).await?;
    let installed = &prepared.agent;
    let _lock = inner
        .agent_config_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut instances = load_stored_instances(inner)?;

    let existing_by_registry = instances.iter().find(|item| {
        extract_installed_registry_info(&item.instance_id, &item.extra)
            .is_some_and(|info| info.registry_id == installed.registry_id)
    });

    let instance_id = if let Some(raw_id) = requested_instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !is_valid_instance_id(raw_id) {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "instanceId must be 1..=128 ASCII alphanumeric, '-', or '_' characters",
            ));
        }
        raw_id.to_owned()
    } else if let Some(existing) = existing_by_registry {
        existing.instance_id.clone()
    } else {
        let slug: String = installed
            .registry_id
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                    ch
                } else {
                    '-'
                }
            })
            .collect();
        let base = format!("acp-{slug}");
        if instances.iter().any(|item| item.instance_id == base) {
            format!("{base}-{}", &Uuid::new_v4().simple().to_string()[..6])
        } else {
            base
        }
    };

    if DefaultAgentSlot::find(&instance_id).is_some() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "内置默认实例使用主机 CLI，ACP 目录需要独立实例 ID",
        ));
    }

    let existing = instances
        .iter()
        .find(|item| item.instance_id == instance_id)
        .cloned();

    if let Some(previous) = existing.as_ref() {
        catalog::require_known(previous)?;
        lifecycle::ensure_idle(inner, &previous.instance_id)?;
    } else {
        refs.with_settings(inner)?.guard_new_id(&instance_id)?;
        if instances
            .iter()
            .any(|r| r.instance_id.eq_ignore_ascii_case(&instance_id))
        {
            return Err(RpcError::new(ErrorCode::Conflict, "实例 ID 大小写冲突"));
        }
    }
    if existing.as_ref().is_some_and(|record| {
        extract_installed_registry_info(&record.instance_id, &record.extra)
            .is_none_or(|info| info.registry_id != installed.registry_id)
    }) {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "目录安装不能覆盖其他实例",
        ));
    }

    let display_name = requested_display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| existing.as_ref().and_then(|e| e.display_name.clone()))
        .or_else(|| Some(installed.name.clone()));

    let mut extra_map = existing
        .as_ref()
        .and_then(|e| e.extra.as_object())
        .cloned()
        .unwrap_or_default();
    for (k, v) in installed.to_extra_metadata() {
        extra_map.insert(k, v);
    }

    let mut env = existing.as_ref().map(|e| e.env.clone()).unwrap_or_default();
    for (k, v) in &installed.env {
        env.insert(k.clone(), v.clone());
    }
    let mut staged = write::StagedSecrets::new(inner);
    let (secret_env_slot_id, secret_env_keys) = staged.environment(
        existing.as_ref(),
        SecretEnvUpdate::Preserve,
        &mut env,
        &mut extra_map,
    )?;

    let record = StoredAgentInstanceConfig {
        instance_id: instance_id.clone(),
        agent_id: ACP_ADAPTER_ID.to_owned(),
        display_name,
        enabled: existing.as_ref().is_none_or(|e| e.enabled),
        accent_color: existing.as_ref().and_then(|e| e.accent_color.clone()),
        binary_path: Some(installed.command.clone()),
        config_dir: existing.as_ref().and_then(|e| e.config_dir.clone()),
        shadow_home: existing.as_ref().and_then(|e| e.shadow_home.clone()),
        gcp_project: existing.as_ref().and_then(|e| e.gcp_project.clone()),
        gcp_location: existing.as_ref().and_then(|e| e.gcp_location.clone()),
        launch_args: installed.args.clone(),
        env,
        default_model_id: existing.as_ref().and_then(|e| e.default_model_id.clone()),
        custom_models: existing
            .as_ref()
            .map(|e| e.custom_models.clone())
            .unwrap_or_default(),
        hidden_models: existing
            .as_ref()
            .map(|e| e.hidden_models.clone())
            .unwrap_or_default(),
        secret_slot_id: existing.as_ref().and_then(|e| e.secret_slot_id.clone()),
        secret_env_slot_id,
        secret_env_keys,
        extra: Value::Object(extra_map),
        extensions: existing
            .as_ref()
            .map(|r| r.extensions.clone())
            .unwrap_or_default(),
    };

    if let Some(slot) = instances.iter_mut().find(|i| i.instance_id == instance_id) {
        *slot = record.clone();
    } else {
        instances.push(record.clone());
    }
    instances.sort_by(|a, b| {
        a.agent_id
            .cmp(&b.agent_id)
            .then_with(|| a.instance_id.cmp(&b.instance_id))
    });

    // A legacy install and a version update must preserve the old directory
    // on any validation or persistence error, just like the two-step wizard.
    let launch_cfg = prepared
        .publish(|_| -> Result<_, RpcError> {
            let (launch_cfg, _) = build_launch_config_with_auth(inner, &record)?;
            inner
                .deps
                .settings_store
                .try_update(|doc| doc.set_typed(KEY_AGENT_INSTANCES, &instances))
                .map_err(|err| {
                    RpcError::new(
                        ErrorCode::InternalError,
                        format!("failed to persist installed ACP registry instance: {err}"),
                    )
                })?;
            Ok(launch_cfg)
        })
        .map_err(super::capabilities::map_acp_registry_error)??;
    staged.committed(existing.as_ref(), &instances);
    lifecycle::invalidate_models(inner, &record.instance_id);
    Ok((record, launch_cfg))
}

/// Lists configured instances and the default slots enabled on a new Host.
pub(crate) async fn collect_agent_instances(
    inner: &DesktopRpcInner,
) -> Result<Vec<AgentInstanceOption>, RpcError> {
    collect_for_project(inner, None).await
}

pub(crate) async fn collect_for_project(
    inner: &DesktopRpcInner,
    project: Option<(&AgentDefaultsConfig, &str)>,
) -> Result<Vec<AgentInstanceOption>, RpcError> {
    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };

    let registry = inner.deps.scheduler.registry();
    let mut configured_agents = HashSet::new();
    let mut results = Vec::new();
    let mut pending_probes: Vec<Pin<Box<dyn Future<Output = AgentInstanceOption> + Send + '_>>> =
        Vec::new();

    for (mut entry, customized) in visible_agent_records(stored) {
        if let Some((defaults, project_id)) = project {
            entry.enabled =
                defaults.instance_enabled(Some(project_id), &entry.instance_id, entry.enabled);
        }
        configured_agents.insert(entry.agent_id.clone());
        let Some(adapter) = registry
            .get(&entry.agent_id)
            .filter(|_| catalog::known_definition(&entry))
        else {
            if customized {
                results.push(AgentInstanceOption {
                    driver_kind: entry
                        .extra
                        .get("driverKind")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    origin: Some(if catalog::is_default(&entry) {
                        AgentInstanceOrigin::BuiltinDefault
                    } else {
                        AgentInstanceOrigin::Custom
                    }),
                    id: entry.instance_id,
                    agent_id: entry.agent_id.clone(),
                    display_name: entry.display_name.unwrap_or(entry.agent_id),
                    enabled: entry.enabled,
                    available: false,
                    customized: true,
                    accent_color: entry.accent_color,
                    status_message: Some("此主机缺少对应驱动，已保留原配置".into()),
                    ..Default::default()
                });
            }
            continue;
        };
        let (launch_cfg, resolved_auth) = match build_launch_config_with_auth(inner, &entry) {
            Ok(pair) => pair,
            Err(err) => {
                warn!(
                    instance_id = %entry.instance_id,
                    error = %err.message,
                    "failed to load agent launch config; reporting instance unavailable"
                );
                let mut option = build_instance_option(
                    adapter.as_ref(),
                    entry.instance_id.clone(),
                    entry.display_name.clone(),
                    &AgentDetection {
                        available: false,
                        reason: Some(err.message),
                        ..AgentDetection::default()
                    },
                    Vec::new(),
                    entry.default_model_id.clone(),
                );
                enrich_option_from_stored(&mut option, &entry, None, None);
                option.customized = customized;
                results.push(option);
                continue;
            }
        };
        pending_probes.push(Box::pin(async move {
            let mut option = build_probed_stored_option_inner(
                inner,
                adapter.as_ref(),
                &entry,
                &launch_cfg,
                Some(resolved_auth),
            )
            .await;
            option.customized = customized;
            option
        }));
    }

    // Other registered adapters can provide an instance directly.
    for adapter in registry.list() {
        if catalog::adapter_requires_instance(adapter.id())
            || configured_agents.contains(adapter.id())
        {
            continue;
        }
        let launch = default_launch_config(inner, adapter.id());
        pending_probes.push(Box::pin(async move {
            let (option, _) = probe_adapter_option_with_detection(
                inner,
                adapter.as_ref(),
                adapter.id().to_owned(),
                None,
                None,
                &launch,
            )
            .await;
            option
        }));
    }

    results.extend(join_all(pending_probes).await);

    // Attach synchronous local install-method + cached upstream version info & cached usage limits
    // (NEVER blocks on network or CLI usage probes!).
    for opt in &mut results {
        if opt.customized && opt.config_summary.is_none() {
            continue;
        }
        attach_cached_version_info(inner, opt);
        attach_cached_usage_limits(inner, opt);
    }

    // Family-grouped deterministic ordering (RFC 07 §4.1):
    // Within each provider family, `BuiltinDefault` precedes custom siblings; across families,
    // families with at least one `enabled && available` instance come first (in canonical core
    // order), followed by unavailable default slots, then disabled-only instances.
    let mut family_has_ready: HashSet<u8> = HashSet::new();
    for opt in &results {
        if opt.enabled && opt.available {
            family_has_ready.insert(instance_family_rank(opt));
        }
    }
    results.sort_by(|a, b| {
        let fam_a = instance_family_rank(a);
        let fam_b = instance_family_rank(b);
        let ready_tier_a = if !a.enabled {
            2u8
        } else if family_has_ready.contains(&fam_a) {
            0u8
        } else {
            1u8
        };
        let ready_tier_b = if !b.enabled {
            2u8
        } else if family_has_ready.contains(&fam_b) {
            0u8
        } else {
            1u8
        };
        ready_tier_a
            .cmp(&ready_tier_b)
            .then_with(|| fam_a.cmp(&fam_b))
            .then_with(|| {
                let is_def_a = matches!(a.origin, Some(AgentInstanceOrigin::BuiltinDefault));
                let is_def_b = matches!(b.origin, Some(AgentInstanceOrigin::BuiltinDefault));
                is_def_b.cmp(&is_def_a)
            })
            .then_with(|| instance_sort_bucket(a).cmp(&instance_sort_bucket(b)))
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(results)
}

fn instance_family_rank(opt: &AgentInstanceOption) -> u8 {
    use pigcode_protocol::methods::AgentDriver;
    if let Some(kind) = opt.driver_kind.as_deref() {
        return AgentDriver::ALL
            .iter()
            .position(|d| d.kind == kind)
            .map_or(11, |n| n as u8);
    }
    // Compatibility for old presets. A name or a user-supplied id alone must
    // never reclassify a command as a particular native driver.
    let key = opt.preset_id.as_deref().unwrap_or(&opt.agent_id);
    match key {
        "codex" | "codex-acp" => 0,
        "claude" | "claude-agent-acp" | "claude-acp" => 1,
        "cursor" => 2,
        "opencode" | "opencode-acp" => 3,
        "antigravity" | "antigravity-acp" => 4,
        "muse" => 5,
        "pi" => 6,
        "fx" => 7,
        "kiro" | "kiro-acp" => 8,
        "goose-acp" => 9,
        _ => 10,
    }
}

fn instance_sort_bucket(opt: &AgentInstanceOption) -> u8 {
    if matches!(opt.origin, Some(AgentInstanceOrigin::BuiltinDefault))
        && opt.enabled
        && opt.available
    {
        0
    } else if !opt.enabled {
        3
    } else if opt.available {
        1
    } else {
        2
    }
}

/// Resolves a requested `instance_id` (stored profile, auto-discovered preset, or direct
/// registered native `agent_id`) into concrete adapter ID, `enabled` state, and [`AgentLaunchConfig`].
pub(crate) fn resolve_agent_instance(
    inner: &DesktopRpcInner,
    requested_id: &str,
) -> Result<ResolvedAgentInstance, RpcError> {
    resolve_for_project(inner, requested_id, None)
}

pub(crate) fn resolve_for_project(
    inner: &DesktopRpcInner,
    requested_id: &str,
    project_id: Option<&str>,
) -> Result<ResolvedAgentInstance, RpcError> {
    let trimmed = requested_id.trim();
    if trimmed.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }

    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };

    let registry = inner.deps.scheduler.registry();
    if let Some((mut entry, _)) = visible_agent_records(stored)
        .into_iter()
        .find(|(entry, _)| entry.instance_id == trimmed)
    {
        if project_id.is_some() {
            entry.enabled = load_agent_defaults(inner)?.instance_enabled(
                project_id,
                &entry.instance_id,
                entry.enabled,
            );
        }
        catalog::require_known(&entry)?;
        if !registry.contains(&entry.agent_id) {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                format!("agent adapter `{}` is not registered", entry.agent_id),
            ));
        }
        let (launch_config, _) = build_launch_config_with_auth(inner, &entry)?;
        if DefaultAgentSlot::find(trimmed).is_some_and(|slot| slot.preset_id.is_some())
            && launch_config.binary_path.is_none()
        {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                "所选主机没有安装此 Agent 的 CLI",
            ));
        }
        return Ok(ResolvedAgentInstance {
            agent_id: entry.agent_id,
            instance_id: entry.instance_id,
            enabled: entry.enabled,
            default_model_id: filter_default_model_placeholder(entry.default_model_id),
            launch_config,
        });
    }

    if !catalog::adapter_requires_instance(trimmed)
        && DefaultAgentSlot::find(trimmed).is_none()
        && registry.contains(trimmed)
    {
        let launch_config = default_launch_config(inner, trimmed);
        return Ok(ResolvedAgentInstance {
            agent_id: trimmed.to_owned(),
            instance_id: trimmed.to_owned(),
            enabled: true,
            default_model_id: None,
            launch_config,
        });
    }

    Err(RpcError::new(
        ErrorCode::AgentUnavailable,
        format!("agent instance `{trimmed}` is not configured or registered"),
    ))
}

/// Older clients could save credentials in either env map. Project only their
/// names, then promote the old values to a sealed slot on the next successful edit.
fn legacy_env_secrets(stored: &StoredAgentInstanceConfig) -> BTreeMap<String, String> {
    let extra = stored
        .extra
        .get("env")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some((name, value.as_str()?)));
    extra
        .chain(
            stored
                .env
                .iter()
                .map(|(name, value)| (name, value.as_str())),
        )
        .filter(|(name, _)| pigcode_protocol::credentials::is_agent_secret_env_key(name))
        .map(|(name, value)| (name.clone(), value.to_owned()))
        .collect()
}

/// Builds a Desktop-only sanitized [`AgentConfigSummary`] from a persisted
/// [`StoredAgentInstanceConfig`], falling back `binary_path`→`extra["command"]` and
/// `launch_args`→`extra["args"]` while NEVER returning plaintext secret values.
pub(crate) fn build_agent_config_summary(
    stored: &StoredAgentInstanceConfig,
    resolved_binary_path: Option<String>,
) -> AgentConfigSummary {
    let extra_obj = stored.extra.as_object();

    let command = stored
        .binary_path
        .as_ref()
        .map(|p| p.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            extra_obj
                .and_then(|obj| obj.get("command"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

    let args = if !stored.launch_args.is_empty() {
        stored.launch_args.clone()
    } else {
        extra_obj
            .and_then(|obj| obj.get("args"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };

    let mut env = if !stored.env.is_empty() {
        stored.env.clone()
    } else {
        extra_obj
            .and_then(|obj| obj.get("env"))
            .and_then(Value::as_object)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut secret_env_keys = stored.secret_env_keys.clone();
    secret_env_keys.extend(legacy_env_secrets(stored).into_keys());
    for key in &secret_env_keys {
        env.remove(key);
    }
    secret_env_keys.sort();
    secret_env_keys.dedup();

    let auth_method_id = extra_obj
        .and_then(|obj| obj.get("authMethodId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let live_only = extra_obj
        .and_then(|obj| obj.get("liveOnly"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let config_dir = stored
        .config_dir
        .as_ref()
        .map(|p| p.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty());

    let shadow_home = stored
        .shadow_home
        .as_ref()
        .map(|p| p.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty());

    let gcp_project = stored
        .gcp_project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let gcp_location = stored
        .gcp_location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let has_api_key = stored
        .secret_slot_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    AgentConfigSummary {
        auto_compact_window: stored
            .extra
            .get("autoCompactWindow")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok()),
        idle_compaction: stored
            .extra
            .get("idleCompaction")
            .and_then(|v| serde_json::from_value(v.clone()).ok()),
        setup_mode: stored
            .extra
            .get("setupMode")
            .and_then(Value::as_str)
            .map(str::to_owned),
        server_url: stored
            .extra
            .get("serverUrl")
            .and_then(Value::as_str)
            .filter(|value| {
                stored.agent_id == "opencode"
                    && crate::agents::opencode::validate_url(value).is_ok()
            })
            .map(str::to_owned),
        command,
        args,
        env,
        secret_env_keys,
        auth_method_id,
        live_only,
        config_dir,
        shadow_home,
        gcp_project,
        gcp_location,
        has_api_key,
        resolved_binary_path,
    }
}

pub(crate) async fn build_probed_stored_option(
    inner: &DesktopRpcInner,
    adapter: &dyn AgentAdapter,
    stored: &StoredAgentInstanceConfig,
    launch_cfg: &AgentLaunchConfig,
) -> AgentInstanceOption {
    let resolved_auth = build_launch_config_with_auth(inner, stored)
        .ok()
        .map(|(_, auth)| auth);
    build_probed_stored_option_inner(inner, adapter, stored, launch_cfg, resolved_auth).await
}

async fn build_probed_stored_option_inner(
    inner: &DesktopRpcInner,
    adapter: &dyn AgentAdapter,
    stored: &StoredAgentInstanceConfig,
    launch_cfg: &AgentLaunchConfig,
    resolved_auth: Option<ResolvedInstanceLaunchAuth>,
) -> AgentInstanceOption {
    let missing_default_cli = DefaultAgentSlot::find(&stored.instance_id)
        .is_some_and(|slot| slot.preset_id.is_some() && launch_cfg.binary_path.is_none());
    let skip_ambient_probe = inner.deps.disable_ambient_cli_discovery
        && stored.binary_path.is_none()
        && matches!(
            stored.agent_id.as_str(),
            CLAUDE_ADAPTER_ID | CODEX_ADAPTER_ID | ACP_ADAPTER_ID
        );
    let needs_install = catalog::managed_codex(stored)
        && launch_cfg.binary_path.as_ref().is_none_or(|p| !p.is_file());
    let (mut option, detection) =
        if !stored.enabled || needs_install || missing_default_cli || skip_ambient_probe {
            let detection = AgentDetection {
                available: false,
                reason: Some(
                    if needs_install && stored.enabled {
                        "登录时由主机准备 Codex"
                    } else if stored.enabled {
                        "未检测到本机 CLI，请安装后重新探测"
                    } else {
                        "已停用"
                    }
                    .to_owned(),
                ),
                ..AgentDetection::default()
            };
            let option = build_instance_option(
                adapter,
                stored.instance_id.clone(),
                stored.display_name.clone(),
                &detection,
                Vec::new(),
                stored.default_model_id.clone(),
            );
            (option, detection)
        } else {
            probe_adapter_option_with_detection(
                inner,
                adapter,
                stored.instance_id.clone(),
                stored.display_name.clone(),
                stored.default_model_id.clone(),
                launch_cfg,
            )
            .await
        };
    option.supported_permission_modes =
        adapter.instance_modes(launch_cfg, detection.version.as_deref());
    if matches!(
        stored.extra.get("driverKind").and_then(Value::as_str),
        Some("kiro" | "fx")
    ) {
        option.supports_plan_mode = false;
    }
    let is_isolated = stored.config_dir.is_some() || stored.shadow_home.is_some();
    let refined_inspection = resolved_auth.map(|auth| {
        inner.deps.instance_auth.refine_inspection_with_probe(
            auth.provider,
            auth.inspection,
            is_isolated,
            detection.auth.as_ref(),
            !option.models.is_empty(),
        )
    });
    enrich_option_from_stored(
        &mut option,
        stored,
        detection
            .binary_path
            .map(|p| p.to_string_lossy().into_owned()),
        refined_inspection.as_ref(),
    );
    attach_cached_version_info(inner, &mut option);
    attach_cached_usage_limits(inner, &mut option);
    option
}

fn enrich_option_from_stored(
    option: &mut AgentInstanceOption,
    stored: &StoredAgentInstanceConfig,
    resolved_binary_path: Option<String>,
    inspection: Option<&crate::capabilities::InstanceAuthInspection>,
) {
    option.driver_kind = catalog::explicit_driver(stored).map(|d| d.kind.to_owned());
    option.enabled = stored.enabled;
    option.accent_color = stored.accent_color.clone();
    option.custom_models = stored.custom_models.clone();
    option.hidden_models = stored.hidden_models.clone();

    let registry_info = extract_installed_registry_info(&stored.instance_id, &stored.extra);
    let preset_id = extract_preset_id(&stored.extra).or_else(|| {
        find_acp_preset(&stored.instance_id)
            .filter(|p| p.id == stored.instance_id)
            .map(|p| p.id)
    });

    let is_builtin = catalog::is_default(stored);
    option.customized = true;
    if let Some(info) = registry_info {
        option.origin = Some(AgentInstanceOrigin::Registry);
        option.registry_id = Some(info.registry_id);
        option.registry_version = Some(info.installed_version);
    } else if is_builtin {
        option.origin = Some(AgentInstanceOrigin::BuiltinDefault);
    } else {
        option.origin = Some(AgentInstanceOrigin::Custom);
    }
    option.preset_id = preset_id;

    // Merge user `custom_models` into `option.models` (deduping by ID).
    for custom_id in &stored.custom_models {
        if !option.models.iter().any(|m| m.id == *custom_id) {
            option.models.push(AgentModelOption {
                id: custom_id.clone(),
                display_name: custom_id.clone(),
                context_window: None,
                efforts: Vec::new(),
                default_effort: None,
            });
        }
    }

    // Recompute default_model_id filtering literal `"default"` placeholder.
    option.default_model_id = filter_default_model_placeholder(stored.default_model_id.clone())
        .or_else(|| filter_default_model_placeholder(option.default_model_id.clone()))
        .or_else(|| {
            option
                .models
                .iter()
                .find(|m| !m.id.eq_ignore_ascii_case("default"))
                .map(|m| m.id.clone())
        });

    if let Some(auth) = inspection {
        option.auth_state = Some(auth.auth_state);
        option.auth_summary = auth.auth_summary.clone();
        option.can_sign_in = auth.can_sign_in;
        option.can_sign_out = auth.can_sign_out;
    }

    if is_builtin && stored.config_dir.is_none() && stored.shadow_home.is_none() {
        option.can_sign_in = false;
        option.can_sign_out = false;
    }
    option.config_summary = Some(build_agent_config_summary(stored, resolved_binary_path));
}

async fn probe_adapter_option_with_detection(
    inner: &DesktopRpcInner,
    adapter: &dyn AgentAdapter,
    instance_id: String,
    display_name: Option<String>,
    default_model_id: Option<String>,
    launch_cfg: &AgentLaunchConfig,
) -> (AgentInstanceOption, AgentDetection) {
    let (detection, models) = inner
        .deps
        .scheduler
        .registry()
        .probes
        .read(adapter, launch_cfg)
        .await;
    let effective_default_model =
        filter_default_model_placeholder(default_model_id).or_else(|| {
            models
                .iter()
                .find(|m| !m.id.eq_ignore_ascii_case("default"))
                .map(|m| m.id.clone())
        });

    let option = build_instance_option(
        adapter,
        instance_id,
        display_name,
        &detection,
        models,
        effective_default_model,
    );
    (option, detection)
}

pub(crate) fn filter_default_model_placeholder(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
}

pub(crate) fn normalize_legacy_preset_display_name(record: &mut StoredAgentInstanceConfig) {
    let preset = extract_preset_id(&record.extra)
        .and_then(|pid| find_acp_preset(&pid))
        .or_else(|| find_acp_preset(&record.instance_id).filter(|p| p.id == record.instance_id));
    let Some(preset) = preset else {
        return;
    };
    let legacy = format!("{} (ACP)", preset.display_name);
    if let Some(ref mut name) = record.display_name
        && name.trim().eq_ignore_ascii_case(&legacy)
    {
        *name = preset.display_name.clone();
    }
    if let Some(extra_obj) = record.extra.as_object_mut()
        && let Some(Value::String(extra_name)) = extra_obj.get_mut("displayName")
        && extra_name.trim().eq_ignore_ascii_case(&legacy)
    {
        *extra_name = preset.display_name;
    }
}

fn load_stored_instances(
    inner: &DesktopRpcInner,
) -> Result<Vec<StoredAgentInstanceConfig>, RpcError> {
    let outcome = inner.deps.settings_store.load().map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to load settings.json: {err}"),
        )
    })?;
    let mut records = outcome
        .document
        .get_typed::<Vec<StoredAgentInstanceConfig>>(KEY_AGENT_INSTANCES)
        .map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to decode agents.instances: {err}"),
            )
        })?
        .unwrap_or_default();
    for record in &mut records {
        normalize_legacy_preset_display_name(record);
        if catalog::managed_codex(record) {
            record.binary_path = crate::agents::codex::managed::binary(&inner.deps.profile_dir);
        }
    }
    Ok(records)
}

fn default_launch_config(inner: &DesktopRpcInner, instance_id: &str) -> AgentLaunchConfig {
    AgentLaunchConfig {
        instance_id: Some(instance_id.to_owned()),
        binary_path: None,
        launch_args: Vec::new(),
        env: BTreeMap::new(),
        env_remove: Vec::new(),
        api_key: None,
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        account_fingerprint: None,
        extra: Value::Object(Map::new()),
        ..AgentLaunchConfig::default()
    }
}

fn build_launch_config_with_auth(
    inner: &DesktopRpcInner,
    stored: &StoredAgentInstanceConfig,
) -> Result<(AgentLaunchConfig, ResolvedInstanceLaunchAuth), RpcError> {
    let binary_path = stored.binary_path.clone().or_else(|| {
        (!inner.deps.disable_ambient_cli_discovery)
            .then(|| default_acp_binary(&stored.instance_id, inner.deps.effective_path.as_deref()))
            .flatten()
    });
    let api_key = match &stored.secret_slot_id {
        Some(slot_id) => inner
            .deps
            .secret_store
            .unseal_slot_str(slot_id)
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to unseal agent secret slot `{slot_id}`: {err}"),
                )
            })?
            .map(|secret| (*secret).clone()),
        None => None,
    };

    let secret_env = match stored.secret_env_slot_id.as_deref() {
        Some(slot_id) => inner
            .deps
            .capability_secret_store
            .unseal_map(slot_id)
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to unseal agent secretEnv slot `{slot_id}`: {err}"),
                )
            })?,
        None => BTreeMap::new(),
    };

    let resolved = inner
        .deps
        .instance_auth
        .resolve_instance_launch(&InstanceLaunchAuthInput {
            agent_id: &stored.agent_id,
            instance_id: &stored.instance_id,
            binary_path: binary_path.as_deref(),
            launch_args: &stored.launch_args,
            config_dir: stored.config_dir.as_deref(),
            shadow_home: stored.shadow_home.as_deref(),
            gcp_project: stored.gcp_project.as_deref(),
            gcp_location: stored.gcp_location.as_deref(),
            plain_env: &stored.env,
            secret_env: &secret_env,
            legacy_api_key: api_key.as_deref(),
            extra: &stored.extra,
        })
        .map_err(super::capabilities::map_instance_auth_error)?;

    let cfg = AgentLaunchConfig {
        instance_id: Some(stored.instance_id.clone()),
        binary_path,
        launch_args: resolved.launch_args.clone(),
        env: resolved.env.clone(),
        env_remove: resolved.env_remove.clone(),
        api_key: if resolved.suppress_legacy_api_key {
            None
        } else {
            api_key
        },
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        account_fingerprint: Some(resolved.auth_fingerprint.clone()),
        extra: stored.extra.clone(),
        ..AgentLaunchConfig::default()
    };
    Ok((cfg, resolved))
}

pub(crate) fn stored_record_from_preset(preset: &AcpAgentPreset) -> StoredAgentInstanceConfig {
    let mut extra = Map::new();
    extra.insert("presetId".to_owned(), Value::String(preset.id.clone()));
    if let Some(cmd) = preset.binary_candidates.first() {
        extra.insert("command".to_owned(), Value::String(cmd.clone()));
    }
    if let Some(ref auth) = preset.auth_method_id {
        extra.insert("authMethodId".to_owned(), Value::String(auth.clone()));
    }
    if preset.live_only_default {
        extra.insert("liveOnly".to_owned(), Value::Bool(true));
    }

    StoredAgentInstanceConfig {
        instance_id: preset.id.clone(),
        agent_id: ACP_ADAPTER_ID.to_owned(),
        display_name: Some(preset.display_name.clone()),
        enabled: true,
        accent_color: None,
        binary_path: preset.binary_candidates.first().map(PathBuf::from),
        config_dir: None,
        shadow_home: None,
        gcp_project: None,
        gcp_location: None,
        launch_args: preset.default_args.clone(),
        env: BTreeMap::new(),
        default_model_id: None,
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        secret_slot_id: None,
        secret_env_slot_id: None,
        secret_env_keys: Vec::new(),
        extensions: BTreeMap::new(),
        extra: Value::Object(extra),
    }
}

fn default_agent_record(slot: DefaultAgentSlot) -> StoredAgentInstanceConfig {
    let mut record = slot.preset_id.and_then(find_acp_preset).map_or_else(
        || default_native_stored_record(slot.id, slot.agent_id),
        |preset| stored_record_from_preset(&preset),
    );
    record.instance_id = slot.id.to_owned();
    record.display_name = Some(slot.display_name.to_owned());
    record.binary_path = None;
    record.enabled = slot.enabled_by_default;
    record
}

fn effective_agent_record(stored: StoredAgentInstanceConfig) -> StoredAgentInstanceConfig {
    if stored.extra.get("driverKind").is_some() || !catalog::is_default(&stored) {
        return stored;
    }
    let Some(slot) = DefaultAgentSlot::find(&stored.instance_id) else {
        return stored;
    };
    let mut record = default_agent_record(slot);
    record.enabled = stored.enabled;
    record.display_name = stored.display_name.or(record.display_name);
    record.accent_color = stored.accent_color;
    record.default_model_id = stored.default_model_id;
    record.custom_models = stored.custom_models;
    record.hidden_models = stored.hidden_models;
    record.extensions = stored.extensions;
    record
}

pub(crate) fn visible_agent_records(
    stored: Vec<StoredAgentInstanceConfig>,
) -> Vec<(StoredAgentInstanceConfig, bool)> {
    let mut records: Vec<_> = stored
        .into_iter()
        .filter(|entry| !is_legacy_bare_acp_placeholder(entry))
        .map(|entry| (effective_agent_record(entry), true))
        .collect();
    for slot in DefaultAgentSlot::ALL
        .into_iter()
        .filter(|slot| slot.enabled_by_default)
    {
        if !records
            .iter()
            .any(|(record, _)| record.instance_id == slot.id)
        {
            records.push((default_agent_record(slot), false));
        }
    }
    records
}

pub(crate) fn default_acp_binary(
    instance_id: &str,
    effective_path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let slot = DefaultAgentSlot::find(instance_id)?;
    slot.preset_id?;
    let path = effective_path
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("PATH"));
    find_executable_in_path(slot.cli, path.as_deref())
}

fn default_native_stored_record(instance_id: &str, agent_id: &str) -> StoredAgentInstanceConfig {
    StoredAgentInstanceConfig {
        instance_id: instance_id.to_owned(),
        agent_id: agent_id.to_owned(),
        display_name: None,
        enabled: true,
        accent_color: None,
        binary_path: None,
        config_dir: None,
        shadow_home: None,
        gcp_project: None,
        gcp_location: None,
        launch_args: Vec::new(),
        env: BTreeMap::new(),
        default_model_id: None,
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        secret_slot_id: None,
        secret_env_slot_id: None,
        secret_env_keys: Vec::new(),
        extensions: BTreeMap::new(),
        extra: Value::Object(Map::new()),
    }
}

fn has_acp_launch_spec(entry: &StoredAgentInstanceConfig) -> bool {
    if entry
        .binary_path
        .as_ref()
        .is_some_and(|p| !p.as_os_str().is_empty())
    {
        return true;
    }
    if let Some(obj) = entry.extra.as_object() {
        let has_cmd = obj
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let has_preset = obj
            .get("presetId")
            .or_else(|| obj.get("preset"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        return has_cmd || has_preset;
    }
    false
}

pub(crate) fn is_legacy_bare_acp_placeholder(entry: &StoredAgentInstanceConfig) -> bool {
    entry.instance_id == ACP_ADAPTER_ID
        && entry.agent_id == ACP_ADAPTER_ID
        && !has_acp_launch_spec(entry)
}

pub(crate) fn extract_preset_id(extra: &Value) -> Option<String> {
    extra
        .as_object()
        .and_then(|obj| obj.get("presetId").or_else(|| obj.get("preset")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

enum FieldPatch<T> {
    Keep,
    Clear,
    Set(T),
}

impl<T> FieldPatch<T> {
    fn apply(self, existing: Option<T>) -> Option<T> {
        match self {
            Self::Keep => existing,
            Self::Clear => None,
            Self::Set(val) => Some(val),
        }
    }
}

enum ApiKeyUpdate {
    Preserve,
    Clear,
    Set(String),
}

enum SecretEnvUpdate {
    Preserve,
    Clear,
    Patch(BTreeMap<String, Option<String>>),
}

struct ParsedAgentConfigPatch {
    display_name: FieldPatch<String>,
    enabled: Option<bool>,
    accent_color: FieldPatch<String>,
    binary_path: FieldPatch<PathBuf>,
    command_updated: bool,
    config_dir: FieldPatch<PathBuf>,
    shadow_home: FieldPatch<PathBuf>,
    gcp_project: FieldPatch<String>,
    gcp_location: FieldPatch<String>,
    isolated_profile: Option<bool>,
    use_shadow_home: Option<bool>,
    launch_args: FieldPatch<Vec<String>>,
    args_updated: bool,
    env: FieldPatch<BTreeMap<String, String>>,
    default_model_id: FieldPatch<String>,
    custom_models: FieldPatch<Vec<String>>,
    hidden_models: FieldPatch<Vec<String>>,
    api_key_update: ApiKeyUpdate,
    secret_env_update: SecretEnvUpdate,
    extra_patch: Map<String, Value>,
}

fn parse_agent_config_patch(map: &Map<String, Value>) -> Result<ParsedAgentConfigPatch, RpcError> {
    let mut extra = map.clone();

    let display_name = match extra.remove("displayName") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.displayName must be a string or null",
            ));
        }
    };

    let enabled = match extra.remove("enabled") {
        None => None,
        Some(Value::Bool(b)) => Some(b),
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.enabled must be a boolean",
            ));
        }
    };

    let accent_color = match extra.remove("accentColor") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(validate_hex_accent_color(trimmed)?)
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.accentColor must be a #RRGGBB hex string or null",
            ));
        }
    };

    // Accept either `binaryPath` or ACP `command` (preserving existing when neither is supplied).
    let (binary_path, command_updated) = match extra.remove("binaryPath") {
        Some(val) => {
            // Keep `command` if caller also passed it alongside binaryPath? Prefer explicit binaryPath.
            extra.remove("command");
            (parse_optional_path_patch("config.binaryPath", val)?, true)
        }
        None => match extra.remove("command") {
            Some(val) => (parse_optional_path_patch("config.command", val)?, true),
            None => (FieldPatch::Keep, false),
        },
    };

    let config_dir = match extra.remove("configDir") {
        None => FieldPatch::Keep,
        Some(val) => parse_optional_expanded_path_patch("config.configDir", val)?,
    };

    let shadow_home = match extra.remove("shadowHome") {
        None => FieldPatch::Keep,
        Some(val) => parse_optional_expanded_path_patch("config.shadowHome", val)?,
    };

    let gcp_project = match extra.remove("gcpProject") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.gcpProject must be a string or null",
            ));
        }
    };

    let gcp_location = match extra.remove("gcpLocation") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.gcpLocation must be a string or null",
            ));
        }
    };

    let isolated_profile = match extra.remove("isolatedProfile") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(b),
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.isolatedProfile must be a boolean",
            ));
        }
    };

    let use_shadow_home = match extra.remove("useShadowHome") {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(b),
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.useShadowHome must be a boolean",
            ));
        }
    };

    // Accept either `launchArgs` or ACP `args`.
    let (launch_args, args_updated) = match extra.remove("launchArgs") {
        Some(val) => {
            extra.remove("args");
            (parse_string_vec_patch("config.launchArgs", val)?, true)
        }
        None => match extra.remove("args") {
            Some(val) => (parse_string_vec_patch("config.args", val)?, true),
            None => (FieldPatch::Keep, false),
        },
    };

    let env = match extra.remove("env") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::Object(entries)) => {
            let mut parsed_env = BTreeMap::new();
            for (k, v) in entries {
                if k.trim().is_empty() || k.contains(['=', '\0', '\r', '\n']) {
                    return Err(catalog::invalid("环境变量名称无效"));
                }
                let Some(val_str) = v.as_str() else {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("config.env.{k} must be a string"),
                    ));
                };
                if val_str.contains('\0') {
                    return Err(catalog::invalid("环境变量不能包含空字符"));
                }
                parsed_env.insert(k, val_str.to_owned());
            }
            FieldPatch::Set(parsed_env)
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.env must be a string-to-string JSON object or null",
            ));
        }
    };

    let default_model_id = match extra.remove("defaultModelId") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                FieldPatch::Clear
            } else {
                FieldPatch::Set(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.defaultModelId must be a string or null",
            ));
        }
    };

    let custom_models = match extra.remove("customModels") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::Array(items)) => {
            FieldPatch::Set(parse_model_id_list("config.customModels", items)?)
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.customModels must be an array of strings or null",
            ));
        }
    };

    let hidden_models = match extra.remove("hiddenModels") {
        None => FieldPatch::Keep,
        Some(Value::Null) => FieldPatch::Clear,
        Some(Value::Array(items)) => {
            FieldPatch::Set(parse_model_id_list("config.hiddenModels", items)?)
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.hiddenModels must be an array of strings or null",
            ));
        }
    };

    // Silently strip legacy `accountBinding` key if passed by older clients.
    extra.remove("accountBinding");

    let api_key_update = match extra.remove("apiKey") {
        None => ApiKeyUpdate::Preserve,
        Some(Value::Null) => ApiKeyUpdate::Clear,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                ApiKeyUpdate::Clear
            } else {
                ApiKeyUpdate::Set(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.apiKey must be a string or null",
            ));
        }
    };

    let secret_env_update = match extra.remove("secretEnv") {
        None => SecretEnvUpdate::Preserve,
        Some(Value::Null) => SecretEnvUpdate::Clear,
        Some(Value::Object(entries)) => {
            if entries.is_empty() {
                SecretEnvUpdate::Clear
            } else {
                let mut patch = BTreeMap::new();
                for (k, v) in entries {
                    let key = k.trim();
                    if key.is_empty() || key.contains(['=', '\0', '\r', '\n']) {
                        return Err(RpcError::new(
                            ErrorCode::InvalidParams,
                            format!("invalid config.secretEnv key `{k}`"),
                        ));
                    }
                    match v {
                        Value::Null => {
                            patch.insert(key.to_owned(), None);
                        }
                        Value::String(s) => {
                            if s.contains('\0') {
                                return Err(catalog::invalid("密钥变量不能包含空字符"));
                            }
                            if s.is_empty() {
                                patch.insert(key.to_owned(), None);
                            } else {
                                patch.insert(key.to_owned(), Some(s));
                            }
                        }
                        _ => {
                            return Err(RpcError::new(
                                ErrorCode::InvalidParams,
                                format!("config.secretEnv.{k} must be a string or null"),
                            ));
                        }
                    }
                }
                SecretEnvUpdate::Patch(patch)
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.secretEnv must be an object or null",
            ));
        }
    };

    Ok(ParsedAgentConfigPatch {
        display_name,
        enabled,
        accent_color,
        binary_path,
        command_updated,
        config_dir,
        shadow_home,
        gcp_project,
        gcp_location,
        isolated_profile,
        use_shadow_home,
        launch_args,
        args_updated,
        env,
        default_model_id,
        custom_models,
        hidden_models,
        api_key_update,
        secret_env_update,
        extra_patch: extra,
    })
}

fn parse_optional_expanded_path_patch(
    field: &str,
    val: Value,
) -> Result<FieldPatch<PathBuf>, RpcError> {
    match val {
        Value::Null => Ok(FieldPatch::Clear),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(FieldPatch::Clear)
            } else {
                Ok(FieldPatch::Set(expand_tilde_path(trimmed)))
            }
        }
        _ => Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("{field} must be a string or null"),
        )),
    }
}

fn parse_optional_path_patch(field: &str, val: Value) -> Result<FieldPatch<PathBuf>, RpcError> {
    match val {
        Value::Null => Ok(FieldPatch::Clear),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(FieldPatch::Clear)
            } else {
                Ok(FieldPatch::Set(PathBuf::from(trimmed)))
            }
        }
        _ => Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("{field} must be a string or null"),
        )),
    }
}

fn parse_string_vec_patch(field: &str, val: Value) -> Result<FieldPatch<Vec<String>>, RpcError> {
    match val {
        Value::Null => Ok(FieldPatch::Clear),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("{field} entries must be strings"),
                    ));
                };
                out.push(s.to_owned());
            }
            Ok(FieldPatch::Set(out))
        }
        _ => Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("{field} must be an array of strings or null"),
        )),
    }
}

fn parse_model_id_list(field: &str, items: Vec<Value>) -> Result<Vec<String>, RpcError> {
    if items.len() > MAX_CUSTOM_MODELS {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("{field} may contain at most {MAX_CUSTOM_MODELS} entries"),
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!("{field} entries must be strings"),
            ));
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_MODEL_ID_LEN {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!("{field} entry exceeds maximum length of {MAX_MODEL_ID_LEN}"),
            ));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn validate_hex_accent_color(raw: &str) -> Result<String, RpcError> {
    let bytes = raw.as_bytes();
    if bytes.len() == 7 && bytes[0] == b'#' && bytes[1..].iter().all(u8::is_ascii_hexdigit) {
        Ok(raw.to_ascii_uppercase())
    } else {
        Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("accentColor `{raw}` must be a valid `#RRGGBB` hex color"),
        ))
    }
}

fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_stored_record(
        instance_id: &str,
        display_name: Option<&str>,
        extra: Value,
    ) -> StoredAgentInstanceConfig {
        StoredAgentInstanceConfig {
            instance_id: instance_id.to_owned(),
            agent_id: ACP_ADAPTER_ID.to_owned(),
            display_name: display_name.map(ToOwned::to_owned),
            enabled: true,
            accent_color: None,
            binary_path: None,
            config_dir: None,
            shadow_home: None,
            gcp_project: None,
            gcp_location: None,
            launch_args: Vec::new(),
            env: BTreeMap::new(),
            default_model_id: None,
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            secret_slot_id: None,
            secret_env_slot_id: None,
            secret_env_keys: Vec::new(),
            extensions: BTreeMap::new(),
            extra,
        }
    }

    #[test]
    fn normalize_legacy_preset_display_name_strips_acp_suffix_on_builtin_presets_only() {
        let cases = [
            ("antigravity-acp", "Antigravity (ACP)", "Antigravity"),
            ("opencode-acp", "OpenCode (ACP)", "OpenCode"),
            ("codex-acp", "codex (acp)", "Codex"),
            ("goose-acp", "Goose (ACP)", "Goose"),
            ("kiro-acp", "Kiro (ACP)", "Kiro"),
            ("claude-acp", "Claude Code (ACP)", "Claude Code"),
        ];
        for (preset_id, legacy_name, expected) in cases {
            let mut rec = sample_stored_record(
                preset_id,
                Some(legacy_name),
                json!({
                    "presetId": preset_id,
                    "displayName": legacy_name,
                }),
            );
            normalize_legacy_preset_display_name(&mut rec);
            assert_eq!(rec.display_name.as_deref(), Some(expected));
            assert_eq!(rec.extra["displayName"].as_str(), Some(expected));
        }

        // Works even when `extra.presetId` was omitted on a built-in preset slot ID.
        let mut no_extra_preset =
            sample_stored_record("antigravity-acp", Some("Antigravity (ACP)"), json!({}));
        normalize_legacy_preset_display_name(&mut no_extra_preset);
        assert_eq!(no_extra_preset.display_name.as_deref(), Some("Antigravity"));

        // Custom user names on built-in presets are NEVER modified.
        let mut custom_named = sample_stored_record(
            "antigravity-work",
            Some("Antigravity · 工作"),
            json!({ "presetId": "antigravity-acp" }),
        );
        normalize_legacy_preset_display_name(&mut custom_named);
        assert_eq!(
            custom_named.display_name.as_deref(),
            Some("Antigravity · 工作")
        );

        // Non-preset custom ACP instances keep their exact name even if it ends with `(ACP)`.
        let mut custom_acp = sample_stored_record(
            "custom-bot",
            Some("Custom Bot (ACP)"),
            json!({ "command": "custom-bot" }),
        );
        normalize_legacy_preset_display_name(&mut custom_acp);
        assert_eq!(custom_acp.display_name.as_deref(), Some("Custom Bot (ACP)"));
    }

    fn sample_option(
        id: &str,
        display_name: &str,
        available: bool,
        enabled: bool,
        default_model: Option<&str>,
        windows: Vec<AgentUsageWindow>,
    ) -> AgentInstanceOption {
        AgentInstanceOption {
            driver_kind: None,
            id: id.to_owned(),
            agent_id: if id == "claude" {
                "claude".to_owned()
            } else {
                "acp".to_owned()
            },
            display_name: display_name.to_owned(),
            available,
            enabled,
            origin: Some(AgentInstanceOrigin::BuiltinDefault),
            version: None,
            status_message: None,
            auth_state: None,
            auth_summary: None,
            can_sign_in: false,
            can_sign_out: false,
            accent_color: None,
            preset_id: (id != "claude").then(|| id.to_owned()),
            registry_id: None,
            registry_version: None,
            models: Vec::new(),
            default_model_id: default_model.map(ToOwned::to_owned),
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            customized: false,
            supported_permission_modes: Vec::new(),
            supports_plan_mode: false,
            config_summary: None,
            version_info: None,
            usage_limits: (!windows.is_empty()).then_some(pigcode_protocol::AgentUsageLimits {
                checked_at_ms: 1_760_000_000_000,
                windows,
                plan: None,
                unavailable_reason: None,
                message: None,
            }),
        }
    }

    #[test]
    fn resolve_new_thread_selection_honors_project_override_global_default_and_quota_fallback() {
        let now_ms = 1_760_000_000_000_i64;
        let exhausted_win = AgentUsageWindow {
            id: "five_hour".to_owned(),
            kind: pigcode_protocol::AgentUsageWindowKind::Session,
            label: "5 小时会话".to_owned(),
            used_percent: 100.0,
            resets_at_ms: Some(now_ms + 3_600_000),
            window_duration_mins: Some(300),
        };
        let expired_win = AgentUsageWindow {
            id: "five_hour".to_owned(),
            kind: pigcode_protocol::AgentUsageWindowKind::Session,
            label: "5 小时会话".to_owned(),
            used_percent: 100.0,
            resets_at_ms: Some(now_ms - 1_000),
            window_duration_mins: Some(300),
        };
        let go_exhausted_win = AgentUsageWindow {
            id: "go_rolling".to_owned(),
            kind: pigcode_protocol::AgentUsageWindowKind::Session,
            label: "Go · 5 小时".to_owned(),
            used_percent: 100.0,
            resets_at_ms: Some(now_ms + 3_600_000),
            window_duration_mins: Some(300),
        };

        let claude = sample_option(
            "claude",
            "Claude Code",
            true,
            true,
            Some("claude-sonnet-4-5"),
            vec![exhausted_win],
        );
        let codex = sample_option(
            "codex-acp",
            "Codex",
            true,
            true,
            Some("gpt-5.4"),
            Vec::new(),
        );
        let opencode = sample_option(
            "opencode-acp",
            "OpenCode",
            true,
            true,
            Some("opencode/flint-40b-free"),
            vec![go_exhausted_win],
        );

        let mut defaults = AgentDefaultsConfig {
            default_selection: Some(AgentModelSelection {
                instance_id: "claude".to_owned(),
                model_id: Some("claude-opus-4-5".to_owned()),
            }),
            fallback_selection: Some(AgentModelSelection {
                instance_id: "codex-acp".to_owned(),
                model_id: Some("gpt-5.4".to_owned()),
            }),
            project_overrides: BTreeMap::new(),
            ..Default::default()
        };

        // 1. Exhausted global default `claude` falls back to `codex-acp` with notice.
        let res = resolve_new_thread_selection(
            &[claude.clone(), codex.clone(), opencode.clone()],
            &defaults,
            None,
            now_ms,
        );
        assert_eq!(res.instance_id.as_deref(), Some("codex-acp"));
        assert_eq!(res.model_id.as_deref(), Some("gpt-5.4"));
        let notice = res.fallback_notice.expect("fallback notice");
        assert_eq!(notice.from_instance_id, "claude");
        assert_eq!(notice.to_instance_id, "codex-acp");
        assert_eq!(notice.window_label, "5 小时会话");

        // 2. Expired reset timestamp does NOT trigger fallback.
        let claude_reset = sample_option(
            "claude",
            "Claude Code",
            true,
            true,
            Some("claude-sonnet-4-5"),
            vec![expired_win],
        );
        let res_reset =
            resolve_new_thread_selection(&[claude_reset, codex.clone()], &defaults, None, now_ms);
        assert_eq!(res_reset.instance_id.as_deref(), Some("claude"));
        assert_eq!(res_reset.model_id.as_deref(), Some("claude-opus-4-5"));
        assert!(res_reset.fallback_notice.is_none());

        // 3. Project override selecting OpenCode with non-Go free model does NOT falsely trigger Go fallback.
        defaults.project_overrides.insert(
            "proj-1".to_owned(),
            AgentModelSelection {
                instance_id: "opencode-acp".to_owned(),
                model_id: Some("opencode/flint-40b-free".to_owned()),
            },
        );
        let res_oc_free = resolve_new_thread_selection(
            &[claude.clone(), codex.clone(), opencode.clone()],
            &defaults,
            Some("proj-1"),
            now_ms,
        );
        assert_eq!(res_oc_free.instance_id.as_deref(), Some("opencode-acp"));
        assert!(res_oc_free.fallback_notice.is_none());

        // 4. Project override selecting OpenCode with `opencode-go/...` model DOES trigger fallback!
        defaults.project_overrides.insert(
            "proj-2".to_owned(),
            AgentModelSelection {
                instance_id: "opencode-acp".to_owned(),
                model_id: Some("opencode-go/glm-5".to_owned()),
            },
        );
        let res_oc_go = resolve_new_thread_selection(
            &[claude, codex, opencode],
            &defaults,
            Some("proj-2"),
            now_ms,
        );
        assert_eq!(res_oc_go.instance_id.as_deref(), Some("codex-acp"));
        assert_eq!(
            res_oc_go
                .fallback_notice
                .as_ref()
                .map(|n| n.window_label.as_str()),
            Some("Go · 5 小时")
        );
    }
}

pub(crate) mod catalog;
mod command;
mod references;
mod write;

pub(crate) mod lifecycle;

pub(crate) mod prepared;
