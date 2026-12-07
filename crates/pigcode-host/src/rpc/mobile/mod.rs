//! Mobile restricted-role JSON-RPC 2.0 dispatcher (`DeviceRole::Mobile`).
//!
//! Enforces strict role isolation via [`pigcode_protocol::methods::authorize_method`]:
//! - All 21 Desktop-only management methods are unconditionally rejected with [`ErrorCode::Forbidden`].
//! - Unrecognized methods return [`ErrorCode::MethodNotFound`].
//! - All 16 shared mobile methods are served exclusively over standard JSON-RPC 2.0 envelopes.
//! - Host filesystem paths are strictly redacted (`ProjectSummary::for_role(DeviceRole::Mobile)`).
//! - Real-time [`HostEvent`] notifications are projected per connection with ~50ms fixed-window
//!   `thread.delta` coalescing that flushes immediately before any non-delta event or unsubscribe
//!   to preserve strict causal ordering.

mod attachments;
mod push;
mod requests;
mod runs;
mod sidebar;
mod terminal;
mod thread;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use pigcode_protocol::domain::{AttachmentId, DeviceRole, HostEvent, HostId, ThreadId};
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
use crate::capabilities::{McpManager, SkillsManager};
use crate::config::DEFAULT_RUNTIME;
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
    pub agent_id: String,
    pub display_name: Option<String>,
    pub default_model_id: Option<String>,
    pub accent_color: Option<String>,
    pub preset_id: Option<String>,
    pub launch_config: AgentLaunchConfig,
}

