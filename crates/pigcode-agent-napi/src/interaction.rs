//! Non-blocking `ThreadsafeFunction` event sink and `oneshot::channel`-backed interaction bridge.
//!
//! Rust never awaits a JavaScript Promise directly for approvals or questions: instead it pushes
//! an [`InteractionRequestEnvelope`] via a non-blocking `ThreadsafeFunction` and awaits a
//! `oneshot::Receiver` inside `tokio::select!` alongside the turn's [`CancelSignal`] and the
//! runtime shutdown watch channel.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use napi::Status;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use pigcode_agents::{
    AgentError, AgentEvent, AgentInteractionHandler, ApprovalRequest, ApprovalResolution,
    BoxFuture, CancelSignal, QuestionRequest, QuestionResolution, RunEventSink,
};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use crate::dto::InteractionRequestEnvelope;

/// Single-argument, callee-unhandled JS callback `(json: string) => void`.
pub type StringCallback = ThreadsafeFunction<String, (), String, Status, false, false>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionKind {
    Approval,
    Question,
}

#[derive(Debug)]
pub enum InteractionResponse {
    Approval(ApprovalResolution),
    Question(QuestionResolution),
}

struct PendingInteraction {
    session_id: String,
    kind: InteractionKind,
    tx: oneshot::Sender<InteractionResponse>,
}

/// Shared registry of in-flight approval and question waiters owned by an `AgentRuntime`.
#[derive(Default)]
pub struct InteractionRegistry {
    pending: Mutex<HashMap<String, PendingInteraction>>,
}

impl InteractionRegistry {
    pub fn insert(
        &self,
        request_id: String,
        session_id: String,
        kind: InteractionKind,
        tx: oneshot::Sender<InteractionResponse>,
    ) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                request_id,
                PendingInteraction {
                    session_id,
                    kind,
                    tx,
                },
            );
    }

    pub fn remove(&self, request_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(request_id);
    }

    /// Cancels all pending interactions belonging to `session_id` by dropping their senders.
    pub fn cancel_session(&self, session_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, entry| entry.session_id != session_id);
    }

    /// Cancels every pending interaction (used during runtime shutdown).
    pub fn cancel_all(&self) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Resolves `request_id` with `response_json`.
    ///
    /// Returns `Ok(true)` if delivered, `Ok(false)` if no matching request was pending (or the
    /// waiter already cancelled), and `Err(message)` if `response_json` failed to parse (leaving
    /// the pending entry intact so the caller may retry).
    pub fn resolve(&self, request_id: &str, response_json: &str) -> Result<bool, String> {
        let mut guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(kind) = guard.get(request_id).map(|entry| entry.kind) else {
            return Ok(false);
        };
        let parsed = match kind {
            InteractionKind::Approval => serde_json::from_str::<ApprovalResolution>(response_json)
                .map(InteractionResponse::Approval)
                .map_err(|err| format!("invalid approval resolution JSON: {err}"))?,
            InteractionKind::Question => serde_json::from_str::<QuestionResolution>(response_json)
                .map(InteractionResponse::Question)
                .map_err(|err| format!("invalid question resolution JSON: {err}"))?,
        };
        let Some(entry) = guard.remove(request_id) else {
            return Ok(false);
        };
        drop(guard);
        Ok(entry.tx.send(parsed).is_ok())
    }
}

/// [`RunEventSink`] forwarding serialized [`AgentEvent`] JSON onto a JS `ThreadsafeFunction`.
pub struct NapiEventSink {
    callback: StringCallback,
}

impl NapiEventSink {
    pub fn new(callback: StringCallback) -> Self {
        Self { callback }
    }
}

impl RunEventSink for NapiEventSink {
    fn emit<'a>(&'a self, event: AgentEvent) -> BoxFuture<'a, Result<(), AgentError>> {
        let serialized = serde_json::to_string(&event);
        Box::pin(async move {
            let json = serialized.map_err(|err| AgentError::Internal {
                message: format!("failed to serialize agent event: {err}"),
            })?;
            let status = self
                .callback
                .call(json, ThreadsafeFunctionCallMode::NonBlocking);
            if status != Status::Ok {
                return Err(AgentError::Internal {
                    message: format!("failed to dispatch event to JS callback: {status}"),
                });
            }
            Ok(())
        })
    }
}

