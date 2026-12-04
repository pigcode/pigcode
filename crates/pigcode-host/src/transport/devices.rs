//! Host identity, sealed relay credentials, paired device persistence, and active peer session registry.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};

use chrono::Utc;
use pigcode_protocol::domain::{DeviceId, DevicePlatform, DeviceRole, DeviceSummary, HostId};
use pigcode_protocol::methods::{RelayAcknowledgeResult, RelayViewResult};
use pigcode_protocol::noise::{NoiseError, StaticKeypair, StaticPrivateKey, StaticPublicKey};
use pigcode_protocol::pairing::{PairingError, TransportChannel, validate_existing_device_role};
use pigcode_protocol::relay::{RelayApnsEnvironment, RelayUrlError, normalize_relay_url};
use pigcode_protocol::rpc::{
    ErrorCode, RpcError, RpcFailure, RpcMessage, RpcNotification, RpcRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tracing::debug;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::{CryptoError, MasterKey, is_sealed_value};
use crate::settings::{KEY_DEVICES, RelayConnectionSetting, SettingsError, SettingsStore};

/// Boxed `'static + Send` future returned by [`ReadySessionHandler`] callbacks.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Default bounded capacity for per-peer outbound JSON-RPC message queues.
pub const PEER_OUTBOUND_QUEUE_CAPACITY: usize = 128;

/// Errors returned by [`DeviceStore`] persistence, credential sealing, or device management.
#[derive(Debug, Error)]
pub enum DeviceStoreError {
    #[error("settings persistence error: {0}")]
    Settings(#[from] SettingsError),
    #[error("credential sealing error: {0}")]
    Crypto(#[from] CryptoError),
    #[error("host Noise identity error: {0}")]
    Noise(#[from] NoiseError),
    #[error("invalid relay URL: {0}")]
    RelayUrl(#[from] RelayUrlError),
    #[error("pairing/role validation error: {0}")]
    Pairing(#[from] PairingError),
    #[error("host name must not be empty")]
    EmptyHostName,
    #[error("device name must not be empty")]
    EmptyDeviceName,
    #[error("relay token must not be empty")]
    EmptyRelayToken,
    #[error("relay revision must not be empty")]
    EmptyRelayRevision,
    #[error("persisted credential `{0}` is not sealed with `local:v1:`")]
    UnsealedCredential(&'static str),
    #[error("paired device `{0:?}` not found")]
    DeviceNotFound(DeviceId),
    #[error("invalid persisted device record: {0}")]
    InvalidDeviceRecord(String),
    #[error("invalid APNs registration parameter: {0}")]
    InvalidApnsRegistration(String),
}

const fn default_true() -> bool {
    true
}

/// Validates and normalizes an Apple APNs device token (64..=200 lowercase ASCII hex chars).
pub fn validate_apns_device_token(raw: &str) -> Result<String, DeviceStoreError> {
    let trimmed = raw.trim();
    if trimmed.len() < 64 || trimmed.len() > 200 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(DeviceStoreError::InvalidApnsRegistration(
            "deviceToken must be 64..=200 ASCII hexadecimal characters".to_owned(),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates an optional Apple APNs topic / bundle ID (e.g. `com.pigcode.mobile`), matching
/// `services/relay`'s strict `is_valid_bundle_id` rules.
pub fn validate_apns_bundle_id(raw: &str) -> Result<String, DeviceStoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(DeviceStoreError::InvalidApnsRegistration(
            "bundleId must be 1..=128 ASCII letters, digits, '.', '-', or '_' without leading/trailing/consecutive dots".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Per-device APNs offline push registration persisted inside `StoredDeviceRecord.extensions["apns"]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredApnsRegistration {
    pub device_token: String,
    pub environment: RelayApnsEnvironment,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default = "default_true")]
    pub notify_approvals: bool,
    #[serde(default = "default_true")]
    pub notify_run_completed: bool,
    #[serde(default = "default_true")]
    pub notify_run_failed: bool,
    pub updated_at: String,
}

fn redact_device_extensions(extensions: Option<&Value>) -> Option<Value> {
    let mut cloned = extensions.cloned()?;
    if let Some(root) = cloned.as_object_mut()
        && let Some(apns) = root.get_mut("apns").and_then(Value::as_object_mut)
    {
        let has_token = apns
            .remove("deviceToken")
            .and_then(|v| v.as_str().map(|s| !s.trim().is_empty()))
            .unwrap_or(false);
        apns.insert("tokenConfigured".to_owned(), Value::Bool(has_token));
    }
    Some(cloned)
}

/// Persisted paired device entry stored inside `settings.json["devices"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDeviceRecord {
    pub device_id: DeviceId,
    pub name: String,
    pub role: DeviceRole,
    pub platform: DevicePlatform,
    pub public_key: String,
    pub paired_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_revision: Option<String>,
    /// Forward-compatible extension metadata (e.g. future `apns` registration slot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<Value>,
}

impl StoredDeviceRecord {
    /// Projects this persisted device record into a protocol [`DeviceSummary`], redacting any
    /// stored raw APNs `deviceToken` (`extensions.apns.tokenConfigured: true`).
    #[must_use]
    pub fn to_summary(&self, online: bool) -> DeviceSummary {
        DeviceSummary {
            device_id: self.device_id.clone(),
            name: self.name.clone(),
            role: self.role,
            platform: self.platform,
            public_key: self.public_key.clone(),
            paired_at: self.paired_at.clone(),
            last_seen_at: self.last_seen_at.clone(),
            relay_revision: self.relay_revision.clone(),
            online,
            extensions: redact_device_extensions(self.extensions.as_ref()),
        }
    }

    /// Extracts any valid [`StoredApnsRegistration`] from `extensions["apns"]`.
    #[must_use]
    pub fn apns_registration(&self) -> Option<StoredApnsRegistration> {
        let apns_val = self.extensions.as_ref()?.get("apns")?;
        serde_json::from_value::<StoredApnsRegistration>(apns_val.clone()).ok()
    }
}

/// Unsealed in-memory relay connection credentials whose token is zeroized on drop.
#[derive(Clone)]
pub struct RelayCredentials {
    pub url: String,
    pub token: Zeroizing<String>,
    pub relay_revision: String,
}

impl fmt::Debug for RelayCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayCredentials")
            .field("url", &self.url)
            .field("token", &"[REDACTED]")
            .field("relay_revision", &self.relay_revision)
            .finish()
    }
}

/// Metadata identifying an authenticated `ready`-state remote peer connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatedPeer {
    pub connection_id: Uuid,
    pub device_id: DeviceId,
    pub device_name: String,
    pub role: DeviceRole,
    pub platform: DevicePlatform,
    pub channel: TransportChannel,
    pub protocol_version: u32,
    pub capabilities: Vec<String>,
}

/// Outbound command delivered to a `ready`-state session event loop.
#[derive(Debug, Clone)]
pub(crate) enum OutboundSessionCommand {
    Message(RpcMessage),
    Close,
}

/// Errors produced when enqueuing an outbound message for a connected peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SessionSendError {
    #[error("peer session is closed")]
    Closed,
    #[error("peer outbound queue is full")]
    QueueFull,
}

/// Cheaply cloneable outbound JSON-RPC 2.0 message sender bound to one `ready` peer session.
#[derive(Debug, Clone)]
pub struct PeerMessageSender {
    tx: mpsc::Sender<OutboundSessionCommand>,
}

impl PeerMessageSender {
    pub(crate) fn new(tx: mpsc::Sender<OutboundSessionCommand>) -> Self {
        Self { tx }
    }

    /// Sends a ready-state [`RpcMessage`] asynchronously, awaiting queue capacity.
    pub async fn send_message(&self, message: RpcMessage) -> Result<(), SessionSendError> {
        self.tx
            .send(OutboundSessionCommand::Message(message))
            .await
            .map_err(|_| SessionSendError::Closed)
    }

    /// Attempts to enqueue a ready-state [`RpcMessage`] without awaiting.
    pub fn try_send_message(&self, message: RpcMessage) -> Result<(), SessionSendError> {
        self.tx
            .try_send(OutboundSessionCommand::Message(message))
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => SessionSendError::QueueFull,
                mpsc::error::TrySendError::Closed(_) => SessionSendError::Closed,
            })
    }

    /// Sends a JSON-RPC 2.0 [`RpcNotification`] asynchronously.
    pub async fn send_notification(
        &self,
        notification: RpcNotification,
    ) -> Result<(), SessionSendError> {
        self.send_message(RpcMessage::Notification(notification))
            .await
    }

    /// Attempts to enqueue a JSON-RPC 2.0 [`RpcNotification`] without awaiting.
    pub fn try_send_notification(
        &self,
        notification: RpcNotification,
    ) -> Result<(), SessionSendError> {
        self.try_send_message(RpcMessage::Notification(notification))
    }

    /// Requests graceful closure of the peer session.
    pub fn close(&self) {
        if self.tx.try_send(OutboundSessionCommand::Close).is_err() {
            debug!("peer outbound queue closed or full while requesting close");
        }
    }

    /// Returns `true` if the underlying peer session has already closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// Role-aware JSON-RPC 2.0 callback hook plugged in by Wave 4a `rpc/mobile` and `rpc/desktop`.
pub trait ReadySessionHandler: Send + Sync + 'static {
    /// Invoked once a peer enters the `ready` state after `session.welcome` is sent.
    fn on_connected(
        &self,
        _peer: AuthenticatedPeer,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    /// Handles a validated incoming JSON-RPC 2.0 request and returns the reply envelope.
    fn handle_request(
        &self,
        peer: AuthenticatedPeer,
        request: RpcRequest,
        sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage>;

    /// Handles a validated incoming JSON-RPC 2.0 notification from a peer.
    fn handle_notification(
        &self,
        _peer: AuthenticatedPeer,
        _notification: RpcNotification,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    /// Invoked after a `ready` peer disconnects or is revoked.
    fn on_disconnected(&self, _peer: AuthenticatedPeer) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
}

/// Default handler returning `METHOD_NOT_FOUND` when no RPC dispatcher is attached yet.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopReadySessionHandler;

impl ReadySessionHandler for NoopReadySessionHandler {
    fn handle_request(
        &self,
        _peer: AuthenticatedPeer,
        request: RpcRequest,
        _sender: PeerMessageSender,
    ) -> BoxFuture<'static, RpcMessage> {
        Box::pin(async move {
            RpcMessage::Failure(RpcFailure::new(
                request.id,
                RpcError::new(
                    ErrorCode::MethodNotFound,
                    format!("method `{}` is not registered", request.method),
                ),
            ))
        })
    }
}

#[derive(Debug)]
struct ActiveConnectionEntry {
    device_id: DeviceId,
    role: DeviceRole,
    sender: PeerMessageSender,
    revoke_tx: watch::Sender<bool>,
}

/// RAII guard unregistering a live peer connection when its session task exits.
pub struct ActiveConnectionRegistration {
    connection_id: Uuid,
    store: Arc<DeviceStore>,
    revoke_rx: watch::Receiver<bool>,
}

impl ActiveConnectionRegistration {
    /// Returns the revocation watch receiver signaled immediately on `devices.revoke`.
    pub fn revoke_rx_mut(&mut self) -> &mut watch::Receiver<bool> {
        &mut self.revoke_rx
    }

    /// Returns `true` if this device has already been revoked.
    #[must_use]
    pub fn is_revoked(&self) -> bool {
        *self.revoke_rx.borrow()
    }
}

impl Drop for ActiveConnectionRegistration {
    fn drop(&mut self) {
        self.store.unregister_active_connection(self.connection_id);
    }
}

struct DeviceStoreState {
    host_name: String,
    relay: Option<RelayCredentials>,
    devices: HashMap<DeviceId, StoredDeviceRecord>,
    active_connections: HashMap<Uuid, ActiveConnectionEntry>,
}

/// Thread-safe store managing Host Noise identity, sealed relay credentials, paired devices,
/// and live `ready`-state peer connections backed atomically by [`SettingsStore`] + [`MasterKey`].
pub struct DeviceStore {
    settings_store: SettingsStore,
    master_key: MasterKey,
    host_keypair: StaticKeypair,
    host_id: HostId,
    persist_lock: Mutex<()>,
    state: RwLock<DeviceStoreState>,
}

impl fmt::Debug for DeviceStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceStore")
            .field("host_id", &self.host_id)
            .field("host_public_key", &self.host_keypair.public)
            .finish()
    }
}

impl DeviceStore {
    /// Loads Host identity, relay credentials, and paired devices from `settings.json`,
    /// generating and sealing a fresh Host Noise static keypair on first launch.
    pub fn load_or_init(
        settings_store: SettingsStore,
        master_key: MasterKey,
        default_host_name: impl Into<String>,
    ) -> Result<Self, DeviceStoreError> {
        let mut outcome = settings_store.load()?;
        let doc = &mut outcome.document;
        let mut dirty = false;

        let host_keypair = match doc.host_identity_sealed()? {
            Some(sealed) => {
                if !is_sealed_value(&sealed) {
                    return Err(DeviceStoreError::UnsealedCredential("host.identity"));
                }
                let priv_b64 = master_key.unseal_str(&sealed)?;
                let private = StaticPrivateKey::from_base64url(&priv_b64)?;
                StaticKeypair::from_private_key(private)?
            }
            None => {
                let generated = StaticKeypair::generate()?;
                let priv_b64 = generated.private.to_base64url();
                let sealed = master_key.seal_str(&priv_b64)?;
                doc.set_host_identity_sealed(sealed);
                dirty = true;
                generated
            }
        };
        let host_id = host_keypair.public.to_host_id();

        let fallback_name = {
            let candidate = default_host_name.into();
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                "Local Host".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let host_name = match doc.host_name()? {
            Some(existing) if !existing.trim().is_empty() => existing.trim().to_owned(),
            _ => {
                doc.set_host_name(&fallback_name);
                dirty = true;
                fallback_name
            }
        };

        let relay = match doc.relay_connection()? {
            Some(mut rc) => {
                if !is_sealed_value(&rc.sealed_token) {
                    return Err(DeviceStoreError::UnsealedCredential(
                        "relay.connection.sealedToken",
                    ));
                }
                let token = master_key.unseal_str(&rc.sealed_token)?;
                if token.trim().is_empty() {
                    return Err(DeviceStoreError::EmptyRelayToken);
                }
                let relay_revision = match rc.relay_revision.clone() {
                    Some(rev) if !rev.trim().is_empty() => rev,
                    _ => {
                        let rev = Uuid::new_v4().to_string();
                        rc.relay_revision = Some(rev.clone());
                        doc.set_relay_connection(&rc)?;
                        dirty = true;
                        rev
                    }
                };
                Some(RelayCredentials {
                    url: rc.url,
                    token,
                    relay_revision,
                })
            }
            None => None,
        };

        let stored_devices: Vec<StoredDeviceRecord> =
            doc.get_typed(KEY_DEVICES)?.unwrap_or_default();
        let mut devices = HashMap::with_capacity(stored_devices.len());
        for record in stored_devices {
            validate_stored_device_record(&record)?;
            devices.insert(record.device_id.clone(), record);
        }

        if dirty {
            settings_store.save(doc)?;
        }

        Ok(Self {
            settings_store,
            master_key,
            host_keypair,
            host_id,
            persist_lock: Mutex::new(()),
            state: RwLock::new(DeviceStoreState {
                host_name,
                relay,
                devices,
                active_connections: HashMap::new(),
            }),
        })
    }

    /// Returns the canonical 64-char hex [`HostId`] derived from the Host's static public key.
    #[must_use]
    pub fn host_id(&self) -> HostId {
        self.host_id.clone()
    }

    /// Returns the Host's X25519 static public key.
    #[must_use]
    pub const fn host_public_key(&self) -> StaticPublicKey {
        self.host_keypair.public
    }

    /// Returns a cloned [`StaticPrivateKey`] handle for initiating a `NoiseHandshake` responder.
    #[must_use]
    pub fn host_private_key(&self) -> StaticPrivateKey {
        self.host_keypair.private.clone()
    }

    /// Returns the current display name of this Host.
    #[must_use]
    pub fn host_name(&self) -> String {
        self.read_state().host_name.clone()
    }

    /// Updates and persists `settings.json["host.name"]`.
    pub fn set_host_name(&self, name: &str) -> Result<String, DeviceStoreError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DeviceStoreError::EmptyHostName);
        }
        let owned = trimmed.to_owned();
        let _guard = self.lock_persist();
        let _ = self.settings_store.update(|doc| {
            doc.set_host_name(&owned);
        })?;
        self.write_state().host_name = owned.clone();
        Ok(owned)
    }

    /// Returns a copy of the unsealed relay credentials if configured.
    #[must_use]
    pub fn relay_credentials(&self) -> Option<RelayCredentials> {
        self.read_state().relay.clone()
    }

    /// Returns the sanitized [`RelayViewResult`] (never exposing the relay token).
    #[must_use]
    pub fn relay_view(&self, connected: bool) -> RelayViewResult {
        let guard = self.read_state();
        match &guard.relay {
            Some(creds) => RelayViewResult {
                configured: true,
                relay_url: Some(creds.url.clone()),
                relay_revision: Some(creds.relay_revision.clone()),
                connected,
            },
            None => RelayViewResult {
                configured: false,
                relay_url: None,
                relay_revision: None,
                connected: false,
            },
        }
    }

    /// Validates, seals (`local:v1:`), and atomically persists relay credentials to `settings.json`.
    pub fn save_relay_credentials(
        &self,
        raw_url: &str,
        token: &str,
        allow_insecure_loopback: bool,
    ) -> Result<RelayCredentials, DeviceStoreError> {
        let normalized_url = normalize_relay_url(raw_url, allow_insecure_loopback)?;
        let trimmed_token = token.trim();
        if trimmed_token.is_empty() {
            return Err(DeviceStoreError::EmptyRelayToken);
        }

        let sealed_token = self.master_key.seal_str(trimmed_token)?;
        let relay_revision = Uuid::new_v4().to_string();
        let setting = RelayConnectionSetting {
            url: normalized_url.clone(),
            sealed_token,
            relay_revision: Some(relay_revision.clone()),
            extra: Map::new(),
        };

        let _guard = self.lock_persist();
        let (save_res, _) = self
            .settings_store
            .update(|doc| doc.set_relay_connection(&setting))?;
        save_res?;

        let creds = RelayCredentials {
            url: normalized_url,
            token: Zeroizing::new(trimmed_token.to_owned()),
            relay_revision,
        };
        self.write_state().relay = Some(creds.clone());
        Ok(creds)
    }

    /// Clears `settings.json["relay.connection"]` and returns `true` if a relay was configured.
    pub fn clear_relay_credentials(&self) -> Result<bool, DeviceStoreError> {
        let _guard = self.lock_persist();
        let _ = self.settings_store.update(|doc| {
            doc.clear_relay_connection();
        })?;
        let existed = self.write_state().relay.take().is_some();
        Ok(existed)
    }

    /// Looks up a paired device record by [`DeviceId`].
    #[must_use]
    pub fn get_device(&self, device_id: &DeviceId) -> Option<StoredDeviceRecord> {
        self.read_state().devices.get(device_id).cloned()
    }

    /// Looks up a paired device record by its authenticated [`StaticPublicKey`].
    #[must_use]
    pub fn get_device_by_public_key(
        &self,
        public_key: &StaticPublicKey,
    ) -> Option<StoredDeviceRecord> {
        self.get_device(&public_key.to_device_id())
    }

    /// Lists all paired devices with live `online` status, sorted deterministically.
    #[must_use]
    pub fn list_devices(&self) -> Vec<DeviceSummary> {
        let guard = self.read_state();
        let mut records: Vec<&StoredDeviceRecord> = guard.devices.values().collect();
        records.sort_by(|a, b| {
            a.paired_at
                .cmp(&b.paired_at)
                .then_with(|| a.device_id.cmp(&b.device_id))
        });
        records
            .into_iter()
            .map(|rec| {
                let online = guard
                    .active_connections
                    .values()
                    .any(|conn| conn.device_id == rec.device_id);
                rec.to_summary(online)
            })
            .collect()
    }

    /// Inserts or updates a paired device record atomically in `settings.json`, enforcing role
    /// consistency and preventing cross-role escalation without explicit revocation.
    pub fn upsert_paired_device(
        &self,
        public_key: StaticPublicKey,
        name: String,
        role: DeviceRole,
        platform: DevicePlatform,
        relay_revision: Option<String>,
    ) -> Result<DeviceSummary, DeviceStoreError> {
        if public_key == self.host_keypair.public {
            return Err(DeviceStoreError::Pairing(
                PairingError::SelfConnectionForbidden,
            ));
        }
        let trimmed_name = name.trim();
        if trimmed_name.is_empty() {
            return Err(DeviceStoreError::EmptyDeviceName);
        }
        if !role.allows_platform(platform) {
            return Err(DeviceStoreError::Pairing(
                PairingError::PlatformRoleMismatch { role, platform },
            ));
        }

        let device_id = public_key.to_device_id();
        let now = Utc::now().to_rfc3339();
        let _guard = self.lock_persist();

        // Build and validate against a read snapshot, then persist to disk BEFORE mutating memory.
        let (record, snapshot) = {
            let state = self.read_state();
            if let Some(existing) = state.devices.get(&device_id) {
                validate_existing_device_role(existing.role, role)?;
            }

            let existing = state.devices.get(&device_id);
            let record = StoredDeviceRecord {
                device_id: device_id.clone(),
                name: trimmed_name.to_owned(),
                role,
                platform,
                public_key: public_key.to_base64url(),
                paired_at: existing.map_or_else(|| now.clone(), |e| e.paired_at.clone()),
                last_seen_at: Some(now),
                relay_revision: relay_revision
                    .or_else(|| existing.and_then(|e| e.relay_revision.clone())),
                extensions: existing.and_then(|e| e.extensions.clone()),
            };
            let mut candidate = state.devices.clone();
            candidate.insert(device_id.clone(), record.clone());
            let snapshot = collect_sorted_devices(&candidate);
            (record, snapshot)
        };

        self.persist_devices_snapshot(&snapshot)?;

        let online = {
            let mut state = self.write_state();
            state.devices.insert(device_id.clone(), record.clone());
            state
                .active_connections
                .values()
                .any(|c| c.device_id == device_id)
        };
        Ok(record.to_summary(online))
    }

    /// Updates `last_seen_at` for a paired device, persisting to `settings.json` before committing memory.
    pub fn touch_device_last_seen(&self, device_id: &DeviceId) -> Result<(), DeviceStoreError> {
        let now = Utc::now().to_rfc3339();
        let _guard = self.lock_persist();
        let snapshot = {
            let state = self.read_state();
            if !state.devices.contains_key(device_id) {
                return Err(DeviceStoreError::DeviceNotFound(device_id.clone()));
            }
            let mut candidate = state.devices.clone();
            if let Some(record) = candidate.get_mut(device_id) {
                record.last_seen_at = Some(now.clone());
            }
            collect_sorted_devices(&candidate)
        };

        self.persist_devices_snapshot(&snapshot)?;

        if let Some(record) = self.write_state().devices.get_mut(device_id) {
            record.last_seen_at = Some(now);
        }
        Ok(())
    }

    /// Persists a device's acknowledgment that it saved the latest `relay_revision`
    /// (`relay.acknowledge` JSON-RPC method) before committing in-memory state.
    pub fn acknowledge_relay_revision(
        &self,
        device_id: &DeviceId,
        relay_revision: &str,
    ) -> Result<RelayAcknowledgeResult, DeviceStoreError> {
        let trimmed = relay_revision.trim();
        if trimmed.is_empty() {
            return Err(DeviceStoreError::EmptyRelayRevision);
        }
        let owned = trimmed.to_owned();
        let _guard = self.lock_persist();
        let snapshot = {
            let state = self.read_state();
            if !state.devices.contains_key(device_id) {
                return Err(DeviceStoreError::DeviceNotFound(device_id.clone()));
            }
            let mut candidate = state.devices.clone();
            if let Some(record) = candidate.get_mut(device_id) {
                record.relay_revision = Some(owned.clone());
            }
            collect_sorted_devices(&candidate)
        };

        self.persist_devices_snapshot(&snapshot)?;

        if let Some(record) = self.write_state().devices.get_mut(device_id) {
            record.relay_revision = Some(owned.clone());
        }
        Ok(RelayAcknowledgeResult {
            acknowledged: true,
            relay_revision: owned,
        })
    }

    /// Registers or updates an APNs push token strictly scoped to `device_id`.
    pub fn register_device_apns(
        &self,
        device_id: &DeviceId,
        mut registration: StoredApnsRegistration,
    ) -> Result<(), DeviceStoreError> {
        registration.device_token = validate_apns_device_token(&registration.device_token)?;
        registration.bundle_id = registration
            .bundle_id
            .as_deref()
            .map(validate_apns_bundle_id)
            .transpose()?;
        if registration.updated_at.trim().is_empty() {
            registration.updated_at = Utc::now().to_rfc3339();
        }
        let apns_value = serde_json::to_value(&registration).map_err(|err| {
            DeviceStoreError::InvalidApnsRegistration(format!("serialize APNs registration: {err}"))
        })?;

        let _guard = self.lock_persist();
        let snapshot = {
            let state = self.read_state();
            if !state.devices.contains_key(device_id) {
                return Err(DeviceStoreError::DeviceNotFound(device_id.clone()));
            }
            let mut candidate = state.devices.clone();
            if let Some(record) = candidate.get_mut(device_id) {
                let mut ext_obj = record
                    .extensions
                    .as_ref()
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                ext_obj.insert("apns".to_owned(), apns_value.clone());
                record.extensions = Some(Value::Object(ext_obj));
            }
            collect_sorted_devices(&candidate)
        };

        self.persist_devices_snapshot(&snapshot)?;

        if let Some(record) = self.write_state().devices.get_mut(device_id) {
            let mut ext_obj = record
                .extensions
                .as_ref()
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            ext_obj.insert("apns".to_owned(), apns_value);
            record.extensions = Some(Value::Object(ext_obj));
        }
        Ok(())
    }

    /// Removes any stored APNs registration for `device_id`. Returns `true` if a token was removed.
    pub fn unregister_device_apns(&self, device_id: &DeviceId) -> Result<bool, DeviceStoreError> {
        let _guard = self.lock_persist();
        let (removed, snapshot) = {
            let state = self.read_state();
            if !state.devices.contains_key(device_id) {
                return Err(DeviceStoreError::DeviceNotFound(device_id.clone()));
            }
            let mut candidate = state.devices.clone();
            let mut removed = false;
            if let Some(record) = candidate.get_mut(device_id)
                && let Some(ext_obj) = record.extensions.as_mut().and_then(Value::as_object_mut)
                && ext_obj.remove("apns").is_some()
            {
                removed = true;
                if ext_obj.is_empty() {
                    record.extensions = None;
                }
            }
            if !removed {
                return Ok(false);
            }
            (true, collect_sorted_devices(&candidate))
        };

        self.persist_devices_snapshot(&snapshot)?;

        if let Some(record) = self.write_state().devices.get_mut(device_id)
            && let Some(ext_obj) = record.extensions.as_mut().and_then(Value::as_object_mut)
        {
            let _ = ext_obj.remove("apns");
            if ext_obj.is_empty() {
                record.extensions = None;
            }
        }
        Ok(removed)
    }

    /// Prunes any paired device's APNs registration matching `device_token` (case-insensitive hex),
    /// invoked automatically when the Relay returns `relay.pushInvalid`.
    pub fn prune_apns_device_token(&self, device_token: &str) -> Result<usize, DeviceStoreError> {
        let normalized = device_token.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(0);
        }

        let _guard = self.lock_persist();
        let (pruned_ids, snapshot) = {
            let state = self.read_state();
            let mut candidate = state.devices.clone();
            let mut pruned_ids = Vec::new();
            for (dev_id, record) in &mut candidate {
                let matches = record
                    .apns_registration()
                    .is_some_and(|reg| reg.device_token.eq_ignore_ascii_case(&normalized));
                if matches
                    && let Some(ext_obj) = record.extensions.as_mut().and_then(Value::as_object_mut)
                {
                    let _ = ext_obj.remove("apns");
                    if ext_obj.is_empty() {
                        record.extensions = None;
                    }
                    pruned_ids.push(dev_id.clone());
                }
            }
            if pruned_ids.is_empty() {
                return Ok(0);
            }
            (pruned_ids, collect_sorted_devices(&candidate))
        };

        self.persist_devices_snapshot(&snapshot)?;

        let mut state = self.write_state();
        for dev_id in &pruned_ids {
            if let Some(record) = state.devices.get_mut(dev_id)
                && let Some(ext_obj) = record.extensions.as_mut().and_then(Value::as_object_mut)
            {
                let _ = ext_obj.remove("apns");
                if ext_obj.is_empty() {
                    record.extensions = None;
                }
            }
        }
        Ok(pruned_ids.len())
    }

    /// Returns all paired Mobile devices that currently have a stored APNs registration AND are
    /// offline (zero active `ready`-state peer connections).
    #[must_use]
    pub fn offline_apns_targets(&self) -> Vec<(DeviceId, StoredApnsRegistration)> {
        let state = self.read_state();
        let mut out = Vec::new();
        for record in state.devices.values() {
            if record.role != DeviceRole::Mobile {
                continue;
            }
            let online = state
                .active_connections
                .values()
                .any(|entry| entry.device_id == record.device_id);
            if online {
                continue;
            }
            if let Some(reg) = record.apns_registration() {
                out.push((record.device_id.clone(), reg));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Revokes a paired device atomically: persists removal to `settings.json` first, then
    /// removes it from memory and signals live connections to send `device.revoked` and close.
    pub fn revoke_device(&self, device_id: &DeviceId) -> Result<bool, DeviceStoreError> {
        let _guard = self.lock_persist();
        let snapshot = {
            let state = self.read_state();
            if !state.devices.contains_key(device_id) {
                return Ok(false);
            }
            let mut candidate = state.devices.clone();
            let _removed = candidate.remove(device_id);
            collect_sorted_devices(&candidate)
        };

        self.persist_devices_snapshot(&snapshot)?;

        let (removed, revoke_senders) = {
            let mut state = self.write_state();
            let removed = state.devices.remove(device_id).is_some();
            let revoke_senders: Vec<watch::Sender<bool>> = state
                .active_connections
                .values()
                .filter(|entry| &entry.device_id == device_id)
                .map(|entry| entry.revoke_tx.clone())
                .collect();
            (removed, revoke_senders)
        };

        for tx in revoke_senders {
            let _previous = tx.send_replace(true);
        }

        Ok(removed)
    }

    /// Registers a `ready`-state peer connection, failing closed if the device was concurrently revoked.
    pub fn register_active_connection(
        self: &Arc<Self>,
        peer: &AuthenticatedPeer,
        sender: PeerMessageSender,
    ) -> Result<ActiveConnectionRegistration, DeviceStoreError> {
        let (revoke_tx, revoke_rx) = watch::channel(false);
        {
            let mut state = self.write_state();
            if !state.devices.contains_key(&peer.device_id) {
                return Err(DeviceStoreError::DeviceNotFound(peer.device_id.clone()));
            }
            state.active_connections.insert(
                peer.connection_id,
                ActiveConnectionEntry {
                    device_id: peer.device_id.clone(),
                    role: peer.role,
                    sender,
                    revoke_tx,
                },
            );
        }

        Ok(ActiveConnectionRegistration {
            connection_id: peer.connection_id,
            store: Arc::clone(self),
            revoke_rx,
        })
    }

    fn unregister_active_connection(&self, connection_id: Uuid) {
        let _removed = self.write_state().active_connections.remove(&connection_id);
    }

    /// Returns `true` if `device_id` currently has at least one `ready`-state connection.
    #[must_use]
    pub fn is_device_online(&self, device_id: &DeviceId) -> bool {
        self.read_state()
            .active_connections
            .values()
            .any(|entry| &entry.device_id == device_id)
    }

    /// Returns the number of currently active `ready`-state peer connections.
    #[must_use]
    pub fn active_connection_count(&self) -> usize {
        self.read_state().active_connections.len()
    }

    /// Best-effort non-blocking broadcast of a JSON-RPC notification to all active connections
    /// belonging to `device_id`. Returns the number of connections that accepted the frame.
    #[must_use]
    pub fn send_notification_to_device(
        &self,
        device_id: &DeviceId,
        notification: &RpcNotification,
    ) -> usize {
        let senders: Vec<PeerMessageSender> = self
            .read_state()
            .active_connections
            .values()
            .filter(|entry| &entry.device_id == device_id)
            .map(|entry| entry.sender.clone())
            .collect();
        let mut delivered = 0;
        for sender in senders {
            if sender.try_send_notification(notification.clone()).is_ok() {
                delivered += 1;
            }
        }
        delivered
    }

    /// Best-effort non-blocking broadcast of a JSON-RPC notification to all active connections
    /// matching `role` (or all roles when `role` is `None`).
    #[must_use]
    pub fn broadcast_notification(
        &self,
        role: Option<DeviceRole>,
        notification: &RpcNotification,
    ) -> usize {
        let senders: Vec<PeerMessageSender> = self
            .read_state()
            .active_connections
            .values()
            .filter(|entry| role.is_none_or(|r| entry.role == r))
            .map(|entry| entry.sender.clone())
            .collect();
        let mut delivered = 0;
        for sender in senders {
            if sender.try_send_notification(notification.clone()).is_ok() {
                delivered += 1;
            }
        }
        delivered
    }

    /// Requests graceful closure of every active peer connection (used on Host shutdown).
    pub fn disconnect_all(&self) {
        let senders: Vec<PeerMessageSender> = self
            .read_state()
            .active_connections
            .values()
            .map(|entry| entry.sender.clone())
            .collect();
        for sender in senders {
            sender.close();
        }
    }

    fn persist_devices_snapshot(
        &self,
        devices: &[StoredDeviceRecord],
    ) -> Result<(), DeviceStoreError> {
        let (res, _) = self
            .settings_store
            .update(|doc| doc.set_typed(KEY_DEVICES, &devices))?;
        res?;
        Ok(())
    }

    fn lock_persist(&self) -> std::sync::MutexGuard<'_, ()> {
        self.persist_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, DeviceStoreState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, DeviceStoreState> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn collect_sorted_devices(
    devices: &HashMap<DeviceId, StoredDeviceRecord>,
) -> Vec<StoredDeviceRecord> {
    let mut list: Vec<StoredDeviceRecord> = devices.values().cloned().collect();
    list.sort_by(|a, b| {
        a.paired_at
            .cmp(&b.paired_at)
            .then_with(|| a.device_id.cmp(&b.device_id))
    });
    list
}

fn validate_stored_device_record(record: &StoredDeviceRecord) -> Result<(), DeviceStoreError> {
    let pubkey = StaticPublicKey::from_base64url(&record.public_key).map_err(|err| {
        DeviceStoreError::InvalidDeviceRecord(format!(
            "device `{}` has invalid publicKey: {err}",
            record.device_id.0
        ))
    })?;
    let expected_id = pubkey.to_device_id();
    if record.device_id != expected_id {
        return Err(DeviceStoreError::InvalidDeviceRecord(format!(
            "deviceId `{}` does not match sha256(publicKey) `{}`",
            record.device_id.0, expected_id.0
        )));
    }
    if !record.role.allows_platform(record.platform) {
        return Err(DeviceStoreError::InvalidDeviceRecord(format!(
            "device `{}` has invalid platform {:?} for role {:?}",
            record.device_id.0, record.platform, record.role
        )));
    }
    if record.name.trim().is_empty() {
        return Err(DeviceStoreError::InvalidDeviceRecord(format!(
            "device `{}` has empty name",
            record.device_id.0
        )));
    }
    Ok(())
}
