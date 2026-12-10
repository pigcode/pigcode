//! Extensible ACP protocol hook registry (`AcpExtensionHandler` / `AcpExtensionRegistry`,
//! RFC 05 §4.3).
//!
//! Decouples core ACP protocol handling (`initialize`, `authenticate`, `session/*`) from
//! future vendor-specific ACP extensions (e.g. `cursor/*`, `_pigcode/*`, `zed/*`). Inbound
//! non-core JSON-RPC requests and notifications are dispatched by longest-matching method
//! prefix with controlled access to session metadata, canonical thread event emission, and
//! interactive `PendingRequest` callbacks, while cleanly falling back to
//! `JSONRPC_METHOD_NOT_FOUND` (requests) or ignored activity (notifications) when unhandled.

use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use pigcode_protocol::{NoticeLevel, RunId, ThreadEventPayload, ThreadId};
use serde_json::Value;
use thiserror::Error;
use tracing::{debug, warn};

use crate::agents::acp::connection::{
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JsonRpcError,
};
use crate::agents::adapter::{
    AgentError, AgentEvent, AgentInteractionHandler, ApprovalRequest, ApprovalResolution,
    BoxFuture, QuestionRequest, QuestionResolution, RunEventSink,
};

/// Core ACP methods/prefixes that extensions are never allowed to shadow.
const RESERVED_CORE_PREFIXES: &[&str] = &["initialize", "authenticate", "session/"];

/// Errors produced by ACP extension registration, execution, or context callbacks.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum AcpExtensionError {
    #[error("invalid ACP extension method prefix `{prefix}`: {reason}")]
    InvalidPrefix { prefix: String, reason: String },

    #[error("invalid ACP extension params: {message}")]
    InvalidParams {
        message: String,
        data: Option<Value>,
    },

    #[error("ACP extension RPC error ({code}): {message}")]
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },

    #[error("ACP extension capability unavailable: {message}")]
    Unavailable { message: String },

    #[error("ACP extension internal error: {message}")]
    Internal { message: String },

    #[error("ACP extension context error: {0}")]
    Context(#[from] AgentError),
}

impl AcpExtensionError {
    /// Creates an `InvalidParams` (`-32602`) extension error.
    #[must_use]
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::InvalidParams {
            message: message.into(),
            data: None,
        }
    }

    /// Creates an `Rpc` extension error with an explicit JSON-RPC error code and optional `data`.
    #[must_use]
    pub fn rpc(code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self::Rpc {
            code,
            message: message.into(),
            data,
        }
    }

    /// Creates an `Internal` (`-32603`) extension error.
    #[must_use]
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
        }
    }

    /// Converts this extension error into a wire JSON-RPC 2.0 error object suitable for
    /// replying to an Agent-initiated extension request without crashing the ACP session.
    #[must_use]
    pub fn to_jsonrpc_error(&self) -> JsonRpcError {
        match self {
            Self::InvalidParams { message, data } => JsonRpcError {
                code: JSONRPC_INVALID_PARAMS,
                message: message.clone(),
                data: data.clone(),
            },
            Self::Rpc {
                code,
                message,
                data,
            } => JsonRpcError {
                code: *code,
                message: message.clone(),
                data: data.clone(),
            },
            Self::InvalidPrefix { .. }
            | Self::Unavailable { .. }
            | Self::Internal { .. }
            | Self::Context(_) => JsonRpcError {
                code: JSONRPC_INTERNAL_ERROR,
                message: self.to_string(),
                data: None,
            },
        }
    }
}

/// Read-only metadata snapshot describing the active ACP session passed to extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpExtensionSessionMeta {
    pub agent_id: String,
    pub session_id: String,
    pub native_session_id: String,
    pub continuation_key: String,
    pub cwd: PathBuf,
    pub thread_id: Option<ThreadId>,
    pub run_id: Option<RunId>,
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
}

/// Optional direct callback for emitting canonical [`ThreadEventPayload`] items.
pub type ThreadEventEmitter =
    Arc<dyn Fn(ThreadEventPayload) -> BoxFuture<'static, Result<(), AgentError>> + Send + Sync>;

