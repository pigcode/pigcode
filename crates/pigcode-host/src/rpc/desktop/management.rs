//! Desktop host, relay, pairing, device, and Agent management RPC handlers.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::domain::{
    AgentConfigSummary, AgentInstanceOption, CapabilityChangeKind, HostEvent,
};
use pigcode_protocol::methods::{
    AgentConfigureParams, AgentConfigureResult, AgentDeleteParams, AgentDeleteResult,
    AgentListResult, AgentProbeParams, AgentProbeResult, DevicesRevokeParams, HostSetNameParams,
    HostStatusResult, PairingCancelParams, PairingConfirmParams, PairingStartParams,
    RelayAcknowledgeParams, RelayAcknowledgeResult, RelayTestAndSaveParams,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tracing::warn;
use uuid::Uuid;

use crate::agents::acp::{ACP_ADAPTER_ID, probe_acp_launch};
use crate::agents::{AgentAdapter, AgentDetection, AgentLaunchConfig, build_instance_option};
use crate::capabilities::{
    InstalledRegistryAgent, InstalledRegistryInfo, extract_installed_registry_info,
};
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
    /// Slot ID under `<profileDir>/capabilities/.secrets/<slot_id>` holding `local:v1:`-sealed
    /// multi-key `secretEnv` entries (RFC 05 §4.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env_slot_id: Option<String>,
    /// Sorted list of key names present inside `secret_env_slot_id` (names only, never values).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_env_keys: Vec<String>,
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
        let existing_record = instances
            .iter()
            .find(|item| item.instance_id == instance_id)
            .cloned();
        let existing_secret_slot = existing_record
            .as_ref()
            .and_then(|item| item.secret_slot_id.clone());
        let existing_secret_env_slot = existing_record
            .as_ref()
            .and_then(|item| item.secret_env_slot_id.clone());
        let existing_secret_env_keys = existing_record
            .as_ref()
            .map(|item| item.secret_env_keys.clone())
            .unwrap_or_default();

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

        let (secret_env_slot_id, secret_env_keys) = match parsed_cfg.secret_env_update {
            SecretEnvUpdate::Preserve => (existing_secret_env_slot, existing_secret_env_keys),
            SecretEnvUpdate::Clear => {
                if let Some(slot_id) = existing_secret_env_slot {
                    let _deleted = inner
                        .deps
                        .capability_secret_store
                        .delete_slot(&slot_id)
                        .map_err(|err| {
                            RpcError::new(
                                ErrorCode::InternalError,
                                format!("failed to clear agent secretEnv slot `{slot_id}`: {err}"),
                            )
                        })?;
                }
                (None, Vec::new())
            }
            SecretEnvUpdate::Patch(patch) => {
                let mut merged = match existing_secret_env_slot.as_deref() {
                    Some(slot_id) => inner
                        .deps
                        .capability_secret_store
                        .unseal_map(slot_id)
                        .map_err(|err| {
                            RpcError::new(
                                ErrorCode::InternalError,
                                format!(
                                    "failed to unseal existing agent secretEnv slot `{slot_id}`: {err}"
                                ),
                            )
                        })?,
                    None => BTreeMap::new(),
                };
                for (key, maybe_val) in patch {
                    match maybe_val {
                        Some(val) => {
                            merged.insert(key, val);
                        }
                        None => {
                            merged.remove(&key);
                        }
                    }
                }
                if merged.is_empty() {
                    if let Some(slot_id) = existing_secret_env_slot {
                        let _deleted = inner
                            .deps
                            .capability_secret_store
                            .delete_slot(&slot_id)
                            .map_err(|err| {
                                RpcError::new(
                                    ErrorCode::InternalError,
                                    format!(
                                        "failed to delete empty agent secretEnv slot `{slot_id}`: {err}"
                                    ),
                                )
                            })?;
                    }
                    (None, Vec::new())
                } else {
                    let slot_id = existing_secret_env_slot
                        .unwrap_or_else(|| format!("agent-env-{}", Uuid::new_v4().simple()));
                    inner
                        .deps
                        .capability_secret_store
                        .seal_map(&slot_id, &merged)
                        .map_err(|err| {
                            RpcError::new(
                                ErrorCode::InternalError,
                                format!("failed to seal agent secretEnv: {err}"),
                            )
                        })?;
                    let keys: Vec<String> = merged.keys().cloned().collect();
                    (Some(slot_id), keys)
                }
            }
        };

        let mut merged_extra = parsed_cfg.extra;
        if let Some(existing_extra) = existing_record
            .as_ref()
            .and_then(|rec| rec.extra.as_object())
        {
            for meta_key in [
                "registryId",
                "installedVersion",
                "distributionKind",
                "registryInstallDir",
            ] {
                if !merged_extra.contains_key(meta_key)
                    && let Some(val) = existing_extra.get(meta_key)
                {
                    merged_extra.insert(meta_key.to_owned(), val.clone());
                }
            }
        }

        let record = StoredAgentInstanceConfig {
            instance_id: instance_id.clone(),
            agent_id: agent_id.clone(),
            display_name,
            binary_path: parsed_cfg.binary_path,
            launch_args: parsed_cfg.launch_args,
            env: parsed_cfg.env,
            default_model_id: parsed_cfg.default_model_id,
            secret_slot_id,
            secret_env_slot_id,
            secret_env_keys,
            extra: Value::Object(merged_extra),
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
    let config_summary = build_agent_config_summary(&stored);
    let mut option = probe_adapter_option(
        adapter.as_ref(),
        stored.instance_id,
        stored.display_name,
        stored.default_model_id,
        &launch_cfg,
    )
    .await;
    option.config_summary = Some(config_summary);

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    encode_result(&AgentConfigureResult { instance: option })
}

/// `agent.delete` — deletes a configured custom or registry-installed Agent instance, cleaning up
/// its sealed secret slots and (optionally) registry binary files (RFC 05 §4.1).
pub(crate) async fn agent_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentDeleteParams = decode_required_params(params)?;
    let (deleted, removed_registry_files) =
        delete_agent_instance_inner(inner, &parsed.instance_id, parsed.remove_registry_files)?;
    encode_result(&AgentDeleteResult {
        deleted,
        removed_registry_files,
    })
}

