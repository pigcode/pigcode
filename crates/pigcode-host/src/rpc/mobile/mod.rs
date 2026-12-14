//! Mobile restricted-role JSON-RPC 2.0 dispatcher (`DeviceRole::Mobile`).
//!
//! Enforces strict role isolation via [`pigcode_protocol::methods::authorize_method`]:
//! - All Desktop-only management methods are unconditionally rejected with [`ErrorCode::Forbidden`].
//! - Unrecognized methods return [`ErrorCode::MethodNotFound`].
//! - All canonical shared mobile methods (including Bots) are served exclusively over standard JSON-RPC 2.0 envelopes.
//! - Host filesystem paths are strictly redacted (`ProjectSummary::for_role(DeviceRole::Mobile)`).
//! - Real-time [`HostEvent`] notifications are projected per connection with ~50ms fixed-window
//!   `thread.delta` coalescing that flushes immediately before any non-delta event or unsubscribe
//!   to preserve strict causal ordering.

mod attachments;
mod bots;
mod kb;
mod push;
mod requests;
mod runs;
mod sidebar;
mod terminal;
mod thread;
mod turn_input;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use pigcode_protocol::bots::{
    BotChangedParams, BotChannelChangedParams, BotChannelDispatchChangedParams,
    BotChannelMessageAppendedParams, BotConnectorPairingChangedParams, BotEstopChangedParams,
    BotItemChangedParams, BotLearningChangedParams, BotRoutineRunChangedParams,
    BotTaskChangedParams,
};
use pigcode_protocol::domain::{
    AgentAuthState, AgentDefaultsConfig, AttachmentId, DeviceRole, HostEvent, HostId, ThreadId,
};
use pigcode_protocol::kb::{KbChangedParams, KbId, KbNoteChangedParams, KbSchemaChangedParams};
use pigcode_protocol::methods::{
    CapabilitiesChangedParams, HostStatusResult, McpListParams, McpListResult,
    ProjectChangedParams, RequestPendingParams, RequestResolvedParams, SkillListParams,
    SkillListResult, ThreadChangedParams, ThreadContextUsageParams, ThreadDeltaParams,
    ThreadEventParams, ThreadRewoundParams, authorize_method, notifications, shared,
};
use pigcode_protocol::relay::RelayApnsEnvironment;
use pigcode_protocol::rpc::{
    ErrorCode, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest, RpcSuccess,
};
use pigcode_protocol::{CommandId, PROTOCOL_VERSION};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::agents::{AgentLaunchConfig, ApprovalError, RunScheduler, SchedulerError};
use crate::bots::{BotRoutineScheduler, BotService};
use crate::capabilities::{McpManager, SkillsManager};
use crate::config::DEFAULT_RUNTIME;
use crate::kb::KnowledgeBaseManager;
use crate::storage::{StorageError, StorageHandle};
use crate::terminal::{RemoteTerminalManager, TerminalNotificationSink};
use crate::transport::{
    AuthenticatedPeer, BoxFuture, DeviceStore, DeviceStoreError, PeerMessageSender,
    ReadySessionHandler, SessionSendError, TransportService,
};

/// Default fixed-window coalescing interval for high-frequency mobile `thread.delta` notifications.
pub const DEFAULT_DELTA_THROTTLE_WINDOW: Duration = Duration::from_millis(50);

/// Maximum UTF-8 byte length of a single coalesced `thread.delta` buffer before forcing an eager
/// flush (keeps every notification safely below a single 64 KiB Noise frame and well within the
/// 257 KiB mobile message limit).
pub const MAX_COALESCED_DELTA_BYTES: usize = 32 * 1024;

/// JSON-RPC 2.0 notification method name emitted when host-level status changes.
pub const NOTIFICATION_HOST_STATUS_CHANGED: &str = "host.statusChanged";

/// Default bounded capacity for the internal mobile subscription hub command channel.
const HUB_COMMAND_CHANNEL_CAPACITY: usize = 512;

/// Maximum number of ready scheduler broadcast events drained inline before an unsubscribe/flush
/// barrier so concurrent event bursts cannot starve control commands.
const MAX_INLINE_SCHEDULER_DRAIN: usize = 1024;

/// Configured Agent instance exposed via `thread.draftOptions` and resolved on `thread.create` /
/// `run.start`.
#[derive(Debug, Clone)]
pub struct AgentInstanceConfig {
    pub id: String,
    /// Host switch, before the requested project's independent override.
    pub enabled: bool,
    pub custom_models: Vec<String>,
    pub hidden_models: Vec<String>,
    pub agent_id: String,
    pub display_name: Option<String>,
    pub default_model_id: Option<String>,
    pub accent_color: Option<String>,
    pub preset_id: Option<String>,
    pub auth_state: Option<AgentAuthState>,
    pub launch_config: AgentLaunchConfig,
}

impl AgentInstanceConfig {
    pub(crate) fn enabled_for(
        &self,
        defaults: Option<&AgentDefaultsConfig>,
        project: Option<&str>,
    ) -> bool {
        defaults.map_or(self.enabled, |defaults| {
            defaults.instance_enabled(project, &self.id, self.enabled)
        })
    }

    /// Creates a minimal instance configuration targeting `agent_id`.
    #[must_use]
    pub fn new(id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        let id = id.into();
        let launch_config = AgentLaunchConfig {
            instance_id: Some(id.clone()),
            ..AgentLaunchConfig::default()
        };
        Self {
            id,
            enabled: true,
            custom_models: Vec::new(),
            hidden_models: Vec::new(),
            agent_id: agent_id.into(),
            display_name: None,
            default_model_id: None,
            accent_color: None,
            preset_id: None,
            auth_state: None,
            launch_config,
        }
    }
}

/// Configuration parameters for [`MobileRpcDispatcher`].
#[derive(Debug, Clone)]
pub struct MobileRpcConfig {
    /// Runtime label reported by `host.status` (e.g. `"headless"` or `"desktop"`).
    pub runtime_name: String,
    /// Fixed coalescing window applied to consecutive same-stream `thread.delta` notifications.
    pub delta_throttle_window: Duration,
    /// Maximum UTF-8 bytes accumulated in a single coalesced `thread.delta` payload before flushing.
    pub max_coalesced_delta_bytes: usize,
    /// Optional explicit Agent instance catalog; when empty, registered adapters from
    /// [`RunScheduler::registry`] are projected directly as default instances.
    pub instances: Vec<AgentInstanceConfig>,
    /// Optional explicit default instance ID for `thread.draftOptions`.
    pub default_instance_id: Option<String>,
    /// Optional shared [`RemoteTerminalManager`] (when omitted, a fresh manager with default PATH
    /// is created).
    pub terminals: Option<RemoteTerminalManager>,
    /// Disables probing ambient external CLIs without an explicit `binary_path` (hermetic tests).
    pub disable_ambient_cli_discovery: bool,
    /// Optional shared [`KnowledgeBaseManager`] powering mobile `kb.*` RPC and real-time events.
    pub kb_manager: Option<KnowledgeBaseManager>,
}

impl Default for MobileRpcConfig {
    fn default() -> Self {
        Self {
            runtime_name: DEFAULT_RUNTIME.to_owned(),
            delta_throttle_window: DEFAULT_DELTA_THROTTLE_WINDOW,
            max_coalesced_delta_bytes: MAX_COALESCED_DELTA_BYTES,
            instances: Vec::new(),
            default_instance_id: None,
            terminals: None,
            disable_ambient_cli_discovery: false,
            kb_manager: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InstanceCatalog {
    pub(crate) instances: Vec<AgentInstanceConfig>,
    pub(crate) default_instance_id: Option<String>,
    pub(crate) host_defaults: Option<AgentDefaultsConfig>,
}

#[derive(Default)]
pub(crate) struct InflightCommands {
    locks: Mutex<HashMap<CommandId, Weak<tokio::sync::Mutex<()>>>>,
}

impl InflightCommands {
    /// Serializes concurrent requests carrying the same `command_id` so identical retries observe
    /// the persisted receipt instead of racing into duplicate side effects.
    pub(crate) async fn lock(&self, command_id: &CommandId) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut guard = self
                .locks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.len() > 256 {
                guard.retain(|_, weak| weak.strong_count() > 0);
            }
            if let Some(existing) = guard.get(command_id).and_then(Weak::upgrade) {
                existing
            } else {
                let fresh = Arc::new(tokio::sync::Mutex::new(()));
                guard.insert(command_id.clone(), Arc::downgrade(&fresh));
                fresh
            }
        };
        lock.lock_owned().await
    }
}

#[derive(Clone)]
enum NotificationSink {
    Peer(PeerMessageSender),
    Channel(mpsc::Sender<RpcNotification>),
}

impl NotificationSink {
    fn try_send(&self, notification: RpcNotification) -> Result<(), SessionSendError> {
        match self {
            Self::Peer(sender) => sender.try_send_notification(notification),
            Self::Channel(tx) => tx.try_send(notification).map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => SessionSendError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => SessionSendError::Closed,
            }),
        }
    }
}

enum HubCommand {
    Attach {
        peer: AuthenticatedPeer,
        sink: NotificationSink,
        ack: oneshot::Sender<()>,
    },
    Detach {
        connection_id: Uuid,
        ack: oneshot::Sender<()>,
    },
    Subscribe {
        connection_id: Uuid,
        thread_id: ThreadId,
        ack: oneshot::Sender<bool>,
    },
    Unsubscribe {
        connection_id: Uuid,
        thread_id: ThreadId,
        ack: oneshot::Sender<bool>,
    },
    SubscribeKb {
        connection_id: Uuid,
        kb_id: KbId,
        ack: oneshot::Sender<bool>,
    },
    UnsubscribeKb {
        connection_id: Uuid,
        kb_id: KbId,
        ack: oneshot::Sender<bool>,
    },
    PublishEvent {
        event: Box<HostEvent>,
    },
    NotifyHostStatus {
        host_id: HostId,
        host_name: String,
        runtime: String,
        protocol_version: u32,
        active_runs: u32,
        pending_requests: u32,
        apns_enabled: bool,
        apns_environments: Vec<RelayApnsEnvironment>,
        remote_terminal_enabled: bool,
        ack: oneshot::Sender<()>,
    },
    FlushAll {
        ack: oneshot::Sender<()>,
    },
}

struct PendingHubInit {
    storage: StorageHandle,
    cmd_rx: mpsc::Receiver<HubCommand>,
    sched_events_rx: broadcast::Receiver<HostEvent>,
    kb_events_rx: Option<broadcast::Receiver<HostEvent>>,
    shutdown_rx: watch::Receiver<bool>,
    delta_throttle_window: Duration,
    max_coalesced_delta_bytes: usize,
}

pub(crate) struct DispatcherInner {
    pub(crate) storage: StorageHandle,
    pub(crate) scheduler: RunScheduler,
    pub(crate) device_store: Arc<DeviceStore>,
    pub(crate) runtime_name: String,
    pub(crate) disable_ambient_cli_discovery: bool,
    pub(crate) catalog: RwLock<InstanceCatalog>,
    pub(crate) mcp_manager: RwLock<Option<McpManager>>,
    pub(crate) skills_manager: RwLock<Option<SkillsManager>>,
    pub(crate) bot_service: RwLock<Option<BotService>>,
    pub(crate) routine_scheduler: RwLock<Option<BotRoutineScheduler>>,
    pub(crate) kb_manager: RwLock<Option<KnowledgeBaseManager>>,
    pub(crate) transport: RwLock<Option<Arc<TransportService>>>,
    pub(crate) terminals: RemoteTerminalManager,
    pub(crate) staged_attachments: Mutex<HashMap<Uuid, HashSet<AttachmentId>>>,
    peer_sinks: RwLock<HashMap<Uuid, NotificationSink>>,
    pub(crate) inflight_commands: InflightCommands,
    hub_tx: mpsc::Sender<HubCommand>,
    hub_init: Mutex<Option<PendingHubInit>>,
    hub_handle: Mutex<Option<JoinHandle<()>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl Drop for DispatcherInner {
    fn drop(&mut self) {
        let _prev = self.shutdown_tx.send_replace(true);
    }
}

/// Mobile restricted-role JSON-RPC 2.0 dispatcher implementing [`ReadySessionHandler`].
///
/// Strictly enforces [`DeviceRole::Mobile`] permissions, strips host filesystem paths from all
/// responses and notifications, and coalesces high-frequency `thread.delta` streams per subscribed
/// mobile connection over a ~50ms fixed window.
#[derive(Clone)]
pub struct MobileRpcDispatcher {
    inner: Arc<DispatcherInner>,
}

impl fmt::Debug for MobileRpcDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MobileRpcDispatcher")
            .field("host_id", &self.inner.device_store.host_id())
            .field("runtime_name", &self.inner.runtime_name)
            .finish()
    }
}

impl MobileRpcDispatcher {
    /// Creates a new [`MobileRpcDispatcher`] wired to the host storage, run scheduler, and device
    /// store, immediately starting its subscription & delta-coalescing hub when a Tokio runtime is
    /// active (or lazily on first async invocation otherwise).
    #[must_use]
    pub fn new(
        storage: StorageHandle,
        scheduler: RunScheduler,
        device_store: Arc<DeviceStore>,
        config: MobileRpcConfig,
    ) -> Self {
        let (hub_tx, cmd_rx) = mpsc::channel(HUB_COMMAND_CHANNEL_CAPACITY);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let sched_events_rx = scheduler.subscribe_events();
        let max_coalesced_delta_bytes = if config.max_coalesced_delta_bytes == 0 {
            MAX_COALESCED_DELTA_BYTES
        } else {
            config.max_coalesced_delta_bytes
        };

        let kb_events_rx = config
            .kb_manager
            .as_ref()
            .map(KnowledgeBaseManager::subscribe_events);
        let pending_init = PendingHubInit {
            storage: storage.clone(),
            cmd_rx,
            sched_events_rx,
            kb_events_rx,
            shutdown_rx,
            delta_throttle_window: config.delta_throttle_window,
            max_coalesced_delta_bytes,
        };

        let runtime_name = if config.runtime_name.trim().is_empty() {
            DEFAULT_RUNTIME.to_owned()
        } else {
            config.runtime_name
        };

        let initial_mcp_manager = scheduler.mcp_manager();
        let initial_skills_manager = scheduler.skills_manager();
        let inner = Arc::new(DispatcherInner {
            storage,
            scheduler,
            device_store,
            runtime_name,
            disable_ambient_cli_discovery: config.disable_ambient_cli_discovery,
            catalog: RwLock::new(InstanceCatalog {
                instances: config.instances,
                default_instance_id: config.default_instance_id,
                host_defaults: None,
            }),
            mcp_manager: RwLock::new(initial_mcp_manager),
            skills_manager: RwLock::new(initial_skills_manager),
            bot_service: RwLock::new(None),
            routine_scheduler: RwLock::new(None),
            kb_manager: RwLock::new(config.kb_manager),
            transport: RwLock::new(None),
            terminals: config.terminals.unwrap_or_default(),
            staged_attachments: Mutex::new(HashMap::new()),
            peer_sinks: RwLock::new(HashMap::new()),
            inflight_commands: InflightCommands::default(),
            hub_tx,
            hub_init: Mutex::new(Some(pending_init)),
            hub_handle: Mutex::new(None),
            shutdown_tx,
        });

        let dispatcher = Self { inner };
        dispatcher.ensure_hub_started();
        dispatcher
    }

