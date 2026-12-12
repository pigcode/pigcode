//! Built-in ACP Agent presets, custom local command resolution, and binary availability probing
//! (RFC 02 §5.3).
//!
//! M1 supports local custom commands, arguments, environment variables, and curated local presets
//! (including the D5 Route C zero-code fallback `@agentclientprotocol/claude-agent-acp`). Online
//! registry download/unpacking is intentionally deferred to M2/M3.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pigcode_protocol::AgentModelOption;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tracing::debug;

use crate::agents::adapter::{
    AgentDetection, AgentError, AgentLaunchConfig, AgentSlashCommand, normalize_cli_version,
};
use crate::agents::process_tree::{configure_isolated_command, resolve_windows_shim_command};
use crate::config::{build_augmented_path, default_extra_path_dirs};

/// Default timeout used when probing an ACP executable with `--version`.
pub const DEFAULT_VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Curated local ACP Agent preset definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpAgentPreset {
    pub id: String,
    pub display_name: String,
    pub binary_candidates: Vec<String>,
    #[serde(default)]
    pub default_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub live_only_default: bool,
}

/// Stdio MCP server configuration used when an ACP Agent does not advertise HTTP MCP support.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpStdioMcpServerConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl AcpStdioMcpServerConfig {
    /// Serializes this stdio MCP configuration into the canonical ACP `McpServerStdio` wire object.
    #[must_use]
    pub fn to_acp_json(&self, default_name: &str) -> Value {
        let name = self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_name);
        let env_entries: Vec<Value> = self
            .env
            .iter()
            .map(|(k, v)| json!({ "name": k, "value": v }))
            .collect();
        json!({
            "name": name,
            "command": self.command,
            "args": self.args,
            "env": env_entries,
        })
    }
}

/// Custom ACP Agent configuration decoded from [`AgentLaunchConfig::extra`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpCustomConfig {
    #[serde(default, alias = "preset")]
    pub preset_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub auth_method_id: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub live_only: Option<bool>,
    #[serde(default)]
    pub mcp_stdio_fallback: Option<AcpStdioMcpServerConfig>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub models: Vec<AgentModelOption>,
    #[serde(default)]
    pub commands: Vec<AgentSlashCommand>,
}

impl AcpCustomConfig {
    /// Parses [`AcpCustomConfig`] from [`AgentLaunchConfig::extra`], treating `null` or empty
    /// objects as default.
    pub fn from_extra(extra: &Value) -> Result<Self, AgentError> {
        if extra.is_null() {
            return Ok(Self::default());
        }
        if !extra.is_object() {
            return Err(AgentError::InvalidConfig {
                message: "ACP extra config must be a JSON object or null".to_owned(),
            });
        }
        serde_json::from_value(extra.clone()).map_err(|err| AgentError::InvalidConfig {
            message: format!("invalid ACP extra config: {err}"),
        })
    }
}

/// Fully resolved local command specification ready to spawn an ACP subprocess.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAcpLaunch {
    pub preset_id: Option<String>,
    pub display_name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_remove: Vec<String>,
    pub effective_path: Option<OsString>,
    pub auth_method_id: Option<String>,
    pub live_only_override: Option<bool>,
    pub mcp_stdio_fallback: Option<AcpStdioMcpServerConfig>,
    pub extra_mcp_servers: Vec<Value>,
    pub static_models: Vec<AgentModelOption>,
    pub static_commands: Vec<AgentSlashCommand>,
}

