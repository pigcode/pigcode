//! Catalog reads never install software, inspect credentials, or probe a CLI.
use super::{DesktopRpcInner, RpcResult, encode_result, load_stored_instances};
use crate::agents::codex::managed;
use pigcode_protocol::methods::{AgentCatalogResult, AgentDriver};
use std::collections::BTreeSet;

pub(super) fn supported_drivers(inner: &DesktopRpcInner) -> impl Iterator<Item = AgentDriver> + '_ {
    AgentDriver::ALL
        .into_iter()
        .filter(|driver| inner.deps.scheduler.registry().contains(driver.adapter))
}

pub(crate) async fn agent_catalog(inner: &DesktopRpcInner) -> RpcResult {
    let drivers = supported_drivers(inner)
        .map(|driver| {
            let mut info = driver.info();
            if driver.kind == "codex" && !managed::supported() {
                info.auth_modes.retain(|mode| mode != "managed");
            }
            info
        })
        .collect();
    let mut reserved = BTreeSet::from(["codex".to_owned(), "claude".to_owned()]);
    let references = super::references::References::load(inner)
        .await?
        .with_settings(inner)?
        .into_list();
    reserved.extend(references.iter().map(|row| row.instance_id.clone()));
    let mut unsupported_instance_ids = Vec::new();
    for row in load_stored_instances(inner)? {
        if !known_definition(&row) || !inner.deps.scheduler.registry().contains(&row.agent_id) {
            unsupported_instance_ids.push(row.instance_id.clone());
        }
        reserved.insert(row.instance_id);
    }
    encode_result(&AgentCatalogResult {
        references,
        unsupported_instance_ids,
        supports_project_availability: true,
        version: 1,
        drivers,
        reserved_instance_ids: reserved.into_iter().collect(),
    })
}

use super::{StoredAgentInstanceConfig, command, decode_required_params, write};
use pigcode_protocol::domain::DefaultAgentSlot;
use pigcode_protocol::{
    methods::{AgentConfigureParams, AgentCreateParams, desktop_only, valid_new_instance_id},
    rpc::{ErrorCode, RpcError},
};
use serde_json::{Map, Value, json};

pub(super) fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(ErrorCode::InvalidParams, message)
}

pub(super) fn explicit_driver(record: &StoredAgentInstanceConfig) -> Option<AgentDriver> {
    AgentDriver::find(record.extra.get("driverKind")?.as_str()?)
        .filter(|driver| driver.adapter == record.agent_id)
}

pub(crate) fn known_definition(record: &StoredAgentInstanceConfig) -> bool {
    record.extra.get("driverKind").is_none() || explicit_driver(record).is_some()
}

pub(super) fn require_known(record: &StoredAgentInstanceConfig) -> Result<(), RpcError> {
    if !known_definition(record) {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            "当前主机缺少此实例的驱动，已保留原配置",
        ));
    }
    Ok(())
}

pub(super) fn managed_codex(record: &StoredAgentInstanceConfig) -> bool {
    explicit_driver(record).is_some_and(|driver| driver.kind == "codex")
        && record.extra.get("setupMode").and_then(Value::as_str) == Some("managed")
}

pub(super) fn is_default(record: &StoredAgentInstanceConfig) -> bool {
    if let Some(driver) = explicit_driver(record) {
        driver.default_id == Some(&record.instance_id)
    } else {
        DefaultAgentSlot::find(&record.instance_id).is_some_and(|s| s.agent_id == record.agent_id)
    }
}

pub(crate) fn adapter_requires_instance(id: &str) -> bool {
    AgentDriver::ALL.iter().any(|d| d.adapter == id)
}

