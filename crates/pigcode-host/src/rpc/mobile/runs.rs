//! Mobile run lifecycle and idempotent receipt RPC handlers
//! (`run.start`, `run.interrupt`, `command.receipt`).

use std::collections::HashSet;

use pigcode_protocol::domain::{AttachmentId, MAX_MESSAGE_ATTACHMENTS, RunId, RunStatus};
use pigcode_protocol::methods::{
    CommandReceiptParams, CommandReceiptResult, RunInterruptParams, RunStartParams, RunStartResult,
    RunSteerParams, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage};
use serde_json::{Value, json};

use crate::agents::{StartRunRequest, SteerRunRequest, TurnImageAttachment};
use crate::storage::{ReceiptLookup, compute_request_fingerprint};
use crate::transport::AuthenticatedPeer;

use super::sidebar::{lookup_launch_config, resolve_instance};
use super::{
    MobileRpcDispatcher, map_scheduler_error, map_storage_error, parse_required_params,
    reject_if_bot_channel_thread, rpc_err, rpc_ok,
};

/// Handles `run.start` with `commandId` idempotent replay, `COMMAND_ID_CONFLICT` detection, and
/// per-session staged / thread-bound attachment authorization.
pub(crate) async fn handle_run_start(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RunStartParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    if parsed.command_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "commandId must not be empty");
    }
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if parsed.text.trim().is_empty() && parsed.attachment_ids.is_empty() {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "text or attachmentIds must not be empty",
        );
    }
    if let Err(msg) = validate_attachment_ids(&parsed.attachment_ids) {
        return rpc_err(id, ErrorCode::InvalidParams, msg);
    }
    if parsed
        .instance_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "instanceId must not be empty");
    }
    if parsed
        .model_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "modelId must not be empty");
    }

    let effort = normalize_effort_param(parsed.effort);
    let mut fp_payload = json!({
        "threadId": parsed.thread_id.0,
        "text": parsed.text,
        "instanceId": parsed.instance_id,
        "modelId": parsed.model_id,
        "permissionMode": parsed.permission_mode,
        "planMode": parsed.plan_mode,
    });
    if !parsed.attachment_ids.is_empty() {
        fp_payload["attachmentIds"] = json!(
            parsed
                .attachment_ids
                .iter()
                .map(|a| a.0.as_str())
                .collect::<Vec<_>>()
        );
    }
    if let Some(ref eff) = effort {
        fp_payload["effort"] = json!(eff);
    }
    let fingerprint = compute_request_fingerprint(shared::RUN_START, &fp_payload);

    let inner = dispatcher.inner();
    let _cmd_guard = inner.inflight_commands.lock(&parsed.command_id).await;

    match inner
        .storage
        .check_command_receipt(parsed.command_id.clone(), Some(fingerprint.clone()))
        .await
    {
        Ok(ReceiptLookup::Replayed(receipt)) => {
            return replay_run_start_receipt(dispatcher, id, receipt).await;
        }
        Ok(ReceiptLookup::Missing) => {}
        Err(err) => return map_storage_error(id, err),
    }

    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }

    let thread = match inner.storage.get_thread(parsed.thread_id.clone()).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    };
    if thread.is_archived() {
        return rpc_err(id, ErrorCode::Conflict, "会话已归档，无法继续运行");
    }

    let host_catalog = inner
        .catalog
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .host_defaults
        .is_some();
    let requested_instance = parsed.instance_id.as_deref().or_else(|| {
        host_catalog.then(|| {
            thread
                .default_instance_id
                .as_deref()
                .unwrap_or(thread.default_agent_id.as_str())
        })
    });
    let (agent_id, instance_id, launch_config) = match requested_instance {
        Some(instance) => match resolve_instance(dispatcher, instance, &thread.project_id.0) {
            Ok(resolved) => (
                Some(resolved.agent_id),
                Some(resolved.instance_id),
                Some(resolved.launch_config),
            ),
            Err(rpc_error) => return RpcMessage::Failure(RpcFailure::new(id, rpc_error)),
        },
        None => {
            let cfg = lookup_launch_config(dispatcher, thread.default_instance_id.as_deref())
                .or_else(|| {
                    lookup_launch_config(dispatcher, Some(thread.default_agent_id.as_str()))
                });
            (None, None, cfg)
        }
    };

    // Enforce attachment authorization before committing: each attachment must either be staged by
    // this exact mobile connection or already bound to `parsed.thread_id`.
    for att_id in &parsed.attachment_ids {
        if !dispatcher.owns_staged_attachment(peer.connection_id, att_id)
            && let Err(err) = inner
                .storage
                .get_attachment(att_id.clone(), Some(parsed.thread_id.clone()))
                .await
        {
            return map_storage_error(id, err);
        }
    }

    let turn_attachments = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        match inner
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), parsed.thread_id.clone())
            .await
        {
            Ok(list) => {
                dispatcher.consume_staged_attachments(peer.connection_id, &parsed.attachment_ids);
                list.into_iter()
                    .map(|att| TurnImageAttachment {
                        meta: att.meta,
                        path: att.path,
                    })
                    .collect()
            }
            Err(err) => return map_storage_error(id, err),
        }
    };

    let start_req = StartRunRequest {
        run_id: None,
        thread_id: parsed.thread_id,
        prompt: parsed.text,
        attachments: turn_attachments,
        skill_refs: parsed.skill_refs,
        pre_resolved_skills: Vec::new(),
        agent_id,
        instance_id,
        model_id: parsed.model_id,
        preserve_explicit_model_selection: false,
        permission_mode: parsed.permission_mode,
        plan_mode: parsed.plan_mode,
        effort,
        launch_config,
        workspace_path: None,
        enable_checkpoints: None,
        mcp_endpoint_override: None,
        fresh_session_prefix: None,
        cancel_controller: None,
        initiator: None,
        approval_policy: None,
        compiled_mcp_rewriter: None,
        live_plan_mode: None,
        handoff_depth: None,
        is_delegated_child: false,
        root_run_id: None,
    };

    let started = if let Some(bot_service) = dispatcher.bot_service() {
        let initiator_ref = Some(format!("rpc:mobile:{}", peer.device_id.0));
        match bot_service
            .start_external_thread_run(start_req, initiator_ref, None)
            .await
        {
            Ok(started) => started,
            Err(err) => return super::bots::map_bot_error(id, err),
        }
    } else {
        match inner.storage.get_bot_by_thread(&start_req.thread_id).await {
            Ok(Some(_)) => {
                return rpc_err(
                    id,
                    ErrorCode::Conflict,
                    "bot service is unavailable or shutting down",
                );
            }
            Ok(None) => {}
            Err(err) => return map_storage_error(id, err),
        }
        match inner.scheduler.start_run(start_req).await {
            Ok(started) => started,
            Err(err) => return map_scheduler_error(id, err),
        }
    };

    let receipt_payload = json!({
        "runId": started.run_id.0,
        "status": started.initial_status,
    });
    let outcome = match inner
        .storage
        .record_command_receipt(parsed.command_id, Some(fingerprint), receipt_payload)
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return map_storage_error(id, err),
    };

    let result = RunStartResult {
        receipt: outcome.into_receipt(),
        run_id: started.run_id,
        status: started.initial_status,
    };
    rpc_ok(id, &result)
}