impl AgentInstanceConfig {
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
            agent_id: agent_id.into(),
            display_name: None,
            default_model_id: None,
            accent_color: None,
            preset_id: None,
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
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct InstanceCatalog {
    pub(crate) instances: Vec<AgentInstanceConfig>,
    pub(crate) default_instance_id: Option<String>,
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
    PublishEvent {
        event: HostEvent,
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
    cmd_rx: mpsc::Receiver<HubCommand>,
    sched_events_rx: broadcast::Receiver<HostEvent>,
    shutdown_rx: watch::Receiver<bool>,
    delta_throttle_window: Duration,
    max_coalesced_delta_bytes: usize,
}

pub(crate) struct DispatcherInner {
    pub(crate) storage: StorageHandle,
    pub(crate) scheduler: RunScheduler,
    pub(crate) device_store: Arc<DeviceStore>,
    pub(crate) runtime_name: String,
    pub(crate) catalog: RwLock<InstanceCatalog>,
    pub(crate) mcp_manager: RwLock<Option<McpManager>>,
    pub(crate) skills_manager: RwLock<Option<SkillsManager>>,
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

        let pending_init = PendingHubInit {
            cmd_rx,
            sched_events_rx,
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
            catalog: RwLock::new(InstanceCatalog {
                instances: config.instances,
                default_instance_id: config.default_instance_id,
            }),
            mcp_manager: RwLock::new(initial_mcp_manager),
            skills_manager: RwLock::new(initial_skills_manager),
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
        if let Err(err) = self
            .inner
            .hub_tx
            .try_send(HubCommand::PublishEvent { event })
        {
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
        let pending_requests = match self.inner.storage.count_pending_requests().await {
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
            shared::THREAD_DRAFT_OPTIONS => sidebar::handle_thread_draft_options(self, id).await,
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
            _ => rpc_err(
                id,
                ErrorCode::MethodNotFound,
                format!("unknown RPC method `{method}`"),
            ),
        }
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
            Err(err) => rpc_err(id, ErrorCode::InternalError, err.to_string()),
        }
    }

    async fn handle_skill_list(&self, id: String, params: Option<Value>) -> RpcMessage {
        let parsed: SkillListParams = match parse_optional_params(&id, params) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let project_root = if let Some(pid) = parsed.project_id.clone() {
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
            Err(err) => rpc_err(id, ErrorCode::InternalError, err.to_string()),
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
    flush_at: Instant,
}

struct ConnectionState {
    peer: AuthenticatedPeer,
    sink: NotificationSink,
    subscribed_threads: HashSet<ThreadId>,
    pending_deltas: HashMap<ThreadId, PendingDelta>,
}

struct SubscriptionHubState {
    connections: HashMap<Uuid, ConnectionState>,
    delta_throttle_window: Duration,
    max_coalesced_delta_bytes: usize,
}

impl SubscriptionHubState {
    fn new(delta_throttle_window: Duration, max_coalesced_delta_bytes: usize) -> Self {
        Self {
            connections: HashMap::new(),
            delta_throttle_window,
            max_coalesced_delta_bytes,
        }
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
                pending_deltas: HashMap::new(),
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
            closed = !send_delta_notification(&conn.sink, &pending.params, &conn.peer);
        }
        let was_subscribed = conn.subscribed_threads.remove(thread_id);
        if closed {
            let _removed = self.connections.remove(&connection_id);
        }
        was_subscribed
    }

    fn flush_expired(&mut self, now: Instant) {
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            let mut due_threads: Vec<(Instant, ThreadId)> = conn
                .pending_deltas
                .iter()
                .filter(|(_, pending)| pending.flush_at <= now)
                .map(|(tid, pending)| (pending.flush_at, tid.clone()))
                .collect();
            due_threads.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            for (_, tid) in due_threads {
                if let Some(pending) = conn.pending_deltas.remove(&tid)
                    && !send_delta_notification(&conn.sink, &pending.params, &conn.peer)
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
                    && !send_delta_notification(&conn.sink, &pending.params, &conn.peer)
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

    fn handle_host_event(&mut self, event: HostEvent) {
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
            HostEvent::ThreadChanged { thread } => {
                let flush_thread = thread.id.clone();
                let payload = ThreadChangedParams { thread };
                if let Some(notif) = encode_notification(notifications::THREAD_CHANGED, &payload) {
                    self.broadcast_to_all(&notif, Some(&flush_thread));
                }
            }
            HostEvent::ThreadEvent { event } => {
                let thread_id = event.thread_id.clone();
                let payload = ThreadEventParams { event };
                if let Some(notif) = encode_notification(notifications::THREAD_EVENT, &payload) {
                    self.send_to_thread_subscribers(&thread_id, &notif);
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
                let params = ThreadDeltaParams {
                    thread_id,
                    run_id,
                    revision,
                    kind,
                    delta,
                    tool_id,
                };
                self.handle_thread_delta(params);
            }
            HostEvent::ThreadContextUsageUpdated { thread_id, usage } => {
                let payload = ThreadContextUsageParams {
                    thread_id: thread_id.clone(),
                    usage,
                };
                if let Some(notif) =
                    encode_notification(notifications::THREAD_CONTEXT_USAGE, &payload)
                {
                    self.send_to_thread_subscribers(&thread_id, &notif);
                }
            }
            HostEvent::ThreadRewound {
                thread_id,
                before_seq,
                latest_seq,
            } => {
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
                requests::redact_private_request_view_for_mobile(&mut request);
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
        }
    }

    fn handle_thread_delta(&mut self, incoming: ThreadDeltaParams) {
        let now = Instant::now();
        let window = self.delta_throttle_window;
        let max_bytes = self.max_coalesced_delta_bytes;
        let mut closed_connections = Vec::new();

        for (&conn_id, conn) in &mut self.connections {
            if !conn.subscribed_threads.contains(&incoming.thread_id) {
                continue;
            }

            if window.is_zero() {
                if let Some(pending) = conn.pending_deltas.remove(&incoming.thread_id)
                    && !send_delta_notification(&conn.sink, &pending.params, &conn.peer)
                {
                    closed_connections.push(conn_id);
                    continue;
                }
                if !send_delta_notification(&conn.sink, &incoming, &conn.peer) {
                    closed_connections.push(conn_id);
                }
                continue;
            }

            let mut flush_existing = false;
            let mut merged = false;

            if let Some(existing) = conn.pending_deltas.get_mut(&incoming.thread_id) {
                let same_stream = existing.params.run_id == incoming.run_id
                    && existing.params.kind == incoming.kind
                    && existing.params.tool_id == incoming.tool_id;
                let window_expired = now >= existing.flush_at;
                let within_size_cap = existing
                    .params
                    .delta
                    .len()
                    .saturating_add(incoming.delta.len())
                    <= max_bytes;

                if same_stream && !window_expired && within_size_cap {
                    existing.params.delta.push_str(&incoming.delta);
                    existing.params.revision = incoming.revision;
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
                && !send_delta_notification(&conn.sink, &existing.params, &conn.peer)
            {
                closed_connections.push(conn_id);
                continue;
            }

            if incoming.delta.len() >= max_bytes {
                if !send_delta_notification(&conn.sink, &incoming, &conn.peer) {
                    closed_connections.push(conn_id);
                }
            } else {
                conn.pending_deltas.insert(
                    incoming.thread_id.clone(),
                    PendingDelta {
                        params: incoming.clone(),
                        flush_at: now + window,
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
                && !send_delta_notification(&conn.sink, &pending.params, &conn.peer)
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
        let mut closed_connections = Vec::new();
        for (&conn_id, conn) in &mut self.connections {
            if !conn.subscribed_threads.contains(thread_id) {
                continue;
            }
            if let Some(pending) = conn.pending_deltas.remove(thread_id)
                && !send_delta_notification(&conn.sink, &pending.params, &conn.peer)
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
        mut cmd_rx,
        mut sched_events_rx,
        mut shutdown_rx,
        delta_throttle_window,
        max_coalesced_delta_bytes,
    } = init;

    let mut state = SubscriptionHubState::new(delta_throttle_window, max_coalesced_delta_bytes);
    let mut scheduler_bus_open = true;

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
                    Ok(event) => state.handle_host_event(event),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        warn!(skipped, "mobile RPC subscription hub lagged behind scheduler HostEvent bus");
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        scheduler_bus_open = false;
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
                            drain_ready_scheduler_events(&mut sched_events_rx, &mut state, &mut scheduler_bus_open);
                        }
                        let unsubscribed = state.unsubscribe(connection_id, &thread_id);
                        if ack.send(unsubscribed).is_err() {
                            debug!("unsubscribe caller dropped ack receiver");
                        }
                    }
                    HubCommand::PublishEvent { event } => {
                        state.handle_host_event(event);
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
                            drain_ready_scheduler_events(&mut sched_events_rx, &mut state, &mut scheduler_bus_open);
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

fn drain_ready_scheduler_events(
    sched_events_rx: &mut broadcast::Receiver<HostEvent>,
    state: &mut SubscriptionHubState,
    scheduler_bus_open: &mut bool,
) {
    for _ in 0..MAX_INLINE_SCHEDULER_DRAIN {
        match sched_events_rx.try_recv() {
            Ok(event) => state.handle_host_event(event),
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

fn send_delta_notification(
    sink: &NotificationSink,
    params: &ThreadDeltaParams,
    peer: &AuthenticatedPeer,
) -> bool {
    let Some(notif) = encode_notification(notifications::THREAD_DELTA, params) else {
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
            format!("{entity} conflict: {message}"),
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
        StorageError::InvalidInput(msg) | StorageError::InvalidCursor(msg) => {
            rpc_err(id, ErrorCode::InvalidParams, msg)
        }
        StorageError::Forbidden(msg) => rpc_err(id, ErrorCode::Forbidden, msg),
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
        SchedulerError::InvalidRequest(msg) => rpc_err(id, ErrorCode::InvalidParams, msg),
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
