//! Headless Pigcode host kernel runtime (`HostRuntime`) and subsystems.

pub mod admin_socket;
pub mod agents;
pub mod bots;
pub mod capabilities;
pub mod computer_use;
pub mod config;
pub mod crypto;
pub mod git;
pub mod kb;
pub mod lock;
pub mod push;
pub mod rpc;
pub mod settings;
pub mod storage;
pub mod terminal;
pub mod transport;

pub use config::HostConfig;

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
#[cfg(unix)]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use pigcode_protocol::admin::{AdminRequest, admin_methods};
use pigcode_protocol::methods::HostSetNameParams;
use pigcode_protocol::relay::RelayHostLifecycleState;
use pigcode_protocol::{HostId, HostSummary, PROTOCOL_VERSION};
use thiserror::Error;
use tracing::{debug, info, warn};

use crate::admin_socket::{
    AdminBoxFuture, AdminDispatchOutcome, AdminRequestHandler, AdminSocketClient, AdminSocketError,
    AdminSocketServer, HostAdminHandler, HostStopSignal,
};
use crate::agents::acp::AcpAdapter;
use crate::agents::claude::ClaudeAdapter;
use crate::agents::codex::CodexAdapter;
use crate::agents::{
    AgentAdapter, AgentRegistry, DEFAULT_TERMINATE_GRACE, DelegationSubsystem, McpBridge,
    McpBridgeEndpoint, McpBridgeError, McpBridgeHandle, ProcessTreeError, ProcessTreeRegistry,
    RunScheduler, SchedulerConfig, SweepReport, sweep_orphaned_processes_with_grace,
};
use crate::bots::{
    BotRoutineScheduler, BotService, BotWebhookServer, RoutineSchedulerConfig,
    migrate_legacy_desktop_schedules, register_builtin_bot_tools, unregister_builtin_bot_tools,
};
use crate::capabilities::{
    AcpRegistryManager, AgentUsageConfig, AgentUsageManager, AgentVersionEndpoints,
    AgentVersionManager, CapabilitySecretStore, InstanceAuthManager, InstanceScanRoots, McpManager,
    McpScanRoots, SkillScanRoots, SkillsManager, cleanup_stale_runtime_files,
};
use crate::computer_use::{ComputerUseMountOverrides, ComputerUseSubsystem};
use crate::config::{AdminSocketEndpoint, ConfigError};
use crate::crypto::{AgentSecretStore, CryptoError, MasterKey};
use crate::git::{CheckpointEngine, GitCli};
use crate::kb::{KnowledgeBaseManager, register_all_kb_mcp_tools};
use crate::lock::{HostLockGuard, LockAcquireOptions, LockError};
use crate::rpc::{
    DesktopRpcDeps, DesktopRpcDispatcher, InstanceSyncConfig, MobileRpcConfig, MobileRpcDispatcher,
    RoleRpcDispatcher, RoleRpcError, load_mobile_agent_instances,
};
use crate::settings::{SettingsError, SettingsStore};
use crate::storage::{DEFAULT_STAGING_ATTACHMENT_TTL, RecoveryReport, StorageError, StorageHandle};
use crate::transport::{
    DeviceStore, DeviceStoreError, LanServerConfig, ReadySessionHandler, RelayConnectOptions,
    RelayTimingConfig, TransportConfig, TransportError, TransportService,
    ensure_rustls_ring_provider,
};

