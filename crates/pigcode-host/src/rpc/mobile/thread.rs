//! Mobile thread lifecycle, subscription, and pure `seq` timeline pagination RPC handlers
//! (`thread.create`, `thread.update`, `thread.subscribe`, `thread.unsubscribe`, `thread.events`).

use std::collections::HashSet;

use pigcode_protocol::domain::{
    AttachmentId, HostEvent, MAX_MESSAGE_ATTACHMENTS, RunId, ThreadId, WorktreeStatus,
};
use pigcode_protocol::methods::{
    ThreadCompactParams, ThreadCreateParams, ThreadCreateResult, ThreadEventsParams,
    ThreadEventsResult, ThreadForkParams, ThreadRewindParams, ThreadSubscribeParams,
    ThreadSubscribeResult, ThreadUnsubscribeParams, ThreadUnsubscribeResult, ThreadUpdateParams,
    ThreadUpdateResult, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage};
use serde_json::{Value, json};
use tracing::debug;

use crate::agents::{CompactThreadRequest, StartRunRequest, TurnImageAttachment};
use crate::storage::{
    NewThread, ReceiptLookup, ThreadEventsQuery, ThreadPatch, compute_request_fingerprint,
};
use crate::transport::AuthenticatedPeer;

use super::sidebar::resolve_instance;
use super::{
    MobileRpcDispatcher, map_scheduler_error, map_storage_error, parse_required_params,
    reject_if_bot_channel_thread, rpc_err, rpc_ok,
};

/// Maximum Unicode scalar characters kept when deriving an initial thread title from user text.
const MAX_DERIVED_TITLE_CHARS: usize = 80;

