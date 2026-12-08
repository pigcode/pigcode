//! In-process zero-port Chrome DevTools Protocol (CDP) bridge + per-tab diagnostic ring buffer.
//!
//! Designed to wrap CEF's `BrowserHost::send_dev_tools_message` + `DevToolsMessageObserver`
//! directly in-process (zero listening TCP ports, immune to Chrome 136+ port bans and port scanners).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::{broadcast, oneshot};

/// Errors emitted by [`CdpSession`].
#[derive(Debug, Error)]
pub enum CdpError {
    #[error("CDP transport failed to send message: {0}")]
    Transport(String),
    #[error("CDP method `{method}` returned error {code}: {message}")]
    Protocol {
        method: String,
        code: i64,
        message: String,
    },
    #[error("CDP session detached before `{method}` completed")]
    Detached { method: String },
    #[error("CDP method `{method}` timed out after {timeout_ms}ms")]
    Timeout { method: String, timeout_ms: u64 },
}

/// Raw CDP event emitted by `on_dev_tools_event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CdpEvent {
    pub method: String,
    pub params: Value,
}

/// Console error or uncaught JS exception captured from `Runtime.*` / `Log.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleDiagnostic {
    pub seq: u64,
    pub level: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Failed HTTP (4xx/5xx) or network-level loading failure captured from `Network.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NetworkFailureDiagnostic {
    pub seq: u64,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub reason: String,
}

/// HTTP network request entry (2xx/3xx/4xx/5xx or transport failure) captured from `Network.*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NetworkRequestEntry {
    pub seq: u64,
    pub method: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub ok: bool,
    pub reason: String,
}

/// Download item captured by CEF `DownloadHandler` or CDP `Browser.download*` / `Page.download*`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DownloadEntry {
    pub guid: String,
    pub url: String,
    pub suggested_filename: String,
    /// `"in_progress"`, `"completed"`, or `"canceled"`.
    pub state: String,
    #[serde(default)]
    pub received_bytes: u64,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
}

/// Delta of newly arrived Console/Network diagnostics since the previous agent action.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsDelta {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub console_errors: Vec<ConsoleDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network_failures: Vec<NetworkFailureDiagnostic>,
}

impl DiagnosticsDelta {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.console_errors.is_empty() && self.network_failures.is_empty()
    }
}

/// Per-tab bounded ring buffer capturing Console/JS errors and Network 4xx/5xx failures.
#[derive(Debug)]
pub struct DiagnosticsBuffer {
    max_entries: usize,
    next_seq: u64,
    last_drained_seq: u64,
    console: VecDeque<ConsoleDiagnostic>,
    network: VecDeque<NetworkFailureDiagnostic>,
    all_console: VecDeque<ConsoleDiagnostic>,
    all_network: VecDeque<NetworkRequestEntry>,
    pending_requests: VecDeque<(String, String, String)>,
}

