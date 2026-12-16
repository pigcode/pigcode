//! Desktop thread listing, draft options, idempotent creation, updates, subscriptions,
//! and pure `seq`-paginated event timeline RPC handlers.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use pigcode_protocol::domain::{
    AttachmentId, CommandReceipt, HostEvent, MAX_MESSAGE_ATTACHMENTS, ProjectSummary, RunId,
    ThreadId, ThreadSummary, WorktreeId, WorktreeStatus,
};
use pigcode_protocol::methods::{
    self, ThreadCompactParams, ThreadCreateParams, ThreadCreateResult, ThreadDraftOptionsParams,
    ThreadDraftOptionsResult, ThreadEventsParams, ThreadEventsResult, ThreadForkParams,
    ThreadListParams, ThreadListResult, ThreadListSubagentsParams, ThreadListSubagentsResult,
    ThreadRewindParams, ThreadSubscribeParams, ThreadSubscribeResult, ThreadUnsubscribeParams,
    ThreadUnsubscribeResult, ThreadUpdateParams, ThreadUpdateResult,
};
use pigcode_protocol::rpc::{ErrorCode, RpcError};
use serde_json::{Value, json};
use tracing::debug;

use crate::agents::{CompactThreadRequest, StartRunRequest, TurnImageAttachment};
use crate::git::{GitError, discover_external_worktrees, normalize_git_path};
use crate::rpc::desktop::management::{collect_for_project, resolve_for_project};
use crate::rpc::desktop::{
    CallContext, DesktopRpcInner, RpcResult, decode_optional_params, decode_required_params,
    encode_result, map_git_error, map_scheduler_error, map_storage_error,
};
use crate::storage::{
    NewThread, NewWorktree, ReceiptLookup, ThreadEventsQuery, ThreadListQuery, ThreadPatch,
    compute_request_fingerprint,
};

/// Prefix assigned by RFC 02 §4.2 to read-only discovered external worktrees.
const EXTERNAL_WORKTREE_ID_PREFIX: &str = "wt_external_";

/// Maximum UTF-8 character count for an auto-derived thread title.
const MAX_DERIVED_TITLE_CHARS: usize = 80;

/// `thread.list` — lists threads ordered by `pinned DESC, updated_at DESC, id DESC`.
pub(crate) async fn thread_list(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadListParams = decode_optional_params(params)?;
    if parsed.limit == Some(0) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "limit must be greater than zero",
        ));
    }

    let page = inner
        .deps
        .storage
        .list_threads(ThreadListQuery {
            host_id: inner.host_id(),
            project_id: parsed.project_id,
            include_archived: parsed.include_archived.unwrap_or(false),
            cursor: parsed.cursor,
            limit: parsed.limit,
        })
        .await
        .map_err(map_storage_error)?;

    encode_result(&ThreadListResult {
        threads: page.threads,
        next_cursor: page.next_cursor,
    })
}

/// `thread.listSubagents` — lists host-orchestrated cross-agent delegated tasks owned by `threadId`.
pub(crate) async fn thread_list_subagents(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: ThreadListSubagentsParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    let tasks = inner
        .deps
        .storage
        .list_delegated_task_views_for_parent(parsed.thread_id)
        .await
        .map_err(map_storage_error)?;
    encode_result(&ThreadListSubagentsResult { tasks })
}

/// `thread.draftOptions` — returns available Agent instances, models, and resolved default
/// instance/model selection (honoring project overrides, global defaults, and quota fallback).
pub(crate) async fn thread_draft_options(
    inner: &DesktopRpcInner,
    params: Option<Value>,
) -> RpcResult {
    let parsed: ThreadDraftOptionsParams = decode_optional_params(params)?;
    let defaults = super::management::load_agent_defaults(inner)?;
    let instances = collect_for_project(
        inner,
        parsed
            .project_id
            .as_ref()
            .map(|id| (&defaults, id.0.as_str())),
    )
    .await?;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let resolved = super::management::resolve_new_thread_selection(
        &instances,
        &defaults,
        parsed.project_id.as_ref().map(|p| p.0.as_str()),
        now_ms,
    );

    encode_result(&ThreadDraftOptionsResult {
        instances,
        default_instance_id: resolved.instance_id,
        default_model_id: resolved.model_id,
        fallback_notice: resolved.fallback_notice,
    })
}