    /// Creates a [`MobileRpcDispatcher`] with canonical default configuration (~50ms delta window).
    #[must_use]
    pub fn with_defaults(
        storage: StorageHandle,
        scheduler: RunScheduler,
        device_store: Arc<DeviceStore>,
    ) -> Self {
        Self::new(storage, scheduler, device_store, MobileRpcConfig::default())
    }

    /// Replaces the configured Agent instance catalog exposed to `thread.draftOptions`,
    /// `thread.create`, and `run.start`.
    pub fn set_instances(
        &self,
        instances: Vec<AgentInstanceConfig>,
        default_instance_id: Option<String>,
    ) {
        let mut guard = self
            .inner
            .catalog
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.instances = instances;
        guard.default_instance_id = default_instance_id;
    }

    pub(crate) fn set_host_agent_catalog(
        &self,
        instances: Vec<AgentInstanceConfig>,
        defaults: AgentDefaultsConfig,
    ) {
        let mut catalog = self
            .inner
            .catalog
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        catalog.instances = instances;
        catalog.host_defaults = Some(defaults);
    }

    /// Returns a snapshot of the currently synced Agent instance catalog.
    #[must_use]
    pub fn instances(&self) -> Vec<AgentInstanceConfig> {
        self.inner
            .catalog
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .instances
            .clone()
    }

    /// Attaches or replaces the host [`McpManager`] used to serve read-only redacted `mcp.list`.
    pub fn set_mcp_manager(&self, manager: Option<McpManager>) {
        let mut guard = self
            .inner
            .mcp_manager
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = manager;
    }

    /// Attaches or replaces the host [`SkillsManager`] used to serve read-only redacted `skill.list`.
    pub fn set_skills_manager(&self, manager: Option<SkillsManager>) {
        let mut guard = self
            .inner
            .skills_manager
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = manager;
    }

    /// Returns the attached host [`KnowledgeBaseManager`], if configured.
    #[must_use]
    pub fn kb_manager(&self) -> Option<KnowledgeBaseManager> {
        self.inner
            .kb_manager
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Attaches the live [`TransportService`] so `host.status` and `push.register` reflect
    /// Relay-negotiated APNs capability state.
    pub fn set_transport(&self, transport: Option<Arc<TransportService>>) {
        let mut guard = self
            .inner
            .transport
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = transport;
    }

    /// Attaches or replaces the host [`BotService`] used to serve the 20 shared Mobile Bot RPCs
    /// and enrich Bot-thread `run.start` calls with frozen `SOUL.md`/`MEMORY.md` + per-run MCP
    /// session leases.
    pub fn set_bot_service(&self, service: Option<BotService>) {
        let mut guard = self
            .inner
            .bot_service
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = service;
    }

    /// Attaches or replaces the live [`BotRoutineScheduler`] used for `bot.routine.runNow` and
    /// waking background scheduling after routine toggles.
    pub fn set_routine_scheduler(&self, scheduler: Option<BotRoutineScheduler>) {
        let mut guard = self
            .inner
            .routine_scheduler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = scheduler;
    }

    pub(crate) fn bot_service(&self) -> Option<BotService> {
        self.inner
            .bot_service
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn routine_scheduler(&self) -> Option<BotRoutineScheduler> {
        self.inner
            .routine_scheduler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the currently negotiated Relay APNs status `(enabled, environments)`.
    #[must_use]
    pub fn apns_status(&self) -> (bool, Vec<RelayApnsEnvironment>) {
        let transport = self
            .inner
            .transport
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        transport
            .map(|t| t.negotiated_apns_info())
            .unwrap_or_else(|| (false, Vec::new()))
    }

    /// Returns a reference to the shared [`RemoteTerminalManager`].
    #[must_use]
    pub fn terminals(&self) -> &RemoteTerminalManager {
        &self.inner.terminals
    }

    pub(crate) fn record_staged_attachment(
        &self,
        connection_id: Uuid,
        attachment_id: AttachmentId,
    ) {
        let mut guard = self
            .inner
            .staged_attachments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entry(connection_id)
            .or_default()
            .insert(attachment_id);
    }

    pub(crate) fn owns_staged_attachment(
        &self,
        connection_id: Uuid,
        attachment_id: &AttachmentId,
    ) -> bool {
        let guard = self
            .inner
            .staged_attachments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(&connection_id)
            .is_some_and(|ids| ids.contains(attachment_id))
    }

    pub(crate) fn consume_staged_attachments(
        &self,
        connection_id: Uuid,
        attachment_ids: &[AttachmentId],
    ) {
        let mut guard = self
            .inner
            .staged_attachments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ids) = guard.get_mut(&connection_id) {
            for att_id in attachment_ids {
                ids.remove(att_id);
            }
            if ids.is_empty() {
                guard.remove(&connection_id);
            }
        }
    }

    pub(crate) fn terminal_sink_for_connection(
        &self,
        connection_id: Uuid,
    ) -> Option<TerminalNotificationSink> {
        let sink = self
            .inner
            .peer_sinks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&connection_id)
            .cloned()?;
        Some(Arc::new(move |notif| sink.try_send(notif)))
    }

    /// Publishes an internal [`HostEvent`] into the mobile notification hub (e.g. `ProjectChanged`
    /// emitted by desktop/host management paths).
    pub fn publish_event(&self, event: HostEvent) {
        self.ensure_hub_started();
        if let Err(err) = self.inner.hub_tx.try_send(HubCommand::PublishEvent {
            event: Box::new(event),
        }) {
            debug!(error = %err, "mobile RPC hub dropped or saturated while publishing HostEvent");
        }
    }

    /// Broadcasts a `host.statusChanged` JSON-RPC 2.0 notification to all connected mobile peers.
    pub async fn notify_host_status_changed(&self) {
        self.ensure_hub_started();
        let active_runs = match self.inner.storage.count_active_runs().await {
            Ok(count) => count,
            Err(err) => {
                warn!(error = %err, "failed to count active runs for host.statusChanged");
                return;
            }
        };
        let pending_requests = match self
            .inner
            .storage
            .count_pending_requests_excluding_bot_channels()
            .await
        {
            Ok(count) => count,
            Err(err) => {
                warn!(error = %err, "failed to count pending requests for host.statusChanged");
                return;
            }
        };

        let (apns_enabled, apns_environments) = self.apns_status();
        let (ack_tx, ack_rx) = oneshot::channel();
        let cmd = HubCommand::NotifyHostStatus {
            host_id: self.inner.device_store.host_id(),
            host_name: self.inner.device_store.host_name(),
            runtime: self.inner.runtime_name.clone(),
            protocol_version: PROTOCOL_VERSION,
            active_runs,
            pending_requests,
            apns_enabled,
            apns_environments,
            remote_terminal_enabled: true,
            ack: ack_tx,
        };
        if self.inner.hub_tx.send(cmd).await.is_ok() && ack_rx.await.is_err() {
            debug!("mobile RPC hub dropped host.statusChanged ack receiver");
        }
    }

    /// Attaches a mobile connection backed by an in-process bounded notification channel and
    /// returns its receiver. Useful for in-process adapters and integration tests.
    pub async fn connect_channel(
        &self,
        peer: AuthenticatedPeer,
        capacity: usize,
    ) -> mpsc::Receiver<RpcNotification> {
        let cap = capacity.max(1);
        let (tx, rx) = mpsc::channel(cap);
        self.attach_channel(peer, tx).await;
        rx
    }

    /// Attaches a mobile connection using a caller-owned notification sender channel.
    pub async fn attach_channel(&self, peer: AuthenticatedPeer, tx: mpsc::Sender<RpcNotification>) {
        if peer.role != DeviceRole::Mobile {
            warn!(
                device_id = %peer.device_id.0,
                role = ?peer.role,
                "refusing to attach non-mobile peer to MobileRpcDispatcher"
            );
            return;
        }
        self.attach_sink(peer, NotificationSink::Channel(tx)).await;
    }

    /// Detaches a connected mobile session, discards its subscription & staged-attachment state,
    /// and terminates all remote terminal PTYs owned by that connection.
    pub async fn detach_connection(&self, connection_id: Uuid) {
        self.ensure_hub_started();
        {
            let mut sinks = self
                .inner
                .peer_sinks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sinks.remove(&connection_id);
        }
        {
            let mut staged = self
                .inner
                .staged_attachments
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            staged.remove(&connection_id);
        }
        let closed_ptys = self.inner.terminals.close_for_connection(connection_id);
        if closed_ptys > 0 {
            debug!(
                connection_id = %connection_id,
                closed_ptys,
                "terminated remote terminals owned by disconnected mobile peer"
            );
        }
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::Detach {
                connection_id,
                ack: ack_tx,
            })
            .await
            .is_ok()
            && ack_rx.await.is_err()
        {
            debug!("mobile RPC hub dropped detach ack receiver");
        }
    }

