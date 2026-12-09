//! Host-side MCP capability manager (RFC 05 §2):
//! - Global & project-scoped managed MCP servers persisted in `settings.json["capabilities.mcp"]`
//!   with sensitive env/header values sealed under `<profileDir>/capabilities/.secrets/` (`local:v1:`).
//! - Read-only discovery of project `.mcp.json` and external CLI configs (`~/.claude.json`,
//!   `~/.codex/config.toml`, `opencode.json`, `~/.cursor/mcp.json`) without ever mutating them.
//! - Deterministic precedence merging (`Builtin > Project Managed > ProjectFile > Global Managed >
//!   ExternalCli`) compiled in memory for Claude (`0o600` temp file) and ACP (`session/new`).
//! - Live `mcp.probe` (`initialize` -> `notifications/initialized` -> `tools/list`) over Stdio and
//!   Streamable HTTP/SSE with strict 10s timeout and process-tree cleanup.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use chrono::Utc;
use hyper::Method;
use pigcode_protocol::domain::{
    McpDiscoveredFile, McpProbeSummary, McpServerEntry, McpServerScope, McpServerSource,
    McpToolSummary, McpTransport, ProjectId,
};
use pigcode_protocol::methods::{
    McpImportParams, McpImportResult, McpListResult, McpToggleParams, McpUpsertParams,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

use crate::agents::mcp_bridge::{MCP_SERVER_NAME, McpBridgeEndpoint};
use crate::agents::process_tree::{
    DEFAULT_TERMINATE_GRACE, ProcessTreeRegistry, capture_process_record,
    configure_isolated_command, resolve_windows_shim_command, terminate_process_tree,
};
use crate::capabilities::{
    CapabilityInfraError, CapabilitySecretStore, CompiledMcpServer, CompiledMcpTransport,
    compute_mcp_fingerprint, send_http_request, strip_jsonc,
};
use crate::crypto::MasterKey;
use crate::settings::{SettingsError, SettingsStore};

/// Top-level `settings.json` key holding managed MCP entries and discovery toggle overrides.
pub const KEY_CAPABILITIES_MCP: &str = "capabilities.mcp";

/// Stable identifier of the built-in Pigcode HTTP MCP bridge entry.
pub const BUILTIN_MCP_ID: &str = "builtin:pigcode";

/// Default timeout for a live `mcp.probe` handshake (`initialize` + `tools/list`).
pub const DEFAULT_MCP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum HTTP response payload accepted during `mcp.probe` (4 MiB).
const MAX_PROBE_HTTP_BYTES: usize = 4 * 1024 * 1024;

/// Maximum JSON-RPC lines read from a stdio MCP server during a single probe step.
const MAX_PROBE_STDIO_LINES: usize = 256;

/// MCP protocol version advertised by Pigcode during live probes.
const PROBE_PROTOCOL_VERSION: &str = "2025-03-26";

/// Errors emitted by [`McpManager`].
#[derive(Debug, Error)]
pub enum McpError {
    #[error("invalid MCP configuration: {0}")]
    InvalidParams(String),

    #[error("MCP server `{0}` not found")]
    NotFound(String),

    #[error("MCP server name `{0}` already exists in this scope")]
    Conflict(String),

    #[error("settings persistence error: {0}")]
    Settings(#[from] SettingsError),

    #[error("capability infrastructure error: {0}")]
    Infra(#[from] CapabilityInfraError),
}

/// Configurable external CLI file paths scanned read-only by [`McpManager`].
#[derive(Debug, Clone, Default)]
pub struct McpScanRoots {
    pub claude_config_path: Option<PathBuf>,
    /// Claude Code config dir (`${CLAUDE_CONFIG_DIR}` or `~/.claude`) for `plugins/installed_plugins.json`.
    pub claude_config_dir: Option<PathBuf>,
    pub codex_config_path: Option<PathBuf>,
    pub opencode_config_path: Option<PathBuf>,
    pub cursor_config_path: Option<PathBuf>,
}

impl McpScanRoots {
    /// Resolves default external CLI config paths for the current OS user & environment.
    #[must_use]
    pub fn from_env() -> Self {
        let home = home_dir();

        let claude_config_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".claude")));

        let claude_config_path = std::env::var_os("CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join(".claude.json"))
            .or_else(|| home.as_ref().map(|h| h.join(".claude.json")));

        let codex_config_path = std::env::var_os("CODEX_HOME")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join("config.toml"))
            .or_else(|| home.as_ref().map(|h| h.join(".codex").join("config.toml")));

        let opencode_config_path = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(|dir| PathBuf::from(dir).join("opencode").join("opencode.json"))
            .or_else(|| {
                home.as_ref()
                    .map(|h| h.join(".config").join("opencode").join("opencode.json"))
            });

        let cursor_config_path = home.as_ref().map(|h| h.join(".cursor").join("mcp.json"));

        Self {
            claude_config_path,
            claude_config_dir,
            codex_config_path,
            opencode_config_path,
            cursor_config_path,
        }
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Persisted representation of one Pigcode-managed MCP server inside `settings.json`.
/// Never contains plaintext secret values — only the secret slot ID and key names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredMcpServer {
    id: String,
    name: String,
    scope: McpServerScope,
    transport: McpTransport,
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agent_allowlist: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    secret_slot_id: Option<String>,
}

const fn default_true() -> bool {
    true
}

/// Persisted JSON object stored under `settings.json["capabilities.mcp"]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredMcpState {
    #[serde(default)]
    servers: Vec<StoredMcpServer>,
    /// Enable/disable overrides keyed by discovered server ID (`project-file:...` / `external:...`).
    #[serde(default)]
    overrides: BTreeMap<String, bool>,
}

/// Built-in toggleable MCP server registered by a Host subsystem (e.g. `builtin:browser-use`
/// or `builtin:computer-use`) on an `McpBridge` sub-route.
#[derive(Debug, Clone)]
pub struct ToggleableBuiltinMcp {
    pub id: String,
    pub name: String,
    pub endpoint: McpBridgeEndpoint,
    pub default_enabled: bool,
    pub tools: Vec<McpToolSummary>,
}

/// Internal unredacted discovered server read from an external or project config file.
#[derive(Debug, Clone)]
struct DiscoveredServerRecord {
    id: String,
    name: String,
    scope: McpServerScope,
    source: McpServerSource,
    pack: Option<String>,
    compiled_transport: CompiledMcpTransport,
    default_enabled: bool,
}

/// Thread-safe MCP capability manager shared by `HostRuntime`, `RunScheduler`, and RPC dispatchers.
#[derive(Clone)]
pub struct McpManager {
    inner: Arc<McpManagerInner>,
}

struct McpManagerInner {
    settings_store: SettingsStore,
    secret_store: CapabilitySecretStore,
    effective_path: Option<OsString>,
    scan_roots: McpScanRoots,
    bridge_endpoint: Mutex<Option<McpBridgeEndpoint>>,
    toggleable_builtins: Mutex<Vec<ToggleableBuiltinMcp>>,
    probe_cache: Mutex<HashMap<String, McpProbeSummary>>,
    write_lock: Mutex<()>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpManager")
            .field("secrets_dir", &self.inner.secret_store.secrets_dir())
            .finish()
    }
}

impl McpManager {
    /// Creates a new [`McpManager`] targeting `profile_dir` with default OS external CLI roots.
    #[must_use]
    pub fn new(
        profile_dir: &Path,
        settings_store: SettingsStore,
        master_key: MasterKey,
        effective_path: Option<OsString>,
    ) -> Self {
        Self::with_scan_roots(
            profile_dir,
            settings_store,
            master_key,
            effective_path,
            McpScanRoots::from_env(),
        )
    }

    /// Creates a new [`McpManager`] with explicit external scan roots (used by deterministic tests).
    #[must_use]
    pub fn with_scan_roots(
        profile_dir: &Path,
        settings_store: SettingsStore,
        master_key: MasterKey,
        effective_path: Option<OsString>,
        scan_roots: McpScanRoots,
    ) -> Self {
        Self {
            inner: Arc::new(McpManagerInner {
                settings_store,
                secret_store: CapabilitySecretStore::in_profile_dir(profile_dir, master_key),
                effective_path,
                scan_roots,
                bridge_endpoint: Mutex::new(None),
                toggleable_builtins: Mutex::new(Vec::new()),
                probe_cache: Mutex::new(HashMap::new()),
                write_lock: Mutex::new(()),
            }),
        }
    }

    /// Binds the live built-in `McpBridge` endpoint so `mcp.list` can report its URL/status.
    pub fn set_bridge_endpoint(&self, endpoint: Option<McpBridgeEndpoint>) {
        let mut guard = self
            .inner
            .bridge_endpoint
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *guard = endpoint;
    }

    /// Registers a toggleable built-in MCP server (such as `builtin:browser-use` or
    /// `builtin:computer-use`) mounted on an `McpBridge` sub-route.
    pub fn register_toggleable_builtin(&self, builtin: ToggleableBuiltinMcp) {
        let mut guard = self
            .inner
            .toggleable_builtins
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = guard.iter_mut().find(|b| b.id == builtin.id) {
            *existing = builtin;
        } else {
            guard.push(builtin);
        }
    }

    /// Returns a compiled HTTP transport for a registered toggleable built-in MCP server by ID
    /// ONLY when that built-in capability is currently enabled in Host settings (respecting both
    /// explicit `overrides` and `default_enabled`, failing closed on unreadable settings).
    pub fn compile_toggleable_builtin(&self, id: &str) -> Option<CompiledMcpServer> {
        let state = self.load_state().ok()?;
        self.snapshot_toggleable_builtins()
            .into_iter()
            .find(|b| b.id == id)
            .filter(|builtin| {
                state
                    .overrides
                    .get(&builtin.id)
                    .copied()
                    .unwrap_or(builtin.default_enabled)
            })
            .map(|builtin| CompiledMcpServer {
                id: builtin.id,
                name: builtin.name,
                transport: CompiledMcpTransport::Http {
                    url: builtin.endpoint.url,
                    headers: BTreeMap::new(),
                },
            })
    }

    /// Lists all MCP servers visible for `project_id` / `project_root` (built-in bridge, managed
    /// entries, and read-only discovered external/project entries) with precedence shadowing applied.
    pub fn list(
        &self,
        project_id: Option<&ProjectId>,
        project_root: Option<&Path>,
        redact_paths: bool,
    ) -> Result<McpListResult, McpError> {
        let state = self.load_state()?;
        let (discovered, mut discovered_files) =
            self.scan_external_configs(project_id, project_root);

        let cache = self
            .inner
            .probe_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        let mut entries: Vec<McpServerEntry> = Vec::new();
        entries.push(self.builtin_entry(redact_paths));
        for builtin in self.snapshot_toggleable_builtins() {
            let enabled = state
                .overrides
                .get(&builtin.id)
                .copied()
                .unwrap_or(builtin.default_enabled);
            entries.push(toggleable_builtin_to_entry(
                &builtin,
                enabled,
                cache.get(&builtin.id).cloned(),
                redact_paths,
            ));
        }

        // Managed servers: always show Global, plus Project servers matching `project_id` (or all
        // project servers when `project_id` is None so the "All" view can inspect everything).
        for stored in &state.servers {
            if let (Some(filter_pid), McpServerScope::Project { project_id: pid }) =
                (project_id, &stored.scope)
                && pid != filter_pid
            {
                continue;
            }
            let mut transport = stored.transport.clone();
            if redact_paths {
                redact_transport_paths(&mut transport);
            }
            entries.push(McpServerEntry {
                id: stored.id.clone(),
                name: stored.name.clone(),
                scope: stored.scope.clone(),
                source: McpServerSource::Managed {},
                pack: None,
                transport,
                enabled: stored.enabled,
                agent_allowlist: stored.agent_allowlist.clone(),
                shadowed_by: None,
                last_probe: cache.get(&stored.id).cloned(),
            });
        }

        // Discovered read-only servers (sanitized: no secret values exposed).
        for rec in &discovered {
            let enabled = state
                .overrides
                .get(&rec.id)
                .copied()
                .unwrap_or(rec.default_enabled);
            let mut transport = sanitize_compiled_transport(&rec.compiled_transport);
            let mut source = rec.source.clone();
            if redact_paths {
                redact_transport_paths(&mut transport);
                redact_source_paths(&mut source);
            }
            entries.push(McpServerEntry {
                id: rec.id.clone(),
                name: rec.name.clone(),
                scope: rec.scope.clone(),
                source,
                pack: rec.pack.clone(),
                transport,
                enabled,
                agent_allowlist: Vec::new(),
                shadowed_by: None,
                last_probe: cache.get(&rec.id).cloned(),
            });
        }

        apply_shadowing(&mut entries);

        if redact_paths {
            for f in &mut discovered_files {
                f.path = None;
            }
        }

        Ok(McpListResult {
            servers: entries,
            discovered_files,
        })
    }

    /// Creates or updates a Pigcode-managed MCP server, sealing sensitive env/headers under
    /// `local:v1:` and returning the sanitized [`McpServerEntry`].
    pub fn upsert(&self, params: McpUpsertParams) -> Result<McpServerEntry, McpError> {
        let name = validate_server_name(&params.name)?;
        let mut transport = normalize_and_validate_transport(params.transport)?;
        let agent_allowlist = normalize_allowlist(params.agent_allowlist);

        let _lock = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut state = self.load_state()?;

        let existing_idx = match params
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(id) => state.servers.iter().position(|s| s.id == id),
            None => None,
        };

