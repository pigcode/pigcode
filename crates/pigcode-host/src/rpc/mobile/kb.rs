//! Mobile restricted-role `kb.*` JSON-RPC 2.0 handlers (`DeviceRole::Mobile`).
//!
//! Security invariants:
//! - All 11 `desktop_only` `kb.*` methods are rejected with `ErrorCode::Forbidden` upstream by
//!   `authorize_method(DeviceRole::Mobile, method)` before reaching this module.
//! - `kb.list` strictly redacts `rootPath = None` via `KbSummary::for_role(DeviceRole::Mobile)`.
//! - Every `relPath` input is validated against path traversal, symlink escape, and reserved
//!   `.git` / `.pigcode-kb` paths.
//! - Error messages never leak host filesystem paths.

use pigcode_protocol::domain::DeviceRole;
use pigcode_protocol::kb::{
    KbSubscribeParams, KbSubscribeResult, KbUnsubscribeParams, KbUnsubscribeResult,
};
use pigcode_protocol::methods::shared;
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage, RpcSuccess};
use serde_json::Value;

use crate::rpc::desktop::kb::dispatch_shared_kb_method;
use crate::transport::AuthenticatedPeer;

use super::{MobileRpcDispatcher, map_storage_error, parse_required_params, rpc_err, rpc_ok};

/// Dispatches any `shared` `kb.*` method for an authenticated `DeviceRole::Mobile` peer.
/// Returns `None` if `method` is not a shared `kb.*` method.
pub(crate) async fn handle_mobile_kb(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    method: &str,
    params: Option<Value>,
) -> Option<RpcMessage> {
    let kb_manager = dispatcher.kb_manager();

    match method {
        shared::KB_SUBSCRIBE => {
            let parsed: KbSubscribeParams = match parse_required_params(&id, params) {
                Ok(v) => v,
                Err(msg) => return Some(msg),
            };
            if parsed.kb_id.0.trim().is_empty() {
                return Some(rpc_err(
                    id,
                    ErrorCode::InvalidParams,
                    "kbId must not be empty",
                ));
            }
            match dispatcher
                .inner()
                .storage
                .get_knowledge_base(parsed.kb_id.0.clone())
                .await
            {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Some(rpc_err(
                        id,
                        ErrorCode::NotFound,
                        format!("knowledge base not found: {}", parsed.kb_id.0),
                    ));
                }
                Err(err) => return Some(map_storage_error(id, err)),
            }
            let subscribed = dispatcher
                .subscribe_kb_connection(peer.connection_id, parsed.kb_id.clone())
                .await;
            Some(rpc_ok(
                id,
                &KbSubscribeResult {
                    subscribed,
                    kb_id: parsed.kb_id,
                },
            ))
        }
        shared::KB_UNSUBSCRIBE => {
            let parsed: KbUnsubscribeParams = match parse_required_params(&id, params) {
                Ok(v) => v,
                Err(msg) => return Some(msg),
            };
            if parsed.kb_id.0.trim().is_empty() {
                return Some(rpc_err(
                    id,
                    ErrorCode::InvalidParams,
                    "kbId must not be empty",
                ));
            }
            let unsubscribed = dispatcher
                .unsubscribe_kb_connection(peer.connection_id, parsed.kb_id.clone())
                .await;
            Some(rpc_ok(
                id,
                &KbUnsubscribeResult {
                    unsubscribed,
                    kb_id: parsed.kb_id,
                },
            ))
        }
        other => {
            let Some(kb) = kb_manager else {
                if other.starts_with("kb.") {
                    return Some(rpc_err(
                        id,
                        ErrorCode::InternalError,
                        "knowledge base subsystem is not enabled on this host",
                    ));
                }
                return None;
            };
            let result = dispatch_shared_kb_method(
                &kb,
                DeviceRole::Mobile,
                "user_mobile",
                Some(&peer.device_id),
                other,
                params,
            )
            .await?;
            Some(match result {
                Ok(value) => RpcMessage::Success(RpcSuccess::new(id, value)),
                Err(err) => RpcMessage::Failure(RpcFailure::new(id, err)),
            })
        }
    }
}
