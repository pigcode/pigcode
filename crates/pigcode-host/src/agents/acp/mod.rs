//! Generic ACP (Agent Client Protocol) Agent adapter layer (`AcpAdapter`):
//! - Self-contained JSON-RPC 2.0 NDJSON stdio engine (`connection.rs`, 16 MiB hard byte cap, 90s
//!   setup timeout, concurrent bidirectional dispatch, structured `stderr` logging, `process_tree`)
//! - Full session lifecycle (`session.rs`: `initialize`, `authenticate` on `-32000`,
//!   `session/{new,resume,load,fork}`, `liveOnly` in-memory reuse, `-32002` session loss detection,
//!   `session/set_config_option` with graceful degradation to `session/set_mode`/`session/set_model`,
//!   `session/prompt`, `session/cancel` with 5s fallback process-tree kill, `session/close` with 3s
//!   timeout)
//! - Complete `session/update` normalization (`turn.rs`: streaming merge, tool lifecycles,
//!   reasoning, plans, slash commands, mode updates, graceful ignore of unknown update variants)
//! - Permissions & MCP integration (`permissions.rs`: `interaction_` -> single-select question
//!   card via `ApprovalBridge`, `full-access`/`auto-accept-edits`/session grants auto-approval,
//!   strict `planMode`/`switch_mode` never-auto-approve guard, HTTP/stdio MCP bridge injection)
//! - Built-in presets, custom command config parsing, and availability probing (`catalog.rs`)
//!
//! See RFC 02 §5.3.

mod builtin;
pub mod catalog;
pub mod connection;
pub mod extensions;
pub mod model_discovery;
pub mod permissions;
pub mod probe;
pub mod session;
pub mod turn;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use pigcode_protocol::{AgentModelOption, RunId};
use tokio::time::Instant;

use crate::agents::adapter::{
    AdapterSessionHandle, AgentAdapter, AgentCompactionSupport, AgentDetection, AgentError,
    AgentFeatures, AgentLaunchConfig, AgentSlashCommand, BoxFuture, CompactTurnRequest,
    CreateSessionRequest, RunEventSink, SendTurnRequest, TurnOutcome,
};

pub use catalog::{
    AcpAgentPreset, AcpCustomConfig, AcpStdioMcpServerConfig, DEFAULT_VERSION_PROBE_TIMEOUT,
    ResolvedAcpLaunch, builtin_acp_presets, detect_acp_agent, find_acp_preset, resolve_acp_launch,
};
pub use connection::{
    ACP_AUTH_REQUIRED, ACP_RESOURCE_NOT_FOUND, AcpConnection, AcpSpawnConfig, ConnectionError,
    DEFAULT_MAX_MESSAGE_BYTES, DEFAULT_SETUP_TIMEOUT, InboundEvent, InboundNotification,
    InboundRequest, JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND, JsonRpcError, JsonRpcId,
};
pub use extensions::{
    AcpExtensionContext, AcpExtensionError, AcpExtensionHandler, AcpExtensionNotificationOutcome,
    AcpExtensionRegistry, AcpExtensionRequestOutcome, AcpExtensionSessionMeta, ThreadEventEmitter,
};
pub use model_discovery::{
    ACP_SESSION_DISCOVERY_INIT_TIMEOUT, ACP_SESSION_DISCOVERY_TOTAL_TIMEOUT,
    AGY_CLI_MODELS_TIMEOUT, CliModelFastPath, OPENCODE_CLI_MODELS_TIMEOUT, classify_cli_fast_path,
    compute_launch_model_fingerprint, discover_acp_models, discover_models_via_acp_session,
    parse_agy_models_output, parse_opencode_models_output,
};
pub use permissions::{
    ACP_INTERACTION_PREFIX, AcpMcpBuildOutcome, AcpPermissionOption, AcpPermissionRequest,
    AcpPermissionToolCall, AcpSessionGrants, build_acp_mcp_servers,
    build_acp_mcp_servers_with_diagnostics, cancelled_outcome, handle_permission_request,
    is_interaction_question, is_mode_switch_tool_call, parse_permission_request, selected_outcome,
};
pub use probe::{
    AcpProbeCommand, DEFAULT_ACP_PROBE_TIMEOUT, MAX_PROBE_STDERR_BYTES, probe_acp_command,
    probe_acp_launch,
};
pub use session::{
    ACP_PROTOCOL_VERSION, AcpAgentCapabilities, AcpAuthMethod, AcpInitializeInfo, AcpMetadataCache,
    AcpSession, AcpTimeouts, DEFAULT_CANCEL_TIMEOUT, DEFAULT_CLOSE_TIMEOUT,
    MODEL_CACHE_NEGATIVE_TTL, MODEL_CACHE_POSITIVE_TTL, build_acp_prompt_blocks,
};
pub use turn::{
    AcpAvailableModel, AcpConfigOption, AcpConfigOptionChoice, AcpModeDescriptor,
    CANONICAL_EFFORT_LEVELS, NormalizedUpdate, TurnNormalizer, collapse_antigravity_models,
    effort_display_label, extract_efforts_from_thought_level_option,
    extract_models_from_config_options, extract_models_from_session_result,
    find_model_config_option, find_thought_level_config_option, parse_antigravity_level_model_id,
    parse_available_models,
};