/// Returns the built-in catalog of common local ACP-compatible Agents.
#[must_use]
pub fn builtin_acp_presets() -> Vec<AcpAgentPreset> {
    vec![
        AcpAgentPreset {
            id: "claude-acp".to_owned(),
            display_name: "Claude Code".to_owned(),
            binary_candidates: vec!["claude-agent-acp".to_owned()],
            default_args: Vec::new(),
            auth_method_id: None,
            api_key_env: Some("ANTHROPIC_API_KEY".to_owned()),
            live_only_default: false,
        },
        AcpAgentPreset {
            id: "codex-acp".to_owned(),
            display_name: "Codex".to_owned(),
            binary_candidates: vec!["codex-acp".to_owned()],
            default_args: Vec::new(),
            auth_method_id: None,
            api_key_env: Some("OPENAI_API_KEY".to_owned()),
            live_only_default: false,
        },
        AcpAgentPreset {
            id: "opencode-acp".to_owned(),
            display_name: "OpenCode".to_owned(),
            binary_candidates: vec!["opencode".to_owned()],
            default_args: vec!["acp".to_owned()],
            auth_method_id: None,
            api_key_env: None,
            live_only_default: false,
        },
        AcpAgentPreset {
            id: "goose-acp".to_owned(),
            display_name: "Goose".to_owned(),
            binary_candidates: vec!["goose".to_owned()],
            default_args: vec!["acp".to_owned()],
            auth_method_id: None,
            api_key_env: None,
            live_only_default: false,
        },
        AcpAgentPreset {
            id: "antigravity-acp".to_owned(),
            display_name: "Antigravity".to_owned(),
            binary_candidates: vec!["agy".to_owned()],
            default_args: vec!["acp".to_owned()],
            auth_method_id: None,
            api_key_env: None,
            live_only_default: false,
        },
        AcpAgentPreset {
            id: "kiro-acp".to_owned(),
            display_name: "Kiro".to_owned(),
            binary_candidates: vec!["kiro-cli".to_owned()],
            default_args: vec!["acp".to_owned()],
            auth_method_id: None,
            api_key_env: None,
            live_only_default: false,
        },
    ]
}

/// Looks up a built-in ACP preset by canonical ID or short alias (case-insensitive).
#[must_use]
pub fn find_acp_preset(id: &str) -> Option<AcpAgentPreset> {
    let normalized = id.trim().to_ascii_lowercase();
    let canonical = match normalized.as_str() {
        "claude-acp" | "claude-agent-acp" => "claude-acp",
        "codex-acp" | "codex" => "codex-acp",
        "opencode-acp" | "opencode" | "opencode-v2" => "opencode-acp",
        "goose-acp" | "goose" => "goose-acp",
        "antigravity-acp" | "antigravity" | "google-antigravity" | "agy" => "antigravity-acp",
        "kiro-acp" | "kiro" => "kiro-acp",
        other => other,
    };
    builtin_acp_presets()
        .into_iter()
        .find(|preset| preset.id == canonical)
}