    /// Flushes all currently buffered `thread.delta` payloads across every mobile connection.
    pub async fn flush_pending_deltas(&self) {
        self.ensure_hub_started();
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::FlushAll { ack: ack_tx })
            .await
            .is_ok()
            && ack_rx.await.is_err()
        {
            debug!("mobile RPC hub dropped flush_all ack receiver");
        }
    }

    /// Gracefully flushes pending deltas, terminates all active remote terminals, and stops the
    /// background subscription hub task.
    pub async fn shutdown(&self) {
        self.flush_pending_deltas().await;
        self.set_routine_scheduler(None);
        self.set_bot_service(None);
        let _closed_ptys = self.inner.terminals.shutdown_all();
        {
            let mut sinks = self
                .inner
                .peer_sinks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sinks.clear();
        }
        {
            let mut staged = self
                .inner
                .staged_attachments
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            staged.clear();
        }
        let _prev = self.inner.shutdown_tx.send_replace(true);
        let handle = {
            let mut guard = self
                .inner
                .hub_handle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        if let Some(join_handle) = handle
            && let Err(err) = join_handle.await
        {
            debug!(error = %err, "mobile RPC subscription hub join returned error on shutdown");
        }
    }

    /// Dispatches a single JSON-RPC 2.0 request under the strict [`DeviceRole::Mobile`] allowlist.
    pub async fn dispatch(&self, peer: &AuthenticatedPeer, request: RpcRequest) -> RpcMessage {
        self.ensure_hub_started();

        if let Err(err) = request.validate() {
            let id = if request.id.trim().is_empty() {
                "invalid".to_owned()
            } else {
                request.id
            };
            return rpc_err(id, ErrorCode::InvalidParams, err.to_string());
        }

        let id = request.id;
        let method = request.method;
        let params = request.params;

        // Hard role isolation gate: Mobile dispatcher rejects non-mobile peers and checks
        // `authorize_method(DeviceRole::Mobile, method)` BEFORE touching params or handlers.
        if let Err(code) = authorize_method(DeviceRole::Mobile, &method) {
            let message = match code {
                ErrorCode::Forbidden => {
                    format!("mobile role is not permitted to invoke `{method}`")
                }
                ErrorCode::MethodNotFound => format!("unknown RPC method `{method}`"),
                _ => format!("method `{method}` rejected"),
            };
            return rpc_err(id, code, message);
        }

        if peer.role != DeviceRole::Mobile {
            return rpc_err(
                id,
                ErrorCode::Forbidden,
                "mobile RPC dispatcher accepts DeviceRole::Mobile sessions only",
            );
        }

        match method.as_str() {
            shared::HOST_STATUS => sidebar::handle_host_status(self, peer, id).await,
            shared::RELAY_ACKNOWLEDGE => {
                sidebar::handle_relay_acknowledge(self, peer, id, params).await
            }
            shared::PROJECT_LIST => sidebar::handle_project_list(self, id, params).await,
            shared::THREAD_LIST => sidebar::handle_thread_list(self, id, params).await,
            shared::THREAD_LIST_SUBAGENTS => {
                sidebar::handle_thread_list_subagents(self, id, params).await
            }
            shared::THREAD_DRAFT_OPTIONS => {
                sidebar::handle_thread_draft_options(self, id, params).await
            }
            shared::THREAD_CREATE => thread::handle_thread_create(self, peer, id, params).await,
            shared::THREAD_UPDATE => thread::handle_thread_update(self, id, params).await,
            shared::THREAD_SUBSCRIBE => {
                thread::handle_thread_subscribe(self, peer, id, params).await
            }
            shared::THREAD_UNSUBSCRIBE => {
                thread::handle_thread_unsubscribe(self, peer, id, params).await
            }
            shared::THREAD_EVENTS => thread::handle_thread_events(self, id, params).await,
            shared::THREAD_REWIND => thread::handle_thread_rewind(self, id, params).await,
            shared::THREAD_FORK => thread::handle_thread_fork(self, id, params).await,
            shared::THREAD_COMPACT => thread::handle_thread_compact(self, id, params).await,
            shared::RUN_START => runs::handle_run_start(self, peer, id, params).await,
            shared::RUN_INTERRUPT => runs::handle_run_interrupt(self, id, params).await,
            shared::RUN_STEER => runs::handle_run_steer(self, peer, id, params).await,
            shared::COMMAND_RECEIPT => runs::handle_command_receipt(self, id, params).await,
            shared::REQUEST_DETAILS => requests::handle_request_details(self, id, params).await,
            shared::RUN_RESPOND_APPROVAL => {
                requests::handle_respond_approval(self, id, params).await
            }
            shared::RUN_ANSWER_QUESTION => requests::handle_answer_question(self, id, params).await,
            shared::MCP_LIST => self.handle_mcp_list(id, params).await,
            shared::SKILL_LIST => self.handle_skill_list(id, params).await,
            shared::ATTACHMENT_UPLOAD => {
                attachments::handle_attachment_upload(self, peer, id, params).await
            }
            shared::ATTACHMENT_READ => {
                attachments::handle_attachment_read(self, peer, id, params).await
            }
            shared::PUSH_REGISTER => push::handle_push_register(self, peer, id, params).await,
            shared::PUSH_UNREGISTER => push::handle_push_unregister(self, peer, id, params).await,
            shared::TERMINAL_OPEN => terminal::handle_terminal_open(self, peer, id, params).await,
            shared::TERMINAL_WRITE => terminal::handle_terminal_write(self, peer, id, params).await,
            shared::TERMINAL_RESIZE => {
                terminal::handle_terminal_resize(self, peer, id, params).await
            }
            shared::TERMINAL_CLOSE => terminal::handle_terminal_close(self, peer, id, params).await,
            other if other.starts_with("kb.") => {
                match kb::handle_mobile_kb(self, peer, id.clone(), other, params).await {
                    Some(msg) => msg,
                    None => rpc_err(
                        id,
                        ErrorCode::MethodNotFound,
                        format!("unknown RPC method `{other}`"),
                    ),
                }
            }
            // --- Shared Bots methods (Mobile-allowed methods with strict Mobile redaction) ---
            other => {
                if let Some(fut) = self.dispatch_bot_method(peer, id.clone(), other, params) {
                    fut.await
                } else {
                    rpc_err(
                        id,
                        ErrorCode::MethodNotFound,
                        format!("unknown RPC method `{other}`"),
                    )
                }
            }
        }
    }

    fn dispatch_bot_method<'a>(
        &'a self,
        peer: &'a AuthenticatedPeer,
        id: String,
        method: &str,
        params: Option<Value>,
    ) -> Option<BoxFuture<'a, RpcMessage>> {
        let fut: BoxFuture<'a, RpcMessage> = match method {
            shared::BOT_LIST => Box::pin(bots::handle_bot_list(self, id, params)),
            shared::BOT_GET => Box::pin(bots::handle_bot_get(self, id, params)),
            shared::BOT_TASK_LIST => Box::pin(bots::handle_bot_task_list(self, id, params)),
            shared::BOT_TASK_CREATE => {
                Box::pin(bots::handle_bot_task_create(self, peer, id, params))
            }
            shared::BOT_TASK_ARCHIVE => Box::pin(bots::handle_bot_task_archive(self, id, params)),
            shared::BOT_ITEM_LIST => Box::pin(bots::handle_bot_item_list(self, id, params)),
            shared::BOT_ITEM_ANSWER => {
                Box::pin(bots::handle_bot_item_answer(self, peer, id, params))
            }
            shared::BOT_ITEM_SNOOZE => Box::pin(bots::handle_bot_item_snooze(self, id, params)),
            shared::BOT_ROUTINE_LIST => Box::pin(bots::handle_bot_routine_list(self, id, params)),
            shared::BOT_ROUTINE_RUN_NOW => {
                Box::pin(bots::handle_bot_routine_run_now(self, id, params))
            }
            shared::BOT_ROUTINE_TOGGLE => {
                Box::pin(bots::handle_bot_routine_toggle(self, id, params))
            }
            shared::BOT_ESTOP_GET => {
                let msg = bots::handle_bot_estop_get(self, id);
                Box::pin(async move { msg })
            }
            shared::BOT_ESTOP_SET => {
                let msg = bots::handle_bot_estop_set(self, id, params);
                Box::pin(async move { msg })
            }
            shared::BOT_LEARNING_LIST => Box::pin(bots::handle_bot_learning_list(self, id, params)),
            shared::BOT_LEARNING_DECIDE => {
                Box::pin(bots::handle_bot_learning_decide(self, id, params))
            }
            shared::BOT_CONNECTOR_PAIRING_LIST => {
                Box::pin(bots::handle_bot_connector_pairing_list(self, id, params))
            }
            shared::BOT_CONNECTOR_PAIRING_RESOLVE => {
                Box::pin(bots::handle_bot_connector_pairing_resolve(self, id, params))
            }
            shared::BOT_CHANNEL_LIST => Box::pin(bots::handle_bot_channel_list(self, id, params)),
            shared::BOT_CHANNEL_MESSAGES => {
                Box::pin(bots::handle_bot_channel_messages(self, id, params))
            }
            shared::BOT_CHANNEL_SEND => Box::pin(bots::handle_bot_channel_send(self, id, params)),
            shared::BOT_CHANNEL_RETRY => Box::pin(bots::handle_bot_channel_retry(self, id, params)),
            shared::BOT_TOPIC_NEW => Box::pin(bots::handle_bot_topic_new(self, peer, id, params)),
            _ => return None,
        };
        Some(fut)
    }

    pub(crate) fn inner(&self) -> &DispatcherInner {
        &self.inner
    }

    async fn handle_mcp_list(&self, id: String, params: Option<Value>) -> RpcMessage {
        let parsed: McpListParams = match parse_optional_params(&id, params) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let project_root = if let Some(pid) = parsed.project_id.clone() {
            if let Some(err) = reject_if_bot_home_project(self, &id, &pid).await {
                return err;
            }
            match self.inner.storage.get_project(pid).await {
                Ok(Some(project)) => project.root_path.map(std::path::PathBuf::from),
                Ok(None) => None,
                Err(err) => return map_storage_error(id, err),
            }
        } else {
            None
        };
        let manager = self
            .inner
            .mcp_manager
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| self.inner.scheduler.mcp_manager());
        let Some(mgr) = manager else {
            return rpc_ok(
                id,
                &McpListResult {
                    servers: Vec::new(),
                    discovered_files: Vec::new(),
                },
            );
        };
        match mgr.list(parsed.project_id.as_ref(), project_root.as_deref(), true) {
            Ok(result) => rpc_ok(id, &result),
            Err(err) => rpc_err(
                id,
                ErrorCode::InternalError,
                pigcode_protocol::domain::sanitize_host_paths_for_mobile(&err.to_string()),
            ),
        }
    }

    async fn handle_skill_list(&self, id: String, params: Option<Value>) -> RpcMessage {
        let parsed: SkillListParams = match parse_optional_params(&id, params) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let project_root = if let Some(pid) = parsed.project_id.clone() {
            if let Some(err) = reject_if_bot_home_project(self, &id, &pid).await {
                return err;
            }
            match self.inner.storage.get_project(pid).await {
                Ok(Some(project)) => project.root_path.map(std::path::PathBuf::from),
                Ok(None) => None,
                Err(err) => return map_storage_error(id, err),
            }
        } else {
            None
        };
        let manager = self
            .inner
            .skills_manager
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| self.inner.scheduler.skills_manager());
        let Some(mgr) = manager else {
            return rpc_ok(id, &SkillListResult { skills: Vec::new() });
        };
        match mgr.list(parsed.project_id.as_ref(), project_root.as_deref(), true) {
            Ok(result) => rpc_ok(id, &result),
            Err(err) => rpc_err(
                id,
                ErrorCode::InternalError,
                pigcode_protocol::domain::sanitize_host_paths_for_mobile(&err.to_string()),
            ),
        }
    }

    pub(crate) async fn subscribe_connection(&self, connection_id: Uuid, thread_id: ThreadId) {
        self.ensure_hub_started();
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::Subscribe {
                connection_id,
                thread_id,
                ack: ack_tx,
            })
            .await
            .is_ok()
            && ack_rx.await.is_err()
        {
            debug!("mobile RPC hub dropped subscribe ack receiver");
        }
    }

    pub(crate) async fn unsubscribe_connection(
        &self,
        connection_id: Uuid,
        thread_id: ThreadId,
    ) -> bool {
        self.ensure_hub_started();
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::Unsubscribe {
                connection_id,
                thread_id,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        ack_rx.await.unwrap_or(false)
    }

    pub(crate) async fn subscribe_kb_connection(&self, connection_id: Uuid, kb_id: KbId) -> bool {
        self.ensure_hub_started();
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::SubscribeKb {
                connection_id,
                kb_id,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        ack_rx.await.unwrap_or(false)
    }

    pub(crate) async fn unsubscribe_kb_connection(&self, connection_id: Uuid, kb_id: KbId) -> bool {
        self.ensure_hub_started();
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::UnsubscribeKb {
                connection_id,
                kb_id,
                ack: ack_tx,
            })
            .await
            .is_err()
        {
            return false;
        }
        ack_rx.await.unwrap_or(false)
    }

    async fn attach_sink(&self, peer: AuthenticatedPeer, sink: NotificationSink) {
        self.ensure_hub_started();
        {
            let mut sinks = self
                .inner
                .peer_sinks
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sinks.insert(peer.connection_id, sink.clone());
        }
        let (ack_tx, ack_rx) = oneshot::channel();
        if self
            .inner
            .hub_tx
            .send(HubCommand::Attach {
                peer,
                sink,
                ack: ack_tx,
            })
            .await
            .is_ok()
            && ack_rx.await.is_err()
        {
            debug!("mobile RPC hub dropped attach ack receiver");
        }
    }

    fn ensure_hub_started(&self) {
        let Ok(rt_handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let init = {
            let mut guard = self
                .inner
                .hub_init
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.take()
        };
        let Some(init) = init else {
            return;
        };

        let join_handle = rt_handle.spawn(run_subscription_hub(init));
        let mut handle_guard = self
            .inner
            .hub_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *handle_guard = Some(join_handle);
    }
}

impl ReadySessionHandler for MobileRpcDispatcher {
    fn on_connected(
        &self,
        peer: AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            if peer.role != DeviceRole::Mobile {
                warn!(
                    device_id = %peer.device_id.0,
                    role = ?peer.role,
                    "ignoring on_connected for non-mobile peer on MobileRpcDispatcher"
                );
                return;
            }
            this.attach_sink(peer, NotificationSink::Peer(sender)).await;
        })
    }

    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage> {
        let this = self.clone();
        Box::pin(async move { this.dispatch(&peer, request).await })
    }

    fn handle_notification(
        &self,
        peer: AuthenticatedPeer,
        notification: RpcNotification,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            debug!(
                device_id = %peer.device_id.0,
                method = %notification.method,
                "ignoring unexpected client-to-host mobile JSON-RPC notification"
            );
        })
    }

    fn on_disconnected(&self, peer: AuthenticatedPeer) -> BoxFuture<'static, ()> {
        let this = self.clone();
        Box::pin(async move {
            this.detach_connection(peer.connection_id).await;
        })
    }
}

// ---------------------------------------------------------------------------
// Per-Connection Subscription & ~50ms Delta Coalescing Hub Actor
// ---------------------------------------------------------------------------

struct PendingDelta {
    params: ThreadDeltaParams,
    sanitize_paths: bool,
    flush_at: Instant,
    /// Number of consecutive timer flushes where a potential path-prefix tail was held back
    /// without receiving new delta bytes; once this reaches `MAX_DELTA_HOLD_CYCLES`, the held
    /// tail is force-flushed and sanitized so streams never stall indefinitely.
    held_cycles: u8,
}

const MAX_DELTA_HOLDBACK_BYTES: usize = 512;
const MAX_DELTA_HOLD_CYCLES: u8 = 2;

type DeltaStreamKey = (
    ThreadId,
    pigcode_protocol::RunId,
    pigcode_protocol::DeltaKind,
    Option<String>,
);

struct ConnectionState {
    peer: AuthenticatedPeer,
    sink: NotificationSink,
    subscribed_threads: HashSet<ThreadId>,
    subscribed_kbs: HashSet<KbId>,
    pending_deltas: HashMap<ThreadId, PendingDelta>,
    /// Tracks the last wire `revision` emitted per logical delta stream so splitting a single
    /// incoming delta into `(emit_prefix, hold_tail)` always produces strictly increasing wire
    /// revisions (preventing Flutter Mobile's duplicate-revision deduplicator from dropping tails).
    last_emitted_delta_rev: HashMap<DeltaStreamKey, u64>,
}

impl ConnectionState {
    fn send_delta(&mut self, params: &ThreadDeltaParams, sanitize_paths: bool) -> bool {
        let mut wire_params = params.clone();
        if wire_params.revision > 0 {
            let key = (
                wire_params.thread_id.clone(),
                wire_params.run_id.clone(),
                wire_params.kind,
                wire_params.tool_id.clone(),
            );
            let next_rev = match self.last_emitted_delta_rev.get(&key).copied() {
                Some(prev) => wire_params.revision.max(prev.saturating_add(1)),
                None => wire_params.revision,
            };
            if self.last_emitted_delta_rev.len() >= 512
                && !self.last_emitted_delta_rev.contains_key(&key)
            {
                // Pass 1: prune inactive/unsubscribed threads first so active subscribed threads
                // and held partial-path tails keep strictly monotonic wire revision tracking.
                let pending_deltas = &self.pending_deltas;
                let subscribed = &self.subscribed_threads;
                self.last_emitted_delta_rev.retain(|(tid, rid, _, _), _| {
                    pending_deltas.contains_key(tid)
                        || subscribed.contains(tid)
                        || (tid == &key.0 && rid == &key.1)
                });
                // Pass 2: if still at capacity, evict only a single oldest entry instead of wiping
                // other subscribed threads wholesale — preferring `DeltaKind::Tool` entries (e.g.
                // a single giant run with >512 distinct `tool_id`s), then any entry outside
                // `pending_deltas`, then any lowest-rev entry != `key`.
                if self.last_emitted_delta_rev.len() >= 512 {
                    let is_pending_stream = |k: &(
                        ThreadId,
                        pigcode_protocol::RunId,
                        pigcode_protocol::DeltaKind,
                        Option<String>,
                    )| {
                        pending_deltas.get(&k.0).is_some_and(|p| {
                            p.params.run_id == k.1
                                && p.params.kind == k.2
                                && p.params.tool_id == k.3
                        })
                    };
                    let evict_key = self
                        .last_emitted_delta_rev
                        .iter()
                        .filter(|(k, _)| {
                            *k != &key
                                && !is_pending_stream(k)
                                && k.2 == pigcode_protocol::DeltaKind::Tool
                        })
                        .min_by_key(|(_, rev)| **rev)
                        .or_else(|| {
                            self.last_emitted_delta_rev
                                .iter()
                                .filter(|(k, _)| *k != &key && !is_pending_stream(k))
                                .min_by_key(|(_, rev)| **rev)
                        })
                        .or_else(|| {
                            self.last_emitted_delta_rev
                                .iter()
                                .filter(|(k, _)| *k != &key)
                                .min_by_key(|(_, rev)| **rev)
                        })
                        .map(|(k, _)| k.clone());
                    if let Some(evict_key) = evict_key {
                        let _ = self.last_emitted_delta_rev.remove(&evict_key);
                    }
                }
            }
            self.last_emitted_delta_rev.insert(key, next_rev);
            wire_params.revision = next_rev;
        }
        send_delta_notification(&self.sink, &wire_params, sanitize_paths, &self.peer)
    }
}