pub(super) fn validate_config(
    driver: AgentDriver,
    values: &Map<String, Value>,
) -> Result<(), RpcError> {
    for key in values.keys() {
        let accepted = match key.as_str() {
            "binaryPath" | "env" | "secretEnv" | "defaultModelId" | "customModels"
            | "hiddenModels" | "accentColor" | "displayName" | "enabled" => true,
            "configDir" | "isolatedProfile" => matches!(
                driver.kind,
                "codex" | "claudeAgent" | "antigravity" | "opencode" | "pi"
            ),
            "launchArgs" | "args" => {
                matches!(driver.kind, "codex" | "claudeAgent" | "pi" | "acpRegistry")
            }
            "serverUrl" => driver.kind == "opencode",
            "idleCompaction" | "autoCompactWindow" => driver.kind == "claudeAgent",
            "command" | "liveOnly" => driver.kind == "acpRegistry",
            "shadowHome" | "useShadowHome" | "setupMode" => driver.kind == "codex",
            "apiKey" => matches!(driver.kind, "codex" | "claudeAgent" | "antigravity"),
            "authMethodId" => matches!(
                driver.kind,
                "antigravity" | "codex" | "claudeAgent" | "acpRegistry"
            ),
            "gcpProject" | "gcpLocation" => driver.kind == "antigravity",
            _ => false,
        };
        if !accepted {
            return Err(invalid(format!("{} 不支持配置项 {key}", driver.label)));
        }
    }
    if let Some(value) = values.get("serverUrl")
        && !value.is_null()
    {
        let url = value
            .as_str()
            .ok_or_else(|| invalid("服务 URL 必须是字符串"))?;
        if !url.trim().is_empty() {
            crate::agents::opencode::validate_url(url).map_err(|_| {
                invalid("服务 URL 需使用 HTTP 或 HTTPS，不能包含账号、密码、查询参数或片段")
            })?;
        }
    }
    if let Some(Value::Object(env)) = values.get("env") {
        for key in env.keys() {
            if key.trim().is_empty() || key.contains(['=', '\0']) {
                return Err(invalid("环境变量名称无效"));
            }
            if matches!(
                key.as_str(),
                "GEMINI_API_KEY"
                    | "GOOGLE_API_KEY"
                    | "OPENAI_API_KEY"
                    | "ANTHROPIC_API_KEY"
                    | "ANTHROPIC_AUTH_TOKEN"
                    | "OPENCODE_SERVER_PASSWORD"
                    | "CURSOR_API_KEY"
                    | "META_API_KEY"
                    | "KIRO_API_KEY"
            ) {
                return Err(invalid(format!("{key} 必须使用密钥变量")));
            }
        }
    }
    if driver.kind == "antigravity"
        && let Some(mode) = values.get("authMethodId").and_then(Value::as_str)
        && !driver.auth_modes.contains(&mode)
    {
        return Err(invalid("不支持的 Antigravity 登录方式"));
    }
    Ok(())
}

