//! Mobile image attachment upload (5 MiB raw cap) and isolated read RPC handlers
//! (`attachment.upload`, `attachment.read`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_protocol::methods::{
    AttachmentReadParams, AttachmentReadResult, AttachmentUploadParams, AttachmentUploadResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage};
use pigcode_protocol::{DESKTOP_MAX_IMAGE_BYTES, MOBILE_MAX_IMAGE_BYTES};
use serde_json::Value;

use crate::transport::AuthenticatedPeer;

use super::{
    MobileRpcDispatcher, map_storage_error, parse_required_params, reject_if_bot_channel_thread,
    rpc_err, rpc_ok,
};

/// Handles `attachment.upload` for Mobile clients, enforcing `MOBILE_MAX_IMAGE_BYTES` (5 MiB)
/// and recording unstaged uploads against `peer.connection_id` so cross-device staging reads
/// and hijacks are strictly forbidden.
pub(crate) async fn handle_attachment_upload(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: AttachmentUploadParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    if parsed
        .thread_id
        .as_ref()
        .is_some_and(|tid| tid.0.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(ref tid) = parsed.thread_id
        && let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, tid).await
    {
        return err;
    }

    let trimmed = parsed.data_base64.trim();
    if trimmed.is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "dataBase64 must not be empty");
    }

    let max_b64_len = MOBILE_MAX_IMAGE_BYTES.div_ceil(3) * 4;
    if trimmed.len() > max_b64_len {
        return rpc_err(
            id,
            ErrorCode::PayloadTooLarge,
            format!(
                "base64 image payload exceeds maximum allowed mobile raw size ({MOBILE_MAX_IMAGE_BYTES} bytes)"
            ),
        );
    }

    let bytes = match BASE64_STANDARD.decode(trimmed) {
        Ok(b) => b,
        Err(err) => {
            return rpc_err(
                id,
                ErrorCode::InvalidParams,
                format!("invalid base64 image payload: {err}"),
            );
        }
    };

    if bytes.is_empty() {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "image attachment payload must not be empty",
        );
    }
    if bytes.len() > MOBILE_MAX_IMAGE_BYTES {
        return rpc_err(
            id,
            ErrorCode::PayloadTooLarge,
            format!(
                "image attachment size {} bytes exceeds maximum mobile size {MOBILE_MAX_IMAGE_BYTES} bytes",
                bytes.len()
            ),
        );
    }

    let is_staging = parsed.thread_id.is_none();
    let attachment = match dispatcher
        .inner()
        .storage
        .save_staging(bytes, parsed.file_name, parsed.mime_type, parsed.thread_id)
        .await
    {
        Ok(att) => att,
        Err(err) => return map_storage_error(id, err),
    };

    if is_staging {
        dispatcher.record_staged_attachment(peer.connection_id, attachment.id.clone());
    }

    rpc_ok(id, &AttachmentUploadResult { attachment })
}

/// Handles `attachment.read` for Mobile clients under strict thread + per-connection staging
/// isolation (permits reading thread-bound attachments up to `DESKTOP_MAX_IMAGE_BYTES` so Mobile
/// can preview Desktop screenshots, while strictly rejecting cross-device unstaged reads).
pub(crate) async fn handle_attachment_read(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: AttachmentReadParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    if parsed.attachment_id.0.trim().is_empty() {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "attachmentId must not be empty",
        );
    }
    if parsed
        .thread_id
        .as_ref()
        .is_some_and(|tid| tid.0.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(ref tid) = parsed.thread_id
        && let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, tid).await
    {
        return err;
    }

    // Staged (thread-unbound) reads are strictly limited to the connection that uploaded them.
    if parsed.thread_id.is_none()
        && !dispatcher.owns_staged_attachment(peer.connection_id, &parsed.attachment_id)
    {
        return rpc_err(
            id,
            ErrorCode::Forbidden,
            format!(
                "staged attachment `{}` is not owned by this session",
                parsed.attachment_id.0
            ),
        );
    }

    let resolved = match dispatcher
        .inner()
        .storage
        .get_attachment(parsed.attachment_id, parsed.thread_id)
        .await
    {
        Ok(res) => res,
        Err(err) => return map_storage_error(id, err),
    };
    if let Some(ref tid) = resolved.thread_id
        && let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, tid).await
    {
        return err;
    }

    let bytes = match tokio::fs::read(&resolved.path).await {
        Ok(b) => b,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("attachment file not found: {}", resolved.meta.id.0),
            );
        }
        Err(_) => {
            // Never expose host filesystem paths in mobile error messages.
            return rpc_err(
                id,
                ErrorCode::InternalError,
                format!("failed reading attachment `{}`", resolved.meta.id.0),
            );
        }
    };

    if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
        return rpc_err(
            id,
            ErrorCode::PayloadTooLarge,
            format!(
                "stored attachment `{}` exceeds maximum allowed size ({DESKTOP_MAX_IMAGE_BYTES} bytes)",
                resolved.meta.id.0
            ),
        );
    }

    let data_base64 = BASE64_STANDARD.encode(&bytes);
    let mime_type = resolved.meta.mime_type.clone();
    rpc_ok(
        id,
        &AttachmentReadResult {
            attachment: resolved.meta,
            mime_type,
            data_base64,
        },
    )
}
