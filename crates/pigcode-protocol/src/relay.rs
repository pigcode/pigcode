//! Pure Rust blind Relay v1 wire contract, 4-byte session binary framing, and APNs extension slots.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use url::{Host, Url};

use crate::MAX_NOISE_CIPHERTEXT_BYTES;
use crate::domain::HostId;

/// Relay wire protocol major version.
pub const RELAY_PROTOCOL_VERSION: u32 = 1;

/// Default local listen port for `pigcode-relay`.
pub const RELAY_DEFAULT_PORT: u16 = 18765;

/// Canonical WebSocket endpoint path for Relay v1.
pub const RELAY_WS_PATH: &str = "/ws/v1/connect";

/// Unauthenticated health check HTTP path for Relay v1.
pub const RELAY_HEALTH_PATH: &str = "/healthz";

/// Timeout (seconds) for receiving the initial routing text frame after WS upgrade.
pub const RELAY_FIRST_FRAME_TIMEOUT_SECS: u64 = 5;

/// Maximum UTF-8 byte length of a JSON control text frame on Relay v1.
pub const RELAY_MAX_CONTROL_FRAME_BYTES: usize = 8_192;

/// Default heartbeat interval in seconds advertised on `relay.result`.
pub const RELAY_HEARTBEAT_SECONDS: u32 = 25;

/// Heartbeat liveness timeout in seconds before closing a stale connection.
pub const RELAY_HEARTBEAT_TIMEOUT_SECONDS: u32 = 50;

/// Maximum concurrent peer connections per registered host.
pub const RELAY_MAX_PEERS_PER_HOST: usize = 32;

/// Maximum concurrent online-status watchers per host.
pub const RELAY_MAX_WATCHERS_PER_HOST: usize = 32;

/// Size in bytes of the BigEndian `u32` session header on Host <-> Relay binary frames.
pub const RELAY_SESSION_PREFIX_BYTES: usize = 4;

/// Maximum binary frame length on the Host <-> Relay WebSocket (`4B session + 65_535B ciphertext`).
pub const RELAY_MAX_HOST_BINARY_FRAME_BYTES: usize =
    RELAY_SESSION_PREFIX_BYTES + MAX_NOISE_CIPHERTEXT_BYTES;

/// Relay capability string for online-status watching (`relay.watch` / `relay.status`).
pub const RELAY_CAPABILITY_STATUS: &str = "status";

/// Relay capability string reserved for future APNs push delivery (not active in M1).
pub const RELAY_CAPABILITY_APNS: &str = "apns";

/// Response body returned by `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayHealthResponse {
    pub status: String,
    pub version: u32,
}

/// Probe result status returned by `relay.probeResult`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayProbeStatus {
    Ok,
    TokenRejected,
    Incompatible,
}

/// Admission / registration result status returned by `relay.result`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayResultStatus {
    Ok,
    Offline,
    Busy,
    TokenRejected,
    Incompatible,
    InvalidRequest,
}

/// Explicit graceful lifecycle transition reported by a Host via `relay.hostState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayHostLifecycleState {
    Sleeping,
    Exited,
    Restarting,
}

/// Full host availability state pushed to `relay.watch` subscribers via `relay.status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayHostStatusState {
    Online,
    Offline,
    Sleeping,
    Exited,
    Restarting,
}

/// Reserved APNs delivery environment identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayApnsEnvironment {
    Sandbox,
    Production,
}

/// Reserved APNs extension metadata negotiated inside `relay.result.extensions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayApnsExtension {
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<RelayApnsEnvironment>>,
}

/// Extensible capability container returned on `relay.result` for Host registration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RelayExtensions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apns: Option<RelayApnsExtension>,
}

/// Status returned by reserved `relay.pushResult` frames (M1 always reports `disabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum RelayPushStatus {
    Disabled,
    Accepted,
    Rejected,
}

