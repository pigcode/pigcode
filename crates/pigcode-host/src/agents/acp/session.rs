//! ACP session lifecycle management: `initialize`, `authenticate` (`-32000`),
//! `session/{new,resume,load,fork}`, `liveOnly` reuse, `-32002` session loss detection,
//! `session/set_config_option` with fallback to `session/set_mode`/`session/set_model`,
//! `session/prompt`, `session/cancel` (5s fallback process-tree kill), and `session/close` (3s
//! timeout) (RFC 02 §5.3).

mod provider_options;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_protocol::{AgentModelOption, DESKTOP_MAX_IMAGE_BYTES, NoticeLevel, PermissionMode};
use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::acp::catalog::{DEFAULT_VERSION_PROBE_TIMEOUT, ResolvedAcpLaunch};
use crate::agents::acp::connection::{
    ACP_AUTH_REQUIRED, AcpConnection, AcpSpawnConfig, ConnectionError, DEFAULT_MAX_MESSAGE_BYTES,
    DEFAULT_SETUP_TIMEOUT, InboundEvent, InboundEventHandler, InboundNotification, InboundRequest,
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND,
};
use crate::agents::acp::extensions::{
    AcpExtensionContext, AcpExtensionNotificationOutcome, AcpExtensionRegistry,
    AcpExtensionRequestOutcome, AcpExtensionSessionMeta,
};
use crate::agents::acp::permissions::{
    AcpSessionGrants, ApprovedModeSwitchPermit, build_acp_mcp_servers_with_diagnostics,
    cancelled_outcome, handle_permission_request_with_registered_mcp,
};
use crate::agents::acp::turn::{
    AcpAvailableModel, AcpCompactionOutcome, AcpConfigOption, AcpModeDescriptor, TurnNormalizer,
    extract_metadata_update, extract_models_from_config_options,
    extract_models_from_session_result, find_model_config_option, find_thought_level_config_option,
    parse_antigravity_level_model_id, parse_available_models, parse_available_modes,
    parse_config_options,
};
use crate::agents::adapter::{
    AgentError, AgentEvent, AgentInteractionHandler, AgentSlashCommand, CompactTurnRequest,
    DEFAULT_IMAGE_ONLY_PROMPT, ExecutionPolicySnapshot, RunEventSink, SendTurnRequest,
    TurnImageAttachment, TurnOutcome, format_compact_command_text,
    format_prompt_with_attachment_fallback,
};
use crate::agents::mcp_bridge::McpBridgeEndpoint;
use crate::agents::process_tree::DEFAULT_TERMINATE_GRACE;
use crate::capabilities::CompiledMcpServer;

/// ACP protocol version negotiated during `initialize` (RFC 02 §5.3).
pub const ACP_PROTOCOL_VERSION: u32 = 1;