/// Controlled capability context exposed to [`AcpExtensionHandler`] invocations (RFC 05 §4.3).
///
/// Extensions can inspect session metadata, emit canonical thread events (via either a direct
/// [`ThreadEventEmitter`] or the active turn's [`RunEventSink`]), and trigger interactive
/// `PendingRequest` prompts (approvals / questions) via [`AgentInteractionHandler`].
#[derive(Clone)]
pub struct AcpExtensionContext {
    meta: AcpExtensionSessionMeta,
    event_sink: Option<Arc<dyn RunEventSink>>,
    thread_event_emitter: Option<ThreadEventEmitter>,
    interactions: Option<Arc<dyn AgentInteractionHandler>>,
}

impl fmt::Debug for AcpExtensionContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpExtensionContext")
            .field("meta", &self.meta)
            .field("has_event_sink", &self.event_sink.is_some())
            .field(
                "has_thread_event_emitter",
                &self.thread_event_emitter.is_some(),
            )
            .field("has_interactions", &self.interactions.is_some())
            .finish()
    }
}

impl AcpExtensionContext {
    /// Creates an extension context carrying session metadata without active turn callbacks.
    #[must_use]
    pub fn new(meta: AcpExtensionSessionMeta) -> Self {
        Self {
            meta,
            event_sink: None,
            thread_event_emitter: None,
            interactions: None,
        }
    }

    /// Attaches the active turn's [`RunEventSink`] for emitting normalized [`AgentEvent`]s.
    #[must_use]
    pub fn with_event_sink(mut self, sink: Arc<dyn RunEventSink>) -> Self {
        self.event_sink = Some(sink);
        self
    }

    /// Attaches a direct [`ThreadEventEmitter`] callback for emitting [`ThreadEventPayload`]s.
    #[must_use]
    pub fn with_thread_event_emitter(mut self, emitter: ThreadEventEmitter) -> Self {
        self.thread_event_emitter = Some(emitter);
        self
    }

    /// Attaches the active turn's [`AgentInteractionHandler`] (`ApprovalBridge`) for raising
    /// interactive approval and question `PendingRequest`s.
    #[must_use]
    pub fn with_interactions(mut self, interactions: Arc<dyn AgentInteractionHandler>) -> Self {
        self.interactions = Some(interactions);
        self
    }

    /// Returns read-only metadata for the active ACP session.
    #[must_use]
    pub fn meta(&self) -> &AcpExtensionSessionMeta {
        &self.meta
    }

    /// Returns `true` if any active-turn event or interaction callback is currently attached.
    #[must_use]
    pub fn has_active_turn(&self) -> bool {
        self.event_sink.is_some()
            || self.thread_event_emitter.is_some()
            || self.interactions.is_some()
    }

    /// Emits a normalized [`AgentEvent`] into the active turn's [`RunEventSink`].
    pub async fn emit_agent_event(&self, event: AgentEvent) -> Result<(), AcpExtensionError> {
        let Some(sink) = self.event_sink.as_ref() else {
            return Err(AcpExtensionError::Unavailable {
                message: "cannot emit AgentEvent outside an active ACP turn".to_owned(),
            });
        };
        sink.emit(event).await?;
        Ok(())
    }

    /// Emits a canonical [`ThreadEventPayload`] into the active thread timeline.
    ///
    /// Uses the explicit [`ThreadEventEmitter`] when provided; otherwise translates safe
    /// agent-originated timeline payloads (`MessageAssistant`, `Reasoning`, `ToolStarted`,
    /// `ToolCompleted`, `SubagentStarted`, `SubagentCompleted`, `PlanUpdated`, `Notice`) into
    /// [`AgentEvent`]s on the active [`RunEventSink`]. System lifecycle payloads (such as
    /// `RunCompleted` or `MessageUser`) are rejected unless an explicit emitter is attached.
    pub async fn emit_thread_event(
        &self,
        payload: ThreadEventPayload,
    ) -> Result<(), AcpExtensionError> {
        if let Some(emitter) = self.thread_event_emitter.as_ref() {
            emitter(payload).await?;
            return Ok(());
        }

        let Some(sink) = self.event_sink.as_ref() else {
            return Err(AcpExtensionError::Unavailable {
                message: "cannot emit ThreadEvent outside an active ACP turn".to_owned(),
            });
        };

        let event = thread_payload_to_agent_event(payload)?;
        sink.emit(event).await?;
        Ok(())
    }

