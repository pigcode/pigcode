//! Pairing payloads, five-stage handshake frames, version negotiation, and role security checks.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use rand::rngs::OsRng;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;
use url::Url;
use zeroize::Zeroizing;

use crate::domain::{DeviceId, DevicePlatform, DeviceRole, HostId};
use crate::noise::{
    StaticPublicKey, constant_time_eq_sha256, decode_base64url_32, encode_base64url_32,
};
use crate::relay::{RelayUrlError, normalize_relay_url};
use crate::{MAX_PROTOCOL_VERSION, MIN_PROTOCOL_VERSION};

/// Pairing payload schema version.
pub const PAIRING_PAYLOAD_VERSION: u32 = 1;

/// Maximum UTF-8 JSON size for a Mobile QR pairing payload (QR Version 40-L binary limit).
pub const MOBILE_QR_MAX_BYTES: usize = 2_953;

/// Default pairing invitation lifetime in seconds.
pub const PAIRING_DEFAULT_TTL_SECS: u64 = 180;

/// Maximum time allowed for each handshake/hello step in seconds.
pub const HANDSHAKE_STEP_TIMEOUT_SECS: u64 = 10;

/// Type tag for Mobile pairing QR payloads.
pub const MOBILE_PAIR_TYPE: &str = "pigcode.mobilePair";

/// Type tag for Desktop pairing payloads.
pub const DESKTOP_PAIR_TYPE: &str = "pigcode.desktopPair";

/// URI scheme prefix for encoded Desktop pairing tokens (`pigcode://pair?v=1&d=<b64url>`).
pub const DESKTOP_PAIR_URI_PREFIX: &str = "pigcode://pair";

/// Five-stage encrypted connection lifecycle prior to entering JSON-RPC 2.0 `ready` state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum HandshakeStage {
    Handshake,
    Proof,
    Approval,
    Hello,
    Ready,
}

/// Underlying transport channel over which a peer connects to a Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TransportChannel {
    Relay,
    Lan,
}

/// Mobile QR pairing payload (requires relay URL + token; LAN-only mobile pairing is forbidden).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MobilePairPayload {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub relay_url: String,
    pub relay_token: String,
    pub host_key: String,
    pub host_name: String,
    pub secret: String,
    pub expires_at: i64,
}

impl MobilePairPayload {
    /// Validates all fields, encoding formats, QR payload size ceiling, and optional expiration.
    pub fn validate(
        &self,
        now_ms: Option<i64>,
        allow_insecure_loopback: bool,
    ) -> Result<(), PairingError> {
        if self.kind != MOBILE_PAIR_TYPE {
            return Err(PairingError::InvalidPayloadType {
                expected: MOBILE_PAIR_TYPE,
                actual: self.kind.clone(),
            });
        }
        if self.version != PAIRING_PAYLOAD_VERSION {
            return Err(PairingError::UnsupportedVersion(self.version));
        }
        let _ = normalize_relay_url(&self.relay_url, allow_insecure_loopback)?;
        if self.relay_token.trim().is_empty() {
            return Err(PairingError::EmptyField("relayToken"));
        }
        let _ = StaticPublicKey::from_base64url(&self.host_key)
            .map_err(|_| PairingError::InvalidHostKey)?;
        if self.host_name.trim().is_empty() {
            return Err(PairingError::EmptyField("hostName"));
        }
        let _ = decode_base64url_32(&self.secret).map_err(|_| PairingError::InvalidSecretFormat)?;
        if let Some(now) = now_ms
            && self.expires_at <= now
        {
            return Err(PairingError::Expired);
        }
        let encoded_len = serde_json::to_vec(self)
            .map_err(|err| PairingError::InvalidJson(err.to_string()))?
            .len();
        if encoded_len > MOBILE_QR_MAX_BYTES {
            return Err(PairingError::QrPayloadTooLarge {
                len: encoded_len,
                max: MOBILE_QR_MAX_BYTES,
            });
        }
        Ok(())
    }
}

/// Desktop pairing payload (supports Relay, LAN-only, or both; encoded as `pigcode://pair?...` or JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DesktopPairPayload {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan_addresses: Vec<String>,
    pub host_key: String,
    pub host_name: String,
    pub secret: String,
    pub expires_at: i64,
}