struct SubscriptionHubState {
    storage: StorageHandle,
    connections: HashMap<Uuid, ConnectionState>,
    /// Bounded cache of `(is_bot_channel, is_bot_thread)` for known threads so high-frequency
    /// `ThreadDelta` streams do not hit SQLite on every chunk. Storage errors are never cached.
    thread_kind_cache: HashMap<ThreadId, (bool, bool)>,
    delta_throttle_window: Duration,
    max_coalesced_delta_bytes: usize,
}

impl SubscriptionHubState {
    fn new(
        storage: StorageHandle,
        delta_throttle_window: Duration,
        max_coalesced_delta_bytes: usize,
    ) -> Self {
        Self {
            storage,
            connections: HashMap::new(),
            thread_kind_cache: HashMap::new(),
            delta_throttle_window,
            max_coalesced_delta_bytes,
        }
    }

    /// Classifies `thread_id` as `(is_hidden_or_bot_channel, is_bot_thread)`.
    /// Fails closed (`(true, true)` -> hidden from Mobile) on storage errors OR missing/deleted
    /// threads without caching errors or misses.
    async fn classify_thread_for_mobile(
        &mut self,
        thread_id: &ThreadId,
        use_cache: bool,
    ) -> (bool, bool) {
        if use_cache && let Some(&cached) = self.thread_kind_cache.get(thread_id) {
            return cached;
        }
        match self.storage.get_thread_bot_kind(thread_id).await {
            Ok(Some((bot_id, kind))) => {
                let is_bot_channel = kind == pigcode_protocol::BotThreadKind::BotChannel;
                let is_bot_thread =
                    bot_id.is_some() || kind != pigcode_protocol::BotThreadKind::User;
                let result = (is_bot_channel, is_bot_thread);
                if self.thread_kind_cache.len() >= 1024 {
                    self.thread_kind_cache.clear();
                }
                self.thread_kind_cache.insert(thread_id.clone(), result);
                result
            }
            Ok(None) => {
                self.thread_kind_cache.remove(thread_id);
                (true, true)
            }
            Err(err) => {
                warn!(
                    thread_id = %thread_id.0,
                    error = %err,
                    "failed to classify thread for mobile broadcast; failing closed"
                );
                (true, true)
            }
        }
    }

    async fn is_bot_channel_thread(&mut self, thread_id: &ThreadId) -> bool {
        self.classify_thread_for_mobile(thread_id, false).await.0
    }

    fn next_flush_deadline(&self) -> Option<Instant> {
        self.connections
            .values()
            .flat_map(|conn| conn.pending_deltas.values().map(|p| p.flush_at))
            .min()
    }

    fn attach(&mut self, peer: AuthenticatedPeer, sink: NotificationSink) {
        self.connections.insert(
            peer.connection_id,
            ConnectionState {
                peer,
                sink,
                subscribed_threads: HashSet::new(),
                subscribed_kbs: HashSet::new(),
                pending_deltas: HashMap::new(),
                last_emitted_delta_rev: HashMap::new(),
            },
        );
    }

    fn detach(&mut self, connection_id: Uuid) {
        let _removed = self.connections.remove(&connection_id);
    }

    fn subscribe(&mut self, connection_id: Uuid, thread_id: ThreadId) -> bool {
        if let Some(conn) = self.connections.get_mut(&connection_id) {
            conn.subscribed_threads.insert(thread_id);
            true
        } else {
            false
        }
    }

    fn unsubscribe(&mut self, connection_id: Uuid, thread_id: &ThreadId) -> bool {
        let Some(conn) = self.connections.get_mut(&connection_id) else {
            return false;
        };
        let mut closed = false;
        if let Some(pending) = conn.pending_deltas.remove(thread_id) {
            closed = !conn.send_delta(&pending.params, pending.sanitize_paths);
        }
        conn.last_emitted_delta_rev
            .retain(|(tid, _, _, _), _| tid != thread_id);
        let was_subscribed = conn.subscribed_threads.remove(thread_id);
        if closed {
            let _removed = self.connections.remove(&connection_id);
        }
        was_subscribed
    }

    fn subscribe_kb(&mut self, connection_id: Uuid, kb_id: KbId) -> bool {
        if let Some(conn) = self.connections.get_mut(&connection_id) {
            conn.subscribed_kbs.insert(kb_id);
            true
        } else {
            false
        }
    }

    fn unsubscribe_kb(&mut self, connection_id: Uuid, kb_id: &KbId) -> bool {
        self.connections
            .get_mut(&connection_id)
            .is_some_and(|conn| conn.subscribed_kbs.remove(kb_id))
    }