    /// Convenience helper to emit a persisted [`ThreadEventPayload::Notice`] onto the timeline.
    pub async fn emit_notice(
        &self,
        key: Option<String>,
        message: impl Into<String>,
        level: Option<NoticeLevel>,
    ) -> Result<(), AcpExtensionError> {
        self.emit_thread_event(ThreadEventPayload::Notice {
            key,
            message: message.into(),
            level,
        })
        .await
    }

    /// Raises an interactive tool approval `PendingRequest` via the Host `ApprovalBridge`.
    pub async fn request_approval(
        &self,
        request: ApprovalRequest,
    ) -> Result<ApprovalResolution, AcpExtensionError> {
        let Some(interactions) = self.interactions.as_ref() else {
            return Err(AcpExtensionError::Unavailable {
                message: "cannot request approval outside an active ACP turn".to_owned(),
            });
        };
        Ok(interactions.request_approval(request).await?)
    }

    /// Raises an interactive user question `PendingRequest` via the Host `ApprovalBridge`.
    pub async fn request_question(
        &self,
        request: QuestionRequest,
    ) -> Result<QuestionResolution, AcpExtensionError> {
        let Some(interactions) = self.interactions.as_ref() else {
            return Err(AcpExtensionError::Unavailable {
                message: "cannot request user question outside an active ACP turn".to_owned(),
            });
        };
        Ok(interactions.request_question(request).await?)
    }
}

/// Extension handler trait for vendor-specific or Pigcode-specific ACP JSON-RPC methods
/// outside core ACP (RFC 05 §4.3).
pub trait AcpExtensionHandler: Send + Sync {
    /// Declares the method prefix owned by this extension (e.g. `"cursor/"` or `"_pigcode/"`).
    fn method_prefix(&self) -> &str;

    /// Handles an inbound non-core ACP JSON-RPC request.
    ///
    /// Returning `Ok(None)` declines the method so other matching handlers (or the default
    /// `JSONRPC_METHOD_NOT_FOUND` fallback) may handle it.
    fn handle_request<'a>(
        &'a self,
        _method: &'a str,
        _params: &'a Value,
        _ctx: &'a AcpExtensionContext,
    ) -> BoxFuture<'a, Result<Option<Value>, AcpExtensionError>> {
        Box::pin(async { Ok(None) })
    }

    /// Handles an inbound non-core ACP JSON-RPC notification.
    ///
    /// Returning `Ok(true)` marks the notification as consumed.
    fn handle_notification<'a>(
        &'a self,
        _method: &'a str,
        _params: &'a Value,
        _ctx: &'a AcpExtensionContext,
    ) -> BoxFuture<'a, Result<bool, AcpExtensionError>> {
        Box::pin(async { Ok(false) })
    }
}

/// Result of dispatching an inbound non-core ACP JSON-RPC request through [`AcpExtensionRegistry`].
#[derive(Debug, Clone, PartialEq)]
pub enum AcpExtensionRequestOutcome {
    /// A matching extension handled the request and produced a JSON-RPC `result` payload.
    Handled(Value),
    /// A matching extension claimed the request and failed with a structured JSON-RPC error.
    Error(JsonRpcError),
    /// No registered extension matched or accepted the request; caller should reply `-32601`.
    Unhandled,
}

/// Result of dispatching an inbound non-core ACP JSON-RPC notification through
/// [`AcpExtensionRegistry`].
#[derive(Debug, Clone, PartialEq)]
pub enum AcpExtensionNotificationOutcome {
    /// A matching extension consumed the notification.
    Handled,
    /// A matching extension returned an error (isolated from crashing the ACP turn).
    Error(AcpExtensionError),
    /// No registered extension matched or consumed the notification.
    Unhandled,
}

/// Thread-safe prefix-routing registry of [`AcpExtensionHandler`] implementations attached to
/// [`crate::agents::acp::AcpSession`] (RFC 05 §4.3).
#[derive(Clone, Default)]
pub struct AcpExtensionRegistry {
    handlers: Arc<RwLock<Vec<Arc<dyn AcpExtensionHandler>>>>,
}

impl fmt::Debug for AcpExtensionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcpExtensionRegistry")
            .field("prefixes", &self.registered_prefixes())
            .finish()
    }
}

impl AcpExtensionRegistry {
    /// Creates an empty extension registry (default for core ACP sessions).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an [`AcpExtensionHandler`] after validating its declared method prefix.
    pub fn register(&self, handler: Arc<dyn AcpExtensionHandler>) -> Result<(), AcpExtensionError> {
        validate_extension_prefix(handler.method_prefix())?;
        let mut guard = self
            .handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.push(handler);
        Ok(())
    }

