//! Desktop host, relay, pairing, device, and Agent management RPC handlers.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::domain::AgentInstanceOption;
use pigcode_protocol::methods::{
    AgentConfigureParams, AgentConfigureResult, AgentListResult, DevicesRevokeParams,
    HostSetNameParams, HostStatusResult, PairingCancelParams, PairingConfirmParams,
    PairingStartParams, RelayAcknowledgeParams, RelayAcknowledgeResult, RelayTestAndSaveParams,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::warn;
use uuid::Uuid;

use crate::agents::{AgentAdapter, AgentDetection, AgentLaunchConfig, build_instance_option};
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result, map_storage_error, map_transport_error,
};

/// Top-level `settings.json` key persisting configured Agent instances (without plaintext secrets).
pub const KEY_AGENT_INSTANCES: &str = "agents.instances";

/// Persisted configuration for one configured Agent instance inside `settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAgentInstanceConfig {
    pub instance_id: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<PathBuf>,
    #[serde(default)]
    pub launch_args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_id: Option<String>,
    /// Slot ID under `<profileDir>/agents/.secrets/<slot_id>` holding the `local:v1:`-sealed API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_slot_id: Option<String>,
    #[serde(default)]
    pub extra: Value,
}

/// Resolved Agent launch parameters for `thread.create` and `run.start`.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedAgentInstance {
    pub agent_id: String,
    pub instance_id: String,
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

    encode_result(&HostStatusResult {
        host_id: inner.host_id(),
        host_name: inner.deps.transport.host_name(),
        device_id: ctx.device_id.clone(),
        runtime: inner.deps.runtime.clone(),
        protocol_version: PROTOCOL_VERSION,
        active_runs,
        pending_requests,
    })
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

/// `agent.list` — lists configured and registered Agent instances with live availability & models.
pub(crate) async fn agent_list(inner: &DesktopRpcInner) -> RpcResult {
    let instances = collect_agent_instances(inner).await?;
    encode_result(&AgentListResult { instances })
}

/// `agent.configure` — creates or updates a configured Agent instance in `settings.json`, sealing
/// any `apiKey` into `<profileDir>/agents/.secrets/<slot_id>` via `local:v1:`, and returns its
/// freshly probed [`AgentInstanceOption`].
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

    let instance_id = match parsed.instance_id {
        Some(raw) => {
            let trimmed = raw.trim().to_owned();
            if !is_valid_instance_id(&trimmed) {
                return Err(RpcError::new(
                    ErrorCode::InvalidParams,
                    "instanceId must be 1..=128 ASCII alphanumeric, '-', or '_' characters",
                ));
            }
            trimmed
        }
        None => format!("{agent_id}-{}", Uuid::new_v4().simple()),
    };

    let display_name = parsed
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let parsed_cfg = parse_agent_config_object(config_map)?;

    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut instances = load_stored_instances(inner)?;
        let existing_secret_slot = instances
            .iter()
            .find(|item| item.instance_id == instance_id)
            .and_then(|item| item.secret_slot_id.clone());

        let secret_slot_id = match parsed_cfg.api_key_update {
            ApiKeyUpdate::Preserve => existing_secret_slot,
            ApiKeyUpdate::Clear => {
                if let Some(slot_id) = existing_secret_slot {
                    let _deleted =
                        inner
                            .deps
                            .secret_store
                            .delete_slot(&slot_id)
                            .map_err(|err| {
                                RpcError::new(
                                    ErrorCode::InternalError,
                                    format!("failed to clear agent secret slot `{slot_id}`: {err}"),
                                )
                            })?;
                }
                None
            }
            ApiKeyUpdate::Set(api_key) => {
                let slot_id = existing_secret_slot.unwrap_or_else(|| Uuid::new_v4().to_string());
                let _path = inner
                    .deps
                    .secret_store
                    .seal_slot_str(&slot_id, &api_key)
                    .map_err(|err| {
                        RpcError::new(
                            ErrorCode::InternalError,
                            format!("failed to seal agent apiKey: {err}"),
                        )
                    })?;
                Some(slot_id)
            }
        };

        let record = StoredAgentInstanceConfig {
            instance_id: instance_id.clone(),
            agent_id: agent_id.clone(),
            display_name,
            binary_path: parsed_cfg.binary_path,
            launch_args: parsed_cfg.launch_args,
            env: parsed_cfg.env,
            default_model_id: parsed_cfg.default_model_id,
            secret_slot_id,
            extra: Value::Object(parsed_cfg.extra),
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

        let (save_res, _) = inner
            .deps
            .settings_store
            .update(|doc| doc.set_typed(KEY_AGENT_INSTANCES, &instances))
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to persist agent configuration: {err}"),
                )
            })?;
        save_res.map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to serialize agent configuration: {err}"),
            )
        })?;

        record
    };

    let launch_cfg = build_launch_config(inner, &stored)?;
    let option = probe_adapter_option(
        adapter.as_ref(),
        stored.instance_id,
        stored.display_name,
        stored.default_model_id,
        &launch_cfg,
    )
    .await;

    encode_result(&AgentConfigureResult { instance: option })
}

