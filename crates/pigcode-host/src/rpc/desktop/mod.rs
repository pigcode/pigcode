//! Desktop full-access (`DeviceRole::Desktop`) JSON-RPC 2.0 dispatcher and full unredacted
//! [`HostEvent`] broadcast bus (RFC 01 §2.4 & §5.2).
//!
//! Exposes all 37 canonical v1 RPC methods (16 shared + 21 desktop-only management methods),
//! preserves full `ProjectSummary.rootPath`, delivers unthrottled & unredacted [`HostEvent`]
//! streams to both local M2 Rune desktop subscribers and connected remote Desktop peers, and
//! implements [`ReadySessionHandler`] for direct integration into Wave 4b `rpc/mod.rs`.

pub mod attachments;
pub mod capabilities;
pub mod checkpoints;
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

use pigcode_protocol::domain::{CommandId, DeviceId, DeviceRole, HostEvent, HostId, ThreadId};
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
use crate::capabilities::{
    AcpRegistryManager, AgentUsageManager, AgentVersionManager, CapabilitySecretStore,
    InstanceAuthManager, McpManager, SkillsManager,
};
use crate::config::HostConfig;
use crate::crypto::{AgentSecretStore, MasterKey};
use crate::git::{CheckpointEngine, GitCli, GitError};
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
    pub profile_dir: PathBuf,
    pub effective_path: Option<OsString>,
    pub runtime: String,
    pub event_bus_capacity: usize,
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
            profile_dir: host_config.profile_dir.clone(),
            effective_path,
            runtime: host_config.runtime.clone(),
            event_bus_capacity: DEFAULT_DESKTOP_EVENT_BUS_CAPACITY,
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
}

pub(crate) struct DesktopRpcInner {
    pub(crate) deps: DesktopRpcDeps,
    pub(crate) events_tx: broadcast::Sender<HostEvent>,
    peers: RwLock<HashMap<Uuid, DesktopPeerEntry>>,
    command_locks: StdMutex<HashMap<CommandId, Weak<TokioMutex<()>>>>,
    pub(crate) agent_config_lock: StdMutex<()>,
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

        let target_thread = match event {
            HostEvent::ThreadEvent { event } => Some(&event.thread_id),
            HostEvent::ThreadDelta { thread_id, .. }
            | HostEvent::ThreadContextUsageUpdated { thread_id, .. }
            | HostEvent::ThreadRewound { thread_id, .. } => Some(thread_id),
            HostEvent::ProjectChanged { .. }
            | HostEvent::ThreadChanged { .. }
            | HostEvent::RequestPending { .. }
            | HostEvent::RequestResolved { .. }
            | HostEvent::CapabilitiesChanged { .. } => None,
        };

        let recipients: Vec<(Uuid, PeerMessageSender)> = {
            let guard = self
                .peers
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard
                .iter()
                .filter(|(_, entry)| match target_thread {
                    Some(tid) => entry.subscribed_threads.contains(tid),
                    None => true,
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
/// embedded local M2 Rune desktop clients across all 37 canonical v1 RPC methods.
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

impl DesktopRpcDispatcher {
    /// Creates a new [`DesktopRpcDispatcher`] and spawns the background event forwarder bridging
    /// [`RunScheduler::subscribe_events`] onto this dispatcher's full unredacted event bus.
    #[must_use]
    pub fn new(mut deps: DesktopRpcDeps) -> Self {
        if deps.event_bus_capacity == 0 {
            deps.event_bus_capacity = DEFAULT_DESKTOP_EVENT_BUS_CAPACITY;
        }
        let (events_tx, _) = broadcast::channel(deps.event_bus_capacity);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let scheduler_rx = deps.scheduler.subscribe_events();

        let inner = Arc::new(DesktopRpcInner {
            deps,
            events_tx,
            peers: RwLock::new(HashMap::new()),
            command_locks: StdMutex::new(HashMap::new()),
            agent_config_lock: StdMutex::new(()),
            shutdown_tx,
        });

        spawn_scheduler_event_bridge(Arc::downgrade(&inner), scheduler_rx, shutdown_rx);
        Self { inner }
    }

    /// Subscribes to the full, unredacted, unthrottled [`HostEvent`] broadcast stream
    /// (preserving `ProjectSummary.rootPath` and delivering every scheduler, approval, project,
    /// thread, and checkpoint event for M2 desktop UI and Wave 4b integration).
    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<HostEvent> {
        self.inner.events_tx.subscribe()
    }

    /// Stops the background event-bridge task, closes remote terminals, and detaches connected peer
    /// references.
    pub fn shutdown(&self) {
        let _prev = self.inner.shutdown_tx.send_replace(true);
        let _closed = self.inner.deps.terminals.shutdown_all();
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
        // Close terminals AFTER removing the peer entry so `terminal_open`'s post-insert
        // attachment re-check never misses a concurrent disconnect.
        let _closed = self
            .inner
            .deps
            .terminals
            .close_for_connection(connection_id);
    }

    async fn dispatch_with_context(&self, request: RpcRequest, ctx: CallContext) -> RpcMessage {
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
            // --- Shared 16 methods (Desktop full-access view, no rootPath redaction) ---
            shared::HOST_STATUS => management::host_status(&self.inner, &ctx).await,
            shared::RELAY_ACKNOWLEDGE => management::relay_acknowledge(&self.inner, &ctx, params),
            shared::PROJECT_LIST => projects::project_list(&self.inner, params).await,
            shared::THREAD_LIST => threads::thread_list(&self.inner, params).await,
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
            shared::RUN_START => runs::run_start(&self.inner, params).await,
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
            desktop_only::AGENT_DEFAULTS_SET => management::agent_defaults_set(&self.inner, params),

            unknown => Err(RpcError::new(
                ErrorCode::MethodNotFound,
                format!("unknown RPC method `{unknown}`"),
            )),
        };

        match result {
            Ok(value) => RpcMessage::Success(RpcSuccess::new(id, value)),
            Err(err) => RpcMessage::Failure(RpcFailure::new(id, err)),
        }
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
    }
}

fn spawn_scheduler_event_bridge(
    inner: Weak<DesktopRpcInner>,
    mut scheduler_rx: broadcast::Receiver<HostEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        warn!(
            "DesktopRpcDispatcher created outside a Tokio runtime; scheduler event bridge disabled"
        );
        return;
    };

    let _join = handle.spawn(async move {
        loop {
            let received = tokio::select! {
                biased;
                () = wait_shutdown(&mut shutdown_rx) => break,
                res = scheduler_rx.recv() => res,
            };

            match received {
                Ok(event) => {
                    let Some(strong) = inner.upgrade() else {
                        break;
                    };
                    strong.emit_host_event(event);
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(
                        skipped,
                        "desktop event bridge lagged behind scheduler event bus"
                    );
                }
                Err(broadcast::error::RecvError::Closed) => break,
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
