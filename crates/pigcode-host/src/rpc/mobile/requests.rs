//! Mobile interactive approval and user-question RPC handlers
//! (`request.details`, `run.respondApproval`, `run.answerQuestion`).

use pigcode_protocol::methods::{
    RequestDetailsParams, RequestDetailsResult, RunAnswerQuestionParams, RunAnswerQuestionResult,
    RunRespondApprovalParams, RunRespondApprovalResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage};
use serde_json::Value;

use super::{MobileRpcDispatcher, map_approval_error, parse_required_params, rpc_err, rpc_ok};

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

    let mut request = match dispatcher
        .inner()
        .scheduler
        .approvals()
        .get_request_view(&parsed.request_id)
        .await
    {
        Ok(view) => view,
        Err(err) => return map_approval_error(id, err),
    };

    // Never expose host Chrome tab titles/URLs to Mobile clients; local Chrome tab selection
    // stays private to the desktop host.
    if let Some(ref mut view) = request
        && let Some(ref mut questions) = view.questions
    {
        for question in questions.iter_mut() {
            let is_private_chrome_picker = question.id.starts_with("select_local-chrome-")
                || question.id.starts_with("select_managed-chrome-")
                || question.id.starts_with("select_remote-cdp-");
            if is_private_chrome_picker {
                for opt in &mut question.options {
                    if opt.description.is_some() {
                        opt.description = Some("请在桌面端确认目标浏览器标签页".to_owned());
                    }
                }
            }
        }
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
    let parsed: RunRespondApprovalParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.request_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "requestId must not be empty");
    }

    match dispatcher
        .inner()
        .scheduler
        .approvals()
        .respond_approval(&parsed.request_id, parsed.decision, parsed.reason)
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