impl DiagnosticsBuffer {
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(8),
            next_seq: 1,
            last_drained_seq: 0,
            console: VecDeque::new(),
            network: VecDeque::new(),
            all_console: VecDeque::new(),
            all_network: VecDeque::new(),
            pending_requests: VecDeque::new(),
        }
    }

    /// Consumes a raw CDP event and records Console messages and Network activity/failures.
    pub fn ingest_cdp_event(&mut self, event: &CdpEvent) {
        match event.method.as_str() {
            "Runtime.consoleAPICalled" => {
                let level = event
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("log");
                let message = event
                    .params
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|args| {
                        args.iter()
                            .filter_map(format_remote_object)
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("console.{level}"));
                if matches!(level, "error" | "assert" | "warning") {
                    self.push_console(level, message, None, None);
                } else {
                    self.push_all_console_only(level, message, None, None);
                }
            }
            "Runtime.exceptionThrown" => {
                let details = &event.params["exceptionDetails"];
                let text = details
                    .get("exception")
                    .and_then(|e| e.get("description"))
                    .and_then(Value::as_str)
                    .or_else(|| details.get("text").and_then(Value::as_str))
                    .unwrap_or("Uncaught exception")
                    .to_owned();
                let url = details
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let line = details
                    .get("lineNumber")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok());
                self.push_console("exception", text, url, line);
            }
            "Log.entryAdded" => {
                let entry = &event.params["entry"];
                let level = entry.get("level").and_then(Value::as_str).unwrap_or("info");
                let text = entry
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("browser log")
                    .to_owned();
                let url = entry.get("url").and_then(Value::as_str).map(str::to_owned);
                let line = entry
                    .get("lineNumber")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok());
                if matches!(level, "error" | "warning") {
                    self.push_console(level, text, url, line);
                } else {
                    self.push_all_console_only(level, text, url, line);
                }
            }
            "Network.requestWillBeSent" => {
                if let Some(req_id) = event.params.get("requestId").and_then(Value::as_str) {
                    let req = &event.params["request"];
                    let method = req
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or("GET")
                        .to_owned();
                    let url = Self::truncate_diag_str(
                        req.get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("<unknown>")
                            .to_owned(),
                        512,
                    );
                    if self.pending_requests.len() >= self.max_entries * 4 {
                        self.pending_requests.pop_front();
                    }
                    self.pending_requests
                        .push_back((req_id.to_owned(), method, url));
                }
            }
            "Network.responseReceived" => {
                let req_id = event
                    .params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let method = self
                    .lookup_request(req_id)
                    .map(|(m, _)| m)
                    .unwrap_or_else(|| "GET".to_owned());
                let resp = &event.params["response"];
                let status = resp
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|s| u16::try_from(s).ok())
                    .unwrap_or(0);
                let url = resp
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| self.lookup_request(req_id).map(|(_, u)| u))
                    .unwrap_or_else(|| "<unknown>".to_owned());
                let reason = resp
                    .get("statusText")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("HTTP {status}"));
                if status >= 400 {
                    self.push_network_with_method(&method, url, Some(status), reason);
                } else if status > 0 {
                    self.push_all_network_only(method, url, Some(status), true, reason);
                }
            }
            "Network.loadingFailed" => {
                let req_id = event
                    .params
                    .get("requestId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let (method, tracked_url) = self
                    .lookup_request(req_id)
                    .unwrap_or_else(|| ("GET".to_owned(), String::new()));
                let url = if !tracked_url.is_empty() {
                    tracked_url
                } else {
                    event
                        .params
                        .get("blockedReason")
                        .and_then(Value::as_str)
                        .or_else(|| event.params.get("requestId").and_then(Value::as_str))
                        .unwrap_or("<request>")
                        .to_owned()
                };
                let mut reason = event
                    .params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("loading failed")
                    .to_owned();
                if let Some(blocked) = event
                    .params
                    .get("blockedReason")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    reason = format!("{reason} ({blocked})");
                }
                self.push_network_with_method(&method, url, None, reason);
            }
            _ => {}
        }
    }

    /// Returns only diagnostics recorded since the last `drain_delta()` call.
    pub fn drain_delta(&mut self) -> DiagnosticsDelta {
        let delta = self.delta_since(self.last_drained_seq);
        self.last_drained_seq = self.sequence();
        delta
    }

    #[must_use]
    pub fn sequence(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Reads new entries for a live consumer without advancing the drain cursor.
    #[must_use]
    pub fn delta_since(&self, cutoff: u64) -> DiagnosticsDelta {
        let console_errors: Vec<_> = self
            .console
            .iter()
            .filter(|e| e.seq > cutoff)
            .cloned()
            .collect();
        let network_failures: Vec<_> = self
            .network
            .iter()
            .filter(|e| e.seq > cutoff)
            .cloned()
            .collect();
        DiagnosticsDelta {
            console_errors,
            network_failures,
        }
    }

    #[must_use]
    pub fn all_console(&self) -> Vec<ConsoleDiagnostic> {
        self.console.iter().cloned().collect()
    }

    #[must_use]
    pub fn all_network_failures(&self) -> Vec<NetworkFailureDiagnostic> {
        self.network.iter().cloned().collect()
    }

    fn truncate_diag_str(input: String, max_chars: usize) -> String {
        if input.chars().count() <= max_chars {
            return input;
        }
        let prefix: String = input.chars().take(max_chars.saturating_sub(3)).collect();
        format!("{prefix}...")
    }

    pub fn push_console(
        &mut self,
        level: &str,
        message: String,
        url: Option<String>,
        line: Option<u32>,
    ) -> ConsoleDiagnostic {
        let message = Self::truncate_diag_str(message, 1024);
        let url = url.map(|u| Self::truncate_diag_str(u, 512));
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.console.len() >= self.max_entries {
            self.console.pop_front();
        }
        let diagnostic = ConsoleDiagnostic {
            seq,
            level: level.to_owned(),
            message,
            url,
            line,
        };
        self.console.push_back(diagnostic.clone());
        if self.all_console.len() >= self.max_entries * 2 {
            self.all_console.pop_front();
        }
        self.all_console.push_back(diagnostic.clone());
        diagnostic
    }

    fn push_all_console_only(
        &mut self,
        level: &str,
        message: String,
        url: Option<String>,
        line: Option<u32>,
    ) {
        let message = Self::truncate_diag_str(message, 1024);
        let url = url.map(|u| Self::truncate_diag_str(u, 512));
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.all_console.len() >= self.max_entries * 2 {
            self.all_console.pop_front();
        }
        self.all_console.push_back(ConsoleDiagnostic {
            seq,
            level: level.to_owned(),
            message,
            url,
            line,
        });
    }

    fn lookup_request(&self, req_id: &str) -> Option<(String, String)> {
        if req_id.is_empty() {
            return None;
        }
        self.pending_requests
            .iter()
            .rev()
            .find(|(id, _, _)| id == req_id)
            .map(|(_, m, u)| (m.clone(), u.clone()))
    }

    pub fn push_network(
        &mut self,
        url: String,
        status: Option<u16>,
        reason: String,
    ) -> NetworkFailureDiagnostic {
        self.push_network_with_method("GET", url, status, reason)
    }

    pub fn push_network_with_method(
        &mut self,
        method: &str,
        url: String,
        status: Option<u16>,
        reason: String,
    ) -> NetworkFailureDiagnostic {
        let url = Self::truncate_diag_str(url, 512);
        let reason = Self::truncate_diag_str(reason, 512);
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.network.len() >= self.max_entries {
            self.network.pop_front();
        }
        let diagnostic = NetworkFailureDiagnostic {
            seq,
            url: url.clone(),
            status,
            reason: reason.clone(),
        };
        self.network.push_back(diagnostic.clone());
        if self.all_network.len() >= self.max_entries * 2 {
            self.all_network.pop_front();
        }
        self.all_network.push_back(NetworkRequestEntry {
            seq,
            method: method.to_owned(),
            url,
            status,
            ok: false,
            reason,
        });
        diagnostic
    }

    fn push_all_network_only(
        &mut self,
        method: String,
        url: String,
        status: Option<u16>,
        ok: bool,
        reason: String,
    ) {
        let url = Self::truncate_diag_str(url, 512);
        let reason = Self::truncate_diag_str(reason, 512);
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.all_network.len() >= self.max_entries * 2 {
            self.all_network.pop_front();
        }
        self.all_network.push_back(NetworkRequestEntry {
            seq,
            method,
            url,
            status,
            ok,
            reason,
        });
    }

    #[must_use]
    pub fn query_console(
        &mut self,
        only_errors: bool,
        pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<ConsoleDiagnostic> {
        let pat = pattern.map(str::to_ascii_lowercase);
        let items: Vec<ConsoleDiagnostic> = self
            .all_console
            .iter()
            .filter(|c| {
                (!only_errors
                    || matches!(
                        c.level.as_str(),
                        "error" | "exception" | "assert" | "warning"
                    ))
                    && pat
                        .as_deref()
                        .is_none_or(|p| c.message.to_ascii_lowercase().contains(p))
            })
            .rev()
            .take(limit.clamp(1, 500))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if clear {
            self.all_console.clear();
            self.console.clear();
        }
        items
    }

    #[must_use]
    pub fn query_network(
        &mut self,
        only_errors: bool,
        url_pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<NetworkRequestEntry> {
        let pat = url_pattern.map(str::to_ascii_lowercase);
        let items: Vec<NetworkRequestEntry> = self
            .all_network
            .iter()
            .filter(|n| {
                (!only_errors || !n.ok)
                    && pat
                        .as_deref()
                        .is_none_or(|p| n.url.to_ascii_lowercase().contains(p))
            })
            .rev()
            .take(limit.clamp(1, 500))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if clear {
            self.all_network.clear();
            self.network.clear();
        }
        items
    }
}

fn format_remote_object(arg: &Value) -> Option<String> {
    if let Some(v) = arg.get("value") {
        return match v {
            Value::String(s) => Some(s.clone()),
            Value::Null => Some("null".to_owned()),
            other => Some(other.to_string()),
        };
    }
    arg.get("description")
        .and_then(Value::as_str)
        .or_else(|| arg.get("unserializableValue").and_then(Value::as_str))
        .map(str::to_owned)
}

/// Low-level in-process CDP message sender (implemented by `CefBrowserHost::send_dev_tools_message`).
pub trait CdpTransport: Send + Sync {
    fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String>;
}

type PendingCdpWaiter = (String, oneshot::Sender<Result<Value, CdpError>>);
type PendingCdpMap = Arc<Mutex<HashMap<i32, PendingCdpWaiter>>>;

#[derive(Clone)]
pub(crate) struct JavascriptDialog {
    pub sequence: u64,
    pub id: Option<u64>,
    pub kind: String,
    pub message: String,
    pub url: String,
}

struct PendingCall<'a> {
    pending: &'a PendingCdpMap,
    id: i32,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.id);
    }
}

