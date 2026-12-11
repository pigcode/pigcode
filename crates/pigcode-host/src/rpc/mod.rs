//! Role-segregated JSON-RPC 2.0 routing (`RoleRpcDispatcher`: Desktop full access vs Mobile
//! restricted) and cross-dispatcher real-time notification & Agent instance catalog wiring.

pub mod desktop;
pub mod mobile;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use pigcode_protocol::domain::{
    CapabilityChangeKind, CheckpointPhase, DeviceRole, HostEvent, ThreadEventPayload, ThreadSummary,
};
use pigcode_protocol::methods::desktop_only;
use pigcode_protocol::rpc::{
    ErrorCode, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest,
};
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::agents::acp::{builtin_acp_presets, find_acp_preset};
use crate::agents::claude::CLAUDE_ADAPTER_ID;
use crate::agents::codex::CODEX_ADAPTER_ID;
use crate::agents::{AgentLaunchConfig, ProcessTreeRegistry, RunScheduler};
use crate::capabilities::instance_auth::find_executable_in_path;
use crate::capabilities::{
    CapabilitySecretStore, InstanceAuthManager, InstanceLaunchAuthInput,
    extract_installed_registry_info,
};
use crate::crypto::AgentSecretStore;
use crate::rpc::desktop::management::{
    KEY_AGENT_INSTANCES, KEY_DISMISSED_PRESETS, StoredAgentInstanceConfig, extract_preset_id,
    filter_default_model_placeholder, is_builtin_default_claude_id, is_builtin_default_codex_id,
    is_legacy_bare_acp_placeholder, normalize_legacy_preset_display_name, registry_matches_preset,
    stored_record_from_preset,
};
use crate::settings::SettingsStore;
use crate::transport::{AuthenticatedPeer, BoxFuture, PeerMessageSender, ReadySessionHandler};

pub use desktop::{DesktopRpcDeps, DesktopRpcDispatcher};
pub use mobile::{AgentInstanceConfig, MobileRpcConfig, MobileRpcDispatcher};

/// Maximum time a late-bound [`RoleRpcDispatcher`] waits for `attach` during runtime startup
/// before failing closed.
const ATTACH_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded ring capacity used to deduplicate scheduler-originated `ThreadChanged` events when
/// bridging Desktop-originated events to Mobile subscribers.
const MAX_DEDUP_SCHEDULER_EVENTS: usize = 128;

/// Errors produced while wiring [`RoleRpcDispatcher`].
#[derive(Debug, Error)]
pub enum RoleRpcError {
    #[error("RoleRpcDispatcher has already been attached to Desktop and Mobile dispatchers")]
    AlreadyAttached,
}

/// Optional settings/secret/auth context allowing [`RoleRpcDispatcher`] to synchronize Desktop
/// Agent instance updates into [`MobileRpcDispatcher`]'s in-memory instance catalog.
#[derive(Debug, Clone)]
pub struct InstanceSyncConfig {
    pub settings_store: SettingsStore,
    pub secret_store: AgentSecretStore,
    pub capability_secret_store: CapabilitySecretStore,
    pub profile_dir: PathBuf,
    pub effective_path: Option<OsString>,
    pub instance_auth: Option<InstanceAuthManager>,
    pub disable_ambient_cli_discovery: bool,
}

