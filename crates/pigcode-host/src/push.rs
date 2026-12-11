//! Privacy-preserving offline APNs push dispatcher subscribing to Host events and forwarding
//! `relay.push` requests exclusively for offline paired Mobile devices.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use chrono::Utc;
use pigcode_protocol::bots::BotRoutineRunStatus;
use pigcode_protocol::domain::{
    HostEvent, PendingRequestKind, RequestId, RunId, ThreadEventPayload, ThreadId,
};
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::{AbortHandle, JoinHandle, JoinSet};
use tracing::{debug, warn};
use uuid::Uuid;

use crate::bots::routine_scheduler::is_no_update_assistant_text;
use crate::storage::{PendingRequestStatus, StorageHandle, ThreadItemKind};
use crate::transport::{
    ApnsPushEvent, ApnsPushNotification, ApnsPushRequest, ApnsPushTarget, StoredApnsRegistration,
    TransportService,
};

mod bot_reminders;

/// Maximum Unicode scalar characters permitted in an APNs push title.
pub const MAX_APNS_TITLE_CHARS: usize = 128;

/// Maximum Unicode scalar characters permitted in an APNs push body.
pub const MAX_APNS_BODY_CHARS: usize = 256;

/// Default Desktop foreground activity window during which duplicate Mobile APNs pushes are
/// suppressed (`30s`).
pub const DEFAULT_DESKTOP_ACTIVE_WINDOW: Duration = Duration::from_secs(30);

/// Default timeout before an unhandled approval/question cascades to Mobile APNs push even when
/// Desktop was recently active (`30s`).
pub const DEFAULT_APPROVAL_CASCADE_DELAY: Duration = Duration::from_secs(30);

/// Lightweight per-source tracker recording recent Desktop UI activity so offline Mobile APNs
/// pushes are suppressed while any Desktop client (local embedded or remote Desktop peer) is
/// actively looking at the Host, while actionable approvals/questions cascade to Mobile if still
/// unhandled after timeout.
#[derive(Debug, Clone)]
pub struct DesktopActivityTracker {
    /// Per-source last active timestamp in UTC epoch milliseconds (`None` = local embedded
    /// Desktop, `Some(connection_id)` = remote Desktop peer).
    sources: Arc<StdMutex<HashMap<Option<Uuid>, i64>>>,
    active_window_ms: i64,
}

impl Default for DesktopActivityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopActivityTracker {
    /// Creates a tracker using [`DEFAULT_DESKTOP_ACTIVE_WINDOW`] (`30s`), initially inactive.
    #[must_use]
    pub fn new() -> Self {
        Self::with_active_window(DEFAULT_DESKTOP_ACTIVE_WINDOW)
    }

    /// Creates a tracker with a custom Desktop suppression window.
    #[must_use]
    pub fn with_active_window(window: Duration) -> Self {
        let window_ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
        Self {
            sources: Arc::new(StdMutex::new(HashMap::new())),
            active_window_ms: window_ms.max(0),
        }
    }

    /// Records local Desktop user/window activity at the current UTC timestamp.
    pub fn record_activity(&self) {
        self.record_activity_at_ms(Utc::now().timestamp_millis());
    }

    /// Records local Desktop activity at an explicit epoch-millisecond timestamp (useful in tests).
    pub fn record_activity_at_ms(&self, now_ms: i64) {
        self.record_source_activity_at_ms(None, now_ms);
    }

    /// Records Desktop activity for a specific source (`None` = local Desktop, `Some(conn_id)` =
    /// remote Desktop peer) at `now_ms` UTC epoch milliseconds.
    pub fn record_source_activity_at_ms(&self, source_id: Option<Uuid>, now_ms: i64) {
        let mut guard = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if now_ms <= 0 {
            let _ = guard.remove(&source_id);
        } else {
            guard.insert(source_id, now_ms);
        }
    }

    /// Clears recorded activity for the local Desktop source (`None`).
    pub fn clear_activity(&self) {
        self.clear_source_activity(None);
    }

    /// Clears recorded activity for a specific Desktop source (`None` = local Desktop,
    /// `Some(conn_id)` = remote Desktop peer) without disturbing other active Desktop clients.
    pub fn clear_source_activity(&self, source_id: Option<Uuid>) {
        let mut guard = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = guard.remove(&source_id);
    }

    /// Returns the most recent activity timestamp (ms) across all tracked Desktop sources.
    fn latest_active_ms(&self) -> i64 {
        let guard = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .values()
            .copied()
            .filter(|&ts| ts > 0)
            .max()
            .unwrap_or(0)
    }

    /// Returns `true` when any Desktop source reported activity within [`Self::active_window`].
    #[must_use]
    pub fn is_desktop_active(&self) -> bool {
        self.is_desktop_active_at_ms(Utc::now().timestamp_millis())
    }

    /// Deterministic variant of [`Self::is_desktop_active`] evaluated at `now_ms`.
    #[must_use]
    pub fn is_desktop_active_at_ms(&self, now_ms: i64) -> bool {
        let last = self.latest_active_ms();
        if last <= 0 || self.active_window_ms <= 0 {
            return false;
        }
        let elapsed = now_ms.saturating_sub(last);
        elapsed >= 0 && elapsed <= self.active_window_ms
    }

    /// Returns `true` when any Desktop source reported activity within an explicit `window`
    /// duration (allowing per-Bot `notify_policy.desktop_suppress_secs` overrides).
    #[must_use]
    pub fn is_desktop_active_within(&self, window: Duration) -> bool {
        self.is_desktop_active_within_at_ms(window, Utc::now().timestamp_millis())
    }

    /// Deterministic variant of [`Self::is_desktop_active_within`] evaluated at `now_ms`.
    #[must_use]
    pub fn is_desktop_active_within_at_ms(&self, window: Duration, now_ms: i64) -> bool {
        let window_ms = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
        let last = self.latest_active_ms();
        if last <= 0 || window_ms <= 0 {
            return false;
        }
        let elapsed = now_ms.saturating_sub(last);
        elapsed >= 0 && elapsed <= window_ms
    }

    /// Returns the remaining suppression duration if Desktop is currently considered active.
    #[must_use]
    pub fn remaining_suppression(&self) -> Option<Duration> {
        self.remaining_suppression_at_ms(Utc::now().timestamp_millis())
    }

    /// Deterministic variant of [`Self::remaining_suppression`] evaluated at `now_ms`.
    #[must_use]
    pub fn remaining_suppression_at_ms(&self, now_ms: i64) -> Option<Duration> {
        let last = self.latest_active_ms();
        if last <= 0 || self.active_window_ms <= 0 {
            return None;
        }
        let elapsed = now_ms.saturating_sub(last);
        if elapsed < 0 || elapsed > self.active_window_ms {
            return None;
        }
        let rem_ms = u64::try_from(self.active_window_ms - elapsed).unwrap_or(0);
        Some(Duration::from_millis(rem_ms))
    }

    /// Configured Desktop activity suppression window.
    #[must_use]
    pub fn active_window(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.active_window_ms.max(0)).unwrap_or(0))
    }
}

/// Optional predicate checking whether a Bot run was explicitly marked quiet via `bot_quiet_finish`.
pub type QuietRunChecker = Arc<dyn Fn(&RunId) -> bool + Send + Sync>;