/// JSON text control frames exchanged over `GET /ws/v1/connect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
pub enum RelayControlFrame {
    #[serde(rename = "relay.probe")]
    Probe { version: u32, token: String },
    #[serde(rename = "relay.probeResult")]
    ProbeResult {
        version: u32,
        status: RelayProbeStatus,
    },
    #[serde(rename = "relay.host")]
    Host {
        version: u32,
        token: String,
        host_id: HostId,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        capabilities: Vec<String>,
    },
    #[serde(rename = "relay.peer")]
    Peer {
        version: u32,
        token: String,
        host_id: HostId,
    },
    #[serde(rename = "relay.watch")]
    Watch {
        version: u32,
        token: String,
        host_id: HostId,
    },
    #[serde(rename = "relay.result")]
    Result {
        version: u32,
        status: RelayResultStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        heartbeat_seconds: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capabilities: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extensions: Option<RelayExtensions>,
    },
    #[serde(rename = "relay.open")]
    Open { session: u32 },
    #[serde(rename = "relay.close")]
    Close { session: u32 },
    #[serde(rename = "relay.ping")]
    Ping,
    #[serde(rename = "relay.pong")]
    Pong,
    #[serde(rename = "relay.hostState")]
    HostState { state: RelayHostLifecycleState },
    #[serde(rename = "relay.status")]
    Status {
        host_id: HostId,
        state: RelayHostStatusState,
        last_online_at: Option<i64>,
    },
    /// Reserved APNs push request slot (M1 relay responds with `relay.pushResult { status: "disabled" }`).
    #[serde(rename = "relay.push")]
    Push {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        public_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notification: Option<Value>,
    },
    /// Reserved APNs push response slot.
    #[serde(rename = "relay.pushResult")]
    PushResult {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        status: RelayPushStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// Reserved APNs invalid-token feedback slot.
    #[serde(rename = "relay.pushInvalid")]
    PushInvalid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

/// Errors encountered when parsing or constructing Relay v1 control or binary frames.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RelayFrameError {
    #[error(
        "relay control text frame too large: {len} bytes exceeds {RELAY_MAX_CONTROL_FRAME_BYTES}"
    )]
    ControlFrameTooLarge { len: usize },
    #[error("invalid relay control JSON: {0}")]
    InvalidControlJson(String),
    #[error("relay binary session id must be non-zero")]
    ZeroSessionId,
    #[error("relay ciphertext payload must not be empty")]
    EmptyCiphertext,
    #[error("relay ciphertext length {len} exceeds max {MAX_NOISE_CIPHERTEXT_BYTES} bytes")]
    CiphertextTooLarge { len: usize },
    #[error("host binary frame too short: expected >= 5 bytes, got {len}")]
    HostFrameTooShort { len: usize },
    #[error("host binary frame length {len} exceeds max {RELAY_MAX_HOST_BINARY_FRAME_BYTES} bytes")]
    HostFrameTooLarge { len: usize },
}

/// Parses a Relay v1 JSON text control frame after enforcing the `8192 B` wire cap.
pub fn parse_control_frame(text: &str) -> Result<RelayControlFrame, RelayFrameError> {
    if text.len() > RELAY_MAX_CONTROL_FRAME_BYTES {
        return Err(RelayFrameError::ControlFrameTooLarge { len: text.len() });
    }
    serde_json::from_str(text).map_err(|err| RelayFrameError::InvalidControlJson(err.to_string()))
}

/// Encodes a Host <-> Relay multiplexed binary frame (`u32_be(session) || ciphertext`).
pub fn encode_host_binary_frame(
    session: u32,
    ciphertext: &[u8],
) -> Result<Vec<u8>, RelayFrameError> {
    if session == 0 {
        return Err(RelayFrameError::ZeroSessionId);
    }
    validate_peer_binary_frame(ciphertext)?;
    let mut frame = Vec::with_capacity(RELAY_SESSION_PREFIX_BYTES + ciphertext.len());
    frame.extend_from_slice(&session.to_be_bytes());
    frame.extend_from_slice(ciphertext);
    Ok(frame)
}

