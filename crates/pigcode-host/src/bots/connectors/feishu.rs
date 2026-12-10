//! Tier-1 Outbound Driver: Feishu / Lark official long-connection WebSocket (`pbbp2`) + OpenAPI.
//!
//! Features:
//! - Zero external protobuf dependency: clean hand-written `pbbp2` wire codec (`Frame` / `Header`).
//! - Endpoint discovery via `POST /callback/ws/endpoint` (`AppID` + `AppSecret`).
//! - Fragment reassembly via `message_id` / `sum` / `seq` headers with strict size & TTL bounds.
//! - Periodic `ping`/`pong` heartbeat and immediate `<3s` `{"code":200}` ACK frames before
//!   spawning async Bot dispatch.
//! - Outbound delivery via OpenAPI `tenant_access_token` + `im/v1/messages` (or message reply).

use std::collections::HashMap;
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use hyper::Method;
use pigcode_protocol::{BotConnectorConnectionState, BotConnectorId, BotId};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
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

const MAX_FRAGMENT_BUFFERS: usize = 64;
const MAX_REASSEMBLED_BYTES: usize = 256 * 1024;
const FRAGMENT_TTL: Duration = Duration::from_secs(30);
const DEFAULT_PING_INTERVAL_SECS: u64 = 120;

type FeishuTokenCacheMap = HashMap<(String, String, String), (String, Instant)>;

fn feishu_token_cache() -> &'static StdMutex<FeishuTokenCacheMap> {
    static CACHE: OnceLock<StdMutex<FeishuTokenCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(HashMap::new()))
}

fn is_valid_feishu_message_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

// ---------------------------------------------------------------------------
// Zero-dependency Protobuf wire codec for Feishu `pbbp2` (`Frame` & `Header`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pbbp2Header {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pbbp2Frame {
    pub seq_id: u64,
    pub log_id: u64,
    pub service: i32,
    pub method: i32,
    pub headers: Vec<Pbbp2Header>,
    pub payload_encoding: String,
    pub payload_type: String,
    pub payload: Vec<u8>,
    pub log_id_new: String,
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn decode_varint(buf: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *cursor < buf.len() {
        let b = buf[*cursor];
        *cursor += 1;
        if shift >= 64 {
            return Err("protobuf varint overflow".into());
        }
        result |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("truncated protobuf varint".into())
}

fn encode_len_delimited(field_num: u32, data: &[u8], out: &mut Vec<u8>) {
    encode_varint((u64::from(field_num) << 3) | 2, out);
    encode_varint(data.len() as u64, out);
    out.extend_from_slice(data);
}

fn decode_len_delimited<'a>(buf: &'a [u8], cursor: &mut usize) -> Result<&'a [u8], String> {
    let len = usize::try_from(decode_varint(buf, cursor)?)
        .map_err(|_| "protobuf length overflow".to_owned())?;
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| "protobuf slice end overflow".to_owned())?;
    if end > buf.len() {
        return Err("truncated protobuf length-delimited field".into());
    }
    let slice = &buf[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn skip_wire_field(buf: &[u8], cursor: &mut usize, wire_type: u64) -> Result<(), String> {
    match wire_type {
        0 => {
            let _ = decode_varint(buf, cursor)?;
            Ok(())
        }
        1 => {
            if *cursor + 8 > buf.len() {
                return Err("truncated fixed64".into());
            }
            *cursor += 8;
            Ok(())
        }
        2 => {
            let _ = decode_len_delimited(buf, cursor)?;
            Ok(())
        }
        5 => {
            if *cursor + 4 > buf.len() {
                return Err("truncated fixed32".into());
            }
            *cursor += 4;
            Ok(())
        }
        other => Err(format!("unsupported protobuf wire type {other}")),
    }
}

impl Pbbp2Header {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.key.len() + self.value.len() + 8);
        if !self.key.is_empty() {
            encode_len_delimited(1, self.key.as_bytes(), &mut out);
        }
        if !self.value.is_empty() {
            encode_len_delimited(2, self.value.as_bytes(), &mut out);
        }
        out
    }

    fn decode(buf: &[u8]) -> Result<Self, String> {
        let mut cursor = 0usize;
        let mut key = String::new();
        let mut value = String::new();
        while cursor < buf.len() {
            let tag = decode_varint(buf, &mut cursor)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x07;
            match (field_num, wire_type) {
                (1, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    key = String::from_utf8_lossy(slice).into_owned();
                }
                (2, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    value = String::from_utf8_lossy(slice).into_owned();
                }
                _ => skip_wire_field(buf, &mut cursor, wire_type)?,
            }
        }
        Ok(Self { key, value })
    }
}

