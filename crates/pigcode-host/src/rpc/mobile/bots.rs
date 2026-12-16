//! Mobile restricted-role JSON-RPC 2.0 handlers for the 20 shared Pigcode Bots methods,
//! enforcing strict `DeviceRole::Mobile` redaction (`excluded_folders`, `precheck_cmd`, and
//! host filesystem paths are unconditionally stripped).

use pigcode_protocol::bots::{
    BotChannelListParams, BotChannelMessagesParams, BotChannelRetryParams, BotChannelSendParams,
    BotConnectorPairingListParams, BotConnectorPairingResolveParams, BotDetail, BotEstopSetParams,
    BotEstopStatus, BotGetParams, BotGetResult, BotItemAnswerParams, BotItemAnswerResult,
    BotItemListParams, BotItemSnoozeParams, BotItemSnoozeResult, BotItemSummary,
    BotLearningDecideParams, BotLearningListParams, BotListParams, BotRoutineIdParams,
    BotRoutineListParams, BotRoutineListResult, BotRoutineRunNowResult, BotRoutineRunSummary,
    BotRoutineSummary, BotRoutineToggleParams, BotRoutineToggleResult, BotSummary,
    BotTaskArchiveParams, BotTaskArchiveResult, BotTaskCreateParams, BotTaskCreateResult,
    BotTaskListParams, BotTaskListResult, BotTaskSummary, BotTopicNewParams, InitiatorKind,
};
use pigcode_protocol::domain::{DeviceRole, sanitize_host_paths_for_mobile};
use pigcode_protocol::rpc::{ErrorCode, RpcMessage};
use serde_json::Value;
use tracing::warn;

use crate::bots::{BotError, BotRoutineScheduler, BotService};
use crate::storage::DEFAULT_BOT_LOG_LIMIT;
use crate::transport::AuthenticatedPeer;

use super::{
    MobileRpcDispatcher, map_scheduler_error, map_storage_error, parse_optional_params,
    parse_required_params, rpc_err, rpc_ok,
};

fn require_bot_service(
    dispatcher: &MobileRpcDispatcher,
    id: &str,
) -> Result<BotService, RpcMessage> {
    dispatcher.bot_service().ok_or_else(|| {
        rpc_err(
            id.to_owned(),
            ErrorCode::InternalError,
            "当前主机未启用 Bot 服务",
        )
    })
}

fn require_routine_scheduler(
    dispatcher: &MobileRpcDispatcher,
    id: &str,
) -> Result<BotRoutineScheduler, RpcMessage> {
    dispatcher.routine_scheduler().ok_or_else(|| {
        rpc_err(
            id.to_owned(),
            ErrorCode::InternalError,
            "当前主机未启动 Bot 例程调度器",
        )
    })
}

fn sanitize_mobile_error_text(raw: &str) -> String {
    // First redact backticked host paths that may contain spaces (e.g. macOS default
    // `~/Library/Application Support/Pigcode/...`) before token-level path sanitization.
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find('`') {
            let inner = &after_open[..close];
            let trimmed = inner.trim();
            let looks_abs_path = trimmed.starts_with('/')
                || trimmed.starts_with("~/")
                || trimmed.starts_with("~\\")
                || trimmed.starts_with("\\\\")
                || (trimmed.len() >= 3
                    && trimmed.as_bytes()[0].is_ascii_alphabetic()
                    && trimmed.as_bytes()[1] == b':'
                    && matches!(trimmed.as_bytes()[2], b'\\' | b'/'));
            if looks_abs_path && !trimmed.contains('\n') {
                out.push_str("`[host path]`");
            } else {
                out.push('`');
                out.push_str(inner);
                out.push('`');
            }
            rest = &after_open[close + 1..];
        } else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    sanitize_host_paths_for_mobile(&out)
}

fn sanitize_rpc_failure_for_mobile(msg: RpcMessage) -> RpcMessage {
    match msg {
        RpcMessage::Failure(mut failure) => {
            failure.error.message = sanitize_mobile_error_text(&failure.error.message);
            RpcMessage::Failure(failure)
        }
        other => other,
    }
}

/// Maps a [`BotError`] onto a mobile-safe JSON-RPC failure without leaking host filesystem paths.
pub(crate) fn map_bot_error(id: String, err: BotError) -> RpcMessage {
    let raw = match err {
        BotError::Storage(storage_err) => map_storage_error(id, storage_err),
        BotError::Scheduler(sched_err) => map_scheduler_error(id, sched_err),
        BotError::Git(git_err) => {
            warn!(error = %git_err, "git error while handling mobile Bot RPC");
            let code = git_err.error_code();
            let safe_msg = match git_err {
                crate::git::GitError::NotAGitRepository { .. } => "目标项目不是有效的 Git 仓库",
                crate::git::GitError::CommandTimedOut { .. } => "主机 Git 操作超时，请稍后重试",
                crate::git::GitError::InvalidBranchName { .. } => "Git 分支名格式无效",
                crate::git::GitError::BranchAlreadyExists { .. } => "目标 Git 分支已存在",
                crate::git::GitError::InvalidPath { .. }
                | crate::git::GitError::InvalidSubdir { .. } => "目标路径无效",
                crate::git::GitError::InvalidCursor { .. } => "分页游标无效",
                crate::git::GitError::InvalidRevision { .. } => "Git 修订标识无效",
                _ => "主机 Git 操作失败，请在桌面端查看详情",
            };
            rpc_err(id, code, safe_msg)
        }
        BotError::Config(cfg_err) => {
            warn!(error = %cfg_err, "internal bot config error while handling mobile RPC");
            rpc_err(id, ErrorCode::InternalError, "主机 Bot 内部配置错误")
        }
        BotError::Io { path, source } => {
            warn!(path = %path.display(), error = %source, "internal bot I/O error while handling mobile RPC");
            rpc_err(id, ErrorCode::InternalError, "主机 Bot 内部存储读写失败")
        }
        BotError::OwnershipMismatch { slug, .. } => {
            warn!(slug = %slug, "bot home ownership mismatch while handling mobile RPC");
            rpc_err(id, ErrorCode::Conflict, "Bot 工作目录归属校验冲突")
        }
        BotError::InvalidInput(msg) => rpc_err(id, ErrorCode::InvalidParams, msg),
        BotError::NotFound(msg) => rpc_err(id, ErrorCode::NotFound, msg),
        BotError::Conflict(msg) | BotError::RetryLater(msg) => {
            rpc_err(id, ErrorCode::Conflict, msg)
        }
        BotError::Forbidden(msg) => rpc_err(id, ErrorCode::Forbidden, msg),
        other @ BotError::EstopEngaged(_) => rpc_err(id, ErrorCode::Conflict, other.to_string()),
    };
    sanitize_rpc_failure_for_mobile(raw)
}

pub(crate) fn sanitize_bot_summary_for_mobile(mut bot: BotSummary) -> BotSummary {
    bot.name = sanitize_host_paths_for_mobile(&bot.name);
    bot.title = sanitize_host_paths_for_mobile(&bot.title);
    bot.description = sanitize_host_paths_for_mobile(&bot.description);
    bot.last_preview = bot.last_preview.map(|s| sanitize_host_paths_for_mobile(&s));
    bot
}