/// Loads configured Agent instances from `settings.json["agents.instances"]`, unsealing any
/// `local:v1:` secret slots, applying per-instance isolated profiles (`CLAUDE_CONFIG_DIR`,
/// Codex Shadow Home `CODEX_HOME`, `OPENCODE_CONFIG_DIR`, Antigravity `--gemini-dir` /
/// `SSH_CONNECTION` / `env_remove`) + auth fingerprints, synthesizing the default `claude` slot
/// when absent, filtering disabled entries and legacy bare `"acp"` placeholders, and projecting
/// them into [`AgentInstanceConfig`] entries suitable for [`MobileRpcDispatcher`].
#[must_use]
pub fn load_mobile_agent_instances(sync: &InstanceSyncConfig) -> Vec<AgentInstanceConfig> {
    let auth_mgr = sync.instance_auth.clone().unwrap_or_else(|| {
        InstanceAuthManager::new(
            &sync.profile_dir,
            ProcessTreeRegistry::new(&sync.profile_dir),
            sync.effective_path.clone(),
        )
    });

    let (stored, dismissed_presets): (Vec<StoredAgentInstanceConfig>, HashSet<String>) = match sync
        .settings_store
        .load()
    {
        Ok(outcome) => {
            let list = match outcome
                .document
                .get_typed::<Vec<StoredAgentInstanceConfig>>(KEY_AGENT_INSTANCES)
            {
                Ok(Some(mut list)) => {
                    for record in &mut list {
                        normalize_legacy_preset_display_name(record);
                    }
                    list
                }
                Ok(None) => Vec::new(),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to decode settings.json[agents.instances] while syncing mobile Agent instances"
                    );
                    Vec::new()
                }
            };
            let dismissed = match outcome
                .document
                .get_typed::<Vec<String>>(KEY_DISMISSED_PRESETS)
            {
                Ok(Some(items)) => items.into_iter().collect(),
                Ok(None) => HashSet::new(),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to decode settings.json[agents.dismissedPresets] while syncing mobile Agent instances"
                    );
                    HashSet::new()
                }
            };
            (list, dismissed)
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to load settings.json while syncing mobile Agent instances"
            );
            (Vec::new(), HashSet::new())
        }
    };

    let mut instances = Vec::with_capacity(stored.len().saturating_add(2));
    let mut has_default_claude = false;
    let mut has_default_codex = false;
    let mut covered_preset_ids: HashSet<String> = HashSet::new();
    let mut covered_registry_ids: HashSet<String> = HashSet::new();

    for entry in stored {
        // Ignore legacy bare `"acp"` placeholder records lacking a concrete command/preset.
        if is_legacy_bare_acp_placeholder(&entry) {
            continue;
        }
        if is_builtin_default_claude_id(&entry.instance_id) && entry.agent_id == CLAUDE_ADAPTER_ID {
            has_default_claude = true;
        }
        if is_builtin_default_codex_id(&entry.instance_id) && entry.agent_id == CODEX_ADAPTER_ID {
            has_default_codex = true;
        }
        // Only suppress auto-discovery of `preset.id` when the default preset slot itself is
        // stored; extra multi-instances (e.g. `opencode-work`) MUST coexist side-by-side!
        if find_acp_preset(&entry.instance_id).is_some_and(|p| p.id == entry.instance_id) {
            covered_preset_ids.insert(entry.instance_id.clone());
        }
        if let Some(info) = extract_installed_registry_info(&entry.instance_id, &entry.extra) {
            covered_registry_ids.insert(info.registry_id);
        }
        if !entry.enabled {
            continue;
        }

        let api_key = match &entry.secret_slot_id {
            Some(slot_id) => match sync.secret_store.unseal_slot_str(slot_id) {
                Ok(secret) => secret.map(|s| (*s).clone()),
                Err(err) => {
                    warn!(
                        instance_id = %entry.instance_id,
                        slot_id = %slot_id,
                        error = %err,
                        "failed to unseal Agent secret slot while syncing mobile Agent catalog; skipping instance"
                    );
                    continue;
                }
            },
            None => None,
        };

        let secret_env = match entry.secret_env_slot_id.as_deref() {
            Some(slot_id) => match sync.capability_secret_store.unseal_map(slot_id) {
                Ok(map) => map,
                Err(err) => {
                    warn!(
                        instance_id = %entry.instance_id,
                        slot_id,
                        error = %err,
                        "failed to unseal Agent secretEnv slot while syncing mobile Agent catalog; skipping instance"
                    );
                    continue;
                }
            },
            None => BTreeMap::new(),
        };

        let resolved_auth = match auth_mgr.resolve_instance_launch(&InstanceLaunchAuthInput {
            agent_id: &entry.agent_id,
            instance_id: &entry.instance_id,
            binary_path: entry.binary_path.as_deref(),
            launch_args: &entry.launch_args,
            config_dir: entry.config_dir.as_deref(),
            shadow_home: entry.shadow_home.as_deref(),
            gcp_project: entry.gcp_project.as_deref(),
            gcp_location: entry.gcp_location.as_deref(),
            plain_env: &entry.env,
            secret_env: &secret_env,
            legacy_api_key: api_key.as_deref(),
            extra: &entry.extra,
        }) {
            Ok(resolved) => resolved,
            Err(err) => {
                warn!(
                    instance_id = %entry.instance_id,
                    error = %err,
                    "failed to resolve per-instance launch auth while syncing mobile Agent catalog; skipping instance"
                );
                continue;
            }
        };

        let preset_id = extract_preset_id(&entry.extra).or_else(|| {
            find_acp_preset(&entry.instance_id)
                .filter(|p| p.id == entry.instance_id)
                .map(|p| p.id)
        });
        let launch_config = AgentLaunchConfig {
            instance_id: Some(entry.instance_id.clone()),
            binary_path: entry.binary_path,
            launch_args: resolved_auth.launch_args,
            env: resolved_auth.env,
            env_remove: resolved_auth.env_remove,
            api_key: if resolved_auth.suppress_legacy_api_key {
                None
            } else {
                api_key
            },
            effective_path: sync.effective_path.clone(),
            profile_dir: Some(sync.profile_dir.clone()),
            account_fingerprint: Some(resolved_auth.auth_fingerprint),
            extra: entry.extra,
            ..AgentLaunchConfig::default()
        };

        instances.push(AgentInstanceConfig {
            id: entry.instance_id,
            agent_id: entry.agent_id,
            display_name: entry.display_name,
            default_model_id: filter_default_model_placeholder(entry.default_model_id),
            accent_color: entry.accent_color,
            preset_id,
            launch_config,
        });
    }

    // Synthesize built-in default `codex` and `claude` slots when absent from `agents.instances`
    // so Mobile always receives canonical native entries instead of falling back to bare registry.
    for (present, adapter_id) in [
        (has_default_codex, CODEX_ADAPTER_ID),
        (has_default_claude, CLAUDE_ADAPTER_ID),
    ] {
        if present {
            continue;
        }
        let empty_env = BTreeMap::new();
        let empty_extra = Value::Object(Map::new());
        let resolved_auth = auth_mgr
            .resolve_instance_launch(&InstanceLaunchAuthInput {
                agent_id: adapter_id,
                instance_id: adapter_id,
                binary_path: None,
                launch_args: &[],
                config_dir: None,
                shadow_home: None,
                gcp_project: None,
                gcp_location: None,
                plain_env: &empty_env,
                secret_env: &empty_env,
                legacy_api_key: None,
                extra: &empty_extra,
            })
            .ok();
        instances.insert(
            0,
            AgentInstanceConfig {
                id: adapter_id.to_owned(),
                agent_id: adapter_id.to_owned(),
                display_name: None,
                default_model_id: None,
                accent_color: None,
                preset_id: None,
                launch_config: AgentLaunchConfig {
                    instance_id: Some(adapter_id.to_owned()),
                    binary_path: None,
                    launch_args: Vec::new(),
                    env: resolved_auth
                        .as_ref()
                        .map(|r| r.env.clone())
                        .unwrap_or_default(),
                    env_remove: resolved_auth
                        .as_ref()
                        .map(|r| r.env_remove.clone())
                        .unwrap_or_default(),
                    api_key: None,
                    effective_path: sync.effective_path.clone(),
                    profile_dir: Some(sync.profile_dir.clone()),
                    account_fingerprint: resolved_auth.map(|r| r.auth_fingerprint),
                    extra: empty_extra,
                    ..AgentLaunchConfig::default()
                },
            },
        );
    }

    // Include auto-discovered local runnable ACP presets (respecting `agents.dismissedPresets` and
    // deduplicating against stored presets/registry entries) so Mobile `thread.draftOptions` and
    // `thread.create` receive their live discovered models too.
    if !sync.disable_ambient_cli_discovery {
        let search_path = sync
            .effective_path
            .clone()
            .or_else(|| std::env::var_os("PATH"));
        let empty_env = BTreeMap::new();
        for preset in builtin_acp_presets() {
            if dismissed_presets.contains(&preset.id)
                || covered_preset_ids.contains(&preset.id)
                || covered_registry_ids
                    .iter()
                    .any(|reg_id| registry_matches_preset(reg_id, &preset.id))
            {
                continue;
            }
            let Some(found_path) = preset
                .binary_candidates
                .iter()
                .find_map(|candidate| find_executable_in_path(candidate, search_path.as_deref()))
            else {
                continue;
            };

            let mut transient = stored_record_from_preset(&preset);
            transient.binary_path = Some(found_path);
            let resolved_auth = auth_mgr
                .resolve_instance_launch(&InstanceLaunchAuthInput {
                    agent_id: &transient.agent_id,
                    instance_id: &transient.instance_id,
                    binary_path: transient.binary_path.as_deref(),
                    launch_args: &transient.launch_args,
                    config_dir: None,
                    shadow_home: None,
                    gcp_project: None,
                    gcp_location: None,
                    plain_env: &empty_env,
                    secret_env: &empty_env,
                    legacy_api_key: None,
                    extra: &transient.extra,
                })
                .ok();

            instances.push(AgentInstanceConfig {
                id: transient.instance_id.clone(),
                agent_id: transient.agent_id,
                display_name: transient.display_name,
                default_model_id: None,
                accent_color: transient.accent_color,
                preset_id: Some(preset.id.clone()),
                launch_config: AgentLaunchConfig {
                    instance_id: Some(transient.instance_id),
                    binary_path: transient.binary_path,
                    launch_args: resolved_auth
                        .as_ref()
                        .map(|r| r.launch_args.clone())
                        .unwrap_or(transient.launch_args),
                    env: resolved_auth
                        .as_ref()
                        .map(|r| r.env.clone())
                        .unwrap_or_default(),
                    env_remove: resolved_auth
                        .as_ref()
                        .map(|r| r.env_remove.clone())
                        .unwrap_or_default(),
                    api_key: None,
                    effective_path: sync.effective_path.clone(),
                    profile_dir: Some(sync.profile_dir.clone()),
                    account_fingerprint: resolved_auth.map(|r| r.auth_fingerprint),
                    extra: transient.extra,
                    ..AgentLaunchConfig::default()
                },
            });
        }
    }

    instances
}