/// Canonical adapter identifier registered in [`crate::agents::AgentRegistry`].
pub const ACP_ADAPTER_ID: &str = "acp";

/// Default human-readable display name for [`AcpAdapter`].
pub const ACP_ADAPTER_DISPLAY_NAME: &str = "ACP Agent";

/// Configuration for [`AcpAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpAdapterConfig {
    pub id: String,
    pub display_name: String,
    pub timeouts: AcpTimeouts,
}

impl Default for AcpAdapterConfig {
    fn default() -> Self {
        Self {
            id: ACP_ADAPTER_ID.to_owned(),
            display_name: ACP_ADAPTER_DISPLAY_NAME.to_owned(),
            timeouts: AcpTimeouts::default(),
        }
    }
}

/// Generic Agent Client Protocol (ACP) adapter implementing [`AgentAdapter`] (RFC 02 §5.3).
#[derive(Clone)]
pub struct AcpAdapter {
    config: AcpAdapterConfig,
    sessions: Arc<Mutex<HashMap<String, Arc<AcpSession>>>>,
    metadata_cache: AcpMetadataCache,
    fx: Arc<super::model_cache::ModelCache<builtin::FxSnapshot>>,
    extension_registry: Arc<AcpExtensionRegistry>,
}

impl fmt::Debug for AcpAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpAdapter")
            .field("id", &self.config.id)
            .field("display_name", &self.config.display_name)
            .field("live_sessions", &self.live_session_count())
            .finish()
    }
}

