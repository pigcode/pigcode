//! Desktop capability plugin RPC handlers (RFC 05): MCP CRUD, discovery, live probing,
//! JSON/external import, and `HostEvent::CapabilitiesChanged` broadcasting.

use std::path::PathBuf;
use std::sync::Arc;

use pigcode_protocol::domain::{
    CapabilityChangeKind, HostEvent, McpServerScope, ProjectId, SkillScope,
};
use pigcode_protocol::methods::{
    AccountDeleteParams, AccountListParams, AccountRenameParams, AccountSelectParams,
    AccountSignInCancelParams, AccountSignInStartParams, AccountSignInStatusParams,
    AccountUpsertApiGatewayParams, AcpRegistryInstallParams, AcpRegistryInstallResult,
    AcpRegistryListParams, AcpRegistryUninstallParams, AcpRegistryUninstallResult, McpDeleteParams,
    McpDeleteResult, McpImportParams, McpListParams, McpProbeParams, McpProbeResult,
    McpToggleParams, McpToggleResult, McpUpsertParams, McpUpsertResult, SkillDeleteParams,
    SkillDeleteResult, SkillImportParams, SkillListParams, SkillReadParams, SkillToggleParams,
    SkillToggleResult, SkillUpsertParams, SkillUpsertResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::agents::acp::{ACP_ADAPTER_ID, probe_acp_launch};
use crate::capabilities::{AccountError, AcpRegistryError, McpError, SkillError};

use super::management;
use super::{
    DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params, encode_result,
    map_storage_error,
};

async fn resolve_optional_project_root(
    inner: &DesktopRpcInner,
    project_id: Option<&ProjectId>,
    require_exists: bool,
) -> Result<Option<PathBuf>, RpcError> {
    let Some(pid) = project_id else {
        return Ok(None);
    };
    let project = inner
        .deps
        .storage
        .get_project(pid.clone())
        .await
        .map_err(map_storage_error)?;
    match project {
        Some(p) => Ok(p.root_path.map(PathBuf::from)),
        None if require_exists => Err(RpcError::new(
            ErrorCode::NotFound,
            format!("project not found: {}", pid.0),
        )),
        None => Ok(None),
    }
}

pub(crate) fn map_mcp_error(err: McpError) -> RpcError {
    let code = match &err {
        McpError::InvalidParams(_) => ErrorCode::InvalidParams,
        McpError::NotFound(_) => ErrorCode::NotFound,
        McpError::Conflict(_) => ErrorCode::Conflict,
        McpError::Settings(_) | McpError::Infra(_) => ErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

pub(crate) async fn mcp_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpListParams = decode_optional_params(params)?;
    let project_root =
        resolve_optional_project_root(inner, parsed.project_id.as_ref(), false).await?;
    let result = inner
        .deps
        .mcp_manager
        .list(parsed.project_id.as_ref(), project_root.as_deref(), false)
        .map_err(map_mcp_error)?;
    encode_result(&result)
}

pub(crate) async fn mcp_upsert(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpUpsertParams = decode_required_params(params)?;
    let changed_project_id = match &parsed.scope {
        McpServerScope::Global {} => None,
        McpServerScope::Project { project_id } => {
            let _ = resolve_optional_project_root(inner, Some(project_id), true).await?;
            Some(project_id.clone())
        }
    };

    let server = inner
        .deps
        .mcp_manager
        .upsert(parsed)
        .map_err(map_mcp_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Mcp,
        project_id: changed_project_id,
    });
    encode_result(&McpUpsertResult { server })
}

pub(crate) async fn mcp_toggle(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpToggleParams = decode_required_params(params)?;
    let project_root =
        resolve_optional_project_root(inner, parsed.project_id.as_ref(), false).await?;
    let changed_project_id = parsed.project_id.clone();

    let server = inner
        .deps
        .mcp_manager
        .toggle(parsed, project_root.as_deref())
        .map_err(map_mcp_error)?;
    let event_project_id = match &server.scope {
        McpServerScope::Project { project_id } => Some(project_id.clone()),
        McpServerScope::Global {} => changed_project_id,
    };
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Mcp,
        project_id: event_project_id,
    });
    encode_result(&McpToggleResult { server })
}