impl DesktopPairPayload {
    /// Encodes the payload into `pigcode://pair?v=1&d=<base64url(json)>`.
    pub fn to_uri(&self) -> Result<String, PairingError> {
        let json =
            serde_json::to_vec(self).map_err(|err| PairingError::InvalidJson(err.to_string()))?;
        let encoded = URL_SAFE_NO_PAD.encode(json);
        Ok(format!(
            "{DESKTOP_PAIR_URI_PREFIX}?v={}&d={encoded}",
            self.version
        ))
    }

    /// Parses either a `pigcode://pair?v=1&d=<base64url>` URI or a raw JSON payload string.
    pub fn from_uri_or_json(input: &str) -> Result<Self, PairingError> {
        let trimmed = input.trim();
        if trimmed.starts_with('{') {
            return serde_json::from_str(trimmed)
                .map_err(|err| PairingError::InvalidJson(err.to_string()));
        }
        let url = Url::parse(trimmed).map_err(|_| PairingError::InvalidPairingUri)?;
        if url.scheme() != "pigcode" || url.host_str() != Some("pair") {
            return Err(PairingError::InvalidPairingUri);
        }
        let mut version_param: Option<u32> = None;
        let mut data_param: Option<String> = None;
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "v" => {
                    version_param = Some(
                        v.parse::<u32>()
                            .map_err(|_| PairingError::InvalidPairingUri)?,
                    );
                }
                "d" => {
                    data_param = Some(v.into_owned());
                }
                _ => {}
            }
        }
        let version = version_param.ok_or(PairingError::InvalidPairingUri)?;
        if version != PAIRING_PAYLOAD_VERSION {
            return Err(PairingError::UnsupportedVersion(version));
        }
        let encoded = data_param.ok_or(PairingError::InvalidPairingUri)?;
        let decoded = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| PairingError::InvalidPairingUri)?;
        serde_json::from_slice(&decoded).map_err(|err| PairingError::InvalidJson(err.to_string()))
    }

    /// Validates all fields, transport reachability, key/secret formats, and optional expiration.
    pub fn validate(
        &self,
        now_ms: Option<i64>,
        allow_insecure_loopback: bool,
    ) -> Result<(), PairingError> {
        if self.kind != DESKTOP_PAIR_TYPE {
            return Err(PairingError::InvalidPayloadType {
                expected: DESKTOP_PAIR_TYPE,
                actual: self.kind.clone(),
            });
        }
        if self.version != PAIRING_PAYLOAD_VERSION {
            return Err(PairingError::UnsupportedVersion(self.version));
        }

        let has_relay = match (&self.relay_url, &self.relay_token) {
            (Some(url), Some(token)) => {
                let _ = normalize_relay_url(url, allow_insecure_loopback)?;
                if token.trim().is_empty() {
                    return Err(PairingError::EmptyField("relayToken"));
                }
                true
            }
            (None, None) => false,
            _ => return Err(PairingError::IncompleteRelayConfig),
        };

        for addr in &self.lan_addresses {
            let parsed =
                Url::parse(addr).map_err(|_| PairingError::InvalidLanAddress(addr.clone()))?;
            if parsed.scheme() != "ws" || parsed.host().is_none() || parsed.path() != "/ws" {
                return Err(PairingError::InvalidLanAddress(addr.clone()));
            }
        }

        if !has_relay && self.lan_addresses.is_empty() {
            return Err(PairingError::NoTransportEndpoint);
        }

        let _ = StaticPublicKey::from_base64url(&self.host_key)
            .map_err(|_| PairingError::InvalidHostKey)?;
        if self.host_name.trim().is_empty() {
            return Err(PairingError::EmptyField("hostName"));
        }
        let _ = decode_base64url_32(&self.secret).map_err(|_| PairingError::InvalidSecretFormat)?;
        if let Some(now) = now_ms
            && self.expires_at <= now
        {
            return Err(PairingError::Expired);
        }
        Ok(())
    }
}

/// Generates a cryptographically random 32-byte pairing secret encoded as 43-char base64url.
#[must_use]
pub fn generate_pairing_secret() -> Zeroizing<String> {
    let mut raw = [0u8; 32];
    OsRng.fill_bytes(&mut raw);
    Zeroizing::new(encode_base64url_32(&raw))
}