/// Handles `thread.create` with `commandId` idempotency, conflict detection, staged attachment
/// binding, initial run dispatch, and rollback if starting the initial run fails.
pub(crate) async fn handle_thread_create(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadCreateParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    if parsed.command_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "commandId must not be empty");
    }
    if parsed.project_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "projectId must not be empty");
    }
    if parsed.instance_id.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "instanceId must not be empty");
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
        .worktree_id
        .as_ref()
        .is_some_and(|w| w.0.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "worktreeId must not be empty");
    }
    if parsed
        .model_id
        .as_deref()
        .is_some_and(|s| s.trim().is_empty())
    {
        return rpc_err(id, ErrorCode::InvalidParams, "modelId must not be empty");
    }

    let plan_mode = parsed.plan_mode.unwrap_or(false);
    let effort = normalize_effort_param(parsed.effort);
    let mut fp_payload = json!({
        "projectId": parsed.project_id.0,
        "worktreeId": parsed.worktree_id.as_ref().map(|w| w.0.as_str()),
        "instanceId": parsed.instance_id,
        "modelId": parsed.model_id,
        "permissionMode": parsed.permission_mode,
        "planMode": plan_mode,
        "text": parsed.text,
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
    let fingerprint = compute_request_fingerprint(shared::THREAD_CREATE, &fp_payload);

    let inner = dispatcher.inner();
    let _cmd_guard = inner.inflight_commands.lock(&parsed.command_id).await;

    match inner
        .storage
        .check_command_receipt(parsed.command_id.clone(), Some(fingerprint.clone()))
        .await
    {
        Ok(ReceiptLookup::Replayed(receipt)) => {
            return replay_thread_create_receipt(dispatcher, id, receipt).await;
        }
        Ok(ReceiptLookup::Missing) => {}
        Err(err) => return map_storage_error(id, err),
    }

    // Verify all staged attachments belong to this authenticated mobile connection before mutating.
    for att_id in &parsed.attachment_ids {
        if !dispatcher.owns_staged_attachment(peer.connection_id, att_id) {
            return rpc_err(
                id,
                ErrorCode::Forbidden,
                format!(
                    "staged attachment `{}` is not owned by this session",
                    att_id.0
                ),
            );
        }
    }

    if let Some(err) = super::reject_if_bot_home_project(dispatcher, &id, &parsed.project_id).await
    {
        return err;
    }

    let project = match inner.storage.get_project(parsed.project_id.clone()).await {
        Ok(Some(proj)) => proj,
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("project not found: {}", parsed.project_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    };

    let resolved_worktree_id = if let Some(worktree_id) = parsed.worktree_id.clone() {
        let wt = match inner.storage.get_worktree(worktree_id.clone()).await {
            Ok(Some(wt)) => wt,
            Ok(None) => {
                return rpc_err(
                    id,
                    ErrorCode::NotFound,
                    format!("worktree not found: {}", worktree_id.0),
                );
            }
            Err(err) => return map_storage_error(id, err),
        };
        if wt.project_id != project.id {
            return rpc_err(
                id,
                ErrorCode::InvalidParams,
                format!(
                    "worktree `{}` does not belong to project `{}`",
                    worktree_id.0, project.id.0
                ),
            );
        }
        if wt.status != WorktreeStatus::Active {
            return rpc_err(
                id,
                ErrorCode::Conflict,
                format!("worktree `{}` is deleted", worktree_id.0),
            );
        }
        match inner.storage.is_worktree_owned_by_bot(&wt.id).await {
            Ok(true) => {
                return rpc_err(
                    id,
                    ErrorCode::Forbidden,
                    format!(
                        "worktree `{}` is isolated to a Bot and cannot be attached to a user thread",
                        wt.id.0
                    ),
                );
            }
            Ok(false) => {}
            Err(err) => return map_storage_error(id, err),
        }
        Some(wt.id)
    } else {
        None
    };

    let resolved = match resolve_instance(dispatcher, &parsed.instance_id, &project.id.0) {
        Ok(inst) => inst,
        Err(rpc_error) => return RpcMessage::Failure(RpcFailure::new(id, rpc_error)),
    };

    let initial_title = derive_thread_title(&parsed.text, None);
    let created_thread = match inner
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: resolved_worktree_id,
            title: initial_title.clone(),
            default_agent_id: resolved.agent_id.clone(),
            default_instance_id: Some(resolved.instance_id.clone()),
            permission_mode: parsed.permission_mode,
            plan_mode,
            pinned: false,
            created_at: None,
        })
        .await
    {
        Ok(record) => record,
        Err(err) => return map_storage_error(id, err),
    };

    let committed_attachments = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        match inner
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), created_thread.id.clone())
            .await
        {
            Ok(list) => list,
            Err(err) => {
                if let Err(cleanup_err) = inner.storage.delete_thread(created_thread.id).await {
                    debug!(
                        error = %cleanup_err,
                        "best-effort cleanup of thread after failed attachment commit failed"
                    );
                }
                return map_storage_error(id, err);
            }
        }
    };

    if parsed.text.trim().is_empty() {
        let derived_title = derive_thread_title(
            &parsed.text,
            committed_attachments
                .first()
                .map(|att| att.meta.file_name.as_str()),
        );
        if derived_title != initial_title
            && let Err(err) = inner
                .storage
                .update_thread(
                    created_thread.id.clone(),
                    ThreadPatch {
                        title: Some(derived_title),
                        ..ThreadPatch::default()
                    },
                )
                .await
        {
            debug!(
                thread_id = %created_thread.id.0,
                error = %err,
                "best-effort update of pure-image mobile thread title failed"
            );
        }
    }

    let turn_attachments = committed_attachments
        .into_iter()
        .map(|att| TurnImageAttachment {
            meta: att.meta,
            path: att.path,
        })
        .collect();

    let started = match inner
        .scheduler
        .start_run(StartRunRequest {
            run_id: None,
            thread_id: created_thread.id.clone(),
            prompt: parsed.text,
            attachments: turn_attachments,
            skill_refs: parsed.skill_refs,
            pre_resolved_skills: Vec::new(),
            agent_id: Some(resolved.agent_id),
            instance_id: Some(resolved.instance_id),
            model_id: parsed.model_id,
            preserve_explicit_model_selection: false,
            permission_mode: Some(parsed.permission_mode),
            plan_mode: Some(plan_mode),
            effort,
            launch_config: Some(resolved.launch_config),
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
        })
        .await
    {
        Ok(started) => {
            if !parsed.attachment_ids.is_empty() {
                dispatcher.consume_staged_attachments(peer.connection_id, &parsed.attachment_ids);
            }
            started
        }
        Err(err) => {
            // Unbind committed attachments back to staging BEFORE deleting the thread so SQLite's
            // `ON DELETE CASCADE` does not destroy them and this session retains staged ownership
            // for safe retries with the same `commandId` and `attachmentIds`.
            if !parsed.attachment_ids.is_empty()
                && let Err(unbind_err) = inner
                    .storage
                    .unbind_thread_attachments(created_thread.id.clone())
                    .await
            {
                debug!(
                    thread_id = %created_thread.id.0,
                    error = %unbind_err,
                    "best-effort unbind of thread attachments during thread.create rollback failed"
                );
            }
            if let Err(cleanup_err) = inner.storage.delete_thread(created_thread.id).await {
                debug!(
                    error = %cleanup_err,
                    "best-effort cleanup of thread after failed initial run.start failed"
                );
            }
            return map_scheduler_error(id, err);
        }
    };

    let host_id = inner.device_store.host_id();
    let thread_summary = match inner
        .storage
        .get_thread_summary(created_thread.id.clone(), host_id.clone())
        .await
    {
        Ok(Some(summary)) => summary,
        Ok(None) | Err(_) => created_thread.into_summary(host_id),
    };

    let receipt_payload = json!({
        "threadId": thread_summary.id.0,
        "runId": started.run_id.0,
    });
    let outcome = match inner
        .storage
        .record_command_receipt(parsed.command_id, Some(fingerprint), receipt_payload)
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => return map_storage_error(id, err),
    };

    dispatcher.publish_event(HostEvent::ThreadChanged {
        thread: thread_summary.clone(),
    });

    let result = ThreadCreateResult {
        receipt: outcome.into_receipt(),
        thread: thread_summary,
        run_id: started.run_id,
    };
    rpc_ok(id, &result)
}

