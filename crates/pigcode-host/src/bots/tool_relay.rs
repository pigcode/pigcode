//! Zero-secret Host-side MCP proxy (`BotToolRelay`), `tool_grants` matcher, and lazy
//! `tool_search` / `tool_describe` catalog mounted beneath `/mcp/<uuid>/relay` on [`McpBridge`].
//!
//! Security guarantees:
//! - Bot CLI subprocesses (Claude, Codex, ACP) NEVER receive third-party MCP credentials
//!   (`headers`, `env`, or raw stdio `command`). Instead, `RunScheduler` rewrites compiled third-party
//!   MCP servers into secret-free loopback HTTP endpoints `/mcp/<uuid>/relay/<grant_token>/<slug>`.
//! - Every `grant_token` is scoped to a single active Bot run and automatically revoked when the
//!   run's `ActiveBotRunLease` drops, or immediately on `ESTOP` / Bot pause / Bot deletion.
//! - Every `tools/list` and `tools/call` enforces the Bot's `tool_grants` allow/deny rules and
//!   routes external actions through `BotService`'s policy engine & audit log before Host-side
//!   upstream credential injection.
//! - A compact virtual `_catalog` endpoint exposes `tool_search` and `tool_describe` so Bots can
//!   discover third-party MCP tool schemas lazily without bloating initial prompt context.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use pigcode_protocol::{BotId, BotToolGrants, InitiatorKind, RunId, ThreadId};
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex as AsyncMutex;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::adapter::{BoxFuture, CancelSignal};
use crate::agents::mcp_bridge::McpSubrouteHandler;
use crate::agents::process_tree::{configure_isolated_command, resolve_windows_shim_command};
use crate::agents::scheduler::CompiledMcpRewriter;
use crate::capabilities::{CompiledMcpServer, CompiledMcpTransport, send_http_request};

use super::approvals::HandoffPolicyCap;
use super::policy::redact_inline_secrets;
use super::service::{BotService, BotServiceInner};

/// Pluggable sub-route prefix mounted on [`crate::agents::mcp_bridge::McpBridge`].
pub const BOT_TOOL_RELAY_PREFIX: &str = "relay";

/// Reserved virtual server slug exposing lazy `tool_search` and `tool_describe`.
pub const BOT_TOOL_CATALOG_SLUG: &str = "_catalog";

/// Display name of the virtual lazy-discovery MCP server injected into Bot runs.
pub const BOT_TOOL_CATALOG_SERVER_NAME: &str = "pigcode-tool-catalog";

const RELAY_PROTOCOL_VERSION: &str = "2025-03-26";
const UPSTREAM_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_STDIO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_UPSTREAM_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_STDIO_LINE_BYTES: usize = 4 * 1024 * 1024;
const CATALOG_CACHE_TTL: Duration = Duration::from_secs(60);
const DEFAULT_TOOL_SEARCH_LIMIT: usize = 10;
const MAX_TOOL_SEARCH_LIMIT: usize = 50;

/// Safe baseline host environment keys inherited by Host-proxied stdio MCP servers before
/// applying their own unsealed `env` map.
const SAFE_STDIO_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "APPDATA",
    "LOCALAPPDATA",
    "USERPROFILE",
];

/// Parses `bots.tool_grants_json` (`serde_json::Value`) into [`BotToolGrants`].
///
/// Accepts both the canonical [`BotToolGrants`] wire schema (`allowedServers`, `deniedServers`,
/// `allowedTools`, `deniedTools`) and legacy map formats such as `{"github": ["list_issues"]}`.
#[must_use]
pub fn parse_bot_tool_grants(raw: &Value) -> BotToolGrants {
    let Some(obj) = raw.as_object() else {
        return BotToolGrants::default();
    };
    if obj.is_empty() {
        return BotToolGrants::default();
    }

    let has_canonical_key = obj.contains_key("allowedServers")
        || obj.contains_key("deniedServers")
        || obj.contains_key("allowedTools")
        || obj.contains_key("deniedTools")
        || obj.contains_key("allowed_servers")
        || obj.contains_key("denied_servers")
        || obj.contains_key("allowed_tools")
        || obj.contains_key("denied_tools");

    if has_canonical_key {
        return BotToolGrants {
            allowed_servers: extract_string_list(obj, &["allowedServers", "allowed_servers"]),
            denied_servers: extract_string_list(obj, &["deniedServers", "denied_servers"]),
            allowed_tools: extract_tool_patterns(obj, &["allowedTools", "allowed_tools"]),
            denied_tools: extract_tool_patterns(obj, &["deniedTools", "denied_tools"]),
        };
    }

    // Legacy map form: `{ "github": ["list_issues", "get_issue"] }`
    // Note: an explicit empty array `{ "github": [] }` means "deny all tools on github" (fail-closed,
    // NEVER falling back to allow-all).
    let mut allowed_tools = Vec::new();
    let mut denied_servers = Vec::new();
    let mut saw_server_entry = false;
    for (server, val) in obj {
        let server_trimmed = server.trim();
        if server_trimmed.is_empty() {
            continue;
        }
        if let Some(arr) = val.as_array() {
            saw_server_entry = true;
            let mut added_for_server = 0usize;
            for item in arr {
                if let Some(tool) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    allowed_tools.push(format!("{server_trimmed}:{tool}"));
                    added_for_server += 1;
                }
            }
            if added_for_server == 0 {
                denied_servers.push(server_trimmed.to_owned());
            }
        }
    }
    let allowed_servers = if saw_server_entry && allowed_tools.is_empty() {
        // Every listed server granted zero tools -> fail-closed deny all servers/tools.
        vec!["__none__".to_owned()]
    } else {
        Vec::new()
    };
    BotToolGrants {
        allowed_servers,
        denied_servers,
        allowed_tools,
        ..BotToolGrants::default()
    }
}

fn extract_string_list(obj: &Map<String, Value>, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        if let Some(arr) = obj.get(*key).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(s.to_owned());
                }
            }
        }
    }
    out
}