/// Decodes a Host <-> Relay multiplexed binary frame (`5..=65_539 B`, non-zero `session`).
pub fn decode_host_binary_frame(frame: &[u8]) -> Result<(u32, &[u8]), RelayFrameError> {
    if frame.len() < RELAY_SESSION_PREFIX_BYTES + 1 {
        return Err(RelayFrameError::HostFrameTooShort { len: frame.len() });
    }
    if frame.len() > RELAY_MAX_HOST_BINARY_FRAME_BYTES {
        return Err(RelayFrameError::HostFrameTooLarge { len: frame.len() });
    }
    let session = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
    if session == 0 {
        return Err(RelayFrameError::ZeroSessionId);
    }
    Ok((session, &frame[RELAY_SESSION_PREFIX_BYTES..]))
}

/// Validates a Peer <-> Relay raw ciphertext binary frame (`1..=65_535 B`).
pub fn validate_peer_binary_frame(ciphertext: &[u8]) -> Result<(), RelayFrameError> {
    if ciphertext.is_empty() {
        return Err(RelayFrameError::EmptyCiphertext);
    }
    if ciphertext.len() > MAX_NOISE_CIPHERTEXT_BYTES {
        return Err(RelayFrameError::CiphertextTooLarge {
            len: ciphertext.len(),
        });
    }
    Ok(())
}

/// Errors encountered when validating and normalizing a Relay WebSocket URL.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RelayUrlError {
    #[error("invalid relay URL: {0}")]
    InvalidUrl(String),
    #[error("relay URL must use wss:// (ws:// is permitted only for explicit loopback tests)")]
    InsecureScheme,
    #[error("relay URL must include a host")]
    MissingHost,
    #[error("relay URL must not contain userinfo")]
    UserinfoForbidden,
    #[error("relay URL must not contain query parameters")]
    QueryForbidden,
    #[error("relay URL must not contain a fragment")]
    FragmentForbidden,
}