/// `thread.create` — idempotently creates a new thread and starts its initial Agent run.
pub(crate) async fn thread_create(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadCreateParams = decode_required_params(params)?;
    if parsed.command_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "commandId must not be empty",
        ));
    }
    if parsed.project_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "projectId must not be empty",
        ));
    }
    if parsed.instance_id.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "instanceId must not be empty",
        ));
    }
    if parsed
        .worktree_id
        .as_ref()
        .is_some_and(|w| w.0.trim().is_empty())
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "worktreeId must not be empty",
        ));
    }
    if parsed.text.trim().is_empty()
        && parsed.attachment_ids.is_empty()
        && parsed.kb_refs.is_empty()
    {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "text, attachmentIds, or kbRefs must not be empty",
        ));
    }
    validate_attachment_ids(&parsed.attachment_ids)?;

    let _cmd_guard = inner.lock_command_id(&parsed.command_id).await;

    let canonical_params = serde_json::to_value(&parsed).map_err(|err| {
        RpcError::new(
            ErrorCode::InternalError,
            format!("failed to canonicalize thread.create params: {err}"),
        )
    })?;
    let fingerprint =
        compute_request_fingerprint(methods::shared::THREAD_CREATE, &canonical_params);

    match inner
        .deps
        .storage
        .check_command_receipt(parsed.command_id.clone(), Some(fingerprint.clone()))
        .await
        .map_err(map_storage_error)?
    {
        ReceiptLookup::Replayed(receipt) => {
            let replayed = reconstruct_thread_create_replay(inner, receipt).await?;
            return encode_result(&replayed);
        }
        ReceiptLookup::Missing => {}
    }

    let project = inner
        .deps
        .storage
        .get_project(parsed.project_id.clone())
        .await
        .map_err(map_storage_error)?
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::NotFound,
                format!("project not found: {}", parsed.project_id.0),
            )
        })?;
    if project.archived_at.is_some() {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            format!("project `{}` is archived", project.id.0),
        ));
    }
    if inner
        .deps
        .storage
        .is_project_bot_home(&project.id)
        .await
        .map_err(map_storage_error)?
        == Some(true)
    {
        return Err(RpcError::new(
            ErrorCode::Forbidden,
            "cannot create a regular thread inside an internal Bot home project",
        ));
    }

    let resolved_worktree = match parsed.worktree_id.clone() {
        Some(worktree_id) => {
            Some(resolve_thread_create_worktree(inner, &project, worktree_id).await?)
        }
        None => None,
    };
    let resolved_worktree_id = resolved_worktree.as_ref().map(|(id, _)| id.clone());
    let should_bind_origin = resolved_worktree
        .as_ref()
        .is_some_and(|(_, bind_origin)| *bind_origin);

    let resolved_agent = resolve_for_project(inner, &parsed.instance_id, Some(&project.id.0))?;
    if !resolved_agent.enabled {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            format!(
                "agent instance `{}` is disabled; enable it in Settings -> Agent before starting a new thread",
                resolved_agent.instance_id
            ),
        ));
    }
    let initial_title = derive_thread_title(&parsed.text, None);
    let plan_mode = parsed.plan_mode.unwrap_or(false);

    let created_thread = inner
        .deps
        .storage
        .create_thread(NewThread {
            id: None,
            project_id: project.id,
            parent_thread_id: None,
            worktree_id: resolved_worktree_id.clone(),
            title: initial_title.clone(),
            default_agent_id: resolved_agent.agent_id.clone(),
            default_instance_id: Some(resolved_agent.instance_id.clone()),
            permission_mode: parsed.permission_mode,
            plan_mode,
            pinned: false,
            created_at: None,
        })
        .await
        .map_err(map_storage_error)?;

    let committed_attachments = if parsed.attachment_ids.is_empty() {
        Vec::new()
    } else {
        match inner
            .deps
            .storage
            .commit_for_thread(parsed.attachment_ids.clone(), created_thread.id.clone())
            .await
        {
            Ok(list) => list,
            Err(err) => {
                if let Err(cleanup_err) = inner
                    .deps
                    .storage
                    .delete_thread(created_thread.id.clone())
                    .await
                {
                    debug!(
                        thread_id = %created_thread.id.0,
                        error = %cleanup_err,
                        "failed to roll back newly created thread after attachment commit failure"
                    );
                }
                return Err(map_storage_error(err));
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
                .deps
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
                "best-effort update of pure-image thread title failed"
            );
        }
    }

    let turn_attachments: Vec<TurnImageAttachment> = committed_attachments
        .into_iter()
        .map(|att| TurnImageAttachment {
            meta: att.meta,
            path: att.path,
        })
        .collect();

    let mut start_req = StartRunRequest::new(created_thread.id.clone(), parsed.text.clone());
    start_req.attachments = turn_attachments;
    start_req.skill_refs = parsed.skill_refs;
    start_req.kb_refs = parsed.kb_refs;
    start_req.agent_id = Some(resolved_agent.agent_id);
    start_req.instance_id = Some(resolved_agent.instance_id);
    start_req.model_id = parsed.model_id.or(resolved_agent.default_model_id);
    start_req.effort = normalize_effort_param(parsed.effort);
    start_req.permission_mode = Some(parsed.permission_mode);
    start_req.plan_mode = Some(plan_mode);
    start_req.launch_config = Some(resolved_agent.launch_config);

    let started = match inner.deps.scheduler.start_run(start_req).await {
        Ok(started) => started,
        Err(err) => {
            if !parsed.attachment_ids.is_empty()
                && let Err(unbind_err) = inner
                    .deps
                    .storage
                    .unbind_thread_attachments(created_thread.id.clone())
                    .await
            {
                debug!(
                    thread_id = %created_thread.id.0,
                    error = %unbind_err,
                    "failed to unbind attachments back to staging during thread.create rollback"
                );
            }
            if let Err(cleanup_err) = inner
                .deps
                .storage
                .delete_thread(created_thread.id.clone())
                .await
            {
                debug!(
                    thread_id = %created_thread.id.0,
                    error = %cleanup_err,
                    "failed to roll back newly created thread after start_run failure"
                );
            }
            return Err(map_scheduler_error(err));
        }
    };

    if should_bind_origin
        && let Some(wt_id) = resolved_worktree_id
        && let Err(err) = inner
            .deps
            .storage
            .set_worktree_origin_thread(wt_id.clone(), Some(created_thread.id.clone()))
            .await
    {
        debug!(
            worktree_id = %wt_id.0,
            thread_id = %created_thread.id.0,
            error = %err,
            "best-effort update of worktree origin thread failed"
        );
    }

    let host_id = inner.host_id();
    let thread_summary = inner
        .deps
        .storage
        .get_thread_summary(created_thread.id.clone(), host_id.clone())
        .await
        .map_err(map_storage_error)?
        .unwrap_or_else(|| created_thread.into_summary(host_id));

    let stored_payload = json!({
        "threadId": thread_summary.id,
        "runId": started.run_id,
        "thread": &thread_summary,
    });
    let receipt = inner
        .deps
        .storage
        .record_command_receipt(parsed.command_id, Some(fingerprint), stored_payload)
        .await
        .map_err(map_storage_error)?
        .into_receipt();

    inner.emit_host_event(HostEvent::ThreadChanged {
        thread: thread_summary.clone(),
    });

    encode_result(&ThreadCreateResult {
        receipt,
        thread: thread_summary,
        run_id: started.run_id,
    })
}