        // Enforce unique server name within the same scope across managed servers.
        let duplicate = state.servers.iter().enumerate().any(|(idx, s)| {
            Some(idx) != existing_idx
                && s.scope == params.scope
                && s.name.eq_ignore_ascii_case(&name)
        });
        if duplicate {
            return Err(McpError::Conflict(name));
        }

        let id = existing_idx
            .map(|idx| state.servers[idx].id.clone())
            .or_else(|| {
                params
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| format!("mcp_{}", Uuid::new_v4().simple()));

        let slot_id = existing_idx
            .and_then(|idx| state.servers[idx].secret_slot_id.clone())
            .unwrap_or_else(|| format!("mcp-{}", sanitize_slot_suffix(&id)));

        // Merge incoming secret maps against existing sealed secrets on disk:
        // - omitted key => keep existing sealed value
        // - empty string => clear key
        // - non-empty string => update key
        let mut sealed_secrets = self.inner.secret_store.unseal_map(&slot_id)?;
        let incoming_secrets = match &transport {
            McpTransport::Stdio { .. } => &params.secret_env,
            McpTransport::Http { .. } | McpTransport::Sse { .. } => &params.secret_headers,
        };
        for (k, v) in incoming_secrets {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            if v.is_empty() {
                sealed_secrets.remove(key);
            } else {
                sealed_secrets.insert(key.to_owned(), v.clone());
            }
        }
        // Also remove any key explicitly promoted into plain env/headers so the key is not duplicated.
        match &transport {
            McpTransport::Stdio { env, .. } => {
                for plain_k in env.keys() {
                    if !incoming_secrets.contains_key(plain_k) {
                        sealed_secrets.remove(plain_k);
                    }
                }
            }
            McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => {
                for plain_k in headers.keys() {
                    if !incoming_secrets.contains_key(plain_k) {
                        sealed_secrets.remove(plain_k);
                    }
                }
            }
        }

        self.inner
            .secret_store
            .seal_map(&slot_id, &sealed_secrets)?;
        let secret_keys: Vec<String> = sealed_secrets.keys().cloned().collect();
        let stored_slot_id = if secret_keys.is_empty() {
            None
        } else {
            Some(slot_id)
        };

        // Ensure transport's plain maps never accidentally echo keys owned by secret slot.
        match &mut transport {
            McpTransport::Stdio {
                env,
                secret_env_keys,
                ..
            } => {
                for k in &secret_keys {
                    env.remove(k);
                }
                *secret_env_keys = secret_keys;
            }
            McpTransport::Http {
                headers,
                secret_header_keys,
                ..
            }
            | McpTransport::Sse {
                headers,
                secret_header_keys,
                ..
            } => {
                for k in &secret_keys {
                    headers.remove(k);
                }
                *secret_header_keys = secret_keys;
            }
        }

        let enabled = params.enabled.unwrap_or_else(|| {
            existing_idx
                .map(|idx| state.servers[idx].enabled)
                .unwrap_or(true)
        });

        let stored = StoredMcpServer {
            id: id.clone(),
            name,
            scope: params.scope,
            transport,
            enabled,
            agent_allowlist,
            secret_slot_id: stored_slot_id,
        };

        if let Some(idx) = existing_idx {
            state.servers[idx] = stored.clone();
        } else {
            state.servers.push(stored.clone());
        }
        self.save_state(&state)?;

        // Invalidate stale cached probe after configuration changes.
        self.inner
            .probe_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&id);