    /// Returns the number of registered extension handlers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Returns `true` if no extension handlers are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns all registered method prefixes in registration order.
    #[must_use]
    pub fn registered_prefixes(&self) -> Vec<String> {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|h| h.method_prefix().to_owned())
            .collect()
    }

    /// Returns `true` if at least one registered handler's prefix matches `method`.
    #[must_use]
    pub fn has_handler_for(&self, method: &str) -> bool {
        self.handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|h| method.starts_with(h.method_prefix()))
    }

    /// Removes all registered handlers from the registry.
    pub fn clear(&self) {
        self.handlers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// Dispatches an inbound non-core JSON-RPC request to matching handlers in longest-prefix-first
    /// order (preserving registration order on ties).
    pub async fn dispatch_request(
        &self,
        method: &str,
        params: &Value,
        ctx: &AcpExtensionContext,
    ) -> AcpExtensionRequestOutcome {
        let candidates = self.matching_handlers(method);
        if candidates.is_empty() {
            return AcpExtensionRequestOutcome::Unhandled;
        }

        for handler in candidates {
            let prefix = handler.method_prefix().to_owned();
            match handler.handle_request(method, params, ctx).await {
                Ok(Some(result)) => {
                    debug!(
                        method,
                        prefix = %prefix,
                        session_id = %ctx.meta.session_id,
                        "ACP extension handled inbound request"
                    );
                    return AcpExtensionRequestOutcome::Handled(result);
                }
                Ok(None) => {
                    debug!(
                        method,
                        prefix = %prefix,
                        "ACP extension declined inbound request; continuing fallback chain"
                    );
                }
                Err(err) => {
                    warn!(
                        method,
                        prefix = %prefix,
                        session_id = %ctx.meta.session_id,
                        error = %err,
                        "ACP extension request handler returned error"
                    );
                    return AcpExtensionRequestOutcome::Error(err.to_jsonrpc_error());
                }
            }
        }

        AcpExtensionRequestOutcome::Unhandled
    }

    /// Dispatches an inbound non-core JSON-RPC notification to matching handlers in
    /// longest-prefix-first order (preserving registration order on ties).
    pub async fn dispatch_notification(
        &self,
        method: &str,
        params: &Value,
        ctx: &AcpExtensionContext,
    ) -> AcpExtensionNotificationOutcome {
        let candidates = self.matching_handlers(method);
        if candidates.is_empty() {
            return AcpExtensionNotificationOutcome::Unhandled;
        }

        for handler in candidates {
            let prefix = handler.method_prefix().to_owned();
            match handler.handle_notification(method, params, ctx).await {
                Ok(true) => {
                    debug!(
                        method,
                        prefix = %prefix,
                        session_id = %ctx.meta.session_id,
                        "ACP extension consumed inbound notification"
                    );
                    return AcpExtensionNotificationOutcome::Handled;
                }
                Ok(false) => {
                    debug!(
                        method,
                        prefix = %prefix,
                        "ACP extension declined inbound notification; continuing fallback chain"
                    );
                }
                Err(err) => {
                    warn!(
                        method,
                        prefix = %prefix,
                        session_id = %ctx.meta.session_id,
                        error = %err,
                        "ACP extension notification handler returned error (isolated)"
                    );
                    return AcpExtensionNotificationOutcome::Error(err);
                }
            }
        }

        AcpExtensionNotificationOutcome::Unhandled
    }

    fn matching_handlers(&self, method: &str) -> Vec<Arc<dyn AcpExtensionHandler>> {
        let guard = self
            .handlers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut matched: Vec<Arc<dyn AcpExtensionHandler>> = guard
            .iter()
            .filter(|h| method.starts_with(h.method_prefix()))
            .cloned()
            .collect();
        // Longest prefix wins; Rust's slice::sort_by_key is stable so registration order breaks ties.
        matched.sort_by_key(|h| std::cmp::Reverse(h.method_prefix().len()));
        matched
    }
}