pub(crate) async fn mcp_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpDeleteParams = decode_required_params(params)?;
    let deleted = inner
        .deps
        .mcp_manager
        .delete(&parsed.id)
        .map_err(map_mcp_error)?;
    if deleted {
        inner.emit_host_event(HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Mcp,
            project_id: None,
        });
    }
    encode_result(&McpDeleteResult { deleted })
}

pub(crate) async fn mcp_probe(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpProbeParams = decode_required_params(params)?;
    let project_root =
        resolve_optional_project_root(inner, parsed.project_id.as_ref(), false).await?;
    let probe = inner
        .deps
        .mcp_manager
        .probe(
            &parsed.id,
            parsed.project_id.as_ref(),
            project_root.as_deref(),
            Some(&inner.deps.process_tree),
        )
        .await
        .map_err(map_mcp_error)?;
    encode_result(&McpProbeResult {
        id: parsed.id,
        probe,
    })
}

pub(crate) async fn mcp_import(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: McpImportParams = decode_required_params(params)?;
    let (changed_project_id, project_root) = match &parsed.scope {
        McpServerScope::Global {} => (None, None),
        McpServerScope::Project { project_id } => {
            let root = resolve_optional_project_root(inner, Some(project_id), true).await?;
            (Some(project_id.clone()), root)
        }
    };

    let result = inner
        .deps
        .mcp_manager
        .import(parsed, project_root.as_deref())
        .map_err(map_mcp_error)?;
    if !result.imported.is_empty() {
        inner.emit_host_event(HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Mcp,
            project_id: changed_project_id,
        });
    }
    encode_result(&result)
}

// ---------------------------------------------------------------------------
// Slice 2: Skills Capability RPC Handlers (RFC 05 §3)
// ---------------------------------------------------------------------------

pub(crate) fn map_skill_error(err: SkillError) -> RpcError {
    let code = match &err {
        SkillError::InvalidParams(_)
        | SkillError::Disabled { .. }
        | SkillError::SecurityViolation(_)
        | SkillError::LimitExceeded(_) => ErrorCode::InvalidParams,
        SkillError::NotFound(_) => ErrorCode::NotFound,
        SkillError::Conflict(_) => ErrorCode::Conflict,
        SkillError::Settings(_) | SkillError::Config(_) | SkillError::Io { .. } => {
            ErrorCode::InternalError
        }
    };
    RpcError::new(code, err.to_string())
}

fn infer_project_id_from_skill_id(id: &str) -> Option<ProjectId> {
    let rest = id
        .strip_prefix("project-agents:")
        .or_else(|| id.strip_prefix("project-claude:"))?;
    let (pid, _) = rest.split_once(':')?;
    let trimmed = pid.trim();
    (!trimmed.is_empty()).then(|| ProjectId(trimmed.to_owned()))
}

pub(crate) async fn skill_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: SkillListParams = decode_optional_params(params)?;
    let project_root =
        resolve_optional_project_root(inner, parsed.project_id.as_ref(), false).await?;
    let result = inner
        .deps
        .skills_manager
        .list(parsed.project_id.as_ref(), project_root.as_deref(), false)
        .map_err(map_skill_error)?;
    encode_result(&result)
}

pub(crate) async fn skill_read(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: SkillReadParams = decode_required_params(params)?;
    let effective_pid = parsed
        .project_id
        .clone()
        .or_else(|| infer_project_id_from_skill_id(&parsed.id));
    let project_root = resolve_optional_project_root(inner, effective_pid.as_ref(), false).await?;
    let result = inner
        .deps
        .skills_manager
        .read(&parsed.id, effective_pid.as_ref(), project_root.as_deref())
        .map_err(map_skill_error)?;
    encode_result(&result)
}

pub(crate) async fn skill_upsert(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: SkillUpsertParams = decode_required_params(params)?;
    let (changed_project_id, project_root) = match &parsed.scope {
        SkillScope::Global {} => (None, None),
        SkillScope::Project { project_id } => {
            let root = resolve_optional_project_root(inner, Some(project_id), true).await?;
            (Some(project_id.clone()), root)
        }
    };

    let skill = inner
        .deps
        .skills_manager
        .upsert(parsed, project_root.as_deref())
        .map_err(map_skill_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Skills,
        project_id: changed_project_id,
    });
    encode_result(&SkillUpsertResult { skill })
}

