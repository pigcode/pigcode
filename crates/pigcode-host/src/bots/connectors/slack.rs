//! Tier-1 Outbound Driver: Slack Socket Mode (`apps.connections.open` + WSS) & Web API
//! (`auth.test`, `chat.postMessage`).
//!
//! Operates strictly via outbound WSS — zero public Request URL required.

use std::time::{Duration, Instant};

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
    DEFAULT_HTTP_TIMEOUT, MAX_API_RESPONSE_BYTES, connect_ws_ssrf_safe, http_request_json,
    truncate_chars,
};
use super::webhook::{NormalizedInboundMessage, json_scalar_string, push_unique_identity};

const SLACK_WS_PING_INTERVAL: Duration = Duration::from_secs(30);
const SLACK_WS_IDLE_TIMEOUT: Duration = Duration::from_secs(90);

fn strip_slack_bot_mention(text: &str, bot_user_id: Option<&str>) -> String {
    let mut out = text.trim().to_owned();
    if let Some(uid) = bot_user_id.filter(|s| !s.is_empty()) {
        let token = format!("<@{uid}>");
        out = out.replace(&token, "").trim().to_owned();
    }
    out
}

fn parse_slack_events_api(
    payload: &Value,
    bot_user_id: Option<&str>,
) -> Option<NormalizedInboundMessage> {
    let event = payload.get("event")?;
    let event_type = event.get("type").and_then(Value::as_str)?;
    if !matches!(event_type, "message" | "app_mention") {
        return None;
    }
    // Skip bot-authored messages and non-message subtypes (e.g. message_changed/bot_message).
    if event.get("bot_id").is_some_and(|v| !v.is_null()) {
        return None;
    }
    if let Some(sub) = event.get("subtype").and_then(Value::as_str)
        && sub != "file_share"
    {
        return None;
    }

    let user_id = event.get("user").and_then(json_scalar_string)?;
    if bot_user_id.is_some_and(|bid| bid == user_id) {
        return None;
    }

    let channel_id = event.get("channel").and_then(json_scalar_string);
    let channel_type = event
        .get("channel_type")
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if channel_id.as_deref().is_some_and(|c| c.starts_with('D')) {
                "im"
            } else {
                "channel"
            }
        });
    let is_group = event_type == "app_mention" || channel_type != "im";

    let raw_text = event
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if raw_text.is_empty() {
        return None;
    }

    let mentioned_in_text = bot_user_id
        .map(|uid| raw_text.contains(&format!("<@{uid}>")))
        .unwrap_or_else(|| raw_text.contains("<@"));
    let is_mentioned = !is_group || event_type == "app_mention" || mentioned_in_text;
    let text = if is_group && is_mentioned {
        strip_slack_bot_mention(raw_text, bot_user_id)
    } else {
        raw_text.to_owned()
    };
    if text.is_empty() {
        return None;
    }

    let mut identities = Vec::new();
    push_unique_identity(&mut identities, Some(user_id.clone()));
    // Deduplicate on `(channel, ts)` BEFORE `event_id` so simultaneously subscribed `app_mention`
    // and `message.channels` envelopes for the same message collapse to one delivery (P1 #16).
    let ext_id = event
        .get("ts")
        .and_then(json_scalar_string)
        .map(|ts| {
            let ch = channel_id.as_deref().unwrap_or("ch");
            format!("slack_{ch}_{ts}")
        })
        .or_else(|| {
            payload
                .get("event_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let reply_token = event
        .get("thread_ts")
        .or_else(|| event.get("ts"))
        .and_then(json_scalar_string);

    Some(NormalizedInboundMessage {
        external_event_id: ext_id,
        sender_id: user_id.clone(),
        sender_label: user_id,
        sender_identities: identities,
        chat_id: channel_id,
        is_group,
        is_mentioned,
        text,
        reply_token,
    })
}

/// Runs a single Slack Socket Mode WebSocket session until shutdown, server `disconnect`, or error.
pub async fn run_slack_socket_session(
    bot_service: &BotService,
    bot_id: &BotId,
    connector_id: &BotConnectorId,
    app_token: &str,
    bot_token: Option<&str>,
    expected_binding_epoch: i64,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let endpoints = bot_service.connector_endpoints();
    let api_base = endpoints.slack_api_base.trim_end_matches('/');

    // 1. Optional `auth.test` via bot_token to discover our exact `bot_user_id`.
    let bot_user_id = if let Some(btok) = bot_token.filter(|s| !s.trim().is_empty()) {
        let auth_url = format!("{api_base}/auth.test");
        let auth_hdr = format!("Bearer {}", btok.trim());
        let auth_fut = http_request_json(
            Method::POST,
            &auth_url,
            Some("{}".into()),
            Some(&auth_hdr),
            None,
            None,
            DEFAULT_HTTP_TIMEOUT,
            MAX_API_RESPONSE_BYTES,
            endpoints.allow_loopback,
        );
        let auth_res = tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    return Ok(());
                }
                Err("Slack auth.test interrupted".to_owned())
            }
            r = auth_fut => r,
        };
        match auth_res {
            Ok((status, body)) if (200..300).contains(&status) => {
                serde_json::from_str::<Value>(&body)
                    .ok()
                    .filter(|v| v.get("ok").and_then(Value::as_bool).unwrap_or(false))
                    .and_then(|v| v.get("user_id").and_then(Value::as_str).map(str::to_owned))
            }
            _ => None,
        }
    } else {
        None
    };

    // 2. Open Socket Mode WSS URL via `apps.connections.open` using `app_token` (`xapp-...`).
    let open_url = format!("{api_base}/apps.connections.open");
    let app_auth = format!("Bearer {}", app_token.trim());
    let open_fut = http_request_json(
        Method::POST,
        &open_url,
        Some("{}".into()),
        Some(&app_auth),
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        endpoints.allow_loopback,
    );
    let (open_status, open_raw) = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Slack apps.connections.open interrupted".into());
        }
        r = open_fut => r?,
    };
    if !(200..300).contains(&open_status) {
        return Err(format!(
            "Slack apps.connections.open HTTP {open_status}: {}",
            truncate_chars(&redact_inline_secrets(&open_raw), 140)
        ));
    }
    let open_json: Value = serde_json::from_str(&open_raw)
        .map_err(|e| format!("parse Slack apps.connections.open JSON: {e}"))?;
    if !open_json
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(format!(
            "Slack apps.connections.open error: {}",
            truncate_chars(&redact_inline_secrets(&open_raw), 140)
        ));
    }
    let ws_url = open_json
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "Slack apps.connections.open missing `url`".to_owned())?
        .to_owned();

    // 3. Connect WSS & process envelopes with immediate ACK (<3s) and heartbeat watchdog.
    let ws_fut = connect_ws_ssrf_safe(&ws_url, endpoints.allow_loopback);
    let mut ws = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Slack WS connect interrupted".into());
        }
        r = ws_fut => r?,
    };
    let mut marked_connected = false;
    let mut last_activity = Instant::now();
    let mut ping_timer = tokio::time::interval(SLACK_WS_PING_INTERVAL);
    ping_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = ping_timer.tick().await;

    let (stale_tx, mut stale_rx) = watch::channel(false);

    loop {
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
            _ = ping_timer.tick() => {
                if last_activity.elapsed() >= SLACK_WS_IDLE_TIMEOUT {
                    let _closed = ws.close(None).await;
                    return Err("Slack Socket Mode heartbeat timed out; reconnecting".into());
                }
                ws.send(Message::Ping(Vec::new().into()))
                    .await
                    .map_err(|e| format!("Slack WS ping failed: {e}"))?;
            }
            incoming = ws.next() => {
                let Some(frame_res) = incoming else {
                    return Err("Slack Socket Mode stream closed".into());
                };
                let ws_msg = frame_res.map_err(|e| format!("Slack WS read error: {e}"))?;
                last_activity = Instant::now();
                match ws_msg {
                    Message::Text(txt) => {
                        let Ok(env) = serde_json::from_str::<Value>(txt.as_str()) else {
                            continue;
                        };
                        // Acknowledge every envelope with an `envelope_id` immediately (<3s).
                        if let Some(env_id) = env.get("envelope_id").and_then(Value::as_str) {
                            let ack = json!({ "envelope_id": env_id }).to_string();
                            ws.send(Message::Text(ack.into()))
                                .await
                                .map_err(|e| format!("Slack WS envelope ACK failed: {e}"))?;
                        }
                        match env.get("type").and_then(Value::as_str) {
                            Some("hello") => {
                                if !marked_connected {
                                    marked_connected = true;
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
                            }
                            Some("disconnect") => {
                                // Routine Slack Socket Mode refresh request: close cleanly and
                                // reconnect without flashing an Error state.
                                let _closed = ws.close(None).await;
                                return Ok(());
                            }
                            Some("events_api") => {
                                if !marked_connected {
                                    marked_connected = true;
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
                                if let Some(payload) = env.get("payload")
                                    && let Some(msg) =
                                        parse_slack_events_api(payload, bot_user_id.as_deref())
                                {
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
                                                if super::is_terminal_driver_conflict(err) =>
                                            {
                                                debug!(%err, "Slack Socket Mode connector became stale/disabled/archived; stopping session");
                                                let _sent = stop_tx.send(true);
                                            }
                                            Err(super::super::BotError::NotFound(_)) => {
                                                debug!("Slack Socket Mode connector deleted; stopping session");
                                                let _sent = stop_tx.send(true);
                                            }
                                            Err(err) => {
                                                debug!(%err, "Slack Socket Mode inbound dispatch error");
                                            }
                                        }
                                    }));
                                }
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(p) => {
                        let _sent = ws.send(Message::Pong(p)).await;
                    }
                    Message::Close(_) => {
                        return Err("Slack Socket Mode received close frame".into());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Sends an outbound message via Slack Web API `chat.postMessage`.
pub async fn send_slack_web_api_message(
    api_base: &str,
    bot_token: &str,
    channel: &str,
    text: &str,
    thread_ts: Option<&str>,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    if channel.trim().is_empty() {
        return Err("Slack chat.postMessage requires a non-empty channel id".into());
    }
    let url = format!("{}/chat.postMessage", api_base.trim_end_matches('/'));
    let auth = format!("Bearer {}", bot_token.trim());
    let mut payload = json!({
        "channel": channel.trim(),
        "text": text,
    });
    if let Some(ts) = thread_ts.map(str::trim).filter(|s| !s.is_empty())
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("thread_ts".into(), json!(ts));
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
    if (200..300).contains(&status)
        && let Ok(val) = serde_json::from_str::<Value>(&raw)
        && val.get("ok").and_then(Value::as_bool) == Some(false)
    {
        return Err(format!("Slack chat.postMessage API error: {safe_preview}"));
    }
    Ok((status, safe_preview))
}

/// Probes Slack credentials via `auth.test` (used by `bot.connector.test` when no `chat_target`
/// is configured).
pub async fn probe_slack_credentials(
    api_base: &str,
    bot_token: &str,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let url = format!("{}/auth.test", api_base.trim_end_matches('/'));
    let auth = format!("Bearer {}", bot_token.trim());
    let (status, raw) = http_request_json(
        Method::POST,
        &url,
        Some("{}".into()),
        Some(&auth),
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
        return Err(format!("Slack auth.test failed: {safe_preview}"));
    }
    Ok((status, safe_preview))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_events_api_parser_handles_dm_group_and_bot_filter() {
        let dm = json!({
            "event_id": "Ev1",
            "event": {
                "type": "message",
                "channel_type": "im",
                "channel": "D123",
                "user": "U_ALICE",
                "text": "hello",
                "ts": "1700000001.000100"
            }
        });
        let msg = parse_slack_events_api(&dm, Some("U_BOT")).unwrap();
        assert!(!msg.is_group);
        assert!(msg.is_mentioned);
        assert_eq!(msg.sender_id, "U_ALICE");
        assert_eq!(msg.chat_id.as_deref(), Some("D123"));

        // P1 #16: `app_mention` and `message` for the same `(channel, ts)` must share one dedupe key.
        let ch_msg = json!({
            "event_id": "Ev_msg_1",
            "event": {
                "type": "message",
                "channel_type": "channel",
                "channel": "C999",
                "user": "U_ALICE",
                "text": "<@U_BOT> status?",
                "ts": "1700000009.000200"
            }
        });
        let ch_mention = json!({
            "event_id": "Ev_mention_2",
            "event": {
                "type": "app_mention",
                "channel": "C999",
                "user": "U_ALICE",
                "text": "<@U_BOT> status?",
                "ts": "1700000009.000200"
            }
        });
        let m1 = parse_slack_events_api(&ch_msg, Some("U_BOT")).unwrap();
        let m2 = parse_slack_events_api(&ch_mention, Some("U_BOT")).unwrap();
        assert_eq!(m1.external_event_id, m2.external_event_id);
        assert_eq!(
            m1.external_event_id.as_deref(),
            Some("slack_C999_1700000009.000200")
        );

        let bot_echo = json!({
            "event_id": "Ev2",
            "event": {
                "type": "message",
                "channel": "C123",
                "user": "U_BOT",
                "bot_id": "B_BOT",
                "text": "my own reply"
            }
        });
        assert!(parse_slack_events_api(&bot_echo, Some("U_BOT")).is_none());

        let mention = json!({
            "event_id": "Ev3",
            "event": {
                "type": "app_mention",
                "channel": "C123",
                "user": "U_ALICE",
                "text": "<@U_BOT> run tests",
                "ts": "1700000002.000100"
            }
        });
        let m3 = parse_slack_events_api(&mention, Some("U_BOT")).unwrap();
        assert!(m3.is_group);
        assert!(m3.is_mentioned);
        assert_eq!(m3.text, "run tests");
    }
}