/// Validates and normalizes a Relay WebSocket URL:
/// - Enforces `wss://` (or `ws://` strictly on loopback when `allow_insecure_loopback` is `true`);
/// - Forbids userinfo, query parameters, and fragments;
/// - Auto-completes root URLs (`""` or `"/"`) to `/ws/v1/connect`.
pub fn normalize_relay_url(
    raw: &str,
    allow_insecure_loopback: bool,
) -> Result<String, RelayUrlError> {
    let mut url =
        Url::parse(raw.trim()).map_err(|err| RelayUrlError::InvalidUrl(err.to_string()))?;

    let host = url.host().ok_or(RelayUrlError::MissingHost)?;
    let is_loopback = match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => ip.is_loopback(),
    };

    match url.scheme() {
        "wss" => {}
        "ws" if allow_insecure_loopback && is_loopback => {}
        _ => return Err(RelayUrlError::InsecureScheme),
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(RelayUrlError::UserinfoForbidden);
    }
    if url.query().is_some() {
        return Err(RelayUrlError::QueryForbidden);
    }
    if url.fragment().is_some() {
        return Err(RelayUrlError::FragmentForbidden);
    }

    if url.path().is_empty() || url.path() == "/" {
        url.set_path(RELAY_WS_PATH);
    }

    Ok(url.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RelayGoldenFixture {
        version: u32,
        constants: RelayGoldenConstants,
        healthz: RelayHealthResponse,
        client_init_frames: Vec<RelayGoldenFrameCase>,
        forward_compatible_frames: Vec<RelayForwardCompatCase>,
        host_control_frames: Vec<RelayGoldenFrameCase>,
        server_frames: Vec<RelayGoldenFrameCase>,
        binary_frames: Vec<RelayBinaryGoldenCase>,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RelayGoldenConstants {
        ws_path: String,
        healthz_path: String,
        default_heartbeat_seconds: u32,
        control_timeout_seconds: u64,
        max_control_bytes: usize,
        max_ciphertext_bytes: usize,
        session_prefix_bytes: usize,
        max_host_binary_bytes: usize,
        max_peers_per_host: usize,
        max_watchers_per_host: usize,
    }

    #[derive(Debug, Deserialize)]
    struct RelayGoldenFrameCase {
        name: String,
        frame: Value,
    }

    #[derive(Debug, Deserialize)]
    struct RelayForwardCompatCase {
        name: String,
        raw: Value,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct RelayBinaryGoldenCase {
        name: String,
        session: u32,
        ciphertext_hex: String,
        host_frame_hex: String,
    }

    #[test]
    fn relay_golden_fixture_roundtrips_cleanly() {
        let raw = include_str!("../fixtures/relay-v1.json");
        let fixture: RelayGoldenFixture =
            serde_json::from_str(raw).expect("parse fixtures/relay-v1.json");

        assert_eq!(fixture.version, RELAY_PROTOCOL_VERSION);
        assert_eq!(fixture.constants.ws_path, RELAY_WS_PATH);
        assert_eq!(fixture.constants.healthz_path, RELAY_HEALTH_PATH);
        assert_eq!(
            fixture.constants.default_heartbeat_seconds,
            RELAY_HEARTBEAT_SECONDS
        );
        assert_eq!(
            fixture.constants.control_timeout_seconds,
            RELAY_FIRST_FRAME_TIMEOUT_SECS
        );
        assert_eq!(
            fixture.constants.max_control_bytes,
            RELAY_MAX_CONTROL_FRAME_BYTES
        );
        assert_eq!(
            fixture.constants.max_ciphertext_bytes,
            MAX_NOISE_CIPHERTEXT_BYTES
        );
        assert_eq!(
            fixture.constants.session_prefix_bytes,
            RELAY_SESSION_PREFIX_BYTES
        );
        assert_eq!(
            fixture.constants.max_host_binary_bytes,
            RELAY_MAX_HOST_BINARY_FRAME_BYTES
        );
        assert_eq!(
            fixture.constants.max_peers_per_host,
            RELAY_MAX_PEERS_PER_HOST
        );
        assert_eq!(
            fixture.constants.max_watchers_per_host,
            RELAY_MAX_WATCHERS_PER_HOST
        );
        assert_eq!(fixture.healthz.status, "ok");
        assert_eq!(fixture.healthz.version, RELAY_PROTOCOL_VERSION);

        for case in fixture
            .client_init_frames
            .iter()
            .chain(fixture.host_control_frames.iter())
            .chain(fixture.server_frames.iter())
        {
            let text = serde_json::to_string(&case.frame).expect("stringify fixture");
            let parsed = parse_control_frame(&text)
                .unwrap_or_else(|e| panic!("case {} failed to parse: {e}", case.name));
            let reencoded = serde_json::to_value(&parsed).expect("re-encode");
            assert_eq!(
                reencoded, case.frame,
                "case {} roundtrip mismatch",
                case.name
            );
        }

        for case in &fixture.forward_compatible_frames {
            let text = serde_json::to_string(&case.raw).expect("stringify forward-compat");
            let _ = parse_control_frame(&text)
                .unwrap_or_else(|e| panic!("forward-compat case {} failed: {e}", case.name));
        }

        for bin in &fixture.binary_frames {
            let ct = hex::decode(&bin.ciphertext_hex).expect("ct hex");
            let expected_wire = hex::decode(&bin.host_frame_hex).expect("wire hex");
            let encoded = encode_host_binary_frame(bin.session, &ct)
                .unwrap_or_else(|e| panic!("binary case {} encode failed: {e}", bin.name));
            assert_eq!(
                encoded, expected_wire,
                "binary case {} wire mismatch",
                bin.name
            );
            let (session, decoded_ct) = decode_host_binary_frame(&encoded)
                .unwrap_or_else(|e| panic!("binary case {} decode failed: {e}", bin.name));
            assert_eq!(
                session, bin.session,
                "binary case {} session mismatch",
                bin.name
            );
            assert_eq!(
                decoded_ct,
                ct.as_slice(),
                "binary case {} ct mismatch",
                bin.name
            );
        }
    }

    #[test]
    fn binary_frame_boundaries_are_enforced() {
        let max_ct = vec![0xab; MAX_NOISE_CIPHERTEXT_BYTES];
        let encoded = encode_host_binary_frame(42, &max_ct).expect("max host frame");
        assert_eq!(encoded.len(), RELAY_MAX_HOST_BINARY_FRAME_BYTES);
        let (session, ct) = decode_host_binary_frame(&encoded).expect("decode max");
        assert_eq!(session, 42);
        assert_eq!(ct.len(), MAX_NOISE_CIPHERTEXT_BYTES);

        assert!(matches!(
            encode_host_binary_frame(0, b"abc"),
            Err(RelayFrameError::ZeroSessionId)
        ));
        assert!(matches!(
            encode_host_binary_frame(1, &[]),
            Err(RelayFrameError::EmptyCiphertext)
        ));
        assert!(matches!(
            encode_host_binary_frame(1, &vec![0u8; MAX_NOISE_CIPHERTEXT_BYTES + 1]),
            Err(RelayFrameError::CiphertextTooLarge { .. })
        ));
        assert!(matches!(
            decode_host_binary_frame(&[0, 0, 0, 1]),
            Err(RelayFrameError::HostFrameTooShort { len: 4 })
        ));
        assert!(matches!(
            decode_host_binary_frame(&[0, 0, 0, 0, 1]),
            Err(RelayFrameError::ZeroSessionId)
        ));
        assert!(matches!(
            decode_host_binary_frame(&vec![1u8; RELAY_MAX_HOST_BINARY_FRAME_BYTES + 1]),
            Err(RelayFrameError::HostFrameTooLarge { .. })
        ));

        let oversized_ctrl = format!(
            "{{\"type\":\"relay.ping\",\"pad\":\"{}\"}}",
            "x".repeat(9000)
        );
        assert!(matches!(
            parse_control_frame(&oversized_ctrl),
            Err(RelayFrameError::ControlFrameTooLarge { .. })
        ));
    }

    #[test]
    fn relay_url_normalization_enforces_security_rules() {
        assert_eq!(
            normalize_relay_url("wss://relay.example.com", false).expect("root wss"),
            "wss://relay.example.com/ws/v1/connect"
        );
        assert_eq!(
            normalize_relay_url("wss://relay.example.com/", false).expect("slash wss"),
            "wss://relay.example.com/ws/v1/connect"
        );
        assert_eq!(
            normalize_relay_url("wss://relay.example.com/custom/ws", false).expect("custom path"),
            "wss://relay.example.com/custom/ws"
        );
        assert!(matches!(
            normalize_relay_url("ws://127.0.0.1:18765", false),
            Err(RelayUrlError::InsecureScheme)
        ));
        assert_eq!(
            normalize_relay_url("ws://127.0.0.1:18765", true).expect("loopback ws"),
            "ws://127.0.0.1:18765/ws/v1/connect"
        );
        assert!(matches!(
            normalize_relay_url("ws://relay.example.com", true),
            Err(RelayUrlError::InsecureScheme)
        ));
        assert!(matches!(
            normalize_relay_url("wss://user:pass@relay.example.com/ws/v1/connect", false),
            Err(RelayUrlError::UserinfoForbidden)
        ));
        assert!(matches!(
            normalize_relay_url("wss://relay.example.com/ws/v1/connect?a=1", false),
            Err(RelayUrlError::QueryForbidden)
        ));
        assert!(matches!(
            normalize_relay_url("wss://relay.example.com/ws/v1/connect#frag", false),
            Err(RelayUrlError::FragmentForbidden)
        ));
    }
}