pub(crate) async fn agent_create(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let payload = params.ok_or_else(|| invalid("缺少实例配置"))?;
    let parsed: AgentCreateParams = decode_required_params(Some(payload.clone()))?;
    if !valid_new_instance_id(&parsed.instance_id) {
        return Err(invalid(
            "实例 ID 需以英文字母开头，仅允许英文字母、数字、下划线和短横线，最长 64 个字符",
        ));
    }
    let _install_guard = if parsed.source.kind == "registry" {
        Some(inner.prepared_agents.installing.lock().await)
    } else {
        None
    };
    let command_id = parsed.command_id.clone();
    let refs = super::references::References::load(inner).await?;
    command::commit(
        inner,
        desktop_only::AGENT_CREATE,
        command_id,
        &payload,
        parsed.instance_id.clone(),
        |cmd| {
            let driver = supported_drivers(inner)
                .find(|d| d.kind == parsed.driver_kind)
                .ok_or_else(|| {
                    RpcError::new(ErrorCode::AgentUnavailable, "当前主机不支持所选 Agent 类型")
                })?;
            let mut config = match parsed.config {
                Value::Object(v) => v,
                Value::Null => Map::new(),
                _ => return Err(invalid("实例配置必须为对象")),
            };
            if parsed.source.kind != "registry" && parsed.source.prepared_id.is_some() {
                return Err(invalid("此来源不支持安装标识"));
            }
            validate_config(driver, &config)?;
            match (parsed.source.kind.as_str(), driver.kind) {
                ("builtin", "acpRegistry") => return Err(invalid("请选择 ACP 来源")),
                ("builtin", "codex") => match config.get("setupMode").map(Value::as_str) {
                    Some(Some("managed")) => {
                        if config.len() != 1 {
                            return Err(invalid("托管账号只使用主机准备的 Codex 和独立登录目录"));
                        }
                        let binary = managed::binary(&inner.deps.profile_dir)
                            .ok_or_else(|| invalid("此主机暂不支持托管 Codex"))?;
                        config.insert("binaryPath".into(), json!(binary));
                        config.insert("isolatedProfile".into(), json!(true));
                    }
                    None | Some(Some("existing")) => {
                        config.insert("setupMode".into(), json!("existing"));
                    }
                    _ => return Err(invalid("不支持的 Codex 安装方式")),
                },
                ("builtin", "antigravity") => {
                    let project = config
                        .get("gcpProject")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    let secret = |key: &str| {
                        config
                            .get("secretEnv")
                            .and_then(|env| env.get(key))
                            .and_then(Value::as_str)
                            .is_some_and(|v| !v.trim().is_empty())
                    };
                    match config.get("authMethodId").and_then(Value::as_str) {
                        Some("oauth-business") if !project => {
                            return Err(invalid("请填写 Gemini Enterprise 的 GCP 项目 ID"));
                        }
                        Some("agent-platform") if !project && !secret("GOOGLE_API_KEY") => {
                            return Err(invalid("请提供 GOOGLE_API_KEY 或 GCP 项目 ID"));
                        }
                        Some("gemini-api-key")
                            if !secret("GEMINI_API_KEY")
                                && config
                                    .get("apiKey")
                                    .and_then(Value::as_str)
                                    .is_none_or(|s| s.trim().is_empty()) =>
                        {
                            return Err(invalid("请提供 GEMINI_API_KEY"));
                        }
                        _ => {}
                    }
                    config.insert("presetId".into(), json!("antigravity-acp"));
                    config.insert("isolatedProfile".into(), json!(true));
                    config
                        .entry("authMethodId")
                        .or_insert(json!("oauth-personal"));
                }
                ("builtin", "kiro" | "fx") => {
                    let (program, default_args) = if driver.kind == "kiro" {
                        (
                            "kiro-cli",
                            json!(["acp", "--agent-engine=v3", "--auth-method=cli"]),
                        )
                    } else {
                        ("fx", json!(["acp"]))
                    };
                    config.entry("binaryPath").or_insert(json!(program));
                    config.insert("args".into(), default_args);
                }
                ("builtin", "cursor") => {
                    config.insert("isolatedProfile".into(), json!(true));
                }
                ("builtin", _) => {}
                ("registry", "acpRegistry") => {
                    if !config.is_empty() {
                        return Err(invalid("请在添加目录实例后编辑其配置"));
                    }
                    let token = parsed
                        .source
                        .prepared_id
                        .as_deref()
                        .ok_or_else(|| invalid("请先准备目录运行时"))?;
                    return inner.prepared_agents.commit(token, |install| {
                        let mut values = install.to_extra_metadata();
                        values.insert("driverKind".into(), json!(driver.kind));
                        values.insert("sourceKind".into(), json!("registry"));
                        values.insert("command".into(), json!(install.command));
                        values.insert("args".into(), json!(install.args));
                        values.insert("env".into(), json!(install.env));
                        if let Some(color) = parsed.accent_color {
                            values.insert("accentColor".into(), json!(color));
                        }
                        write::save(
                            inner,
                            AgentConfigureParams {
                                instance_id: Some(parsed.instance_id),
                                agent_id: driver.adapter.into(),
                                display_name: Some(
                                    parsed
                                        .display_name
                                        .filter(|s| !s.trim().is_empty())
                                        .unwrap_or_else(|| install.name.clone()),
                                ),
                                config: Value::Object(values),
                            },
                            Some(cmd),
                            refs,
                        )?;
                        Ok(())
                    });
                }
                ("local", "acpRegistry") => {
                    let binary = config
                        .get("binaryPath")
                        .or_else(|| config.get("command"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if binary.is_empty() {
                        return Err(invalid("请输入本地 ACP 可执行文件"));
                    }
                }
                _ => return Err(invalid("Agent 类型与来源不匹配")),
            }
            config.insert("driverKind".into(), json!(driver.kind));
            config.insert("sourceKind".into(), json!(parsed.source.kind));
            config.insert("enabled".into(), json!(true));
            if let Some(color) = parsed.accent_color {
                config.insert("accentColor".into(), json!(color));
            }
            let name = parsed
                .display_name
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| driver.label.to_owned());
            write::save(
                inner,
                AgentConfigureParams {
                    instance_id: Some(parsed.instance_id),
                    agent_id: driver.adapter.into(),
                    display_name: Some(name),
                    config: Value::Object(config),
                },
                Some(cmd),
                refs,
            )?;
            Ok(())
        },
    )
    .await
}
