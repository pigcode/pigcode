//! Mobile thread lifecycle, subscription, and pure `seq` timeline pagination RPC handlers
//! (`thread.create`, `thread.update`, `thread.subscribe`, `thread.unsubscribe`, `thread.events`).

use pigcode_protocol::domain::{HostEvent, RunId, ThreadId, WorktreeStatus};
use pigcode_protocol::methods::{
    ThreadCreateParams, ThreadCreateResult, ThreadEventsParams, ThreadEventsResult,
    ThreadSubscribeParams, ThreadSubscribeResult, ThreadUnsubscribeParams, ThreadUnsubscribeResult,
    ThreadUpdateParams, ThreadUpdateResult, shared,
};
use pigcode_protocol::rpc::{ErrorCode, RpcFailure, RpcMessage};
use serde_json::{Value, json};
use tracing::debug;

use crate::agents::StartRunRequest;
use crate::storage::{
    NewThread, ReceiptLookup, ThreadEventsQuery, ThreadPatch, compute_request_fingerprint,
};
use crate::transport::AuthenticatedPeer;

use super::sidebar::resolve_instance;
use super::{
    MobileRpcDispatcher, map_scheduler_error, map_storage_error, parse_required_params, rpc_err,
    rpc_ok,
};

/// Maximum Unicode scalar characters kept when deriving an initial thread title from user text.
const MAX_DERIVED_TITLE_CHARS: usize = 80;

/// Handles `thread.create` with `commandId` idempotency, conflict detection, initial run
/// dispatch, and rollback if starting the initial run fails.
pub(crate) async fn handle_thread_create(
    dispatcher: &MobileRpcDispatcher,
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
        Some(wt.id)
    } else {
        None
    };

    let resolved = match resolve_instance(dispatcher, &parsed.instance_id) {
        Ok(inst) => inst,
        Err(rpc_error) => return RpcMessage::Failure(RpcFailure::new(id, rpc_error)),
    };

    let title = derive_thread_title(&parsed.text);
    let created_thread = match inner
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: resolved_worktree_id,
            title,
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

    let started = match inner
        .scheduler
        .start_run(StartRunRequest {
            run_id: None,
            thread_id: created_thread.id.clone(),
            prompt: parsed.text,
            attachments: Vec::new(),
            skill_refs: parsed.skill_refs,
            agent_id: Some(resolved.agent_id),
            instance_id: Some(resolved.instance_id),
            model_id: parsed.model_id,
            permission_mode: Some(parsed.permission_mode),
            plan_mode: Some(plan_mode),
            effort,
            launch_config: Some(resolved.launch_config),
            workspace_path: None,
            enable_checkpoints: None,
        })
        .await
    {
        Ok(started) => started,
        Err(err) => {
            // Roll back the freshly created empty thread so the client can safely retry with the
            // same `commandId` after transient queue/capacity failures.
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

    let inner = dispatcher.inner();
    let record = match inner
        .storage
        .update_thread(
            parsed.thread_id,
            ThreadPatch {
                title,
                pinned: parsed.pinned,
                archived: parsed.archived,
                read_seq: parsed.read_seq,
                ..ThreadPatch::default()
            },
        )
        .await
    {
        Ok(rec) => rec,
        Err(err) => return map_storage_error(id, err),
    };

    let summary = record.into_summary(inner.device_store.host_id());
    dispatcher.publish_event(HostEvent::ThreadChanged {
        thread: summary.clone(),
    });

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
        .get_active_run_for_thread(parsed.thread_id)
        .await
    {
        Ok(run) => run.map(|rec| rec.to_summary()),
        Err(err) => return map_storage_error(id, err),
    };

    let result = ThreadSubscribeResult {
        events: page.events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
        active_run,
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

    let result = ThreadEventsResult {
        events: page.events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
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

fn derive_thread_title(text: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("New thread");
    let title: String = first_line.chars().take(MAX_DERIVED_TITLE_CHARS).collect();
    if title.is_empty() {
        "New thread".to_owned()
    } else {
        title
    }
}