/// Timeout applied when probing the user's login shell for `PATH` on POSIX hosts.
#[cfg(unix)]
const SHELL_PATH_CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// Errors produced during [`HostRuntime`] bootstrap or lifecycle management.
#[derive(Debug, Error)]
pub enum HostRuntimeError {
    #[error("host configuration error: {0}")]
    Config(#[from] ConfigError),

    #[error("host lock error: {0}")]
    Lock(#[from] LockError),

    #[error("settings persistence error: {0}")]
    Settings(#[from] SettingsError),

    #[error("local credential crypto error: {0}")]
    Crypto(#[from] CryptoError),

    #[error("storage engine error: {0}")]
    Storage(#[from] StorageError),

    #[error("process tree recovery error: {0}")]
    ProcessTree(#[from] ProcessTreeError),

    #[error("local MCP bridge error: {0}")]
    McpBridge(#[from] McpBridgeError),

    #[error("device store error: {0}")]
    DeviceStore(#[from] DeviceStoreError),

    #[error("transport service error: {0}")]
    Transport(#[from] TransportError),

    #[error("role RPC dispatcher error: {0}")]
    RoleRpc(#[from] RoleRpcError),

    #[error("local admin socket error: {0}")]
    AdminSocket(#[from] AdminSocketError),

    #[error("startup blocking task join failed: {0}")]
    StartupJoin(String),
}

/// Summary of startup self-healing and two-stage crash recovery executed before opening RPC.
#[derive(Debug, Clone)]
pub struct StartupRecoveryReport {
    /// Non-`None` when a corrupt `settings.json` was quarantined and rebuilt as `{}`.
    pub recovered_settings_backup: Option<PathBuf>,
    /// Stage-1 SQLite single-transaction crash recovery summary (`storage::recovery`).
    pub db_recovery: RecoveryReport,
    /// Stage-2 orphaned Agent process tree sweep summary (`agents::process_tree`).
    pub process_sweep: SweepReport,
}

/// Configuration knobs passed to [`HostRuntime::start_with_options`].
#[derive(Clone)]
pub struct HostStartOptions {
    /// Core host configuration (`profile_dir`, `db_path`, `runtime`, `shell_path`, `lan_port`, etc.).
    pub config: HostConfig,
    /// When `Some`, persists this display name onto `settings.json["host.name"]` on startup
    /// (used by `pigcode start --name <DISPLAY_NAME>`).
    pub explicit_display_name: Option<String>,
    /// Optional explicit LAN server configuration override (`Some(None)` disables LAN;
    /// `None` derives LAN config from `config.lan_port`).
    pub lan_config_override: Option<Option<LanServerConfig>>,
    /// Dial options for `relay.probe` and `RelayClient`.
    pub relay_connect_options: RelayConnectOptions,
    /// Optional Relay heartbeat and reconnect backoff timing overrides.
    pub relay_timing: RelayTimingConfig,
    /// Timeout for each Noise IK / pairing / hello handshake step.
    pub handshake_step_timeout: Duration,
    /// Grace window between `SIGTERM` and `SIGKILL` during Stage-2 startup orphan sweeping.
    pub orphan_sweep_grace: Duration,
    /// Grace window for active run / process tree termination during graceful shutdown.
    pub shutdown_grace: Duration,
    /// Fixed-window coalescing interval for Mobile `thread.delta` notifications (default 50ms).
    pub mobile_delta_throttle_window: Duration,
    /// Optional explicit [`SchedulerConfig`] (`host_id` is always bound to the canonical Host ID).
    pub scheduler_config: Option<SchedulerConfig>,
    /// Optional explicit [`MasterKey`] overriding `PIGCODE_CREDENTIAL_KEY` / `credential.key`.
    pub master_key_override: Option<MasterKey>,
    /// Optional extra [`AgentAdapter`] implementations registered alongside `claude` and `acp`.
    pub extra_adapters: Vec<Arc<dyn AgentAdapter>>,
    /// Optional explicit external MCP scan roots override (for isolated integration tests).
    pub mcp_scan_roots_override: Option<McpScanRoots>,
    /// Optional explicit external Skills scan roots override (for isolated integration tests).
    pub skill_scan_roots_override: Option<SkillScanRoots>,
    /// Optional explicit ACP Registry catalog URL override (for mirrors and integration tests).
    pub acp_registry_url_override: Option<String>,
    /// Optional explicit per-instance native CLI scan roots override (for isolated integration tests).
    pub instance_scan_roots_override: Option<InstanceScanRoots>,
    /// Optional explicit upstream endpoints override for Agent version checks (for offline tests).
    pub agent_version_endpoints_override: Option<AgentVersionEndpoints>,
    /// Optional explicit configuration override for Agent usage & rate-limit probes (for tests).
    pub agent_usage_config_override: Option<AgentUsageConfig>,
    /// Optional explicit Computer Use OS backend override (for deterministic integration tests).
    pub computer_use_backend_override: Option<Arc<dyn pigcode_computer_use::PlatformBackend>>,
    /// Optional shared [`pigcode_computer_use::KillSwitch`] (lets embedded Desktop share live abort state).
    pub computer_use_kill_switch_override: Option<pigcode_computer_use::KillSwitch>,
    /// Optional shared [`pigcode_computer_use_native::ExcludedWindowRegistry`] (prevents self-capture).
    pub computer_use_excluded_windows_override:
        Option<pigcode_computer_use_native::ExcludedWindowRegistry>,
    /// Optional shared [`pigcode_computer_use::CuaVisualEventBus`] bridging CUA actions and
    /// run lifecycle transitions (`TurnEnded`, `SessionClosed`) to the local Desktop overlay UI.
    pub computer_use_visual_bus_override: Option<Arc<pigcode_computer_use::CuaVisualEventBus>>,
    /// Disables auto-probing ambient external CLIs (`claude`, `codex`, and built-in ACP presets)
    /// from the host machine's `$PATH`/`$HOME` when no explicit `binary_path` is configured.
    /// Intended strictly for hermetic integration tests (`default: false`).
    pub disable_ambient_cli_discovery: bool,
}

impl fmt::Debug for HostStartOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostStartOptions")
            .field("config", &self.config)
            .field("explicit_display_name", &self.explicit_display_name)
            .field("lan_config_override", &self.lan_config_override)
            .field("orphan_sweep_grace", &self.orphan_sweep_grace)
            .field("shutdown_grace", &self.shutdown_grace)
            .field("extra_adapters_count", &self.extra_adapters.len())
            .finish()
    }
}

impl HostStartOptions {
    /// Creates standard startup options wrapping `config` with RFC 01/02 production defaults.
    #[must_use]
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            explicit_display_name: None,
            lan_config_override: None,
            relay_connect_options: RelayConnectOptions::default(),
            relay_timing: RelayTimingConfig::default(),
            handshake_step_timeout: TransportConfig::default().handshake_step_timeout,
            orphan_sweep_grace: DEFAULT_TERMINATE_GRACE,
            shutdown_grace: DEFAULT_TERMINATE_GRACE,
            mobile_delta_throttle_window: MobileRpcConfig::default().delta_throttle_window,
            scheduler_config: None,
            master_key_override: None,
            extra_adapters: Vec::new(),
            mcp_scan_roots_override: None,
            skill_scan_roots_override: None,
            acp_registry_url_override: None,
            instance_scan_roots_override: None,
            agent_version_endpoints_override: None,
            agent_usage_config_override: None,
            computer_use_backend_override: None,
            computer_use_kill_switch_override: None,
            computer_use_excluded_windows_override: None,
            computer_use_visual_bus_override: None,
            disable_ambient_cli_discovery: false,
        }
    }
}

/// Captures the user's login shell `PATH` without mutating global process environment variables.
///
/// On POSIX systems, runs `<$SHELL> -lc 'printf "%s" "$PATH"'` with a bounded 2-second timeout.
/// On non-Unix platforms (Windows) or on probe failure, returns `None` so [`HostConfig::effective_path`]
/// falls back cleanly to the inherited `PATH` plus common tool directories.
pub async fn capture_login_shell_path() -> Option<OsString> {
    #[cfg(unix)]
    {
        let shell = std::env::var("SHELL")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "/bin/sh".to_owned());

        let mut cmd = tokio::process::Command::new(&shell);
        cmd.args(["-lc", "printf '%s' \"$PATH\""])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let output = match tokio::time::timeout(SHELL_PATH_CAPTURE_TIMEOUT, cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(err)) => {
                debug!(shell = %shell, error = %err, "failed to invoke login shell for PATH capture");
                return None;
            }
            Err(_) => {
                debug!(shell = %shell, "login shell PATH capture timed out");
                return None;
            }
        };

        if !output.status.success() {
            debug!(
                shell = %shell,
                status = ?output.status.code(),
                "login shell PATH capture exited with non-zero status"
            );
            return None;
        }

        let captured = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if captured.is_empty() {
            None
        } else {
            Some(OsString::from(captured))
        }
    }

    #[cfg(not(unix))]
    {
        None
    }
}

struct RuntimeAdminHandler {
    inner: HostAdminHandler,
    mobile_rpc: MobileRpcDispatcher,
}

impl AdminRequestHandler for RuntimeAdminHandler {
    fn handle(&self, request: AdminRequest) -> AdminBoxFuture<'static, AdminDispatchOutcome> {
        let method = request.method.clone();
        let inner = self.inner.clone();
        let mobile_rpc = self.mobile_rpc.clone();
        Box::pin(async move {
            let outcome = inner.dispatch_request(request).await;
            if outcome.response.ok && method == admin_methods::HOST_SET_NAME {
                mobile_rpc.notify_host_status_changed().await;
            }
            outcome
        })
    }
}

/// Live subsystems owned by an active [`HostRuntime`].
///
/// Field declaration order ensures that even on an implicit [`Drop`], `lock_guard` is released LAST
/// after `admin_server`, `mcp_bridge`, `transport`, `scheduler`, and `storage`.
struct RunningHost {
    admin_server: AdminSocketServer,
    push_shutdown_tx: tokio::sync::watch::Sender<bool>,
    push_task: tokio::task::JoinHandle<()>,
    desktop_activity: push::DesktopActivityTracker,
    role_dispatcher: Arc<RoleRpcDispatcher>,
    transport: Arc<TransportService>,
    routine_scheduler: BotRoutineScheduler,
    webhook_server: Option<BotWebhookServer>,
    bot_service: BotService,
    scheduler: RunScheduler,
    acp_adapter: Arc<AcpAdapter>,
    mcp_manager: McpManager,
    skills_manager: SkillsManager,
    acp_registry: AcpRegistryManager,
    computer_use: ComputerUseSubsystem,
    delegation: DelegationSubsystem,
    kb_manager: KnowledgeBaseManager,
    mcp_bridge: McpBridge,
    storage: StorageHandle,
    git_cli: GitCli,
    checkpoints: CheckpointEngine,
    recovery_report: StartupRecoveryReport,
    lock_guard: HostLockGuard,
}

/// Pigcode host kernel runtime.
///
/// Supports both:
/// - Synchronous lightweight descriptor construction via [`HostRuntime::new`] (preserving M0
///   desktop PoC compatibility without starting network listeners or locking `profileDir`), and
/// - Full asynchronous production kernel bootstrap via [`HostRuntime::start`] /
///   [`HostRuntime::start_with_options`] and five-step graceful shutdown via
///   [`HostRuntime::shutdown`] / [`HostRuntime::shutdown_with_reason`].
pub struct HostRuntime {
    config: HostConfig,
    running: Option<RunningHost>,
}

impl fmt::Debug for HostRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostRuntime")
            .field("config", &self.config)
            .field("running", &self.running.is_some())
            .finish()
    }
}

impl HostRuntime {
    /// Creates an unstarted lightweight [`HostRuntime`] descriptor for `config`.
    ///
    /// Call [`HostRuntime::start`] or [`HostRuntime::start_with_options`] to boot the full
    /// headless host kernel.
    #[must_use]
    pub fn new(config: HostConfig) -> Self {
        Self {
            config,
            running: None,
        }
    }

    /// Starts the complete Pigcode host kernel using default [`HostStartOptions`] for `config`.
    pub async fn start(config: HostConfig) -> Result<Self, HostRuntimeError> {
        Self::start_with_options(HostStartOptions::new(config)).await
    }

    /// Starts the complete Pigcode host kernel strictly following RFC 02 startup order:
    ///
    /// 1. Idempotently install `rustls::crypto::ring::default_provider()`
    /// 2. Prepare `profileDir` (`0o700` POSIX) and resolve local admin socket endpoint
    /// 3. Acquire cross-runtime single-instance `host.lock`
    /// 4. Load `SettingsStore` and `local:v1:` `MasterKey`, ensuring persistent Host Noise identity
    /// 5. Open SQLite WAL DB actor and execute Stage-1 database crash recovery (`storage::recovery`)
    /// 6. Execute Stage-2 orphaned Agent process tree sweep (`agents::process_tree`)
    /// 7. Initialize `GitCli` and `CheckpointEngine`
    /// 8. Start shared loopback Streamable HTTP `McpBridge` (`thread_read`)
    /// 9. Assemble `AgentRegistry` (`ClaudeAdapter` + `AcpAdapter`) and start `RunScheduler`
    /// 10. Start `TransportService` (Relay v1 + LAN WS) and wire `RoleRpcDispatcher`
    ///     (`DesktopRpcDispatcher` + `MobileRpcDispatcher`)
    /// 11. Bind `AdminSocketServer` (`host.sock` / Named Pipe)
    pub async fn start_with_options(options: HostStartOptions) -> Result<Self, HostRuntimeError> {
        // Step 1: Idempotently install `rustls` ring CryptoProvider.
        ensure_rustls_ring_provider();

        let mut config = options.config;

        // Step 2: Ensure `profileDir` (`0o700` POSIX) and resolve local admin socket endpoint.
        config.ensure_profile_dir()?;
        let admin_endpoint = config.admin_socket_endpoint()?;
        let lock_socket_path = admin_endpoint.to_lock_socket_path()?;

        // Step 3: Acquire `host.lock` before touching persistent databases or sockets.
        let lock_profile_dir = config.profile_dir.clone();
        let lock_options = LockAcquireOptions::new(config.runtime.clone(), lock_socket_path);
        let lock_guard = tokio::task::spawn_blocking(move || {
            HostLockGuard::acquire(&lock_profile_dir, lock_options)
        })
        .await
        .map_err(|err| HostRuntimeError::StartupJoin(err.to_string()))??;

        // Step 4: Load `SettingsStore` (with corrupt-file recovery) and `local:v1:` `MasterKey`.
        let settings_store = SettingsStore::in_profile_dir(&config.profile_dir);
        let settings_outcome = settings_store.load()?;
        let recovered_settings_backup = settings_outcome.recovered_corrupt_path;
        if let Some(ref backup_path) = recovered_settings_backup {
            warn!(
                backup_path = %backup_path.display(),
                "recovered corrupt settings.json during host startup"
            );
        }

        let master_key = match options.master_key_override {
            Some(key) => key,
            None => MasterKey::load_or_create(&config.profile_dir)?,
        };

        agents::instances::initialize_catalog(&settings_store, settings_outcome.document)?;

        // Ensure persistent Host Noise identity exists so `McpBridge`, `RunScheduler`,
        // `TransportService`, and both RPC dispatchers all share the exact 64-hex `HostId`.
        let bootstrap_identity = DeviceStore::load_or_init(
            settings_store.clone(),
            master_key.clone(),
            config.display_name.clone(),
        )?;
        let host_id = bootstrap_identity.host_id();
        let effective_host_name = match options.explicit_display_name.as_deref() {
            Some(name) => bootstrap_identity.set_host_name(name)?,
            None => bootstrap_identity.host_name(),
        };
        drop(bootstrap_identity);

        config.host_id = host_id.clone();
        config.display_name = effective_host_name.clone();

        // Step 5: Open SQLite WAL DB actor and execute Stage-1 DB crash recovery.
        let storage = StorageHandle::open(config.db_path())?;
        let db_recovery = match storage.recover().await {
            Ok(report) => report,
            Err(err) => {
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after Stage-1 recovery error");
                }
                return Err(HostRuntimeError::Storage(err));
            }
        };
        if !db_recovery.is_clean() {
            info!(
                orphaned_requests = db_recovery.orphaned_requests.len(),
                interrupted_runs = db_recovery.interrupted_runs.len(),
                interrupted_routine_runs = db_recovery.interrupted_routine_runs.len(),
                affected_threads = db_recovery.affected_threads.len(),
                orphaned_sessions = db_recovery.orphaned_sessions.len(),
                "Stage-1 DB crash recovery completed"
            );
        }

        match storage
            .cleanup_expired_staging(DEFAULT_STAGING_ATTACHMENT_TTL)
            .await
        {
            Ok(0) => {}
            Ok(cleaned) => {
                info!(cleaned, "cleaned up expired staging image attachments");
            }
            Err(err) => {
                debug!(error = %err, "best-effort expired staging attachment cleanup failed");
            }
        }

        // Step 6: Execute Stage-2 orphaned Agent process tree sweep strictly AFTER DB recovery.
        let process_sweep = match sweep_orphaned_processes_with_grace(
            &config.profile_dir,
            options.orphan_sweep_grace,
        )
        .await
        {
            Ok(report) => report,
            Err(err) => {
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after Stage-2 sweep error");
                }
                return Err(HostRuntimeError::ProcessTree(err));
            }
        };
        if process_sweep.total_terminated() > 0 || process_sweep.recovered_corrupt_snapshot {
            info!(
                terminated_gracefully = process_sweep.terminated_gracefully.len(),
                killed_forcibly = process_sweep.killed_forcibly.len(),
                already_exited = process_sweep.already_exited.len(),
                skipped_pid_reused = process_sweep.skipped_pid_reused.len(),
                recovered_corrupt_snapshot = process_sweep.recovered_corrupt_snapshot,
                "Stage-2 orphan process tree sweep completed"
            );
        }

        // Step 6b: Sweep any stale ephemeral `0o600` runtime capability files (`runtime/mcp-*.json`,
        // `runtime/claude-settings-*.json`) left behind after an unclean shutdown.
        let cleaned_runtime_files = cleanup_stale_runtime_files(&config.profile_dir);
        if cleaned_runtime_files > 0 {
            info!(
                cleaned_runtime_files,
                "swept stale ephemeral runtime capability files on host startup"
            );
        }

        // Step 7: Initialize Git CLI and zero-pollution CheckpointEngine.
        let git_cli = GitCli::new();
        let checkpoints = CheckpointEngine::new(git_cli.clone());

        // Step 8: Start shared loopback Streamable HTTP MCP bridge with built-in `thread_read`
        // and initialize the Host MCP capability manager.
        let mcp_bridge = match McpBridge::start_with_storage(storage.clone(), host_id.clone()).await
        {
            Ok(bridge) => bridge,
            Err(err) => {
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after McpBridge start error");
                }
                return Err(HostRuntimeError::McpBridge(err));
            }
        };
        let kb_manager = KnowledgeBaseManager::start(
            config.profile_dir.clone(),
            storage.clone(),
            host_id.clone(),
        );
        kb_manager.attach_persisted_kbs().await;
        let mcp_manager = match options.mcp_scan_roots_override {
            Some(roots) => McpManager::with_scan_roots(
                &config.profile_dir,
                settings_store.clone(),
                master_key.clone(),
                Some(config.effective_path()),
                roots,
            ),
            None => McpManager::new(
                &config.profile_dir,
                settings_store.clone(),
                master_key.clone(),
                Some(config.effective_path()),
            ),
        };
        mcp_manager.set_bridge_endpoint(Some(mcp_bridge.endpoint()));