/// Optional tuning knobs for [`spawn_offline_apns_dispatcher_with_options`].
#[derive(Clone)]
pub struct OfflinePushOptions {
    pub desktop_activity: Option<DesktopActivityTracker>,
    /// Delay before an unhandled `ApprovalRequired`/`QuestionRequired` cascades to Mobile APNs
    /// while Desktop was recently active.
    pub approval_cascade_delay: Duration,
    /// Optional override for Bot `NeedsYou` Mobile cascade delay (defaults to each Bot's
    /// `notify_policy.mobile_cascade_secs`, typically `60s`; used by tests for fast execution).
    pub bot_cascade_delay_override: Option<Duration>,
    /// Optional non-destructive predicate returning `true` when `run_id` was marked quiet via
    /// `bot_quiet_finish` (evaluated synchronously for all Bot threads including `BotHome`).
    pub quiet_run_checker: Option<QuietRunChecker>,
}

impl fmt::Debug for OfflinePushOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OfflinePushOptions")
            .field("desktop_activity", &self.desktop_activity)
            .field("approval_cascade_delay", &self.approval_cascade_delay)
            .field(
                "bot_cascade_delay_override",
                &self.bot_cascade_delay_override,
            )
            .field("quiet_run_checker", &self.quiet_run_checker.is_some())
            .finish()
    }
}

impl Default for OfflinePushOptions {
    fn default() -> Self {
        Self {
            desktop_activity: None,
            approval_cascade_delay: DEFAULT_APPROVAL_CASCADE_DELAY,
            bot_cascade_delay_override: None,
            quiet_run_checker: None,
        }
    }
}

/// Builds lock-screen copy from the event and keeps routing IDs separate from it.
#[must_use]
pub fn build_offline_push_notification(
    event: ApnsPushEvent,
    host_id: String,
    thread_id: String,
    run_id: Option<String>,
    request_id: Option<String>,
) -> ApnsPushNotification {
    let (title, body) = match event {
        ApnsPushEvent::ApprovalRequired => ("需要审批", "打开 Pigcode 查看审批详情"),
        ApnsPushEvent::QuestionRequired => ("需要回答", "打开 Pigcode 查看并回复"),
        ApnsPushEvent::RunCompleted => ("运行已完成", "打开 Pigcode 查看运行结果"),
        ApnsPushEvent::RunFailed => ("运行执行失败", "打开 Pigcode 查看运行详情"),
    };
    ApnsPushNotification {
        event,
        title: title.to_owned(),
        body: body.to_owned(),
        host_id,
        thread_id,
        run_id,
        request_id,
    }
}

fn registration_wants_event(reg: &StoredApnsRegistration, event: ApnsPushEvent) -> bool {
    match event {
        ApnsPushEvent::ApprovalRequired | ApnsPushEvent::QuestionRequired => reg.notify_approvals,
        ApnsPushEvent::RunCompleted => reg.notify_run_completed,
        ApnsPushEvent::RunFailed => reg.notify_run_failed,
    }
}

async fn sleep_cancellable(delay: Duration, shutdown_rx: &mut watch::Receiver<bool>) -> bool {
    if *shutdown_rx.borrow() {
        return false;
    }
    if delay.is_zero() {
        return true;
    }
    let sleep = tokio::time::sleep(delay);
    tokio::pin!(sleep);
    tokio::select! {
        biased;
        changed = shutdown_rx.changed() => {
            !(changed.is_err() || *shutdown_rx.borrow())
        }
        () = &mut sleep => !*shutdown_rx.borrow(),
    }
}

async fn is_quiet_run_output(
    storage: &StorageHandle,
    thread_id: &ThreadId,
    run_id: Option<&RunId>,
) -> bool {
    let Some(rid) = run_id else {
        return false;
    };
    let Ok(items) = storage.list_thread_items(thread_id.clone()).await else {
        return false;
    };
    items
        .into_iter()
        .rfind(|item| {
            item.run_id.as_ref() == Some(rid) && item.kind == ThreadItemKind::AssistantMessage
        })
        .is_some_and(|item| is_no_update_assistant_text(&item.text))
}

fn offline_push_targets(
    transport: &TransportService,
    push_event: ApnsPushEvent,
    supported_envs: &[pigcode_protocol::relay::RelayApnsEnvironment],
) -> Vec<(pigcode_protocol::DeviceId, StoredApnsRegistration)> {
    transport
        .device_store()
        .offline_apns_targets()
        .into_iter()
        .filter(|(_, reg)| {
            registration_wants_event(reg, push_event)
                && (supported_envs.is_empty() || supported_envs.contains(&reg.environment))
        })
        .collect()
}

async fn dispatch_push_for_event(
    transport: &TransportService,
    push_event: ApnsPushEvent,
    thread_id: ThreadId,
    run_id: Option<String>,
    request_id: Option<String>,
) {
    let (apns_enabled, supported_envs) = transport.negotiated_apns_info();
    if !apns_enabled {
        return;
    }
    let targets = offline_push_targets(transport, push_event, &supported_envs);
    if targets.is_empty() {
        return;
    }
    let notification = build_offline_push_notification(
        push_event,
        transport.host_id().0,
        thread_id.0,
        run_id,
        request_id,
    );

    for (_, reg) in targets {
        let req = ApnsPushRequest {
            request_id: Uuid::new_v4().to_string(),
            target: ApnsPushTarget {
                device_token: reg.device_token,
                environment: reg.environment,
                bundle_id: reg.bundle_id,
            },
            notification: notification.clone(),
        };
        if let Err(err) = transport.send_apns_push(req).await {
            warn!(error = %err, event = ?push_event, "failed dispatching offline APNs push");
        }
    }
}

/// Spawns a background task listening to `HostEvent`s and dispatching `relay.push` notifications
/// for currently offline paired Mobile devices with matching APNs preferences.
#[must_use]
pub fn spawn_offline_apns_dispatcher(
    transport: Arc<TransportService>,
    storage: StorageHandle,
    events_rx: broadcast::Receiver<HostEvent>,
    shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    spawn_offline_apns_dispatcher_with_options(
        transport,
        storage,
        events_rx,
        shutdown_rx,
        OfflinePushOptions::default(),
    )
}

