//! Mobile interactive approval and user-question RPC handlers
//! (`request.details`, `run.respondApproval`, `run.answerQuestion`).

use pigcode_protocol::PendingRequestView;
use pigcode_protocol::methods::{
    RequestDetailsParams, RequestDetailsResult, RunAnswerQuestionParams, RunAnswerQuestionResult,
    RunRespondApprovalParams, RunRespondApprovalResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage};
use serde_json::Value;

use super::{
    MobileRpcDispatcher, map_approval_error, map_storage_error, parse_required_params,
    reject_if_bot_channel_thread, rpc_err, rpc_ok,
};

async fn guard_mobile_pending_request(
    dispatcher: &MobileRpcDispatcher,
    id: &str,
    request_id: &pigcode_protocol::domain::RequestId,
) -> Option<RpcMessage> {
    match dispatcher
        .inner()
        .storage
        .get_pending_request(request_id.clone())
        .await
    {
        Ok(Some(req)) => reject_if_bot_channel_thread(dispatcher, id, &req.thread_id).await,
        Ok(None) => None,
        Err(err) => Some(map_storage_error(id.to_owned(), err)),
    }
}

/// Redacts private host-local Chrome tab picker options (both tab titles in `label` and URLs in
/// `description`) before any `PendingRequestView` leaves the host for Mobile clients.
pub(crate) fn redact_private_request_view_for_mobile(view: &mut PendingRequestView) {
    let Some(ref mut questions) = view.questions else {
        return;
    };
    for question in questions.iter_mut() {
        if crate::storage::is_private_chrome_picker_question_id(&question.id) {
            for (idx, opt) in question.options.iter_mut().enumerate() {
                if opt.label != "取消接入" {
                    opt.label = format!("桌面浏览器标签页 #{}", idx + 1);
                }
                if opt.description.is_some() {
                    opt.description = Some("请在桌面端确认目标浏览器标签页".to_owned());
                }
            }
        }
    }
}

/// Handles `request.details`.
pub(crate) async fn handle_request_details(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RequestDetailsParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.request_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "requestId must not be empty");
    }
    if let Some(err) = guard_mobile_pending_request(dispatcher, &id, &parsed.request_id).await {
        return err;
    }

    let mut request = match dispatcher
        .inner()
        .scheduler
        .approvals()
        .get_request_view(&parsed.request_id)
        .await
    {
        Ok(Some(view)) => match dispatcher
            .inner()
            .storage
            .get_thread_bot_kind(&view.thread_id)
            .await
        {
            Ok(Some((None, pigcode_protocol::BotThreadKind::User))) => Some(view),
            Ok(_) => Some(super::bots::sanitize_bot_pending_request_for_mobile(view)),
            Err(err) => return map_storage_error(id, err),
        },
        Ok(None) => None,
        Err(err) => return map_approval_error(id, err),
    };

    // Never expose host Chrome tab titles/URLs to Mobile clients; local Chrome tab selection
    // stays private to the desktop host.
    if let Some(ref mut view) = request {
        redact_private_request_view_for_mobile(view);
    }

    let result = RequestDetailsResult { request };
    rpc_ok(id, &result)
}

/// Handles `run.respondApproval`.
pub(crate) async fn handle_respond_approval(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let updated_input = params
        .as_ref()
        .and_then(|v| v.get("updatedInput").or_else(|| v.get("updated_input")))
        .filter(|v| !v.is_null())
        .cloned();
    let parsed: RunRespondApprovalParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.request_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "requestId must not be empty");
    }
    if let Some(err) = guard_mobile_pending_request(dispatcher, &id, &parsed.request_id).await {
        return err;
    }
    // P1 #10: Prevent Mobile from blind-approving a Bot-thread interactive tool approval whose
    // command/input/summary was path-redacted on Mobile (fail-closed on lookup errors).
    if parsed.decision != pigcode_protocol::domain::ApprovalDecision::Deny {
        let view = match dispatcher
            .inner()
            .scheduler
            .approvals()
            .get_request_view(&parsed.request_id)
            .await
        {
            Ok(view) => view,
            Err(err) => return map_approval_error(id, err),
        };
        if let Some(view) = view {
            let is_bot_thread = match dispatcher
                .inner()
                .storage
                .get_thread_bot_kind(&view.thread_id)
                .await
            {
                Ok(Some((None, pigcode_protocol::BotThreadKind::User))) => false,
                Ok(_) => true,
                Err(err) => return map_storage_error(id, err),
            };
            if is_bot_thread
                && super::bots::sanitize_bot_pending_request_for_mobile(view.clone()) != view
            {
                return rpc_err(
                    id,
                    ErrorCode::Forbidden,
                    "该审批请求包含已被手机端脱敏的本机路径，请在桌面端核对并批准完整操作",
                );
            }
        }
    }

    match dispatcher
        .inner()
        .scheduler
        .approvals()
        .respond_approval_with_input(
            &parsed.request_id,
            parsed.decision,
            parsed.reason,
            updated_input,
        )
        .await
    {
        Ok(state) => rpc_ok(id, &RunRespondApprovalResult { state }),
        Err(err) => map_approval_error(id, err),
    }
}

/// Handles `run.answerQuestion`.
pub(crate) async fn handle_answer_question(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: RunAnswerQuestionParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.request_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "requestId must not be empty");
    }
    if let Some(err) = guard_mobile_pending_request(dispatcher, &id, &parsed.request_id).await {
        return err;
    }
    if parsed
        .answers
        .iter()
        .any(|answer| answer.question_id.trim().is_empty())
    {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "every answer must include a non-empty questionId",
        );
    }

    // Host-local Chrome tab selection stays strictly desktop-local; Mobile cannot answer it.
    let answer_targets_private_picker = parsed
        .answers
        .iter()
        .any(|answer| crate::storage::is_private_chrome_picker_question_id(&answer.question_id));
    if answer_targets_private_picker {
        return rpc_err(
            id,
            ErrorCode::Forbidden,
            "本机浏览器标签页选择仅允许在桌面端确认",
        );
    }
    if let Ok(Some(view)) = dispatcher
        .inner()
        .scheduler
        .approvals()
        .get_request_view(&parsed.request_id)
        .await
        && view.questions.as_ref().is_some_and(|questions| {
            questions
                .iter()
                .any(|q| crate::storage::is_private_chrome_picker_question_id(&q.id))
        })
    {
        return rpc_err(
            id,
            ErrorCode::Forbidden,
            "本机浏览器标签页选择仅允许在桌面端确认",
        );
    }

    match dispatcher
        .inner()
        .scheduler
        .approvals()
        .answer_question(&parsed.request_id, parsed.answers)
        .await
    {
        Ok(state) => rpc_ok(id, &RunAnswerQuestionResult { state }),
        Err(err) => map_approval_error(id, err),
    }
}