fn extract_tool_patterns(obj: &Map<String, Value>, keys: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for key in keys {
        match obj.get(*key) {
            Some(Value::Array(arr)) => {
                for v in arr {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        out.push(s.to_owned());
                    }
                }
            }
            Some(Value::Object(map)) => {
                for (server, val) in map {
                    let server_trimmed = server.trim();
                    if server_trimmed.is_empty() {
                        continue;
                    }
                    if let Some(arr) = val.as_array() {
                        for v in arr {
                            if let Some(tool) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                            {
                                out.push(format!("{server_trimmed}:{tool}"));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Case-insensitive linear-time glob matcher supporting `*` wildcards (no regex backtracking).
#[must_use]
pub fn glob_matches_ci(pattern: &str, value: &str) -> bool {
    let pat: Vec<char> = pattern.trim().to_ascii_lowercase().chars().collect();
    let val: Vec<char> = value.trim().to_ascii_lowercase().chars().collect();
    if pat.is_empty() {
        return false;
    }
    let (mut p, mut v) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx = 0usize;

    while v < val.len() {
        if p < pat.len() && pat[p] == val[v] {
            p += 1;
            v += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star_idx = Some(p);
            match_idx = v;
            p += 1;
        } else if let Some(star) = star_idx {
            p = star + 1;
            match_idx += 1;
            v = match_idx;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

fn server_matches_pattern(pattern: &str, server_id: &str, server_name: &str) -> bool {
    glob_matches_ci(pattern, server_id) || glob_matches_ci(pattern, server_name)
}

fn tool_matches_pattern(
    pattern: &str,
    server_id: &str,
    server_name: &str,
    tool_name: &str,
) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return false;
    }
    // 1. Explicit `server:tool` qualifier.
    if let Some((srv_pat, tool_pat)) = trimmed.split_once(':') {
        return server_matches_pattern(srv_pat, server_id, server_name)
            && glob_matches_ci(tool_pat, tool_name);
    }
    // 2. Canonical MCP qualified tool name `mcp__<server>__<tool>`.
    if let Some(rest) = trimmed
        .strip_prefix("mcp__")
        .or_else(|| trimmed.strip_prefix("MCP__"))
        && let Some((srv_pat, tool_pat)) = rest.split_once("__")
    {
        return server_matches_pattern(srv_pat, server_id, server_name)
            && glob_matches_ci(tool_pat, tool_name);
    }
    // 3. `server__tool` qualifier ONLY when the prefix matches the server; otherwise fall through
    //    to matching bare tool names that legitimately contain `__` (e.g. `v1__delete_user`).
    if let Some((srv_pat, tool_pat)) = trimmed.split_once("__")
        && server_matches_pattern(srv_pat, server_id, server_name)
        && glob_matches_ci(tool_pat, tool_name)
    {
        return true;
    }
    glob_matches_ci(trimmed, tool_name)
}

/// Returns `true` when `grants` permits a Bot to connect to the MCP server `(server_id, server_name)`.
#[must_use]
pub fn grants_allow_server(grants: &BotToolGrants, server_id: &str, server_name: &str) -> bool {
    if grants
        .denied_servers
        .iter()
        .any(|pat| server_matches_pattern(pat, server_id, server_name))
    {
        return false;
    }
    if !grants.allowed_servers.is_empty() {
        return grants
            .allowed_servers
            .iter()
            .any(|pat| server_matches_pattern(pat, server_id, server_name));
    }
    true
}

/// Returns `true` when `grants` permits invoking `tool_name` on `(server_id, server_name)`.
#[must_use]
pub fn grants_allow_tool(
    grants: &BotToolGrants,
    server_id: &str,
    server_name: &str,
    tool_name: &str,
) -> bool {
    if !grants_allow_server(grants, server_id, server_name) {
        return false;
    }
    if grants
        .denied_tools
        .iter()
        .any(|pat| tool_matches_pattern(pat, server_id, server_name, tool_name))
    {
        return false;
    }
    if !grants.allowed_tools.is_empty() {
        return grants
            .allowed_tools
            .iter()
            .any(|pat| tool_matches_pattern(pat, server_id, server_name, tool_name));
    }
    true
}

/// Checks whether `grants` explicitly denies a built-in `pigcode` Host tool (matching both the
/// legacy `"pigcode"` alias and the canonical `MCP_SERVER_NAME` `"pigcode-mcp-bridge"`).
#[must_use]
pub fn grants_allow_builtin_tool(grants: &BotToolGrants, tool_name: &str) -> bool {
    !grants.denied_tools.iter().any(|pat| {
        tool_matches_pattern(
            pat,
            "pigcode",
            crate::agents::mcp_bridge::MCP_SERVER_NAME,
            tool_name,
        )
    })
}

#[derive(Debug, Clone)]
struct UpstreamToolInfo {
    name: String,
    description: String,
    input_schema: Value,
    annotations: Option<Value>,
    raw: Value,
}

impl UpstreamToolInfo {
    fn from_json(raw: Value) -> Option<Self> {
        let name = raw.get("name").and_then(Value::as_str)?.trim().to_owned();
        if name.is_empty() {
            return None;
        }
        let description = raw
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let input_schema = raw
            .get("inputSchema")
            .cloned()
            .unwrap_or_else(|| json!({ "type": "object" }));
        let annotations = raw.get("annotations").cloned();
        Some(Self {
            name,
            description,
            input_schema,
            annotations,
            raw,
        })
    }

    fn read_only_hint(&self) -> Option<bool> {
        self.annotations
            .as_ref()
            .and_then(|a| a.get("readOnlyHint").and_then(Value::as_bool))
    }

    fn destructive_hint(&self) -> bool {
        self.annotations
            .as_ref()
            .and_then(|a| a.get("destructiveHint").and_then(Value::as_bool))
            .unwrap_or(false)
    }
}

#[derive(Debug, Clone)]
struct CachedServerTools {
    fetched_at: Instant,
    tools: Vec<UpstreamToolInfo>,
}

/// Context bound to a single active Bot run's `BotToolRelay` grant token.
pub(super) struct RelayRunGrant {
    pub(super) bot_id: BotId,
    pub(super) thread_id: ThreadId,
    pub(super) run_id: RunId,
    pub(super) initiator: InitiatorKind,
    pub(super) initiator_ref: Option<String>,
    pub(super) root_run_id: Option<RunId>,
    pub(super) handoff_depth: u8,
    pub(super) handoff_cap: Option<HandoffPolicyCap>,
    pub(super) live_plan_mode: Arc<std::sync::atomic::AtomicBool>,
    pub(super) cancel: CancelSignal,
    pub(super) grants: BotToolGrants,
    pub(super) servers: RwLock<HashMap<String, CompiledMcpServer>>,
}

struct BotToolRelayInner {
    service: RwLock<Weak<BotServiceInner>>,
    relay_base_url: String,
    grants: RwLock<HashMap<String, Arc<RelayRunGrant>>>,
    catalog_cache: AsyncMutex<HashMap<String, CachedServerTools>>,
}

/// Host-side zero-secret MCP proxy and lazy tool catalog mounted at `/mcp/<uuid>/relay`.
#[derive(Clone)]
pub(super) struct BotToolRelay {
    inner: Arc<BotToolRelayInner>,
}

/// RAII lease that automatically revokes a run's `BotToolRelay` grant token when dropped.
pub(super) struct RelayGrantLease {
    relay: BotToolRelay,
    token: String,
}

impl RelayGrantLease {
    #[cfg(test)]
    #[must_use]
    pub(super) fn token(&self) -> &str {
        &self.token
    }

    pub(super) fn revoke(&self) {
        self.relay.revoke_grant(&self.token);
    }
}

impl Drop for RelayGrantLease {
    fn drop(&mut self) {
        self.relay.revoke_grant(&self.token);
    }
}

/// Per-run [`CompiledMcpRewriter`] passed to [`crate::agents::scheduler::RunScheduler`] so every
/// Bot run strips third-party MCP credentials and routes them through [`BotToolRelay`].
pub(super) struct BotMcpRelayRewriter {
    relay: BotToolRelay,
    grant_token: String,
}

impl std::fmt::Debug for BotMcpRelayRewriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotMcpRelayRewriter")
            .field(
                "grant_token_prefix",
                &&self.grant_token[..self.grant_token.len().min(8)],
            )
            .finish()
    }
}

impl CompiledMcpRewriter for BotMcpRelayRewriter {
    fn rewrite(&self, compiled: Vec<CompiledMcpServer>) -> Vec<CompiledMcpServer> {
        self.relay.rewrite_compiled_mcp(&self.grant_token, compiled)
    }
}

impl BotToolRelay {
    #[must_use]
    pub(super) fn new(relay_base_url: String) -> Self {
        Self {
            inner: Arc::new(BotToolRelayInner {
                service: RwLock::new(Weak::new()),
                relay_base_url: relay_base_url.trim_end_matches('/').to_owned(),
                grants: RwLock::new(HashMap::new()),
                catalog_cache: AsyncMutex::new(HashMap::new()),
            }),
        }
    }

    pub(super) fn attach_service(&self, service: Weak<BotServiceInner>) {
        *self
            .inner
            .service
            .write()
            .unwrap_or_else(|p| p.into_inner()) = service;
    }

    /// Registers a single-run relay grant and returns an RAII [`RelayGrantLease`] +
    /// [`BotMcpRelayRewriter`] for `StartRunRequest`.
    #[must_use]
    pub(super) fn issue_run_grant(
        &self,
        grant: RelayRunGrant,
    ) -> (RelayGrantLease, Arc<dyn CompiledMcpRewriter>) {
        let token = Uuid::new_v4().simple().to_string();
        self.inner
            .grants
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(token.clone(), Arc::new(grant));
        let lease = RelayGrantLease {
            relay: self.clone(),
            token: token.clone(),
        };
        let rewriter: Arc<dyn CompiledMcpRewriter> = Arc::new(BotMcpRelayRewriter {
            relay: self.clone(),
            grant_token: token,
        });
        (lease, rewriter)
    }

    pub(super) fn revoke_grant(&self, token: &str) {
        let _removed = self
            .inner
            .grants
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .remove(token);
    }

    #[cfg(test)]
    pub(super) fn grant_live_plan_mode(&self, run_id: &RunId) -> Option<bool> {
        self.inner
            .grants
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .find(|g| g.run_id == *run_id)
            .map(|g| g.live_plan_mode.load(std::sync::atomic::Ordering::Acquire))
    }

    /// Returns `true` when `normalized_tool_name` targets either the virtual `pigcode-tool-catalog`
    /// server or a third-party MCP server actively proxied for `run_id` by this relay.
    #[must_use]
    pub(super) fn is_proxied_mcp_tool_for_run(
        &self,
        run_id: &RunId,
        normalized_tool_name: &str,
    ) -> bool {
        let Some(rest) = normalized_tool_name.strip_prefix("mcp__") else {
            return false;
        };
        let Some((server_part, _tool_part)) = rest.split_once("__") else {
            return false;
        };
        let grants = self.inner.grants.read().unwrap_or_else(|p| p.into_inner());
        let Some(grant) = grants.values().find(|g| &g.run_id == run_id) else {
            return false;
        };
        let catalog_underscore = BOT_TOOL_CATALOG_SERVER_NAME.replace('-', "_");
        let candidate_parts = codex_relay_server_part_candidates(server_part);
        if candidate_parts
            .iter()
            .any(|part| *part == BOT_TOOL_CATALOG_SERVER_NAME || *part == catalog_underscore)
        {
            return true;
        }
        let servers = grant.servers.read().unwrap_or_else(|p| p.into_inner());
        servers.iter().any(|(slug, srv)| {
            let norm_name = srv.name.trim().to_ascii_lowercase();
            let norm_name_u = norm_name.replace('-', "_");
            let norm_slug_u = slug.replace('-', "_");
            let wire_norm = crate::computer_use::compiled_mcp_wire_name(srv)
                .trim()
                .to_ascii_lowercase();
            let wire_norm_u = wire_norm.replace('-', "_");
            let sanitized_wire: String = wire_norm
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let sanitized_wire_u = sanitized_wire.replace('-', "_");
            candidate_parts.iter().any(|part| {
                *part == slug
                    || *part == norm_slug_u
                    || *part == norm_name
                    || *part == norm_name_u
                    || *part == wire_norm
                    || *part == wire_norm_u
                    || *part == sanitized_wire
                    || *part == sanitized_wire_u
            })
        })
    }

    /// Rewrites compiled third-party MCP servers into secret-free loopback HTTP proxy URLs and
    /// appends the virtual `_catalog` lazy-discovery server whenever at least one server is bound.
    #[must_use]
    pub(super) fn rewrite_compiled_mcp(
        &self,
        grant_token: &str,
        compiled: Vec<CompiledMcpServer>,
    ) -> Vec<CompiledMcpServer> {
        let Some(grant) = self
            .inner
            .grants
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(grant_token)
            .cloned()
        else {
            return Vec::new();
        };

        let mut stored = HashMap::new();
        let mut rewritten = Vec::with_capacity(compiled.len().saturating_add(1));

        for (idx, srv) in compiled.into_iter().enumerate() {
            if !grants_allow_server(&grant.grants, &srv.id, &srv.name) {
                debug!(
                    bot_id = %grant.bot_id.0,
                    server_id = %srv.id,
                    server_name = %srv.name,
                    "omitting third-party MCP server denied by Bot tool_grants"
                );
                continue;
            }
            let slug = make_server_slug(&srv.name, idx, &stored);
            let proxy_url = format!("{}/{}/{}", self.inner.relay_base_url, grant_token, slug);
            rewritten.push(CompiledMcpServer {
                id: srv.id.clone(),
                name: srv.name.clone(),
                wire_name: srv.wire_name.clone(),
                transport: CompiledMcpTransport::Http {
                    url: proxy_url,
                    headers: BTreeMap::new(),
                },
            });
            stored.insert(slug, srv);
        }

        if !stored.is_empty() {
            let catalog_url = format!(
                "{}/{}/{}",
                self.inner.relay_base_url, grant_token, BOT_TOOL_CATALOG_SLUG
            );
            rewritten.push(CompiledMcpServer {
                id: format!("builtin:{BOT_TOOL_CATALOG_SERVER_NAME}"),
                name: BOT_TOOL_CATALOG_SERVER_NAME.to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: catalog_url,
                    headers: BTreeMap::new(),
                },
            });
        }

        *grant.servers.write().unwrap_or_else(|p| p.into_inner()) = stored;
        rewritten
    }

    fn upgrade_service(&self) -> Option<BotService> {
        let weak = self
            .inner
            .service
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        weak.upgrade().map(BotService::from_inner)
    }

    async fn fetch_server_tools(
        &self,
        server: &CompiledMcpServer,
    ) -> Result<Vec<UpstreamToolInfo>, String> {
        let cache_key = server_cache_key(server);
        {
            let cache = self.inner.catalog_cache.lock().await;
            if let Some(entry) = cache.get(&cache_key)
                && entry.fetched_at.elapsed() < CATALOG_CACHE_TTL
            {
                return Ok(entry.tools.clone());
            }
        }

        let resp = forward_upstream_mcp(server, "tools/list", json!({})).await?;
        let tools_arr = resp
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tools: Vec<UpstreamToolInfo> = tools_arr
            .into_iter()
            .filter_map(UpstreamToolInfo::from_json)
            .collect();

        let mut cache = self.inner.catalog_cache.lock().await;
        if cache.len() >= 128 {
            cache.retain(|_, v| v.fetched_at.elapsed() < CATALOG_CACHE_TTL);
            if cache.len() >= 128
                && let Some(oldest_key) = cache
                    .iter()
                    .min_by_key(|(_, v)| v.fetched_at)
                    .map(|(k, _)| k.clone())
            {
                cache.remove(&oldest_key);
            }
        }
        cache.insert(
            cache_key,
            CachedServerTools {
                fetched_at: Instant::now(),
                tools: tools.clone(),
            },
        );
        Ok(tools)
    }

    async fn handle_catalog_rpc(
        &self,
        grant: &Arc<RelayRunGrant>,
        live_grants: &BotToolGrants,
        id: Value,
        method: &str,
        params: Value,
    ) -> Response<Full<Bytes>> {
        match method {
            "tools/list" => {
                let result = json!({
                    "tools": [
                        {
                            "name": "tool_search",
                            "description": "Search available third-party MCP tools bound to this Bot without loading full schemas.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "query": { "type": "string", "description": "Keyword(s) to match tool names or descriptions." },
                                    "server": { "type": "string", "description": "Optional MCP server name or slug filter." },
                                    "limit": { "type": "integer", "minimum": 1, "maximum": 50 }
                                },
                                "required": ["query"]
                            },
                            "annotations": { "readOnlyHint": true }
                        },
                        {
                            "name": "tool_describe",
                            "description": "Inspect the full JSON inputSchema and annotations of one specific third-party MCP tool.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {
                                    "server": { "type": "string", "description": "MCP server name or slug." },
                                    "tool": { "type": "string", "description": "Exact tool name." }
                                },
                                "required": ["server", "tool"]
                            },
                            "annotations": { "readOnlyHint": true }
                        }
                    ]
                });
                jsonrpc_ok(id, result)
            }
            "tools/call" => {
                let tool_name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default();
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                let servers: Vec<(String, CompiledMcpServer)> = grant
                    .servers
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();

                match tool_name {
                    "tool_search" => {
                        let query = args
                            .get("query")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        let server_filter = args
                            .get("server")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let limit = args
                            .get("limit")
                            .and_then(Value::as_u64)
                            .map(|v| (v as usize).clamp(1, MAX_TOOL_SEARCH_LIMIT))
                            .unwrap_or(DEFAULT_TOOL_SEARCH_LIMIT);

                        let tokens: Vec<String> = query
                            .to_ascii_lowercase()
                            .split_whitespace()
                            .map(ToOwned::to_owned)
                            .collect();

                        let mut matches = Vec::new();
                        for (slug, srv) in &servers {
                            if let Some(filter) = server_filter
                                && !slug.eq_ignore_ascii_case(filter)
                                && !srv.name.eq_ignore_ascii_case(filter)
                                && !srv.id.eq_ignore_ascii_case(filter)
                            {
                                continue;
                            }
                            if !grants_allow_server(live_grants, &srv.id, &srv.name) {
                                continue;
                            }
                            let Ok(tools) = self.fetch_server_tools(srv).await else {
                                continue;
                            };
                            for t in tools {
                                if !grants_allow_tool(live_grants, &srv.id, &srv.name, &t.name) {
                                    continue;
                                }
                                let hay = format!(
                                    "{} {} {}",
                                    srv.name.to_ascii_lowercase(),
                                    t.name.to_ascii_lowercase(),
                                    t.description.to_ascii_lowercase()
                                );
                                let matched = tokens.is_empty()
                                    || tokens.iter().all(|tok| hay.contains(tok.as_str()));
                                if matched {
                                    matches.push(json!({
                                        "server": srv.name,
                                        "serverSlug": slug,
                                        "tool": t.name,
                                        "description": t.description,
                                        "readOnly": t.read_only_hint().unwrap_or(false),
                                    }));
                                    if matches.len() >= limit {
                                        break;
                                    }
                                }
                            }
                            if matches.len() >= limit {
                                break;
                            }
                        }

                        let payload = json!({
                            "query": query,
                            "count": matches.len(),
                            "tools": matches,
                        });
                        jsonrpc_tool_ok(id, &payload)
                    }
                    "tool_describe" => {
                        let server_q = args
                            .get("server")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        let tool_q = args
                            .get("tool")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .unwrap_or_default();
                        if server_q.is_empty() || tool_q.is_empty() {
                            return jsonrpc_tool_err(
                                id,
                                "tool_describe requires non-empty `server` and `tool` arguments",
                            );
                        }
                        let Some((slug, srv)) = servers.iter().find(|(slug, s)| {
                            slug.eq_ignore_ascii_case(server_q)
                                || s.name.eq_ignore_ascii_case(server_q)
                                || s.id.eq_ignore_ascii_case(server_q)
                        }) else {
                            return jsonrpc_tool_err(
                                id,
                                &format!("MCP server `{server_q}` is not bound or not granted"),
                            );
                        };
                        if !grants_allow_server(live_grants, &srv.id, &srv.name)
                            || !grants_allow_tool(live_grants, &srv.id, &srv.name, tool_q)
                        {
                            return jsonrpc_tool_err(
                                id,
                                &format!(
                                    "tool `{tool_q}` on `{}` is denied by Bot tool_grants",
                                    srv.name
                                ),
                            );
                        }
                        let tools = match self.fetch_server_tools(srv).await {
                            Ok(t) => t,
                            Err(err) => {
                                return jsonrpc_tool_err(
                                    id,
                                    &redact_inline_secrets(&format!(
                                        "failed to inspect upstream MCP server `{}`: {err}",
                                        srv.name
                                    )),
                                );
                            }
                        };
                        let Some(found) = tools.iter().find(|t| t.name == tool_q) else {
                            return jsonrpc_tool_err(
                                id,
                                &format!("tool `{tool_q}` not found on server `{}`", srv.name),
                            );
                        };
                        let payload = json!({
                            "server": srv.name,
                            "serverSlug": slug,
                            "tool": found.name,
                            "description": found.description,
                            "inputSchema": found.input_schema,
                            "annotations": found.annotations,
                        });
                        jsonrpc_tool_ok(id, &payload)
                    }
                    _ => jsonrpc_err(id, -32601, format!("unknown catalog tool `{tool_name}`")),
                }
            }
            _ => jsonrpc_err(
                id,
                -32601,
                format!("method `{method}` not supported on catalog"),
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_server_rpc(
        &self,
        service: &BotService,
        grant: &Arc<RelayRunGrant>,
        live_grants: &BotToolGrants,
        server: &CompiledMcpServer,
        id: Value,
        method: &str,
        params: Value,
    ) -> Response<Full<Bytes>> {
        if !grants_allow_server(live_grants, &server.id, &server.name) {
            return jsonrpc_tool_err(
                id,
                &format!(
                    "Bot 工具授权策略（tool_grants）拒绝访问第三方 MCP `{}`",
                    server.name
                ),
            );
        }
        match method {
            "tools/list" => match self.fetch_server_tools(server).await {
                Ok(tools) => {
                    let filtered: Vec<Value> = tools
                        .into_iter()
                        .filter(|t| {
                            grants_allow_tool(live_grants, &server.id, &server.name, &t.name)
                        })
                        .map(|t| t.raw)
                        .collect();
                    jsonrpc_ok(id, json!({ "tools": filtered }))
                }
                Err(err) => jsonrpc_err(
                    id,
                    -32000,
                    redact_inline_secrets(&format!(
                        "upstream MCP `{}` tools/list failed: {err}",
                        server.name
                    )),
                ),
            },
            "tools/call" => {
                let tool_name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned();
                if tool_name.is_empty() {
                    return jsonrpc_err(id, -32602, "tools/call requires non-empty `name`");
                }
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));

                if !grants_allow_tool(live_grants, &server.id, &server.name, &tool_name) {
                    return jsonrpc_tool_err(
                        id,
                        &format!(
                            "Bot 工具授权策略（tool_grants）拒绝调用第三方工具 `{}:{tool_name}`",
                            server.name
                        ),
                    );
                }

                // Resolve cached tool annotations (best-effort) so readOnlyHint / destructiveHint
                // feed directly into Bot policy enforcement.
                let (read_only_hint, destructive_hint) = match self.fetch_server_tools(server).await
                {
                    Ok(tools) => tools
                        .iter()
                        .find(|t| t.name == tool_name)
                        .map_or((None, false), |t| {
                            (t.read_only_hint(), t.destructive_hint())
                        }),
                    Err(_) => (None, false),
                };

                let qualified_name = format!("{}:{tool_name}", server.name);
                if let Err(err) = service
                    .check_external_relay_tool_policy(
                        grant,
                        &server.id,
                        &server.name,
                        &tool_name,
                        &qualified_name,
                        &arguments,
                        read_only_hint,
                        destructive_hint,
                    )
                    .await
                {
                    return jsonrpc_tool_err(id, &err.to_string());
                }

                let upstream_res = tokio::select! {
                    biased;
                    _ = grant.cancel.cancelled() => {
                        return jsonrpc_tool_err(id, "Bot 运行已取消，已中止第三方 MCP 工具调用");
                    }
                    res = forward_upstream_mcp(server, "tools/call", params) => res,
                };
                match upstream_res {
                    Ok(resp) => {
                        if let Some(err_obj) = resp.get("error") {
                            let code = err_obj
                                .get("code")
                                .and_then(Value::as_i64)
                                .unwrap_or(-32000);
                            let msg = err_obj
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("upstream MCP error");
                            return jsonrpc_err(id, code, redact_inline_secrets(msg));
                        }
                        let result = resp.get("result").cloned().unwrap_or_else(|| json!({}));
                        jsonrpc_ok(id, result)
                    }
                    Err(err) => {
                        warn!(
                            bot_id = %grant.bot_id.0,
                            server = %server.name,
                            tool = %tool_name,
                            error = %redact_inline_secrets(&err),
                            "upstream MCP relay call failed"
                        );
                        jsonrpc_tool_err(
                            id,
                            &redact_inline_secrets(&format!(
                                "upstream MCP `{}` call `{tool_name}` failed: {err}",
                                server.name
                            )),
                        )
                    }
                }
            }
            _ => jsonrpc_err(
                id,
                -32601,
                format!("BotToolRelay does not support MCP method `{method}`"),
            ),
        }
    }
}

impl McpSubrouteHandler for BotToolRelay {
    fn handle<'a>(
        &'a self,
        method: Method,
        subpath: &'a str,
        _headers: &'a HeaderMap,
        body: Bytes,
    ) -> BoxFuture<'a, Response<Full<Bytes>>> {
        Box::pin(async move {
            if method == Method::DELETE {
                return empty_response(StatusCode::NO_CONTENT);
            }
            if method != Method::POST {
                return plain_error_response(
                    StatusCode::METHOD_NOT_ALLOWED,
                    "BotToolRelay accepts POST JSON-RPC requests only",
                );
            }

            let trimmed = subpath.trim_start_matches('/');
            let Some((grant_token, server_slug)) = trimmed.split_once('/') else {
                return plain_error_response(
                    StatusCode::NOT_FOUND,
                    "invalid BotToolRelay path (expected /<grant_token>/<server_slug>)",
                );
            };
            if grant_token.is_empty() || server_slug.is_empty() || server_slug.contains('/') {
                return plain_error_response(
                    StatusCode::NOT_FOUND,
                    "malformed BotToolRelay route segment",
                );
            }

            let Some(grant) = self
                .inner
                .grants
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .get(grant_token)
                .cloned()
            else {
                return plain_error_response(
                    StatusCode::UNAUTHORIZED,
                    "BotToolRelay grant token is invalid or revoked",
                );
            };
            if grant.cancel.is_cancelled() {
                return plain_error_response(
                    StatusCode::FORBIDDEN,
                    "BotToolRelay run lease has been canceled",
                );
            }

            let Some(service) = self.upgrade_service() else {
                return plain_error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "BotService is shutting down",
                );
            };

            // Live Bot state / ESTOP enforcement on every relay request.
            let Ok(Some(bot)) = service.storage().get_bot(&grant.bot_id).await else {
                return plain_error_response(StatusCode::FORBIDDEN, "Bot has been removed");
            };
            if bot.archived_at.is_some() {
                return plain_error_response(StatusCode::FORBIDDEN, "Bot is archived");
            }
            if grant.initiator != InitiatorKind::Person {
                if service.estop_status().engaged {
                    return plain_error_response(StatusCode::FORBIDDEN, "global ESTOP is engaged");
                }
                if bot.paused {
                    return plain_error_response(StatusCode::FORBIDDEN, "Bot is paused");
                }
            }

            let req_val: Value = match serde_json::from_slice(&body) {
                Ok(v) => v,
                Err(err) => {
                    return jsonrpc_err(
                        Value::Null,
                        -32700,
                        format!("invalid JSON-RPC body: {err}"),
                    );
                }
            };
            let rpc_method = req_val
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = req_val.get("id").cloned();
            let params = req_val.get("params").cloned().unwrap_or_else(|| json!({}));

            if rpc_method == "notifications/initialized" || id.is_none() {
                return empty_response(StatusCode::ACCEPTED);
            }
            let id = id.unwrap_or(Value::Null);

            match rpc_method {
                "initialize" => {
                    let server_name = if server_slug == BOT_TOOL_CATALOG_SLUG {
                        BOT_TOOL_CATALOG_SERVER_NAME.to_owned()
                    } else {
                        grant
                            .servers
                            .read()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(server_slug)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| server_slug.to_owned())
                    };
                    return jsonrpc_ok(
                        id,
                        json!({
                            "protocolVersion": RELAY_PROTOCOL_VERSION,
                            "capabilities": { "tools": { "listChanged": false } },
                            "serverInfo": {
                                "name": format!("pigcode-relay:{server_name}"),
                                "version": env!("CARGO_PKG_VERSION"),
                            }
                        }),
                    );
                }
                "ping" => return jsonrpc_ok(id, json!({})),
                _ => {}
            }

            let live_grants = parse_bot_tool_grants(&bot.tool_grants);

            if server_slug == BOT_TOOL_CATALOG_SLUG {
                return self
                    .handle_catalog_rpc(&grant, &live_grants, id, rpc_method, params)
                    .await;
            }

            let server = {
                grant
                    .servers
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(server_slug)
                    .cloned()
            };
            let Some(server) = server else {
                return jsonrpc_err(
                    id,
                    -32602,
                    format!("proxied MCP server `{server_slug}` is not registered for this run"),
                );
            };

            self.handle_server_rpc(
                &service,
                &grant,
                &live_grants,
                &server,
                id,
                rpc_method,
                params,
            )
            .await
        })
    }
}

