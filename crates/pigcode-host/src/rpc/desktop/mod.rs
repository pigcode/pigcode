//! Desktop full-access (`DeviceRole::Desktop`) JSON-RPC 2.0 dispatcher and full unredacted
//! [`HostEvent`] broadcast bus (RFC 01 §2.4 & §5.2).
//!
//! Exposes all canonical shared and desktop-only v1 RPC methods (including Bots and Desktop activity),
//! preserves full `ProjectSummary.rootPath`, delivers unthrottled & unredacted [`HostEvent`]
//! streams to both local M2 Rune desktop subscribers and connected remote Desktop peers, and
//! implements [`ReadySessionHandler`] for direct integration into Wave 4b `rpc/mod.rs`.

pub mod attachments;
pub mod bots;
pub mod capabilities;
pub mod checkpoints;
mod idle_compaction;
pub mod kb;
pub mod management;
pub mod projects;
pub mod runs;
pub mod threads;
pub mod worktrees;

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex, RwLock, Weak};

use pigcode_protocol::bots::{
    BotChangedParams, BotChannelChangedParams, BotChannelDispatchChangedParams,
    BotChannelMessageAppendedParams, BotConnectorChangedParams, BotConnectorPairingChangedParams,
    BotEstopChangedParams, BotItemChangedParams, BotLearningChangedParams,
    BotRoutineRunChangedParams, BotTaskChangedParams,
};
use pigcode_protocol::domain::{CommandId, DeviceId, DeviceRole, HostEvent, HostId, ThreadId};
use pigcode_protocol::kb::{KbChangedParams, KbId, KbNoteChangedParams, KbSchemaChangedParams};
use pigcode_protocol::methods::{
    self, CapabilitiesChangedParams, ProjectChangedParams, RequestPendingParams,
    RequestResolvedParams, ThreadChangedParams, ThreadContextUsageParams, ThreadDeltaParams,
    ThreadEventParams, ThreadRewoundParams, desktop_only, notifications, shared,
};
use pigcode_protocol::rpc::{
    ErrorCode, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest, RpcSuccess,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Mutex as TokioMutex, OwnedMutexGuard, broadcast, watch};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::{ApprovalError, ProcessTreeRegistry, RunScheduler, SchedulerError};
use crate::bots::{
    BotAgentResolver, BotError, BotRoutineScheduler, BotService, ResolvedBotAgentInstance,
};
use crate::capabilities::{
    AcpRegistryManager, AgentUsageManager, AgentVersionManager, CapabilitySecretStore,
    InstanceAuthManager, McpManager, SkillsManager,
};
use crate::config::HostConfig;
use crate::crypto::{AgentSecretStore, MasterKey};
use crate::git::{CheckpointEngine, GitCli, GitError};
use crate::kb::KnowledgeBaseManager;
use crate::push::DesktopActivityTracker;
use crate::settings::SettingsStore;
use crate::storage::{StorageError, StorageHandle};
use crate::terminal::{RemoteTerminalManager, TerminalNotificationSink};
use crate::transport::{
    AuthenticatedPeer, BoxFuture, DeviceStoreError, PairingManagerError, PeerMessageSender,
    ReadySessionHandler, RelayClientError, SessionSendError, TransportError, TransportService,
};

/// Default capacity for [`DesktopRpcDispatcher`]'s unified unredacted [`HostEvent`] broadcast bus.
pub const DEFAULT_DESKTOP_EVENT_BUS_CAPACITY: usize = 512;

/// Dependencies required to construct a [`DesktopRpcDispatcher`].
#[derive(Clone)]
pub struct DesktopRpcDeps {
    pub storage: StorageHandle,
    pub scheduler: RunScheduler,
    pub transport: Arc<TransportService>,
    pub settings_store: SettingsStore,
    pub secret_store: AgentSecretStore,
    pub capability_secret_store: CapabilitySecretStore,
    pub mcp_manager: McpManager,
    pub skills_manager: SkillsManager,
    pub acp_registry: AcpRegistryManager,
    pub agent_versions: AgentVersionManager,
    pub agent_usage: AgentUsageManager,
    pub instance_auth: InstanceAuthManager,
    pub process_tree: ProcessTreeRegistry,
    pub git_cli: GitCli,
    pub checkpoints: CheckpointEngine,
    pub terminals: RemoteTerminalManager,
    pub kb_manager: KnowledgeBaseManager,
    pub profile_dir: PathBuf,
    pub effective_path: Option<OsString>,
    pub runtime: String,
    pub event_bus_capacity: usize,
    pub disable_ambient_cli_discovery: bool,
}

impl DesktopRpcDeps {
    /// Builds [`DesktopRpcDeps`] from standard host kernel components.
    #[must_use]
    pub fn from_host_components(
        host_config: &HostConfig,
        storage: StorageHandle,
        scheduler: RunScheduler,
        transport: Arc<TransportService>,
        settings_store: SettingsStore,
        master_key: MasterKey,
        kb_manager: Option<KnowledgeBaseManager>,
    ) -> Self {
        let checkpoints = scheduler.checkpoints().clone();
        let git_cli = checkpoints.cli().clone();
        let effective_path = Some(host_config.effective_path());
        let mcp_manager = scheduler.mcp_manager().unwrap_or_else(|| {
            McpManager::new(
                &host_config.profile_dir,
                settings_store.clone(),
                master_key.clone(),
                effective_path.clone(),
            )
        });
        let skills_manager = scheduler.skills_manager().unwrap_or_else(|| {
            SkillsManager::new(&host_config.profile_dir, settings_store.clone())
        });
        let acp_registry =
            AcpRegistryManager::new(&host_config.profile_dir, effective_path.clone());
        let capability_secret_store =
            CapabilitySecretStore::in_profile_dir(&host_config.profile_dir, master_key.clone());
        let process_tree = ProcessTreeRegistry::new(&host_config.profile_dir);
        let agent_versions = AgentVersionManager::new(effective_path.clone(), process_tree.clone());
        let agent_usage = scheduler.agent_usage().unwrap_or_else(|| {
            AgentUsageManager::new(effective_path.clone(), process_tree.clone())
        });
        let instance_auth = InstanceAuthManager::new(
            &host_config.profile_dir,
            process_tree.clone(),
            effective_path.clone(),
        );
        let secret_store = AgentSecretStore::in_profile_dir(&host_config.profile_dir, master_key);
        let terminals = RemoteTerminalManager::new(effective_path.clone());
        let kb_manager = kb_manager.unwrap_or_else(|| {
            KnowledgeBaseManager::start(
                host_config.profile_dir.clone(),
                storage.clone(),
                transport.host_id(),
            )
        });
        Self {
            storage,
            scheduler,
            transport,
            settings_store,
            secret_store,
            capability_secret_store,
            mcp_manager,
            skills_manager,
            acp_registry,
            agent_versions,
            agent_usage,
            instance_auth,
            process_tree,
            git_cli,
            checkpoints,
            terminals,
            kb_manager,
            profile_dir: host_config.profile_dir.clone(),
            effective_path,
            runtime: host_config.runtime.clone(),
            event_bus_capacity: DEFAULT_DESKTOP_EVENT_BUS_CAPACITY,
            disable_ambient_cli_discovery: false,
        }
    }
}