struct AttachedDispatchers {
    desktop: DesktopRpcDispatcher,
    mobile: MobileRpcDispatcher,
    instance_sync: Option<InstanceSyncConfig>,
}

struct RoleRpcInner {
    attached: OnceLock<AttachedDispatchers>,
    ready_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    bridge_handle: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for RoleRpcInner {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

/// Unified [`ReadySessionHandler`] enforcing strict role-based JSON-RPC 2.0 routing:
///
/// - [`DeviceRole::Mobile`] connections are routed exclusively to [`MobileRpcDispatcher`]
///   (restricted shared-method allowlist, `rootPath`/host-path redaction, 50ms `thread.delta`
///   coalescing, unconditional `FORBIDDEN` rejection of all Desktop-only methods).
/// - [`DeviceRole::Desktop`] connections are routed exclusively to [`DesktopRpcDispatcher`]
///   (all canonical shared and Desktop-only methods, unredacted `rootPath`, unthrottled event streams).
///
/// Also bridges Desktop-originated [`HostEvent`]s (`ProjectChanged`, manual `CheckpointCreated`,
/// and non-scheduler `ThreadChanged`) into [`MobileRpcDispatcher`] without duplicating events
/// already delivered directly from [`RunScheduler`], and keeps Mobile's Agent instance catalog
/// synchronized after Desktop `agent.configure` mutations.
#[derive(Clone)]
pub struct RoleRpcDispatcher {
    inner: Arc<RoleRpcInner>,
}

impl fmt::Debug for RoleRpcDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoleRpcDispatcher")
            .field("attached", &self.is_attached())
            .finish()
    }
}

