//! Tier-1 Outbound Driver: Discord Gateway v10 (`GET /gateway/bot` + WSS Hello/Heartbeat/Identify/
//! Resume/READY/MESSAGE_CREATE) & REST API (`POST /channels/{channel_id}/messages`).
//!
//! Operates strictly via outbound WSS — zero public HTTP Interactions endpoint required.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use hyper::Method;
use pigcode_protocol::{BotConnectorConnectionState, BotConnectorId, BotId};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;
use tracing::debug;

use super::super::policy::redact_inline_secrets;
use super::super::service::BotService;
use super::net::{
    DEFAULT_HTTP_TIMEOUT, MAX_API_RESPONSE_BYTES, chunk_text_by_chars, connect_ws_ssrf_safe,
    http_request_json, truncate_chars,
};
use super::webhook::{NormalizedInboundMessage, json_scalar_string, push_unique_identity};

/// Gateway intents: GUILD_MESSAGES (1<<9) | DIRECT_MESSAGES (1<<12) | MESSAGE_CONTENT (1<<15).
const DISCORD_INTENTS: u64 = (1 << 9) | (1 << 12) | (1 << 15);
const DISCORD_MAX_MESSAGE_CHARS: usize = 2_000;
/// Error prefix recognized by `supervise_connector_driver` to halt reconnect loops on fatal
/// Discord Gateway close codes (4004 auth failed, 4010-4014 invalid intents/API/sharding).
pub(super) const FATAL_DRIVER_ERROR_PREFIX: &str = "FATAL: ";

/// Session resume state carried across transient reconnects.
#[derive(Debug, Clone, Default)]
pub struct DiscordResumeState {
    pub session_id: Option<String>,
    pub resume_gateway_url: Option<String>,
    pub last_seq: Option<u64>,
    pub bot_user_id: Option<String>,
}

fn strip_discord_bot_mention(text: &str, bot_user_id: Option<&str>) -> String {
    let mut out = text.trim().to_owned();
    if let Some(uid) = bot_user_id.filter(|s| !s.is_empty()) {
        out = out
            .replace(&format!("<@{uid}>"), "")
            .replace(&format!("<@!{uid}>"), "")
            .trim()
            .to_owned();
    }
    out
}

fn parse_discord_message_create(
    data: &Value,
    bot_user_id: Option<&str>,
) -> Option<NormalizedInboundMessage> {
    if data
        .pointer("/author/bot")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let author_id = data.pointer("/author/id").and_then(json_scalar_string)?;
    if bot_user_id.is_some_and(|bid| bid == author_id) {
        return None;
    }
    let raw_content = data
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_content.is_empty() {
        return None;
    }
    let author_name = data
        .pointer("/author/username")
        .and_then(json_scalar_string);
    let sender_label = match &author_name {
        Some(uname) => format!("{uname} ({author_id})"),
        None => author_id.clone(),
    };
    let mut identities = Vec::new();
    push_unique_identity(&mut identities, Some(author_id.clone()));

    let channel_id = data.get("channel_id").and_then(json_scalar_string);
    let is_group = data.get("guild_id").is_some_and(|g| !g.is_null());
    let mentioned_in_arr = bot_user_id.is_some_and(|bid| {
        data.get("mentions")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|u| {
                    u.get("id")
                        .and_then(json_scalar_string)
                        .is_some_and(|id| id == bid)
                })
            })
    });
    let mentioned_in_text = bot_user_id.is_some_and(|bid| {
        raw_content.contains(&format!("<@{bid}>")) || raw_content.contains(&format!("<@!{bid}>"))
    });
    let is_mentioned = !is_group || mentioned_in_arr || mentioned_in_text;
    let text = if is_group && is_mentioned {
        strip_discord_bot_mention(raw_content, bot_user_id)
    } else {
        raw_content.to_owned()
    };
    if text.is_empty() {
        return None;
    }

    let msg_id = data.get("id").and_then(json_scalar_string);
    let ext_id = msg_id.as_ref().map(|id| format!("dc_{id}"));

    Some(NormalizedInboundMessage {
        external_event_id: ext_id,
        sender_id: author_id,
        sender_label,
        sender_identities: identities,
        chat_id: channel_id,
        is_group,
        is_mentioned,
        text,
        reply_token: msg_id,
    })
}