/// Caller metadata attached to a single Desktop JSON-RPC 2.0 invocation.
#[derive(Debug, Clone, Default)]
pub(crate) struct CallContext {
    pub peer_connection_id: Option<Uuid>,
    pub device_id: Option<DeviceId>,
}

impl CallContext {
    pub(crate) fn local() -> Self {
        Self::default()
    }

    fn topic_draft_owner(&self) -> String {
        self.device_id
            .as_ref()
            .map_or_else(|| "desktop".into(), |id| format!("desktop:{}", id.0))
    }

    pub(crate) fn for_peer(peer: &AuthenticatedPeer) -> Self {
        Self {
            peer_connection_id: Some(peer.connection_id),
            device_id: Some(peer.device_id.clone()),
        }
    }
}

struct DesktopPeerEntry {
    sender: PeerMessageSender,
    subscribed_threads: HashSet<ThreadId>,
    subscribed_kbs: HashSet<KbId>,
}

pub(crate) struct DesktopRpcInner {
    pub(crate) deps: DesktopRpcDeps,
    pub(crate) bot_service: RwLock<Option<BotService>>,
    pub(crate) routine_scheduler: RwLock<Option<BotRoutineScheduler>>,
    pub(crate) desktop_activity: RwLock<Option<DesktopActivityTracker>>,
    pub(crate) events_tx: broadcast::Sender<HostEvent>,
    peers: RwLock<HashMap<Uuid, DesktopPeerEntry>>,
    command_locks: StdMutex<HashMap<CommandId, Weak<TokioMutex<()>>>>,
    pub(crate) agent_config_lock: StdMutex<()>,
    pub(crate) prepared_agents: management::prepared::PreparedCatalog,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for DesktopRpcInner {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

impl DesktopRpcInner {
    pub(crate) fn host_id(&self) -> HostId {
        self.deps.transport.host_id()
    }

    pub(crate) fn bot_service(&self) -> Option<BotService> {
        self.bot_service
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn routine_scheduler(&self) -> Option<BotRoutineScheduler> {
        self.routine_scheduler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn desktop_activity(&self) -> Option<DesktopActivityTracker> {
        self.desktop_activity
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Broadcasts a full unredacted [`HostEvent`] to both in-process desktop subscribers and
    /// all connected remote `DeviceRole::Desktop` peers without throttling or path redaction.
    pub(crate) fn emit_host_event(&self, event: HostEvent) {
        if self.events_tx.send(event.clone()).is_err() {
            debug!("no active local desktop HostEvent subscribers");
        }
        self.forward_event_to_peers(&event);
    }

    fn forward_event_to_peers(&self, event: &HostEvent) {
        let notification = match host_event_to_notification(event) {
            Ok(n) => n,
            Err(err) => {
                warn!(error = %err, "failed to serialize Desktop RPC notification");
                return;
            }
        };

        enum EventTarget<'a> {
            All,
            Thread(&'a ThreadId),
            Kb(&'a KbId),
        }

        let target = match event {
            HostEvent::ThreadEvent { event } => EventTarget::Thread(&event.thread_id),
            HostEvent::ThreadDelta { thread_id, .. }
            | HostEvent::ThreadContextUsageUpdated { thread_id, .. }
            | HostEvent::ThreadRewound { thread_id, .. } => EventTarget::Thread(thread_id),
            HostEvent::KbNoteChanged { kb_id, .. } | HostEvent::KbSchemaChanged { kb_id, .. } => {
                EventTarget::Kb(kb_id)
            }
            HostEvent::ProjectChanged { .. }
            | HostEvent::ThreadChanged { .. }
            | HostEvent::RequestPending { .. }
            | HostEvent::RequestResolved { .. }
            | HostEvent::CapabilitiesChanged { .. }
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
            | HostEvent::BotChannelDispatchChanged { .. }
            | HostEvent::KbChanged { .. } => EventTarget::All,
        };

        let recipients: Vec<(Uuid, PeerMessageSender)> = {
            let guard = self
                .peers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter(|(_, entry)| match target {
                    EventTarget::Thread(tid) => entry.subscribed_threads.contains(tid),
                    EventTarget::Kb(kb_id) => entry.subscribed_kbs.contains(kb_id),
                    EventTarget::All => true,
                })
                .map(|(conn_id, entry)| (*conn_id, entry.sender.clone()))
                .collect()
        };

        let mut closed_peers = Vec::new();
        for (conn_id, sender) in recipients {
            match sender.try_send_notification(notification.clone()) {
                Ok(()) => {}
                Err(SessionSendError::QueueFull) => {
                    warn!(
                        connection_id = %conn_id,
                        method = %notification.method,
                        "dropping desktop notification: peer outbound queue is full"
                    );
                }
                Err(SessionSendError::Closed) => {
                    closed_peers.push(conn_id);
                }
            }
        }

        if !closed_peers.is_empty() {
            let mut guard = self
                .peers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for conn_id in closed_peers {
                let _removed = guard.remove(&conn_id);
            }
        }
    }

    pub(crate) fn terminal_sink_for_peer(
        &self,
        connection_id: Uuid,
    ) -> Option<TerminalNotificationSink> {
        let sender = self
            .peers
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&connection_id)
            .map(|entry| entry.sender.clone())?;
        Some(Arc::new(move |notif| sender.try_send_notification(notif)))
    }

    pub(crate) fn subscribe_peer_thread(&self, connection_id: Uuid, thread_id: ThreadId) -> bool {
        let mut guard = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get_mut(&connection_id)
            .is_some_and(|entry| entry.subscribed_threads.insert(thread_id))
    }

    pub(crate) fn unsubscribe_peer_thread(
        &self,
        connection_id: Uuid,
        thread_id: &ThreadId,
    ) -> bool {
        let mut guard = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get_mut(&connection_id)
            .is_some_and(|entry| entry.subscribed_threads.remove(thread_id))
    }

    pub(crate) fn subscribe_peer_kb(&self, connection_id: Uuid, kb_id: KbId) -> bool {
        let mut guard = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get_mut(&connection_id)
            .is_some_and(|entry| entry.subscribed_kbs.insert(kb_id))
    }

    pub(crate) fn unsubscribe_peer_kb(&self, connection_id: Uuid, kb_id: &KbId) -> bool {
        let mut guard = self
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get_mut(&connection_id)
            .is_some_and(|entry| entry.subscribed_kbs.remove(kb_id))
    }

    /// Serializes concurrent idempotent calls carrying the same `command_id` so the second call
    /// cleanly replays the persisted receipt instead of racing to create duplicate threads/runs.
    pub(crate) async fn lock_command_id(&self, command_id: &CommandId) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut map = self
                .command_locks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = map.get(command_id).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(TokioMutex::new(()));
                map.insert(command_id.clone(), Arc::downgrade(&fresh));
                map.retain(|_, weak| weak.strong_count() > 0);
                fresh
            }
        };
        mutex.lock_owned().await
    }
}

/// Full-access JSON-RPC 2.0 dispatcher serving `DeviceRole::Desktop` remote clients and
/// embedded local M2 Rune desktop clients across all canonical shared and desktop-only v1 RPC methods.
#[derive(Clone)]
pub struct DesktopRpcDispatcher {
    inner: Arc<DesktopRpcInner>,
}

impl fmt::Debug for DesktopRpcDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopRpcDispatcher")
            .field("host_id", &self.inner.host_id())
            .field("runtime", &self.inner.deps.runtime)
            .finish()
    }
}

