//! Desktop host, relay, pairing, device, and Agent management RPC handlers.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::future::join_all;
use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::domain::{
    AccountFamily, AcpProbeCapabilities, AcpProbeResult, AgentAccountBinding, AgentConfigSummary,
    AgentInstanceOption, AgentInstanceOrigin, AgentModelOption, CapabilityChangeKind, HostEvent,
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

use crate::agents::acp::{
    ACP_ADAPTER_ID, AcpAgentPreset, builtin_acp_presets, find_acp_preset, probe_acp_launch,
};
use crate::agents::claude::CLAUDE_ADAPTER_ID;
use crate::agents::claude::detect::detect_claude;
use crate::agents::claude::models::probe_claude_initialize;
use crate::agents::{AgentAdapter, AgentDetection, AgentLaunchConfig, build_instance_option};
use crate::capabilities::accounts::find_executable_in_path;
use crate::capabilities::{
    InstalledRegistryAgent, InstalledRegistryInfo, ResolvedAccountContext,
    extract_installed_registry_info,
};
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result, map_storage_error, map_transport_error,
};

/// Top-level `settings.json` key persisting configured Agent instances (without plaintext secrets).
pub const KEY_AGENT_INSTANCES: &str = "agents.instances";

/// Top-level `settings.json` key persisting dismissed auto-discovered ACP preset IDs (RFC 06 §4.1).
pub const KEY_DISMISSED_PRESETS: &str = "agents.dismissedPresets";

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
    #[serde(default)]
    pub account_binding: AgentAccountBinding,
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

    let top_display_name = parsed
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let parsed_patch = parse_agent_config_patch(config_map)?;

    let stored = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut instances = load_stored_instances(inner)?;
        let requested_preset = if agent_id == ACP_ADAPTER_ID {
            extract_preset_id(&Value::Object(parsed_patch.extra_patch.clone()))
                .and_then(|pid| find_acp_preset(&pid))
                .or_else(|| find_acp_preset(&instance_id).filter(|p| p.id == instance_id))
        } else {
            None
        };
        let existing_record = instances
            .iter()
            .find(|item| item.instance_id == instance_id)
            .cloned()
            .or_else(|| {
                // Seed newly configured preset slots AND new multi-instances referencing a
                // built-in `presetId` (e.g. `opencode-work` with `presetId: "opencode-acp"`)
                // so callers get the preset's binary & `default_args` automatically unless they
                // explicitly supply `command`/`args`.
                requested_preset.as_ref().map(|preset| {
                    let mut seeded = stored_record_from_preset(preset);
                    seeded.instance_id = instance_id.clone();
                    seeded
                })
            });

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

        let secret_slot_id = match parsed_patch.api_key_update {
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

        let (secret_env_slot_id, secret_env_keys) = match parsed_patch.secret_env_update {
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

        // Start from existing `extra` map so untouched metadata (registryId, installedVersion,
        // presetId, authMethodId, liveOnly, etc.) is strictly preserved on partial patches.
        let mut merged_extra = existing_record
            .as_ref()
            .and_then(|rec| rec.extra.as_object())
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

        let display_name = match (top_display_name, parsed_patch.display_name) {
            (Some(name), _) => Some(name),
            (None, FieldPatch::Set(name)) => Some(name),
            (None, FieldPatch::Clear) => None,
            (None, FieldPatch::Keep) => existing_record
                .as_ref()
                .and_then(|r| r.display_name.clone()),
        };

        let enabled = parsed_patch
            .enabled
            .unwrap_or_else(|| existing_record.as_ref().is_none_or(|r| r.enabled));

        let accent_color = parsed_patch.accent_color.apply(
            existing_record
                .as_ref()
                .and_then(|r| r.accent_color.clone()),
        );

        let binary_path = parsed_patch
            .binary_path
            .apply(existing_record.as_ref().and_then(|r| r.binary_path.clone()));
        // Keep `extra["command"]` synchronized when `binary_path` was explicitly updated or cleared.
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

        let config_dir = parsed_patch
            .config_dir
            .apply(existing_record.as_ref().and_then(|r| r.config_dir.clone()));

        let launch_args = match parsed_patch.launch_args {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.launch_args.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => Vec::new(),
            FieldPatch::Set(args) => args,
        };
        // Store launch arguments exclusively in `stored.launch_args` (never duplicating them into
        // `extra["args"]`, which would concatenate duplicate subcommands such as `acp acp`).
        if parsed_patch.args_updated || !launch_args.is_empty() {
            merged_extra.remove("args");
        }

        let env = match parsed_patch.env {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.env.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => BTreeMap::new(),
            FieldPatch::Set(map) => map,
        };

        let default_model_id = parsed_patch.default_model_id.apply(
            existing_record
                .as_ref()
                .and_then(|r| r.default_model_id.clone()),
        );

        let custom_models = match parsed_patch.custom_models {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.custom_models.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => Vec::new(),
            FieldPatch::Set(list) => list,
        };

        let hidden_models = match parsed_patch.hidden_models {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.hidden_models.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => Vec::new(),
            FieldPatch::Set(list) => list,
        };

        let account_binding = parsed_patch.account_binding.unwrap_or_else(|| {
            existing_record
                .as_ref()
                .map(|r| r.account_binding.clone())
                .unwrap_or_default()
        });

        let record = StoredAgentInstanceConfig {
            instance_id: instance_id.clone(),
            agent_id: agent_id.clone(),
            display_name,
            enabled,
            accent_color,
            binary_path,
            config_dir,
            launch_args,
            env,
            default_model_id,
            custom_models,
            hidden_models,
            account_binding,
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

        // If re-adding or configuring a previously dismissed default preset slot, remove it from
        // `dismissedPresets` (extra multi-instances with distinct IDs never alter default dismissal).
        let preset_to_undismiss = find_acp_preset(&record.instance_id)
            .filter(|p| p.id == record.instance_id)
            .map(|p| p.id);
        let mut dismissed = load_dismissed_presets(inner)?;
        let dismissed_changed = preset_to_undismiss
            .as_deref()
            .is_some_and(|pid| dismissed.remove(pid));

        let (save_res, _) = inner
            .deps
            .settings_store
            .update(|doc| {
                doc.set_typed(KEY_AGENT_INSTANCES, &instances)?;
                if dismissed_changed {
                    let mut list: Vec<String> = dismissed.into_iter().collect();
                    list.sort();
                    doc.set_typed(KEY_DISMISSED_PRESETS, &list)?;
                }
                Ok::<(), crate::settings::SettingsError>(())
            })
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

    let (launch_cfg, acct_ctx) = build_launch_config_with_account(inner, &stored)?;
    adapter.invalidate_model_cache(Some(&launch_cfg));
    let option =
        build_probed_stored_option_inner(inner, adapter.as_ref(), &stored, &launch_cfg, acct_ctx)
            .await;

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    encode_result(&AgentConfigureResult { instance: option })
}

/// `agent.delete` — resets custom overrides on built-in `claude`, dismisses auto-discovered
/// presets into `agents.dismissedPresets`, or deletes custom/registry instances with secret &
/// optional file cleanup (RFC 06 §4.4).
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

    let is_builtin_default = is_builtin_default_claude_id(instance_id);
    let preset_match = find_acp_preset(instance_id).filter(|p| p.id == instance_id);

    let (removed, dismissed_added) = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut instances = load_stored_instances(inner)?;
        let pos = instances
            .iter()
            .position(|item| item.instance_id == instance_id);

        if is_builtin_default && pos.is_none() {
            // Uncustomized built-in `claude` default slot cannot be deleted.
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "cannot delete built-in default Claude agent instance",
            ));
        }

        let removed = pos.map(|idx| instances.remove(idx));

        // Determine whether this deletion should record a dismissed preset (ONLY when deleting the
        // auto-discovered default preset slot itself, i.e. `instance_id == preset.id`, and NOT a
        // Registry-installed instance or extra multi-instance such as `opencode-work`).
        let is_registry = removed
            .as_ref()
            .and_then(|r| extract_installed_registry_info(&r.instance_id, &r.extra))
            .is_some();
        let dismiss_preset_id = if !is_builtin_default && !is_registry {
            preset_match.map(|p| p.id)
        } else {
            None
        };

        let mut dismissed = load_dismissed_presets(inner)?;
        let dismissed_added = dismiss_preset_id
            .as_deref()
            .is_some_and(|pid| dismissed.insert(pid.to_owned()));

        if removed.is_none() && !dismissed_added {
            return Ok((false, false));
        }

        let (save_res, _) = inner
            .deps
            .settings_store
            .update(|doc| {
                if removed.is_some() {
                    doc.set_typed(KEY_AGENT_INSTANCES, &instances)?;
                }
                if dismissed_added {
                    let mut list: Vec<String> = dismissed.into_iter().collect();
                    list.sort();
                    doc.set_typed(KEY_DISMISSED_PRESETS, &list)?;
                }
                Ok::<(), crate::settings::SettingsError>(())
            })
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

        (removed, dismissed_added)
    };

    let mut removed_registry_files = false;
    if let Some(removed) = removed {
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

        if remove_registry_files
            && let Some(info) =
                extract_installed_registry_info(&removed.instance_id, &removed.extra)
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
    } else if !dismissed_added {
        return Ok((false, false));
    }

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    Ok((true, removed_registry_files))
}

