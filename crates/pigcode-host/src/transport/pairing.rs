//! Five-stage pairing invitation lifecycle, security validation, and operator approval manager.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use chrono::Utc;
use pigcode_protocol::domain::{DevicePlatform, DeviceRole, DeviceSummary};
use pigcode_protocol::methods::{
    PairingCancelParams, PairingCancelResult, PairingConfirmParams, PairingConfirmResult,
    PairingStartParams, PairingStartResult, PairingViewResult,
};
use pigcode_protocol::noise::{StaticPublicKey, constant_time_eq_sha256};
use pigcode_protocol::pairing::{
    DESKTOP_PAIR_TYPE, DesktopPairPayload, HandshakeStage, MOBILE_PAIR_TYPE, MobilePairPayload,
    PAIRING_DEFAULT_TTL_SECS, PAIRING_PAYLOAD_VERSION, PairingError, PairingSecurityContext,
    TransportChannel, generate_pairing_secret, validate_pairing_request,
};
use thiserror::Error;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::debug;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::transport::devices::{DeviceStore, DeviceStoreError};

/// Maximum UTF-8 character count accepted for a remote device's display name during pairing.
pub const MAX_DEVICE_NAME_CHARS: usize = 128;

/// Errors produced by [`PairingManager`] operations or incoming pairing validation.
#[derive(Debug, Error)]
pub enum PairingManagerError {
    #[error("pairing validation error: {0}")]
    Protocol(#[from] PairingError),
    #[error("device store error: {0}")]
    DeviceStore(#[from] DeviceStoreError),
    #[error("mobile pairing requires a configured relay connection")]
    RelayRequiredForMobile,
    #[error("pairing ttl must be greater than zero seconds")]
    InvalidTtl,
    #[error("no active pairing session")]
    NoActiveSession,
    #[error("pairing session has expired")]
    Expired,
    #[error("pairing session id mismatch")]
    SessionIdMismatch,
    #[error("another peer is already pairing against this invitation")]
    SessionBusy,
    #[error("pairing session is not awaiting operator approval (stage: {stage:?})")]
    NotAwaitingApproval { stage: HandshakeStage },
    #[error("invalid device name: must be non-empty and at most {MAX_DEVICE_NAME_CHARS} chars")]
    InvalidDeviceName,
    #[error("device.updateRelay is only permitted for an already-paired device")]
    UnknownDeviceForRelayUpdate,
    #[error("verification code does not match")]
    VerificationCodeMismatch,
    #[error("pairing attempt is no longer active")]
    AttemptStale,
}

/// Resolution sent from the operator (`pairing.confirm` / `pairing.cancel` / expiry) to a
/// waiting session in the `approval` stage.
#[derive(Debug, Clone)]
pub enum PairingDecision {
    Approved {
        device: DeviceSummary,
        relay_revision: String,
    },
    Rejected {
        reason: String,
    },
}

/// Incoming msg 0 pairing request validated against the active invitation.
#[derive(Debug, Clone)]
pub struct IncomingPairingRequest {
    pub peer_public_key: StaticPublicKey,
    pub channel: TransportChannel,
    pub device_name: String,
    pub role: DeviceRole,
    pub platform: DevicePlatform,
    pub secret: String,
    pub is_relay_update: bool,
}

/// RAII lease representing a validated peer pairing attempt currently in `handshake`/`proof`/`approval`.
///
/// If dropped before completion (e.g. peer disconnects or times out), the attempt is detached
/// cleanly from the active invitation so it cannot remain stuck.
pub struct PairingAttemptLease {
    manager: Arc<PairingManager>,
    session_id: String,
    attempt_id: Uuid,
    expires_at: Instant,
    role: DeviceRole,
    disarmed: bool,
}

impl PairingAttemptLease {
    /// Returns the monotonic expiration instant of the underlying pairing invitation.
    #[must_use]
    pub const fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// Returns the validated [`DeviceRole`] of this pairing attempt.
    #[must_use]
    pub const fn role(&self) -> DeviceRole {
        self.role
    }

    /// Records the derived 6-digit verification code after Noise msg 1 is generated and
    /// transitions the active pairing session to [`HandshakeStage::Proof`].
    pub fn enter_proof(&self, verification_code: String) -> Result<(), PairingManagerError> {
        self.manager
            .enter_proof(&self.session_id, self.attempt_id, verification_code)
    }

    /// Transitions the active pairing session to [`HandshakeStage::Approval`] after receiving
    /// `device.confirm`, returning the oneshot receiver for the operator's decision.
    pub fn enter_approval(
        &self,
    ) -> Result<oneshot::Receiver<PairingDecision>, PairingManagerError> {
        self.manager
            .enter_approval(&self.session_id, self.attempt_id)
    }

    /// Marks this attempt as completed so dropping the lease performs no rollback.
    pub fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for PairingAttemptLease {
    fn drop(&mut self) {
        if !self.disarmed {
            self.manager
                .release_attempt(&self.session_id, self.attempt_id);
        }
    }
}

struct PendingCandidate {
    attempt_id: Uuid,
    peer_public_key: StaticPublicKey,
    device_name: String,
    role: DeviceRole,
    platform: DevicePlatform,
    verification_code: Option<String>,
    decision_tx: Option<oneshot::Sender<PairingDecision>>,
}

struct ActivePairingSession {
    session_id: String,
    role: DeviceRole,
    secret: Zeroizing<String>,
    expires_at_ms: i64,
    expires_at_instant: Instant,
    stage: HandshakeStage,
    candidate: Option<PendingCandidate>,
}

impl ActivePairingSession {
    fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at_instant
            || Utc::now().timestamp_millis() >= self.expires_at_ms
    }

    fn to_view(&self) -> PairingViewResult {
        PairingViewResult {
            active: true,
            session_id: Some(self.session_id.clone()),
            role: Some(self.role),
            stage: Some(self.stage),
            verification_code: self
                .candidate
                .as_ref()
                .and_then(|c| c.verification_code.clone()),
            device_name: self.candidate.as_ref().map(|c| c.device_name.clone()),
            expires_at: Some(self.expires_at_ms),
        }
    }

    fn reject_candidate(&mut self, reason: &str) {
        if let Some(mut candidate) = self.candidate.take()
            && let Some(tx) = candidate.decision_tx.take()
            && tx
                .send(PairingDecision::Rejected {
                    reason: reason.to_owned(),
                })
                .is_err()
        {
            debug!("pairing candidate receiver dropped before rejection delivery");
        }
    }
}

/// Manages single-slot active pairing invitations and operator verification approval.
pub struct PairingManager {
    device_store: Arc<DeviceStore>,
    allow_insecure_loopback: bool,
    active: RwLock<Option<ActivePairingSession>>,
    view_tx: watch::Sender<PairingViewResult>,
}

impl PairingManager {
    /// Creates a new pairing manager backed by `device_store`.
    #[must_use]
    pub fn new(device_store: Arc<DeviceStore>, allow_insecure_loopback: bool) -> Self {
        let (view_tx, _rx) = watch::channel(inactive_view());
        Self {
            device_store,
            allow_insecure_loopback,
            active: RwLock::new(None),
            view_tx,
        }
    }

    /// Subscribes to live [`PairingViewResult`] transitions (useful for `pigcode pair` CLI).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<PairingViewResult> {
        self.view_tx.subscribe()
    }

    /// Returns the current [`PairingViewResult`], expiring any past-deadline invitation first.
    #[must_use]
    pub fn view(&self) -> PairingViewResult {
        let mut guard = self.write_active();
        self.purge_expired_locked(&mut guard);
        let view = guard
            .as_ref()
            .map_or_else(inactive_view, ActivePairingSession::to_view);
        self.publish_view(view.clone());
        view
    }

    /// Expires the active pairing invitation immediately if its deadline has elapsed.
    pub fn expire_if_needed(&self) {
        let expired = {
            let mut guard = self.write_active();
            let had_active = guard.is_some();
            self.purge_expired_locked(&mut guard);
            had_active && guard.is_none()
        };
        if expired {
            self.publish_view(inactive_view());
        }
    }

    /// Starts a new pairing invitation for `params.role`, superseding any existing invitation.
    pub fn start_pairing(
        &self,
        params: PairingStartParams,
        lan_addresses: Vec<String>,
    ) -> Result<PairingStartResult, PairingManagerError> {
        let ttl_secs = params.ttl_seconds.unwrap_or(PAIRING_DEFAULT_TTL_SECS);
        if ttl_secs == 0 {
            return Err(PairingManagerError::InvalidTtl);
        }

        let now_ms = Utc::now().timestamp_millis();
        let ttl_ms = i64::try_from(ttl_secs)
            .ok()
            .and_then(|s| s.checked_mul(1_000))
            .ok_or(PairingManagerError::InvalidTtl)?;
        let expires_at_ms = now_ms
            .checked_add(ttl_ms)
            .ok_or(PairingManagerError::InvalidTtl)?;
        let expires_at_instant = Instant::now() + Duration::from_secs(ttl_secs);

        let host_key = self.device_store.host_public_key().to_base64url();
        let host_name = self.device_store.host_name();
        let relay = self.device_store.relay_credentials();
        let secret = generate_pairing_secret();

        let (payload_json, pairing_uri) = match params.role {
            DeviceRole::Mobile => {
                let relay = relay.ok_or(PairingManagerError::RelayRequiredForMobile)?;
                let payload = MobilePairPayload {
                    kind: MOBILE_PAIR_TYPE.to_owned(),
                    version: PAIRING_PAYLOAD_VERSION,
                    relay_url: relay.url,
                    relay_token: (*relay.token).clone(),
                    host_key,
                    host_name,
                    secret: (*secret).clone(),
                    expires_at: expires_at_ms,
                };
                payload.validate(Some(now_ms), self.allow_insecure_loopback)?;
                let json = serde_json::to_string(&payload)
                    .map_err(|err| PairingError::InvalidJson(err.to_string()))?;
                (json, None)
            }
            DeviceRole::Desktop => {
                let (relay_url, relay_token) = match relay {
                    Some(creds) => (Some(creds.url), Some((*creds.token).clone())),
                    None => (None, None),
                };
                let payload = DesktopPairPayload {
                    kind: DESKTOP_PAIR_TYPE.to_owned(),
                    version: PAIRING_PAYLOAD_VERSION,
                    relay_url,
                    relay_token,
                    lan_addresses,
                    host_key,
                    host_name,
                    secret: (*secret).clone(),
                    expires_at: expires_at_ms,
                };
                payload.validate(Some(now_ms), self.allow_insecure_loopback)?;
                let json = serde_json::to_string(&payload)
                    .map_err(|err| PairingError::InvalidJson(err.to_string()))?;
                let uri = payload.to_uri()?;
                (json, Some(uri))
            }
        };

        let session_id = Uuid::new_v4().to_string();
        let new_session = ActivePairingSession {
            session_id: session_id.clone(),
            role: params.role,
            secret,
            expires_at_ms,
            expires_at_instant,
            stage: HandshakeStage::Handshake,
            candidate: None,
        };
        let view = new_session.to_view();

        {
            let mut guard = self.write_active();
            if let Some(mut previous) = guard.take() {
                previous.reject_candidate("pairing session superseded");
            }
            *guard = Some(new_session);
        }
        self.publish_view(view);

        Ok(PairingStartResult {
            session_id,
            role: params.role,
            expires_at: expires_at_ms,
            payload_json,
            pairing_uri,
        })
    }

    /// Cancels the active pairing session (optionally matching `session_id`) and rejects any
    /// waiting peer with `device.rejected`.
    pub fn cancel_pairing(
        &self,
        params: PairingCancelParams,
    ) -> Result<PairingCancelResult, PairingManagerError> {
        let cancelled = {
            let mut guard = self.write_active();
            self.purge_expired_locked(&mut guard);
            match guard.as_ref() {
                None => false,
                Some(session) => {
                    if let Some(expected_id) = &params.session_id
                        && expected_id != &session.session_id
                    {
                        return Err(PairingManagerError::SessionIdMismatch);
                    }
                    if let Some(mut removed) = guard.take() {
                        removed.reject_candidate("pairing cancelled");
                    }
                    true
                }
            }
        };
        if cancelled {
            self.publish_view(inactive_view());
        }
        Ok(PairingCancelResult { cancelled })
    }

    /// Verifies the operator-supplied 6-digit verification code in constant time, persists the
    /// newly paired device, and wakes the waiting session to emit `device.approved`.
    ///
    /// On verification code mismatch, fails closed by rejecting the pending peer and clearing
    /// the invitation to prevent brute-force guessing.
    pub fn confirm_pairing(
        &self,
        params: PairingConfirmParams,
    ) -> Result<PairingConfirmResult, PairingManagerError> {
        let provided_code = params.verification_code.trim();
        let mut guard = self.write_active();
        if let Some(session) = guard.as_ref()
            && session.is_expired()
        {
            if let Some(mut expired) = guard.take() {
                expired.reject_candidate("pairing expired");
            }
            drop(guard);
            self.publish_view(inactive_view());
            return Err(PairingManagerError::Expired);
        }

        let Some(session) = guard.as_mut() else {
            return Err(PairingManagerError::NoActiveSession);
        };

        if let Some(expected_id) = &params.session_id
            && expected_id != &session.session_id
        {
            return Err(PairingManagerError::SessionIdMismatch);
        }

        if session.stage != HandshakeStage::Approval {
            return Err(PairingManagerError::NotAwaitingApproval {
                stage: session.stage,
            });
        }

        let expected_code = session
            .candidate
            .as_ref()
            .and_then(|c| c.verification_code.as_deref())
            .ok_or(PairingManagerError::NotAwaitingApproval {
                stage: session.stage,
            })?;

        let valid_format =
            provided_code.len() == 6 && provided_code.bytes().all(|b| b.is_ascii_digit());
        let code_matches = valid_format
            && constant_time_eq_sha256(expected_code.as_bytes(), provided_code.as_bytes());
        if !code_matches {
            if let Some(mut rejected) = guard.take() {
                rejected.reject_candidate("verification code mismatch");
            }
            drop(guard);
            self.publish_view(inactive_view());
            return Err(PairingManagerError::VerificationCodeMismatch);
        }

        let Some(mut completed) = guard.take() else {
            return Err(PairingManagerError::NoActiveSession);
        };
        drop(guard);
        self.publish_view(inactive_view());

        let Some(mut candidate) = completed.candidate.take() else {
            return Err(PairingManagerError::AttemptStale);
        };

        let relay_revision_opt = self
            .device_store
            .relay_credentials()
            .map(|c| c.relay_revision);
        let relay_revision_wire = relay_revision_opt.clone().unwrap_or_default();

        let summary = match self.device_store.upsert_paired_device(
            candidate.peer_public_key,
            candidate.device_name,
            candidate.role,
            candidate.platform,
            relay_revision_opt,
        ) {
            Ok(summary) => summary,
            Err(err) => {
                if let Some(tx) = candidate.decision_tx.take()
                    && tx
                        .send(PairingDecision::Rejected {
                            reason: err.to_string(),
                        })
                        .is_err()
                {
                    debug!("pairing candidate receiver dropped before store error delivery");
                }
                return Err(PairingManagerError::DeviceStore(err));
            }
        };

        if let Some(tx) = candidate.decision_tx.take()
            && tx
                .send(PairingDecision::Approved {
                    device: summary.clone(),
                    relay_revision: relay_revision_wire,
                })
                .is_err()
        {
            debug!("peer disconnected before receiving device.approved");
        }

        Ok(PairingConfirmResult {
            approved: true,
            device: Some(summary),
        })
    }

    /// Validates an incoming Noise IK msg 0 `device.pair` / `device.updateRelay` payload against
    /// all security policies and reserves the active pairing invitation for this connection.
    pub fn reserve_attempt(
        self: &Arc<Self>,
        req: IncomingPairingRequest,
    ) -> Result<PairingAttemptLease, PairingManagerError> {
        if req.peer_public_key == self.device_store.host_public_key() {
            return Err(PairingManagerError::Protocol(
                PairingError::SelfConnectionForbidden,
            ));
        }

        let trimmed_name = req.device_name.trim();
        if trimmed_name.is_empty() || trimmed_name.chars().count() > MAX_DEVICE_NAME_CHARS {
            return Err(PairingManagerError::InvalidDeviceName);
        }

        let existing_device = self
            .device_store
            .get_device_by_public_key(&req.peer_public_key);
        if req.is_relay_update && existing_device.is_none() {
            return Err(PairingManagerError::UnknownDeviceForRelayUpdate);
        }

        let mut guard = self.write_active();
        if let Some(session) = guard.as_ref()
            && session.is_expired()
        {
            if let Some(mut expired) = guard.take() {
                expired.reject_candidate("pairing expired");
            }
            drop(guard);
            self.publish_view(inactive_view());
            return Err(PairingManagerError::Expired);
        }

        let Some(session) = guard.as_mut() else {
            return Err(PairingManagerError::NoActiveSession);
        };
        if session.candidate.is_some() {
            return Err(PairingManagerError::SessionBusy);
        }

        let security_ctx = PairingSecurityContext {
            host_public_key: self.device_store.host_public_key(),
            peer_public_key: req.peer_public_key,
            channel: req.channel,
            expected_role: session.role,
            expected_secret: &session.secret,
            existing_device_role: existing_device.as_ref().map(|d| d.role),
        };
        validate_pairing_request(&security_ctx, req.role, req.platform, &req.secret)?;

        let attempt_id = Uuid::new_v4();
        session.candidate = Some(PendingCandidate {
            attempt_id,
            peer_public_key: req.peer_public_key,
            device_name: trimmed_name.to_owned(),
            role: req.role,
            platform: req.platform,
            verification_code: None,
            decision_tx: None,
        });

        let lease = PairingAttemptLease {
            manager: Arc::clone(self),
            session_id: session.session_id.clone(),
            attempt_id,
            expires_at: session.expires_at_instant,
            role: req.role,
            disarmed: false,
        };
        let view = session.to_view();
        drop(guard);
        self.publish_view(view);
        Ok(lease)
    }

    fn enter_proof(
        &self,
        session_id: &str,
        attempt_id: Uuid,
        verification_code: String,
    ) -> Result<(), PairingManagerError> {
        let view = {
            let mut guard = self.write_active();
            if let Some(session) = guard.as_ref()
                && session.is_expired()
            {
                if let Some(mut expired) = guard.take() {
                    expired.reject_candidate("pairing expired");
                }
                drop(guard);
                self.publish_view(inactive_view());
                return Err(PairingManagerError::Expired);
            }
            let Some(session) = guard.as_mut() else {
                return Err(PairingManagerError::AttemptStale);
            };
            if session.session_id != session_id {
                return Err(PairingManagerError::AttemptStale);
            }
            let Some(candidate) = session.candidate.as_mut() else {
                return Err(PairingManagerError::AttemptStale);
            };
            if candidate.attempt_id != attempt_id {
                return Err(PairingManagerError::AttemptStale);
            }
            candidate.verification_code = Some(verification_code);
            session.stage = HandshakeStage::Proof;
            session.to_view()
        };
        self.publish_view(view);
        Ok(())
    }

    fn enter_approval(
        &self,
        session_id: &str,
        attempt_id: Uuid,
    ) -> Result<oneshot::Receiver<PairingDecision>, PairingManagerError> {
        let (tx, rx) = oneshot::channel();
        let view = {
            let mut guard = self.write_active();
            if let Some(session) = guard.as_ref()
                && session.is_expired()
            {
                if let Some(mut expired) = guard.take() {
                    expired.reject_candidate("pairing expired");
                }
                drop(guard);
                self.publish_view(inactive_view());
                return Err(PairingManagerError::Expired);
            }
            let Some(session) = guard.as_mut() else {
                return Err(PairingManagerError::AttemptStale);
            };
            if session.session_id != session_id {
                return Err(PairingManagerError::AttemptStale);
            }
            let Some(candidate) = session.candidate.as_mut() else {
                return Err(PairingManagerError::AttemptStale);
            };
            if candidate.attempt_id != attempt_id {
                return Err(PairingManagerError::AttemptStale);
            }
            candidate.decision_tx = Some(tx);
            session.stage = HandshakeStage::Approval;
            session.to_view()
        };
        self.publish_view(view);
        Ok(rx)
    }

    fn release_attempt(&self, session_id: &str, attempt_id: Uuid) {
        let maybe_view = {
            let mut guard = self.write_active();
            self.purge_expired_locked(&mut guard);
            match guard.as_mut() {
                Some(session) if session.session_id == session_id => {
                    let matches = session
                        .candidate
                        .as_ref()
                        .is_some_and(|c| c.attempt_id == attempt_id);
                    if matches {
                        session.candidate = None;
                        session.stage = HandshakeStage::Handshake;
                        Some(session.to_view())
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some(view) = maybe_view {
            self.publish_view(view);
        }
    }

    fn purge_expired_locked(&self, guard: &mut Option<ActivePairingSession>) {
        if let Some(session) = guard.as_ref()
            && session.is_expired()
            && let Some(mut expired) = guard.take()
        {
            expired.reject_candidate("pairing expired");
        }
    }

    fn publish_view(&self, view: PairingViewResult) {
        let _previous = self.view_tx.send_replace(view);
    }

    fn write_active(&self) -> std::sync::RwLockWriteGuard<'_, Option<ActivePairingSession>> {
        self.active
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn inactive_view() -> PairingViewResult {
    PairingViewResult {
        active: false,
        session_id: None,
        role: None,
        stage: None,
        verification_code: None,
        device_name: None,
        expires_at: None,
    }
}
