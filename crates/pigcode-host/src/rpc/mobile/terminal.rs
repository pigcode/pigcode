//! Mobile sandboxed remote terminal RPC handlers
//! (`terminal.open`, `terminal.write`, `terminal.resize`, `terminal.close`).

use pigcode_protocol::methods::{
    TerminalCloseParams, TerminalCloseResult, TerminalOpenParams, TerminalResizeParams,
    TerminalResizeResult, TerminalWriteParams, TerminalWriteResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage};
use serde_json::Value;

use crate::transport::AuthenticatedPeer;

use super::{MobileRpcDispatcher, parse_required_params, rpc_err, rpc_ok};

fn map_mobile_terminal_error(id: String, err: crate::terminal::RemoteTerminalError) -> RpcMessage {
    match err {
        crate::terminal::RemoteTerminalError::Internal(_) => {
            rpc_err(id, ErrorCode::InternalError, "internal terminal error")
        }
        other => {
            let mut rpc_error = other.to_rpc_error();
            rpc_error.message =
                pigcode_protocol::domain::sanitize_host_paths_for_mobile(&rpc_error.message);
            RpcMessage::Failure(RpcFailure::new(id, rpc_error))
        }
    }
}

/// Handles `terminal.open`, opening a sandboxed PTY strictly under `(projectId, worktreeId)`.
pub(crate) async fn handle_terminal_open(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: TerminalOpenParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if let Some(err) = super::reject_if_bot_home_project(dispatcher, &id, &parsed.project_id).await
    {
        return err;
    }

    let Some(sink) = dispatcher.terminal_sink_for_connection(peer.connection_id) else {
        return rpc_err(
            id,
            ErrorCode::Conflict,
            "mobile connection is not attached to receive terminal notifications",
        );
    };

    match dispatcher
        .inner()
        .terminals
        .open_session(
            &dispatcher.inner().storage,
            peer.connection_id,
            peer.device_id.clone(),
            parsed.project_id,
            parsed.worktree_id,
            parsed.cols,
            parsed.rows,
            sink,
        )
        .await
    {
        Ok(result) => {
            // Guard against TOCTOU disconnect racing with async DB lookup + PTY spawn:
            // `detach_connection` removes `peer_sinks` BEFORE closing sessions, so re-checking
            // attachment after insertion guarantees zero leaked PTYs under any interleaving.
            if dispatcher
                .terminal_sink_for_connection(peer.connection_id)
                .is_none()
            {
                let _closed = dispatcher.inner().terminals.close_session(
                    peer.connection_id,
                    &peer.device_id,
                    &result.session_id,
                );
                return rpc_err(
                    id,
                    ErrorCode::Conflict,
                    "mobile connection disconnected while opening terminal",
                );
            }
            rpc_ok(id, &result)
        }
        Err(err) => map_mobile_terminal_error(id, err),
    }
}

/// Handles `terminal.write` (`<= 8192` bytes, strictly owned by this connection).
pub(crate) async fn handle_terminal_write(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: TerminalWriteParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    let terminals = dispatcher.inner().terminals.clone();
    let conn_id = peer.connection_id;
    let dev_id = peer.device_id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        terminals.write_session(conn_id, &dev_id, &parsed.session_id, &parsed.data)
    })
    .await;

    match outcome {
        Ok(Ok(())) => rpc_ok(id, &TerminalWriteResult { accepted: true }),
        Ok(Err(err)) => map_mobile_terminal_error(id, err),
        Err(_) => rpc_err(id, ErrorCode::InternalError, "internal terminal error"),
    }
}

/// Handles `terminal.resize`, clamping dimensions to `20..=240` x `5..=100`.
pub(crate) async fn handle_terminal_resize(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: TerminalResizeParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    match dispatcher.inner().terminals.resize_session(
        peer.connection_id,
        &peer.device_id,
        &parsed.session_id,
        parsed.cols,
        parsed.rows,
    ) {
        Ok((cols, rows)) => rpc_ok(id, &TerminalResizeResult { cols, rows }),
        Err(err) => map_mobile_terminal_error(id, err),
    }
}

/// Handles `terminal.close`, immediately terminating and cleaning up the owned PTY session.
pub(crate) async fn handle_terminal_close(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: TerminalCloseParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    match dispatcher.inner().terminals.close_session(
        peer.connection_id,
        &peer.device_id,
        &parsed.session_id,
    ) {
        Ok(closed) => rpc_ok(id, &TerminalCloseResult { closed }),
        Err(err) => map_mobile_terminal_error(id, err),
    }
}