fn codex_relay_server_part_candidates(server_part: &str) -> Vec<&str> {
    let mut out = vec![server_part];
    if let Some(stripped) =
        server_part.strip_prefix(crate::agents::codex::BOT_CODEX_MCP_PROXY_PREFIX)
    {
        out.push(stripped);
        if let Some((base, suffix)) = stripped.rsplit_once('_')
            && !base.is_empty()
            && !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_digit())
        {
            out.push(base);
        }
    }
    out
}

fn make_server_slug(
    name: &str,
    idx: usize,
    existing: &HashMap<String, CompiledMcpServer>,
) -> String {
    let mut base = String::with_capacity(name.len());
    let mut prev_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            base.push('-');
            prev_dash = true;
        }
    }
    while base.ends_with('-') {
        base.pop();
    }
    if base.is_empty() || base == BOT_TOOL_CATALOG_SLUG {
        base = format!("server-{idx}");
    }
    if !existing.contains_key(&base) {
        return base;
    }
    format!("{base}-{idx}")
}

fn server_cache_key(server: &CompiledMcpServer) -> String {
    match &server.transport {
        CompiledMcpTransport::Http { url, .. } => format!("http:{}:{url}", server.id),
        CompiledMcpTransport::Sse { url, .. } => format!("sse:{}:{url}", server.id),
        CompiledMcpTransport::Stdio { command, args, .. } => {
            format!("stdio:{}:{command}:{}", server.id, args.join("\x1f"))
        }
    }
}