/// Encrypted payload carried inside Noise IK handshake msg 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum NoiseMsg0Payload {
    #[serde(rename = "device.pair")]
    DevicePair {
        device_name: String,
        role: DeviceRole,
        platform: DevicePlatform,
        secret: String,
    },
    #[serde(rename = "device.updateRelay")]
    DeviceUpdateRelay {
        device_name: String,
        role: DeviceRole,
        platform: DevicePlatform,
        secret: String,
    },
    #[serde(rename = "device.connect")]
    DeviceConnect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revocation_notice: Option<bool>,
    },
}

/// Optional encrypted payload carried inside Noise IK handshake msg 1 (empty on normal accept).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum NoiseMsg1Payload {
    #[serde(rename = "device.revoked")]
    DeviceRevoked,
}

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

/// Encrypted pre-ready control frames exchanged during `proof -> approval -> hello`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum HandshakeControlFrame {
    #[serde(rename = "device.confirm")]
    DeviceConfirm,
    #[serde(rename = "device.check")]
    DeviceCheck,
    #[serde(rename = "device.approved")]
    DeviceApproved {
        host_id: HostId,
        host_name: String,
        relay_revision: String,
    },
    #[serde(rename = "device.rejected")]
    DeviceRejected {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename = "device.revoked")]
    DeviceRevoked,
    #[serde(rename = "session.hello")]
    SessionHello {
        min_version: u32,
        max_version: u32,
        role: DeviceRole,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    #[serde(rename = "session.welcome")]
    SessionWelcome {
        version: u32,
        host_id: HostId,
        host_name: String,
        device_id: DeviceId,
        runtime: String,
        role: DeviceRole,
        #[serde(default)]
        capabilities: Vec<String>,
        #[serde(default)]
        lan_addresses: Vec<String>,
        #[serde(default = "default_empty_object")]
        extensions: Value,
    },
    #[serde(rename = "session.incompatible")]
    SessionIncompatible { min_version: u32, max_version: u32 },
}

/// Negotiates the highest mutually supported protocol version, or `None` if ranges do not overlap.
#[must_use]
pub fn negotiate_protocol_version(peer_min: u32, peer_max: u32) -> Option<u32> {
    if peer_min > peer_max {
        return None;
    }
    let low = peer_min.max(MIN_PROTOCOL_VERSION);
    let high = peer_max.min(MAX_PROTOCOL_VERSION);
    (low <= high).then_some(high)
}

/// Context passed into [`validate_pairing_request`] for constant-time and role-boundary checks.
#[derive(Debug, Clone, Copy)]
pub struct PairingSecurityContext<'a> {
    pub host_public_key: StaticPublicKey,
    pub peer_public_key: StaticPublicKey,
    pub channel: TransportChannel,
    pub expected_role: DeviceRole,
    pub expected_secret: &'a str,
    pub existing_device_role: Option<DeviceRole>,
}

/// Validates role/platform matching, self-connection prohibition, Mobile LAN prohibition,
/// cross-role escalation prohibition, and constant-time secret verification.
pub fn validate_pairing_request(
    ctx: &PairingSecurityContext<'_>,
    requested_role: DeviceRole,
    platform: DevicePlatform,
    provided_secret: &str,
) -> Result<(), PairingError> {
    if ctx.peer_public_key == ctx.host_public_key {
        return Err(PairingError::SelfConnectionForbidden);
    }
    if requested_role != ctx.expected_role {
        return Err(PairingError::RoleMismatch {
            expected: ctx.expected_role,
            actual: requested_role,
        });
    }
    if !requested_role.allows_platform(platform) {
        return Err(PairingError::PlatformRoleMismatch {
            role: requested_role,
            platform,
        });
    }
    if ctx.channel == TransportChannel::Lan && !requested_role.allows_lan_pairing() {
        return Err(PairingError::MobileLanPairingForbidden);
    }
    if let Some(existing_role) = ctx.existing_device_role {
        validate_existing_device_role(existing_role, requested_role)?;
    }
    let expected_bytes =
        decode_base64url_32(ctx.expected_secret).map_err(|_| PairingError::InvalidSecretFormat)?;
    let provided_bytes =
        decode_base64url_32(provided_secret).map_err(|_| PairingError::SecretMismatch)?;
    if !constant_time_eq_sha256(&expected_bytes, &provided_bytes) {
        return Err(PairingError::SecretMismatch);
    }
    Ok(())
}