/// Resolves an [`AgentLaunchConfig`] (combining explicit `binary_path`, custom `extra` JSON, and
/// built-in presets) into an executable launch specification.
pub fn resolve_acp_launch(config: &AgentLaunchConfig) -> Result<ResolvedAcpLaunch, AgentError> {
    let custom = AcpCustomConfig::from_extra(&config.extra)?;
    let preset = match custom
        .preset_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(preset_id) => {
            Some(
                find_acp_preset(preset_id).ok_or_else(|| AgentError::InvalidConfig {
                    message: format!("unknown ACP preset `{preset_id}`"),
                })?,
            )
        }
        None => config.instance_id.as_deref().and_then(find_acp_preset),
    };

    let search_path = compute_search_path(config.effective_path.as_deref());

    let explicit_binary = config
        .binary_path
        .as_ref()
        .filter(|p| !p.as_os_str().is_empty());
    let custom_command = custom
        .command
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (program, used_preset_binary) = if let Some(bin) = explicit_binary {
        validate_no_nul_os(bin.as_os_str(), "binaryPath")?;
        let resolved = resolve_executable(bin, Some(search_path.as_os_str())).ok_or_else(|| {
            AgentError::Unavailable {
                message: format!("ACP executable not found: {}", bin.display()),
            }
        })?;
        (resolved, false)
    } else if let Some(cmd) = custom_command {
        validate_no_nul(cmd, "command")?;
        let resolved = resolve_executable(Path::new(cmd), Some(search_path.as_os_str()))
            .ok_or_else(|| AgentError::Unavailable {
                message: format!("ACP executable not found: {cmd}"),
            })?;
        (resolved, false)
    } else if let Some(ref p) = preset {
        let mut found = None;
        for candidate in &p.binary_candidates {
            if let Some(resolved) =
                resolve_executable(Path::new(candidate), Some(search_path.as_os_str()))
            {
                found = Some(resolved);
                break;
            }
        }
        let resolved = found.ok_or_else(|| AgentError::Unavailable {
            message: format!(
                "ACP preset `{}` executable not found (checked: {})",
                p.id,
                p.binary_candidates.join(", ")
            ),
        })?;
        (resolved, true)
    } else {
        return Err(AgentError::InvalidConfig {
            message:
                "ACP adapter requires `binaryPath`, `extra.command`, or a valid `extra.presetId`"
                    .to_owned(),
        });
    };

    let mut args = Vec::new();
    if !config.launch_args.is_empty() {
        if !custom.args.is_empty()
            && custom.args != config.launch_args
            && !config.launch_args.starts_with(&custom.args)
        {
            args.extend(custom.args.iter().cloned());
        }
        args.extend(config.launch_args.iter().cloned());
    } else if !custom.args.is_empty() {
        args.extend(custom.args.iter().cloned());
    } else if used_preset_binary && let Some(ref p) = preset {
        args.extend(p.default_args.iter().cloned());
    }

    for arg in &args {
        validate_no_nul(arg, "launch argument")?;
    }

    let mut env = BTreeMap::new();
    for (k, v) in &custom.env {
        validate_no_nul(k, "extra.env key")?;
        validate_no_nul(v, "extra.env value")?;
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in &config.env {
        validate_no_nul(k, "env key")?;
        validate_no_nul(v, "env value")?;
        env.insert(k.clone(), v.clone());
    }

    let api_key_env = custom
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| preset.as_ref().and_then(|p| p.api_key_env.clone()));
    if let Some(api_key) = config
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(env_name) = api_key_env
    {
        validate_no_nul(&env_name, "apiKeyEnv")?;
        validate_no_nul(api_key, "apiKey")?;
        env.insert(env_name, api_key.to_owned());
    }

    let display_name = custom
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|name| {
            if let Some(ref p) = preset
                && name.eq_ignore_ascii_case(&format!("{} (ACP)", p.display_name))
            {
                p.display_name.clone()
            } else {
                name.to_owned()
            }
        })
        .or_else(|| preset.as_ref().map(|p| p.display_name.clone()))
        .unwrap_or_else(|| "ACP Agent".to_owned());

    let auth_method_id = custom
        .auth_method_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| preset.as_ref().and_then(|p| p.auth_method_id.clone()));

    let live_only_override = custom.live_only.or_else(|| {
        preset
            .as_ref()
            .filter(|p| p.live_only_default)
            .map(|_| true)
    });

    if let Some(ref stdio_mcp) = custom.mcp_stdio_fallback {
        if stdio_mcp.command.trim().is_empty() {
            return Err(AgentError::InvalidConfig {
                message: "ACP mcpStdioFallback.command must not be empty".to_owned(),
            });
        }
        validate_no_nul(&stdio_mcp.command, "mcpStdioFallback.command")?;
        if let Some(ref name) = stdio_mcp.name {
            validate_no_nul(name, "mcpStdioFallback.name")?;
        }
        for arg in &stdio_mcp.args {
            validate_no_nul(arg, "mcpStdioFallback.args")?;
        }
        for (k, v) in &stdio_mcp.env {
            validate_no_nul(k, "mcpStdioFallback.env key")?;
            validate_no_nul(v, "mcpStdioFallback.env value")?;
        }
    }

    let mut env_remove = Vec::with_capacity(config.env_remove.len());
    for key in &config.env_remove {
        validate_no_nul(key, "envRemove key")?;
        if !key.trim().is_empty() && !env_remove.iter().any(|k| k == key) {
            env_remove.push(key.clone());
        }
    }

    Ok(ResolvedAcpLaunch {
        preset_id: preset.map(|p| p.id),
        display_name,
        program,
        args,
        env,
        env_remove,
        effective_path: Some(search_path),
        auth_method_id,
        live_only_override,
        mcp_stdio_fallback: custom.mcp_stdio_fallback,
        extra_mcp_servers: custom.mcp_servers,
        static_models: custom.models,
        static_commands: custom.commands,
    })
}

