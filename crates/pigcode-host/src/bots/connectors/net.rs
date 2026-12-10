//! SSRF-safe HTTP/HTTPS and WebSocket transport helpers for Pigcode Bot Connectors.
//!
//! Security guarantees:
//! - DNS pre-resolution with strict IP validation rejecting loopback, private (RFC 1918 / ULA),
//!   link-local (cloud metadata `169.254.169.254` / `fe80::/10`), CGNAT, multicast, unspecified,
//!   and IPv4-mapped IPv6 bypasses (unless explicitly enabled in unit/E2E loopback test mode).
//! - Direct `TcpStream::connect(validated_socket_addr)` pinning the resolved IP while passing the
//!   original hostname in HTTP `Host` and TLS SNI (`ServerName`) — eliminating DNS-rebinding TOCTOU.
//! - Mandatory HTTPS (`https://` / `wss://`) whenever sending Bearer/Bot auth tokens or opening
//!   outbound IM WebSockets (except explicit loopback test mode).
//! - Bounded response reads via `http_body_util::Limited` preventing OOM from hostile endpoints.
//! - Automatic secret redaction on error previews via [`crate::bots::policy::redact_inline_secrets`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Once};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::header::{AUTHORIZATION, CONTENT_TYPE};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};

use super::super::BotError;
use super::super::policy::redact_inline_secrets;

pub const DEFAULT_HTTP_TIMEOUT: Duration = Duration::from_secs(10);
pub const MAX_WEBHOOK_RESPONSE_BYTES: usize = 64 * 1024;
pub const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_WS_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Configurable API base endpoints for Tier-1 outbound drivers (defaults to official cloud
/// endpoints; overridable per-`BotService` instance in tests without global env races).
#[derive(Debug, Clone)]
pub struct ConnectorDriverEndpoints {
    pub telegram_api_base: String,
    pub feishu_api_base: String,
    pub slack_api_base: String,
    pub discord_api_base: String,
    pub allow_loopback: bool,
}

impl Default for ConnectorDriverEndpoints {
    fn default() -> Self {
        Self {
            telegram_api_base: "https://api.telegram.org".to_owned(),
            feishu_api_base: "https://open.feishu.cn".to_owned(),
            slack_api_base: "https://slack.com/api".to_owned(),
            discord_api_base: "https://discord.com/api/v10".to_owned(),
            allow_loopback: false,
        }
    }
}

impl ConnectorDriverEndpoints {
    /// Creates an endpoints configuration allowing loopback HTTP/WS targets for local E2E tests.
    #[must_use]
    pub fn loopback_enabled() -> Self {
        Self {
            allow_loopback: true,
            ..Self::default()
        }
    }
}

fn ensure_rustls_ring_provider() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _installed = rustls::crypto::ring::default_provider().install_default();
    });
}

fn build_tls_client_config() -> Arc<rustls::ClientConfig> {
    ensure_rustls_ring_provider();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// Computes RFC 2104 HMAC-SHA256 and encodes the 32-byte tag as lowercase hexadecimal.
#[must_use]
pub fn hmac_sha256_hex(secret: &[u8], payload: &[u8]) -> String {
    const BLOCK_SIZE: usize = 64;
    let mut key_block = [0u8; BLOCK_SIZE];
    if secret.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(secret);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for idx in 0..BLOCK_SIZE {
        ipad[idx] ^= key_block[idx];
        opad[idx] ^= key_block[idx];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(payload);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    hex::encode(outer.finalize())
}

#[must_use]
pub fn ct_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[must_use]
pub fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in raw.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Splits long outbound text cleanly into chunks of at most `max_chars` Unicode scalar values,
/// preferring newline boundaries when available so Telegram (4096) and Discord (2000) never
/// reject long Bot replies with HTTP 400.
#[must_use]
pub fn chunk_text_by_chars(text: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || text.is_empty() {
        return vec![text.to_owned()];
    }
    if text.chars().count() <= max_chars {
        return vec![text.to_owned()];
    }
    let mut chunks = Vec::new();
    let mut remaining = text;
    while !remaining.is_empty() {
        let mut split_byte = remaining.len();
        let mut last_newline_byte: Option<usize> = None;
        for (char_count, (byte_idx, ch)) in remaining.char_indices().enumerate() {
            if char_count == max_chars {
                split_byte = byte_idx;
                break;
            }
            if ch == '\n' && char_count >= max_chars / 2 {
                last_newline_byte = Some(byte_idx + ch.len_utf8());
            }
        }
        if split_byte < remaining.len()
            && let Some(nl_byte) = last_newline_byte
            && nl_byte > 0
            && nl_byte <= split_byte
        {
            split_byte = nl_byte;
        }
        let (head, tail) = remaining.split_at(split_byte);
        chunks.push(head.to_owned());
        remaining = tail;
    }
    chunks
}

/// Validates a Telegram Bot API token (`^\d+:[A-Za-z0-9_-]{20,}$`) to prevent URL path injection.
pub fn validate_telegram_token(token: &str) -> Result<(), BotError> {
    let trimmed = token.trim();
    let Some((bot_id_part, secret_part)) = trimmed.split_once(':') else {
        return Err(BotError::InvalidInput(
            "Telegram botToken must match `<digits>:<secret>` format".into(),
        ));
    };
    if bot_id_part.is_empty()
        || bot_id_part.len() > 20
        || !bot_id_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(BotError::InvalidInput(
            "Telegram botToken numeric prefix is invalid".into(),
        ));
    }
    if secret_part.len() < 20
        || secret_part.len() > 128
        || !secret_part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(BotError::InvalidInput(
            "Telegram botToken secret segment contains invalid characters".into(),
        ));
    }
    Ok(())
}

