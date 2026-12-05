//! In-process zero-port Chrome DevTools Protocol (CDP) bridge + per-tab diagnostic ring buffer.
//!
//! Designed to wrap CEF's `BrowserHost::send_dev_tools_message` + `DevToolsMessageObserver`
//! directly in-process (zero listening TCP ports, immune to Chrome 136+ port bans and port scanners).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI32, Ordering};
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
        }
    }

    /// Consumes a raw CDP event and records any error/exception/4xx/5xx diagnostic.
    pub fn ingest_cdp_event(&mut self, event: &CdpEvent) {
        match event.method.as_str() {
            "Runtime.consoleAPICalled" => {
                let level = event
                    .params
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("log");
                if matches!(level, "error" | "assert" | "warning") {
                    let message = event
                        .params
                        .get("args")
                        .and_then(Value::as_array)
                        .map(|args| {
                            args.iter()
                                .filter_map(|a| {
                                    a.get("value")
                                        .and_then(Value::as_str)
                                        .or_else(|| a.get("description").and_then(Value::as_str))
                                })
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| format!("console.{level}"));
                    self.push_console(level, message, None, None);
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
                if matches!(level, "error" | "warning") {
                    let text = entry
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("browser log error")
                        .to_owned();
                    let url = entry.get("url").and_then(Value::as_str).map(str::to_owned);
                    let line = entry
                        .get("lineNumber")
                        .and_then(Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok());
                    self.push_console(level, text, url, line);
                }
            }
            "Network.responseReceived" => {
                let resp = &event.params["response"];
                let status = resp
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|s| u16::try_from(s).ok())
                    .unwrap_or(0);
                if status >= 400 {
                    let url = resp
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("<unknown>")
                        .to_owned();
                    let reason = resp
                        .get("statusText")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("HTTP {status}"));
                    self.push_network(url, Some(status), reason);
                }
            }
            "Network.loadingFailed" => {
                let url = event
                    .params
                    .get("blockedReason")
                    .and_then(Value::as_str)
                    .or_else(|| event.params.get("requestId").and_then(Value::as_str))
                    .unwrap_or("<request>")
                    .to_owned();
                let reason = event
                    .params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .unwrap_or("loading failed")
                    .to_owned();
                self.push_network(url, None, reason);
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

    pub fn push_console(
        &mut self,
        level: &str,
        message: String,
        url: Option<String>,
        line: Option<u32>,
    ) -> ConsoleDiagnostic {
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
        diagnostic
    }

    pub fn push_network(
        &mut self,
        url: String,
        status: Option<u16>,
        reason: String,
    ) -> NetworkFailureDiagnostic {
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.network.len() >= self.max_entries {
            self.network.pop_front();
        }
        let diagnostic = NetworkFailureDiagnostic {
            seq,
            url,
            status,
            reason,
        };
        self.network.push_back(diagnostic.clone());
        diagnostic
    }
}

/// Low-level in-process CDP message sender (implemented by `CefBrowserHost::send_dev_tools_message`).
pub trait CdpTransport: Send + Sync {
    fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String>;
}

type PendingCdpWaiter = (String, oneshot::Sender<Result<Value, CdpError>>);
type PendingCdpMap = Arc<Mutex<HashMap<i32, PendingCdpWaiter>>>;

/// Async zero-port CDP session correlating monotonic IDs to `oneshot` futures + diagnostic buffer.
pub struct CdpSession {
    transport: Arc<dyn CdpTransport>,
    next_id: AtomicI32,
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

    /// Invokes a CDP method (`method`, `params`) over the in-process transport and awaits its result.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.insert(id, (method.to_owned(), tx));
        }

        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let raw = serde_json::to_vec(&payload).map_err(|e| CdpError::Transport(e.to_string()))?;
        if let Err(err) = self.transport.send_cdp_json(&raw) {
            self.pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            return Err(CdpError::Transport(err));
        }

        match tokio::time::timeout(self.default_timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(CdpError::Detached {
                method: method.to_owned(),
            }),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&id);
                Err(CdpError::Timeout {
                    method: method.to_owned(),
                    timeout_ms: self.default_timeout.as_millis() as u64,
                })
            }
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