        Ok(McpServerEntry {
            id: stored.id,
            name: stored.name,
            scope: stored.scope,
            source: McpServerSource::Managed {},
            pack: None,
            transport: stored.transport,
            enabled: stored.enabled,
            agent_allowlist: stored.agent_allowlist,
            shadowed_by: None,
            last_probe: None,
        })
    }

    /// Toggles `enabled` on either a Pigcode-managed server or a read-only discovered external
    /// server (stored in host overrides without modifying external files).
    pub fn toggle(
        &self,
        params: McpToggleParams,
        project_root: Option<&Path>,
    ) -> Result<McpServerEntry, McpError> {
        let id = params.id.trim();
        if id == BUILTIN_MCP_ID {
            return Err(McpError::InvalidParams(
                "built-in `pigcode` MCP bridge cannot be disabled".to_owned(),
            ));
        }

        let _lock = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut state = self.load_state()?;

        if let Some(stored) = state.servers.iter_mut().find(|s| s.id == id) {
            stored.enabled = params.enabled;
            let entry = McpServerEntry {
                id: stored.id.clone(),
                name: stored.name.clone(),
                scope: stored.scope.clone(),
                source: McpServerSource::Managed {},
                pack: None,
                transport: stored.transport.clone(),
                enabled: stored.enabled,
                agent_allowlist: stored.agent_allowlist.clone(),
                shadowed_by: None,
                last_probe: self
                    .inner
                    .probe_cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&stored.id)
                    .cloned(),
            };
            self.save_state(&state)?;
            return Ok(entry);
        }

        // Toggleable built-in MCP servers (e.g. `builtin:browser-use`, `builtin:computer-use`).
        if let Some(builtin) = self
            .snapshot_toggleable_builtins()
            .into_iter()
            .find(|b| b.id == id)
        {
            state.overrides.insert(builtin.id.clone(), params.enabled);
            self.save_state(&state)?;
            let cached = self
                .inner
                .probe_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&builtin.id)
                .cloned();
            return Ok(toggleable_builtin_to_entry(
                &builtin,
                params.enabled,
                cached,
                false,
            ));
        }

        // Otherwise check discovered external/project servers.
        let (discovered, _) = self.scan_external_configs(params.project_id.as_ref(), project_root);
        let Some(rec) = discovered.into_iter().find(|r| r.id == id) else {
            return Err(McpError::NotFound(id.to_owned()));
        };

        state.overrides.insert(id.to_owned(), params.enabled);
        self.save_state(&state)?;

        Ok(McpServerEntry {
            id: rec.id.clone(),
            name: rec.name,
            scope: rec.scope,
            source: rec.source,
            pack: rec.pack,
            transport: sanitize_compiled_transport(&rec.compiled_transport),
            enabled: params.enabled,
            agent_allowlist: Vec::new(),
            shadowed_by: None,
            last_probe: self
                .inner
                .probe_cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&rec.id)
                .cloned(),
        })
    }

    /// Deletes a Pigcode-managed MCP server and removes its sealed secret slot.
    pub fn delete(&self, id: &str) -> Result<bool, McpError> {
        let trimmed = id.trim();
        if trimmed == BUILTIN_MCP_ID || trimmed.starts_with("builtin:") {
            return Err(McpError::InvalidParams(
                "built-in MCP servers cannot be deleted; disable them instead".to_owned(),
            ));
        }
        if trimmed.starts_with("external:") || trimmed.starts_with("project-file:") {
            return Err(McpError::InvalidParams(
                "external discovered MCP entries are read-only; disable them instead of deleting"
                    .to_owned(),
            ));
        }

        let _lock = self
            .inner
            .write_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut state = self.load_state()?;
        let Some(idx) = state.servers.iter().position(|s| s.id == trimmed) else {
            return Ok(false);
        };
        let removed = state.servers.remove(idx);
        if let Some(slot_id) = removed.secret_slot_id.as_deref() {
            let _ = self.inner.secret_store.delete_slot(slot_id)?;
        }
        self.save_state(&state)?;
        self.inner
            .probe_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(trimmed);
        Ok(true)
    }

    /// Imports either a discovered external MCP entry (`source_id`) or raw JSON/JSONC
    /// (`{"mcpServers": {...}}` / `{"mcp": {...}}`) into Pigcode's managed store, automatically
    /// sealing secret-looking env/header values via `local:v1:`.
    pub fn import(
        &self,
        params: McpImportParams,
        project_root: Option<&Path>,
    ) -> Result<McpImportResult, McpError> {
        let scope_project_id = match &params.scope {
            McpServerScope::Global {} => None,
            McpServerScope::Project { project_id } => Some(project_id),
        };

        let mut candidates: Vec<(String, CompiledMcpTransport, bool)> = Vec::new();
        if let Some(source_id) = params
            .source_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let (discovered, _) = self.scan_external_configs(scope_project_id, project_root);
            let Some(rec) = discovered.into_iter().find(|r| r.id == source_id) else {
                return Err(McpError::NotFound(source_id.to_owned()));
            };
            candidates.push((rec.name, rec.compiled_transport, rec.default_enabled));
        } else if let Some(raw_json) = params
            .raw_json
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let stripped = strip_jsonc(raw_json).map_err(|reason| {
                McpError::InvalidParams(format!("invalid JSON/JSONC payload: {reason}"))
            })?;
            let value: Value = serde_json::from_str(&stripped).map_err(|err| {
                McpError::InvalidParams(format!("failed to parse MCP import JSON: {err}"))
            })?;
            candidates = parse_import_json_value(&value)?;
        } else {
            return Err(McpError::InvalidParams(
                "either `sourceId` or `rawJson` must be provided".to_owned(),
            ));
        }

        if candidates.is_empty() {
            return Err(McpError::InvalidParams(
                "no MCP servers found in import payload".to_owned(),
            ));
        }

        let mut imported = Vec::new();
        let mut skipped = Vec::new();

        for (raw_name, compiled, enabled) in candidates {
            let name = match validate_server_name(&raw_name) {
                Ok(n) => n,
                Err(_) => {
                    skipped.push(raw_name);
                    continue;
                }
            };

            let existing_id = {
                let state = self.load_state()?;
                state
                    .servers
                    .iter()
                    .find(|s| s.scope == params.scope && s.name.eq_ignore_ascii_case(&name))
                    .map(|s| s.id.clone())
            };
            if existing_id.is_some() && !params.overwrite {
                skipped.push(name);
                continue;
            }

            let (transport, secret_env, secret_headers) = split_secrets_for_import(compiled);
            let saved = self.upsert(McpUpsertParams {
                id: existing_id,
                name,
                scope: params.scope.clone(),
                transport,
                secret_env,
                secret_headers,
                enabled: Some(enabled),
                agent_allowlist: None,
            })?;
            imported.push(saved);
        }

        Ok(McpImportResult { imported, skipped })
    }

    /// Executes a live MCP `initialize` + `tools/list` probe on the target Host for `id`.
    pub async fn probe(
        &self,
        id: &str,
        project_id: Option<&ProjectId>,
        project_root: Option<&Path>,
        process_tree: Option<&ProcessTreeRegistry>,
    ) -> Result<McpProbeSummary, McpError> {
        let trimmed = id.trim();
        if trimmed == BUILTIN_MCP_ID {
            return Ok(self.builtin_probe_summary());
        }

        let compiled = self.resolve_unsealed_by_id(trimmed, project_id, project_root)?;
        let started = Instant::now();
        let probe_res = match &compiled.transport {
            CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                probe_stdio_mcp(
                    command,
                    args,
                    cwd.as_deref().map(Path::new).or(project_root),
                    env,
                    self.inner.effective_path.as_ref(),
                    process_tree,
                    DEFAULT_MCP_PROBE_TIMEOUT,
                )
                .await
            }
            CompiledMcpTransport::Http { url, headers }
            | CompiledMcpTransport::Sse { url, headers } => {
                probe_http_mcp(url, headers, DEFAULT_MCP_PROBE_TIMEOUT).await
            }
        };

        let latency_ms = started.elapsed().as_millis() as u64;
        let probed_at_ms = Utc::now().timestamp_millis();
        let summary = match probe_res {
            Ok(mut ok_summary) => {
                ok_summary.latency_ms = latency_ms;
                ok_summary.probed_at_ms = probed_at_ms;
                ok_summary
            }
            Err(err_msg) => McpProbeSummary {
                ok: false,
                protocol_version: None,
                server_name: None,
                server_version: None,
                tools: Vec::new(),
                latency_ms,
                error: Some(err_msg),
                probed_at_ms,
            },
        };

        self.inner
            .probe_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(trimmed.to_owned(), summary.clone());

        Ok(summary)
    }

    /// Compiles all effective enabled MCP servers for `(project_id, project_root, agent_instance_id)`
    /// in memory (unsealing `local:v1:` secret slots), deduplicated by RFC 05 precedence:
    /// `Project Managed > ProjectFile > Global Managed > ExternalCli`.
    ///
    /// Also returns a deterministic SHA-256 fingerprint for session hot-restart detection.
    pub fn compile_for_session(
        &self,
        project_id: Option<&ProjectId>,
        project_root: Option<&Path>,
        agent_instance_id: Option<&str>,
    ) -> Result<(Vec<CompiledMcpServer>, String), McpError> {
        let state = self.load_state()?;
        let (discovered, _) = self.scan_external_configs(project_id, project_root);

        // Collect candidates annotated with precedence rank (lower number = higher precedence).
        // 0 = Enabled Toggleable Builtin, 1 = Project Managed, 2 = ProjectFile, 3 = Global Managed, 4 = ExternalCli.
        let mut ranked: Vec<(u8, CompiledMcpServer)> = Vec::new();

        for builtin in self.snapshot_toggleable_builtins() {
            let enabled = state
                .overrides
                .get(&builtin.id)
                .copied()
                .unwrap_or(builtin.default_enabled);
            if !enabled {
                continue;
            }
            ranked.push((
                0,
                CompiledMcpServer {
                    id: builtin.id,
                    name: builtin.name,
                    transport: CompiledMcpTransport::Http {
                        url: builtin.endpoint.url,
                        headers: BTreeMap::new(),
                    },
                },
            ));
        }

        for stored in &state.servers {
            if !stored.enabled {
                continue;
            }
            if !allowlist_permits(&stored.agent_allowlist, agent_instance_id) {
                continue;
            }
            let rank = match &stored.scope {
                McpServerScope::Project { project_id: pid } => {
                    if project_id != Some(pid) {
                        continue;
                    }
                    1
                }
                McpServerScope::Global {} => 3,
            };
            let compiled = self.unseal_managed(stored)?;
            ranked.push((rank, compiled));
        }

        for rec in discovered {
            let enabled = state
                .overrides
                .get(&rec.id)
                .copied()
                .unwrap_or(rec.default_enabled);
            if !enabled {
                continue;
            }
            if matches!(
                rec.source,
                McpServerSource::Builtin {} | McpServerSource::Managed {}
            ) {
                continue;
            }
            let rank = source_precedence_rank(&rec.source, &rec.scope);
            ranked.push((
                rank,
                CompiledMcpServer {
                    id: rec.id,
                    name: rec.name,
                    transport: rec.compiled_transport,
                },
            ));
        }

        ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.name.cmp(&b.1.name)));

        let mut seen_names: HashSet<String> = HashSet::new();
        // Reserve both `"pigcode"` and `MCP_SERVER_NAME` for the built-in bridge.
        seen_names.insert(MCP_SERVER_NAME.to_ascii_lowercase());
        seen_names.insert("pigcode".to_owned());

        let mut effective = Vec::new();
        for (_rank, server) in ranked {
            let key = server.name.to_ascii_lowercase();
            let wire_key =
                crate::computer_use::compiled_mcp_wire_name(&server).to_ascii_lowercase();
            if seen_names.contains(&key) || seen_names.contains(&wire_key) {
                continue;
            }
            seen_names.insert(key);
            seen_names.insert(wire_key);
            effective.push(server);
        }

        let fingerprint = compute_mcp_fingerprint(&effective);
        Ok((effective, fingerprint))
    }

    /// Builds the merged Claude Code `--mcp-config` JSON document containing both the built-in
    /// `pigcode` HTTP bridge (if present) and all compiled effective MCP servers.
    #[must_use]
    pub fn build_claude_mcp_config_json(
        bridge: Option<&McpBridgeEndpoint>,
        compiled: &[CompiledMcpServer],
    ) -> Value {
        let mut servers_map = Map::new();
        for server in compiled {
            let wire_name = crate::computer_use::compiled_mcp_wire_name(server);
            if server.name.eq_ignore_ascii_case(MCP_SERVER_NAME)
                || wire_name.eq_ignore_ascii_case(MCP_SERVER_NAME)
            {
                continue;
            }
            servers_map
                .entry(wire_name.to_owned())
                .or_insert_with(|| server.to_claude_entry_json());
        }
        if let Some(endpoint) = bridge {
            let bridge_json = endpoint.claude_mcp_config_json(MCP_SERVER_NAME);
            if let Some(entry) = bridge_json
                .get("mcpServers")
                .and_then(|v| v.get(MCP_SERVER_NAME))
            {
                servers_map.insert(MCP_SERVER_NAME.to_owned(), entry.clone());
            }
        }
        json!({ "mcpServers": servers_map })
    }

    fn resolve_unsealed_by_id(
        &self,
        id: &str,
        project_id: Option<&ProjectId>,
        project_root: Option<&Path>,
    ) -> Result<CompiledMcpServer, McpError> {
        if let Some(builtin) = self
            .snapshot_toggleable_builtins()
            .into_iter()
            .find(|b| b.id == id)
        {
            return Ok(CompiledMcpServer {
                id: builtin.id,
                name: builtin.name,
                transport: CompiledMcpTransport::Http {
                    url: builtin.endpoint.url,
                    headers: BTreeMap::new(),
                },
            });
        }
        let state = self.load_state()?;
        if let Some(stored) = state.servers.iter().find(|s| s.id == id) {
            return self.unseal_managed(stored);
        }
        let (discovered, _) = self.scan_external_configs(project_id, project_root);
        let Some(rec) = discovered.into_iter().find(|r| r.id == id) else {
            return Err(McpError::NotFound(id.to_owned()));
        };
        Ok(CompiledMcpServer {
            id: rec.id,
            name: rec.name,
            transport: rec.compiled_transport,
        })
    }

    fn unseal_managed(&self, stored: &StoredMcpServer) -> Result<CompiledMcpServer, McpError> {
        let secrets = match stored.secret_slot_id.as_deref() {
            Some(slot_id) => self.inner.secret_store.unseal_map(slot_id)?,
            None => BTreeMap::new(),
        };
        let transport = match &stored.transport {
            McpTransport::Stdio {
                command,
                args,
                cwd,
                env,
                ..
            } => {
                let mut merged_env = env.clone();
                for (k, v) in secrets {
                    merged_env.insert(k, v);
                }
                CompiledMcpTransport::Stdio {
                    command: command.clone(),
                    args: args.clone(),
                    cwd: cwd.clone(),
                    env: merged_env,
                }
            }
            McpTransport::Http { url, headers, .. } => {
                let mut merged_headers = headers.clone();
                for (k, v) in secrets {
                    merged_headers.insert(k, v);
                }
                CompiledMcpTransport::Http {
                    url: url.clone(),
                    headers: merged_headers,
                }
            }
            McpTransport::Sse { url, headers, .. } => {
                let mut merged_headers = headers.clone();
                for (k, v) in secrets {
                    merged_headers.insert(k, v);
                }
                CompiledMcpTransport::Sse {
                    url: url.clone(),
                    headers: merged_headers,
                }
            }
        };
        Ok(CompiledMcpServer {
            id: stored.id.clone(),
            name: stored.name.clone(),
            transport,
        })
    }

    fn load_state(&self) -> Result<StoredMcpState, McpError> {
        let outcome = self.inner.settings_store.load()?;
        match outcome
            .document
            .get_typed::<StoredMcpState>(KEY_CAPABILITIES_MCP)
        {
            Ok(Some(state)) => Ok(state),
            Ok(None) => Ok(StoredMcpState::default()),
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to decode settings.json[capabilities.mcp]; falling back to empty state"
                );
                Ok(StoredMcpState::default())
            }
        }
    }

    fn save_state(&self, state: &StoredMcpState) -> Result<(), McpError> {
        let mut outcome = self.inner.settings_store.load()?;
        outcome.document.set_typed(KEY_CAPABILITIES_MCP, state)?;
        self.inner.settings_store.save(&outcome.document)?;
        Ok(())
    }

    fn snapshot_toggleable_builtins(&self) -> Vec<ToggleableBuiltinMcp> {
        self.inner
            .toggleable_builtins
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn builtin_entry(&self, redact_paths: bool) -> McpServerEntry {
        let url = if redact_paths {
            "builtin://pigcode".to_owned()
        } else {
            self.inner
                .bridge_endpoint
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(|e| e.url.clone())
                .unwrap_or_else(|| "http://127.0.0.1/mcp/pigcode".to_owned())
        };

        McpServerEntry {
            id: BUILTIN_MCP_ID.to_owned(),
            name: MCP_SERVER_NAME.to_owned(),
            scope: McpServerScope::Global {},
            source: McpServerSource::Builtin {},
            pack: None,
            transport: McpTransport::Http {
                url,
                headers: BTreeMap::new(),
                secret_header_keys: Vec::new(),
            },
            enabled: true,
            agent_allowlist: Vec::new(),
            shadowed_by: None,
            last_probe: Some(self.builtin_probe_summary()),
        }
    }

    fn builtin_probe_summary(&self) -> McpProbeSummary {
        McpProbeSummary {
            ok: true,
            protocol_version: Some(PROBE_PROTOCOL_VERSION.to_owned()),
            server_name: Some("pigcode-host".to_owned()),
            server_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            tools: vec![McpToolSummary {
                name: "thread_read".to_owned(),
                description: Some("Read referenced thread history inside Pigcode".to_owned()),
            }],
            latency_ms: 0,
            error: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        }
    }

    fn scan_external_configs(
        &self,
        project_id: Option<&ProjectId>,
        project_root: Option<&Path>,
    ) -> (Vec<DiscoveredServerRecord>, Vec<McpDiscoveredFile>) {
        let mut records = Vec::new();
        let mut files = Vec::new();

        // 1. Project `.mcp.json`
        if let (Some(pid), Some(root)) = (project_id, project_root) {
            let path = root.join(".mcp.json");
            if path.is_file() {
                scan_mcp_servers_json_file(
                    &path,
                    "project-file",
                    McpServerScope::Project {
                        project_id: pid.clone(),
                    },
                    McpServerSource::ProjectFile {
                        path: Some(path.to_string_lossy().into_owned()),
                    },
                    &format!("project-file:{}:", pid.0),
                    &mut records,
                    &mut files,
                );
            }
        }

        // 2. Claude Code `~/.claude.json` (user-level + matching project entry)
        if let Some(path) = self.inner.scan_roots.claude_config_path.as_deref()
            && path.is_file()
        {
            scan_claude_json_file(path, project_id, project_root, &mut records, &mut files);
        }

        // 2b. Enabled Claude Code plugins `<installPath>/.mcp.json`
        if let Some(claude_dir) = self.inner.scan_roots.claude_config_dir.as_deref() {
            scan_claude_plugin_mcp_files(claude_dir, &mut records, &mut files);
        }

        // 3. Codex `~/.codex/config.toml`
        if let Some(path) = self.inner.scan_roots.codex_config_path.as_deref()
            && path.is_file()
        {
            scan_codex_toml_file(path, &mut records, &mut files);
        }

        // 4. OpenCode `~/.config/opencode/opencode.json`
        if let Some(path) = self.inner.scan_roots.opencode_config_path.as_deref()
            && path.is_file()
        {
            scan_opencode_json_file(path, &mut records, &mut files);
        }

        // 5. Cursor `~/.cursor/mcp.json`
        if let Some(path) = self.inner.scan_roots.cursor_config_path.as_deref()
            && path.is_file()
        {
            scan_mcp_servers_json_file(
                path,
                "cursor",
                McpServerScope::Global {},
                McpServerSource::ExternalCli {
                    cli: "cursor".to_owned(),
                    path: Some(path.to_string_lossy().into_owned()),
                },
                "external:cursor:",
                &mut records,
                &mut files,
            );
        }

        (records, files)
    }
}

// ---------------------------------------------------------------------------
// Validation, Redaction, Shadowing & Secret Splitting
// ---------------------------------------------------------------------------

