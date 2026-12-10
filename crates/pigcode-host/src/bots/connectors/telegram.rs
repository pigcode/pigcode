//! Tier-1 Outbound Driver: Telegram Bot API (`getMe` + `getUpdates` long polling + `sendMessage`).
//!
//! Operates strictly via outbound HTTPS polling — zero inbound ports, tunnels, or reverse proxies
//! required. Persists the `update_id` offset in `bot_connectors.cursor_state` across Host restarts.

use std::time::Duration;

use hyper::Method;
use pigcode_protocol::{BotConnectorConnectionState, BotConnectorId, BotId};
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::{debug, warn};

use super::super::policy::redact_inline_secrets;
use super::super::service::BotService;
use super::net::{
    DEFAULT_HTTP_TIMEOUT, MAX_API_RESPONSE_BYTES, chunk_text_by_chars, http_request_json,
    truncate_chars, validate_telegram_token,
};
use super::webhook::{
    NormalizedInboundMessage, json_scalar_string, push_unique_identity,
    text_mentions_username_with_boundary,
};

const TELEGRAM_LONG_POLL_SECS: u64 = 25;
const TELEGRAM_TEST_POLL_SECS: u64 = 1;
const TELEGRAM_MAX_MESSAGE_CHARS: usize = 4_096;

fn strip_leading_bot_mention(text: &str, bot_username_lower: Option<&str>) -> String {
    let Some(uname) = bot_username_lower.filter(|s| !s.is_empty()) else {
        return text.trim().to_owned();
    };
    let needle = format!("@{uname}");
    let trimmed = text.trim();
    if trimmed.to_ascii_lowercase().starts_with(&needle) {
        let rest = &trimmed[needle.len()..];
        let boundary_ok = rest
            .as_bytes()
            .first()
            .is_none_or(|b| !b.is_ascii_alphanumeric() && *b != b'_');
        if boundary_ok {
            let rest = rest.trim_start_matches([':', ',', '，', ' ']);
            if !rest.is_empty() {
                return rest.to_owned();
            }
        }
    }
    trimmed.to_owned()
}