struct DesktopBotAgentResolver {
    inner: Weak<DesktopRpcInner>,
}

impl fmt::Debug for DesktopBotAgentResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DesktopBotAgentResolver").finish()
    }
}

impl BotAgentResolver for DesktopBotAgentResolver {
    fn resolve_instance(&self, requested_id: &str) -> Result<ResolvedBotAgentInstance, BotError> {
        self.resolve_for_project(requested_id, None)
    }
    fn resolve_for_project(
        &self,
        requested_id: &str,
        project: Option<&str>,
    ) -> Result<ResolvedBotAgentInstance, BotError> {
        let inner = self.inner.upgrade().ok_or_else(|| {
            BotError::Conflict("desktop rpc dispatcher is shutting down".to_owned())
        })?;
        let resolved = management::resolve_for_project(&inner, requested_id, project).map_err(
            |err| match err.code {
                ErrorCode::InvalidParams => BotError::InvalidInput(err.message),
                ErrorCode::Conflict => BotError::Conflict(err.message),
                _ => BotError::InvalidInput(err.message),
            },
        )?;
        Ok(ResolvedBotAgentInstance {
            agent_id: resolved.agent_id,
            instance_id: resolved.instance_id,
            enabled: resolved.enabled,
            default_model_id: resolved.default_model_id,
            launch_config: resolved.launch_config,
        })
    }
}

impl DesktopRpcDispatcher {
    /// Creates a new [`DesktopRpcDispatcher`] and spawns the background event forwarder bridging
    /// [`RunScheduler::subscribe_events`] onto this dispatcher's full unredacted event bus.
    #[must_use]
    pub fn new(mut deps: DesktopRpcDeps) -> Self {
        deps.scheduler
            .registry()
            .probes
            .attach(deps.secret_store.model_snapshots(&deps.profile_dir));
        if deps.event_bus_capacity == 0 {
            deps.event_bus_capacity = DEFAULT_DESKTOP_EVENT_BUS_CAPACITY;
        }
        let (events_tx, _) = broadcast::channel(deps.event_bus_capacity);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let scheduler_rx = deps.scheduler.subscribe_events();
        let kb_rx = deps.kb_manager.subscribe_events();

        let inner = Arc::new(DesktopRpcInner {
            deps,
            bot_service: RwLock::new(None),
            routine_scheduler: RwLock::new(None),
            desktop_activity: RwLock::new(None),
            events_tx,
            peers: RwLock::new(HashMap::new()),
            command_locks: StdMutex::new(HashMap::new()),
            agent_config_lock: StdMutex::new(()),
            prepared_agents: management::prepared::PreparedCatalog::default(),
            shutdown_tx,
        });

        spawn_scheduler_event_bridge(Arc::downgrade(&inner), scheduler_rx, kb_rx, shutdown_rx);
        Self { inner }
    }

    /// Returns a weak-backed [`BotAgentResolver`] that resolves stored Agent instances, built-in
    /// ACP presets, and native adapters (with full isolated auth/env/binary launch config) without
    /// introducing an `Arc` cycle with [`BotService`].
    #[must_use]
    pub fn bot_agent_resolver(&self) -> Arc<dyn BotAgentResolver> {
        Arc::new(DesktopBotAgentResolver {
            inner: Arc::downgrade(&self.inner),
        })
    }

    /// Attaches or replaces the host [`BotService`] used to serve Bot RPCs and enrich Bot-thread
    /// `run.start` calls with frozen `SOUL.md`/`MEMORY.md` context and per-run MCP session leases.
    pub fn set_bot_service(&self, service: Option<BotService>) {
        if let Some(ref svc) = service {
            svc.set_agent_resolver_if_absent(self.bot_agent_resolver());
        }
        let mut guard = self
            .inner
            .bot_service
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = service;
    }

    /// Attaches or replaces the live [`BotRoutineScheduler`] used for `bot.routine.runNow` and
    /// waking background scheduling after routine mutations.
    pub fn set_routine_scheduler(&self, scheduler: Option<BotRoutineScheduler>) {
        let mut guard = self
            .inner
            .routine_scheduler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = scheduler;
    }

    /// Attaches or replaces the [`DesktopActivityTracker`] updated by `host.desktopActivity`.
    pub fn set_desktop_activity(&self, tracker: Option<DesktopActivityTracker>) {
        let mut guard = self
            .inner
            .desktop_activity
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = tracker;
    }

