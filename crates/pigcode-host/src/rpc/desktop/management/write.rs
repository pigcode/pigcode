//! Both create and edit use the same patch application. A create never silently
//! turns into an edit, even when two desktops submit the same suggested ID.
use super::*;
use pigcode_protocol::methods::AgentDriver;

pub(super) fn save(
    inner: &DesktopRpcInner,
    parsed: AgentConfigureParams,
    create: Option<&command::Commit>,
    refs: references::References,
) -> Result<StoredAgentInstanceConfig, RpcError> {
    let agent_id = parsed.agent_id.trim().to_owned();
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

    let slot = DefaultAgentSlot::find(&instance_id);

    let mut parsed_patch = parse_agent_config_patch(config_map)?;
    if let Some(window) = parsed_patch.extra_patch.get_mut("autoCompactWindow") {
        if agent_id != "claude" {
            return Err(catalog::invalid("此实例不支持 Claude 自动压缩"));
        }
        if !window.is_null() {
            let number = window
                .as_str()
                .map(str::trim)
                .map(str::to_owned)
                .unwrap_or_else(|| window.to_string());
            *window = if number.is_empty() {
                Value::Null
            } else {
                let valid = number
                    .parse::<u32>()
                    .ok()
                    .filter(|n| {
                        n.to_string() == number
                            && pigcode_protocol::domain::CLAUDE_COMPACT_RANGE.contains(n)
                    })
                    .ok_or_else(|| {
                        catalog::invalid("自动压缩阈值需为 100000 至 1000000 之间的整数")
                    })?;
                serde_json::json!(valid)
            };
        }
    }
    if let Some(idle) = parsed_patch.extra_patch.get_mut("idleCompaction") {
        if agent_id != "claude" {
            return Err(catalog::invalid("此实例不支持 Claude 空闲压缩"));
        }
        if idle.as_str() == Some("default") {
            *idle = Value::Null;
        }
        if !idle.is_null()
            && serde_json::from_value::<pigcode_protocol::domain::ClaudeIdleCompaction>(
                idle.clone(),
            )
            .is_err()
        {
            return Err(catalog::invalid("不支持的空闲压缩方式"));
        }
    }
    let _lock = inner
        .agent_config_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut instances = load_stored_instances(inner)?;
    let existing = instances
        .iter()
        .find(|item| item.instance_id == instance_id);
    if let Some(record) = existing {
        catalog::require_known(record)?;
    } else if !slot.is_some_and(|s| s.enabled_by_default) {
        refs.with_settings(inner)?.guard_new_id(&instance_id)?;
        if instances
            .iter()
            .any(|r| r.instance_id.eq_ignore_ascii_case(&instance_id))
        {
            return Err(RpcError::new(ErrorCode::Conflict, "实例 ID 大小写冲突"));
        }
    }
    if create.is_some() {
        if let Some(registry) = config_map.get("registryId").and_then(Value::as_str)
            && instances
                .iter()
                .any(|row| row.extra.get("registryId").and_then(Value::as_str) == Some(registry))
        {
            return Err(RpcError::new(ErrorCode::Conflict, "这个目录项目已添加"));
        }
        if instances
            .iter()
            .any(|entry| entry.instance_id.eq_ignore_ascii_case(&instance_id))
            || DefaultAgentSlot::ALL.iter().any(|reserved| {
                reserved.id.eq_ignore_ascii_case(&instance_id)
                    && (reserved.enabled_by_default
                        || reserved.id != "antigravity"
                        || instance_id != "antigravity"
                        || config_map["driverKind"] != "antigravity")
            })
        {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("实例 ID「{instance_id}」已被占用"),
            ));
        }
    } else {
        if existing.is_none()
            && catalog::adapter_requires_instance(&agent_id)
            && !matches!(
                agent_id.as_str(),
                CLAUDE_ADAPTER_ID | CODEX_ADAPTER_ID | ACP_ADAPTER_ID
            )
        {
            return Err(catalog::invalid("请通过添加 Agent 创建此类实例"));
        }
        if ["driverKind", "sourceKind", "setupMode"]
            .iter()
            .any(|field| config_map.contains_key(*field))
        {
            return Err(catalog::invalid("不能修改实例的类型或来源"));
        }
        if let Some(record) = existing {
            if record.agent_id != agent_id {
                return Err(catalog::invalid("不能修改实例的执行器"));
            }
            if catalog::managed_codex(record)
                && config_map.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "enabled"
                            | "displayName"
                            | "accentColor"
                            | "defaultModelId"
                            | "customModels"
                            | "hiddenModels"
                    )
                })
            {
                return Err(catalog::invalid("托管账号不能更换启动程序、登录方式或目录"));
            }
            if let Some(driver) = catalog::explicit_driver(record) {
                catalog::validate_config(driver, config_map)?;
            }
        }
        if let Some(slot) = slot {
            if slot.agent_id != agent_id {
                return Err(catalog::invalid("默认实例的类型不匹配"));
            }
            if !slot.enabled_by_default
                && existing.is_none()
                && config_map.get("enabled") != Some(&Value::Bool(true))
            {
                return Err(catalog::invalid("请先添加此 Agent"));
            }
            let needs_launch_config = config_map.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "enabled"
                        | "displayName"
                        | "accentColor"
                        | "defaultModelId"
                        | "customModels"
                        | "hiddenModels"
                )
            });
            if needs_launch_config {
                let driver = AgentDriver::ALL
                    .into_iter()
                    .find(|d| d.default_id == Some(slot.id))
                    .ok_or_else(|| {
                        catalog::invalid("旧版默认实例跟随主机 CLI，请另建实例配置其他账号")
                    })?;
                catalog::validate_config(driver, config_map)?;
                parsed_patch
                    .extra_patch
                    .insert("driverKind".into(), Value::String(driver.kind.into()));
                parsed_patch
                    .extra_patch
                    .insert("sourceKind".into(), Value::String("builtin".into()));
            }
        }
    }
    let requested_preset = if agent_id == ACP_ADAPTER_ID {
        extract_preset_id(&Value::Object(parsed_patch.extra_patch.clone()))
            .and_then(|pid| find_acp_preset(&pid))
            .or_else(|| {
                if create.is_some()
                    || existing.is_some_and(|r| catalog::explicit_driver(r).is_some())
                {
                    None
                } else {
                    find_acp_preset(&instance_id).filter(|p| p.id == instance_id)
                }
            })
    } else {
        None
    };
    let existing_record = existing
        .cloned()
        .map(effective_agent_record)
        .or_else(|| slot.map(default_agent_record))
        .or_else(|| {
            requested_preset.as_ref().map(|preset| {
                let mut seeded = stored_record_from_preset(preset);
                seeded.instance_id = instance_id.clone();
                seeded
            })
        });

    let mut staged = StagedSecrets::new(inner);
    let secret_slot_id = staged.api_key(existing_record.as_ref(), parsed_patch.api_key_update)?;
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

    let mut config_dir = parsed_patch
        .config_dir
        .apply(existing_record.as_ref().and_then(|r| r.config_dir.clone()));

    let mut shadow_home = parsed_patch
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

    let launch_args = match parsed_patch.launch_args {
        FieldPatch::Keep => existing_record
            .as_ref()
            .map(|r| r.launch_args.clone())
            .unwrap_or_default(),
        FieldPatch::Clear => Vec::new(),
        FieldPatch::Set(args) => args,
    };
    if agent_id == "pi" {
        crate::agents::pi::validate_args(&launch_args)
            .map_err(|e| catalog::invalid(e.to_string()))?;
    }
    // Store launch arguments exclusively in `stored.launch_args` (never duplicating them into
    // `extra["args"]`, which would concatenate duplicate subcommands such as `acp acp`).
    if parsed_patch.args_updated || !launch_args.is_empty() {
        merged_extra.remove("args");
    }

    let mut env = match parsed_patch.env {
        FieldPatch::Keep => existing_record
            .as_ref()
            .map(|r| r.env.clone())
            .unwrap_or_default(),
        FieldPatch::Clear => BTreeMap::new(),
        FieldPatch::Set(map) => map,
    };

    let (secret_env_slot_id, secret_env_keys) = staged.environment(
        existing_record.as_ref(),
        parsed_patch.secret_env_update,
        &mut env,
        &mut merged_extra,
    )?;

    // An empty path resets these drivers to their native CLI, never bare ACP.
    let binary_path =
        binary_path.or_else(
            || match merged_extra.get("driverKind").and_then(Value::as_str) {
                Some("kiro") => Some(PathBuf::from("kiro-cli")),
                Some("fx") => Some(PathBuf::from("fx")),
                _ => None,
            },
        );
    let extra_value = Value::Object(merged_extra);
    let provider = detect_instance_provider(
        &agent_id,
        &instance_id,
        extract_preset_id(&extra_value).as_deref(),
        binary_path.as_deref(),
        &extra_value,
    );

    // Auto-allocate Host-managed isolated directories under `<profileDir>/instances/<provider>/<slug>`
    // when requested via `isolatedProfile: true`, Codex `useShadowHome: true`, or when switching
    // Antigravity to non-personal auth modes / API keys without an explicit `configDir`.
    if parsed_patch.isolated_profile == Some(true) && config_dir.is_none() {
        config_dir = Some(
            inner
                .deps
                .instance_auth
                .allocate_instance_dir(provider, &instance_id),
        );
    }
    if parsed_patch.use_shadow_home == Some(true)
        && provider == InstanceProviderKind::Codex
        && shadow_home.is_none()
    {
        shadow_home = Some(
            inner
                .deps
                .instance_auth
                .allocate_instance_dir(InstanceProviderKind::Codex, &instance_id),
        );
    }
    if provider == InstanceProviderKind::Antigravity && config_dir.is_none() {
        let auth_method = extra_value
            .as_object()
            .and_then(|o| o.get("authMethodId"))
            .and_then(Value::as_str)
            .map(str::trim);
        let non_personal_mode = matches!(
            auth_method,
            Some("gemini-api-key" | "agent-platform" | "oauth-business")
        );
        let has_google_secret_key = secret_env_keys
            .iter()
            .any(|k| k == "GEMINI_API_KEY" || k == "GOOGLE_API_KEY")
            || env
                .get("GEMINI_API_KEY")
                .is_some_and(|v| !v.trim().is_empty())
            || env
                .get("GOOGLE_API_KEY")
                .is_some_and(|v| !v.trim().is_empty())
            || secret_slot_id.is_some();
        if non_personal_mode || has_google_secret_key {
            config_dir = Some(
                inner
                    .deps
                    .instance_auth
                    .allocate_instance_dir(InstanceProviderKind::Antigravity, &instance_id),
            );
        }
    }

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

    let record = StoredAgentInstanceConfig {
        instance_id: instance_id.clone(),
        agent_id: agent_id.clone(),
        display_name,
        enabled,
        accent_color,
        binary_path,
        config_dir,
        shadow_home,
        gcp_project,
        gcp_location,
        launch_args,
        env,
        default_model_id,
        custom_models,
        hidden_models,
        secret_slot_id,
        secret_env_slot_id,
        secret_env_keys,
        extra: extra_value,
        extensions: existing_record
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

    inner
        .deps
        .settings_store
        .try_update(|doc| {
            doc.set_typed(KEY_AGENT_INSTANCES, &instances)?;
            if let Some(cmd) = create {
                cmd.include(doc)?;
            }
            Ok(())
        })
        .map_err(internal)?;
    staged.committed(existing_record.as_ref(), &instances);
    if existing_record.as_ref().is_none_or(|r| {
        r.binary_path != record.binary_path
            || r.config_dir != record.config_dir
            || r.shadow_home != record.shadow_home
            || r.gcp_project != record.gcp_project
            || r.gcp_location != record.gcp_location
            || r.launch_args != record.launch_args
            || r.env != record.env
            || r.secret_slot_id != record.secret_slot_id
            || r.secret_env_slot_id != record.secret_env_slot_id
            || r.extra != record.extra
    }) {
        lifecycle::invalidate_models(inner, &instance_id);
    }
    Ok(record)
}