/// Resets any Agent instances pinned to a deleted `account_id` back to `FollowActive {}`.
pub(crate) fn unbind_deleted_account_from_instances(
    inner: &DesktopRpcInner,
    deleted_account_id: &str,
) -> Result<(), RpcError> {
    let _lock = inner
        .agent_config_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut instances = load_stored_instances(inner)?;
    let mut changed = false;
    for inst in &mut instances {
        if matches!(
            &inst.account_binding,
            AgentAccountBinding::Pinned { account_id } if account_id == deleted_account_id
        ) {
            inst.account_binding = AgentAccountBinding::FollowActive {};
            changed = true;
        }
    }
    if changed {
        let (save_res, _) = inner
            .deps
            .settings_store
            .update(|doc| doc.set_typed(KEY_AGENT_INSTANCES, &instances))
            .map_err(|err| {
                RpcError::new(
                    ErrorCode::InternalError,
                    format!("failed to persist unbound agent instances: {err}"),
                )
            })?;
        save_res.map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to serialize unbound agent instances: {err}"),
            )
        })?;
    }
    Ok(())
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
                    .filter(|id| is_builtin_default_claude_id(id))
                    .map(|_| CLAUDE_ADAPTER_ID.to_owned())
            })
            .unwrap_or_else(|| ACP_ADAPTER_ID.to_owned());

        if target_agent != ACP_ADAPTER_ID && target_agent != CLAUDE_ADAPTER_ID {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!("agent.probe supports Claude and ACP agents only (got `{target_agent}`)"),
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
        let mut launch_args = match parsed_patch.launch_args {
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
        let account_binding = parsed_patch.account_binding.unwrap_or_else(|| {
            existing_record
                .as_ref()
                .map(|r| r.account_binding.clone())
                .unwrap_or_default()
        });

        let extra_value = Value::Object(merged_extra);
        let family = infer_account_family(
            &target_agent,
            requested_instance_id.as_deref().unwrap_or(""),
            &extra_value,
        );

        let mut env = BTreeMap::new();
        let mut account_fingerprint = None;
        if let Some(fam) = family {
            let acct_ctx = inner
                .deps
                .account_manager
                .resolve_runtime_context(fam, &account_binding)
                .map_err(super::capabilities::map_account_error)?;
            env.extend(acct_ctx.env);
            account_fingerprint = Some(acct_ctx.account_fingerprint);
        }

        if let Some(ref dir) = config_dir {
            apply_instance_config_dir(
                &mut env,
                &mut launch_args,
                family,
                &target_agent,
                binary_path.as_deref(),
                &extra_value,
                dir,
            );
        }

        let instance_plain_env = match parsed_patch.env {
            FieldPatch::Keep => existing_record
                .as_ref()
                .map(|r| r.env.clone())
                .unwrap_or_default(),
            FieldPatch::Clear => BTreeMap::new(),
            FieldPatch::Set(map) => map,
        };
        env.extend(instance_plain_env);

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
        match parsed_patch.secret_env_update {
            SecretEnvUpdate::Preserve => {
                env.extend(existing_secret_env);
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
                env.extend(merged);
            }
        }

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

        let cfg = AgentLaunchConfig {
            instance_id: requested_instance_id.clone(),
            binary_path,
            launch_args,
            env,
            api_key,
            effective_path: inner.deps.effective_path.clone(),
            profile_dir: Some(inner.deps.profile_dir.clone()),
            account_fingerprint,
            extra: extra_value,
        };
        (target_agent, cfg)
    } else if let Some(ref inst_id) = requested_instance_id {
        let resolved = resolve_agent_instance(inner, inst_id)?;
        if resolved.agent_id != ACP_ADAPTER_ID && resolved.agent_id != CLAUDE_ADAPTER_ID {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "agent.probe supports Claude and ACP instances only (`{inst_id}` uses adapter `{}`)",
                    resolved.agent_id
                ),
            ));
        }
        (resolved.agent_id, resolved.launch_config)
    } else {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "agent.probe requires either `instanceId` or `draftConfig`",
        ));
    };

    let probe = if target_agent_id == CLAUDE_ADAPTER_ID {
        probe_claude_instance(inner, &launch_cfg).await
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
            if let Err(err) = adapter.list_models(&launch_cfg).await {
                warn!(
                    instance_id = ?requested_instance_id,
                    error = %err,
                    "ACP model discovery refresh after agent.probe failed"
                );
            }
            if requested_instance_id.is_some() {
                inner.emit_host_event(HostEvent::CapabilitiesChanged {
                    kind: CapabilityChangeKind::Agents,
                    project_id: None,
                });
            }
        }
        res
    };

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
            enabled: existing.as_ref().is_none_or(|e| e.enabled),
            accent_color: existing.as_ref().and_then(|e| e.accent_color.clone()),
            binary_path: Some(installed.command.clone()),
            config_dir: existing.as_ref().and_then(|e| e.config_dir.clone()),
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
            account_binding: existing
                .as_ref()
                .map(|e| e.account_binding.clone())
                .unwrap_or_default(),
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

    let (launch_cfg, _) = build_launch_config_with_account(inner, &stored)?;
    Ok((stored, launch_cfg))
}

