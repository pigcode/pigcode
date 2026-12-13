//! Event-driven background reactor for cross-agent delegated subagents:
//! - Child terminal settlement (`Completed` / `Failed` / `Interrupted`) + failure/silent synthesis
//! - Inline `SubagentCompleted` emission onto the parent thread timeline
//! - Cohort-batched parent wakeup (`queue_after_active`) with atomic `pending -> claimed -> delivered`
//! - Child `Question` routing to parent thread (and automatic cancellation if a human answers first)

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pigcode_protocol::{
    DelegatedTaskStatus, HostEvent, PendingRequestKind, PendingRequestView, RunId, RunStatus,
    ThreadEventPayload, ThreadId,
};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::agents::delegation::DelegationService;
use crate::agents::scheduler::StartRunRequest;
use crate::storage::{
    DelegatedTaskPatch, DelegatedTaskRecord, DelegationDeliveryState, NewThreadEvent,
    StorageHandle, delegated_task_status_to_str,
};

/// Debounce window used to batch multiple concurrent child completions into a single parent wakeup.
const COHORT_WAKE_DEBOUNCE: Duration = Duration::from_millis(150);

/// Backoff delay before retrying a transiently failed parent wakeup enqueue (e.g. queue full).
const WAKEUP_RETRY_BACKOFF: Duration = Duration::from_secs(2);

/// Maximum bounded retries for a transiently failed parent wakeup enqueue.
const MAX_WAKEUP_RETRIES: u8 = 3;

/// Maximum character length of a delegated task summary embedded into timeline cards / task views.
const MAX_SUMMARY_CHARS: usize = 4_000;

/// Background event reactor subscribed to [`RunScheduler::subscribe_events`].
pub struct DelegationReactor;

impl DelegationReactor {
    /// Spawns the background reactor task until `shutdown_rx` signals `true`.
    #[must_use]
    pub fn spawn(
        service: Arc<DelegationService>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let mut events_rx = service.scheduler().subscribe_events();
        let scheduled_parents: Arc<Mutex<HashSet<ThreadId>>> = Arc::new(Mutex::new(HashSet::new()));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    event = events_rx.recv() => {
                        match event {
                            Ok(ev) => {
                                handle_host_event(
                                    Arc::clone(&service),
                                    Arc::clone(&scheduled_parents),
                                    ev,
                                )
                                .await;
                            }
                            Err(broadcast::error::RecvError::Lagged(skipped)) => {
                                warn!(
                                    skipped,
                                    "delegation reactor lagged on host event bus; reconciling unsettled tasks and pending wakeups"
                                );
                                reconcile_after_bus_lag(
                                    Arc::clone(&service),
                                    Arc::clone(&scheduled_parents),
                                )
                                .await;
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                }
            }
        })
    }
}

async fn handle_host_event(
    service: Arc<DelegationService>,
    scheduled_parents: Arc<Mutex<HashSet<ThreadId>>>,
    event: HostEvent,
) {
    match event {
        HostEvent::ThreadEvent { event } => match event.payload {
            ThreadEventPayload::RunStarted { .. } => {
                if let Ok(Some(task)) = service
                    .storage()
                    .get_delegated_task_by_child_thread(event.thread_id.clone())
                    .await
                    && !task.status.is_terminal()
                    && task.status != DelegatedTaskStatus::Running
                {
                    let _ignored = service
                        .storage()
                        .update_delegated_task(
                            task.id,
                            DelegatedTaskPatch {
                                child_run_id: event.run_id.map(Some),
                                status: Some(DelegatedTaskStatus::Running),
                                ..DelegatedTaskPatch::default()
                            },
                        )
                        .await;
                }
            }
            ThreadEventPayload::RunCompleted { .. } => {
                settle_child_run(
                    service,
                    scheduled_parents,
                    &event.thread_id,
                    event.run_id.as_ref(),
                    RunStatus::Completed,
                    None,
                )
                .await;
            }
            ThreadEventPayload::RunFailed { message, .. } => {
                settle_child_run(
                    service,
                    scheduled_parents,
                    &event.thread_id,
                    event.run_id.as_ref(),
                    RunStatus::Failed,
                    Some(message),
                )
                .await;
            }
            ThreadEventPayload::RunInterrupted { reason } => {
                settle_child_run(
                    service,
                    scheduled_parents,
                    &event.thread_id,
                    event.run_id.as_ref(),
                    RunStatus::Interrupted,
                    reason,
                )
                .await;
            }
            _ => {}
        },
        HostEvent::RequestPending { request } => {
            handle_child_request_pending(service, request).await;
        }
        HostEvent::RequestResolved {
            request_id,
            thread_id,
            ..
        } => {
            // If a human (or parent) already resolved the child's question, cancel any still-queued
            // redundant parent wakeup run.
            if let Some((parent_tid, wake_run_id)) = service.take_pending_question_wake(&request_id)
            {
                let _ignored = service
                    .scheduler()
                    .cancel_queued_run(&parent_tid, Some(&wake_run_id))
                    .await;
            }
            if let Ok(Some(task)) = service
                .storage()
                .get_delegated_task_by_child_thread(thread_id)
                .await
                && task.status == DelegatedTaskStatus::Waiting
            {
                let _ignored = service
                    .storage()
                    .update_delegated_task(
                        task.id,
                        DelegatedTaskPatch {
                            status: Some(DelegatedTaskStatus::Running),
                            ..DelegatedTaskPatch::default()
                        },
                    )
                    .await;
            }
        }
        _ => {}
    }
}