impl Pbbp2Frame {
    #[must_use]
    pub fn header(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.key == key)
            .map(|h| h.value.as_str())
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 64);
        // Feishu `pbbp2.Frame` is proto2 with `required uint64 SeqID = 1`, `required uint64 LogID = 2`,
        // `required int32 service = 3`, `required int32 method = 4`: ALWAYS emit these 4 fields
        // even when their value is 0 (P1 #18).
        encode_varint(1 << 3, &mut out);
        encode_varint(self.seq_id, &mut out);
        encode_varint(2 << 3, &mut out);
        encode_varint(self.log_id, &mut out);
        encode_varint(3 << 3, &mut out);
        encode_varint(self.service as i64 as u64, &mut out);
        encode_varint(4 << 3, &mut out);
        encode_varint(self.method as i64 as u64, &mut out);
        for hdr in &self.headers {
            let encoded = hdr.encode();
            encode_len_delimited(5, &encoded, &mut out);
        }
        if !self.payload_encoding.is_empty() {
            encode_len_delimited(6, self.payload_encoding.as_bytes(), &mut out);
        }
        if !self.payload_type.is_empty() {
            encode_len_delimited(7, self.payload_type.as_bytes(), &mut out);
        }
        if !self.payload.is_empty() {
            encode_len_delimited(8, &self.payload, &mut out);
        }
        if !self.log_id_new.is_empty() {
            encode_len_delimited(9, self.log_id_new.as_bytes(), &mut out);
        }
        out
    }

    pub fn decode(buf: &[u8]) -> Result<Self, String> {
        let mut cursor = 0usize;
        let mut frame = Self::default();
        while cursor < buf.len() {
            let tag = decode_varint(buf, &mut cursor)?;
            let field_num = tag >> 3;
            let wire_type = tag & 0x07;
            match (field_num, wire_type) {
                (1, 0) => frame.seq_id = decode_varint(buf, &mut cursor)?,
                (2, 0) => frame.log_id = decode_varint(buf, &mut cursor)?,
                (3, 0) => frame.service = decode_varint(buf, &mut cursor)? as i32,
                (4, 0) => frame.method = decode_varint(buf, &mut cursor)? as i32,
                (5, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    frame.headers.push(Pbbp2Header::decode(slice)?);
                }
                (6, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    frame.payload_encoding = String::from_utf8_lossy(slice).into_owned();
                }
                (7, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    frame.payload_type = String::from_utf8_lossy(slice).into_owned();
                }
                (8, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    frame.payload = slice.to_vec();
                }
                (9, 2) => {
                    let slice = decode_len_delimited(buf, &mut cursor)?;
                    frame.log_id_new = String::from_utf8_lossy(slice).into_owned();
                }
                _ => skip_wire_field(buf, &mut cursor, wire_type)?,
            }
        }
        Ok(frame)
    }
}

struct FragmentBuffer {
    total: usize,
    parts: Vec<Option<Vec<u8>>>,
    total_bytes: usize,
    created_at: Instant,
}