/// `thread.update` — updates `pinned`, `archived`, and/or `readSeq` watermark, broadcasting `thread.changed`.
pub(crate) async fn thread_update(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadUpdateParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    let mut archived_to_patch = parsed.archived;
    if let Some(archive_flag) = parsed.archived
        && let Some((Some(bot_id), kind)) = inner
            .deps
            .storage
            .get_thread_bot_kind(&parsed.thread_id)
            .await
            .map_err(map_storage_error)?
    {
        match kind {
            pigcode_protocol::BotThreadKind::BotHome
            | pigcode_protocol::BotThreadKind::BotChannel => {
                return Err(RpcError::new(
                    ErrorCode::Forbidden,
                    "a Bot's permanent home or channel thread cannot be archived via thread.update",
                ));
            }
            pigcode_protocol::BotThreadKind::BotSideTask
            | pigcode_protocol::BotThreadKind::BotRoutine => {
                let Some(bot_service) = inner.bot_service() else {
                    return Err(RpcError::new(
                        ErrorCode::Conflict,
                        "bot service is not attached; cannot archive Bot thread",
                    ));
                };
                if archive_flag {
                    bot_service
                        .archive_side_task(&bot_id, &parsed.thread_id, None)
                        .await
                        .map_err(super::bots::map_bot_error)?;
                    archived_to_patch = None;
                } else {
                    bot_service
                        .unarchive_side_task(&bot_id, &parsed.thread_id)
                        .await
                        .map_err(super::bots::map_bot_error)?;
                    archived_to_patch = None;
                }
            }
            pigcode_protocol::BotThreadKind::User => {}
        }
    }

    let updated = inner
        .deps
        .storage
        .update_thread(
            parsed.thread_id.clone(),
            ThreadPatch {
                pinned: parsed.pinned,
                archived: archived_to_patch,
                read_seq: parsed.read_seq,
                ..ThreadPatch::default()
            },
        )
        .await
        .map_err(map_storage_error)?
        .into_summary(inner.host_id());

    if archived_to_patch == Some(true) {
        if let Err(err) = inner
            .deps
            .scheduler
            .interrupt_run(&parsed.thread_id, None)
            .await
        {
            tracing::debug!(
                thread_id = %parsed.thread_id.0,
                error = %err,
                "interrupt_run on desktop thread archive ignored"
            );
        }
        inner.deps.scheduler.emit_cua_session_closed(&updated.id.0);
        inner
            .deps
            .scheduler
            .revoke_user_mcp_lease(&parsed.thread_id);
    }

    inner.emit_host_event(HostEvent::ThreadChanged {
        thread: updated.clone(),
    });

    encode_result(&ThreadUpdateResult { thread: updated })
}