    fn flush_expired(&mut self, now: Instant) {
        let mut closed_connections = Vec::new();
        let window = self.delta_throttle_window;
        for (&conn_id, conn) in &mut self.connections {
            let mut due_threads: Vec<(Instant, ThreadId)> = conn
                .pending_deltas
                .iter()
                .filter(|(_, pending)| pending.flush_at <= now)
                .map(|(tid, pending)| (pending.flush_at, tid.clone()))
                .collect();
            due_threads.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            for (_, tid) in due_threads {
                let Some(mut pending) = conn.pending_deltas.remove(&tid) else {
                    continue;
                };
                if pending.sanitize_paths && pending.held_cycles < MAX_DELTA_HOLD_CYCLES {
                    let (emit_prefix, hold_tail) = split_safe_delta_prefix(&pending.params.delta);
                    if !hold_tail.is_empty() {
                        if !emit_prefix.is_empty() {
                            let mut prefix_params = pending.params.clone();
                            prefix_params.delta = emit_prefix.to_owned();
                            if !conn.send_delta(&prefix_params, true) {
                                closed_connections.push(conn_id);
                                break;
                            }
                            pending.held_cycles = 0;
                        } else {
                            pending.held_cycles = pending.held_cycles.saturating_add(1);
                        }
                        pending.params.delta = hold_tail.to_owned();
                        pending.flush_at = now + window.max(Duration::from_millis(50));
                        conn.pending_deltas.insert(tid, pending);
                        continue;
                    }
                }
                if !conn.send_delta(&pending.params, pending.sanitize_paths) {
                    closed_connections.push(conn_id);
                    break;
                }
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    fn flush_all(&mut self) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            let mut due_threads: Vec<(Instant, ThreadId)> = conn
                .pending_deltas
                .iter()
                .map(|(tid, pending)| (pending.flush_at, tid.clone()))
                .collect();
            due_threads.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            for (_, tid) in due_threads {
                if let Some(pending) = conn.pending_deltas.remove(&tid)
                    && !conn.send_delta(&pending.params, pending.sanitize_paths)
                {
                    closed_connections.push(conn_id);
                    break;
                }
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    async fn handle_host_event(&mut self, event: HostEvent) {
        match event {
            HostEvent::ProjectChanged { project, removed } => {
                // Strictly redact `rootPath` for Mobile role before projection.
                let payload = ProjectChangedParams {
                    project: project.for_role(DeviceRole::Mobile),
                    removed: Some(removed),
                };
                if let Some(notif) = encode_notification(notifications::PROJECT_CHANGED, &payload) {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::ThreadChanged { mut thread } => {
                // Desktop-only `bot-channel` threads (multi-Bot groups & IM connectors) must
                // never be broadcast to Mobile peers.
                let (is_bot_channel, is_bot_thread) =
                    self.classify_thread_for_mobile(&thread.id, false).await;
                if is_bot_channel {
                    return;
                }
                if is_bot_thread {
                    thread = bots::sanitize_bot_thread_summary_for_mobile(thread);
                }
                // Only flush held partial-path delta tails on non-Running status transitions so
                // routine mid-run metadata updates (`readSeq`, `pinned`, `title`, `planMode`) do
                // not split and leak an in-progress Bot-thread host path chunk.
                let flush_thread = (thread.status != pigcode_protocol::ThreadStatus::Running)
                    .then(|| thread.id.clone());
                let payload = ThreadChangedParams { thread };
                if let Some(notif) = encode_notification(notifications::THREAD_CHANGED, &payload) {
                    self.broadcast_to_all(&notif, flush_thread.as_ref());
                }
            }
            HostEvent::ThreadEvent { mut event } => {
                let (is_bot_channel, is_bot_thread) = self
                    .classify_thread_for_mobile(&event.thread_id, false)
                    .await;
                if is_bot_channel {
                    return;
                }
                if is_bot_thread {
                    event = bots::sanitize_bot_thread_event_for_mobile(event);
                }
                let thread_id = event.thread_id.clone();
                let terminal_run_id = matches!(
                    event.payload,
                    pigcode_protocol::ThreadEventPayload::RunCompleted { .. }
                        | pigcode_protocol::ThreadEventPayload::RunFailed { .. }
                        | pigcode_protocol::ThreadEventPayload::RunInterrupted { .. }
                )
                .then(|| event.run_id.clone())
                .flatten();
                let payload = ThreadEventParams { event };
                if let Some(notif) = encode_notification(notifications::THREAD_EVENT, &payload) {
                    self.send_to_thread_subscribers(&thread_id, &notif);
                }
                if let Some(finished_run_id) = terminal_run_id {
                    for conn in self.connections.values_mut() {
                        conn.last_emitted_delta_rev.retain(|(tid, rid, _, _), _| {
                            !(tid == &thread_id && rid == &finished_run_id)
                        });
                    }
                }
            }
            HostEvent::ThreadDelta {
                thread_id,
                run_id,
                revision,
                kind,
                delta,
                tool_id,
            } => {
                let (is_bot_channel, is_bot_thread) =
                    self.classify_thread_for_mobile(&thread_id, true).await;
                if is_bot_channel {
                    return;
                }
                // Suppress raw unsanitized streaming tool-output deltas on Bot threads; Mobile
                // receives sanitized `ToolStarted` / `ToolCompleted` timeline events instead.
                if is_bot_thread && kind == pigcode_protocol::domain::DeltaKind::Tool {
                    return;
                }
                let params = ThreadDeltaParams {
                    thread_id,
                    run_id,
                    revision,
                    kind,
                    delta,
                    tool_id,
                };
                self.handle_thread_delta(params, is_bot_thread);
            }
            HostEvent::ThreadContextUsageUpdated { thread_id, usage } => {
                let (is_bot_channel, _) = self.classify_thread_for_mobile(&thread_id, true).await;
                if is_bot_channel {
                    return;
                }
                let payload = ThreadContextUsageParams {
                    thread_id: thread_id.clone(),
                    usage,
                };
                if let Some(notif) =
                    encode_notification(notifications::THREAD_CONTEXT_USAGE, &payload)
                {
                    // Mid-turn context telemetry must NOT force-flush held Bot-thread partial-path
                    // delta tails prematurely before the next delta chunk completes the path token.
                    self.send_to_thread_subscribers_without_delta_flush(&thread_id, &notif);
                }
            }
            HostEvent::ThreadRewound {
                thread_id,
                before_seq,
                latest_seq,
            } => {
                let (is_bot_channel, _) = self.classify_thread_for_mobile(&thread_id, true).await;
                if is_bot_channel {
                    return;
                }
                let payload = ThreadRewoundParams {
                    thread_id: thread_id.clone(),
                    before_seq,
                    latest_seq,
                };
                if let Some(notif) = encode_notification(notifications::THREAD_REWOUND, &payload) {
                    self.send_to_thread_subscribers(&thread_id, &notif);
                }
            }
            HostEvent::RequestPending { mut request } => {
                // Suppress approvals & interactive questions belonging to Desktop-only
                // `bot-channel` threads so their summaries/prompts never leak to Mobile.
                let (is_bot_channel, is_bot_thread) = self
                    .classify_thread_for_mobile(&request.thread_id, false)
                    .await;
                if is_bot_channel {
                    return;
                }
                requests::redact_private_request_view_for_mobile(&mut request);
                if is_bot_thread {
                    request = bots::sanitize_bot_pending_request_for_mobile(request);
                }
                let flush_thread = request.thread_id.clone();
                let payload = RequestPendingParams { request };
                if let Some(notif) = encode_notification(notifications::REQUEST_PENDING, &payload) {
                    self.broadcast_to_all(&notif, Some(&flush_thread));
                }
            }
            HostEvent::RequestResolved {
                request_id,
                thread_id,
                run_id,
                state,
            } => {
                if self.is_bot_channel_thread(&thread_id).await {
                    return;
                }
                let flush_thread = thread_id.clone();
                let payload = RequestResolvedParams {
                    request_id,
                    thread_id,
                    run_id,
                    state,
                };
                if let Some(notif) = encode_notification(notifications::REQUEST_RESOLVED, &payload)
                {
                    self.broadcast_to_all(&notif, Some(&flush_thread));
                }
            }
            HostEvent::CapabilitiesChanged { kind, project_id } => {
                let payload = CapabilitiesChangedParams { kind, project_id };
                if let Some(notif) =
                    encode_notification(notifications::CAPABILITIES_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotChanged { mut bot, removed } => {
                if !removed
                    && let Ok(hidden) = self.storage.count_bot_channel_needs_you(&bot.id).await
                {
                    bot.needs_you_count = bot.needs_you_count.saturating_sub(hidden);
                }
                let payload = BotChangedParams {
                    bot: bots::sanitize_bot_summary_for_mobile(bot),
                    removed,
                };
                if let Some(notif) = encode_notification(notifications::BOT_CHANGED, &payload) {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotTaskChanged { task } => {
                if task.has_conversation == Some(false)
                    || self.is_bot_channel_thread(&task.thread_id).await
                {
                    return;
                }
                let payload = BotTaskChangedParams {
                    task: bots::sanitize_bot_task_for_mobile(task),
                };
                if let Some(notif) = encode_notification(notifications::BOT_TASK_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotItemChanged { item } => {
                if let Some(ref tid) = item.thread_id
                    && self.is_bot_channel_thread(tid).await
                {
                    return;
                }
                // R8-P1-10: Routine `precheck_cmd` approval cards contain Desktop-only shell
                // commands and must never be pushed to Mobile clients.
                if self
                    .storage
                    .is_precheck_approval_item(&item.id)
                    .await
                    .unwrap_or(true)
                {
                    return;
                }
                let payload = BotItemChangedParams {
                    item: bots::sanitize_bot_item_for_mobile(item),
                };
                if let Some(notif) = encode_notification(notifications::BOT_ITEM_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotRoutineRunChanged { bot_id, run } => {
                let payload = BotRoutineRunChangedParams {
                    bot_id,
                    run: bots::sanitize_routine_run_for_mobile(run),
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_ROUTINE_RUN_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotEstopChanged { estop } => {
                let payload = BotEstopChangedParams {
                    estop: bots::sanitize_estop_for_mobile(estop),
                };
                if let Some(notif) = encode_notification(notifications::BOT_ESTOP_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotLearningChanged { proposal } => {
                let payload = BotLearningChangedParams {
                    proposal: proposal.for_role(DeviceRole::Mobile),
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_LEARNING_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotConnectorPairingChanged { request } => {
                let payload = BotConnectorPairingChangedParams {
                    request: request.for_role(DeviceRole::Mobile),
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_CONNECTOR_PAIRING_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotChannelChanged { channel, removed } => {
                let payload = BotChannelChangedParams {
                    channel: channel.for_role(DeviceRole::Mobile),
                    removed,
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_CHANNEL_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotChannelMessageAppended { message } => {
                let payload = BotChannelMessageAppendedParams {
                    message: message.for_role(DeviceRole::Mobile),
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_CHANNEL_MESSAGE_APPENDED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotChannelDispatchChanged { dispatch } => {
                let payload = BotChannelDispatchChangedParams {
                    dispatch: dispatch.for_role(DeviceRole::Mobile),
                };
                if let Some(notif) =
                    encode_notification(notifications::BOT_CHANNEL_DISPATCH_CHANGED, &payload)
                {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::BotConnectorChanged { .. } => {
                // Connector credentials & local webhook URLs remain Desktop-only.
            }
            HostEvent::KbChanged {
                kb_id,
                kind,
                kb,
                indexed_notes,
                total_notes,
            } => {
                // Strictly redact `rootPath = None` for Mobile role before projection.
                let payload = KbChangedParams {
                    kb_id,
                    kind,
                    kb: kb.map(|summary| summary.for_role(DeviceRole::Mobile)),
                    indexed_notes,
                    total_notes,
                };
                if let Some(notif) = encode_notification(notifications::KB_CHANGED, &payload) {
                    self.broadcast_to_all(&notif, None);
                }
            }
            HostEvent::KbNoteChanged {
                kb_id,
                note_key,
                rel_path,
                previous_rel_path,
                revision,
                kind,
                actor,
                batch_group_id,
            } => {
                let target_kb = kb_id.clone();
                let payload = KbNoteChangedParams {
                    kb_id,
                    note_key,
                    rel_path,
                    previous_rel_path,
                    revision,
                    kind,
                    actor,
                    batch_group_id,
                };
                if let Some(notif) = encode_notification(notifications::KB_NOTE_CHANGED, &payload) {
                    self.send_to_kb_subscribers(&target_kb, &notif);
                }
            }
            HostEvent::KbSchemaChanged {
                kb_id,
                kind,
                slug,
                removed,
            } => {
                let target_kb = kb_id.clone();
                let payload = KbSchemaChangedParams {
                    kb_id,
                    kind,
                    slug,
                    removed,
                };
                if let Some(notif) = encode_notification(notifications::KB_SCHEMA_CHANGED, &payload)
                {
                    self.send_to_kb_subscribers(&target_kb, &notif);
                }
            }
        }
    }

    fn handle_thread_delta(&mut self, incoming: ThreadDeltaParams, sanitize_paths: bool) {
        let now = Instant::now();
        let window = self.delta_throttle_window;
        let max_bytes = self.max_coalesced_delta_bytes;
        let mut closed_connections = Vec::new();

        for (&conn_id, conn) in &mut self.connections {
            if !conn.subscribed_threads.contains(&incoming.thread_id) {
                continue;
            }

            if window.is_zero() {
                if sanitize_paths {
                    // Even with zero throttle window, coalesce across split path-prefix chunks
                    // until a safe delimiter or a terminating non-delta event arrives.
                    let mut combined =
                        if let Some(existing) = conn.pending_deltas.remove(&incoming.thread_id) {
                            let same_stream = existing.params.run_id == incoming.run_id
                                && existing.params.kind == incoming.kind
                                && existing.params.tool_id == incoming.tool_id
                                && existing.sanitize_paths;
                            if same_stream {
                                let mut merged_params = existing.params;
                                merged_params.delta.push_str(&incoming.delta);
                                merged_params.revision = incoming.revision;
                                merged_params
                            } else {
                                if !conn.send_delta(&existing.params, existing.sanitize_paths) {
                                    closed_connections.push(conn_id);
                                    continue;
                                }
                                incoming.clone()
                            }
                        } else {
                            incoming.clone()
                        };
                    let (emit_prefix, hold_tail) = split_safe_delta_prefix(&combined.delta);
                    if !emit_prefix.is_empty() {
                        let mut prefix_params = combined.clone();
                        prefix_params.delta = emit_prefix.to_owned();
                        if !conn.send_delta(&prefix_params, true) {
                            closed_connections.push(conn_id);
                            continue;
                        }
                    }
                    if !hold_tail.is_empty() {
                        combined.delta = hold_tail.to_owned();
                        conn.pending_deltas.insert(
                            incoming.thread_id.clone(),
                            PendingDelta {
                                params: combined,
                                sanitize_paths: true,
                                flush_at: now + Duration::from_millis(50),
                                held_cycles: 0,
                            },
                        );
                    }
                    continue;
                }
                if let Some(pending) = conn.pending_deltas.remove(&incoming.thread_id)
                    && !conn.send_delta(&pending.params, pending.sanitize_paths)
                {
                    closed_connections.push(conn_id);
                    continue;
                }
                if !conn.send_delta(&incoming, sanitize_paths) {
                    closed_connections.push(conn_id);
                }
                continue;
            }

            let mut flush_existing = false;
            let mut merged = false;
            let mut incoming_to_process = incoming.clone();

            if let Some(existing) = conn.pending_deltas.get_mut(&incoming.thread_id) {
                let same_stream = existing.params.run_id == incoming.run_id
                    && existing.params.kind == incoming.kind
                    && existing.params.tool_id == incoming.tool_id
                    && existing.sanitize_paths == sanitize_paths;
                let window_expired = now >= existing.flush_at;
                let within_size_cap = existing
                    .params
                    .delta
                    .len()
                    .saturating_add(incoming.delta.len())
                    <= max_bytes;

                if same_stream && within_size_cap && (!window_expired || sanitize_paths) {
                    existing.params.delta.push_str(&incoming.delta);
                    existing.params.revision = incoming.revision;
                    existing.held_cycles = 0;
                    if window_expired && sanitize_paths {
                        let (emit_prefix, hold_tail) =
                            split_safe_delta_prefix(&existing.params.delta);
                        let emit_owned = (!emit_prefix.is_empty()).then(|| {
                            let mut prefix_params = existing.params.clone();
                            prefix_params.delta = emit_prefix.to_owned();
                            prefix_params
                        });
                        let tail_owned = hold_tail.to_owned();
                        if let Some(prefix_params) = emit_owned {
                            if !conn.send_delta(&prefix_params, true) {
                                closed_connections.push(conn_id);
                                continue;
                            }
                            if let Some(existing_again) =
                                conn.pending_deltas.get_mut(&incoming.thread_id)
                            {
                                existing_again.params.delta = tail_owned;
                            }
                        }
                        if let Some(existing_again) =
                            conn.pending_deltas.get_mut(&incoming.thread_id)
                        {
                            if existing_again.params.delta.is_empty() {
                                let _ = conn.pending_deltas.remove(&incoming.thread_id);
                            } else {
                                existing_again.flush_at = now + window;
                            }
                        }
                    }
                    merged = true;
                } else {
                    flush_existing = true;
                }
            }

            if merged {
                continue;
            }

            if flush_existing
                && let Some(existing) = conn.pending_deltas.remove(&incoming.thread_id)
            {
                let same_stream = existing.params.run_id == incoming.run_id
                    && existing.params.kind == incoming.kind
                    && existing.params.tool_id == incoming.tool_id
                    && existing.sanitize_paths == sanitize_paths;
                if sanitize_paths && same_stream {
                    let (emit_prefix, hold_tail) = split_safe_delta_prefix(&existing.params.delta);
                    if !emit_prefix.is_empty() {
                        let mut prefix_params = existing.params.clone();
                        prefix_params.delta = emit_prefix.to_owned();
                        if !conn.send_delta(&prefix_params, true) {
                            closed_connections.push(conn_id);
                            continue;
                        }
                    }
                    if !hold_tail.is_empty() {
                        let mut combined = String::with_capacity(
                            hold_tail
                                .len()
                                .saturating_add(incoming_to_process.delta.len()),
                        );
                        combined.push_str(hold_tail);
                        combined.push_str(&incoming_to_process.delta);
                        incoming_to_process.delta = combined;
                    }
                } else if !conn.send_delta(&existing.params, existing.sanitize_paths) {
                    closed_connections.push(conn_id);
                    continue;
                }
            }

            if incoming_to_process.delta.len() >= max_bytes {
                if sanitize_paths {
                    let (emit_owned, tail_owned) = {
                        let (emit_prefix, hold_tail) =
                            split_safe_delta_prefix(&incoming_to_process.delta);
                        (
                            (!emit_prefix.is_empty()).then(|| {
                                let mut prefix_params = incoming_to_process.clone();
                                prefix_params.delta = emit_prefix.to_owned();
                                prefix_params
                            }),
                            (!hold_tail.is_empty()).then(|| hold_tail.to_owned()),
                        )
                    };
                    if let Some(prefix_params) = emit_owned
                        && !conn.send_delta(&prefix_params, true)
                    {
                        closed_connections.push(conn_id);
                        continue;
                    }
                    if let Some(tail_str) = tail_owned {
                        incoming_to_process.delta = tail_str;
                        conn.pending_deltas.insert(
                            incoming.thread_id.clone(),
                            PendingDelta {
                                params: incoming_to_process,
                                sanitize_paths: true,
                                flush_at: now + window,
                                held_cycles: 0,
                            },
                        );
                    }
                } else if !conn.send_delta(&incoming_to_process, sanitize_paths) {
                    closed_connections.push(conn_id);
                }
            } else {
                conn.pending_deltas.insert(
                    incoming.thread_id.clone(),
                    PendingDelta {
                        params: incoming_to_process,
                        sanitize_paths,
                        flush_at: now + window,
                        held_cycles: 0,
                    },
                );
            }
        }

        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    fn broadcast_to_all(
        &mut self,
        notification: &RpcNotification,
        flush_thread: Option<&ThreadId>,
    ) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            if let Some(tid) = flush_thread
                && let Some(pending) = conn.pending_deltas.remove(tid)
                && !conn.send_delta(&pending.params, pending.sanitize_paths)
            {
                closed_connections.push(conn_id);
                continue;
            }
            if !deliver_notification(&conn.sink, notification.clone(), &conn.peer) {
                closed_connections.push(conn_id);
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    fn send_to_thread_subscribers(&mut self, thread_id: &ThreadId, notification: &RpcNotification) {
        self.send_to_thread_subscribers_inner(thread_id, notification, true);
    }

    fn send_to_thread_subscribers_without_delta_flush(
        &mut self,
        thread_id: &ThreadId,
        notification: &RpcNotification,
    ) {
        self.send_to_thread_subscribers_inner(thread_id, notification, false);
    }

    fn send_to_thread_subscribers_inner(
        &mut self,
        thread_id: &ThreadId,
        notification: &RpcNotification,
        flush_pending_deltas: bool,
    ) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            if !conn.subscribed_threads.contains(thread_id) {
                continue;
            }
            if flush_pending_deltas
                && let Some(pending) = conn.pending_deltas.remove(thread_id)
                && !conn.send_delta(&pending.params, pending.sanitize_paths)
            {
                closed_connections.push(conn_id);
                continue;
            }
            if !deliver_notification(&conn.sink, notification.clone(), &conn.peer) {
                closed_connections.push(conn_id);
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    fn send_to_kb_subscribers(&mut self, kb_id: &KbId, notification: &RpcNotification) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            if !conn.subscribed_kbs.contains(kb_id) {
                continue;
            }
            if !deliver_notification(&conn.sink, notification.clone(), &conn.peer) {
                closed_connections.push(conn_id);
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn broadcast_host_status(
        &mut self,
        host_id: &HostId,
        host_name: &str,
        runtime: &str,
        protocol_version: u32,
        active_runs: u32,
        pending_requests: u32,
        apns_enabled: bool,
        apns_environments: &[RelayApnsEnvironment],
        remote_terminal_enabled: bool,
    ) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            let status = HostStatusResult {
                host_id: host_id.clone(),
                host_name: host_name.to_owned(),
                device_id: Some(conn.peer.device_id.clone()),
                runtime: runtime.to_owned(),
                protocol_version,
                active_runs,
                pending_requests,
                apns_enabled,
                apns_environments: apns_environments.to_vec(),
                remote_terminal_enabled,
            };
            if let Some(notif) = encode_notification(NOTIFICATION_HOST_STATUS_CHANGED, &status)
                && !deliver_notification(&conn.sink, notif, &conn.peer)
            {
                closed_connections.push(conn_id);
            }
        }
        for conn_id in closed_connections {
            let _removed = self.connections.remove(&conn_id);
        }
    }
}

async fn run_subscription_hub(init: PendingHubInit) {
    let PendingHubInit {
        storage,
        mut cmd_rx,
        mut sched_events_rx,
        mut kb_events_rx,
        mut shutdown_rx,
        delta_throttle_window,
        max_coalesced_delta_bytes,
    } = init;

    let mut state =
        SubscriptionHubState::new(storage, delta_throttle_window, max_coalesced_delta_bytes);
    let mut scheduler_bus_open = true;
    let mut kb_bus_open = kb_events_rx.is_some();

    loop {
        if *shutdown_rx.borrow() {
            state.flush_all();
            break;
        }

        let next_deadline = state.next_flush_deadline();

        tokio::select! {
            () = wait_watch_true(&mut shutdown_rx) => {
                state.flush_all();
                break;
            }
            () = async {
                if let Some(deadline) = next_deadline {
                    sleep_until(deadline).await;
                } else {
                    std::future::pending::<()>().await;
                }
            }, if next_deadline.is_some() => {
                state.flush_expired(Instant::now());
            }
            sched = sched_events_rx.recv(), if scheduler_bus_open => {
                match sched {
                    Ok(event) => state.handle_host_event(event).await,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "mobile RPC subscription hub lagged behind scheduler HostEvent bus");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        scheduler_bus_open = false;
                    }
                }
            }
            kb_ev = async {
                if let Some(ref mut rx) = kb_events_rx {
                    rx.recv().await
                } else {
                    std::future::pending().await
                }
            }, if kb_bus_open => {
                match kb_ev {
                    Ok(event) => state.handle_host_event(event).await,
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "mobile RPC subscription hub lagged behind KB HostEvent bus");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        kb_bus_open = false;
                    }
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    state.flush_all();
                    break;
                };
                match cmd {
                    HubCommand::Attach { peer, sink, ack } => {
                        state.attach(peer, sink);
                        if ack.send(()).is_err() {
                            debug!("attach caller dropped ack receiver");
                        }
                    }
                    HubCommand::Detach { connection_id, ack } => {
                        state.detach(connection_id);
                        if ack.send(()).is_err() {
                            debug!("detach caller dropped ack receiver");
                        }
                    }
                    HubCommand::Subscribe { connection_id, thread_id, ack } => {
                        let subscribed = state.subscribe(connection_id, thread_id);
                        if ack.send(subscribed).is_err() {
                            debug!("subscribe caller dropped ack receiver");
                        }
                    }
                    HubCommand::Unsubscribe { connection_id, thread_id, ack } => {
                        if scheduler_bus_open {
                            drain_ready_scheduler_events(&mut sched_events_rx, &mut state, &mut scheduler_bus_open).await;
                        }
                        let unsubscribed = state.unsubscribe(connection_id, &thread_id);
                        if ack.send(unsubscribed).is_err() {
                            debug!("unsubscribe caller dropped ack receiver");
                        }
                    }
                    HubCommand::SubscribeKb { connection_id, kb_id, ack } => {
                        let subscribed = state.subscribe_kb(connection_id, kb_id);
                        if ack.send(subscribed).is_err() {
                            debug!("subscribe_kb caller dropped ack receiver");
                        }
                    }
                    HubCommand::UnsubscribeKb { connection_id, kb_id, ack } => {
                        let unsubscribed = state.unsubscribe_kb(connection_id, &kb_id);
                        if ack.send(unsubscribed).is_err() {
                            debug!("unsubscribe_kb caller dropped ack receiver");
                        }
                    }
                    HubCommand::PublishEvent { event } => {
                        state.handle_host_event(*event).await;
                    }
                    HubCommand::NotifyHostStatus {
                        host_id,
                        host_name,
                        runtime,
                        protocol_version,
                        active_runs,
                        pending_requests,
                        apns_enabled,
                        apns_environments,
                        remote_terminal_enabled,
                        ack,
                    } => {
                        state.broadcast_host_status(
                            &host_id,
                            &host_name,
                            &runtime,
                            protocol_version,
                            active_runs,
                            pending_requests,
                            apns_enabled,
                            &apns_environments,
                            remote_terminal_enabled,
                        );
                        if ack.send(()).is_err() {
                            debug!("notify host status caller dropped ack receiver");
                        }
                    }
                    HubCommand::FlushAll { ack } => {
                        if scheduler_bus_open {
                            drain_ready_scheduler_events(&mut sched_events_rx, &mut state, &mut scheduler_bus_open).await;
                        }
                        state.flush_all();
                        if ack.send(()).is_err() {
                            debug!("flush_all caller dropped ack receiver");
                        }
                    }
                }
            }
        }
    }
}

async fn drain_ready_scheduler_events(
    sched_events_rx: &mut broadcast::Receiver<HostEvent>,
    state: &mut SubscriptionHubState,
    scheduler_bus_open: &mut bool,
) {
    for _ in 0..MAX_INLINE_SCHEDULER_DRAIN {
        match sched_events_rx.try_recv() {
            Ok(event) => state.handle_host_event(event).await,
            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                warn!(
                    skipped,
                    "mobile RPC subscription hub lagged behind scheduler HostEvent bus"
                );
            }
            Err(broadcast::error::TryRecvError::Empty) => break,
            Err(broadcast::error::TryRecvError::Closed) => {
                *scheduler_bus_open = false;
                break;
            }
        }
    }
}

async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow_and_update() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow_and_update() {
            return;
        }
    }
}

fn encode_notification<T: Serialize>(method: &str, payload: &T) -> Option<RpcNotification> {
    match RpcNotification::from_typed(method, payload) {
        Ok(notif) => Some(notif),
        Err(err) => {
            warn!(method, error = %err, "failed to serialize mobile JSON-RPC notification");
            None
        }
    }
}

/// Splits a Bot-thread streaming delta into `(safe_to_emit_prefix, held_path_tail)`.
/// If the trailing token after the last delimiter could be a partial host path prefix (e.g.
/// `"/Us"`, `"/Users/alice"`, `"C:"`, `"~"`, `"\\"`, `"file:"`), it is held back briefly so
/// subsequent chunks complete the full path token before `sanitize_host_paths_for_mobile` runs.
fn split_safe_delta_prefix(delta: &str) -> (&str, &str) {
    if delta.is_empty() {
        return ("", "");
    }
    let split_at = delta
        .char_indices()
        .rev()
        .find_map(|(idx, ch)| {
            let is_delimiter = ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\''
                        | '`'
                        | ')'
                        | ']'
                        | '}'
                        | '>'
                        | ','
                        | ';'
                        | '*'
                        | '，'
                        | '。'
                        | '；'
                        | '：'
                        | '、'
                        | '！'
                        | '？'
                        | '）'
                        | '】'
                        | '」'
                        | '』'
                        | '》'
                        | '”'
                        | '’'
                );
            is_delimiter.then_some(idx + ch.len_utf8())
        })
        .unwrap_or(0);
    let tail = &delta[split_at..];
    if !tail.is_empty() && tail.len() <= MAX_DELTA_HOLDBACK_BYTES && tail_could_be_path_prefix(tail)
    {
        (&delta[..split_at], tail)
    } else {
        (delta, "")
    }
}

fn tail_could_be_path_prefix(tail: &str) -> bool {
    if tail.starts_with('/')
        || tail.starts_with('~')
        || tail.starts_with('\\')
        || tail.contains('/')
        || tail.contains('\\')
        || tail.contains('~')
        || tail.contains(':')
    {
        return true;
    }
    // Also inspect the trailing ASCII slice after opening delimiters, shell operators, `=`,
    // or CJK text (e.g. `--config=C`, `open(file`, `「C`, `位于C`) so Windows drive letters
    // and `file://` URIs split across streaming chunks are held back while keeping preceding
    // CJK characters intact for `prev_is_cjk_text` classification.
    let suffix_start = tail
        .char_indices()
        .rev()
        .find_map(|(idx, ch)| {
            let is_open_or_non_ascii = !ch.is_ascii()
                || matches!(
                    ch,
                    '=' | '('
                        | '['
                        | '{'
                        | '<'
                        | ':'
                        | '|'
                        | '&'
                        | '!'
                        | '_'
                        | '+'
                        | '-'
                        | '#'
                        | '@'
                        | '^'
                );
            is_open_or_non_ascii.then_some(idx + ch.len_utf8())
        })
        .unwrap_or(0);
    const LOCAL_FS_URI_PREFIXES: &[&str] = &[
        "file://",
        "vscode://file/",
        "vscode-insiders://file/",
        "cursor://file/",
        "windsurf://file/",
    ];
    let candidate = &tail[suffix_start..];
    if !candidate.is_empty() {
        let bytes = candidate.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_alphabetic() {
            return true;
        }
        let lower = candidate.to_ascii_lowercase();
        if LOCAL_FS_URI_PREFIXES.iter().any(|p| p.starts_with(&lower)) {
            return true;
        }
    }
    // Also inspect scheme-character suffix (preserving `-`, `+`, `.` for schemes like
    // `vscode-insiders://file/` or `git+file://`) — even when `candidate` is empty (e.g.
    // `vscode-`) or prefixed by a diff/delimiter sign (`+vscode-in`, `foo-vscode-in`).
    let scheme_start = tail
        .char_indices()
        .rev()
        .find_map(|(idx, ch)| {
            let is_non_scheme = !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '+' | '.'));
            is_non_scheme.then_some(idx + ch.len_utf8())
        })
        .unwrap_or(0);
    let scheme_cand = tail[scheme_start..].to_ascii_lowercase();
    if scheme_cand.is_empty() {
        return false;
    }
    let sc_bytes = scheme_cand.as_bytes();
    for pos in 0..sc_bytes.len() {
        if pos > 0 && !matches!(sc_bytes[pos - 1], b'-' | b'+' | b'.') {
            continue;
        }
        let sub = &scheme_cand[pos..];
        if LOCAL_FS_URI_PREFIXES.iter().any(|p| p.starts_with(sub)) {
            return true;
        }
        // Hold compound `*+file://` / `*-file://` / `*.file://` prefixes (e.g. `git+`, `git+fi`,
        // `git+file`) split mid-scheme.
        if pos > 0
            && sc_bytes[..pos - 1].iter().any(u8::is_ascii_alphabetic)
            && "file://".starts_with(sub)
        {
            return true;
        }
    }
    matches!(sc_bytes.last(), Some(b'+' | b'-' | b'.'))
        && sc_bytes[..sc_bytes.len() - 1]
            .iter()
            .any(u8::is_ascii_alphabetic)
}

fn send_delta_notification(
    sink: &NotificationSink,
    params: &ThreadDeltaParams,
    sanitize_paths: bool,
    peer: &AuthenticatedPeer,
) -> bool {
    let notif = if sanitize_paths {
        let mut sanitized = params.clone();
        sanitized.delta =
            pigcode_protocol::domain::sanitize_host_paths_for_mobile(&sanitized.delta);
        encode_notification(notifications::THREAD_DELTA, &sanitized)
    } else {
        encode_notification(notifications::THREAD_DELTA, params)
    };
    let Some(notif) = notif else {
        return true;
    };
    deliver_notification(sink, notif, peer)
}

/// Returns `true` if the connection remains open, or `false` if the sink is closed and should be pruned.
fn deliver_notification(
    sink: &NotificationSink,
    notification: RpcNotification,
    peer: &AuthenticatedPeer,
) -> bool {
    match sink.try_send(notification) {
        Ok(()) => true,
        Err(SessionSendError::QueueFull) => {
            warn!(
                device_id = %peer.device_id.0,
                connection_id = %peer.connection_id,
                "dropping mobile JSON-RPC notification because outbound queue is full"
            );
            true
        }
        Err(SessionSendError::Closed) => {
            debug!(
                device_id = %peer.device_id.0,
                connection_id = %peer.connection_id,
                "pruning closed mobile notification sink"
            );
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Shared JSON-RPC Envelope & Sanitized Error Mapping Helpers
// ---------------------------------------------------------------------------

pub(crate) fn parse_required_params<T: DeserializeOwned>(
    id: &str,
    params: Option<Value>,
) -> Result<T, RpcMessage> {
    let Some(value) = params else {
        return Err(rpc_err(
            id.to_owned(),
            ErrorCode::InvalidParams,
            "missing required params object",
        ));
    };
    serde_json::from_value(value).map_err(|err| {
        rpc_err(
            id.to_owned(),
            ErrorCode::InvalidParams,
            format!("invalid params: {err}"),
        )
    })
}

pub(crate) fn parse_optional_params<T: DeserializeOwned + Default>(
    id: &str,
    params: Option<Value>,
) -> Result<T, RpcMessage> {
    match params {
        None => Ok(T::default()),
        Some(value) => serde_json::from_value(value).map_err(|err| {
            rpc_err(
                id.to_owned(),
                ErrorCode::InvalidParams,
                format!("invalid params: {err}"),
            )
        }),
    }
}

pub(crate) async fn reject_if_bot_home_project(
    dispatcher: &MobileRpcDispatcher,
    id: &str,
    project_id: &pigcode_protocol::domain::ProjectId,
) -> Option<RpcMessage> {
    match dispatcher
        .inner()
        .storage
        .is_project_bot_home(project_id)
        .await
    {
        Ok(Some(true)) => Some(rpc_err(
            id.to_owned(),
            ErrorCode::Forbidden,
            "internal bot home project cannot be accessed directly from mobile",
        )),
        Ok(Some(false) | None) => None,
        Err(err) => Some(map_storage_error(id.to_owned(), err)),
    }
}

pub(crate) async fn reject_if_bot_channel_thread(
    dispatcher: &MobileRpcDispatcher,
    id: &str,
    thread_id: &ThreadId,
) -> Option<RpcMessage> {
    match dispatcher
        .inner()
        .storage
        .is_bot_channel_thread(thread_id)
        .await
    {
        Ok(true) => Some(rpc_err(
            id.to_owned(),
            ErrorCode::Forbidden,
            "internal bot channel/connector threads are desktop-only",
        )),
        Ok(false) => None,
        Err(err) => Some(map_storage_error(id.to_owned(), err)),
    }
}

pub(crate) fn rpc_ok<T: Serialize>(id: String, result: &T) -> RpcMessage {
    match RpcSuccess::from_typed(id.clone(), result) {
        Ok(ok) => RpcMessage::Success(ok),
        Err(err) => {
            warn!(error = %err, "failed to serialize mobile JSON-RPC result");
            rpc_err(
                id,
                ErrorCode::InternalError,
                "failed to serialize response payload",
            )
        }
    }
}

pub(crate) fn rpc_err(id: String, code: ErrorCode, message: impl Into<String>) -> RpcMessage {
    RpcMessage::Failure(RpcFailure::new(id, RpcError::new(code, message)))
}

pub(crate) fn rpc_err_with_details(
    id: String,
    code: ErrorCode,
    message: impl Into<String>,
    details: Value,
) -> RpcMessage {
    RpcMessage::Failure(RpcFailure::new(
        id,
        RpcError::new(code, message).with_details(details),
    ))
}

/// Maps a [`StorageError`] to a mobile-safe JSON-RPC failure (never exposing local host paths).
pub(crate) fn map_storage_error(id: String, err: StorageError) -> RpcMessage {
    let code = err.to_error_code();
    match err {
        StorageError::NotFound { entity, id: item } => rpc_err(
            id,
            ErrorCode::NotFound,
            format!("{entity} not found: {item}"),
        ),
        StorageError::Conflict { entity, message } => rpc_err(
            id,
            ErrorCode::Conflict,
            pigcode_protocol::domain::sanitize_host_paths_for_mobile(&format!(
                "{entity} conflict: {message}"
            )),
        ),
        StorageError::CommandIdConflict { command_id } => rpc_err_with_details(
            id,
            ErrorCode::CommandIdConflict,
            format!(
                "commandId `{}` was already used with different parameters",
                command_id.0
            ),
            json!({ "commandId": command_id.0 }),
        ),
        StorageError::InvalidInput(msg) | StorageError::InvalidCursor(msg) => rpc_err(
            id,
            ErrorCode::InvalidParams,
            pigcode_protocol::domain::sanitize_host_paths_for_mobile(&msg),
        ),
        StorageError::Forbidden(msg) => rpc_err(
            id,
            ErrorCode::Forbidden,
            pigcode_protocol::domain::sanitize_host_paths_for_mobile(&msg),
        ),
        StorageError::PayloadTooLarge {
            size_bytes,
            max_bytes,
        } => rpc_err(
            id,
            ErrorCode::PayloadTooLarge,
            format!("payload size {size_bytes} bytes exceeds maximum allowed {max_bytes} bytes"),
        ),
        other => {
            warn!(error = %other, "internal storage error while handling mobile RPC");
            rpc_err(id, code, "internal storage error")
        }
    }
}

/// Maps a [`SchedulerError`] to a mobile-safe JSON-RPC failure.
pub(crate) fn map_scheduler_error(id: String, err: SchedulerError) -> RpcMessage {
    match err {
        SchedulerError::Storage(storage_err) => map_storage_error(id, storage_err),
        SchedulerError::ThreadNotFound(tid) => rpc_err(
            id,
            ErrorCode::NotFound,
            format!("thread not found: {}", tid.0),
        ),
        SchedulerError::ProjectNotFound(pid) => {
            rpc_err(id, ErrorCode::NotFound, format!("project not found: {pid}"))
        }
        SchedulerError::AdapterNotFound { agent_id } => rpc_err(
            id,
            ErrorCode::AgentUnavailable,
            format!("agent adapter unavailable: {agent_id}"),
        ),
        SchedulerError::ThreadBusy {
            thread_id,
            active_run_id,
        } => rpc_err_with_details(
            id,
            ErrorCode::ThreadBusy,
            format!("thread {} already has an active run", thread_id.0),
            json!({
                "threadId": thread_id.0,
                "activeRunId": active_run_id.0,
            }),
        ),
        SchedulerError::RunQueueFull { limit } => rpc_err_with_details(
            id,
            ErrorCode::RunQueueFull,
            format!("run queue is full (limit {limit})"),
            json!({ "limit": limit }),
        ),
        SchedulerError::ShuttingDown => {
            rpc_err(id, ErrorCode::Conflict, "host scheduler is shutting down")
        }
        SchedulerError::InvalidRequest(msg) => rpc_err(
            id,
            ErrorCode::InvalidParams,
            pigcode_protocol::domain::sanitize_host_paths_for_mobile(&msg),
        ),
    }
}

/// Maps an [`ApprovalError`] to a mobile-safe JSON-RPC failure.
pub(crate) fn map_approval_error(id: String, err: ApprovalError) -> RpcMessage {
    match err {
        ApprovalError::Storage(storage_err) => map_storage_error(id, storage_err),
        ApprovalError::NotFound(req_id) => rpc_err(
            id,
            ErrorCode::NotFound,
            format!("pending request not found: {}", req_id.0),
        ),
        ApprovalError::KindMismatch {
            request_id,
            expected,
            found,
        } => rpc_err(
            id,
            ErrorCode::InvalidParams,
            format!(
                "request {} has kind {found:?}, expected {expected:?}",
                request_id.0
            ),
        ),
        ApprovalError::ShuttingDown => {
            rpc_err(id, ErrorCode::Conflict, "approval bridge is shutting down")
        }
    }
}

/// Maps a [`DeviceStoreError`] to a mobile-safe JSON-RPC failure (never exposing local paths).
pub(crate) fn map_device_store_error(id: String, err: DeviceStoreError) -> RpcMessage {
    match err {
        DeviceStoreError::EmptyRelayRevision => rpc_err(
            id,
            ErrorCode::InvalidParams,
            "relayRevision must not be empty",
        ),
        DeviceStoreError::DeviceNotFound(_) => rpc_err(
            id,
            ErrorCode::DeviceRevoked,
            "paired device is no longer authorized",
        ),
        DeviceStoreError::InvalidApnsRegistration(msg) => {
            rpc_err(id, ErrorCode::InvalidParams, msg)
        }
        other => {
            warn!(error = %other, "internal device store error while handling mobile RPC");
            rpc_err(id, ErrorCode::InternalError, "internal host state error")
        }
    }
}

#[cfg(test)]
mod round3_delta_redaction_tests {
    use super::*;

    #[test]
    fn split_safe_delta_prefix_holds_partial_paths_and_flushes_complete_prose() {
        // Normal prose without path-like tail flushes immediately.
        assert_eq!(split_safe_delta_prefix("你好世界"), ("你好世界", ""));
        assert_eq!(split_safe_delta_prefix("Reading "), ("Reading ", ""));

        // Partial path tokens split across chunks are held back at the last delimiter.
        assert_eq!(split_safe_delta_prefix("Reading /Us"), ("Reading ", "/Us"));
        assert_eq!(
            split_safe_delta_prefix("Reading /Users/alice"),
            ("Reading ", "/Users/alice")
        );
        assert_eq!(split_safe_delta_prefix("Open C:"), ("Open ", "C:"));
        assert_eq!(split_safe_delta_prefix("Check ~"), ("Check ", "~"));
        assert_eq!(split_safe_delta_prefix("See file:"), ("See ", "file:"));

        // Once the delimiter arrives, the entire path token is flushed & sanitized cleanly!
        let mut buf = String::new();
        let mut emitted = String::new();
        for chunk in ["Reading /Us", "ers/alice", "/.ssh", "/id_rsa ", "done"] {
            buf.push_str(chunk);
            let (prefix, tail) = split_safe_delta_prefix(&buf);
            if !prefix.is_empty() {
                emitted.push_str(&pigcode_protocol::domain::sanitize_host_paths_for_mobile(
                    prefix,
                ));
            }
            buf = tail.to_owned();
        }
        if !buf.is_empty() {
            emitted.push_str(&pigcode_protocol::domain::sanitize_host_paths_for_mobile(
                &buf,
            ));
        }
        assert_eq!(emitted, "Reading [host path] done");
    }

    #[test]
    fn round4_split_safe_delta_prefix_and_send_delta_monotonic_revisions() {
        // Opening delimiters, `=`, and CJK adjacency must hold the full trailing token so
        // `prev_is_cjk_text` and `--flag=path` context stay intact when the next chunk lands.
        assert_eq!(
            split_safe_delta_prefix("run --config=C"),
            ("run ", "--config=C")
        );
        assert_eq!(
            split_safe_delta_prefix("call open(file"),
            ("call ", "open(file")
        );
        assert_eq!(split_safe_delta_prefix("位于C"), ("", "位于C"));

        let mut buf = String::new();
        let mut emitted = String::new();
        for chunk in ["--config=C", ":\\Users\\bob", "\\.env ", "ok"] {
            buf.push_str(chunk);
            let (prefix, tail) = split_safe_delta_prefix(&buf);
            if !prefix.is_empty() {
                emitted.push_str(&pigcode_protocol::domain::sanitize_host_paths_for_mobile(
                    prefix,
                ));
            }
            buf = tail.to_owned();
        }
        if !buf.is_empty() {
            emitted.push_str(&pigcode_protocol::domain::sanitize_host_paths_for_mobile(
                &buf,
            ));
        }
        assert_eq!(emitted, "--config=[host path] ok");

        // `ConnectionState::send_delta` must advance wire revisions strictly monotonically even
        // when a single incoming delta revision is split across prefix + held-tail notifications.
        let (tx, mut rx) = mpsc::channel(8);
        let mut conn = ConnectionState {
            peer: AuthenticatedPeer {
                connection_id: Uuid::new_v4(),
                device_id: pigcode_protocol::DeviceId("dev_r4".into()),
                device_name: "Test iPhone".into(),
                role: DeviceRole::Mobile,
                platform: pigcode_protocol::DevicePlatform::Ios,
                channel: pigcode_protocol::TransportChannel::Lan,
                protocol_version: PROTOCOL_VERSION,
                capabilities: Vec::new(),
            },
            sink: NotificationSink::Channel(tx),
            subscribed_threads: HashSet::new(),
            subscribed_kbs: HashSet::new(),
            pending_deltas: HashMap::new(),
            last_emitted_delta_rev: HashMap::new(),
        };
        let base_prefix = ThreadDeltaParams {
            thread_id: ThreadId("th_r4".into()),
            run_id: pigcode_protocol::RunId("run_r4".into()),
            kind: pigcode_protocol::DeltaKind::Text,
            delta: "Reading ".into(),
            tool_id: None,
            revision: 10,
        };
        let held_tail = ThreadDeltaParams {
            delta: "/Users/alice/.ssh/id_rsa".into(),
            revision: 10,
            ..base_prefix.clone()
        };
        let next_chunk = ThreadDeltaParams {
            delta: " done".into(),
            revision: 11,
            ..base_prefix.clone()
        };
        assert!(conn.send_delta(&base_prefix, true));
        assert!(conn.send_delta(&held_tail, true));
        assert!(conn.send_delta(&next_chunk, true));

        let n1: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        let n2: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        let n3: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        assert_eq!(n1.revision, 10);
        assert_eq!(n2.revision, 11);
        assert_eq!(n3.revision, 12);
        assert_eq!(n2.delta, "[host path]");
    }

    #[test]
    fn round5_delta_rev_pruning_preserves_active_and_usage_does_not_flush_held_tail() {
        // 1. Unified diff / comment prefixes `+`, `-`, `#` are held back as path prefixes.
        assert_eq!(split_safe_delta_prefix("diff +C"), ("diff ", "+C"));
        assert_eq!(split_safe_delta_prefix("diff -file"), ("diff ", "-file"));
        assert_eq!(split_safe_delta_prefix("note #/Us"), ("note ", "#/Us"));

        // 2. When `last_emitted_delta_rev` exceeds 512 entries, pruning preserves active
        //    pending/subscribed streams so wire revisions never reset backwards.
        let (tx, mut rx) = mpsc::channel(600);
        let active_tid = ThreadId("th_r5_active".into());
        let active_run = pigcode_protocol::RunId("run_r5_active".into());
        let mut conn = ConnectionState {
            peer: AuthenticatedPeer {
                connection_id: Uuid::new_v4(),
                device_id: pigcode_protocol::DeviceId("dev_r5".into()),
                device_name: "Test iPhone".into(),
                role: DeviceRole::Mobile,
                platform: pigcode_protocol::DevicePlatform::Ios,
                channel: pigcode_protocol::TransportChannel::Lan,
                protocol_version: PROTOCOL_VERSION,
                capabilities: Vec::new(),
            },
            sink: NotificationSink::Channel(tx),
            subscribed_threads: HashSet::from([active_tid.clone()]),
            subscribed_kbs: HashSet::new(),
            pending_deltas: HashMap::new(),
            last_emitted_delta_rev: HashMap::new(),
        };
        let active_prefix = ThreadDeltaParams {
            thread_id: active_tid.clone(),
            run_id: active_run.clone(),
            kind: pigcode_protocol::DeltaKind::Text,
            delta: "Reading ".into(),
            tool_id: None,
            revision: 10,
        };
        assert!(conn.send_delta(&active_prefix, true));
        // Emitting held tail with same incoming revision 10 advances wire revision to 11.
        let active_tail_1 = ThreadDeltaParams {
            delta: "part1 ".into(),
            revision: 10,
            ..active_prefix.clone()
        };
        assert!(conn.send_delta(&active_tail_1, true));
        // Insert 512 unrelated inactive thread/run keys to trigger bounded eviction.
        for idx in 0..512u64 {
            conn.last_emitted_delta_rev.insert(
                (
                    ThreadId(format!("th_inactive_{idx}")),
                    pigcode_protocol::RunId(format!("run_inactive_{idx}")),
                    pigcode_protocol::DeltaKind::Text,
                    None,
                ),
                1,
            );
        }
        // Trigger eviction by sending a delta for another stream, then emit another chunk on
        // the active stream with incoming revision 11 — wire revision MUST advance to 12 (never 11).
        let other = ThreadDeltaParams {
            thread_id: ThreadId("th_other".into()),
            run_id: pigcode_protocol::RunId("run_other".into()),
            kind: pigcode_protocol::DeltaKind::Text,
            delta: "hi".into(),
            tool_id: None,
            revision: 1,
        };
        assert!(conn.send_delta(&other, false));
        let active_next = ThreadDeltaParams {
            delta: "part2".into(),
            revision: 11,
            ..active_prefix
        };
        assert!(conn.send_delta(&active_next, true));
        let n1: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        let n2: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        let _n_other = rx.try_recv().unwrap();
        let n3: ThreadDeltaParams = serde_json::from_value(rx.try_recv().unwrap().params).unwrap();
        assert_eq!((n1.revision, n2.revision, n3.revision), (10, 11, 12));
    }

    #[tokio::test]
    async fn round6_thread_changed_running_preserves_held_tail_and_512_eviction_keeps_subscribed() {
        // 1. P2-4: `@`-prefixed partial path suffix is held back across streaming chunks.
        assert_eq!(split_safe_delta_prefix("curl @C"), ("curl ", "@C"));

        // 2. P2-1: Single giant run (>512 distinct tool_ids) stays bounded at <=512 WITHOUT
        //    wiping another subscribed thread's revision tracking wholesale.
        let (tx, _rx) = mpsc::channel(1024);
        let sub_a = ThreadId("th_r6_sub_a".into());
        let sub_b = ThreadId("th_r6_sub_b".into());
        let run_a = pigcode_protocol::RunId("run_r6_a".into());
        let run_b = pigcode_protocol::RunId("run_r6_b".into());
        let mut conn = ConnectionState {
            peer: AuthenticatedPeer {
                connection_id: Uuid::new_v4(),
                device_id: pigcode_protocol::DeviceId("dev_r6".into()),
                device_name: "Test iPhone".into(),
                role: DeviceRole::Mobile,
                platform: pigcode_protocol::DevicePlatform::Ios,
                channel: pigcode_protocol::TransportChannel::Lan,
                protocol_version: PROTOCOL_VERSION,
                capabilities: Vec::new(),
            },
            sink: NotificationSink::Channel(tx),
            subscribed_threads: HashSet::from([sub_a.clone(), sub_b.clone()]),
            subscribed_kbs: HashSet::new(),
            pending_deltas: HashMap::new(),
            last_emitted_delta_rev: HashMap::new(),
        };
        assert!(conn.send_delta(
            &ThreadDeltaParams {
                thread_id: sub_b.clone(),
                run_id: run_b.clone(),
                kind: pigcode_protocol::DeltaKind::Text,
                delta: "active b".into(),
                tool_id: None,
                revision: 5000,
            },
            false,
        ));
        for idx in 0..520u64 {
            assert!(conn.send_delta(
                &ThreadDeltaParams {
                    thread_id: sub_a.clone(),
                    run_id: run_a.clone(),
                    kind: pigcode_protocol::DeltaKind::Tool,
                    delta: "x".into(),
                    tool_id: Some(format!("tool_{idx}")),
                    revision: idx + 1,
                },
                false,
            ));
            assert!(
                conn.last_emitted_delta_rev.len() <= 512,
                "last_emitted_delta_rev must stay bounded at <= 512, got {}",
                conn.last_emitted_delta_rev.len()
            );
        }
        // `sub_b` had revision 5000 (much newer than low tool revisions), so single-entry eviction
        // keeps `sub_b`'s revision entry intact!
        assert_eq!(
            conn.last_emitted_delta_rev.get(&(
                sub_b.clone(),
                run_b.clone(),
                pigcode_protocol::DeltaKind::Text,
                None,
            )),
            Some(&5000),
            "other subscribed thread's active revision must not be wiped wholesale"
        );

        // 3. P1-2: `HostEvent::ThreadChanged` with `ThreadStatus::Running` must NOT flush a held
        //    partial-path delta tail on a Bot thread, whereas `ThreadStatus::Idle` MUST flush it.
        let temp = tempfile::tempdir().expect("tempdir");
        let storage = StorageHandle::open(temp.path().join("host.db")).expect("open storage");
        let bot_rec = storage
            .create_bot_with_home(crate::storage::NewBotWithHome {
                id: None,
                slug: "r6-delta-bot".into(),
                name: "R6 Delta Bot".into(),
                title: String::new(),
                description: String::new(),
                home_dir: temp.path().display().to_string(),
                default_agent_id: "mock".into(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: pigcode_protocol::BotPermissionLevel::Workspace,
                avatar: pigcode_protocol::BotAvatarConfig::default(),
                linked_project_ids: Vec::new(),
            })
            .await
            .expect("create bot");
        let bot_tid = bot_rec.home_thread_id.clone().expect("bot home thread");

        let (hub_tx, mut hub_rx) = mpsc::channel(64);
        let conn_id = Uuid::new_v4();
        let mut hub = SubscriptionHubState::new(
            storage.clone(),
            Duration::from_secs(60),
            MAX_COALESCED_DELTA_BYTES,
        );
        hub.connections.insert(
            conn_id,
            ConnectionState {
                peer: AuthenticatedPeer {
                    connection_id: conn_id,
                    device_id: pigcode_protocol::DeviceId("dev_r6_hub".into()),
                    device_name: "Test iPhone".into(),
                    role: DeviceRole::Mobile,
                    platform: pigcode_protocol::DevicePlatform::Ios,
                    channel: pigcode_protocol::TransportChannel::Lan,
                    protocol_version: PROTOCOL_VERSION,
                    capabilities: Vec::new(),
                },
                sink: NotificationSink::Channel(hub_tx),
                subscribed_threads: HashSet::from([bot_tid.clone()]),
                subscribed_kbs: HashSet::new(),
                pending_deltas: HashMap::new(),
                last_emitted_delta_rev: HashMap::new(),
            },
        );

        let run_id = pigcode_protocol::RunId("run_r6_split".into());
        hub.handle_host_event(HostEvent::ThreadDelta {
            thread_id: bot_tid.clone(),
            run_id: run_id.clone(),
            revision: 1,
            kind: pigcode_protocol::DeltaKind::Text,
            delta: "Reading /Us".into(),
            tool_id: None,
        })
        .await;
        // Send a mid-run `ThreadChanged(Running)` metadata update (e.g. `readSeq` change):
        let mut summary = storage
            .get_thread_summary(bot_tid.clone(), HostId("host_r6".into()))
            .await
            .expect("get summary")
            .expect("summary exists");
        summary.status = pigcode_protocol::ThreadStatus::Running;
        hub.handle_host_event(HostEvent::ThreadChanged {
            thread: summary.clone(),
        })
        .await;
        // Now chunk 2 completes the host path before any terminal status change!
        hub.handle_host_event(HostEvent::ThreadDelta {
            thread_id: bot_tid.clone(),
            run_id: run_id.clone(),
            revision: 2,
            kind: pigcode_protocol::DeltaKind::Text,
            delta: "ers/alice/.ssh/id_rsa done".into(),
            tool_id: None,
        })
        .await;
        // Now transition to `Idle`, which flushes the buffered delta cleanly.
        summary.status = pigcode_protocol::ThreadStatus::Idle;
        hub.handle_host_event(HostEvent::ThreadChanged { thread: summary })
            .await;

        let mut combined_deltas = String::new();
        while let Ok(notif) = hub_rx.try_recv() {
            if notif.method == notifications::THREAD_DELTA {
                let p: ThreadDeltaParams = serde_json::from_value(notif.params).unwrap();
                combined_deltas.push_str(&p.delta);
            }
        }
        assert!(
            !combined_deltas.contains("/Users/alice") && !combined_deltas.contains("/Us"),
            "mid-run ThreadChanged(Running) must not leak split host path: `{combined_deltas}`"
        );
        assert!(
            combined_deltas.contains("Reading [host path] done"),
            "expected complete redaction after reassembly, got `{combined_deltas}`"
        );
    }

    #[test]
    fn round7_send_delta_512_eviction_checks_exact_pending_stream_key() {
        let (tx, _rx) = mpsc::channel(1024);
        let sub_a = ThreadId("th_r7_a".into());
        let sub_b = ThreadId("th_r7_b".into());
        let run_a = pigcode_protocol::RunId("run_a".into());
        let run_b = pigcode_protocol::RunId("run_b".into());
        let mut conn = ConnectionState {
            peer: AuthenticatedPeer {
                connection_id: Uuid::new_v4(),
                device_id: pigcode_protocol::DeviceId("dev_r7".into()),
                device_name: "Test iPhone".into(),
                role: DeviceRole::Mobile,
                platform: pigcode_protocol::DevicePlatform::Ios,
                channel: pigcode_protocol::TransportChannel::Lan,
                protocol_version: PROTOCOL_VERSION,
                capabilities: Vec::new(),
            },
            sink: NotificationSink::Channel(tx),
            subscribed_threads: HashSet::from([sub_a.clone(), sub_b.clone()]),
            subscribed_kbs: HashSet::new(),
            pending_deltas: HashMap::new(),
            last_emitted_delta_rev: HashMap::new(),
        };

        // `sub_b` has an active Text stream at wire rev 11 (not currently in `pending_deltas`).
        let key_b = (
            sub_b.clone(),
            run_b.clone(),
            pigcode_protocol::DeltaKind::Text,
            None,
        );
        conn.last_emitted_delta_rev.insert(key_b.clone(), 11);

        // `sub_a` produces 511 completed Tool deltas (filling capacity to 512) AND currently has
        // a buffered Text delta in `pending_deltas[sub_a]`.
        for idx in 1..=511u64 {
            conn.last_emitted_delta_rev.insert(
                (
                    sub_a.clone(),
                    run_a.clone(),
                    pigcode_protocol::DeltaKind::Tool,
                    Some(format!("tool_{idx}")),
                ),
                idx,
            );
        }
        conn.pending_deltas.insert(
            sub_a.clone(),
            PendingDelta {
                params: ThreadDeltaParams {
                    thread_id: sub_a.clone(),
                    run_id: run_a.clone(),
                    revision: 512,
                    kind: pigcode_protocol::DeltaKind::Text,
                    delta: "/Us".into(),
                    tool_id: None,
                },
                sanitize_paths: true,
                flush_at: Instant::now(),
                held_cycles: 0,
            },
        );

        // Flushing `sub_a`'s Text prefix while `pending_deltas[sub_a]` exists MUST evict `sub_a`'s
        // oldest Tool entry (`tool_1`) instead of evicting `sub_b`'s Text revision tracker!
        assert!(conn.send_delta(
            &ThreadDeltaParams {
                thread_id: sub_a.clone(),
                run_id: run_a.clone(),
                revision: 512,
                kind: pigcode_protocol::DeltaKind::Text,
                delta: "prefix ".into(),
                tool_id: None,
            },
            true,
        ));
        assert!(conn.last_emitted_delta_rev.len() <= 512);
        assert_eq!(
            conn.last_emitted_delta_rev.get(&key_b).copied(),
            Some(11),
            "sub_b active Text revision tracker must survive when sub_a has pending Text + 511 old Tool entries"
        );
        assert!(
            !conn.last_emitted_delta_rev.contains_key(&(
                sub_a,
                run_a,
                pigcode_protocol::DeltaKind::Tool,
                Some("tool_1".into()),
            )),
            "sub_a oldest finished Tool entry should be evicted first"
        );
    }

    #[test]
    fn round8_streaming_delta_holds_ide_local_fs_uri_prefixes() {
        // R8-P1-8: IDE local-filesystem URI schemes split across streaming chunks must be held
        // back until complete so `sanitize_host_paths_for_mobile` redacts them cleanly.
        for (chunk1, chunk2) in [
            ("Open vs", "code://file/Users/alice/secret.rs"),
            ("Open cu", "rsor://file/Users/alice/secret.rs"),
            ("Open wind", "surf://file/Users/alice/secret.rs"),
            ("Open vscode-in", "siders://file/Users/alice/secret.rs"),
        ] {
            let (safe1, held1) = split_safe_delta_prefix(chunk1);
            assert!(
                !held1.is_empty(),
                "expected `{chunk1}` to hold IDE URI scheme prefix; got safe={safe1:?}, held={held1:?}"
            );
            let combined = format!("{held1}{chunk2}");
            let (safe2, held2) = split_safe_delta_prefix(&combined);
            let final_text = format!(
                "{}{}{}",
                pigcode_protocol::sanitize_host_paths_for_mobile(safe1),
                pigcode_protocol::sanitize_host_paths_for_mobile(safe2),
                pigcode_protocol::sanitize_host_paths_for_mobile(held2),
            );
            assert!(
                !final_text.contains("alice") && !final_text.contains("secret.rs"),
                "IDE URI split ({chunk1:?} + {chunk2:?}) leaked host path: {final_text:?}"
            );
            assert_eq!(final_text, "Open [host path]");
        }
    }

    #[test]
    fn round9_streaming_delta_holds_vscode_hyphen_compound_and_caret_splits() {
        // R9-P1-9: Splits right after `-`, prefixed by `+` diff marker, inside compound `git+file://`,
        // and caret-delimited Windows drive letters must all hold back and redact cleanly.
        for (chunk1, chunk2, forbidden) in [
            (
                "Open vscode-",
                "insiders://file/Users/alice/secret.rs ",
                "alice",
            ),
            (
                "+vscode-in",
                "siders://file/Users/alice/secret.rs ",
                "alice",
            ),
            ("Open git+fi", "le://localhost/Users/alice/repo ", "alice"),
            ("echo foo^D", ":\\Users\\bob\\.env ", "bob"),
        ] {
            let (safe1, held1) = split_safe_delta_prefix(chunk1);
            assert!(
                !held1.is_empty(),
                "R9-P1-9: `{chunk1}` must hold prefix; got safe={safe1:?}, held={held1:?}"
            );
            let combined = format!("{held1}{chunk2}");
            let (safe2, held2) = split_safe_delta_prefix(&combined);
            let final_text = format!(
                "{}{}{}",
                pigcode_protocol::sanitize_host_paths_for_mobile(safe1),
                pigcode_protocol::sanitize_host_paths_for_mobile(safe2),
                pigcode_protocol::sanitize_host_paths_for_mobile(held2),
            );
            assert!(
                !final_text.contains(forbidden) && final_text.contains("[host path]"),
                "R9-P1-9: split ({chunk1:?} + {chunk2:?}) leaked `{forbidden}` -> `{final_text:?}`"
            );
        }
    }
}