    /// Subscribes to the full, unredacted, unthrottled [`HostEvent`] broadcast stream
    /// (preserving `ProjectSummary.rootPath` and delivering every scheduler, approval, project,
    /// thread, and checkpoint event for M2 desktop UI and Wave 4b integration).
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.inner.events_tx.subscribe()
    }

    /// Returns an [`crate::agents::AgentInstanceResolver`] backed by this dispatcher's live
    /// settings, credentials, and Agent registry for cross-agent subagent delegation.
    #[must_use]
    pub fn delegation_resolver(&self) -> Arc<dyn crate::agents::AgentInstanceResolver> {
        Arc::new(management::DesktopDelegationResolver::new(Arc::clone(
            &self.inner,
        )))
    }

    /// Stops the background event-bridge task, closes remote terminals, and detaches connected peer
    /// and Bot subsystem references.
    pub fn shutdown(&self) {
        let _prev = self.inner.shutdown_tx.send_replace(true);
        let _closed = self.inner.deps.terminals.shutdown_all();
        self.set_routine_scheduler(None);
        self.set_bot_service(None);
        self.set_desktop_activity(None);
        let mut guard = self
            .inner
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    /// Dispatches a JSON-RPC 2.0 request on behalf of a local (embedded desktop) caller.
    pub async fn dispatch_local(&self, request: RpcRequest) -> RpcMessage {
        self.dispatch_with_context(request, CallContext::local())
            .await
    }

    /// Dispatches a JSON-RPC 2.0 request on behalf of an authenticated remote peer, enforcing
    /// `peer.role == DeviceRole::Desktop` as defense-in-depth.
    pub async fn dispatch_for_peer(
        &self,
        peer: &AuthenticatedPeer,
        request: RpcRequest,
    ) -> RpcMessage {
        if peer.role != DeviceRole::Desktop {
            return RpcMessage::Failure(RpcFailure::new(
                request.id,
                RpcError::new(
                    ErrorCode::Forbidden,
                    "only desktop-role devices may access DesktopRpcDispatcher",
                ),
            ));
        }
        self.dispatch_with_context(request, CallContext::for_peer(peer))
            .await
    }

    /// Registers a newly connected remote Desktop peer for full unredacted push notifications.
    pub fn register_peer(&self, peer: &AuthenticatedPeer, sender: PeerMessageSender) {
        if peer.role != DeviceRole::Desktop {
            sender.close();
            return;
        }
        let mut guard = self
            .inner
            .peers
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _prev = guard.insert(
            peer.connection_id,
            DesktopPeerEntry {
                sender,
                subscribed_threads: HashSet::new(),
                subscribed_kbs: HashSet::new(),
            },
        );
    }

    /// Unregisters a disconnected remote Desktop peer and terminates any remote terminals it owns.
    pub fn unregister_peer(&self, connection_id: Uuid) {
        {
            let mut guard = self
                .inner
                .peers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _removed = guard.remove(&connection_id);
        }
        // Close terminals and clear per-source activity AFTER removing the peer entry so
        // `terminal_open`'s post-insert attachment re-check never misses a concurrent disconnect
        // and a disconnected remote Desktop peer cannot keep APNs suppression sticky.
        if let Some(tracker) = self.inner.desktop_activity() {
            tracker.clear_source_activity(Some(connection_id));
        }
        let _closed = self
            .inner
            .deps
            .terminals
            .close_for_connection(connection_id);
    }

    async fn dispatch_with_context(&self, request: RpcRequest, ctx: CallContext) -> RpcMessage {
        // Heap-allocate the large multi-arm RPC dispatch future so callers awaiting many
        // sequential `dispatch` calls in debug builds never overflow the 2 MB worker stack.
        Box::pin(self.dispatch_with_context_inner(request, ctx)).await
    }

    async fn dispatch_with_context_inner(
        &self,
        request: RpcRequest,
        ctx: CallContext,
    ) -> RpcMessage {
        if let Err(err) = request.validate() {
            return RpcMessage::Failure(RpcFailure::new(
                request.id,
                RpcError::new(ErrorCode::InvalidParams, err.to_string()),
            ));
        }

        let id = request.id;
        let method = request.method;
        let params = request.params;

        let result = match method.as_str() {
            // --- Shared methods (Desktop full-access view, no rootPath redaction) ---
            shared::HOST_STATUS => management::host_status(&self.inner, &ctx).await,
            shared::RELAY_ACKNOWLEDGE => management::relay_acknowledge(&self.inner, &ctx, params),
            shared::PROJECT_LIST => projects::project_list(&self.inner, params).await,
            shared::THREAD_LIST => threads::thread_list(&self.inner, params).await,
            shared::THREAD_LIST_SUBAGENTS => {
                threads::thread_list_subagents(&self.inner, params).await
            }
            shared::THREAD_DRAFT_OPTIONS => {
                threads::thread_draft_options(&self.inner, params).await
            }
            shared::THREAD_CREATE => threads::thread_create(&self.inner, params).await,
            shared::THREAD_UPDATE => threads::thread_update(&self.inner, params).await,
            shared::THREAD_SUBSCRIBE => threads::thread_subscribe(&self.inner, &ctx, params).await,
            shared::THREAD_UNSUBSCRIBE => {
                threads::thread_unsubscribe(&self.inner, &ctx, params).await
            }
            shared::THREAD_EVENTS => threads::thread_events(&self.inner, params).await,
            shared::THREAD_REWIND => threads::thread_rewind(&self.inner, params).await,
            shared::THREAD_FORK => threads::thread_fork(&self.inner, params).await,
            shared::THREAD_COMPACT => threads::thread_compact(&self.inner, params).await,
            shared::RUN_START => runs::run_start(&self.inner, &ctx, params).await,
            shared::RUN_INTERRUPT => runs::run_interrupt(&self.inner, params).await,
            shared::RUN_STEER => runs::run_steer(&self.inner, params).await,
            shared::COMMAND_RECEIPT => runs::command_receipt(&self.inner, params).await,
            shared::REQUEST_DETAILS => runs::request_details(&self.inner, params).await,
            shared::RUN_RESPOND_APPROVAL => runs::run_respond_approval(&self.inner, params).await,
            shared::RUN_ANSWER_QUESTION => runs::run_answer_question(&self.inner, params).await,
            shared::MCP_LIST => capabilities::mcp_list(&self.inner, params).await,
            shared::SKILL_LIST => capabilities::skill_list(&self.inner, params).await,
            shared::ATTACHMENT_UPLOAD => attachments::attachment_upload(&self.inner, params).await,
            shared::ATTACHMENT_READ => attachments::attachment_read(&self.inner, params).await,
            shared::PUSH_REGISTER => management::push_register(&self.inner, &ctx, params).await,
            shared::PUSH_UNREGISTER => management::push_unregister(&self.inner, &ctx, params).await,
            shared::TERMINAL_OPEN => management::terminal_open(&self.inner, &ctx, params).await,
            desktop_only::BOT_TERMINAL_OPEN => {
                management::bot_terminal_open(&self.inner, &ctx, params).await
            }
            shared::TERMINAL_WRITE => management::terminal_write(&self.inner, &ctx, params).await,
            shared::TERMINAL_RESIZE => management::terminal_resize(&self.inner, &ctx, params),
            shared::TERMINAL_CLOSE => management::terminal_close(&self.inner, &ctx, params),

            // --- Desktop-only full-control management & capability methods ---
            desktop_only::PROJECT_ADD => projects::project_add(&self.inner, params).await,
            desktop_only::PROJECT_REMOVE => projects::project_remove(&self.inner, params).await,
            desktop_only::WORKTREE_LIST => worktrees::worktree_list(&self.inner, params).await,
            desktop_only::WORKTREE_CREATE => worktrees::worktree_create(&self.inner, params).await,
            desktop_only::WORKTREE_REMOVE => worktrees::worktree_remove(&self.inner, params).await,
            desktop_only::CHECKPOINT_LIST => {
                checkpoints::checkpoint_list(&self.inner, params).await
            }
            desktop_only::CHECKPOINT_CREATE => {
                checkpoints::checkpoint_create(&self.inner, params).await
            }
            desktop_only::CHECKPOINT_DIFF => {
                checkpoints::checkpoint_diff(&self.inner, params).await
            }
            desktop_only::CHECKPOINT_RESTORE => {
                checkpoints::checkpoint_restore(&self.inner, params).await
            }
            desktop_only::RELAY_VIEW => management::relay_view(&self.inner),
            desktop_only::RELAY_TEST_AND_SAVE => {
                management::relay_test_and_save(&self.inner, params).await
            }
            desktop_only::RELAY_CLEAR => management::relay_clear(&self.inner).await,
            desktop_only::PAIRING_VIEW => management::pairing_view(&self.inner),
            desktop_only::PAIRING_START => management::pairing_start(&self.inner, params),
            desktop_only::PAIRING_CONFIRM => management::pairing_confirm(&self.inner, params),
            desktop_only::PAIRING_CANCEL => management::pairing_cancel(&self.inner, params),
            desktop_only::DEVICES_LIST => management::devices_list(&self.inner),
            desktop_only::DEVICES_REVOKE => management::devices_revoke(&self.inner, params),
            desktop_only::HOST_SET_NAME => management::host_set_name(&self.inner, params),
            desktop_only::AGENT_LIST => management::agent_list(&self.inner).await,
            desktop_only::AGENT_CONFIGURE => management::agent_configure(&self.inner, params).await,
            desktop_only::AGENT_DELETE => management::agent_delete(&self.inner, params).await,
            desktop_only::AGENT_PROBE => management::agent_probe(&self.inner, params).await,
            desktop_only::MCP_UPSERT => capabilities::mcp_upsert(&self.inner, params).await,
            desktop_only::MCP_TOGGLE => capabilities::mcp_toggle(&self.inner, params).await,
            desktop_only::MCP_DELETE => capabilities::mcp_delete(&self.inner, params).await,
            desktop_only::MCP_PROBE => capabilities::mcp_probe(&self.inner, params).await,
            desktop_only::MCP_IMPORT => capabilities::mcp_import(&self.inner, params).await,
            desktop_only::SKILL_READ => capabilities::skill_read(&self.inner, params).await,
            desktop_only::SKILL_UPSERT => capabilities::skill_upsert(&self.inner, params).await,
            desktop_only::SKILL_TOGGLE => capabilities::skill_toggle(&self.inner, params).await,
            desktop_only::SKILL_DELETE => capabilities::skill_delete(&self.inner, params).await,
            desktop_only::SKILL_IMPORT => capabilities::skill_import(&self.inner, params).await,
            desktop_only::ACP_REGISTRY_LIST => {
                capabilities::acp_registry_list(&self.inner, params).await
            }
            desktop_only::ACP_REGISTRY_INSTALL => {
                capabilities::acp_registry_install(&self.inner, params).await
            }
            desktop_only::ACP_REGISTRY_UNINSTALL => {
                capabilities::acp_registry_uninstall(&self.inner, params).await
            }
            desktop_only::AGENT_AUTH_START => {
                management::agent_auth_start(&self.inner, params).await
            }
            desktop_only::AGENT_AUTH_STATUS => management::agent_auth_status(&self.inner, params),
            desktop_only::AGENT_AUTH_RESPOND => {
                management::agent_auth_respond(&self.inner, params).await
            }
            desktop_only::AGENT_AUTH_CANCEL => {
                management::agent_auth_cancel(&self.inner, params).await
            }
            desktop_only::AGENT_AUTH_LOGOUT => {
                management::agent_auth_logout(&self.inner, params).await
            }
            desktop_only::AGENT_VERSION_CHECK => {
                management::agent_version_check(&self.inner, params).await
            }
            desktop_only::AGENT_VERSION_UPDATE => {
                management::agent_version_update(&self.inner, params).await
            }
            desktop_only::AGENT_USAGE_CHECK => {
                management::agent_usage_check(&self.inner, params).await
            }
            desktop_only::USAGE_SUMMARY => management::usage_summary(&self.inner, params).await,
            desktop_only::AGENT_DEFAULTS_GET => management::agent_defaults_get(&self.inner),
            desktop_only::AGENT_DEFAULTS_SET => {
                management::agent_defaults_set(&self.inner, params).await
            }
            desktop_only::SUBAGENT_LIST => management::subagent_list(&self.inner),
            desktop_only::SUBAGENT_UPSERT => management::subagent_upsert(&self.inner, params),
            desktop_only::SUBAGENT_DELETE => management::subagent_delete(&self.inner, params),
            desktop_only::AGENT_CREATE => {
                management::catalog::agent_create(&self.inner, params).await
            }
            desktop_only::AGENT_RESET => {
                management::lifecycle::agent_reset(&self.inner, params).await
            }
            desktop_only::ACP_REGISTRY_PREPARE => {
                management::prepared::prepare(&self.inner, params).await
            }
            desktop_only::AGENT_CATALOG => management::catalog::agent_catalog(&self.inner).await,

            other if other.starts_with("kb.") => {
                match kb::dispatch_desktop_kb(&self.inner, &ctx, other, params).await {
                    Some(res) => res,
                    None => Err(RpcError::new(
                        ErrorCode::MethodNotFound,
                        format!("unknown RPC method `{other}`"),
                    )),
                }
            }
            // --- Bots & Desktop Activity (shared + desktop-only methods) ---
            other => {
                if let Some(fut) = self.dispatch_bot_method(other, &ctx, params) {
                    fut.await
                } else {
                    Err(RpcError::new(
                        ErrorCode::MethodNotFound,
                        format!("unknown RPC method `{other}`"),
                    ))
                }
            }
        };

        match result {
            Ok(value) => RpcMessage::Success(RpcSuccess::new(id, value)),
            Err(err) => RpcMessage::Failure(RpcFailure::new(id, err)),
        }
    }

    fn dispatch_bot_method<'a>(
        &'a self,
        method: &str,
        ctx: &'a CallContext,
        params: Option<Value>,
    ) -> Option<BoxFuture<'a, Result<Value, RpcError>>> {
        let fut: BoxFuture<'a, Result<Value, RpcError>> = match method {
            shared::BOT_LIST => Box::pin(bots::bot_list(&self.inner, params)),
            shared::BOT_GET => Box::pin(bots::bot_get(&self.inner, params)),
            shared::BOT_TASK_LIST => Box::pin(bots::bot_task_list(&self.inner, params)),
            desktop_only::BOT_WORKSPACE_GET => {
                Box::pin(bots::bot_workspace_get(&self.inner, params))
            }
            desktop_only::BOT_TASK_RENAME => Box::pin(bots::bot_task_rename(&self.inner, params)),
            shared::BOT_TASK_CREATE => Box::pin(bots::bot_task_create(&self.inner, ctx, params)),
            shared::BOT_TASK_ARCHIVE => Box::pin(bots::bot_task_archive(&self.inner, params)),
            shared::BOT_ITEM_LIST => Box::pin(bots::bot_item_list(&self.inner, params)),
            shared::BOT_ITEM_ANSWER => Box::pin(bots::bot_item_answer(&self.inner, ctx, params)),
            shared::BOT_ITEM_SNOOZE => Box::pin(bots::bot_item_snooze(&self.inner, params)),
            shared::BOT_ROUTINE_LIST => Box::pin(bots::bot_routine_list(&self.inner, params)),
            shared::BOT_ROUTINE_RUN_NOW => Box::pin(bots::bot_routine_run_now(&self.inner, params)),
            shared::BOT_ROUTINE_TOGGLE => Box::pin(bots::bot_routine_toggle(&self.inner, params)),
            shared::BOT_ESTOP_GET => {
                let res = bots::bot_estop_get(&self.inner);
                Box::pin(async move { res })
            }
            shared::BOT_ESTOP_SET => {
                let res = bots::bot_estop_set(&self.inner, params);
                Box::pin(async move { res })
            }
            desktop_only::BOT_CREATE => Box::pin(bots::bot_create(&self.inner, params)),
            desktop_only::BOT_UPDATE => Box::pin(bots::bot_update(&self.inner, params)),
            desktop_only::BOT_DELETE => Box::pin(bots::bot_delete(&self.inner, params)),
            desktop_only::BOT_SOUL_READ => Box::pin(bots::bot_soul_read(&self.inner, params)),
            desktop_only::BOT_SOUL_WRITE => Box::pin(bots::bot_soul_write(&self.inner, params)),
            desktop_only::BOT_MEMORY_READ => Box::pin(bots::bot_memory_read(&self.inner, params)),
            desktop_only::BOT_MEMORY_WRITE => Box::pin(bots::bot_memory_write(&self.inner, params)),
            desktop_only::BOT_ROUTINE_UPSERT => {
                Box::pin(bots::bot_routine_upsert(&self.inner, params))
            }
            desktop_only::BOT_ROUTINE_DELETE => {
                Box::pin(bots::bot_routine_delete(&self.inner, params))
            }
            desktop_only::HOST_DESKTOP_ACTIVITY => {
                let res = bots::host_desktop_activity(&self.inner, ctx, params);
                Box::pin(async move { res })
            }
            shared::BOT_LEARNING_LIST => Box::pin(bots::bot_learning_list(&self.inner, params)),
            desktop_only::BOT_LEARNING_REVIEW => {
                Box::pin(bots::bot_learning_review(&self.inner, params))
            }
            shared::BOT_LEARNING_DECIDE => Box::pin(bots::bot_learning_decide(&self.inner, params)),
            desktop_only::BOT_LEARNING_CLEAR_GUARDS => {
                Box::pin(bots::bot_learning_clear_guards(&self.inner, params))
            }
            desktop_only::BOT_SKILL_LIST => Box::pin(bots::bot_skill_list(&self.inner, params)),
            desktop_only::BOT_SKILL_DELETE => Box::pin(bots::bot_skill_delete(&self.inner, params)),
            desktop_only::BOT_CONNECTOR_LIST => {
                Box::pin(bots::bot_connector_list(&self.inner, params))
            }
            desktop_only::BOT_CONNECTOR_UPSERT => {
                Box::pin(bots::bot_connector_upsert(&self.inner, params))
            }
            desktop_only::BOT_CONNECTOR_DELETE => {
                Box::pin(bots::bot_connector_delete(&self.inner, params))
            }
            desktop_only::BOT_CONNECTOR_TEST => {
                Box::pin(bots::bot_connector_test(&self.inner, params))
            }
            desktop_only::BOT_CONNECTOR_EVENTS => {
                Box::pin(bots::bot_connector_events(&self.inner, params))
            }
            desktop_only::BOT_CONNECTOR_DISPATCH_INBOUND => {
                Box::pin(bots::bot_connector_dispatch_inbound(&self.inner, params))
            }
            shared::BOT_CONNECTOR_PAIRING_LIST => {
                Box::pin(bots::bot_connector_pairing_list(&self.inner, params))
            }
            shared::BOT_CONNECTOR_PAIRING_RESOLVE => {
                Box::pin(bots::bot_connector_pairing_resolve(&self.inner, params))
            }
            shared::BOT_CHANNEL_LIST => Box::pin(bots::bot_channel_list(&self.inner, params)),
            desktop_only::BOT_CHANNEL_CREATE => {
                Box::pin(bots::bot_channel_create(&self.inner, params))
            }
            desktop_only::BOT_CHANNEL_UPDATE => {
                Box::pin(bots::bot_channel_update(&self.inner, params))
            }
            desktop_only::BOT_CHANNEL_DELETE => {
                Box::pin(bots::bot_channel_delete(&self.inner, params))
            }
            shared::BOT_CHANNEL_MESSAGES => {
                Box::pin(bots::bot_channel_messages(&self.inner, params))
            }
            shared::BOT_CHANNEL_SEND => Box::pin(bots::bot_channel_send(&self.inner, params)),
            shared::BOT_CHANNEL_RETRY => Box::pin(bots::bot_channel_retry(&self.inner, params)),
            shared::BOT_TOPIC_NEW => Box::pin(bots::bot_topic_new(&self.inner, ctx, params)),
            _ => return None,
        };
        Some(fut)
    }
}