        let skills_manager = match options.skill_scan_roots_override {
            Some(roots) => {
                SkillsManager::with_scan_roots(&config.profile_dir, settings_store.clone(), roots)
            }
            None => {
                let mgr = SkillsManager::new(&config.profile_dir, settings_store.clone());
                mgr.seed_builtin_official_skills();
                mgr
            }
        };

        let mut acp_registry =
            AcpRegistryManager::new(&config.profile_dir, Some(config.effective_path()));
        if let Some(url) = options.acp_registry_url_override {
            acp_registry = acp_registry.with_registry_url(url);
        }
        let cleaned_registry_staging = acp_registry.cleanup_stale_staging_dirs();
        if cleaned_registry_staging > 0 {
            info!(
                cleaned_registry_staging,
                "swept stale ACP registry staging directories on host startup"
            );
        }

        // Step 9: Assemble AgentRegistry (`ClaudeAdapter` + `CodexAdapter` + `AcpAdapter`) and start RunScheduler.
        let process_tree = ProcessTreeRegistry::new(&config.profile_dir);
        let claude_adapter = Arc::new(ClaudeAdapter::with_process_tree(process_tree.clone()));
        let codex_adapter = Arc::new(CodexAdapter::with_process_tree(process_tree.clone()));
        let acp_adapter = Arc::new(AcpAdapter::new());