fn validate_server_name(raw: &str) -> Result<String, McpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(McpError::InvalidParams(
            "MCP server name must be 1..=64 characters".to_owned(),
        ));
    }
    if trimmed.eq_ignore_ascii_case(MCP_SERVER_NAME) || trimmed.eq_ignore_ascii_case("pigcode") {
        return Err(McpError::InvalidParams(format!(
            "MCP server name `{trimmed}` is reserved for the built-in Pigcode bridge"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
    {
        return Err(McpError::InvalidParams(
            "MCP server name may only contain ASCII letters, digits, `-`, `_`, `.`, or `:`"
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn normalize_and_validate_transport(transport: McpTransport) -> Result<McpTransport, McpError> {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            cwd,
            env,
            secret_env_keys,
        } => {
            let cmd = command.trim().to_owned();
            if cmd.is_empty() {
                return Err(McpError::InvalidParams(
                    "Stdio MCP transport requires a non-empty `command`".to_owned(),
                ));
            }
            let cwd = cwd.map(|c| c.trim().to_owned()).filter(|c| !c.is_empty());
            let clean_env = env
                .into_iter()
                .filter_map(|(k, v)| {
                    let k = k.trim().to_owned();
                    (!k.is_empty()).then_some((k, v))
                })
                .collect();
            Ok(McpTransport::Stdio {
                command: cmd,
                args,
                cwd,
                env: clean_env,
                secret_env_keys,
            })
        }
        McpTransport::Http {
            url,
            headers,
            secret_header_keys,
        } => {
            let clean_url = validate_http_url(&url)?;
            let clean_headers = clean_header_map(headers);
            Ok(McpTransport::Http {
                url: clean_url,
                headers: clean_headers,
                secret_header_keys,
            })
        }
        McpTransport::Sse {
            url,
            headers,
            secret_header_keys,
        } => {
            let clean_url = validate_http_url(&url)?;
            let clean_headers = clean_header_map(headers);
            Ok(McpTransport::Sse {
                url: clean_url,
                headers: clean_headers,
                secret_header_keys,
            })
        }
    }
}

fn validate_http_url(raw: &str) -> Result<String, McpError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|err| {
        McpError::InvalidParams(format!("invalid MCP endpoint URL `{trimmed}`: {err}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(McpError::InvalidParams(
            "MCP HTTP/SSE endpoint URL must use `http://` or `https://` with a valid host"
                .to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn clean_header_map(headers: BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .into_iter()
        .filter_map(|(k, v)| {
            let k = k.trim().to_owned();
            (!k.is_empty()).then_some((k, v))
        })
        .collect()
}

fn normalize_allowlist(raw: Option<Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(list) = raw {
        for item in list {
            let trimmed = item.trim();
            if !trimmed.is_empty() && !out.iter().any(|existing: &String| existing == trimmed) {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn allowlist_permits(allowlist: &[String], agent_instance_id: Option<&str>) -> bool {
    if allowlist.is_empty() {
        return true;
    }
    match agent_instance_id {
        Some(id) => allowlist.iter().any(|allowed| allowed == id),
        None => true,
    }
}

fn sanitize_slot_suffix(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(96)
        .collect()
}

fn looks_like_secret_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    upper == "AUTHORIZATION"
        || upper == "X-API-KEY"
        || upper == "API-KEY"
        || upper.contains("TOKEN")
        || upper.contains("SECRET")
        || upper.contains("PASSWORD")
        || upper.contains("PASSWD")
        || upper.contains("CREDENTIAL")
        || upper.contains("API_KEY")
        || upper.contains("APIKEY")
        || upper.contains("PRIVATE_KEY")
        || upper.ends_with("_KEY")
}

/// Converts a discovered unredacted transport into a safe wire [`McpTransport`] (secret-looking
/// keys are redacted into `secret_env_keys` / `secret_header_keys` and never returned in plaintext).
fn sanitize_compiled_transport(compiled: &CompiledMcpTransport) -> McpTransport {
    match compiled {
        CompiledMcpTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => {
            let mut plain_env = BTreeMap::new();
            let mut secret_keys = Vec::new();
            for (k, v) in env {
                if looks_like_secret_key(k) {
                    secret_keys.push(k.clone());
                } else {
                    plain_env.insert(k.clone(), v.clone());
                }
            }
            McpTransport::Stdio {
                command: command.clone(),
                args: args.clone(),
                cwd: cwd.clone(),
                env: plain_env,
                secret_env_keys: secret_keys,
            }
        }
        CompiledMcpTransport::Http { url, headers } => {
            let mut plain_headers = BTreeMap::new();
            let mut secret_keys = Vec::new();
            for (k, v) in headers {
                if looks_like_secret_key(k) {
                    secret_keys.push(k.clone());
                } else {
                    plain_headers.insert(k.clone(), v.clone());
                }
            }
            McpTransport::Http {
                url: url.clone(),
                headers: plain_headers,
                secret_header_keys: secret_keys,
            }
        }
        CompiledMcpTransport::Sse { url, headers } => {
            let mut plain_headers = BTreeMap::new();
            let mut secret_keys = Vec::new();
            for (k, v) in headers {
                if looks_like_secret_key(k) {
                    secret_keys.push(k.clone());
                } else {
                    plain_headers.insert(k.clone(), v.clone());
                }
            }
            McpTransport::Sse {
                url: url.clone(),
                headers: plain_headers,
                secret_header_keys: secret_keys,
            }
        }
    }
}

fn split_secrets_for_import(
    compiled: CompiledMcpTransport,
) -> (
    McpTransport,
    BTreeMap<String, String>,
    BTreeMap<String, String>,
) {
    match compiled {
        CompiledMcpTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => {
            let mut plain_env = BTreeMap::new();
            let mut secret_env = BTreeMap::new();
            for (k, v) in env {
                if looks_like_secret_key(&k) {
                    secret_env.insert(k, v);
                } else {
                    plain_env.insert(k, v);
                }
            }
            let secret_keys: Vec<String> = secret_env.keys().cloned().collect();
            (
                McpTransport::Stdio {
                    command,
                    args,
                    cwd,
                    env: plain_env,
                    secret_env_keys: secret_keys,
                },
                secret_env,
                BTreeMap::new(),
            )
        }
        CompiledMcpTransport::Http { url, headers } => {
            let mut plain_headers = BTreeMap::new();
            let mut secret_headers = BTreeMap::new();
            for (k, v) in headers {
                if looks_like_secret_key(&k) {
                    secret_headers.insert(k, v);
                } else {
                    plain_headers.insert(k, v);
                }
            }
            let secret_keys: Vec<String> = secret_headers.keys().cloned().collect();
            (
                McpTransport::Http {
                    url,
                    headers: plain_headers,
                    secret_header_keys: secret_keys,
                },
                BTreeMap::new(),
                secret_headers,
            )
        }
        CompiledMcpTransport::Sse { url, headers } => {
            let mut plain_headers = BTreeMap::new();
            let mut secret_headers = BTreeMap::new();
            for (k, v) in headers {
                if looks_like_secret_key(&k) {
                    secret_headers.insert(k, v);
                } else {
                    plain_headers.insert(k, v);
                }
            }
            let secret_keys: Vec<String> = secret_headers.keys().cloned().collect();
            (
                McpTransport::Sse {
                    url,
                    headers: plain_headers,
                    secret_header_keys: secret_keys,
                },
                BTreeMap::new(),
                secret_headers,
            )
        }
    }
}

fn redact_transport_paths(transport: &mut McpTransport) {
    if let McpTransport::Stdio { cwd, .. } = transport {
        *cwd = None;
    }
}

fn redact_source_paths(source: &mut McpServerSource) {
    match source {
        McpServerSource::ProjectFile { path } | McpServerSource::ExternalCli { path, .. } => {
            *path = None;
        }
        McpServerSource::Builtin {} | McpServerSource::Managed {} => {}
    }
}

fn toggleable_builtin_to_entry(
    builtin: &ToggleableBuiltinMcp,
    enabled: bool,
    cached_probe: Option<McpProbeSummary>,
    redact_paths: bool,
) -> McpServerEntry {
    let last_probe = cached_probe.or_else(|| {
        Some(McpProbeSummary {
            ok: true,
            protocol_version: Some(PROBE_PROTOCOL_VERSION.to_owned()),
            server_name: Some(builtin.name.clone()),
            server_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            tools: builtin.tools.clone(),
            latency_ms: 0,
            error: None,
            probed_at_ms: Utc::now().timestamp_millis(),
        })
    });
    let url = if redact_paths {
        format!("builtin://{}", builtin.name)
    } else {
        builtin.endpoint.url.clone()
    };
    McpServerEntry {
        id: builtin.id.clone(),
        name: builtin.name.clone(),
        scope: McpServerScope::Global {},
        source: McpServerSource::Builtin {},
        pack: None,
        transport: McpTransport::Http {
            url,
            headers: BTreeMap::new(),
            secret_header_keys: Vec::new(),
        },
        enabled,
        agent_allowlist: Vec::new(),
        shadowed_by: None,
        last_probe,
    }
}

fn source_precedence_rank(source: &McpServerSource, scope: &McpServerScope) -> u8 {
    match (source, scope) {
        (McpServerSource::Builtin {}, _) => 0,
        (McpServerSource::Managed {}, McpServerScope::Project { .. }) => 1,
        (McpServerSource::ProjectFile { .. }, _) => 2,
        (McpServerSource::Managed {}, McpServerScope::Global {}) => 3,
        (McpServerSource::ExternalCli { cli, .. }, _) if cli == "claude-plugin" => 5,
        (McpServerSource::ExternalCli { .. }, _) => 4,
    }
}

fn precedence_rank(entry: &McpServerEntry) -> u8 {
    source_precedence_rank(&entry.source, &entry.scope)
}

fn apply_shadowing(entries: &mut [McpServerEntry]) {
    // Determine the highest-precedence enabled winner for each server name (case-insensitive),
    // including any distinct agent wire key reserved by an enabled built-in server.
    let mut winners: HashMap<String, (u8, String)> = HashMap::new();
    for entry in entries.iter() {
        if !entry.enabled {
            continue;
        }
        let rank = precedence_rank(entry);
        let mut keys = vec![entry.name.to_ascii_lowercase()];
        if entry.id == crate::computer_use::BUILTIN_COMPUTER_USE_MCP_ID {
            let wire_key = crate::computer_use::BUILTIN_COMPUTER_USE_WIRE_NAME.to_ascii_lowercase();
            if wire_key != keys[0] {
                keys.push(wire_key);
            }
        }
        for key in keys {
            match winners.get(&key) {
                Some((best_rank, _)) if *best_rank <= rank => {}
                _ => {
                    winners.insert(key, (rank, entry.id.clone()));
                }
            }
        }
    }

    for entry in entries.iter_mut() {
        let key = entry.name.to_ascii_lowercase();
        if let Some((_, winner_id)) = winners.get(&key)
            && winner_id != &entry.id
            && entry.enabled
        {
            entry.shadowed_by = Some(winner_id.clone());
        } else {
            entry.shadowed_by = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Read-Only External Config Parsers (JSONC / TOML / OpenCode / Claude)
// ---------------------------------------------------------------------------

fn scan_mcp_servers_json_file(
    path: &Path,
    source_kind: &str,
    scope: McpServerScope,
    source: McpServerSource,
    id_prefix: &str,
    out_records: &mut Vec<DiscoveredServerRecord>,
    out_files: &mut Vec<McpDiscoveredFile>,
) {
    let path_str = path.to_string_lossy().into_owned();
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: source_kind.to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("failed to read file: {err}")),
            });
            return;
        }
    };

    let stripped = match strip_jsonc(&raw) {
        Ok(s) => s,
        Err(reason) => {
            out_files.push(McpDiscoveredFile {
                source_kind: source_kind.to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(reason),
            });
            return;
        }
    };

    let parsed: Value = match serde_json::from_str(&stripped) {
        Ok(v) => v,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: source_kind.to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("invalid JSON: {err}")),
            });
            return;
        }
    };

    let pack = match &source {
        McpServerSource::ProjectFile { .. } => Some("project".to_owned()),
        McpServerSource::ExternalCli { cli, .. } => Some(cli.clone()),
        McpServerSource::Builtin {} | McpServerSource::Managed {} => None,
    };

    let mut count = 0u32;
    if let Some(servers_obj) = parsed.get("mcpServers").and_then(Value::as_object) {
        for (name, val) in servers_obj {
            if let Some((transport, enabled)) = parse_standard_mcp_server_value(val) {
                out_records.push(DiscoveredServerRecord {
                    id: format!("{id_prefix}{name}"),
                    name: name.clone(),
                    scope: scope.clone(),
                    source: source.clone(),
                    pack: pack.clone(),
                    compiled_transport: transport,
                    default_enabled: enabled,
                });
                count += 1;
            }
        }
    }

    out_files.push(McpDiscoveredFile {
        source_kind: source_kind.to_owned(),
        path: Some(path_str),
        server_count: count,
        diagnostic: None,
    });
}

fn scan_claude_json_file(
    path: &Path,
    project_id: Option<&ProjectId>,
    project_root: Option<&Path>,
    out_records: &mut Vec<DiscoveredServerRecord>,
    out_files: &mut Vec<McpDiscoveredFile>,
) {
    let path_str = path.to_string_lossy().into_owned();
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "claude".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("failed to read file: {err}")),
            });
            return;
        }
    };

    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "claude".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("invalid JSON: {err}")),
            });
            return;
        }
    };

    let source = McpServerSource::ExternalCli {
        cli: "claude".to_owned(),
        path: Some(path_str.clone()),
    };
    let mut count = 0u32;

    if let Some(servers_obj) = parsed.get("mcpServers").and_then(Value::as_object) {
        for (name, val) in servers_obj {
            if let Some((transport, enabled)) = parse_standard_mcp_server_value(val) {
                out_records.push(DiscoveredServerRecord {
                    id: format!("external:claude:{name}"),
                    name: name.clone(),
                    scope: McpServerScope::Global {},
                    source: source.clone(),
                    pack: Some("claude".to_owned()),
                    compiled_transport: transport,
                    default_enabled: enabled,
                });
                count += 1;
            }
        }
    }

    // Claude Code also stores per-directory MCP servers under `projects[cwd].mcpServers`.
    if let (Some(pid), Some(root), Some(projects_obj)) = (
        project_id,
        project_root,
        parsed.get("projects").and_then(Value::as_object),
    ) {
        let canonical_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let root_str = root.to_string_lossy().to_string();
        let canon_str = canonical_root.to_string_lossy().to_string();
        let matched = projects_obj
            .get(&root_str)
            .or_else(|| projects_obj.get(&canon_str));
        if let Some(servers_obj) = matched
            .and_then(|proj| proj.get("mcpServers"))
            .and_then(Value::as_object)
        {
            for (name, val) in servers_obj {
                if let Some((transport, enabled)) = parse_standard_mcp_server_value(val) {
                    out_records.push(DiscoveredServerRecord {
                        id: format!("external:claude:{}:{name}", pid.0),
                        name: name.clone(),
                        scope: McpServerScope::Project {
                            project_id: pid.clone(),
                        },
                        source: source.clone(),
                        pack: Some("claude".to_owned()),
                        compiled_transport: transport,
                        default_enabled: enabled,
                    });
                    count += 1;
                }
            }
        }
    }

    out_files.push(McpDiscoveredFile {
        source_kind: "claude".to_owned(),
        path: Some(path_str),
        server_count: count,
        diagnostic: None,
    });
}