/// Shared deletion helper used by both `agent.delete` and `acp.registry.uninstall`.
pub(crate) fn delete_agent_instance_inner(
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
    if matches!(instance_id, "claude" | "claude-default") {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "cannot delete built-in default Claude agent instance",
        ));
    }
    if inner
        .deps
        .scheduler
        .has_active_run_for_instance(instance_id)
    {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            format!("agent instance `{instance_id}` has active or queued runs"),
        ));
    }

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
        let removed = instances.remove(pos);

        let (save_res, _) = inner
            .deps
            .settings_store
            .update(|doc| doc.set_typed(KEY_AGENT_INSTANCES, &instances))
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to persist agent deletion: {err}"),
                )
            })?;
        save_res.map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to serialize agent instances after delete: {err}"),
            )
        })?;
        removed
    };

    if let Some(slot_id) = removed.secret_slot_id.as_deref()
        && let Err(err) = inner.deps.secret_store.delete_slot(slot_id)
    {
        warn!(
            instance_id,
            slot_id,
            error = %err,
            "failed to delete legacy apiKey secret slot for removed agent instance"
        );
    }
    if let Some(slot_id) = removed.secret_env_slot_id.as_deref()
        && let Err(err) = inner.deps.capability_secret_store.delete_slot(slot_id)
    {
        warn!(
            instance_id,
            slot_id,
            error = %err,
            "failed to delete secretEnv slot for removed agent instance"
        );
    }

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