async fn settle_child_run(
    service: Arc<DelegationService>,
    scheduled_parents: Arc<Mutex<HashSet<ThreadId>>>,
    child_thread_id: &ThreadId,
    run_id: Option<&RunId>,
    run_status: RunStatus,
    error_message: Option<String>,
) {
    let Ok(Some(task)) = service
        .storage()
        .get_delegated_task_by_child_thread(child_thread_id.clone())
        .await
    else {
        return;
    };

    // If explicitly cancelled/disposed already, never re-settle or wake parent.
    if task.delivery_state == DelegationDeliveryState::Disposed
        || task.status == DelegatedTaskStatus::Cancelled
    {
        return;
    }

    // If the child itself is still waiting on its own active sub-delegations, hold settlement
    // until grandchildren complete (it will re-trigger when the last grandchild settles).
    let active_grand = service
        .storage()
        .count_active_delegated_children(child_thread_id.clone())
        .await
        .unwrap_or(0);
    if active_grand > 0 && run_status == RunStatus::Completed {
        debug!(
            task_id = %task.id,
            active_grand,
            "child run completed while grandchildren are still active; deferring parent wakeup"
        );
        return;
    }

    let final_status = match run_status {
        RunStatus::Completed => DelegatedTaskStatus::Completed,
        RunStatus::Interrupted => DelegatedTaskStatus::Interrupted,
        _ => DelegatedTaskStatus::Failed,
    };
    let is_error = final_status != DelegatedTaskStatus::Completed;

    let summary = resolve_child_summary_for_report(
        service.storage(),
        child_thread_id,
        run_id,
        run_status,
        error_message.as_deref(),
    )
    .await;

    let transitioned = service
        .storage()
        .settle_delegated_task_atomic(
            task.id.clone(),
            final_status,
            None,
            Some(summary.clone()),
            error_message.clone(),
        )
        .await
        .unwrap_or(false);

    if transitioned {
        if let Ok(event) = service
            .storage()
            .append_event(NewThreadEvent::new(
                task.parent_thread_id.clone(),
                Some(task.parent_run_id.clone()),
                ThreadEventPayload::SubagentCompleted {
                    tool_id: task.tool_call_id.clone(),
                    is_error,
                    summary: Some(summary),
                    child_thread_id: Some(child_thread_id.clone()),
                },
            ))
            .await
        {
            service
                .scheduler()
                .broadcast_event(HostEvent::ThreadEvent { event });
        }
        service
            .scheduler()
            .emit_thread_changed(&task.parent_thread_id)
            .await;
    }
    service
        .scheduler()
        .emit_thread_changed(child_thread_id)
        .await;

    // Cohort barrier: if sibling subagents launched in the same parent turn (`parent_run_id`) are
    // still running, emit `SubagentCompleted` immediately (for real-time UI progress) but hold the
    // parent LLM wakeup until the entire parallel batch settles so the parent synthesizes all
    // sibling results in ONE clean turn instead of burning redundant intermediate turns.
    let active_siblings = service
        .storage()
        .count_active_siblings_in_run(task.parent_thread_id.clone(), task.parent_run_id.clone())
        .await
        .unwrap_or(0);
    if active_siblings > 0 {
        debug!(
            task_id = %task.id,
            parent_run_id = %task.parent_run_id.0,
            active_siblings,
            "sibling subagents in same batch still running; holding parent wakeup for unified cohort delivery"
        );
        return;
    }

    // Schedule cohort-batched wakeup on the parent thread.
    schedule_cohort_wakeup(service, scheduled_parents, task.parent_thread_id.clone());
}