        let registry = AgentRegistry::new();
        registry.register(claude_adapter);
        registry.register(codex_adapter);
        registry.register(Arc::clone(&acp_adapter) as Arc<dyn AgentAdapter>);
        registry.register(Arc::new(
            agents::opencode::OpenCodeAdapter::with_process_tree(process_tree.clone()),
        ));
        registry.register(Arc::new(agents::pi::PiAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::new(agents::muse::MuseAdapter::with_process_tree(
            process_tree.clone(),
        )));
        registry.register(Arc::new(agents::grok::GrokBuildAdapter::with_process_tree(
            process_tree.clone(),
        )));
        for extra in options.extra_adapters {
            registry.register(extra);
        }

        let mut scheduler_cfg = options.scheduler_config.unwrap_or_default();
        scheduler_cfg.host_id = host_id.clone();
        scheduler_cfg.shutdown_grace = options.shutdown_grace;

        let scheduler = RunScheduler::with_runtime_integrations(
            storage.clone(),
            checkpoints.clone(),
            registry,
            scheduler_cfg,
            Some(mcp_bridge.endpoint()),
            Some(process_tree.clone()),
        );
        scheduler.set_mcp_bridge(mcp_bridge.handle());
        scheduler.set_mcp_manager(Some(mcp_manager.clone()));
        scheduler.set_skills_manager(Some(skills_manager.clone()));
        scheduler.set_kb_manager(Some(kb_manager.clone()));
        register_all_kb_mcp_tools(
            &mcp_bridge.handle(),
            kb_manager.clone(),
            scheduler.approvals().clone(),
        );
        let agent_usage = match options.agent_usage_config_override {
            Some(usage_cfg) => AgentUsageManager::with_config(
                Some(config.effective_path()),
                process_tree,
                usage_cfg,
            ),
            None => AgentUsageManager::new(Some(config.effective_path()), process_tree),
        };
        scheduler.set_agent_usage(Some(agent_usage));
        scheduler.set_cua_visual_bus(options.computer_use_visual_bus_override.clone());

        let computer_use = match ComputerUseSubsystem::mount(
            &config.profile_dir,
            &mcp_bridge.handle(),
            &mcp_manager,
            scheduler.approvals().clone(),
            storage.clone(),
            ComputerUseMountOverrides {
                backend: options.computer_use_backend_override,
                kill_switch: options.computer_use_kill_switch_override,
                excluded_windows: options.computer_use_excluded_windows_override,
                visual_bus: options.computer_use_visual_bus_override,
                is_desktop_runtime: config.is_desktop_runtime(),
            },
        ) {
            Ok(cu) => cu,
            Err(err) => {
                scheduler.shutdown().await;
                mcp_bridge.shutdown().await;
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after ComputerUse mount error");
                }
                return Err(HostRuntimeError::McpBridge(err));
            }
        };

