//! Additive SQLite v1 persistence for Bot external IM & Webhook connectors
//! (`bot_connectors`, `bot_connector_events`).
//!
//! Keeps `PRAGMA user_version = 1` unchanged and stores signing secrets / bot tokens strictly
//! sealed (`local:v1:` AES-256-GCM via `MasterKey`).

use std::collections::HashMap;

use chrono::{Duration as ChronoDuration, SecondsFormat, Utc};
use pigcode_protocol::{
    BotConnectorConnectionState, BotConnectorDirection, BotConnectorEventId,
    BotConnectorEventStatus, BotConnectorEventSummary, BotConnectorId, BotConnectorKind,
    BotConnectorPairingStatus, BotConnectorPairingSummary, BotConnectorSummary,
    BotConnectorTransport, BotId, BotItemId, BotItemQuestion, BotItemStatus, BotItemSummary,
    HostId, RunId, ThreadId,
};
use rand::Rng;
use rand::rngs::OsRng;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};

use crate::crypto::MasterKey;

use super::{StorageError, StorageHandle, now_utc_iso8601};

/// 32-character unambiguous alphabet for 8-digit DM pairing codes (excludes `0`, `O`, `1`, `I`).
pub const PAIRING_CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Length of generated DM pairing codes.
pub const PAIRING_CODE_LEN: usize = 8;

/// Maximum concurrent pending DM pairing requests per connector.
pub const MAX_PENDING_PAIRINGS_PER_CONNECTOR: usize = 3;

/// Pending DM pairing request TTL in seconds (1 hour).
pub const PAIRING_TTL_SECS: i64 = 3_600;

/// Maximum failed pairing attempts before a 1-hour sender lockout.
pub const MAX_PAIRING_FAILURES: i64 = 5;

/// Sender lockout duration after repeated pairing failures (1 hour).
pub const PAIRING_LOCKOUT_SECS: i64 = 3_600;

/// Default inbound connector event deduplication / ledger retention window (7 days).
pub const CONNECTOR_EVENT_RETENTION_DAYS: i64 = 7;

/// Additive DDL invoked from `ensure_bots_schema` without bumping `PRAGMA user_version`.
pub const BOT_CONNECTORS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_connectors (
    id                    TEXT PRIMARY KEY,
    bot_id                TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    kind                  TEXT NOT NULL CHECK (kind IN (
                              'webhook', 'telegram', 'feishu', 'slack', 'discord'
                          )),
    detail_kind           TEXT,
    transport             TEXT NOT NULL DEFAULT 'outbound',
    name                  TEXT NOT NULL,
    enabled               INTEGER NOT NULL DEFAULT 1,
    route_token           TEXT NOT NULL UNIQUE,
    outbound_url          TEXT,
    outbound_url_sealed   TEXT,
    outbound_url_preview  TEXT,
    outbound_url_hash     TEXT,
    app_id                TEXT,
    app_secret_sealed     TEXT,
    app_token_sealed      TEXT,
    chat_target           TEXT,
    allowed_senders_json  TEXT NOT NULL DEFAULT '[]',
    group_mention_only    INTEGER NOT NULL DEFAULT 1,
    signing_secret_sealed TEXT,
    bot_token_sealed      TEXT,
    mcp_command           TEXT,
    mcp_args_json         TEXT NOT NULL DEFAULT '[]',
    auto_reply            INTEGER NOT NULL DEFAULT 1,
    thread_id             TEXT REFERENCES threads(id) ON DELETE SET NULL,
    connection_state      TEXT NOT NULL DEFAULT 'idle',
    connection_error      TEXT,
    cursor_state          TEXT,
    binding_epoch         INTEGER NOT NULL DEFAULT 0,
    last_event_at         TEXT,
    last_error            TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_connectors_bot
    ON bot_connectors(bot_id, created_at ASC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_bot_connectors_route
    ON bot_connectors(route_token);

CREATE TABLE IF NOT EXISTS bot_connector_events (
    id                TEXT PRIMARY KEY,
    connector_id      TEXT NOT NULL REFERENCES bot_connectors(id) ON DELETE CASCADE,
    bot_id            TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    direction         TEXT NOT NULL CHECK (direction IN ('inbound', 'outbound')),
    status            TEXT NOT NULL CHECK (status IN (
                          'accepted', 'rejected-signature', 'skipped-duplicate',
                          'skipped-paused', 'skipped-estop', 'parked-needs-you',
                          'delivered', 'failed'
                      )),
    detail_status     TEXT,
    external_event_id TEXT,
    sender_label      TEXT,
    summary           TEXT NOT NULL,
    thread_id         TEXT,
    run_id            TEXT,
    replay_prompt     TEXT,
    dispatched_at     TEXT,
    created_at        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_connector_events_bot_time
    ON bot_connector_events(bot_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_bot_connector_events_conn_time
    ON bot_connector_events(connector_id, created_at DESC);
CREATE UNIQUE INDEX IF NOT EXISTS idx_bot_connector_events_dedup
    ON bot_connector_events(connector_id, external_event_id)
    WHERE external_event_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_bot_connector_events_inbound_run
    ON bot_connector_events(run_id)
    WHERE direction = 'inbound' AND dispatched_at IS NULL;

CREATE TABLE IF NOT EXISTS bot_connector_pending_deliveries (
    item_id            TEXT PRIMARY KEY REFERENCES bot_items(id) ON DELETE CASCADE,
    connector_id       TEXT NOT NULL,
    bot_id             TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    payload_text       TEXT NOT NULL,
    target_fingerprint TEXT NOT NULL DEFAULT '',
    reply_chat_id      TEXT,
    reply_token        TEXT,
    status             TEXT NOT NULL DEFAULT 'pending',
    created_at         TEXT NOT NULL,
    resolved_at        TEXT
);
CREATE INDEX IF NOT EXISTS idx_bot_connector_pending_deliveries_conn
    ON bot_connector_pending_deliveries(connector_id, status);
"#;

/// Additive DDL for 8-digit DM pairing requests and sender failure lockouts (`user_version = 1`).
pub const BOT_CONNECTORS_PAIRING_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS bot_connector_pairing_requests (
    code          TEXT PRIMARY KEY,
    connector_id  TEXT NOT NULL REFERENCES bot_connectors(id) ON DELETE CASCADE,
    bot_id        TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    sender_id     TEXT NOT NULL,
    sender_label  TEXT NOT NULL,
    chat_id       TEXT,
    status        TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'rejected', 'expired')),
    expires_at    TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    resolved_at   TEXT
);
CREATE INDEX IF NOT EXISTS idx_bot_connector_pairing_conn_status
    ON bot_connector_pairing_requests(connector_id, status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_bot_connector_pairing_bot_status
    ON bot_connector_pairing_requests(bot_id, status, created_at DESC);

CREATE TABLE IF NOT EXISTS bot_connector_pairing_failures (
    connector_id   TEXT NOT NULL REFERENCES bot_connectors(id) ON DELETE CASCADE,
    sender_id      TEXT NOT NULL,
    failure_count  INTEGER NOT NULL DEFAULT 0,
    locked_until   TEXT,
    updated_at     TEXT NOT NULL,
    PRIMARY KEY (connector_id, sender_id)
);
"#;

/// Additive columns ensured on pre-existing `bot_connectors` tables without bumping `user_version`.
pub const BOT_CONNECTORS_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("allowed_senders_json", "TEXT NOT NULL DEFAULT '[]'"),
    (
        "thread_id",
        "TEXT REFERENCES threads(id) ON DELETE SET NULL",
    ),
    ("detail_kind", "TEXT"),
    ("transport", "TEXT NOT NULL DEFAULT 'webhook'"),
    ("outbound_url_sealed", "TEXT"),
    ("outbound_url_preview", "TEXT"),
    ("outbound_url_hash", "TEXT"),
    ("app_id", "TEXT"),
    ("app_secret_sealed", "TEXT"),
    ("app_token_sealed", "TEXT"),
    ("group_mention_only", "INTEGER NOT NULL DEFAULT 1"),
    ("mcp_command", "TEXT"),
    ("mcp_args_json", "TEXT NOT NULL DEFAULT '[]'"),
    ("connection_state", "TEXT NOT NULL DEFAULT 'idle'"),
    ("connection_error", "TEXT"),
    ("cursor_state", "TEXT"),
    ("binding_epoch", "INTEGER NOT NULL DEFAULT 0"),
];

/// Additive columns ensured on pre-existing `bot_connector_events` tables without bumping
/// `user_version` (keeps the v1 `status` CHECK constraint untouched for clean binary rollback).
pub const BOT_CONNECTOR_EVENTS_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("detail_status", "TEXT"),
    ("replay_prompt", "TEXT"),
    ("dispatched_at", "TEXT"),
];

/// Inbound webhook event whose run was acknowledged (HTTP 200) and persisted into `runs`, yet
/// interrupted by a Host restart BEFORE `adapter.send` was invoked, eligible for automatic
/// startup replay without relying on external platform retries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumableBotConnectorInbound {
    pub event_id: BotConnectorEventId,
    pub connector_id: BotConnectorId,
    pub bot_id: BotId,
    pub thread_id: Option<ThreadId>,
    pub old_run_id: RunId,
    pub sender_label: Option<String>,
    pub replay_prompt: String,
}

/// Additive columns ensured on pre-existing `bot_connector_pending_deliveries` tables without
/// bumping `user_version`.
pub const BOT_CONNECTOR_PENDING_DELIVERIES_EXTRA_COLUMNS: &[(&str, &str)] = &[
    ("target_fingerprint", "TEXT NOT NULL DEFAULT ''"),
    ("reply_chat_id", "TEXT"),
    ("reply_token", "TEXT"),
];

/// Durable parked outbound connector delivery waiting on a `NeedsYou` approval item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConnectorPendingDelivery {
    pub item_id: BotItemId,
    pub connector_id: BotConnectorId,
    pub bot_id: BotId,
    pub payload_text: String,
    pub target_fingerprint: String,
    pub reply_chat_id: Option<String>,
    pub reply_token: Option<String>,
    pub status: String,
    pub created_at: String,
    pub resolved_at: Option<String>,
}

/// Internal Host-side persisted connector record (contains sealed secret blobs, never exposed raw).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotConnectorRecord {
    pub id: BotConnectorId,
    pub bot_id: BotId,
    pub kind: BotConnectorKind,
    pub transport: BotConnectorTransport,
    pub name: String,
    pub enabled: bool,
    pub route_token: String,
    /// Legacy plaintext column retained strictly as read-only fallback prior to startup sealing.
    pub outbound_url: Option<String>,
    pub outbound_url_sealed: Option<String>,
    pub outbound_url_preview: Option<String>,
    pub outbound_url_hash: Option<String>,
    pub app_id: Option<String>,
    pub app_secret_sealed: Option<String>,
    pub app_token_sealed: Option<String>,
    pub chat_target: Option<String>,
    pub allowed_senders: Vec<String>,
    pub group_mention_only: bool,
    pub signing_secret_sealed: Option<String>,
    pub bot_token_sealed: Option<String>,
    pub mcp_command: Option<String>,
    pub mcp_args: Vec<String>,
    pub auto_reply: bool,
    pub thread_id: Option<ThreadId>,
    pub connection_state: BotConnectorConnectionState,
    pub connection_error: Option<String>,
    pub cursor_state: Option<String>,
    pub binding_epoch: i64,
    pub last_event_at: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl BotConnectorRecord {
    /// Returns the deterministic SHA-256 tag (`sha256:<hex>`) of the configured outbound URL
    /// whether stored sealed (`outbound_url_hash`) or in a legacy plaintext row.
    #[must_use]
    pub fn effective_outbound_url_hash(&self) -> Option<String> {
        effective_outbound_url_hash_pair(
            self.outbound_url.as_deref(),
            self.outbound_url_hash.as_deref(),
        )
    }

    /// Returns the masked preview of the configured outbound URL without needing `MasterKey`.
    #[must_use]
    pub fn effective_outbound_url_preview(&self) -> Option<String> {
        self.outbound_url_preview
            .clone()
            .or_else(|| self.outbound_url.as_deref().map(mask_url_preview))
    }

    /// Projects this persisted record into a wire-safe [`BotConnectorSummary`], never exposing
    /// sealed secrets or query-string tokens.
    #[must_use]
    pub fn into_summary(
        self,
        host_id: &HostId,
        webhook_base_url: Option<&str>,
    ) -> BotConnectorSummary {
        self.into_summary_with_pairings(host_id, webhook_base_url, 0)
    }

    /// Projects this persisted record into a wire-safe [`BotConnectorSummary`] with the live
    /// pending DM pairing request count attached.
    #[must_use]
    pub fn into_summary_with_pairings(
        self,
        host_id: &HostId,
        webhook_base_url: Option<&str>,
        pending_pairing_count: u32,
    ) -> BotConnectorSummary {
        let inbound_url = webhook_base_url.map(|base| {
            format!(
                "{}/webhooks/{}",
                base.trim_end_matches('/'),
                self.route_token
            )
        });
        let outbound_url_preview = self.effective_outbound_url_preview();
        BotConnectorSummary {
            id: self.id,
            bot_id: self.bot_id,
            host_id: host_id.clone(),
            kind: self.kind,
            transport: self.transport,
            name: self.name,
            enabled: self.enabled,
            route_token: Some(self.route_token),
            inbound_url,
            outbound_url_preview,
            app_id: self.app_id,
            chat_target: self.chat_target,
            allowed_senders: self.allowed_senders,
            group_mention_only: self.group_mention_only,
            has_signing_secret: self.signing_secret_sealed.is_some(),
            has_bot_token: self.bot_token_sealed.is_some(),
            has_app_secret: self.app_secret_sealed.is_some(),
            has_app_token: self.app_token_sealed.is_some(),
            mcp_command: self.mcp_command,
            mcp_args: self.mcp_args,
            auto_reply: self.auto_reply,
            connection_state: self.connection_state,
            connection_error: self.connection_error,
            pending_pairing_count,
            last_event_at: self.last_event_at,
            last_error: self.last_error,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

/// Computes the canonical `sha256:<hex>` tag for a trimmed outbound URL (or passes through an
/// already-hashed `sha256:<hex>` tag).
#[must_use]
pub fn hash_outbound_url_tag(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("sha256:") && trimmed.len() == 7 + 64 {
        return trimmed.to_owned();
    }
    format!("sha256:{}", hex::encode(Sha256::digest(trimmed.as_bytes())))
}

/// Normalizes an optional outbound URL or `sha256:<hex>` tag into a deterministic comparison key.
#[must_use]
pub(crate) fn normalize_outbound_url_tag(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(hash_outbound_url_tag)
}

fn effective_outbound_url_hash_pair(
    plaintext: Option<&str>,
    stored_hash: Option<&str>,
) -> Option<String> {
    stored_hash
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(hash_outbound_url_tag)
        .or_else(|| normalize_outbound_url_tag(plaintext))
}

/// Masks path segments, query strings, fragments, and userinfo so outbound webhook URLs never
/// leak path-embedded or query-embedded tokens (e.g. Slack/Discord/Feishu/Telegram webhooks) in
/// summaries, approvals, audit logs, or UI previews.
#[must_use]
pub fn mask_url_preview(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("localhost");
            let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            let has_extra = !matches!(parsed.path(), "" | "/")
                || parsed.query().is_some()
                || parsed.fragment().is_some();
            if has_extra {
                format!("{}://{host}{port}/…", parsed.scheme())
            } else {
                format!("{}://{host}{port}", parsed.scheme())
            }
        }
        Err(_) => "已配置自定义 URL".to_owned(),
    }
}

/// Normalizes a connector `chat_target` for case-insensitive binding equality checks.
#[must_use]
pub(crate) fn normalize_chat_target(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Extracts the exact inbound message body from a connector `replay_prompt` envelope
/// (`<external_connector ...>\n<body>\n</external_connector>`) so manual recovery cards display
/// the full verbatim text that will be executed on re-dispatch rather than a truncated summary.
#[must_use]
fn extract_connector_inbound_body(replay_prompt: &str) -> &str {
    if let Some(open_pos) = replay_prompt.find("<external_connector")
        && let Some(open_end_rel) = replay_prompt[open_pos..].find('>')
    {
        let body_start = open_pos + open_end_rel + 1;
        let rest = &replay_prompt[body_start..];
        let rest = rest.strip_prefix('\n').unwrap_or(rest);
        if let Some(close_pos) = rest.rfind("</external_connector>") {
            let body = &rest[..close_pos];
            return body.strip_suffix('\n').unwrap_or(body);
        }
    }
    replay_prompt
}

/// Normalizes a connector label (`name`, `chat_target`, single-line destination header) so embedded
/// CR/LF characters can never split canonical approval card headers across multiple lines.
#[must_use]
pub(crate) fn sanitize_single_line(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").trim().to_owned()
}

/// Splits a canonical `connector-outbound` approval prompt into `(header, body)` strictly when
/// it matches one of the two Host-generated headers so a legacy or custom prompt containing an
/// earlier blank line before `"目标地址：..."` (or an unrecognized format without `"目标地址："`)
/// never leaks an unmasked custom webhook URL into the relaxed body path.
fn split_canonical_connector_prompt(prompt: &str) -> Option<(&str, &str)> {
    const APPROVAL_PREFIX: &str = "是否允许 Bot 通过外部连接器「";
    const APPROVAL_MARKER: &str = "」发送以下完整内容？\n";
    if let Some(after_prefix) = prompt.strip_prefix(APPROVAL_PREFIX)
        && let Some(marker_rel) = after_prefix.find(APPROVAL_MARKER)
    {
        let connector_name = &after_prefix[..marker_rel];
        if connector_name.contains('\n') {
            return None;
        }
        let dest_start = APPROVAL_PREFIX.len() + marker_rel + APPROVAL_MARKER.len();
        let rest = &prompt[dest_start..];
        if let Some(sep_rel) = rest.find("\n\n") {
            let dest_line = &rest[..sep_rel];
            if dest_line.starts_with("渠道：") && !dest_line.contains('\n') {
                let split_at = dest_start + sep_rel;
                return Some((&prompt[..split_at], &prompt[split_at + 2..]));
            }
        }
        return None;
    }

    const RECOVERY_PREFIX: &str = "上次通过外部连接器发送消息期间 Host 异常退出，无法确认远端渠道是否已收到该消息。\n请先核对外部渠道记录，再选择是否重新发送以下完整内容：";
    if let Some(rest) = prompt.strip_prefix(RECOVERY_PREFIX)
        && let Some(sep_rel) = rest.find("\n\n")
    {
        let dest_part = &rest[..sep_rel];
        let dest_valid =
            dest_part.is_empty() || (dest_part.starts_with('\n') && !dest_part[1..].contains('\n'));
        if dest_valid {
            let split_at = RECOVERY_PREFIX.len() + sep_rel;
            return Some((&prompt[..split_at], &prompt[split_at + 2..]));
        }
    }

    None
}

/// Scrubs a `connector-outbound` approval prompt while preserving ordinary documentation URLs in
/// the outbound message body ONLY after a verified canonical Host header:
/// - For canonical Host-generated approval / recovery prompts, the header section (containing
///   `"目标地址：..."` and connector metadata) has EVERY URL and malformed `"目标地址：..."`
///   fragment redacted unconditionally (`redact_all_urls = true`), while the body after `"\n\n"`
///   redacts ONLY sensitive webhook/credential URLs (`redact_all_urls = false`), keeping valid
///   ordinary links (e.g. `https://docs.example.com/release`) byte-for-byte intact.
/// - For legacy or unrecognized prompts (including prompts with an earlier blank line before
///   `"目标地址：..."`), fail closed and scrub EVERY URL across the entire prompt (`true`).
#[must_use]
pub fn redact_connector_prompt_text(prompt: &str) -> String {
    if let Some((header, body)) = split_canonical_connector_prompt(prompt) {
        let header_clean = redact_urls_in_text(header, true);
        let body_clean = redact_urls_in_text(body, false);
        format!("{header_clean}\n\n{body_clean}")
    } else {
        redact_urls_in_text(prompt, true)
    }
}

fn is_url_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\'' | '"'
                | '`'
                | '<'
                | '>'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '|'
                | '^'
                | ','
                | ';'
                | '（'
                | '）'
                | '【'
                | '】'
                | '「'
                | '」'
                | '『'
                | '』'
                | '《'
                | '》'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '，'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '、'
                | '·'
        )
}