async fn replay_thread_create_receipt(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    receipt: pigcode_protocol::CommandReceipt,
) -> RpcMessage {
    let Some(thread_id_str) = receipt.result.get("threadId").and_then(Value::as_str) else {
        return rpc_err(
            id,
            ErrorCode::InternalError,
            "stored thread.create receipt is missing threadId",
        );
    };
    let Some(run_id_str) = receipt.result.get("runId").and_then(Value::as_str) else {
        return rpc_err(
            id,
            ErrorCode::InternalError,
            "stored thread.create receipt is missing runId",
        );
    };

    let thread_id = ThreadId(thread_id_str.to_owned());
    let run_id = RunId(run_id_str.to_owned());
    let inner = dispatcher.inner();
    let host_id = inner.device_store.host_id();

    let thread = match inner
        .storage
        .get_thread_summary(thread_id.clone(), host_id)
        .await
    {
        Ok(Some(summary)) => summary,
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("thread not found: {}", thread_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    };

    let result = ThreadCreateResult {
        receipt,
        thread,
        run_id,
    };
    rpc_ok(id, &result)
}

/// Handles `thread.update` (`pinned`, `archived`, `readSeq`, and optional `title`).
pub(crate) async fn handle_thread_update(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let Some(raw_params) = params else {
        return rpc_err(
            id,
            ErrorCode::InvalidParams,
            "missing required params object",
        );
    };

    let title = match raw_params.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw_title)) => {
            let trimmed = raw_title.trim();
            if trimmed.is_empty() {
                return rpc_err(id, ErrorCode::InvalidParams, "title must not be empty");
            }
            Some(trimmed.to_owned())
        }
        Some(_) => {
            return rpc_err(id, ErrorCode::InvalidParams, "title must be a string");
        }
    };

    let parsed: ThreadUpdateParams = match parse_required_params(&id, Some(raw_params)) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };

    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }
    let mut archived_to_patch = parsed.archived;
    if let Some(archive_flag) = parsed.archived {
        match dispatcher
            .inner()
            .storage
            .get_thread_bot_kind(&parsed.thread_id)
            .await
        {
            Ok(Some((
                _,
                pigcode_protocol::BotThreadKind::BotHome
                | pigcode_protocol::BotThreadKind::BotChannel,
            ))) => {
                return rpc_err(
                    id,
                    ErrorCode::Forbidden,
                    "a Bot's permanent home or channel thread cannot be archived",
                );
            }
            Ok(Some((
                Some(bot_id),
                pigcode_protocol::BotThreadKind::BotSideTask
                | pigcode_protocol::BotThreadKind::BotRoutine,
            ))) => {
                let Some(bot_service) = dispatcher.bot_service() else {
                    return rpc_err(
                        id,
                        ErrorCode::Conflict,
                        "bot service is not attached; cannot archive Bot thread",
                    );
                };
                if archive_flag {
                    if let Err(err) = bot_service
                        .archive_side_task(&bot_id, &parsed.thread_id, None)
                        .await
                    {
                        return super::bots::map_bot_error(id, err);
                    }
                    archived_to_patch = None;
                } else {
                    if let Err(err) = bot_service
                        .unarchive_side_task(&bot_id, &parsed.thread_id)
                        .await
                    {
                        return super::bots::map_bot_error(id, err);
                    }
                    archived_to_patch = None;
                }
            }
            Ok(_) => {}
            Err(err) => return map_storage_error(id, err),
        }
    }

    let inner = dispatcher.inner();
    let record = match inner
        .storage
        .update_thread(
            parsed.thread_id.clone(),
            ThreadPatch {
                title,
                pinned: parsed.pinned,
                archived: archived_to_patch,
                read_seq: parsed.read_seq,
                ..ThreadPatch::default()
            },
        )
        .await
    {
        Ok(rec) => rec,
        Err(err) => return map_storage_error(id, err),
    };

    if archived_to_patch == Some(true) {
        if let Err(err) = inner.scheduler.interrupt_run(&parsed.thread_id, None).await {
            tracing::debug!(
                thread_id = %parsed.thread_id.0,
                error = %err,
                "interrupt_run on mobile thread archive ignored"
            );
        }
        inner.scheduler.emit_cua_session_closed(&parsed.thread_id.0);
        inner.scheduler.revoke_user_mcp_lease(&parsed.thread_id);
    }

    let mut summary = record.into_summary(inner.device_store.host_id());
    dispatcher.publish_event(HostEvent::ThreadChanged {
        thread: summary.clone(),
    });

    if !matches!(
        inner.storage.get_thread_bot_kind(&summary.id).await,
        Ok(Some((None, pigcode_protocol::BotThreadKind::User)))
    ) {
        summary = super::bots::sanitize_bot_thread_summary_for_mobile(summary);
    }

    let result = ThreadUpdateResult { thread: summary };
    rpc_ok(id, &result)
}