fn validate_attachment_ids(ids: &[AttachmentId]) -> Result<(), String> {
    if ids.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(format!(
            "at most {MAX_MESSAGE_ATTACHMENTS} image attachments are allowed per message"
        ));
    }
    let mut seen = HashSet::with_capacity(ids.len());
    for att_id in ids {
        let trimmed = att_id.0.trim();
        if trimmed.is_empty() {
            return Err("attachmentIds must not contain empty IDs".to_owned());
        }
        if !seen.insert(trimmed) {
            return Err(format!("duplicate attachmentId `{trimmed}`"));
        }
    }
    Ok(())
}

fn normalize_effort_param(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(trimmed.to_owned())
        }
    })
}

async fn replay_run_start_receipt(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    receipt: pigcode_protocol::CommandReceipt,
) -> RpcMessage {
    let Some(run_id_str) = receipt.result.get("runId").and_then(Value::as_str) else {
        return rpc_err(
            id,
            ErrorCode::InternalError,
            "stored run.start receipt is missing runId",
        );
    };
    let run_id = RunId(run_id_str.to_owned());

    let fallback_status = receipt
        .result
        .get("status")
        .cloned()
        .and_then(|val| serde_json::from_value::<RunStatus>(val).ok())
        .unwrap_or(RunStatus::Queued);

    let status = match dispatcher.inner().storage.get_run(run_id.clone()).await {
        Ok(Some(record)) => record.status,
        Ok(None) => fallback_status,
        Err(err) => return map_storage_error(id, err),
    };

    let result = RunStartResult {
        receipt,
        run_id,
        status,
    };
    rpc_ok(id, &result)
}

