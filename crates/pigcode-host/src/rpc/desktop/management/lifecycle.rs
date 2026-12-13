//! Reset returns a visibility decision, not a phantom disabled instance.
use super::*;
use pigcode_protocol::methods::{AgentResetParams, desktop_only};

pub(crate) async fn agent_reset(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let payload = params.ok_or_else(|| catalog::invalid("缺少重置参数"))?;
    let parsed: AgentResetParams = decode_required_params(Some(payload.clone()))?;
    let id = parsed.instance_id;
    let refs = references::References::load(inner).await?;
    command::commit(
        inner,
        desktop_only::AGENT_RESET,
        parsed.command_id,
        &payload,
        id.clone(),
        |cmd| {
            reset(inner, &id, Some(cmd), refs)?;
            Ok(())
        },
    )
    .await
}

pub(super) fn ensure_idle(inner: &DesktopRpcInner, id: &str) -> Result<(), RpcError> {
    if inner.deps.scheduler.has_active_run_for_instance(id)
        || inner.deps.instance_auth.has_pending_login(id)
    {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "此实例正在运行、排队或登录，请完成后再试",
        ));
    }
    Ok(())
}

/// Legacy clients can share an installation. A local command can also refer
/// to it directly (even through a symlink) without any registry metadata.
pub(super) fn guard_runtime_removal(
    records: &[StoredAgentInstanceConfig],
    registry_id: &str,
    target: &std::path::Path,
) -> Result<(), RpcError> {
    let canonical = target.canonicalize().ok();
    let references = |path: &std::path::Path| {
        path.starts_with(target)
            || canonical
                .as_ref()
                .is_some_and(|root| path.canonicalize().is_ok_and(|p| p.starts_with(root)))
    };
    for record in records {
        let same_registry = extract_installed_registry_info(&record.instance_id, &record.extra)
            .is_some_and(|info| info.registry_id.eq_ignore_ascii_case(registry_id));
        let command = record
            .extra
            .get("command")
            .and_then(Value::as_str)
            .map(expand_tilde_path);
        if same_registry
            || [
                record.binary_path.as_deref(),
                command.as_deref(),
                record.config_dir.as_deref(),
                record.shadow_home.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(references)
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!(
                    "实例「{}」仍在使用此程序，可以仅删除当前实例",
                    record.instance_id
                ),
            ));
        }
    }
    Ok(())
}

pub(super) fn check_account(
    records: &[StoredAgentInstanceConfig],
    id: &str,
) -> Result<(), RpcError> {
    if let Some(record) = records.iter().find(|r| r.instance_id == id) {
        catalog::require_known(record)?;
    }
    if DefaultAgentSlot::find(id).is_some()
        && !records.iter().any(|r| {
            r.instance_id == id
                && catalog::explicit_driver(r).is_some()
                && (r.config_dir.is_some() || r.shadow_home.is_some())
        })
    {
        return Err(catalog::invalid(
            "此实例跟随主机 CLI，请在该主机管理登录，或先配置独立目录",
        ));
    }
    Ok(())
}