/// Handles `thread.subscribe`, verifying the thread exists, registering this connection's
/// subscription before reading the snapshot (preventing lost events), and returning the pure
/// `seq` catch-up/tail page plus any active run.
pub(crate) async fn handle_thread_subscribe(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadSubscribeParams = match parse_required_params(&id, params) {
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
    let is_bot_thread = match inner.storage.get_thread_bot_kind(&parsed.thread_id).await {
        Ok(Some((None, pigcode_protocol::BotThreadKind::User))) => false,
        Ok(Some(_)) => true,
        Ok(None) => {
            return rpc_err(
                id,
                ErrorCode::NotFound,
                format!("thread not found: {}", parsed.thread_id.0),
            );
        }
        Err(err) => return map_storage_error(id, err),
    };

    dispatcher
        .subscribe_connection(peer.connection_id, parsed.thread_id.clone())
        .await;

    let page = match inner
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: parsed.thread_id.clone(),
            before_seq: None,
            after_seq: parsed.after_seq,
            limit: parsed.limit,
        })
        .await
    {
        Ok(page) => page,
        Err(err) => return map_storage_error(id, err),
    };

    let active_run = match inner
        .storage
        .get_active_run_for_thread(parsed.thread_id.clone())
        .await
    {
        Ok(run) => run.map(|rec| rec.to_summary()),
        Err(err) => return map_storage_error(id, err),
    };

    let context_usage = match inner
        .storage
        .get_thread_context_usage(parsed.thread_id.clone())
        .await
    {
        Ok(usage) => usage,
        Err(err) => return map_storage_error(id, err),
    };

    let events = if is_bot_thread {
        page.events
            .into_iter()
            .map(super::bots::sanitize_bot_thread_event_for_mobile)
            .collect()
    } else {
        page.events
    };

    // Read the current summary after subscribing so concurrent archive/restore updates can
    // reach the client even while the initial RPC is still in flight.
    let thread = match inner.storage.get_thread(parsed.thread_id.clone()).await {
        Ok(Some(record)) => record.into_summary(inner.device_store.host_id()),
        Ok(None) => {
            return rpc_err(id, ErrorCode::NotFound, "thread no longer exists");
        }
        Err(err) => return map_storage_error(id, err),
    };
    let result = ThreadSubscribeResult {
        events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
        active_run,
        context_usage,
        thread: Some(if is_bot_thread {
            super::bots::sanitize_bot_thread_summary_for_mobile(thread)
        } else {
            thread
        }),
    };
    rpc_ok(id, &result)
}