/// Handles `run.interrupt`.
pub(crate) async fn handle_run_interrupt(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RunInterruptParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }

    let inner = dispatcher.inner();
    match inner.storage.get_thread(parsed.thread_id.clone()).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    }

    match inner
        .scheduler
        .interrupt_run(&parsed.thread_id, parsed.run_id.as_ref())
        .await
    {
        Ok(result) => rpc_ok(id, &result),
        Err(err) => map_scheduler_error(id, err),
    }
}

/// Handles `run.steer`.
pub(crate) async fn handle_run_steer(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RunSteerParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if parsed.text.trim().is_empty()
        && parsed.attachment_ids.is_empty()
        && parsed.skill_refs.is_empty()
    {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "text, attachmentIds, or skillRefs must not be empty",
        );
    }
    if let Err(msg) = validate_attachment_ids(&parsed.attachment_ids) {
        return rpc_err(id, ErrorCode::InvalidParams, msg);
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }

    let inner = dispatcher.inner();
    let thread = match inner.storage.get_thread(parsed.thread_id.clone()).await {
        Ok(Some(t)) => t,
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    };
    if thread.archived_at.is_some() {
        return rpc_err(id, ErrorCode::Conflict, "cannot steer an archived thread");
    }
    if dispatcher.bot_service().is_none() {
        match inner.storage.get_thread_bot_kind(&thread.id).await {
            Ok(Some((Some(_), _))) => {
                return rpc_err(
                    id,
                    ErrorCode::Conflict,
                    "bot service is not attached; cannot steer Bot thread",
                );
            }
            Ok(_) => {}
            Err(err) => return map_storage_error(id, err),
        }
    }

    let committed = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        for att_id in &parsed.attachment_ids {
            if !dispatcher.owns_staged_attachment(peer.connection_id, att_id)
                && let Err(err) = inner
                    .storage
                    .get_attachment(att_id.clone(), Some(thread.id.clone()))
                    .await
            {
                return map_storage_error(id, err);
            }
        }
        match inner
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), thread.id.clone())
            .await
        {
            Ok(atts) => {
                dispatcher.consume_staged_attachments(peer.connection_id, &parsed.attachment_ids);
                atts
            }
            Err(err) => return map_storage_error(id, err),
        }
    };
    let turn_attachments: Vec<TurnImageAttachment> = committed
        .into_iter()
        .map(|att| TurnImageAttachment {
            meta: att.meta,
            path: att.path,
        })
        .collect();

    let steer_req = SteerRunRequest {
        thread_id: thread.id,
        run_id: parsed.run_id,
        prompt: parsed.text,
        attachments: turn_attachments,
        skill_refs: parsed.skill_refs,
        pre_resolved_skills: Vec::new(),
    };
    let outcome = if let Some(bot_service) = dispatcher.bot_service() {
        bot_service
            .steer_external_thread_run(steer_req)
            .await
            .map_err(|err| super::bots::map_bot_error(id.clone(), err))
    } else {
        inner
            .scheduler
            .steer_run(steer_req)
            .await
            .map_err(|err| map_scheduler_error(id.clone(), err))
    };
    match outcome {
        Ok(result) => rpc_ok(id, &result),
        Err(err_msg) => err_msg,
    }
}

/// Handles `command.receipt`.
pub(crate) async fn handle_command_receipt(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: CommandReceiptParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.command_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "commandId must not be empty");
    }

    let receipt = match dispatcher
        .inner()
        .storage
        .get_command_receipt(parsed.command_id)
        .await
    {
        Ok(receipt) => receipt,
        Err(err) => return map_storage_error(id, err),
    };

    let result = CommandReceiptResult { receipt };
    rpc_ok(id, &result)
}