fn parse_telegram_update(
    update: &Value,
    bot_id_str: Option<&str>,
    bot_username_lower: Option<&str>,
) -> Option<(i64, Option<NormalizedInboundMessage>)> {
    let update_id = update.get("update_id")?.as_i64()?;
    let Some(msg) = update
        .get("message")
        .or_else(|| update.get("edited_message"))
    else {
        return Some((update_id, None));
    };

    // Ignore bot-authored messages to prevent self-trigger loops.
    if msg
        .pointer("/from/is_bot")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Some((update_id, None));
    }

    let raw_text = msg
        .get("text")
        .or_else(|| msg.get("caption"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_text.is_empty() {
        return Some((update_id, None));
    }

    let mut identities = Vec::new();
    let from_id = msg.pointer("/from/id").and_then(json_scalar_string);
    push_unique_identity(&mut identities, from_id.clone());
    let display_name = msg.pointer("/from/username").and_then(json_scalar_string);
    let sender_label = match (&display_name, &from_id) {
        (Some(uname), Some(id)) => format!("@{uname} ({id})"),
        (None, Some(id)) => id.clone(),
        (Some(uname), None) => format!("@{uname}"),
        (None, None) => "telegram-user".to_owned(),
    };
    let sender_id = from_id.unwrap_or_default();
    let chat_id = msg.pointer("/chat/id").and_then(json_scalar_string);
    let chat_type = msg
        .pointer("/chat/type")
        .and_then(Value::as_str)
        .unwrap_or("private");
    let is_group = matches!(chat_type, "group" | "supergroup");
    let reply_token = msg.get("message_id").and_then(json_scalar_string);

    let mentioned_in_text = bot_username_lower
        .is_some_and(|uname| text_mentions_username_with_boundary(raw_text, uname));
    let replied_to_bot = bot_id_str.is_some_and(|bid| {
        msg.pointer("/reply_to_message/from/id")
            .and_then(json_scalar_string)
            .is_some_and(|rid| rid == bid)
    });
    let is_mentioned = !is_group || mentioned_in_text || replied_to_bot;
    let text = if is_group && mentioned_in_text {
        strip_leading_bot_mention(raw_text, bot_username_lower)
    } else {
        raw_text.to_owned()
    };

    Some((
        update_id,
        Some(NormalizedInboundMessage {
            external_event_id: Some(format!("tg_{update_id}")),
            sender_id,
            sender_label,
            sender_identities: identities,
            chat_id,
            is_group,
            is_mentioned,
            text,
            reply_token,
        }),
    ))
}

/// Runs a single Telegram long-polling session until shutdown or a recoverable transport error.
pub async fn run_telegram_session(
    bot_service: &BotService,
    bot_id: &BotId,
    connector_id: &BotConnectorId,
    bot_token: &str,
    expected_binding_epoch: i64,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    validate_telegram_token(bot_token).map_err(|e| e.to_string())?;
    let endpoints = bot_service.connector_endpoints();
    let api_base = endpoints.telegram_api_base.trim_end_matches('/');

    // 1. Probe identity via `getMe` so we know `@bot_username` and `bot_id` for group mention gating.
    let get_me_url = format!("{api_base}/bot{bot_token}/getMe");
    let me_fut = http_request_json(
        Method::GET,
        &get_me_url,
        None,
        None,
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        endpoints.allow_loopback,
    );
    let (me_status, me_body) = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Telegram getMe interrupted".into());
        }
        r = me_fut => r?,
    };
    if !(200..300).contains(&me_status) {
        return Err(format!(
            "Telegram getMe HTTP {me_status}: {}",
            truncate_chars(&redact_inline_secrets(&me_body), 140)
        ));
    }
    let me_json: Value =
        serde_json::from_str(&me_body).map_err(|e| format!("parse Telegram getMe JSON: {e}"))?;
    if !me_json.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        return Err(format!(
            "Telegram getMe failed: {}",
            truncate_chars(&redact_inline_secrets(&me_body), 140)
        ));
    }
    let bot_user_id = me_json.pointer("/result/id").and_then(json_scalar_string);
    let bot_username_lower = me_json
        .pointer("/result/username")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);

    // 2. Restore persisted `update_id` offset and verify `binding_epoch` still matches the
    //    snapshot from which `bot_token` was unsealed BEFORE marking `Connected`, so rotated
    //    epochs can never clobber the new epoch's connection state or cursor.
    let Some(initial_record) = bot_service
        .storage()
        .get_bot_connector(bot_id.clone(), connector_id.clone())
        .await
        .map_err(|err| format!("load Telegram connector state: {err}"))?
    else {
        return Ok(());
    };
    if initial_record.binding_epoch != expected_binding_epoch {
        return Ok(());
    }
    if !bot_service
        .set_connector_connection_state_for_epoch(
            bot_id,
            connector_id,
            BotConnectorConnectionState::Connected,
            None,
            Some(expected_binding_epoch),
        )
        .await
    {
        return Ok(());
    }
    let mut next_offset: i64 = initial_record
        .cursor_state
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    let mut held_backoff_secs: u64 = 1;

    let poll_timeout_secs = if endpoints.allow_loopback {
        TELEGRAM_TEST_POLL_SECS
    } else {
        TELEGRAM_LONG_POLL_SECS
    };
    let http_timeout = Duration::from_secs(poll_timeout_secs + 12);

    loop {
        if *shutdown_rx.borrow() {
            return Ok(());
        }
        let poll_url = format!(
            "{api_base}/bot{bot_token}/getUpdates?timeout={poll_timeout_secs}&offset={next_offset}&allowed_updates=%5B%22message%22%2C%22edited_message%22%5D"
        );
        let poll_fut = http_request_json(
            Method::GET,
            &poll_url,
            None,
            None,
            None,
            None,
            http_timeout,
            MAX_API_RESPONSE_BYTES,
            endpoints.allow_loopback,
        );
        let resp = tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    return Ok(());
                }
                continue;
            }
            res = poll_fut => res?,
        };
        let (status, body) = resp;
        if !(200..300).contains(&status) {
            return Err(format!(
                "Telegram getUpdates HTTP {status}: {}",
                truncate_chars(&redact_inline_secrets(&body), 140)
            ));
        }
        let parsed: Value = serde_json::from_str(&body)
            .map_err(|e| format!("parse Telegram getUpdates JSON: {e}"))?;
        if !parsed.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return Err(format!(
                "Telegram getUpdates error: {}",
                truncate_chars(&redact_inline_secrets(&body), 140)
            ));
        }
        let Some(updates) = parsed.get("result").and_then(Value::as_array) else {
            continue;
        };
        let mut max_committed_update_id: Option<i64> = None;
        let mut cursor_held = false;
        for upd in updates {
            if let Some((uid, maybe_msg)) =
                parse_telegram_update(upd, bot_user_id.as_deref(), bot_username_lower.as_deref())
            {
                if let Some(msg) = maybe_msg {
                    // Await durable inbound intake/dedupe BEFORE advancing `cursor_state` so
                    // transient retryable failures or crashes never drop un-claimed updates.
                    match bot_service
                        .dispatch_driver_inbound(
                            bot_id.clone(),
                            connector_id.clone(),
                            expected_binding_epoch,
                            msg,
                        )
                        .await
                    {
                        Ok(_) => {
                            max_committed_update_id =
                                Some(max_committed_update_id.map_or(uid, |prev| prev.max(uid)));
                        }
                        Err(super::super::BotError::Conflict(ref err))
                            if super::is_terminal_driver_conflict(err) =>
                        {
                            debug!(%err, update_id = uid, "Telegram connector became stale/disabled/archived; exiting poller without advancing cursor");
                            return Ok(());
                        }
                        Err(super::super::BotError::NotFound(_)) => {
                            debug!(
                                update_id = uid,
                                "Telegram connector deleted; exiting stale poller without advancing cursor"
                            );
                            return Ok(());
                        }
                        Err(super::super::BotError::RetryLater(err)) => {
                            debug!(%err, update_id = uid, "Telegram inbound retryable; holding cursor");
                            cursor_held = true;
                            break;
                        }
                        Err(super::super::BotError::Scheduler(
                            crate::agents::SchedulerError::ShuttingDown,
                        )) => {
                            debug!(
                                update_id = uid,
                                "Host shutting down; exiting Telegram poller without advancing cursor"
                            );
                            return Ok(());
                        }
                        Err(super::super::BotError::Scheduler(
                            err @ (crate::agents::SchedulerError::RunQueueFull { .. }
                            | crate::agents::SchedulerError::ThreadBusy { .. }
                            | crate::agents::SchedulerError::Storage(
                                crate::storage::StorageError::Sqlite(_)
                                | crate::storage::StorageError::Io(_),
                            )),
                        )) => {
                            debug!(%err, update_id = uid, "Telegram inbound transient scheduler error; holding cursor");
                            cursor_held = true;
                            break;
                        }
                        Err(super::super::BotError::Storage(
                            err @ (crate::storage::StorageError::Sqlite(_)
                            | crate::storage::StorageError::Io(_)),
                        )) => {
                            debug!(%err, update_id = uid, "Telegram inbound transient storage error; holding cursor");
                            cursor_held = true;
                            break;
                        }
                        Err(err) => {
                            debug!(%err, update_id = uid, "Telegram inbound dispatch returned terminal error");
                            max_committed_update_id =
                                Some(max_committed_update_id.map_or(uid, |prev| prev.max(uid)));
                        }
                    }
                } else {
                    max_committed_update_id =
                        Some(max_committed_update_id.map_or(uid, |prev| prev.max(uid)));
                }
            }
        }
        if let Some(max_id) = max_committed_update_id {
            let candidate_offset = max_id.saturating_add(1);
            match bot_service
                .storage()
                .update_bot_connector_cursor_state(
                    connector_id.clone(),
                    Some(candidate_offset.to_string()),
                    Some(expected_binding_epoch),
                )
                .await
            {
                Ok(true) => {
                    next_offset = candidate_offset;
                }
                Ok(false) => {
                    debug!(connector_id = %connector_id.0, "Telegram connector binding_epoch rotated during cursor save; exiting stale poller");
                    return Ok(());
                }
                Err(err) => {
                    warn!(%err, connector_id = %connector_id.0, "failed to persist Telegram cursor offset");
                    next_offset = candidate_offset;
                }
            }
        }
        if cursor_held {
            let delay = Duration::from_secs(held_backoff_secs);
            held_backoff_secs = (held_backoff_secs * 2).min(5);
            tokio::select! {
                biased;
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        return Ok(());
                    }
                }
                () = tokio::time::sleep(delay) => {}
            }
        } else {
            held_backoff_secs = 1;
        }
    }
}