impl ReadySessionHandler for DesktopRpcDispatcher {
    fn on_connected(
        &self,
        peer: AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            this.register_peer(&peer, sender);
        })
    }

    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage> {
        let this = self.clone();
        Box::pin(async move { this.dispatch_for_peer(&peer, request).await })
    }

    fn on_disconnected(&self, peer: AuthenticatedPeer) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            this.unregister_peer(peer.connection_id);
        })
    }
}

/// Converts a full unredacted [`HostEvent`] into its canonical JSON-RPC 2.0 [`RpcNotification`].
pub fn host_event_to_notification(event: &HostEvent) -> Result<RpcNotification, serde_json::Error> {
    match event {
        HostEvent::ProjectChanged { project, removed } => RpcNotification::from_typed(
            notifications::PROJECT_CHANGED,
            &ProjectChangedParams {
                project: project.for_role(DeviceRole::Desktop),
                removed: (*removed).then_some(true),
            },
        ),
        HostEvent::ThreadChanged { thread } => RpcNotification::from_typed(
            notifications::THREAD_CHANGED,
            &ThreadChangedParams {
                thread: thread.clone(),
            },
        ),
        HostEvent::ThreadEvent { event } => RpcNotification::from_typed(
            notifications::THREAD_EVENT,
            &ThreadEventParams {
                event: event.clone(),
            },
        ),
        HostEvent::ThreadDelta {
            thread_id,
            run_id,
            revision,
            kind,
            delta,
            tool_id,
        } => RpcNotification::from_typed(
            notifications::THREAD_DELTA,
            &ThreadDeltaParams {
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                revision: *revision,
                kind: *kind,
                delta: delta.clone(),
                tool_id: tool_id.clone(),
            },
        ),
        HostEvent::ThreadContextUsageUpdated { thread_id, usage } => RpcNotification::from_typed(
            notifications::THREAD_CONTEXT_USAGE,
            &ThreadContextUsageParams {
                thread_id: thread_id.clone(),
                usage: usage.clone(),
            },
        ),
        HostEvent::ThreadRewound {
            thread_id,
            before_seq,
            latest_seq,
        } => RpcNotification::from_typed(
            notifications::THREAD_REWOUND,
            &ThreadRewoundParams {
                thread_id: thread_id.clone(),
                before_seq: *before_seq,
                latest_seq: *latest_seq,
            },
        ),
        HostEvent::RequestPending { request } => RpcNotification::from_typed(
            notifications::REQUEST_PENDING,
            &RequestPendingParams {
                request: request.clone(),
            },
        ),
        HostEvent::RequestResolved {
            request_id,
            thread_id,
            run_id,
            state,
        } => RpcNotification::from_typed(
            notifications::REQUEST_RESOLVED,
            &RequestResolvedParams {
                request_id: request_id.clone(),
                thread_id: thread_id.clone(),
                run_id: run_id.clone(),
                state: *state,
            },
        ),
        HostEvent::CapabilitiesChanged { kind, project_id } => RpcNotification::from_typed(
            notifications::CAPABILITIES_CHANGED,
            &CapabilitiesChangedParams {
                kind: *kind,
                project_id: project_id.clone(),
            },
        ),
        HostEvent::BotChanged { bot, removed } => RpcNotification::from_typed(
            notifications::BOT_CHANGED,
            &BotChangedParams {
                bot: bot.clone(),
                removed: *removed,
            },
        ),
        HostEvent::BotTaskChanged { task } => RpcNotification::from_typed(
            notifications::BOT_TASK_CHANGED,
            &BotTaskChangedParams { task: task.clone() },
        ),
        HostEvent::BotItemChanged { item } => RpcNotification::from_typed(
            notifications::BOT_ITEM_CHANGED,
            &BotItemChangedParams { item: item.clone() },
        ),
        HostEvent::BotRoutineRunChanged { bot_id, run } => RpcNotification::from_typed(
            notifications::BOT_ROUTINE_RUN_CHANGED,
            &BotRoutineRunChangedParams {
                bot_id: bot_id.clone(),
                run: run.clone(),
            },
        ),
        HostEvent::BotEstopChanged { estop } => RpcNotification::from_typed(
            notifications::BOT_ESTOP_CHANGED,
            &BotEstopChangedParams {
                estop: estop.clone(),
            },
        ),
        HostEvent::BotLearningChanged { proposal } => RpcNotification::from_typed(
            notifications::BOT_LEARNING_CHANGED,
            &BotLearningChangedParams {
                proposal: proposal.clone(),
            },
        ),
        HostEvent::BotConnectorChanged { connector, removed } => RpcNotification::from_typed(
            notifications::BOT_CONNECTOR_CHANGED,
            &BotConnectorChangedParams {
                connector: connector.clone(),
                removed: *removed,
            },
        ),
        HostEvent::BotConnectorPairingChanged { request } => RpcNotification::from_typed(
            notifications::BOT_CONNECTOR_PAIRING_CHANGED,
            &BotConnectorPairingChangedParams {
                request: request.clone(),
            },
        ),
        HostEvent::BotChannelChanged { channel, removed } => RpcNotification::from_typed(
            notifications::BOT_CHANNEL_CHANGED,
            &BotChannelChangedParams {
                channel: channel.clone(),
                removed: *removed,
            },
        ),
        HostEvent::BotChannelMessageAppended { message } => RpcNotification::from_typed(
            notifications::BOT_CHANNEL_MESSAGE_APPENDED,
            &BotChannelMessageAppendedParams {
                message: message.clone(),
            },
        ),
        HostEvent::BotChannelDispatchChanged { dispatch } => RpcNotification::from_typed(
            notifications::BOT_CHANNEL_DISPATCH_CHANGED,
            &BotChannelDispatchChangedParams {
                dispatch: dispatch.clone(),
            },
        ),
        HostEvent::KbChanged {
            kb_id,
            kind,
            kb,
            indexed_notes,
            total_notes,
        } => RpcNotification::from_typed(
            notifications::KB_CHANGED,
            &KbChangedParams {
                kb_id: kb_id.clone(),
                kind: *kind,
                kb: kb.as_ref().map(|k| k.for_role(DeviceRole::Desktop)),
                indexed_notes: *indexed_notes,
                total_notes: *total_notes,
            },
        ),
        HostEvent::KbNoteChanged {
            kb_id,
            note_key,
            rel_path,
            previous_rel_path,
            revision,
            kind,
            actor,
            batch_group_id,
        } => RpcNotification::from_typed(
            notifications::KB_NOTE_CHANGED,
            &KbNoteChangedParams {
                kb_id: kb_id.clone(),
                note_key: note_key.clone(),
                rel_path: rel_path.clone(),
                previous_rel_path: previous_rel_path.clone(),
                revision: *revision,
                kind: *kind,
                actor: actor.clone(),
                batch_group_id: batch_group_id.clone(),
            },
        ),
        HostEvent::KbSchemaChanged {
            kb_id,
            kind,
            slug,
            removed,
        } => RpcNotification::from_typed(
            notifications::KB_SCHEMA_CHANGED,
            &KbSchemaChangedParams {
                kb_id: kb_id.clone(),
                kind: *kind,
                slug: slug.clone(),
                removed: *removed,
            },
        ),
    }
}