/// Reconciles any delegated tasks whose child runs settled while the reactor lagged on the
/// broadcast bus, and triggers cohort wakeups for any parent with pending wake-eligible tasks.
async fn reconcile_after_bus_lag(
    service: Arc<DelegationService>,
    scheduled_parents: Arc<Mutex<HashSet<ThreadId>>>,
) {
    if let Ok(unsettled) = service
        .storage()
        .list_unsettled_tasks_with_terminal_runs()
        .await
    {
        for (task, run_status) in unsettled {
            settle_child_run(
                Arc::clone(&service),
                Arc::clone(&scheduled_parents),
                &task.child_thread_id,
                task.child_run_id.as_ref(),
                run_status,
                None,
            )
            .await;
        }
    }

    if let Ok(parents) = service
        .storage()
        .list_parents_with_pending_wake_tasks()
        .await
    {
        for parent_tid in parents {
            let active_children = service
                .storage()
                .count_active_delegated_children(parent_tid.clone())
                .await
                .unwrap_or(0);
            if active_children == 0 {
                schedule_cohort_wakeup(
                    Arc::clone(&service),
                    Arc::clone(&scheduled_parents),
                    parent_tid,
                );
            }
        }
    }
}

/// Immediately dispatches any already-settled pending wake tasks for `parent_thread_id` (used
/// when cancelling the last active sibling in a batch rescues already-finished siblings).
pub(crate) fn trigger_cohort_wakeup_if_pending(
    service: Arc<DelegationService>,
    parent_thread_id: ThreadId,
) {
    tokio::spawn(async move {
        tokio::time::sleep(COHORT_WAKE_DEBOUNCE).await;
        dispatch_cohort_wakeup(service, parent_thread_id).await;
    });
}

fn schedule_cohort_wakeup(
    service: Arc<DelegationService>,
    scheduled_parents: Arc<Mutex<HashSet<ThreadId>>>,
    parent_thread_id: ThreadId,
) {
    let inserted = {
        let mut guard = scheduled_parents.lock().unwrap_or_else(|p| p.into_inner());
        guard.insert(parent_thread_id.clone())
    };
    if !inserted {
        return;
    }

    tokio::spawn(async move {
        tokio::time::sleep(COHORT_WAKE_DEBOUNCE).await;
        {
            let mut guard = scheduled_parents.lock().unwrap_or_else(|p| p.into_inner());
            guard.remove(&parent_thread_id);
        }
        dispatch_cohort_wakeup(service, parent_thread_id).await;
    });
}

async fn dispatch_cohort_wakeup(service: Arc<DelegationService>, parent_thread_id: ThreadId) {
    for retry_attempt in 0..=MAX_WAKEUP_RETRIES {
        let should_retry =
            dispatch_cohort_wakeup_once(&service, &parent_thread_id, retry_attempt).await;
        if !should_retry || retry_attempt >= MAX_WAKEUP_RETRIES {
            return;
        }
        tokio::time::sleep(WAKEUP_RETRY_BACKOFF * u32::from(retry_attempt + 1)).await;
    }
}