/// Track only navigations of this tab's main frame. A subframe or a link
/// opening another tab must not interrupt work in the current document.
#[derive(Default)]
struct MainFrameNavigation {
    frame_id: String,
    revision: u64,
    pending: bool,
}

impl MainFrameNavigation {
    fn observe(&mut self, event: &CdpEvent) -> bool {
        let top = event.params["frameId"]
            .as_str()
            .is_some_and(|id| id == self.frame_id);
        match event.method.as_str() {
            "Page.frameNavigated" => {
                let frame = &event.params["frame"];
                if frame.get("parentId").is_some() {
                    return false;
                }
                let Some(id) = frame["id"].as_str() else {
                    return false;
                };
                self.frame_id = id.to_owned();
            }
            "Page.navigatedWithinDocument" if top => {}
            "Page.frameStartedNavigating" if top => {
                self.pending = true;
                return true;
            }
            "Page.frameRequestedNavigation"
                if top && event.params["disposition"] == "currentTab" =>
            {
                self.pending = true;
                return true;
            }
            "Page.frameStoppedLoading" if top && self.pending => {
                self.pending = false;
                return true;
            }
            _ => return false,
        }
        self.pending = false;
        self.revision = self.revision.wrapping_add(1);
        true
    }
}

/// Async zero-port CDP session correlating monotonic IDs to `oneshot` futures + diagnostic buffer.
pub struct CdpSession {
    transport: Arc<dyn CdpTransport>,
    next_id: AtomicI32,
    document_epoch: AtomicU64,
    navigation: tokio::sync::watch::Sender<MainFrameNavigation>,
    dialog: tokio::sync::watch::Sender<Option<JavascriptDialog>>,
    downloads: tokio::sync::watch::Sender<Vec<DownloadEntry>>,
    next_dialog: AtomicU64,
    pending: PendingCdpMap,
    events_tx: broadcast::Sender<CdpEvent>,
    diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
    default_timeout: Duration,
}

