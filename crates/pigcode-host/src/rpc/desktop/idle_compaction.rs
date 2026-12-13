//! Claude idle compaction is opt-in, host-local and cancellable. No persistent
//! jobs are created. A new turn, lost events or shutdown discards its timer.
use super::{DesktopRpcInner, management::resolve_for_project};
use crate::agents::CompactThreadRequest;
use crate::storage::{AgentSessionStatus, HandoffDelivery};
use chrono::Utc;
use pigcode_protocol::domain::{CLAUDE_IDLE_MIN_TOKENS, ThreadContextUsage};
use pigcode_protocol::{HostEvent, RunId, RunStatus, ThreadEventPayload, ThreadId, ThreadStatus};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::sync::oneshot;

const LEAD_MS: i64 = 120_000;

#[derive(Default)]
pub(super) struct IdleWindows {
    active: HashMap<ThreadId, Observed>,
    waiting: HashMap<ThreadId, oneshot::Sender<()>>,
}
struct Observed {
    run: RunId,
    instance: String,
    expires: Option<i64>,
}

fn valid_expiry(usage: &ThreadContextUsage, now: i64) -> Option<i64> {
    let expiry = usage.prompt_cache_expires_at_ms?;
    if usage.context_used_tokens < CLAUDE_IDLE_MIN_TOKENS
        || expiry <= now
        || expiry > now.saturating_add(3_600_000)
    {
        return None;
    }
    Some(expiry)
}