fn validate_extension_prefix(prefix: &str) -> Result<(), AcpExtensionError> {
    if prefix.is_empty() || prefix.trim() != prefix {
        return Err(AcpExtensionError::InvalidPrefix {
            prefix: prefix.to_owned(),
            reason: "prefix must be non-empty without leading or trailing whitespace".to_owned(),
        });
    }
    if prefix
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(AcpExtensionError::InvalidPrefix {
            prefix: prefix.to_owned(),
            reason: "prefix must not contain whitespace or control characters".to_owned(),
        });
    }
    for reserved in RESERVED_CORE_PREFIXES {
        if prefix == *reserved || reserved.starts_with(prefix) {
            return Err(AcpExtensionError::InvalidPrefix {
                prefix: prefix.to_owned(),
                reason: format!("prefix collides with reserved core ACP namespace `{reserved}`"),
            });
        }
    }
    Ok(())
}

fn thread_payload_to_agent_event(
    payload: ThreadEventPayload,
) -> Result<AgentEvent, AcpExtensionError> {
    match payload {
        ThreadEventPayload::MessageAssistant {
            text,
            parent_tool_use_id,
        } => Ok(AgentEvent::MessageAssistant {
            text,
            parent_tool_use_id,
        }),
        ThreadEventPayload::Reasoning {
            text,
            parent_tool_use_id,
        } => Ok(AgentEvent::Reasoning {
            text,
            parent_tool_use_id,
        }),
        ThreadEventPayload::ToolStarted {
            tool_id,
            tool_name,
            summary,
            input,
            parent_tool_use_id,
        } => Ok(AgentEvent::ToolStarted {
            tool_id,
            tool_name,
            summary,
            input,
            parent_tool_use_id,
        }),
        ThreadEventPayload::ToolCompleted {
            tool_id,
            tool_name,
            is_error,
            output,
            parent_tool_use_id,
        } => Ok(AgentEvent::ToolCompleted {
            tool_id,
            tool_name,
            is_error,
            output,
            parent_tool_use_id,
        }),
        ThreadEventPayload::SubagentStarted {
            tool_id,
            name,
            prompt,
            ..
        } => Ok(AgentEvent::SubagentStarted {
            tool_id,
            name,
            prompt,
        }),
        ThreadEventPayload::SubagentCompleted {
            tool_id,
            is_error,
            summary,
            ..
        } => Ok(AgentEvent::SubagentCompleted {
            tool_id,
            is_error,
            summary,
        }),
        ThreadEventPayload::PlanUpdated { steps } => Ok(AgentEvent::PlanUpdated { steps }),
        ThreadEventPayload::Notice {
            key,
            message,
            level,
        } => Ok(AgentEvent::Notice {
            key,
            message,
            level,
        }),
        other => Err(AcpExtensionError::Unavailable {
            message: format!(
                "thread event payload `{other:?}` cannot be emitted through RunEventSink without an explicit ThreadEventEmitter"
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Mutex;

    use pigcode_protocol::{
        ApprovalDecision, ApprovalPayload, QuestionAnswer, QuestionItem, QuestionOption,
    };
    use serde_json::json;

    #[derive(Default)]
    struct RecordingSink {
        events: Mutex<Vec<AgentEvent>>,
    }

    impl RunEventSink for RecordingSink {
        fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
            Box::pin(async move {
                self.events
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(event);
                Ok(())
            })
        }
    }

    struct MockInteractions {
        approvals: Mutex<Vec<ApprovalRequest>>,
        questions: Mutex<Vec<QuestionRequest>>,
    }

    impl MockInteractions {
        fn new() -> Self {
            Self {
                approvals: Mutex::new(Vec::new()),
                questions: Mutex::new(Vec::new()),
            }
        }
    }

    impl AgentInteractionHandler for MockInteractions {
        fn request_approval<'a>(
            &'a self,
            request: ApprovalRequest,
        ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
            Box::pin(async move {
                self.approvals
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(request);
                Ok(ApprovalResolution::auto_allow())
            })
        }

        fn request_question<'a>(
            &'a self,
            request: QuestionRequest,
        ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
            Box::pin(async move {
                let qid = request
                    .questions
                    .first()
                    .map(|q| q.id.clone())
                    .unwrap_or_default();
                self.questions
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(request);
                Ok(QuestionResolution::answered(vec![QuestionAnswer {
                    question_id: qid,
                    selected: vec!["Option A".to_owned()],
                    custom_text: None,
                }]))
            })
        }
    }

    fn sample_meta() -> AcpExtensionSessionMeta {
        AcpExtensionSessionMeta {
            agent_id: "acp".to_owned(),
            session_id: "acp_sess_1".to_owned(),
            native_session_id: "native_1".to_owned(),
            continuation_key: "acp:demo".to_owned(),
            cwd: PathBuf::from("/tmp/project"),
            thread_id: Some(ThreadId("thr_1".to_owned())),
            run_id: Some(RunId("run_1".to_owned())),
            agent_name: Some("Demo ACP".to_owned()),
            agent_version: Some("1.0.0".to_owned()),
        }
    }

    struct PrefixEchoHandler {
        prefix: String,
        tag: String,
        decline_suffix: Option<String>,
    }

    impl AcpExtensionHandler for PrefixEchoHandler {
        fn method_prefix(&self) -> &str {
            &self.prefix
        }

        fn handle_request<'a>(
            &'a self,
            method: &'a str,
            params: &'a Value,
            ctx: &'a AcpExtensionContext,
        ) -> BoxFuture<'a, Result<Option<Value>, AcpExtensionError>> {
            Box::pin(async move {
                if let Some(ref suffix) = self.decline_suffix
                    && method.ends_with(suffix)
                {
                    return Ok(None);
                }
                if method.ends_with("/fail_params") {
                    return Err(AcpExtensionError::invalid_params("missing field `x`"));
                }
                if method.ends_with("/fail_custom") {
                    return Err(AcpExtensionError::rpc(
                        -32042,
                        "custom extension error",
                        Some(json!({ "hint": "retry" })),
                    ));
                }
                Ok(Some(json!({
                    "handledBy": self.tag,
                    "method": method,
                    "sessionId": ctx.meta().session_id,
                    "params": params,
                })))
            })
        }

        fn handle_notification<'a>(
            &'a self,
            method: &'a str,
            params: &'a Value,
            ctx: &'a AcpExtensionContext,
        ) -> BoxFuture<'a, Result<bool, AcpExtensionError>> {
            Box::pin(async move {
                if let Some(ref suffix) = self.decline_suffix
                    && method.ends_with(suffix)
                {
                    return Ok(false);
                }
                if method.ends_with("/fail") {
                    return Err(AcpExtensionError::internal("notification boom"));
                }
                let msg = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("ext-event");
                if ctx.has_active_turn() {
                    ctx.emit_notice(
                        Some(format!("ext:{}", self.tag)),
                        msg,
                        Some(NoticeLevel::Info),
                    )
                    .await?;
                }
                Ok(true)
            })
        }
    }

    struct InteractiveExtension;

    impl AcpExtensionHandler for InteractiveExtension {
        fn method_prefix(&self) -> &str {
            "_pigcode/"
        }

        fn handle_request<'a>(
            &'a self,
            method: &'a str,
            params: &'a Value,
            ctx: &'a AcpExtensionContext,
        ) -> BoxFuture<'a, Result<Option<Value>, AcpExtensionError>> {
            Box::pin(async move {
                match method {
                    "_pigcode/approve" => {
                        let tool = params
                            .get("tool")
                            .and_then(Value::as_str)
                            .unwrap_or("custom_tool");
                        let res = ctx
                            .request_approval(ApprovalRequest {
                                agent_request_id: Some("ext-req-1".to_owned()),
                                payload: ApprovalPayload {
                                    tool_name: tool.to_owned(),
                                    summary: Some("Extension approval".to_owned()),
                                    command: None,
                                    input: Some(params.clone()),
                                    risk_level: Some("medium".to_owned()),
                                    allows_session_grant: false,
                                },
                                permission_suggestions: None,
                                is_mode_switch: false,
                                forbid_auto_approve: false,
                            })
                            .await?;
                        Ok(Some(json!({
                            "allowed": res.is_allowed(),
                            "decision": res.decision,
                        })))
                    }
                    "_pigcode/ask" => {
                        let res = ctx
                            .request_question(QuestionRequest {
                                agent_request_id: Some("ext-q-1".to_owned()),
                                questions: vec![QuestionItem {
                                    id: "q1".to_owned(),
                                    header: Some("Confirm".to_owned()),
                                    question: "Choose a target".to_owned(),
                                    multi_select: false,
                                    options: vec![QuestionOption {
                                        label: "Option A".to_owned(),
                                        description: None,
                                    }],
                                }],
                            })
                            .await?;
                        Ok(Some(json!({
                            "answered": res.answered,
                            "selected": res.answers.first().map(|a| a.selected.clone()).unwrap_or_default(),
                        })))
                    }
                    _ => Ok(None),
                }
            })
        }
    }

    #[test]
    fn rejects_empty_whitespace_and_reserved_core_prefixes() {
        let registry = AcpExtensionRegistry::new();
        for bad in [
            "",
            "   ",
            "cursor/ ",
            "cursor/\n",
            "session/",
            "session",
            "initialize",
            "authenticate",
        ] {
            let err = registry
                .register(Arc::new(PrefixEchoHandler {
                    prefix: bad.to_owned(),
                    tag: "bad".to_owned(),
                    decline_suffix: None,
                }))
                .expect_err(&format!("prefix `{bad}` must be rejected"));
            assert!(matches!(err, AcpExtensionError::InvalidPrefix { .. }));
        }
        assert!(registry.is_empty());

        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "cursor/".to_owned(),
                tag: "cursor".to_owned(),
                decline_suffix: None,
            }))
            .expect("cursor/ valid");
        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "_pigcode/".to_owned(),
                tag: "pigcode".to_owned(),
                decline_suffix: None,
            }))
            .expect("_pigcode/ valid");
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.registered_prefixes(), vec!["cursor/", "_pigcode/"]);
        assert!(registry.has_handler_for("cursor/ping"));
        assert!(!registry.has_handler_for("zed/ping"));
    }

    #[tokio::test]
    async fn dispatches_longest_prefix_first_with_fallthrough_and_unhandled_fallback() {
        let registry = AcpExtensionRegistry::new();
        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "vendor/".to_owned(),
                tag: "broad".to_owned(),
                decline_suffix: Some("/nobody".to_owned()),
            }))
            .expect("register broad");
        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "vendor/ui/".to_owned(),
                tag: "specific".to_owned(),
                decline_suffix: Some("/pass".to_owned()),
            }))
            .expect("register specific");

        let ctx = AcpExtensionContext::new(sample_meta());

        // Specific longest prefix wins.
        let out = registry
            .dispatch_request("vendor/ui/open", &json!({"tab": 1}), &ctx)
            .await;
        match out {
            AcpExtensionRequestOutcome::Handled(val) => {
                assert_eq!(val["handledBy"], "specific");
                assert_eq!(val["sessionId"], "acp_sess_1");
            }
            other => panic!("expected Handled, got {other:?}"),
        }

        // Specific declines (`Ok(None)`) -> falls through to broader matching prefix.
        let out = registry
            .dispatch_request("vendor/ui/pass", &json!({}), &ctx)
            .await;
        match out {
            AcpExtensionRequestOutcome::Handled(val) => {
                assert_eq!(val["handledBy"], "broad");
            }
            other => panic!("expected Handled by broad fallback, got {other:?}"),
        }

        // All matching handlers decline -> Unhandled.
        let out = registry
            .dispatch_request("vendor/nobody", &json!({}), &ctx)
            .await;
        assert_eq!(out, AcpExtensionRequestOutcome::Unhandled);

        // Unknown prefix -> Unhandled.
        let out = registry
            .dispatch_request("unknown/method", &json!({}), &ctx)
            .await;
        assert_eq!(out, AcpExtensionRequestOutcome::Unhandled);
    }

    #[tokio::test]
    async fn isolates_request_and_notification_errors_into_structured_outcomes() {
        let registry = AcpExtensionRegistry::new();
        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "cursor/".to_owned(),
                tag: "cursor".to_owned(),
                decline_suffix: None,
            }))
            .expect("register cursor");
        let ctx = AcpExtensionContext::new(sample_meta());

        let invalid = registry
            .dispatch_request("cursor/fail_params", &json!({}), &ctx)
            .await;
        assert_eq!(
            invalid,
            AcpExtensionRequestOutcome::Error(JsonRpcError {
                code: JSONRPC_INVALID_PARAMS,
                message: "missing field `x`".to_owned(),
                data: None,
            })
        );

        let custom = registry
            .dispatch_request("cursor/fail_custom", &json!({}), &ctx)
            .await;
        assert_eq!(
            custom,
            AcpExtensionRequestOutcome::Error(JsonRpcError {
                code: -32042,
                message: "custom extension error".to_owned(),
                data: Some(json!({ "hint": "retry" })),
            })
        );

        let notif_err = registry
            .dispatch_notification("cursor/fail", &json!({}), &ctx)
            .await;
        assert!(matches!(
            notif_err,
            AcpExtensionNotificationOutcome::Error(AcpExtensionError::Internal { .. })
        ));
    }

    #[tokio::test]
    async fn context_emits_thread_events_and_raises_pending_requests() {
        let sink = Arc::new(RecordingSink::default());
        let interactions = Arc::new(MockInteractions::new());

        let registry = AcpExtensionRegistry::new();
        registry
            .register(Arc::new(PrefixEchoHandler {
                prefix: "zed/".to_owned(),
                tag: "zed".to_owned(),
                decline_suffix: Some("/skip".to_owned()),
            }))
            .expect("register zed");
        registry
            .register(Arc::new(InteractiveExtension))
            .expect("register interactive");

        let ctx = AcpExtensionContext::new(sample_meta())
            .with_event_sink(sink.clone())
            .with_interactions(interactions.clone());
        assert!(ctx.has_active_turn());

        // Notification emits Notice through RunEventSink.
        let notif = registry
            .dispatch_notification("zed/status", &json!({"message": "Indexing complete"}), &ctx)
            .await;
        assert_eq!(notif, AcpExtensionNotificationOutcome::Handled);

        let skipped = registry
            .dispatch_notification("zed/skip", &json!({}), &ctx)
            .await;
        assert_eq!(skipped, AcpExtensionNotificationOutcome::Unhandled);

        {
            let recorded = sink.events.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(recorded.len(), 1);
            assert_eq!(
                recorded[0],
                AgentEvent::Notice {
                    key: Some("ext:zed".to_owned()),
                    message: "Indexing complete".to_owned(),
                    level: Some(NoticeLevel::Info),
                }
            );
        }

        // Request invokes approval PendingRequest callback.
        let approval_res = registry
            .dispatch_request("_pigcode/approve", &json!({"tool": "deploy"}), &ctx)
            .await;
        match approval_res {
            AcpExtensionRequestOutcome::Handled(val) => {
                assert_eq!(val["allowed"], true);
                assert_eq!(val["decision"], json!(ApprovalDecision::AllowOnce));
            }
            other => panic!("expected Handled approval, got {other:?}"),
        }
        assert_eq!(
            interactions
                .approvals
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            1
        );

        // Request invokes question PendingRequest callback.
        let question_res = registry
            .dispatch_request("_pigcode/ask", &json!({}), &ctx)
            .await;
        match question_res {
            AcpExtensionRequestOutcome::Handled(val) => {
                assert_eq!(val["answered"], true);
                assert_eq!(val["selected"], json!(["Option A"]));
            }
            other => panic!("expected Handled question, got {other:?}"),
        }
        assert_eq!(
            interactions
                .questions
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            1
        );

        // Extensions cannot forge RunCompleted via RunEventSink fallback.
        let forged = ctx
            .emit_thread_event(ThreadEventPayload::RunCompleted {
                checkpoint_id: None,
            })
            .await;
        assert!(matches!(forged, Err(AcpExtensionError::Unavailable { .. })));

        // Direct ThreadEventEmitter receives ThreadEventPayload verbatim when attached.
        let captured = Arc::new(Mutex::new(Vec::<ThreadEventPayload>::new()));
        let captured_clone = Arc::clone(&captured);
        let direct_ctx = AcpExtensionContext::new(sample_meta()).with_thread_event_emitter(
            Arc::new(move |payload| {
                let bucket = Arc::clone(&captured_clone);
                Box::pin(async move {
                    bucket
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push(payload);
                    Ok(())
                })
            }),
        );
        direct_ctx
            .emit_notice(None, "direct notice", Some(NoticeLevel::Warning))
            .await
            .expect("emit via direct emitter");
        assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 1);

        // Out-of-turn context rejects emit / approval / question cleanly without panicking.
        let idle_ctx = AcpExtensionContext::new(sample_meta());
        assert!(!idle_ctx.has_active_turn());
        assert!(matches!(
            idle_ctx.emit_notice(None, "nope", None).await,
            Err(AcpExtensionError::Unavailable { .. })
        ));
        let idle_req = registry
            .dispatch_request("_pigcode/approve", &json!({"tool": "deploy"}), &idle_ctx)
            .await;
        assert!(matches!(
            idle_req,
            AcpExtensionRequestOutcome::Error(JsonRpcError {
                code: JSONRPC_INTERNAL_ERROR,
                ..
            })
        ));
    }
}