/// Prevents a previously paired device from escalating or changing its role without revocation.
pub fn validate_existing_device_role(
    existing_role: DeviceRole,
    requested_role: DeviceRole,
) -> Result<(), PairingError> {
    if existing_role == DeviceRole::Mobile && requested_role == DeviceRole::Desktop {
        return Err(PairingError::CrossRoleUpgradeForbidden);
    }
    if existing_role != requested_role {
        return Err(PairingError::RoleMismatch {
            expected: existing_role,
            actual: requested_role,
        });
    }
    Ok(())
}

/// Errors produced during pairing payload parsing, validation, or role security checks.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PairingError {
    #[error("invalid pairing payload type: expected \"{expected}\", got \"{actual}\"")]
    InvalidPayloadType {
        expected: &'static str,
        actual: String,
    },
    #[error("unsupported pairing payload version: {0}")]
    UnsupportedVersion(u32),
    #[error("pairing payload field `{0}` must not be empty")]
    EmptyField(&'static str),
    #[error("invalid hostKey: expected 43-char unpadded base64url X25519 public key")]
    InvalidHostKey,
    #[error("invalid pairing secret format: expected 43-char unpadded base64url 32-byte secret")]
    InvalidSecretFormat,
    #[error("pairing payload has expired")]
    Expired,
    #[error("mobile QR payload length {len} exceeds maximum {max} bytes")]
    QrPayloadTooLarge { len: usize, max: usize },
    #[error("desktop pairing payload must include both relayUrl and relayToken when using relay")]
    IncompleteRelayConfig,
    #[error("invalid LAN WebSocket address: {0}")]
    InvalidLanAddress(String),
    #[error("desktop pairing payload must provide at least a relay or one LAN address")]
    NoTransportEndpoint,
    #[error("invalid pigcode://pair URI")]
    InvalidPairingUri,
    #[error("invalid pairing JSON: {0}")]
    InvalidJson(String),
    #[error("invalid relay URL: {0}")]
    RelayUrl(#[from] RelayUrlError),
    #[error("host cannot pair with its own public key")]
    SelfConnectionForbidden,
    #[error("mobile pairing and relay updates are forbidden over LAN")]
    MobileLanPairingForbidden,
    #[error("pairing role mismatch: expected {expected:?}, got {actual:?}")]
    RoleMismatch {
        expected: DeviceRole,
        actual: DeviceRole,
    },
    #[error("platform {platform:?} is not permitted for role {role:?}")]
    PlatformRoleMismatch {
        role: DeviceRole,
        platform: DevicePlatform,
    },
    #[error("cannot upgrade an existing mobile device to desktop role; revoke and re-pair")]
    CrossRoleUpgradeForbidden,
    #[error("pairing secret verification failed")]
    SecretMismatch,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::noise::StaticKeypair;

    #[test]
    fn mobile_and_desktop_payload_validation_and_uri_roundtrip() {
        let host = StaticKeypair::generate().expect("host kp");
        let secret = generate_pairing_secret();

        let mobile = MobilePairPayload {
            kind: MOBILE_PAIR_TYPE.to_owned(),
            version: PAIRING_PAYLOAD_VERSION,
            relay_url: "wss://relay.example.com/ws/v1/connect".to_owned(),
            relay_token: "tok_abc123".to_owned(),
            host_key: host.public.to_base64url(),
            host_name: "MacBook Pro".to_owned(),
            secret: secret.to_string(),
            expires_at: 1_796_023_000_000,
        };
        mobile
            .validate(Some(1_796_022_900_000), false)
            .expect("valid mobile payload");
        assert!(matches!(
            mobile.validate(Some(1_796_023_000_000), false),
            Err(PairingError::Expired)
        ));

        let desktop = DesktopPairPayload {
            kind: DESKTOP_PAIR_TYPE.to_owned(),
            version: PAIRING_PAYLOAD_VERSION,
            relay_url: None,
            relay_token: None,
            lan_addresses: vec!["ws://192.168.1.20:39871/ws".to_owned()],
            host_key: host.public.to_base64url(),
            host_name: "Linux Build Host".to_owned(),
            secret: secret.to_string(),
            expires_at: 1_796_023_000_000,
        };
        desktop
            .validate(Some(1_796_022_900_000), false)
            .expect("LAN-only desktop payload is valid");

        let uri = desktop.to_uri().expect("encode URI");
        assert!(uri.starts_with("pigcode://pair?v=1&d="));
        let parsed_uri = DesktopPairPayload::from_uri_or_json(&uri).expect("decode URI");
        assert_eq!(parsed_uri, desktop);

        let raw_json = serde_json::to_string(&desktop).expect("encode json");
        let parsed_json = DesktopPairPayload::from_uri_or_json(&raw_json).expect("decode json");
        assert_eq!(parsed_json, desktop);
    }

    #[test]
    fn pairing_security_checks_enforce_role_platform_lan_and_upgrade_rules() {
        let host = StaticKeypair::generate().expect("host kp");
        let peer = StaticKeypair::generate().expect("peer kp");
        let secret = generate_pairing_secret();
        let wrong_secret = generate_pairing_secret();

        let base_mobile = PairingSecurityContext {
            host_public_key: host.public,
            peer_public_key: peer.public,
            channel: TransportChannel::Relay,
            expected_role: DeviceRole::Mobile,
            expected_secret: &secret,
            existing_device_role: None,
        };
        validate_pairing_request(
            &base_mobile,
            DeviceRole::Mobile,
            DevicePlatform::Ios,
            &secret,
        )
        .expect("mobile over relay ok");

        // Mobile pairing over LAN must be rejected.
        let mobile_lan = PairingSecurityContext {
            channel: TransportChannel::Lan,
            ..base_mobile
        };
        assert!(matches!(
            validate_pairing_request(
                &mobile_lan,
                DeviceRole::Mobile,
                DevicePlatform::Ios,
                &secret
            ),
            Err(PairingError::MobileLanPairingForbidden)
        ));

        // Platform / role mismatch must be rejected.
        assert!(matches!(
            validate_pairing_request(
                &base_mobile,
                DeviceRole::Mobile,
                DevicePlatform::Macos,
                &secret
            ),
            Err(PairingError::PlatformRoleMismatch { .. })
        ));

        // Self-connection must be rejected.
        let self_ctx = PairingSecurityContext {
            peer_public_key: host.public,
            ..base_mobile
        };
        assert!(matches!(
            validate_pairing_request(&self_ctx, DeviceRole::Mobile, DevicePlatform::Ios, &secret),
            Err(PairingError::SelfConnectionForbidden)
        ));

        // Cross-role upgrade (Mobile -> Desktop) must be rejected.
        let upgrade_ctx = PairingSecurityContext {
            channel: TransportChannel::Lan,
            expected_role: DeviceRole::Desktop,
            existing_device_role: Some(DeviceRole::Mobile),
            ..base_mobile
        };
        assert!(matches!(
            validate_pairing_request(
                &upgrade_ctx,
                DeviceRole::Desktop,
                DevicePlatform::Macos,
                &secret
            ),
            Err(PairingError::CrossRoleUpgradeForbidden)
        ));

        // Secret mismatch must be rejected.
        assert!(matches!(
            validate_pairing_request(
                &base_mobile,
                DeviceRole::Mobile,
                DevicePlatform::Android,
                &wrong_secret
            ),
            Err(PairingError::SecretMismatch)
        ));
    }

    #[test]
    fn handshake_control_frames_and_version_negotiation_work() {
        assert_eq!(negotiate_protocol_version(1, 1), Some(1));
        assert_eq!(negotiate_protocol_version(1, 3), Some(1));
        assert_eq!(negotiate_protocol_version(2, 3), None);
        assert_eq!(negotiate_protocol_version(2, 1), None);

        let welcome = HandshakeControlFrame::SessionWelcome {
            version: 1,
            host_id: HostId("a".repeat(64)),
            host_name: "MacBook Pro".to_owned(),
            device_id: DeviceId("b".repeat(64)),
            runtime: "headless".to_owned(),
            role: DeviceRole::Mobile,
            capabilities: vec!["status".to_owned()],
            lan_addresses: vec!["ws://192.168.1.20:39871/ws".to_owned()],
            extensions: default_empty_object(),
        };
        let encoded = serde_json::to_string(&welcome).expect("serialize welcome");
        assert!(encoded.contains("\"type\":\"session.welcome\""));
        assert!(encoded.contains("\"hostId\""));
        assert!(encoded.contains("\"lanAddresses\""));
        let decoded: HandshakeControlFrame =
            serde_json::from_str(&encoded).expect("deserialize welcome");
        assert_eq!(decoded, welcome);
    }
}