/// `thread.subscribe` — returns initial/catch-up timeline events + active run metadata and
/// registers live event delivery for the calling remote Desktop peer.
pub(crate) async fn thread_subscribe(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: ThreadSubscribeParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.limit == Some(0) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "limit must be greater than zero",
        ));
    }

    // Verify the thread exists before registering live subscription delivery.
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

    // Register live event delivery BEFORE reading the snapshot so real-time `thread.event` and
    // `thread.delta` emitted during the DB read window cannot be dropped.
    let newly_subscribed = ctx
        .peer_connection_id
        .is_some_and(|conn_id| inner.subscribe_peer_thread(conn_id, parsed.thread_id.clone()));

    let snapshot = async {
        let page = inner
            .deps
            .storage
            .query_events(ThreadEventsQuery {
                thread_id: parsed.thread_id.clone(),
                before_seq: None,
                after_seq: parsed.after_seq,
                limit: parsed.limit,
            })
            .await
            .map_err(map_storage_error)?;

        let active_run = inner
            .deps
            .storage
            .get_active_run_for_thread(parsed.thread_id.clone())
            .await
            .map_err(map_storage_error)?
            .map(|run| run.to_summary());

        let context_usage = inner
            .deps
            .storage
            .get_thread_context_usage(parsed.thread_id.clone())
            .await
            .map_err(map_storage_error)?;

        Ok((page, active_run, context_usage))
    }
    .await;

    let (page, active_run, context_usage) = match snapshot {
        Ok(res) => res,
        Err(err) => {
            if newly_subscribed && let Some(conn_id) = ctx.peer_connection_id {
                let _rolled_back = inner.unsubscribe_peer_thread(conn_id, &parsed.thread_id);
            }
            return Err(err);
        }
    };

    encode_result(&ThreadSubscribeResult {
        events: page.events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
        active_run,
        context_usage,
        thread: None,
    })
}

/// `thread.unsubscribe` — detaches live `thread.event` / `thread.delta` delivery for a thread.
pub(crate) async fn thread_unsubscribe(
    inner: &DesktopRpcInner,
    ctx: &CallContext,
    params: Option<Value>,
) -> RpcResult {
    let parsed: ThreadUnsubscribeParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }

    let unsubscribed = match ctx.peer_connection_id {
        Some(conn_id) => inner.unsubscribe_peer_thread(conn_id, &parsed.thread_id),
        None => true,
    };

    encode_result(&ThreadUnsubscribeResult { unsubscribed })
}