/// Probes whether the configured ACP executable exists and best-effort extracts its `--version`.
pub async fn detect_acp_agent(
    config: &AgentLaunchConfig,
    version_timeout: Duration,
) -> AgentDetection {
    let resolved = match resolve_acp_launch(config) {
        Ok(resolved) => resolved,
        Err(err) => {
            return AgentDetection {
                available: false,
                version: None,
                binary_path: None,
                auth: None,
                reason: Some(err.to_string()),
            };
        }
    };

    let version = if config.extra.get("driverKind").and_then(Value::as_str) == Some("acpRegistry") {
        // A local command can be arbitrary software, even when called with --version.
        None
    } else {
        probe_binary_version(&resolved, version_timeout).await
    };
    AgentDetection {
        available: true,
        version,
        binary_path: Some(resolved.program),
        auth: None,
        reason: None,
    }
}

async fn probe_binary_version(resolved: &ResolvedAcpLaunch, timeout: Duration) -> Option<String> {
    let raw_args = vec![OsString::from("--version")];
    let shim = resolve_windows_shim_command(&resolved.program, &raw_args);
    let mut cmd = Command::new(&shim.program);
    cmd.args(&shim.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    configure_isolated_command(&mut cmd);

    if let Some(ref path) = resolved.effective_path {
        cmd.env("PATH", path);
    }
    for k in &resolved.env_remove {
        cmd.env_remove(k);
    }
    for (k, v) in &resolved.env {
        cmd.env(k, v);
    }

    let output = match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => {
            debug!(
                program = %resolved.program.display(),
                error = %err,
                "best-effort ACP --version probe failed to spawn"
            );
            return None;
        }
        Err(_) => {
            debug!(
                program = %resolved.program.display(),
                "best-effort ACP --version probe timed out"
            );
            return None;
        }
    };

    if !output.status.success() {
        return None;
    }

    if let Some(version) = normalize_cli_version(&String::from_utf8_lossy(&output.stdout)) {
        return Some(version);
    }

    normalize_cli_version(&String::from_utf8_lossy(&output.stderr))
}

/// Resolves an executable path directly or across `search_path` without invoking an external shell.
#[must_use]
pub fn resolve_executable(program: &Path, search_path: Option<&OsStr>) -> Option<PathBuf> {
    if has_path_separator(program) {
        return resolve_direct_candidate(program);
    }

    let path_env = search_path
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("PATH"))?;

    for dir in std::env::split_paths(&path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(program);
        if let Some(found) = resolve_direct_candidate(&candidate) {
            return Some(found);
        }
    }
    None
}

fn resolve_direct_candidate(candidate: &Path) -> Option<PathBuf> {
    if is_executable_file(candidate) {
        return Some(candidate.to_path_buf());
    }

    #[cfg(windows)]
    {
        if candidate.extension().is_none() {
            let pathext =
                std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
            for ext in pathext.split(';') {
                let trimmed = ext.trim().trim_start_matches('.');
                if trimmed.is_empty() {
                    continue;
                }
                let mut with_ext = candidate.as_os_str().to_os_string();
                with_ext.push(".");
                with_ext.push(trimmed);
                let path = PathBuf::from(with_ext);
                if is_executable_file(&path) {
                    return Some(path);
                }
            }
        }
    }

    None
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn has_path_separator(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.contains(&b'/') || bytes.contains(&b'\\')
}

fn compute_search_path(effective_path: Option<&OsStr>) -> OsString {
    let base = effective_path
        .map(ToOwned::to_owned)
        .or_else(|| std::env::var_os("PATH"));
    let home = std::env::var("HOME")
        .ok()
        .or_else(|| std::env::var("USERPROFILE").ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let extra = default_extra_path_dirs(home.as_deref());
    build_augmented_path(base.as_deref(), &extra)
}

fn validate_no_nul(value: &str, field: &str) -> Result<(), AgentError> {
    if value.as_bytes().contains(&0) {
        return Err(AgentError::InvalidConfig {
            message: format!("ACP {field} must not contain NUL bytes"),
        });
    }
    Ok(())
}

fn validate_no_nul_os(value: &OsStr, field: &str) -> Result<(), AgentError> {
    if value.as_encoded_bytes().contains(&0) {
        return Err(AgentError::InvalidConfig {
            message: format!("ACP {field} must not contain NUL bytes"),
        });
    }
    Ok(())
}