impl CdpSession {
    #[must_use]
    pub fn new(transport: Arc<dyn CdpTransport>) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            transport,
            next_id: AtomicI32::new(1),
            document_epoch: AtomicU64::new(0),
            navigation: tokio::sync::watch::channel(MainFrameNavigation::default()).0,
            dialog: tokio::sync::watch::channel(None).0,
            downloads: tokio::sync::watch::channel(Vec::new()).0,
            next_dialog: AtomicU64::new(1),
            pending: Arc::new(Mutex::new(HashMap::new())),
            events_tx,
            diagnostics: Arc::new(Mutex::new(DiagnosticsBuffer::new(200))),
            default_timeout: Duration::from_secs(15),
        }
    }

    #[must_use]
    pub fn subscribe_events(&self) -> broadcast::Receiver<CdpEvent> {
        self.events_tx.subscribe()
    }

    pub fn invalidate_observations(&self) {
        self.document_epoch.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn remember_main_frame(&self, id: &str) {
        self.navigation.send_if_modified(|state| {
            if state.frame_id == id {
                return false;
            }
            state.frame_id = id.to_owned();
            true
        });
    }

    pub(crate) fn navigation_revision(&self) -> u64 {
        self.navigation.borrow().revision
    }

    pub(crate) fn main_frame_navigation_pending(&self) -> bool {
        self.navigation.borrow().pending
    }

    pub(crate) async fn main_frame_navigated_since(&self, revision: u64) -> bool {
        let mut events = self.navigation.subscribe();
        // Chromium can acknowledge mouseReleased before committing the link.
        // Do not send the next action during a pending main-frame navigation.
        // If loading is slow, return control to the caller for a fresh observation.
        let settled = events.wait_for(|state| state.revision != revision || !state.pending);
        match tokio::time::timeout(Duration::from_secs(2), settled).await {
            Ok(Ok(state)) => state.revision != revision,
            _ => true,
        }
    }

    pub(crate) fn document_epoch(&self) -> u64 {
        self.document_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn dialog(&self) -> Option<JavascriptDialog> {
        self.dialog.borrow().clone()
    }

    pub(crate) async fn confirm_dialog_reply(&self, sequence: u64) -> Result<(), String> {
        let mut changes = self.dialog.subscribe();
        tokio::time::timeout(
            Duration::from_secs(3),
            changes.wait_for(|dialog| dialog.as_ref().is_none_or(|d| d.sequence != sequence)),
        )
        .await
        .map_err(|_| "回应已发送，但浏览器未确认对话框关闭，请重新观察".to_owned())?
        .map(|_| ())
        .map_err(|_| "浏览器会话已关闭".to_owned())
    }
    pub(crate) fn dialog_open(&self) -> bool {
        self.dialog.borrow().is_some()
    }

    // Chromium can suspend the reply to the input that opened a modal. Leave
    // the dialog open for the next explicit decision and release the waiter.
    pub(crate) async fn input(&self, method: &str, params: Value) -> Result<Option<Value>, String> {
        let mut dialog = self.dialog.subscribe();
        if dialog.borrow().is_some() {
            return Ok(None);
        }
        tokio::select! {
            biased;
            _ = dialog.wait_for(Option::is_some) => Ok(None),
            result = self.call(method, params) => result.map(Some).map_err(|e| e.to_string()),
        }
    }

    /// Invokes a CDP method (`method`, `params`) over the in-process transport and awaits its result.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.call_with_timeout(method, params, self.default_timeout)
            .await
    }

    /// Chromium can defer initial domain attachment while a new browser profile starts.
    pub async fn call_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(id, (method.to_owned(), tx));
        }

        let _cleanup = PendingCall {
            pending: &self.pending,
            id,
        };
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let raw = serde_json::to_vec(&payload).map_err(|e| CdpError::Transport(e.to_string()))?;
        self.transport
            .send_cdp_json(&raw)
            .map_err(CdpError::Transport)?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(CdpError::Detached {
                method: method.to_owned(),
            }),
            Err(_) => Err(CdpError::Timeout {
                method: method.to_owned(),
                timeout_ms: timeout.as_millis() as u64,
            }),
        }
    }

    /// Invoked by CEF `DevToolsMessageObserver::on_dev_tools_method_result`.
    pub fn handle_method_result(&self, id: i32, success: bool, body: Value) {
        let waiter = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&id);
        let Some((method, tx)) = waiter else {
            return;
        };
        if success {
            if tx.send(Ok(body)).is_err() {
                tracing::debug!(id, "CDP caller dropped before result delivery");
            }
        } else {
            let code = body.get("code").and_then(Value::as_i64).unwrap_or(-32000);
            let message = body
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("CDP protocol error")
                .to_owned();
            if tx
                .send(Err(CdpError::Protocol {
                    method,
                    code,
                    message,
                }))
                .is_err()
            {
                tracing::debug!(id, "CDP caller dropped before error delivery");
            }
        }
    }

    /// Invoked by CEF `DevToolsMessageObserver::on_dev_tools_event`.
    pub fn handle_event(&self, method: impl Into<String>, params: Value) {
        let event = CdpEvent {
            method: method.into(),
            params,
        };
        if event.method.starts_with("Page.") {
            self.navigation
                .send_if_modified(|state| state.observe(&event));
        }
        match event.method.as_str() {
            "Page.javascriptDialogOpening" => {
                let id = event.params["pigcodeDialogId"].as_u64();
                if id.is_some() && self.dialog.borrow().as_ref().is_some_and(|d| d.id == id) {
                    return;
                }
                self.dialog.send_replace(Some(JavascriptDialog {
                    sequence: self.next_dialog.fetch_add(1, Ordering::Relaxed),
                    id: event.params["pigcodeDialogId"].as_u64(),
                    kind: event.params["type"].as_str().unwrap_or_default().to_owned(),
                    url: event.params["url"].as_str().unwrap_or_default().to_owned(),
                    message: event.params["message"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(512)
                        .collect(),
                }));
            }
            "Page.javascriptDialogClosed" => {
                self.dialog.send_replace(None);
            }
            "Browser.downloadWillBegin" | "Page.downloadWillBegin" => {
                let guid = event.params["guid"].as_str().unwrap_or_default().to_owned();
                if !guid.is_empty() {
                    self.record_download_update(DownloadEntry {
                        guid,
                        url: event.params["url"].as_str().unwrap_or_default().to_owned(),
                        suggested_filename: event.params["suggestedFilename"]
                            .as_str()
                            .unwrap_or("download")
                            .to_owned(),
                        state: "in_progress".to_owned(),
                        received_bytes: 0,
                        total_bytes: 0,
                        saved_path: None,
                    });
                }
            }
            "Browser.downloadProgress" | "Page.downloadProgress" => {
                let guid = event.params["guid"].as_str().unwrap_or_default().to_owned();
                if !guid.is_empty() {
                    let state = event.params["state"]
                        .as_str()
                        .unwrap_or("in_progress")
                        .to_ascii_lowercase();
                    let received = event.params["receivedBytes"].as_u64().unwrap_or(0);
                    let total = event.params["totalBytes"].as_u64().unwrap_or(0);
                    let file_path = event.params["filePath"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    self.downloads.send_modify(|list| {
                        if let Some(existing) = list.iter_mut().find(|d| d.guid == guid) {
                            existing.state = state;
                            existing.received_bytes = received;
                            existing.total_bytes = total;
                            if file_path.is_some() {
                                existing.saved_path = file_path;
                            }
                        } else {
                            list.push(DownloadEntry {
                                guid,
                                url: String::new(),
                                suggested_filename: file_path
                                    .as_deref()
                                    .and_then(|p| std::path::Path::new(p).file_name())
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| "download".to_owned()),
                                state,
                                received_bytes: received,
                                total_bytes: total,
                                saved_path: file_path,
                            });
                        }
                    });
                }
            }
            _ => {}
        }
        if event.method == "Page.navigatedWithinDocument"
            || (event.method == "Page.frameNavigated"
                && event
                    .params
                    .get("frame")
                    .is_some_and(|frame| frame.get("parentId").is_none()))
        {
            self.document_epoch.fetch_add(1, Ordering::AcqRel);
        }
        {
            let mut diag = self
                .diagnostics
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            diag.ingest_cdp_event(&event);
        }
        if self.events_tx.send(event).is_err() {
            tracing::trace!("no active subscribers for CDP event");
        }
    }

    /// Invoked on tab close / `on_dev_tools_agent_detached`: wakes all in-flight futures cleanly.
    pub fn handle_detached(&self) {
        self.dialog.send_replace(None);
        self.document_epoch.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (_, (method, tx)) in guard.drain() {
            if tx.send(Err(CdpError::Detached { method })).is_err() {
                tracing::trace!("CDP caller already dropped before detach");
            }
        }
    }

    /// Drains only Console/Network errors emitted since the previous call.
    #[must_use]
    pub fn drain_diagnostics_delta(&self) -> DiagnosticsDelta {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain_delta()
    }

    /// Queries captured console messages (`log`/`info`/`debug`/`warning`/`error`) with optional filter.
    #[must_use]
    pub fn query_console_messages(
        &self,
        only_errors: bool,
        pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<ConsoleDiagnostic> {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .query_console(only_errors, pattern, limit, clear)
    }

    /// Records or updates a download item (invoked by CEF `DownloadHandler` IPC events or CDP).
    pub fn record_download_update(&self, entry: DownloadEntry) {
        self.downloads.send_modify(|list| {
            if let Some(existing) = list.iter_mut().find(|d| d.guid == entry.guid) {
                if !entry.url.is_empty() {
                    existing.url = entry.url;
                }
                if !entry.suggested_filename.is_empty() {
                    existing.suggested_filename = entry.suggested_filename;
                }
                existing.state = entry.state;
                existing.received_bytes = entry.received_bytes;
                existing.total_bytes = entry.total_bytes;
                if entry.saved_path.is_some() {
                    existing.saved_path = entry.saved_path;
                }
            } else {
                if list.len() >= 100 {
                    list.remove(0);
                }
                list.push(entry);
            }
        });
    }

    /// Returns all downloads observed for this tab so far.
    #[must_use]
    pub fn list_downloads(&self) -> Vec<DownloadEntry> {
        self.downloads.borrow().clone()
    }

    /// Waits until a download completes (or cancels) after `min_completed_count`, up to `timeout_ms`.
    pub async fn wait_for_download(
        &self,
        already_completed_guids: &[String],
        timeout_ms: u64,
    ) -> Result<DownloadEntry, String> {
        let mut rx = self.downloads.subscribe();
        let find_new = |list: &[DownloadEntry]| -> Option<DownloadEntry> {
            list.iter()
                .rev()
                .find(|d| {
                    matches!(d.state.as_str(), "completed" | "canceled")
                        && !already_completed_guids.iter().any(|g| g == &d.guid)
                })
                .cloned()
        };
        if let Some(done) = find_new(&rx.borrow()) {
            return Ok(done);
        }
        let deadline = Duration::from_millis(timeout_ms.clamp(100, 60_000));
        tokio::time::timeout(deadline, async {
            loop {
                rx.changed()
                    .await
                    .map_err(|_| "浏览器会话已关闭".to_owned())?;
                if let Some(done) = find_new(&rx.borrow()) {
                    return Ok(done);
                }
            }
        })
        .await
        .map_err(|_| format!("等待文件下载超时（{timeout_ms}ms）"))?
    }

    /// Queries captured HTTP network requests (`2xx`–`5xx` + transport failures) with optional URL filter.
    #[must_use]
    pub fn query_network_requests(
        &self,
        only_errors: bool,
        url_pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<NetworkRequestEntry> {
        self.diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .query_network(only_errors, url_pattern, limit, clear)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LoopbackCdp {
        responder: Mutex<Option<Arc<CdpSession>>>,
    }

    impl CdpTransport for LoopbackCdp {
        fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String> {
            let val: Value = serde_json::from_slice(utf8_json).map_err(|e| e.to_string())?;
            let id = val["id"].as_i64().unwrap() as i32;
            let method = val["method"].as_str().unwrap_or("");
            let session = self.responder.lock().unwrap().clone().unwrap();
            if method == "Page.navigate" {
                session.handle_method_result(id, true, json!({ "frameId": "f1" }));
            } else {
                session.handle_method_result(
                    id,
                    false,
                    json!({ "code": -32601, "message": "unknown method" }),
                );
            }
            Ok(())
        }
    }

    #[tokio::test]
    async fn cdp_session_correlates_calls_and_tracks_diagnostics_deltas() {
        let transport = Arc::new(LoopbackCdp {
            responder: Mutex::new(None),
        });
        let session = Arc::new(CdpSession::new(transport.clone()));
        *transport.responder.lock().unwrap() = Some(session.clone());

        let ok = session
            .call("Page.navigate", json!({ "url": "http://localhost:5173" }))
            .await
            .expect("navigate");
        assert_eq!(ok["frameId"], "f1");

        let err = session.call("Unknown.method", json!({})).await.unwrap_err();
        assert!(matches!(err, CdpError::Protocol { code: -32601, .. }));

        session.handle_event(
            "Runtime.exceptionThrown",
            json!({ "exceptionDetails": { "text": "TypeError: undefined", "lineNumber": 42 } }),
        );
        session.handle_event(
            "Network.responseReceived",
            json!({ "response": { "url": "http://localhost:5173/api/users", "status": 500, "statusText": "Internal Server Error" } }),
        );

        let delta1 = session.drain_diagnostics_delta();
        assert_eq!(delta1.console_errors.len(), 1);
        assert_eq!(delta1.console_errors[0].line, Some(42));
        assert_eq!(delta1.network_failures.len(), 1);
        assert_eq!(delta1.network_failures[0].status, Some(500));

        // Second drain returns empty until new errors occur.
        assert!(session.drain_diagnostics_delta().is_empty());
    }
}