fn scan_claude_plugin_mcp_files(
    claude_config_dir: &Path,
    out_records: &mut Vec<DiscoveredServerRecord>,
    out_files: &mut Vec<McpDiscoveredFile>,
) {
    let plugins = super::skills::discover_enabled_claude_plugins(claude_config_dir);
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    for (plugin_slug, display_pack_name, install_path) in plugins {
        let mcp_path = install_path.join(".mcp.json");
        if !mcp_path.is_file() {
            continue;
        }
        if let Ok(canon_file) = fs::canonicalize(&mcp_path)
            && !seen_files.insert(canon_file)
        {
            continue;
        }

        let path_str = mcp_path.to_string_lossy().into_owned();
        let raw = match fs::read_to_string(&mcp_path) {
            Ok(content) => content,
            Err(err) => {
                out_files.push(McpDiscoveredFile {
                    source_kind: "claude-plugin".to_owned(),
                    path: Some(path_str),
                    server_count: 0,
                    diagnostic: Some(format!("failed to read file: {err}")),
                });
                continue;
            }
        };

        let stripped = match strip_jsonc(&raw) {
            Ok(s) => s,
            Err(reason) => {
                out_files.push(McpDiscoveredFile {
                    source_kind: "claude-plugin".to_owned(),
                    path: Some(path_str),
                    server_count: 0,
                    diagnostic: Some(reason),
                });
                continue;
            }
        };

        let parsed: Value = match serde_json::from_str(&stripped) {
            Ok(v) => v,
            Err(err) => {
                out_files.push(McpDiscoveredFile {
                    source_kind: "claude-plugin".to_owned(),
                    path: Some(path_str),
                    server_count: 0,
                    diagnostic: Some(format!("invalid JSON: {err}")),
                });
                continue;
            }
        };

        let source = McpServerSource::ExternalCli {
            cli: "claude-plugin".to_owned(),
            path: Some(path_str.clone()),
        };

        // Claude Code plugin `.mcp.json` may use either `{"mcpServers": {...}}` or a top-level
        // `{"<server_name>": {...}}` map.
        let entries_obj = parsed
            .get("mcpServers")
            .and_then(Value::as_object)
            .or_else(|| parsed.as_object());

        let mut count = 0u32;
        if let Some(servers_obj) = entries_obj {
            for (name, val) in servers_obj {
                if let Some((transport, enabled)) = parse_standard_mcp_server_value(val) {
                    let expanded = expand_claude_plugin_root(transport, &install_path);
                    out_records.push(DiscoveredServerRecord {
                        id: format!("external:claude-plugin:{plugin_slug}:{name}"),
                        name: name.clone(),
                        scope: McpServerScope::Global {},
                        source: source.clone(),
                        pack: Some(display_pack_name.clone()),
                        compiled_transport: expanded,
                        default_enabled: enabled,
                    });
                    count += 1;
                }
            }
        }

        out_files.push(McpDiscoveredFile {
            source_kind: "claude-plugin".to_owned(),
            path: Some(path_str),
            server_count: count,
            diagnostic: None,
        });
    }
}

fn expand_claude_plugin_root(
    transport: CompiledMcpTransport,
    install_path: &Path,
) -> CompiledMcpTransport {
    let root = install_path.to_string_lossy();
    let expand = |s: String| s.replace("${CLAUDE_PLUGIN_ROOT}", root.as_ref());
    match transport {
        CompiledMcpTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => CompiledMcpTransport::Stdio {
            command: expand(command),
            args: args.into_iter().map(expand).collect(),
            cwd: cwd.map(expand),
            env: env.into_iter().map(|(k, v)| (k, expand(v))).collect(),
        },
        CompiledMcpTransport::Http { url, headers } => CompiledMcpTransport::Http {
            url: expand(url),
            headers: headers.into_iter().map(|(k, v)| (k, expand(v))).collect(),
        },
        CompiledMcpTransport::Sse { url, headers } => CompiledMcpTransport::Sse {
            url: expand(url),
            headers: headers.into_iter().map(|(k, v)| (k, expand(v))).collect(),
        },
    }
}

fn scan_codex_toml_file(
    path: &Path,
    out_records: &mut Vec<DiscoveredServerRecord>,
    out_files: &mut Vec<McpDiscoveredFile>,
) {
    let path_str = path.to_string_lossy().into_owned();
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "codex".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("failed to read file: {err}")),
            });
            return;
        }
    };

    let parsed: toml::Value = match toml::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "codex".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("invalid TOML: {err}")),
            });
            return;
        }
    };

    let source = McpServerSource::ExternalCli {
        cli: "codex".to_owned(),
        path: Some(path_str.clone()),
    };
    let mut count = 0u32;

    if let Some(table) = parsed.get("mcp_servers").and_then(toml::Value::as_table) {
        for (name, val) in table {
            let Ok(json_val) = serde_json::to_value(val) else {
                continue;
            };
            if let Some((transport, enabled)) = parse_standard_mcp_server_value(&json_val) {
                out_records.push(DiscoveredServerRecord {
                    id: format!("external:codex:{name}"),
                    name: name.clone(),
                    scope: McpServerScope::Global {},
                    source: source.clone(),
                    pack: Some("codex".to_owned()),
                    compiled_transport: transport,
                    default_enabled: enabled,
                });
                count += 1;
            }
        }
    }

    out_files.push(McpDiscoveredFile {
        source_kind: "codex".to_owned(),
        path: Some(path_str),
        server_count: count,
        diagnostic: None,
    });
}

fn scan_opencode_json_file(
    path: &Path,
    out_records: &mut Vec<DiscoveredServerRecord>,
    out_files: &mut Vec<McpDiscoveredFile>,
) {
    let path_str = path.to_string_lossy().into_owned();
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "opencode".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("failed to read file: {err}")),
            });
            return;
        }
    };

    let stripped = match strip_jsonc(&raw) {
        Ok(s) => s,
        Err(reason) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "opencode".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(reason),
            });
            return;
        }
    };

    let parsed: Value = match serde_json::from_str(&stripped) {
        Ok(v) => v,
        Err(err) => {
            out_files.push(McpDiscoveredFile {
                source_kind: "opencode".to_owned(),
                path: Some(path_str),
                server_count: 0,
                diagnostic: Some(format!("invalid JSON: {err}")),
            });
            return;
        }
    };

    let source = McpServerSource::ExternalCli {
        cli: "opencode".to_owned(),
        path: Some(path_str.clone()),
    };
    let mut count = 0u32;

    if let Some(mcp_obj) = parsed.get("mcp").and_then(Value::as_object) {
        for (name, val) in mcp_obj {
            if let Some((transport, enabled)) = parse_opencode_mcp_entry(val) {
                out_records.push(DiscoveredServerRecord {
                    id: format!("external:opencode:{name}"),
                    name: name.clone(),
                    scope: McpServerScope::Global {},
                    source: source.clone(),
                    pack: Some("opencode".to_owned()),
                    compiled_transport: transport,
                    default_enabled: enabled,
                });
                count += 1;
            }
        }
    }

    out_files.push(McpDiscoveredFile {
        source_kind: "opencode".to_owned(),
        path: Some(path_str),
        server_count: count,
        diagnostic: None,
    });
}

fn parse_import_json_value(
    value: &Value,
) -> Result<Vec<(String, CompiledMcpTransport, bool)>, McpError> {
    let Some(obj) = value.as_object() else {
        return Err(McpError::InvalidParams(
            "MCP import JSON must be a JSON object".to_owned(),
        ));
    };

    let mut out = Vec::new();
    if let Some(servers) = obj.get("mcpServers").and_then(Value::as_object) {
        for (name, entry) in servers {
            if let Some((transport, enabled)) = parse_standard_mcp_server_value(entry) {
                out.push((name.clone(), transport, enabled));
            }
        }
    }
    if let Some(mcp_map) = obj.get("mcp").and_then(Value::as_object) {
        for (name, entry) in mcp_map {
            if let Some((transport, enabled)) =
                parse_opencode_mcp_entry(entry).or_else(|| parse_standard_mcp_server_value(entry))
            {
                out.push((name.clone(), transport, enabled));
            }
        }
    }
    if out.is_empty() {
        // Also accept a flat map `{ "github": { "command": ... } }` for convenience.
        for (name, entry) in obj {
            if let Some((transport, enabled)) =
                parse_standard_mcp_server_value(entry).or_else(|| parse_opencode_mcp_entry(entry))
            {
                out.push((name.clone(), transport, enabled));
            }
        }
    }
    Ok(out)
}

fn parse_standard_mcp_server_value(val: &Value) -> Option<(CompiledMcpTransport, bool)> {
    let obj = val.as_object()?;
    let enabled = obj
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            !obj.get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        });

    let explicit_type = obj
        .get("type")
        .or_else(|| obj.get("transport"))
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase());

    if let Some(url) = obj
        .get("url")
        .or_else(|| obj.get("httpUrl"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut headers = parse_string_map(obj.get("headers"))
            .into_iter()
            .chain(parse_string_map(obj.get("http_headers")))
            .collect::<BTreeMap<_, _>>();
        if let Some(bearer_env) = obj
            .get("bearer_token_env_var")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(token) = std::env::var(bearer_env)
            && !token.is_empty()
        {
            headers
                .entry("Authorization".to_owned())
                .or_insert_with(|| format!("Bearer {token}"));
        }
        let is_sse = explicit_type.as_deref() == Some("sse");
        let transport = if is_sse {
            CompiledMcpTransport::Sse {
                url: url.to_owned(),
                headers,
            }
        } else {
            CompiledMcpTransport::Http {
                url: url.to_owned(),
                headers,
            }
        };
        return Some((transport, enabled));
    }

    if let Some(command) = obj
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let args = obj
            .get("args")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let env = parse_string_map(obj.get("env").or_else(|| obj.get("environment")));
        return Some((
            CompiledMcpTransport::Stdio {
                command: command.to_owned(),
                args,
                cwd,
                env,
            },
            enabled,
        ));
    }

    None
}

fn parse_opencode_mcp_entry(val: &Value) -> Option<(CompiledMcpTransport, bool)> {
    let obj = val.as_object()?;
    let ty = obj.get("type").and_then(Value::as_str)?.trim();
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    match ty {
        "local" => {
            let cmd_arr = obj.get("command").and_then(Value::as_array)?;
            let mut iter = cmd_arr
                .iter()
                .filter_map(|v| v.as_str().map(ToOwned::to_owned));
            let command = iter.next()?;
            if command.trim().is_empty() {
                return None;
            }
            let args: Vec<String> = iter.collect();
            let env = parse_string_map(obj.get("environment").or_else(|| obj.get("env")));
            Some((
                CompiledMcpTransport::Stdio {
                    command,
                    args,
                    cwd: None,
                    env,
                },
                enabled,
            ))
        }
        "remote" => {
            let url = obj
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())?
                .to_owned();
            let headers = parse_string_map(obj.get("headers"));
            Some((CompiledMcpTransport::Http { url, headers }, enabled))
        }
        _ => None,
    }
}

fn parse_string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Some(obj) = value.and_then(Value::as_object) else {
        return map;
    };
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            map.insert(k.clone(), s.to_owned());
        } else if v.is_number() || v.is_boolean() {
            map.insert(k.clone(), v.to_string());
        }
    }
    map
}

// ---------------------------------------------------------------------------
// Live MCP Probe Implementations (Stdio & Streamable HTTP / SSE)
// ---------------------------------------------------------------------------

async fn probe_stdio_mcp(
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
    effective_path: Option<&OsString>,
    process_tree: Option<&ProcessTreeRegistry>,
    timeout: Duration,
) -> Result<McpProbeSummary, String> {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(Path::new(command), &os_args);
    let mut cmd = Command::new(&resolved.program);
    cmd.args(&resolved.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }
    if let Some(path) = effective_path {
        cmd.env("PATH", path);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    configure_isolated_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn MCP command `{command}`: {err}"))?;
    let pid = child.id();
    let tracked = pid.and_then(|p| {
        capture_process_record(
            p,
            Some(command.to_owned()),
            Some("mcp-probe".to_owned()),
            None,
            None,
        )
    });
    if let (Some(reg), Some(record)) = (process_tree, &tracked)
        && let Err(err) = reg.register_process(record.clone())
    {
        debug!(pid = record.pid, error = %err, "failed to register MCP probe process");
    }

    let outcome = tokio::time::timeout(timeout, async {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "spawned MCP process missing stdin pipe".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "spawned MCP process missing stdout pipe".to_owned())?;
        let mut reader = BufReader::new(stdout);

        // 1. Send `initialize`
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": PROBE_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": "pigcode-host",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        });
        write_stdio_jsonrpc(&mut stdin, &init_req).await?;
        let init_resp = read_stdio_jsonrpc_response(&mut reader, 1).await?;
        let (protocol_version, server_name, server_version) = parse_initialize_result(&init_resp)?;

        // 2. Send `notifications/initialized`
        let initialized = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        write_stdio_jsonrpc(&mut stdin, &initialized).await?;

        // 3. Send `tools/list` (best-effort if server declares no tools capability)
        let tools_req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        write_stdio_jsonrpc(&mut stdin, &tools_req).await?;
        let tools = match read_stdio_jsonrpc_response(&mut reader, 2).await {
            Ok(resp) => parse_tools_list_result(&resp),
            Err(err) => {
                debug!(error = %err, "MCP tools/list failed after successful initialize");
                Vec::new()
            }
        };

        Ok(McpProbeSummary {
            ok: true,
            protocol_version,
            server_name,
            server_version,
            tools,
            latency_ms: 0,
            error: None,
            probed_at_ms: 0,
        })
    })
    .await;

    // Always clean up process tree after probe completes or times out.
    let grace = Duration::from_millis(250).min(DEFAULT_TERMINATE_GRACE);
    if let Some(rec) = &tracked {
        if let Some(reg) = process_tree {
            if let Err(err) = reg
                .terminate_and_unregister(rec.pid, rec.start_time_secs, rec.pgid, grace)
                .await
            {
                debug!(pid = rec.pid, error = %err, "failed to terminate/unregister MCP probe process");
            }
        } else if let Err(err) =
            terminate_process_tree(rec.pid, rec.start_time_secs, rec.pgid, grace).await
        {
            debug!(pid = rec.pid, error = %err, "failed to terminate MCP probe process tree");
        }
    }
    if let Err(err) = child.kill().await {
        debug!(error = %err, "MCP probe child.kill returned error (likely already exited)");
    }

    match outcome {
        Ok(res) => res,
        Err(_) => Err(format!(
            "MCP stdio probe timed out after {}s",
            timeout.as_secs()
        )),
    }
}