/// `thread.events` — pure monotonic `seq` forward/backward cursor pagination over `thread_events`.
pub(crate) async fn thread_events(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadEventsParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if parsed.limit == Some(0) {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "limit must be greater than zero",
        ));
    }

    let page = inner
        .deps
        .storage
        .query_events(ThreadEventsQuery {
            thread_id: parsed.thread_id,
            before_seq: parsed.before_seq,
            after_seq: parsed.after_seq,
            limit: parsed.limit,
        })
        .await
        .map_err(map_storage_error)?;

    encode_result(&ThreadEventsResult {
        events: page.events,
        latest_seq: page.latest_seq,
        has_more: page.has_more,
    })
}

async fn reconstruct_thread_create_replay(
    inner: &DesktopRpcInner,
    receipt: CommandReceipt,
) -> Result<ThreadCreateResult, RpcError> {
    let run_id = receipt
        .result
        .get("runId")
        .and_then(Value::as_str)
        .map(|s| RunId(s.to_owned()))
        .ok_or_else(|| {
            RpcError::new(
                ErrorCode::InternalError,
                "stored thread.create receipt is missing runId",
            )
        })?;

    let thread_id = receipt
        .result
        .get("threadId")
        .and_then(Value::as_str)
        .map(|s| ThreadId(s.to_owned()));

    let stored_thread = receipt
        .result
        .get("thread")
        .cloned()
        .and_then(|v| serde_json::from_value::<ThreadSummary>(v).ok());

    let thread = match thread_id {
        Some(tid) => match inner
            .deps
            .storage
            .get_thread_summary(tid, inner.host_id())
            .await
            .map_err(map_storage_error)?
        {
            Some(live) => live,
            None => stored_thread.ok_or_else(|| {
                RpcError::new(
                    ErrorCode::InternalError,
                    "stored thread.create receipt is missing thread summary",
                )
            })?,
        },
        None => stored_thread.ok_or_else(|| {
            RpcError::new(
                ErrorCode::InternalError,
                "stored thread.create receipt is missing thread summary",
            )
        })?,
    };

    Ok(ThreadCreateResult {
        receipt,
        thread,
        run_id,
    })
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

fn validate_attachment_ids(ids: &[AttachmentId]) -> Result<(), RpcError> {
    if ids.len() > MAX_MESSAGE_ATTACHMENTS {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            format!(
                "attachmentIds length {} exceeds maximum {MAX_MESSAGE_ATTACHMENTS}",
                ids.len()
            ),
        ));
    }
    let mut seen = HashSet::with_capacity(ids.len());
    for id in ids {
        if id.0.trim().is_empty() {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                "attachmentIds entries must not be empty",
            ));
        }
        if !seen.insert(id.0.as_str()) {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!("duplicate attachmentId `{}`", id.0),
            ));
        }
    }
    Ok(())
}