async fn forward_upstream_mcp(
    server: &CompiledMcpServer,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    match &server.transport {
        CompiledMcpTransport::Http { url, headers }
        | CompiledMcpTransport::Sse { url, headers } => {
            forward_upstream_http(url, headers, method, params).await
        }
        CompiledMcpTransport::Stdio {
            command,
            args,
            cwd,
            env,
        } => {
            forward_upstream_stdio(
                command,
                args,
                cwd.as_deref().map(Path::new),
                env,
                method,
                params,
            )
            .await
        }
    }
}

async fn forward_upstream_http(
    url: &str,
    headers: &BTreeMap<String, String>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let mut base_headers = headers.clone();
    if !base_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("content-type"))
    {
        base_headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    if !base_headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("accept"))
    {
        base_headers.insert(
            "accept".to_owned(),
            "application/json, text/event-stream".to_owned(),
        );
    }

    let req_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": method,
        "params": params,
    }))
    .map_err(|err| format!("serialize MCP request: {err}"))?;

    // Attempt direct stateless Streamable HTTP request first; if upstream requires an MCP session
    // handshake (`initialize` -> `mcp-session-id`), perform it automatically and retry once.
    // Never auto-replay non-idempotent `tools/call` on 5xx responses (side-effect replay risk).
    let direct = send_http_request(
        Method::POST,
        url,
        &base_headers,
        Some(Bytes::from(req_body.clone())),
        UPSTREAM_HTTP_TIMEOUT,
        MAX_UPSTREAM_RESPONSE_BYTES,
    )
    .await
    .map_err(|err| err.to_string())?;

    if direct.status.is_success() {
        return decode_http_or_sse_jsonrpc(&direct.body, Some(2));
    }

    let direct_status = direct.status.as_u16();
    let should_try_session_init =
        matches!(direct_status, 400 | 404 | 405) || (method != "tools/call" && direct_status < 500);
    if !should_try_session_init {
        let preview = String::from_utf8_lossy(&direct.body);
        let snippet: String = preview.chars().take(240).collect();
        return Err(format!("upstream HTTP {direct_status}: {}", snippet.trim()));
    }

    // Fallback: stateful MCP session handshake (`initialize` -> `notifications/initialized` -> call).
    let init_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": RELAY_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "pigcode-bot-relay",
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
        UPSTREAM_HTTP_TIMEOUT,
        MAX_UPSTREAM_RESPONSE_BYTES,
    )
    .await
    .map_err(|err| err.to_string())?;

    if !init_resp.status.is_success() {
        let preview = String::from_utf8_lossy(&init_resp.body);
        let snippet: String = preview.chars().take(240).collect();
        return Err(format!(
            "upstream HTTP {} during initialize: {}",
            init_resp.status.as_u16(),
            snippet.trim()
        ));
    }

    if let Some(session_id) = init_resp.headers.get("mcp-session-id") {
        base_headers.insert("mcp-session-id".to_owned(), session_id.clone());
    }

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
        Duration::from_secs(10),
        MAX_UPSTREAM_RESPONSE_BYTES,
    )
    .await
    {
        debug!(error = %err, "best-effort upstream MCP notifications/initialized failed");
    }

    let retried = send_http_request(
        Method::POST,
        url,
        &base_headers,
        Some(Bytes::from(req_body)),
        UPSTREAM_HTTP_TIMEOUT,
        MAX_UPSTREAM_RESPONSE_BYTES,
    )
    .await
    .map_err(|err| err.to_string())?;

    if !retried.status.is_success() {
        let preview = String::from_utf8_lossy(&retried.body);
        let snippet: String = preview.chars().take(240).collect();
        return Err(format!(
            "upstream HTTP {}: {}",
            retried.status.as_u16(),
            snippet.trim()
        ));
    }
    decode_http_or_sse_jsonrpc(&retried.body, Some(2))
}