async fn dispatch_cohort_wakeup_once(
    service: &Arc<DelegationService>,
    parent_thread_id: &ThreadId,
    retry_attempt: u8,
) -> bool {
    let claimed = match service
        .storage()
        .claim_pending_wake_tasks(parent_thread_id.clone())
        .await
    {
        Ok(list) => list,
        Err(err) => {
            warn!(
                parent_thread_id = %parent_thread_id.0,
                error = %err,
                "failed to claim pending delegated wake tasks"
            );
            return false;
        }
    };
    if claimed.is_empty() {
        return false;
    }

    let task_ids: Vec<String> = claimed.iter().map(|t| t.id.clone()).collect();
    let mut worktree_meta: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for task in &claimed {
        if let Some(ref wt_id) = task.worktree_id
            && let Ok(Some(wt)) = service.storage().get_worktree(wt_id.clone()).await
        {
            worktree_meta.insert(
                task.id.clone(),
                (wt.branch, Some(wt.cwd.unwrap_or(wt.path))),
            );
        }
    }
    let still_active_titles: Vec<String> = service
        .storage()
        .list_active_delegated_tasks_for_parent(parent_thread_id.clone())
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|t| t.title)
        .collect();
    let prompt =
        format_cohort_wakeup_prompt_with_worktrees(&claimed, &worktree_meta, &still_active_titles);

    let parent_thread = match service.storage().get_thread(parent_thread_id.clone()).await {
        Ok(Some(th)) => th,
        _ => {
            let _ignored = service
                .storage()
                .mark_delegated_tasks_delivery_state(
                    task_ids,
                    Some(DelegationDeliveryState::Claimed),
                    DelegationDeliveryState::Disposed,
                )
                .await;
            return false;
        }
    };

    let launch_config = service
        .resolve_parent_launch_config(
            &parent_thread.project_id.0,
            &parent_thread.default_agent_id,
            parent_thread.default_instance_id.as_deref(),
        )
        .await;

    if launch_config.is_none() {
        // Never wake a disabled or deleted account under the adapter's ambient identity.
        let _pending = service
            .storage()
            .mark_delegated_tasks_delivery_state(
                task_ids,
                Some(DelegationDeliveryState::Claimed),
                DelegationDeliveryState::Pending,
            )
            .await;
        return false;
    }
    let mut req = StartRunRequest::new(parent_thread_id.clone(), prompt);
    req.agent_id = Some(parent_thread.default_agent_id.clone());
    req.instance_id = parent_thread.default_instance_id.clone();
    req.model_id = parent_thread.last_model_id.clone();
    req.permission_mode = Some(parent_thread.permission_mode);
    req.plan_mode = Some(parent_thread.plan_mode);
    req.launch_config = launch_config;

    match service.scheduler().start_run(req).await {
        Ok(started) => {
            let _ignored = service
                .storage()
                .mark_delegated_tasks_delivery_state(
                    task_ids.clone(),
                    Some(DelegationDeliveryState::Claimed),
                    DelegationDeliveryState::Delivered,
                )
                .await;
            info!(
                parent_thread_id = %parent_thread_id.0,
                wake_run_id = %started.run_id.0,
                task_count = task_ids.len(),
                "dispatched cohort-batched parent wakeup for settled subagents"
            );
            false
        }
        Err(err) => {
            warn!(
                parent_thread_id = %parent_thread_id.0,
                retry_attempt,
                error = %err,
                "failed to enqueue parent wakeup run; rolling tasks back to pending"
            );
            let _ignored = service
                .storage()
                .mark_delegated_tasks_delivery_state(
                    task_ids,
                    Some(DelegationDeliveryState::Claimed),
                    DelegationDeliveryState::Pending,
                )
                .await;
            matches!(
                err,
                crate::agents::scheduler::SchedulerError::RunQueueFull { .. }
                    | crate::agents::scheduler::SchedulerError::ThreadBusy { .. }
            )
        }
    }
}

async fn handle_child_request_pending(
    service: Arc<DelegationService>,
    request: PendingRequestView,
) {
    let Ok(Some(task)) = service
        .storage()
        .get_delegated_task_by_child_thread(request.thread_id.clone())
        .await
    else {
        return;
    };
    if task.status.is_terminal() {
        return;
    }

    let _ignored = service
        .storage()
        .update_delegated_task(
            task.id.clone(),
            DelegatedTaskPatch {
                status: Some(DelegatedTaskStatus::Waiting),
                ..DelegatedTaskPatch::default()
            },
        )
        .await;

    // Human-only approval boundary: NEVER wake parent for tool Approvals!
    if request.kind != PendingRequestKind::Question {
        return;
    }

    let Ok(Some(parent_thread)) = service
        .storage()
        .get_thread(task.parent_thread_id.clone())
        .await
    else {
        return;
    };

    let questions_json = serde_json::to_string_pretty(&request.questions.unwrap_or_default())
        .unwrap_or_else(|_| "[]".to_owned());
    let prompt = format!(
        "[子代理提问通知] 委派任务「{}」(task_id: `{}`, Agent: `{}`) 提出了一个待确认的问题（request_id: `{}`）：\n\n```json\n{}\n```\n\n如果你可以根据已有上下文明确回答，请直接调用 `child_question_respond(task_id=\"{}\", request_id=\"{}\", answers=[...])` 回复子代理；否则请先向用户确认。",
        task.title,
        task.id,
        task.target_agent_id,
        request.id.0,
        questions_json,
        task.id,
        request.id.0
    );

    let launch_config = service
        .resolve_parent_launch_config(
            &parent_thread.project_id.0,
            &parent_thread.default_agent_id,
            parent_thread.default_instance_id.as_deref(),
        )
        .await;

    if launch_config.is_none() {
        return;
    }
    let mut req = StartRunRequest::new(task.parent_thread_id.clone(), prompt);
    req.agent_id = Some(parent_thread.default_agent_id.clone());
    req.instance_id = parent_thread.default_instance_id.clone();
    req.model_id = parent_thread.last_model_id.clone();
    req.permission_mode = Some(parent_thread.permission_mode);
    req.plan_mode = Some(parent_thread.plan_mode);
    req.launch_config = launch_config;

    if let Ok(started) = service.scheduler().start_run(req).await {
        service.record_pending_question_wake(request.id, task.parent_thread_id, started.run_id);
    }
}

