//! Mobile sidebar & host status RPC handlers (`host.status`, `relay.acknowledge`,
//! `project.list` with strict path redaction, `thread.list`, and `thread.draftOptions`).

use std::sync::Arc;

use pigcode_protocol::PROTOCOL_VERSION;
use pigcode_protocol::domain::{AgentInstanceOption, DeviceRole};
use pigcode_protocol::methods::{
    HostStatusResult, ProjectListParams, ProjectListResult, RelayAcknowledgeParams,
    ThreadDraftOptionsParams, ThreadDraftOptionsResult, ThreadListParams, ThreadListResult,
    ThreadListSubagentsParams, ThreadListSubagentsResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError, RpcMessage};
use serde_json::Value;
use tracing::{debug, warn};

use crate::agents::{AgentDetection, AgentLaunchConfig, build_instance_option};
use crate::rpc::desktop::management::resolve_new_thread_selection;
use crate::storage::{ProjectListQuery, ThreadListQuery};
use crate::transport::AuthenticatedPeer;

use super::{
    AgentInstanceConfig, MobileRpcDispatcher, map_device_store_error, map_storage_error,
    parse_optional_params, parse_required_params, rpc_err, rpc_ok,
};

/// Resolved Agent target returned when mapping a client `instanceId` to a registered adapter.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedInstance {
    pub(crate) agent_id: String,
    pub(crate) instance_id: String,
    pub(crate) launch_config: AgentLaunchConfig,
}

/// Handles `host.status`.
pub(crate) async fn handle_host_status(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
) -> RpcMessage {
    let inner = dispatcher.inner();
    let active_runs = match inner.storage.count_active_runs().await {
        Ok(count) => count,
        Err(err) => return map_storage_error(id, err),
    };
    let pending_requests = match inner
        .storage
        .count_pending_requests_excluding_bot_channels()
        .await
    {
        Ok(count) => count,
        Err(err) => return map_storage_error(id, err),
    };

    let (apns_enabled, apns_environments) = dispatcher.apns_status();
    let result = HostStatusResult {
        host_id: inner.device_store.host_id(),
        host_name: inner.device_store.host_name(),
        device_id: Some(peer.device_id.clone()),
        runtime: inner.runtime_name.clone(),
        protocol_version: PROTOCOL_VERSION,
        active_runs,
        pending_requests,
        apns_enabled,
        apns_environments,
        remote_terminal_enabled: true,
    };
    rpc_ok(id, &result)
}

/// Handles `relay.acknowledge`.
pub(crate) async fn handle_relay_acknowledge(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RelayAcknowledgeParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.relay_revision.trim().is_empty() {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "relayRevision must not be empty",
        );
    }

    let device_store = Arc::clone(&dispatcher.inner().device_store);
    let device_id = peer.device_id.clone();
    let relay_revision = parsed.relay_revision;

    let outcome = tokio::task::spawn_blocking(move || {
        device_store.acknowledge_relay_revision(&device_id, &relay_revision)
    })
    .await;

    match outcome {
        Ok(Ok(result)) => rpc_ok(id, &result),
        Ok(Err(err)) => map_device_store_error(id, err),
        Err(join_err) => {
            warn!(error = %join_err, "spawn_blocking failed for relay.acknowledge");
            rpc_err(id, ErrorCode::InternalError, "internal host state error")
        }
    }
}

/// Handles `project.list`, strictly stripping host filesystem `rootPath` for Mobile clients.
pub(crate) async fn handle_project_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ProjectListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    let page = match dispatcher
        .inner()
        .storage
        .list_projects(ProjectListQuery {
            include_archived: false,
            cursor: parsed.cursor,
            limit: parsed.limit,
        })
        .await
    {
        Ok(page) => page,
        Err(err) => return map_storage_error(id, err),
    };

    // Enforce strict Mobile role redaction: `rootPath` is unconditionally stripped (`None`).
    let projects = page
        .projects
        .iter()
        .map(|project| project.for_role(DeviceRole::Mobile))
        .collect();

    let result = ProjectListResult {
        projects,
        next_cursor: page.next_cursor,
    };
    rpc_ok(id, &result)
}

/// Handles `thread.list`.
pub(crate) async fn handle_thread_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    let inner = dispatcher.inner();
    let page = match inner
        .storage
        .list_threads(ThreadListQuery {
            host_id: inner.device_store.host_id(),
            project_id: parsed.project_id,
            include_archived: parsed.include_archived.unwrap_or(false),
            cursor: parsed.cursor,
            limit: parsed.limit,
        })
        .await
    {
        Ok(page) => page,
        Err(err) => return map_storage_error(id, err),
    };

    let result = ThreadListResult {
        threads: page.threads,
        next_cursor: page.next_cursor,
    };
    rpc_ok(id, &result)
}