/// Scans the end byte offset of an `http://` or `https://` token starting at byte 0 of `after`,
/// permitting bracketed IPv6 literals strictly at host start (`://[...]` or `://user:pass@[...]`)
/// while stopping at `[` elsewhere and at any [`is_url_delimiter`].
fn scan_http_url_token_end(after: &str) -> usize {
    let bytes = after.as_bytes();
    let scheme_sep = after.find("://").unwrap_or(0);
    let authority_start = scheme_sep + 3;
    let mut i = authority_start.min(bytes.len());
    let mut in_authority = true;
    let mut in_ipv6_host = false;
    while i < bytes.len() {
        let ch = after[i..].chars().next().unwrap();
        if in_authority {
            if in_ipv6_host {
                if ch == ']' {
                    in_ipv6_host = false;
                    i += 1;
                    continue;
                }
                // R10-P2-4: Permit RFC 6874 IPv6 zone-ID interface names (e.g. `%25eth0`, `%en0`)
                // inside bracketed IPv6 literals so scanning reaches `]` and redacts trailing paths/tokens.
                if ch.is_ascii_alphanumeric() || matches!(ch, ':' | '.' | '%' | '-' | '_') {
                    i += 1;
                    continue;
                }
                break;
            }
            if ch == '[' {
                let at_host_start = i == authority_start || bytes[i - 1] == b'@';
                if at_host_start {
                    in_ipv6_host = true;
                    i += 1;
                    continue;
                }
                break;
            }
            if matches!(ch, '/' | '?' | '#') {
                in_authority = false;
            }
        }
        if is_url_delimiter(ch) {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

fn looks_like_sensitive_webhook_url(raw_url: &str) -> bool {
    let lower = raw_url.to_ascii_lowercase();
    if let Ok(parsed) = url::Url::parse(raw_url) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return true;
        }
    } else if let Some((_, after_scheme)) = raw_url.split_once("://") {
        // R9-P1-8: Fail closed when `Url::parse` rejects a malformed credentialed URL
        // (e.g. truncated IPv6 or unusual characters before `@`).
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return true;
        }
    }
    for marker in [
        "hooks.slack.com/",
        "discord.com/api/webhooks/",
        "discordapp.com/api/webhooks/",
        "open.feishu.cn/open-apis/bot/",
        "open.larksuite.com/open-apis/bot/",
        "oapi.dingtalk.com/robot/",
        "qyapi.weixin.qq.com/cgi-bin/webhook/",
        "api.telegram.org/bot",
    ] {
        if lower.contains(marker) {
            return true;
        }
    }
    if let Some((_, query_or_frag)) = lower.split_once(['?', '#']) {
        for key in [
            "token=",
            "access_token=",
            "key=",
            "api_key=",
            "secret=",
            "sig=",
            "signature=",
            "password=",
        ] {
            if query_or_frag.contains(key) {
                return true;
            }
        }
    }
    false
}

/// Finds the earliest ASCII case-insensitive `"http://"` or `"https://"` byte offset in `s`.
/// Returned offsets are always valid UTF-8 char boundaries because the matched prefix is ASCII.
fn find_http_scheme_ci(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.len() < 7 {
        return None;
    }
    for i in 0..=bytes.len() - 7 {
        if bytes[i].eq_ignore_ascii_case(&b'h')
            && bytes[i + 1].eq_ignore_ascii_case(&b't')
            && bytes[i + 2].eq_ignore_ascii_case(&b't')
            && bytes[i + 3].eq_ignore_ascii_case(&b'p')
        {
            if bytes[i + 4..].starts_with(b"://") {
                return Some(i);
            }
            if bytes.len() >= i + 8
                && bytes[i + 4].eq_ignore_ascii_case(&b's')
                && bytes[i + 5..].starts_with(b"://")
            {
                return Some(i);
            }
        }
    }
    None
}

/// Redacts embedded `http://` / `https://` URLs (ASCII case-insensitive) inside free-form text
/// using [`mask_url_preview`].
///
/// When `redact_all_urls` is `true` (e.g. for `connector-outbound` headers/metadata), every URL
/// and any unmasked legacy `"目标地址：..."` fragment is redacted unconditionally. Otherwise, only
/// URLs carrying userinfo credentials, sensitive query keys, or known webhook token paths are
/// redacted, preserving ordinary documentation URLs. Already-masked `"https://host/…"` previews
/// remain byte-for-byte unchanged (idempotent).
#[must_use]
pub fn redact_urls_in_text(text: &str, redact_all_urls: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let Some(start) = find_http_scheme_ci(rest) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let end = scan_http_url_token_end(after);
        let raw_token = &after[..end];
        let trimmed_token = raw_token.trim_end_matches(['.', ',', ';', ':']);
        let trailing = &raw_token[trimmed_token.len()..];
        if redact_all_urls || looks_like_sensitive_webhook_url(trimmed_token) {
            out.push_str(&mask_url_preview(trimmed_token));
        } else {
            out.push_str(trimmed_token);
        }
        out.push_str(trailing);
        rest = &after[end..];
    }

    if !redact_all_urls || !out.contains("目标地址：") {
        return out;
    }

    // Also scrub legacy malformed non-URL strings previously emitted after `"目标地址："` via
    // `truncate_chars(url, 80)` when `Url::parse` failed.
    let mut cleaned = String::with_capacity(out.len());
    let mut cursor = out.as_str();
    let label = "目标地址：";
    while let Some(pos) = cursor.find(label) {
        cleaned.push_str(&cursor[..pos + label.len()]);
        let after_label = &cursor[pos + label.len()..];
        let seg_end = after_label
            .find('\n')
            .into_iter()
            .chain(after_label.find(" · "))
            .min()
            .unwrap_or(after_label.len());
        let seg = &after_label[..seg_end];
        let trimmed = seg.trim();
        if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("已配置自定义 URL")
        {
            cleaned.push_str(seg);
        } else {
            cleaned.push_str("已配置自定义 URL");
        }
        cursor = &after_label[seg_end..];
    }
    cleaned.push_str(cursor);
    cleaned
}

/// Result of an atomic [`StorageHandle::upsert_bot_connector`] transaction.
#[derive(Debug, Clone)]
pub struct UpsertedBotConnector {
    pub record: BotConnectorRecord,
    /// True when an existing connector's `kind` or normalized `chat_target` changed.
    pub rebind_changed: bool,
    /// Previously bound isolated `bot-channel` thread detached & purged atomically during rebind.
    pub detached_thread_id: Option<ThreadId>,
}

struct RawConnectorBindingRow {
    kind_str: String,
    detail_kind: Option<String>,
    chat_target: Option<String>,
    outbound_url: Option<String>,
    outbound_url_hash: Option<String>,
    bot_token_sealed: Option<String>,
    thread_id: Option<String>,
    binding_epoch: i64,
}

const CONNECTOR_BINDING_SELECT: &str = "kind, detail_kind, chat_target, outbound_url, outbound_url_hash, bot_token_sealed, thread_id, binding_epoch";

fn row_to_binding(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawConnectorBindingRow> {
    Ok(RawConnectorBindingRow {
        kind_str: row.get(0)?,
        detail_kind: row.get(1)?,
        chat_target: row.get(2)?,
        outbound_url: row.get(3)?,
        outbound_url_hash: row.get(4)?,
        bot_token_sealed: row.get(5)?,
        thread_id: row.get(6)?,
        binding_epoch: row.get(7)?,
    })
}

/// Live binding snapshot of a connector row used to reject stale concurrent thread bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorBindingSnapshot {
    pub kind: BotConnectorKind,
    pub chat_target: Option<String>,
    /// Canonical `sha256:<hex>` tag of the outbound URL (or `None`).
    pub outbound_url_hash: Option<String>,
    pub bot_token_sealed: Option<String>,
    pub thread_id: Option<ThreadId>,
    pub binding_epoch: i64,
}

/// Outcome of requesting an 8-digit DM pairing code for an unknown external IM sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingRequestOutcome {
    /// Either a newly issued or already-pending unexpired pairing request for this sender.
    Issued {
        request: Box<BotConnectorPairingSummary>,
        newly_created: bool,
    },
    /// Sender is temporarily locked out after too many failed pairing attempts.
    SenderLocked { locked_until: String },
    /// Connector already has the maximum number of concurrent pending pairing requests.
    QueueFull,
}

/// Result of resolving (approving or rejecting) an 8-digit DM pairing code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConnectorPairing {
    pub request: BotConnectorPairingSummary,
    pub bot_id: BotId,
    pub connector_id: BotConnectorId,
}

/// Outcome of conditionally binding a `bot-channel` thread to a connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindConnectorThreadOutcome {
    /// Winning persisted `ThreadId` bound for the verified `(kind, chat_target)`.
    Bound(ThreadId),
    /// Connector was deleted concurrently before binding.
    ConnectorDeleted,
    /// Connector was rebound concurrently to a different `kind` or normalized `chat_target`.
    ConnectorRebound,
}

/// Outcome of atomically claiming an inbound webhook event dedup key.
#[derive(Debug, Clone)]
pub enum InboundClaimOutcome {
    /// Claim acquired by this request; caller must now commit a `runs` row.
    Claimed(Box<BotConnectorEventSummary>),
    /// Another request already durably committed this `(connector_id, external_event_id)`
    /// (`runs` row exists, `dispatched_at` stamped, `replay-acked`, or terminal status), so HTTP
    /// 200 `skipped-duplicate` is safe.
    DuplicateCommitted,
    /// Another request currently holds an uncommitted in-flight claim (no `runs` row /
    /// `dispatched_at` / `replay-acked` yet); caller must return a retryable error (HTTP 503)
    /// rather than HTTP 200 so message delivery cannot be lost if the first request fails/crashes.
    ClaimInFlight,
    /// The connector was deleted, rebound to another platform/chat target, or its bound thread
    /// changed concurrently before the claim transaction committed.
    ConnectorBindingChanged,
}

/// Input payload for creating or updating a `bot_connectors` row.
#[derive(Debug, Clone)]
pub struct UpsertBotConnectorRecord {
    pub id: BotConnectorId,
    pub bot_id: BotId,
    pub kind: BotConnectorKind,
    pub transport: BotConnectorTransport,
    pub name: String,
    pub enabled: bool,
    pub route_token: String,
    /// Legacy plaintext column; callers should leave `None` and pass `outbound_url_sealed` +
    /// `outbound_url_preview` + `outbound_url_hash`. When set directly by low-level tests, its
    /// hash is still computed automatically.
    pub outbound_url: Option<String>,
    pub outbound_url_sealed: Option<String>,
    pub outbound_url_preview: Option<String>,
    pub outbound_url_hash: Option<String>,
    pub app_id: Option<String>,
    pub app_secret_sealed: Option<String>,
    pub app_token_sealed: Option<String>,
    pub chat_target: Option<String>,
    pub allowed_senders: Vec<String>,
    pub group_mention_only: bool,
    pub signing_secret_sealed: Option<String>,
    pub bot_token_sealed: Option<String>,
    pub mcp_command: Option<String>,
    pub mcp_args: Vec<String>,
    pub auto_reply: bool,
}

/// Input payload for appending a `bot_connector_events` row.
#[derive(Debug, Clone)]
pub struct NewBotConnectorEvent {
    pub id: BotConnectorEventId,
    pub connector_id: BotConnectorId,
    pub bot_id: BotId,
    pub direction: BotConnectorDirection,
    pub status: BotConnectorEventStatus,
    pub external_event_id: Option<String>,
    pub sender_label: Option<String>,
    pub summary: String,
    pub thread_id: Option<ThreadId>,
    pub run_id: Option<RunId>,
    pub error_for_connector: Option<String>,
}

/// Maps `BotConnectorKind` into `(v1_check_compatible_kind, optional_detail_kind)` so `McpChannel`
/// persists cleanly on pre-existing SQLite v1 tables without altering the v1 CHECK constraint.
fn kind_to_db_pair(kind: BotConnectorKind) -> (&'static str, Option<&'static str>) {
    match kind {
        BotConnectorKind::Webhook => ("webhook", None),
        BotConnectorKind::Telegram => ("telegram", None),
        BotConnectorKind::Feishu => ("feishu", None),
        BotConnectorKind::Slack => ("slack", None),
        BotConnectorKind::Discord => ("discord", None),
        BotConnectorKind::McpChannel => ("webhook", Some("mcp-channel")),
    }
}

fn kind_from_db_pair(raw: &str, detail: Option<&str>) -> Result<BotConnectorKind, StorageError> {
    if detail == Some("mcp-channel") {
        return Ok(BotConnectorKind::McpChannel);
    }
    match raw {
        "webhook" => Ok(BotConnectorKind::Webhook),
        "telegram" => Ok(BotConnectorKind::Telegram),
        "feishu" => Ok(BotConnectorKind::Feishu),
        "slack" => Ok(BotConnectorKind::Slack),
        "discord" => Ok(BotConnectorKind::Discord),
        "mcp-channel" => Ok(BotConnectorKind::McpChannel),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_connectors.kind: {other}"
        ))),
    }
}

fn transport_to_db(transport: BotConnectorTransport) -> &'static str {
    match transport {
        BotConnectorTransport::Outbound => "outbound",
        BotConnectorTransport::Webhook => "webhook",
        BotConnectorTransport::McpPlugin => "mcp-plugin",
    }
}

fn transport_from_db(raw: Option<&str>, kind: BotConnectorKind) -> BotConnectorTransport {
    match raw {
        Some("outbound") => BotConnectorTransport::Outbound,
        Some("webhook") => BotConnectorTransport::Webhook,
        Some("mcp-plugin") => BotConnectorTransport::McpPlugin,
        _ => match kind {
            BotConnectorKind::Webhook => BotConnectorTransport::Webhook,
            BotConnectorKind::McpChannel => BotConnectorTransport::McpPlugin,
            _ => BotConnectorTransport::Outbound,
        },
    }
}

fn connection_state_to_db(state: BotConnectorConnectionState) -> &'static str {
    match state {
        BotConnectorConnectionState::Idle => "idle",
        BotConnectorConnectionState::Connecting => "connecting",
        BotConnectorConnectionState::Connected => "connected",
        BotConnectorConnectionState::Error => "error",
        BotConnectorConnectionState::Stopped => "stopped",
    }
}

fn connection_state_from_db(raw: Option<&str>) -> BotConnectorConnectionState {
    match raw {
        Some("connecting" | "reconnecting") => BotConnectorConnectionState::Connecting,
        Some("connected") => BotConnectorConnectionState::Connected,
        Some("error") => BotConnectorConnectionState::Error,
        Some("stopped") => BotConnectorConnectionState::Stopped,
        _ => BotConnectorConnectionState::Idle,
    }
}

fn pairing_status_from_db(raw: &str) -> BotConnectorPairingStatus {
    match raw {
        "approved" => BotConnectorPairingStatus::Approved,
        "rejected" => BotConnectorPairingStatus::Rejected,
        "expired" => BotConnectorPairingStatus::Expired,
        _ => BotConnectorPairingStatus::Pending,
    }
}