fn reassemble_fragment(
    buffers: &mut HashMap<String, FragmentBuffer>,
    frame: &Pbbp2Frame,
) -> Option<Vec<u8>> {
    let now = Instant::now();
    buffers.retain(|_, b| now.duration_since(b.created_at) < FRAGMENT_TTL);

    let sum = frame
        .header("sum")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let seq = frame
        .header("seq")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if sum <= 1 {
        return Some(frame.payload.clone());
    }
    let msg_id = frame.header("message_id")?.to_owned();
    if seq >= sum || sum > 32 || frame.payload.len() > MAX_REASSEMBLED_BYTES {
        return None;
    }
    if !buffers.contains_key(&msg_id) && buffers.len() >= MAX_FRAGMENT_BUFFERS {
        return None;
    }
    let entry = buffers
        .entry(msg_id.clone())
        .or_insert_with(|| FragmentBuffer {
            total: sum,
            parts: vec![None; sum],
            total_bytes: 0,
            created_at: now,
        });
    if entry.total != sum {
        return None;
    }
    if entry.parts[seq].is_none() {
        entry.total_bytes = entry.total_bytes.saturating_add(frame.payload.len());
        if entry.total_bytes > MAX_REASSEMBLED_BYTES {
            buffers.remove(&msg_id);
            return None;
        }
        entry.parts[seq] = Some(frame.payload.clone());
    }
    if entry.parts.iter().all(Option::is_some) {
        let completed = buffers.remove(&msg_id)?;
        let mut combined = Vec::with_capacity(completed.total_bytes);
        for part in completed.parts.into_iter().flatten() {
            combined.extend_from_slice(&part);
        }
        Some(combined)
    } else {
        None
    }
}

fn parse_feishu_ws_event(
    val: &Value,
    bot_open_id: Option<&str>,
) -> Option<NormalizedInboundMessage> {
    let event_type = val
        .pointer("/header/event_type")
        .and_then(Value::as_str)
        .unwrap_or("im.message.receive_v1");
    if event_type != "im.message.receive_v1" {
        return None;
    }
    // Skip bot/app self-authored messages.
    if val
        .pointer("/event/sender/sender_type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.eq_ignore_ascii_case("app") || t.eq_ignore_ascii_case("bot"))
    {
        return None;
    }

    let ext_id = val
        .pointer("/header/event_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            val.pointer("/event/message/message_id")
                .and_then(Value::as_str)
                .map(|m| format!("fs_{m}"))
        });

    let mut identities = Vec::new();
    push_unique_identity(
        &mut identities,
        val.pointer("/event/sender/sender_id/open_id")
            .and_then(json_scalar_string),
    );
    push_unique_identity(
        &mut identities,
        val.pointer("/event/sender/sender_id/user_id")
            .and_then(json_scalar_string),
    );
    push_unique_identity(
        &mut identities,
        val.pointer("/event/sender/sender_id/union_id")
            .and_then(json_scalar_string),
    );
    let sender_id = identities.first()?.clone();
    let chat_id = val
        .pointer("/event/message/chat_id")
        .and_then(json_scalar_string);
    let chat_type = val
        .pointer("/event/message/chat_type")
        .and_then(Value::as_str)
        .unwrap_or("p2p");
    let is_group = chat_type.eq_ignore_ascii_case("group");
    let reply_token = val
        .pointer("/event/message/message_id")
        .and_then(json_scalar_string);

    let raw_content = val
        .pointer("/event/message/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut text = if let Ok(inner) = serde_json::from_str::<Value>(raw_content) {
        inner
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or(raw_content)
            .trim()
            .to_owned()
    } else {
        raw_content.trim().to_owned()
    };

    let mentions = val
        .pointer("/event/message/mentions")
        .and_then(Value::as_array);
    let is_mentioned = if !is_group {
        true
    } else if let Some(arr) = mentions {
        if let Some(our_open_id) = bot_open_id {
            arr.iter().any(|m| {
                m.pointer("/id/open_id")
                    .and_then(Value::as_str)
                    .is_some_and(|oid| oid == our_open_id)
            })
        } else {
            !arr.is_empty()
        }
    } else {
        false
    };

    // Strip Feishu `@_user_N` mention placeholders when mentioned in group chat.
    if is_group
        && is_mentioned
        && let Some(arr) = mentions
    {
        for m in arr {
            if let Some(key) = m.get("key").and_then(Value::as_str) {
                let matches_bot = bot_open_id.is_none_or(|our_oid| {
                    m.pointer("/id/open_id")
                        .and_then(Value::as_str)
                        .is_some_and(|oid| oid == our_oid)
                });
                if matches_bot {
                    text = text.replace(key, "").trim().to_owned();
                }
            }
        }
    }
    if text.is_empty() {
        return None;
    }

    Some(NormalizedInboundMessage {
        external_event_id: ext_id,
        sender_id: sender_id.clone(),
        sender_label: sender_id,
        sender_identities: identities,
        chat_id,
        is_group,
        is_mentioned,
        text,
        reply_token,
    })
}

