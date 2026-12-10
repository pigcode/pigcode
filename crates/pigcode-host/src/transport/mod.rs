//! Host transport subsystem: Relay v1 connector, LAN WebSocket listener, `snow`-backed Noise IK
//! sessions (via `pigcode_protocol::noise`), five-stage pairing, and sealed device/credential store.

pub mod devices;
pub mod lan_server;
pub mod pairing;
pub mod relay_client;
pub mod session;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use pigcode_protocol::domain::{DeviceId, HostId};
use pigcode_protocol::methods::{
    DevicesListResult, DevicesRevokeParams, DevicesRevokeResult, HostSetNameParams,
    HostSetNameResult, PairingCancelParams, PairingCancelResult, PairingConfirmParams,
    PairingConfirmResult, PairingStartParams, PairingStartResult, PairingViewResult,
    RelayAcknowledgeParams, RelayAcknowledgeResult, RelayClearResult, RelayTestAndSaveParams,
    RelayTestAndSaveResult, RelayViewResult,
};
use pigcode_protocol::noise::StaticPublicKey;
use pigcode_protocol::pairing::HANDSHAKE_STEP_TIMEOUT_SECS;
use pigcode_protocol::relay::{
    RelayApnsEnvironment, RelayHostLifecycleState, RelayProbeStatus, RelayPushStatus,
};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, watch};

use crate::config::DEFAULT_RUNTIME;
use crate::crypto::MasterKey;
use crate::settings::SettingsStore;

pub use devices::{
    ActiveConnectionRegistration, AuthenticatedPeer, BoxFuture, DeviceStore, DeviceStoreError,
    NoopReadySessionHandler, PEER_OUTBOUND_QUEUE_CAPACITY, PeerMessageSender, ReadySessionHandler,
    RelayCredentials, SessionSendError, StoredApnsRegistration, StoredDeviceRecord,
    validate_apns_bundle_id, validate_apns_device_token,
};
pub use lan_server::{
    DEFAULT_MAX_LAN_CONNECTIONS, LAN_WS_PATH, LanServer, LanServerConfig, LanServerError,
    MAX_ADVERTISED_LAN_ADDRESSES, TCP_KEEPALIVE_INTERVAL, configure_tcp_socket,
    enumerate_lan_addresses, select_lan_addresses,
};
pub use pairing::{
    IncomingPairingRequest, MAX_DEVICE_NAME_CHARS, PairingAttemptLease, PairingDecision,
    PairingManager, PairingManagerError,
};
pub use relay_client::{
    ApnsPushEvent, ApnsPushNotification, ApnsPushRequest, ApnsPushTarget,
    DEFAULT_RELAY_BACKOFF_INITIAL, DEFAULT_RELAY_BACKOFF_MAX, DEFAULT_RELAY_CONNECT_TIMEOUT,
    DEFAULT_RELAY_OUTBOUND_CAPACITY, RelayClient, RelayClientConfig, RelayClientError,
    RelayConnectOptions, RelayConnectionState, RelayProbeOutcome, RelayRegistrationInfo,
    compute_backoff_delay, ensure_rustls_ring_provider, probe_relay,
};
pub use session::{
    BinarySessionLink, LanAddressesProvider, SessionContext, SessionError, SessionWireOut,
    run_responder_session,
};