        // Step 9b: Initialize BotService, register the 10 built-in Bot MCP tools, and run
        // idempotent legacy `schedules.json` migration (`BotRoutineScheduler` starts last, after
        // `push_task` and `AdminSocketServer` are live).
        let bot_service = BotService::new(
            host_id.clone(),
            config.profile_dir.clone(),
            storage.clone(),
            scheduler.clone(),
            mcp_bridge.handle(),
            git_cli.clone(),
        );
        bot_service.set_master_key(master_key.clone());
        register_builtin_bot_tools(&mcp_bridge.handle(), bot_service.clone());
        bot_service.reconcile_channel_dispatches(None, true).await;
        match migrate_legacy_desktop_schedules(&config.profile_dir, &bot_service).await {
            Ok(report) if report.imported > 0 => {
                info!(
                    imported = report.imported,
                    skipped = report.skipped,
                    bot_id = ?report.bot_id.as_ref().map(|b| b.0.as_str()),
                    "migrated legacy desktop schedules.json into Bot routines"
                );
            }
            Ok(_) => {}
            Err(err) => {
                warn!(
                    profile_dir = %config.profile_dir.display(),
                    error = %err,
                    "best-effort legacy schedules.json migration failed during host startup"
                );
            }
        }

        // Step 10: Start TransportService (Relay v1 + LAN WS) and attach RoleRpcDispatcher.
        let role_dispatcher = Arc::new(RoleRpcDispatcher::new_deferred());
        let lan_cfg = match options.lan_config_override {
            Some(explicit) => explicit,
            None => config.lan_port.map(LanServerConfig::with_port),
        };
        let transport_cfg = TransportConfig {
            default_host_name: effective_host_name.clone(),
            runtime_name: config.runtime.clone(),
            lan: lan_cfg,
            relay_connect_options: options.relay_connect_options,
            relay_timing: options.relay_timing,
            handshake_step_timeout: options.handshake_step_timeout,
        };

