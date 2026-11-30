//! Standard JSON-RPC 2.0 envelopes and unified stable error codes for Pigcode v1.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

/// JSON-RPC protocol version string carried by every ready-state envelope.
pub const JSONRPC_VERSION: &str = "2.0";

/// Unified stable error codes shared across Desktop and Mobile clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidParams,
    MethodNotFound,
    Forbidden,
    NotFound,
    Conflict,
    PayloadTooLarge,
    InternalError,
    DeviceRevoked,
    CommandIdConflict,
    ThreadBusy,
    RunQueueFull,
    AgentUnavailable,
    GitInvalidBranchName,
    WorktreeFailed,
    /// Forward-compatible fallback for unrecognized error codes sent by newer peers.
    #[serde(other)]
    Unknown,
}

impl ErrorCode {
    /// Returns whether errors with this code are generally safe for clients to retry.
    #[must_use]
    pub const fn default_retryable(self) -> bool {
        matches!(
            self,
            Self::InternalError | Self::ThreadBusy | Self::RunQueueFull | Self::AgentUnavailable
        )
    }
}

/// Standard JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

impl RpcRequest {
    /// Creates a new JSON-RPC 2.0 request.
    #[must_use]
    pub fn new(id: impl Into<String>, method: impl Into<String>, params: Option<Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            method: method.into(),
            params,
        }
    }

    /// Validates wire invariants required for incoming requests.
    pub fn validate(&self) -> Result<(), RpcValidationError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(RpcValidationError::UnsupportedJsonRpcVersion(
                self.jsonrpc.clone(),
            ));
        }
        if self.id.trim().is_empty() {
            return Err(RpcValidationError::EmptyId);
        }
        if self.method.trim().is_empty() {
            return Err(RpcValidationError::EmptyMethod);
        }
        if let Some(params) = &self.params
            && !params.is_object()
        {
            return Err(RpcValidationError::ParamsNotObject);
        }
        Ok(())
    }
}

/// Standard JSON-RPC 2.0 success response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcSuccess {
    pub jsonrpc: String,
    pub id: String,
    pub result: Value,
}

impl RpcSuccess {
    /// Creates a new JSON-RPC 2.0 success response.
    #[must_use]
    pub fn new(id: impl Into<String>, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            result,
        }
    }

    /// Serializes a typed result payload into an [`RpcSuccess`] envelope.
    pub fn from_typed<T: Serialize>(
        id: impl Into<String>,
        result: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(id, serde_json::to_value(result)?))
    }

    /// Validates wire invariants required for incoming success responses.
    pub fn validate(&self) -> Result<(), RpcValidationError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(RpcValidationError::UnsupportedJsonRpcVersion(
                self.jsonrpc.clone(),
            ));
        }
        if self.id.trim().is_empty() {
            return Err(RpcValidationError::EmptyId);
        }
        Ok(())
    }
}

/// Structured JSON-RPC 2.0 error object using Pigcode's unified [`ErrorCode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl RpcError {
    /// Creates a new structured error with the code's default retryable hint.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.default_retryable(),
            details: None,
        }
    }

    /// Overrides the `retryable` flag.
    #[must_use]
    pub const fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    /// Attaches structured error details.
    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
}

/// Standard JSON-RPC 2.0 failure response envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcFailure {
    pub jsonrpc: String,
    pub id: String,
    pub error: RpcError,
}

impl RpcFailure {
    /// Creates a new JSON-RPC 2.0 failure response.
    #[must_use]
    pub fn new(id: impl Into<String>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            id: id.into(),
            error,
        }
    }

    /// Validates wire invariants required for incoming failure responses.
    pub fn validate(&self) -> Result<(), RpcValidationError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(RpcValidationError::UnsupportedJsonRpcVersion(
                self.jsonrpc.clone(),
            ));
        }
        if self.id.trim().is_empty() {
            return Err(RpcValidationError::EmptyId);
        }
        if self.error.message.trim().is_empty() {
            return Err(RpcValidationError::EmptyErrorMessage);
        }
        Ok(())
    }
}

/// Standard JSON-RPC 2.0 server-to-client notification envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RpcNotification {
    pub jsonrpc: String,
    pub method: String,
    pub params: Value,
}

impl RpcNotification {
    /// Creates a new JSON-RPC 2.0 notification.
    #[must_use]
    pub fn new(method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
        }
    }

    /// Serializes a typed notification payload into an [`RpcNotification`] envelope.
    pub fn from_typed<T: Serialize>(
        method: impl Into<String>,
        params: &T,
    ) -> Result<Self, serde_json::Error> {
        Ok(Self::new(method, serde_json::to_value(params)?))
    }

    /// Validates wire invariants required for incoming notifications.
    pub fn validate(&self) -> Result<(), RpcValidationError> {
        if self.jsonrpc != JSONRPC_VERSION {
            return Err(RpcValidationError::UnsupportedJsonRpcVersion(
                self.jsonrpc.clone(),
            ));
        }
        if self.method.trim().is_empty() {
            return Err(RpcValidationError::EmptyMethod);
        }
        if !self.params.is_object() {
            return Err(RpcValidationError::ParamsNotObject);
        }
        Ok(())
    }
}

/// Untagged union covering every valid ready-state JSON-RPC 2.0 message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum RpcMessage {
    Success(RpcSuccess),
    Failure(RpcFailure),
    Request(RpcRequest),
    Notification(RpcNotification),
}

impl RpcMessage {
    /// Validates the underlying JSON-RPC 2.0 envelope.
    pub fn validate(&self) -> Result<(), RpcValidationError> {
        match self {
            Self::Success(msg) => msg.validate(),
            Self::Failure(msg) => msg.validate(),
            Self::Request(msg) => msg.validate(),
            Self::Notification(msg) => msg.validate(),
        }
    }
}

/// Validation failures when inspecting a decoded JSON-RPC 2.0 envelope.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RpcValidationError {
    #[error("unsupported jsonrpc version: expected \"2.0\", got \"{0}\"")]
    UnsupportedJsonRpcVersion(String),
    #[error("jsonrpc request/response id must not be empty")]
    EmptyId,
    #[error("jsonrpc method must not be empty")]
    EmptyMethod,
    #[error("jsonrpc params must be a JSON object when present")]
    ParamsNotObject,
    #[error("jsonrpc error message must not be empty")]
    EmptyErrorMessage,
}