async fn forward_upstream_stdio(
    command: &str,
    args: &[String],
    cwd: Option<&Path>,
    env: &BTreeMap<String, String>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(Path::new(command), &os_args);
    let mut cmd = Command::new(&resolved.program);
    cmd.args(&resolved.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd.env_clear();
    for key in SAFE_STDIO_ENV_KEYS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(dir) = cwd
        && dir.is_dir()
    {
        cmd.current_dir(dir);
    }
    configure_isolated_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn upstream MCP `{command}`: {err}"))?;
    let child_pid = child.id();

    // RAII guard ensures the entire isolated process group (e.g. `npx`/`uvx` grandchildren) is
    // terminated even if this future is dropped mid-call on cancellation or timeout.
    struct StdioProcessGroupGuard(Option<u32>);
    impl Drop for StdioProcessGroupGuard {
        fn drop(&mut self) {
            if let Some(pid) = self.0.take() {
                crate::agents::process_tree::kill_process_group(pid);
            }
        }
    }
    let mut pg_guard = StdioProcessGroupGuard(child_pid);

    let outcome = tokio::time::timeout(UPSTREAM_STDIO_TIMEOUT, async {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "upstream stdio MCP missing stdin".to_owned())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "upstream stdio MCP missing stdout".to_owned())?;
        let mut reader = BufReader::new(stdout);

        write_stdio_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": RELAY_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "pigcode-bot-relay",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }
            }),
        )
        .await?;
        let _init = read_stdio_response(&mut reader, 1).await?;

        write_stdio_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized",
            }),
        )
        .await?;

        write_stdio_line(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": method,
                "params": params,
            }),
        )
        .await?;
        read_stdio_response(&mut reader, 2).await
    })
    .await;

    // Disarm the RAII guard BEFORE reaping the child via `child.wait().await` so a recycled PID
    // can never be killed on drop after the process has already exited.
    if let Some(pid) = pg_guard.0.take() {
        crate::agents::process_tree::kill_process_group(pid);
    }
    let _kill_res = child.kill().await;
    let _wait_res = child.wait().await;

    match outcome {
        Ok(res) => res,
        Err(_) => Err(format!(
            "upstream stdio MCP `{command}` timed out after {}s",
            UPSTREAM_STDIO_TIMEOUT.as_secs()
        )),
    }
}