impl Default for AcpAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl AcpAdapter {
    /// Creates a new [`AcpAdapter`] with canonical RFC 02 §5.3 defaults (`16 MiB` message cap,
    /// `90s` setup timeout, `5s` cancel fallback kill, `3s` close timeout).
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(AcpAdapterConfig::default())
    }

    /// Creates a new [`AcpAdapter`] with explicit [`AcpAdapterConfig`].
    #[must_use]
    pub fn with_config(config: AcpAdapterConfig) -> Self {
        Self {
            config,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            metadata_cache: AcpMetadataCache::new(),
            fx: Arc::default(),
            extension_registry: Arc::new(AcpExtensionRegistry::new()),
        }
    }

    /// Replaces the [`AcpExtensionRegistry`] attached to sessions spawned by this adapter.
    #[must_use]
    pub fn with_extension_registry(mut self, registry: Arc<AcpExtensionRegistry>) -> Self {
        self.extension_registry = registry;
        self
    }

    /// Returns the shared [`AcpExtensionRegistry`] used by sessions spawned by this adapter.
    #[must_use]
    pub fn extension_registry(&self) -> &Arc<AcpExtensionRegistry> {
        &self.extension_registry
    }

    /// Returns the active timeout and message-size limits configured for this adapter.
    #[must_use]
    pub fn timeouts(&self) -> &AcpTimeouts {
        &self.config.timeouts
    }

    /// Returns the shared [`AcpMetadataCache`] used for live model & command caching.
    #[must_use]
    pub fn metadata_cache(&self) -> &AcpMetadataCache {
        &self.metadata_cache
    }

    /// Returns the number of currently tracked live ACP sessions.
    #[must_use]
    pub fn live_session_count(&self) -> usize {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    /// Returns the OS PID of a live ACP session, if tracked.
    #[must_use]
    pub fn live_session_pid(&self, session_id: &str) -> Option<u32> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(session_id).and_then(|s| s.pid())
    }

    /// Gracefully closes and disposes every currently resident ACP session.
    pub async fn dispose_all(&self) {
        let drained: Vec<Arc<AcpSession>> = {
            let mut guard = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.drain().map(|(_, s)| s).collect()
        };
        for session in drained {
            session.close().await;
        }
    }

    fn find_reusable_live_session(
        &self,
        native_session_id: &str,
        continuation_key: &str,
        cwd: &std::path::Path,
    ) -> Option<Arc<AcpSession>> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, session| session.is_alive());
        guard
            .values()
            .find(|session| {
                session.native_session_id == native_session_id
                    && session.continuation_key == continuation_key
                    && session.cwd == cwd
                    && session.is_alive()
            })
            .cloned()
    }

    fn get_session(&self, session_id: &str) -> Option<Arc<AcpSession>> {
        let guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(session_id).cloned()
    }

    fn insert_session(&self, session: Arc<AcpSession>) {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(session.session_id.clone(), session);
    }

    fn remove_session(&self, session_id: &str) -> Option<Arc<AcpSession>> {
        let mut guard = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(session_id)
    }
}

impl AgentAdapter for AcpAdapter {
    fn id(&self) -> &str {
        &self.config.id
    }

    fn display_name(&self) -> &str {
        &self.config.display_name
    }

    fn features(&self) -> AgentFeatures {
        AgentFeatures {
            streaming_text: true,
            reasoning: true,
            tool_calls: true,
            subagents: false,
            plan_mode: true,
            tool_approvals: true,
            session_grants: true,
            interactive_questions: true,
            graceful_interrupt: true,
            session_resume: true,
            session_fork: true,
            model_selection: true,
            effort_levels: true,
            mcp_http: true,
        }
    }

    fn handles_images(&self) -> bool {
        true
    }

    fn instance_modes(
        &self,
        config: &AgentLaunchConfig,
        version: Option<&str>,
    ) -> Vec<pigcode_protocol::PermissionMode> {
        use pigcode_protocol::PermissionMode::*;
        match builtin::kind(config) {
            Some("kiro") => vec![ApprovalRequired, FullAccess],
            Some("fx") => {
                let mut modes = vec![ApprovalRequired, Auto];
                if version.is_some_and(|v| {
                    crate::capabilities::compare_semver(v, "0.0.14").is_some_and(|o| !o.is_lt())
                }) {
                    modes.push(FullAccess);
                }
                modes
            }
            _ => self.execution_modes(),
        }
    }

