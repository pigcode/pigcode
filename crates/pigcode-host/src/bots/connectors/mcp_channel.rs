//! Tier-2 Out-of-Process MCP Push Channel Plugin Driver (`BotConnectorTransport::McpPlugin`).
//!
//! Spawns a local stdio MCP server via [`configure_isolated_command`], performs standard JSON-RPC
//! 2.0 `initialize` + `notifications/initialized`, receives push events on either
//! `notifications/pigcode/channel` or compatible `notifications/claude/channel`, feeds them into
//! the Host's unified security / 8-digit DM pairing / group-mention / ESTOP pipeline, and invokes
//! `tools/call` (`channel_reply`) for policy-gated outbound replies.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use pigcode_protocol::{BotConnectorConnectionState, BotConnectorId, BotId};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::time::timeout;
use tracing::debug;

use crate::agents::process_tree::{
    configure_isolated_command, kill_process_group, resolve_windows_shim_command,
};

use super::super::policy::redact_inline_secrets;
use super::super::service::BotService;
use super::net::truncate_chars;
use super::webhook::{NormalizedInboundMessage, json_scalar_string, push_unique_identity};

const MCP_INIT_TIMEOUT: Duration = Duration::from_secs(15);
const MCP_REPLY_TIMEOUT: Duration = Duration::from_secs(15);
const MCP_STDIN_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_MCP_LINE_BYTES: usize = 512 * 1024;

/// Minimal allowlist of safe environment variables passed to out-of-process MCP Push Channel
/// plugins so Host credentials (`PIGCODE_*`, model API keys, cloud secrets) never leak (P0-6).
const MCP_CHANNEL_SAFE_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TERM",
    "TMPDIR",
    "TEMP",
    "TMP",
    "SHELL",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "APPDATA",
    "LOCALAPPDATA",
];

struct McpOutboundCall {
    id: u64,
    payload_line: String,
    resp_tx: oneshot::Sender<Result<String, String>>,
}

/// Live handle to a running MCP Push Channel plugin child process for sending `reply` /
/// `channel_reply` tool calls.
#[derive(Clone)]
pub struct McpChannelHandle {
    tx: mpsc::Sender<McpOutboundCall>,
    next_id: Arc<AtomicU64>,
}

impl McpChannelHandle {
    async fn call_tool(&self, tool_name: &str, args: &Value) -> Result<String, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": args,
            }
        });
        let (resp_tx, resp_rx) = oneshot::channel();
        self.tx
            .send(McpOutboundCall {
                id,
                payload_line: format!("{req}\n"),
                resp_tx,
            })
            .await
            .map_err(|_| "MCP channel plugin is not connected".to_owned())?;
        timeout(MCP_REPLY_TIMEOUT, resp_rx)
            .await
            .map_err(|_| format!("MCP {tool_name} timed out after 15s"))?
            .map_err(|_| "MCP channel plugin closed before replying".to_owned())?
    }

    /// Invokes the plugin's canonical `reply` tool over stdio JSON-RPC 2.0, falling back to
    /// `channel_reply` if the plugin reports MethodNotFound / unknown tool (`-32601`).
    pub async fn send_reply(
        &self,
        chat_id: Option<&str>,
        text: &str,
        reply_token: Option<&str>,
    ) -> Result<String, String> {
        let mut args = json!({ "text": text });
        if let Some(obj) = args.as_object_mut() {
            if let Some(ch) = chat_id.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("chat_id".into(), json!(ch));
            }
            if let Some(rt) = reply_token.map(str::trim).filter(|s| !s.is_empty()) {
                obj.insert("reply_to".into(), json!(rt));
            }
        }
        match self.call_tool("reply", &args).await {
            Ok(ok) => Ok(ok),
            Err(err)
                if err.contains("-32601")
                    || err.to_ascii_lowercase().contains("unknown tool")
                    || err.to_ascii_lowercase().contains("method not found") =>
            {
                self.call_tool("channel_reply", &args).await
            }
            Err(err) => Err(err),
        }
    }
}

/// Reads a single newline-delimited UTF-8 line with a hard byte ceiling BEFORE heap expansion
/// (`AsyncReadExt::take`), preventing OOM DoS from hostile/corrupt plugins (P0-7).
async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut raw = Vec::new();
    let n = reader
        .take((max_bytes + 1) as u64)
        .read_until(b'\n', &mut raw)
        .await
        .map_err(|e| format!("MCP stdout read error: {e}"))?;
    if n == 0 {
        return Ok(None);
    }
    if raw.len() > max_bytes {
        return Err(format!(
            "MCP channel plugin emitted a line exceeding the {max_bytes}-byte safety limit"
        ));
    }
    String::from_utf8(raw)
        .map(Some)
        .map_err(|e| format!("MCP stdout emitted invalid UTF-8: {e}"))
}