impl IdleWindows {
    fn cancel(&mut self, thread: &ThreadId) {
        self.active.remove(thread);
        self.waiting.remove(thread);
    }
    pub fn observe(&mut self, host: &Arc<DesktopRpcInner>, event: &HostEvent) {
        match event {
            HostEvent::ThreadRewound { thread_id, .. } => self.cancel(thread_id),
            HostEvent::ThreadContextUsageUpdated { thread_id, usage } => {
                if let Some(active) = self.active.get_mut(thread_id) {
                    active.expires = valid_expiry(usage, Utc::now().timestamp_millis());
                }
            }
            HostEvent::ThreadEvent { event } => {
                let thread = &event.thread_id;
                match &event.payload {
                    ThreadEventPayload::MessageUser { .. }
                    | ThreadEventPayload::RunQueued { .. }
                    | ThreadEventPayload::RunInterrupted { .. }
                    | ThreadEventPayload::RunFailed { .. } => self.cancel(thread),
                    ThreadEventPayload::RunStarted {
                        agent_id,
                        instance_id,
                        ..
                    } => {
                        self.cancel(thread);
                        if agent_id.as_deref() == Some("claude")
                            && let Some(run) = &event.run_id
                            && !run.0.starts_with("run_compact_")
                        {
                            self.active.insert(
                                thread.clone(),
                                Observed {
                                    run: run.clone(),
                                    instance: instance_id
                                        .clone()
                                        .unwrap_or_else(|| "claude".into()),
                                    expires: None,
                                },
                            );
                        }
                    }
                    ThreadEventPayload::RunCompleted { .. } => {
                        let Some(turn) = self.active.remove(thread) else {
                            return;
                        };
                        if event.run_id.as_ref() != Some(&turn.run) || turn.expires.is_none() {
                            return;
                        }
                        self.waiting.retain(|_, tx| !tx.is_closed());
                        let (abort, rx) = oneshot::channel();
                        self.waiting.insert(thread.clone(), abort);
                        drop(tokio::spawn(schedule(
                            Arc::downgrade(host),
                            thread.clone(),
                            turn,
                            rx,
                        )));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

async fn schedule(
    host: Weak<DesktopRpcInner>,
    thread: ThreadId,
    turn: Observed,
    mut cancelled: oneshot::Receiver<()>,
) {
    let Some(expires) = turn.expires else { return };
    let account = {
        let Some(owner) = host.upgrade() else { return };
        let Ok(target) = resolve_for_project(&owner, &turn.instance, None) else {
            return;
        };
        if target.agent_id != "claude"
            || target.launch_config.extra["idleCompaction"] != "beforeCacheExpires"
        {
            return;
        }
        let Some(fingerprint) = target.launch_config.account_fingerprint else {
            return;
        };
        fingerprint
    };
    // Only a fingerprint is retained while idle. Never keep the resolved
    // environment, credentials, dispatcher or worker alive for the wait.
    let wait_ms = (expires - LEAD_MS)
        .saturating_sub(Utc::now().timestamp_millis())
        .max(0);
    tokio::select! {
        biased;
        _=&mut cancelled=>return,
        ()=tokio::time::sleep(Duration::from_millis(wait_ms as u64))=>{}
    }
    let Some(host) = host.upgrade() else { return };
    let scheduler = &host.deps.scheduler;
    let db = &host.deps.storage;
    let Some(report) = scheduler.wait_for_run(&turn.run).await else {
        return;
    };
    if report.status != RunStatus::Completed || report.thread_id != thread {
        return;
    }
    let Ok(Some(current)) = db.get_thread(thread.clone()).await else {
        return;
    };
    // Do not run on system-owned Bot or delegated threads: those carry
    // additional approval and ownership semantics.
    if current.is_archived()
        || current.pending_kind.is_some()
        || current.delegated_parent_thread_id.is_some()
        || current.status != ThreadStatus::Completed
        || current.last_run_id.as_ref() != Some(&turn.run)
        || current.last_agent_id.as_deref() != Some("claude")
        || current.last_instance_id.as_deref() != Some(&turn.instance)
        || current.default_agent_id != "claude"
        || current.default_instance_id.as_deref().unwrap_or("claude") != turn.instance
        || !matches!(db.get_thread_bot_kind(&thread).await, Ok(Some((None, _))))
        || !db
            .list_thread_handoffs(thread.clone(), Some(HandoffDelivery::Pending))
            .await
            .is_ok_and(|v| v.is_empty())
    {
        return;
    }
    let Ok(Some(run)) = db.get_run(turn.run).await else {
        return;
    };
    let Ok(Some(session)) = db
        .find_resumable_agent_session(thread.clone(), "claude".into(), Some(turn.instance.clone()))
        .await
    else {
        return;
    };
    if session.id != run.agent_session_id
        || session.status != AgentSessionStatus::Active
        || session
            .native_session_id
            .as_deref()
            .is_none_or(str::is_empty)
    {
        return;
    }
    let Ok(agent) = resolve_for_project(&host, &turn.instance, Some(&current.project_id.0)) else {
        return;
    };
    if !agent.enabled
        || agent.agent_id != "claude"
        || agent.launch_config.extra["idleCompaction"] != "beforeCacheExpires"
        || agent.launch_config.account_fingerprint.as_ref() != Some(&account)
    {
        return;
    }
    let metrics = scheduler.metrics();
    let now = Utc::now().timestamp_millis();
    if now >= expires
        || now < expires - LEAD_MS
        || cancelled.try_recv() != Err(oneshot::error::TryRecvError::Empty)
        || *host.shutdown_tx.borrow()
        || metrics.running_runs >= metrics.max_concurrent_runs
        || metrics.queued_runs > 0
        || scheduler.busy_run_for_thread(&thread).is_some()
    {
        return;
    }
    let mut request = CompactThreadRequest::new(thread);
    request.agent_id = Some(agent.agent_id);
    request.instance_id = Some(agent.instance_id);
    request.model_id = current.last_model_id;
    request.launch_config = Some(agent.launch_config);
    if let Err(e) = scheduler.compact_thread(request).await {
        tracing::debug!(error=%e,"skipped idle Claude compaction");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_idle_job_without_a_large_live_unexpired_cache_write() {
        let now = 8000000;
        let mut usage = ThreadContextUsage {
            context_used_tokens: 300000,
            ..Default::default()
        };
        assert_eq!(valid_expiry(&usage, now), None);
        for expires in [now, now - 1000, now + 3_600_001] {
            usage.prompt_cache_expires_at_ms = Some(expires);
            assert_eq!(valid_expiry(&usage, now), None);
        }
        usage.prompt_cache_expires_at_ms = Some(now + 300000);
        usage.context_used_tokens = 199999;
        assert_eq!(valid_expiry(&usage, now), None);
        usage.context_used_tokens = 200000;
        assert_eq!(valid_expiry(&usage, now), Some(now + 300000));
    }
}