fn derive_thread_title(text: &str, first_attachment_name: Option<&str>) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .or_else(|| {
            first_attachment_name
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .unwrap_or("图片消息");

    let mut chars = first_line.chars();
    let truncated: String = chars.by_ref().take(MAX_DERIVED_TITLE_CHARS).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

/// Validates and resolves an optional `worktreeId` passed to `thread.create`.
///
/// Returns `(worktree_id, should_bind_origin_thread)`. When the caller picks a read-only external
/// Git worktree discovered via `worktree.list` (`wt_external_*`), this registers it in SQLite
/// before creating the thread so foreign-key integrity and scheduler workspace resolution hold.
async fn resolve_thread_create_worktree(
    inner: &DesktopRpcInner,
    project: &ProjectSummary,
    worktree_id: WorktreeId,
) -> Result<(WorktreeId, bool), RpcError> {
    if let Some(wt) = inner
        .deps
        .storage
        .get_worktree(worktree_id.clone())
        .await
        .map_err(map_storage_error)?
    {
        if wt.project_id != project.id {
            return Err(RpcError::new(
                ErrorCode::InvalidParams,
                format!(
                    "worktree `{}` does not belong to project `{}`",
                    worktree_id.0, project.id.0
                ),
            ));
        }
        if wt.status != WorktreeStatus::Active {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                format!("worktree `{}` is deleted", worktree_id.0),
            ));
        }
        if inner
            .deps
            .storage
            .is_worktree_owned_by_bot(&wt.id)
            .await
            .map_err(map_storage_error)?
        {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                format!("worktree `{}` is reserved by a Bot task", wt.id.0),
            ));
        }
        return Ok((wt.id, !wt.external && wt.thread_id.is_none()));
    }

    if worktree_id.0.starts_with(EXTERNAL_WORKTREE_ID_PREFIX)
        && let Some(root_path) = project.root_path.as_deref()
    {
        let existing = inner
            .deps
            .storage
            .list_worktrees(project.id.clone(), false)
            .await
            .map_err(map_storage_error)?;
        let known_paths: Vec<PathBuf> = existing.iter().map(|w| PathBuf::from(&w.path)).collect();
        let discovered = match discover_external_worktrees(
            &inner.deps.git_cli,
            &project.id,
            Path::new(root_path),
            &known_paths,
        )
        .await
        {
            Ok(list) => list,
            Err(GitError::NotAGitRepository { .. } | GitError::InvalidPath { .. }) => Vec::new(),
            Err(err) => return Err(map_git_error(err)),
        };

        if let Some(ext) = discovered.into_iter().find(|d| d.id == worktree_id) {
            let norm_path = normalize_git_path(&ext.path);
            let norm_cwd = normalize_git_path(&ext.cwd);
            let stored = match inner
                .deps
                .storage
                .create_worktree(NewWorktree {
                    id: Some(ext.id.clone()),
                    project_id: project.id.clone(),
                    thread_id: None,
                    path: norm_path.clone(),
                    branch: ext.branch,
                    cwd: Some(norm_cwd),
                    external: true,
                    created_at: None,
                })
                .await
            {
                Ok(wt) => wt,
                Err(_) => {
                    // Handle concurrent registration of the same external worktree cleanly.
                    match inner
                        .deps
                        .storage
                        .get_worktree(ext.id.clone())
                        .await
                        .map_err(map_storage_error)?
                    {
                        Some(wt)
                            if wt.project_id == project.id
                                && wt.status == WorktreeStatus::Active =>
                        {
                            wt
                        }
                        _ => inner
                            .deps
                            .storage
                            .get_active_worktree_by_path(project.id.clone(), norm_path)
                            .await
                            .map_err(map_storage_error)?
                            .ok_or_else(|| {
                                RpcError::new(
                                    ErrorCode::NotFound,
                                    format!("worktree not found: {}", worktree_id.0),
                                )
                            })?,
                    }
                }
            };
            return Ok((stored.id, false));
        }
    }

    Err(RpcError::new(
        ErrorCode::NotFound,
        format!("worktree not found: {}", worktree_id.0),
    ))
}

/// `thread.rewind` — atomically truncates a thread strictly before `beforeSeq`, optionally
/// restoring workspace files from the turn's baseline Git checkpoint, and stops stale agent sessions.
pub(crate) async fn thread_rewind(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadRewindParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    if let Some((maybe_bot_id, kind)) = inner
        .deps
        .storage
        .get_thread_bot_kind(&parsed.thread_id)
        .await
        .map_err(map_storage_error)?
    {
        if matches!(
            kind,
            pigcode_protocol::BotThreadKind::BotChannel
                | pigcode_protocol::BotThreadKind::BotRoutine
        ) {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "频道或例程内部会话不支持时间线回退",
            ));
        }
        if let Some(bot_id) = maybe_bot_id {
            let bot = inner
                .deps
                .storage
                .get_bot(&bot_id)
                .await
                .map_err(map_storage_error)?;
            if bot.is_none_or(|b| b.archived_at.is_some()) {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "已归档 Bot 的会话不支持时间线回退",
                ));
            }
        }
    }
    let result = inner
        .deps
        .scheduler
        .rewind_thread(
            &parsed.thread_id,
            parsed.before_seq,
            parsed.restore_code,
            parsed.checkpoint_id,
        )
        .await
        .map_err(map_scheduler_error)?;
    encode_result(&result)
}