    fn continuation_key(&self, config: &AgentLaunchConfig) -> String {
        if let Some(instance_id) = config
            .instance_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{}:{instance_id}", self.id());
        }
        if let Ok(custom) = AcpCustomConfig::from_extra(&config.extra) {
            if let Some(preset_id) = custom
                .preset_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("{}:{preset_id}", self.id());
            }
            if let Some(command) = custom
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return format!("{}:{command}", self.id());
            }
        }
        if let Some(bin) = config
            .binary_path
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            return format!("{}:{}", self.id(), bin.display());
        }
        self.id().to_owned()
    }

    fn detect<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
        let timeout = self.config.timeouts.version_probe;
        Box::pin(async move {
            Ok(builtin::status(self, config, detect_acp_agent(config, timeout).await).await)
        })
    }

    fn list_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        let key = self.continuation_key(config);
        Box::pin(async move {
            if builtin::kind(config) == Some("fx") {
                return Ok(self.fx_snapshot(config).await?.models);
            }
            let custom = AcpCustomConfig::from_extra(&config.extra)?;
            let Ok(launch) = resolve_acp_launch(config) else {
                return Ok(custom.models);
            };
            let fingerprint =
                compute_launch_model_fingerprint(&launch, config.account_fingerprint.as_deref());

            // 1. Fresh cache hit (5m positive / 60s negative, validated against launch+account fp).
            if let Some(cached) = self.metadata_cache.lookup_fresh_models(&key, &fingerprint) {
                if !cached.is_empty() {
                    return Ok(cached);
                }
                // Fresh negative cache hit: return static custom.models (if any) without re-probing.
                return Ok(custom.models);
            }

            // 2. Explicit static `custom.models` short-circuit when no fresher live cache exists.
            if !custom.models.is_empty() {
                return Ok(custom.models);
            }

            // 3. Live discovery (CLI fast-path for `opencode` / `agy`, or ephemeral ACP session).
            let discovered = if builtin::kind(config).is_some() {
                builtin::models(config).await
            } else {
                discover_acp_models(&launch, config.profile_dir.as_deref()).await
            };
            let ttl = if discovered.is_empty() {
                MODEL_CACHE_NEGATIVE_TTL
            } else {
                MODEL_CACHE_POSITIVE_TTL
            };
            self.metadata_cache
                .store_discovered_models(&key, fingerprint, discovered.clone(), ttl);
            Ok(discovered)
        })
    }

    fn passive_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        if config.extra.get("driverKind").is_none() || builtin::kind(config).is_some() {
            return self.list_models(config);
        }
        // Starting an arbitrary ACP session can execute workspace hooks or MCP
        // servers. Only an explicit probe or a user turn may populate this cache.
        Box::pin(async move {
            let custom = AcpCustomConfig::from_extra(&config.extra)?;
            let Ok(launch) = resolve_acp_launch(config) else {
                return Ok(custom.models);
            };
            let fp =
                compute_launch_model_fingerprint(&launch, config.account_fingerprint.as_deref());
            Ok(self
                .metadata_cache
                .lookup_fresh_models(&self.continuation_key(config), &fp)
                .filter(|models| !models.is_empty())
                .unwrap_or(custom.models))
        })
    }

    fn invalidate_model_cache(&self, config: Option<&AgentLaunchConfig>) {
        self.fx.invalidate(config);
        match config {
            Some(cfg) => {
                let key = self.continuation_key(cfg);
                self.metadata_cache.invalidate_models(&key);
            }
            None => self.metadata_cache.invalidate_all(),
        }
    }

    fn list_commands<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
        let key = self.continuation_key(config);
        Box::pin(async move {
            let cached = self.metadata_cache.commands(&key);
            if !cached.is_empty() {
                return Ok(cached);
            }
            let custom = AcpCustomConfig::from_extra(&config.extra)?;
            Ok(custom.commands)
        })
    }

    fn create_session<'a>(
        &'a self,
        request: CreateSessionRequest,
    ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
        Box::pin(async move {
            let launch = resolve_acp_launch(&request.launch_config)?;
            let continuation_key = self.continuation_key(&request.launch_config);
            let model_config_fingerprint = compute_launch_model_fingerprint(
                &launch,
                request.launch_config.account_fingerprint.as_deref(),
            );

            if self
                .metadata_cache
                .lookup_fresh_models(&continuation_key, &model_config_fingerprint)
                .is_none()
                && !launch.static_models.is_empty()
            {
                self.metadata_cache.update_models_for_fingerprint(
                    &continuation_key,
                    model_config_fingerprint.clone(),
                    launch.static_models.clone(),
                );
            }
            if self.metadata_cache.commands(&continuation_key).is_empty()
                && !launch.static_commands.is_empty()
            {
                self.metadata_cache
                    .update_commands(&continuation_key, launch.static_commands.clone());
            }

            // 1. Live in-memory reuse (`liveOnly` or warm resident session) when resuming without fork.
            //    If the MCP endpoint or `capabilities_fingerprint` changed since the live subprocess
            //    was established, cleanly close it and establish a fresh subprocess with updated MCP!
            if let Some(ref resume_id) = request.resume_native_session_id
                && !request.fork_session
                && let Some(existing) =
                    self.find_reusable_live_session(resume_id, &continuation_key, &request.cwd)
            {
                let capabilities_match = existing.capabilities_fingerprint
                    == request.capabilities_fingerprint
                    && existing.mcp_endpoint == request.mcp_endpoint
                    && existing.matches_launch(
                        &model_config_fingerprint,
                        builtin::kind(&request.launch_config),
                    );
                if !capabilities_match {
                    let _ = self.remove_session(&existing.session_id);
                    existing.close().await;
                    tracing::info!(
                        session_id = %existing.session_id,
                        "restarting live ACP session due to capabilities_fingerprint / MCP change"
                    );
                } else {
                    let deadline = Instant::now() + self.config.timeouts.setup;
                    match existing.apply_policy(&request.policy, Some(deadline)).await {
                        Ok(()) => {
                            return Ok(AdapterSessionHandle {
                                session_id: existing.session_id.clone(),
                                native_session_id: Some(existing.native_session_id.clone()),
                                live_only: existing.live_only,
                            });
                        }
                        Err(err) if !existing.is_alive() => {
                            let _ = self.remove_session(&existing.session_id);
                            existing.force_terminate().await;
                            tracing::debug!(
                                session_id = %existing.session_id,
                                error = %err,
                                "resident ACP session exited during policy refresh; re-establishing"
                            );
                        }
                        Err(err) => return Err(err),
                    }
                }
            }

            // 2. Establish a fresh subprocess and run `initialize` -> `session/{new,resume,load,fork}`.
            let session = AcpSession::establish(session::EstablishSessionParams {
                provider: builtin::kind(&request.launch_config).map(str::to_owned),
                agent_id: self.id(),
                continuation_key,
                model_config_fingerprint,
                cwd: request.cwd,
                resume_native_session_id: request.resume_native_session_id,
                fork_session: request.fork_session,
                policy: request.policy,
                launch,
                profile_dir: request.launch_config.profile_dir,
                mcp_endpoint: request.mcp_endpoint,
                compiled_mcp: request.compiled_mcp,
                capabilities_fingerprint: request.capabilities_fingerprint,
                timeouts: self.config.timeouts.clone(),
                metadata_cache: self.metadata_cache.clone(),
                extension_registry: Arc::clone(&self.extension_registry),
            })
            .await?;

            let handle = AdapterSessionHandle {
                session_id: session.session_id.clone(),
                native_session_id: Some(session.native_session_id.clone()),
                live_only: session.live_only,
            };
            self.insert_session(Arc::new(session));
            Ok(handle)
        })
    }

    fn send<'a>(
        &'a self,
        request: SendTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let session_id = request.session_id.clone();
            let Some(session) = self.get_session(&session_id) else {
                return Err(AgentError::SessionNotFound {
                    native_session_id: request.native_session_id,
                    message: format!("ACP session `{session_id}` not found in live session pool"),
                });
            };

            let outcome = session.send_turn(request, sink).await;
            if !session.is_alive() {
                let _ = self.remove_session(&session_id);
                session.force_terminate().await;
            }
            outcome
        })
    }

    fn compaction_support(&self, config: &AgentLaunchConfig) -> AgentCompactionSupport {
        if let Ok(launch) = resolve_acp_launch(config) {
            let support = resolve_acp_compaction_support(&launch);
            if support.supported {
                return support;
            }
        }
        let key = self.continuation_key(config);
        let advertised = self.metadata_cache.commands(&key).iter().any(|cmd| {
            let name = cmd.name.trim().trim_start_matches('/');
            name.eq_ignore_ascii_case("compact")
        });
        AgentCompactionSupport {
            supported: advertised,
            supports_instructions: false,
        }
    }

    fn compact_turn<'a>(
        &'a self,
        request: CompactTurnRequest,
        sink: Arc<dyn RunEventSink>,
    ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
        Box::pin(async move {
            let session_id = request.session_id.clone();
            let Some(session) = self.get_session(&session_id) else {
                return Err(AgentError::SessionNotFound {
                    native_session_id: request.native_session_id,
                    message: format!("ACP session `{session_id}` not found in live session pool"),
                });
            };
            let supports_instructions =
                !session.compaction_usage_is_stale && request.instructions.is_some();
            let outcome = session
                .compact_turn(request, supports_instructions, sink)
                .await;
            if !session.is_alive() {
                let _ = self.remove_session(&session_id);
                session.force_terminate().await;
            }
            outcome
        })
    }

    fn interrupt<'a>(
        &'a self,
        session_id: &'a str,
        _run_id: &'a RunId,
    ) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            if let Some(session) = self.get_session(session_id) {
                session.interrupt_active_turn().await;
            }
            Ok(())
        })
    }

    fn dispose<'a>(&'a self, session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
        Box::pin(async move {
            if let Some(session) = self.remove_session(session_id) {
                session.close().await;
            }
            Ok(())
        })
    }

    fn is_session_not_found(&self, error: &AgentError) -> bool {
        matches!(
            error,
            AgentError::SessionNotFound { .. }
                | AgentError::Protocol {
                    code: Some(ACP_RESOURCE_NOT_FOUND),
                    ..
                }
        )
    }
}