/// Handles `thread.listSubagents`, listing host-orchestrated cross-agent delegated tasks.
pub(crate) async fn handle_thread_list_subagents(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadListSubagentsParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    match dispatcher
        .inner()
        .storage
        .list_delegated_task_views_for_parent(parsed.thread_id)
        .await
    {
        Ok(tasks) => rpc_ok(id, &ThreadListSubagentsResult { tasks }),
        Err(err) => map_storage_error(id, err),
    }
}

/// A standalone scheduler can supply a native default or a test adapter.
/// A synced host always uses its explicit, possibly empty instance catalog.
fn standalone_adapter(id: &str) -> bool {
    pigcode_protocol::domain::DefaultAgentSlot::find(id).is_some_and(|s| s.enabled_by_default)
        || !crate::rpc::desktop::management::catalog::adapter_requires_instance(id)
}

/// Handles `thread.draftOptions`, projecting configured/registered Agent instances without
/// exposing any local executable paths or credentials.
pub(crate) async fn handle_thread_draft_options(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadDraftOptionsParams = match parse_optional_params(&id, params) {
        Ok(parsed) => parsed,
        Err(error) => return error,
    };
    let inner = dispatcher.inner();
    let catalog = inner
        .catalog
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let registry = inner.scheduler.registry();
    let configs: Vec<AgentInstanceConfig> =
        if catalog.instances.is_empty() && catalog.host_defaults.is_none() {
            registry
                .list()
                .into_iter()
                .filter(|adapter| standalone_adapter(adapter.id()))
                .map(|adapter| AgentInstanceConfig::new(adapter.id(), adapter.id()))
                .collect()
        } else {
            catalog.instances
        };

    let disable_ambient = inner.disable_ambient_cli_discovery;
    let project_id = parsed.project_id.as_ref().map(|id| id.0.as_str());
    let probe_futs = configs
        .into_iter()
        .filter(|cfg| cfg.enabled_for(catalog.host_defaults.as_ref(), project_id))
        .map(|cfg| async move {
            if let Some(adapter) = registry.get(&cfg.agent_id) {
                let skip_ambient_probe = disable_ambient
                    && cfg.launch_config.binary_path.is_none()
                    && matches!(
                        cfg.agent_id.as_str(),
                        crate::agents::claude::CLAUDE_ADAPTER_ID
                            | crate::agents::codex::CODEX_ADAPTER_ID
                            | crate::agents::acp::ACP_ADAPTER_ID
                    );
                let (detection, models) = if skip_ambient_probe {
                    (
                        AgentDetection {
                            available: false,
                            version: None,
                            binary_path: None,
                            auth: None,
                            reason: None,
                        },
                        Vec::new(),
                    )
                } else {
                    let (det_res, models_res) = tokio::join!(
                        adapter.detect(&cfg.launch_config),
                        adapter.passive_models(&cfg.launch_config)
                    );
                    let detection = match det_res {
                        Ok(det) => det,
                        Err(err) => {
                            debug!(
                                instance_id = %cfg.id,
                                agent_id = %cfg.agent_id,
                                error = %err,
                                "agent detect failed while building thread.draftOptions"
                            );
                            AgentDetection {
                                available: false,
                                version: None,
                                binary_path: None,
                                auth: None,
                                reason: None,
                            }
                        }
                    };

                    let models = match models_res {
                        Ok(list) => list,
                        Err(err) => {
                            debug!(
                                instance_id = %cfg.id,
                                agent_id = %cfg.agent_id,
                                error = %err,
                                "agent list_models failed while building thread.draftOptions"
                            );
                            Vec::new()
                        }
                    };
                    (detection, models)
                };

                let default_model_id = cfg
                    .default_model_id
                    .clone()
                    .filter(|s| !s.trim().is_empty() && !s.trim().eq_ignore_ascii_case("default"))
                    .or_else(|| {
                        models
                            .iter()
                            .find(|m| !m.id.eq_ignore_ascii_case("default"))
                            .map(|m| m.id.clone())
                    });

                // `build_instance_option` intentionally omits `binary_path`, `auth`, `reason`, and `config_summary`.
                let mut option = build_instance_option(
                    adapter.as_ref(),
                    cfg.id,
                    cfg.display_name,
                    &detection,
                    models,
                    default_model_id,
                );
                option.accent_color = cfg.accent_color;
                option.driver_kind = cfg
                    .launch_config
                    .extra
                    .get("driverKind")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned);
                option.preset_id = cfg.preset_id;
                option.custom_models = cfg.custom_models;
                option.hidden_models = cfg.hidden_models;
                for model in &option.custom_models {
                    if !option.models.iter().any(|m| m.id == *model) {
                        option.models.push(pigcode_protocol::AgentModelOption {
                            id: model.clone(),
                            display_name: model.clone(),
                            context_window: None,
                            efforts: Vec::new(),
                            default_effort: None,
                        });
                    }
                }
                option.auth_state = crate::capabilities::instance_auth::cli_account_state(
                    cfg.auth_state,
                    detection.auth.as_ref(),
                );
                option.for_role(DeviceRole::Mobile)
            } else {
                AgentInstanceOption {
                    driver_kind: None,
                    id: cfg.id.clone(),
                    agent_id: cfg.agent_id.clone(),
                    display_name: cfg.display_name.unwrap_or(cfg.agent_id),
                    available: false,
                    enabled: true,
                    origin: None,
                    version: None,
                    status_message: None,
                    auth_state: None,
                    auth_summary: None,
                    can_sign_in: false,
                    can_sign_out: false,
                    accent_color: cfg.accent_color,
                    preset_id: cfg.preset_id,
                    registry_id: None,
                    registry_version: None,
                    models: Vec::new(),
                    default_model_id: cfg.default_model_id,
                    custom_models: Vec::new(),
                    hidden_models: Vec::new(),
                    customized: false,
                    supported_permission_modes: Vec::new(),
                    supports_plan_mode: false,
                    config_summary: None,
                    version_info: None,
                    usage_limits: None,
                }
            }
        });
    let instances = futures_util::future::join_all(probe_futs).await;

    if let Some(defaults) = catalog.host_defaults {
        let selection = resolve_new_thread_selection(
            &instances,
            &defaults,
            parsed.project_id.as_ref().map(|id| id.0.as_str()),
            chrono::Utc::now().timestamp_millis(),
        );
        return rpc_ok(
            id,
            &ThreadDraftOptionsResult {
                instances,
                default_instance_id: selection.instance_id,
                default_model_id: selection.model_id,
                fallback_notice: selection.fallback_notice,
            },
        );
    }
    let default_instance_id = catalog
        .default_instance_id
        .filter(|target| instances.iter().any(|inst| &inst.id == target))
        .or_else(|| {
            instances
                .iter()
                .find(|inst| inst.available)
                .map(|inst| inst.id.clone())
        })
        .or_else(|| instances.first().map(|inst| inst.id.clone()));

    let result = ThreadDraftOptionsResult {
        instances,
        default_instance_id,
        default_model_id: None,
        fallback_notice: None,
    };
    rpc_ok(id, &result)
}

