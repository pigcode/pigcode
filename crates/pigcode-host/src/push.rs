//! Privacy-preserving offline APNs push dispatcher subscribing to Host events and forwarding
//! `relay.push` requests exclusively for offline paired Mobile devices.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::Utc;
use pigcode_protocol::domain::{HostEvent, PendingRequestKind, RequestId, ThreadEventPayload, ThreadId};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::storage::{PendingRequestStatus, StorageHandle};
use crate::transport::{
    ApnsPushEvent, ApnsPushNotification, ApnsPushRequest, ApnsPushTarget, StoredApnsRegistration,
    TransportService,
};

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

/// Maximum Unicode scalar characters kept from a thread title inside APNs push text.
const MAX_APNS_THREAD_TITLE_CHARS: usize = 64;

/// Lightweight lock-free tracker recording recent Desktop UI activity so offline Mobile APNs
/// pushes are suppressed while the user is actively looking at Desktop (default 30s), while
/// actionable approvals/questions cascade to Mobile if still unhandled after timeout.
#[derive(Debug, Clone)]
pub struct DesktopActivityTracker {
    last_active_ms: Arc<AtomicI64>,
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
            last_active_ms: Arc::new(AtomicI64::new(0)),
            active_window_ms: window_ms.max(0),
        }
    }

    /// Records Desktop user/window activity at the current UTC timestamp.
    pub fn record_activity(&self) {
        self.record_activity_at_ms(Utc::now().timestamp_millis());
    }

    /// Records Desktop activity at an explicit epoch-millisecond timestamp (useful in tests).
    pub fn record_activity_at_ms(&self, now_ms: i64) {
        self.last_active_ms.store(now_ms.max(0), Ordering::Release);
    }

    /// Clears recorded Desktop activity (e.g. when Desktop hides, locks, or disconnects).
    pub fn clear_activity(&self) {
        self.last_active_ms.store(0, Ordering::Release);
    }

    /// Returns `true` when Desktop reported activity within [`Self::active_window`].
    #[must_use]
    pub fn is_desktop_active(&self) -> bool {
        self.is_desktop_active_at_ms(Utc::now().timestamp_millis())
    }

    /// Deterministic variant of [`Self::is_desktop_active`] evaluated at `now_ms`.
    #[must_use]
    pub fn is_desktop_active_at_ms(&self, now_ms: i64) -> bool {
        let last = self.last_active_ms.load(Ordering::Acquire);
        if last <= 0 || self.active_window_ms <= 0 {
            return false;
        }
        now_ms.saturating_sub(last) <= self.active_window_ms
    }

    /// Returns the remaining suppression duration if Desktop is currently considered active.
    #[must_use]
    pub fn remaining_suppression(&self) -> Option<Duration> {
        self.remaining_suppression_at_ms(Utc::now().timestamp_millis())
    }

    /// Deterministic variant of [`Self::remaining_suppression`] evaluated at `now_ms`.
    #[must_use]
    pub fn remaining_suppression_at_ms(&self, now_ms: i64) -> Option<Duration> {
        let last = self.last_active_ms.load(Ordering::Acquire);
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

/// Optional tuning knobs for [`spawn_offline_apns_dispatcher_with_options`].
#[derive(Debug, Clone)]
pub struct OfflinePushOptions {
    pub desktop_activity: Option<DesktopActivityTracker>,
    /// Delay before an unhandled `ApprovalRequired`/`QuestionRequired` cascades to Mobile APNs
    /// while Desktop was recently active.
    pub approval_cascade_delay: Duration,
}

impl Default for OfflinePushOptions {
    fn default() -> Self {
        Self {
            desktop_activity: None,
            approval_cascade_delay: DEFAULT_APPROVAL_CASCADE_DELAY,
        }
    }
}

/// Replaces all Unicode control characters (including `\r`, `\n`, `\t`) with spaces and collapses
/// runs of whitespace into single ASCII spaces so Relay's strict APNs validator always accepts
/// `title` and `body`.
fn sanitize_single_line(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Truncates `text` cleanly at a Unicode scalar character boundary to at most `max_chars` chars.
#[must_use]
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    if max_chars <= 1 {
        return trimmed.chars().take(max_chars).collect();
    }
    let mut out: String = trimmed.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Builds a strictly privacy-preserving APNs notification payload containing ONLY event kind,
/// Host display name, and sanitized single-line thread title — NEVER tool arguments, shell
/// commands, code, error diagnostics, control characters, or host filesystem paths.
#[must_use]
pub fn build_offline_push_notification(
    event: ApnsPushEvent,
    host_name: &str,
    thread_title: Option<&str>,
    host_id: String,
    thread_id: String,
    run_id: Option<String>,
    request_id: Option<String>,
) -> ApnsPushNotification {
    let clean_host = sanitize_single_line(host_name);
    let safe_host = truncate_chars(
        if clean_host.is_empty() {
            "Pigcode 主机"
        } else {
            &clean_host
        },
        48,
    );
    let clean_thread = thread_title
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty());
    let safe_thread = truncate_chars(
        clean_thread.as_deref().unwrap_or("会话"),
        MAX_APNS_THREAD_TITLE_CHARS,
    );

    let (raw_title, raw_body) = match event {
        ApnsPushEvent::ApprovalRequired => (
            format!("需要审批 · {safe_host}"),
            format!("「{safe_thread}」正在等待你的审批确认"),
        ),
        ApnsPushEvent::QuestionRequired => (
            format!("需要回答 · {safe_host}"),
            format!("「{safe_thread}」有新问题等待你回复"),
        ),
        ApnsPushEvent::RunCompleted => (
            format!("任务已完成 · {safe_host}"),
            format!("「{safe_thread}」已完成执行"),
        ),
        ApnsPushEvent::RunFailed => (
            format!("任务执行失败 · {safe_host}"),
            format!("「{safe_thread}」执行未成功，请查看详情"),
        ),
    };

    ApnsPushNotification {
        event,
        title: truncate_chars(&sanitize_single_line(&raw_title), MAX_APNS_TITLE_CHARS),
        body: truncate_chars(&sanitize_single_line(&raw_body), MAX_APNS_BODY_CHARS),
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

async fn dispatch_push_for_event(
    transport: &Arc<TransportService>,
    storage: &StorageHandle,
    push_event: ApnsPushEvent,
    thread_id: ThreadId,
    run_id: Option<String>,
    request_id: Option<String>,
) {
    let (apns_enabled, supported_envs) = transport.negotiated_apns_info();
    if !apns_enabled {
        return;
    }

    let targets: Vec<StoredApnsRegistration> = transport
        .device_store()
        .offline_apns_targets()
        .into_iter()
        .map(|(_, reg)| reg)
        .filter(|reg| {
            registration_wants_event(reg, push_event)
                && (supported_envs.is_empty() || supported_envs.contains(&reg.environment))
        })
        .collect();

    if targets.is_empty() {
        return;
    }

    let thread_title = storage
        .get_thread(thread_id.clone())
        .await
        .ok()
        .flatten()
        .map(|t| t.title);
    let host_id = transport.host_id().0;
    let host_name = transport.host_name();

    let notification = build_offline_push_notification(
        push_event,
        &host_name,
        thread_title.as_deref(),
        host_id,
        thread_id.0,
        run_id,
        request_id,
    );

    for reg in targets {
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
        loop {
            if *shutdown_rx.borrow() {
                return;
            }
            let event = tokio::select! {
                biased;
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        return;
                    }
                    continue;
                }
                recv = events_rx.recv() => {
                    match recv {
                        Ok(ev) => ev,
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            debug!(skipped, "offline APNs dispatcher lagged behind host events");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            };

            let dispatch_spec = match event {
                HostEvent::RequestPending { request } => {
                    let kind = match request.kind {
                        PendingRequestKind::Approval => ApnsPushEvent::ApprovalRequired,
                        PendingRequestKind::Question => ApnsPushEvent::QuestionRequired,
                    };
                    Some((
                        kind,
                        request.thread_id,
                        Some(request.run_id.0),
                        Some(request.id.0),
                    ))
                }
                HostEvent::ThreadEvent { event } => match event.payload {
                    ThreadEventPayload::RunCompleted { .. } => Some((
                        ApnsPushEvent::RunCompleted,
                        event.thread_id,
                        event.run_id.map(|r| r.0),
                        None,
                    )),
                    ThreadEventPayload::RunFailed { .. } => Some((
                        ApnsPushEvent::RunFailed,
                        event.thread_id,
                        event.run_id.map(|r| r.0),
                        None,
                    )),
                    _ => None,
                },
                _ => None,
            };

            let Some((push_event, thread_id, run_id, request_id)) = dispatch_spec else {
                continue;
            };

            let desktop_active = options
                .desktop_activity
                .as_ref()
                .is_some_and(DesktopActivityTracker::is_desktop_active);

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
                        let cascade_delay = options.approval_cascade_delay;
                        let cascade_transport = Arc::clone(&transport);
                        let cascade_storage = storage.clone();
                        let mut cascade_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let sleep = tokio::time::sleep(cascade_delay);
                            tokio::pin!(sleep);
                            tokio::select! {
                                biased;
                                changed = cascade_shutdown.changed() => {
                                    if changed.is_err() || *cascade_shutdown.borrow() {
                                        return;
                                    }
                                }
                                () = &mut sleep => {}
                            }
                            if *cascade_shutdown.borrow() {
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
                                &cascade_storage,
                                push_event,
                                thread_id,
                                run_id,
                                request_id,
                            )
                            .await;
                        });
                        continue;
                    }
                }
            }

            dispatch_push_for_event(
                &transport,
                &storage,
                push_event,
                thread_id,
                run_id,
                request_id,
            )
            .await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_push_notification_sanitizes_control_chars_and_bounds_lengths() {
        let notif = build_offline_push_notification(
            ApnsPushEvent::ApprovalRequired,
            "Studio\tMac\r\nNode\x00One",
            Some("修复\n构建\r\t失败\x07任务"),
            "a".repeat(64),
            "thr-1".to_owned(),
            Some("run-1".to_owned()),
            Some("req-1".to_owned()),
        );
        assert!(
            !notif.title.chars().any(char::is_control),
            "title must never contain control chars: {:?}",
            notif.title
        );
        assert!(
            !notif.body.chars().any(char::is_control),
            "body must never contain control chars: {:?}",
            notif.body
        );
        assert!(notif.title.contains("Studio Mac Node One"));
        assert!(notif.body.contains("修复 构建 失败 任务"));
        assert!(notif.title.chars().count() <= MAX_APNS_TITLE_CHARS);
        assert!(notif.body.chars().count() <= MAX_APNS_BODY_CHARS);

        // Control-only host name & thread title fall back cleanly to Chinese defaults.
        let fallback = build_offline_push_notification(
            ApnsPushEvent::RunFailed,
            "\r\n\t\x00",
            Some("\n\t"),
            "a".repeat(64),
            "thr-2".to_owned(),
            None,
            None,
        );
        assert!(fallback.title.contains("Pigcode 主机"));
        assert!(fallback.body.contains("「会话」"));
        assert!(!fallback.title.chars().any(char::is_control));
        assert!(!fallback.body.chars().any(char::is_control));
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
    }
}