/// Sends an outbound message via Telegram Bot API `sendMessage`, automatically chunking long
/// replies at Telegram's 4096-character limit (P1 #15).
pub async fn send_telegram_message(
    api_base: &str,
    bot_token: &str,
    chat_id: &str,
    text: &str,
    reply_to_message_id: Option<&str>,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    validate_telegram_token(bot_token).map_err(|e| e.to_string())?;
    if chat_id.trim().is_empty() {
        return Err("Telegram outbound requires a non-empty chat_id".into());
    }
    let url = format!(
        "{}/bot{bot_token}/sendMessage",
        api_base.trim_end_matches('/')
    );
    let chunks = chunk_text_by_chars(text, TELEGRAM_MAX_MESSAGE_CHARS);
    let mut last_result = (200u16, String::new());
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut payload = json!({
            "chat_id": chat_id.trim(),
            "text": chunk,
        });
        if idx == 0
            && let Some(reply_id) = reply_to_message_id.and_then(|s| s.trim().parse::<i64>().ok())
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("reply_to_message_id".into(), json!(reply_id));
        }
        let (status, raw) = http_request_json(
            Method::POST,
            &url,
            Some(payload.to_string()),
            None,
            None,
            None,
            DEFAULT_HTTP_TIMEOUT,
            MAX_API_RESPONSE_BYTES,
            allow_loopback,
        )
        .await?;
        let safe_preview = truncate_chars(&redact_inline_secrets(&raw), 160);
        if !(200..300).contains(&status) {
            return Ok((status, safe_preview));
        }
        if let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val.get("ok").and_then(Value::as_bool) == Some(false)
        {
            return Err(format!("Telegram sendMessage API error: {safe_preview}"));
        }
        last_result = (status, safe_preview);
    }
    Ok(last_result)
}