/// Handles `thread.unsubscribe`, immediately flushing any buffered `thread.delta` for this thread
/// before removing the subscription so causal order is preserved.
pub(crate) async fn handle_thread_unsubscribe(
    dispatcher: &MobileRpcDispatcher,
    peer: &AuthenticatedPeer,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadUnsubscribeParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }

    let unsubscribed = dispatcher
        .unsubscribe_connection(peer.connection_id, parsed.thread_id)
        .await;

    let result = ThreadUnsubscribeResult { unsubscribed };
    rpc_ok(id, &result)
}

/// Handles `thread.events` using pure monotonic `seq` forward/backward/window pagination.
pub(crate) async fn handle_thread_events(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadEventsParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }

    let is_bot_thread = match dispatcher
        .inner()
        .storage
        .get_thread_bot_kind(&parsed.thread_id)
        .await
    {
        Ok(Some((None, pigcode_protocol::BotThreadKind::User))) => false,
        Ok(_) => true,
        Err(err) => return map_storage_error(id, err),
    };

    let page = match dispatcher
        .inner()
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: parsed.thread_id,
            before_seq: parsed.before_seq,
            after_seq: parsed.after_seq,
            limit: parsed.limit,
        })
        .await
    {
        Ok(page) => page,
        Err(err) => return map_storage_error(id, err),
    };

    let events = if is_bot_thread {
        page.events
            .into_iter()
            .map(super::bots::sanitize_bot_thread_event_for_mobile)
            .collect()
    } else {
        page.events
    };

    let result = ThreadEventsResult {
        events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
    };
    rpc_ok(id, &result)
}

/// Handles `thread.rewind` from Mobile clients.
pub(crate) async fn handle_thread_rewind(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadRewindParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }
    match dispatcher
        .inner()
        .storage
        .get_thread_bot_kind(&parsed.thread_id)
        .await
    {
        Ok(Some((_, pigcode_protocol::BotThreadKind::BotRoutine))) => {
            return rpc_err(id, ErrorCode::Forbidden, "例程内部会话不支持时间线回退");
        }
        Ok(Some((Some(bot_id), _))) => match dispatcher.inner().storage.get_bot(&bot_id).await {
            Ok(Some(b)) if b.archived_at.is_none() => {}
            Ok(_) => {
                return rpc_err(id, ErrorCode::Conflict, "已归档 Bot 的会话不支持回退");
            }
            Err(err) => return map_storage_error(id, err),
        },
        Ok(_) => {}
        Err(err) => return map_storage_error(id, err),
    }
    match dispatcher
        .inner
        .scheduler
        .rewind_thread(
            &parsed.thread_id,
            parsed.before_seq,
            parsed.restore_code,
            parsed.checkpoint_id,
        )
        .await
    {
        Ok(res) => rpc_ok(id, &res),
        Err(err) => map_scheduler_error(id, err),
    }
}

/// Handles `thread.fork` from Mobile clients.
pub(crate) async fn handle_thread_fork(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadForkParams = match parse_required_params(&id, params) {
        Ok(p) => p,
        Err(err_msg) => return err_msg,
    };
    if parsed.thread_id.0.trim().is_empty() {
        return rpc_err(id, ErrorCode::InvalidParams, "threadId must not be empty");
    }
    if let Some(err) = reject_if_bot_channel_thread(dispatcher, &id, &parsed.thread_id).await {
        return err;
    }
    match dispatcher
        .inner()
        .storage
        .get_thread_bot_kind(&parsed.thread_id)
        .await
    {
        Ok(Some((Some(_), _)))
        | Ok(Some((
            _,
            pigcode_protocol::BotThreadKind::BotHome
            | pigcode_protocol::BotThreadKind::BotSideTask
            | pigcode_protocol::BotThreadKind::BotRoutine
            | pigcode_protocol::BotThreadKind::BotChannel,
        ))) => {
            return rpc_err(
                id,
                ErrorCode::Forbidden,
                "手机端不支持直接分叉 Bot 会话，请新建侧线程继续处理",
            );
        }
        Ok(_) => {}
        Err(err) => return map_storage_error(id, err),
    }
    match dispatcher
        .inner
        .scheduler
        .fork_thread(&parsed.thread_id, parsed.through_seq, parsed.title)
        .await
    {
        Ok(res) => rpc_ok(id, &res),
        Err(err) => map_scheduler_error(id, err),
    }
}