/// Probes all configured instances plus default entries for registered adapters without custom config.
pub(crate) async fn collect_agent_instances(
    inner: &DesktopRpcInner,
) -> Result<Vec<AgentInstanceOption>, RpcError> {
    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        load_stored_instances(inner)?
    };

    let registry = inner.deps.scheduler.registry();
    let mut configured_agents: HashSet<String> = HashSet::new();
    let mut results = Vec::new();

    for entry in stored {
        configured_agents.insert(entry.agent_id.clone());
        let Some(adapter) = registry.get(&entry.agent_id) else {
            continue;
        };
        let launch_cfg = match build_launch_config(inner, &entry) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    instance_id = %entry.instance_id,
                    error = %err.message,
                    "failed to load agent launch config; reporting instance unavailable"
                );
                results.push(build_instance_option(
                    adapter.as_ref(),
                    entry.instance_id,
                    entry.display_name,
                    &AgentDetection {
                        available: false,
                        reason: Some(err.message),
                        ..AgentDetection::default()
                    },
                    Vec::new(),
                    entry.default_model_id,
                ));
                continue;
            }
        };
        let option = probe_adapter_option(
            adapter.as_ref(),
            entry.instance_id,
            entry.display_name,
            entry.default_model_id,
            &launch_cfg,
        )
        .await;
        results.push(option);
    }

    // Include a default instance entry for any registered adapter without an explicit stored profile.
    for adapter in registry.list() {
        if configured_agents.contains(adapter.id()) {
            continue;
        }
        let launch_cfg = default_launch_config(inner, adapter.id());
        let option = probe_adapter_option(
            adapter.as_ref(),
            adapter.id().to_owned(),
            None,
            None,
            &launch_cfg,
        )
        .await;
        results.push(option);
    }

    results.sort_by(|a, b| a.agent_id.cmp(&b.agent_id).then_with(|| a.id.cmp(&b.id)));
    Ok(results)
}

/// Resolves a requested `instance_id` (either a stored instance profile or a direct registered
/// `agent_id`) into concrete adapter ID and [`AgentLaunchConfig`].
pub(crate) fn resolve_agent_instance(
    inner: &DesktopRpcInner,
    requested_id: &str,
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
    if let Some(entry) = stored.into_iter().find(|item| item.instance_id == trimmed) {
        if !registry.contains(&entry.agent_id) {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                format!("agent adapter `{}` is not registered", entry.agent_id),
            ));
        }
        let launch_config = build_launch_config(inner, &entry)?;
        return Ok(ResolvedAgentInstance {
            agent_id: entry.agent_id,
            instance_id: entry.instance_id,
            default_model_id: entry.default_model_id,
            launch_config,
        });
    }

    if registry.contains(trimmed) {
        return Ok(ResolvedAgentInstance {
            agent_id: trimmed.to_owned(),
            instance_id: trimmed.to_owned(),
            default_model_id: None,
            launch_config: default_launch_config(inner, trimmed),
        });
    }

    Err(RpcError::new(
        ErrorCode::AgentUnavailable,
        format!("agent instance `{trimmed}` is not configured or registered"),
    ))
}