fn spawn_scheduler_event_bridge(
    inner: Weak<DesktopRpcInner>,
    mut scheduler_rx: broadcast::Receiver<HostEvent>,
    mut kb_rx: broadcast::Receiver<HostEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        warn!(
            "DesktopRpcDispatcher created outside a Tokio runtime; scheduler event bridge disabled"
        );
        return;
    };

    let _join = handle.spawn(async move {
        let mut idle = idle_compaction::IdleWindows::default();
        let mut sched_open = true;
        let mut kb_open = true;
        loop {
            if !sched_open && !kb_open {
                break;
            }
            tokio::select! {
                biased;
                () = wait_shutdown(&mut shutdown_rx) => break,
                res = scheduler_rx.recv(), if sched_open => {
                    match res {
                        Ok(event) => {
                            let Some(strong) = inner.upgrade() else {
                                break;
                            };
                            idle.observe(&strong, &event);
                            strong.emit_host_event(event);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            idle = idle_compaction::IdleWindows::default();
                            warn!(
                                skipped,
                                "desktop event bridge lagged behind scheduler event bus"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => sched_open = false,
                    }
                }
                res = kb_rx.recv(), if kb_open => {
                    match res {
                        Ok(event) => {
                            let Some(strong) = inner.upgrade() else {
                                break;
                            };
                            strong.emit_host_event(event);
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(
                                skipped,
                                "desktop event bridge lagged behind KB event bus"
                            );
                        }
                        Err(broadcast::error::RecvError::Closed) => kb_open = false,
                    }
                }
            }
        }
    });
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

// ---------------------------------------------------------------------------
// Shared Parameter Decoding & Error Mapping Helpers
// ---------------------------------------------------------------------------

pub(crate) type RpcResult = Result<Value, RpcError>;

pub(crate) fn encode_result<T: Serialize>(value: &T) -> RpcResult {
    serde_json::to_value(value).map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to serialize RPC result: {err}"),
        )
    })
}