fn internal(error: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::InternalError, error.to_string())
}

// Write new secrets under fresh identifiers. Before the atomic settings rename
// Drop rolls these back. After the rename Drop only retires superseded slots.
pub(super) struct StagedSecrets<'a> {
    inner: &'a DesktopRpcInner,
    api: Option<String>,
    env: Option<String>,
}

impl<'a> StagedSecrets<'a> {
    pub(super) fn new(inner: &'a DesktopRpcInner) -> Self {
        Self {
            inner,
            api: None,
            env: None,
        }
    }

    pub(super) fn environment(
        &mut self,
        existing: Option<&StoredAgentInstanceConfig>,
        update: SecretEnvUpdate,
        env: &mut BTreeMap<String, String>,
        merged_extra: &mut Map<String, Value>,
    ) -> Result<(Option<String>, Vec<String>), RpcError> {
        // Older desktops and registry manifests may still use plain env. Never
        // overwrite a sealed value with an older, shadowed one when converting it.
        let mut legacy = existing.map(legacy_env_secrets).unwrap_or_default();
        if let Some(extra_env) = merged_extra.get_mut("env").and_then(Value::as_object_mut) {
            extra_env.retain(|key, _| !legacy.contains_key(key));
        }
        env.retain(|key, value| {
            if pigcode_protocol::credentials::is_agent_secret_env_key(key) {
                legacy.insert(key.clone(), value.clone());
                false
            } else {
                true
            }
        });
        let (id, keys) = self.secret_env(existing, update, legacy)?;
        env.retain(|key, _| !keys.contains(key));
        Ok((id, keys))
    }

