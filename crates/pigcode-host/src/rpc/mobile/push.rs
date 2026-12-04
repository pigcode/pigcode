//! Mobile APNs offline push token registration RPC handlers (`push.register`, `push.unregister`),
//! strictly scoped to the authenticated `peer.device_id`.

use std::sync::Arc;

use chrono::Utc;
use pigcode_protocol::methods::{
    PushRegisterParams, PushRegisterResult, PushUnregisterParams, PushUnregisterResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage};
use serde_json::Value;
use tracing::warn;

use crate::transport::{
    AuthenticatedPeer, StoredApnsRegistration, validate_apns_bundle_id, validate_apns_device_token,
};

use super::{
    MobileRpcDispatcher, map_device_store_error, parse_optional_params, parse_required_params,
    rpc_err, rpc_ok,
};

/// Handles `push.register` scoped strictly to `peer.device_id`.
pub(crate) async fn handle_push_register(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: PushRegisterParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    let device_token = match validate_apns_device_token(&parsed.device_token) {
        Ok(tok) => tok,
        Err(err) => return rpc_err(id, ErrorCode::InvalidParams, err.to_string()),
    };
    let bundle_id = match parsed
        .bundle_id
        .as_deref()
        .map(validate_apns_bundle_id)
        .transpose()
    {
        Ok(b) => b,
        Err(err) => return rpc_err(id, ErrorCode::InvalidParams, err.to_string()),
    };

    let registration = StoredApnsRegistration {
        device_token,
        environment: parsed.environment,
        bundle_id,
        notify_approvals: parsed.notify_approvals.unwrap_or(true),
        notify_run_completed: parsed.notify_run_completed.unwrap_or(true),
        notify_run_failed: parsed.notify_run_failed.unwrap_or(true),
        updated_at: Utc::now().to_rfc3339(),
    };

    let device_store = Arc::clone(&dispatcher.inner().device_store);
    let device_id = peer.device_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        device_store.register_device_apns(&device_id, registration)
    })
    .await;

    match outcome {
        Ok(Ok(())) => {
            let (apns_enabled, environments) = dispatcher.apns_status();
            rpc_ok(
                id,
                &PushRegisterResult {
                    registered: true,
                    apns_enabled,
                    environments,
                },
            )
        }
        Ok(Err(err)) => map_device_store_error(id, err),
        Err(join_err) => {
            warn!(error = %join_err, "spawn_blocking failed for push.register");
            rpc_err(id, ErrorCode::InternalError, "internal host state error")
        }
    }
}

/// Handles `push.unregister` scoped strictly to `peer.device_id`.
pub(crate) async fn handle_push_unregister(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let _parsed: PushUnregisterParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    let device_store = Arc::clone(&dispatcher.inner().device_store);
    let device_id = peer.device_id.clone();
    let outcome =
        tokio::task::spawn_blocking(move || device_store.unregister_device_apns(&device_id)).await;

    match outcome {
        Ok(Ok(unregistered)) => rpc_ok(id, &PushUnregisterResult { unregistered }),
        Ok(Err(err)) => map_device_store_error(id, err),
        Err(join_err) => {
            warn!(error = %join_err, "spawn_blocking failed for push.unregister");
            rpc_err(id, ErrorCode::InternalError, "internal host state error")
        }
    }
}