fn generate_pairing_code() -> String {
    let mut rng = OsRng;
    let mut out = String::with_capacity(PAIRING_CODE_LEN);
    for _ in 0..PAIRING_CODE_LEN {
        let idx = rng.gen_range(0..PAIRING_CODE_ALPHABET.len());
        out.push(PAIRING_CODE_ALPHABET[idx] as char);
    }
    out
}

fn dir_to_db(dir: BotConnectorDirection) -> &'static str {
    match dir {
        BotConnectorDirection::Inbound => "inbound",
        BotConnectorDirection::Outbound => "outbound",
    }
}

fn dir_from_db(raw: &str) -> Result<BotConnectorDirection, StorageError> {
    match raw {
        "inbound" => Ok(BotConnectorDirection::Inbound),
        "outbound" => Ok(BotConnectorDirection::Outbound),
        other => Err(StorageError::InvalidInput(format!(
            "unknown bot_connector_events.direction: {other}"
        ))),
    }
}

/// Maps wire status into `(v1_compatible_status, optional_detail_status)` so older SQLite v1
/// readers never hit unknown enum values when rolling back.
fn status_to_db_pair(status: BotConnectorEventStatus) -> (&'static str, Option<&'static str>) {
    match status {
        BotConnectorEventStatus::Accepted => ("accepted", None),
        BotConnectorEventStatus::RejectedSignature => ("rejected-signature", None),
        BotConnectorEventStatus::RejectedSender => ("failed", Some("rejected-sender")),
        BotConnectorEventStatus::SkippedDuplicate => ("skipped-duplicate", None),
        BotConnectorEventStatus::SkippedPaused => ("skipped-paused", None),
        BotConnectorEventStatus::SkippedEstop => ("skipped-estop", None),
        BotConnectorEventStatus::ParkedNeedsYou => ("parked-needs-you", None),
        BotConnectorEventStatus::Delivered => ("delivered", None),
        BotConnectorEventStatus::Failed => ("failed", None),
    }
}

/// Forward- and backward-compatible status decoder: prefers `detail_status` when present and
/// degrades unknown future status strings cleanly to `Failed` instead of failing the whole list.
fn status_from_db_pair(raw: &str, detail: Option<&str>) -> BotConnectorEventStatus {
    if detail == Some("rejected-sender") {
        return BotConnectorEventStatus::RejectedSender;
    }
    match raw {
        "accepted" => BotConnectorEventStatus::Accepted,
        "rejected-signature" => BotConnectorEventStatus::RejectedSignature,
        "rejected-sender" => BotConnectorEventStatus::RejectedSender,
        "skipped-duplicate" => BotConnectorEventStatus::SkippedDuplicate,
        "skipped-paused" => BotConnectorEventStatus::SkippedPaused,
        "skipped-estop" => BotConnectorEventStatus::SkippedEstop,
        "parked-needs-you" => BotConnectorEventStatus::ParkedNeedsYou,
        "delivered" => BotConnectorEventStatus::Delivered,
        _ => BotConnectorEventStatus::Failed,
    }
}

fn row_to_connector(row: &rusqlite::Row<'_>) -> Result<BotConnectorRecord, StorageError> {
    let kind_raw: String = row.get(2)?;
    let detail_kind: Option<String> = row.get(3)?;
    let kind = kind_from_db_pair(&kind_raw, detail_kind.as_deref())?;
    let transport_raw: Option<String> = row.get(4)?;
    let transport = transport_from_db(transport_raw.as_deref(), kind);
    let enabled: i64 = row.get(6)?;
    let allowed_senders_raw: String = row.get(16)?;
    let allowed_senders: Vec<String> =
        serde_json::from_str(&allowed_senders_raw).unwrap_or_default();
    let group_mention_only: i64 = row.get(17)?;
    let mcp_args_raw: String = row.get(21)?;
    let mcp_args: Vec<String> = serde_json::from_str(&mcp_args_raw).unwrap_or_default();
    let auto_reply: i64 = row.get(22)?;
    let thread_id: Option<String> = row.get(23)?;
    let conn_state_raw: Option<String> = row.get(24)?;
    Ok(BotConnectorRecord {
        id: BotConnectorId(row.get(0)?),
        bot_id: BotId(row.get(1)?),
        kind,
        transport,
        name: row.get(5)?,
        enabled: enabled != 0,
        route_token: row.get(7)?,
        outbound_url: row.get(8)?,
        outbound_url_sealed: row.get(9)?,
        outbound_url_preview: row.get(10)?,
        outbound_url_hash: row.get(11)?,
        app_id: row.get(12)?,
        app_secret_sealed: row.get(13)?,
        app_token_sealed: row.get(14)?,
        chat_target: row.get(15)?,
        allowed_senders,
        group_mention_only: group_mention_only != 0,
        signing_secret_sealed: row.get(18)?,
        bot_token_sealed: row.get(19)?,
        mcp_command: row.get(20)?,
        mcp_args,
        auto_reply: auto_reply != 0,
        thread_id: thread_id.map(ThreadId),
        connection_state: connection_state_from_db(conn_state_raw.as_deref()),
        connection_error: row.get(25)?,
        cursor_state: row.get(26)?,
        binding_epoch: row.get(27)?,
        last_event_at: row.get(28)?,
        last_error: row.get(29)?,
        created_at: row.get(30)?,
        updated_at: row.get(31)?,
    })
}

fn row_to_event(
    row: &rusqlite::Row<'_>,
    host_id: &HostId,
) -> Result<BotConnectorEventSummary, StorageError> {
    let dir_raw: String = row.get(3)?;
    let status_raw: String = row.get(4)?;
    let detail_status: Option<String> = row.get(5)?;
    let thread_id: Option<String> = row.get(9)?;
    let run_id: Option<String> = row.get(10)?;
    Ok(BotConnectorEventSummary {
        id: BotConnectorEventId(row.get(0)?),
        connector_id: BotConnectorId(row.get(1)?),
        bot_id: BotId(row.get(2)?),
        host_id: host_id.clone(),
        direction: dir_from_db(&dir_raw)?,
        status: status_from_db_pair(&status_raw, detail_status.as_deref()),
        external_event_id: row.get(6)?,
        sender_label: row.get(7)?,
        summary: row.get(8)?,
        thread_id: thread_id.map(ThreadId),
        run_id: run_id.map(RunId),
        created_at: row.get(11)?,
    })
}

const CONNECTOR_SELECT_COLS: &str = "id, bot_id, kind, detail_kind, transport, name, enabled,
    route_token, outbound_url, outbound_url_sealed, outbound_url_preview, outbound_url_hash,
    app_id, app_secret_sealed, app_token_sealed, chat_target, allowed_senders_json,
    group_mention_only, signing_secret_sealed, bot_token_sealed, mcp_command, mcp_args_json,
    auto_reply, thread_id, connection_state, connection_error, cursor_state, binding_epoch,
    last_event_at, last_error, created_at, updated_at";

const CONNECTOR_EVENT_SELECT_COLS: &str = "id, connector_id, bot_id, direction, status,
    detail_status, external_event_id, sender_label, summary, thread_id, run_id, created_at";