pub(crate) fn decode_required_params<T: DeserializeOwned>(
    params: Option<Value>,
) -> Result<T, RpcError> {
    let raw = params.unwrap_or_else(|| json!({}));
    serde_json::from_value(raw)
        .map_err(|err| RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {err}")))
}

pub(crate) fn decode_optional_params<T: DeserializeOwned + Default>(
    params: Option<Value>,
) -> Result<T, RpcError> {
    match params {
        None => Ok(T::default()),
        Some(raw) => serde_json::from_value(raw).map_err(|err| {
            RpcError::new(ErrorCode::InvalidParams, format!("invalid params: {err}"))
        }),
    }
}

pub(crate) fn map_storage_error(err: StorageError) -> RpcError {
    RpcError::new(err.to_error_code(), err.to_string())
}

pub(crate) fn map_scheduler_error(err: SchedulerError) -> RpcError {
    RpcError::new(err.to_error_code(), err.to_string())
}

pub(crate) fn map_approval_error(err: ApprovalError) -> RpcError {
    RpcError::new(err.to_error_code(), err.to_string())
}

pub(crate) fn map_git_error(err: GitError) -> RpcError {
    RpcError::new(err.error_code(), err.to_string())
}

pub(crate) fn map_transport_error(err: TransportError) -> RpcError {
    let code = match &err {
        TransportError::RelayProbeRejected(_) => ErrorCode::InvalidParams,
        TransportError::DeviceStore(ds) => map_device_store_error_code(ds),
        TransportError::Pairing(pm) => match pm {
            PairingManagerError::DeviceStore(ds) => map_device_store_error_code(ds),
            PairingManagerError::RelayRequiredForMobile
            | PairingManagerError::NoActiveSession
            | PairingManagerError::Expired
            | PairingManagerError::SessionBusy
            | PairingManagerError::NotAwaitingApproval { .. }
            | PairingManagerError::AttemptStale => ErrorCode::Conflict,
            PairingManagerError::Protocol(_)
            | PairingManagerError::InvalidTtl
            | PairingManagerError::SessionIdMismatch
            | PairingManagerError::InvalidDeviceName
            | PairingManagerError::UnknownDeviceForRelayUpdate
            | PairingManagerError::VerificationCodeMismatch => ErrorCode::InvalidParams,
        },
        TransportError::RelayClient(rc) => match rc {
            RelayClientError::Url(_)
            | RelayClientError::EmptyToken
            | RelayClientError::InvalidHostId => ErrorCode::InvalidParams,
            RelayClientError::Timeout
            | RelayClientError::TcpConnect(_)
            | RelayClientError::WebSocket(_)
            | RelayClientError::Frame(_)
            | RelayClientError::UnexpectedFrame(_)
            | RelayClientError::Closed
            | RelayClientError::ConnectorStopped => ErrorCode::InternalError,
        },
        TransportError::LanServer(_) => ErrorCode::InternalError,
    };
    RpcError::new(code, err.to_string())
}

fn map_device_store_error_code(err: &DeviceStoreError) -> ErrorCode {
    match err {
        DeviceStoreError::EmptyHostName
        | DeviceStoreError::EmptyDeviceName
        | DeviceStoreError::EmptyRelayToken
        | DeviceStoreError::EmptyRelayRevision
        | DeviceStoreError::InvalidApnsRegistration(_)
        | DeviceStoreError::RelayUrl(_)
        | DeviceStoreError::Pairing(_) => ErrorCode::InvalidParams,
        DeviceStoreError::DeviceNotFound(_) => ErrorCode::NotFound,
        DeviceStoreError::Settings(_)
        | DeviceStoreError::Crypto(_)
        | DeviceStoreError::Noise(_)
        | DeviceStoreError::UnsealedCredential(_)
        | DeviceStoreError::InvalidDeviceRecord(_) => ErrorCode::InternalError,
    }
}

/// Ensures every method declared in [`methods::MOBILE_ALLOWED_METHODS`] and
/// [`methods::DESKTOP_ONLY_METHODS`] is recognized as authorized for `DeviceRole::Desktop`.
#[must_use]
pub fn is_desktop_method(method: &str) -> bool {
    methods::is_method_allowed(DeviceRole::Desktop, method)
}