/// Fetches a Feishu/Lark `tenant_access_token` using `app_id` and `app_secret`, caching valid
/// tokens in memory until 120s before expiry (keyed by `(api_base, app_id, secret_hash)`).
fn feishu_token_cache_key(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
) -> (String, String, String) {
    let base = api_base.trim_end_matches('/');
    let trimmed_id = app_id.trim();
    let trimmed_secret = app_secret.trim();
    let secret_hash = hex::encode(Sha256::digest(trimmed_secret.as_bytes()));
    (base.to_owned(), trimmed_id.to_owned(), secret_hash)
}

fn evict_feishu_tenant_token(api_base: &str, app_id: &str, app_secret: &str) {
    let cache_key = feishu_token_cache_key(api_base, app_id, app_secret);
    feishu_token_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&cache_key);
}

fn is_feishu_token_invalid_response(status: u16, raw: &str) -> bool {
    if status == 401 {
        return true;
    }
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("code").and_then(Value::as_i64))
        .is_some_and(|code| matches!(code, 99991663 | 99991661 | 99991668))
}

async fn fetch_feishu_tenant_token(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
    allow_loopback: bool,
) -> Result<String, String> {
    let base = api_base.trim_end_matches('/');
    let trimmed_id = app_id.trim();
    let trimmed_secret = app_secret.trim();
    let cache_key = feishu_token_cache_key(api_base, app_id, app_secret);

    if !allow_loopback
        && let Some((tok, expires_at)) = feishu_token_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&cache_key)
            .cloned()
        && Instant::now() < expires_at
    {
        return Ok(tok);
    }

    let url = format!("{base}/open-apis/auth/v3/tenant_access_token/internal");
    let body = json!({
        "app_id": trimmed_id,
        "app_secret": trimmed_secret,
    })
    .to_string();
    let (status, raw) = http_request_json(
        Method::POST,
        &url,
        Some(body),
        None,
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        allow_loopback,
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "Feishu tenant_access_token HTTP {status}: {}",
            truncate_chars(&redact_inline_secrets(&raw), 140)
        ));
    }
    let val: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("parse Feishu tenant_access_token JSON: {e}"))?;
    if val.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(format!(
            "Feishu tenant_access_token error: {}",
            truncate_chars(&redact_inline_secrets(&raw), 140)
        ));
    }
    let token = val
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Feishu tenant_access_token missing in response".to_owned())?;
    let ttl_secs = val
        .get("expire")
        .and_then(Value::as_u64)
        .unwrap_or(7200)
        .saturating_sub(120)
        .clamp(30, 7200);
    if !allow_loopback {
        let mut cache = feishu_token_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        cache.retain(|_, (_, exp)| Instant::now() < *exp);
        cache.insert(
            cache_key,
            (
                token.clone(),
                Instant::now() + Duration::from_secs(ttl_secs),
            ),
        );
    }
    Ok(token)
}