fn normalize_gateway_ws_url(base: &str) -> String {
    let trimmed = base.trim_end_matches('/');
    if trimmed.contains('?') {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/?v=10&encoding=json")
    }
}

/// Runs a single Discord Gateway v10 WebSocket session until shutdown or reconnect trigger.
pub async fn run_discord_gateway_session(
    bot_service: &BotService,
    bot_id: &BotId,
    connector_id: &BotConnectorId,
    bot_token: &str,
    expected_binding_epoch: i64,
    resume_state: &mut DiscordResumeState,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let endpoints = bot_service.connector_endpoints();
    let api_base = endpoints.discord_api_base.trim_end_matches('/');
    let auth_header = format!("Bot {}", bot_token.trim());

    let ws_base = if let Some(ref resume_url) = resume_state.resume_gateway_url {
        resume_url.clone()
    } else {
        let gw_url = format!("{api_base}/gateway/bot");
        let gw_fut = http_request_json(
            Method::GET,
            &gw_url,
            None,
            Some(&auth_header),
            None,
            None,
            DEFAULT_HTTP_TIMEOUT,
            MAX_API_RESPONSE_BYTES,
            endpoints.allow_loopback,
        );
        let (status, raw) = tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    return Ok(());
                }
                return Err("Discord GET /gateway/bot interrupted".into());
            }
            r = gw_fut => r?,
        };
        if !(200..300).contains(&status) {
            let preview = truncate_chars(&redact_inline_secrets(&raw), 140);
            if status == 401 || status == 403 {
                return Err(format!(
                    "{FATAL_DRIVER_ERROR_PREFIX}Discord GET /gateway/bot HTTP {status}: {preview}"
                ));
            }
            return Err(format!("Discord GET /gateway/bot HTTP {status}: {preview}"));
        }
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse Discord /gateway/bot JSON: {e}"))?;
        val.get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "Discord /gateway/bot missing `url`".to_owned())?
            .to_owned()
    };

    let ws_url = normalize_gateway_ws_url(&ws_base);
    let ws_fut = connect_ws_ssrf_safe(&ws_url, endpoints.allow_loopback);
    let mut ws = match tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Discord WS connect interrupted".into());
        }
        r = ws_fut => r,
    } {
        Ok(ws) => ws,
        Err(err) => {
            // If connecting to a cached `resume_gateway_url` failed, drop it so next attempt
            // fetches a fresh URL from `/gateway/bot`.
            resume_state.resume_gateway_url = None;
            return Err(err);
        }
    };

    let mut heartbeat_timer: Option<tokio::time::Interval> = None;
    let mut heartbeat_acked = true;

    let (stale_tx, mut stale_rx) = watch::channel(false);

    loop {
        let tick_fut = async {
            if let Some(ref mut timer) = heartbeat_timer {
                let _ = timer.tick().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    let _closed = ws.close(None).await;
                    return Ok(());
                }
            }
            res = stale_rx.changed() => {
                if res.is_err() || *stale_rx.borrow() {
                    let _closed = ws.close(None).await;
                    return Ok(());
                }
            }
            () = tick_fut => {
                if !heartbeat_acked {
                    return Err("Discord Gateway missed heartbeat ACK; reconnecting".into());
                }
                heartbeat_acked = false;
                let hb = json!({ "op": 1, "d": resume_state.last_seq }).to_string();
                ws.send(Message::Text(hb.into()))
                    .await
                    .map_err(|e| format!("Discord heartbeat send failed: {e}"))?;
            }
            incoming = ws.next() => {
                let Some(frame_res) = incoming else {
                    return Err("Discord Gateway stream closed".into());
                };
                let ws_msg = frame_res.map_err(|e| format!("Discord WS read error: {e}"))?;
                match ws_msg {
                    Message::Text(txt) => {
                        let Ok(payload) = serde_json::from_str::<Value>(txt.as_str()) else {
                            continue;
                        };
                        if let Some(seq) = payload.get("s").and_then(Value::as_u64) {
                            resume_state.last_seq = Some(seq);
                        }
                        let op = payload.get("op").and_then(Value::as_u64).unwrap_or(99);
                        match op {
                            10 => {
                                // HELLO: start heartbeat and send IDENTIFY or RESUME.
                                let interval_ms = payload
                                    .pointer("/d/heartbeat_interval")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(41_250)
                                    .clamp(1_000, 120_000);
                                let mut interval =
                                    tokio::time::interval(Duration::from_millis(interval_ms));
                                interval.set_missed_tick_behavior(
                                    tokio::time::MissedTickBehavior::Delay,
                                );
                                let _ = interval.tick().await;
                                heartbeat_timer = Some(interval);
                                heartbeat_acked = true;

                                let handshake = if let (Some(sid), Some(seq)) =
                                    (&resume_state.session_id, resume_state.last_seq)
                                {
                                    json!({
                                        "op": 6,
                                        "d": {
                                            "token": bot_token.trim(),
                                            "session_id": sid,
                                            "seq": seq,
                                        }
                                    })
                                } else {
                                    json!({
                                        "op": 2,
                                        "d": {
                                            "token": bot_token.trim(),
                                            "intents": DISCORD_INTENTS,
                                            "properties": {
                                                "os": std::env::consts::OS,
                                                "browser": "pigcode-host",
                                                "device": "pigcode-host",
                                            }
                                        }
                                    })
                                };
                                ws.send(Message::Text(handshake.to_string().into()))
                                    .await
                                    .map_err(|e| format!("Discord Identify/Resume failed: {e}"))?;
                            }
                            1 => {
                                // Immediate heartbeat request.
                                let hb = json!({ "op": 1, "d": resume_state.last_seq }).to_string();
                                ws.send(Message::Text(hb.into()))
                                    .await
                                    .map_err(|e| format!("Discord immediate heartbeat failed: {e}"))?;
                            }
                            11 => {
                                heartbeat_acked = true;
                            }
                            7 => {
                                // Reconnect requested (keep resume_state).
                                return Err("Discord Gateway requested reconnect (Op 7)".into());
                            }
                            9 => {
                                // Invalid session; clear resume state when `d == false`.
                                if !payload.get("d").and_then(Value::as_bool).unwrap_or(false) {
                                    resume_state.session_id = None;
                                    resume_state.resume_gateway_url = None;
                                    resume_state.last_seq = None;
                                }
                                return Err("Discord Gateway invalid session (Op 9)".into());
                            }
                            0 => {
                                let event_name = payload.get("t").and_then(Value::as_str);
                                let data = payload.get("d").unwrap_or(&Value::Null);
                                match event_name {
                                    Some("READY") => {
                                        resume_state.session_id = data
                                            .get("session_id")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned);
                                        resume_state.resume_gateway_url = data
                                            .get("resume_gateway_url")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned);
                                        resume_state.bot_user_id = data
                                            .pointer("/user/id")
                                            .and_then(json_scalar_string);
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
                                            let _closed = ws.close(None).await;
                                            return Ok(());
                                        }
                                    }
                                    Some("RESUMED") => {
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
                                            let _closed = ws.close(None).await;
                                            return Ok(());
                                        }
                                    }
                                    Some("MESSAGE_CREATE") => {
                                        if let Some(msg) = parse_discord_message_create(
                                            data,
                                            resume_state.bot_user_id.as_deref(),
                                        ) {
                                            let svc = bot_service.clone();
                                            let bid = bot_id.clone();
                                            let cid = connector_id.clone();
                                            let stop_tx = stale_tx.clone();
                                            drop(tokio::spawn(async move {
                                                match svc
                                                    .dispatch_driver_inbound(
                                                        bid,
                                                        cid,
                                                        expected_binding_epoch,
                                                        msg,
                                                    )
                                                    .await
                                                {
                                                    Ok(_) => {}
                                                    Err(super::super::BotError::Conflict(ref err))
                                                        if super::is_terminal_driver_conflict(
                                                            err,
                                                        ) =>
                                                    {
                                                        debug!(%err, "Discord Gateway connector became stale/disabled/archived; stopping session");
                                                        let _sent = stop_tx.send(true);
                                                    }
                                                    Err(super::super::BotError::NotFound(_)) => {
                                                        debug!("Discord Gateway connector deleted; stopping session");
                                                        let _sent = stop_tx.send(true);
                                                    }
                                                    Err(err) => {
                                                        debug!(%err, "Discord Gateway inbound dispatch error");
                                                    }
                                                }
                                            }));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(p) => {
                        let _sent = ws.send(Message::Pong(p)).await;
                    }
                    Message::Close(frame) => {
                        if let Some(cf) = frame {
                            let code: u16 = cf.code.into();
                            let reason = truncate_chars(&redact_inline_secrets(&cf.reason), 100);
                            if code == 4004 || (4010..=4014).contains(&code) {
                                resume_state.session_id = None;
                                resume_state.resume_gateway_url = None;
                                resume_state.last_seq = None;
                                return Err(format!(
                                    "{FATAL_DRIVER_ERROR_PREFIX}Discord Gateway fatal close {code}: {reason}"
                                ));
                            }
                            if matches!(code, 4007 | 4009) {
                                resume_state.session_id = None;
                                resume_state.resume_gateway_url = None;
                                resume_state.last_seq = None;
                            }
                            return Err(format!("Discord Gateway closed ({code}): {reason}"));
                        }
                        return Err("Discord Gateway received close frame".into());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Sends an outbound message via Discord REST API `POST /channels/{channel_id}/messages`,
/// automatically chunking long replies at Discord's 2000-character limit (P1 #15).
pub async fn send_discord_rest_message(
    api_base: &str,
    bot_token: &str,
    channel_id: &str,
    text: &str,
    reply_message_id: Option<&str>,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let ch = channel_id.trim();
    if ch.is_empty() || !ch.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Discord REST outbound requires a numeric channel_id".into());
    }
    let url = format!("{}/channels/{ch}/messages", api_base.trim_end_matches('/'));
    let auth = format!("Bot {}", bot_token.trim());
    let chunks = chunk_text_by_chars(text, DISCORD_MAX_MESSAGE_CHARS);
    let mut last_result = (200u16, String::new());
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut payload = json!({ "content": chunk });
        if idx == 0
            && let Some(mid) = reply_message_id
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert(
                "message_reference".into(),
                json!({ "message_id": mid, "fail_if_not_exists": false }),
            );
        }
        let (status, raw) = http_request_json(
            Method::POST,
            &url,
            Some(payload.to_string()),
            Some(&auth),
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
        last_result = (status, safe_preview);
    }
    Ok(last_result)
}

/// Probes Discord credentials via `GET /users/@me` (used by `bot.connector.test` when no
/// `chat_target` is configured).
pub async fn probe_discord_credentials(
    api_base: &str,
    bot_token: &str,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let url = format!("{}/users/@me", api_base.trim_end_matches('/'));
    let auth = format!("Bot {}", bot_token.trim());
    let (status, raw) = http_request_json(
        Method::GET,
        &url,
        None,
        Some(&auth),
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        allow_loopback,
    )
    .await?;
    Ok((status, truncate_chars(&redact_inline_secrets(&raw), 160)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_message_create_parser_handles_dm_guild_mention_and_bot_ignore() {
        let dm = json!({
            "id": "90001",
            "channel_id": "55501",
            "author": { "id": "77701", "username": "alice", "bot": false },
            "content": "hi discord"
        });
        let msg = parse_discord_message_create(&dm, Some("88800")).unwrap();
        assert!(!msg.is_group);
        assert!(msg.is_mentioned);
        assert_eq!(msg.sender_id, "77701");
        assert_eq!(msg.chat_id.as_deref(), Some("55501"));

        let guild_mentioned = json!({
            "id": "90002",
            "guild_id": "11111",
            "channel_id": "55502",
            "author": { "id": "77701", "username": "alice", "bot": false },
            "content": "<@!88800> deploy status?",
            "mentions": [{ "id": "88800" }]
        });
        let m2 = parse_discord_message_create(&guild_mentioned, Some("88800")).unwrap();
        assert!(m2.is_group);
        assert!(m2.is_mentioned);
        assert_eq!(m2.text, "deploy status?");

        let bot_msg = json!({
            "id": "90003",
            "channel_id": "55501",
            "author": { "id": "88800", "username": "pigbot", "bot": true },
            "content": "echo"
        });
        assert!(parse_discord_message_create(&bot_msg, Some("88800")).is_none());
    }
}