impl RoleRpcDispatcher {
    /// Creates an immediately-attached [`RoleRpcDispatcher`] routing between `desktop` and `mobile`.
    #[must_use]
    pub fn new(desktop: DesktopRpcDispatcher, mobile: MobileRpcDispatcher) -> Self {
        let dispatcher = Self::new_deferred();
        if let Err(err) = dispatcher.attach(desktop, mobile, None, None) {
            debug!(error = %err, "unexpected attach error on fresh RoleRpcDispatcher");
        }
        dispatcher
    }

    /// Creates an immediately-attached [`RoleRpcDispatcher`] wired with [`RunScheduler`] event
    /// deduplication and optional Agent instance catalog synchronization.
    #[must_use]
    pub fn new_with_scheduler(
        desktop: DesktopRpcDispatcher,
        mobile: MobileRpcDispatcher,
        scheduler: &RunScheduler,
        instance_sync: Option<InstanceSyncConfig>,
    ) -> Self {
        let dispatcher = Self::new_deferred();
        if let Err(err) = dispatcher.attach(desktop, mobile, Some(scheduler), instance_sync) {
            debug!(error = %err, "unexpected attach error on fresh RoleRpcDispatcher");
        }
        dispatcher
    }

    /// Creates a deferred [`RoleRpcDispatcher`] that can be passed into
    /// [`crate::transport::TransportService::start`] before `DesktopRpcDispatcher` and
    /// `MobileRpcDispatcher` are constructed, then finalized via [`Self::attach`].
    #[must_use]
    pub fn new_deferred() -> Self {
        let (ready_tx, _) = watch::channel(false);
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            inner: Arc::new(RoleRpcInner {
                attached: OnceLock::new(),
                ready_tx,
                shutdown_tx,
                bridge_handle: Mutex::new(None),
            }),
        }
    }

    /// Attaches `desktop` and `mobile` dispatchers once during runtime bootstrap, starts the
    /// Desktop -> Mobile event bridge, and unblocks any connections that arrived during startup.
    pub fn attach(
        &self,
        desktop: DesktopRpcDispatcher,
        mobile: MobileRpcDispatcher,
        scheduler: Option<&RunScheduler>,
        instance_sync: Option<InstanceSyncConfig>,
    ) -> Result<(), RoleRpcError> {
        let desktop_rx = desktop.subscribe_events();
        let scheduler_rx = scheduler.map(RunScheduler::subscribe_events);
        let mobile_for_bridge = mobile.clone();
        let instance_sync_for_bridge = instance_sync.clone();
        let shutdown_rx = self.inner.shutdown_tx.subscribe();

        let attached = AttachedDispatchers {
            desktop,
            mobile,
            instance_sync,
        };
        if self.inner.attached.set(attached).is_err() {
            return Err(RoleRpcError::AlreadyAttached);
        }

        // Synchronize persisted Agent instances immediately on startup.
        self.sync_mobile_instances();

        if let Ok(rt_handle) = tokio::runtime::Handle::try_current() {
            let join = rt_handle.spawn(run_desktop_to_mobile_event_bridge(
                desktop_rx,
                scheduler_rx,
                mobile_for_bridge,
                instance_sync_for_bridge,
                shutdown_rx,
            ));
            let mut guard = self
                .inner
                .bridge_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(join);
        } else {
            debug!(
                "RoleRpcDispatcher attached outside a Tokio runtime; cross-dispatcher event bridge disabled"
            );
        }

        let _prev = self.inner.ready_tx.send_replace(true);
        Ok(())
    }

    /// Returns `true` once `desktop` and `mobile` dispatchers have been attached.
    #[must_use]
    pub fn is_attached(&self) -> bool {
        self.inner.attached.get().is_some()
    }

    /// Borrows the attached [`DesktopRpcDispatcher`], if initialized.
    #[must_use]
    pub fn desktop(&self) -> Option<&DesktopRpcDispatcher> {
        self.inner.attached.get().map(|a| &a.desktop)
    }

    /// Borrows the attached [`MobileRpcDispatcher`], if initialized.
    #[must_use]
    pub fn mobile(&self) -> Option<&MobileRpcDispatcher> {
        self.inner.attached.get().map(|a| &a.mobile)
    }

    /// Reloads persisted `settings.json["agents.instances"]` and pushes them to
    /// [`MobileRpcDispatcher`] when an [`InstanceSyncConfig`] is attached.
    pub fn sync_mobile_instances(&self) {
        let Some(attached) = self.inner.attached.get() else {
            return;
        };
        let Some(sync) = attached.instance_sync.as_ref() else {
            return;
        };
        let instances = load_mobile_agent_instances(sync);
        let default_instance_id = sync
            .settings_store
            .load()
            .ok()
            .and_then(|outcome| {
                outcome
                    .document
                    .get_typed::<pigcode_protocol::AgentDefaultsConfig>(
                        crate::rpc::desktop::management::KEY_AGENT_DEFAULTS,
                    )
                    .ok()
                    .flatten()
            })
            .and_then(|d| d.default_selection)
            .map(|s| s.instance_id);
        attached
            .mobile
            .set_instances(instances, default_instance_id);
    }

    /// Dispatches a local (in-process embedded desktop) JSON-RPC 2.0 request and synchronizes
    /// any host-level side effects (`agent.configure`, `host.setName`) to Mobile clients.
    pub async fn dispatch_local(&self, request: RpcRequest) -> RpcMessage {
        let Some(attached) = self.wait_attached().await else {
            return RpcMessage::Failure(RpcFailure::new(
                request.id,
                RpcError::new(
                    ErrorCode::InternalError,
                    "host RPC dispatcher is not ready or shutting down",
                ),
            ));
        };

        let method = request.method.clone();
        let response = attached.desktop.dispatch_local(request).await;
        self.after_desktop_success(&method, &response, attached)
            .await;
        response
    }

    /// Stops the cross-dispatcher event bridge and gracefully shuts down both Mobile and Desktop
    /// dispatchers.
    pub async fn shutdown(&self) {
        let _prev = self.inner.shutdown_tx.send_replace(true);
        let handle = {
            let mut guard = self
                .inner
                .bridge_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        if let Some(join) = handle
            && let Err(err) = join.await
        {
            debug!(
                error = %err,
                "RoleRpcDispatcher event bridge task ended with join error"
            );
        }

        if let Some(attached) = self.inner.attached.get() {
            attached.mobile.shutdown().await;
            attached.desktop.shutdown();
        }
    }

    async fn after_desktop_success(
        &self,
        method: &str,
        response: &RpcMessage,
        attached: &AttachedDispatchers,
    ) {
        if !matches!(response, RpcMessage::Success(_)) {
            return;
        }
        match method {
            desktop_only::AGENT_CONFIGURE
            | desktop_only::AGENT_DELETE
            | desktop_only::ACP_REGISTRY_INSTALL
            | desktop_only::ACP_REGISTRY_UNINSTALL
            | desktop_only::AGENT_AUTH_START
            | desktop_only::AGENT_AUTH_RESPOND
            | desktop_only::AGENT_AUTH_LOGOUT
            | desktop_only::AGENT_VERSION_UPDATE
            | desktop_only::AGENT_DEFAULTS_SET => {
                self.sync_mobile_instances();
            }
            desktop_only::HOST_SET_NAME => {
                attached.mobile.notify_host_status_changed().await;
            }
            _ => {}
        }
    }

    async fn wait_attached(&self) -> Option<&AttachedDispatchers> {
        if let Some(attached) = self.inner.attached.get() {
            return Some(attached);
        }

        let mut ready_rx = self.inner.ready_tx.subscribe();
        let mut shutdown_rx = self.inner.shutdown_tx.subscribe();

        let wait_fut = async {
            loop {
                if let Some(attached) = self.inner.attached.get() {
                    return Some(attached);
                }
                if *shutdown_rx.borrow() {
                    return None;
                }
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            return None;
                        }
                    }
                    changed = ready_rx.changed() => {
                        if changed.is_err() {
                            return self.inner.attached.get();
                        }
                    }
                }
            }
        };

        tokio::time::timeout(ATTACH_READY_TIMEOUT, wait_fut)
            .await
            .unwrap_or(None)
    }
}