/// Validates syntax of an outbound webhook URL at configuration time.
pub fn validate_outbound_url(raw: &str) -> Result<String, BotError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BotError::InvalidInput(
            "outboundUrl must not be empty".into(),
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|err| BotError::InvalidInput(format!("invalid outboundUrl: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(BotError::InvalidInput(
            "outboundUrl must use http:// or https://".into(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(BotError::InvalidInput(
            "outboundUrl must include a host".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn is_forbidden_v4(ip: Ipv4Addr, allow_loopback: bool) -> bool {
    if ip.is_loopback() {
        return !allow_loopback;
    }
    let [a, b, c, _] = ip.octets();
    // 0.0.0.0/8 (this network / unspecified)
    if a == 0 {
        return true;
    }
    // RFC 1918 private ranges: 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
    if ip.is_private() {
        return true;
    }
    // Link-local / cloud metadata (169.254.0.0/16)
    if ip.is_link_local() {
        return true;
    }
    // Shared CGNAT (100.64.0.0/10)
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    // IETF protocol assignments (192.0.0.0/24), TEST-NET-1 (192.0.2.0/24)
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return true;
    }
    // Benchmarking (198.18.0.0/15), TEST-NET-2 (198.51.100.0/24), TEST-NET-3 (203.0.113.0/24)
    if (a == 198 && (b == 18 || b == 19))
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
    {
        return true;
    }
    // Multicast (224.0.0.0/4), reserved (240.0.0.0/4), broadcast (255.255.255.255)
    ip.is_multicast() || ip.is_broadcast() || a >= 240
}

fn is_forbidden_v6(ip: Ipv6Addr, allow_loopback: bool) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_forbidden_v4(mapped, allow_loopback);
    }
    if ip.is_loopback() {
        return !allow_loopback;
    }
    if ip.is_unspecified() || ip.is_multicast() {
        return true;
    }
    let segs = ip.segments();
    let seg0 = segs[0];
    // IPv4-compatible IPv6 (::/96, deprecated RFC 4291 — e.g. ::127.0.0.1 / ::169.254.169.254)
    if segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0
    {
        return true;
    }
    // SIIT IPv4-translated (::ffff:0:0:0/96, RFC 2765)
    if segs[0] == 0
        && segs[1] == 0
        && segs[2] == 0
        && segs[3] == 0
        && segs[4] == 0xffff
        && segs[5] == 0
    {
        return true;
    }
    // NAT64 well-known prefix (64:ff9b::/96, RFC 6052) and local-use (64:ff9b:1::/48, RFC 8215)
    if seg0 == 0x0064 && segs[1] == 0xff9b {
        if segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
            return true;
        }
        if segs[2] == 0x0001 {
            return true;
        }
    }
    // Discard-Only Address Block (0100::/64, RFC 6666)
    if seg0 == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0 {
        return true;
    }
    // 6to4 (2002::/16, RFC 3056) — embeds arbitrary IPv4 addresses
    if seg0 == 0x2002 {
        return true;
    }
    // Teredo tunneling (2001::/32, RFC 4380)
    if seg0 == 0x2001 && segs[1] == 0x0000 {
        return true;
    }
    // Unique local (fc00::/7)
    if (seg0 & 0xfe00) == 0xfc00 {
        return true;
    }
    // Link-local unicast (fe80::/10)
    if (seg0 & 0xffc0) == 0xfe80 {
        return true;
    }
    // Site-local deprecated (fec0::/10)
    if (seg0 & 0xffc0) == 0xfec0 {
        return true;
    }
    // Documentation (2001:db8::/32)
    if seg0 == 0x2001 && segs[1] == 0x0db8 {
        return true;
    }
    false
}

/// Returns `true` when `ip` targets a loopback, private, link-local, metadata, or reserved network
/// blocked by Pigcode's outbound SSRF policy.
#[must_use]
pub fn is_forbidden_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_v4(v4, allow_loopback),
        IpAddr::V6(v6) => is_forbidden_v6(v6, allow_loopback),
    }
}