async fn probe_adapter_option(
    adapter: &dyn AgentAdapter,
    instance_id: String,
    display_name: Option<String>,
    default_model_id: Option<String>,
    launch_cfg: &AgentLaunchConfig,
) -> AgentInstanceOption {
    let detection = match adapter.detect(launch_cfg).await {
        Ok(det) => det,
        Err(err) => AgentDetection {
            available: false,
            reason: Some(err.to_string()),
            ..AgentDetection::default()
        },
    };
    let models = match adapter.list_models(launch_cfg).await {
        Ok(models) => models,
        Err(err) => {
            warn!(
                agent_id = adapter.id(),
                instance_id = %instance_id,
                error = %err,
                "adapter.list_models failed during probe; returning empty model list"
            );
            Vec::new()
        }
    };
    let effective_default_model = default_model_id.or_else(|| models.first().map(|m| m.id.clone()));

    build_instance_option(
        adapter,
        instance_id,
        display_name,
        &detection,
        models,
        effective_default_model,
    )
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
    outcome
        .document
        .get_typed::<Vec<StoredAgentInstanceConfig>>(KEY_AGENT_INSTANCES)
        .map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to decode agents.instances: {err}"),
            )
        })
        .map(Option::unwrap_or_default)
}

fn default_launch_config(inner: &DesktopRpcInner, instance_id: &str) -> AgentLaunchConfig {
    AgentLaunchConfig {
        instance_id: Some(instance_id.to_owned()),
        binary_path: None,
        launch_args: Vec::new(),
        env: BTreeMap::new(),
        api_key: None,
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        extra: Value::Object(Map::new()),
    }
}

fn build_launch_config(
    inner: &DesktopRpcInner,
    stored: &StoredAgentInstanceConfig,
) -> Result<AgentLaunchConfig, RpcError> {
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

    Ok(AgentLaunchConfig {
        instance_id: Some(stored.instance_id.clone()),
        binary_path: stored.binary_path.clone(),
        launch_args: stored.launch_args.clone(),
        env: stored.env.clone(),
        api_key,
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        extra: stored.extra.clone(),
    })
}

enum ApiKeyUpdate {
    Preserve,
    Clear,
    Set(String),
}

struct ParsedAgentConfig {
    binary_path: Option<PathBuf>,
    launch_args: Vec<String>,
    env: BTreeMap<String, String>,
    default_model_id: Option<String>,
    api_key_update: ApiKeyUpdate,
    extra: Map<String, Value>,
}

fn parse_agent_config_object(map: &Map<String, Value>) -> Result<ParsedAgentConfig, RpcError> {
    let mut extra = map.clone();

    let binary_path = match extra.remove("binaryPath") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.binaryPath must be a string or null",
            ));
        }
    };

    let launch_args = match extra.remove("launchArgs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut args = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        "config.launchArgs entries must be strings",
                    ));
                };
                args.push(s.to_owned());
            }
            args
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.launchArgs must be an array of strings",
            ));
        }
    };

    let env = match extra.remove("env") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(Value::Object(entries)) => {
            let mut parsed_env = BTreeMap::new();
            for (k, v) in entries {
                let Some(val_str) = v.as_str() else {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("config.env.{k} must be a string"),
                    ));
                };
                parsed_env.insert(k, val_str.to_owned());
            }
            parsed_env
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.env must be a string-to-string JSON object",
            ));
        }
    };

    let default_model_id = match extra.remove("defaultModelId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        }
        Some(_) => {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "config.defaultModelId must be a string or null",
            ));
        }
    };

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

    Ok(ParsedAgentConfig {
        binary_path,
        launch_args,
        env,
        default_model_id,
        api_key_update,
        extra,
    })
}

fn is_valid_instance_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