impl ReadySessionHandler for RoleRpcDispatcher {
    fn on_connected(
        &self,
        peer: AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            let Some(attached) = this.wait_attached().await else {
                warn!(
                    device_id = %peer.device_id.0,
                    role = ?peer.role,
                    "closing peer session because RoleRpcDispatcher was not attached before shutdown/timeout"
                );
                sender.close();
                return;
            };

            match peer.role {
                DeviceRole::Mobile => attached.mobile.on_connected(peer, sender).await,
                DeviceRole::Desktop => attached.desktop.on_connected(peer, sender).await,
            }
        })
    }

    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage> {
        let this = self.clone();
        Box::pin(async move {
            let Some(attached) = this.wait_attached().await else {
                return RpcMessage::Failure(RpcFailure::new(
                    request.id,
                    RpcError::new(
                        ErrorCode::InternalError,
                        "host RPC dispatcher is not ready or shutting down",
                    ),
                ));
            };

            match peer.role {
                DeviceRole::Mobile => {
                    // Hard role boundary: Mobile sessions NEVER touch DesktopRpcDispatcher.
                    attached.mobile.handle_request(peer, request, sender).await
                }
                DeviceRole::Desktop => {
                    let method = request.method.clone();
                    let response = attached.desktop.handle_request(peer, request, sender).await;
                    this.after_desktop_success(&method, &response, attached)
                        .await;
                    response
                }
            }
        })
    }

    fn handle_notification(
        &self,
        peer: AuthenticatedPeer,
        notification: RpcNotification,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            let Some(attached) = this.wait_attached().await else {
                return;
            };
            match peer.role {
                DeviceRole::Mobile => {
                    attached
                        .mobile
                        .handle_notification(peer, notification, sender)
                        .await
                }
                DeviceRole::Desktop => {
                    attached
                        .desktop
                        .handle_notification(peer, notification, sender)
                        .await
                }
            }
        })
    }

    fn on_disconnected(&self, peer: AuthenticatedPeer) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            let Some(attached) = this.inner.attached.get() else {
                return;
            };
            match peer.role {
                DeviceRole::Mobile => attached.mobile.on_disconnected(peer).await,
                DeviceRole::Desktop => attached.desktop.on_disconnected(peer).await,
            }
        })
    }
}