pub(crate) async fn skill_toggle(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let mut parsed: SkillToggleParams = decode_required_params(params)?;
    if parsed.project_id.is_none() {
        parsed.project_id = infer_project_id_from_skill_id(&parsed.id);
    }
    let project_root =
        resolve_optional_project_root(inner, parsed.project_id.as_ref(), false).await?;
    let changed_project_id = parsed.project_id.clone();

    let skill = inner
        .deps
        .skills_manager
        .toggle(parsed, project_root.as_deref())
        .map_err(map_skill_error)?;
    let event_project_id = match &skill.scope {
        SkillScope::Project { project_id } => Some(project_id.clone()),
        SkillScope::Global {} => changed_project_id,
    };
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Skills,
        project_id: event_project_id,
    });
    encode_result(&SkillToggleResult { skill })
}

pub(crate) async fn skill_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: SkillDeleteParams = decode_required_params(params)?;
    let effective_pid = parsed
        .project_id
        .clone()
        .or_else(|| infer_project_id_from_skill_id(&parsed.id));
    let project_root = resolve_optional_project_root(inner, effective_pid.as_ref(), false).await?;

    let deleted = inner
        .deps
        .skills_manager
        .delete(&parsed.id, effective_pid.as_ref(), project_root.as_deref())
        .map_err(map_skill_error)?;
    if deleted {
        inner.emit_host_event(HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Skills,
            project_id: effective_pid,
        });
    }
    encode_result(&SkillDeleteResult { deleted })
}

pub(crate) async fn skill_import(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: SkillImportParams = decode_required_params(params)?;
    let source_pid = parsed.project_id.clone().or_else(|| {
        parsed
            .source_skill_id
            .as_deref()
            .and_then(infer_project_id_from_skill_id)
    });
    let source_project_root =
        resolve_optional_project_root(inner, source_pid.as_ref(), false).await?;
    let (target_project_id, target_project_root) = match &parsed.target_scope {
        SkillScope::Global {} => (None, None),
        SkillScope::Project { project_id } => {
            let root = resolve_optional_project_root(inner, Some(project_id), true).await?;
            (Some(project_id.clone()), root)
        }
    };

    let result = inner
        .deps
        .skills_manager
        .import(
            parsed,
            source_project_root.as_deref(),
            target_project_root.as_deref(),
        )
        .map_err(map_skill_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Skills,
        project_id: target_project_id,
    });
    encode_result(&result)
}

// ---------------------------------------------------------------------------
// Slice 3: Official ACP Registry RPC Handlers (RFC 05 §4.2)
// ---------------------------------------------------------------------------

pub(crate) fn map_acp_registry_error(err: AcpRegistryError) -> RpcError {
    let code = match &err {
        AcpRegistryError::InvalidParams(_)
        | AcpRegistryError::UnsupportedPlatform { .. }
        | AcpRegistryError::InsecureUrl(_)
        | AcpRegistryError::IntegrityCheckFailed(_)
        | AcpRegistryError::UnsafeArchive(_) => ErrorCode::InvalidParams,
        AcpRegistryError::NotFound(_) => ErrorCode::NotFound,
        AcpRegistryError::RuntimeUnavailable(_) => ErrorCode::AgentUnavailable,
        AcpRegistryError::Fetch(_)
        | AcpRegistryError::Archive(_)
        | AcpRegistryError::Config(_)
        | AcpRegistryError::Infra(_)
        | AcpRegistryError::Io { .. } => ErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

pub(crate) async fn acp_registry_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AcpRegistryListParams = decode_optional_params(params)?;
    let installed = management::load_installed_registry_infos(inner)?;
    let result = inner
        .deps
        .acp_registry
        .list(parsed.force_refresh, &installed)
        .await
        .map_err(map_acp_registry_error)?;
    encode_result(&result)
}

pub(crate) async fn acp_registry_install(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AcpRegistryInstallParams = decode_required_params(params)?;
    let Some(adapter) = inner.deps.scheduler.registry().get(ACP_ADAPTER_ID) else {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            "ACP adapter is not registered on this host",
        ));
    };

    let installed = inner
        .deps
        .acp_registry
        .install(&parsed.registry_id)
        .await
        .map_err(map_acp_registry_error)?;

    let (stored, launch_cfg) = management::upsert_registry_installed_instance(
        inner,
        &installed,
        parsed.instance_id,
        parsed.display_name,
    )?;

    let probe = probe_acp_launch(&launch_cfg, None, None).await;
    let instance =
        management::build_probed_stored_option(inner, adapter.as_ref(), &stored, &launch_cfg).await;

    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });

    encode_result(&AcpRegistryInstallResult { instance, probe })
}