/// Maximum UTF-8 bytes of a child's result summary inlined directly into the parent wakeup prompt
/// so the parent can synthesize immediately without an extra `task_status` round-trip.
const MAX_INLINE_WAKEUP_SUMMARY_BYTES: usize = 3_600;

fn inline_summary_block(
    task: &DelegatedTaskRecord,
    worktree_meta: Option<&(Option<String>, Option<String>)>,
) -> (String, bool) {
    let raw = task
        .result_summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            task.error_message
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("(子代理未返回文本摘要)");

    let (body, truncated) = if raw.len() <= MAX_INLINE_WAKEUP_SUMMARY_BYTES {
        (raw.to_owned(), false)
    } else {
        let mut end = MAX_INLINE_WAKEUP_SUMMARY_BYTES;
        while end > 0 && !raw.is_char_boundary(end) {
            end -= 1;
        }
        (format!("{}…\n[已截断]", &raw[..end]), true)
    };
    let status_label = delegated_task_status_to_str(task.status);
    let model_attr = task
        .target_model_id
        .as_deref()
        .map(|m| format!(" model=\"{m}\""))
        .unwrap_or_default();
    let wt_branch_attr = worktree_meta
        .and_then(|(b, _)| b.as_deref())
        .filter(|b| !b.trim().is_empty())
        .map(|b| format!(" worktree_branch=\"{b}\""))
        .unwrap_or_default();
    let wt_path_attr = worktree_meta
        .and_then(|(_, p)| p.as_deref())
        .filter(|p| !p.trim().is_empty())
        .map(|p| format!(" worktree_path=\"{p}\""))
        .unwrap_or_default();
    let trunc_attr = if truncated { " truncated=\"true\"" } else { "" };
    (
        format!(
            "<subagent_result task_id=\"{}\" title=\"{}\" agent=\"{}\"{}{}{} status=\"{}\"{}>\n{}\n</subagent_result>",
            task.id,
            task.title,
            task.target_agent_id,
            model_attr,
            wt_branch_attr,
            wt_path_attr,
            status_label,
            trunc_attr,
            body
        ),
        truncated,
    )
}

/// Formats one concise parent wakeup prompt covering all settled delegated tasks in the cohort,
/// inlining concise child results directly so the parent can synthesize in a single turn without
/// an extra `task_status` round-trip.
#[must_use]
pub fn format_cohort_wakeup_prompt(tasks: &[DelegatedTaskRecord]) -> String {
    format_cohort_wakeup_prompt_with_worktrees(tasks, &HashMap::new(), &[])
}