impl StorageHandle {
    /// Lists all external connectors configured for `bot_id`.
    pub async fn list_bot_connectors(
        &self,
        bot_id: BotId,
    ) -> Result<Vec<BotConnectorRecord>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT {CONNECTOR_SELECT_COLS}
                 FROM bot_connectors
                 WHERE bot_id = ?1
                 ORDER BY created_at ASC"
            ))?;
            let mut rows = stmt.query(params![bot_id.0])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_connector(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Fetches a single connector by `(bot_id, connector_id)`.
    pub async fn get_bot_connector(
        &self,
        bot_id: BotId,
        connector_id: BotConnectorId,
    ) -> Result<Option<BotConnectorRecord>, StorageError> {
        self.run(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {CONNECTOR_SELECT_COLS}
                     FROM bot_connectors
                     WHERE bot_id = ?1 AND id = ?2"
                ),
                params![bot_id.0, connector_id.0],
                |row| Ok(row_to_connector(row)),
            )
            .optional()?
            .transpose()
        })
        .await
    }

    /// Resolves an inbound connector by its opaque `route_token`.
    pub async fn get_bot_connector_by_route_token(
        &self,
        route_token: String,
    ) -> Result<Option<BotConnectorRecord>, StorageError> {
        self.run(move |conn| {
            conn.query_row(
                &format!(
                    "SELECT {CONNECTOR_SELECT_COLS}
                     FROM bot_connectors
                     WHERE route_token = ?1"
                ),
                params![route_token],
                |row| Ok(row_to_connector(row)),
            )
            .optional()?
            .transpose()
        })
        .await
    }

    /// Inserts or updates a Bot connector row atomically inside an `IMMEDIATE` transaction.
    ///
    /// When an existing connector's `kind`, normalized `chat_target`, outbound URL hash, or
    /// `bot_token_sealed` changes, this transaction atomically clears `thread_id = NULL`, cancels
    /// any un-dispatched inbound replay rows for the connector, and purges the previously bound
    /// `bot-channel` thread (if any) in the SAME transaction — eliminating any race window where a
    /// newly rebound group could inherit or reuse the old group's thread.
    pub async fn upsert_bot_connector(
        &self,
        input: UpsertBotConnectorRecord,
    ) -> Result<UpsertedBotConnector, StorageError> {
        self.upsert_bot_connector_merging_allowlist(input, None)
            .await
    }

    /// Inserts or updates a Bot connector row atomically inside an `IMMEDIATE` transaction,
    /// optionally preserving any `allowed_senders` entries that were concurrently added via DM
    /// pairing since `base_allowed_senders` was read (P1 #22).
    pub async fn upsert_bot_connector_merging_allowlist(
        &self,
        mut input: UpsertBotConnectorRecord,
        base_allowed_senders: Option<Vec<String>>,
    ) -> Result<UpsertedBotConnector, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let prev = tx
                .query_row(
                    "SELECT kind, detail_kind, chat_target, outbound_url, outbound_url_hash,
                            bot_token_sealed, thread_id, binding_epoch, app_id, app_secret_sealed,
                            app_token_sealed, mcp_command, mcp_args_json, allowed_senders_json
                     FROM bot_connectors
                     WHERE id = ?1 AND bot_id = ?2",
                    params![input.id.0, input.bot_id.0],
                    |row| {
                        Ok((
                            RawConnectorBindingRow {
                                kind_str: row.get(0)?,
                                detail_kind: row.get(1)?,
                                chat_target: row.get(2)?,
                                outbound_url: row.get(3)?,
                                outbound_url_hash: row.get(4)?,
                                bot_token_sealed: row.get(5)?,
                                thread_id: row.get(6)?,
                                binding_epoch: row.get(7)?,
                            },
                            row.get::<_, Option<String>>(8)?,
                            row.get::<_, Option<String>>(9)?,
                            row.get::<_, Option<String>>(10)?,
                            row.get::<_, Option<String>>(11)?,
                            row.get::<_, String>(12)?,
                            row.get::<_, String>(13)?,
                        ))
                    },
                )
                .optional()?;

            // Merge any senders concurrently added via DM pairing approval since the caller's read.
            if let Some((_, _, _, _, _, _, ref live_allowed_raw)) = prev
                && let Some(ref base_allowed) = base_allowed_senders
            {
                let live_allowed: Vec<String> =
                    serde_json::from_str(live_allowed_raw).unwrap_or_default();
                for live_entry in live_allowed {
                    let was_in_base = base_allowed
                        .iter()
                        .any(|b| b.trim().eq_ignore_ascii_case(live_entry.trim()));
                    let already_in_input = input
                        .allowed_senders
                        .iter()
                        .any(|i| i.trim().eq_ignore_ascii_case(live_entry.trim()));
                    if !was_in_base && !already_in_input {
                        input.allowed_senders.push(live_entry);
                    }
                }
            }

            let (db_kind, detail_kind) = kind_to_db_pair(input.kind);
            let db_transport = transport_to_db(input.transport);
            let allowed_senders_json =
                serde_json::to_string(&input.allowed_senders).unwrap_or_else(|_| "[]".into());
            let mcp_args_json =
                serde_json::to_string(&input.mcp_args).unwrap_or_else(|_| "[]".into());
            let input_url_hash = effective_outbound_url_hash_pair(
                input.outbound_url.as_deref(),
                input.outbound_url_hash.as_deref(),
            );
            let input_url_preview = input
                .outbound_url_preview
                .clone()
                .or_else(|| input.outbound_url.as_deref().map(mask_url_preview));

            let (rebind_changed, detached_thread_id) = if let Some((
                RawConnectorBindingRow {
                    kind_str: prev_kind_str,
                    detail_kind: prev_detail_kind,
                    chat_target: prev_target,
                    outbound_url: prev_outbound_url,
                    outbound_url_hash: prev_outbound_url_hash,
                    bot_token_sealed: prev_bot_token,
                    thread_id: prev_thread_id,
                    binding_epoch: _prev_binding_epoch,
                },
                prev_app_id,
                prev_app_secret,
                prev_app_token,
                prev_mcp_command,
                prev_mcp_args_json,
                _prev_allowed_raw,
            )) = prev
            {
                let prev_kind = kind_from_db_pair(&prev_kind_str, prev_detail_kind.as_deref())?;
                let prev_url_hash = effective_outbound_url_hash_pair(
                    prev_outbound_url.as_deref(),
                    prev_outbound_url_hash.as_deref(),
                );
                let changed = prev_kind != input.kind
                    || normalize_chat_target(prev_target.as_deref())
                        != normalize_chat_target(input.chat_target.as_deref())
                    || prev_url_hash != input_url_hash
                    || prev_bot_token != input.bot_token_sealed
                    || prev_app_id.as_deref().map(str::trim) != input.app_id.as_deref().map(str::trim)
                    || prev_app_secret != input.app_secret_sealed
                    || prev_app_token != input.app_token_sealed
                    || prev_mcp_command.as_deref().map(str::trim)
                        != input.mcp_command.as_deref().map(str::trim)
                    || prev_mcp_args_json != mcp_args_json;

                if changed {
                    tx.execute(
                        "UPDATE bot_connectors
                         SET kind = ?1, detail_kind = ?2, transport = ?3, name = ?4, enabled = ?5,
                             outbound_url = ?6, outbound_url_sealed = ?7,
                             outbound_url_preview = ?8, outbound_url_hash = ?9,
                             app_id = ?10, app_secret_sealed = ?11, app_token_sealed = ?12,
                             chat_target = ?13, allowed_senders_json = ?14,
                             group_mention_only = ?15, signing_secret_sealed = ?16,
                             bot_token_sealed = ?17, mcp_command = ?18, mcp_args_json = ?19,
                             auto_reply = ?20, thread_id = NULL, cursor_state = NULL,
                             binding_epoch = binding_epoch + 1, updated_at = ?21
                         WHERE id = ?22 AND bot_id = ?23",
                        params![
                            db_kind,
                            detail_kind,
                            db_transport,
                            input.name,
                            i64::from(input.enabled),
                            input.outbound_url,
                            input.outbound_url_sealed,
                            input_url_preview,
                            input_url_hash,
                            input.app_id,
                            input.app_secret_sealed,
                            input.app_token_sealed,
                            input.chat_target,
                            allowed_senders_json,
                            i64::from(input.group_mention_only),
                            input.signing_secret_sealed,
                            input.bot_token_sealed,
                            input.mcp_command,
                            mcp_args_json,
                            i64::from(input.auto_reply),
                            now,
                            input.id.0,
                            input.bot_id.0,
                        ],
                    )?;
                    // Cancel any un-dispatched or ambiguous in-flight inbound replay rows
                    // belonging to the previous group/platform atomically in the same transaction
                    // so a subsequent Host startup never replays or surfaces old-group messages
                    // after a rebind.
                    tx.execute(
                        "UPDATE bot_connector_events
                         SET status = 'failed',
                             detail_status = NULL,
                             replay_prompt = NULL,
                             summary = '连接器已更换绑定渠道或目标群，已取消旧会话待回放消息'
                         WHERE connector_id = ?1
                           AND direction = 'inbound'
                           AND status = 'accepted'
                           AND (
                               dispatched_at IS NULL
                               OR COALESCE(detail_status, '') IN ('dispatching', 'ambiguous-needs-you')
                           )",
                        params![input.id.0],
                    )?;
                    if let Some(ref old_tid) = prev_thread_id {
                        let _ = super::bots::purge_bot_channel_thread_in_tx(&tx, old_tid)?;
                    }
                    (true, prev_thread_id.map(ThreadId))
                } else {
                    tx.execute(
                        "UPDATE bot_connectors
                         SET kind = ?1, detail_kind = ?2, transport = ?3, name = ?4, enabled = ?5,
                             outbound_url = ?6, outbound_url_sealed = ?7,
                             outbound_url_preview = ?8, outbound_url_hash = ?9,
                             app_id = ?10, app_secret_sealed = ?11, app_token_sealed = ?12,
                             chat_target = ?13, allowed_senders_json = ?14,
                             group_mention_only = ?15, signing_secret_sealed = ?16,
                             bot_token_sealed = ?17, mcp_command = ?18, mcp_args_json = ?19,
                             auto_reply = ?20, updated_at = ?21
                         WHERE id = ?22 AND bot_id = ?23",
                        params![
                            db_kind,
                            detail_kind,
                            db_transport,
                            input.name,
                            i64::from(input.enabled),
                            input.outbound_url,
                            input.outbound_url_sealed,
                            input_url_preview,
                            input_url_hash,
                            input.app_id,
                            input.app_secret_sealed,
                            input.app_token_sealed,
                            input.chat_target,
                            allowed_senders_json,
                            i64::from(input.group_mention_only),
                            input.signing_secret_sealed,
                            input.bot_token_sealed,
                            input.mcp_command,
                            mcp_args_json,
                            i64::from(input.auto_reply),
                            now,
                            input.id.0,
                            input.bot_id.0,
                        ],
                    )?;
                    (false, None)
                }
            } else {
                tx.execute(
                    "INSERT INTO bot_connectors (
                        id, bot_id, kind, detail_kind, transport, name, enabled, route_token,
                        outbound_url, outbound_url_sealed, outbound_url_preview, outbound_url_hash,
                        app_id, app_secret_sealed, app_token_sealed, chat_target,
                        allowed_senders_json, group_mention_only, signing_secret_sealed,
                        bot_token_sealed, mcp_command, mcp_args_json, auto_reply,
                        connection_state, connection_error, cursor_state,
                        last_event_at, last_error, created_at, updated_at
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                        ?9, ?10, ?11, ?12,
                        ?13, ?14, ?15, ?16,
                        ?17, ?18, ?19,
                        ?20, ?21, ?22, ?23,
                        'idle', NULL, NULL,
                        NULL, NULL, ?24, ?24
                     )",
                    params![
                        input.id.0,
                        input.bot_id.0,
                        db_kind,
                        detail_kind,
                        db_transport,
                        input.name,
                        i64::from(input.enabled),
                        input.route_token,
                        input.outbound_url,
                        input.outbound_url_sealed,
                        input_url_preview,
                        input_url_hash,
                        input.app_id,
                        input.app_secret_sealed,
                        input.app_token_sealed,
                        input.chat_target,
                        allowed_senders_json,
                        i64::from(input.group_mention_only),
                        input.signing_secret_sealed,
                        input.bot_token_sealed,
                        input.mcp_command,
                        mcp_args_json,
                        i64::from(input.auto_reply),
                        now,
                    ],
                )?;
                (false, None)
            };

            let record = tx.query_row(
                &format!(
                    "SELECT {CONNECTOR_SELECT_COLS}
                     FROM bot_connectors
                     WHERE id = ?1 AND bot_id = ?2"
                ),
                params![input.id.0, input.bot_id.0],
                |row| Ok(row_to_connector(row)),
            )??;
            tx.commit()?;
            Ok(UpsertedBotConnector {
                record,
                rebind_changed,
                detached_thread_id,
            })
        })
        .await
    }

    /// Fetches the live `(kind, chat_target, outbound_url_hash, bot_token_sealed, thread_id)`
    /// binding snapshot for `connector_id`.
    pub async fn get_bot_connector_binding(
        &self,
        connector_id: BotConnectorId,
    ) -> Result<Option<ConnectorBindingSnapshot>, StorageError> {
        self.run(move |conn| {
            let row = conn
                .query_row(
                    &format!(
                        "SELECT {CONNECTOR_BINDING_SELECT}
                         FROM bot_connectors WHERE id = ?1"
                    ),
                    params![connector_id.0],
                    row_to_binding,
                )
                .optional()?;
            let Some(RawConnectorBindingRow {
                kind_str,
                detail_kind,
                chat_target,
                outbound_url,
                outbound_url_hash,
                bot_token_sealed,
                thread_id,
                binding_epoch,
            }) = row
            else {
                return Ok(None);
            };
            Ok(Some(ConnectorBindingSnapshot {
                kind: kind_from_db_pair(&kind_str, detail_kind.as_deref())?,
                chat_target,
                outbound_url_hash: effective_outbound_url_hash_pair(
                    outbound_url.as_deref(),
                    outbound_url_hash.as_deref(),
                ),
                bot_token_sealed,
                thread_id: thread_id.map(ThreadId),
                binding_epoch,
            }))
        })
        .await
    }

    /// Fetches the isolated `BotThreadKind::BotChannel` thread bound to `connector_id`, if any.
    pub async fn get_bot_connector_thread(
        &self,
        connector_id: BotConnectorId,
    ) -> Result<Option<ThreadId>, StorageError> {
        Ok(self
            .get_bot_connector_binding(connector_id)
            .await?
            .and_then(|binding| binding.thread_id))
    }

    /// Atomically binds `candidate_thread_id` to `connector_id` ONLY when the live connector row
    /// still matches `(expected_kind, expected_chat_target, expected_outbound_url,
    /// expected_bot_token_sealed)` and `thread_id` is unset (or matches `replace_if_matches`).
    /// Prevents a racing webhook from an old group or outbound target from attaching its candidate
    /// thread onto a concurrently rebound connector.
    #[allow(clippy::too_many_arguments)]
    pub async fn bind_bot_connector_thread(
        &self,
        connector_id: BotConnectorId,
        expected_binding_epoch: i64,
        expected_kind: BotConnectorKind,
        expected_chat_target: Option<String>,
        expected_outbound_url: Option<String>,
        expected_bot_token_sealed: Option<String>,
        candidate_thread_id: ThreadId,
        replace_if_matches: Option<ThreadId>,
    ) -> Result<BindConnectorThreadOutcome, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let live = tx
                .query_row(
                    &format!(
                        "SELECT {CONNECTOR_BINDING_SELECT}
                         FROM bot_connectors WHERE id = ?1"
                    ),
                    params![connector_id.0],
                    row_to_binding,
                )
                .optional()?;
            let Some(RawConnectorBindingRow {
                kind_str: live_kind_str,
                detail_kind: live_detail_kind,
                chat_target: live_target,
                outbound_url: live_outbound_url,
                outbound_url_hash: live_outbound_url_hash,
                bot_token_sealed: live_bot_token,
                thread_id: live_tid,
                binding_epoch: live_binding_epoch,
            }) = live
            else {
                tx.commit()?;
                return Ok(BindConnectorThreadOutcome::ConnectorDeleted);
            };
            let live_kind = kind_from_db_pair(&live_kind_str, live_detail_kind.as_deref())?;
            let live_url_hash = effective_outbound_url_hash_pair(
                live_outbound_url.as_deref(),
                live_outbound_url_hash.as_deref(),
            );
            let expected_url_hash = normalize_outbound_url_tag(expected_outbound_url.as_deref());
            if live_binding_epoch != expected_binding_epoch
                || live_kind != expected_kind
                || normalize_chat_target(live_target.as_deref())
                    != normalize_chat_target(expected_chat_target.as_deref())
                || live_url_hash != expected_url_hash
                || live_bot_token != expected_bot_token_sealed
            {
                tx.commit()?;
                return Ok(BindConnectorThreadOutcome::ConnectorRebound);
            }

            let can_replace = live_tid.is_none()
                || replace_if_matches
                    .as_ref()
                    .is_some_and(|stale| live_tid.as_deref() == Some(stale.0.as_str()));
            let winner = if can_replace {
                tx.execute(
                    "UPDATE bot_connectors SET thread_id = ?1 WHERE id = ?2",
                    params![candidate_thread_id.0, connector_id.0],
                )?;
                candidate_thread_id
            } else {
                ThreadId(live_tid.unwrap_or_default())
            };
            tx.commit()?;
            Ok(BindConnectorThreadOutcome::Bound(winner))
        })
        .await
    }

    /// Deletes a connector, cancels its pending outbound deliveries & open `NeedsYou` approval
    /// cards (refreshing `bot_reminders` and draining owed outbox rows), and purges its isolated
    /// `bot-channel` thread atomically. Returns the deleted connector record and any canceled
    /// approval items so callers can interrupt runs/leases and broadcast `BotItemChanged`.
    pub async fn delete_bot_connector(
        &self,
        bot_id: BotId,
        connector_id: BotConnectorId,
    ) -> Result<Option<(BotConnectorRecord, Vec<super::BotItemRecord>)>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing = tx
                .query_row(
                    &format!(
                        "SELECT {CONNECTOR_SELECT_COLS}
                         FROM bot_connectors
                         WHERE bot_id = ?1 AND id = ?2"
                    ),
                    params![bot_id.0, connector_id.0],
                    |row| Ok(row_to_connector(row)),
                )
                .optional()?
                .transpose()?;
            let mut canceled_items: Vec<super::BotItemRecord> = Vec::new();
            if let Some(ref rec) = existing {
                let now = now_utc_iso8601();
                let mut pending_item_ids: Vec<String> = Vec::new();
                {
                    let mut stmt = tx.prepare(
                        "SELECT item_id FROM bot_connector_pending_deliveries
                         WHERE connector_id = ?1 AND status IN ('pending', 'delivering')",
                    )?;
                    let mut rows = stmt.query(params![connector_id.0])?;
                    while let Some(row) = rows.next()? {
                        pending_item_ids.push(row.get(0)?);
                    }
                }
                tx.execute(
                    "UPDATE bot_connector_pending_deliveries
                     SET status = 'canceled', resolved_at = ?1
                     WHERE connector_id = ?2 AND status IN ('pending', 'delivering')",
                    params![now, connector_id.0],
                )?;
                for item_id_str in pending_item_ids {
                    tx.execute(
                        "UPDATE bot_item_events
                         SET outbox_state = 'sent'
                         WHERE item_id = ?1 AND outbox_state = 'owed'",
                        params![item_id_str],
                    )?;
                    let typed_id = BotItemId(item_id_str);
                    if let Some(item) = super::bots::get_bot_item_conn(&tx, &typed_id)?
                        && !matches!(item.status, BotItemStatus::Done | BotItemStatus::Canceled)
                    {
                        let canceled = super::bots::update_bot_item_in_tx(
                            &tx,
                            &item.id,
                            super::BotItemPatch {
                                expected_version: Some(item.version),
                                status: Some(BotItemStatus::Canceled),
                                close_note: Some(Some(
                                    "外部连接器已删除，已取消待发审批消息".to_owned(),
                                )),
                                actor: Some("host".to_owned()),
                                ..super::BotItemPatch::default()
                            },
                        )?;
                        canceled_items.push(canceled);
                    }
                }
                tx.execute(
                    "DELETE FROM bot_connectors WHERE bot_id = ?1 AND id = ?2",
                    params![bot_id.0, connector_id.0],
                )?;
                if let Some(ref tid) = rec.thread_id {
                    let _ = super::bots::purge_bot_channel_thread_in_tx(&tx, &tid.0)?;
                }
            }
            tx.commit()?;
            Ok(existing.map(|rec| (rec, canceled_items)))
        })
        .await
    }

    /// Checks whether an inbound `external_event_id` has already been processed for `connector_id`.
    pub async fn has_bot_connector_external_event(
        &self,
        connector_id: BotConnectorId,
        external_event_id: String,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let found: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM bot_connector_events
                     WHERE connector_id = ?1 AND external_event_id = ?2
                     LIMIT 1",
                    params![connector_id.0, external_event_id],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(found.is_some())
        })
        .await
    }

    /// Marks an inbound connector event as entering `adapter.send(...)` (`dispatched_at` stamped
    /// and `detail_status = 'dispatching'`) using the partial index
    /// `idx_bot_connector_events_inbound_run`, returning the stamped event ID (if any).
    ///
    /// Leaving `detail_status = 'dispatching'` + `replay_prompt` intact until the adapter emits
    /// confirmed progress (or returns a terminal outcome) allows startup recovery to distinguish:
    /// - Confirmed execution (`detail_status IS NULL`) -> 0 replay, 0 manual-review card;
    /// - Ambiguous handoff crash (`detail_status = 'dispatching'` + `host-restart`/`host-shutdown`
    ///   with zero output) -> 0 blind duplicate replay AND parks a `NeedsYou` manual-review item
    ///   so an HTTP-200-acknowledged message is never silently lost if the Agent had not taken
    ///   over before exit.
    pub async fn mark_bot_connector_inbound_dispatched(
        &self,
        run_id: &RunId,
    ) -> Result<Option<BotConnectorEventId>, StorageError> {
        let rid = run_id.0.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let event_id: Option<String> = conn
                .query_row(
                    "UPDATE bot_connector_events
                     SET dispatched_at = ?1,
                         detail_status = 'dispatching'
                     WHERE direction = 'inbound'
                       AND run_id = ?2
                       AND dispatched_at IS NULL
                     RETURNING id",
                    params![now, rid],
                    |row| row.get(0),
                )
                .optional()?;
            Ok(event_id.map(BotConnectorEventId))
        })
        .await
    }

    /// Reverts `dispatched_at = NULL, detail_status = NULL` by primary key ONLY when
    /// `adapter.send` explicitly rejected a stale native session (`is_session_not_found`) before
    /// executing the turn and is entering the fresh-session handoff retry loop.
    pub async fn revert_bot_connector_inbound_dispatched(
        &self,
        event_id: &BotConnectorEventId,
    ) -> Result<(), StorageError> {
        let eid = event_id.0.clone();
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_connector_events
                 SET dispatched_at = NULL,
                     detail_status = NULL
                 WHERE id = ?1",
                params![eid],
            )?;
            Ok(())
        })
        .await
    }

    /// Confirms that a dispatched inbound connector turn actually reached Agent execution (first
    /// progress event, turn outcome, or non-shutdown termination), clearing `detail_status` and
    /// `replay_prompt` by primary key so startup recovery will neither replay nor park a
    /// manual-review card.
    pub async fn confirm_bot_connector_inbound_progress(
        &self,
        event_id: &BotConnectorEventId,
    ) -> Result<(), StorageError> {
        let eid = event_id.0.clone();
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_connector_events
                 SET detail_status = NULL,
                     replay_prompt = NULL
                 WHERE id = ?1",
                params![eid],
            )?;
            Ok(())
        })
        .await
    }

    /// Recovers inbound connector runs stranded in the ambiguous handoff boundary
    /// (`dispatched_at IS NOT NULL`, `detail_status = 'dispatching'`, `replay_prompt IS NOT NULL`):
    /// - Rows whose run already produced confirmed execution output (or terminal `completed`/`failed`
    ///   status) are finalized cleanly (`detail_status = NULL, replay_prompt = NULL`);
    /// - Rows interrupted by `host-restart` / `host-shutdown` with ZERO confirmed output never
    ///   auto-replay blindly (preventing duplicates when the Agent already took over) and instead
    ///   atomically park a Desktop `NeedsYou` review card (`source = "connector-inbound-recovery"`)
    ///   so the message is never silently lost if the Host exited before Agent takeover;
    /// - Rows whose connector was deleted or rebound to a different thread are cancelled cleanly.
    pub async fn recover_ambiguous_bot_connector_inbounds(
        &self,
    ) -> Result<Vec<super::BotItemRecord>, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            struct CandidateRow {
                event_id: String,
                connector_id: String,
                bot_id: String,
                thread_id: Option<String>,
                run_id: Option<String>,
                sender_label: Option<String>,
                summary: String,
                replay_prompt: String,
                connector_name: Option<String>,
                live_thread_id: Option<String>,
            }
            let mut candidates = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT e.id, e.connector_id, e.bot_id, e.thread_id, e.run_id,
                            e.sender_label, e.summary, e.replay_prompt, c.name, c.thread_id
                     FROM bot_connector_events e
                     LEFT JOIN bot_connectors c ON c.id = e.connector_id
                     WHERE e.direction = 'inbound'
                       AND e.status = 'accepted'
                       AND e.dispatched_at IS NOT NULL
                       AND e.detail_status = 'dispatching'
                       AND e.replay_prompt IS NOT NULL",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    candidates.push(CandidateRow {
                        event_id: row.get(0)?,
                        connector_id: row.get(1)?,
                        bot_id: row.get(2)?,
                        thread_id: row.get(3)?,
                        run_id: row.get(4)?,
                        sender_label: row.get(5)?,
                        summary: row.get(6)?,
                        replay_prompt: row.get(7)?,
                        connector_name: row.get(8)?,
                        live_thread_id: row.get(9)?,
                    });
                }
            }

            let mut created_items = Vec::new();
            for cand in candidates {
                let Some(ref rid) = cand.run_id else {
                    tx.execute(
                        "UPDATE bot_connector_events
                         SET detail_status = NULL, replay_prompt = NULL
                         WHERE id = ?1",
                        params![cand.event_id],
                    )?;
                    continue;
                };

                let run_status: Option<String> = tx
                    .query_row("SELECT status FROM runs WHERE id = ?1", params![rid], |row| {
                        row.get(0)
                    })
                    .optional()?;
                let has_confirmed_output = matches!(run_status.as_deref(), Some("completed" | "failed"))
                    || tx
                        .query_row(
                            "SELECT 1 FROM thread_events
                             WHERE run_id = ?1
                               AND kind IN (
                                   'run-completed',
                                   'run-failed',
                                   'message-assistant',
                                   'tool-started'
                               )
                             LIMIT 1",
                            params![rid],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .is_some();
                if has_confirmed_output {
                    tx.execute(
                        "UPDATE bot_connector_events
                         SET detail_status = NULL, replay_prompt = NULL
                         WHERE id = ?1",
                        params![cand.event_id],
                    )?;
                    continue;
                }

                let is_host_interrupted = run_status.as_deref() == Some("interrupted")
                    && tx
                        .query_row(
                            "SELECT 1 FROM thread_events
                             WHERE run_id = ?1
                               AND kind = 'run-interrupted'
                               AND json_extract(payload_json, '$.reason') IN ('host-restart', 'host-shutdown')
                             LIMIT 1",
                            params![rid],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .is_some();
                if !is_host_interrupted {
                    tx.execute(
                        "UPDATE bot_connector_events
                         SET detail_status = NULL, replay_prompt = NULL
                         WHERE id = ?1",
                        params![cand.event_id],
                    )?;
                    continue;
                }

                // Verify live connector & thread binding still match (not deleted/rebound/archived).
                let thread_valid = match (&cand.connector_name, &cand.thread_id, &cand.live_thread_id)
                {
                    (Some(_), Some(ev_tid), Some(live_tid)) if ev_tid == live_tid => tx
                        .query_row(
                            "SELECT 1 FROM threads WHERE id = ?1 AND archived_at IS NULL LIMIT 1",
                            params![ev_tid],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .is_some(),
                    _ => false,
                };
                if !thread_valid {
                    tx.execute(
                        "UPDATE bot_connector_events
                         SET status = 'failed',
                             detail_status = NULL,
                             replay_prompt = NULL,
                             summary = '重启恢复跳过：连接器已更换绑定渠道或会话已失效'
                         WHERE id = ?1",
                        params![cand.event_id],
                    )?;
                    continue;
                }

                let clean_conn_name = sanitize_single_line(
                    cand.connector_name.as_deref().unwrap_or(&cand.connector_id),
                );
                let sender_desc = cand.sender_label.as_deref().unwrap_or("未知发送者");
                let tid = cand.thread_id.clone().map(ThreadId);
                let wait_reason_key = format!("connector-inbound-ambiguous:{}", cand.event_id);

                // Round-10 P1-2: Retire any prior `connector-inbound-recovery` items and mark
                // their pending outbox approvals as `'sent'` BEFORE parking a fresh recovery card
                // so a crash after an earlier manual re-dispatch can NEVER reuse the old approval.
                let now_retire = now_utc_iso8601();
                tx.execute(
                    "UPDATE bot_item_events
                     SET outbox_state = 'sent'
                     WHERE outbox_state = 'owed'
                       AND item_id IN (
                           SELECT id FROM bot_items
                           WHERE source = 'connector-inbound-recovery'
                             AND wait_reason = ?1
                       )",
                    params![wait_reason_key],
                )?;
                tx.execute(
                    "UPDATE bot_items
                     SET status = 'canceled',
                         close_note = '上次人工重派再次中断，已失效并生成新的待核对卡片',
                         updated_at = ?1,
                         version = version + 1
                     WHERE source = 'connector-inbound-recovery'
                       AND wait_reason = ?2
                       AND status NOT IN ('done', 'canceled')",
                    params![now_retire, wait_reason_key],
                )?;

                // Round-10 P2-1: Display the FULL verbatim inbound body (never just a truncated
                // summary) before offering one-click re-dispatch. If the full body exceeds inline
                // review bounds or contains raw inline secrets that would alter displayed vs
                // executed text, disable one-click replay and offer dismiss only.
                let full_body = extract_connector_inbound_body(&cand.replay_prompt);
                let reviewable_verbatim =
                    crate::bots::policy::is_reviewable_approval_payload(full_body)
                        && crate::bots::policy::redact_inline_secrets(full_body) == full_body;
                let (prompt, options, recommended_index) = if reviewable_verbatim {
                    (
                        format!(
                            "上次派发来自外部连接器「{clean_conn_name}」的入站消息时 Host 异常退出，无法确认 Agent 是否已接手执行。\n发送者：{sender_desc}\n完整入站消息正文：\n{full_body}\n\n为避免重复执行或静默漏单，请核对上述完整内容后选择是否重新派发："
                        ),
                        vec![
                            "重新执行该入站消息".to_owned(),
                            "无需重试 / 忽略".to_owned(),
                        ],
                        Some(1),
                    )
                } else {
                    (
                        format!(
                            "上次派发来自外部连接器「{clean_conn_name}」的入站消息时 Host 异常退出，无法确认 Agent 是否已接手执行。\n发送者：{sender_desc}\n\n该入站消息正文过长或包含无法原文展示的敏感凭据，无法在卡片内完整核对；为防止盲目执行未展示内容，已禁用一键重派，请检查外部渠道原消息后决定是否忽略本条记录。"
                        ),
                        vec!["无需重试 / 忽略".to_owned()],
                        Some(0),
                    )
                };

                let created = super::bots::create_bot_item_in_tx(
                    &tx,
                    super::NewBotItem {
                        bot_id: BotId(cand.bot_id.clone()),
                        title: format!("核对中断的外部入站消息：{clean_conn_name}"),
                        description: format!("发送者：{sender_desc} · 摘要：{}", cand.summary),
                        status: BotItemStatus::NeedsYou,
                        source: "connector-inbound-recovery".to_owned(),
                        thread_id: tid,
                        question: Some(BotItemQuestion {
                            prompt,
                            options,
                            recommended_index,
                            allow_free_text: false,
                        }),
                        wait_reason: Some(wait_reason_key),
                    },
                )?;
                tx.execute(
                    "UPDATE bot_connector_events
                     SET detail_status = 'ambiguous-needs-you'
                     WHERE id = ?1",
                    params![cand.event_id],
                )?;
                created_items.push(created);
            }
            tx.commit()?;
            Ok(created_items)
        })
        .await
    }

    /// Loads an ambiguous inbound connector event parked for manual owner confirmation.
    pub async fn get_ambiguous_bot_connector_inbound(
        &self,
        event_id: &BotConnectorEventId,
    ) -> Result<Option<ResumableBotConnectorInbound>, StorageError> {
        let eid = event_id.0.clone();
        self.run(move |conn| {
            let row = conn
                .query_row(
                    "SELECT id, connector_id, bot_id, thread_id, run_id, sender_label, replay_prompt
                     FROM bot_connector_events
                     WHERE id = ?1
                       AND direction = 'inbound'
                       AND status = 'accepted'
                       AND detail_status = 'ambiguous-needs-you'
                       AND replay_prompt IS NOT NULL",
                    params![eid],
                    |row| {
                        Ok(ResumableBotConnectorInbound {
                            event_id: BotConnectorEventId(row.get(0)?),
                            connector_id: BotConnectorId(row.get(1)?),
                            bot_id: BotId(row.get(2)?),
                            thread_id: row.get::<_, Option<String>>(3)?.map(ThreadId),
                            old_run_id: RunId(row.get::<_, Option<String>>(4)?.unwrap_or_default()),
                            sender_label: row.get(5)?,
                            replay_prompt: row.get(6)?,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
        .await
    }

    /// Atomically consumes a manual recovery approval in ONE SQLite `IMMEDIATE` transaction:
    /// verifies the recovery item is still `'working'` and the event is `'ambiguous-needs-you'`,
    /// then simultaneously transitions the event to `'replay-acked'` (`dispatched_at = NULL`),
    /// marks the approval outbox row `'sent'`, and closes the recovery `bot_items` row as `'done'`.
    ///
    /// Consuming the outbox approval BEFORE starting the new run guarantees that a second crash
    /// after manual re-dispatch can NEVER reuse the old approval to double-dispatch the message.
    pub async fn claim_ambiguous_bot_connector_inbound_for_replay(
        &self,
        event_id: &BotConnectorEventId,
        item_id: &BotItemId,
        outbox_event_id: i64,
        new_run_id: &RunId,
        target_thread_id: &ThreadId,
    ) -> Result<bool, StorageError> {
        let eid = event_id.0.clone();
        let iid = item_id.0.clone();
        let nrid = new_run_id.0.clone();
        let tid = target_thread_id.0.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let item_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM bot_items
                     WHERE id = ?1 AND source = 'connector-inbound-recovery'",
                    params![iid],
                    |row| row.get(0),
                )
                .optional()?;
            if item_status.as_deref() != Some("working") {
                tx.commit()?;
                return Ok(false);
            }
            let updated = tx.execute(
                "UPDATE bot_connector_events
                 SET run_id = ?1,
                     thread_id = ?2,
                     dispatched_at = NULL,
                     detail_status = 'replay-acked'
                 WHERE id = ?3
                   AND direction = 'inbound'
                   AND status = 'accepted'
                   AND detail_status = 'ambiguous-needs-you'
                   AND replay_prompt IS NOT NULL",
                params![nrid, tid, eid],
            )?;
            if updated == 0 {
                tx.commit()?;
                return Ok(false);
            }
            let now = now_utc_iso8601();
            tx.execute(
                "UPDATE bot_item_events
                 SET outbox_state = 'sent'
                 WHERE id = ?1 AND outbox_state = 'owed'",
                params![outbox_event_id],
            )?;
            tx.execute(
                "UPDATE bot_items
                 SET status = 'done',
                     close_note = '已按人工核对指令重新派发该外部入站消息',
                     updated_at = ?1,
                     version = version + 1
                 WHERE id = ?2 AND status = 'working'",
                params![now, iid],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
    }

    /// Reverts a synchronously failed manual replay claim back to `'ambiguous-needs-you'`
    /// (restoring `dispatched_at` so automatic startup replay never hijacks it) and reopens
    /// the recovery `bot_items` row to `NeedsYou` while keeping the consumed outbox approval
    /// permanently marked `'sent'` so a crash cannot auto-replay the old decision.
    pub async fn restore_ambiguous_bot_connector_inbound(
        &self,
        event_id: &BotConnectorEventId,
        item_id: &BotItemId,
        old_run_id: &RunId,
    ) -> Result<(), StorageError> {
        let eid = event_id.0.clone();
        let iid = item_id.0.clone();
        let orid = old_run_id.0.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            tx.execute(
                "UPDATE bot_connector_events
                 SET run_id = ?1,
                     dispatched_at = COALESCE(dispatched_at, ?2),
                     detail_status = 'ambiguous-needs-you'
                 WHERE id = ?3",
                params![orid, now, eid],
            )?;
            tx.execute(
                "UPDATE bot_items
                 SET status = 'needs-you',
                     close_note = NULL,
                     updated_at = ?1,
                     version = version + 1
                 WHERE id = ?2 AND source = 'connector-inbound-recovery'",
                params![now, iid],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Dismisses an ambiguous inbound connector recovery row when the owner selects ignore or
    /// when the connector was deleted/rebound.
    pub async fn dismiss_ambiguous_bot_connector_inbound(
        &self,
        event_id: &BotConnectorEventId,
    ) -> Result<(), StorageError> {
        let eid = event_id.0.clone();
        self.run(move |conn| {
            conn.execute(
                "UPDATE bot_connector_events
                 SET detail_status = NULL,
                     replay_prompt = NULL
                 WHERE id = ?1
                   AND detail_status = 'ambiguous-needs-you'",
                params![eid],
            )?;
            Ok(())
        })
        .await
    }

    /// Releases any orphaned inbound webhook dedup claims left behind by a Host crash BEFORE
    /// the planned run reached actual Agent adapter invocation (`dispatched_at IS NULL`), while
    /// keeping rows that have a persisted `replay_prompt` + `runs` row intact so startup
    /// [`BotService::resume_interrupted_connector_inbounds`] can automatically replay them even
    /// when the external platform already received HTTP 200 and will not retry:
    /// - `run_id IS NULL`, OR no matching row exists in `runs` (HTTP 200 never returned -> release
    ///   dedup key so platform retry succeeds);
    /// - Legacy rows (`replay_prompt IS NULL`) whose `runs` row was marked `'interrupted'` by
    ///   stage-1 startup recovery (`reason = 'host-restart'`) BEFORE `dispatched_at` was stamped
    ///   and with zero execution output (`run-completed`, `run-failed`, `message-assistant`,
    ///   `tool-started`) -> release dedup key so platform retry succeeds.
    ///
    /// Strictly preserves dedup keys once `dispatched_at IS NOT NULL` or execution output exists.
    pub async fn recover_orphaned_bot_connector_claims(&self) -> Result<usize, StorageError> {
        self.run(move |conn| {
            let updated = conn.execute(
                "UPDATE bot_connector_events
                 SET status = 'failed',
                     detail_status = NULL,
                     external_event_id = NULL,
                     replay_prompt = NULL,
                     summary = 'Host 重启前未完成派发，已释放去重键以允许平台重试'
                 WHERE direction = 'inbound'
                   AND status = 'accepted'
                   AND external_event_id IS NOT NULL
                   AND dispatched_at IS NULL
                   AND COALESCE(detail_status, '') != 'replay-acked'
                   AND (
                       run_id IS NULL
                       OR NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = bot_connector_events.run_id)
                       OR (
                           replay_prompt IS NULL
                           AND EXISTS (
                               SELECT 1 FROM runs r
                               WHERE r.id = bot_connector_events.run_id
                                 AND r.status = 'interrupted'
                           )
                           AND EXISTS (
                               SELECT 1 FROM thread_events te
                               WHERE te.run_id = bot_connector_events.run_id
                                 AND te.kind = 'run-interrupted'
                                 AND json_extract(te.payload_json, '$.reason') IN ('host-restart', 'host-shutdown')
                           )
                           AND NOT EXISTS (
                               SELECT 1 FROM thread_events te
                               WHERE te.run_id = bot_connector_events.run_id
                                 AND te.kind IN (
                                     'run-completed',
                                     'run-failed',
                                     'message-assistant',
                                     'tool-started'
                                 )
                           )
                       )
                   )",
                [],
            )?;
            Ok(updated)
        })
        .await
    }

    /// Lists inbound connector events that already persisted a `runs` row (and thus may have
    /// returned HTTP 200 while queued or before `adapter.send`), were marked `'interrupted'` by
    /// stage-1 startup recovery (`reason = 'host-restart'`), never reached `dispatched_at`, and
    /// carry a persisted `replay_prompt` for automatic startup replay.
    pub async fn list_resumable_bot_connector_inbounds(
        &self,
    ) -> Result<Vec<ResumableBotConnectorInbound>, StorageError> {
        self.run(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT id, connector_id, bot_id, thread_id, run_id, sender_label, replay_prompt
                 FROM bot_connector_events
                 WHERE direction = 'inbound'
                   AND status = 'accepted'
                   AND dispatched_at IS NULL
                   AND replay_prompt IS NOT NULL
                   AND run_id IS NOT NULL
                   AND (
                       (
                           EXISTS (
                               SELECT 1 FROM runs r
                               WHERE r.id = bot_connector_events.run_id
                                 AND r.status = 'interrupted'
                           )
                           AND EXISTS (
                               SELECT 1 FROM thread_events te
                               WHERE te.run_id = bot_connector_events.run_id
                                 AND te.kind = 'run-interrupted'
                                 AND json_extract(te.payload_json, '$.reason') IN ('host-restart', 'host-shutdown')
                           )
                           AND NOT EXISTS (
                               SELECT 1 FROM thread_events te
                               WHERE te.run_id = bot_connector_events.run_id
                                 AND te.kind IN (
                                     'run-completed',
                                     'run-failed',
                                     'message-assistant',
                                     'tool-started'
                                 )
                           )
                       )
                       OR (
                           detail_status = 'replay-acked'
                           AND NOT EXISTS (
                               SELECT 1 FROM runs r
                               WHERE r.id = bot_connector_events.run_id
                           )
                       )
                   )
                 ORDER BY created_at ASC, rowid ASC",
            )?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let thread_id: Option<String> = row.get(3)?;
                out.push(ResumableBotConnectorInbound {
                    event_id: BotConnectorEventId(row.get(0)?),
                    connector_id: BotConnectorId(row.get(1)?),
                    bot_id: BotId(row.get(2)?),
                    thread_id: thread_id.map(ThreadId),
                    old_run_id: RunId(row.get(4)?),
                    sender_label: row.get(5)?,
                    replay_prompt: row.get(6)?,
                });
            }
            Ok(out)
        })
        .await
    }

    /// Atomically rebinds an interrupted pre-dispatch inbound event to a fresh `new_run_id`
    /// (preserving `external_event_id` dedup and `replay_prompt` until `adapter.send` actually
    /// begins). Returns `true` iff the CAS matched `expected_old_run_id`.
    pub async fn rebind_bot_connector_inbound_run(
        &self,
        event_id: &BotConnectorEventId,
        expected_old_run_id: &RunId,
        new_run_id: &RunId,
        new_thread_id: &ThreadId,
    ) -> Result<bool, StorageError> {
        let eid = event_id.0.clone();
        let old_rid = expected_old_run_id.0.clone();
        let new_rid = new_run_id.0.clone();
        let new_tid = new_thread_id.0.clone();
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE bot_connector_events
                 SET run_id = ?1, thread_id = ?2, detail_status = 'replay-acked'
                 WHERE id = ?3
                   AND run_id = ?4
                   AND direction = 'inbound'
                   AND status = 'accepted'
                   AND dispatched_at IS NULL",
                params![new_rid, new_tid, eid, old_rid],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Recovers outbound connector pending deliveries stranded in `'delivering'` across a Host
    /// restart:
    /// - If `bot_connector_events` already recorded a `'delivered'` or `'failed'` outbound ledger
    ///   entry for `outbound_item:<item_id>`, finalizes the pending delivery to that terminal
    ///   state without re-sending (leaving the outbox event `'owed'` so startup drain closes the
    ///   work item cleanly).
    /// - Otherwise, the HTTP request may already have reached an external IM/webhook endpoint that
    ///   does NOT honor `Idempotency-Key`. Rather than blindly auto-re-sending (duplicate send
    ///   risk) or leaving the item stuck in `Working`, this marks existing `'owed'` outbox events
    ///   as `'sent'`, resets the pending delivery row back to `'pending'`, and transitions the
    ///   work item back to `NeedsYou` asking the owner to check the remote channel before choosing
    ///   `"确认重新发送"` or `"已收到 / 取消"`.
    ///
    /// Returns `(finalized_already_recorded, reparked_for_owner_confirmation)`.
    pub async fn recover_orphaned_bot_connector_deliveries(
        &self,
    ) -> Result<(usize, usize), StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();
            let mut in_flight: Vec<(String, String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT item_id, connector_id, payload_text
                     FROM bot_connector_pending_deliveries
                     WHERE status = 'delivering'",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    in_flight.push((row.get(0)?, row.get(1)?, row.get(2)?));
                }
            }
            let mut finalized = 0usize;
            let mut reparked = 0usize;
            for (item_id, connector_id, payload_text) in in_flight {
                let ext_key = format!("outbound_item:{item_id}");
                let existing_status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM bot_connector_events
                         WHERE connector_id = ?1 AND external_event_id = ?2
                         LIMIT 1",
                        params![connector_id, ext_key],
                        |row| row.get(0),
                    )
                    .optional()?;
                match existing_status.as_deref() {
                    Some("delivered") => {
                        tx.execute(
                            "UPDATE bot_connector_pending_deliveries
                             SET status = 'delivered', resolved_at = ?1
                             WHERE item_id = ?2 AND status = 'delivering'",
                            params![now, item_id],
                        )?;
                        finalized += 1;
                    }
                    Some("failed") => {
                        tx.execute(
                            "UPDATE bot_connector_pending_deliveries
                             SET status = 'failed', resolved_at = ?1
                             WHERE item_id = ?2 AND status = 'delivering'",
                            params![now, item_id],
                        )?;
                        finalized += 1;
                    }
                    _ => {
                        // Ambiguous in-flight crash: suppress blind automatic resend and re-park
                        // the approval card into `NeedsYou` so the owner can verify the remote
                        // channel first.
                        tx.execute(
                            "UPDATE bot_item_events
                             SET outbox_state = 'sent'
                             WHERE item_id = ?1 AND outbox_state = 'owed'",
                            params![item_id],
                        )?;
                        let typed_id = BotItemId(item_id.clone());
                        if let Some(item) = super::bots::get_bot_item_conn(&tx, &typed_id)?
                            && !matches!(item.status, BotItemStatus::Done | BotItemStatus::Canceled)
                        {
                            tx.execute(
                                "UPDATE bot_connector_pending_deliveries
                                 SET status = 'pending', resolved_at = NULL
                                 WHERE item_id = ?1 AND status = 'delivering'",
                                params![item_id],
                            )?;
                            let clean_desc = sanitize_single_line(&item.description);
                            let destination_line = if clean_desc.is_empty() {
                                String::new()
                            } else {
                                format!("\n{clean_desc}")
                            };
                            let prompt = format!(
                                "上次通过外部连接器发送消息期间 Host 异常退出，无法确认远端渠道是否已收到该消息。\n请先核对外部渠道记录，再选择是否重新发送以下完整内容：{destination_line}\n\n{payload_text}"
                            );
                            let _updated = super::bots::update_bot_item_in_tx(
                                &tx,
                                &item.id,
                                super::BotItemPatch {
                                    expected_version: Some(item.version),
                                    status: Some(BotItemStatus::NeedsYou),
                                    question: Some(Some(BotItemQuestion {
                                        prompt,
                                        options: vec![
                                            "确认重新发送".to_owned(),
                                            "已收到 / 取消".to_owned(),
                                        ],
                                        recommended_index: Some(1),
                                        allow_free_text: false,
                                    })),
                                    wait_reason: Some(Some(
                                        "上次外发期间 Host 异常退出，请核对远端渠道后再决定是否重发"
                                            .to_owned(),
                                    )),
                                    actor: Some("host-recovery".to_owned()),
                                    ..super::BotItemPatch::default()
                                },
                            )?;
                            reparked += 1;
                        } else {
                            tx.execute(
                                "UPDATE bot_connector_pending_deliveries
                                 SET status = 'canceled', resolved_at = ?1
                                 WHERE item_id = ?2 AND status = 'delivering'",
                                params![now, item_id],
                            )?;
                            finalized += 1;
                        }
                    }
                }
            }
            tx.commit()?;
            Ok((finalized, reparked))
        })
        .await
    }

    /// Scrubs any legacy unmasked webhook URLs from pre-existing `connector-outbound` rows in
    /// `bot_items` (`title`, `description`, `question_json`, `wait_reason`, `close_note`) so
    /// upgraded profiles never retain path/query/userinfo webhook credentials in persisted cards.
    pub async fn scrub_legacy_connector_item_urls(&self) -> Result<usize, StorageError> {
        struct LegacyItemRow {
            id: String,
            title: String,
            description: String,
            question_json: Option<String>,
            wait_reason: Option<String>,
            close_note: Option<String>,
        }
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut rows_to_check: Vec<LegacyItemRow> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, title, description, question_json, wait_reason, close_note
                     FROM bot_items
                     WHERE source = 'connector-outbound'",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    rows_to_check.push(LegacyItemRow {
                        id: row.get(0)?,
                        title: row.get(1)?,
                        description: row.get(2)?,
                        question_json: row.get(3)?,
                        wait_reason: row.get(4)?,
                        close_note: row.get(5)?,
                    });
                }
            }
            let mut scrubbed = 0usize;
            for LegacyItemRow {
                id,
                title,
                description,
                question_json,
                wait_reason,
                close_note,
            } in rows_to_check
            {
                let scrubbed_title_raw = redact_urls_in_text(&title, true);
                let new_title = if scrubbed_title_raw.trim().is_empty() {
                    "待处理外发审批".to_owned()
                } else {
                    scrubbed_title_raw
                };
                let new_desc = redact_urls_in_text(&description, true);
                let new_wait = wait_reason.as_deref().map(|s| redact_urls_in_text(s, true));
                let new_close = close_note.as_deref().map(|s| redact_urls_in_text(s, true));
                let mut new_q_json = question_json.clone();
                if let Some(ref raw_q) = question_json
                    && let Ok(mut parsed_q) = serde_json::from_str::<BotItemQuestion>(raw_q)
                {
                    let orig_prompt = parsed_q.prompt.clone();
                    let orig_opts = parsed_q.options.clone();
                    parsed_q.prompt = redact_connector_prompt_text(&parsed_q.prompt);
                    parsed_q.options = parsed_q
                        .options
                        .iter()
                        .map(|opt| redact_urls_in_text(opt, true))
                        .collect();
                    if parsed_q.prompt != orig_prompt || parsed_q.options != orig_opts {
                        new_q_json = Some(serde_json::to_string(&parsed_q)?);
                    }
                }
                if new_title != title
                    || new_desc != description
                    || new_q_json != question_json
                    || new_wait != wait_reason
                    || new_close != close_note
                {
                    tx.execute(
                        "UPDATE bot_items
                         SET title = ?1,
                             description = ?2,
                             question_json = ?3,
                             wait_reason = ?4,
                             close_note = ?5
                         WHERE id = ?6",
                        params![new_title, new_desc, new_q_json, new_wait, new_close, id],
                    )?;
                    scrubbed += 1;
                }
            }
            tx.commit()?;
            Ok(scrubbed)
        })
        .await
    }

    /// Atomically parks an outbound connector approval in ONE SQLite `IMMEDIATE` transaction:
    /// creates the `NeedsYou` `bot_items` row (`source = 'connector-outbound'`), inserts its
    /// `bot_connector_pending_deliveries` payload + immutable `target_fingerprint`, and appends
    /// the `parked-needs-you` ledger entry to `bot_connector_events` + updates
    /// `bot_connectors.last_event_at`.
    ///
    /// Eliminates any crash window where an approval card exists without its pending delivery row.
    #[allow(clippy::too_many_arguments)]
    pub async fn park_connector_outbound_approval(
        &self,
        host_id: &HostId,
        item_input: super::NewBotItem,
        connector_id: BotConnectorId,
        payload_text: String,
        target_fingerprint: String,
        reply_chat_id: Option<String>,
        reply_token: Option<String>,
        event_input: NewBotConnectorEvent,
    ) -> Result<(BotItemSummary, BotConnectorEventSummary), StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now_utc_iso8601();

            let item = super::bots::create_bot_item_in_tx(&tx, item_input)?;
            tx.execute(
                "INSERT INTO bot_connector_pending_deliveries (
                    item_id, connector_id, bot_id, payload_text, target_fingerprint,
                    reply_chat_id, reply_token, status, created_at, resolved_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, NULL)",
                params![
                    item.id.0,
                    connector_id.0,
                    item.bot_id.0,
                    payload_text,
                    target_fingerprint,
                    reply_chat_id,
                    reply_token,
                    now,
                ],
            )?;

            let (db_status, detail_status) = status_to_db_pair(event_input.status);
            tx.execute(
                "INSERT INTO bot_connector_events (
                    id, connector_id, bot_id, direction, status, detail_status, external_event_id,
                    sender_label, summary, thread_id, run_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    event_input.id.0,
                    event_input.connector_id.0,
                    event_input.bot_id.0,
                    dir_to_db(event_input.direction),
                    db_status,
                    detail_status,
                    event_input.external_event_id,
                    event_input.sender_label,
                    event_input.summary,
                    event_input.thread_id.as_ref().map(|t| t.0.as_str()),
                    event_input.run_id.as_ref().map(|r| r.0.as_str()),
                    now,
                ],
            )?;
            tx.execute(
                "UPDATE bot_connectors
                 SET last_event_at = ?1, last_error = ?2, updated_at = ?1
                 WHERE id = ?3",
                params![now, event_input.error_for_connector, connector_id.0],
            )?;

            tx.commit()?;

            let item_summary = item.into_summary(host_id.clone());
            let event_summary = BotConnectorEventSummary {
                id: event_input.id,
                connector_id: event_input.connector_id,
                bot_id: event_input.bot_id,
                host_id,
                direction: event_input.direction,
                status: event_input.status,
                external_event_id: event_input.external_event_id,
                sender_label: event_input.sender_label,
                summary: event_input.summary,
                thread_id: event_input.thread_id,
                run_id: event_input.run_id,
                created_at: now,
            };
            Ok((item_summary, event_summary))
        })
        .await
    }

    /// Persists a parked outbound connector payload and its immutable recipient fingerprint keyed
    /// by its `NeedsYou` approval `item_id`.
    pub async fn record_bot_connector_pending_delivery(
        &self,
        item_id: BotItemId,
        connector_id: BotConnectorId,
        bot_id: BotId,
        payload_text: String,
        target_fingerprint: String,
    ) -> Result<(), StorageError> {
        self.run(move |conn| {
            let now = now_utc_iso8601();
            conn.execute(
                "INSERT OR REPLACE INTO bot_connector_pending_deliveries (
                    item_id, connector_id, bot_id, payload_text, target_fingerprint, status, created_at, resolved_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'pending', ?6, NULL)",
                params![
                    item_id.0,
                    connector_id.0,
                    bot_id.0,
                    payload_text,
                    target_fingerprint,
                    now
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// Fetches a parked outbound connector delivery record for `item_id`, if any.
    pub async fn get_bot_connector_pending_delivery(
        &self,
        item_id: &BotItemId,
    ) -> Result<Option<BotConnectorPendingDelivery>, StorageError> {
        let item_id = item_id.clone();
        self.run(move |conn| {
            conn.query_row(
                "SELECT item_id, connector_id, bot_id, payload_text, target_fingerprint,
                        reply_chat_id, reply_token, status, created_at, resolved_at
                 FROM bot_connector_pending_deliveries
                 WHERE item_id = ?1",
                params![item_id.0],
                |row| {
                    Ok(BotConnectorPendingDelivery {
                        item_id: BotItemId(row.get(0)?),
                        connector_id: BotConnectorId(row.get(1)?),
                        bot_id: BotId(row.get(2)?),
                        payload_text: row.get(3)?,
                        target_fingerprint: row.get(4)?,
                        reply_chat_id: row.get(5)?,
                        reply_token: row.get(6)?,
                        status: row.get(7)?,
                        created_at: row.get(8)?,
                        resolved_at: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(StorageError::from)
        })
        .await
    }

    /// Atomically transitions a `pending` outbound connector delivery into `delivering` so
    /// concurrent outbox drains deliver at most once.
    pub async fn claim_bot_connector_pending_delivery(
        &self,
        item_id: &BotItemId,
    ) -> Result<Option<BotConnectorPendingDelivery>, StorageError> {
        let item_id = item_id.clone();
        self.run(move |conn| {
            let changed = conn.execute(
                "UPDATE bot_connector_pending_deliveries
                 SET status = 'delivering'
                 WHERE item_id = ?1 AND status = 'pending'",
                params![item_id.0],
            )?;
            if changed == 0 {
                return Ok(None);
            }
            conn.query_row(
                "SELECT item_id, connector_id, bot_id, payload_text, target_fingerprint,
                        reply_chat_id, reply_token, status, created_at, resolved_at
                 FROM bot_connector_pending_deliveries
                 WHERE item_id = ?1",
                params![item_id.0],
                |row| {
                    Ok(BotConnectorPendingDelivery {
                        item_id: BotItemId(row.get(0)?),
                        connector_id: BotConnectorId(row.get(1)?),
                        bot_id: BotId(row.get(2)?),
                        payload_text: row.get(3)?,
                        target_fingerprint: row.get(4)?,
                        reply_chat_id: row.get(5)?,
                        reply_token: row.get(6)?,
                        status: row.get(7)?,
                        created_at: row.get(8)?,
                        resolved_at: row.get(9)?,
                    })
                },
            )
            .optional()
            .map_err(StorageError::from)
        })
        .await
    }

    /// Read-only fast-path check returning `true` when `(connector_id, external_event_id)` has
    /// already been durably committed within the 7-day deduplication window (used to short-circuit
    /// duplicate retries BEFORE ESTOP / paused / DM pairing side effects, P1 #12).
    pub async fn is_duplicate_committed_connector_event(
        &self,
        connector_id: BotConnectorId,
        external_event_id: String,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let committed = conn
                .query_row(
                    "SELECT
                         e.direction != 'inbound'
                         OR e.status != 'accepted'
                         OR e.dispatched_at IS NOT NULL
                         OR COALESCE(e.detail_status, '') IN (
                             'replay-acked',
                             'dispatching',
                             'ambiguous-needs-you'
                         )
                         OR (e.run_id IS NOT NULL AND EXISTS (
                             SELECT 1 FROM runs r
                             WHERE r.id = e.run_id
                               AND r.status IN ('completed', 'failed')
                         ))
                     FROM bot_connector_events e
                     WHERE e.connector_id = ?1 AND e.external_event_id = ?2
                     LIMIT 1",
                    params![connector_id.0, external_event_id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .is_some_and(|v| v != 0);
            Ok(committed)
        })
        .await
    }

    /// Marks a parked outbound connector delivery resolved (`delivered`, `rejected`, `failed`).
    pub async fn resolve_bot_connector_pending_delivery(
        &self,
        item_id: &BotItemId,
        status: &'static str,
    ) -> Result<(), StorageError> {
        let item_id = item_id.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            conn.execute(
                "UPDATE bot_connector_pending_deliveries
                 SET status = ?1, resolved_at = ?2
                 WHERE item_id = ?3",
                params![status, now, item_id.0],
            )?;
            Ok(())
        })
        .await
    }

    /// Atomically verifies the live connector binding `(kind, chat_target, thread_id)` and
    /// records an inbound webhook dedup claim along with its durable `replay_prompt` inside an
    /// `IMMEDIATE` transaction.
    ///
    /// When `UNIQUE(connector_id, external_event_id)` collides with an existing row, checks
    /// whether the competing request has ALREADY durably committed (`runs` row exists,
    /// `dispatched_at IS NOT NULL`, `detail_status = 'replay-acked'`, or terminal status):
    /// - Committed -> [`InboundClaimOutcome::DuplicateCommitted`] (HTTP 200 safe)
    /// - Uncommitted in-flight -> [`InboundClaimOutcome::ClaimInFlight`] (caller returns HTTP 503
    ///   so the platform retries if the first request fails or crashes before `create_run`).
    #[allow(clippy::too_many_arguments)]
    pub async fn record_bot_connector_inbound_claim(
        &self,
        host_id: &HostId,
        expected_binding_epoch: i64,
        expected_kind: BotConnectorKind,
        expected_chat_target: Option<String>,
        expected_outbound_url: Option<String>,
        expected_bot_token_sealed: Option<String>,
        input: NewBotConnectorEvent,
        replay_prompt: String,
    ) -> Result<InboundClaimOutcome, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let live = tx
                .query_row(
                    &format!(
                        "SELECT {CONNECTOR_BINDING_SELECT}
                         FROM bot_connectors WHERE id = ?1"
                    ),
                    params![input.connector_id.0],
                    row_to_binding,
                )
                .optional()?;
            let Some(RawConnectorBindingRow {
                kind_str: live_kind_str,
                detail_kind: live_detail_kind,
                chat_target: live_target,
                outbound_url: live_outbound_url,
                outbound_url_hash: live_outbound_url_hash,
                bot_token_sealed: live_bot_token,
                thread_id: live_tid,
                binding_epoch: live_binding_epoch,
            }) = live
            else {
                tx.commit()?;
                return Ok(InboundClaimOutcome::ConnectorBindingChanged);
            };
            let live_kind = kind_from_db_pair(&live_kind_str, live_detail_kind.as_deref())?;
            let live_url_hash = effective_outbound_url_hash_pair(
                live_outbound_url.as_deref(),
                live_outbound_url_hash.as_deref(),
            );
            let expected_url_hash = normalize_outbound_url_tag(expected_outbound_url.as_deref());
            if live_binding_epoch != expected_binding_epoch
                || live_kind != expected_kind
                || normalize_chat_target(live_target.as_deref())
                    != normalize_chat_target(expected_chat_target.as_deref())
                || live_url_hash != expected_url_hash
                || live_bot_token != expected_bot_token_sealed
                || input
                    .thread_id
                    .as_ref()
                    .is_some_and(|tid| live_tid.as_deref() != Some(tid.0.as_str()))
            {
                tx.commit()?;
                return Ok(InboundClaimOutcome::ConnectorBindingChanged);
            }

            let now = now_utc_iso8601();
            let (db_status, detail_status) = status_to_db_pair(input.status);
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO bot_connector_events (
                    id, connector_id, bot_id, direction, status, detail_status, external_event_id,
                    sender_label, summary, thread_id, run_id, replay_prompt, dispatched_at, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, ?13)",
                params![
                    input.id.0,
                    input.connector_id.0,
                    input.bot_id.0,
                    dir_to_db(input.direction),
                    db_status,
                    detail_status,
                    input.external_event_id,
                    input.sender_label,
                    input.summary,
                    input.thread_id.as_ref().map(|t| t.0.as_str()),
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    replay_prompt,
                    now,
                ],
            )?;
            if inserted == 0 {
                let committed = if let Some(ref ext_id) = input.external_event_id {
                    tx.query_row(
                        "SELECT
                             e.direction != 'inbound'
                             OR e.status != 'accepted'
                             OR e.dispatched_at IS NOT NULL
                             OR COALESCE(e.detail_status, '') IN (
                                 'replay-acked',
                                 'dispatching',
                                 'ambiguous-needs-you'
                             )
                             OR (e.run_id IS NOT NULL AND EXISTS (
                                 SELECT 1 FROM runs r
                                 WHERE r.id = e.run_id
                                   AND r.status IN ('completed', 'failed')
                             ))
                         FROM bot_connector_events e
                         WHERE e.connector_id = ?1 AND e.external_event_id = ?2
                         LIMIT 1",
                        params![input.connector_id.0, ext_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some_and(|v| v != 0)
                } else {
                    false
                };
                tx.commit()?;
                return Ok(if committed {
                    InboundClaimOutcome::DuplicateCommitted
                } else {
                    InboundClaimOutcome::ClaimInFlight
                });
            }
            tx.execute(
                "UPDATE bot_connectors
                 SET last_event_at = ?1, last_error = ?2, updated_at = ?1
                 WHERE id = ?3",
                params![now, input.error_for_connector, input.connector_id.0],
            )?;
            tx.commit()?;
            Ok(InboundClaimOutcome::Claimed(Box::new(
                BotConnectorEventSummary {
                    id: input.id,
                    connector_id: input.connector_id,
                    bot_id: input.bot_id,
                    host_id,
                    direction: input.direction,
                    status: input.status,
                    external_event_id: input.external_event_id,
                    sender_label: input.sender_label,
                    summary: input.summary,
                    thread_id: input.thread_id,
                    run_id: input.run_id,
                    created_at: now,
                },
            )))
        })
        .await
    }

    /// Appends a connector event ledger entry and updates `bot_connectors.last_event_at` /
    /// `last_error`. Returns `Ok(None)` when the unique `(connector_id, external_event_id)`
    /// constraint detects a concurrent duplicate.
    pub async fn record_bot_connector_event(
        &self,
        host_id: &HostId,
        input: NewBotConnectorEvent,
    ) -> Result<Option<BotConnectorEventSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let (db_status, detail_status) = status_to_db_pair(input.status);
            let inserted = conn.execute(
                "INSERT OR IGNORE INTO bot_connector_events (
                    id, connector_id, bot_id, direction, status, detail_status, external_event_id,
                    sender_label, summary, thread_id, run_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    input.id.0,
                    input.connector_id.0,
                    input.bot_id.0,
                    dir_to_db(input.direction),
                    db_status,
                    detail_status,
                    input.external_event_id,
                    input.sender_label,
                    input.summary,
                    input.thread_id.as_ref().map(|t| t.0.as_str()),
                    input.run_id.as_ref().map(|r| r.0.as_str()),
                    now,
                ],
            )?;
            if inserted == 0 {
                return Ok(None);
            }
            conn.execute(
                "UPDATE bot_connectors
                 SET last_event_at = ?1, last_error = ?2, updated_at = ?1
                 WHERE id = ?3",
                params![now, input.error_for_connector, input.connector_id.0],
            )?;
            Ok(Some(BotConnectorEventSummary {
                id: input.id,
                connector_id: input.connector_id,
                bot_id: input.bot_id,
                host_id,
                direction: input.direction,
                status: input.status,
                external_event_id: input.external_event_id,
                sender_label: input.sender_label,
                summary: input.summary,
                thread_id: input.thread_id,
                run_id: input.run_id,
                created_at: now,
            }))
        })
        .await
    }

    /// Atomically confirms a claimed inbound connector event as `Accepted` (`replay-acked`)
    /// inside an `IMMEDIATE` transaction ONLY when:
    /// 1. The live connector still exists with matching `(expected_kind, expected_chat_target, thread_id)`, AND
    /// 2. The event row is still in `status = 'accepted'` (NOT already invalidated/cancelled by a
    ///    concurrent connector rebind).
    ///
    /// Returns `Ok(None)` when a concurrent rebind/delete invalidated the inbound claim, ensuring
    /// a cancelled old-group event can never be flipped back to `accepted` or acknowledged with
    /// HTTP 200.
    #[allow(clippy::too_many_arguments)]
    pub async fn confirm_bot_connector_inbound_accepted(
        &self,
        host_id: &HostId,
        event_id: BotConnectorEventId,
        connector_id: BotConnectorId,
        expected_binding_epoch: i64,
        expected_kind: BotConnectorKind,
        expected_chat_target: Option<String>,
        expected_outbound_url: Option<String>,
        expected_bot_token_sealed: Option<String>,
        thread_id: ThreadId,
        run_id: RunId,
    ) -> Result<Option<BotConnectorEventSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let live_conn = tx
                .query_row(
                    &format!(
                        "SELECT {CONNECTOR_BINDING_SELECT}
                         FROM bot_connectors WHERE id = ?1"
                    ),
                    params![connector_id.0],
                    row_to_binding,
                )
                .optional()?;
            let expected_url_hash = normalize_outbound_url_tag(expected_outbound_url.as_deref());
            let binding_ok = match live_conn {
                Some(RawConnectorBindingRow {
                    kind_str,
                    detail_kind,
                    chat_target: target,
                    outbound_url: live_outbound_url,
                    outbound_url_hash: live_outbound_url_hash,
                    bot_token_sealed: live_bot_token,
                    thread_id: live_tid,
                    binding_epoch: live_binding_epoch,
                }) => {
                    let live_url_hash = effective_outbound_url_hash_pair(
                        live_outbound_url.as_deref(),
                        live_outbound_url_hash.as_deref(),
                    );
                    live_binding_epoch == expected_binding_epoch
                        && kind_from_db_pair(&kind_str, detail_kind.as_deref())? == expected_kind
                        && normalize_chat_target(target.as_deref())
                            == normalize_chat_target(expected_chat_target.as_deref())
                        && live_url_hash == expected_url_hash
                        && live_bot_token == expected_bot_token_sealed
                        && live_tid.as_deref() == Some(thread_id.0.as_str())
                }
                None => false,
            };

            let current_status: Option<String> = tx
                .query_row(
                    "SELECT status FROM bot_connector_events WHERE id = ?1",
                    params![event_id.0],
                    |row| row.get(0),
                )
                .optional()?;

            if !binding_ok || current_status.as_deref() != Some("accepted") {
                tx.execute(
                    "UPDATE bot_connector_events
                     SET status = 'failed',
                         detail_status = NULL,
                         replay_prompt = NULL,
                         summary = '连接器已更换绑定渠道或目标群，已取消旧会话入站事件'
                     WHERE id = ?1 AND status = 'accepted'",
                    params![event_id.0],
                )?;
                tx.commit()?;
                return Ok(None);
            }

            let now = now_utc_iso8601();
            tx.execute(
                "UPDATE bot_connector_events
                 SET detail_status = CASE
                         WHEN direction = 'inbound' AND dispatched_at IS NULL THEN 'replay-acked'
                         ELSE detail_status
                     END,
                     thread_id = ?1,
                     run_id = ?2
                 WHERE id = ?3 AND status = 'accepted'",
                params![thread_id.0, run_id.0, event_id.0],
            )?;
            tx.execute(
                "UPDATE bot_connectors
                 SET last_event_at = ?1, last_error = NULL, updated_at = ?1
                 WHERE id = ?2",
                params![now, connector_id.0],
            )?;
            let summary = tx
                .query_row(
                    "SELECT id, connector_id, bot_id, direction, status, detail_status,
                            external_event_id, sender_label, summary, thread_id, run_id, created_at
                     FROM bot_connector_events
                     WHERE id = ?1",
                    params![event_id.0],
                    |row| Ok(row_to_event(row, &host_id)),
                )
                .optional()?
                .transpose()?;
            tx.commit()?;
            Ok(summary)
        })
        .await
    }

    /// Finalizes a previously claimed inbound connector event once dispatch succeeds (attaching
    /// `thread_id` / `run_id`) or fails (optionally clearing `external_event_id` so failed
    /// dispatches can be safely retried).
    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_bot_connector_event(
        &self,
        host_id: &HostId,
        event_id: BotConnectorEventId,
        connector_id: BotConnectorId,
        status: BotConnectorEventStatus,
        thread_id: Option<ThreadId>,
        run_id: Option<RunId>,
        summary: Option<String>,
        error_for_connector: Option<String>,
        release_dedup_key: bool,
    ) -> Result<Option<BotConnectorEventSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let (db_status, detail_status) = status_to_db_pair(status);
            if release_dedup_key {
                conn.execute(
                    "UPDATE bot_connector_events
                     SET status = ?1, detail_status = ?2, thread_id = ?3, run_id = ?4,
                         summary = COALESCE(?5, summary), external_event_id = NULL,
                         replay_prompt = NULL
                     WHERE id = ?6",
                    params![
                        db_status,
                        detail_status,
                        thread_id.as_ref().map(|t| t.0.as_str()),
                        run_id.as_ref().map(|r| r.0.as_str()),
                        summary,
                        event_id.0,
                    ],
                )?;
            } else {
                let effective_detail = if status == BotConnectorEventStatus::Accepted {
                    Some("replay-acked")
                } else {
                    detail_status
                };
                conn.execute(
                    "UPDATE bot_connector_events
                     SET status = ?1,
                         detail_status = CASE
                             WHEN direction = 'inbound' AND dispatched_at IS NULL THEN COALESCE(?2, detail_status)
                             ELSE detail_status
                         END,
                         thread_id = ?3,
                         run_id = ?4,
                         summary = COALESCE(?5, summary)
                     WHERE id = ?6",
                    params![
                        db_status,
                        effective_detail,
                        thread_id.as_ref().map(|t| t.0.as_str()),
                        run_id.as_ref().map(|r| r.0.as_str()),
                        summary,
                        event_id.0,
                    ],
                )?;
            }
            conn.execute(
                "UPDATE bot_connectors
                 SET last_event_at = ?1, last_error = ?2, updated_at = ?1
                 WHERE id = ?3",
                params![now, error_for_connector, connector_id.0],
            )?;
            conn.query_row(
                &format!(
                    "SELECT {CONNECTOR_EVENT_SELECT_COLS}
                     FROM bot_connector_events
                     WHERE id = ?1"
                ),
                params![event_id.0],
                |row| Ok(row_to_event(row, &host_id)),
            )
            .optional()?
            .transpose()
        })
        .await
    }

    /// Lists recent connector events for a Bot (optionally filtered to a single connector).
    pub async fn list_bot_connector_events(
        &self,
        host_id: &HostId,
        bot_id: BotId,
        connector_id: Option<BotConnectorId>,
        limit: u32,
    ) -> Result<Vec<BotConnectorEventSummary>, StorageError> {
        let host_id = host_id.clone();
        let capped = i64::from(limit.clamp(1, 200));
        self.run(move |conn| {
            let mut out = Vec::new();
            if let Some(cid) = connector_id {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {CONNECTOR_EVENT_SELECT_COLS}
                     FROM bot_connector_events
                     WHERE bot_id = ?1 AND connector_id = ?2
                     ORDER BY created_at DESC
                     LIMIT ?3"
                ))?;
                let mut rows = stmt.query(params![bot_id.0, cid.0, capped])?;
                while let Some(row) = rows.next()? {
                    out.push(row_to_event(row, &host_id)?);
                }
            } else {
                let mut stmt = conn.prepare(&format!(
                    "SELECT {CONNECTOR_EVENT_SELECT_COLS}
                     FROM bot_connector_events
                     WHERE bot_id = ?1
                     ORDER BY created_at DESC
                     LIMIT ?2"
                ))?;
                let mut rows = stmt.query(params![bot_id.0, capped])?;
                while let Some(row) = rows.next()? {
                    out.push(row_to_event(row, &host_id)?);
                }
            }
            Ok(out)
        })
        .await
    }

    /// Lists all enabled connectors across active (non-archived, non-paused) Bots so
    /// `ConnectorManager` can reconcile outbound and MCP channel drivers on Host startup.
    pub async fn list_all_enabled_bot_connectors(
        &self,
    ) -> Result<Vec<BotConnectorRecord>, StorageError> {
        self.run(move |conn| {
            let cols = CONNECTOR_SELECT_COLS
                .split(',')
                .map(|c| format!("c.{}", c.trim()))
                .collect::<Vec<_>>()
                .join(", ");
            let mut stmt = conn.prepare(&format!(
                "SELECT {cols}
                 FROM bot_connectors c
                 JOIN bots b ON b.id = c.bot_id
                 WHERE c.enabled = 1
                   AND b.archived_at IS NULL
                   AND b.paused = 0
                 ORDER BY c.created_at ASC"
            ))?;
            let mut rows = stmt.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(row_to_connector(row)?);
            }
            Ok(out)
        })
        .await
    }

    /// Updates a connector's live outbound/plugin connection state and optional error summary.
    /// When `expected_binding_epoch` is supplied, the update is guarded by `binding_epoch = ?` so
    /// a stale driver from a superseded epoch cannot overwrite the new epoch's status.
    /// Returns `Ok(true)` if a row matched and was updated, or `Ok(false)` if deleted/rotated.
    pub async fn update_bot_connector_connection_state(
        &self,
        connector_id: BotConnectorId,
        state: BotConnectorConnectionState,
        error: Option<String>,
        expected_binding_epoch: Option<i64>,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let now = now_utc_iso8601();
            let rows = if let Some(epoch) = expected_binding_epoch {
                conn.execute(
                    "UPDATE bot_connectors
                     SET connection_state = ?1,
                         connection_error = ?2,
                         updated_at = ?3
                     WHERE id = ?4 AND binding_epoch = ?5",
                    params![
                        connection_state_to_db(state),
                        error,
                        now,
                        connector_id.0,
                        epoch
                    ],
                )?
            } else {
                conn.execute(
                    "UPDATE bot_connectors
                     SET connection_state = ?1,
                         connection_error = ?2,
                         updated_at = ?3
                     WHERE id = ?4",
                    params![connection_state_to_db(state), error, now, connector_id.0],
                )?
            };
            Ok(rows > 0)
        })
        .await
    }

    /// Persists driver-specific cursor state (e.g., Telegram `update_id` offset) across restarts.
    /// When `expected_binding_epoch` is supplied, the write is guarded by `binding_epoch = ?` so a
    /// stale outbound poller from a rotated bot token can never overwrite the freshly reset cursor.
    /// Returns `Ok(true)` if the row matched and was updated, or `Ok(false)` if deleted/rotated.
    pub async fn update_bot_connector_cursor_state(
        &self,
        connector_id: BotConnectorId,
        cursor_state: Option<String>,
        expected_binding_epoch: Option<i64>,
    ) -> Result<bool, StorageError> {
        self.run(move |conn| {
            let rows = if let Some(epoch) = expected_binding_epoch {
                conn.execute(
                    "UPDATE bot_connectors
                     SET cursor_state = ?1
                     WHERE id = ?2 AND binding_epoch = ?3",
                    params![cursor_state, connector_id.0, epoch],
                )?
            } else {
                conn.execute(
                    "UPDATE bot_connectors
                     SET cursor_state = ?1
                     WHERE id = ?2",
                    params![cursor_state, connector_id.0],
                )?
            };
            Ok(rows > 0)
        })
        .await
    }

    /// Startup migration: seals any legacy plaintext `bot_connectors.outbound_url` into
    /// `outbound_url_sealed` (AES-256-GCM via `MasterKey`), populates masked `outbound_url_preview`
    /// and deterministic `outbound_url_hash`, and clears plaintext `outbound_url = NULL`.
    pub async fn migrate_seal_plaintext_connector_urls(
        &self,
        master_key: MasterKey,
    ) -> Result<usize, StorageError> {
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut pending: Vec<(String, String)> = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, outbound_url
                     FROM bot_connectors
                     WHERE outbound_url IS NOT NULL AND TRIM(outbound_url) != ''",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    pending.push((row.get(0)?, row.get(1)?));
                }
            }
            let mut migrated = 0usize;
            for (id, raw_url) in pending {
                let trimmed = raw_url.trim();
                let sealed = master_key.seal_str(trimmed).map_err(|err| {
                    StorageError::InvalidInput(format!("seal legacy outbound_url: {err}"))
                })?;
                let preview = mask_url_preview(trimmed);
                let url_hash = hash_outbound_url_tag(trimmed);
                tx.execute(
                    "UPDATE bot_connectors
                     SET outbound_url = NULL,
                         outbound_url_sealed = ?1,
                         outbound_url_preview = ?2,
                         outbound_url_hash = ?3
                     WHERE id = ?4",
                    params![sealed, preview, url_hash, id],
                )?;
                migrated += 1;
            }
            tx.commit()?;
            Ok(migrated)
        })
        .await
    }

    /// Prunes expired connector ledger / dedupe rows older than `retention_days` (default 7 days),
    /// strictly preserving any row still awaiting startup replay or manual recovery.
    pub async fn prune_expired_bot_connector_events(
        &self,
        retention_days: i64,
    ) -> Result<usize, StorageError> {
        let days = retention_days.max(1);
        self.run(move |conn| {
            let cutoff = (Utc::now() - ChronoDuration::days(days))
                .to_rfc3339_opts(SecondsFormat::Millis, true);
            let deleted = conn.execute(
                "DELETE FROM bot_connector_events
                 WHERE created_at < ?1
                   AND replay_prompt IS NULL
                   AND COALESCE(detail_status, '') NOT IN (
                       'dispatching', 'ambiguous-needs-you', 'replay-acked'
                   )",
                params![cutoff],
            )?;
            Ok(deleted)
        })
        .await
    }

    /// Returns a map of `connector_id -> pending_pairing_count` for all connectors owned by
    /// `bot_id` (expiring stale pending rows first).
    pub async fn count_pending_pairings_by_connector(
        &self,
        bot_id: BotId,
    ) -> Result<HashMap<BotConnectorId, u32>, StorageError> {
        self.run(move |conn| {
            let now = now_utc_iso8601();
            conn.execute(
                "UPDATE bot_connector_pairing_requests
                 SET status = 'expired', resolved_at = COALESCE(resolved_at, ?1)
                 WHERE bot_id = ?2 AND status = 'pending' AND expires_at <= ?1",
                params![now, bot_id.0],
            )?;
            let mut stmt = conn.prepare(
                "SELECT connector_id, COUNT(*)
                 FROM bot_connector_pairing_requests
                 WHERE bot_id = ?1 AND status = 'pending' AND expires_at > ?2
                 GROUP BY connector_id",
            )?;
            let mut rows = stmt.query(params![bot_id.0, now])?;
            let mut out = HashMap::new();
            while let Some(row) = rows.next()? {
                let cid: String = row.get(0)?;
                let count: i64 = row.get(1)?;
                out.insert(
                    BotConnectorId(cid),
                    u32::try_from(count.max(0)).unwrap_or(u32::MAX),
                );
            }
            Ok(out)
        })
        .await
    }

    /// Issues (or returns an existing unexpired) 8-digit DM pairing request for an unknown external
    /// sender inside an `IMMEDIATE` transaction, enforcing 1-hour TTL, max 3 pending per connector,
    /// and 1-hour sender lockout after 5 failed attempts.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_or_get_connector_pairing_request(
        &self,
        host_id: &HostId,
        connector_id: BotConnectorId,
        bot_id: BotId,
        sender_id: String,
        sender_label: String,
        chat_id: Option<String>,
    ) -> Result<PairingRequestOutcome, StorageError> {
        let host_id = host_id.clone();
        let sender_id = sender_id.trim().to_owned();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_dt = Utc::now();
            let now = now_dt.to_rfc3339_opts(SecondsFormat::Millis, true);
            let expires_at = (now_dt + ChronoDuration::seconds(PAIRING_TTL_SECS))
                .to_rfc3339_opts(SecondsFormat::Millis, true);

            // 1. Expire stale pending pairing rows.
            tx.execute(
                "UPDATE bot_connector_pairing_requests
                 SET status = 'expired', resolved_at = COALESCE(resolved_at, ?1)
                 WHERE connector_id = ?2 AND status = 'pending' AND expires_at <= ?1",
                params![now, connector_id.0],
            )?;

            // 2. Check sender lockout (aggregate MAX across any legacy mixed-case/untrimmed rows).
            let sender_key = sender_id.trim().to_ascii_lowercase();
            let locked_until: Option<String> = tx
                .query_row(
                    "SELECT MAX(locked_until)
                     FROM bot_connector_pairing_failures
                     WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2",
                    params![connector_id.0, sender_key],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(until) = locked_until
                && until.as_str() > now.as_str()
            {
                tx.commit()?;
                return Ok(PairingRequestOutcome::SenderLocked {
                    locked_until: until,
                });
            }

            // Load connector metadata for summary projection.
            let (kind_raw, detail_kind, connector_name): (String, Option<String>, String) = tx
                .query_row(
                    "SELECT kind, detail_kind, name FROM bot_connectors WHERE id = ?1",
                    params![connector_id.0],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            let kind = kind_from_db_pair(&kind_raw, detail_kind.as_deref())?;

            // 3. Return existing unexpired pending code for this sender idempotently.
            let existing = tx
                .query_row(
                    "SELECT code, sender_id, sender_label, chat_id, status, expires_at, created_at, resolved_at
                     FROM bot_connector_pairing_requests
                     WHERE connector_id = ?1
                       AND LOWER(TRIM(sender_id)) = ?2
                       AND status = 'pending'
                       AND expires_at > ?3
                     ORDER BY created_at DESC
                     LIMIT 1",
                    params![connector_id.0, sender_key, now],
                    |row| {
                        Ok(BotConnectorPairingSummary {
                            code: row.get(0)?,
                            connector_id: connector_id.clone(),
                            bot_id: bot_id.clone(),
                            host_id: host_id.clone(),
                            kind,
                            connector_name: connector_name.clone(),
                            sender_id: row.get(1)?,
                            sender_label: row.get(2)?,
                            chat_id: row.get(3)?,
                            status: pairing_status_from_db(&row.get::<_, String>(4)?),
                            expires_at: row.get(5)?,
                            created_at: row.get(6)?,
                            resolved_at: row.get(7)?,
                        })
                    },
                )
                .optional()?;
            if let Some(req) = existing {
                tx.commit()?;
                return Ok(PairingRequestOutcome::Issued {
                    request: Box::new(req),
                    newly_created: false,
                });
            }

            // 4. Enforce max concurrent pending pairings per connector.
            let pending_count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM bot_connector_pairing_requests
                 WHERE connector_id = ?1 AND status = 'pending' AND expires_at > ?2",
                params![connector_id.0, now],
                |row| row.get(0),
            )?;
            if usize::try_from(pending_count.max(0)).unwrap_or(usize::MAX)
                >= MAX_PENDING_PAIRINGS_PER_CONNECTOR
            {
                tx.commit()?;
                return Ok(PairingRequestOutcome::QueueFull);
            }

            // 5. Generate unique 8-digit code (excluding 0, O, 1, I).
            let mut code = generate_pairing_code();
            for _ in 0..8 {
                let exists: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM bot_connector_pairing_requests WHERE code = ?1",
                        params![code],
                        |row| row.get(0),
                    )
                    .optional()?;
                if exists.is_none() {
                    break;
                }
                code = generate_pairing_code();
            }

            tx.execute(
                "INSERT INTO bot_connector_pairing_requests (
                    code, connector_id, bot_id, sender_id, sender_label, chat_id,
                    status, expires_at, created_at, resolved_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?8, NULL)",
                params![
                    code,
                    connector_id.0,
                    bot_id.0,
                    sender_id,
                    sender_label,
                    chat_id,
                    expires_at,
                    now,
                ],
            )?;
            tx.commit()?;
            Ok(PairingRequestOutcome::Issued {
                request: Box::new(BotConnectorPairingSummary {
                    code,
                    connector_id,
                    bot_id,
                    host_id,
                    kind,
                    connector_name,
                    sender_id,
                    sender_label,
                    chat_id,
                    status: BotConnectorPairingStatus::Pending,
                    expires_at,
                    created_at: now,
                    resolved_at: None,
                }),
                newly_created: true,
            })
        })
        .await
    }

    /// Records a failed pairing attempt for `(connector_id, sender_id)`; returns `true` when the
    /// sender has reached `MAX_PAIRING_FAILURES` and is now locked out for 1 hour.
    pub async fn record_connector_pairing_failure(
        &self,
        connector_id: BotConnectorId,
        sender_id: String,
    ) -> Result<bool, StorageError> {
        let sender_key = sender_id.trim().to_ascii_lowercase();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_dt = Utc::now();
            let now = now_dt.to_rfc3339_opts(SecondsFormat::Millis, true);
            let (max_count, max_locked_until): (Option<i64>, Option<String>) = tx.query_row(
                "SELECT MAX(failure_count), MAX(locked_until)
                 FROM bot_connector_pairing_failures
                 WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2",
                params![connector_id.0, sender_key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let prev_count = match (max_count, max_locked_until) {
                (_, Some(until)) if until.as_str() <= now.as_str() => 0,
                (Some(cnt), _) => cnt,
                (None, _) => 0,
            };
            let next_count = prev_count + 1;
            let locked_until = (next_count >= MAX_PAIRING_FAILURES).then(|| {
                (now_dt + ChronoDuration::seconds(PAIRING_LOCKOUT_SECS))
                    .to_rfc3339_opts(SecondsFormat::Millis, true)
            });
            let is_locked = locked_until.is_some();
            // Purge any mixed-case / untrimmed legacy rows before writing canonical lowercase PK.
            tx.execute(
                "DELETE FROM bot_connector_pairing_failures
                 WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2 AND sender_id != ?2",
                params![connector_id.0, sender_key],
            )?;
            tx.execute(
                "INSERT INTO bot_connector_pairing_failures (
                    connector_id, sender_id, failure_count, locked_until, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(connector_id, sender_id) DO UPDATE SET
                    failure_count = excluded.failure_count,
                    locked_until = excluded.locked_until,
                    updated_at = excluded.updated_at",
                params![connector_id.0, sender_key, next_count, locked_until, now],
            )?;
            tx.commit()?;
            Ok(is_locked)
        })
        .await
    }

    /// Lists DM pairing requests (optionally filtered by `bot_id` / `connector_id` / pending only),
    /// auto-expiring any elapsed pending entries first.
    pub async fn list_bot_connector_pairings(
        &self,
        host_id: &HostId,
        bot_id: Option<BotId>,
        connector_id: Option<BotConnectorId>,
        only_pending: bool,
    ) -> Result<Vec<BotConnectorPairingSummary>, StorageError> {
        let host_id = host_id.clone();
        self.run(move |conn| {
            let now = now_utc_iso8601();
            conn.execute(
                "UPDATE bot_connector_pairing_requests
                 SET status = 'expired', resolved_at = COALESCE(resolved_at, ?1)
                 WHERE status = 'pending' AND expires_at <= ?1",
                params![now],
            )?;
            let mut sql = String::from(
                "SELECT p.code, p.connector_id, p.bot_id, c.kind, c.detail_kind, c.name,
                        p.sender_id, p.sender_label, p.chat_id, p.status,
                        p.expires_at, p.created_at, p.resolved_at
                 FROM bot_connector_pairing_requests p
                 JOIN bot_connectors c ON c.id = p.connector_id
                 WHERE 1=1",
            );
            let mut bind_vals: Vec<String> = Vec::new();
            if let Some(ref bid) = bot_id {
                bind_vals.push(bid.0.clone());
                sql.push_str(&format!(" AND p.bot_id = ?{}", bind_vals.len()));
            }
            if let Some(ref cid) = connector_id {
                bind_vals.push(cid.0.clone());
                sql.push_str(&format!(" AND p.connector_id = ?{}", bind_vals.len()));
            }
            if only_pending {
                sql.push_str(" AND p.status = 'pending'");
            }
            sql.push_str(" ORDER BY p.created_at DESC LIMIT 100");
            let mut stmt = conn.prepare(&sql)?;
            let params_refs: Vec<&dyn rusqlite::ToSql> = bind_vals
                .iter()
                .map(|s| s as &dyn rusqlite::ToSql)
                .collect();
            let mut rows = stmt.query(params_refs.as_slice())?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let kind_raw: String = row.get(3)?;
                let detail_kind: Option<String> = row.get(4)?;
                let status_raw: String = row.get(9)?;
                out.push(BotConnectorPairingSummary {
                    code: row.get(0)?,
                    connector_id: BotConnectorId(row.get(1)?),
                    bot_id: BotId(row.get(2)?),
                    host_id: host_id.clone(),
                    kind: kind_from_db_pair(&kind_raw, detail_kind.as_deref())?,
                    connector_name: row.get(5)?,
                    sender_id: row.get(6)?,
                    sender_label: row.get(7)?,
                    chat_id: row.get(8)?,
                    status: pairing_status_from_db(&status_raw),
                    expires_at: row.get(10)?,
                    created_at: row.get(11)?,
                    resolved_at: row.get(12)?,
                });
            }
            Ok(out)
        })
        .await
    }

    /// Atomically resolves (approves or rejects) a pending 8-digit DM pairing request inside an
    /// `IMMEDIATE` transaction. When `approve == true`, appends `sender_id` to the connector's
    /// `allowed_senders_json` allowlist (deduplicated) and clears any failure counters for that
    /// sender. When `approve == false`, increments the failure counter so repeated rejected
    /// pairing probes trigger a 1-hour sender lockout.
    pub async fn resolve_bot_connector_pairing(
        &self,
        host_id: &HostId,
        code: String,
        approve: bool,
    ) -> Result<ResolvedConnectorPairing, StorageError> {
        let host_id = host_id.clone();
        let normalized_code = code.trim().to_ascii_uppercase();
        self.run(move |conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now_dt = Utc::now();
            let now = now_dt.to_rfc3339_opts(SecondsFormat::Millis, true);
            tx.execute(
                "UPDATE bot_connector_pairing_requests
                 SET status = 'expired', resolved_at = COALESCE(resolved_at, ?1)
                 WHERE status = 'pending' AND expires_at <= ?1",
                params![now],
            )?;

            let row = tx
                .query_row(
                    "SELECT p.code, p.connector_id, p.bot_id, c.kind, c.detail_kind, c.name,
                            c.allowed_senders_json, p.sender_id, p.sender_label, p.chat_id,
                            p.status, p.expires_at, p.created_at
                     FROM bot_connector_pairing_requests p
                     JOIN bot_connectors c ON c.id = p.connector_id
                     WHERE UPPER(p.code) = ?1",
                    params![normalized_code],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, String>(6)?,
                            row.get::<_, String>(7)?,
                            row.get::<_, String>(8)?,
                            row.get::<_, Option<String>>(9)?,
                            row.get::<_, String>(10)?,
                            row.get::<_, String>(11)?,
                            row.get::<_, String>(12)?,
                        ))
                    },
                )
                .optional()?;

            let Some((
                code,
                connector_id_raw,
                bot_id_raw,
                kind_raw,
                detail_kind,
                connector_name,
                allowed_senders_raw,
                sender_id,
                sender_label,
                chat_id,
                status_raw,
                expires_at,
                created_at,
            )) = row
            else {
                return Err(StorageError::NotFound {
                    entity: "bot_connector_pairing",
                    id: normalized_code,
                });
            };

            if status_raw != "pending" {
                return Err(StorageError::Conflict {
                    entity: "bot_connector_pairing",
                    message: format!("pairing code `{code}` is already `{status_raw}`"),
                });
            }

            let new_status_str = if approve { "approved" } else { "rejected" };
            let new_status = if approve {
                BotConnectorPairingStatus::Approved
            } else {
                BotConnectorPairingStatus::Rejected
            };

            tx.execute(
                "UPDATE bot_connector_pairing_requests
                 SET status = ?1, resolved_at = ?2
                 WHERE code = ?3",
                params![new_status_str, now, code],
            )?;

            if approve {
                let mut allowed: Vec<String> =
                    serde_json::from_str(&allowed_senders_raw).unwrap_or_default();
                if !allowed
                    .iter()
                    .any(|s| s.trim().eq_ignore_ascii_case(sender_id.trim()))
                {
                    allowed.push(sender_id.clone());
                }
                let updated_json =
                    serde_json::to_string(&allowed).unwrap_or_else(|_| "[]".to_owned());
                tx.execute(
                    "UPDATE bot_connectors
                     SET allowed_senders_json = ?1, updated_at = ?2
                     WHERE id = ?3",
                    params![updated_json, now, connector_id_raw],
                )?;
                tx.execute(
                    "DELETE FROM bot_connector_pairing_failures
                     WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2",
                    params![connector_id_raw, sender_id.trim().to_ascii_lowercase()],
                )?;
            } else {
                let sender_key = sender_id.trim().to_ascii_lowercase();
                let (max_cnt, max_locked_until): (Option<i64>, Option<String>) = tx.query_row(
                    "SELECT MAX(failure_count), MAX(locked_until)
                     FROM bot_connector_pairing_failures
                     WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2",
                    params![connector_id_raw, sender_key],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                // Reset failure count once a prior 1h lockout has elapsed (P1 #21).
                let prev_cnt = match (max_cnt, max_locked_until) {
                    (_, Some(until)) if until.as_str() <= now.as_str() => 0,
                    (Some(cnt), _) => cnt,
                    (None, _) => 0,
                };
                let next_cnt = prev_cnt + 1;
                let locked_until = (next_cnt >= MAX_PAIRING_FAILURES).then(|| {
                    (now_dt + ChronoDuration::seconds(PAIRING_LOCKOUT_SECS))
                        .to_rfc3339_opts(SecondsFormat::Millis, true)
                });
                tx.execute(
                    "DELETE FROM bot_connector_pairing_failures
                     WHERE connector_id = ?1 AND LOWER(TRIM(sender_id)) = ?2 AND sender_id != ?2",
                    params![connector_id_raw, sender_key],
                )?;
                tx.execute(
                    "INSERT INTO bot_connector_pairing_failures (
                        connector_id, sender_id, failure_count, locked_until, updated_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(connector_id, sender_id) DO UPDATE SET
                        failure_count = excluded.failure_count,
                        locked_until = excluded.locked_until,
                        updated_at = excluded.updated_at",
                    params![connector_id_raw, sender_key, next_cnt, locked_until, now],
                )?;
            }

            let kind = kind_from_db_pair(&kind_raw, detail_kind.as_deref())?;
            let connector_id = BotConnectorId(connector_id_raw);
            let bot_id = BotId(bot_id_raw);
            tx.commit()?;
            Ok(ResolvedConnectorPairing {
                request: BotConnectorPairingSummary {
                    code,
                    connector_id: connector_id.clone(),
                    bot_id: bot_id.clone(),
                    host_id,
                    kind,
                    connector_name,
                    sender_id,
                    sender_label,
                    chat_id,
                    status: new_status,
                    expires_at,
                    created_at,
                    resolved_at: Some(now),
                },
                bot_id,
                connector_id,
            })
        })
        .await
    }
}
