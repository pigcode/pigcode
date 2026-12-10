//! Dispatch the durable Bot reminder queue and retain Relay acceptance across restarts.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use pigcode_protocol::bots::{BotItemId, BotItemStatus};
use pigcode_protocol::domain::DeviceId;
use pigcode_protocol::relay::RelayPushStatus;
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, watch};
use tracing::warn;
use uuid::Uuid;

use crate::storage::bot_reminders::DueBotReminder;
use crate::storage::{StorageError, StorageHandle};
use crate::transport::{ApnsPushEvent, ApnsPushRequest, ApnsPushTarget, TransportService};

use super::{OfflinePushOptions, build_offline_push_notification, offline_push_targets};

const REMINDER_SCAN_LIMIT: u32 = 32;
const RECOVERY_POLL_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_UNAVAILABLE_BACKOFF: Duration = Duration::from_secs(60);
const MAX_REJECTED_RETRIES: u32 = 6;

type RejectionCounter = HashMap<(BotItemId, i64, DeviceId), u32>;

enum DispatchOutcome {
    Done,
    Unavailable,
}

pub(super) async fn run(
    transport: Arc<TransportService>,
    storage: StorageHandle,
    mut shutdown: watch::Receiver<bool>,
    changed: Arc<Notify>,
    options: OfflinePushOptions,
) {
    let mut rejections = RejectionCounter::new();
    let mut unavailable_streak: u32 = 0;
    while !*shutdown.borrow() {
        let delay = match scan(
            &transport,
            &storage,
            &options,
            &mut rejections,
            &mut unavailable_streak,
        )
        .await
        {
            Ok(delay) => delay,
            Err(error) => {
                warn!(%error, "could not scan persisted Bot reminders");
                RECOVERY_POLL_INTERVAL
            }
        };
        tokio::select! {
            biased;
            result = shutdown.changed() => {
                if result.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            () = changed.notified() => {
                unavailable_streak = 0;
            }
            () = tokio::time::sleep(delay) => {}
        }
    }
}

fn unavailable_backoff_delay(streak: u32) -> Duration {
    let shift = streak.saturating_sub(1).min(5);
    RETRY_DELAY
        .saturating_mul(1u32 << shift)
        .min(MAX_UNAVAILABLE_BACKOFF)
}

async fn scan(
    transport: &TransportService,
    storage: &StorageHandle,
    options: &OfflinePushOptions,
    rejections: &mut RejectionCounter,
    unavailable_streak: &mut u32,
) -> Result<Duration, StorageError> {
    let (apns_enabled, _) = transport.negotiated_apns_info();
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let due = storage
        .list_due_bot_reminders(now, REMINDER_SCAN_LIMIT)
        .await?;
    if due.is_empty() {
        *unavailable_streak = 0;
    } else if !apns_enabled {
        // Avoid mutating `bot_reminders` in SQLite while Relay/APNs is disconnected; back off in
        // memory instead (still clean up reminders that have no eligible targets or closed items
        // when Relay comes back or on `changed.notified()`).
        *unavailable_streak = unavailable_streak.saturating_add(1);
        return Ok(unavailable_backoff_delay(*unavailable_streak));
    } else {
        let mut saw_unavailable = false;
        for reminder in due {
            if matches!(
                dispatch(transport, storage, options, reminder, rejections).await?,
                DispatchOutcome::Unavailable
            ) {
                saw_unavailable = true;
                break;
            }
        }
        if saw_unavailable {
            *unavailable_streak = unavailable_streak.saturating_add(1);
            return Ok(unavailable_backoff_delay(*unavailable_streak));
        }
        *unavailable_streak = 0;
    }
    if rejections.len() > 256 {
        rejections.clear();
    }
    let deadline = storage.next_bot_reminder_deadline().await?;
    Ok(deadline
        .and_then(|time| DateTime::parse_from_rfc3339(&time).ok())
        .map(|time| {
            (time.with_timezone(&Utc) - Utc::now())
                .to_std()
                .unwrap_or_default()
                .clamp(Duration::from_millis(2), RECOVERY_POLL_INTERVAL)
        })
        .unwrap_or(RECOVERY_POLL_INTERVAL))
}

async fn dispatch(
    transport: &TransportService,
    storage: &StorageHandle,
    options: &OfflinePushOptions,
    reminder: DueBotReminder,
    rejections: &mut RejectionCounter,
) -> Result<DispatchOutcome, StorageError> {
    let Some(item) = storage
        .get_bot_item(&reminder.item_id)
        .await?
        .filter(|item| item.status == BotItemStatus::NeedsYou)
    else {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    };
    if let Some(ref tid) = item.thread_id
        && !storage.is_mobile_visible_thread(tid).await.unwrap_or(false)
    {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    }
    // R9-P2-3: Fail-closed suppression for Desktop-only Routine `precheck` approval items so
    // pre-existing or migrated reminder rows can never push phantom APNs alerts to Mobile.
    if storage
        .is_precheck_approval_item(&item.id)
        .await
        .unwrap_or(true)
    {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    }
    let Some(bot) = storage
        .get_bot(&item.bot_id)
        .await?
        .filter(|bot| bot.archived_at.is_none() && bot.notify_policy.needs_you)
    else {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    };
    let Some(thread_id) = item.thread_id.or(bot.home_thread_id) else {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    };

    if !reminder.desktop_checked
        && options.desktop_activity.as_ref().is_some_and(|tracker| {
            tracker.is_desktop_active_within(Duration::from_secs(
                bot.notify_policy.desktop_suppress_secs,
            ))
        })
    {
        let delay = options
            .bot_cascade_delay_override
            .unwrap_or_else(|| Duration::from_secs(bot.notify_policy.mobile_cascade_secs));
        storage
            .defer_bot_reminder(&reminder, deadline_after(delay))
            .await?;
        return Ok(DispatchOutcome::Done);
    }

    let event = ApnsPushEvent::QuestionRequired;
    let (apns_enabled, environments) = transport.negotiated_apns_info();
    let targets = offline_push_targets(transport, event, &environments);
    let mut pending = targets
        .into_iter()
        .filter(|(id, _)| !reminder.delivered_to.contains(id))
        .peekable();
    if pending.peek().is_none() {
        storage.finish_bot_reminder(&reminder).await?;
        return Ok(DispatchOutcome::Done);
    }
    if !apns_enabled {
        return Ok(DispatchOutcome::Unavailable);
    }

    let notification = build_offline_push_notification(
        event,
        transport.host_id().0,
        thread_id.0,
        None,
        Some(item.id.0.clone()),
    );
    let mut retry = false;
    let mut unavailable = false;
    let mut retry_delay = RETRY_DELAY;
    for (device, registration) in pending {
        // A concurrent answer, snooze or new question may supersede this generation.
        if !storage.bot_reminder_is_current(&reminder).await? {
            return Ok(DispatchOutcome::Done);
        }
        let digest = Sha256::digest(format!(
            "bot-reminder:{}:{}:{}",
            item.id.0, reminder.generation, device.0
        ));
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&digest[..16]);
        let request = ApnsPushRequest {
            request_id: Uuid::from_bytes(bytes).to_string(),
            target: ApnsPushTarget {
                device_token: registration.device_token,
                environment: registration.environment,
                bundle_id: registration.bundle_id,
            },
            notification: notification.clone(),
        };
        let key = (item.id.clone(), reminder.generation, device.clone());
        match transport.send_apns_push_confirmed(request).await {
            Ok(RelayPushStatus::Accepted) => {
                rejections.remove(&key);
                storage
                    .record_bot_reminder_delivery(&reminder, device)
                    .await?
            }
            Ok(RelayPushStatus::Rejected) => {
                let attempts = {
                    let count = rejections.entry(key.clone()).or_insert(0);
                    *count = count.saturating_add(1);
                    *count
                };
                if attempts >= MAX_REJECTED_RETRIES {
                    rejections.remove(&key);
                    warn!(
                        item_id = %item.id.0,
                        device_id = %device.0,
                        attempts,
                        "Relay persistently rejected Bot reminder for device; stopping retry loop"
                    );
                    storage
                        .record_bot_reminder_delivery(&reminder, device)
                        .await?
                } else {
                    retry_delay = retry_delay.max(
                        RETRY_DELAY.saturating_mul(1u32.checked_shl(attempts - 1).unwrap_or(32)),
                    );
                    retry = true;
                }
            }
            Ok(RelayPushStatus::Disabled) => {
                unavailable = true;
                break;
            }
            Err(error) => {
                warn!(item_id = %item.id.0, %error, "Relay did not confirm Bot reminder");
                unavailable = true;
                break;
            }
        }
    }
    if unavailable {
        return Ok(DispatchOutcome::Unavailable);
    }
    if retry {
        storage
            .defer_bot_reminder(&reminder, deadline_after(retry_delay))
            .await?;
    } else {
        storage.finish_bot_reminder(&reminder).await?;
    }
    Ok(DispatchOutcome::Done)
}

fn deadline_after(delay: Duration) -> String {
    let delay = chrono::Duration::from_std(delay).unwrap_or(chrono::TimeDelta::MAX);
    Utc::now()
        .checked_add_signed(delay)
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}