/// `agent.probe` — executes a real live ACP `initialize` handshake against either a saved
/// `instanceId` or an unsaved `draftConfig` (RFC 05 §4.1).
pub(crate) async fn agent_probe(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AgentProbeParams = decode_required_params(params)?;
    let requested_instance_id = parsed
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let launch_cfg = if let Some(draft_val) = parsed.draft_config {
        let Some(draft_map) = draft_val.as_object() else {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "agent.probe `draftConfig` must be a JSON object",
            ));
        };
        if let Some(ref aid) = parsed.agent_id
            && !aid.trim().is_empty()
            && aid.trim() != ACP_ADAPTER_ID
        {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "agent.probe supports ACP agents only (got `{}`)",
                    aid.trim()
                ),
            ));
        }

        let parsed_cfg = parse_agent_config_object(draft_map)?;
        let mut env = parsed_cfg.env;

        // If editing an existing saved instance, preserve its existing sealed `secretEnv` keys
        // unless overridden or cleared in `draftConfig.secretEnv`.
        let existing_secret_env = if let Some(ref inst_id) = requested_instance_id {
            let stored = {
                let _lock = inner
                    .agent_config_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                load_stored_instances(inner)?
            };
            match stored
                .into_iter()
                .find(|item| item.instance_id == *inst_id)
                .and_then(|item| item.secret_env_slot_id)
            {
                Some(slot_id) => inner
                    .deps
                    .capability_secret_store
                    .unseal_map(&slot_id)
                    .unwrap_or_default(),
                None => BTreeMap::new(),
            }
        } else {
            BTreeMap::new()
        };

        match parsed_cfg.secret_env_update {
            SecretEnvUpdate::Preserve => {
                for (k, v) in existing_secret_env {
                    env.insert(k, v);
                }
            }
            SecretEnvUpdate::Clear => {}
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
                for (k, v) in merged {
                    env.insert(k, v);
                }
            }
        }

        let api_key = match parsed_cfg.api_key_update {
            ApiKeyUpdate::Set(k) => Some(k),
            ApiKeyUpdate::Preserve | ApiKeyUpdate::Clear => None,
        };

        AgentLaunchConfig {
            instance_id: requested_instance_id.clone(),
            binary_path: parsed_cfg.binary_path,
            launch_args: parsed_cfg.launch_args,
            env,
            api_key,
            effective_path: inner.deps.effective_path.clone(),
            profile_dir: Some(inner.deps.profile_dir.clone()),
            extra: Value::Object(parsed_cfg.extra),
        }
    } else if let Some(ref inst_id) = requested_instance_id {
        let resolved = resolve_agent_instance(inner, inst_id)?;
        if resolved.agent_id != ACP_ADAPTER_ID {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "agent.probe supports ACP instances only (`{inst_id}` uses adapter `{}`)",
                    resolved.agent_id
                ),
            ));
        }
        resolved.launch_config
    } else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "agent.probe requires either `instanceId` or `draftConfig`",
        ));
    };

    let probe = probe_acp_launch(&launch_cfg, None, None).await;
    encode_result(&AgentProbeResult {
        instance_id: requested_instance_id,
        probe,
    })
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
pub(crate) fn upsert_registry_installed_instance(
    inner: &DesktopRpcInner,
    installed: &InstalledRegistryAgent,
    requested_instance_id: Option<String>,
    requested_display_name: Option<String>,
) -> Result<(StoredAgentInstanceConfig, AgentLaunchConfig), RpcError> {
    let stored = {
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

        let existing = instances
            .iter()
            .find(|item| item.instance_id == instance_id)
            .cloned();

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

        let record = StoredAgentInstanceConfig {
            instance_id: instance_id.clone(),
            agent_id: ACP_ADAPTER_ID.to_owned(),
            display_name,
            binary_path: Some(installed.command.clone()),
            launch_args: installed.args.clone(),
            env,
            default_model_id: existing.as_ref().and_then(|e| e.default_model_id.clone()),
            secret_slot_id: existing.as_ref().and_then(|e| e.secret_slot_id.clone()),
            secret_env_slot_id: existing.as_ref().and_then(|e| e.secret_env_slot_id.clone()),
            secret_env_keys: existing
                .as_ref()
                .map(|e| e.secret_env_keys.clone())
                .unwrap_or_default(),
            extra: Value::Object(extra_map),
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
                    format!("failed to persist installed ACP registry instance: {err}"),
                )
            })?;
        save_res.map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to serialize installed ACP registry instance: {err}"),
            )
        })?;

        record
    };

    let launch_cfg = build_launch_config(inner, &stored)?;
    Ok((stored, launch_cfg))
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
        let config_summary = build_agent_config_summary(&entry);
        let launch_cfg = match build_launch_config(inner, &entry) {
            Ok(cfg) => cfg,
            Err(err) => {
                warn!(
                    instance_id = %entry.instance_id,
                    error = %err.message,
                    "failed to load agent launch config; reporting instance unavailable"
                );
                let mut option = build_instance_option(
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
                );
                option.config_summary = Some(config_summary);
                results.push(option);
                continue;
            }
        };
        let mut option = probe_adapter_option(
            adapter.as_ref(),
            entry.instance_id,
            entry.display_name,
            entry.default_model_id,
            &launch_cfg,
        )
        .await;
        option.config_summary = Some(config_summary);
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

/// Builds a Desktop-only sanitized [`AgentConfigSummary`] from a persisted
/// [`StoredAgentInstanceConfig`], falling back `binary_path`→`extra["command"]` and
/// `launch_args`→`extra["args"]` while NEVER returning plaintext secret values.
pub(crate) fn build_agent_config_summary(stored: &StoredAgentInstanceConfig) -> AgentConfigSummary {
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
    // Defense-in-depth: never echo any key owned by the sealed `secretEnv` slot inside plain `env`.
    for secret_key in &stored.secret_env_keys {
        env.remove(secret_key);
    }

    let mut secret_env_keys = stored.secret_env_keys.clone();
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

    AgentConfigSummary {
        command,
        args,
        env,
        secret_env_keys,
        auth_method_id,
        live_only,
    }
}

pub(crate) async fn probe_adapter_option(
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

    let mut env = stored.env.clone();
    if let Some(slot_id) = stored.secret_env_slot_id.as_deref() {
        let secret_env = inner
            .deps
            .capability_secret_store
            .unseal_map(slot_id)
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to unseal agent secretEnv slot `{slot_id}`: {err}"),
                )
            })?;
        for (k, v) in secret_env {
            env.insert(k, v);
        }
    }

    Ok(AgentLaunchConfig {
        instance_id: Some(stored.instance_id.clone()),
        binary_path: stored.binary_path.clone(),
        launch_args: stored.launch_args.clone(),
        env,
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

enum SecretEnvUpdate {
    Preserve,
    Clear,
    Patch(BTreeMap<String, Option<String>>),
}

struct ParsedAgentConfig {
    binary_path: Option<PathBuf>,
    launch_args: Vec<String>,
    env: BTreeMap<String, String>,
    default_model_id: Option<String>,
    api_key_update: ApiKeyUpdate,
    secret_env_update: SecretEnvUpdate,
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
                    if key.is_empty() || key.contains('=') || key.contains('\0') {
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

    Ok(ParsedAgentConfig {
        binary_path,
        launch_args,
        env,
        default_model_id,
        api_key_update,
        secret_env_update,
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
