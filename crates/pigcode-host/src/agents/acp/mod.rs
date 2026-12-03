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

pub mod catalog;
pub mod connection;
pub mod extensions;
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
    AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentFeatures,
    AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, RunEventSink,
    SendTurnRequest, TurnOutcome,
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
    build_acp_prompt_blocks,
};
pub use turn::{
    AcpConfigOption, AcpConfigOptionChoice, AcpModeDescriptor, NormalizedUpdate, TurnNormalizer,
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
            effort_levels: false,
            mcp_http: true,
        }
    }

    fn handles_images(&self) -> bool {
        true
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
        Box::pin(async move { Ok(detect_acp_agent(config, timeout).await) })
    }

    fn list_models<'a>(
        &'a self,
        config: &'a AgentLaunchConfig,
    ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
        let key = self.continuation_key(config);
        Box::pin(async move {
            let cached = self.metadata_cache.models(&key);
            if !cached.is_empty() {
                return Ok(cached);
            }
            let custom = AcpCustomConfig::from_extra(&config.extra)?;
            Ok(custom.models)
        })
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

            if self.metadata_cache.models(&continuation_key).is_empty()
                && !launch.static_models.is_empty()
            {
                self.metadata_cache
                    .update_models(&continuation_key, launch.static_models.clone());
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
                    && existing.mcp_endpoint == request.mcp_endpoint;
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
                agent_id: self.id(),
                continuation_key,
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