/// Errors produced by [`TransportService`].
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("device store error: {0}")]
    DeviceStore(#[from] DeviceStoreError),
    #[error("pairing error: {0}")]
    Pairing(#[from] PairingManagerError),
    #[error("LAN server error: {0}")]
    LanServer(#[from] LanServerError),
    #[error("relay client error: {0}")]
    RelayClient(#[from] RelayClientError),
    #[error("relay probe failed with status {0:?}")]
    RelayProbeRejected(RelayProbeStatus),
}

/// Optional Relay timing overrides (primarily useful for deterministic integration tests).
#[derive(Debug, Clone, Default)]
pub struct RelayTimingConfig {
    pub heartbeat_interval_override: Option<Duration>,
    pub heartbeat_timeout_override: Option<Duration>,
    pub backoff_initial: Option<Duration>,
    pub backoff_max: Option<Duration>,
}

/// Top-level configuration for [`TransportService`].
#[derive(Debug, Clone)]
pub struct TransportConfig {
    pub default_host_name: String,
    pub runtime_name: String,
    /// LAN listener configuration (`None` disables LAN listening, equivalent to `--lan-port off`).
    pub lan: Option<LanServerConfig>,
    pub relay_connect_options: RelayConnectOptions,
    pub relay_timing: RelayTimingConfig,
    pub handshake_step_timeout: Duration,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            default_host_name: "Local Host".to_owned(),
            runtime_name: DEFAULT_RUNTIME.to_owned(),
            lan: Some(LanServerConfig::default()),
            relay_connect_options: RelayConnectOptions::default(),
            relay_timing: RelayTimingConfig::default(),
            handshake_step_timeout: Duration::from_secs(HANDSHAKE_STEP_TIMEOUT_SECS),
        }
    }
}

struct LanAddressSlot {
    port: u16,
    override_list: Option<Vec<String>>,
}

/// Coordinated Host transport service integrating `DeviceStore`, `PairingManager`, `LanServer`,
/// and `RelayClient` for Wave 4a (`rpc/mobile`, `rpc/desktop`, `admin_socket`) and Wave 4b (`HostRuntime`).
pub struct TransportService {
    device_store: Arc<DeviceStore>,
    pairing_manager: Arc<PairingManager>,
    session_ctx: SessionContext,
    lan_slot: Arc<RwLock<Option<LanAddressSlot>>>,
    lan_local_addr: Option<SocketAddr>,
    lan_server: AsyncMutex<Option<LanServer>>,
    relay_client: AsyncMutex<Option<RelayClient>>,
    relay_generation: Arc<AtomicU64>,
    relay_state_snapshot: Arc<RwLock<RelayConnectionState>>,
    relay_connect_options: RelayConnectOptions,
    relay_timing: RelayTimingConfig,
    shutdown_tx: watch::Sender<bool>,
}

impl TransportService {
    /// Initializes persistent Host identity/devices, binds the optional LAN WebSocket listener,
    /// and connects to the configured Relay v1 server if present in `settings.json`.
    pub async fn start(
        config: TransportConfig,
        settings_store: SettingsStore,
        master_key: MasterKey,
        handler: Arc<dyn ReadySessionHandler>,
    ) -> Result<Self, TransportError> {
        ensure_rustls_ring_provider();

        let device_store = Arc::new(DeviceStore::load_or_init(
            settings_store,
            master_key,
            config.default_host_name,
        )?);
        let pairing_manager = Arc::new(PairingManager::new(
            Arc::clone(&device_store),
            config.relay_connect_options.allow_insecure_loopback,
        ));

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let lan_slot: Arc<RwLock<Option<LanAddressSlot>>> = Arc::new(RwLock::new(None));
        let lan_slot_reader = Arc::clone(&lan_slot);
        let lan_addresses_provider: LanAddressesProvider = Arc::new(move || {
            let guard = lan_slot_reader
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match guard.as_ref() {
                Some(slot) => slot
                    .override_list
                    .clone()
                    .unwrap_or_else(|| enumerate_lan_addresses(slot.port)),
                None => Vec::new(),
            }
        });

        let mut session_ctx = SessionContext::new(
            Arc::clone(&device_store),
            Arc::clone(&pairing_manager),
            handler,
            lan_addresses_provider,
            config.runtime_name,
            shutdown_rx,
        );
        session_ctx.handshake_step_timeout = config.handshake_step_timeout;

        let (lan_server, lan_local_addr) = match config.lan {
            Some(lan_cfg) => {
                let override_list = lan_cfg.advertised_addresses_override.clone();
                let server = LanServer::bind(lan_cfg, session_ctx.clone()).await?;
                let local_addr = server.local_addr();
                {
                    let mut guard = lan_slot
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    *guard = Some(LanAddressSlot {
                        port: local_addr.port(),
                        override_list,
                    });
                }
                (Some(server), Some(local_addr))
            }
            None => (None, None),
        };

        let relay_state_snapshot = Arc::new(RwLock::new(RelayConnectionState::Disconnected));
        let relay_generation = Arc::new(AtomicU64::new(0));
        let service = Self {
            device_store,
            pairing_manager,
            session_ctx,
            lan_slot,
            lan_local_addr,
            lan_server: AsyncMutex::new(lan_server),
            relay_client: AsyncMutex::new(None),
            relay_generation,
            relay_state_snapshot,
            relay_connect_options: config.relay_connect_options,
            relay_timing: config.relay_timing,
            shutdown_tx,
        };

        if let Some(creds) = service.device_store.relay_credentials() {
            service.spawn_relay_for_credentials(creds).await?;
        }

        Ok(service)
    }

    /// Returns a shared reference to the underlying [`DeviceStore`].
    #[must_use]
    pub fn device_store(&self) -> &Arc<DeviceStore> {
        &self.device_store
    }

    /// Returns a shared reference to the underlying [`PairingManager`].
    #[must_use]
    pub fn pairing_manager(&self) -> &Arc<PairingManager> {
        &self.pairing_manager
    }

    /// Returns the Host's canonical 64-char hex [`HostId`].
    #[must_use]
    pub fn host_id(&self) -> HostId {
        self.device_store.host_id()
    }

    /// Returns the Host's X25519 static public key.
    #[must_use]
    pub fn host_public_key(&self) -> StaticPublicKey {
        self.device_store.host_public_key()
    }

    /// Returns the Host's current display name.
    #[must_use]
    pub fn host_name(&self) -> String {
        self.device_store.host_name()
    }

    /// Returns the bound LAN socket address if the LAN listener is enabled.
    #[must_use]
    pub const fn lan_local_addr(&self) -> Option<SocketAddr> {
        self.lan_local_addr
    }

    /// Returns the currently advertised LAN WebSocket URLs (`ws://<ip>:<port>/ws`).
    #[must_use]
    pub fn lan_addresses(&self) -> Vec<String> {
        (self.session_ctx.lan_addresses)()
    }

    /// Returns the latest observed [`RelayConnectionState`].
    #[must_use]
    pub fn relay_state(&self) -> RelayConnectionState {
        self.relay_state_snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Subscribes to live [`PairingViewResult`] updates.
    #[must_use]
    pub fn subscribe_pairing(&self) -> watch::Receiver<PairingViewResult> {
        self.pairing_manager.subscribe()
    }

    /// Subscribes to live [`RelayConnectionState`] updates when a Relay client is active.
    pub async fn subscribe_relay_state(&self) -> Option<watch::Receiver<RelayConnectionState>> {
        self.relay_client
            .lock()
            .await
            .as_ref()
            .map(RelayClient::subscribe_state)
    }

    /// Updates the persisted Host display name (`host.setName`).
    pub fn set_host_name(
        &self,
        params: HostSetNameParams,
    ) -> Result<HostSetNameResult, TransportError> {
        let host_name = self.device_store.set_host_name(&params.host_name)?;
        Ok(HostSetNameResult { host_name })
    }

    /// Returns sanitized Relay configuration and connection status (`relay.view`).
    #[must_use]
    pub fn relay_view(&self) -> RelayViewResult {
        let connected = matches!(self.relay_state(), RelayConnectionState::Connected(_));
        self.device_store.relay_view(connected)
    }

    /// Probes the candidate Relay endpoint via `relay.probe`, persists sealed credentials on
    /// success, and (re)starts the live [`RelayClient`] (`relay.testAndSave`).
    pub async fn relay_test_and_save(
        &self,
        params: RelayTestAndSaveParams,
    ) -> Result<RelayTestAndSaveResult, TransportError> {
        let probe = probe_relay(
            &params.relay_url,
            &params.relay_token,
            &self.relay_connect_options,
        )
        .await?;
        if probe.status != RelayProbeStatus::Ok {
            return Err(TransportError::RelayProbeRejected(probe.status));
        }

        let creds = self.device_store.save_relay_credentials(
            &probe.normalized_url,
            &params.relay_token,
            self.relay_connect_options.allow_insecure_loopback,
        )?;
        self.spawn_relay_for_credentials(creds.clone()).await?;

        Ok(RelayTestAndSaveResult {
            saved: true,
            relay_url: creds.url,
            relay_revision: creds.relay_revision,
        })
    }

    /// Disconnects any active Relay connector and clears persisted Relay settings (`relay.clear`).
    pub async fn relay_clear(&self) -> Result<RelayClearResult, TransportError> {
        let mut guard = self.relay_client.lock().await;
        let _gen = self.relay_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(existing) = guard.take() {
            existing.shutdown(None).await;
        }
        self.set_relay_state_snapshot(RelayConnectionState::Disconnected);
        drop(guard);
        let cleared = self.device_store.clear_relay_credentials()?;
        Ok(RelayClearResult { cleared })
    }

    /// Returns the current pairing invitation view (`pairing.view`).
    #[must_use]
    pub fn pairing_view(&self) -> PairingViewResult {
        self.pairing_manager.view()
    }

    /// Starts a Mobile or Desktop pairing session (`pairing.start`).
    pub fn pairing_start(
        &self,
        params: PairingStartParams,
    ) -> Result<PairingStartResult, TransportError> {
        let lan_addresses = self.lan_addresses();
        Ok(self.pairing_manager.start_pairing(params, lan_addresses)?)
    }

    /// Confirms an active pairing attempt using the operator-verified 6-digit code (`pairing.confirm`).
    pub fn pairing_confirm(
        &self,
        params: PairingConfirmParams,
    ) -> Result<PairingConfirmResult, TransportError> {
        Ok(self.pairing_manager.confirm_pairing(params)?)
    }

    /// Cancels the active pairing session (`pairing.cancel`).
    pub fn pairing_cancel(
        &self,
        params: PairingCancelParams,
    ) -> Result<PairingCancelResult, TransportError> {
        Ok(self.pairing_manager.cancel_pairing(params)?)
    }

    /// Lists all paired devices with live `online` flags (`devices.list`).
    #[must_use]
    pub fn devices_list(&self) -> DevicesListResult {
        DevicesListResult {
            devices: self.device_store.list_devices(),
        }
    }

    /// Revokes a paired device and disconnects all its active sessions (`devices.revoke`).
    pub fn devices_revoke(
        &self,
        params: DevicesRevokeParams,
    ) -> Result<DevicesRevokeResult, TransportError> {
        let revoked = self.device_store.revoke_device(&params.device_id)?;
        Ok(DevicesRevokeResult { revoked })
    }

    /// Records a peer's `relay.acknowledge` receipt for its persisted `relay_revision`.
    pub fn relay_acknowledge(
        &self,
        device_id: &DeviceId,
        params: RelayAcknowledgeParams,
    ) -> Result<RelayAcknowledgeResult, TransportError> {
        Ok(self
            .device_store
            .acknowledge_relay_revision(device_id, &params.relay_revision)?)
    }

    /// Emits `relay.hostState` on the active Relay connection if connected.
    pub async fn send_relay_host_state(
        &self,
        state: RelayHostLifecycleState,
    ) -> Result<(), TransportError> {
        let guard = self.relay_client.lock().await;
        if let Some(client) = guard.as_ref() {
            client.send_host_state(state).await?;
        }
        Ok(())
    }

    /// Returns the Relay-negotiated APNs capability `(enabled, environments)` for the active
    /// Relay connection (returns `(false, [])` when disconnected or when Relay has APNs disabled).
    #[must_use]
    pub fn negotiated_apns_info(&self) -> (bool, Vec<RelayApnsEnvironment>) {
        match self.relay_state() {
            RelayConnectionState::Connected(info) => {
                if let Some(apns) = info.extensions.and_then(|ext| ext.apns)
                    && apns.enabled
                {
                    (true, apns.environments.unwrap_or_default())
                } else {
                    (false, Vec::new())
                }
            }
            _ => (false, Vec::new()),
        }
    }

    /// Dispatches an APNs `relay.push` frame over the active Relay connection.
    pub async fn send_apns_push(&self, request: ApnsPushRequest) -> Result<(), TransportError> {
        let guard = self.relay_client.lock().await;
        if let Some(client) = guard.as_ref() {
            client.send_push(request).await?;
        }
        Ok(())
    }

    pub(crate) async fn send_apns_push_confirmed(
        &self,
        request: ApnsPushRequest,
    ) -> Result<RelayPushStatus, TransportError> {
        let receipt = {
            let guard = self.relay_client.lock().await;
            let client = guard
                .as_ref()
                .filter(|client| client.is_connected())
                .ok_or(RelayClientError::Closed)?;
            client.send_push_with_receipt(request).await?
        };
        Ok(tokio::time::timeout(Duration::from_secs(5), receipt)
            .await
            .map_err(|_| RelayClientError::Timeout)?
            .map_err(|_| RelayClientError::Closed)?)
    }

    /// Gracefully shuts down Relay (delivering optional `relay.hostState`), LAN server,
    /// pending pairing sessions, and active peer connections.
    pub async fn shutdown(&self, departure_state: Option<RelayHostLifecycleState>) {
        // Stop Relay first so `relay.hostState` flushes before `shutdown_tx` aborts background tasks.
        {
            let mut guard = self.relay_client.lock().await;
            let _gen = self.relay_generation.fetch_add(1, Ordering::SeqCst);
            if let Some(client) = guard.take() {
                client.shutdown(departure_state).await;
            }
            self.set_relay_state_snapshot(RelayConnectionState::Stopped);
        }

        let _prev = self.shutdown_tx.send_replace(true);
        let _cancel = self
            .pairing_manager
            .cancel_pairing(PairingCancelParams::default());
        self.device_store.disconnect_all();

        if let Some(server) = self.lan_server.lock().await.take() {
            server.shutdown().await;
        }
        {
            let mut guard = self
                .lan_slot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = None;
        }
    }

    async fn spawn_relay_for_credentials(
        &self,
        creds: RelayCredentials,
    ) -> Result<(), TransportError> {
        let mut cfg = RelayClientConfig::new(creds.url, creds.token, self.device_store.host_id());
        cfg.connect_options = self.relay_connect_options.clone();
        cfg.heartbeat_interval_override = self.relay_timing.heartbeat_interval_override;
        cfg.heartbeat_timeout_override = self.relay_timing.heartbeat_timeout_override;
        if let Some(initial) = self.relay_timing.backoff_initial {
            cfg.backoff_initial = initial;
        }
        if let Some(max) = self.relay_timing.backoff_max {
            cfg.backoff_max = max;
        }

        let mut guard = self.relay_client.lock().await;
        let gen_id = self.relay_generation.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(old) = guard.take() {
            old.shutdown(None).await;
        }

        let new_client = RelayClient::spawn(cfg, self.session_ctx.clone())?;
        let mut state_rx = new_client.subscribe_state();
        self.set_relay_state_snapshot(state_rx.borrow().clone());

        let snapshot = Arc::clone(&self.relay_state_snapshot);
        let generation = Arc::clone(&self.relay_generation);
        tokio::spawn(async move {
            while state_rx.changed().await.is_ok() {
                if generation.load(Ordering::SeqCst) != gen_id {
                    break;
                }
                let latest = state_rx.borrow().clone();
                let mut snap = snapshot
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if generation.load(Ordering::SeqCst) == gen_id {
                    *snap = latest;
                }
            }
        });

        *guard = Some(new_client);
        Ok(())
    }

    fn set_relay_state_snapshot(&self, state: RelayConnectionState) {
        let mut guard = self
            .relay_state_snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = state;
    }
}