async fn write_stdio_jsonrpc<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    msg: &Value,
) -> Result<(), String> {
    let mut line =
        serde_json::to_string(msg).map_err(|err| format!("serialize MCP JSON-RPC: {err}"))?;
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .await
        .map_err(|err| format!("write to MCP stdin failed: {err}"))?;
    writer
        .flush()
        .await
        .map_err(|err| format!("flush MCP stdin failed: {err}"))
}

async fn read_stdio_jsonrpc_response<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    expected_id: i64,
) -> Result<Value, String> {
    let mut line = String::new();
    for _ in 0..MAX_PROBE_STDIO_LINES {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .map_err(|err| format!("read from MCP stdout failed: {err}"))?;
        if n == 0 {
            return Err("MCP server exited before responding".to_owned());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("id").and_then(Value::as_i64) == Some(expected_id) {
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("MCP server returned JSON-RPC error");
                return Err(msg.to_owned());
            }
            return Ok(val.get("result").cloned().unwrap_or(Value::Null));
        }
    }
    Err("exceeded maximum stdout lines waiting for MCP JSON-RPC response".to_owned())
}

async fn probe_http_mcp(
    url: &str,
    headers: &BTreeMap<String, String>,
    timeout: Duration,
) -> Result<McpProbeSummary, String> {
    let mut base_headers = headers.clone();
    base_headers
        .entry("content-type".to_owned())
        .or_insert_with(|| "application/json".to_owned());
    base_headers
        .entry("accept".to_owned())
        .or_insert_with(|| "application/json, text/event-stream".to_owned());

    // 1. POST `initialize`
    let init_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": PROBE_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "pigcode-host",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    }))
    .map_err(|err| format!("serialize MCP initialize: {err}"))?;

    let init_resp = send_http_request(
        Method::POST,
        url,
        &base_headers,
        Some(Bytes::from(init_body)),
        timeout,
        MAX_PROBE_HTTP_BYTES,
    )
    .await
    .map_err(|err| err.to_string())?;

    if !init_resp.status.is_success() {
        let preview = String::from_utf8_lossy(&init_resp.body);
        let snippet: String = preview.chars().take(240).collect();
        return Err(format!(
            "HTTP {} from MCP endpoint: {}",
            init_resp.status.as_u16(),
            snippet.trim()
        ));
    }

    if let Some(session_id) = init_resp.headers.get("mcp-session-id") {
        base_headers.insert("mcp-session-id".to_owned(), session_id.clone());
    }

    let init_payload = decode_http_or_sse_jsonrpc(&init_resp.body, Some(1))?;
    let (protocol_version, server_name, server_version) = parse_initialize_result(&init_payload)?;

    // 2. Best-effort `notifications/initialized`
    let notif_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized",
    }))
    .unwrap_or_default();
    if let Err(err) = send_http_request(
        Method::POST,
        url,
        &base_headers,
        Some(Bytes::from(notif_body)),
        timeout / 2,
        MAX_PROBE_HTTP_BYTES,
    )
    .await
    {
        debug!(error = %err, "best-effort MCP notifications/initialized failed");
    }

    // 3. POST `tools/list`
    let tools_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    }))
    .unwrap_or_default();
    let tools = match send_http_request(
        Method::POST,
        url,
        &base_headers,
        Some(Bytes::from(tools_body)),
        timeout,
        MAX_PROBE_HTTP_BYTES,
    )
    .await
    {
        Ok(resp) if resp.status.is_success() => decode_http_or_sse_jsonrpc(&resp.body, Some(2))
            .map(|res| parse_tools_list_result(&res))
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    Ok(McpProbeSummary {
        ok: true,
        protocol_version,
        server_name,
        server_version,
        tools,
        latency_ms: 0,
        error: None,
        probed_at_ms: 0,
    })
}

fn decode_http_or_sse_jsonrpc(body: &[u8], expected_id: Option<i64>) -> Result<Value, String> {
    let text = std::str::from_utf8(body)
        .map_err(|err| format!("non-UTF-8 MCP HTTP response: {err}"))?
        .trim();

    if text.starts_with('{') {
        let val: Value = serde_json::from_str(text)
            .map_err(|err| format!("invalid MCP JSON response: {err}"))?;
        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP server returned JSON-RPC error");
            return Err(msg.to_owned());
        }
        return Ok(val.get("result").cloned().unwrap_or(val));
    }

    // Parse SSE (`data: {...}`) stream events.
    let mut last_result: Option<Value> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = data.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if let Some(id) = expected_id
            && val.get("id").and_then(Value::as_i64) != Some(id)
        {
            continue;
        }
        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("MCP server returned JSON-RPC error");
            return Err(msg.to_owned());
        }
        last_result = Some(val.get("result").cloned().unwrap_or(val));
    }

    last_result.ok_or_else(|| "empty or unrecognized MCP HTTP/SSE response".to_owned())
}

type InitializeServerMeta = (Option<String>, Option<String>, Option<String>);