/// Resolves `(host, port)` with a bounded timeout and validates EVERY resolved address against
/// the SSRF policy before returning all pinned `SocketAddr` candidates for direct TCP connection.
pub async fn resolve_ssrf_safe_addrs(
    host: &str,
    port: u16,
    allow_loopback: bool,
    dns_timeout: Duration,
) -> Result<Vec<SocketAddr>, String> {
    let bare_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare_host.parse::<IpAddr>() {
        if is_forbidden_ip(ip, allow_loopback) {
            return Err(format!(
                "outbound target `{bare_host}` blocked by SSRF policy (private/loopback/metadata IP)"
            ));
        }
        return Ok(vec![SocketAddr::new(ip, port)]);
    }

    // Normalize trailing FQDN dot (`metadata.google.internal.` / `localhost.`) before matching.
    let lower_host = bare_host.trim_end_matches('.').to_ascii_lowercase();
    if !allow_loopback
        && (lower_host == "localhost"
            || lower_host.ends_with(".localhost")
            || lower_host.ends_with(".local")
            || lower_host == "metadata.google.internal")
    {
        return Err(format!(
            "outbound host `{bare_host}` blocked by SSRF policy"
        ));
    }

    let addrs: Vec<SocketAddr> = timeout(dns_timeout, tokio::net::lookup_host((bare_host, port)))
        .await
        .map_err(|_| {
            format!(
                "DNS resolution timed out for `{bare_host}` after {}s",
                dns_timeout.as_secs()
            )
        })?
        .map_err(|err| format!("DNS resolution failed for `{bare_host}`: {err}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("DNS returned no addresses for `{bare_host}`"));
    }
    for addr in &addrs {
        if is_forbidden_ip(addr.ip(), allow_loopback) {
            return Err(format!(
                "outbound host `{bare_host}` resolved to blocked IP `{}` (SSRF policy)",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

/// Resolves `(host, port)` and validates EVERY resolved address against the SSRF policy before
/// returning a pinned `SocketAddr` for direct TCP connection (eliminating DNS rebinding TOCTOU).
pub async fn resolve_ssrf_safe_addr(
    host: &str,
    port: u16,
    allow_loopback: bool,
) -> Result<SocketAddr, String> {
    let addrs = resolve_ssrf_safe_addrs(host, port, allow_loopback, DEFAULT_HTTP_TIMEOUT).await?;
    Ok(addrs[0])
}

async fn connect_tcp_any(addrs: &[SocketAddr]) -> Result<TcpStream, String> {
    let mut last_err: Option<String> = None;
    for &addr in addrs {
        match TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(format!("connect {addr}: {err}")),
        }
    }
    Err(last_err.unwrap_or_else(|| "no valid target addresses to connect".to_owned()))
}

/// Executes an SSRF-safe HTTP/HTTPS JSON request (GET or POST), returning `(status, body_string)`
/// with bounded response size and automatic secret redaction on error strings.
#[allow(clippy::too_many_arguments)]
pub async fn http_request_json(
    method: Method,
    target_url: &str,
    body_json: Option<String>,
    auth_header: Option<&str>,
    signature_secret: Option<&str>,
    idempotency_key: Option<&str>,
    req_timeout: Duration,
    max_response_bytes: usize,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let parsed = url::Url::parse(target_url).map_err(|e| format!("invalid url: {e}"))?;
    let is_tls = match parsed.scheme() {
        "https" => true,
        "http" => {
            if auth_header.is_some() && !allow_loopback {
                return Err(
                    "refusing to transmit Authorization credentials over plaintext http://".into(),
                );
            }
            false
        }
        other => return Err(format!("unsupported scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "missing host".to_owned())?
        .to_owned();
    let bare_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "missing port".to_owned())?;
    let path_and_query = match parsed.query() {
        Some(q) => format!("{}?{q}", parsed.path()),
        None => parsed.path().to_owned(),
    };
    let host_header = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };

    let body_bytes = body_json.unwrap_or_default();
    let mut req_builder = Request::builder()
        .method(method)
        .uri(path_and_query)
        .header("host", host_header)
        .header("user-agent", "pigcode-host-bot-connector/2.0");
    if !body_bytes.is_empty() {
        req_builder = req_builder.header(CONTENT_TYPE, "application/json; charset=utf-8");
    }
    if let Some(auth) = auth_header {
        req_builder = req_builder.header(AUTHORIZATION, auth);
    }
    if let Some(sec) = signature_secret {
        let ts = chrono::Utc::now().timestamp().to_string();
        let mut signed_payload = Vec::with_capacity(ts.len() + 1 + body_bytes.len());
        signed_payload.extend_from_slice(ts.as_bytes());
        signed_payload.push(b'.');
        signed_payload.extend_from_slice(body_bytes.as_bytes());
        let sig = hmac_sha256_hex(sec.as_bytes(), &signed_payload);
        req_builder = req_builder
            .header("x-pigcode-timestamp", ts)
            .header("x-pigcode-signature-256", format!("sha256={sig}"));
    }
    if let Some(idem) = idempotency_key {
        req_builder = req_builder.header("idempotency-key", idem);
    }
    let request = req_builder
        .body(Full::new(Bytes::from(body_bytes)))
        .map_err(|e| format!("build http request: {e}"))?;

    let inner: Result<(u16, String), String> = timeout(req_timeout, async move {
        let validated_addrs =
            resolve_ssrf_safe_addrs(&bare_host, port, allow_loopback, req_timeout).await?;
        let stream = connect_tcp_any(&validated_addrs).await?;
        if is_tls {
            let tls_cfg = build_tls_client_config();
            let connector = TlsConnector::from(tls_cfg);
            let server_name = rustls::pki_types::ServerName::try_from(bare_host.clone())
                .map_err(|e| format!("invalid TLS server name `{bare_host}`: {e}"))?;
            let tls_stream = connector
                .connect(server_name, stream)
                .await
                .map_err(|e| format!("TLS handshake failed: {e}"))?;
            let (mut sender, conn) =
                hyper::client::conn::http1::handshake(TokioIo::new(tls_stream))
                    .await
                    .map_err(|e| format!("HTTP handshake failed: {e}"))?;
            drop(tokio::spawn(async move {
                if let Err(err) = conn.await {
                    tracing::debug!(%err, "outbound HTTPS connection closed");
                }
            }));
            let resp = sender
                .send_request(request)
                .await
                .map_err(|e| format!("send HTTPS request: {e}"))?;
            let status = resp.status().as_u16();
            let bytes = Limited::new(resp.into_body(), max_response_bytes)
                .collect()
                .await
                .map_err(|e| format!("read HTTPS response: {e}"))?
                .to_bytes();
            Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
        } else {
            let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|e| format!("HTTP handshake failed: {e}"))?;
            drop(tokio::spawn(async move {
                if let Err(err) = conn.await {
                    tracing::debug!(%err, "outbound HTTP connection closed");
                }
            }));
            let resp = sender
                .send_request(request)
                .await
                .map_err(|e| format!("send HTTP request: {e}"))?;
            let status = resp.status().as_u16();
            let bytes = Limited::new(resp.into_body(), max_response_bytes)
                .collect()
                .await
                .map_err(|e| format!("read HTTP response: {e}"))?
                .to_bytes();
            Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
        }
    })
    .await
    .map_err(|_| {
        format!(
            "outbound HTTP request timed out after {}s",
            req_timeout.as_secs()
        )
    })?;
    inner.map_err(|err| redact_inline_secrets(&err))
}

/// Convenience wrapper for outbound webhook/connector POST JSON calls with bounded 64 KiB response
/// preview and automatic secret redaction.
pub async fn post_json_webhook(
    target_url: &str,
    body_json: String,
    bearer_token: Option<&str>,
    signature_secret: Option<&str>,
    idempotency_key: Option<&str>,
    allow_loopback: bool,
) -> Result<(u16, String), String> {
    let auth = bearer_token.map(|tok| format!("Bearer {tok}"));
    let (status, raw) = http_request_json(
        Method::POST,
        target_url,
        Some(body_json),
        auth.as_deref(),
        signature_secret,
        idempotency_key,
        DEFAULT_HTTP_TIMEOUT,
        MAX_WEBHOOK_RESPONSE_BYTES,
        allow_loopback,
    )
    .await?;
    let safe_preview = truncate_chars(&redact_inline_secrets(&raw), 160);
    Ok((status, safe_preview))
}

/// Connects an outbound WebSocket (`wss://`, or `ws://` only when `allow_loopback == true`)
/// through an SSRF-checked pinned `SocketAddr` with bounded frame/message sizes.
pub async fn connect_ws_ssrf_safe(
    ws_url: &str,
    allow_loopback: bool,
) -> Result<WebSocketStream<MaybeTlsStream<TcpStream>>, String> {
    let parsed = url::Url::parse(ws_url).map_err(|e| format!("invalid websocket url: {e}"))?;
    let is_tls = match parsed.scheme() {
        "wss" => true,
        "ws" => {
            if !allow_loopback {
                return Err("outbound IM WebSocket requires wss://".into());
            }
            false
        }
        other => return Err(format!("unsupported websocket scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "missing websocket host".to_owned())?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "missing websocket port".to_owned())?;

    let validated_addrs =
        resolve_ssrf_safe_addrs(&host, port, allow_loopback, Duration::from_secs(15)).await?;
    let tcp = timeout(Duration::from_secs(15), connect_tcp_any(&validated_addrs))
        .await
        .map_err(|_| "WebSocket TCP connect timed out".to_owned())?
        .map_err(|e| format!("WebSocket TCP connect failed: {e}"))?;
    let _nodelay = tcp.set_nodelay(true);

    let ws_config = WebSocketConfig::default()
        .max_frame_size(Some(MAX_WS_FRAME_BYTES))
        .max_message_size(Some(MAX_WS_FRAME_BYTES));
    let connector = if is_tls {
        Some(Connector::Rustls(build_tls_client_config()))
    } else {
        Some(Connector::Plain)
    };
    let (ws, _resp) = timeout(
        Duration::from_secs(15),
        client_async_tls_with_config(ws_url, tcp, Some(ws_config), connector),
    )
    .await
    .map_err(|_| "WebSocket handshake timed out".to_owned())?
    .map_err(|e| redact_inline_secrets(&format!("WebSocket handshake failed: {e}")))?;

    Ok(ws)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_ip_filter_blocks_private_loopback_metadata_and_v4_mapped_v6() {
        for blocked in [
            "127.0.0.1",
            "127.0.0.2",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.5",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "::127.0.0.1",
            "::ffff:0:127.0.0.1",
            "2002:7f00:0001::1",
            "2001:0::1",
            "0100::1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(
                is_forbidden_ip(ip, false),
                "IP {blocked} must be blocked in default SSRF mode"
            );
        }

        // Loopback test mode allows ONLY loopback while still blocking metadata & private LANs!
        assert!(!is_forbidden_ip("127.0.0.1".parse().unwrap(), true));
        assert!(!is_forbidden_ip("::1".parse().unwrap(), true));
        assert!(is_forbidden_ip("169.254.169.254".parse().unwrap(), true));
        assert!(is_forbidden_ip("10.0.0.1".parse().unwrap(), true));
        assert!(is_forbidden_ip("192.168.1.1".parse().unwrap(), true));

        // Public IPs are allowed.
        assert!(!is_forbidden_ip("1.1.1.1".parse().unwrap(), false));
        assert!(!is_forbidden_ip("149.154.167.220".parse().unwrap(), false));

        // P1 #15: chunk_text_by_chars splits long replies on char/newline boundaries.
        let long_msg = format!("{}\n{}", "a".repeat(2500), "b".repeat(2500));
        let chunks = chunk_text_by_chars(&long_msg, 2000);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|c| c.chars().count() <= 2000));
        assert_eq!(chunks.concat(), long_msg);
    }

    #[test]
    fn telegram_token_validator_enforces_strict_format() {
        assert!(validate_telegram_token("123456789:AAH_valid-token_0123456789abcdef").is_ok());
        assert!(validate_telegram_token("notnumeric:AAH_valid-token_0123456789abcdef").is_err());
        assert!(validate_telegram_token("123456789:short").is_err());
        assert!(validate_telegram_token("123456789:AAH_valid/../../sendMessage?x=1").is_err());
        assert!(validate_telegram_token("123456789:AAH_valid token with space12345").is_err());
    }

    #[test]
    fn hmac_sha256_matches_rfc4231_test_vector_2() {
        let tag = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            tag,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