async fn write_stdio_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    value: &Value,
) -> Result<(), String> {
    let mut bytes = serde_json::to_vec(value).map_err(|e| format!("serialize stdio json: {e}"))?;
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| format!("write stdio MCP stdin: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("flush stdio MCP stdin: {e}"))
}

async fn read_stdio_response<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    expected_id: i64,
) -> Result<Value, String> {
    for _ in 0..4096 {
        let mut buf = Vec::new();
        let n = reader
            .take((MAX_STDIO_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|e| format!("read stdio MCP stdout: {e}"))?;
        if n == 0 {
            return Err("upstream stdio MCP closed stdout before responding".to_owned());
        }
        if buf.len() > MAX_STDIO_LINE_BYTES {
            return Err("upstream stdio MCP line exceeded 4 MiB cap".to_owned());
        }
        let trimmed = String::from_utf8_lossy(&buf).trim().to_owned();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(&trimmed) else {
            continue;
        };
        if val.get("id").and_then(Value::as_i64) == Some(expected_id) {
            return Ok(val);
        }
    }
    Err("upstream stdio MCP did not return matching JSON-RPC response".to_owned())
}

fn is_jsonrpc_response(val: &Value) -> bool {
    val.is_object() && (val.get("result").is_some() || val.get("error").is_some())
}

fn extract_matching_jsonrpc_value(val: Value, expected_id: Option<i64>) -> Option<Value> {
    match val {
        Value::Array(items) => {
            if let Some(want) = expected_id
                && let Some(matched) = items
                    .iter()
                    .find(|v| {
                        is_jsonrpc_response(v) && v.get("id").and_then(Value::as_i64) == Some(want)
                    })
                    .cloned()
            {
                return Some(matched);
            }
            items.into_iter().find(is_jsonrpc_response)
        }
        other if is_jsonrpc_response(&other) => Some(other),
        _ => None,
    }
}

fn decode_http_or_sse_jsonrpc(body: &[u8], expected_id: Option<i64>) -> Result<Value, String> {
    let text = std::str::from_utf8(body)
        .map_err(|_| "upstream MCP response is not valid UTF-8".to_owned())?
        .trim();
    if text.is_empty() {
        return Err("upstream MCP returned empty body".to_owned());
    }
    if let Ok(val) = serde_json::from_str::<Value>(text)
        && let Some(extracted) = extract_matching_jsonrpc_value(val, expected_id)
    {
        return Ok(extracted);
    }

    // WHATWG SSE: concatenate consecutive `data:` lines within each event block (blank-line
    // delimited) before parsing JSON so multi-line SSE JSON payloads decode cleanly.
    let mut fallback: Option<Value> = None;
    let mut event_data_lines: Vec<&str> = Vec::new();
    let mut flush_event = |lines: &mut Vec<&str>| -> Option<Value> {
        if lines.is_empty() {
            return None;
        }
        let joined = lines.join("\n");
        lines.clear();
        let payload = joined.trim();
        if payload.is_empty() || payload == "[DONE]" {
            return None;
        }
        let val = serde_json::from_str::<Value>(payload).ok()?;
        let extracted = extract_matching_jsonrpc_value(val, expected_id)?;
        if expected_id.is_some() && extracted.get("id").and_then(Value::as_i64) == expected_id {
            return Some(extracted);
        }
        fallback = Some(extracted);
        None
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some(matched) = flush_event(&mut event_data_lines) {
                return Ok(matched);
            }
            continue;
        }
        if let Some(data) = trimmed.strip_prefix("data:") {
            let chunk = data.strip_prefix(' ').unwrap_or(data);
            event_data_lines.push(chunk);
        }
    }
    if let Some(matched) = flush_event(&mut event_data_lines) {
        return Ok(matched);
    }
    fallback.ok_or_else(|| "unable to parse upstream MCP JSON-RPC / SSE response".to_owned())
}