        let transport = match TransportService::start(
            transport_cfg,
            settings_store.clone(),
            master_key.clone(),
            Arc::clone(&role_dispatcher) as Arc<dyn ReadySessionHandler>,
        )
        .await
        {
            Ok(service) => Arc::new(service),
            Err(err) => {
                scheduler.shutdown().await;
                acp_adapter.dispose_all().await;
                unregister_builtin_bot_tools(&mcp_bridge.handle());
                mcp_bridge.shutdown().await;
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after TransportService start error");
                }
                return Err(HostRuntimeError::Transport(err));
            }
        };

        let mut desktop_deps = DesktopRpcDeps::from_host_components(
            &config,
            storage.clone(),
            scheduler.clone(),
            Arc::clone(&transport),
            settings_store.clone(),
            master_key.clone(),
        );
        desktop_deps.acp_registry = acp_registry.clone();
        desktop_deps.disable_ambient_cli_discovery = options.disable_ambient_cli_discovery;
        desktop_deps.kb_manager = kb_manager.clone();
        if let Some(instance_roots) = options.instance_scan_roots_override {
            desktop_deps.instance_auth = InstanceAuthManager::with_scan_roots(
                &config.profile_dir,
                desktop_deps.process_tree.clone(),
                desktop_deps.effective_path.clone(),
                instance_roots,
            );
        }
        if let Some(version_endpoints) = options.agent_version_endpoints_override {
            desktop_deps.agent_versions = AgentVersionManager::with_endpoints(
                desktop_deps.effective_path.clone(),
                desktop_deps.process_tree.clone(),
                version_endpoints,
            );
        }
        let desktop_activity = push::DesktopActivityTracker::new();

        let instance_auth_for_sync = desktop_deps.instance_auth.clone();
        let shared_terminals = desktop_deps.terminals.clone();
        let desktop_rpc = DesktopRpcDispatcher::new(desktop_deps);
        desktop_rpc.set_bot_service(Some(bot_service.clone()));
        desktop_rpc.set_desktop_activity(Some(desktop_activity.clone()));
        let delegation_resolver = desktop_rpc.delegation_resolver();
        let delegation = match DelegationSubsystem::mount(
            host_id.clone(),
            storage.clone(),
            scheduler.clone(),
            git_cli.clone(),
            mcp_bridge.handle(),
            delegation_resolver,
        ) {
            Ok(sub) => sub,
            Err(err) => {
                transport.shutdown(None).await;
                bot_service.shutdown_connectors().await;
                scheduler.shutdown().await;
                acp_adapter.dispose_all().await;
                computer_use.shutdown().await;
                unregister_builtin_bot_tools(&mcp_bridge.handle());
                mcp_bridge.shutdown().await;
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after DelegationSubsystem mount error");
                }
                return Err(HostRuntimeError::McpBridge(err));
            }
        };

        let instance_sync = InstanceSyncConfig {
            settings_store: settings_store.clone(),
            secret_store: AgentSecretStore::in_profile_dir(&config.profile_dir, master_key.clone()),
            capability_secret_store: CapabilitySecretStore::in_profile_dir(
                &config.profile_dir,
                master_key,
            ),
            profile_dir: config.profile_dir.clone(),
            effective_path: Some(config.effective_path()),
            instance_auth: Some(instance_auth_for_sync),
            disable_ambient_cli_discovery: options.disable_ambient_cli_discovery,
        };
        let initial_instances = load_mobile_agent_instances(&instance_sync);
        let mobile_cfg = MobileRpcConfig {
            runtime_name: config.runtime.clone(),
            delta_throttle_window: options.mobile_delta_throttle_window,
            instances: initial_instances,
            terminals: Some(shared_terminals),
            disable_ambient_cli_discovery: options.disable_ambient_cli_discovery,
            kb_manager: Some(kb_manager.clone()),
            ..MobileRpcConfig::default()
        };
        let mobile_rpc = MobileRpcDispatcher::new(
            storage.clone(),
            scheduler.clone(),
            Arc::clone(transport.device_store()),
            mobile_cfg,
        );
        mobile_rpc.set_transport(Some(Arc::clone(&transport)));
        mobile_rpc.set_bot_service(Some(bot_service.clone()));

        let (push_shutdown_tx, push_shutdown_rx) = tokio::sync::watch::channel(false);
        let quiet_bot_service = bot_service.clone();
        let push_task = push::spawn_offline_apns_dispatcher_with_options(
            Arc::clone(&transport),
            storage.clone(),
            scheduler.subscribe_events(),
            push_shutdown_rx,
            push::OfflinePushOptions {
                desktop_activity: Some(desktop_activity.clone()),
                quiet_run_checker: Some(Arc::new(move |run_id| {
                    quiet_bot_service.is_run_quiet(run_id)
                })),
                ..push::OfflinePushOptions::default()
            },
        );

        // Step 11: Bind local `AdminSocketServer` (`host.sock` / Named Pipe).
        let admin_handler = Arc::new(RuntimeAdminHandler {
            inner: HostAdminHandler::new(
                Arc::clone(&transport),
                storage.clone(),
                config.runtime.clone(),
            ),
            mobile_rpc: mobile_rpc.clone(),
        });
        let admin_server = match AdminSocketServer::bind_endpoint(admin_endpoint, admin_handler)
            .await
        {
            Ok(server) => server,
            Err(err) => {
                let _prev = push_shutdown_tx.send_replace(true);
                let _joined = push_task.await;
                mobile_rpc.shutdown().await;
                desktop_rpc.shutdown();
                transport.shutdown(None).await;
                role_dispatcher.shutdown().await;
                scheduler.shutdown().await;
                acp_adapter.dispose_all().await;
                unregister_builtin_bot_tools(&mcp_bridge.handle());
                mcp_bridge.shutdown().await;
                if let Err(shut_err) = storage.shutdown().await {
                    debug!(error = %shut_err, "storage shutdown failed after AdminSocketServer bind error");
                }
                return Err(HostRuntimeError::AdminSocket(err));
            }
        };

        // Step 12: Start background Bot Routine scheduler and wire it into both RPC dispatchers
        // BEFORE attaching `role_dispatcher`, so zero incoming RPCs can ever observe
        // `routine_scheduler == None` on boot.
        let routine_scheduler =
            BotRoutineScheduler::start(bot_service.clone(), RoutineSchedulerConfig::default());
        desktop_rpc.set_routine_scheduler(Some(routine_scheduler.clone()));
        mobile_rpc.set_routine_scheduler(Some(routine_scheduler.clone()));

        let webhook_port: u16 = std::env::var("PIGCODE_BOT_WEBHOOK_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(0);
        let webhook_server = match BotWebhookServer::start(bot_service.clone(), webhook_port).await
        {
            Ok(server) => {
                bot_service.set_webhook_base_url(Some(server.base_url()));
                Some(server)
            }
            Err(err) => {
                warn!(%err, "failed to bind Bot inbound webhook HTTP server");
                None
            }
        };

        if let Err(err) = role_dispatcher.attach(
            desktop_rpc.clone(),
            mobile_rpc.clone(),
            Some(&scheduler),
            Some(instance_sync),
        ) {
            if let Some(ws) = webhook_server {
                ws.shutdown().await;
            }
            routine_scheduler.shutdown().await;
            admin_server.shutdown().await;
            let _prev = push_shutdown_tx.send_replace(true);
            let _joined = push_task.await;
            mobile_rpc.shutdown().await;
            desktop_rpc.shutdown();
            transport.shutdown(None).await;
            role_dispatcher.shutdown().await;
            scheduler.shutdown().await;
            acp_adapter.dispose_all().await;
            unregister_builtin_bot_tools(&mcp_bridge.handle());
            mcp_bridge.shutdown().await;
            if let Err(shut_err) = storage.shutdown().await {
                debug!(error = %shut_err, "storage shutdown failed after RoleRpcDispatcher attach error");
            }
            return Err(HostRuntimeError::RoleRpc(err));
        }

        let recovery_report = StartupRecoveryReport {
            recovered_settings_backup,
            db_recovery,
            process_sweep,
        };

        info!(
            host_id = %transport.host_id().0,
            host_name = %transport.host_name(),
            profile_dir = %config.profile_dir.display(),
            lan_addr = ?transport.lan_local_addr(),
            "Pigcode HostRuntime started"
        );

        Ok(Self {
            config,
            running: Some(RunningHost {
                admin_server,
                push_shutdown_tx,
                push_task,
                desktop_activity,
                role_dispatcher,
                transport,
                routine_scheduler,
                webhook_server,
                bot_service,
                scheduler,
                acp_adapter,
                mcp_manager,
                skills_manager,
                acp_registry,
                computer_use,
                delegation,
                kb_manager,
                mcp_bridge,
                storage,
                git_cli,
                checkpoints,
                recovery_report,
                lock_guard,
            }),
        })
    }

    /// Returns `true` if this runtime was booted via [`Self::start`] / [`Self::start_with_options`]
    /// and has not yet been shut down.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Returns a summary of this host instance (reflecting live `host_id` and `host_name` when running).
    #[must_use]
    pub fn summary(&self) -> HostSummary {
        if let Some(running) = &self.running {
            HostSummary {
                id: running.transport.host_id(),
                name: running.transport.host_name(),
                is_local: true,
                protocol_version: PROTOCOL_VERSION,
            }
        } else {
            HostSummary {
                id: self.config.host_id.clone(),
                name: self.config.display_name.clone(),
                is_local: true,
                protocol_version: PROTOCOL_VERSION,
            }
        }
    }

    /// Returns the resolved [`HostConfig`] for this runtime.
    #[must_use]
    pub fn config(&self) -> &HostConfig {
        &self.config
    }

    /// Returns the configured `profileDir` path.
    #[must_use]
    pub fn profile_dir(&self) -> &PathBuf {
        &self.config.profile_dir
    }

    /// Returns the canonical 64-hex [`HostId`] when running (or configured fallback ID otherwise).
    #[must_use]
    pub fn host_id(&self) -> HostId {
        self.running
            .as_ref()
            .map_or_else(|| self.config.host_id.clone(), |r| r.transport.host_id())
    }

    /// Returns the current display name of this Host.
    #[must_use]
    pub fn host_name(&self) -> String {
        self.running.as_ref().map_or_else(
            || self.config.display_name.clone(),
            |r| r.transport.host_name(),
        )
    }

    /// Updates the persisted Host display name when running.
    pub fn set_host_name(&self, host_name: impl Into<String>) -> Result<String, HostRuntimeError> {
        let Some(running) = &self.running else {
            return Ok(self.config.display_name.clone());
        };
        let result = running.transport.set_host_name(HostSetNameParams {
            host_name: host_name.into(),
        })?;
        Ok(result.host_name)
    }

    /// Returns the startup two-stage crash recovery summary when running.
    #[must_use]
    pub fn startup_recovery(&self) -> Option<&StartupRecoveryReport> {
        self.running.as_ref().map(|r| &r.recovery_report)
    }

    /// Returns the live SQLite WAL [`StorageHandle`] when running.
    #[must_use]
    pub fn storage(&self) -> Option<&StorageHandle> {
        self.running.as_ref().map(|r| &r.storage)
    }

    /// Returns the live [`RunScheduler`] when running.
    #[must_use]
    pub fn scheduler(&self) -> Option<&RunScheduler> {
        self.running.as_ref().map(|r| &r.scheduler)
    }

    /// Returns the live [`BotService`] when running.
    #[must_use]
    pub fn bot_service(&self) -> Option<&BotService> {
        self.running.as_ref().map(|r| &r.bot_service)
    }

    /// Returns the live [`BotRoutineScheduler`] when running.
    #[must_use]
    pub fn routine_scheduler(&self) -> Option<&BotRoutineScheduler> {
        self.running.as_ref().map(|r| &r.routine_scheduler)
    }

    /// Returns the live Bot inbound webhook server base URL (e.g. `http://127.0.0.1:<port>`).
    #[must_use]
    pub fn bot_webhook_base_url(&self) -> Option<String> {
        self.running
            .as_ref()
            .and_then(|r| r.webhook_server.as_ref().map(BotWebhookServer::base_url))
    }

    /// Returns the live [`TransportService`] when running.
    #[must_use]
    pub fn transport(&self) -> Option<&Arc<TransportService>> {
        self.running.as_ref().map(|r| &r.transport)
    }

    /// Returns the unified [`RoleRpcDispatcher`] when running.
    #[must_use]
    pub fn role_dispatcher(&self) -> Option<&Arc<RoleRpcDispatcher>> {
        self.running.as_ref().map(|r| &r.role_dispatcher)
    }

    /// Returns the attached [`DesktopRpcDispatcher`] when running.
    #[must_use]
    pub fn desktop_rpc(&self) -> Option<&DesktopRpcDispatcher> {
        self.running
            .as_ref()
            .and_then(|r| r.role_dispatcher.desktop())
    }

    /// Returns the attached [`MobileRpcDispatcher`] when running.
    #[must_use]
    pub fn mobile_rpc(&self) -> Option<&MobileRpcDispatcher> {
        self.running
            .as_ref()
            .and_then(|r| r.role_dispatcher.mobile())
    }

    /// Returns the [`GitCli`] instance used by the runtime when running.
    #[must_use]
    pub fn git_cli(&self) -> Option<&GitCli> {
        self.running.as_ref().map(|r| &r.git_cli)
    }

    /// Returns the [`CheckpointEngine`] instance used by the runtime when running.
    #[must_use]
    pub fn checkpoints(&self) -> Option<&CheckpointEngine> {
        self.running.as_ref().map(|r| &r.checkpoints)
    }

    /// Returns the bound local Streamable HTTP [`McpBridgeEndpoint`] when running.
    #[must_use]
    pub fn mcp_endpoint(&self) -> Option<McpBridgeEndpoint> {
        self.running.as_ref().map(|r| r.mcp_bridge.endpoint())
    }

    /// Returns a cloneable [`McpBridgeHandle`] for registering tools, issuing per-run session
    /// tokens, or mounting pluggable sub-routes when running.
    #[must_use]
    pub fn mcp_bridge_handle(&self) -> Option<McpBridgeHandle> {
        self.running.as_ref().map(|r| r.mcp_bridge.handle())
    }

    /// Returns the live [`push::DesktopActivityTracker`] controlling 30s Mobile APNs suppression
    /// and approval/question timeout cascade when running.
    #[must_use]
    pub fn desktop_activity(&self) -> Option<&push::DesktopActivityTracker> {
        self.running.as_ref().map(|r| &r.desktop_activity)
    }

    /// Returns the live Host [`ComputerUseSubsystem`] (`builtin:computer-use` & `builtin:browser-use`).
    #[must_use]
    pub fn computer_use(&self) -> Option<&ComputerUseSubsystem> {
        self.running.as_ref().map(|r| &r.computer_use)
    }

    /// Returns the live Host [`McpManager`] when running.
    #[must_use]
    pub fn mcp_manager(&self) -> Option<&McpManager> {
        self.running.as_ref().map(|r| &r.mcp_manager)
    }

    /// Returns the live Host [`SkillsManager`] when running.
    #[must_use]
    pub fn skills_manager(&self) -> Option<&SkillsManager> {
        self.running.as_ref().map(|r| &r.skills_manager)
    }

    /// Returns the live Host [`AcpRegistryManager`] when running.
    #[must_use]
    pub fn acp_registry(&self) -> Option<&AcpRegistryManager> {
        self.running.as_ref().map(|r| &r.acp_registry)
    }

    /// Returns the live Host [`KnowledgeBaseManager`] when running.
    #[must_use]
    pub fn kb_manager(&self) -> Option<&KnowledgeBaseManager> {
        self.running.as_ref().map(|r| &r.kb_manager)
    }

    /// Returns the live Host [`AcpAdapter`] (including its [`agents::acp::AcpExtensionRegistry`]).
    #[must_use]
    pub fn acp_adapter(&self) -> Option<&Arc<AcpAdapter>> {
        self.running.as_ref().map(|r| &r.acp_adapter)
    }

    /// Returns the bound local [`AdminSocketEndpoint`] when running.
    #[must_use]
    pub fn admin_endpoint(&self) -> Option<&AdminSocketEndpoint> {
        self.running.as_ref().map(|r| r.admin_server.endpoint())
    }

    /// Creates a pre-configured [`AdminSocketClient`] targeting this running host's control channel.
    #[must_use]
    pub fn admin_client(&self) -> Option<AdminSocketClient> {
        self.running
            .as_ref()
            .map(|r| AdminSocketClient::from_endpoint(r.admin_server.endpoint().clone()))
    }

    /// Waits for a `host.stop` graceful shutdown signal over the local admin socket.
    pub async fn wait_for_stop_signal(&self) -> HostStopSignal {
        match &self.running {
            Some(running) => running.admin_server.wait_for_stop().await,
            None => HostStopSignal {
                reason: RelayHostLifecycleState::Exited,
            },
        }
    }

    /// Runs the host foreground loop until either an OS termination signal (`SIGINT`/`SIGTERM` on
    /// POSIX, `Ctrl+C` on Windows) or a `host.stop` admin socket command arrives, then performs the
    /// five-step graceful shutdown sequence and returns the final departure lifecycle state.
    pub async fn run_until_shutdown(mut self) -> RelayHostLifecycleState {
        if self.running.is_none() {
            return RelayHostLifecycleState::Exited;
        }

        let reason = tokio::select! {
            biased;
            stop = self.wait_for_stop_signal() => {
                info!(reason = ?stop.reason, "received host.stop over local admin socket");
                stop.reason
            }
            () = wait_for_os_signal() => {
                info!("received OS termination signal; initiating graceful shutdown");
                RelayHostLifecycleState::Exited
            }
        };

        self.shutdown_with_reason(reason).await;
        reason
    }

    /// Executes the five-step graceful shutdown sequence with departure state `exited`.
    pub async fn shutdown(&mut self) {
        self.shutdown_with_reason(RelayHostLifecycleState::Exited)
            .await;
    }

    /// Executes the five-step graceful shutdown sequence (RFC 02 §6):
    ///
    /// 1. Deliver `relay.hostState(reason)` and stop accepting new peer connections (close Relay + LAN + RPC hub)
    /// 2. Reject all pending approval/question requests and terminate active Agent runs & process trees
    /// 3. Stop local `McpBridge` and `AdminSocketServer`
    /// 4. Drain queued SQLite jobs, run `TRUNCATE` WAL checkpoint, and close the DB actor
    /// 5. Release `<profileDir>/host.lock`
    pub async fn shutdown_with_reason(&mut self, reason: RelayHostLifecycleState) {
        let Some(running) = self.running.take() else {
            return;
        };

        info!(
            host_id = %running.transport.host_id().0,
            reason = ?reason,
            "starting five-step graceful HostRuntime shutdown"
        );

        // Step 1: Stop offline push dispatcher, notify relay (`relay.hostState`), reject new
        // connections, close LAN & Relay, and terminate active remote terminals.
        let _prev = running.push_shutdown_tx.send_replace(true);
        if let Err(err) = running.push_task.await {
            debug!(error = %err, "offline APNs dispatcher join failed during shutdown");
        }
        running.transport.shutdown(Some(reason)).await;
        running.role_dispatcher.shutdown().await;

        // Step 2: Stop outbound & MCP channel connector drivers, inbound webhook HTTP listener,
        // background Bot Routine scheduling, reject all pending approvals, and terminate active
        // Agent runs & process trees.
        running.bot_service.shutdown_connectors().await;
        if let Some(ws) = running.webhook_server {
            ws.shutdown().await;
        }
        running.routine_scheduler.shutdown().await;
        running.scheduler.shutdown().await;
        running.delegation.shutdown().await;
        running.acp_adapter.dispose_all().await;

        // Step 3: Stop browser sidecar, unregister built-in Bot MCP tools to break
        // `McpBridge <-> BotService` Arc references, then stop shared local MCP bridge and local
        // admin socket server.
        running.computer_use.shutdown().await;
        unregister_builtin_bot_tools(&running.mcp_bridge.handle());
        running.mcp_bridge.shutdown().await;
        running.kb_manager.shutdown().await;
        running.admin_server.shutdown().await;

        // Step 4: Drain and close SQLite WAL DB actor (with TRUNCATE checkpoint).
        if let Err(err) = running.storage.shutdown().await {
            warn!(error = %err, "DB actor shutdown returned error during HostRuntime shutdown");
        }

        // Step 5: Release `host.lock` (`instanceId`-guarded).
        if let Err(err) = running.lock_guard.release() {
            warn!(error = %err, "failed to release host.lock during HostRuntime shutdown");
        }

        info!("HostRuntime five-step graceful shutdown complete");
    }
}

