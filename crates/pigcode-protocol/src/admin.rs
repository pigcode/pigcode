//! Local `host.lock` single-instance record and `host.sock` NDJSON control channel contract.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::relay::RelayHostLifecycleState;

/// Maximum UTF-8 line length permitted on the local `host.sock` / Named Pipe NDJSON channel.
pub const ADMIN_MAX_LINE_BYTES: usize = 256 * 1024;

/// Startup grace window (seconds) during which `host.lock` may fall back to PID probing.
pub const HOST_LOCK_STARTUP_GRACE_SECS: u64 = 15;

/// Safe UTF-8 path length limit before triggering short-path fallback for POSIX `sun_path` (104B).
pub const UNIX_SOCK_MAX_PATH_BYTES: usize = 96;

/// Canonical method names exposed over the local `host.sock` / Named Pipe control channel.
pub mod admin_methods {
    pub const HOST_STATUS: &str = "host.status";
    pub const HOST_SET_NAME: &str = "host.setName";
    pub const HOST_STOP: &str = "host.stop";
    pub const RELAY_VIEW: &str = "relay.view";
    pub const RELAY_TEST_AND_SAVE: &str = "relay.testAndSave";
    pub const RELAY_CLEAR: &str = "relay.clear";
    pub const PAIRING_VIEW: &str = "pairing.view";
    pub const PAIRING_START: &str = "pairing.start";
    pub const PAIRING_CANCEL: &str = "pairing.cancel";
    pub const PAIRING_CONFIRM: &str = "pairing.confirm";
    pub const DEVICES_LIST: &str = "devices.list";
    pub const DEVICES_REVOKE: &str = "devices.revoke";
}

/// All supported local admin control methods.
pub const ADMIN_METHODS: &[&str] = &[
    admin_methods::HOST_STATUS,
    admin_methods::HOST_SET_NAME,
    admin_methods::HOST_STOP,
    admin_methods::RELAY_VIEW,
    admin_methods::RELAY_TEST_AND_SAVE,
    admin_methods::RELAY_CLEAR,
    admin_methods::PAIRING_VIEW,
    admin_methods::PAIRING_START,
    admin_methods::PAIRING_CANCEL,
    admin_methods::PAIRING_CONFIRM,
    admin_methods::DEVICES_LIST,
    admin_methods::DEVICES_REVOKE,
];

/// Cross-runtime single-instance lock file persisted at `<profileDir>/host.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostLockRecord {
    pub pid: u32,
    pub instance_id: String,
    pub runtime: String,
    pub socket_path: String,
    pub started_at: String,
    pub version: String,
}

/// Dedicated error codes returned by the local `host.sock` NDJSON control channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AdminErrorCode {
    InvalidJson,
    InvalidRequest,
    MethodNotFound,
    InvalidParams,
    RequestTooLarge,
    InternalError,
}

/// Structured error payload inside [`AdminResponse`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminError {
    pub code: AdminErrorCode,
    pub message: String,
}

/// Local NDJSON control request sent over `host.sock` / Named Pipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminRequest {
    pub id: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl AdminRequest {
    /// Creates a new local admin request.
    #[must_use]
    pub fn new(id: impl Into<String>, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            id: id.into(),
            method: method.into(),
            params,
        }
    }
}

/// Local NDJSON control response returned over `host.sock` / Named Pipe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdminResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<AdminError>,
}

impl AdminResponse {
    /// Constructs a successful local admin response.
    #[must_use]
    pub fn ok(id: impl Into<String>, result: Value) -> Self {
        Self {
            id: Some(id.into()),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Constructs a failure local admin response.
    #[must_use]
    pub fn err(id: Option<String>, code: AdminErrorCode, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(AdminError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Optional parameters for `host.stop` over `host.sock`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostStopParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<RelayHostLifecycleState>,
}

/// Result returned by `host.stop` over `host.sock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HostStopResult {
    pub stopping: bool,
}