/// Default grace window after sending `session/cancel` before escalating to process-tree kill (`5s`).
pub const DEFAULT_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout for `session/close` during session disposal (`3s`).
pub const DEFAULT_CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Timeout and size-cap configuration for [`crate::agents::acp::AcpAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpTimeouts {
    /// Total budget for `initialize`, `authenticate`, `session/{new,resume,load,fork}`, and
    /// initial policy setup (`90s` default).
    pub setup: Duration,
    /// Grace window after `session/cancel` before process-tree termination (`5s` default).
    pub cancel: Duration,
    /// Timeout for `session/close` before shutting down the subprocess (`3s` default).
    pub close: Duration,
    /// Escalation grace between `SIGTERM` and `SIGKILL` during process-tree termination (`3s` default).
    pub terminate_grace: Duration,
    /// Timeout for best-effort `--version` probe during `detect()` (`3s` default).
    pub version_probe: Duration,
    /// Hard single-message NDJSON byte cap (`16 MiB` default).
    pub max_message_bytes: usize,
}

impl Default for AcpTimeouts {
    fn default() -> Self {
        Self {
            setup: DEFAULT_SETUP_TIMEOUT,
            cancel: DEFAULT_CANCEL_TIMEOUT,
            close: DEFAULT_CLOSE_TIMEOUT,
            terminate_grace: DEFAULT_TERMINATE_GRACE,
            version_probe: DEFAULT_VERSION_PROBE_TIMEOUT,
            max_message_bytes: DEFAULT_MAX_MESSAGE_BYTES,
        }
    }
}

/// Authentication method advertised by an ACP Agent in `initialize`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAuthMethod {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// Default positive cache TTL for discovered ACP model lists (`5 min`, RFC 06 v3.1).
pub const MODEL_CACHE_POSITIVE_TTL: Duration = Duration::from_secs(300);

/// Default negative cache TTL for empty/failed ACP model discovery (`60s`, RFC 06 v3.1).
pub const MODEL_CACHE_NEGATIVE_TTL: Duration = Duration::from_secs(60);

/// Capabilities reported by an ACP Agent in `initialize`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AcpAgentCapabilities {
    pub load_session: bool,
    pub resume_session: bool,
    pub fork_session: bool,
    pub close_session: bool,
    pub delete_session: bool,
    pub mcp_http: bool,
    pub mcp_sse: bool,
    pub prompt_image: bool,
}

/// Parsed `initialize` handshake response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpInitializeInfo {
    pub protocol_version: u32,
    pub capabilities: AcpAgentCapabilities,
    pub auth_methods: Vec<AcpAuthMethod>,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
}

/// Shared metadata cache updated whenever an ACP session or live model discovery resolves models
/// or slash commands. Enforces launch/account config-fingerprint validation and positive/negative
/// TTL expiration (5 min for non-empty model lists, 60s for empty/failed probes).
#[derive(Debug, Clone, Default)]
pub struct AcpMetadataCache {
    entries: Arc<Mutex<HashMap<String, CachedAgentMetadata>>>,
}

#[derive(Debug, Clone)]
struct CachedModelsEntry {
    models: Vec<AgentModelOption>,
    config_fingerprint: Option<String>,
    fetched_at: Instant,
    ttl: Duration,
}

#[derive(Debug, Clone, Default)]
struct CachedAgentMetadata {
    models_entry: Option<CachedModelsEntry>,
    commands: Vec<AgentSlashCommand>,
}

impl AcpMetadataCache {
    /// Creates an empty metadata cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Updates cached models for `continuation_key` from a live ACP session (5-minute positive TTL).
    pub fn update_models(&self, continuation_key: &str, models: Vec<AgentModelOption>) {
        if models.is_empty() {
            return;
        }
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(continuation_key.to_owned()).or_default();
        entry.models_entry = Some(CachedModelsEntry {
            models,
            config_fingerprint: None,
            fetched_at: Instant::now(),
            ttl: MODEL_CACHE_POSITIVE_TTL,
        });
    }

    /// Updates cached models for `continuation_key` scoped to an explicit `config_fingerprint`.
    pub fn update_models_for_fingerprint(
        &self,
        continuation_key: &str,
        config_fingerprint: String,
        models: Vec<AgentModelOption>,
    ) {
        if models.is_empty() {
            return;
        }
        self.store_discovered_models(
            continuation_key,
            config_fingerprint,
            models,
            MODEL_CACHE_POSITIVE_TTL,
        );
    }

    /// Updates cached models from a partial live `config_option_update` / `session/set_config_option`
    /// reply while preserving previously discovered per-model `efforts` / `default_effort` /
    /// `context_window` on non-active models so mid-session model switches never erase catalog efforts.
    pub fn update_models_merging_cached_efforts(
        &self,
        continuation_key: &str,
        config_fingerprint: String,
        mut models: Vec<AgentModelOption>,
        active_model_id: Option<&str>,
    ) {
        if models.is_empty() {
            return;
        }
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.entry(continuation_key.to_owned()).or_default();
        if let Some(existing) = entry.models_entry.as_ref()
            && existing.fetched_at.elapsed() < existing.ttl
            && existing.config_fingerprint.as_deref() == Some(config_fingerprint.as_str())
        {
            let prev_by_id: HashMap<String, &AgentModelOption> = existing
                .models
                .iter()
                .map(|m| (m.id.to_ascii_lowercase(), m))
                .collect();
            for model in &mut models {
                let is_active =
                    active_model_id.is_some_and(|active| active.eq_ignore_ascii_case(&model.id));
                if let Some(prev) = prev_by_id.get(&model.id.to_ascii_lowercase()) {
                    if !is_active && model.efforts.is_empty() && !prev.efforts.is_empty() {
                        model.efforts = prev.efforts.clone();
                        if model.default_effort.is_none() {
                            model.default_effort = prev.default_effort.clone();
                        }
                    }
                    if model.context_window.is_none() && prev.context_window.is_some() {
                        model.context_window = prev.context_window;
                    }
                }
            }
        }
        entry.models_entry = Some(CachedModelsEntry {
            models,
            config_fingerprint: Some(config_fingerprint),
            fetched_at: Instant::now(),
            ttl: MODEL_CACHE_POSITIVE_TTL,
        });
    }

    /// Stores a positive (non-empty) or negative (empty) model discovery result with an explicit
    /// `config_fingerprint` and `ttl`.
    pub fn store_discovered_models(
        &self,
        continuation_key: &str,
        config_fingerprint: String,
        models: Vec<AgentModelOption>,
        ttl: Duration,
    ) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(continuation_key.to_owned())
            .or_default()
            .models_entry = Some(CachedModelsEntry {
            models,
            config_fingerprint: Some(config_fingerprint),
            fetched_at: Instant::now(),
            ttl,
        });
    }

    /// Looks up cached models for `continuation_key` if the entry is still within its TTL and
    /// matches `config_fingerprint` exactly. Returns `Some(vec![])` on a fresh negative cache hit.
    #[must_use]
    pub fn lookup_fresh_models(
        &self,
        continuation_key: &str,
        config_fingerprint: &str,
    ) -> Option<Vec<AgentModelOption>> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard.get(continuation_key)?.models_entry.as_ref()?;
        if entry.fetched_at.elapsed() >= entry.ttl {
            return None;
        }
        (entry.config_fingerprint.as_deref() == Some(config_fingerprint))
            .then(|| entry.models.clone())
    }

    /// Invalidates cached models for `continuation_key`.
    pub fn invalidate_models(&self, continuation_key: &str) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = guard.get_mut(continuation_key) {
            entry.models_entry = None;
        }
    }

    /// Invalidates cached models across all continuation keys.
    pub fn invalidate_all(&self) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for entry in guard.values_mut() {
            entry.models_entry = None;
        }
    }

    /// Updates cached slash commands for `continuation_key`.
    pub fn update_commands(&self, continuation_key: &str, commands: Vec<AgentSlashCommand>) {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(continuation_key.to_owned())
            .or_default()
            .commands = commands;
    }

    /// Returns fresh cached models for `continuation_key`, if any.
    #[must_use]
    pub fn models(&self, continuation_key: &str) -> Vec<AgentModelOption> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(continuation_key)
            .and_then(|e| e.models_entry.as_ref())
            .filter(|m| m.fetched_at.elapsed() < m.ttl)
            .map(|m| m.models.clone())
            .unwrap_or_default()
    }

    /// Returns cached slash commands for `continuation_key`, if any.
    #[must_use]
    pub fn commands(&self, continuation_key: &str) -> Vec<AgentSlashCommand> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .get(continuation_key)
            .map(|e| e.commands.clone())
            .unwrap_or_default()
    }
}

struct ActiveTurnRoute {
    inbound_tx: mpsc::UnboundedSender<InboundEvent>,
    ext_cancel_tx: watch::Sender<bool>,
    cancel_sent: Arc<AtomicBool>,
}

struct SessionMutableState {
    config_options: Vec<AcpConfigOption>,
    available_modes: Vec<AcpModeDescriptor>,
    available_models: Vec<AcpAvailableModel>,
    current_mode_id: Option<String>,
    applied_policy: Option<ExecutionPolicySnapshot>,
    config_option_unsupported: bool,
    close_unsupported: bool,
    active_turn: Option<ActiveTurnRoute>,
    /// Deferred connection reference used to reject out-of-turn Agent->Host requests safely.
    connection: Option<AcpConnection>,
}

struct SessionRouter {
    continuation_key: String,
    model_config_fingerprint: String,
    metadata_cache: AcpMetadataCache,
    extension_registry: Arc<AcpExtensionRegistry>,
    session_meta: Mutex<AcpExtensionSessionMeta>,
    state: Mutex<SessionMutableState>,
}

impl SessionRouter {
    fn new(
        continuation_key: String,
        model_config_fingerprint: String,
        metadata_cache: AcpMetadataCache,
        extension_registry: Arc<AcpExtensionRegistry>,
        session_meta: AcpExtensionSessionMeta,
    ) -> Self {
        Self {
            continuation_key,
            model_config_fingerprint,
            metadata_cache,
            extension_registry,
            session_meta: Mutex::new(session_meta),
            state: Mutex::new(SessionMutableState {
                config_options: Vec::new(),
                available_modes: Vec::new(),
                available_models: Vec::new(),
                current_mode_id: None,
                applied_policy: None,
                config_option_unsupported: false,
                close_unsupported: false,
                active_turn: None,
                connection: None,
            }),
        }
    }

    fn update_session_meta(
        &self,
        native_session_id: String,
        agent_name: Option<String>,
        agent_version: Option<String>,
    ) {
        let mut guard = self
            .session_meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.native_session_id = native_session_id;
        guard.agent_name = agent_name;
        guard.agent_version = agent_version;
    }

    fn snapshot_meta(&self) -> AcpExtensionSessionMeta {
        self.session_meta
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn attach_connection(&self, connection: AcpConnection) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.connection = Some(connection);
    }

    fn apply_metadata_from_update(
        &self,
        commands: Option<Vec<AgentSlashCommand>>,
        models: Option<Vec<AgentModelOption>>,
        config_options: Option<Vec<AcpConfigOption>>,
        current_mode_id: Option<String>,
    ) {
        if let Some(cmds) = commands {
            self.metadata_cache
                .update_commands(&self.continuation_key, cmds);
        }
        if let Some(mdls) = models {
            let active_model_id = config_options
                .as_deref()
                .and_then(find_model_config_option)
                .and_then(|o| o.current_value.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            self.metadata_cache.update_models_merging_cached_efforts(
                &self.continuation_key,
                self.model_config_fingerprint.clone(),
                mdls,
                active_model_id,
            );
        }
        if config_options.is_some() || current_mode_id.is_some() {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(opts) = config_options {
                guard.config_options = opts;
                guard.applied_policy = None;
            }
            if let Some(mode_id) = current_mode_id {
                guard.current_mode_id = Some(mode_id);
                // Agent transitioned modes mid-turn (e.g. exiting `plan` -> `default`):
                // invalidate `applied_policy` so subsequent turns re-apply the locked policy.
                guard.applied_policy = None;
            }
        }
    }

    fn handle_inbound(&self, event: InboundEvent) {
        match event {
            InboundEvent::Notification(notif) => {
                // Always extract out-of-band metadata (`available_commands_update`,
                // `config_option_update`, `current_mode_update`) even before `send()` begins.
                if notif.method == "session/update" {
                    let meta = extract_metadata_update(&notif.params);
                    self.apply_metadata_from_update(
                        meta.commands,
                        meta.models,
                        meta.config_options,
                        meta.current_mode_id,
                    );
                }

                let active_tx = {
                    let guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.active_turn.as_ref().map(|t| t.inbound_tx.clone())
                };
                if let Some(tx) = active_tx {
                    if tx.send(InboundEvent::Notification(notif)).is_err() {
                        debug!("active ACP turn notification receiver dropped");
                    }
                } else if notif.method != "session/update"
                    && self.extension_registry.has_handler_for(&notif.method)
                {
                    let registry = Arc::clone(&self.extension_registry);
                    let ctx = AcpExtensionContext::new(self.snapshot_meta());
                    tokio::spawn(async move {
                        let outcome = registry
                            .dispatch_notification(&notif.method, &notif.params, &ctx)
                            .await;
                        if let AcpExtensionNotificationOutcome::Error(err) = outcome {
                            warn!(
                                method = %notif.method,
                                error = %err,
                                "out-of-turn ACP extension notification handler failed"
                            );
                        }
                    });
                }
            }
            InboundEvent::Request(req) => {
                let (active_tx, fallback_conn) = {
                    let guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    (
                        guard.active_turn.as_ref().map(|t| t.inbound_tx.clone()),
                        guard.connection.clone(),
                    )
                };
                if let Some(tx) = active_tx
                    && tx.send(InboundEvent::Request(req.clone())).is_ok()
                {
                    return;
                }

                // No active turn: dispatch registered extensions or respond promptly so the ACP
                // Agent never blocks forever.
                if let Some(conn) = fallback_conn {
                    let registry = Arc::clone(&self.extension_registry);
                    let meta = self.snapshot_meta();
                    tokio::spawn(async move {
                        let send_res = if req.method == "session/request_permission" {
                            conn.respond_result(req.id, cancelled_outcome()).await
                        } else if registry.has_handler_for(&req.method) {
                            let ctx = AcpExtensionContext::new(meta);
                            match registry
                                .dispatch_request(&req.method, &req.params, &ctx)
                                .await
                            {
                                AcpExtensionRequestOutcome::Handled(result) => {
                                    conn.respond_result(req.id, result).await
                                }
                                AcpExtensionRequestOutcome::Error(rpc_err) => {
                                    conn.respond_error(
                                        req.id,
                                        rpc_err.code,
                                        rpc_err.message,
                                        rpc_err.data,
                                    )
                                    .await
                                }
                                AcpExtensionRequestOutcome::Unhandled => {
                                    conn.respond_error(
                                        req.id,
                                        JSONRPC_METHOD_NOT_FOUND,
                                        format!("ACP client method not supported: {}", req.method),
                                        None,
                                    )
                                    .await
                                }
                            }
                        } else {
                            conn.respond_error(
                                req.id,
                                JSONRPC_METHOD_NOT_FOUND,
                                format!("ACP client method not supported: {}", req.method),
                                None,
                            )
                            .await
                        };
                        if let Err(err) = send_res {
                            debug!(
                                method = %req.method,
                                error = %err,
                                "failed sending out-of-turn ACP response"
                            );
                        }
                    });
                }
            }
        }
    }
}

/// Parameters for establishing a live [`AcpSession`].
pub struct EstablishSessionParams<'a> {
    pub provider: Option<String>,
    pub agent_id: &'a str,
    pub continuation_key: String,
    pub model_config_fingerprint: String,
    pub cwd: PathBuf,
    pub resume_native_session_id: Option<String>,
    pub fork_session: bool,
    pub policy: ExecutionPolicySnapshot,
    pub launch: ResolvedAcpLaunch,
    pub profile_dir: Option<PathBuf>,
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    pub compiled_mcp: Vec<CompiledMcpServer>,
    pub capabilities_fingerprint: String,
    pub timeouts: AcpTimeouts,
    pub metadata_cache: AcpMetadataCache,
    pub extension_registry: Arc<AcpExtensionRegistry>,
}

/// Live resident ACP session wrapping a single stdio JSON-RPC 2.0 subprocess.
pub struct AcpSession {
    provider: Option<String>,
    pub session_id: String,
    pub native_session_id: String,
    pub continuation_key: String,
    pub cwd: PathBuf,
    pub live_only: bool,
    pub compaction_usage_is_stale: bool,
    pub init_info: AcpInitializeInfo,
    pub mcp_endpoint: Option<McpBridgeEndpoint>,
    pub builtin_bridge_server_name: Option<String>,
    builtin_delegation_server_name: Option<String>,
    pub capabilities_fingerprint: String,
    skipped_mcp_notice: Mutex<Option<String>>,
    preferred_auth_method_id: Option<String>,
    timeouts: AcpTimeouts,
    connection: AcpConnection,
    router: Arc<SessionRouter>,
    extension_registry: Arc<AcpExtensionRegistry>,
    grants: Arc<Mutex<AcpSessionGrants>>,
    turn_lock: AsyncMutex<()>,
}

impl AcpSession {
    /// Spawns a fresh ACP subprocess, negotiates `initialize` (with `authenticate` on `-32000`),
    /// opens/resumes/loads/forks the native session, and applies initial policy configuration —
    /// all bounded by the configured setup timeout (`90s` default).
    pub async fn establish(params: EstablishSessionParams<'_>) -> Result<Self, AgentError> {
        let session_id = format!("acp_sess_{}", Uuid::new_v4().simple());
        let deadline = Instant::now() + params.timeouts.setup;

        let initial_meta = AcpExtensionSessionMeta {
            agent_id: params.agent_id.to_owned(),
            session_id: session_id.clone(),
            native_session_id: params.resume_native_session_id.clone().unwrap_or_default(),
            continuation_key: params.continuation_key.clone(),
            cwd: params.cwd.clone(),
            thread_id: None,
            run_id: None,
            agent_name: None,
            agent_version: None,
        };
        let router = Arc::new(SessionRouter::new(
            params.continuation_key.clone(),
            params.model_config_fingerprint.clone(),
            params.metadata_cache.clone(),
            Arc::clone(&params.extension_registry),
            initial_meta,
        ));
        let handler_router = Arc::clone(&router);
        let inbound_handler: InboundEventHandler = Arc::new(move |evt| {
            handler_router.handle_inbound(evt);
        });

        let spawn_cfg = AcpSpawnConfig {
            agent_id: params.agent_id.to_owned(),
            session_id: session_id.clone(),
            program: params.launch.program.clone(),
            args: params.launch.args.clone(),
            cwd: params.cwd.clone(),
            env: prepare_acp_spawn_env(&params.launch),
            env_remove: params.launch.env_remove.clone(),
            effective_path: params.launch.effective_path.clone(),
            profile_dir: params.profile_dir.clone(),
            max_message_bytes: params.timeouts.max_message_bytes,
            terminate_grace: params.timeouts.terminate_grace,
        };

        let connection = AcpConnection::spawn(spawn_cfg, inbound_handler)?;
        router.attach_connection(connection.clone());

        let setup_res =
            Self::run_setup_handshake(session_id, params, connection.clone(), router, deadline)
                .await;

        match setup_res {
            Ok(session) => Ok(session),
            Err(err) => {
                // Guarantee zero orphan processes when setup fails or times out.
                connection.force_terminate().await;
                Err(err)
            }
        }
    }

    async fn run_setup_handshake(
        session_id: String,
        params: EstablishSessionParams<'_>,
        connection: AcpConnection,
        router: Arc<SessionRouter>,
        deadline: Instant,
    ) -> Result<Self, AgentError> {
        // 1. `initialize`
        let init_params = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": false,
                    "writeTextFile": false
                },
                "terminal": false
            },
            "clientInfo": {
                "name": "pigcode-host",
                "title": "Pigcode Host",
                "version": env!("CARGO_PKG_VERSION")
            }
        });
        let init_raw = match connection
            .request(
                "initialize",
                init_params.clone(),
                Some(remaining_timeout(deadline, "initialize")?),
            )
            .await
        {
            Ok(val) => val,
            Err(ConnectionError::Rpc(rpc_err))
                if rpc_err.code == ACP_AUTH_REQUIRED && params.launch.auth_method_id.is_some() =>
            {
                let auth_id = params.launch.auth_method_id.as_deref().unwrap_or_default();
                perform_authenticate(&connection, auth_id, deadline).await?;
                connection
                    .request(
                        "initialize",
                        init_params,
                        Some(remaining_timeout(deadline, "initialize")?),
                    )
                    .await
                    .map_err(|err| err.into_agent_error(None))?
            }
            Err(err) => return Err(err.into_agent_error(None)),
        };

        let init_info = parse_initialize_result(&init_raw);
        let live_only = params.launch.live_only_override.unwrap_or(
            !init_info.capabilities.resume_session && !init_info.capabilities.load_session,
        );

        // 2. Build merged MCP servers (`builtin` + `compiled_mcp` + `extra_mcp_servers`) filtered
        //    by the Agent's advertised `mcpCapabilities.{http,sse}`.
        let mcp_outcome = build_acp_mcp_servers_with_diagnostics(
            params.mcp_endpoint.as_ref(),
            &params.compiled_mcp,
            init_info.capabilities.mcp_http,
            init_info.capabilities.mcp_sse,
            params.launch.mcp_stdio_fallback.as_ref(),
            &params.launch.extra_mcp_servers,
        );
        let skipped_mcp_notice = if mcp_outcome.skipped_servers.is_empty() {
            None
        } else {
            let summary = mcp_outcome
                .skipped_servers
                .iter()
                .map(|(name, kind)| format!("{name} ({kind})"))
                .collect::<Vec<_>>()
                .join(", ");
            Some(format!(
                "已跳过目标 ACP Agent 不支持的远程 MCP 服务器（仅支持已协商的传输方式）：{summary}"
            ))
        };
        let builtin_bridge_server_name = mcp_outcome.builtin_bridge_server_name;
        let builtin_delegation_server_name = mcp_outcome.builtin_delegation_server_name;
        let mcp_servers = mcp_outcome.servers;

        let cwd_str = params.cwd.to_string_lossy().into_owned();
        let preferred_auth_method_id = params.launch.auth_method_id.clone();

        // 3. `session/new`, `session/resume`, `session/load`, or `session/fork`
        let (native_session_id, session_result) = if let Some(resume_id) =
            params.resume_native_session_id
        {
            if params.fork_session {
                if !init_info.capabilities.fork_session {
                    return Err(AgentError::SessionNotFound {
                        native_session_id: Some(resume_id),
                        message: "ACP agent does not advertise session/fork capability; refusing to mutate parent session".to_owned(),
                    });
                }
                let fork_attempt = request_with_auth_retry(
                    &connection,
                    "session/fork",
                    json!({
                        "sessionId": resume_id,
                        "cwd": cwd_str,
                        "mcpServers": mcp_servers,
                    }),
                    &init_info.auth_methods,
                    preferred_auth_method_id.as_deref(),
                    Some(resume_id.clone()),
                    deadline,
                )
                .await;
                let res = match fork_attempt {
                    Ok(res) => res,
                    Err(AgentError::Protocol {
                        code: Some(JSONRPC_METHOD_NOT_FOUND),
                        ..
                    }) => {
                        return Err(AgentError::SessionNotFound {
                            native_session_id: Some(resume_id),
                            message: "ACP agent returned -32601 for session/fork; refusing to mutate parent session".to_owned(),
                        });
                    }
                    Err(err) => return Err(err),
                };
                let forked_id = res
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| AgentError::Protocol {
                        code: None,
                        message: "ACP session/fork response missing non-empty `sessionId`"
                            .to_owned(),
                    })?
                    .to_owned();
                if forked_id == resume_id {
                    return Err(AgentError::Protocol {
                        code: None,
                        message: format!(
                            "ACP session/fork returned parent sessionId `{resume_id}` instead of a distinct forked sessionId"
                        ),
                    });
                }
                (forked_id, res)
            } else if init_info.capabilities.resume_session {
                let resume_attempt = request_with_auth_retry(
                    &connection,
                    "session/resume",
                    json!({
                        "sessionId": resume_id,
                        "cwd": cwd_str,
                        "mcpServers": mcp_servers,
                    }),
                    &init_info.auth_methods,
                    preferred_auth_method_id.as_deref(),
                    Some(resume_id.clone()),
                    deadline,
                )
                .await;

                match resume_attempt {
                    Ok(res) => {
                        let resolved_id = res
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .unwrap_or(resume_id);
                        (resolved_id, res)
                    }
                    Err(AgentError::Protocol {
                        code: Some(JSONRPC_METHOD_NOT_FOUND),
                        ..
                    }) if init_info.capabilities.load_session => {
                        let res = request_with_auth_retry(
                            &connection,
                            "session/load",
                            json!({
                                "sessionId": resume_id,
                                "cwd": cwd_str,
                                "mcpServers": mcp_servers,
                            }),
                            &init_info.auth_methods,
                            preferred_auth_method_id.as_deref(),
                            Some(resume_id.clone()),
                            deadline,
                        )
                        .await?;
                        (resume_id, res)
                    }
                    Err(err) => return Err(err),
                }
            } else if init_info.capabilities.load_session {
                let res = request_with_auth_retry(
                    &connection,
                    "session/load",
                    json!({
                        "sessionId": resume_id,
                        "cwd": cwd_str,
                        "mcpServers": mcp_servers,
                    }),
                    &init_info.auth_methods,
                    preferred_auth_method_id.as_deref(),
                    Some(resume_id.clone()),
                    deadline,
                )
                .await?;
                let resolved_id = res
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or(resume_id);
                (resolved_id, res)
            } else {
                // Live-only Agent whose previous in-memory session is no longer resident:
                // return SessionNotFound so RunScheduler triggers 16k-token fresh-session handoff.
                return Err(AgentError::SessionNotFound {
                    native_session_id: Some(resume_id),
                    message: "ACP liveOnly session is no longer resident in memory and agent does not support session/resume or session/load".to_owned(),
                });
            }
        } else {
            let res = request_with_auth_retry(
                &connection,
                "session/new",
                json!({
                    "cwd": cwd_str,
                    "mcpServers": mcp_servers,
                }),
                &init_info.auth_methods,
                preferred_auth_method_id.as_deref(),
                None,
                deadline,
            )
            .await?;
            let created_id = res
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| AgentError::Protocol {
                    code: None,
                    message: "ACP session/new response missing non-empty `sessionId`".to_owned(),
                })?
                .to_owned();
            (created_id, res)
        };

        // 4. Populate session config options, modes, raw available models, and model catalog.
        let config_options = session_result
            .get("configOptions")
            .map(parse_config_options)
            .unwrap_or_default();
        let available_modes = parse_available_modes(&session_result);
        let available_models = parse_available_models(&session_result);
        let current_mode_id = session_result
            .get("modes")
            .and_then(|m| m.get("currentModeId"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let discovered_models =
            extract_models_from_session_result(&session_result, &config_options);
        let active_model_id = find_model_config_option(&config_options)
            .and_then(|o| o.current_value.clone())
            .or_else(|| {
                session_result
                    .get("models")
                    .and_then(|m| m.get("currentModelId"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            });

        {
            let mut guard = router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !config_options.is_empty() {
                guard.config_options = config_options;
            }
            if !available_modes.is_empty() {
                guard.available_modes = available_modes;
            }
            if !available_models.is_empty() {
                guard.available_models = available_models;
            }
            if current_mode_id.is_some() {
                guard.current_mode_id = current_mode_id;
            }
        }
        if !discovered_models.is_empty() {
            params.metadata_cache.update_models_merging_cached_efforts(
                &params.continuation_key,
                params.model_config_fingerprint,
                discovered_models,
                active_model_id.as_deref(),
            );
        }

        router.update_session_meta(
            native_session_id.clone(),
            init_info.agent_name.clone(),
            init_info.agent_version.clone(),
        );

        let compaction_usage_is_stale = is_antigravity_acp_initialize(&init_raw)
            || params
                .launch
                .preset_id
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().contains("antigravity"))
            || std::path::Path::new(&params.launch.program)
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "agy" | "antigravity"));

        let session = Self {
            provider: params.provider,
            session_id,
            native_session_id,
            continuation_key: params.continuation_key,
            cwd: params.cwd,
            live_only,
            compaction_usage_is_stale,
            init_info,
            mcp_endpoint: params.mcp_endpoint,
            builtin_bridge_server_name,
            builtin_delegation_server_name,
            capabilities_fingerprint: params.capabilities_fingerprint,
            skipped_mcp_notice: Mutex::new(skipped_mcp_notice),
            preferred_auth_method_id,
            timeouts: params.timeouts,
            connection,
            router,
            extension_registry: params.extension_registry,
            grants: Arc::new(Mutex::new(AcpSessionGrants::new())),
            turn_lock: AsyncMutex::new(()),
        };

        // 5. Apply initial locked policy (`session/set_config_option` -> fallback `set_mode`/`set_model`).
        if let Err(error) = session.apply_policy(&params.policy, Some(deadline)).await {
            session.force_terminate().await;
            return Err(error);
        }

        Ok(session)
    }

    pub(super) fn matches_launch(&self, fingerprint: &str, kind: Option<&str>) -> bool {
        self.router.model_config_fingerprint == fingerprint && self.provider.as_deref() == kind
    }

    /// Returns `true` if the underlying stdio connection is still live.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.connection.is_alive()
    }

    /// Returns the OS PID of the backing ACP subprocess, if captured.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.connection.pid()
    }

    /// Forcefully terminates and unregisters the backing ACP subprocess tree.
    pub async fn force_terminate(&self) {
        self.connection.force_terminate().await;
    }

    /// Applies `policy` (`plan_mode`, `permission_mode`, `model_id`, `effort`) via
    /// `session/set_config_option`, gracefully degrading to `session/set_mode` / `session/set_model`
    /// when unsupported (`-32601`).
    ///
    /// Ordering guarantee: `model` is ALWAYS applied BEFORE `effort` (`thought_level`) because
    /// switching models in ACP servers (e.g. `agy acp`, `opencode acp`) refreshes the available
    /// `thought_level` choices and resets `thought_level` back to the new model's default.
    pub async fn apply_policy(
        &self,
        policy: &ExecutionPolicySnapshot,
        deadline: Option<Instant>,
    ) -> Result<(), AgentError> {
        if let Some(provider) = self.provider.as_deref() {
            return self.apply_provider_policy(provider, policy, deadline).await;
        }
        let (prev_policy, config_options, available_modes, available_models) = {
            let guard = self
                .router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                guard.applied_policy.clone(),
                guard.config_options.clone(),
                guard.available_modes.clone(),
                guard.available_models.clone(),
            )
        };

        let raw_effort = normalize_effort_value(policy.effort.as_deref());
        let (effective_model_id, effective_effort) = normalize_policy_model_and_effort(
            policy.model_id.as_deref(),
            raw_effort,
            &config_options,
        );
        let effective_policy = ExecutionPolicySnapshot {
            permission_mode: policy.permission_mode,
            plan_mode: policy.plan_mode,
            model_id: effective_model_id,
            effort: effective_effort,
            enforce_host_approval_hooks: policy.enforce_host_approval_hooks,
        };

        let need_mode_update = match prev_policy.as_ref() {
            None => true,
            Some(prev) => {
                prev.permission_mode != effective_policy.permission_mode
                    || prev.plan_mode != effective_policy.plan_mode
                    || prev.enforce_host_approval_hooks
                        != effective_policy.enforce_host_approval_hooks
            }
        };
        let model_changed = effective_policy.model_id.is_some()
            && prev_policy.as_ref().and_then(|p| p.model_id.as_deref())
                != effective_policy.model_id.as_deref();
        let effort_changed = match prev_policy.as_ref() {
            None => effective_policy.effort.is_some(),
            Some(prev) => prev.effort != effective_policy.effort,
        };

        if need_mode_update {
            let (mode_config_id, target_mode_id) =
                resolve_target_mode_id(&effective_policy, &config_options, &available_modes);
            self.apply_config_or_legacy(
                &mode_config_id,
                &target_mode_id,
                "session/set_mode",
                "modeId",
                deadline,
            )
            .await?;
        }

        let mut applied_flat_variant = false;
        if model_changed && let Some(ref model_id) = effective_policy.model_id {
            let current_config_options = {
                let guard = self
                    .router
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.config_options.clone()
            };
            let model_config_id = find_config_option_id(&current_config_options, "model")
                .unwrap_or_else(|| "model".to_owned());
            let has_thought_level =
                find_thought_level_config_option(&current_config_options).is_some();
            let has_exact_model =
                find_model_config_option(&current_config_options).is_some_and(|opt| {
                    opt.options
                        .iter()
                        .any(|c| c.value.eq_ignore_ascii_case(model_id))
                }) || available_models
                    .iter()
                    .any(|m| m.id.eq_ignore_ascii_case(model_id));

            // If this server exposes flat `<family>:<level>` / `<family>-<level>` variants without
            // a standalone `<family>` entry or `thought_level` option, apply the concrete variant
            // directly instead of issuing a bogus bare model ID first.
            if !has_thought_level
                && !has_exact_model
                && let Some(ref eff) = effective_policy.effort
                && let Some(flat_id) = find_flat_variant_model_id(
                    model_id,
                    eff,
                    &current_config_options,
                    &available_models,
                )
            {
                self.apply_config_or_legacy(
                    &model_config_id,
                    &flat_id,
                    "session/set_model",
                    "modelId",
                    deadline,
                )
                .await?;
                applied_flat_variant = true;
            } else {
                self.apply_config_or_legacy(
                    &model_config_id,
                    model_id,
                    "session/set_model",
                    "modelId",
                    deadline,
                )
                .await?;
            }
        }

        if !applied_flat_variant
            && (effort_changed || (model_changed && effective_policy.effort.is_some()))
        {
            let (fresh_config_options, fresh_available_models) = {
                let guard = self
                    .router
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                (guard.config_options.clone(), guard.available_models.clone())
            };

            if let Some(thought_opt) = find_thought_level_config_option(&fresh_config_options) {
                match effective_policy.effort.as_deref() {
                    Some(eff) => {
                        if thought_opt.options.is_empty() {
                            self.apply_thought_level_config_option(&thought_opt.id, eff, deadline)
                                .await?;
                        } else if let Some(matched) = thought_opt
                            .options
                            .iter()
                            .find(|c| c.value.eq_ignore_ascii_case(eff))
                        {
                            self.apply_thought_level_config_option(
                                &thought_opt.id,
                                &matched.value,
                                deadline,
                            )
                            .await?;
                        } else {
                            debug!(
                                session_id = %self.session_id,
                                config_id = %thought_opt.id,
                                requested_effort = eff,
                                "skipping unsupported effort level for active ACP model"
                            );
                        }
                    }
                    None => {
                        if let Some(default_choice) = thought_opt
                            .options
                            .iter()
                            .find(|c| c.value.eq_ignore_ascii_case("default"))
                            && !thought_opt
                                .current_value
                                .as_deref()
                                .is_some_and(|v| v.eq_ignore_ascii_case("default"))
                        {
                            self.apply_thought_level_config_option(
                                &thought_opt.id,
                                &default_choice.value,
                                deadline,
                            )
                            .await?;
                        }
                    }
                }
            } else if let Some(mid) = effective_policy.model_id.as_deref() {
                if let Some(eff) = effective_policy.effort.as_deref() {
                    if let Some(flat_id) = find_flat_variant_model_id(
                        mid,
                        eff,
                        &fresh_config_options,
                        &fresh_available_models,
                    ) {
                        let model_config_id = find_config_option_id(&fresh_config_options, "model")
                            .unwrap_or_else(|| "model".to_owned());
                        self.apply_config_or_legacy(
                            &model_config_id,
                            &flat_id,
                            "session/set_model",
                            "modelId",
                            deadline,
                        )
                        .await?;
                    }
                } else if effort_changed
                    && !model_changed
                    && (fresh_available_models
                        .iter()
                        .any(|m| m.id.eq_ignore_ascii_case(mid))
                        || find_model_config_option(&fresh_config_options).is_some_and(|opt| {
                            opt.options
                                .iter()
                                .any(|c| c.value.eq_ignore_ascii_case(mid))
                        }))
                {
                    let model_config_id = find_config_option_id(&fresh_config_options, "model")
                        .unwrap_or_else(|| "model".to_owned());
                    self.apply_config_or_legacy(
                        &model_config_id,
                        mid,
                        "session/set_model",
                        "modelId",
                        deadline,
                    )
                    .await?;
                }
            }
        }

        let mut guard = self
            .router
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.applied_policy = Some(effective_policy);
        Ok(())
    }

    async fn apply_thought_level_config_option(
        &self,
        config_id: &str,
        value: &str,
        deadline: Option<Instant>,
    ) -> Result<(), AgentError> {
        let unsupported = {
            let guard = self
                .router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.config_option_unsupported
        };
        if unsupported {
            return Ok(());
        }

        let timeout = match deadline {
            Some(dl) => Some(remaining_timeout(dl, "session/set_config_option")?),
            None => Some(self.timeouts.setup),
        };
        match self
            .connection
            .request(
                "session/set_config_option",
                json!({
                    "sessionId": self.native_session_id,
                    "configId": config_id,
                    "value": value,
                }),
                timeout,
            )
            .await
        {
            Ok(res) => {
                if let Some(raw_opts) = res.get("configOptions") {
                    let parsed = parse_config_options(raw_opts);
                    let models = extract_models_from_config_options(&parsed);
                    self.router.apply_metadata_from_update(
                        None,
                        if models.is_empty() {
                            None
                        } else {
                            Some(models)
                        },
                        Some(parsed),
                        None,
                    );
                }
                Ok(())
            }
            Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == JSONRPC_METHOD_NOT_FOUND => {
                debug!(
                    session_id = %self.session_id,
                    config_id,
                    "ACP agent returned -32601 for thought_level session/set_config_option; skipping"
                );
                let mut guard = self
                    .router
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.config_option_unsupported = true;
                Ok(())
            }
            Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == JSONRPC_INVALID_PARAMS => {
                debug!(
                    session_id = %self.session_id,
                    config_id,
                    value,
                    message = %rpc_err.message,
                    "ACP agent rejected thought_level value with -32602; skipping gracefully"
                );
                Ok(())
            }
            Err(err) => Err(err.into_agent_error(Some(self.native_session_id.clone()))),
        }
    }

    async fn apply_config_or_legacy(
        &self,
        config_id: &str,
        value: &str,
        legacy_method: &str,
        legacy_field: &str,
        deadline: Option<Instant>,
    ) -> Result<(), AgentError> {
        let mut use_legacy = {
            let guard = self
                .router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.config_option_unsupported
        };

        if !use_legacy {
            let timeout = match deadline {
                Some(dl) => Some(remaining_timeout(dl, "session/set_config_option")?),
                None => Some(self.timeouts.setup),
            };
            match self
                .connection
                .request(
                    "session/set_config_option",
                    json!({
                        "sessionId": self.native_session_id,
                        "configId": config_id,
                        "value": value,
                    }),
                    timeout,
                )
                .await
            {
                Ok(res) => {
                    if let Some(raw_opts) = res.get("configOptions") {
                        let parsed = parse_config_options(raw_opts);
                        let models = extract_models_from_config_options(&parsed);
                        self.router.apply_metadata_from_update(
                            None,
                            if models.is_empty() {
                                None
                            } else {
                                Some(models)
                            },
                            Some(parsed),
                            None,
                        );
                    }
                    return Ok(());
                }
                Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == JSONRPC_METHOD_NOT_FOUND => {
                    debug!(
                        session_id = %self.session_id,
                        config_id,
                        legacy_method,
                        "ACP agent returned -32601 for session/set_config_option; degrading to legacy method"
                    );
                    let mut guard = self
                        .router
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.config_option_unsupported = true;
                    use_legacy = true;
                }
                Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == JSONRPC_INVALID_PARAMS => {
                    debug!(
                        session_id = %self.session_id,
                        config_id,
                        legacy_method,
                        message = %rpc_err.message,
                        "ACP session/set_config_option rejected configId; trying legacy fallback"
                    );
                    use_legacy = true;
                }
                Err(err) => {
                    return Err(err.into_agent_error(Some(self.native_session_id.clone())));
                }
            }
        }

        if use_legacy {
            let timeout = match deadline {
                Some(dl) => Some(remaining_timeout(dl, legacy_method)?),
                None => Some(self.timeouts.setup),
            };
            let mut payload = serde_json::Map::new();
            payload.insert(
                "sessionId".to_owned(),
                Value::String(self.native_session_id.clone()),
            );
            payload.insert(legacy_field.to_owned(), Value::String(value.to_owned()));
            match self
                .connection
                .request(legacy_method, Value::Object(payload), timeout)
                .await
            {
                Ok(_) => {}
                Err(ConnectionError::Rpc(rpc_err))
                    if rpc_err.code == JSONRPC_METHOD_NOT_FOUND
                        || rpc_err.code == JSONRPC_INVALID_PARAMS =>
                {
                    debug!(
                        session_id = %self.session_id,
                        legacy_method,
                        code = rpc_err.code,
                        message = %rpc_err.message,
                        "ACP agent does not support legacy config method; continuing best-effort"
                    );
                }
                Err(err) => {
                    return Err(err.into_agent_error(Some(self.native_session_id.clone())));
                }
            }
        }

        Ok(())
    }

    /// Executes one `session/prompt` turn, streaming normalized events to `sink`, servicing
    /// concurrent `session/request_permission` callbacks, and enforcing the `5s` cancel-to-kill
    /// escalation guard on interruption.
    pub async fn send_turn(
        &self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> Result<TurnOutcome, AgentError> {
        let _turn_guard = self.turn_lock.lock().await;

        if request.cancel.is_cancelled() {
            return Err(AgentError::Interrupted {
                reason: "run interrupted".to_owned(),
            });
        }
        if !self.is_alive() {
            return Err(AgentError::SessionNotFound {
                native_session_id: Some(self.native_session_id.clone()),
                message: "ACP session subprocess is no longer alive".to_owned(),
            });
        }

        // Apply any policy updates (e.g. model / permission / plan_mode changes on reused sessions).
        self.apply_policy(&request.policy, None).await?;

        request
            .interactions
            .register_builtin_mcp_bridge_server(self.builtin_bridge_server_name.clone());

        sink.emit(AgentEvent::SessionStarted {
            native_session_id: self.native_session_id.clone(),
            model_id: None,
        })
        .await?;

        let pending_mcp_notice = self
            .skipped_mcp_notice
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(message) = pending_mcp_notice {
            sink.emit(AgentEvent::Notice {
                key: Some("mcp.transport_unsupported".to_owned()),
                message,
                level: Some(NoticeLevel::Warning),
            })
            .await?;
        }

        let (inbound_tx, mut inbound_rx) = mpsc::unbounded_channel::<InboundEvent>();
        let (ext_cancel_tx, mut ext_cancel_rx) = watch::channel(false);
        let cancel_sent = Arc::new(AtomicBool::new(false));

        let _route_guard = ActiveTurnGuard::attach(
            Arc::clone(&self.router),
            ActiveTurnRoute {
                inbound_tx,
                ext_cancel_tx: ext_cancel_tx.clone(),
                cancel_sent: Arc::clone(&cancel_sent),
            },
        );

        let mut turn_meta = self.router.snapshot_meta();
        turn_meta.thread_id = Some(request.thread_id.clone());
        turn_meta.run_id = Some(request.run_id.clone());
        let turn_ext_ctx = AcpExtensionContext::new(turn_meta)
            .with_event_sink(Arc::clone(&sink))
            .with_interactions(Arc::clone(&request.interactions));

        request
            .interactions
            .register_builtin_mcp_bridge_server(self.builtin_bridge_server_name.clone());

        let mut normalizer = TurnNormalizer::new();
        let mut active_policy = request.policy.clone();
        let approved_mode_switches = Arc::new(Mutex::new(VecDeque::new()));
        let mut perm_tasks: Vec<JoinHandle<()>> = Vec::new();
        let mut cancel_started = false;
        let mut cancel_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;

        let mut prompt_fut =
            Box::pin(self.call_prompt_with_auth_retry(&request.prompt, &request.attachments));

        loop {
            tokio::select! {
                biased;

                prompt_res = &mut prompt_fut => {
                    // Drain any `session/update` notifications that were enqueued synchronously
                    // by the stdout reader before the `session/prompt` response resolved.
                    while let Ok(evt) = inbound_rx.try_recv() {
                        if let InboundEvent::Notification(notif) = evt {
                            dispatch_turn_notification(
                                &notif,
                                &mut normalizer,
                                &mut active_policy,
                                &approved_mode_switches,
                                &sink,
                                &self.router,
                                &self.extension_registry,
                                &turn_ext_ctx,
                            )
                            .await;
                        }
                    }
                    abort_tasks(&mut perm_tasks);

                    let (final_events, final_text) = normalizer.finish();
                    for evt in final_events {
                        if let Err(err) = sink.emit(evt).await {
                            debug!(error = %err, "ACP final event sink returned error");
                        }
                    }

                    match prompt_res {
                        Ok(result_val) => {
                            let stop_reason = result_val
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned);
                            if cancel_started
                                || request.cancel.is_cancelled()
                                || stop_reason.as_deref() == Some("cancelled")
                            {
                                return Err(AgentError::Interrupted {
                                    reason: "run interrupted".to_owned(),
                                });
                            }
                            let usage = super::turn::merge_acp_usage(
                                super::turn::extract_usage_from_acp_value(&result_val),
                                normalizer.take_usage(),
                            );
                            return Ok(TurnOutcome {
                                native_session_id: Some(self.native_session_id.clone()),
                                final_text,
                                stop_reason,
                                dispose_after_turn: false,
                                usage,
                            });
                        }
                        Err(err) => {
                            if cancel_started || request.cancel.is_cancelled() {
                                return Err(AgentError::Interrupted {
                                    reason: "run interrupted".to_owned(),
                                });
                            }
                            return Err(err);
                        }
                    }
                }

                maybe_evt = inbound_rx.recv() => {
                    if let Some(evt) = maybe_evt {
                        match evt {
                            InboundEvent::Notification(notif) => {
                                dispatch_turn_notification(
                                    &notif,
                                    &mut normalizer,
                                    &mut active_policy,
                                    &approved_mode_switches,
                                    &sink,
                                    &self.router,
                                    &self.extension_registry,
                                    &turn_ext_ctx,
                                )
                                .await;
                            }
                            InboundEvent::Request(req) => {
                                perm_tasks.retain(|h| !h.is_finished());
                                let (req,policy)=provider_options::approval_scope(self.provider.as_deref(),req,active_policy.clone());
                                let task = spawn_turn_request_task(
                                    self.connection.clone(),
                                    req,
                                    policy,
                                    Arc::clone(&approved_mode_switches),
                                    Arc::clone(&self.grants),
                                    Arc::clone(&request.interactions),
                                    self.builtin_bridge_server_name.clone(),
                                    self.builtin_delegation_server_name.clone(),
                                    Arc::clone(&self.extension_registry),
                                    turn_ext_ctx.clone(),
                                    ext_cancel_tx.subscribe(),
                                );
                                perm_tasks.push(task);
                            }
                        }
                    }
                }

                () = request.cancel.cancelled(), if !cancel_started => {
                    cancel_started = true;
                    let _ = ext_cancel_tx.send_replace(true);
                    self.send_cancel_once(&cancel_sent).await;
                    cancel_deadline = Some(Box::pin(tokio::time::sleep(self.timeouts.cancel)));
                }

                () = wait_ext_cancel(&mut ext_cancel_rx), if !cancel_started => {
                    cancel_started = true;
                    self.send_cancel_once(&cancel_sent).await;
                    cancel_deadline = Some(Box::pin(tokio::time::sleep(self.timeouts.cancel)));
                }

                () = async {
                    if let Some(ref mut sleep) = cancel_deadline {
                        sleep.as_mut().await;
                    }
                }, if cancel_deadline.is_some() => {
                    warn!(
                        session_id = %self.session_id,
                        native_session_id = %self.native_session_id,
                        timeout_ms = self.timeouts.cancel.as_millis(),
                        "ACP session/cancel grace window elapsed; escalating to process-tree kill"
                    );
                    abort_tasks(&mut perm_tasks);
                    self.connection.force_terminate().await;
                    return Err(AgentError::Interrupted {
                        reason: format!(
                            "ACP session/cancel timed out after {}ms; terminated process tree",
                            self.timeouts.cancel.as_millis()
                        ),
                    });
                }
            }
        }
    }

    /// Executes an asynchronous native `/compact` command turn over ACP `session/prompt`
    /// (exact parity with Orca `runAcpCompactTurn` / `acpCompactionEnd` for OpenCode & Antigravity).
    pub async fn compact_turn(
        &self,
        request: CompactTurnRequest,
        supports_instructions: bool,
        sink: Arc<dyn RunEventSink>,
    ) -> Result<TurnOutcome, AgentError> {
        let _turn_guard = self.turn_lock.lock().await;

        if request.cancel.is_cancelled() {
            return Err(AgentError::Interrupted {
                reason: "run interrupted".to_owned(),
            });
        }
        if !self.is_alive() {
            return Err(AgentError::SessionNotFound {
                native_session_id: Some(self.native_session_id.clone()),
                message: "ACP session subprocess is no longer alive".to_owned(),
            });
        }

        self.apply_policy(&request.policy, None).await?;

        sink.emit(AgentEvent::SessionStarted {
            native_session_id: self.native_session_id.clone(),
            model_id: None,
        })
        .await?;

        let (inbound_tx, mut inbound_rx) = mpsc::unbounded_channel::<InboundEvent>();
        let (ext_cancel_tx, mut ext_cancel_rx) = watch::channel(false);
        let cancel_sent = Arc::new(AtomicBool::new(false));

        let _route_guard = ActiveTurnGuard::attach(
            Arc::clone(&self.router),
            ActiveTurnRoute {
                inbound_tx,
                ext_cancel_tx: ext_cancel_tx.clone(),
                cancel_sent: Arc::clone(&cancel_sent),
            },
        );

        let mut turn_meta = self.router.snapshot_meta();
        turn_meta.thread_id = Some(request.thread_id.clone());
        turn_meta.run_id = Some(request.run_id.clone());
        let turn_ext_ctx = AcpExtensionContext::new(turn_meta)
            .with_event_sink(Arc::clone(&sink))
            .with_interactions(Arc::clone(&request.interactions));

        request
            .interactions
            .register_builtin_mcp_bridge_server(self.builtin_bridge_server_name.clone());

        let mut normalizer = TurnNormalizer::new_compact(self.compaction_usage_is_stale);
        let mut active_policy = request.policy.clone();
        let approved_mode_switches = Arc::new(Mutex::new(VecDeque::new()));
        let mut perm_tasks: Vec<JoinHandle<()>> = Vec::new();
        let mut cancel_started = false;
        let mut cancel_deadline: Option<Pin<Box<tokio::time::Sleep>>> = None;

        let compact_prompt = if supports_instructions {
            format_compact_command_text(request.instructions.as_deref())
        } else {
            "/compact".to_owned()
        };

        let mut prompt_fut = Box::pin(self.call_prompt_with_auth_retry(&compact_prompt, &[]));

        loop {
            tokio::select! {
                biased;

                prompt_res = &mut prompt_fut => {
                    while let Ok(evt) = inbound_rx.try_recv() {
                        if let InboundEvent::Notification(notif) = evt {
                            dispatch_turn_notification(
                                &notif,
                                &mut normalizer,
                                &mut active_policy,
                                &approved_mode_switches,
                                &sink,
                                &self.router,
                                &self.extension_registry,
                                &turn_ext_ctx,
                            )
                            .await;
                        }
                    }
                    abort_tasks(&mut perm_tasks);

                    match prompt_res {
                        Ok(result_val) => {
                            let stop_reason = result_val
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .map(ToOwned::to_owned);
                            if cancel_started
                                || request.cancel.is_cancelled()
                                || stop_reason.as_deref() == Some("cancelled")
                            {
                                return Err(AgentError::Interrupted {
                                    reason: "上下文压缩已中断".to_owned(),
                                });
                            }
                            match normalizer.finish_compaction(stop_reason.as_deref()) {
                                AcpCompactionOutcome::Cancelled => {
                                    return Err(AgentError::Interrupted {
                                        reason: "上下文压缩已中断".to_owned(),
                                    });
                                }
                                AcpCompactionOutcome::Failed(err) => {
                                    return Err(AgentError::Process { message: err });
                                }
                                AcpCompactionOutcome::Skipped(detail) => {
                                    sink.emit(AgentEvent::Notice {
                                        key: Some("context-compact-skipped".to_owned()),
                                        message: detail,
                                        level: Some(NoticeLevel::Warning),
                                    })
                                    .await?;
                                    return Ok(TurnOutcome {
                                        native_session_id: Some(self.native_session_id.clone()),
                                        final_text: None,
                                        stop_reason: Some("compact_skipped".to_owned()),
                                        dispose_after_turn: false,
                                        usage: None,
                                    });
                                }
                                AcpCompactionOutcome::Compacted {
                                    pre_tokens,
                                    post_tokens,
                                    usage_fresh,
                                } => {
                                    sink.emit(AgentEvent::ContextCompacted {
                                        pre_tokens,
                                        post_tokens,
                                        summary: None,
                                        usage_fresh,
                                    })
                                    .await?;
                                    return Ok(TurnOutcome {
                                        native_session_id: Some(self.native_session_id.clone()),
                                        final_text: None,
                                        stop_reason: Some("compacted".to_owned()),
                                        dispose_after_turn: false,
                                        usage: None,
                                    });
                                }
                            }
                        }
                        Err(err) => {
                            if cancel_started || request.cancel.is_cancelled() {
                                return Err(AgentError::Interrupted {
                                    reason: "上下文压缩已中断".to_owned(),
                                });
                            }
                            return Err(err);
                        }
                    }
                }

                maybe_evt = inbound_rx.recv() => {
                    if let Some(evt) = maybe_evt {
                        match evt {
                            InboundEvent::Notification(notif) => {
                                dispatch_turn_notification(
                                    &notif,
                                    &mut normalizer,
                                    &mut active_policy,
                                    &approved_mode_switches,
                                    &sink,
                                    &self.router,
                                    &self.extension_registry,
                                    &turn_ext_ctx,
                                )
                                .await;
                            }
                            InboundEvent::Request(req) => {
                                perm_tasks.retain(|h| !h.is_finished());
                                let (req,policy)=provider_options::approval_scope(self.provider.as_deref(),req,active_policy.clone());
                                let task = spawn_turn_request_task(
                                    self.connection.clone(),
                                    req,
                                    policy,
                                    Arc::clone(&approved_mode_switches),
                                    Arc::clone(&self.grants),
                                    Arc::clone(&request.interactions),
                                    self.builtin_bridge_server_name.clone(),
                                    self.builtin_delegation_server_name.clone(),
                                    Arc::clone(&self.extension_registry),
                                    turn_ext_ctx.clone(),
                                    ext_cancel_tx.subscribe(),
                                );
                                perm_tasks.push(task);
                            }
                        }
                    }
                }

                () = request.cancel.cancelled(), if !cancel_started => {
                    cancel_started = true;
                    let _ = ext_cancel_tx.send_replace(true);
                    self.send_cancel_once(&cancel_sent).await;
                    cancel_deadline = Some(Box::pin(tokio::time::sleep(self.timeouts.cancel)));
                }

                () = wait_ext_cancel(&mut ext_cancel_rx), if !cancel_started => {
                    cancel_started = true;
                    self.send_cancel_once(&cancel_sent).await;
                    cancel_deadline = Some(Box::pin(tokio::time::sleep(self.timeouts.cancel)));
                }

                () = async {
                    if let Some(ref mut sleep) = cancel_deadline {
                        sleep.as_mut().await;
                    }
                }, if cancel_deadline.is_some() => {
                    warn!(
                        session_id = %self.session_id,
                        native_session_id = %self.native_session_id,
                        timeout_ms = self.timeouts.cancel.as_millis(),
                        "ACP compact session/cancel grace window elapsed; escalating to process-tree kill"
                    );
                    abort_tasks(&mut perm_tasks);
                    self.connection.force_terminate().await;
                    return Err(AgentError::Interrupted {
                        reason: format!(
                            "ACP session/cancel timed out after {}ms; terminated process tree",
                            self.timeouts.cancel.as_millis()
                        ),
                    });
                }
            }
        }
    }

    /// Triggers graceful `session/cancel` for an active turn on this session.
    pub async fn interrupt_active_turn(&self) {
        let active_cancel = {
            let guard = self
                .router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard
                .active_turn
                .as_ref()
                .map(|route| (route.ext_cancel_tx.clone(), Arc::clone(&route.cancel_sent)))
        };

        if let Some((ext_cancel_tx, cancel_sent)) = active_cancel {
            let _ = ext_cancel_tx.send_replace(true);
            self.send_cancel_once(&cancel_sent).await;
        } else if self.is_alive()
            && let Err(err) = self
                .connection
                .notify(
                    "session/cancel",
                    json!({ "sessionId": self.native_session_id }),
                )
                .await
        {
            debug!(
                session_id = %self.session_id,
                error = %err,
                "best-effort idle ACP session/cancel notification failed"
            );
        }
    }

    /// Sends `session/close` (bounded by `3s` default timeout) and cleanly terminates the
    /// underlying ACP subprocess tree.
    pub async fn close(&self) {
        let should_call_close = {
            let guard = self
                .router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            !guard.close_unsupported
        };

        if self.is_alive() && should_call_close {
            match self
                .connection
                .request(
                    "session/close",
                    json!({ "sessionId": self.native_session_id }),
                    Some(self.timeouts.close),
                )
                .await
            {
                Ok(_) => {
                    debug!(
                        session_id = %self.session_id,
                        native_session_id = %self.native_session_id,
                        "ACP session/close completed cleanly"
                    );
                }
                Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == JSONRPC_METHOD_NOT_FOUND => {
                    let mut guard = self
                        .router
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.close_unsupported = true;
                }
                Err(err) => {
                    debug!(
                        session_id = %self.session_id,
                        native_session_id = %self.native_session_id,
                        error = %err,
                        "ACP session/close did not complete cleanly; proceeding to process shutdown"
                    );
                }
            }
        }

        self.connection.close_gracefully().await;
    }

    async fn call_prompt_with_auth_retry(
        &self,
        prompt: &str,
        attachments: &[TurnImageAttachment],
    ) -> Result<Value, AgentError> {
        let supports_image = self.init_info.capabilities.prompt_image;
        let prompt_blocks = if attachments.is_empty() || !supports_image {
            build_acp_prompt_blocks(prompt, attachments, supports_image)?
        } else {
            let prompt_owned = prompt.to_owned();
            let attachments_owned = attachments.to_vec();
            tokio::task::spawn_blocking(move || {
                build_acp_prompt_blocks(&prompt_owned, &attachments_owned, true)
            })
            .await
            .map_err(|err| AgentError::Internal {
                message: format!("ACP attachment encoding task failed: {err}"),
            })??
        };

        let params = json!({
            "sessionId": self.native_session_id,
            "prompt": prompt_blocks,
        });

        match self
            .connection
            .request("session/prompt", params.clone(), None)
            .await
        {
            Ok(val) => Ok(val),
            Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == ACP_AUTH_REQUIRED => {
                let auth_method_id = select_auth_method_id(
                    &self.init_info.auth_methods,
                    self.preferred_auth_method_id.as_deref(),
                )
                .ok_or_else(|| AgentError::AuthRequired {
                    message: format!(
                        "ACP session/prompt required authentication (-32000) without available authMethods: {}",
                        rpc_err.message
                    ),
                })?;
                let deadline = Instant::now() + self.timeouts.setup;
                perform_authenticate(&self.connection, auth_method_id, deadline).await?;
                self.connection
                    .request("session/prompt", params, None)
                    .await
                    .map_err(|err| err.into_agent_error(Some(self.native_session_id.clone())))
            }
            Err(err) => Err(err.into_agent_error(Some(self.native_session_id.clone()))),
        }
    }

    async fn send_cancel_once(&self, cancel_sent: &AtomicBool) {
        if cancel_sent.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(err) = self
            .connection
            .notify(
                "session/cancel",
                json!({ "sessionId": self.native_session_id }),
            )
            .await
        {
            debug!(
                session_id = %self.session_id,
                error = %err,
                "failed sending ACP session/cancel notification"
            );
        }
    }
}

/// Builds the ACP `session/prompt` `"prompt"` content block array.
///
/// - When `attachments` is empty, emits a single `{"type": "text", "text": prompt}` block.
/// - When `supports_image` is `true`, reads each attachment from disk, base64-encodes it, and
///   emits `{"type": "image", "mimeType": ..., "data": ...}` blocks BEFORE the `"text"` block
///   (using [`DEFAULT_IMAGE_ONLY_PROMPT`] when `prompt.trim().is_empty()`).
/// - When `supports_image` is `false`, preserves attachment references by appending
///   `[Attached image: <path> (<file_name>)]` lines to the `"text"` block.
pub fn build_acp_prompt_blocks(
    prompt: &str,
    attachments: &[TurnImageAttachment],
    supports_image: bool,
) -> Result<Vec<Value>, AgentError> {
    if attachments.is_empty() {
        return Ok(vec![json!({
            "type": "text",
            "text": prompt,
        })]);
    }

    if !supports_image {
        let fallback_text = format_prompt_with_attachment_fallback(prompt, attachments);
        return Ok(vec![json!({
            "type": "text",
            "text": fallback_text,
        })]);
    }

    let mut blocks = Vec::with_capacity(attachments.len() + 1);
    for att in attachments {
        let bytes = std::fs::read(&att.path).map_err(|err| AgentError::Internal {
            message: format!(
                "failed to read attachment `{}` ({}): {err}",
                att.meta.id.0, att.meta.file_name
            ),
        })?;
        if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
            return Err(AgentError::InvalidConfig {
                message: format!(
                    "attachment `{}` exceeds maximum image size ({DESKTOP_MAX_IMAGE_BYTES} bytes)",
                    att.meta.id.0
                ),
            });
        }
        let encoded = BASE64_STANDARD.encode(&bytes);
        blocks.push(json!({
            "type": "image",
            "mimeType": att.meta.mime_type,
            "data": encoded,
        }));
    }

    let effective_prompt = if prompt.trim().is_empty() {
        DEFAULT_IMAGE_ONLY_PROMPT
    } else {
        prompt
    };
    blocks.push(json!({
        "type": "text",
        "text": effective_prompt,
    }));

    Ok(blocks)
}

struct ActiveTurnGuard {
    router: Arc<SessionRouter>,
}

impl ActiveTurnGuard {
    fn attach(router: Arc<SessionRouter>, route: ActiveTurnRoute) -> Self {
        {
            let mut guard = router
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.active_turn = Some(route);
        }
        Self { router }
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        let mut guard = self
            .router
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active_turn = None;
    }
}

fn permission_mode_rank(mode: PermissionMode) -> u8 {
    match mode {
        PermissionMode::ApprovalRequired => 0,
        PermissionMode::AutoAcceptEdits => 1,
        PermissionMode::Auto => 2,
        PermissionMode::FullAccess => 3,
    }
}

fn pop_approved_mode_switch(
    permits: &Mutex<VecDeque<ApprovedModeSwitchPermit>>,
) -> Option<ApprovedModeSwitchPermit> {
    permits
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .pop_front()
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_turn_notification(
    notif: &InboundNotification,
    normalizer: &mut TurnNormalizer,
    active_policy: &mut ExecutionPolicySnapshot,
    approved_mode_switches: &Mutex<VecDeque<ApprovedModeSwitchPermit>>,
    sink: &Arc<dyn RunEventSink>,
    router: &Arc<SessionRouter>,
    extension_registry: &Arc<AcpExtensionRegistry>,
    ext_ctx: &AcpExtensionContext,
) {
    if notif.method != "session/update" {
        if extension_registry.has_handler_for(&notif.method) {
            match extension_registry
                .dispatch_notification(&notif.method, &notif.params, ext_ctx)
                .await
            {
                AcpExtensionNotificationOutcome::Handled => {}
                AcpExtensionNotificationOutcome::Error(err) => {
                    warn!(
                        method = %notif.method,
                        error = %err,
                        "ACP extension notification handler returned error during active turn"
                    );
                }
                AcpExtensionNotificationOutcome::Unhandled => {
                    debug!(
                        method = %notif.method,
                        "non-session/update ACP notification declined by extension handlers"
                    );
                }
            }
        } else {
            debug!(
                method = %notif.method,
                "ignoring non-session/update ACP notification during turn"
            );
        }
        if let Err(err) = sink.emit(AgentEvent::Activity).await {
            debug!(error = %err, "ACP activity event sink returned error");
        }
        return;
    }

    let normalized = normalizer.handle_session_update(&notif.params);
    router.apply_metadata_from_update(
        normalized.commands,
        normalized.models,
        normalized.config_options,
        normalized.current_mode_id,
    );
    for mut evt in normalized.events {
        if let AgentEvent::PolicyModeChanged {
            permission_mode,
            plan_mode,
        } = &mut evt
        {
            // R8-P1-5: Never let an unsolicited ACP `current_mode_update` notification exit Plan
            // Mode or escalate `permission_mode` without an explicitly user-approved `switch_mode`
            // permission request during this turn. Tightening (entering Plan Mode or narrowing
            // permissions) and no-op refreshes remain permitted.
            let widens_permission = permission_mode.is_some_and(|pm| {
                permission_mode_rank(pm) > permission_mode_rank(active_policy.permission_mode)
            });
            let exits_plan_mode = active_policy.plan_mode && *plan_mode == Some(false);
            if widens_permission || exits_plan_mode {
                let permit = pop_approved_mode_switch(approved_mode_switches);
                let allows_widening = !widens_permission
                    || permit.is_some_and(|p| {
                        permission_mode.is_none_or(|pm| {
                            p.max_permission_mode.is_none_or(|max| {
                                permission_mode_rank(pm) <= permission_mode_rank(max)
                            })
                        })
                    });
                let allows_plan_exit =
                    !exits_plan_mode || permit.is_some_and(|p| p.allow_exit_plan);
                if !allows_widening || !allows_plan_exit {
                    warn!(
                        current_mode = ?active_policy.permission_mode,
                        current_plan_mode = active_policy.plan_mode,
                        requested_mode = ?permission_mode,
                        requested_plan_mode = ?plan_mode,
                        permit = ?permit,
                        "ignoring unauthorized ACP current_mode_update privilege escalation without matching user-approved switch_mode"
                    );
                    if !allows_widening {
                        *permission_mode = None;
                    }
                    if !allows_plan_exit {
                        *plan_mode = None;
                    }
                    if permission_mode.is_none() && plan_mode.is_none() {
                        continue;
                    }
                }
            } else {
                // R9-P1-6: Consume any pending mode-switch permit on tightening/same-level
                // transitions too so an approved `switch_mode -> plan` cannot stay banked to
                // authorize a later unsolicited exit to `FullAccess`.
                let _ = pop_approved_mode_switch(approved_mode_switches);
            }
            if let Some(pm) = *permission_mode {
                active_policy.permission_mode = pm;
            }
            if let Some(plan) = *plan_mode {
                active_policy.plan_mode = plan;
            }
        }
        if let Err(err) = sink.emit(evt).await {
            debug!(error = %err, "ACP turn event sink returned error");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_turn_request_task(
    connection: AcpConnection,
    req: InboundRequest,
    policy: ExecutionPolicySnapshot,
    approved_mode_switches: Arc<Mutex<VecDeque<ApprovedModeSwitchPermit>>>,
    grants: Arc<Mutex<AcpSessionGrants>>,
    interactions: Arc<dyn AgentInteractionHandler>,
    builtin_bridge_server_name: Option<String>,
    builtin_delegation_server_name: Option<String>,
    extension_registry: Arc<AcpExtensionRegistry>,
    ext_ctx: AcpExtensionContext,
    mut ext_cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if req.method != "session/request_permission" {
            if extension_registry.has_handler_for(&req.method) {
                let outcome = tokio::select! {
                    biased;
                    () = wait_ext_cancel(&mut ext_cancel_rx) => None,
                    res = extension_registry.dispatch_request(&req.method, &req.params, &ext_ctx) => Some(res),
                };
                let send_res = match outcome {
                    Some(AcpExtensionRequestOutcome::Handled(result)) => {
                        connection.respond_result(req.id, result).await
                    }
                    Some(AcpExtensionRequestOutcome::Error(rpc_err)) => {
                        connection
                            .respond_error(req.id, rpc_err.code, rpc_err.message, rpc_err.data)
                            .await
                    }
                    Some(AcpExtensionRequestOutcome::Unhandled) => {
                        connection
                            .respond_error(
                                req.id,
                                JSONRPC_METHOD_NOT_FOUND,
                                format!("ACP client method not supported: {}", req.method),
                                None,
                            )
                            .await
                    }
                    None => {
                        connection
                            .respond_error(
                                req.id,
                                JSONRPC_INTERNAL_ERROR,
                                "ACP turn cancelled while handling extension request".to_owned(),
                                None,
                            )
                            .await
                    }
                };
                if let Err(err) = send_res {
                    debug!(
                        method = %req.method,
                        error = %err,
                        "failed sending ACP extension response"
                    );
                }
                return;
            }

            if let Err(err) = connection
                .respond_error(
                    req.id,
                    JSONRPC_METHOD_NOT_FOUND,
                    format!("ACP client method not supported: {}", req.method),
                    None,
                )
                .await
            {
                debug!(
                    method = %req.method,
                    error = %err,
                    "failed sending ACP method-not-found error response"
                );
            }
            return;
        }

        let agent_request_id = req.id.to_string();
        let (outcome, mode_switch_permit) = tokio::select! {
            biased;
            () = wait_ext_cancel(&mut ext_cancel_rx) => (cancelled_outcome(), None),
            res = handle_permission_request_with_registered_mcp(
                agent_request_id,
                &req.params,
                &policy,
                &grants,
                &interactions,
                builtin_bridge_server_name.as_deref(),
                builtin_delegation_server_name.as_deref(),
            ) => res,
        };
        if let Some(permit) = mode_switch_permit {
            approved_mode_switches
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push_back(permit);
        }

        if let Err(err) = connection.respond_result(req.id, outcome).await {
            debug!(
                error = %err,
                "failed sending ACP session/request_permission response"
            );
        }
    })
}

async fn wait_ext_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn abort_tasks(tasks: &mut Vec<JoinHandle<()>>) {
    for handle in tasks.drain(..) {
        handle.abort();
    }
}

async fn request_with_auth_retry(
    connection: &AcpConnection,
    method: &str,
    params: Value,
    auth_methods: &[AcpAuthMethod],
    preferred_auth_method_id: Option<&str>,
    native_session_id: Option<String>,
    deadline: Instant,
) -> Result<Value, AgentError> {
    match connection
        .request(
            method,
            params.clone(),
            Some(remaining_timeout(deadline, method)?),
        )
        .await
    {
        Ok(val) => Ok(val),
        Err(ConnectionError::Rpc(rpc_err)) if rpc_err.code == ACP_AUTH_REQUIRED => {
            let auth_method_id = select_auth_method_id(auth_methods, preferred_auth_method_id)
                .ok_or_else(|| AgentError::AuthRequired {
                    message: format!(
                        "ACP `{method}` required authentication (-32000) but no authMethods were advertised: {}",
                        rpc_err.message
                    ),
                })?;
            perform_authenticate(connection, auth_method_id, deadline).await?;
            connection
                .request(method, params, Some(remaining_timeout(deadline, method)?))
                .await
                .map_err(|err| err.into_agent_error(native_session_id))
        }
        Err(err) => Err(err.into_agent_error(native_session_id)),
    }
}

async fn perform_authenticate(
    connection: &AcpConnection,
    method_id: &str,
    deadline: Instant,
) -> Result<(), AgentError> {
    connection
        .request(
            "authenticate",
            json!({ "methodId": method_id }),
            Some(remaining_timeout(deadline, "authenticate")?),
        )
        .await
        .map(|_| ())
        .map_err(|err| match err {
            ConnectionError::Timeout { method, timeout } => AgentError::Timeout {
                message: format!(
                    "ACP request `{method}` timed out after {}ms",
                    timeout.as_millis()
                ),
            },
            other => AgentError::AuthRequired {
                message: format!("ACP authenticate(methodId={method_id}) failed: {other}"),
            },
        })
}

fn select_auth_method_id<'a>(
    auth_methods: &'a [AcpAuthMethod],
    preferred: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(pref);
    }
    auth_methods.first().map(|m| m.id.as_str())
}

fn remaining_timeout(deadline: Instant, method: &str) -> Result<Duration, AgentError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(AgentError::Timeout {
            message: format!("ACP setup timeout exceeded before `{method}`"),
        });
    }
    Ok(deadline.saturating_duration_since(now))
}

pub(crate) fn is_antigravity_acp_initialize(result: &Value) -> bool {
    let name_matches = result
        .get("agentInfo")
        .and_then(|i| i.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|n| n.to_ascii_lowercase().contains("antigravity"));
    let meta_matches = result
        .get("agentCapabilities")
        .and_then(|c| c.get("_meta"))
        .and_then(|m| m.get("antigravity"))
        .is_some_and(|v| !v.is_null());
    name_matches || meta_matches
}

pub(crate) fn parse_initialize_result(result: &Value) -> AcpInitializeInfo {
    let protocol_version = result
        .get("protocolVersion")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(ACP_PROTOCOL_VERSION);

    let caps_val = result.get("agentCapabilities").unwrap_or(&Value::Null);
    let session_caps = caps_val
        .get("sessionCapabilities")
        .or_else(|| caps_val.get("session_capabilities"))
        .unwrap_or(&Value::Null);
    let mcp_caps = caps_val
        .get("mcpCapabilities")
        .or_else(|| caps_val.get("mcp_capabilities"))
        .unwrap_or(&Value::Null);
    let prompt_caps = caps_val
        .get("promptCapabilities")
        .or_else(|| caps_val.get("prompt_capabilities"))
        .unwrap_or(&Value::Null);
    // Antigravity ACP Server (`agy acp 1.5.x`) supports both HTTP and SSE MCP servers in
    // `session/new` (sending full MCP `2025-11-25` `initialize` requests), but omits
    // `mcpCapabilities` from its ACP `initialize` payload. Default missing flags to `true` for
    // Antigravity while still honoring explicit `false` if ever advertised.
    let default_remote_mcp = is_antigravity_acp_initialize(result);

    let capabilities = AcpAgentCapabilities {
        load_session: caps_val
            .get("loadSession")
            .or_else(|| caps_val.get("load_session"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        resume_session: has_capability_flag(session_caps.get("resume"))
            || caps_val
                .get("resumeSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        fork_session: has_capability_flag(session_caps.get("fork"))
            || caps_val
                .get("forkSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        close_session: has_capability_flag(session_caps.get("close"))
            || caps_val
                .get("closeSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        delete_session: has_capability_flag(session_caps.get("delete"))
            || caps_val
                .get("deleteSession")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        mcp_http: mcp_caps
            .get("http")
            .and_then(Value::as_bool)
            .unwrap_or(default_remote_mcp),
        mcp_sse: mcp_caps
            .get("sse")
            .and_then(Value::as_bool)
            .unwrap_or(default_remote_mcp),
        prompt_image: prompt_caps
            .get("image")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };

    let mut auth_methods = Vec::new();
    if let Some(items) = result.get("authMethods").and_then(Value::as_array) {
        for item in items {
            let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id)
                .to_owned();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            auth_methods.push(AcpAuthMethod {
                id: id.to_owned(),
                name,
                description,
            });
        }
    }

    let agent_info = result.get("agentInfo").unwrap_or(&Value::Null);
    let agent_name = agent_info
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    let agent_version = agent_info
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    AcpInitializeInfo {
        protocol_version,
        capabilities,
        auth_methods,
        agent_name,
        agent_version,
    }
}

fn has_capability_flag(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

fn normalize_effort_value(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        .map(ToOwned::to_owned)
}

/// Normalizes a legacy level-suffixed `model_id` (e.g. `gemini-4-neon-high`) onto the canonical
/// model family (`gemini-4-neon`) + `effort` (`Some("high")`) when `config_options[model]` lists
/// the family rather than the leveled ID (Orca `antigravityListedFamilySelection`).
fn normalize_policy_model_and_effort(
    raw_model_id: Option<&str>,
    raw_effort: Option<String>,
    config_options: &[AcpConfigOption],
) -> (Option<String>, Option<String>) {
    let model_id = raw_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    if let Some(ref mid) = model_id
        && let Some(model_opt) = find_model_config_option(config_options)
        && !model_opt
            .options
            .iter()
            .any(|c| c.value.eq_ignore_ascii_case(mid))
        && let Some((family, _sep, level)) = parse_antigravity_level_model_id(mid)
        && let Some(found_family) = model_opt
            .options
            .iter()
            .find(|c| c.value.eq_ignore_ascii_case(&family))
    {
        return (Some(found_family.value.clone()), raw_effort.or(Some(level)));
    }

    (model_id, raw_effort)
}

/// Finds a concrete flat variant model ID (`<model>:<effort>` or `<model>-<effort>`, case-insensitive)
/// in `available_models` or `config_options[model]` for servers that do not expose a `thought_level`
/// configOption.
fn find_flat_variant_model_id(
    base_model_id: &str,
    effort: &str,
    config_options: &[AcpConfigOption],
    available_models: &[AcpAvailableModel],
) -> Option<String> {
    let candidates = [
        format!("{base_model_id}:{effort}"),
        format!("{base_model_id}-{effort}"),
    ];
    for cand in &candidates {
        if let Some(found) = available_models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(cand))
        {
            return Some(found.id.clone());
        }
    }
    if let Some(model_opt) = find_model_config_option(config_options) {
        for cand in &candidates {
            if let Some(found) = model_opt
                .options
                .iter()
                .find(|c| c.value.eq_ignore_ascii_case(cand))
            {
                return Some(found.value.clone());
            }
        }
    }
    None
}

fn find_config_option_id(options: &[AcpConfigOption], category: &str) -> Option<String> {
    options
        .iter()
        .find(|opt| {
            opt.category
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(category))
                || opt.id.eq_ignore_ascii_case(category)
        })
        .map(|opt| opt.id.clone())
}

fn resolve_target_mode_id(
    policy: &ExecutionPolicySnapshot,
    config_options: &[AcpConfigOption],
    available_modes: &[AcpModeDescriptor],
) -> (String, String) {
    let mode_opt = config_options.iter().find(|opt| {
        opt.category
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("mode"))
            || opt.id.eq_ignore_ascii_case("mode")
    });
    let config_id = mode_opt
        .map(|o| o.id.clone())
        .unwrap_or_else(|| "mode".to_owned());

    let preferred_candidates: &[&str] = if policy.plan_mode {
        &["plan", "architect", "plan_mode", "plan-mode"]
    } else if policy.enforce_host_approval_hooks {
        &["default", "manual", "ask", "code"]
    } else {
        match policy.permission_mode {
            PermissionMode::ApprovalRequired => &["default", "manual", "ask", "code"],
            PermissionMode::AutoAcceptEdits => {
                &["acceptEdits", "accept_edits", "auto-accept-edits", "edit"]
            }
            PermissionMode::Auto => &["auto", "code", "default"],
            PermissionMode::FullAccess => &[
                "bypassPermissions",
                "bypass_permissions",
                "full-access",
                "yolo",
                "auto",
            ],
        }
    };

    if let Some(opt) = mode_opt {
        for cand in preferred_candidates {
            if let Some(found) = opt
                .options
                .iter()
                .find(|choice| choice.value.eq_ignore_ascii_case(cand))
            {
                return (config_id, found.value.clone());
            }
        }
    }

    if !available_modes.is_empty() {
        for cand in preferred_candidates {
            if let Some(found) = available_modes
                .iter()
                .find(|m| m.id.eq_ignore_ascii_case(cand))
            {
                return (config_id, found.id.clone());
            }
        }
    }

    let canonical = if policy.plan_mode {
        "plan"
    } else if policy.enforce_host_approval_hooks {
        "default"
    } else {
        match policy.permission_mode {
            PermissionMode::ApprovalRequired => "default",
            PermissionMode::AutoAcceptEdits => "acceptEdits",
            PermissionMode::Auto => "auto",
            PermissionMode::FullAccess => "bypassPermissions",
        }
    };
    (config_id, canonical.to_owned())
}

/// Returns `true` when `launch` targets OpenCode (`opencode acp` / `opencode2 acp`).
fn is_opencode_acp_launch(launch: &ResolvedAcpLaunch) -> bool {
    let preset_matches = launch.preset_id.as_deref().is_some_and(|p| {
        let lower = p.trim().to_ascii_lowercase();
        lower == "opencode"
            || lower == "opencode2"
            || lower.starts_with("opencode-")
            || lower.starts_with("opencode2-")
    });
    if preset_matches {
        return true;
    }
    launch
        .program
        .file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| {
            let lower = stem.trim().to_ascii_lowercase();
            lower == "opencode" || lower == "opencode2"
        })
}

/// Prepares the subprocess environment for an ACP session.
///
/// OpenCode's ACP server (`opencode acp`) exposes only `build` and `plan` session modes and
/// executes tools locally without invoking `session/request_permission` unless its config
/// permission rules resolve to `"ask"`. Setting `OPENCODE_CONFIG_CONTENT` with
/// `{"permission": {"*": "ask"}}` (merged non-destructively into any existing JSON object)
/// ensures every tool call routes through Pigcode Host's `session/request_permission` gate
/// (`RunApprovalPolicy` / `BotRunApprovalPolicy` / `PermissionMode`), where safe or
/// `FullAccess` calls are still auto-approved immediately in-process while `excluded_folders`,
/// `Workspace` boundaries, `Ask` interactive approvals, and audit logging are strictly enforced.
fn prepare_acp_spawn_env(launch: &ResolvedAcpLaunch) -> BTreeMap<String, String> {
    let mut env = launch.env.clone();
    if is_opencode_acp_launch(launch) {
        let inherited = env
            .get("OPENCODE_CONFIG_CONTENT")
            .cloned()
            .or_else(|| std::env::var("OPENCODE_CONFIG_CONTENT").ok());
        let mut root = inherited
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        root.insert("permission".to_owned(), json!({ "*": "ask" }));
        if let Ok(serialized) = serde_json::to_string(&Value::Object(root)) {
            env.insert("OPENCODE_CONFIG_CONTENT".to_owned(), serialized);
        }
    }
    env
}

#[cfg(test)]
mod opencode_spawn_env_tests {
    use super::*;
    use crate::agents::acp::catalog::ResolvedAcpLaunch;

    fn mock_launch(preset: Option<&str>, program: &str) -> ResolvedAcpLaunch {
        ResolvedAcpLaunch {
            preset_id: preset.map(ToOwned::to_owned),
            display_name: "Test".to_owned(),
            program: PathBuf::from(program),
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            effective_path: None,
            auth_method_id: None,
            live_only_override: None,
            mcp_stdio_fallback: None,
            static_models: Vec::new(),
            static_commands: Vec::new(),
            extra_mcp_servers: Vec::new(),
        }
    }

    #[test]
    fn opencode_acp_injects_ask_permission_and_preserves_existing_config_keys() {
        let mut oc = mock_launch(Some("opencode-acp"), "/usr/local/bin/opencode");
        oc.env.insert(
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            r#"{"compaction":{"auto":true},"permission":{"bash":"allow"}}"#.to_owned(),
        );
        let env = prepare_acp_spawn_env(&oc);
        let cfg: Value = serde_json::from_str(
            env.get("OPENCODE_CONFIG_CONTENT")
                .expect("OPENCODE_CONFIG_CONTENT must be injected"),
        )
        .expect("valid JSON");
        assert_eq!(cfg.pointer("/compaction/auto"), Some(&json!(true)));
        assert_eq!(cfg.pointer("/permission/*"), Some(&json!("ask")));
        assert!(cfg.pointer("/permission/bash").is_none());

        let agy = mock_launch(Some("antigravity-acp"), "/usr/local/bin/agy");
        let agy_env = prepare_acp_spawn_env(&agy);
        assert!(!agy_env.contains_key("OPENCODE_CONFIG_CONTENT"));
    }
}

#[cfg(test)]
mod initialize_capability_tests {
    use super::parse_initialize_result;
    use serde_json::json;

    #[test]
    fn antigravity_omitted_mcp_capabilities_defaults_to_http_and_sse_while_honoring_explicit_false()
    {
        let agy_omitted = parse_initialize_result(&json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.24" },
            "agentCapabilities": {
                "loadSession": true,
                "_meta": { "antigravity": { "tier": true } }
            }
        }));
        assert!(agy_omitted.capabilities.mcp_http);
        assert!(agy_omitted.capabilities.mcp_sse);

        let agy_explicit_false = parse_initialize_result(&json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Antigravity ACP Server", "version": "1.5.24" },
            "agentCapabilities": {
                "mcpCapabilities": { "http": false, "sse": true }
            }
        }));
        assert!(!agy_explicit_false.capabilities.mcp_http);
        assert!(agy_explicit_false.capabilities.mcp_sse);

        let generic_omitted = parse_initialize_result(&json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Generic ACP", "version": "1.0.0" },
            "agentCapabilities": { "loadSession": true }
        }));
        assert!(!generic_omitted.capabilities.mcp_http);
        assert!(!generic_omitted.capabilities.mcp_sse);
    }

    #[tokio::test]
    async fn round7_dispatch_turn_notification_updates_active_policy_on_policy_mode_changed() {
        use super::{
            AcpExtensionContext, AcpExtensionRegistry, AcpExtensionSessionMeta, AcpMetadataCache,
            ExecutionPolicySnapshot, InboundNotification, SessionRouter, TurnNormalizer,
            dispatch_turn_notification,
        };
        use crate::agents::{AgentError, AgentEvent, BoxFuture, RunEventSink};
        use pigcode_protocol::PermissionMode;
        use std::collections::VecDeque;
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};

        struct RecordingSink(Mutex<Vec<AgentEvent>>);
        impl RunEventSink for RecordingSink {
            fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
                self.0.lock().unwrap().push(event);
                Box::pin(async { Ok(()) })
            }
        }

        let mut normalizer = TurnNormalizer::new();
        let mut active_policy = ExecutionPolicySnapshot {
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: true,
        };
        let approved_switches = Mutex::new(VecDeque::new());
        let rec_sink = Arc::new(RecordingSink(Mutex::new(Vec::new())));
        let sink: Arc<dyn RunEventSink> = rec_sink.clone();
        let ext_reg = Arc::new(AcpExtensionRegistry::new());
        let meta = AcpExtensionSessionMeta {
            agent_id: "acp_r7".into(),
            session_id: "sess_r7".into(),
            native_session_id: "native_r7".into(),
            continuation_key: "cont_r7".into(),
            cwd: PathBuf::from("/tmp"),
            thread_id: None,
            run_id: None,
            agent_name: None,
            agent_version: None,
        };
        let router = Arc::new(SessionRouter::new(
            "cont_r7".into(),
            "fp_r7".into(),
            AcpMetadataCache::default(),
            Arc::clone(&ext_reg),
            meta,
        ));
        let ext_ctx = AcpExtensionContext::new(router.snapshot_meta());

        // 1. Tightening (entering Plan Mode) is allowed even without prior switch_mode approval.
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r7",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "plan"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert!(
            active_policy.plan_mode,
            "ACP current_mode_update -> plan must enable active_policy.plan_mode mid-turn"
        );
        assert_eq!(
            active_policy.permission_mode,
            PermissionMode::ApprovalRequired
        );

        // 2. R8-P1-5: Unsolicited current_mode_update trying to exit Plan Mode & escalate to
        //    bypassPermissions MUST be blocked when no switch_mode approval occurred!
        let events_before = rec_sink.0.lock().unwrap().len();
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r7",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "bypassPermissions"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert!(
            active_policy.plan_mode,
            "unsolicited current_mode_update must NOT exit active_policy.plan_mode"
        );
        assert_eq!(
            active_policy.permission_mode,
            PermissionMode::ApprovalRequired,
            "unsolicited current_mode_update must NOT escalate permission_mode"
        );
        assert_eq!(
            rec_sink.0.lock().unwrap().len(),
            events_before,
            "blocked unsolicited PolicyModeChanged escalation must NOT be emitted to sink"
        );

        // 3. Once user approves a `switch_mode` permission request, the transition succeeds.
        approved_switches.lock().unwrap().push_back(
            crate::agents::acp::permissions::ApprovedModeSwitchPermit {
                max_permission_mode: Some(PermissionMode::FullAccess),
                allow_exit_plan: true,
            },
        );
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r7",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "bypassPermissions"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert!(
            !active_policy.plan_mode,
            "user-approved switch_mode -> bypassPermissions must disable active_policy.plan_mode"
        );
        assert_eq!(
            active_policy.permission_mode,
            PermissionMode::FullAccess,
            "user-approved switch_mode -> bypassPermissions must update active_policy.permission_mode"
        );
        assert!(approved_switches.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn round9_acp_tightening_switch_mode_does_not_bank_escalation_permit() {
        use super::{
            AcpExtensionContext, AcpExtensionRegistry, AcpExtensionSessionMeta, AcpMetadataCache,
            ExecutionPolicySnapshot, InboundNotification, SessionRouter, TurnNormalizer,
            dispatch_turn_notification,
        };
        use crate::agents::acp::permissions::{
            AcpSessionGrants, ApprovedModeSwitchPermit, handle_permission_request_with_meta,
        };
        use crate::agents::adapter::{
            AgentError, AgentEvent, ApprovalRequest, ApprovalResolution, BoxFuture,
            QuestionRequest, QuestionResolution, RunEventSink,
        };
        use pigcode_protocol::{ApprovalDecision, PermissionMode};
        use std::collections::VecDeque;
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};

        struct AllowOnceInteractions;
        impl crate::agents::adapter::AgentInteractionHandler for AllowOnceInteractions {
            fn request_approval<'a>(
                &'a self,
                _request: ApprovalRequest,
            ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
                Box::pin(async {
                    Ok(ApprovalResolution {
                        decision: ApprovalDecision::AllowOnce,
                        reason: None,
                        updated_permissions: None,
                        updated_input: None,
                        auto_approved: false,
                    })
                })
            }

            fn request_question<'a>(
                &'a self,
                _request: QuestionRequest,
            ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
                Box::pin(async { Ok(QuestionResolution::cancelled("unused")) })
            }
        }

        let grants = Arc::new(Mutex::new(AcpSessionGrants::default()));
        let interactions: Arc<dyn crate::agents::adapter::AgentInteractionHandler> =
            Arc::new(AllowOnceInteractions);
        let policy_before = ExecutionPolicySnapshot {
            permission_mode: PermissionMode::ApprovalRequired,
            plan_mode: false,
            model_id: None,
            effort: None,
            enforce_host_approval_hooks: true,
        };

        // 1. Approving `switch_mode` targeting `plan` (tightening) must NOT mint an escalation permit.
        let (_resp_plan, permit_plan) = handle_permission_request_with_meta(
            "req_r9_plan".into(),
            &json!({
                "toolCall": {
                    "kind": "switch_mode",
                    "title": "Switch to plan mode",
                    "rawInput": { "mode": "plan" }
                },
                "options": [
                    { "optionId": "allow_once", "kind": "allow_once", "name": "Allow once" }
                ]
            }),
            &policy_before,
            &grants,
            &interactions,
            None,
        )
        .await;
        assert!(
            permit_plan.is_none(),
            "R9-P1-6: tightening switch_mode -> plan must NOT mint widening/exit permit"
        );

        // 1b. R10-P2-2: Approving `switch_mode` when no `allow_once` option exists returns
        //     `cancelled_outcome()` and MUST NOT mint a permit!
        let (resp_cancelled, permit_cancelled) = handle_permission_request_with_meta(
            "req_r10_no_allow_once".into(),
            &json!({
                "toolCall": {
                    "kind": "switch_mode",
                    "title": "Switch to bypassPermissions",
                    "rawInput": { "mode": "bypassPermissions" }
                },
                "options": [
                    { "optionId": "allow_always", "kind": "allow_always", "name": "Always allow" }
                ]
            }),
            &policy_before,
            &grants,
            &interactions,
            None,
        )
        .await;
        assert_eq!(
            resp_cancelled
                .pointer("/outcome/outcome")
                .and_then(|v| v.as_str()),
            Some("cancelled")
        );
        assert!(
            permit_cancelled.is_none(),
            "R10-P2-2: cancelled_outcome() must NOT mint a mode-switch permit"
        );

        // 1c. R10-P2-2: `mode: "exit_plan_mode"` MUST NOT be misclassified as tightening-only.
        let mut plan_policy = policy_before.clone();
        plan_policy.plan_mode = true;
        let (_resp_exit_plan, permit_exit_plan) = handle_permission_request_with_meta(
            "req_r10_exit_plan".into(),
            &json!({
                "toolCall": {
                    "kind": "switch_mode",
                    "title": "Exit plan mode",
                    "rawInput": { "mode": "exit_plan_mode" }
                },
                "options": [
                    { "optionId": "allow_once", "kind": "allow_once", "name": "Allow once" }
                ]
            }),
            &plan_policy,
            &grants,
            &interactions,
            None,
        )
        .await;
        assert!(
            permit_exit_plan.is_some_and(|p| p.allow_exit_plan),
            "R10-P2-2: exit_plan_mode must mint a Plan-Mode exit permit"
        );

        // 1d. R10-P2-2: Approving `switch_mode` targeting `acceptEdits` caps permit at
        //     `AutoAcceptEdits` and MUST NOT authorize jumping to `FullAccess` (`bypassPermissions`).
        let (_resp_accept_edits, permit_accept_edits) = handle_permission_request_with_meta(
            "req_r10_accept_edits".into(),
            &json!({
                "toolCall": {
                    "kind": "switch_mode",
                    "title": "Switch to acceptEdits",
                    "rawInput": { "mode": "acceptEdits" }
                },
                "options": [
                    { "optionId": "allow_once", "kind": "allow_once", "name": "Allow once" }
                ]
            }),
            &policy_before,
            &grants,
            &interactions,
            None,
        )
        .await;
        assert_eq!(
            permit_accept_edits,
            Some(ApprovedModeSwitchPermit {
                max_permission_mode: Some(PermissionMode::AutoAcceptEdits),
                allow_exit_plan: true,
            })
        );

        // 2. Even if an opaque `switch_mode` without rawInput mode minted 1 permit, the tightening
        //    `current_mode_update -> plan` MUST consume that permit immediately so a later
        //    unsolicited `current_mode_update -> bypassPermissions` cannot spend it!
        let approved_switches = Mutex::new(VecDeque::from([ApprovedModeSwitchPermit {
            max_permission_mode: None,
            allow_exit_plan: true,
        }]));
        let mut active_policy = policy_before;
        let mut normalizer = TurnNormalizer::new();
        struct NoopSink;
        impl RunEventSink for NoopSink {
            fn emit<'a>(&'a self, _event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
                Box::pin(async { Ok(()) })
            }
        }
        let sink: Arc<dyn RunEventSink> = Arc::new(NoopSink);
        let ext_reg = Arc::new(AcpExtensionRegistry::new());
        let meta = AcpExtensionSessionMeta {
            agent_id: "acp_r9".into(),
            session_id: "sess_r9".into(),
            native_session_id: "native_r9".into(),
            continuation_key: "cont_r9".into(),
            cwd: PathBuf::from("/tmp"),
            thread_id: None,
            run_id: None,
            agent_name: None,
            agent_version: None,
        };
        let router = Arc::new(SessionRouter::new(
            "cont_r9".into(),
            "fp_r9".into(),
            AcpMetadataCache::default(),
            Arc::clone(&ext_reg),
            meta,
        ));
        let ext_ctx = AcpExtensionContext::new(router.snapshot_meta());

        // Enter plan mode -> consumes the banked permit!
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r9",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "plan"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert!(active_policy.plan_mode);
        assert!(
            approved_switches.lock().unwrap().is_empty(),
            "R9-P1-6: entering plan mode must consume any pending mode-switch permit"
        );

        // Subsequent unsolicited exit to `bypassPermissions` MUST be blocked!
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r9",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "bypassPermissions"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert!(
            active_policy.plan_mode,
            "R9-P1-6: unsolicited exit from plan mode must remain blocked after tightening switch"
        );
        assert_eq!(
            active_policy.permission_mode,
            PermissionMode::ApprovalRequired
        );

        // R10-P2-2: Spending an `AutoAcceptEdits` permit on `bypassPermissions` MUST NOT escalate
        // `permission_mode` to `FullAccess`!
        approved_switches
            .lock()
            .unwrap()
            .push_back(permit_accept_edits.unwrap());
        dispatch_turn_notification(
            &InboundNotification {
                method: "session/update".into(),
                params: json!({
                    "sessionId": "native_r9",
                    "update": {
                        "sessionUpdate": "current_mode_update",
                        "currentModeId": "bypassPermissions"
                    }
                }),
            },
            &mut normalizer,
            &mut active_policy,
            &approved_switches,
            &sink,
            &router,
            &ext_reg,
            &ext_ctx,
        )
        .await;
        assert_eq!(
            active_policy.permission_mode,
            PermissionMode::ApprovalRequired,
            "R10-P2-2: AutoAcceptEdits permit must NOT authorize escalating to FullAccess"
        );
    }
}