pub(super) fn reset(
    inner: &DesktopRpcInner,
    id: &str,
    command: Option<&mut command::Commit>,
    refs: references::References,
) -> Result<Option<StoredAgentInstanceConfig>, RpcError> {
    let _lock = inner
        .agent_config_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ensure_idle(inner, id)?;
    let mut records = load_stored_instances(inner)?;
    let slot = DefaultAgentSlot::find(id);
    let previous = records
        .iter()
        .position(|r| r.instance_id == id)
        .map(|pos| records.remove(pos));
    if let Some(record) = previous.as_ref() {
        catalog::require_known(record)?;
    }
    if previous.as_ref().is_some_and(|r| !catalog::is_default(r)) {
        return Err(catalog::invalid("独立实例不能重置为默认实例"));
    }
    let restored = match slot {
        Some(slot) if slot.enabled_by_default => Some(default_agent_record(slot)),
        Some(slot) if slot.id.ends_with("-acp") => {
            let old = previous
                .as_ref()
                .ok_or_else(|| RpcError::new(ErrorCode::NotFound, "旧版实例尚未启用"))?;
            let mut record = default_agent_record(slot);
            record.enabled = old.enabled;
            records.push(record.clone());
            Some(record)
        }
        _ if previous.is_some() => {
            refs.with_settings(inner)?.guard_removal(id)?;
            None
        }
        _ => return Err(RpcError::new(ErrorCode::NotFound, "默认实例尚未添加")),
    };
    let store = &inner.deps.settings_store;
    let internal =
        |e: crate::settings::SettingsError| RpcError::new(ErrorCode::InternalError, e.to_string());
    store
        .try_update(|document| {
            document.set_typed(KEY_AGENT_INSTANCES, &records)?;
            if let Some(cmd) = command {
                cmd.result.visible = restored.is_some();
                cmd.include(document)?;
            }
            Ok(())
        })
        .map_err(internal)?;
    if let Some(old) = previous.as_ref() {
        retire(inner, old, &records);
    }
    inner.deps.agent_usage.invalidate_instance(id);
    Ok(restored)
}

/// Reset, delete and authentication only affect the selected account. A
/// driver can have several independent inventories for the same executable.
pub(super) fn invalidate_models(inner: &DesktopRpcInner, id: &str) {
    inner.deps.scheduler.registry().probes.invalidate(id);
    let identity = AgentLaunchConfig {
        instance_id: Some(id.to_owned()),
        ..Default::default()
    };
    for adapter in inner.deps.scheduler.registry().list() {
        adapter.invalidate_model_cache(Some(&identity));
    }
}

/// Only the record's own allocated directory may be removed. User paths and
/// paths still referenced by another account are left intact.
pub(super) fn retire(
    inner: &DesktopRpcInner,
    old: &StoredAgentInstanceConfig,
    other: &[StoredAgentInstanceConfig],
) {
    invalidate_models(inner, &old.instance_id);
    if let Some(id) = old.secret_slot_id.as_ref()
        && !other.iter().any(|r| r.secret_slot_id.as_ref() == Some(id))
        && let Err(err) = inner.deps.secret_store.delete_slot(id)
    {
        warn!(error=%err,"could not remove agent credential");
    }
    if let Some(id) = old.secret_env_slot_id.as_ref()
        && !other
            .iter()
            .any(|r| r.secret_env_slot_id.as_ref() == Some(id))
        && let Err(err) = inner.deps.capability_secret_store.delete_slot(id)
    {
        warn!(error=%err,"could not remove agent environment credential");
    }
    let provider = detect_instance_provider(
        &old.agent_id,
        &old.instance_id,
        extract_preset_id(&old.extra).as_deref(),
        old.binary_path.as_deref(),
        &old.extra,
    );
    let allocated = inner
        .deps
        .instance_auth
        .allocate_instance_dir(provider, &old.instance_id);
    if ![old.config_dir.as_ref(), old.shadow_home.as_ref()].contains(&Some(&allocated))
        || allocated.is_symlink()
        || allocated.parent().is_some_and(|parent| parent.is_symlink())
    {
        return;
    }
    let Ok(root) = allocated.canonicalize() else {
        return;
    };
    if other
        .iter()
        .flat_map(|record| [record.config_dir.as_ref(), record.shadow_home.as_ref()])
        .flatten()
        .any(|path| {
            path == &allocated
                || path.canonicalize().is_ok_and(|candidate| {
                    candidate.starts_with(&root) || root.starts_with(candidate)
                })
        })
    {
        return;
    }
    if let Err(err) = remove_managed_instance_dir_safely(&inner.deps.profile_dir, &allocated) {
        warn!(error=%err,"could not remove managed Agent home");
    }
}