async fn wait_for_os_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(sig) => Some(sig),
            Err(err) => {
                warn!(error = %err, "failed to install SIGTERM handler");
                None
            }
        };
        let mut sigint = match signal(SignalKind::interrupt()) {
            Ok(sig) => Some(sig),
            Err(err) => {
                warn!(error = %err, "failed to install SIGINT handler");
                None
            }
        };

        match (sigterm.as_mut(), sigint.as_mut()) {
            (Some(term), Some(int)) => {
                tokio::select! {
                    _ = term.recv() => {}
                    _ = int.recv() => {}
                }
            }
            (Some(term), None) => {
                let _signal = term.recv().await;
            }
            (None, Some(int)) => {
                let _signal = int.recv().await;
            }
            (None, None) => {
                if let Err(err) = tokio::signal::ctrl_c().await {
                    warn!(error = %err, "failed to wait for Ctrl+C signal");
                }
            }
        }
    }

    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            warn!(error = %err, "failed to wait for Ctrl+C signal");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pigcode_protocol::HostId;

    #[test]
    fn default_host_reports_current_protocol_version() {
        let host = HostRuntime::new(HostConfig::local_default());
        let summary = host.summary();
        assert_eq!(summary.id, HostId("local".into()));
        assert_eq!(summary.protocol_version, PROTOCOL_VERSION);
        assert!(summary.is_local);
        assert!(!host.is_running());
        assert!(host.bot_service().is_none());
        assert!(host.routine_scheduler().is_none());
    }

    #[tokio::test]
    async fn host_runtime_wires_bot_service_mcp_tools_legacy_migration_and_routine_scheduler() {
        let dir = tempfile::tempdir().expect("host runtime tempdir");
        let schedules_path = dir
            .path()
            .join(crate::bots::routine_scheduler::LEGACY_SCHEDULES_FILE_NAME);
        std::fs::write(
            &schedules_path,
            serde_json::json!([
                {
                    "id": "legacy-1",
                    "name": "Boot Migrated Routine",
                    "projectId": "",
                    "prompt": "Check system status",
                    "intervalMins": 60,
                    "scheduleLabel": "每小时",
                    "enabled": false
                }
            ])
            .to_string(),
        )
        .expect("write legacy schedules.json");

        let mut cfg = HostConfig::resolve(Some(dir.path())).expect("resolve HostConfig");
        cfg.lan_port = None;
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);

        let mut runtime = HostRuntime::start_with_options(opts)
            .await
            .expect("start HostRuntime");

        let bot_service = runtime.bot_service().expect("bot_service wired");
        assert!(runtime.routine_scheduler().is_some());

        // Legacy schedules.json should have been migrated automatically on startup.
        let marker_path = dir
            .path()
            .join(crate::bots::routine_scheduler::LEGACY_SCHEDULES_MIGRATED_FILE_NAME);
        assert!(marker_path.exists());
        let bots = bot_service.list_bots(false).await.expect("list bots");
        assert_eq!(bots.bots.len(), 1);
        assert_eq!(bots.bots[0].slug, "scheduled-assistant");
        let routines = bot_service
            .list_routines(&bots.bots[0].id, 10)
            .await
            .expect("list routines");
        assert_eq!(routines.routines.len(), 1);
        assert_eq!(routines.routines[0].name, "Boot Migrated Routine");

        // All 10 built-in Bot MCP tools must be registered on the shared McpBridge, while the
        // unauthenticated BaseMcp endpoint rejects requests with HTTP 401.
        let mcp_handle = runtime.mcp_bridge_handle().expect("mcp bridge handle");
        let (_cancel_ctrl, cancel_sig) = crate::agents::adapter::CancelSignal::channel();
        let lease = mcp_handle.issue_session_token(crate::agents::mcp_bridge::ToolCallContext {
            host_id: runtime.host_id(),
            thread_id: pigcode_protocol::ThreadId("th_runtime_check".to_owned()),
            run_id: pigcode_protocol::RunId("run_runtime_check".to_owned()),
            bot_id: Some(bots.bots[0].id.0.clone()),
            initiator_kind: "person".to_owned(),
            root_run_id: None,
            handoff_depth: 0,
            permission_mode: None,
            plan_mode: false,
            workspace_path: None,
            cancel: cancel_sig,
            activity_heartbeat: None,
        });
        let endpoint = lease.endpoint();
        let url = url::Url::parse(&endpoint.url).expect("parse mcp url");
        let host = url.host_str().expect("host");
        let port = url.port().expect("port");
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        })
        .to_string();
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            url.path(),
            body.len()
        );
        let mut stream = tokio::net::TcpStream::connect((host, port))
            .await
            .expect("connect mcp");
        tokio::io::AsyncWriteExt::write_all(&mut stream, req.as_bytes())
            .await
            .expect("write tools/list");
        let mut resp = Vec::new();
        let _n = tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut resp)
            .await
            .expect("read tools/list");
        let text = String::from_utf8_lossy(&resp);
        let (_, json_part) = text.split_once("\r\n\r\n").expect("split http");
        let parsed: serde_json::Value = serde_json::from_str(json_part).expect("parse tools/list");
        let tool_names: Vec<&str> = parsed["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        for expected in crate::bots::BUILTIN_BOT_TOOL_NAMES {
            assert!(
                tool_names.contains(expected),
                "missing built-in bot MCP tool `{expected}` in {tool_names:?}"
            );
        }

        runtime.shutdown().await;
        assert!(!runtime.is_running());
    }
}