/// Probes all configured instances, native built-in defaults (NEVER synthesizing phantom `acp`),
/// and fast `PATH`-discovered local ACP presets (RFC 06 §4.1).
pub(crate) async fn collect_agent_instances(
    inner: &DesktopRpcInner,
) -> Result<Vec<AgentInstanceOption>, RpcError> {
    let (stored, dismissed_presets) = {
        let _lock = inner
            .agent_config_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            load_stored_instances(inner)?,
            load_dismissed_presets(inner)?,
        )
    };

    let registry = inner.deps.scheduler.registry();
    let mut configured_agents: HashSet<String> = HashSet::new();
    let mut has_default_claude = false;
    let mut covered_preset_ids: HashSet<String> = HashSet::new();
    let mut covered_registry_ids: HashSet<String> = HashSet::new();
    let mut results = Vec::new();
    let mut pending_probes: Vec<Pin<Box<dyn Future<Output = AgentInstanceOption> + Send + '_>>> =
        Vec::new();

    for entry in stored {
        // Ignore legacy bare `instance_id == "acp"` placeholders without any launch spec.
        if is_legacy_bare_acp_placeholder(&entry) {
            continue;
        }
        configured_agents.insert(entry.agent_id.clone());
        if is_builtin_default_claude_id(&entry.instance_id) && entry.agent_id == CLAUDE_ADAPTER_ID {
            has_default_claude = true;
        }
        // Only suppress auto-discovery of `preset.id` when the default preset slot itself
        // (`entry.instance_id == preset.id`) is stored; extra multi-instances (e.g.
        // `opencode-work` with `extra.presetId == "opencode-acp"`) MUST coexist side-by-side!
        if find_acp_preset(&entry.instance_id).is_some_and(|p| p.id == entry.instance_id) {
            covered_preset_ids.insert(entry.instance_id.clone());
        }
        if let Some(info) = extract_installed_registry_info(&entry.instance_id, &entry.extra) {
            covered_registry_ids.insert(info.registry_id);
        }

        let Some(adapter) = registry.get(&entry.agent_id) else {
            continue;
        };
        let (launch_cfg, acct_ctx) = match build_launch_config_with_account(inner, &entry) {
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
                results.push(option);
                continue;
            }
        };
        pending_probes.push(Box::pin(async move {
            build_probed_stored_option_inner(inner, adapter.as_ref(), &entry, &launch_cfg, acct_ctx)
                .await
        }));
    }

    // Synthesize built-in native default slots (NEVER for generic `ACP_ADAPTER_ID`).
    for adapter in registry.list() {
        if adapter.id() == ACP_ADAPTER_ID {
            continue;
        }
        if adapter.id() == CLAUDE_ADAPTER_ID {
            if has_default_claude {
                continue;
            }
            let acct_ctx = inner
                .deps
                .account_manager
                .resolve_runtime_context(
                    AccountFamily::Claude,
                    &AgentAccountBinding::FollowActive {},
                )
                .ok();
            let launch_cfg = default_claude_launch_config(inner, acct_ctx.as_ref());
            pending_probes.push(Box::pin(async move {
                let (mut option, detection) = probe_adapter_option_with_detection(
                    adapter.as_ref(),
                    CLAUDE_ADAPTER_ID.to_owned(),
                    None,
                    None,
                    &launch_cfg,
                )
                .await;
                option.origin = Some(AgentInstanceOrigin::BuiltinDefault);
                option.customized = false;
                option.account_family = Some(AccountFamily::Claude);
                option.account_binding = AgentAccountBinding::FollowActive {};
                if let Some(ref ctx) = acct_ctx
                    && let Some(ref auth_sum) = ctx.auth_summary
                {
                    option.auth_summary = Some(auth_sum.clone());
                }
                option.config_summary = Some(AgentConfigSummary {
                    resolved_binary_path: detection
                        .binary_path
                        .map(|p| p.to_string_lossy().into_owned()),
                    ..AgentConfigSummary::default()
                });
                option
            }));
            continue;
        }

        if configured_agents.contains(adapter.id()) {
            continue;
        }
        let launch_cfg = default_launch_config(inner, adapter.id());
        pending_probes.push(Box::pin(async move {
            let (mut option, detection) = probe_adapter_option_with_detection(
                adapter.as_ref(),
                adapter.id().to_owned(),
                None,
                None,
                &launch_cfg,
            )
            .await;
            option.origin = Some(AgentInstanceOrigin::BuiltinDefault);
            option.config_summary = Some(AgentConfigSummary {
                resolved_binary_path: detection
                    .binary_path
                    .map(|p| p.to_string_lossy().into_owned()),
                ..AgentConfigSummary::default()
            });
            option
        }));
    }

    // Auto-discover installed local runnable ACP presets via fast `PATH` binary check and
    // concurrently discover their selectable models via `acp_adapter.list_models(...)`
    // (only when the ACP adapter is registered on this host).
    if let Some(acp_adapter) = registry.get(ACP_ADAPTER_ID) {
        let search_path = inner
            .deps
            .effective_path
            .clone()
            .or_else(|| std::env::var_os("PATH"));
        for preset in builtin_acp_presets() {
            if dismissed_presets.contains(&preset.id)
                || covered_preset_ids.contains(&preset.id)
                || covered_registry_ids
                    .iter()
                    .any(|reg_id| registry_matches_preset(reg_id, &preset.id))
            {
                continue;
            }
            let Some(found_path) = preset
                .binary_candidates
                .iter()
                .find_map(|candidate| find_executable_in_path(candidate, search_path.as_deref()))
            else {
                continue;
            };

            let mut transient = stored_record_from_preset(&preset);
            transient.binary_path = Some(found_path.clone());
            let (launch_cfg, acct_ctx) = match build_launch_config_with_account(inner, &transient) {
                Ok(pair) => pair,
                Err(_) => (default_launch_config(inner, &preset.id), None),
            };
            let account_family = infer_account_family_for_preset(&preset.id);
            let auth_summary = acct_ctx.and_then(|ctx| ctx.auth_summary);
            let acp_adapter = std::sync::Arc::clone(&acp_adapter);

            pending_probes.push(Box::pin(async move {
                let (det_res, models_res) =
                    tokio::join!(acp_adapter.detect(&launch_cfg), acp_adapter.list_models(&launch_cfg));
                let version = det_res.ok().and_then(|det| det.version);
                let models = match models_res {
                    Ok(models) => models,
                    Err(err) => {
                        warn!(
                            preset_id = %preset.id,
                            error = %err,
                            "auto-discovered ACP preset model discovery failed; returning empty model list"
                        );
                        Vec::new()
                    }
                };
                let default_model_id = models
                    .iter()
                    .find(|m| !m.id.eq_ignore_ascii_case("default"))
                    .map(|m| m.id.clone());

                AgentInstanceOption {
                    id: preset.id.clone(),
                    agent_id: ACP_ADAPTER_ID.to_owned(),
                    display_name: preset.display_name.clone(),
                    available: true,
                    enabled: true,
                    origin: Some(AgentInstanceOrigin::AutoDiscovered),
                    version,
                    status_message: Some("已自动发现本机 CLI".to_owned()),
                    auth_summary,
                    accent_color: None,
                    preset_id: Some(preset.id.clone()),
                    registry_id: None,
                    registry_version: None,
                    models,
                    default_model_id,
                    custom_models: Vec::new(),
                    hidden_models: Vec::new(),
                    customized: false,
                    account_family,
                    account_binding: AgentAccountBinding::FollowActive {},
                    supported_permission_modes: acp_adapter.execution_modes(),
                    supports_plan_mode: acp_adapter.features().plan_mode,
                    config_summary: Some(AgentConfigSummary {
                        command: preset.binary_candidates.first().cloned(),
                        args: preset.default_args.clone(),
                        env: BTreeMap::new(),
                        secret_env_keys: Vec::new(),
                        auth_method_id: preset.auth_method_id.clone(),
                        live_only: preset.live_only_default,
                        config_dir: None,
                        has_api_key: false,
                        resolved_binary_path: Some(found_path.to_string_lossy().into_owned()),
                    }),
                }
            }));
        }
    }

    results.extend(join_all(pending_probes).await);

    // Deterministic ordering (RFC 06 §4.1):
    // BuiltinDefault -> enabled & available (by displayName) -> enabled & unavailable -> disabled.
    results.sort_by(|a, b| {
        instance_sort_bucket(a)
            .cmp(&instance_sort_bucket(b))
            .then_with(|| {
                a.display_name
                    .to_ascii_lowercase()
                    .cmp(&b.display_name.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(results)
}

fn instance_sort_bucket(opt: &AgentInstanceOption) -> u8 {
    if matches!(opt.origin, Some(AgentInstanceOrigin::BuiltinDefault)) {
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
        let (launch_config, _) = build_launch_config_with_account(inner, &entry)?;
        return Ok(ResolvedAgentInstance {
            agent_id: entry.agent_id,
            instance_id: entry.instance_id,
            enabled: entry.enabled,
            default_model_id: filter_default_model_placeholder(entry.default_model_id),
            launch_config,
        });
    }

    // Auto-discovered built-in ACP preset (e.g. `opencode-acp`, `antigravity-acp`, `codex-acp`).
    if registry.contains(ACP_ADAPTER_ID)
        && let Some(preset) = find_acp_preset(trimmed).filter(|p| p.id == trimmed)
    {
        let transient = stored_record_from_preset(&preset);
        let (launch_config, _) = build_launch_config_with_account(inner, &transient)?;
        return Ok(ResolvedAgentInstance {
            agent_id: ACP_ADAPTER_ID.to_owned(),
            instance_id: preset.id,
            enabled: true,
            default_model_id: None,
            launch_config,
        });
    }

    if registry.contains(trimmed) {
        let launch_config = if trimmed == CLAUDE_ADAPTER_ID {
            let acct_ctx = inner
                .deps
                .account_manager
                .resolve_runtime_context(
                    AccountFamily::Claude,
                    &AgentAccountBinding::FollowActive {},
                )
                .ok();
            default_claude_launch_config(inner, acct_ctx.as_ref())
        } else {
            default_launch_config(inner, trimmed)
        };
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

    let config_dir = stored
        .config_dir
        .as_ref()
        .map(|p| p.to_string_lossy().trim().to_owned())
        .filter(|s| !s.is_empty());

    let has_api_key = stored
        .secret_slot_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());

    AgentConfigSummary {
        command,
        args,
        env,
        secret_env_keys,
        auth_method_id,
        live_only,
        config_dir,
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
    let family = infer_account_family(&stored.agent_id, &stored.instance_id, &stored.extra);
    let acct_ctx = family.and_then(|fam| {
        inner
            .deps
            .account_manager
            .resolve_runtime_context(fam, &stored.account_binding)
            .ok()
    });
    build_probed_stored_option_inner(inner, adapter, stored, launch_cfg, acct_ctx).await
}

async fn build_probed_stored_option_inner(
    _inner: &DesktopRpcInner,
    adapter: &dyn AgentAdapter,
    stored: &StoredAgentInstanceConfig,
    launch_cfg: &AgentLaunchConfig,
    acct_ctx: Option<ResolvedAccountContext>,
) -> AgentInstanceOption {
    let (mut option, detection) = probe_adapter_option_with_detection(
        adapter,
        stored.instance_id.clone(),
        stored.display_name.clone(),
        stored.default_model_id.clone(),
        launch_cfg,
    )
    .await;
    enrich_option_from_stored(
        &mut option,
        stored,
        detection
            .binary_path
            .map(|p| p.to_string_lossy().into_owned()),
        acct_ctx.as_ref(),
    );
    option
}

fn enrich_option_from_stored(
    option: &mut AgentInstanceOption,
    stored: &StoredAgentInstanceConfig,
    resolved_binary_path: Option<String>,
    acct_ctx: Option<&ResolvedAccountContext>,
) {
    option.enabled = stored.enabled;
    option.accent_color = stored.accent_color.clone();
    option.custom_models = stored.custom_models.clone();
    option.hidden_models = stored.hidden_models.clone();
    option.account_family =
        infer_account_family(&stored.agent_id, &stored.instance_id, &stored.extra);
    option.account_binding = stored.account_binding.clone();

    let registry_info = extract_installed_registry_info(&stored.instance_id, &stored.extra);
    let preset_id = extract_preset_id(&stored.extra).or_else(|| {
        find_acp_preset(&stored.instance_id)
            .filter(|p| p.id == stored.instance_id)
            .map(|p| p.id)
    });

    let is_default_preset_slot = preset_id
        .as_deref()
        .is_some_and(|pid| pid == stored.instance_id);

    if let Some(info) = registry_info {
        option.origin = Some(AgentInstanceOrigin::Registry);
        option.registry_id = Some(info.registry_id);
        option.registry_version = Some(info.installed_version);
        option.customized = true;
    } else if is_builtin_default_claude_id(&stored.instance_id)
        && stored.agent_id == CLAUDE_ADAPTER_ID
    {
        option.origin = Some(AgentInstanceOrigin::BuiltinDefault);
        option.customized = true;
    } else if is_default_preset_slot {
        option.origin = Some(AgentInstanceOrigin::AutoDiscovered);
        option.customized = true;
    } else {
        option.origin = Some(AgentInstanceOrigin::Custom);
        option.customized = true;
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

    if let Some(ctx) = acct_ctx
        && let Some(ref auth_sum) = ctx.auth_summary
    {
        option.auth_summary = Some(auth_sum.clone());
    }

    option.config_summary = Some(build_agent_config_summary(stored, resolved_binary_path));
}

async fn probe_adapter_option_with_detection(
    adapter: &dyn AgentAdapter,
    instance_id: String,
    display_name: Option<String>,
    default_model_id: Option<String>,
    launch_cfg: &AgentLaunchConfig,
) -> (AgentInstanceOption, AgentDetection) {
    let (det_res, models_res) =
        tokio::join!(adapter.detect(launch_cfg), adapter.list_models(launch_cfg));
    let detection = match det_res {
        Ok(det) => det,
        Err(err) => AgentDetection {
            available: false,
            reason: Some(err.to_string()),
            ..AgentDetection::default()
        },
    };
    let models = match models_res {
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

fn load_dismissed_presets(inner: &DesktopRpcInner) -> Result<HashSet<String>, RpcError> {
    let outcome = inner.deps.settings_store.load().map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to load settings.json: {err}"),
        )
    })?;
    let list = outcome
        .document
        .get_typed::<Vec<String>>(KEY_DISMISSED_PRESETS)
        .map_err(|err| {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed to decode agents.dismissedPresets: {err}"),
            )
        })?
        .unwrap_or_default();
    Ok(list.into_iter().collect())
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
        account_fingerprint: None,
        extra: Value::Object(Map::new()),
    }
}

fn default_claude_launch_config(
    inner: &DesktopRpcInner,
    acct_ctx: Option<&ResolvedAccountContext>,
) -> AgentLaunchConfig {
    AgentLaunchConfig {
        instance_id: Some(CLAUDE_ADAPTER_ID.to_owned()),
        binary_path: None,
        launch_args: Vec::new(),
        env: acct_ctx.map(|c| c.env.clone()).unwrap_or_default(),
        api_key: None,
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        account_fingerprint: acct_ctx.map(|c| c.account_fingerprint.clone()),
        extra: Value::Object(Map::new()),
    }
}

fn build_launch_config_with_account(
    inner: &DesktopRpcInner,
    stored: &StoredAgentInstanceConfig,
) -> Result<(AgentLaunchConfig, Option<ResolvedAccountContext>), RpcError> {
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

    // 1. Effective Account Pool context (lowest layer; overridden by explicit instance config).
    let family = infer_account_family(&stored.agent_id, &stored.instance_id, &stored.extra);
    let acct_ctx = match family {
        Some(fam) => Some(
            inner
                .deps
                .account_manager
                .resolve_runtime_context(fam, &stored.account_binding)
                .map_err(super::capabilities::map_account_error)?,
        ),
        None => None,
    };

    let mut env = acct_ctx
        .as_ref()
        .map(|ctx| ctx.env.clone())
        .unwrap_or_default();
    let mut launch_args = stored.launch_args.clone();

    // 2. Instance-level manual `configDir` override (if explicitly configured).
    if let Some(ref dir) = stored.config_dir {
        apply_instance_config_dir(
            &mut env,
            &mut launch_args,
            family,
            &stored.agent_id,
            stored.binary_path.as_deref(),
            &stored.extra,
            dir,
        );
    }

    // 3. Instance-level plain `env`.
    for (k, v) in &stored.env {
        env.insert(k.clone(), v.clone());
    }

    // 4. Instance-level sealed `secretEnv`.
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

    let account_fingerprint = acct_ctx.as_ref().map(|ctx| ctx.account_fingerprint.clone());

    let cfg = AgentLaunchConfig {
        instance_id: Some(stored.instance_id.clone()),
        binary_path: stored.binary_path.clone(),
        launch_args,
        env,
        api_key,
        effective_path: inner.deps.effective_path.clone(),
        profile_dir: Some(inner.deps.profile_dir.clone()),
        account_fingerprint,
        extra: stored.extra.clone(),
    };
    Ok((cfg, acct_ctx))
}

fn command_stem_lowercase(binary_path: Option<&std::path::Path>, extra: &Value) -> Option<String> {
    let raw = binary_path
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            extra
                .as_object()
                .and_then(|obj| obj.get("command"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })?;
    let file_name = raw.rsplit(['/', '\\']).next()?.trim().to_ascii_lowercase();
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .or_else(|| file_name.strip_suffix(".bat"))
        .or_else(|| file_name.strip_suffix(".sh"))
        .unwrap_or(&file_name);
    (!stem.is_empty()).then(|| stem.to_owned())
}

fn has_gemini_dir_flag(args: &[String]) -> bool {
    args.iter().any(|arg| {
        let lower = arg.trim().to_ascii_lowercase();
        lower == "--gemini-dir"
            || lower == "--gemini_dir"
            || lower.starts_with("--gemini-dir=")
            || lower.starts_with("--gemini_dir=")
    })
}

/// Applies per-instance `configDir` isolation onto `env` and/or `launch_args`:
/// - Claude (`claude` / `claude-acp`) -> `CLAUDE_CONFIG_DIR=<dir>`
/// - Codex (`codex-acp`) -> `CODEX_HOME=<dir>`
/// - OpenCode (`opencode-acp` or command stem `opencode`/`opencode2`) -> `OPENCODE_CONFIG_DIR=<dir>`
/// - Antigravity (`antigravity-acp` or command stem `agy`) -> `["--gemini-dir", "<dir>"]` in
///   `launch_args` (only when `--gemini-dir` / `--gemini_dir` is not already present).
pub(crate) fn apply_instance_config_dir(
    env: &mut BTreeMap<String, String>,
    launch_args: &mut Vec<String>,
    family: Option<AccountFamily>,
    agent_id: &str,
    binary_path: Option<&std::path::Path>,
    extra: &Value,
    dir: &std::path::Path,
) {
    let dir_str = dir.to_string_lossy().trim().to_owned();
    if dir_str.is_empty() {
        return;
    }

    let preset_id = extract_preset_id(extra).map(|s| s.to_ascii_lowercase());
    let cmd_stem = command_stem_lowercase(binary_path, extra);

    match family {
        Some(AccountFamily::Claude) => {
            env.insert("CLAUDE_CONFIG_DIR".to_owned(), dir_str);
            return;
        }
        Some(AccountFamily::Codex) => {
            env.insert("CODEX_HOME".to_owned(), dir_str);
            return;
        }
        None if agent_id == CLAUDE_ADAPTER_ID => {
            env.insert("CLAUDE_CONFIG_DIR".to_owned(), dir_str);
            return;
        }
        None => {}
    }

    if preset_id.as_deref() == Some("opencode-acp")
        || matches!(cmd_stem.as_deref(), Some("opencode" | "opencode2"))
    {
        env.insert("OPENCODE_CONFIG_DIR".to_owned(), dir_str);
    } else if (preset_id.as_deref() == Some("antigravity-acp")
        || matches!(cmd_stem.as_deref(), Some("agy")))
        && !has_gemini_dir_flag(launch_args)
    {
        launch_args.push("--gemini-dir".to_owned());
        launch_args.push(dir_str);
    }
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
        launch_args: preset.default_args.clone(),
        env: BTreeMap::new(),
        default_model_id: None,
        custom_models: Vec::new(),
        hidden_models: Vec::new(),
        account_binding: AgentAccountBinding::FollowActive {},
        secret_slot_id: None,
        secret_env_slot_id: None,
        secret_env_keys: Vec::new(),
        extra: Value::Object(extra),
    }
}

pub(crate) fn is_builtin_default_claude_id(id: &str) -> bool {
    matches!(id, "claude" | "claude-default")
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

pub(crate) fn registry_matches_preset(registry_id: &str, preset_id: &str) -> bool {
    let reg = registry_id.trim().to_ascii_lowercase();
    match preset_id {
        "codex-acp" => matches!(reg.as_str(), "codex-acp" | "codex"),
        "claude-acp" => matches!(reg.as_str(), "claude-acp" | "claude-agent-acp" | "claude"),
        "opencode-acp" => matches!(reg.as_str(), "opencode" | "opencode-acp" | "opencode-v2"),
        "antigravity-acp" => matches!(
            reg.as_str(),
            "antigravity-acp" | "antigravity" | "google-antigravity" | "agy"
        ),
        "goose-acp" => matches!(reg.as_str(), "goose" | "goose-acp"),
        "kiro-acp" => matches!(reg.as_str(), "kiro" | "kiro-cli" | "kiro-acp"),
        _ => reg == preset_id,
    }
}

fn infer_account_family_for_preset(preset_id: &str) -> Option<AccountFamily> {
    let lower = preset_id.trim().to_ascii_lowercase();
    match lower.as_str() {
        "claude-acp" | "claude-agent-acp" | "claude" => Some(AccountFamily::Claude),
        "codex-acp" | "codex" => Some(AccountFamily::Codex),
        _ if lower.starts_with("codex-")
            || lower.starts_with("acp-codex")
            || lower.contains("codex-acp") =>
        {
            Some(AccountFamily::Codex)
        }
        _ if lower.starts_with("claude-")
            || lower.starts_with("acp-claude")
            || lower.contains("claude-agent-acp") =>
        {
            Some(AccountFamily::Claude)
        }
        _ => None,
    }
}

pub(crate) fn infer_account_family(
    agent_id: &str,
    instance_id: &str,
    extra: &Value,
) -> Option<AccountFamily> {
    if agent_id == CLAUDE_ADAPTER_ID {
        return Some(AccountFamily::Claude);
    }
    if let Some(pid) = extract_preset_id(extra)
        && let Some(fam) = infer_account_family_for_preset(&pid)
    {
        return Some(fam);
    }
    if let Some(info) = extract_installed_registry_info(instance_id, extra)
        && let Some(fam) = infer_account_family_for_preset(&info.registry_id)
    {
        return Some(fam);
    }
    if let Some(cmd) = extra
        .as_object()
        .and_then(|obj| obj.get("command"))
        .and_then(Value::as_str)
    {
        let base = std::path::Path::new(cmd)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(cmd);
        if let Some(fam) = infer_account_family_for_preset(base) {
            return Some(fam);
        }
    }
    infer_account_family_for_preset(instance_id)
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
    launch_args: FieldPatch<Vec<String>>,
    args_updated: bool,
    env: FieldPatch<BTreeMap<String, String>>,
    default_model_id: FieldPatch<String>,
    custom_models: FieldPatch<Vec<String>>,
    hidden_models: FieldPatch<Vec<String>>,
    account_binding: Option<AgentAccountBinding>,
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
        Some(val) => parse_optional_path_patch("config.configDir", val)?,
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
                let Some(val_str) = v.as_str() else {
                    return Err(RpcError::new(
                        ErrorCode::InvalidParams,
                        format!("config.env.{k} must be a string"),
                    ));
                };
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

    let account_binding = match extra.remove("accountBinding") {
        None => None,
        Some(Value::Null) => Some(AgentAccountBinding::FollowActive {}),
        Some(val) => {
            let binding: AgentAccountBinding = serde_json::from_value(val).map_err(|err| {
                RpcError::new(
                    ErrorCode::InvalidParams,
                    format!("invalid config.accountBinding: {err}"),
                )
            })?;
            Some(binding)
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

    Ok(ParsedAgentConfigPatch {
        display_name,
        enabled,
        accent_color,
        binary_path,
        command_updated,
        config_dir,
        launch_args,
        args_updated,
        env,
        default_model_id,
        custom_models,
        hidden_models,
        account_binding,
        api_key_update,
        secret_env_update,
        extra_patch: extra,
    })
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