fn apply_isolated_mcp_env(cmd: &mut Command, safe_cwd: Option<&Path>) {
    cmd.env_clear();
    for key in MCP_CHANNEL_SAFE_ENV_KEYS {
        if let Ok(val) = std::env::var(key) {
            cmd.env(key, val);
        }
    }
    if let Some(cwd) = safe_cwd.filter(|p| p.is_dir()) {
        cmd.current_dir(cwd);
    } else {
        cmd.current_dir(std::env::temp_dir());
    }
}

fn parse_mcp_channel_notification(params: &Value) -> Option<NormalizedInboundMessage> {
    let text = params
        .get("content")
        .or_else(|| params.get("text"))
        .and_then(Value::as_str)?
        .trim()
        .to_owned();
    if text.is_empty() {
        return None;
    }
    let meta = params.get("meta").unwrap_or(params);
    let mut identities = Vec::new();
    let sender_id_opt = meta
        .get("sender_id")
        .or_else(|| meta.get("senderId"))
        .or_else(|| meta.get("sender"))
        .or_else(|| meta.get("user"))
        .and_then(json_scalar_string);
    push_unique_identity(&mut identities, sender_id_opt.clone());
    // Never fabricate a synthetic placeholder `sender_id` for DM pairing when absent (P1 #21).
    let sender_id = sender_id_opt.unwrap_or_default();
    let sender_label = meta
        .get("sender_label")
        .or_else(|| meta.get("senderLabel"))
        .and_then(json_scalar_string)
        .unwrap_or_else(|| {
            if sender_id.is_empty() {
                "mcp-sender".to_owned()
            } else {
                sender_id.clone()
            }
        });
    let chat_id = meta
        .get("chat_id")
        .or_else(|| meta.get("chatId"))
        .or_else(|| meta.get("channel"))
        .and_then(json_scalar_string);
    let is_group = meta
        .get("is_group")
        .or_else(|| meta.get("isGroup"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_mentioned = meta
        .get("is_mentioned")
        .or_else(|| meta.get("isMentioned"))
        .and_then(Value::as_bool)
        .unwrap_or(!is_group);
    let external_event_id = meta
        .get("event_id")
        .or_else(|| meta.get("eventId"))
        .or_else(|| meta.get("message_id"))
        .or_else(|| meta.get("id"))
        .and_then(json_scalar_string)
        .map(|id| format!("mcp_{id}"));
    let reply_token = meta
        .get("reply_to")
        .or_else(|| meta.get("replyToken"))
        .or_else(|| meta.get("message_id"))
        .and_then(json_scalar_string);

    Some(NormalizedInboundMessage {
        external_event_id,
        sender_id,
        sender_label,
        sender_identities: identities,
        chat_id,
        is_group,
        is_mentioned,
        text,
        reply_token,
    })
}

async fn shutdown_mcp_child(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        kill_process_group(pid);
    }
    let _killed = child.kill().await;
    let _waited = timeout(Duration::from_secs(2), child.wait()).await;
}

/// Runs a single stdio MCP Push Channel plugin subprocess until exit or shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_mcp_channel_session(
    bot_service: &BotService,
    bot_id: &BotId,
    connector_id: &BotConnectorId,
    command: &str,
    args: &[String],
    expected_binding_epoch: i64,
    handle_slot: Arc<Mutex<Option<McpChannelHandle>>>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> Result<(), String> {
    let trimmed_cmd = command.trim();
    if trimmed_cmd.is_empty() {
        return Err("MCP channel connector requires a non-empty mcpCommand".into());
    }

    let os_args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let resolved = resolve_windows_shim_command(Path::new(trimmed_cmd), &os_args);
    let mut cmd = Command::new(&resolved.program);
    cmd.args(&resolved.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    apply_isolated_mcp_env(&mut cmd, None);
    configure_isolated_command(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn MCP channel plugin `{trimmed_cmd}`: {e}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "MCP channel child missing stdin pipe".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "MCP channel child missing stdout pipe".to_owned())?;
    let mut reader = BufReader::new(stdout);

    // 1. Perform JSON-RPC 2.0 MCP `initialize` handshake.
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {
                "experimental": {
                    "pigcode": { "channel": true }
                }
            },
            "clientInfo": {
                "name": "pigcode-host",
                "version": env!("CARGO_PKG_VERSION"),
            }
        }
    });
    let init_line = format!("{init_req}\n");
    if let Err(err) = stdin.write_all(init_line.as_bytes()).await {
        shutdown_mcp_child(&mut child).await;
        return Err(format!("MCP initialize write failed: {err}"));
    }
    let _flushed = stdin.flush().await;

    let init_fut = timeout(MCP_INIT_TIMEOUT, async {
        loop {
            let Some(line) = read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES).await? else {
                return Err("MCP channel plugin exited before initialize response".to_owned());
            };
            if let Ok(val) = serde_json::from_str::<Value>(line.trim())
                && val.get("id").and_then(Value::as_u64) == Some(1)
            {
                if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
                    return Err(format!(
                        "MCP initialize error: {}",
                        truncate_chars(&redact_inline_secrets(&err.to_string()), 160)
                    ));
                }
                return Ok(());
            }
        }
    });
    let init_ok = tokio::select! {
        biased;
        res = shutdown_rx.changed() => {
            if res.is_err() || *shutdown_rx.borrow() {
                shutdown_mcp_child(&mut child).await;
                return Ok(());
            }
            Err("MCP initialize interrupted".to_owned())
        }
        r = init_fut => match r {
            Ok(inner) => inner,
            Err(_) => Err("MCP channel plugin initialize timed out".to_owned()),
        }
    };

    if let Err(err) = init_ok {
        shutdown_mcp_child(&mut child).await;
        return Err(err);
    }

    let initialized = format!(
        "{}\n",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    );
    if let Err(err) = stdin.write_all(initialized.as_bytes()).await {
        shutdown_mcp_child(&mut child).await;
        return Err(format!("MCP notifications/initialized write failed: {err}"));
    }
    let _flushed = stdin.flush().await;

    let (outbound_tx, mut outbound_rx) = mpsc::channel::<McpOutboundCall>(32);
    let handle = McpChannelHandle {
        tx: outbound_tx,
        next_id: Arc::new(AtomicU64::new(2)),
    };
    *handle_slot.lock().await = Some(handle);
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
        *handle_slot.lock().await = None;
        shutdown_mcp_child(&mut child).await;
        return Ok(());
    }

    // Dedicated stdout reader task so `tokio::select!` arms (outbound writes / shutdown) can
    // never cancel `read_bounded_line` mid-line and corrupt subsequent JSON-RPC framing.
    struct AbortOnDrop(tokio::task::JoinHandle<()>);
    impl Drop for AbortOnDrop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let (stdout_tx, mut stdout_rx) = mpsc::channel::<Result<Option<String>, String>>(64);
    let _reader_guard = AbortOnDrop(tokio::spawn(async move {
        loop {
            let res = read_bounded_line(&mut reader, MAX_MCP_LINE_BYTES).await;
            let stop = matches!(res, Ok(None) | Err(_));
            if stdout_tx.send(res).await.is_err() || stop {
                break;
            }
        }
    }));

    let mut pending_calls: HashMap<u64, oneshot::Sender<Result<String, String>>> = HashMap::new();
    let mut exit_err: Option<String> = None;

    let (stale_tx, mut stale_rx) = watch::channel(false);

    loop {
        tokio::select! {
            biased;
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            res = stale_rx.changed() => {
                if res.is_err() || *stale_rx.borrow() {
                    break;
                }
            }
            maybe_call = outbound_rx.recv() => {
                if let Some(call) = maybe_call {
                    pending_calls.retain(|_, tx| !tx.is_closed());
                    let write_res = timeout(MCP_STDIN_WRITE_TIMEOUT, async {
                        stdin.write_all(call.payload_line.as_bytes()).await?;
                        stdin.flush().await
                    })
                    .await;
                    match write_res {
                        Ok(Ok(())) => {
                            pending_calls.insert(call.id, call.resp_tx);
                        }
                        Ok(Err(err)) => {
                            let _sent = call
                                .resp_tx
                                .send(Err(format!("MCP stdin write error: {err}")));
                            exit_err = Some(format!("MCP plugin stdin closed: {err}"));
                            break;
                        }
                        Err(_) => {
                            let _sent = call
                                .resp_tx
                                .send(Err("MCP stdin write timed out".into()));
                            exit_err = Some("MCP plugin stdin write timed out".into());
                            break;
                        }
                    }
                }
            }
            maybe_read = stdout_rx.recv() => {
                let Some(read_res) = maybe_read else {
                    exit_err = Some("MCP channel plugin exited".into());
                    break;
                };
                match read_res {
                    Ok(None) => {
                        exit_err = Some("MCP channel plugin exited".into());
                        break;
                    }
                    Ok(Some(line)) => {
                        let Ok(val) = serde_json::from_str::<Value>(line.trim()) else {
                            continue;
                        };
                        // Response to our outbound `tools/call`?
                        if let Some(id) = val.get("id").and_then(Value::as_u64)
                            && let Some(resp_tx) = pending_calls.remove(&id)
                        {
                            if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
                                let _sent = resp_tx.send(Err(truncate_chars(
                                    &redact_inline_secrets(&err.to_string()),
                                    160,
                                )));
                            } else if val
                                .pointer("/result/isError")
                                .and_then(Value::as_bool)
                                == Some(true)
                            {
                                let err_preview = val
                                    .get("result")
                                    .map(|r| {
                                        truncate_chars(&redact_inline_secrets(&r.to_string()), 160)
                                    })
                                    .unwrap_or_else(|| "MCP tool returned isError=true".into());
                                let _sent = resp_tx.send(Err(err_preview));
                            } else {
                                let preview = val
                                    .get("result")
                                    .map(|r| {
                                        truncate_chars(&redact_inline_secrets(&r.to_string()), 160)
                                    })
                                    .unwrap_or_else(|| "ok".into());
                                let _sent = resp_tx.send(Ok(preview));
                            }
                            continue;
                        }
                        // Push notification from plugin! Accept spec canonical wire names plus
                        // Claude/Pigcode legacy compatibility names.
                        if let Some(method) = val.get("method").and_then(Value::as_str)
                            && matches!(
                                method,
                                "notifications/pigcode/channel.inbound"
                                    | "notifications/pigcode/connector.inboundEvent"
                                    | "notifications/pigcode/channel"
                                    | "notifications/claude/channel"
                            )
                            && let Some(params) = val.get("params")
                            && let Some(msg) = parse_mcp_channel_notification(params)
                        {
                            let svc = bot_service.clone();
                            let bid = bot_id.clone();
                            let cid = connector_id.clone();
                            let stop_tx = stale_tx.clone();
                            drop(tokio::spawn(async move {
                                match svc
                                    .dispatch_driver_inbound(bid, cid, expected_binding_epoch, msg)
                                    .await
                                {
                                    Ok(_) => {}
                                    Err(super::super::BotError::Conflict(ref err))
                                        if super::is_terminal_driver_conflict(err) =>
                                    {
                                        debug!(%err, "MCP channel connector became stale/disabled/archived; stopping session");
                                        let _sent = stop_tx.send(true);
                                    }
                                    Err(super::super::BotError::NotFound(_)) => {
                                        debug!("MCP channel connector deleted; stopping session");
                                        let _sent = stop_tx.send(true);
                                    }
                                    Err(err) => {
                                        debug!(%err, "MCP channel inbound dispatch error");
                                    }
                                }
                            }));
                        }
                    }
                    Err(err) => {
                        exit_err = Some(redact_inline_secrets(&err));
                        break;
                    }
                }
            }
        }
    }

    drop(_reader_guard);
    *handle_slot.lock().await = None;
    for (_, tx) in pending_calls {
        let _sent = tx.send(Err("MCP channel plugin session ended".into()));
    }
    shutdown_mcp_child(&mut child).await;

    match exit_err {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_channel_notification_parser_supports_pigcode_and_claude_shapes() {
        let params = json!({
            "content": "please review PR #42",
            "meta": {
                "sender_id": "wx_user_01",
                "sender_label": "Alice",
                "chat_id": "wx_dm_01",
                "is_group": false,
                "event_id": "ev_99"
            }
        });
        let msg = parse_mcp_channel_notification(&params).unwrap();
        assert_eq!(msg.external_event_id.as_deref(), Some("mcp_ev_99"));
        assert_eq!(msg.sender_id, "wx_user_01");
        assert_eq!(msg.sender_label, "Alice");
        assert_eq!(msg.chat_id.as_deref(), Some("wx_dm_01"));
        assert!(!msg.is_group);
        assert!(msg.is_mentioned);
        assert_eq!(msg.text, "please review PR #42");
    }
}