/// `thread.fork` — clones a thread's conversation history up through `throughSeq` into a new child thread.
pub(crate) async fn thread_fork(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadForkParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
        ));
    }
    let forked_bot_id = if let Some((maybe_bot_id, kind)) = inner
        .deps
        .storage
        .get_thread_bot_kind(&parsed.thread_id)
        .await
        .map_err(map_storage_error)?
    {
        if matches!(
            kind,
            pigcode_protocol::BotThreadKind::BotChannel
                | pigcode_protocol::BotThreadKind::BotRoutine
        ) {
            return Err(RpcError::new(
                ErrorCode::Forbidden,
                "频道或例程内部会话不支持分支复制",
            ));
        }
        if let Some(ref bot_id) = maybe_bot_id {
            let bot = inner
                .deps
                .storage
                .get_bot(bot_id)
                .await
                .map_err(map_storage_error)?;
            if bot.is_none_or(|b| b.archived_at.is_some()) {
                return Err(RpcError::new(
                    ErrorCode::Conflict,
                    "已归档 Bot 的会话不支持分支复制",
                ));
            }
        }
        maybe_bot_id
    } else {
        None
    };
    let result = inner
        .deps
        .scheduler
        .fork_thread(&parsed.thread_id, parsed.through_seq, parsed.title)
        .await
        .map_err(map_scheduler_error)?;
    if forked_bot_id.is_some()
        && let Ok(Some(task)) = inner.deps.storage.get_bot_task(&result.thread.id).await
    {
        // Emit via scheduler event bus (same channel as `BotService`) so BOTH Desktop and Mobile
        // receive the new forked side task immediately.
        let _sent = inner
            .deps
            .scheduler
            .event_sender()
            .send(HostEvent::BotTaskChanged {
                task: task.into_summary(inner.host_id()),
            });
    }
    encode_result(&result)
}

/// `thread.compact` — schedules native asynchronous context compaction on the thread's active
/// resumable Agent session (aligned with Orca across Claude, Codex, OpenCode ACP, Antigravity ACP).
pub(crate) async fn thread_compact(inner: &DesktopRpcInner, params: Option<Value>) -> RpcResult {
    let parsed: ThreadCompactParams = decode_required_params(params)?;
    if parsed.thread_id.0.trim().is_empty() {
        return Err(RpcError::new(
            ErrorCode::InvalidParams,
            "threadId must not be empty",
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

    if thread.archived_at.is_some() {
        return Err(RpcError::new(
            ErrorCode::Conflict,
            "cannot compact an archived thread",
        ));
    }
    let is_bot_thread = if let Some((Some(bot_id), _kind)) = inner
        .deps
        .storage
        .get_thread_bot_kind(&thread.id)
        .await
        .map_err(map_storage_error)?
    {
        if inner.bot_service().is_none() {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "bot service is not attached; cannot compact Bot thread",
            ));
        }
        let bot = inner
            .deps
            .storage
            .get_bot(&bot_id)
            .await
            .map_err(map_storage_error)?;
        if bot.is_none_or(|b| b.archived_at.is_some()) {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "cannot compact a thread belonging to an archived Bot",
            ));
        }
        true
    } else {
        false
    };

    let sessions = inner
        .deps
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
                    .is_some_and(|id| !id.trim().is_empty())
        })
        .or_else(|| {
            sessions.iter().rev().find(|s| {
                s.status != crate::storage::AgentSessionStatus::Stopped
                    && s.native_session_id
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty())
            })
        });

    let target_instance_key = active_session
        .and_then(|s| s.instance_id.clone().or_else(|| Some(s.agent_id.clone())))
        .or_else(|| thread.last_instance_id.clone())
        .or_else(|| thread.default_instance_id.clone())
        .or_else(|| thread.last_agent_id.clone())
        .unwrap_or_else(|| thread.default_agent_id.clone());

    let resolved_agent =
        resolve_for_project(inner, &target_instance_key, Some(&thread.project_id.0))?;
    if !resolved_agent.enabled {
        return Err(RpcError::new(
            ErrorCode::AgentUnavailable,
            "此项目未启用会话绑定的 Agent",
        ));
    }

    let mut req = CompactThreadRequest::new(thread.id);
    req.instructions = parsed.instructions;
    req.agent_id = Some(resolved_agent.agent_id);
    req.instance_id = Some(resolved_agent.instance_id);
    req.model_id = thread.last_model_id.or(resolved_agent.default_model_id);
    req.launch_config = Some(resolved_agent.launch_config);

    if is_bot_thread {
        let Some(bot_service) = inner.bot_service() else {
            return Err(RpcError::new(
                ErrorCode::Conflict,
                "bot service is not attached; cannot compact Bot thread",
            ));
        };
        let result = bot_service
            .compact_bot_thread(req)
            .await
            .map_err(super::bots::map_bot_error)?;
        return encode_result(&result);
    }

    let result = inner
        .deps
        .scheduler
        .compact_thread(req)
        .await
        .map_err(map_scheduler_error)?;
    encode_result(&result)
}
