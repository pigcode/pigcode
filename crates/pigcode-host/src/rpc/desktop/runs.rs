//! Desktop Agent run execution, interruption, idempotent receipts, and interactive approval /
//! question resolution RPC handlers.

use std::collections::HashSet;

use pigcode_protocol::domain::{CommandReceipt, MAX_MESSAGE_ATTACHMENTS, RunId, RunStatus};
use pigcode_protocol::methods::{
    self, CommandReceiptParams, CommandReceiptResult, RequestDetailsParams, RequestDetailsResult,
    RunAnswerQuestionParams, RunAnswerQuestionResult, RunInterruptParams, RunRespondApprovalParams,
    RunRespondApprovalResult, RunStartParams, RunStartResult, RunSteerParams,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::{Value, json};

use crate::agents::{StartRunRequest, SteerRunRequest, TurnImageAttachment};
use crate::rpc::desktop::management::resolve_agent_instance;
use crate::rpc::desktop::{
    DesktopRpcInner, RpcResult, decode_required_params, encode_result, map_approval_error,
    map_scheduler_error, map_storage_error,
};
use crate::storage::{ReceiptLookup, compute_request_fingerprint};

/// `run.start` — idempotently starts or queues a new Agent run on an existing thread.
pub(crate) async fn run_start(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: RunStartParams = decode_required_params(params)?;
    if parsed.command_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "commandId must not be empty",
        ));
    }
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.text.trim().is_empty() && parsed.attachment_ids.is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "text or attachmentIds must not be empty",
        ));
    }
    if parsed.attachment_ids.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!(
                "attachmentIds length {} exceeds maximum {MAX_MESSAGE_ATTACHMENTS}",
                parsed.attachment_ids.len()
            ),
        ));
    }
    let mut seen_attachments = HashSet::with_capacity(parsed.attachment_ids.len());
    for att_id in &parsed.attachment_ids {
        if att_id.0.trim().is_empty() {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "attachmentIds entries must not be empty",
            ));
        }
        if !seen_attachments.insert(att_id.0.as_str()) {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!("duplicate attachmentId `{}`", att_id.0),
            ));
        }
    }

    let _cmd_guard = inner.lock_command_id(&parsed.command_id).await;

    let canonical_params = serde_json::to_value(&parsed).map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to canonicalize run.start params: {err}"),
        )
    })?;
    let fingerprint = compute_request_fingerprint(methods::shared::RUN_START, &canonical_params);

    match inner
        .deps
        .storage
        .check_command_receipt(parsed.command_id.clone(), Some(fingerprint.clone()))
        .await
        .map_err(map_storage_error)?
    {
        ReceiptLookup::Replayed(receipt) => {
            let replayed = reconstruct_run_start_replay(inner, receipt).await?;
            return encode_result(&replayed);
        }
        ReceiptLookup::Missing => {}
    }

    let thread = inner
        .deps
        .storage
        .get_thread(parsed.thread_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            )
        })?;

    let target_instance_key = parsed
        .instance_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| thread.default_instance_id.clone())
        .unwrap_or_else(|| thread.default_agent_id.clone());

    let resolved_agent = resolve_agent_instance(inner, &target_instance_key)?;

    let committed_attachments = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        inner
            .deps
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), thread.id.clone())
            .await
            .map_err(map_storage_error)?
    };
    let turn_attachments: Vec<TurnImageAttachment> = committed_attachments
        .into_iter()
        .map(|att| TurnImageAttachment {
            meta: att.meta,
            path: att.path,
        })
        .collect();

    let mut req = StartRunRequest::new(thread.id, parsed.text);
    req.attachments = turn_attachments;
    req.skill_refs = parsed.skill_refs;
    req.agent_id = Some(resolved_agent.agent_id);
    req.instance_id = Some(resolved_agent.instance_id);
    req.model_id = parsed.model_id.or(resolved_agent.default_model_id);
    req.effort = normalize_effort_param(parsed.effort);
    req.permission_mode = parsed.permission_mode;
    req.plan_mode = parsed.plan_mode;
    req.launch_config = Some(resolved_agent.launch_config);

    let started = inner
        .deps
        .scheduler
        .start_run(req)
        .await
        .map_err(map_scheduler_error)?;

    let stored_payload = json!({
        "runId": started.run_id,
        "threadId": started.thread_id,
        "status": started.initial_status,
    });
    let receipt = inner
        .deps
        .storage
        .record_command_receipt(parsed.command_id, Some(fingerprint), stored_payload)
        .await
        .map_err(map_storage_error)?
        .into_receipt();

    encode_result(&RunStartResult {
        receipt,
        run_id: started.run_id,
        status: started.initial_status,
    })
}

