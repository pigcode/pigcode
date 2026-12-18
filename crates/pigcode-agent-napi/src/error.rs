//! Structured error conversion from [`AgentError`] into `napi::Error`.

use napi::{Error, Status};
use pigcode_agents::{AgentAdapter, AgentError};

use crate::dto::{ERROR_PREFIX, agent_error_to_payload};

pub fn agent_error_to_napi(err: &AgentError, adapter: Option<&dyn AgentAdapter>) -> Error {
    let session_not_found = adapter.is_some_and(|a| a.is_session_not_found(err));
    let payload = agent_error_to_payload(err, session_not_found);
    let status = match err {
        AgentError::InvalidConfig { .. } => Status::InvalidArg,
        _ => Status::GenericFailure,
    };
    let encoded = serde_json::to_string(&payload).unwrap_or_else(|_| {
        format!(
            r#"{{"code":"internal","message":{},"retryable":false,"sessionNotFound":false}}"#,
            serde_json::to_string(&payload.message).unwrap_or_else(|_| "\"internal error\"".into())
        )
    });
    Error::new(status, format!("{ERROR_PREFIX}{encoded}"))
}

pub fn invalid_config_error(message: impl Into<String>) -> Error {
    agent_error_to_napi(
        &AgentError::InvalidConfig {
            message: message.into(),
        },
        None,
    )
}

pub fn internal_error(message: impl Into<String>) -> Error {
    agent_error_to_napi(
        &AgentError::Internal {
            message: message.into(),
        },
        None,
    )
}