pub(crate) async fn acp_registry_uninstall(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AcpRegistryUninstallParams = decode_required_params(params)?;
    let (uninstalled, removed_files) =
        management::delete_agent_instance_inner(inner, &parsed.instance_id, parsed.remove_files)?;
    encode_result(&AcpRegistryUninstallResult {
        uninstalled,
        removed_files,
    })
}

// ---------------------------------------------------------------------------
// RFC 06: AI Provider Account Pool RPC Handlers (Desktop-only)
// ---------------------------------------------------------------------------

pub(crate) fn map_account_error(err: AccountError) -> RpcError {
    let code = match &err {
        AccountError::InvalidParams(_) => ErrorCode::InvalidParams,
        AccountError::NotFound(_) => ErrorCode::NotFound,
        AccountError::CliUnavailable(_) => ErrorCode::AgentUnavailable,
        AccountError::Settings(_)
        | AccountError::Infra(_)
        | AccountError::Config(_)
        | AccountError::Io { .. } => ErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

pub(crate) async fn account_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AccountListParams = decode_optional_params(params)?;
    let result = inner
        .deps
        .account_manager
        .list(parsed.family)
        .await
        .map_err(map_account_error)?;
    encode_result(&result)
}

pub(crate) async fn account_select(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AccountSelectParams = decode_required_params(params)?;
    let result = inner
        .deps
        .account_manager
        .select(parsed)
        .await
        .map_err(map_account_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&result)
}

pub(crate) async fn account_sign_in_start(
    inner: &Arc<DesktopRpcInner>,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AccountSignInStartParams = decode_required_params(params)?;
    let inner_cb = Arc::clone(inner);
    let result = inner
        .deps
        .account_manager
        .sign_in_start(
            parsed,
            Some(Arc::new(move || {
                inner_cb.emit_host_event(HostEvent::CapabilitiesChanged {
                    kind: CapabilityChangeKind::Agents,
                    project_id: None,
                });
            })),
        )
        .await
        .map_err(map_account_error)?;
    encode_result(&result)
}

pub(crate) fn account_sign_in_status(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AccountSignInStatusParams = decode_required_params(params)?;
    let result = inner
        .deps
        .account_manager
        .sign_in_status(&parsed.login_session_id)
        .map_err(map_account_error)?;
    encode_result(&result)
}

pub(crate) async fn account_sign_in_cancel(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AccountSignInCancelParams = decode_required_params(params)?;
    let result = inner
        .deps
        .account_manager
        .sign_in_cancel(parsed)
        .await
        .map_err(map_account_error)?;
    encode_result(&result)
}

pub(crate) async fn account_upsert_api_gateway(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: AccountUpsertApiGatewayParams = decode_required_params(params)?;
    let result = inner
        .deps
        .account_manager
        .upsert_api_gateway(parsed)
        .await
        .map_err(map_account_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&result)
}

pub(crate) fn account_rename(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AccountRenameParams = decode_required_params(params)?;
    let result = inner
        .deps
        .account_manager
        .rename(parsed)
        .map_err(map_account_error)?;
    inner.emit_host_event(HostEvent::CapabilitiesChanged {
        kind: CapabilityChangeKind::Agents,
        project_id: None,
    });
    encode_result(&result)
}

pub(crate) async fn account_delete(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AccountDeleteParams = decode_required_params(params)?;
    let target_account_id = parsed.account_id.trim().to_owned();
    let result = inner
        .deps
        .account_manager
        .delete(parsed)
        .await
        .map_err(map_account_error)?;
    if result.deleted {
        management::unbind_deleted_account_from_instances(inner, &target_account_id)?;
        inner.emit_host_event(HostEvent::CapabilitiesChanged {
            kind: CapabilityChangeKind::Agents,
            project_id: None,
        });
    }
    encode_result(&result)
}