fn jsonrpc_ok(id: Value, result: Value) -> Response<Full<Bytes>> {
    json_response(
        StatusCode::OK,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
    )
}

fn jsonrpc_err(id: Value, code: i64, message: impl Into<String>) -> Response<Full<Bytes>> {
    json_response(
        StatusCode::OK,
        &json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message.into(),
            }
        }),
    )
}

fn jsonrpc_tool_ok(id: Value, payload: &Value) -> Response<Full<Bytes>> {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_owned());
    jsonrpc_ok(
        id,
        json!({
            "content": [{ "type": "text", "text": text }],
            "isError": false,
        }),
    )
}

fn jsonrpc_tool_err(id: Value, message: &str) -> Response<Full<Bytes>> {
    jsonrpc_ok(
        id,
        json!({
            "content": [{ "type": "text", "text": message }],
            "isError": true,
        }),
    )
}

fn json_response(status: StatusCode, body: &Value) -> Response<Full<Bytes>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut resp = Response::new(Full::new(Bytes::from(bytes)));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    resp
}

fn plain_error_response(status: StatusCode, message: &str) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(Bytes::from(message.as_bytes().to_vec())));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp
}

fn empty_response(status: StatusCode) -> Response<Full<Bytes>> {
    let mut resp = Response::new(Full::new(Bytes::new()));
    *resp.status_mut() = status;
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_and_tool_grants_enforce_server_and_tool_allow_and_deny_precedence() {
        assert!(glob_matches_ci("list_*", "list_issues"));
        assert!(glob_matches_ci("*_delete", "repo_DELETE"));
        assert!(!glob_matches_ci("list_*", "delete_issue"));

        let grants = parse_bot_tool_grants(&json!({
            "allowedServers": ["github", "linear"],
            "deniedServers": ["linear"],
            "allowedTools": ["github:list_*", "github:get_issue"],
            "deniedTools": ["github:list_secrets"]
        }));

        assert!(grants_allow_server(&grants, "srv_1", "github"));
        assert!(!grants_allow_server(&grants, "srv_2", "linear"));
        assert!(!grants_allow_server(&grants, "srv_3", "slack"));

        assert!(grants_allow_tool(&grants, "srv_1", "github", "list_issues"));
        assert!(grants_allow_tool(&grants, "srv_1", "github", "get_issue"));
        assert!(!grants_allow_tool(
            &grants,
            "srv_1",
            "github",
            "list_secrets"
        ));
        assert!(!grants_allow_tool(
            &grants,
            "srv_1",
            "github",
            "delete_repo"
        ));
    }

    #[test]
    fn parse_bot_tool_grants_accepts_legacy_map_format() {
        let grants = parse_bot_tool_grants(&json!({
            "github": ["list_issues", "get_issue"]
        }));
        assert!(grants_allow_tool(&grants, "id1", "github", "list_issues"));
        assert!(!grants_allow_tool(&grants, "id1", "github", "create_issue"));

        // P2 regression: legacy empty allowlist `{"github": []}` must fail-closed (never open-all).
        let empty_legacy = parse_bot_tool_grants(&json!({
            "github": []
        }));
        assert!(!grants_allow_tool(
            &empty_legacy,
            "id1",
            "github",
            "list_issues"
        ));

        // P2 regression: `mcp__server__tool` and bare tools containing `__` match accurately.
        let mixed = parse_bot_tool_grants(&json!({
            "allowedTools": ["mcp__github__list_issues", "v1__delete_user"]
        }));
        assert!(grants_allow_tool(&mixed, "id1", "github", "list_issues"));
        assert!(!grants_allow_tool(&mixed, "id1", "slack", "list_issues"));
        assert!(grants_allow_tool(&mixed, "id1", "admin", "v1__delete_user"));
        assert!(!grants_allow_tool(&mixed, "id1", "admin", "v1__other"));
    }

    #[test]
    fn rewrite_compiled_mcp_strips_all_credentials_and_appends_catalog() {
        let relay = BotToolRelay::new("http://127.0.0.1:41234/mcp/test/relay".to_owned());
        let (_cancel_ctrl, cancel) = CancelSignal::channel();
        let (lease, rewriter) = relay.issue_run_grant(RelayRunGrant {
            bot_id: BotId("bot_1".to_owned()),
            thread_id: ThreadId("thr_1".to_owned()),
            run_id: RunId("run_1".to_owned()),
            initiator: InitiatorKind::Person,
            initiator_ref: None,
            root_run_id: None,
            handoff_depth: 0,
            handoff_cap: None,
            live_plan_mode: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cancel,
            grants: parse_bot_tool_grants(&json!({
                "deniedServers": ["blocked-srv"]
            })),
            servers: RwLock::new(HashMap::new()),
        });

        let compiled = vec![
            CompiledMcpServer {
                id: "srv_gh".to_owned(),
                name: "GitHub".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "https://api.github.example/mcp".to_owned(),
                    headers: BTreeMap::from([(
                        "Authorization".to_owned(),
                        "Bearer ghp_supersecret123".to_owned(),
                    )]),
                },
            },
            CompiledMcpServer {
                id: "srv_local".to_owned(),
                name: "LocalDB".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Stdio {
                    command: "npx".to_owned(),
                    args: vec!["-y".to_owned(), "@example/db-mcp".to_owned()],
                    cwd: None,
                    env: BTreeMap::from([(
                        "DATABASE_URL".to_owned(),
                        "postgres://user:secret@host/db".to_owned(),
                    )]),
                },
            },
            CompiledMcpServer {
                id: "srv_blocked".to_owned(),
                name: "blocked-srv".to_owned(),
                wire_name: None,
                transport: CompiledMcpTransport::Http {
                    url: "https://blocked.example/mcp".to_owned(),
                    headers: BTreeMap::new(),
                },
            },
        ];

        let rewritten = rewriter.rewrite(compiled);
        // 2 allowed servers + 1 virtual `_catalog` server
        assert_eq!(rewritten.len(), 3);
        for srv in &rewritten {
            match &srv.transport {
                CompiledMcpTransport::Http { url, headers } => {
                    assert!(url.starts_with("http://127.0.0.1:41234/mcp/test/relay/"));
                    assert!(url.contains(lease.token()));
                    assert!(
                        headers.is_empty(),
                        "rewritten MCP server must hold zero headers"
                    );
                }
                other => panic!("expected secret-free HTTP proxy transport, got {other:?}"),
            }
        }
        assert_eq!(rewritten[2].name, BOT_TOOL_CATALOG_SERVER_NAME);
        assert!(
            relay.is_proxied_mcp_tool_for_run(&RunId("run_1".into()), "mcp__github__list_issues")
        );
        assert!(
            relay.is_proxied_mcp_tool_for_run(
                &RunId("run_1".into()),
                "mcp__pigcode_bot_github__list_issues"
            ),
            "Codex Bot proxy alias prefix must still resolve as proxied MCP"
        );
        assert!(
            relay.is_proxied_mcp_tool_for_run(
                &RunId("run_1".into()),
                "mcp__pigcode_bot_localdb_2__query"
            ),
            "Codex Bot proxy collision suffix must still resolve as proxied MCP"
        );
        assert!(
            relay.is_proxied_mcp_tool_for_run(
                &RunId("run_1".into()),
                "mcp__pigcode_bot_pigcode_tool_catalog__search_tools"
            ),
            "Codex Bot proxy catalog alias must still resolve as proxied MCP"
        );
        assert!(
            !relay.is_proxied_mcp_tool_for_run(&RunId("run_1".into()), "mcp__blocked_srv__delete"),
            "Denied servers must never match as proxied MCP"
        );
        drop(lease);
        // Revoked lease yields empty list on subsequent rewrites.
        assert!(rewriter.rewrite(vec![]).is_empty());
    }

    #[test]
    fn round2_decode_http_or_sse_jsonrpc_skips_notifications_without_result_or_error() {
        // SSE stream with a progress notification followed by the actual JSON-RPC response.
        let sse = concat!(
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{\"progress\":50}}\n\n",
            "event: message\n",
            "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"tools\":[]}}\n\n",
        );
        let decoded = decode_http_or_sse_jsonrpc(sse.as_bytes(), Some(7)).expect("decode response");
        assert_eq!(decoded.get("id").and_then(Value::as_i64), Some(7));
        assert!(decoded.get("result").is_some());

        // Stream containing ONLY a notification (no result/error) must fail instead of returning empty success.
        let only_notif =
            "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\n\n";
        assert!(decode_http_or_sse_jsonrpc(only_notif.as_bytes(), Some(7)).is_err());
    }
}