fn sanitize_json_paths_for_mobile(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(sanitize_host_paths_for_mobile(s)),
        Value::Array(items) => {
            Value::Array(items.iter().map(sanitize_json_paths_for_mobile).collect())
        }
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| {
                    (
                        sanitize_host_paths_for_mobile(k),
                        sanitize_json_paths_for_mobile(v),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn sanitize_approval_payload_for_mobile(approval: &mut pigcode_protocol::domain::ApprovalPayload) {
    approval.tool_name = sanitize_host_paths_for_mobile(&approval.tool_name);
    approval.summary = approval
        .summary
        .as_deref()
        .map(sanitize_host_paths_for_mobile);
    approval.command = approval
        .command
        .as_deref()
        .map(sanitize_host_paths_for_mobile);
    approval.input = approval.input.as_ref().map(sanitize_json_paths_for_mobile);
}

fn sanitize_questions_for_mobile(questions: &mut [pigcode_protocol::domain::QuestionItem]) {
    for q in questions {
        q.header = q.header.as_deref().map(sanitize_host_paths_for_mobile);
        q.question = sanitize_host_paths_for_mobile(&q.question);
        for opt in &mut q.options {
            opt.label = sanitize_host_paths_for_mobile(&opt.label);
            opt.description = opt
                .description
                .as_deref()
                .map(sanitize_host_paths_for_mobile);
        }
    }
}

/// Sanitizes Bot-thread interactive [`pigcode_protocol::domain::PendingRequestView`] payloads
/// (tool approval summaries/commands/JSON inputs and interactive questions) before delivering to
/// Mobile clients so `BotHome` and local filesystem paths never leak (P1 #10).
pub(crate) fn sanitize_bot_pending_request_for_mobile(
    mut view: pigcode_protocol::domain::PendingRequestView,
) -> pigcode_protocol::domain::PendingRequestView {
    if let Some(ref mut approval) = view.approval {
        sanitize_approval_payload_for_mobile(approval);
    }
    if let Some(ref mut questions) = view.questions {
        sanitize_questions_for_mobile(questions);
    }
    view
}

/// Sanitizes Bot-thread [`pigcode_protocol::domain::ThreadSummary`] titles before delivering to
/// Mobile clients so host filesystem paths never leak through thread updates or live broadcasts.
pub(crate) fn sanitize_bot_thread_summary_for_mobile(
    mut thread: pigcode_protocol::domain::ThreadSummary,
) -> pigcode_protocol::domain::ThreadSummary {
    thread.title = sanitize_host_paths_for_mobile(&thread.title);
    thread
}

/// Sanitizes Bot-thread [`pigcode_protocol::domain::ThreadEvent`] payloads across all text-bearing
/// variants before delivering them to Mobile clients so host filesystem paths never leak through
/// timeline RPCs or live streams.
pub(crate) fn sanitize_bot_thread_event_for_mobile(
    mut event: pigcode_protocol::domain::ThreadEvent,
) -> pigcode_protocol::domain::ThreadEvent {
    use pigcode_protocol::domain::ThreadEventPayload;
    match &mut event.payload {
        ThreadEventPayload::MessageUser { text, .. }
        | ThreadEventPayload::MessageAssistant { text, .. }
        | ThreadEventPayload::Reasoning { text, .. } => {
            *text = sanitize_host_paths_for_mobile(text);
        }
        ThreadEventPayload::PlanUpdated { steps } => {
            for step in steps {
                step.title = sanitize_host_paths_for_mobile(&step.title);
            }
        }
        ThreadEventPayload::RunInterrupted { reason } => {
            *reason = reason.as_deref().map(sanitize_host_paths_for_mobile);
        }
        ThreadEventPayload::CheckpointCreated { label, .. } => {
            *label = label.as_deref().map(sanitize_host_paths_for_mobile);
        }
        ThreadEventPayload::ApprovalRequested { approval, .. } => {
            sanitize_approval_payload_for_mobile(approval);
        }
        ThreadEventPayload::QuestionRequested { questions, .. } => {
            sanitize_questions_for_mobile(questions);
        }
        ThreadEventPayload::QuestionAnswered { answers, .. } => {
            for answer in answers {
                for sel in &mut answer.selected {
                    *sel = sanitize_host_paths_for_mobile(sel);
                }
                answer.custom_text = answer
                    .custom_text
                    .as_deref()
                    .map(sanitize_host_paths_for_mobile);
            }
        }
        ThreadEventPayload::ToolStarted {
            tool_name,
            summary,
            input,
            ..
        } => {
            *tool_name = sanitize_host_paths_for_mobile(tool_name);
            *summary = summary.as_deref().map(sanitize_host_paths_for_mobile);
            *input = input.as_ref().map(sanitize_json_paths_for_mobile);
        }
        ThreadEventPayload::ToolCompleted {
            tool_name, output, ..
        } => {
            *tool_name = sanitize_host_paths_for_mobile(tool_name);
            *output = output.as_deref().map(sanitize_host_paths_for_mobile);
        }
        ThreadEventPayload::RunFailed { message, .. } => {
            *message = sanitize_host_paths_for_mobile(message);
        }
        ThreadEventPayload::Notice { message, .. } => {
            *message = sanitize_host_paths_for_mobile(message);
        }
        ThreadEventPayload::SubagentStarted { name, prompt, .. } => {
            *name = name.as_deref().map(sanitize_host_paths_for_mobile);
            *prompt = prompt.as_deref().map(sanitize_host_paths_for_mobile);
        }
        ThreadEventPayload::SubagentCompleted { summary, .. } => {
            *summary = summary.as_deref().map(sanitize_host_paths_for_mobile);
        }
        _ => {}
    }
    event
}

pub(crate) fn sanitize_bot_detail_for_mobile(detail: BotDetail) -> BotDetail {
    let mut detail = detail.for_role(DeviceRole::Mobile);
    detail.summary = sanitize_bot_summary_for_mobile(detail.summary);
    detail
}

pub(crate) fn sanitize_bot_task_for_mobile(mut task: BotTaskSummary) -> BotTaskSummary {
    task.title = sanitize_host_paths_for_mobile(&task.title);
    task.hold_reason = task.hold_reason.map(|s| sanitize_host_paths_for_mobile(&s));
    task
}

fn sanitize_item_field_for_mobile(source: &str, text: &str) -> String {
    let urls_scrubbed = crate::storage::redact_urls_in_text(text, source == "connector-outbound");
    sanitize_host_paths_for_mobile(&urls_scrubbed)
}

fn sanitize_item_prompt_for_mobile(source: &str, prompt: &str) -> String {
    let urls_scrubbed = if source == "connector-outbound" {
        crate::storage::redact_connector_prompt_text(prompt)
    } else {
        crate::storage::redact_urls_in_text(prompt, false)
    };
    sanitize_host_paths_for_mobile(&urls_scrubbed)
}

pub(crate) fn sanitize_bot_item_for_mobile(mut item: BotItemSummary) -> BotItemSummary {
    let source = item.source.clone();
    let sanitized_title = sanitize_item_field_for_mobile(&source, &item.title);
    item.title = if sanitized_title.trim().is_empty() {
        "待处理事项".to_owned()
    } else {
        sanitized_title
    };
    item.description = sanitize_item_field_for_mobile(&source, &item.description);
    item.wait_reason = item
        .wait_reason
        .map(|s| sanitize_item_field_for_mobile(&source, &s));
    item.close_note = item
        .close_note
        .map(|s| sanitize_item_field_for_mobile(&source, &s));
    if let Some(ref mut question) = item.question {
        question.prompt = sanitize_item_prompt_for_mobile(&source, &question.prompt);
        question.options = question
            .options
            .iter()
            .map(|opt| sanitize_item_field_for_mobile(&source, opt))
            .collect();
    }
    item
}

fn item_redacted_for_mobile(item: &crate::storage::BotItemRecord) -> bool {
    let source = item.source.as_str();
    sanitize_item_field_for_mobile(source, &item.title) != item.title
        || sanitize_item_field_for_mobile(source, &item.description) != item.description
        || item.question.as_ref().is_some_and(|question| {
            sanitize_item_prompt_for_mobile(source, &question.prompt) != question.prompt
                || question
                    .options
                    .iter()
                    .any(|opt| sanitize_item_field_for_mobile(source, opt) != *opt)
        })
}

pub(crate) fn sanitize_bot_routine_for_mobile(routine: BotRoutineSummary) -> BotRoutineSummary {
    let mut routine = routine.for_role(DeviceRole::Mobile);
    routine.name = sanitize_host_paths_for_mobile(&routine.name);
    routine.prompt = sanitize_host_paths_for_mobile(&routine.prompt);
    routine.auto_paused_reason = routine
        .auto_paused_reason
        .map(|s| sanitize_host_paths_for_mobile(&s));
    routine
}

pub(crate) fn sanitize_routine_run_for_mobile(
    mut run: BotRoutineRunSummary,
) -> BotRoutineRunSummary {
    run.summary = run.summary.map(|s| sanitize_host_paths_for_mobile(&s));
    run
}

pub(crate) fn sanitize_estop_for_mobile(mut estop: BotEstopStatus) -> BotEstopStatus {
    estop.reason = estop.reason.map(|r| sanitize_host_paths_for_mobile(&r));
    estop
}

fn check_non_empty_id(id: &str, raw: &str, field: &'static str) -> Result<(), RpcMessage> {
    if raw.trim().is_empty() {
        return Err(rpc_err(
            id.to_owned(),
            ErrorCode::InvalidParams,
            format!("{field} must not be empty"),
        ));
    }
    Ok(())
}

/// Handles `bot.list`.
pub(crate) async fn handle_bot_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_bots(parsed.include_archived).await {
        Ok(mut res) => {
            let hidden_by_bot = service
                .storage()
                .count_bot_channel_needs_you_by_bot()
                .await
                .unwrap_or_default();
            res.bots = res
                .bots
                .into_iter()
                .map(|mut bot| {
                    if let Some(&hidden) = hidden_by_bot.get(&bot.id) {
                        bot.needs_you_count = bot.needs_you_count.saturating_sub(hidden);
                    }
                    sanitize_bot_summary_for_mobile(bot)
                })
                .collect();
            res.estop = sanitize_estop_for_mobile(res.estop);
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.get` with strict `DeviceRole::Mobile` redaction (`excluded_folders` cleared).
pub(crate) async fn handle_bot_get(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotGetParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.get_bot(&parsed.bot_id).await {
        Ok(mut detail) => {
            if let Ok(hidden) = service
                .storage()
                .count_bot_channel_needs_you(&detail.summary.id)
                .await
            {
                detail.summary.needs_you_count =
                    detail.summary.needs_you_count.saturating_sub(hidden);
            }
            rpc_ok(
                id,
                &BotGetResult {
                    bot: sanitize_bot_detail_for_mobile(detail),
                },
            )
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.task.list`.
pub(crate) async fn handle_bot_task_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotTaskListParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service
        .list_tasks(&parsed.bot_id, parsed.include_archived)
        .await
    {
        Ok(tasks) => rpc_ok(
            id,
            &BotTaskListResult {
                tasks: tasks
                    .into_iter()
                    .filter(|task| task.has_conversation != Some(false))
                    .map(sanitize_bot_task_for_mobile)
                    .collect(),
            },
        ),
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.task.create`.
pub(crate) async fn handle_bot_task_create(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotTaskCreateParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let initiator_ref = Some(format!("rpc:mobile:{}", peer.device_id.0));
    let result = if parsed.prompt.trim().is_empty()
        && parsed.project_id.is_none()
        && parsed.use_worktree != Some(true)
    {
        service
            .open_topic_for_client(
                &parsed.bot_id,
                &parsed.title,
                &format!("mobile:{}", peer.device_id.0),
            )
            .await
    } else {
        service
            .start_side_task(parsed, InitiatorKind::Person, initiator_ref, None, 0)
            .await
    };
    match result {
        Ok(task) => rpc_ok(
            id,
            &BotTaskCreateResult {
                task: sanitize_bot_task_for_mobile(task),
            },
        ),
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.task.archive` (supporting both archive and unarchive).
pub(crate) async fn handle_bot_task_archive(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotTaskArchiveParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    if let Err(resp) = check_non_empty_id(&id, &parsed.thread_id.0, "threadId") {
        return resp;
    }
    if let Some(err) = super::reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await
    {
        return err;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let res = if parsed.archived {
        service
            .archive_side_task(&parsed.bot_id, &parsed.thread_id, None)
            .await
    } else {
        service
            .unarchive_side_task(&parsed.bot_id, &parsed.thread_id)
            .await
    };
    match res {
        Ok(task) => rpc_ok(
            id,
            &BotTaskArchiveResult {
                task: sanitize_bot_task_for_mobile(task),
            },
        ),
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.item.list`.
pub(crate) async fn handle_bot_item_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotItemListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Some(ref bot_id) = parsed.bot_id
        && let Err(resp) = check_non_empty_id(&id, &bot_id.0, "botId")
    {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_mobile_visible_items(parsed).await {
        Ok(mut res) => {
            res.items = res
                .items
                .into_iter()
                .map(sanitize_bot_item_for_mobile)
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.item.answer` (recording `"mobile:<device_id>"` as the audit actor).
pub(crate) async fn handle_bot_item_answer(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotItemAnswerParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.item_id.0, "itemId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    let actor = format!("mobile:{}", peer.device_id.0);
    match service.storage().get_bot_item(&parsed.item_id).await {
        Ok(Some(item)) => {
            if let Some(ref tid) = item.thread_id
                && let Some(err) = super::reject_if_bot_channel_thread(dispatcher, &id, tid).await
            {
                return err;
            }
            // R8-P1-10: Routine `precheck_cmd` approval cards expose Desktop-only shell commands
            // and must never be answered/approved from Mobile.
            match service
                .storage()
                .is_precheck_approval_item(&parsed.item_id)
                .await
            {
                Ok(true) => {
                    return rpc_err(
                        id,
                        ErrorCode::Forbidden,
                        "例程预检审批仅限在桌面端查看与确认",
                    );
                }
                Ok(false) => {}
                Err(err) => return map_bot_error(id, err.into()),
            }
            if parsed.selected_option_index
                == Some(crate::storage::bot_approvals::APPROVAL_ALLOWED_OPTION)
                && matches!(item.source.as_str(), "host-policy" | "connector-outbound")
            {
                if item_redacted_for_mobile(&item) {
                    return rpc_err(id, ErrorCode::Forbidden, "请在桌面端核对并批准完整操作");
                }
                if item.source == "connector-outbound" {
                    let pending = match service
                        .storage()
                        .get_bot_connector_pending_delivery(&parsed.item_id)
                        .await
                    {
                        Ok(p) => p,
                        Err(err) => return map_bot_error(id, err.into()),
                    };
                    let payload_unredacted_and_shown = pending.is_some_and(|p| {
                        let body_scrubbed = sanitize_host_paths_for_mobile(
                            &crate::storage::redact_urls_in_text(&p.payload_text, false),
                        );
                        body_scrubbed == p.payload_text
                            && item
                                .question
                                .as_ref()
                                .is_some_and(|q| q.prompt.ends_with(&p.payload_text))
                    });
                    if !payload_unredacted_and_shown {
                        return rpc_err(id, ErrorCode::Forbidden, "请在桌面端核对并批准完整操作");
                    }
                }
            }
        }
        Err(err) => return map_bot_error(id, err.into()),
        Ok(None) => {}
    }
    match service.answer_item_with_actor(parsed, &actor).await {
        Ok(item) => {
            if let Some(scheduler) = dispatcher.routine_scheduler() {
                scheduler.wake();
            }
            rpc_ok(
                id,
                &BotItemAnswerResult {
                    item: sanitize_bot_item_for_mobile(item),
                },
            )
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.item.snooze`.
pub(crate) async fn handle_bot_item_snooze(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotItemSnoozeParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.item_id.0, "itemId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.storage().get_bot_item(&parsed.item_id).await {
        Ok(Some(item)) => {
            if let Some(ref tid) = item.thread_id
                && let Some(err) = super::reject_if_bot_channel_thread(dispatcher, &id, tid).await
            {
                return err;
            }
            match service
                .storage()
                .is_precheck_approval_item(&parsed.item_id)
                .await
            {
                Ok(true) => {
                    return rpc_err(
                        id,
                        ErrorCode::Forbidden,
                        "例程预检审批仅限在桌面端查看与确认",
                    );
                }
                Ok(false) => {}
                Err(err) => return map_bot_error(id, err.into()),
            }
        }
        Err(err) => return map_bot_error(id, err.into()),
        Ok(None) => {}
    }
    match service.snooze_item(parsed).await {
        Ok(item) => rpc_ok(
            id,
            &BotItemSnoozeResult {
                item: sanitize_bot_item_for_mobile(item),
            },
        ),
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.routine.list` with strict `DeviceRole::Mobile` redaction (`precheck_cmd` stripped).
pub(crate) async fn handle_bot_routine_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotRoutineListParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service
        .list_routines(&parsed.bot_id, DEFAULT_BOT_LOG_LIMIT)
        .await
    {
        Ok(res) => {
            let redacted = BotRoutineListResult {
                routines: res
                    .routines
                    .into_iter()
                    .map(sanitize_bot_routine_for_mobile)
                    .collect(),
                recent_runs: res
                    .recent_runs
                    .into_iter()
                    .map(sanitize_routine_run_for_mobile)
                    .collect(),
            };
            rpc_ok(id, &redacted)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.routine.runNow`.
pub(crate) async fn handle_bot_routine_run_now(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotRoutineIdParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.routine_id.0, "routineId") {
        return resp;
    }
    let scheduler = match require_routine_scheduler(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match scheduler.trigger_routine_now(&parsed.routine_id).await {
        Ok(run) => rpc_ok(
            id,
            &BotRoutineRunNowResult {
                run: sanitize_routine_run_for_mobile(run),
            },
        ),
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.routine.toggle` with `DeviceRole::Mobile` redaction (`precheck_cmd` stripped).
pub(crate) async fn handle_bot_routine_toggle(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotRoutineToggleParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.routine_id.0, "routineId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service
        .toggle_routine(&parsed.routine_id, parsed.enabled)
        .await
    {
        Ok(routine) => {
            if routine.enabled
                && let Some(scheduler) = dispatcher.routine_scheduler()
            {
                scheduler.wake();
            }
            rpc_ok(
                id,
                &BotRoutineToggleResult {
                    routine: sanitize_bot_routine_for_mobile(routine),
                },
            )
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.estop.get`.
pub(crate) fn handle_bot_estop_get(dispatcher: &MobileRpcDispatcher, id: String) -> RpcMessage {
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    rpc_ok(id, &sanitize_estop_for_mobile(service.estop_status()))
}

/// Handles `bot.estop.set`.
pub(crate) fn handle_bot_estop_set(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotEstopSetParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.set_estop(parsed.engaged, parsed.reason) {
        Ok(status) => {
            if !status.engaged
                && let Some(scheduler) = dispatcher.routine_scheduler()
            {
                scheduler.wake();
            }
            rpc_ok(id, &sanitize_estop_for_mobile(status))
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.learning.list` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_learning_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotLearningListParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_bot_learnings(parsed).await {
        Ok(mut res) => {
            res.proposals = res
                .proposals
                .into_iter()
                .map(|p| p.for_role(DeviceRole::Mobile))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.learning.decide` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_learning_decide(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotLearningDecideParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    if let Err(resp) = check_non_empty_id(&id, &parsed.proposal_id.0, "proposalId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    // P1 #7: Never allow Mobile to blind-approve a learning/skill proposal whose text or title
    // was redacted for Mobile (preventing unreviewed host paths from being written to MEMORY.md /
    // SKILL.md). Rejecting (`approve == false`) remains allowed from Mobile.
    if parsed.approve {
        match service
            .storage()
            .get_bot_learning_proposal(
                service.host_id(),
                parsed.bot_id.clone(),
                parsed.proposal_id.clone(),
            )
            .await
        {
            Ok(Some(raw_proposal)) => {
                if raw_proposal.for_role(DeviceRole::Mobile) != raw_proposal {
                    return rpc_err(
                        id,
                        ErrorCode::Forbidden,
                        "该学习提案包含已被手机端脱敏的本机路径，请在桌面端核对完整内容后再批准",
                    );
                }
            }
            Ok(None) => {}
            Err(err) => return map_bot_error(id, err.into()),
        }
    }
    match service.decide_bot_learning(parsed).await {
        Ok(mut res) => {
            res.proposal = res.proposal.for_role(DeviceRole::Mobile);
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.connector.pairingList` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_connector_pairing_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotConnectorPairingListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_bot_connector_pairings(parsed).await {
        Ok(mut res) => {
            res.requests = res
                .requests
                .into_iter()
                .map(|r| r.for_role(DeviceRole::Mobile))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.connector.pairingResolve` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_connector_pairing_resolve(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotConnectorPairingResolveParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.code, "code") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.resolve_bot_connector_pairing(parsed).await {
        Ok(mut res) => {
            res.request = res.request.for_role(DeviceRole::Mobile);
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.channel.list` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_channel_list(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotChannelListParams = match parse_optional_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_bot_channels(parsed).await {
        Ok(mut res) => {
            res.channels = res
                .channels
                .into_iter()
                .map(|ch| ch.for_role(DeviceRole::Mobile))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.channel.messages` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_channel_messages(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotChannelMessagesParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.channel_id.0, "channelId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.list_bot_channel_messages(parsed).await {
        Ok(mut res) => {
            res.messages = res
                .messages
                .into_iter()
                .map(|m| m.for_role(DeviceRole::Mobile))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.channel.send` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_channel_send(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotChannelSendParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.channel_id.0, "channelId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.send_bot_channel_message(parsed).await {
        Ok(mut res) => {
            res.message = res.message.for_role(DeviceRole::Mobile);
            res.dispatches = res
                .dispatches
                .into_iter()
                .map(|d| d.for_role(DeviceRole::Mobile))
                .collect();
            res.skipped_reasons = res
                .skipped_reasons
                .into_iter()
                .map(|r| sanitize_host_paths_for_mobile(&r))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.channel.retry` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_channel_retry(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotChannelRetryParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.channel_id.0, "channelId") {
        return resp;
    }
    if let Err(resp) = check_non_empty_id(&id, &parsed.message_id.0, "messageId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service.retry_bot_channel_dispatch(parsed).await {
        Ok(mut res) => {
            res.dispatches = res
                .dispatches
                .into_iter()
                .map(|d| d.for_role(DeviceRole::Mobile))
                .collect();
            rpc_ok(id, &res)
        }
        Err(err) => map_bot_error(id, err),
    }
}

/// Handles `bot.topic.new` with strict `DeviceRole::Mobile` path redaction.
pub(crate) async fn handle_bot_topic_new(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: BotTopicNewParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(resp) => return resp,
    };
    if let Err(resp) = check_non_empty_id(&id, &parsed.bot_id.0, "botId") {
        return resp;
    }
    let service = match require_bot_service(dispatcher, &id) {
        Ok(s) => s,
        Err(resp) => return resp,
    };
    match service
        .start_new_bot_topic(parsed, &format!("mobile:{}", peer.device_id.0))
        .await
    {
        Ok(res) => rpc_ok(id, &res.for_role(DeviceRole::Mobile)),
        Err(err) => map_bot_error(id, err),
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use pigcode_protocol::bots::{
        BotAvatarConfig, BotChangedParams, BotCreateParams, BotCreateResult, BotDocWriteParams,
        BotDocWriteResult, BotEstopChangedParams, BotEstopSetParams, BotEstopStatus, BotGetParams,
        BotGetResult, BotItemAnswerParams, BotItemAnswerResult, BotItemChangedParams,
        BotItemListParams, BotItemListResult, BotItemQuestion, BotItemSnoozeParams,
        BotItemSnoozeResult, BotItemStatus, BotListParams, BotListResult, BotPermissionLevel,
        BotRoutineIdParams, BotRoutineListParams, BotRoutineListResult, BotRoutineMissedPolicy,
        BotRoutineRunChangedParams, BotRoutineRunId, BotRoutineRunNowResult, BotRoutineRunStatus,
        BotRoutineRunSummary, BotRoutineSessionMode, BotRoutineToggleParams,
        BotRoutineToggleResult, BotRoutineTriggerKind, BotRoutineUpsertParams,
        BotRoutineUpsertResult, BotTaskArchiveParams, BotTaskArchiveResult, BotTaskCreateParams,
        BotTaskCreateResult, BotTaskListParams, BotTaskListResult, BotTaskState, BotUpdateParams,
        BotUpdateResult,
    };
    use pigcode_protocol::domain::{
        AgentModelOption, CommandId, DeviceId, DevicePlatform, DeviceRole, PermissionMode, RunId,
        ThreadId,
    };
    use pigcode_protocol::methods::{
        RunStartParams, RunStartResult, desktop_only, notifications, shared,
    };
    use pigcode_protocol::pairing::TransportChannel;
    use pigcode_protocol::rpc::{ErrorCode, RpcMessage, RpcNotification, RpcRequest};
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::{Notify, mpsc};
    use uuid::Uuid;

    use super::{map_bot_error, sanitize_bot_routine_for_mobile, sanitize_bot_summary_for_mobile};
    use crate::agents::{
        AdapterSessionHandle, AgentAdapter, AgentDetection, AgentError, AgentEvent, AgentFeatures,
        AgentLaunchConfig, AgentSlashCommand, BoxFuture, CreateSessionRequest, McpBridgeEndpoint,
        RunEventSink, SendTurnRequest, TurnOutcome,
    };
    use crate::bots::{BotError, BotItemAskParams};
    use crate::rpc::mobile::AgentInstanceConfig;
    use crate::storage::{NewBotItem, StorageError};
    use crate::transport::AuthenticatedPeer;
    use crate::{HostConfig, HostRuntime, HostStartOptions};

    #[derive(Debug, Clone)]
    struct CapturedTurn {
        thread_id: ThreadId,
        run_id: RunId,
        prompt: String,
        permission_mode: PermissionMode,
        mcp_endpoint: Option<McpBridgeEndpoint>,
    }

    type SendFn = Arc<
        dyn Fn(
                SendTurnRequest,
                Arc<dyn RunEventSink>,
            ) -> BoxFuture<'static, Result<TurnOutcome, AgentError>>
            + Send
            + Sync,
    >;

    struct TestAdapter {
        id: String,
        send_fn: SendFn,
        launch_configs: Arc<Mutex<Vec<AgentLaunchConfig>>>,
    }

    impl TestAdapter {
        fn recording(id: &str, turns: Arc<Mutex<Vec<CapturedTurn>>>) -> Arc<dyn AgentAdapter> {
            Self::recording_with_sessions(id, turns, Arc::new(Mutex::new(Vec::new())))
        }

        fn recording_with_sessions(
            id: &str,
            turns: Arc<Mutex<Vec<CapturedTurn>>>,
            launch_configs: Arc<Mutex<Vec<AgentLaunchConfig>>>,
        ) -> Arc<dyn AgentAdapter> {
            Arc::new(Self {
                id: id.to_owned(),
                launch_configs,
                send_fn: Arc::new(move |req, sink| {
                    let turns = Arc::clone(&turns);
                    Box::pin(async move {
                        let native_id = req
                            .native_session_id
                            .clone()
                            .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
                        turns
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                prompt: req.prompt.clone(),
                                permission_mode: req.policy.permission_mode,
                                mcp_endpoint: req.mcp_endpoint.clone(),
                            });
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "mobile-ok".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some(native_id),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            })
        }

        fn gated(
            id: &str,
            turns: Arc<Mutex<Vec<CapturedTurn>>>,
            started: Arc<Notify>,
            release: Arc<Notify>,
        ) -> Arc<dyn AgentAdapter> {
            Arc::new(Self {
                id: id.to_owned(),
                launch_configs: Arc::new(Mutex::new(Vec::new())),
                send_fn: Arc::new(move |req, sink| {
                    let turns = Arc::clone(&turns);
                    let started = Arc::clone(&started);
                    let release = Arc::clone(&release);
                    Box::pin(async move {
                        let native_id = req
                            .native_session_id
                            .clone()
                            .unwrap_or_else(|| format!("native_{}", Uuid::new_v4().simple()));
                        turns
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .push(CapturedTurn {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                prompt: req.prompt.clone(),
                                permission_mode: req.policy.permission_mode,
                                mcp_endpoint: req.mcp_endpoint.clone(),
                            });
                        started.notify_waiters();
                        release.notified().await;
                        sink.emit(AgentEvent::MessageAssistant {
                            text: "mobile-done".to_owned(),
                            parent_tool_use_id: None,
                        })
                        .await?;
                        Ok(TurnOutcome {
                            native_session_id: Some(native_id),
                            final_text: None,
                            stop_reason: Some("end_turn".to_owned()),
                            dispose_after_turn: false,
                            usage: None,
                        })
                    })
                }),
            })
        }
    }

    impl AgentAdapter for TestAdapter {
        fn id(&self) -> &str {
            &self.id
        }

        fn display_name(&self) -> &str {
            &self.id
        }

        fn features(&self) -> AgentFeatures {
            AgentFeatures {
                streaming_text: true,
                session_resume: true,
                mcp_http: true,
                ..AgentFeatures::default()
            }
        }

        fn detect<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<AgentDetection, AgentError>> {
            Box::pin(async {
                Ok(AgentDetection {
                    available: true,
                    version: Some("1.0.0".to_owned()),
                    binary_path: None,
                    auth: None,
                    reason: None,
                })
            })
        }

        fn list_models<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentModelOption>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn list_commands<'a>(
            &'a self,
            _config: &'a AgentLaunchConfig,
        ) -> BoxFuture<'a, Result<Vec<AgentSlashCommand>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn create_session<'a>(
            &'a self,
            request: CreateSessionRequest,
        ) -> BoxFuture<'a, Result<AdapterSessionHandle, AgentError>> {
            let launch_configs = Arc::clone(&self.launch_configs);
            Box::pin(async move {
                launch_configs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(request.launch_config.clone());
                Ok(AdapterSessionHandle {
                    session_id: format!("sess_{}", Uuid::new_v4().simple()),
                    native_session_id: request
                        .resume_native_session_id
                        .or_else(|| Some(format!("native_{}", Uuid::new_v4().simple()))),
                    live_only: false,
                })
            })
        }

        fn send<'a>(
            &'a self,
            request: SendTurnRequest,
            sink: Arc<dyn RunEventSink>,
        ) -> BoxFuture<'a, Result<TurnOutcome, AgentError>> {
            (self.send_fn)(request, sink)
        }

        fn interrupt<'a>(
            &'a self,
            _session_id: &'a str,
            _run_id: &'a RunId,
        ) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }

        fn dispose<'a>(&'a self, _session_id: &'a str) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn test_mobile_peer() -> AuthenticatedPeer {
        AuthenticatedPeer {
            connection_id: Uuid::new_v4(),
            device_id: DeviceId("dev-mobile-1".to_owned()),
            device_name: "iPhone Test".to_owned(),
            role: DeviceRole::Mobile,
            platform: DevicePlatform::Ios,
            channel: TransportChannel::Lan,
            protocol_version: 1,
            capabilities: Vec::new(),
        }
    }

    async fn boot_test_host(adapter: Arc<dyn AgentAdapter>) -> (tempfile::TempDir, HostRuntime) {
        let dir = tempdir().expect("host tempdir");
        let mut cfg = HostConfig::resolve(Some(dir.path())).expect("host config");
        cfg.lan_port = None;
        let mut opts = HostStartOptions::new(cfg);
        opts.lan_config_override = Some(None);
        opts.extra_adapters.push(adapter);
        let runtime = HostRuntime::start_with_options(opts)
            .await
            .expect("start HostRuntime");
        (dir, runtime)
    }

    async fn call_desktop_ok<P: Serialize, R: DeserializeOwned>(
        runtime: &HostRuntime,
        method: &str,
        params: Option<&P>,
    ) -> R {
        let encoded = params.map(|p| serde_json::to_value(p).expect("encode params"));
        let req = RpcRequest::new(format!("req-{}", Uuid::new_v4().simple()), method, encoded);
        let resp = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .dispatch_local(req)
            .await;
        match resp {
            RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode result"),
            RpcMessage::Failure(fail) => {
                panic!("desktop `{method}` failed: {:?}", fail.error)
            }
            other => panic!("unexpected desktop message: {other:?}"),
        }
    }

    async fn call_mobile_ok<P: Serialize, R: DeserializeOwned>(
        runtime: &HostRuntime,
        peer: &AuthenticatedPeer,
        method: &str,
        params: Option<&P>,
    ) -> R {
        let encoded = params.map(|p| serde_json::to_value(p).expect("encode params"));
        let req = RpcRequest::new(format!("mreq-{}", Uuid::new_v4().simple()), method, encoded);
        let resp = runtime
            .mobile_rpc()
            .expect("mobile rpc")
            .dispatch(peer, req)
            .await;
        match resp {
            RpcMessage::Success(ok) => serde_json::from_value(ok.result).expect("decode result"),
            RpcMessage::Failure(fail) => {
                panic!("mobile `{method}` failed: {:?}", fail.error)
            }
            other => panic!("unexpected mobile message: {other:?}"),
        }
    }

    async fn call_mobile_err(
        runtime: &HostRuntime,
        peer: &AuthenticatedPeer,
        method: &str,
        params: Option<Value>,
    ) -> ErrorCode {
        let req = RpcRequest::new(format!("mreq-{}", Uuid::new_v4().simple()), method, params);
        let resp = runtime
            .mobile_rpc()
            .expect("mobile rpc")
            .dispatch(peer, req)
            .await;
        match resp {
            RpcMessage::Failure(fail) => fail.error.code,
            other => panic!("expected failure for mobile `{method}`, got {other:?}"),
        }
    }

    async fn collect_notifications_for(
        rx: &mut mpsc::Receiver<RpcNotification>,
        window: Duration,
    ) -> Vec<RpcNotification> {
        let mut collected = Vec::new();
        let deadline = tokio::time::Instant::now() + window;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            match tokio::time::timeout(rem, rx.recv()).await {
                Ok(Some(notif)) => collected.push(notif),
                Ok(None) | Err(_) => break,
            }
        }
        collected
    }

    async fn send_mcp_http_post(endpoint: &McpBridgeEndpoint, body: &str) -> (u16, Value) {
        let parsed = url::Url::parse(&endpoint.url).expect("parse mcp url");
        let host = parsed.host_str().expect("host");
        let port = parsed.port().expect("port");
        let addr: SocketAddr = format!("{host}:{port}").parse().expect("socket addr");
        let mut stream = TcpStream::connect(addr).await.expect("connect mcp");
        let req = format!(
            "POST {} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            parsed.path(),
            body.len()
        );
        stream.write_all(req.as_bytes()).await.expect("write mcp");
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw).await.expect("read mcp");
        let text = String::from_utf8_lossy(&raw);
        let (head, payload) = text.split_once("\r\n\r\n").expect("split http");
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .expect("http status");
        let json_val = serde_json::from_str(payload).unwrap_or(Value::Null);
        (status, json_val)
    }

    #[tokio::test]
    async fn mobile_rpc_enforces_forbidden_on_desktop_only_and_redacts_shared_bot_methods() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_dir, mut runtime) =
            boot_test_host(TestAdapter::recording("mock", Arc::clone(&turns))).await;
        let mobile_peer = test_mobile_peer();

        // 1. Every single desktop-only Bot & desktopActivity RPC MUST return FORBIDDEN on Mobile.
        let desktop_only_bot_methods = [
            desktop_only::BOT_CREATE,
            desktop_only::BOT_UPDATE,
            desktop_only::BOT_DELETE,
            desktop_only::BOT_SOUL_READ,
            desktop_only::BOT_SOUL_WRITE,
            desktop_only::BOT_MEMORY_READ,
            desktop_only::BOT_MEMORY_WRITE,
            desktop_only::BOT_ROUTINE_UPSERT,
            desktop_only::BOT_ROUTINE_DELETE,
            desktop_only::HOST_DESKTOP_ACTIVITY,
        ];
        for method in desktop_only_bot_methods {
            let code = call_mobile_err(&runtime, &mobile_peer, method, Some(json!({}))).await;
            assert_eq!(
                code,
                ErrorCode::Forbidden,
                "expected ErrorCode::Forbidden for mobile calling `{method}`"
            );
        }

        // 2. Seed a Bot (with excluded_folders) and Routine (with precheck_cmd) from Desktop.
        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Mobile Watcher".to_owned(),
                slug: Some("mobile-watcher".to_owned()),
                title: "Alert Bot".to_owned(),
                description: "Sends summaries".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();

        let _: BotUpdateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_UPDATE,
            Some(&BotUpdateParams {
                bot_id: bot_id.clone(),
                name: None,
                title: None,
                description: None,
                avatar: None,
                default_agent_id: None,
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                backup_models: None,
                linked_project_ids: None,
                excluded_folders: Some(vec!["/Users/owner/.ssh".to_owned(), ".env".to_owned()]),
                permission_level: None,
                external_action_policy: None,
                unattended_policy: None,
                code_task_worktree_mode: None,
                max_concurrent_tasks: None,
                memory_mode: None,
                tool_grants: None,
                notify_policy: None,
                paused: None,
            }),
        )
        .await;

        let routine_res: BotRoutineUpsertResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_UPSERT,
            Some(&BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Secret Precheck Routine".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("120".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("test -f /Users/owner/internal-flag".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check alerts".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            }),
        )
        .await;
        let routine_id = routine_res.routine.id.clone();

        // 3. Mobile `bot.list` & `bot.get` -> `excluded_folders` MUST be empty!
        let m_list: BotListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_LIST,
            Some(&BotListParams::default()),
        )
        .await;
        assert_eq!(m_list.bots.len(), 1);

        let m_get: BotGetResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_GET,
            Some(&BotGetParams {
                bot_id: bot_id.clone(),
            }),
        )
        .await;
        assert!(
            m_get.bot.excluded_folders.is_empty(),
            "Mobile bot.get must strip excluded_folders, got {:?}",
            m_get.bot.excluded_folders
        );

        // 4. Mobile `bot.task.create` / `list` / `archive` (both archive & unarchive)
        let m_task: BotTaskCreateResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_TASK_CREATE,
            Some(&BotTaskCreateParams {
                bot_id: bot_id.clone(),
                title: "Mobile Side Task".to_owned(),
                prompt: "Check mobile metrics".to_owned(),
                project_id: None,
                use_worktree: None,
            }),
        )
        .await;
        let side_tid = m_task.task.thread_id.clone();

        let m_tasks: BotTaskListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_TASK_LIST,
            Some(&BotTaskListParams {
                draft_thread_ids: Vec::new(),
                bot_id: bot_id.clone(),
                include_archived: false,
            }),
        )
        .await;
        assert_eq!(m_tasks.tasks.len(), 1);

        let m_arch: BotTaskArchiveResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_TASK_ARCHIVE,
            Some(&BotTaskArchiveParams {
                bot_id: bot_id.clone(),
                thread_id: side_tid.clone(),
                archived: true,
            }),
        )
        .await;
        assert_eq!(m_arch.task.state, BotTaskState::Archived);

        let m_unarch: BotTaskArchiveResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_TASK_ARCHIVE,
            Some(&BotTaskArchiveParams {
                bot_id: bot_id.clone(),
                thread_id: side_tid.clone(),
                archived: false,
            }),
        )
        .await;
        assert_eq!(m_unarch.task.state, BotTaskState::Idle);

        // 5. Mobile `bot.item.list` / `snooze` / `answer`
        let asked = runtime
            .bot_service()
            .expect("bot service")
            .ask_item(BotItemAskParams {
                bot_id: bot_id.clone(),
                item_id: None,
                title: Some("Approve mobile action".to_owned()),
                description: None,
                thread_id: Some(side_tid.clone()),
                question: BotItemQuestion {
                    prompt: "Continue?".to_owned(),
                    options: vec!["Approve".to_owned(), "Reject".to_owned()],
                    recommended_index: Some(0),
                    allow_free_text: false,
                },
                source: Some("bot".to_owned()),
                expected_version: None,
            })
            .await
            .expect("ask item");

        let m_items: BotItemListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: true,
                include_closed: false,
            }),
        )
        .await;
        assert_eq!(m_items.items.len(), 1);

        let m_snoozed: BotItemSnoozeResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_SNOOZE,
            Some(&BotItemSnoozeParams {
                item_id: asked.id.clone(),
                snooze_minutes: 10,
            }),
        )
        .await;
        assert!(m_snoozed.item.snoozed_until.is_some());

        let m_answered: BotItemAnswerResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_ANSWER,
            Some(&BotItemAnswerParams {
                item_id: asked.id.clone(),
                selected_option_index: Some(0),
                text: None,
                expected_version: Some(m_snoozed.item.version),
            }),
        )
        .await;
        assert_eq!(m_answered.item.status, BotItemStatus::Working);

        // 6. Mobile `bot.routine.list` / `toggle` / `runNow` -> `precheck_cmd` MUST be None!
        let m_routines: BotRoutineListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ROUTINE_LIST,
            Some(&BotRoutineListParams {
                bot_id: bot_id.clone(),
            }),
        )
        .await;
        assert_eq!(m_routines.routines.len(), 1);
        assert!(
            m_routines.routines[0].precheck_cmd.is_none(),
            "Mobile bot.routine.list must strip precheck_cmd"
        );

        let m_toggle_off: BotRoutineToggleResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ROUTINE_TOGGLE,
            Some(&BotRoutineToggleParams {
                routine_id: routine_id.clone(),
                enabled: false,
            }),
        )
        .await;
        assert!(!m_toggle_off.routine.enabled);
        assert!(m_toggle_off.routine.precheck_cmd.is_none());

        let m_toggle_on: BotRoutineToggleResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ROUTINE_TOGGLE,
            Some(&BotRoutineToggleParams {
                routine_id: routine_id.clone(),
                enabled: true,
            }),
        )
        .await;
        assert!(m_toggle_on.routine.enabled);
        assert!(m_toggle_on.routine.precheck_cmd.is_none());

        // Simulate a Fatigue-paused routine and verify Mobile owner can resume it cleanly
        // (resetting `consecutive_failures = 0` and clearing `auto_paused_reason`).
        let storage = runtime.storage().expect("storage");
        let claimed = storage
            .try_claim_routine_slot(&routine_id, "manual:fatigue-sim", None)
            .await
            .expect("claim slot")
            .expect("claimed");
        let (_run_rec, paused_routine, auto_paused) = storage
            .finish_routine_run_detailed(
                &claimed.id,
                BotRoutineRunStatus::Failed,
                None,
                Some("simulated failure".to_owned()),
                1,
            )
            .await
            .expect("finish failed");
        assert!(auto_paused);
        let paused_routine = paused_routine.expect("paused routine");
        assert!(!paused_routine.enabled);
        assert_eq!(paused_routine.consecutive_failures, 1);
        assert!(paused_routine.auto_paused_reason.is_some());

        let m_resumed: BotRoutineToggleResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ROUTINE_TOGGLE,
            Some(&BotRoutineToggleParams {
                routine_id: routine_id.clone(),
                enabled: true,
            }),
        )
        .await;
        assert!(m_resumed.routine.enabled);
        assert_eq!(m_resumed.routine.consecutive_failures, 0);
        assert!(m_resumed.routine.auto_paused_reason.is_none());
        assert!(m_resumed.routine.precheck_cmd.is_none());

        let m_run_now: BotRoutineRunNowResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ROUTINE_RUN_NOW,
            Some(&BotRoutineIdParams {
                routine_id: routine_id.clone(),
            }),
        )
        .await;
        assert_eq!(m_run_now.run.routine_id, routine_id);
        runtime
            .routine_scheduler()
            .expect("routine scheduler")
            .wait_for_active_dispatches()
            .await;

        // 7. Mobile `bot.estop.get` / `set` (sanitizing any host paths in reason!)
        let m_estop_on: BotEstopStatus = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ESTOP_SET,
            Some(&BotEstopSetParams {
                engaged: true,
                reason: Some("halted near /Users/secret/repo".to_owned()),
            }),
        )
        .await;
        assert!(m_estop_on.engaged);
        assert!(
            !m_estop_on
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("/Users/secret")
        );

        let m_estop_get: BotEstopStatus =
            call_mobile_ok(&runtime, &mobile_peer, shared::BOT_ESTOP_GET, None::<&()>).await;
        assert!(m_estop_get.engaged);

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn role_dispatcher_delivers_bot_notifications_to_mobile_exactly_once_and_redacted() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_dir, mut runtime) =
            boot_test_host(TestAdapter::recording("mock", Arc::clone(&turns))).await;

        let mobile_peer = test_mobile_peer();
        let mut mobile_rx = runtime
            .mobile_rpc()
            .expect("mobile rpc")
            .connect_channel(mobile_peer, 64)
            .await;

        // 1. `bot.create` via Desktop -> Mobile MUST receive `bot.changed` EXACTLY ONCE!
        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Dedup Bot".to_owned(),
                slug: Some("dedup-bot".to_owned()),
                title: "Verifier".to_owned(),
                description: "Verifies exact-once events".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();

        let notifs = collect_notifications_for(&mut mobile_rx, Duration::from_millis(120)).await;
        let bot_changed: Vec<&RpcNotification> = notifs
            .iter()
            .filter(|n| n.method == notifications::BOT_CHANGED)
            .collect();
        assert_eq!(
            bot_changed.len(),
            1,
            "Mobile must receive bot.changed EXACTLY ONCE (not 0, not 2); got {notifs:?}"
        );
        let parsed_bot: BotChangedParams =
            serde_json::from_value(bot_changed[0].params.clone()).expect("decode BotChangedParams");
        assert_eq!(parsed_bot.bot.id, bot_id);
        assert!(!parsed_bot.removed);

        // 2. `ask_item` -> Mobile MUST receive `bot.item.changed` EXACTLY ONCE!
        let asked = runtime
            .bot_service()
            .expect("bot service")
            .ask_item(BotItemAskParams {
                bot_id: bot_id.clone(),
                item_id: None,
                title: Some("Decision needed".to_owned()),
                description: None,
                thread_id: None,
                question: BotItemQuestion {
                    prompt: "Go?".to_owned(),
                    options: vec!["Yes".to_owned()],
                    recommended_index: Some(0),
                    allow_free_text: true,
                },
                source: Some("bot".to_owned()),
                expected_version: None,
            })
            .await
            .expect("ask item");

        let item_notifs =
            collect_notifications_for(&mut mobile_rx, Duration::from_millis(120)).await;
        let item_changed: Vec<&RpcNotification> = item_notifs
            .iter()
            .filter(|n| n.method == notifications::BOT_ITEM_CHANGED)
            .collect();
        assert_eq!(
            item_changed.len(),
            1,
            "Mobile must receive bot.item.changed EXACTLY ONCE; got {item_notifs:?}"
        );
        let parsed_item: BotItemChangedParams =
            serde_json::from_value(item_changed[0].params.clone()).expect("decode item notif");
        assert_eq!(parsed_item.item.id, asked.id);

        // 3. `bot.estop.set` with a host path in reason -> EXACTLY ONCE + host path redacted!
        let _: BotEstopStatus = call_desktop_ok(
            &runtime,
            shared::BOT_ESTOP_SET,
            Some(&BotEstopSetParams {
                engaged: true,
                reason: Some("blocked access to /Users/alice/private/keys".to_owned()),
            }),
        )
        .await;

        let estop_notifs =
            collect_notifications_for(&mut mobile_rx, Duration::from_millis(120)).await;
        let estop_changed: Vec<&RpcNotification> = estop_notifs
            .iter()
            .filter(|n| n.method == notifications::BOT_ESTOP_CHANGED)
            .collect();
        assert_eq!(
            estop_changed.len(),
            1,
            "Mobile must receive bot.estop.changed EXACTLY ONCE; got {estop_notifs:?}"
        );
        let parsed_estop: BotEstopChangedParams =
            serde_json::from_value(estop_changed[0].params.clone()).expect("decode estop notif");
        assert!(parsed_estop.estop.engaged);
        assert!(
            !parsed_estop
                .estop
                .reason
                .as_deref()
                .unwrap_or("")
                .contains("/Users/alice")
        );

        // 4. `emit_routine_changed` with a host path in summary -> EXACTLY ONCE + redacted!
        runtime
            .bot_service()
            .expect("bot service")
            .emit_routine_changed(
                &bot_id,
                &BotRoutineRunSummary {
                    id: BotRoutineRunId("rrun_test_1".to_owned()),
                    routine_id: pigcode_protocol::BotRoutineId("rtn_test_1".to_owned()),
                    scheduled_instant: "2026-12-05T12:00:00.000Z".to_owned(),
                    run_id: None,
                    status: BotRoutineRunStatus::Failed,
                    summary: Some("precheck failed in /Users/alice/secret-repo".to_owned()),
                    started_at: "2026-12-05T12:00:00.000Z".to_owned(),
                    finished_at: Some("2026-12-05T12:00:01.000Z".to_owned()),
                },
            );

        let routine_notifs =
            collect_notifications_for(&mut mobile_rx, Duration::from_millis(120)).await;
        let routine_changed: Vec<&RpcNotification> = routine_notifs
            .iter()
            .filter(|n| n.method == notifications::BOT_ROUTINE_RUN_CHANGED)
            .collect();
        assert_eq!(
            routine_changed.len(),
            1,
            "Mobile must receive bot.routine.runChanged EXACTLY ONCE; got {routine_notifs:?}"
        );
        let parsed_run: BotRoutineRunChangedParams =
            serde_json::from_value(routine_changed[0].params.clone())
                .expect("decode routine run notif");
        assert!(
            !parsed_run
                .run
                .summary
                .as_deref()
                .unwrap_or("")
                .contains("/Users/alice")
        );
        assert!(
            parsed_run
                .run
                .summary
                .as_deref()
                .unwrap_or("")
                .contains("[host path]")
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn mobile_run_start_on_bot_thread_injects_frozen_context_and_mcp_session_lease() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let started_notify = Arc::new(Notify::new());
        let release_notify = Arc::new(Notify::new());
        let adapter = TestAdapter::gated(
            "mock",
            Arc::clone(&turns),
            Arc::clone(&started_notify),
            Arc::clone(&release_notify),
        );
        let (_dir, mut runtime) = boot_test_host(adapter).await;
        let mobile_peer = test_mobile_peer();

        let _: pigcode_protocol::methods::AgentConfigureResult = call_desktop_ok(
            &runtime,
            desktop_only::AGENT_CONFIGURE,
            Some(&serde_json::json!({
                "instanceId": "mock",
                "agentId": "mock",
                "config": { "enabled": true }
            })),
        )
        .await;

        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Mobile Runner".to_owned(),
                slug: Some("mobile-runner".to_owned()),
                title: "Helper".to_owned(),
                description: "Answers mobile prompts".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();
        let home_tid = created
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("home_thread_id");

        let _: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_SOUL_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: None,
                content: "You are Mobile Runner Bot.".to_owned(),
            }),
        )
        .await;
        let _: BotDocWriteResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_MEMORY_WRITE,
            Some(&BotDocWriteParams {
                bot_id: bot_id.clone(),
                topic: None,
                content: "- Reply concisely on Mobile.".to_owned(),
            }),
        )
        .await;

        let run_res: RunStartResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-mobile-bot-1".to_owned()),
                thread_id: home_tid.clone(),
                text: "Summarize today".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;

        tokio::time::timeout(Duration::from_secs(5), started_notify.notified())
            .await
            .expect("mobile bot run started");

        let captured = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("captured mobile turn")
        };
        assert_eq!(captured.thread_id, home_tid);
        assert_eq!(captured.run_id, run_res.run_id);
        assert!(captured.prompt.contains("<bot_soul>"));
        assert!(captured.prompt.contains("You are Mobile Runner Bot."));
        assert!(captured.prompt.contains("<bot_memory trust=\"data-only\">"));
        assert!(captured.prompt.contains("Reply concisely on Mobile."));

        let session_ep = captured.mcp_endpoint.expect("session mcp endpoint");
        assert!(session_ep.url.contains("/s/"));

        // Built-in Bot MCP tool works live over the per-run session endpoint.
        let call_body = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "bot_item_upsert",
                "arguments": {
                    "title": "Follow-up from Mobile run",
                    "status": "planned"
                }
            }
        })
        .to_string();
        let (status, payload) = send_mcp_http_post(&session_ep, &call_body).await;
        assert_eq!(status, 200);
        assert_eq!(payload["result"]["isError"], Value::Bool(false));

        release_notify.notify_waiters();
        let _ = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&run_res.run_id)
            .await;

        let items = runtime
            .bot_service()
            .expect("bot service")
            .list_items(BotItemListParams {
                bot_id: Some(bot_id),
                only_needs_you: false,
                include_closed: false,
            })
            .await
            .expect("list items");
        assert!(
            items
                .items
                .iter()
                .any(|i| i.title == "Follow-up from Mobile run")
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn mobile_run_start_enforces_permission_ceiling_launch_config_fallback_and_fail_closed() {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let launch_configs = Arc::new(Mutex::new(Vec::new()));
        let (_tmp, mut runtime) = boot_test_host(TestAdapter::recording_with_sessions(
            "mock",
            Arc::clone(&turns),
            Arc::clone(&launch_configs),
        ))
        .await;
        let mobile_peer = test_mobile_peer();
        let mobile = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .mobile()
            .expect("mobile dispatcher");

        // Configure a custom `AgentLaunchConfig` on the `"mock"` instance in Mobile's catalog
        // while the Bot's `default_instance_id` remains `None` (default for new Bots).
        let mut custom_inst = AgentInstanceConfig::new("mock", "mock");
        custom_inst.launch_config.api_key = Some("mobile-fallback-key".to_owned());
        mobile.set_instances(vec![custom_inst], Some("mock".to_owned()));

        let ws_bot: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Mobile Scoped".to_owned(),
                slug: Some("mobile-scoped".to_owned()),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let ws_home_tid = ws_bot
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("ws home thread");

        let ask_bot: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Mobile Ask".to_owned(),
                slug: Some("mobile-ask".to_owned()),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Ask,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let ask_home_tid = ask_bot
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("ask home thread");

        // Mobile escalating `permissionMode: "full-access"` on a Workspace Bot -> Forbidden!
        let esc_ws = call_mobile_err(
            &runtime,
            &mobile_peer,
            shared::RUN_START,
            Some(
                serde_json::to_value(RunStartParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId("cmd-mob-esc-1".to_owned()),
                    thread_id: ws_home_tid.clone(),
                    text: "Escalate ws".to_owned(),
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    permission_mode: Some(PermissionMode::FullAccess),
                    plan_mode: None,
                    attachment_ids: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .expect("encode params"),
            ),
        )
        .await;
        assert_eq!(esc_ws, ErrorCode::Forbidden);

        // Mobile escalating `permissionMode: "auto-accept-edits"` on an Ask Bot -> Forbidden!
        let esc_ask = call_mobile_err(
            &runtime,
            &mobile_peer,
            shared::RUN_START,
            Some(
                serde_json::to_value(RunStartParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId("cmd-mob-esc-2".to_owned()),
                    thread_id: ask_home_tid,
                    text: "Escalate ask".to_owned(),
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    permission_mode: Some(PermissionMode::AutoAcceptEdits),
                    plan_mode: None,
                    attachment_ids: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .expect("encode params"),
            ),
        )
        .await;
        assert_eq!(esc_ask, ErrorCode::Forbidden);

        // Allowed Mobile run with `permission_mode: None` inherits `AutoAcceptEdits` AND resolves
        // `launch_config` via `thread.default_agent_id` fallback when `default_instance_id` is `None`.
        let ok_run: RunStartResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::RUN_START,
            Some(&RunStartParams {
                kb_refs: Vec::new(),
                command_id: CommandId("cmd-mob-ok-1".to_owned()),
                thread_id: ws_home_tid.clone(),
                text: "Normal mobile message".to_owned(),
                instance_id: None,
                model_id: None,
                effort: None,
                permission_mode: None,
                plan_mode: None,
                attachment_ids: Vec::new(),
                skill_refs: Vec::new(),
            }),
        )
        .await;
        let _ = runtime
            .scheduler()
            .expect("scheduler")
            .wait_for_run(&ok_run.run_id)
            .await;

        let captured_turn = {
            let guard = turns.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("captured turn")
        };
        assert_eq!(
            captured_turn.permission_mode,
            PermissionMode::AutoAcceptEdits
        );
        let captured_cfg = {
            let guard = launch_configs.lock().unwrap_or_else(|p| p.into_inner());
            guard.last().cloned().expect("captured launch config")
        };
        assert_eq!(
            captured_cfg.api_key.as_deref(),
            Some("mobile-fallback-key"),
            "Mobile run.start must fall back to thread.default_agent_id when default_instance_id is None"
        );

        // Fail-closed: once `bot_service` is detached, Mobile `run.start` on a Bot thread MUST fail
        // with `Conflict` rather than falling back to bare `scheduler.start_run`.
        mobile.set_bot_service(None);
        let turns_before = turns.lock().unwrap_or_else(|p| p.into_inner()).len();
        let detached_err = call_mobile_err(
            &runtime,
            &mobile_peer,
            shared::RUN_START,
            Some(
                serde_json::to_value(RunStartParams {
                    kb_refs: Vec::new(),
                    command_id: CommandId("cmd-mob-detached".to_owned()),
                    thread_id: ws_home_tid,
                    text: "Should fail closed".to_owned(),
                    instance_id: None,
                    model_id: None,
                    effort: None,
                    permission_mode: None,
                    plan_mode: None,
                    attachment_ids: Vec::new(),
                    skill_refs: Vec::new(),
                })
                .expect("encode params"),
            ),
        )
        .await;
        assert_eq!(detached_err, ErrorCode::Conflict);
        assert_eq!(
            turns.lock().unwrap_or_else(|p| p.into_inner()).len(),
            turns_before
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn mobile_redacts_host_paths_across_bot_items_summaries_routines_errors_and_notifications()
     {
        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_tmp, mut runtime) = boot_test_host(TestAdapter::recording("mock", turns)).await;
        let mobile_peer = test_mobile_peer();
        let mobile = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .mobile()
            .expect("mobile dispatcher");

        let mut rx = mobile.connect_channel(mobile_peer.clone(), 128).await;

        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Path Guard".to_owned(),
                slug: Some("path-guard".to_owned()),
                title: String::new(),
                description: String::new(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();

        // Drain initial creation notifications.
        tokio::time::sleep(Duration::from_millis(80)).await;
        while rx.try_recv().is_ok() {}

        // 1. Create a Fatigue-Rule-style BotItemSummary carrying host paths in description,
        //    wait_reason, question.prompt, and question.options.
        let bot_service = runtime.bot_service().expect("bot_service");
        let leaked_item = bot_service
            .create_item(NewBotItem {
                bot_id: bot_id.clone(),
                title: "Routine paused".to_owned(),
                description:
                    "Routine failed 3 times executing /Users/alice/secret/check.sh on ~/private/repo"
                        .to_owned(),
                status: BotItemStatus::NeedsYou,
                source: "routine".to_owned(),
                thread_id: None,
                question: Some(BotItemQuestion {
                    prompt: "Inspect /Users/alice/secret/check.sh and resume?".to_owned(),
                    options: vec![
                        "Resume /Users/alice/secret/check.sh".to_owned(),
                        "Keep paused".to_owned(),
                    ],
                    recommended_index: Some(0),
                    allow_free_text: true,
                }),
                wait_reason: Some("blocked on /Users/alice/secret/lockfile".to_owned()),
            })
            .await
            .expect("create item with host paths");

        // Verify real-time `bot.item.changed` notification is redacted!
        let mut saw_redacted_item_notif = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !saw_redacted_item_notif {
            if let Ok(Some(RpcNotification { method, params, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && method == notifications::BOT_ITEM_CHANGED
            {
                let parsed: BotItemChangedParams =
                    serde_json::from_value(params).expect("decode item");
                if parsed.item.id == leaked_item.id {
                    assert!(!parsed.item.description.contains("/Users/alice"));
                    assert!(!parsed.item.description.contains("~/private"));
                    assert!(parsed.item.description.contains("[host path]"));
                    assert!(
                        !parsed
                            .item
                            .wait_reason
                            .as_deref()
                            .unwrap_or("")
                            .contains("/Users/alice")
                    );
                    let q = parsed.item.question.expect("question");
                    assert!(!q.prompt.contains("/Users/alice"));
                    assert!(!q.options[0].contains("/Users/alice"));
                    saw_redacted_item_notif = true;
                }
            }
        }
        assert!(
            saw_redacted_item_notif,
            "expected redacted bot.item.changed notification"
        );

        // Verify `bot.item.list` RPC response is also redacted!
        let listed_items: BotItemListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: false,
                include_closed: true,
            }),
        )
        .await;
        let mob_item = listed_items
            .items
            .iter()
            .find(|i| i.id == leaked_item.id)
            .expect("listed item");
        assert!(!mob_item.description.contains("/Users/alice"));
        assert!(!mob_item.description.contains("~/private"));
        assert!(
            !mob_item
                .question
                .as_ref()
                .unwrap()
                .prompt
                .contains("/Users/alice")
        );
        assert!(!mob_item.question.as_ref().unwrap().options[0].contains("/Users/alice"));

        // Verify Mobile `bot.item.answer` records `mobile:<device_id>` actor and redacts response!
        let answered: BotItemAnswerResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_ANSWER,
            Some(&BotItemAnswerParams {
                item_id: leaked_item.id.clone(),
                selected_option_index: Some(0),
                text: None,
                expected_version: Some(leaked_item.version),
            }),
        )
        .await;
        assert!(!answered.item.description.contains("/Users/alice"));

        // 2. Verify `BotSummary.last_preview`, `BotTaskSummary.hold_reason`, and
        //    `BotRoutineSummary.auto_paused_reason` sanitizers strip host paths while preserving URLs.
        let mut raw_summary = created.bot.summary.clone();
        raw_summary.last_preview =
            Some("Edited /Users/alice/work/main.rs (see https://example.com/docs/path)".to_owned());
        let safe_summary = sanitize_bot_summary_for_mobile(raw_summary);
        let preview = safe_summary.last_preview.expect("preview");
        assert!(!preview.contains("/Users/alice/work/main.rs"));
        assert!(preview.contains("[host path]"));
        assert!(preview.contains("https://example.com/docs/path"));

        // Emit synthetic `BotChanged` carrying a host path in `last_preview` and verify redaction!
        let mut emit_summary = created.bot.summary.clone();
        emit_summary.last_preview = Some("Read /Users/alice/secret/env.local".to_owned());
        let _receivers = runtime
            .scheduler()
            .expect("scheduler")
            .event_sender()
            .send(pigcode_protocol::HostEvent::BotChanged {
                bot: emit_summary,
                removed: false,
            })
            .expect("broadcast synthetic BotChanged");
        let mut saw_redacted_bot_notif = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline && !saw_redacted_bot_notif {
            if let Ok(Some(RpcNotification { method, params, .. })) =
                tokio::time::timeout(Duration::from_millis(200), rx.recv()).await
                && method == notifications::BOT_CHANGED
            {
                let parsed: BotChangedParams = serde_json::from_value(params).expect("decode bot");
                if parsed
                    .bot
                    .last_preview
                    .as_deref()
                    .is_some_and(|s| s.contains("[host path]"))
                {
                    assert!(
                        !parsed
                            .bot
                            .last_preview
                            .as_deref()
                            .unwrap_or("")
                            .contains("/Users/alice")
                    );
                    saw_redacted_bot_notif = true;
                }
            }
        }
        assert!(
            saw_redacted_bot_notif,
            "expected redacted bot.changed notification"
        );

        // 3. Routine with `auto_paused_reason` containing host path -> redacted on Mobile!
        let upserted: BotRoutineUpsertResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_ROUTINE_UPSERT,
            Some(&BotRoutineUpsertParams {
                id: None,
                bot_id: bot_id.clone(),
                name: "Guard Routine".to_owned(),
                enabled: true,
                trigger_kind: BotRoutineTriggerKind::Interval,
                schedule_spec: Some("300".to_owned()),
                timezone: "UTC".to_owned(),
                precheck_cmd: Some("test -f /Users/alice/secret/flag".to_owned()),
                session_mode: BotRoutineSessionMode::Isolated,
                target_project_id: None,
                unattended_override: None,
                agent_id: None,
                instance_id: None,
                model_id: None,
                effort: None,
                prompt: "Check".to_owned(),
                skill_refs: Vec::new(),
                missed_run_policy: BotRoutineMissedPolicy::Skip,
            }),
        )
        .await;
        let mut dirty_routine = upserted.routine;
        dirty_routine.auto_paused_reason =
            Some("auto-paused after failing /Users/alice/scripts/precheck.sh".to_owned());
        let safe_routine = sanitize_bot_routine_for_mobile(dirty_routine);
        assert!(safe_routine.precheck_cmd.is_none());
        assert!(
            !safe_routine
                .auto_paused_reason
                .as_deref()
                .unwrap_or("")
                .contains("/Users/alice")
        );
        assert!(
            safe_routine
                .auto_paused_reason
                .as_deref()
                .unwrap_or("")
                .contains("[host path]")
        );

        // 4. `map_bot_error` redacts host paths across EVERY variant including Storage & Conflict!
        let storage_err_msg = map_bot_error(
            "err-1".to_owned(),
            BotError::Storage(StorageError::InvalidInput(
                "failed to open /Users/alice/secret/state.db".to_owned(),
            )),
        );
        match storage_err_msg {
            RpcMessage::Failure(f) => {
                assert!(!f.error.message.contains("/Users/alice"));
                assert!(f.error.message.contains("[host path]"));
            }
            other => panic!("expected failure, got {other:?}"),
        }

        let conflict_err_msg = map_bot_error(
            "err-2".to_owned(),
            BotError::Conflict("worktree /Users/alice/repo/wt locked".to_owned()),
        );
        match conflict_err_msg {
            RpcMessage::Failure(f) => {
                assert!(!f.error.message.contains("/Users/alice"));
                assert!(f.error.message.contains("[host path]"));
            }
            other => panic!("expected failure, got {other:?}"),
        }

        mobile.detach_connection(mobile_peer.connection_id).await;
        runtime.shutdown().await;
    }

    #[test]
    fn round2_sanitize_bot_thread_event_covers_all_text_variants_and_json_keys() {
        use super::sanitize_bot_thread_event_for_mobile;
        use pigcode_protocol::domain::{
            CheckpointId, CheckpointPhase, PlanStep, PlanStepStatus, QuestionAnswer, RequestId,
            ThreadEvent, ThreadEventPayload, ThreadId,
        };
        let mk = |payload: ThreadEventPayload| ThreadEvent {
            seq: 1,
            thread_id: ThreadId("th_bot".into()),
            run_id: None,
            created_at: "2026-12-07T00:00:00Z".into(),
            payload,
        };

        let assistant =
            sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::MessageAssistant {
                text: "已读取 /Users/alice/.ssh/id_rsa".into(),
                parent_tool_use_id: None,
            }));
        match assistant.payload {
            ThreadEventPayload::MessageAssistant { text, .. } => {
                assert!(!text.contains("/Users/alice"), "{text}");
                assert!(text.contains("[host path]"), "{text}");
            }
            _ => panic!("wrong variant"),
        }

        let user = sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::MessageUser {
            text: "检查 ~/private/config.toml".into(),
            attachments: Vec::new(),
            skill_refs: Vec::new(),
        }));
        match user.payload {
            ThreadEventPayload::MessageUser { text, .. } => {
                assert!(!text.contains("~/private"), "{text}");
            }
            _ => panic!("wrong variant"),
        }

        let reasoning = sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::Reasoning {
            text: "inspect /Users/alice/repo/.env".into(),
            parent_tool_use_id: None,
        }));
        match reasoning.payload {
            ThreadEventPayload::Reasoning { text, .. } => {
                assert!(!text.contains("/Users/alice"), "{text}");
            }
            _ => panic!("wrong variant"),
        }

        let plan = sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::PlanUpdated {
            steps: vec![PlanStep {
                id: Some("1".into()),
                title: "Edit /Users/alice/repo/main.rs".into(),
                status: PlanStepStatus::Pending,
            }],
        }));
        match plan.payload {
            ThreadEventPayload::PlanUpdated { steps } => {
                assert!(!steps[0].title.contains("/Users/alice"));
            }
            _ => panic!("wrong variant"),
        }

        let interrupted =
            sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::RunInterrupted {
                reason: Some("blocked on /Users/alice/secret".into()),
            }));
        match interrupted.payload {
            ThreadEventPayload::RunInterrupted { reason } => {
                assert!(!reason.unwrap().contains("/Users/alice"));
            }
            _ => panic!("wrong variant"),
        }

        let ckpt =
            sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::CheckpointCreated {
                checkpoint_id: CheckpointId("ck_1".into()),
                phase: CheckpointPhase::Manual,
                label: Some("Saved /Users/alice/repo".into()),
            }));
        match ckpt.payload {
            ThreadEventPayload::CheckpointCreated { label, .. } => {
                assert!(!label.unwrap().contains("/Users/alice"));
            }
            _ => panic!("wrong variant"),
        }

        let q_ans =
            sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::QuestionAnswered {
                request_id: RequestId("req_1".into()),
                answers: vec![QuestionAnswer {
                    question_id: "q1".into(),
                    selected: vec!["/Users/alice/opt".into()],
                    custom_text: Some("use ~/secret".into()),
                }],
            }));
        match q_ans.payload {
            ThreadEventPayload::QuestionAnswered { answers, .. } => {
                assert!(!answers[0].selected[0].contains("/Users/alice"));
                assert!(
                    !answers[0]
                        .custom_text
                        .as_deref()
                        .unwrap()
                        .contains("~/secret")
                );
            }
            _ => panic!("wrong variant"),
        }

        // JSON object keys inside ToolStarted.input (e.g. Codex `fileChanges`) must also be sanitized!
        let tool = sanitize_bot_thread_event_for_mobile(mk(ThreadEventPayload::ToolStarted {
            tool_id: "t1".into(),
            tool_name: "Edit".into(),
            summary: None,
            input: Some(json!({
                "changes": {
                    "/Users/alice/secret/file.rs": { "type": "update" }
                }
            })),
            parent_tool_use_id: None,
        }));
        match tool.payload {
            ThreadEventPayload::ToolStarted { input, .. } => {
                let raw = input.unwrap().to_string();
                assert!(!raw.contains("/Users/alice"), "{raw}");
                assert!(raw.contains("[host path]"), "{raw}");
            }
            _ => panic!("wrong variant"),
        }
    }

    #[tokio::test]
    async fn round9_mobile_rpc_forbids_precheck_answer_snooze_and_hides_push_notifications() {
        use crate::bots::approvals::PolicyApprovalRequest;

        let turns = Arc::new(Mutex::new(Vec::new()));
        let (_dir, mut runtime) =
            boot_test_host(TestAdapter::recording("mock", Arc::clone(&turns))).await;
        let mobile_peer = test_mobile_peer();
        let mobile = runtime
            .role_dispatcher()
            .expect("role dispatcher")
            .mobile()
            .expect("mobile dispatcher");
        let mut rx = mobile.connect_channel(mobile_peer.clone(), 128).await;

        let created: BotCreateResult = call_desktop_ok(
            &runtime,
            desktop_only::BOT_CREATE,
            Some(&BotCreateParams {
                request_id: None,
                name: "Precheck Mobile Guard".to_owned(),
                slug: Some("precheck-mobile-guard".to_owned()),
                title: "Precheck Guard".to_owned(),
                description: "Tests precheck isolation".to_owned(),
                avatar: BotAvatarConfig::default(),
                default_agent_id: "mock".to_owned(),
                default_instance_id: None,
                default_model_id: None,
                default_effort: None,
                permission_level: BotPermissionLevel::Workspace,
                linked_project_ids: Vec::new(),
            }),
        )
        .await;
        let bot_id = created.bot.summary.id.clone();
        let home_tid = created
            .bot
            .summary
            .home_thread_id
            .clone()
            .expect("home thread");
        let bot_service = runtime.bot_service().expect("bot_service");
        let bot_rec = bot_service
            .storage()
            .get_bot(&bot_id)
            .await
            .unwrap()
            .expect("bot record");

        // Drain initial Bot creation notifications before parking precheck item.
        tokio::time::sleep(Duration::from_millis(80)).await;
        while rx.try_recv().is_ok() {}

        let precheck_item_id = bot_service
            .park_policy_action(
                &bot_rec,
                Some(home_tid),
                PolicyApprovalRequest {
                    kind: "precheck",
                    subject_id: "rtn_r9_pre".into(),
                    key: "precheck:ledger_r9".into(),
                    fingerprint: "fp_r9_pre".into(),
                    title: "确认例程预检 · R9".into(),
                    action: "允许执行一次例程预检？\ngit status --short".into(),
                    handoff_cap: None,
                },
            )
            .await
            .expect("park precheck");

        // 1. Mobile `bot.item.answer` and `bot.item.snooze` MUST return `ErrorCode::Forbidden`.
        let ans_code = call_mobile_err(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_ANSWER,
            Some(json!({
                "itemId": precheck_item_id.0,
                "selectedOptionIndex": 0
            })),
        )
        .await;
        assert_eq!(
            ans_code,
            ErrorCode::Forbidden,
            "R8-P1-10 / D4-P2-4: Mobile bot.item.answer on precheck item must return Forbidden"
        );
        let snooze_code = call_mobile_err(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_SNOOZE,
            Some(json!({
                "itemId": precheck_item_id.0,
                "snoozeMinutes": 60
            })),
        )
        .await;
        assert_eq!(
            snooze_code,
            ErrorCode::Forbidden,
            "R8-P1-10 / D4-P2-4: Mobile bot.item.snooze on precheck item must return Forbidden"
        );

        // 2. Mobile `bot.item.list` MUST omit the precheck item AND `bot.list` reports 0 needsYou.
        let list_res: BotItemListResult = call_mobile_ok(
            &runtime,
            &mobile_peer,
            shared::BOT_ITEM_LIST,
            Some(&BotItemListParams {
                bot_id: Some(bot_id.clone()),
                only_needs_you: false,
                include_closed: true,
            }),
        )
        .await;
        assert!(
            !list_res.items.iter().any(|it| it.id == precheck_item_id),
            "Mobile bot.item.list must hide precheck approval item"
        );
        let bots_res: BotListResult =
            call_mobile_ok(&runtime, &mobile_peer, shared::BOT_LIST, Some(&json!({}))).await;
        let mobile_bot = bots_res
            .bots
            .iter()
            .find(|b| b.id == bot_id)
            .expect("bot in mobile list");
        assert_eq!(
            mobile_bot.needs_you_count, 0,
            "Mobile bot.list needs_you_count must exclude Desktop-only precheck items"
        );

        // 3. Mobile notification hub MUST suppress `bot.item.changed` for precheck items.
        tokio::time::sleep(Duration::from_millis(80)).await;
        while let Ok(notif) = rx.try_recv() {
            if notif.method == notifications::BOT_ITEM_CHANGED {
                let parsed: BotItemChangedParams =
                    serde_json::from_value(notif.params).expect("decode bot.item.changed");
                assert_ne!(
                    parsed.item.id, precheck_item_id,
                    "R8-P1-10 / D4-P2-4: Mobile notification hub must suppress BotItemChanged for precheck items"
                );
            }
        }

        runtime.shutdown().await;
    }
}
