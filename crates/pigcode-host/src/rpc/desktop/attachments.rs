//! Desktop-only composer image attachment upload and isolated read RPC handlers
//! (`attachment.upload`, `attachment.read`).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use pigcode_protocol::DESKTOP_MAX_IMAGE_BYTES;
use pigcode_protocol::methods::{
    AttachmentReadParams, AttachmentReadResult, AttachmentUploadParams, AttachmentUploadResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::Value;

use crate::rpc::desktop::{
    DesktopRpcInner, RpcResult, decode_required_params, encode_result, map_storage_error,
};

/// `attachment.upload` — validates, sniffs, and atomically persists an image attachment
/// in staging (`threadId` omitted) or bound to an existing `threadId`.
pub(crate) async fn attachment_upload(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AttachmentUploadParams = decode_required_params(params)?;
    if parsed
        .thread_id
        .as_ref()
        .is_some_and(|tid| tid.0.trim().is_empty())
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    let trimmed = parsed.data_base64.trim();
    if trimmed.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "dataBase64 must not be empty",
        ));
    }

    let max_b64_len = DESKTOP_MAX_IMAGE_BYTES.div_ceil(3) * 4;
    if trimmed.len() > max_b64_len {
        return Err(RpcError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "base64 image payload exceeds maximum allowed raw size ({DESKTOP_MAX_IMAGE_BYTES} bytes)"
            ),
        ));
    }

    let bytes = BASE64_STANDARD.decode(trimmed).map_err(|err| {
        RpcError::new(
            ErrorCode::InvalidParams,
            format!("invalid base64 image payload: {err}"),
        )
    })?;

    if bytes.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "image attachment payload must not be empty",
        ));
    }
    if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
        return Err(RpcError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "image attachment size {} bytes exceeds maximum {DESKTOP_MAX_IMAGE_BYTES} bytes",
                bytes.len()
            ),
        ));
    }

    let attachment = inner
        .deps
        .storage
        .save_staging(bytes, parsed.file_name, parsed.mime_type, parsed.thread_id)
        .await
        .map_err(map_storage_error)?;

    encode_result(&AttachmentUploadResult { attachment })
}

/// `attachment.read` — reads a previously stored image attachment under strict thread isolation.
pub(crate) async fn attachment_read(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: AttachmentReadParams = decode_required_params(params)?;
    if parsed.attachment_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "attachmentId must not be empty",
        ));
    }
    if parsed
        .thread_id
        .as_ref()
        .is_some_and(|tid| tid.0.trim().is_empty())
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    let resolved = inner
        .deps
        .storage
        .get_attachment(parsed.attachment_id, parsed.thread_id)
        .await
        .map_err(map_storage_error)?;

    let bytes = tokio::fs::read(&resolved.path).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            RpcError::new(
                ErrorCode::NotFound,
                format!("attachment file not found: {}", resolved.meta.id.0),
            )
        } else {
            RpcError::new(
                ErrorCode::InternalError,
                format!("failed reading attachment `{}`: {err}", resolved.meta.id.0),
            )
        }
    })?;

    if bytes.len() > DESKTOP_MAX_IMAGE_BYTES {
        return Err(RpcError::new(
            ErrorCode::PayloadTooLarge,
            format!(
                "stored attachment `{}` exceeds maximum allowed size ({DESKTOP_MAX_IMAGE_BYTES} bytes)",
                resolved.meta.id.0
            ),
        ));
    }

    let data_base64 = BASE64_STANDARD.encode(&bytes);
    let mime_type = resolved.meta.mime_type.clone();
    encode_result(&AttachmentReadResult {
        attachment: resolved.meta,
        mime_type,
        data_base64,
    })
}