/// Resolves a client-provided `instance_id` against the configured catalog or directly registered
/// adapters in `AgentRegistry`.
pub(crate) fn resolve_instance(
    dispatcher: &MobileRpcDispatcher,
    requested_instance_id: &str,
    project_id: &str,
) -> Result<ResolvedInstance, RpcError> {
    let trimmed = requested_instance_id.trim();
    if trimmed.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }

    let inner = dispatcher.inner();
    let registry = inner.scheduler.registry();
    let catalog = inner
        .catalog
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let standalone = catalog.host_defaults.is_none() && catalog.instances.is_empty();
    if let Some(cfg) = catalog.instances.into_iter().find(|c| c.id == trimmed) {
        if !cfg.enabled_for(catalog.host_defaults.as_ref(), Some(project_id)) {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                "此项目未启用所选 Agent",
            ));
        }
        if !registry.contains(&cfg.agent_id) {
            return Err(RpcError::new(
                ErrorCode::AgentUnavailable,
                format!("agent adapter `{}` is unavailable", cfg.agent_id),
            ));
        }
        let mut launch_config = cfg.launch_config;
        if launch_config.instance_id.is_none() {
            launch_config.instance_id = Some(cfg.id.clone());
        }
        return Ok(ResolvedInstance {
            agent_id: cfg.agent_id,
            instance_id: cfg.id,
            launch_config,
        });
    }

    if standalone && registry.contains(trimmed) && standalone_adapter(trimmed) {
        let launch_config = AgentLaunchConfig {
            instance_id: Some(trimmed.to_owned()),
            ..AgentLaunchConfig::default()
        };
        return Ok(ResolvedInstance {
            agent_id: trimmed.to_owned(),
            instance_id: trimmed.to_owned(),
            launch_config,
        });
    }

    Err(RpcError::new(
        ErrorCode::AgentUnavailable,
        format!("agent instance `{trimmed}` is unavailable"),
    ))
}

/// Looks up any configured [`AgentLaunchConfig`] matching `instance_id` (used when `run.start`
/// inherits the thread's default instance).
pub(crate) fn lookup_launch_config(
    dispatcher: &MobileRpcDispatcher,
    instance_id: Option<&str>,
) -> Option<AgentLaunchConfig> {
    let target = instance_id?.trim();
    if target.is_empty() {
        return None;
    }
    let catalog = dispatcher
        .inner()
        .catalog
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    catalog.instances.iter().find(|c| c.id == target).map(|c| {
        let mut cfg = c.launch_config.clone();
        if cfg.instance_id.is_none() {
            cfg.instance_id = Some(c.id.clone());
        }
        cfg
    })
}