/// Formats one concise parent wakeup prompt including resolved `(worktree_branch, worktree_path)`
/// metadata for isolated Worktree subagents and any still-running sibling titles.
#[must_use]
pub fn format_cohort_wakeup_prompt_with_worktrees(
    tasks: &[DelegatedTaskRecord],
    worktree_meta: &HashMap<String, (Option<String>, Option<String>)>,
    still_active_titles: &[String],
) -> String {
    let active_note = if still_active_titles.is_empty() {
        None
    } else {
        Some(format!(
            "注意：当前另有 {} 个子代理仍在后台运行（{}）；请先简洁同步已完成部分，勿重复读取文件替代仍在运行的子代理，待它们完成后系统会自动再次唤醒你。",
            still_active_titles.len(),
            still_active_titles.join("、")
        ))
    };

    if tasks.len() == 1 {
        let t = &tasks[0];
        let status_label = delegated_task_status_to_str(t.status);
        let (block, truncated) = inline_summary_block(t, worktree_meta.get(&t.id));
        let follow_up = if let Some(note) = active_note {
            note
        } else if truncated {
            format!(
                "以上摘要已截断；如需完整正文请调用 `task_status(task_id=\"{}\")` 后再向用户汇总。",
                t.id
            )
        } else {
            "完整结果已内联如上，无需再调用 `task_status`，请直接整理并向用户回复最终结论。"
                .to_owned()
        };
        return format!(
            "[子代理完成通知] 委派任务「{}」(task_id: `{}`, Agent: `{}`, 状态: `{}`) 已结束。\n\n{}\n\n{}",
            t.title, t.id, t.target_agent_id, status_label, block, follow_up
        );
    }

    let mut lines = Vec::with_capacity(tasks.len() * 2 + 4);
    lines.push(format!(
        "[子代理完成通知] 以下 {} 个委派任务已结束：",
        tasks.len()
    ));
    let mut any_truncated = false;
    for t in tasks {
        let (block, truncated) = inline_summary_block(t, worktree_meta.get(&t.id));
        any_truncated |= truncated;
        lines.push(format!(
            "- 「{}」 (task_id: `{}`, Agent: `{}`, 状态: `{}`)",
            t.title,
            t.id,
            t.target_agent_id,
            delegated_task_status_to_str(t.status)
        ));
        lines.push(block);
    }
    if let Some(note) = active_note {
        lines.push(note);
    } else if any_truncated {
        lines.push(
            "部分结果已截断；对标注 `truncated=\"true\"` 的任务可调用 `task_status(task_id=...)` 读取全文，其余请直接向用户汇总。"
                .to_owned(),
        );
    } else {
        lines.push(
            "所有子代理完整结果均已内联如上，无需重复调用 `task_status`，请直接综合整理并回复用户。"
                .to_owned(),
        );
    }
    lines.join("\n\n")
}

/// Extracts the child's final assistant message or synthesizes a deterministic failure / silent
/// fallback summary so the parent never receives an empty or hanging result.
pub async fn resolve_child_summary_for_report(
    storage: &StorageHandle,
    child_thread_id: &ThreadId,
    run_id: Option<&RunId>,
    status: RunStatus,
    error_message: Option<&str>,
) -> String {
    let assistant_text = storage
        .latest_assistant_message_for_run(child_thread_id.clone(), run_id.cloned())
        .await
        .ok()
        .flatten();
    synthesize_child_summary(status, assistant_text.as_deref(), error_message)
}

/// Pure deterministic summary synthesis function (unit-tested for silent/failed/interrupted runs).
#[must_use]
pub fn synthesize_child_summary(
    status: RunStatus,
    assistant_text: Option<&str>,
    error_message: Option<&str>,
) -> String {
    let clean_text = assistant_text.map(str::trim).filter(|s| !s.is_empty());
    let clean_err = error_message.map(str::trim).filter(|s| !s.is_empty());

    let raw = match status {
        RunStatus::Completed => match clean_text {
            Some(text) => text.to_owned(),
            None => "子代理已完成运行，但未输出最终文本摘要（请查看子会话完整记录）。".to_owned(),
        },
        RunStatus::Interrupted => match (clean_err, clean_text) {
            (Some(err), _) => format!("子代理运行已中断：{err}"),
            (None, Some(text)) => format!("子代理运行已中断。已输出部分内容：\n{text}"),
            (None, None) => "子代理运行已中断，未产生最终结果。".to_owned(),
        },
        _ => match (clean_err, clean_text) {
            (Some(err), Some(text)) => format!("子代理执行失败：{err}\n\n最后输出：\n{text}"),
            (Some(err), None) => format!("子代理执行失败：{err}"),
            (None, Some(text)) => format!("子代理异常结束。最后输出：\n{text}"),
            (None, None) => "子代理执行失败，未返回错误信息。".to_owned(),
        },
    };

    truncate_summary(&raw, MAX_SUMMARY_CHARS)
}

fn truncate_summary(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("\n…（摘要已截断，请打开子会话查看完整输出）");
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthesizes_clear_summary_on_silent_and_error_completions() {
        assert_eq!(
            synthesize_child_summary(RunStatus::Completed, Some("  All checks pass. "), None),
            "All checks pass."
        );
        assert!(
            synthesize_child_summary(RunStatus::Completed, None, None)
                .contains("未输出最终文本摘要")
        );
        assert!(
            synthesize_child_summary(RunStatus::Failed, None, Some("CLI exited 1"))
                .contains("CLI exited 1")
        );
        assert!(synthesize_child_summary(RunStatus::Interrupted, None, None).contains("已中断"));
    }
}