/// Bridges Desktop-originated [`HostEvent`] notifications into [`MobileRpcDispatcher`] while
/// avoiding duplicates of events that [`MobileRpcDispatcher`] already receives directly from
/// [`RunScheduler::subscribe_events`].
async fn run_desktop_to_mobile_event_bridge(
    mut desktop_rx: broadcast::Receiver<HostEvent>,
    mut scheduler_rx: Option<broadcast::Receiver<HostEvent>>,
    mobile: MobileRpcDispatcher,
    instance_sync: Option<InstanceSyncConfig>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut seen_scheduler_threads: VecDeque<ThreadSummary> =
        VecDeque::with_capacity(MAX_DEDUP_SCHEDULER_EVENTS);

    loop {
        let received = tokio::select! {
            biased;
            () = wait_shutdown(&mut shutdown_rx) => break,
            res = desktop_rx.recv() => res,
        };

        match received {
            Ok(event) => match event {
                // `CapabilitiesChanged::Agents` can originate asynchronously (e.g. background
                // `account.signInStart` OAuth completion); re-sync Mobile's instance catalog
                // BEFORE forwarding the event so Mobile sees the new Account Pool env/fingerprint.
                HostEvent::CapabilitiesChanged {
                    kind: CapabilityChangeKind::Agents,
                    ..
                } => {
                    if let Some(ref sync) = instance_sync {
                        let instances = load_mobile_agent_instances(sync);
                        mobile.set_instances(instances, None);
                    }
                    mobile.publish_event(event);
                }
                // `ProjectChanged` and other `CapabilitiesChanged` events are emitted by
                // Desktop management paths (never RunScheduler). `MobileRpcDispatcher` strips
                // `rootPath` before delivering to mobile connections.
                HostEvent::ProjectChanged { .. } | HostEvent::CapabilitiesChanged { .. } => {
                    mobile.publish_event(event);
                }
                // Manual checkpoints are emitted only by Desktop `checkpoint.create` (scheduler emits
                // `Baseline` and `Final` checkpoints directly onto its own broadcast bus).
                HostEvent::ThreadEvent {
                    event: ref thread_ev,
                } if matches!(
                    thread_ev.payload,
                    ThreadEventPayload::CheckpointCreated {
                        phase: CheckpointPhase::Manual,
                        ..
                    }
                ) =>
                {
                    mobile.publish_event(event);
                }
                // Desktop emits `ThreadChanged` on `thread.create`, `thread.update`, `worktree.create`,
                // and `checkpoint.create`. Deduplicate against `scheduler_rx` so scheduler-originated
                // status transitions are not forwarded twice.
                HostEvent::ThreadChanged { ref thread } => {
                    if let Some(sched_rx) = scheduler_rx.as_mut() {
                        drain_scheduler_thread_changes(sched_rx, &mut seen_scheduler_threads);
                        if remove_matching_summary(&mut seen_scheduler_threads, thread) {
                            continue;
                        }
                        mobile.publish_event(event);
                    }
                }
                // Strictly scheduler-bus-originated streams already consumed directly by
                // MobileRpcDispatcher (`BotService` emits onto `scheduler.event_sender()`).
                HostEvent::ThreadEvent { .. }
                | HostEvent::ThreadDelta { .. }
                | HostEvent::ThreadContextUsageUpdated { .. }
                | HostEvent::ThreadRewound { .. }
                | HostEvent::RequestPending { .. }
                | HostEvent::RequestResolved { .. }
                | HostEvent::BotChanged { .. }
                | HostEvent::BotTaskChanged { .. }
                | HostEvent::BotItemChanged { .. }
                | HostEvent::BotRoutineRunChanged { .. }
                | HostEvent::BotEstopChanged { .. }
                | HostEvent::BotLearningChanged { .. }
                | HostEvent::BotConnectorChanged { .. }
                | HostEvent::BotConnectorPairingChanged { .. }
                | HostEvent::BotChannelChanged { .. }
                | HostEvent::BotChannelMessageAppended { .. }
                | HostEvent::BotChannelDispatchChanged { .. } => {}
            },
            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                warn!(
                    skipped,
                    "RoleRpcDispatcher Desktop->Mobile event bridge lagged"
                );
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }
}

fn drain_scheduler_thread_changes(
    sched_rx: &mut broadcast::Receiver<HostEvent>,
    seen: &mut VecDeque<ThreadSummary>,
) {
    loop {
        match sched_rx.try_recv() {
            Ok(HostEvent::ThreadChanged { thread }) => {
                if seen.len() >= MAX_DEDUP_SCHEDULER_EVENTS {
                    let _dropped = seen.pop_front();
                }
                seen.push_back(thread);
            }
            Ok(_) => {}
            Err(broadcast::error::TryRecvError::Lagged(_)) => {
                seen.clear();
            }
            Err(broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed) => {
                break;
            }
        }
    }
}

fn remove_matching_summary(seen: &mut VecDeque<ThreadSummary>, target: &ThreadSummary) -> bool {
    if let Some(pos) = seen.iter().position(|item| item == target) {
        let _removed = seen.remove(pos);
        true
    } else {
        false
    }
}

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}