async fn fetch_feishu_bot_open_id(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
    allow_loopback: bool,
) -> Option<String> {
    let url = format!("{}/open-apis/bot/v3/info", api_base.trim_end_matches('/'));
    for attempt in 0..2 {
        let tenant_token = fetch_feishu_tenant_token(api_base, app_id, app_secret, allow_loopback)
            .await
            .ok()?;
        let auth = format!("Bearer {tenant_token}");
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
        .await
        .ok()?;
        if is_feishu_token_invalid_response(status, &raw) {
            evict_feishu_tenant_token(api_base, app_id, app_secret);
            if attempt == 0 {
                continue;
            }
            return None;
        }
        if !(200..300).contains(&status) {
            return None;
        }
        let val: Value = serde_json::from_str(&raw).ok()?;
        return val
            .pointer("/bot/open_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    None
}

/// Runs a single Feishu/Lark official `pbbp2` outbound WebSocket session until shutdown or error.
pub async fn run_feishu_ws_session(
    bot_service: &BotService,
    bot_id: &BotId,
    connector_id: &BotConnectorId,
    app_id: &str,
    app_secret: &str,
    expected_binding_epoch: i64,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let endpoints = bot_service.connector_endpoints();
    let api_base = endpoints.feishu_api_base.trim_end_matches('/');

    // 1. Discover official WS endpoint via POST /callback/ws/endpoint.
    let endpoint_url = format!("{api_base}/callback/ws/endpoint");
    let body = json!({
        "AppID": app_id.trim(),
        "AppSecret": app_secret.trim(),
    })
    .to_string();
    let ep_fut = http_request_json(
        Method::POST,
        &endpoint_url,
        Some(body),
        None,
        None,
        None,
        DEFAULT_HTTP_TIMEOUT,
        MAX_API_RESPONSE_BYTES,
        endpoints.allow_loopback,
    );
    let (ep_status, ep_raw) = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Feishu ws endpoint discovery interrupted".into());
        }
        r = ep_fut => r?,
    };
    if !(200..300).contains(&ep_status) {
        return Err(format!(
            "Feishu /callback/ws/endpoint HTTP {ep_status}: {}",
            truncate_chars(&redact_inline_secrets(&ep_raw), 140)
        ));
    }
    let ep_json: Value =
        serde_json::from_str(&ep_raw).map_err(|e| format!("parse Feishu ws endpoint JSON: {e}"))?;
    if ep_json.get("code").and_then(Value::as_i64).unwrap_or(-1) != 0 {
        return Err(format!(
            "Feishu ws endpoint rejected credentials: {}",
            truncate_chars(&redact_inline_secrets(&ep_raw), 140)
        ));
    }
    let ws_url = ep_json
        .pointer("/data/URL")
        .and_then(Value::as_str)
        .ok_or_else(|| "Feishu ws endpoint response missing data.URL".to_owned())?
        .to_owned();
    let mut ping_interval_secs = ep_json
        .pointer("/data/ClientConfig/PingInterval")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_PING_INTERVAL_SECS)
        .clamp(5, 300);

    let service_id: i32 = url::Url::parse(&ws_url)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "service_id")
                .and_then(|(_, v)| v.parse::<i32>().ok())
        })
        .unwrap_or(0);

    // Best-effort bot open_id discovery for exact group @mention matching.
    let open_id_fut =
        fetch_feishu_bot_open_id(api_base, app_id, app_secret, endpoints.allow_loopback);
    let bot_open_id = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            None
        }
        r = open_id_fut => r,
    };

    // 2. Connect binary WebSocket.
    let ws_fut = connect_ws_ssrf_safe(&ws_url, endpoints.allow_loopback);
    let mut ws = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                return Ok(());
            }
            return Err("Feishu WS connect interrupted".into());
        }
        r = ws_fut => r?,
    };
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

    let mut fragments: HashMap<String, FragmentBuffer> = HashMap::new();
    let mut ping_seq: u64 = 1;
    let mut last_frame_at = Instant::now();
    let mut ping_timer = tokio::time::interval(Duration::from_secs(ping_interval_secs));
    ping_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume immediate first tick.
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
                let stale_limit = Duration::from_secs(ping_interval_secs.saturating_mul(2).saturating_add(15));
                if last_frame_at.elapsed() >= stale_limit {
                    let _closed = ws.close(None).await;
                    return Err("Feishu WS heartbeat timed out; reconnecting".into());
                }
                let ping_frame = Pbbp2Frame {
                    seq_id: ping_seq,
                    log_id: 0,
                    service: service_id,
                    method: 0,
                    headers: vec![Pbbp2Header {
                        key: "type".into(),
                        value: "ping".into(),
                    }],
                    payload_encoding: String::new(),
                    payload_type: String::new(),
                    payload: Vec::new(),
                    log_id_new: String::new(),
                };
                ping_seq = ping_seq.saturating_add(1);
                ws.send(Message::Binary(ping_frame.encode().into()))
                    .await
                    .map_err(|e| format!("Feishu WS ping send failed: {e}"))?;
            }
            incoming = ws.next() => {
                let Some(frame_res) = incoming else {
                    return Err("Feishu WS stream closed by server".into());
                };
                let ws_msg = frame_res.map_err(|e| format!("Feishu WS read error: {e}"))?;
                last_frame_at = Instant::now();
                match ws_msg {
                    Message::Binary(bin) => {
                        let start = Instant::now();
                        let Ok(frame) = Pbbp2Frame::decode(&bin) else {
                            debug!("ignoring malformed Feishu pbbp2 frame");
                            continue;
                        };
                        match frame.method {
                            0 => {
                                // Control frame (ping / pong).
                                match frame.header("type") {
                                    Some("ping") => {
                                        let pong = Pbbp2Frame {
                                            seq_id: frame.seq_id,
                                            log_id: frame.log_id,
                                            service: frame.service,
                                            method: 0,
                                            headers: vec![Pbbp2Header {
                                                key: "type".into(),
                                                value: "pong".into(),
                                            }],
                                            payload_encoding: String::new(),
                                            payload_type: String::new(),
                                            payload: Vec::new(),
                                            log_id_new: frame.log_id_new.clone(),
                                        };
                                        ws.send(Message::Binary(pong.encode().into()))
                                            .await
                                            .map_err(|e| format!("Feishu WS pong send failed: {e}"))?;
                                    }
                                    Some("pong") => {
                                        if let Ok(cfg) = serde_json::from_slice::<Value>(&frame.payload)
                                            && let Some(next_ping) = cfg
                                                .get("PingInterval")
                                                .and_then(Value::as_u64)
                                                .map(|s| s.clamp(5, 300))
                                            && next_ping != ping_interval_secs
                                        {
                                            ping_interval_secs = next_ping;
                                            ping_timer = tokio::time::interval(Duration::from_secs(
                                                ping_interval_secs,
                                            ));
                                            ping_timer.set_missed_tick_behavior(
                                                tokio::time::MissedTickBehavior::Delay,
                                            );
                                            let _ = ping_timer.tick().await;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            1 => {
                                // Data frame: reassemble fragments if split, immediately ACK (<3s),
                                // then dispatch asynchronously so Bot turns never block the socket.
                                let Some(payload_bytes) = reassemble_fragment(&mut fragments, &frame)
                                else {
                                    continue;
                                };
                                let elapsed_ms = start.elapsed().as_millis().to_string();
                                let mut ack_headers = frame.headers.clone();
                                ack_headers.push(Pbbp2Header {
                                    key: "biz_rt".into(),
                                    value: elapsed_ms,
                                });
                                let ack = Pbbp2Frame {
                                    seq_id: frame.seq_id,
                                    log_id: frame.log_id,
                                    service: frame.service,
                                    method: 1,
                                    headers: ack_headers,
                                    payload_encoding: frame.payload_encoding.clone(),
                                    payload_type: frame.payload_type.clone(),
                                    payload: br#"{"code":200}"#.to_vec(),
                                    log_id_new: frame.log_id_new.clone(),
                                };
                                ws.send(Message::Binary(ack.encode().into()))
                                    .await
                                    .map_err(|e| format!("Feishu WS ACK send failed: {e}"))?;

                                if let Ok(ev_json) = serde_json::from_slice::<Value>(&payload_bytes)
                                    && let Some(msg) =
                                        parse_feishu_ws_event(&ev_json, bot_open_id.as_deref())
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
                                                debug!(%err, "Feishu WS connector became stale/disabled/archived; stopping session");
                                                let _sent = stop_tx.send(true);
                                            }
                                            Err(super::super::BotError::NotFound(_)) => {
                                                debug!("Feishu WS connector deleted; stopping session");
                                                let _sent = stop_tx.send(true);
                                            }
                                            Err(err) => {
                                                debug!(%err, "Feishu WS inbound dispatch error");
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
                        return Err("Feishu WS received close frame".into());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Sends an outbound text message via Feishu / Lark OpenAPI (`im/v1/messages` or message reply).
#[allow(clippy::too_many_arguments)]
pub async fn send_feishu_openapi_message(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
    target_id: &str,
    text: &str,
    reply_message_id: Option<&str>,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let content_str = json!({ "text": text }).to_string();

    let (url, body) =
        if let Some(msg_id) = reply_message_id.map(str::trim).filter(|s| !s.is_empty()) {
            if !is_valid_feishu_message_id(msg_id) {
                return Err("invalid Feishu reply_message_id format".into());
            }
            (
                format!(
                    "{}/open-apis/im/v1/messages/{msg_id}/reply",
                    api_base.trim_end_matches('/')
                ),
                json!({
                    "msg_type": "text",
                    "content": content_str,
                })
                .to_string(),
            )
        } else {
            let trimmed = target_id.trim();
            if trimmed.is_empty() {
                return Err("Feishu OpenAPI outbound requires chat_id / open_id target".into());
            }
            let receive_id_type = if trimmed.starts_with("ou_") {
                "open_id"
            } else {
                "chat_id"
            };
            (
                format!(
                    "{}/open-apis/im/v1/messages?receive_id_type={receive_id_type}",
                    api_base.trim_end_matches('/')
                ),
                json!({
                    "receive_id": trimmed,
                    "msg_type": "text",
                    "content": content_str,
                })
                .to_string(),
            )
        };

    for attempt in 0..2 {
        let token = fetch_feishu_tenant_token(api_base, app_id, app_secret, allow_loopback).await?;
        let auth = format!("Bearer {token}");
        let (status, raw) = http_request_json(
            Method::POST,
            &url,
            Some(body.clone()),
            Some(&auth),
            None,
            None,
            DEFAULT_HTTP_TIMEOUT,
            MAX_API_RESPONSE_BYTES,
            allow_loopback,
        )
        .await?;
        if is_feishu_token_invalid_response(status, &raw) {
            evict_feishu_tenant_token(api_base, app_id, app_secret);
            if attempt == 0 {
                continue;
            }
        }
        let safe_preview = truncate_chars(&redact_inline_secrets(&raw), 160);
        if (200..300).contains(&status)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && let Some(code) = val.get("code").and_then(Value::as_i64)
            && code != 0
        {
            return Err(format!("Feishu OpenAPI error code {code}: {safe_preview}"));
        }
        return Ok((status, safe_preview));
    }
    Err("Feishu OpenAPI send failed after token refresh retry".into())
}

/// Probes Feishu/Lark credentials via `tenant_access_token` (used by `bot.connector.test` when no
/// `chat_target` is configured).
pub async fn probe_feishu_credentials(
    api_base: &str,
    app_id: &str,
    app_secret: &str,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    // Always force a live token exchange during explicit credential probes.
    evict_feishu_tenant_token(api_base, app_id, app_secret);
    let _tok = fetch_feishu_tenant_token(api_base, app_id, app_secret, allow_loopback).await?;
    Ok((200, "Feishu tenant_access_token verified".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pbbp2_frame_encode_decode_roundtrip_and_fragment_reassembly() {
        let frame = Pbbp2Frame {
            seq_id: 42,
            log_id: 9001,
            service: 33554678,
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "type".into(),
                    value: "event".into(),
                },
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "msg_abc".into(),
                },
            ],
            payload_encoding: "json".into(),
            payload_type: "event".into(),
            payload: br#"{"ok":true}"#.to_vec(),
            log_id_new: "log_new_1".into(),
        };
        let bytes = frame.encode();
        let decoded = Pbbp2Frame::decode(&bytes).expect("decode pbbp2 frame");
        assert_eq!(decoded, frame);

        // P1 #18: proto2 required fields (`seq_id`, `log_id`, `service`, `method`) MUST be emitted
        // even when their value is 0 (e.g., ping/pong control frames with log_id=0, method=0).
        let zero_ping = Pbbp2Frame {
            seq_id: 0,
            log_id: 0,
            service: 0,
            method: 0,
            headers: vec![Pbbp2Header {
                key: "type".into(),
                value: "ping".into(),
            }],
            payload_encoding: String::new(),
            payload_type: String::new(),
            payload: Vec::new(),
            log_id_new: String::new(),
        };
        let ping_bytes = zero_ping.encode();
        assert!(
            ping_bytes.starts_with(&[0x08, 0x00, 0x10, 0x00, 0x18, 0x00, 0x20, 0x00]),
            "proto2 required 0-value fields must be present on wire: {ping_bytes:?}"
        );
        assert_eq!(Pbbp2Frame::decode(&ping_bytes).unwrap(), zero_ping);

        // P1 #13: reply_message_id path traversal validation.
        assert!(is_valid_feishu_message_id(
            "om_dc13264520392913993dd051dba21dcf"
        ));
        assert!(!is_valid_feishu_message_id("../chats/oc_other"));
        assert!(!is_valid_feishu_message_id("om_123?foo=bar"));

        // Multi-part fragment reassembly (`sum = 2`, `seq = 1` arriving before `seq = 0`).
        let mut buffers = HashMap::new();
        let part1 = Pbbp2Frame {
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "m1".into(),
                },
                Pbbp2Header {
                    key: "sum".into(),
                    value: "2".into(),
                },
                Pbbp2Header {
                    key: "seq".into(),
                    value: "1".into(),
                },
            ],
            payload: b"world".to_vec(),
            ..Pbbp2Frame::default()
        };
        let part0 = Pbbp2Frame {
            method: 1,
            headers: vec![
                Pbbp2Header {
                    key: "message_id".into(),
                    value: "m1".into(),
                },
                Pbbp2Header {
                    key: "sum".into(),
                    value: "2".into(),
                },
                Pbbp2Header {
                    key: "seq".into(),
                    value: "0".into(),
                },
            ],
            payload: b"hello ".to_vec(),
            ..Pbbp2Frame::default()
        };
        assert!(reassemble_fragment(&mut buffers, &part1).is_none());
        let full = reassemble_fragment(&mut buffers, &part0).expect("reassembled payload");
        assert_eq!(full, b"hello world");
    }

    #[test]
    fn feishu_event_parser_enforces_bot_mention_and_strips_placeholder() {
        let ev = json!({
            "header": { "event_id": "ev_1", "event_type": "im.message.receive_v1" },
            "event": {
                "sender": { "sender_type": "user", "sender_id": { "open_id": "ou_alice" } },
                "message": {
                    "message_id": "om_1",
                    "chat_id": "oc_grp1",
                    "chat_type": "group",
                    "content": "{\"text\":\"@_user_1 检查发布流水线\"}",
                    "mentions": [
                        { "key": "@_user_1", "id": { "open_id": "ou_bot_self" } }
                    ]
                }
            }
        });
        let parsed = parse_feishu_ws_event(&ev, Some("ou_bot_self")).unwrap();
        assert!(parsed.is_group);
        assert!(parsed.is_mentioned);
        assert_eq!(parsed.text, "检查发布流水线");

        // Mentioning someone else in the group marks is_mentioned = false.
        let parsed_other = parse_feishu_ws_event(&ev, Some("ou_different_bot")).unwrap();
        assert!(parsed_other.is_group);
        assert!(!parsed_other.is_mentioned);
    }
}