/// Handles `thread.compact` from Mobile clients.
pub(crate) async fn handle_thread_compact(
    dispatcher: &MobileRpcDispatcher,
    id: String,
    params: Option<Value>,
) -> RpcMessage {
    let parsed: ThreadCompactParams = match parse_required_params(&id, params) {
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
    let thread = match inner.storage.get_thread(parsed.thread_id.clone()).await {
        Ok(Some(thread)) => thread,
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
        return rpc_err(id, ErrorCode::Conflict, "会话已归档，无法压缩上下文");
    }
    let is_bot_thread = match inner.storage.get_thread_bot_kind(&thread.id).await {
        Ok(Some((Some(bot_id), _))) => {
            if dispatcher.bot_service().is_none() {
                return rpc_err(
                    id,
                    ErrorCode::Conflict,
                    "当前主机未启用 Bot 服务，无法压缩 Bot 会话",
                );
            }
            match inner.storage.get_bot(&bot_id).await {
                Ok(Some(b)) if b.archived_at.is_none() => true,
                Ok(_) => {
                    return rpc_err(id, ErrorCode::Conflict, "所属 Bot 已归档，无法压缩其会话");
                }
                Err(err) => return map_storage_error(id, err),
            }
        }
        Ok(_) => false,
        Err(err) => return map_storage_error(id, err),
    };

    let sessions = inner
        .storage
        .list_agent_sessions(thread.id.clone())
        .await
        .unwrap_or_default();
    let active_session = sessions
        .iter()
        .rev()
        .find(|s| {
            s.status == crate::storage::AgentSessionStatus::Active
                && s.native_session_id
                    .as_deref()
                    .is_some_and(|nid| !nid.trim().is_empty())
        })
        .or_else(|| {
            sessions.iter().rev().find(|s| {
                s.status != crate::storage::AgentSessionStatus::Stopped
                    && s.native_session_id
                        .as_deref()
                        .is_some_and(|nid| !nid.trim().is_empty())
            })
        });

    let target_instance_key = active_session
        .and_then(|s| s.instance_id.clone().or_else(|| Some(s.agent_id.clone())))
        .or_else(|| thread.last_instance_id.clone())
        .or_else(|| thread.default_instance_id.clone())
        .or_else(|| thread.last_agent_id.clone())
        .unwrap_or_else(|| thread.default_agent_id.clone());

    let resolved = match resolve_instance(dispatcher, &target_instance_key, &thread.project_id.0) {
        Ok(inst) => inst,
        Err(rpc_error) => return RpcMessage::Failure(RpcFailure::new(id, rpc_error)),
    };

    let mut req = CompactThreadRequest::new(thread.id);
    req.instructions = parsed.instructions;
    req.agent_id = Some(resolved.agent_id);
    req.instance_id = Some(resolved.instance_id);
    req.model_id = thread.last_model_id;
    req.launch_config = Some(resolved.launch_config);

    if is_bot_thread {
        let Some(bot_service) = dispatcher.bot_service() else {
            return rpc_err(
                id,
                ErrorCode::Conflict,
                "bot service is not attached; cannot compact Bot thread",
            );
        };
        return match bot_service.compact_bot_thread(req).await {
            Ok(res) => rpc_ok(id, &res),
            Err(err) => super::bots::map_bot_error(id, err),
        };
    }

    match inner.scheduler.compact_thread(req).await {
        Ok(res) => rpc_ok(id, &res),
        Err(err) => map_scheduler_error(id, err),
    }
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

fn derive_thread_title(text: &str, fallback_attachment_name: Option<&str>) -> String {
    if let Some(first_line) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
        let title: String = first_line.chars().take(MAX_DERIVED_TITLE_CHARS).collect();
        if !title.is_empty() {
            return title;
        }
    }
    if let Some(file_name) = fallback_attachment_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        let title: String = file_name.chars().take(MAX_DERIVED_TITLE_CHARS).collect();
        if !title.is_empty() {
            return title;
        }
    }
    if fallback_attachment_name.is_some() {
        "图片消息".to_owned()
    } else {
        "New thread".to_owned()
    }
}