fn parse_initialize_result(result: &Value) -> Result<InitializeServerMeta, String> {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let server_info = result.get("serverInfo");
    let server_name = server_info
        .and_then(|s| s.get("name"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let server_version = server_info
        .and_then(|s| s.get("version"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok((protocol_version, server_name, server_version))
}

fn parse_tools_list_result(result: &Value) -> Vec<McpToolSummary> {
    let Some(arr) = result.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| {
            let name = item.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            Some(McpToolSummary {
                name: name.to_owned(),
                description,
            })
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Unit & Live Probe Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::{BodyExt, Full};
    use hyper::service::service_fn;
    use hyper::{Response, StatusCode};
    use hyper_util::rt::TokioIo;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    fn test_manager(dir: &TempDir, scan_roots: McpScanRoots) -> McpManager {
        let settings = SettingsStore::in_profile_dir(dir.path());
        let key = MasterKey::from_bytes([0xAB; 32]);
        McpManager::with_scan_roots(dir.path(), settings, key, None, scan_roots)
    }

    #[test]
    fn managed_crud_seals_secrets_and_protects_reserved_pigcode_name() {
        let dir = TempDir::new().expect("tempdir");
        let mgr = test_manager(&dir, McpScanRoots::default());

        // Reserved built-in name rejected.
        let reserved_err = mgr
            .upsert(McpUpsertParams {
                id: None,
                name: "pigcode".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Http {
                    url: "https://example.com/mcp".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::new(),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect_err("reserved name must fail");
        assert!(matches!(reserved_err, McpError::InvalidParams(_)));

        // Create HTTP server with secret Authorization header.
        let created = mgr
            .upsert(McpUpsertParams {
                id: None,
                name: "github".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Http {
                    url: "https://api.githubcopilot.com/mcp/".into(),
                    headers: BTreeMap::from([("X-Client".into(), "pigcode".into())]),
                    secret_header_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer ghp_secret_123".into(),
                )]),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect("create");
        assert_eq!(created.name, "github");
        match &created.transport {
            McpTransport::Http {
                headers,
                secret_header_keys,
                ..
            } => {
                assert_eq!(headers.get("X-Client").map(String::as_str), Some("pigcode"));
                assert_eq!(secret_header_keys, &vec!["Authorization".to_owned()]);
            }
            other => panic!("unexpected transport: {other:?}"),
        }

        // Settings file must NOT contain plaintext secret.
        let settings_raw =
            fs::read_to_string(dir.path().join("settings.json")).expect("read settings.json");
        assert!(!settings_raw.contains("ghp_secret_123"));

        // Updating without passing `secret_headers` preserves existing sealed secret.
        let updated = mgr
            .upsert(McpUpsertParams {
                id: Some(created.id.clone()),
                name: "github".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Http {
                    url: "https://api.githubcopilot.com/mcp/v2".into(),
                    headers: BTreeMap::from([("X-Client".into(), "pigcode".into())]),
                    secret_header_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::new(),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect("update");
        let (compiled, fp1) = mgr.compile_for_session(None, None, None).expect("compile");
        assert_eq!(compiled.len(), 1);
        match &compiled[0].transport {
            CompiledMcpTransport::Http { headers, .. } => {
                assert_eq!(
                    headers.get("Authorization").map(String::as_str),
                    Some("Bearer ghp_secret_123")
                );
            }
            other => panic!("unexpected compiled transport: {other:?}"),
        }

        // Clearing secret with empty string removes it and rotates fingerprint.
        let cleared = mgr
            .upsert(McpUpsertParams {
                id: Some(updated.id.clone()),
                name: "github".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Http {
                    url: "https://api.githubcopilot.com/mcp/v2".into(),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::from([("Authorization".into(), String::new())]),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect("clear secret");
        match &cleared.transport {
            McpTransport::Http {
                secret_header_keys, ..
            } => assert!(secret_header_keys.is_empty()),
            other => panic!("unexpected transport: {other:?}"),
        }
        let (_, fp2) = mgr
            .compile_for_session(None, None, None)
            .expect("compile 2");
        assert_ne!(fp1, fp2);

        // Delete removes managed server cleanly.
        assert!(mgr.delete(&created.id).expect("delete"));
        let list = mgr.list(None, None, false).expect("list");
        assert_eq!(list.servers.len(), 1); // only built-in `pigcode`
        assert_eq!(list.servers[0].id, BUILTIN_MCP_ID);
    }

    #[test]
    fn external_discovery_precedence_shadowing_and_non_mutating_toggle() {
        let dir = TempDir::new().expect("tempdir");
        let project_dir = dir.path().join("my-repo");
        fs::create_dir_all(&project_dir).unwrap();

        // Project `.mcp.json` (with JSONC comment & trailing comma)
        let project_mcp_path = project_dir.join(".mcp.json");
        fs::write(
            &project_mcp_path,
            r#"{
                // project shared server
                "mcpServers": {
                    "shared": { "command": "node", "args": ["proj.js"], "env": { "API_TOKEN": "proj-secret" } },
                }
            }"#,
        )
        .unwrap();

        // Claude `~/.claude.json` with same-name global server + project-specific server
        let claude_path = dir.path().join("claude.json");
        fs::write(
            &claude_path,
            json!({
                "mcpServers": {
                    "shared": { "command": "node", "args": ["claude.js"] },
                    "claude-only": { "type": "http", "url": "https://claude.example/mcp" }
                }
            })
            .to_string(),
        )
        .unwrap();

        // Codex `config.toml`
        let codex_path = dir.path().join("codex.toml");
        fs::write(
            &codex_path,
            r#"
[mcp_servers.codex_tool]
command = "npx"
args = ["-y", "codex-mcp"]
"#,
        )
        .unwrap();

        // OpenCode `opencode.json`
        let opencode_path = dir.path().join("opencode.json");
        fs::write(
            &opencode_path,
            r#"{
                "mcp": {
                    "oc_local": { "type": "local", "command": ["bunx", "demo-mcp"], "enabled": true },
                    "oc_remote": { "type": "remote", "url": "https://oc.example/mcp", "enabled": true }
                }
            }"#,
        )
        .unwrap();

        // Malformed Cursor config should yield a diagnostic, not fail discovery.
        let cursor_path = dir.path().join("cursor.json");
        fs::write(&cursor_path, "{ broken json ").unwrap();

        let mgr = test_manager(
            &dir,
            McpScanRoots {
                claude_config_path: Some(claude_path.clone()),
                claude_config_dir: None,
                codex_config_path: Some(codex_path),
                opencode_config_path: Some(opencode_path),
                cursor_config_path: Some(cursor_path),
            },
        );
        let pid = ProjectId("proj_1".into());

        // Add global managed `shared` (lower precedence than ProjectFile `.mcp.json`, higher than ExternalCli).
        mgr.upsert(McpUpsertParams {
            id: None,
            name: "shared".into(),
            scope: McpServerScope::Global {},
            transport: McpTransport::Stdio {
                command: "node".into(),
                args: vec!["global.js".into()],
                cwd: None,
                env: BTreeMap::new(),
                secret_env_keys: Vec::new(),
            },
            secret_env: BTreeMap::new(),
            secret_headers: BTreeMap::new(),
            enabled: Some(true),
            agent_allowlist: None,
        })
        .expect("upsert global shared");

        let listed = mgr
            .list(Some(&pid), Some(&project_dir), false)
            .expect("list desktop");
        // Verify malformed Cursor file surfaced diagnostic cleanly.
        assert!(
            listed
                .discovered_files
                .iter()
                .any(|f| f.source_kind == "cursor" && f.diagnostic.is_some())
        );

        // ProjectFile `shared` wins over Global Managed & ExternalCli `shared`.
        let builtin = listed
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_MCP_ID)
            .expect("builtin");
        assert_eq!(builtin.pack, None);
        let managed_shared = listed
            .servers
            .iter()
            .find(|s| matches!(s.source, McpServerSource::Managed {}) && s.name == "shared")
            .expect("managed shared");
        assert_eq!(managed_shared.pack, None);
        let proj_shared = listed
            .servers
            .iter()
            .find(|s| s.id == "project-file:proj_1:shared")
            .expect("project shared");
        assert!(proj_shared.shadowed_by.is_none());
        assert_eq!(proj_shared.pack.as_deref(), Some("project"));
        // Discovered secret key `API_TOKEN` must be redacted into `secret_env_keys`.
        match &proj_shared.transport {
            McpTransport::Stdio {
                env,
                secret_env_keys,
                ..
            } => {
                assert!(!env.contains_key("API_TOKEN"));
                assert_eq!(secret_env_keys, &vec!["API_TOKEN".to_owned()]);
            }
            other => panic!("unexpected: {other:?}"),
        }

        let claude_shared = listed
            .servers
            .iter()
            .find(|s| s.id == "external:claude:shared")
            .expect("claude shared");
        assert_eq!(
            claude_shared.shadowed_by.as_deref(),
            Some("project-file:proj_1:shared")
        );
        assert_eq!(claude_shared.pack.as_deref(), Some("claude"));
        assert_eq!(
            listed
                .servers
                .iter()
                .find(|s| s.id == "external:codex:codex_tool")
                .expect("codex tool")
                .pack
                .as_deref(),
            Some("codex")
        );
        assert_eq!(
            listed
                .servers
                .iter()
                .find(|s| s.id == "external:opencode:oc_local")
                .expect("opencode local")
                .pack
                .as_deref(),
            Some("opencode")
        );

        // Compile selects ProjectFile `shared` plus non-conflicting discovered servers.
        let (compiled, _) = mgr
            .compile_for_session(Some(&pid), Some(&project_dir), None)
            .expect("compile");
        let compiled_shared = compiled.iter().find(|s| s.name == "shared").unwrap();
        assert_eq!(compiled_shared.id, "project-file:proj_1:shared");
        assert!(compiled.iter().any(|s| s.name == "codex_tool"));
        assert!(compiled.iter().any(|s| s.name == "oc_local"));
        assert!(compiled.iter().any(|s| s.name == "oc_remote"));

        // Disable external `claude-only` without mutating `~/.claude.json`.
        let claude_before = fs::read_to_string(&claude_path).unwrap();
        let toggled = mgr
            .toggle(
                McpToggleParams {
                    id: "external:claude:claude-only".into(),
                    enabled: false,
                    project_id: Some(pid.clone()),
                },
                Some(&project_dir),
            )
            .expect("toggle external");
        assert!(!toggled.enabled);
        assert_eq!(fs::read_to_string(&claude_path).unwrap(), claude_before);
        let (compiled_after, _) = mgr
            .compile_for_session(Some(&pid), Some(&project_dir), None)
            .expect("compile after toggle");
        assert!(!compiled_after.iter().any(|s| s.name == "claude-only"));

        // Mobile redaction hides host paths.
        let mobile_list = mgr
            .list(Some(&pid), Some(&project_dir), true)
            .expect("mobile list");
        for f in &mobile_list.discovered_files {
            assert!(f.path.is_none());
        }
        for s in &mobile_list.servers {
            match &s.source {
                McpServerSource::ProjectFile { path }
                | McpServerSource::ExternalCli { path, .. } => assert!(path.is_none()),
                _ => {}
            }
        }
    }

    #[test]
    fn import_from_json_and_discovered_auto_seals_secrets() {
        let dir = TempDir::new().expect("tempdir");
        let mgr = test_manager(&dir, McpScanRoots::default());

        let result = mgr
            .import(
                McpImportParams {
                    source_id: None,
                    raw_json: Some(
                        r#"{
                            // paste from Claude/OpenCode
                            "mcpServers": {
                                "linear": {
                                    "type": "http",
                                    "url": "https://mcp.linear.app/mcp",
                                    "headers": {
                                        "Authorization": "Bearer lin_secret_999",
                                        "X-Team": "eng"
                                    }
                                }
                            }
                        }"#
                        .into(),
                    ),
                    scope: McpServerScope::Global {},
                    overwrite: false,
                },
                None,
            )
            .expect("import raw json");
        assert_eq!(result.imported.len(), 1);
        assert!(result.skipped.is_empty());
        match &result.imported[0].transport {
            McpTransport::Http {
                headers,
                secret_header_keys,
                ..
            } => {
                assert_eq!(headers.get("X-Team").map(String::as_str), Some("eng"));
                assert!(!headers.contains_key("Authorization"));
                assert_eq!(secret_header_keys, &vec!["Authorization".to_owned()]);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let settings_raw = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!settings_raw.contains("lin_secret_999"));
    }

    #[tokio::test]
    async fn live_http_mcp_probe_handshakes_and_lists_tools_with_sealed_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        // Spawn minimal real Streamable HTTP MCP mock server validating Authorization + session header.
        let server_task = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _served = hyper::server::conn::http1::Builder::new()
                        .serve_connection(
                            TokioIo::new(stream),
                            service_fn(|req: hyper::Request<hyper::body::Incoming>| async move {
                                let auth = req
                                    .headers()
                                    .get("authorization")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_owned();
                                let bytes = req
                                    .into_body()
                                    .collect()
                                    .await
                                    .map(|c| c.to_bytes())
                                    .unwrap_or_default();
                                if auth != "Bearer top-secret-token" {
                                    return Ok::<_, hyper::Error>(
                                        Response::builder()
                                            .status(StatusCode::UNAUTHORIZED)
                                            .body(Full::new(Bytes::from("unauthorized")))
                                            .unwrap(),
                                    );
                                }
                                let val: Value =
                                    serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                                let method =
                                    val.get("method").and_then(Value::as_str).unwrap_or("");
                                let id = val.get("id").cloned().unwrap_or(json!(null));
                                let body = match method {
                                    "initialize" => json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "protocolVersion": "2025-03-26",
                                            "capabilities": { "tools": {} },
                                            "serverInfo": { "name": "mock-http-mcp", "version": "0.9.1" }
                                        }
                                    })
                                    .to_string(),
                                    "tools/list" => json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {
                                            "tools": [
                                                { "name": "search_docs", "description": "Search project docs" },
                                                { "name": "run_query", "description": "Run read-only query" }
                                            ]
                                        }
                                    })
                                    .to_string(),
                                    _ => String::new(),
                                };
                                Ok(Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .header("mcp-session-id", "sess-42")
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap())
                            }),
                        )
                        .await;
                });
            }
        });

        let dir = TempDir::new().expect("tempdir");
        let mgr = test_manager(&dir, McpScanRoots::default());
        let saved = mgr
            .upsert(McpUpsertParams {
                id: None,
                name: "mock-http".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Http {
                    url: format!("http://{addr}/mcp"),
                    headers: BTreeMap::new(),
                    secret_header_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::from([(
                    "Authorization".into(),
                    "Bearer top-secret-token".into(),
                )]),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect("upsert");

        let probe = mgr.probe(&saved.id, None, None, None).await.expect("probe");
        assert!(probe.ok, "expected ok probe, got error: {:?}", probe.error);
        assert_eq!(probe.server_name.as_deref(), Some("mock-http-mcp"));
        assert_eq!(probe.server_version.as_deref(), Some("0.9.1"));
        assert_eq!(probe.tools.len(), 2);
        assert_eq!(probe.tools[0].name, "search_docs");

        server_task.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn live_stdio_mcp_probe_handshakes_and_cleans_up_process() {
        let dir = TempDir::new().expect("tempdir");
        let script = dir.path().join("mock-stdio-mcp.sh");
        fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"mock-stdio","version":"1.2.3"}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo_tool","description":"Echo back input"}]}}\n'
      ;;
  esac
done
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mgr = test_manager(&dir, McpScanRoots::default());
        let saved = mgr
            .upsert(McpUpsertParams {
                id: None,
                name: "mock-stdio".into(),
                scope: McpServerScope::Global {},
                transport: McpTransport::Stdio {
                    command: script.to_string_lossy().into_owned(),
                    args: Vec::new(),
                    cwd: None,
                    env: BTreeMap::new(),
                    secret_env_keys: Vec::new(),
                },
                secret_env: BTreeMap::new(),
                secret_headers: BTreeMap::new(),
                enabled: Some(true),
                agent_allowlist: None,
            })
            .expect("upsert");

        let probe = mgr.probe(&saved.id, None, None, None).await.expect("probe");
        assert!(probe.ok, "expected ok stdio probe, got: {:?}", probe.error);
        assert_eq!(probe.server_name.as_deref(), Some("mock-stdio"));
        assert_eq!(probe.tools.len(), 1);
        assert_eq!(probe.tools[0].name, "echo_tool");
    }

    #[test]
    fn claude_installed_plugins_mcp_discovery_expands_root_and_toggles_non_mutating() {
        let dir = TempDir::new().expect("tempdir");
        let claude_dir = dir.path().join("claude-config");
        let plugins_dir = claude_dir.join("plugins");
        fs::create_dir_all(&plugins_dir).unwrap();

        // Plugin 1: `{"mcpServers": {...}}` envelope with `${CLAUDE_PLUGIN_ROOT}` in command/args/cwd/env.
        let plugin_wrapped = dir.path().join("plugin-context7");
        fs::create_dir_all(&plugin_wrapped).unwrap();
        let wrapped_mcp_path = plugin_wrapped.join(".mcp.json");
        fs::write(
            &wrapped_mcp_path,
            r#"{
              "mcpServers": {
                "ctx7": {
                  "command": "${CLAUDE_PLUGIN_ROOT}/bin/ctx7-server",
                  "args": ["--root", "${CLAUDE_PLUGIN_ROOT}/data"],
                  "cwd": "${CLAUDE_PLUGIN_ROOT}",
                  "env": {
                    "PLUGIN_CACHE": "${CLAUDE_PLUGIN_ROOT}/cache",
                    "CTX7_API_KEY": "super-secret"
                  }
                }
              }
            }"#,
        )
        .unwrap();

        // Plugin 2: top-level `{"<server_name>": {...}}` envelope, including a name that collides
        // with standalone Codex config (scanned after Claude plugins) to verify precedence parity
        // between `list()` and `compile_for_session()`.
        let plugin_flat = dir.path().join("plugin-playwright");
        fs::create_dir_all(&plugin_flat).unwrap();
        let flat_mcp_path = plugin_flat.join(".mcp.json");
        let flat_mcp_raw = r#"{
          "playwright": {
            "command": "npx",
            "args": ["@playwright/mcp", "--config", "${CLAUDE_PLUGIN_ROOT}/pw.json"]
          },
          "shared-cli": {
            "command": "${CLAUDE_PLUGIN_ROOT}/bin/plugin-shared"
          }
        }"#;
        fs::write(&flat_mcp_path, flat_mcp_raw).unwrap();

        let codex_path = dir.path().join("codex-config.toml");
        fs::write(
            &codex_path,
            r#"
[mcp_servers.shared-cli]
command = "codex-shared-bin"
args = ["--from-codex"]
"#,
        )
        .unwrap();

        let cursor_path = dir.path().join("cursor-mcp.json");
        fs::write(
            &cursor_path,
            r#"{"mcpServers": {"cursor-srv": {"command": "cursor-mcp-bin"}}}"#,
        )
        .unwrap();

        // Plugin 3: explicitly disabled via `settings.json["enabledPlugins"]`.
        let plugin_disabled = dir.path().join("plugin-disabled");
        fs::create_dir_all(&plugin_disabled).unwrap();
        fs::write(
            plugin_disabled.join(".mcp.json"),
            r#"{"disabledSrv": {"command": "node", "args": ["disabled.js"]}}"#,
        )
        .unwrap();

        let installed_json = json!({
            "version": 2,
            "plugins": {
                "context7@claude-plugins-official": [
                    {
                        "scope": "user",
                        "installPath": plugin_wrapped.to_string_lossy(),
                        "lastUpdated": "2026-03-01T00:00:00Z"
                    }
                ],
                "playwright@claude-plugins-official": [
                    {
                        "scope": "user",
                        "installPath": plugin_flat.to_string_lossy(),
                        "lastUpdated": "2026-03-01T00:00:00Z"
                    }
                ],
                "disabled-pack@marketplace": [
                    {
                        "scope": "user",
                        "installPath": plugin_disabled.to_string_lossy(),
                        "lastUpdated": "2026-03-01T00:00:00Z"
                    }
                ]
            }
        });
        fs::write(
            plugins_dir.join("installed_plugins.json"),
            serde_json::to_string_pretty(&installed_json).unwrap(),
        )
        .unwrap();

        let mgr = test_manager(
            &dir,
            McpScanRoots {
                claude_config_dir: Some(claude_dir.clone()),
                codex_config_path: Some(codex_path),
                cursor_config_path: Some(cursor_path),
                ..McpScanRoots::default()
            },
        );

        // 1. Without `settings.json` (`enabledPlugins` absent), all three plugins are discovered.
        let listed_all = mgr.list(None, None, false).expect("list without settings");
        assert!(
            listed_all
                .servers
                .iter()
                .any(|s| s.id == "external:claude-plugin:disabled-pack-marketplace:disabledSrv")
        );

        // 2. With `enabledPlugins`, `true` is included and `false` is excluded.
        fs::write(
            claude_dir.join("settings.json"),
            serde_json::to_string_pretty(&json!({
                "enabledPlugins": {
                    "context7@claude-plugins-official": true,
                    "playwright@claude-plugins-official": true,
                    "disabled-pack@marketplace": false
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let listed = mgr.list(None, None, false).expect("list with settings");
        assert!(
            !listed
                .servers
                .iter()
                .any(|s| s.id == "external:claude-plugin:disabled-pack-marketplace:disabledSrv"),
            "explicitly disabled Claude plugin must be excluded"
        );

        let wrapped_root_str = plugin_wrapped.to_string_lossy().into_owned();
        let flat_root_str = plugin_flat.to_string_lossy().into_owned();

        let ctx7 = listed
            .servers
            .iter()
            .find(|s| s.id == "external:claude-plugin:context7-claude-plugins-official:ctx7")
            .expect("wrapped mcpServers plugin entry must be discovered");
        assert!(matches!(
            &ctx7.source,
            McpServerSource::ExternalCli { cli, path: Some(_) } if cli == "claude-plugin"
        ));
        assert_eq!(ctx7.pack.as_deref(), Some("context7"));
        match &ctx7.transport {
            McpTransport::Stdio {
                command,
                args,
                cwd,
                env,
                secret_env_keys,
            } => {
                assert_eq!(command, &format!("{wrapped_root_str}/bin/ctx7-server"));
                assert_eq!(
                    args,
                    &vec!["--root".to_owned(), format!("{wrapped_root_str}/data")]
                );
                assert_eq!(cwd.as_deref(), Some(wrapped_root_str.as_str()));
                assert_eq!(
                    env.get("PLUGIN_CACHE").map(String::as_str),
                    Some(format!("{wrapped_root_str}/cache").as_str())
                );
                assert!(!env.contains_key("CTX7_API_KEY"));
                assert_eq!(secret_env_keys, &vec!["CTX7_API_KEY".to_owned()]);
            }
            other => panic!("expected stdio transport for ctx7, got {other:?}"),
        }

        let pw = listed
            .servers
            .iter()
            .find(|s| {
                s.id == "external:claude-plugin:playwright-claude-plugins-official:playwright"
            })
            .expect("top-level map plugin entry must be discovered");
        assert_eq!(pw.pack.as_deref(), Some("playwright"));
        assert_eq!(
            listed
                .servers
                .iter()
                .find(|s| s.id == "external:cursor:cursor-srv")
                .expect("cursor server")
                .pack
                .as_deref(),
            Some("cursor")
        );
        match &pw.transport {
            McpTransport::Stdio { command, args, .. } => {
                assert_eq!(command, "npx");
                assert_eq!(
                    args,
                    &vec![
                        "@playwright/mcp".to_owned(),
                        "--config".to_owned(),
                        format!("{flat_root_str}/pw.json")
                    ]
                );
            }
            other => panic!("expected stdio transport for playwright, got {other:?}"),
        }

        // Verify standalone Codex (`shared-cli`) shadows the Claude plugin entry in BOTH `list()`
        // and `compile_for_session()`, even though Claude plugins are scanned earlier.
        let plugin_shared = listed
            .servers
            .iter()
            .find(|s| {
                s.id == "external:claude-plugin:playwright-claude-plugins-official:shared-cli"
            })
            .expect("plugin shared-cli entry");
        assert_eq!(
            plugin_shared.shadowed_by.as_deref(),
            Some("external:codex:shared-cli")
        );
        let codex_shared = listed
            .servers
            .iter()
            .find(|s| s.id == "external:codex:shared-cli")
            .expect("codex shared-cli entry");
        assert_eq!(codex_shared.shadowed_by, None);

        // Verify `compile_for_session` carries expanded `${CLAUDE_PLUGIN_ROOT}` values and picks
        // the unshadowed standalone Codex entry over the shadowed Claude plugin entry.
        let (compiled, _fp) = mgr
            .compile_for_session(None, None, None)
            .expect("compile_for_session");
        let compiled_shared = compiled
            .iter()
            .find(|s| s.name == "shared-cli")
            .expect("shared-cli in compiled session");
        assert_eq!(compiled_shared.id, "external:codex:shared-cli");
        match &compiled_shared.transport {
            CompiledMcpTransport::Stdio { command, .. } => {
                assert_eq!(command, "codex-shared-bin");
            }
            other => panic!("expected compiled stdio transport for shared-cli, got {other:?}"),
        }
        let compiled_ctx7 = compiled
            .iter()
            .find(|s| s.name == "ctx7")
            .expect("ctx7 in compiled session");
        match &compiled_ctx7.transport {
            CompiledMcpTransport::Stdio {
                command,
                args,
                cwd,
                env,
            } => {
                assert_eq!(
                    command.as_str(),
                    format!("{wrapped_root_str}/bin/ctx7-server")
                );
                assert_eq!(args[1], format!("{wrapped_root_str}/data"));
                assert_eq!(cwd.as_deref(), Some(wrapped_root_str.as_str()));
                assert_eq!(
                    env.get("PLUGIN_CACHE").map(String::as_str),
                    Some(format!("{wrapped_root_str}/cache").as_str())
                );
                assert_eq!(
                    env.get("CTX7_API_KEY").map(String::as_str),
                    Some("super-secret")
                );
            }
            other => panic!("expected compiled stdio transport, got {other:?}"),
        }

        // Non-mutating toggle disables `playwright` in Pigcode without modifying `.mcp.json`.
        let toggled = mgr
            .toggle(
                McpToggleParams {
                    id: "external:claude-plugin:playwright-claude-plugins-official:playwright"
                        .into(),
                    enabled: false,
                    project_id: None,
                },
                None,
            )
            .expect("toggle plugin MCP server");
        assert!(!toggled.enabled);
        assert_eq!(
            fs::read_to_string(&flat_mcp_path).unwrap(),
            flat_mcp_raw,
            "toggling an external Claude plugin MCP server must never mutate .mcp.json"
        );

        let (compiled_after, _fp_after) = mgr
            .compile_for_session(None, None, None)
            .expect("compile after toggle");
        assert!(
            !compiled_after.iter().any(|s| s.name == "playwright"),
            "disabled plugin MCP server must be omitted from session compilation"
        );

        // Delete on read-only plugin MCP server must be refused.
        assert!(
            mgr.delete("external:claude-plugin:playwright-claude-plugins-official:playwright")
                .is_err()
        );
    }

    #[test]
    fn builtin_computer_use_uses_desktop_control_wire_key_and_blocks_collisions() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};

        use crate::agents::acp::permissions::build_acp_mcp_servers_with_diagnostics;
        use crate::agents::codex::protocol::build_thread_mcp_config;
        use crate::computer_use::{
            BUILTIN_BROWSER_USE_MCP_ID, BUILTIN_BROWSER_USE_SERVER_NAME,
            BUILTIN_COMPUTER_USE_MCP_ID, BUILTIN_COMPUTER_USE_SERVER_NAME,
            BUILTIN_COMPUTER_USE_WIRE_NAME,
        };

        let dir = TempDir::new().expect("tempdir");

        // External Codex config defines `[mcp_servers.computer-use]` (stdio) and external Claude
        // config defines `"desktop-control"` (stdio) to verify both UI name and wire key collision
        // protection when `builtin:computer-use` is enabled.
        let codex_path = dir.path().join("codex.toml");
        fs::write(
            &codex_path,
            r#"
[mcp_servers.computer-use]
command = "codex-cu-stdio"
args = ["--stdio"]
"#,
        )
        .unwrap();

        let claude_path = dir.path().join("claude.json");
        fs::write(
            &claude_path,
            json!({
                "mcpServers": {
                    "desktop-control": { "command": "ext-desktop-control", "args": ["--ext"] },
                    "custom-ok": { "command": "ext-custom", "args": [] }
                }
            })
            .to_string(),
        )
        .unwrap();

        let mgr = test_manager(
            &dir,
            McpScanRoots {
                claude_config_path: Some(claude_path),
                codex_config_path: Some(codex_path),
                ..McpScanRoots::default()
            },
        );

        let cu_url = "http://127.0.0.1:41234/mcp/test/computer-use";
        let bu_url = "http://127.0.0.1:41234/mcp/test/browser-use";
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41234);

        mgr.register_toggleable_builtin(ToggleableBuiltinMcp {
            id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
            name: BUILTIN_COMPUTER_USE_SERVER_NAME.to_owned(),
            endpoint: McpBridgeEndpoint {
                addr,
                path: "/mcp/test/computer-use".to_owned(),
                url: cu_url.to_owned(),
            },
            default_enabled: true,
            tools: Vec::new(),
        });
        mgr.register_toggleable_builtin(ToggleableBuiltinMcp {
            id: BUILTIN_BROWSER_USE_MCP_ID.to_owned(),
            name: BUILTIN_BROWSER_USE_SERVER_NAME.to_owned(),
            endpoint: McpBridgeEndpoint {
                addr,
                path: "/mcp/test/browser-use".to_owned(),
                url: bu_url.to_owned(),
            },
            default_enabled: true,
            tools: Vec::new(),
        });

        // 1. UI listing preserves clean user-facing `"computer-use"` name and marks conflicting
        //    external `"computer-use"` and `"desktop-control"` entries as shadowed.
        let listed = mgr.list(None, None, false).expect("list");
        let cu_entry = listed
            .servers
            .iter()
            .find(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID)
            .expect("builtin:computer-use entry");
        assert_eq!(cu_entry.name, "computer-use");
        assert!(cu_entry.enabled);
        assert_eq!(cu_entry.shadowed_by, None);

        let ext_cu = listed
            .servers
            .iter()
            .find(|s| s.id == "external:codex:computer-use")
            .expect("external codex computer-use");
        assert_eq!(
            ext_cu.shadowed_by.as_deref(),
            Some(BUILTIN_COMPUTER_USE_MCP_ID)
        );
        let ext_dc = listed
            .servers
            .iter()
            .find(|s| s.id == "external:claude:desktop-control")
            .expect("external claude desktop-control");
        assert_eq!(
            ext_dc.shadowed_by.as_deref(),
            Some(BUILTIN_COMPUTER_USE_MCP_ID)
        );

        // 2. Session compilation reserves BOTH `"computer-use"` and `"desktop-control"` for rank-0
        //    `builtin:computer-use`, excluding external collisions while keeping unrelated servers.
        let (compiled, _) = mgr.compile_for_session(None, None, None).expect("compile");
        assert!(
            compiled
                .iter()
                .any(|s| s.id == BUILTIN_COMPUTER_USE_MCP_ID && s.name == "computer-use")
        );
        assert!(
            compiled
                .iter()
                .any(|s| s.id == BUILTIN_BROWSER_USE_MCP_ID && s.name == "browser-use")
        );
        assert!(compiled.iter().any(|s| s.name == "custom-ok"));
        assert!(
            !compiled
                .iter()
                .any(|s| s.id == "external:codex:computer-use"),
            "external codex computer-use must be excluded when builtin:computer-use is enabled"
        );
        assert!(
            !compiled
                .iter()
                .any(|s| s.id == "external:claude:desktop-control"),
            "external desktop-control must be excluded to prevent wire collision with builtin:computer-use"
        );

        // 3. Claude `--mcp-config` JSON uses `"desktop-control"` wire key, NEVER reserved `"computer-use"`.
        let claude_json = McpManager::build_claude_mcp_config_json(None, &compiled);
        let claude_servers = claude_json["mcpServers"]
            .as_object()
            .expect("claude mcpServers object");
        assert!(
            !claude_servers.contains_key("computer-use"),
            "Claude --mcp-config must never emit reserved key `computer-use`"
        );
        assert_eq!(
            claude_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["url"],
            cu_url
        );
        assert_eq!(claude_servers["browser-use"]["url"], bu_url);
        assert_eq!(claude_servers["custom-ok"]["command"], "ext-custom");

        // 4. Codex `config.mcp_servers` uses `"desktop-control"` wire key + `"enabled": true`.
        let codex_cfg = build_thread_mcp_config(None, &compiled).expect("codex mcp config");
        let codex_servers = codex_cfg["mcp_servers"]
            .as_object()
            .expect("codex mcp_servers object");
        assert!(
            !codex_servers.contains_key("computer-use"),
            "Codex config.mcp_servers must never collide with ~/.codex/config.toml `computer-use`"
        );
        assert_eq!(codex_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["url"], cu_url);
        assert_eq!(
            codex_servers[BUILTIN_COMPUTER_USE_WIRE_NAME]["enabled"],
            json!(true)
        );
        assert_eq!(codex_servers["browser-use"]["url"], bu_url);
        assert_eq!(codex_servers["browser-use"]["enabled"], json!(true));
        assert_eq!(codex_servers["custom-ok"]["enabled"], json!(true));

        // 5. ACP `mcpServers` array uses `"name": "desktop-control"`, NOT `"computer-use"`.
        let acp_outcome =
            build_acp_mcp_servers_with_diagnostics(None, &compiled, true, true, None, &[]);
        let acp_names: Vec<&str> = acp_outcome
            .servers
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        assert!(
            !acp_names.contains(&"computer-use"),
            "ACP mcpServers must not emit `computer-use`, got {acp_names:?}"
        );
        let acp_dc = acp_outcome
            .servers
            .iter()
            .find(|s| s["name"] == BUILTIN_COMPUTER_USE_WIRE_NAME)
            .expect("ACP desktop-control entry");
        assert_eq!(acp_dc["type"], "http");
        assert_eq!(acp_dc["url"], cu_url);
        assert!(acp_names.contains(&"browser-use"));

        // 6. Disabling `builtin:computer-use` lifts the wire-name reservation so external
        //    `"desktop-control"` compiles cleanly.
        mgr.toggle(
            McpToggleParams {
                id: BUILTIN_COMPUTER_USE_MCP_ID.to_owned(),
                enabled: false,
                project_id: None,
            },
            None,
        )
        .expect("toggle builtin cu off");
        let (compiled_off, _) = mgr
            .compile_for_session(None, None, None)
            .expect("compile after disabling builtin cu");
        assert!(
            compiled_off
                .iter()
                .any(|s| s.id == "external:claude:desktop-control"),
            "external desktop-control must be compiled when builtin:computer-use is disabled"
        );
    }
}