/// `run.interrupt` — interrupts an active or queued Agent run on `threadId`.
pub(crate) async fn run_interrupt(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: RunInterruptParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    if inner
        .deps
        .storage
        .get_thread(parsed.thread_id.clone())
        .await
        .map_err(map_storage_error)?
        .is_none()
    {
        return Err(RpcError::new(
            ErrorCode::NotFound,
            format!("thread not found: {}", parsed.thread_id.0),
        ));
    }

    let result = inner
        .deps
        .scheduler
        .interrupt_run(&parsed.thread_id, parsed.run_id.as_ref())
        .await
        .map_err(map_scheduler_error)?;

    encode_result(&result)
}

/// `run.steer` — attempts to inject a live mid-turn follow-up message into an active run.
pub(crate) async fn run_steer(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: RunSteerParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.text.trim().is_empty()
        && parsed.attachment_ids.is_empty()
        && parsed.skill_refs.is_empty()
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "text, attachmentIds, or skillRefs must not be empty",
        ));
    }
    if parsed.attachment_ids.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!("too many attachmentIds (max {MAX_MESSAGE_ATTACHMENTS})"),
        ));
    }

    let thread = inner
        .deps
        .storage
        .get_thread(parsed.thread_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            )
        })?;

    let committed_attachments = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        inner
            .deps
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), thread.id.clone())
            .await
            .map_err(map_storage_error)?
    };
    let turn_attachments: Vec<TurnImageAttachment> = committed_attachments
        .into_iter()
        .map(|att| TurnImageAttachment {
            meta: att.meta,
            path: att.path,
        })
        .collect();

    let result = inner
        .deps
        .scheduler
        .steer_run(SteerRunRequest {
            thread_id: thread.id,
            run_id: parsed.run_id,
            prompt: parsed.text,
            attachments: turn_attachments,
            skill_refs: parsed.skill_refs,
        })
        .await
        .map_err(map_scheduler_error)?;

    encode_result(&result)
}

/// `command.receipt` — fetches a previously stored idempotent command receipt by `commandId`.
pub(crate) async fn command_receipt(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: CommandReceiptParams = decode_required_params(params)?;
    if parsed.command_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "commandId must not be empty",
        ));
    }

    let receipt = inner
        .deps
        .storage
        .get_command_receipt(parsed.command_id)
        .await
        .map_err(map_storage_error)?;

    encode_result(&CommandReceiptResult { receipt })
}

/// `request.details` — returns full details of a pending approval or interactive question request.
pub(crate) async fn request_details(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: RequestDetailsParams = decode_required_params(params)?;
    if parsed.request_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "requestId must not be empty",
        ));
    }

    let request = inner
        .deps
        .scheduler
        .approvals()
        .get_request_view(&parsed.request_id)
        .await
        .map_err(map_approval_error)?;

    encode_result(&RequestDetailsResult { request })
}

/// `run.respondApproval` — applies `allow-once`, `allow-for-session`, or `deny` to a pending approval.
pub(crate) async fn run_respond_approval(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: RunRespondApprovalParams = decode_required_params(params)?;
    if parsed.request_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "requestId must not be empty",
        ));
    }

    let state = inner
        .deps
        .scheduler
        .approvals()
        .respond_approval(&parsed.request_id, parsed.decision, parsed.reason)
        .await
        .map_err(map_approval_error)?;

    encode_result(&RunRespondApprovalResult { state })
}

/// `run.answerQuestion` — delivers structured user answers to a pending `AskUserQuestion` prompt.
pub(crate) async fn run_answer_question(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: RunAnswerQuestionParams = decode_required_params(params)?;
    if parsed.request_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "requestId must not be empty",
        ));
    }

    let state = inner
        .deps
        .scheduler
        .approvals()
        .answer_question(&parsed.request_id, parsed.answers)
        .await
        .map_err(map_approval_error)?;

    encode_result(&RunAnswerQuestionResult { state })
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

async fn reconstruct_run_start_replay(
    inner: &DesktopRpcInner,
    receipt: CommandReceipt,
) -> Result<RunStartResult, RpcError> {
    let run_id = receipt
        .result
        .get("runId")
        .and_then(Value::as_str)
        .map(|s| RunId(s.to_owned()))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::InternalError,
                "stored run.start receipt is missing runId",
            )
        })?;

    let stored_status = receipt
        .result
        .get("status")
        .cloned()
        .and_then(|v| serde_json::from_value::<RunStatus>(v).ok())
        .unwrap_or(RunStatus::Running);

    let status = match inner
        .deps
        .storage
        .get_run(run_id.clone())
        .await
        .map_err(map_storage_error)?
    {
        Some(live) => live.status,
        None => stored_status,
    };

    Ok(RunStartResult {
        receipt,
        run_id,
        status,
    })
}