/// [`AgentInteractionHandler`] bridging approval/question requests to JS via `oneshot::channel`.
pub struct NapiInteractionHandler {
    registry: Arc<InteractionRegistry>,
    callback: Arc<Mutex<Option<StringCallback>>>,
    session_id: String,
    run_id: String,
    cancel: CancelSignal,
    shutdown_rx: watch::Receiver<bool>,
}

impl NapiInteractionHandler {
    pub fn new(
        registry: Arc<InteractionRegistry>,
        callback: Arc<Mutex<Option<StringCallback>>>,
        session_id: String,
        run_id: String,
        cancel: CancelSignal,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            registry,
            callback,
            session_id,
            run_id,
            cancel,
            shutdown_rx,
        }
    }

    async fn await_interaction(
        &self,
        kind: InteractionKind,
        request_id: String,
        envelope: InteractionRequestEnvelope,
    ) -> Result<InteractionResponse, AgentError> {
        if self.cancel.is_cancelled() {
            return Err(AgentError::Interrupted {
                reason: "turn interrupted before interaction request".to_owned(),
            });
        }
        if *self.shutdown_rx.borrow() {
            return Err(AgentError::Interrupted {
                reason: "runtime is shutting down".to_owned(),
            });
        }

        let payload_json =
            serde_json::to_string(&envelope).map_err(|err| AgentError::Internal {
                message: format!("failed to serialize interaction request: {err}"),
            })?;

        let (tx, rx) = oneshot::channel();
        self.registry
            .insert(request_id.clone(), self.session_id.clone(), kind, tx);

        let status = {
            let guard = self
                .callback
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(callback) = guard.as_ref() else {
                drop(guard);
                self.registry.remove(&request_id);
                return Err(AgentError::Interrupted {
                    reason: "session interaction handler is closed".to_owned(),
                });
            };
            callback.call(payload_json, ThreadsafeFunctionCallMode::NonBlocking)
        };
        if status != Status::Ok {
            self.registry.remove(&request_id);
            return Err(AgentError::Internal {
                message: format!("failed to dispatch interaction request to JS callback: {status}"),
            });
        }

        let mut shutdown_rx = self.shutdown_rx.clone();
        let shutdown_wait = async move {
            if *shutdown_rx.borrow() {
                return;
            }
            while shutdown_rx.changed().await.is_ok() {
                if *shutdown_rx.borrow() {
                    return;
                }
            }
        };

        tokio::select! {
            res = rx => match res {
                Ok(response) => Ok(response),
                Err(_) => Err(AgentError::Interrupted {
                    reason: "interaction request cancelled".to_owned(),
                }),
            },
            () = self.cancel.cancelled() => {
                self.registry.remove(&request_id);
                Err(AgentError::Interrupted {
                    reason: "turn interrupted while awaiting interaction".to_owned(),
                })
            }
            () = shutdown_wait => {
                self.registry.remove(&request_id);
                Err(AgentError::Interrupted {
                    reason: "runtime shutting down while awaiting interaction".to_owned(),
                })
            }
        }
    }
}

impl AgentInteractionHandler for NapiInteractionHandler {
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async move {
            let request_id = format!("req_{}", Uuid::new_v4());
            let envelope = InteractionRequestEnvelope::Approval {
                request_id: request_id.clone(),
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                payload: request,
            };
            match self
                .await_interaction(InteractionKind::Approval, request_id, envelope)
                .await?
            {
                InteractionResponse::Approval(resolution) => Ok(resolution),
                InteractionResponse::Question(_) => Err(AgentError::Internal {
                    message: "mismatched interaction response kind for approval".to_owned(),
                }),
            }
        })
    }

    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async move {
            let request_id = format!("req_{}", Uuid::new_v4());
            let envelope = InteractionRequestEnvelope::Question {
                request_id: request_id.clone(),
                session_id: self.session_id.clone(),
                run_id: self.run_id.clone(),
                payload: request,
            };
            match self
                .await_interaction(InteractionKind::Question, request_id, envelope)
                .await?
            {
                InteractionResponse::Question(resolution) => Ok(resolution),
                InteractionResponse::Approval(_) => Err(AgentError::Internal {
                    message: "mismatched interaction response kind for question".to_owned(),
                }),
            }
        })
    }
}
