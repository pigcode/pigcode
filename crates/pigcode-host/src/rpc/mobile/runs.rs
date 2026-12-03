//! Mobile run lifecycle and idempotent receipt RPC handlers
//! (`run.start`, `run.interrupt`, `command.receipt`).

use pigcode_protocol::domain::{RunId, RunStatus};
use pigcode_protocol::methods::{
    CommandReceiptParams, CommandReceiptResult, RunInterruptParams, RunStartParams, RunStartResult,
    shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage};
use serde_json::{Value, json};

use crate::agents::StartRunRequest;
use crate::storage::{ReceiptLookup, compute_request_fingerprint};

use super::sidebar::{lookup_launch_config, resolve_instance};
use super::{
    MobileRpcDispatcher, map_scheduler_error, map_storage_error, parse_required_params, rpc_err,
    rpc_ok,
};

/// Handles `run.start` with `commandId` idempotent replay and `COMMAND_ID_CONFLICT` detection.
pub(crate) async fn handle_run_start(
    dispatcher: &MobileRpcDispatcher,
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
    if !parsed.attachment_ids.is_empty() {
        return rpc_err(
            id,
            ErrorCode::Forbidden,
            "image attachments are not supported for mobile clients",
        );
    }
    if parsed.text.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "text must not be empty");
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

    let (agent_id, instance_id, launch_config) = match parsed.instance_id.as_deref() {
        Some(requested_instance_id) => match resolve_instance(dispatcher, requested_instance_id) {
            Ok(resolved) => (
                Some(resolved.agent_id),
                Some(resolved.instance_id),
                Some(resolved.launch_config),
            ),
            Err(rpc_error) => return RpcMessage::Failure(RpcFailure::new(id, rpc_error)),
        },
        None => {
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
            let cfg = lookup_launch_config(dispatcher, thread.default_instance_id.as_deref());
            (None, None, cfg)
        }
    };

    let started = match inner
        .scheduler
        .start_run(StartRunRequest {
            run_id: None,
            thread_id: parsed.thread_id,
            prompt: parsed.text,
            attachments: Vec::new(),
            skill_refs: parsed.skill_refs,
            agent_id,
            instance_id,
            model_id: parsed.model_id,
            permission_mode: parsed.permission_mode,
            plan_mode: parsed.plan_mode,
            effort,
            launch_config,
            workspace_path: None,
            enable_checkpoints: None,
        })
        .await
    {
        Ok(started) => started,
        Err(err) => return map_scheduler_error(id, err),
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