/// Probes Telegram Bot API credentials via `getMe` (used by `bot.connector.test` when no
/// `chat_target` is configured).
pub async fn probe_telegram_credentials(
    api_base: &str,
    bot_token: &str,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    validate_telegram_token(bot_token).map_err(|e| e.to_string())?;
    let url = format!("{}/bot{bot_token}/getMe", api_base.trim_end_matches('/'));
    let (status, raw) = http_request_json(
        Method::GET,
        &url,
        None,
        None,
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        allow_loopback,
    )
    .await?;
    let safe_preview = truncate_chars(&redact_inline_secrets(&raw), 160);
    if (200..300).contains(&status)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.get("ok").and_then(Value::as_bool) == Some(false)
    {
        return Err(format!("Telegram getMe failed: {safe_preview}"));
    }
    Ok((status, safe_preview))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_update_parser_handles_dm_and_group_mentions() {
        let dm = json!({
            "update_id": 100,
            "message": {
                "message_id": 7,
                "from": { "id": 42, "is_bot": false, "username": "alice" },
                "chat": { "id": 42, "type": "private" },
                "text": "hello bot"
            }
        });
        let (uid, msg) = parse_telegram_update(&dm, Some("999"), Some("pigcodebot")).unwrap();
        assert_eq!(uid, 100);
        let msg = msg.unwrap();
        assert!(!msg.is_group);
        assert!(msg.is_mentioned);
        assert_eq!(msg.sender_id, "42");
        assert_eq!(msg.chat_id.as_deref(), Some("42"));
        assert_eq!(msg.text, "hello bot");

        let grp_unmentioned = json!({
            "update_id": 101,
            "message": {
                "message_id": 8,
                "from": { "id": 42, "is_bot": false, "username": "alice" },
                "chat": { "id": -100123, "type": "supergroup" },
                "text": "just chatting"
            }
        });
        let (_, grp_msg) =
            parse_telegram_update(&grp_unmentioned, Some("999"), Some("pigcodebot")).unwrap();
        let grp_msg = grp_msg.unwrap();
        assert!(grp_msg.is_group);
        assert!(!grp_msg.is_mentioned);

        let grp_mentioned = json!({
            "update_id": 102,
            "message": {
                "message_id": 9,
                "from": { "id": 42, "is_bot": false, "username": "alice" },
                "chat": { "id": -100123, "type": "supergroup" },
                "text": "@PigcodeBot check ci"
            }
        });
        let (_, m2) =
            parse_telegram_update(&grp_mentioned, Some("999"), Some("pigcodebot")).unwrap();
        let m2 = m2.unwrap();
        assert!(m2.is_group);
        assert!(m2.is_mentioned);
        assert_eq!(m2.text, "check ci");
    }
}