/// Spawns the offline APNs dispatcher with optional [`DesktopActivityTracker`] suppression and
/// timeout cascade for unhandled approvals/questions (100% wire-compatible with existing
/// `services/relay` [`ApnsPushEvent`] variants).
#[must_use]
pub fn spawn_offline_apns_dispatcher_with_options(
    transport: Arc<TransportService>,
    storage: StorageHandle,
    mut events_rx: broadcast::Receiver<HostEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
    options: OfflinePushOptions,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut child_tasks: JoinSet<()> = JoinSet::new();
        let mut request_timers: HashMap<String, AbortHandle> = HashMap::new();
        let reminders_changed = Arc::new(Notify::new());
        let _reminder_task = child_tasks.spawn(bot_reminders::run(
            Arc::clone(&transport),
            storage.clone(),
            shutdown_rx.clone(),
            Arc::clone(&reminders_changed),
            options.clone(),
        ));

        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            let event = tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                Some(_) = child_tasks.join_next(), if !child_tasks.is_empty() => {
                    request_timers.retain(|_, handle| !handle.is_finished());
                    continue;
                }
                recv = events_rx.recv() => {
                    match recv {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            debug!(skipped, "offline APNs dispatcher lagged behind host events");
                            reminders_changed.notify_one();
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            };

            if let HostEvent::RequestResolved { request_id, .. } = event {
                if let Some(handle) = request_timers.remove(&request_id.0) {
                    handle.abort();
                }
                continue;
            }

            if matches!(event, HostEvent::BotItemChanged { .. }) {
                reminders_changed.notify_one();
                continue;
            }

            let dispatch_spec = match event {
                HostEvent::RequestPending { request } => {
                    let kind = match request.kind {
                        PendingRequestKind::Approval => ApnsPushEvent::ApprovalRequired,
                        PendingRequestKind::Question => ApnsPushEvent::QuestionRequired,
                    };
                    Some((
                        kind,
                        request.thread_id,
                        Some(request.run_id),
                        Some(request.id.0),
                    ))
                }
                HostEvent::ThreadEvent { event } => match event.payload {
                    ThreadEventPayload::RunCompleted { .. } => Some((
                        ApnsPushEvent::RunCompleted,
                        event.thread_id,
                        event.run_id,
                        None,
                    )),
                    ThreadEventPayload::RunFailed { .. } => Some((
                        ApnsPushEvent::RunFailed,
                        event.thread_id,
                        event.run_id,
                        None,
                    )),
                    _ => None,
                },
                HostEvent::BotRoutineRunChanged { bot_id, run }
                    if run.status == BotRoutineRunStatus::Failed && run.run_id.is_none() =>
                {
                    // Fatigue Rule: emit the 1st-failure push even when a routine fails during
                    // precheck/startup before spawning an Agent run (suppressing failures 2..9).
                    let is_first_failure = storage
                        .get_bot_routine(&run.routine_id)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|routine| routine.consecutive_failures == 1);
                    if is_first_failure
                        && let Ok(Some(bot)) = storage.get_bot(&bot_id).await
                        && let Some(home_tid) = bot.home_thread_id
                    {
                        Some((ApnsPushEvent::RunFailed, home_tid, None, None))
                    } else {
                        None
                    }
                }
                _ => None,
            };

            let Some((push_event, thread_id, run_id, request_id)) = dispatch_spec else {
                continue;
            };

            // Desktop-only `bot-channel` threads (multi-Bot groups & IM connectors) and threads
            // deleted concurrently while an event was in flight must never emit offline APNs
            // notifications to Mobile devices.
            if !storage
                .is_mobile_visible_thread(&thread_id)
                .await
                .unwrap_or(false)
            {
                debug!(
                    thread_id = %thread_id.0,
                    "suppressed offline APNs push for desktop-only or deleted thread"
                );
                continue;
            }

            // Enforce per-Bot notification policy & Quiet Run suppression on ALL Bot threads
            // (including `BotHome`, `BotTask`, and `BotRoutine`).
            let mut bot_suppress_window: Option<Duration> = None;
            let mut bot_cascade_window: Option<Duration> = None;
            if let Ok(Some(bot)) = storage.get_bot_by_thread(&thread_id).await {
                if bot.archived_at.is_some() {
                    continue;
                }
                match push_event {
                    ApnsPushEvent::RunCompleted => {
                        if !bot.notify_policy.task_complete {
                            debug!(
                                bot_id = %bot.id.0,
                                thread_id = %thread_id.0,
                                "suppressed Bot RunCompleted push per bot.notify_policy.task_complete=false"
                            );
                            continue;
                        }
                        let marked_quiet = run_id.as_ref().is_some_and(|rid| {
                            options
                                .quiet_run_checker
                                .as_ref()
                                .is_some_and(|checker| checker(rid))
                        });
                        if marked_quiet {
                            debug!(
                                bot_id = %bot.id.0,
                                thread_id = %thread_id.0,
                                "suppressed RunCompleted push for bot_quiet_finish run"
                            );
                            continue;
                        }
                        let is_silent_task = storage
                            .get_bot_task(&thread_id)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|task| task.silent_unread);
                        if is_silent_task
                            || is_quiet_run_output(&storage, &thread_id, run_id.as_ref()).await
                        {
                            debug!(
                                bot_id = %bot.id.0,
                                thread_id = %thread_id.0,
                                "suppressed RunCompleted push for quiet Bot thread"
                            );
                            continue;
                        }
                    }
                    ApnsPushEvent::RunFailed => {
                        if !bot.notify_policy.failures {
                            debug!(
                                bot_id = %bot.id.0,
                                thread_id = %thread_id.0,
                                "suppressed Bot RunFailed push per bot.notify_policy.failures=false"
                            );
                            continue;
                        }
                        // Fatigue Rule: for Routine runs, notify only on the 1st consecutive
                        // failure; suppress failures 2..9 (the threshold failure emits a dedicated
                        // NeedsYou auto-pause card via `bot_reminders`).
                        if let Some(ref rid) = run_id
                            && let Ok(Some((rr_status, consecutive_failures))) =
                                storage.get_routine_failure_state_for_run(rid).await
                        {
                            let effective_failures = if rr_status == BotRoutineRunStatus::Running {
                                consecutive_failures.saturating_add(1)
                            } else {
                                consecutive_failures
                            };
                            if effective_failures > 1 {
                                debug!(
                                    bot_id = %bot.id.0,
                                    thread_id = %thread_id.0,
                                    effective_failures,
                                    "suppressed repeated Routine RunFailed push per Fatigue Rule"
                                );
                                continue;
                            }
                        }
                    }
                    ApnsPushEvent::ApprovalRequired | ApnsPushEvent::QuestionRequired => {
                        if !bot.notify_policy.needs_you {
                            debug!(
                                bot_id = %bot.id.0,
                                thread_id = %thread_id.0,
                                "suppressed Bot interactive approval push per bot.notify_policy.needs_you=false"
                            );
                            continue;
                        }
                    }
                }
                bot_suppress_window =
                    Some(Duration::from_secs(bot.notify_policy.desktop_suppress_secs));
                if options.approval_cascade_delay == DEFAULT_APPROVAL_CASCADE_DELAY {
                    bot_cascade_window =
                        Some(Duration::from_secs(bot.notify_policy.mobile_cascade_secs));
                }
            }

            let run_id_str = run_id.map(|r| r.0);

            let desktop_active =
                options.desktop_activity.as_ref().is_some_and(
                    |tracker| match bot_suppress_window {
                        Some(window) => tracker.is_desktop_active_within(window),
                        None => tracker.is_desktop_active(),
                    },
                );

            if desktop_active {
                match push_event {
                    // User is actively interacting with Desktop: suppress duplicate completion/failure push.
                    ApnsPushEvent::RunCompleted | ApnsPushEvent::RunFailed => {
                        debug!(
                            event = ?push_event,
                            thread_id = %thread_id.0,
                            "suppressed duplicate offline APNs push while Desktop is active"
                        );
                        continue;
                    }
                    // Actionable approval/question: cascade to Mobile if still unhandled after timeout.
                    ApnsPushEvent::ApprovalRequired | ApnsPushEvent::QuestionRequired => {
                        if let Some(ref req_id_str) = request_id
                            && let Some(prev) = request_timers.remove(req_id_str)
                        {
                            prev.abort();
                        }
                        let cascade_delay =
                            bot_cascade_window.unwrap_or(options.approval_cascade_delay);
                        let cascade_transport = Arc::clone(&transport);
                        let cascade_storage = storage.clone();
                        let mut cascade_shutdown = shutdown_rx.clone();
                        let timer_key = request_id.clone();
                        let handle = child_tasks.spawn(async move {
                            if !sleep_cancellable(cascade_delay, &mut cascade_shutdown).await {
                                return;
                            }
                            if let Some(ref req_id_str) = request_id {
                                let still_pending = cascade_storage
                                    .get_pending_request(RequestId(req_id_str.clone()))
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some_and(|rec| rec.status == PendingRequestStatus::Pending);
                                if !still_pending {
                                    debug!(
                                        request_id = %req_id_str,
                                        "pending request resolved on Desktop before APNs cascade timeout"
                                    );
                                    return;
                                }
                            }
                            dispatch_push_for_event(
                                &cascade_transport,
                                push_event,
                                thread_id,
                                run_id_str,
                                request_id,
                            )
                            .await;
                        });
                        if let Some(key) = timer_key {
                            request_timers.insert(key, handle);
                        }
                        continue;
                    }
                }
            }

            if let Some(ref req_id_str) = request_id
                && let Some(prev) = request_timers.remove(req_id_str)
            {
                prev.abort();
            }

            dispatch_push_for_event(&transport, push_event, thread_id, run_id_str, request_id)
                .await;
        }

        child_tasks.abort_all();
        while child_tasks.join_next().await.is_some() {}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_push_copy_is_event_only_and_preserves_routes() {
        for (event, expected_title) in [
            (ApnsPushEvent::ApprovalRequired, "需要审批"),
            (ApnsPushEvent::QuestionRequired, "需要回答"),
            (ApnsPushEvent::RunCompleted, "运行已完成"),
            (ApnsPushEvent::RunFailed, "运行执行失败"),
        ] {
            let notification = build_offline_push_notification(
                event,
                "test-host".to_owned(),
                "test-thread".to_owned(),
                Some("test-run".to_owned()),
                Some("test-request".to_owned()),
            );
            assert_eq!(notification.title, expected_title);
            assert!(notification.title.chars().count() <= MAX_APNS_TITLE_CHARS);
            assert!(notification.body.starts_with("打开 Pigcode"));
            assert!(notification.body.chars().count() <= MAX_APNS_BODY_CHARS);
            assert_eq!(notification.host_id, "test-host");
            assert_eq!(notification.thread_id, "test-thread");
            assert_eq!(notification.run_id.as_deref(), Some("test-run"));
            assert_eq!(notification.request_id.as_deref(), Some("test-request"));
        }
    }

    #[test]
    fn desktop_activity_tracker_suppresses_within_window_and_expires_cleanly() {
        let tracker = DesktopActivityTracker::with_active_window(Duration::from_secs(30));
        assert!(!tracker.is_desktop_active_at_ms(10_000));
        assert_eq!(tracker.remaining_suppression_at_ms(10_000), None);

        tracker.record_activity_at_ms(100_000);
        assert!(tracker.is_desktop_active_at_ms(100_000));
        assert!(tracker.is_desktop_active_at_ms(129_999));
        assert!(tracker.is_desktop_active_at_ms(130_000));
        assert_eq!(
            tracker.remaining_suppression_at_ms(112_000),
            Some(Duration::from_secs(18))
        );
        assert!(!tracker.is_desktop_active_at_ms(130_001));
        assert_eq!(tracker.remaining_suppression_at_ms(130_001), None);

        tracker.clear_activity();
        assert!(!tracker.is_desktop_active_at_ms(105_000));

        // Custom per-Bot windows via `is_desktop_active_within_at_ms`.
        tracker.record_activity_at_ms(200_000);
        assert!(tracker.is_desktop_active_within_at_ms(Duration::from_secs(10), 210_000));
        assert!(!tracker.is_desktop_active_within_at_ms(Duration::from_secs(10), 210_001));
        assert!(
            !tracker.is_desktop_active_within_at_ms(Duration::ZERO, 200_000),
            "zero suppression window must disable Desktop suppression"
        );
    }

    mod bot_push_tests {
        use super::*;

        use std::sync::Arc;

        use futures_util::{SinkExt, StreamExt};
        use pigcode_protocol::bots::{
            BotAvatarConfig, BotItemQuestion, BotItemStatus, BotNotifyPolicy, BotPermissionLevel,
            BotTaskState, BotThreadKind,
        };
        use pigcode_protocol::domain::{
            DevicePlatform, DeviceRole, HostId, PermissionMode, RunId, ThreadEvent,
        };
        use pigcode_protocol::noise::StaticKeypair;
        use pigcode_protocol::relay::{
            RELAY_PROTOCOL_VERSION, RelayApnsEnvironment, RelayApnsExtension, RelayControlFrame,
            RelayExtensions, RelayPushStatus, RelayResultStatus,
        };
        use serde_json::Value;
        use tempfile::tempdir;
        use tokio::net::TcpListener;
        use tokio::sync::mpsc;
        use tokio::time::timeout;
        use tokio_tungstenite::accept_async;
        use tokio_tungstenite::tungstenite::Message;

        use crate::crypto::MasterKey;
        use crate::rpc::RoleRpcDispatcher;
        use crate::settings::SettingsStore;
        use crate::storage::{BotPatch, NewBotItem, NewBotSideThread, NewBotWithHome};
        use crate::transport::{
            DeviceStore, ReadySessionHandler, RelayConnectOptions, TransportConfig,
        };

        struct MockApnsRelay {
            url: String,
            pushes_rx: mpsc::UnboundedReceiver<Value>,
            shutdown_tx: watch::Sender<bool>,
        }

        impl MockApnsRelay {
            async fn start() -> Self {
                let listener = TcpListener::bind("127.0.0.1:0")
                    .await
                    .expect("bind mock relay");
                let addr = listener.local_addr().expect("mock relay addr");
                let (pushes_tx, pushes_rx) = mpsc::unbounded_channel();
                let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

                tokio::spawn(async move {
                    loop {
                        let stream = tokio::select! {
                            biased;
                            changed = shutdown_rx.changed() => {
                                if changed.is_err() || *shutdown_rx.borrow() {
                                    return;
                                }
                                continue;
                            }
                            accepted = listener.accept() => match accepted {
                                Ok((s, _)) => s,
                                Err(_) => return,
                            }
                        };
                        let pushes_tx = pushes_tx.clone();
                        tokio::spawn(async move {
                            let Ok(mut ws) = accept_async(stream).await else {
                                return;
                            };
                            while let Some(Ok(Message::Text(text))) = ws.next().await {
                                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                    continue;
                                };
                                match val.get("type").and_then(Value::as_str) {
                                    Some("relay.host") => {
                                        let reply = RelayControlFrame::Result {
                                            version: RELAY_PROTOCOL_VERSION,
                                            status: RelayResultStatus::Ok,
                                            heartbeat_seconds: Some(25),
                                            capabilities: Some(vec![
                                                "status".to_owned(),
                                                "apns".to_owned(),
                                            ]),
                                            extensions: Some(RelayExtensions {
                                                apns: Some(RelayApnsExtension {
                                                    enabled: true,
                                                    challenge: None,
                                                    environments: Some(vec![
                                                        RelayApnsEnvironment::Sandbox,
                                                        RelayApnsEnvironment::Production,
                                                    ]),
                                                }),
                                            }),
                                        };
                                        let _sent = ws
                                            .send(Message::Text(
                                                serde_json::to_string(&reply).expect("ser").into(),
                                            ))
                                            .await;
                                    }
                                    Some("relay.push") => {
                                        let _sent = pushes_tx.send(val.clone());
                                        let req_id = val
                                            .get("requestId")
                                            .and_then(Value::as_str)
                                            .map(ToOwned::to_owned);
                                        let ack = RelayControlFrame::PushResult {
                                            request_id: req_id,
                                            status: RelayPushStatus::Accepted,
                                            message: None,
                                        };
                                        let _ack = ws
                                            .send(Message::Text(
                                                serde_json::to_string(&ack).expect("ser").into(),
                                            ))
                                            .await;
                                    }
                                    _ => {}
                                }
                            }
                        });
                    }
                });

                Self {
                    url: format!("ws://{addr}/ws/v1/connect"),
                    pushes_rx,
                    shutdown_tx,
                }
            }

            fn shutdown(&self) {
                let _prev = self.shutdown_tx.send_replace(true);
            }
        }

        struct PushTestHarness {
            _dir: tempfile::TempDir,
            relay: MockApnsRelay,
            transport: Arc<TransportService>,
            storage: StorageHandle,
            events_tx: broadcast::Sender<HostEvent>,
            desktop_activity: DesktopActivityTracker,
            shutdown_tx: watch::Sender<bool>,
            task: JoinHandle<()>,
        }

        impl PushTestHarness {
            async fn start(bot_cascade_delay: Duration) -> Self {
                Self::start_with_quiet_checker(bot_cascade_delay, None).await
            }

            async fn start_with_quiet_checker(
                bot_cascade_delay: Duration,
                quiet_run_checker: Option<QuietRunChecker>,
            ) -> Self {
                crate::transport::ensure_rustls_ring_provider();
                let dir = tempdir().expect("push tempdir");
                let relay = MockApnsRelay::start().await;

                let settings_store = SettingsStore::in_profile_dir(dir.path());
                let master_key = MasterKey::load_or_create(dir.path()).expect("master key");
                let bootstrap_store = DeviceStore::load_or_init(
                    settings_store.clone(),
                    master_key.clone(),
                    "Studio Mac".to_owned(),
                )
                .expect("bootstrap device store");
                let _creds = bootstrap_store
                    .save_relay_credentials(&relay.url, "push-test-secret", true)
                    .expect("save relay creds");
                drop(bootstrap_store);

                let cfg = TransportConfig {
                    default_host_name: "Studio Mac".to_owned(),
                    runtime_name: "test".to_owned(),
                    lan: None,
                    relay_connect_options: RelayConnectOptions {
                        allow_insecure_loopback: true,
                        ..RelayConnectOptions::default()
                    },
                    ..TransportConfig::default()
                };

                let handler: Arc<dyn ReadySessionHandler> =
                    Arc::new(RoleRpcDispatcher::new_deferred());
                let transport = Arc::new(
                    TransportService::start(cfg, settings_store, master_key, handler)
                        .await
                        .expect("start transport"),
                );

                for _ in 0..80 {
                    if transport.negotiated_apns_info().0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                assert!(
                    transport.negotiated_apns_info().0,
                    "mock relay must negotiate APNs capability"
                );

                // Pair one offline Mobile device subscribed to all APNs event categories.
                let mobile_kp = StaticKeypair::generate().expect("mobile kp");
                let dev = transport
                    .device_store()
                    .upsert_paired_device(
                        mobile_kp.public,
                        "Offline iPhone".to_owned(),
                        DeviceRole::Mobile,
                        DevicePlatform::Ios,
                        None,
                    )
                    .expect("pair mobile");
                transport
                    .device_store()
                    .register_device_apns(
                        &dev.device_id,
                        StoredApnsRegistration {
                            device_token: "c3".repeat(32),
                            environment: RelayApnsEnvironment::Production,
                            bundle_id: Some("dev.pigcode.mobile".to_owned()),
                            notify_approvals: true,
                            notify_run_completed: true,
                            notify_run_failed: true,
                            updated_at: String::new(),
                        },
                    )
                    .expect("register apns");

                let storage = StorageHandle::open(dir.path().join("host.db")).expect("open db");
                let (events_tx, events_rx) = broadcast::channel(64);
                let (shutdown_tx, shutdown_rx) = watch::channel(false);
                let desktop_activity = DesktopActivityTracker::new();

                let task = spawn_offline_apns_dispatcher_with_options(
                    Arc::clone(&transport),
                    storage.clone(),
                    events_rx,
                    shutdown_rx,
                    OfflinePushOptions {
                        desktop_activity: Some(desktop_activity.clone()),
                        approval_cascade_delay: bot_cascade_delay,
                        bot_cascade_delay_override: Some(bot_cascade_delay),
                        quiet_run_checker,
                    },
                );

                Self {
                    _dir: dir,
                    relay,
                    transport,
                    storage,
                    events_tx,
                    desktop_activity,
                    shutdown_tx,
                    task,
                }
            }

            async fn shutdown(self) {
                let _prev = self.shutdown_tx.send_replace(true);
                let _joined = self.task.await;
                self.transport.shutdown(None).await;
                self.relay.shutdown();
                self.storage.shutdown().await.expect("shutdown storage");
            }
        }

        #[tokio::test]
        async fn bot_needs_you_respects_desktop_suppress_cascade_cancellation_and_offline_dispatch()
        {
            let mut h = PushTestHarness::start(Duration::from_millis(120)).await;
            let host_id = HostId(h.transport.host_id().0);

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "ops-bot".to_owned(),
                    name: "运维助手".to_owned(),
                    title: "Ops".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/ops-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");

            // 1. Desktop active + answered BEFORE cascade deadline -> ZERO APNs push!
            h.desktop_activity.record_activity();
            let answered_item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "SECRET_INTERNAL_TOKEN_XYZ".to_owned(),
                    description: "Should never leak".to_owned(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Deploy /Users/secret/.env?".to_owned(),
                        options: vec!["Yes".to_owned(), "No".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: true,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create item 1");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: answered_item.clone().into_summary(host_id.clone()),
            });
            // Answer within 30ms (well before 120ms cascade deadline).
            tokio::time::sleep(Duration::from_millis(30)).await;
            let _answered = h
                .storage
                .answer_bot_item(
                    &answered_item.id,
                    Some(answered_item.version),
                    Some(0),
                    None,
                    "owner",
                )
                .await
                .expect("answer item 1");

            assert!(
                timeout(Duration::from_millis(220), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "answered NeedsYou item must cancel Mobile APNs cascade"
            );

            // 2. Desktop active + UNANSWERED past cascade deadline -> cascades QuestionRequired!
            h.desktop_activity.record_activity();
            let cascaded_item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "DO_NOT_LEAK_TITLE".to_owned(),
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "routine".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Delete /Users/secret/prod.db?".to_owned(),
                        options: vec!["Approve".to_owned(), "Reject".to_owned()],
                        recommended_index: Some(1),
                        allow_free_text: false,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create item 2");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: cascaded_item.clone().into_summary(host_id.clone()),
            });

            let push = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("cascade push timeout")
                .expect("relay channel closed");
            let push_str = push.to_string();
            assert_eq!(push["notification"]["event"], "question_required");
            assert_eq!(push["notification"]["requestId"], cascaded_item.id.0);
            assert_eq!(
                push["notification"]["threadId"],
                bot.home_thread_id.as_ref().expect("home tid").0
            );
            assert!(
                !push_str.contains("DO_NOT_LEAK_TITLE") && !push_str.contains("/Users/secret"),
                "APNs payload MUST NEVER leak question contents or paths: {push_str}"
            );

            // 3. Desktop inactive -> dispatches QuestionRequired IMMEDIATELY.
            h.desktop_activity.clear_activity();
            let immediate_item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "Urgent check".to_owned(),
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Confirm?".to_owned(),
                        options: vec!["OK".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: true,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create item 3");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: immediate_item.clone().into_summary(host_id),
            });

            let immediate_push = timeout(Duration::from_millis(500), h.relay.pushes_rx.recv())
                .await
                .expect("immediate push timeout")
                .expect("relay channel closed");
            assert_eq!(immediate_push["notification"]["event"], "question_required");
            assert_eq!(
                immediate_push["notification"]["requestId"],
                immediate_item.id.0
            );

            h.shutdown().await;
        }

        #[tokio::test]
        async fn quiet_bot_thread_run_completed_is_suppressed_while_loud_enabled_dispatches() {
            let mut h = PushTestHarness::start(Duration::from_millis(50)).await;
            h.desktop_activity.clear_activity();

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "quiet-bot".to_owned(),
                    name: "巡检助手".to_owned(),
                    title: "Monitor".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/quiet-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");

            let home_pid = bot.home_project_id.clone().expect("home pid");

            // Create two routine threads: one quiet (`silent_unread = true`), one loud (`false`).
            let quiet_thread = h
                .storage
                .create_bot_side_thread(NewBotSideThread {
                    id: None,
                    bot_id: bot.id.clone(),
                    project_id: home_pid.clone(),
                    parent_thread_id: bot.home_thread_id.clone(),
                    worktree_id: None,
                    title: "Quiet Check".to_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    permission_mode: PermissionMode::AutoAcceptEdits,
                    thread_kind: BotThreadKind::BotRoutine,
                    task_state: BotTaskState::Idle,
                    hold_reason: None,
                    routine_id: None,
                    silent_unread: true,
                    created_at: None,
                })
                .await
                .expect("create quiet thread");

            let loud_thread = h
                .storage
                .create_bot_side_thread(NewBotSideThread {
                    id: None,
                    bot_id: bot.id.clone(),
                    project_id: home_pid,
                    parent_thread_id: bot.home_thread_id.clone(),
                    worktree_id: None,
                    title: "Loud Report".to_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    permission_mode: PermissionMode::AutoAcceptEdits,
                    thread_kind: BotThreadKind::BotRoutine,
                    task_state: BotTaskState::Idle,
                    hold_reason: None,
                    routine_id: None,
                    silent_unread: false,
                    created_at: None,
                })
                .await
                .expect("create loud thread");

            let make_completed = |tid: ThreadId, run_id: &str| HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 1,
                    thread_id: tid,
                    run_id: Some(RunId(run_id.to_owned())),
                    created_at: Utc::now().to_rfc3339(),
                    payload: ThreadEventPayload::RunCompleted {
                        checkpoint_id: None,
                    },
                },
            };

            // 1. Default `task_complete == false` suppresses even loud Bot thread completions.
            let _sent = h.events_tx.send(make_completed(
                loud_thread.thread_id.clone(),
                "run-suppressed-policy",
            ));
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "default task_complete=false must suppress Bot RunCompleted"
            );

            // 2. Enable `task_complete = true` on the Bot.
            let _updated = h
                .storage
                .update_bot(
                    bot.id.clone(),
                    BotPatch {
                        notify_policy: Some(BotNotifyPolicy {
                            task_complete: true,
                            ..BotNotifyPolicy::default()
                        }),
                        ..BotPatch::default()
                    },
                )
                .await
                .expect("enable task_complete");

            // Quiet Bot thread (`silent_unread == true`) MUST STILL be suppressed!
            let _sent = h
                .events_tx
                .send(make_completed(quiet_thread.thread_id.clone(), "run-quiet"));
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "quiet Bot thread (silent_unread=true) MUST suppress RunCompleted even with task_complete=true"
            );

            // Non-quiet Bot thread with `task_complete == true` DOES dispatch RunCompleted!
            let _sent = h
                .events_tx
                .send(make_completed(loud_thread.thread_id.clone(), "run-loud"));
            let push = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("loud RunCompleted push timeout")
                .expect("relay channel closed");
            assert_eq!(push["notification"]["event"], "run_completed");
            assert_eq!(push["notification"]["threadId"], loud_thread.thread_id.0);
            assert_eq!(push["notification"]["runId"], "run-loud");

            h.shutdown().await;
        }

        #[tokio::test]
        async fn bot_quiet_finish_checker_suppresses_run_completed_on_side_thread_and_bot_home() {
            use crate::agents::{AgentRegistry, McpBridge, RunScheduler, SchedulerConfig};
            use crate::bots::BotService;
            use crate::git::{CheckpointEngine, GitCli};

            // Start a real BotService so we test `mark_run_quiet` + `take_run_quiet` + `is_run_quiet`
            // end-to-end with `OfflinePushOptions::quiet_run_checker`.
            let svc_dir = tempdir().expect("svc tempdir");
            let svc_storage =
                StorageHandle::open(svc_dir.path().join("svc.db")).expect("open svc db");
            let git_cli = GitCli::new();
            let checkpoints = CheckpointEngine::new(git_cli.clone());
            let mcp_bridge =
                McpBridge::start_with_storage(svc_storage.clone(), HostId("host-quiet".to_owned()))
                    .await
                    .expect("start mcp bridge");
            let scheduler = RunScheduler::new(
                svc_storage.clone(),
                checkpoints,
                AgentRegistry::new(),
                SchedulerConfig::default(),
            );
            let bot_service = BotService::new(
                HostId("host-quiet".to_owned()),
                svc_dir.path().to_path_buf(),
                svc_storage.clone(),
                scheduler.clone(),
                mcp_bridge.handle(),
                git_cli,
            );

            let svc_for_checker = bot_service.clone();
            let checker: QuietRunChecker =
                Arc::new(move |run_id: &RunId| svc_for_checker.is_run_quiet(run_id));
            let mut h =
                PushTestHarness::start_with_quiet_checker(Duration::from_millis(50), Some(checker))
                    .await;
            h.desktop_activity.clear_activity();

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "quiet-checker-bot".to_owned(),
                    name: "静默助手".to_owned(),
                    title: "Quiet".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/quiet-checker-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");

            // Enable `task_complete = true` so pushes WOULD fire unless suppressed by `bot_quiet_finish`.
            let _updated = h
                .storage
                .update_bot(
                    bot.id.clone(),
                    BotPatch {
                        notify_policy: Some(BotNotifyPolicy {
                            task_complete: true,
                            ..BotNotifyPolicy::default()
                        }),
                        ..BotPatch::default()
                    },
                )
                .await
                .expect("enable task_complete");

            let home_tid = bot.home_thread_id.clone().expect("home tid");
            let home_pid = bot.home_project_id.clone().expect("home pid");
            let side_thread = h
                .storage
                .create_bot_side_thread(NewBotSideThread {
                    id: None,
                    bot_id: bot.id.clone(),
                    project_id: home_pid,
                    parent_thread_id: Some(home_tid.clone()),
                    worktree_id: None,
                    title: "Side Task".to_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    permission_mode: PermissionMode::AutoAcceptEdits,
                    thread_kind: BotThreadKind::BotSideTask,
                    task_state: BotTaskState::Idle,
                    hold_reason: None,
                    routine_id: None,
                    // Explicitly FALSE in DB to prove `quiet_run_checker` eliminates the race!
                    silent_unread: false,
                    created_at: None,
                })
                .await
                .expect("create side thread");

            let make_completed = |tid: ThreadId, run_id: &RunId| HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 1,
                    thread_id: tid,
                    run_id: Some(run_id.clone()),
                    created_at: Utc::now().to_rfc3339(),
                    payload: ThreadEventPayload::RunCompleted {
                        checkpoint_id: None,
                    },
                },
            };

            // 1. Mark side-thread run quiet, then simulate the completion monitor calling
            // `take_run_quiet` BEFORE `push.rs` observes `RunCompleted`.
            let side_run = RunId("run-quiet-side".to_owned());
            bot_service.mark_run_quiet(&side_run, Some("all green".to_owned()));
            assert_eq!(
                bot_service.take_run_quiet(&side_run),
                Some(Some("all green".to_owned()))
            );
            assert!(
                bot_service.is_run_quiet(&side_run),
                "is_run_quiet must remain true after take_run_quiet to eliminate push.rs race"
            );

            let _sent = h
                .events_tx
                .send(make_completed(side_thread.thread_id.clone(), &side_run));
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "quiet_run_checker MUST suppress RunCompleted on side thread even after take_run_quiet"
            );

            // 2. Mark BotHome run quiet -> MUST ALSO be suppressed (no BotHome bypass!).
            let home_run = RunId("run-quiet-home".to_owned());
            bot_service.mark_run_quiet(&home_run, None);
            let _sent = h
                .events_tx
                .send(make_completed(home_tid.clone(), &home_run));
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "quiet_run_checker MUST suppress RunCompleted on BotHome thread too"
            );

            // 3. Control: un-marked run on BotHome with `task_complete = true` DOES dispatch.
            let loud_home_run = RunId("run-loud-home".to_owned());
            let _sent = h
                .events_tx
                .send(make_completed(home_tid.clone(), &loud_home_run));
            let push = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("loud BotHome push timeout")
                .expect("relay closed");
            assert_eq!(push["notification"]["event"], "run_completed");
            assert_eq!(push["notification"]["threadId"], home_tid.0);
            assert_eq!(push["notification"]["runId"], loud_home_run.0);

            h.shutdown().await;
            scheduler.shutdown().await;
            mcp_bridge.shutdown().await;
            svc_storage.shutdown().await.expect("shutdown svc storage");
        }

        #[tokio::test]
        async fn snoozed_needs_you_item_wakes_and_dispatches_and_cancels_when_answered() {
            let mut h = PushTestHarness::start(Duration::from_millis(50)).await;
            h.desktop_activity.clear_activity();
            let host_id = HostId(h.transport.host_id().0);

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "snooze-bot".to_owned(),
                    name: "提醒助手".to_owned(),
                    title: "Reminder".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/snooze-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");

            // 1. Snoozed item wakes up after ~140ms and dispatches QuestionRequired.
            let item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "Snooze wakeup".to_owned(),
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Proceed later?".to_owned(),
                        options: vec!["Yes".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: false,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create snoozed item");
            let snooze_until = (Utc::now() + chrono::Duration::milliseconds(140)).to_rfc3339();
            let snoozed = h
                .storage
                .snooze_bot_item(&item.id, snooze_until)
                .await
                .expect("snooze item");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: snoozed.into_summary(host_id.clone()),
            });

            // Should NOT arrive immediately during the snooze window.
            assert!(
                timeout(Duration::from_millis(60), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "snoozed item must not push before snoozed_until"
            );

            // Should arrive shortly after snooze expires!
            let push = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("snooze wake-up push timeout")
                .expect("relay channel closed");
            assert_eq!(push["notification"]["event"], "question_required");
            assert_eq!(push["notification"]["requestId"], item.id.0);

            // 2. Snoozed item answered BEFORE snooze expiry cancels the timer -> ZERO push!
            let cancelled_item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "Cancelled snooze".to_owned(),
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Need reply?".to_owned(),
                        options: vec!["OK".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: true,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create cancelled snooze item");
            let snooze_until_2 = (Utc::now() + chrono::Duration::milliseconds(140)).to_rfc3339();
            let snoozed_2 = h
                .storage
                .snooze_bot_item(&cancelled_item.id, snooze_until_2)
                .await
                .expect("snooze item 2");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: snoozed_2.clone().into_summary(host_id.clone()),
            });

            tokio::time::sleep(Duration::from_millis(30)).await;
            let answered = h
                .storage
                .answer_bot_item(
                    &cancelled_item.id,
                    Some(snoozed_2.version),
                    Some(0),
                    None,
                    "owner",
                )
                .await
                .expect("answer snoozed item");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: answered.into_summary(host_id),
            });

            assert!(
                timeout(Duration::from_millis(260), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "answered snoozed item must cancel wake-up timer and send zero pushes"
            );

            h.shutdown().await;
        }

        #[tokio::test]
        async fn duplicate_metadata_edit_on_needs_you_item_is_suppressed_until_question_or_status_changes()
         {
            use crate::storage::BotItemPatch;

            let mut h = PushTestHarness::start(Duration::from_millis(50)).await;
            h.desktop_activity.clear_activity();
            let host_id = HostId(h.transport.host_id().0);

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "dedup-bot".to_owned(),
                    name: "去重助手".to_owned(),
                    title: "Dedup".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/dedup-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");

            let item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "Initial title".to_owned(),
                    description: "v1".to_owned(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: bot.home_thread_id.clone(),
                    question: Some(BotItemQuestion {
                        prompt: "Question A?".to_owned(),
                        options: vec!["Yes".to_owned(), "No".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: false,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create item");

            // 1. First NeedsYou event pushes.
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: item.clone().into_summary(host_id.clone()),
            });
            let first = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("first push timeout")
                .expect("relay closed");
            assert_eq!(first["notification"]["requestId"], item.id.0);

            // 2. Metadata-only edit (same question) -> suppressed!
            let edited = h
                .storage
                .update_bot_item(
                    &item.id,
                    BotItemPatch {
                        expected_version: Some(item.version),
                        title: Some("Updated title".to_owned()),
                        description: Some("v2 notes".to_owned()),
                        ..BotItemPatch::default()
                    },
                )
                .await
                .expect("metadata edit");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: edited.clone().into_summary(host_id.clone()),
            });
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "metadata-only edit on already-notified NeedsYou item must NOT duplicate APNs push"
            );

            // 3. Updating the question itself -> pushes again!
            let new_question = h
                .storage
                .update_bot_item(
                    &item.id,
                    BotItemPatch {
                        expected_version: Some(edited.version),
                        question: Some(Some(BotItemQuestion {
                            prompt: "Question B?".to_owned(),
                            options: vec!["Approve".to_owned()],
                            recommended_index: Some(0),
                            allow_free_text: true,
                        })),
                        ..BotItemPatch::default()
                    },
                )
                .await
                .expect("question change");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: new_question.clone().into_summary(host_id.clone()),
            });
            let second = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("new question push timeout")
                .expect("relay closed");
            assert_eq!(second["notification"]["requestId"], item.id.0);

            // 4. Transition to Working clears dedup entry -> re-entering NeedsYou pushes again!
            let working = h
                .storage
                .update_bot_item(
                    &item.id,
                    BotItemPatch {
                        expected_version: Some(new_question.version),
                        status: Some(BotItemStatus::Working),
                        ..BotItemPatch::default()
                    },
                )
                .await
                .expect("mark working");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: working.clone().into_summary(host_id.clone()),
            });
            let re_needs = h
                .storage
                .update_bot_item(
                    &item.id,
                    BotItemPatch {
                        expected_version: Some(working.version),
                        status: Some(BotItemStatus::NeedsYou),
                        ..BotItemPatch::default()
                    },
                )
                .await
                .expect("re-enter needs_you");
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: re_needs.into_summary(host_id),
            });
            let third = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("re-entered NeedsYou push timeout")
                .expect("relay closed");
            assert_eq!(third["notification"]["requestId"], item.id.0);

            h.shutdown().await;
        }

        #[tokio::test]
        async fn bot_run_failed_respects_notify_policy_failures_flag() {
            let mut h = PushTestHarness::start(Duration::from_millis(50)).await;
            h.desktop_activity.clear_activity();

            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "failure-policy-bot".to_owned(),
                    name: "告警助手".to_owned(),
                    title: "Alert".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/failure-policy-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");
            let home_tid = bot.home_thread_id.clone().expect("home tid");

            let make_failed = |tid: ThreadId, run_id: &str| HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 1,
                    thread_id: tid,
                    run_id: Some(RunId(run_id.to_owned())),
                    created_at: Utc::now().to_rfc3339(),
                    payload: ThreadEventPayload::RunFailed {
                        message: "boom".to_owned(),
                        error_code: None,
                    },
                },
            };

            // 1. Disable `failures = false` -> RunFailed MUST be suppressed.
            let _updated = h
                .storage
                .update_bot(
                    bot.id.clone(),
                    BotPatch {
                        notify_policy: Some(BotNotifyPolicy {
                            failures: false,
                            ..BotNotifyPolicy::default()
                        }),
                        ..BotPatch::default()
                    },
                )
                .await
                .expect("disable failures");
            let _sent = h
                .events_tx
                .send(make_failed(home_tid.clone(), "run-fail-suppressed"));
            assert!(
                timeout(Duration::from_millis(180), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "RunFailed must be suppressed when bot.notify_policy.failures == false"
            );

            // 2. Enable `failures = true` -> RunFailed dispatches cleanly.
            let _updated = h
                .storage
                .update_bot(
                    bot.id.clone(),
                    BotPatch {
                        notify_policy: Some(BotNotifyPolicy {
                            failures: true,
                            ..BotNotifyPolicy::default()
                        }),
                        ..BotPatch::default()
                    },
                )
                .await
                .expect("enable failures");
            let _sent = h
                .events_tx
                .send(make_failed(home_tid.clone(), "run-fail-dispatched"));
            let push = timeout(Duration::from_secs(2), h.relay.pushes_rx.recv())
                .await
                .expect("RunFailed push timeout")
                .expect("relay closed");
            assert_eq!(push["notification"]["event"], "run_failed");
            assert_eq!(push["notification"]["threadId"], home_tid.0);
            assert_eq!(push["notification"]["runId"], "run-fail-dispatched");

            h.shutdown().await;
        }

        #[tokio::test]
        async fn bot_channel_thread_suppresses_all_offline_apns_pushes() {
            let mut h = PushTestHarness::start(Duration::from_millis(50)).await;
            h.desktop_activity.clear_activity();
            let bot = h
                .storage
                .create_bot_with_home(NewBotWithHome {
                    id: None,
                    slug: "channel-push-bot".to_owned(),
                    name: "群聊助手".to_owned(),
                    title: "Channel".to_owned(),
                    description: String::new(),
                    home_dir: h
                        ._dir
                        .path()
                        .join("bots/channel-push-bot")
                        .to_string_lossy()
                        .into_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    default_model_id: None,
                    default_effort: None,
                    permission_level: BotPermissionLevel::Workspace,
                    avatar: BotAvatarConfig::default(),
                    linked_project_ids: Vec::new(),
                })
                .await
                .expect("create bot");
            let channel_thread = h
                .storage
                .create_bot_side_thread(crate::storage::NewBotSideThread {
                    id: None,
                    bot_id: bot.id.clone(),
                    project_id: bot.home_project_id.clone().expect("bot home project"),
                    parent_thread_id: bot.home_thread_id.clone(),
                    worktree_id: None,
                    title: "Desktop-only group".to_owned(),
                    default_agent_id: "claude".to_owned(),
                    default_instance_id: None,
                    permission_mode: pigcode_protocol::PermissionMode::ApprovalRequired,
                    thread_kind: pigcode_protocol::BotThreadKind::BotChannel,
                    task_state: pigcode_protocol::BotTaskState::Idle,
                    hold_reason: None,
                    routine_id: None,
                    silent_unread: false,
                    created_at: None,
                })
                .await
                .expect("create bot-channel thread");

            let _sent = h.events_tx.send(HostEvent::RequestPending {
                request: pigcode_protocol::PendingRequestView {
                    id: pigcode_protocol::RequestId("req-bot-channel-hidden".to_owned()),
                    thread_id: channel_thread.thread_id.clone(),
                    run_id: RunId("run-bot-channel-1".to_owned()),
                    kind: PendingRequestKind::Approval,
                    created_at: Utc::now().to_rfc3339(),
                    approval: Some(pigcode_protocol::ApprovalPayload {
                        tool_name: "shell.exec".to_owned(),
                        summary: Some("桌面群聊私密审批".to_owned()),
                        command: None,
                        input: None,
                        risk_level: None,
                        allows_session_grant: false,
                    }),
                    questions: None,
                },
            });
            let _sent = h.events_tx.send(HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 1,
                    thread_id: channel_thread.thread_id.clone(),
                    run_id: Some(RunId("run-bot-channel-1".to_owned())),
                    created_at: Utc::now().to_rfc3339(),
                    payload: ThreadEventPayload::RunCompleted {
                        checkpoint_id: None,
                    },
                },
            });
            let _sent = h.events_tx.send(HostEvent::ThreadEvent {
                event: ThreadEvent {
                    seq: 2,
                    thread_id: channel_thread.thread_id.clone(),
                    run_id: Some(RunId("run-bot-channel-2".to_owned())),
                    created_at: Utc::now().to_rfc3339(),
                    payload: ThreadEventPayload::RunFailed {
                        message: "channel boom".to_owned(),
                        error_code: None,
                    },
                },
            });

            assert!(
                timeout(Duration::from_millis(220), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "Desktop-only bot-channel thread must NEVER trigger offline APNs pushes"
            );

            // Round-5 P1-2: Even if a pre-upgrade `bot_reminders` row exists for a `NeedsYou`
            // `bot_items` row tied to a `bot-channel` thread, `bot_reminders` dispatch MUST
            // finish silently without sending any offline APNs push.
            let channel_item = h
                .storage
                .create_bot_item(NewBotItem {
                    bot_id: bot.id.clone(),
                    title: "桌面私密群聊待办".to_owned(),
                    description: String::new(),
                    status: BotItemStatus::NeedsYou,
                    source: "bot".to_owned(),
                    thread_id: Some(channel_thread.thread_id.clone()),
                    question: Some(BotItemQuestion {
                        prompt: "仅桌面可见".to_owned(),
                        options: vec!["确定".to_owned()],
                        recommended_index: Some(0),
                        allow_free_text: false,
                    }),
                    wait_reason: None,
                })
                .await
                .expect("create channel bot_item");
            let due_item_id = channel_item.id.0.clone();
            let raw_db = h._dir.path().join("host.db");
            {
                let raw_conn = rusqlite::Connection::open(&raw_db).expect("open push test db");
                raw_conn
                    .execute(
                        "INSERT OR REPLACE INTO bot_reminders (item_id, generation, due_at, desktop_checked, delivered_to_json, done)
                         VALUES (?1, 1, '2000-01-01T00:00:00.000Z', 0, '[]', 0)",
                        rusqlite::params![due_item_id],
                    )
                    .expect("insert legacy bot-channel reminder");
            }
            let _sent = h.events_tx.send(HostEvent::BotItemChanged {
                item: channel_item.into_summary(h.transport.host_id()),
            });
            assert!(
                timeout(Duration::from_millis(260), h.relay.pushes_rx.recv())
                    .await
                    .is_err(),
                "Round-5 P1-2: bot-channel BotItem reminder must NEVER dispatch an APNs push"
            );

            h.shutdown().await;
        }
    }
}