    fn api_key(
        &mut self,
        existing: Option<&StoredAgentInstanceConfig>,
        update: ApiKeyUpdate,
    ) -> Result<Option<String>, RpcError> {
        match update {
            ApiKeyUpdate::Preserve => Ok(existing.and_then(|r| r.secret_slot_id.clone())),
            ApiKeyUpdate::Clear => Ok(None),
            ApiKeyUpdate::Set(key) => {
                let id = Uuid::new_v4().to_string();
                self.inner
                    .deps
                    .secret_store
                    .seal_slot_str(&id, &key)
                    .map_err(internal)?;
                self.api = Some(id.clone());
                Ok(Some(id))
            }
        }
    }

    fn secret_env(
        &mut self,
        existing: Option<&StoredAgentInstanceConfig>,
        update: SecretEnvUpdate,
        legacy: BTreeMap<String, String>,
    ) -> Result<(Option<String>, Vec<String>), RpcError> {
        let previous = existing.and_then(|r| r.secret_env_slot_id.as_deref());
        let patch = match update {
            SecretEnvUpdate::Preserve if legacy.is_empty() => {
                return Ok((
                    previous.map(str::to_owned),
                    existing
                        .map(|r| r.secret_env_keys.clone())
                        .unwrap_or_default(),
                ));
            }
            SecretEnvUpdate::Preserve => BTreeMap::new(),
            SecretEnvUpdate::Clear => return Ok((None, Vec::new())),
            SecretEnvUpdate::Patch(patch) => patch,
        };
        let store = &self.inner.deps.capability_secret_store;
        let mut merged = match previous {
            Some(id) => store.unseal_map(id).map_err(internal)?,
            None => BTreeMap::new(),
        };
        for (key, value) in legacy {
            merged.entry(key).or_insert(value);
        }
        for (key, value) in patch {
            if let Some(value) = value {
                merged.insert(key, value);
            } else {
                merged.remove(&key);
            }
        }
        if merged.is_empty() {
            return Ok((None, Vec::new()));
        }
        let id = format!("agent-env-{}", Uuid::new_v4().simple());
        store.seal_map(&id, &merged).map_err(internal)?;
        self.env = Some(id.clone());
        Ok((Some(id), merged.into_keys().collect()))
    }

    pub(super) fn committed(
        &mut self,
        existing: Option<&StoredAgentInstanceConfig>,
        instances: &[StoredAgentInstanceConfig],
    ) {
        self.api = existing
            .and_then(|r| r.secret_slot_id.clone())
            .filter(|id| {
                !instances
                    .iter()
                    .any(|r| r.secret_slot_id.as_ref() == Some(id))
            });
        self.env = existing
            .and_then(|r| r.secret_env_slot_id.clone())
            .filter(|id| {
                !instances
                    .iter()
                    .any(|r| r.secret_env_slot_id.as_ref() == Some(id))
            });
    }
}

impl Drop for StagedSecrets<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.api.as_ref()
            && let Err(err) = self.inner.deps.secret_store.delete_slot(id)
        {
            warn!(error=%err,"failed to retire agent credential");
        }
        if let Some(id) = self.env.as_ref()
            && let Err(err) = self.inner.deps.capability_secret_store.delete_slot(id)
        {
            warn!(error=%err,"failed to retire agent environment credential");
        }
    }
}