/// Resolves native `/compact` capability for a known ACP preset or binary stem, aligned with
/// Orca's `ACP_LAUNCH_SPECS` (OpenCode & Antigravity support `/compact` without trailing
/// instructions; `agy` executes text after `/compact` as another prompt turn).
#[must_use]
pub fn resolve_acp_compaction_support(launch: &ResolvedAcpLaunch) -> AgentCompactionSupport {
    let preset = launch
        .preset_id
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let stem = std::path::Path::new(&launch.program)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    let matches_any = |names: &[&str]| {
        names
            .iter()
            .any(|n| preset == *n || preset.starts_with(&format!("{n}-")) || stem == *n)
    };

    if matches_any(&[
        "opencode",
        "opencode2",
        "antigravity",
        "agy",
        "grok",
        "kilo",
        "mimo",
    ]) {
        return AgentCompactionSupport {
            supported: true,
            supports_instructions: false,
        };
    }

    if matches_any(&[
        "kimi",
        "copilot",
        "qwen",
        "qwen-code",
        "omp",
        "hermes",
        "codebuddy",
    ]) {
        return AgentCompactionSupport {
            supported: true,
            supports_instructions: true,
        };
    }

    AgentCompactionSupport::default()
}

#[cfg(test)]
mod compaction_support_tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;

    fn make_launch(preset_id: Option<&str>, program: &str) -> ResolvedAcpLaunch {
        ResolvedAcpLaunch {
            preset_id: preset_id.map(ToOwned::to_owned),
            display_name: "Test".to_owned(),
            program: PathBuf::from(program),
            args: vec!["acp".to_owned()],
            env: BTreeMap::new(),
            env_remove: Vec::new(),
            effective_path: None,
            auth_method_id: None,
            live_only_override: None,
            mcp_stdio_fallback: None,
            extra_mcp_servers: Vec::new(),
            static_models: Vec::new(),
            static_commands: Vec::new(),
        }
    }

    #[test]
    fn resolve_acp_compaction_support_aligns_with_orca_capability_matrix() {
        assert_eq!(
            resolve_acp_compaction_support(&make_launch(Some("opencode-acp"), "opencode")),
            AgentCompactionSupport {
                supported: true,
                supports_instructions: false,
            }
        );
        assert_eq!(
            resolve_acp_compaction_support(&make_launch(Some("antigravity-acp"), "agy")),
            AgentCompactionSupport {
                supported: true,
                supports_instructions: false,
            }
        );
        assert_eq!(
            resolve_acp_compaction_support(&make_launch(None, "/usr/local/bin/agy")),
            AgentCompactionSupport {
                supported: true,
                supports_instructions: false,
            }
        );
        assert_eq!(
            resolve_acp_compaction_support(&make_launch(Some("kimi-acp"), "kimi")),
            AgentCompactionSupport {
                supported: true,
                supports_instructions: true,
            }
        );
        assert_eq!(
            resolve_acp_compaction_support(&make_launch(Some("custom-agent"), "custom-acp")),
            AgentCompactionSupport {
                supported: false,
                supports_instructions: false,
            }
        );
    }
}
