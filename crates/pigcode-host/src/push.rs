//! Privacy-preserving offline APNs push dispatcher subscribing to Host events and forwarding
//! `relay.push` requests exclusively for offline paired Mobile devices.

use std::sync::Arc;

use pigcode_protocol::domain::{HostEvent, PendingRequestKind, ThreadEventPayload};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::storage::StorageHandle;
use crate::transport::{
    ApnsPushEvent, ApnsPushNotification, ApnsPushRequest, ApnsPushTarget, StoredApnsRegistration,
    TransportService,
};

/// Maximum Unicode scalar characters permitted in an APNs push title.
pub const MAX_APNS_TITLE_CHARS: usize = 128;

/// Maximum Unicode scalar characters permitted in an APNs push body.
pub const MAX_APNS_BODY_CHARS: usize = 256;

/// Maximum Unicode scalar characters kept from a thread title inside APNs push text.
const MAX_APNS_THREAD_TITLE_CHARS: usize = 64;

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

/// Spawns a background task listening to `HostEvent`s and dispatching `relay.push` notifications
/// for currently offline paired Mobile devices with matching APNs preferences.
#[must_use]
pub fn spawn_offline_apns_dispatcher(
    transport: Arc<TransportService>,
    storage: StorageHandle,
    mut events_rx: broadcast::Receiver<HostEvent>,
    mut shutdown_rx: watch::Receiver<bool>,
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

            let (apns_enabled, supported_envs) = transport.negotiated_apns_info();
            if !apns_enabled {
                continue;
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
                continue;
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
}
