//! Interactive tool approval and user-question bridge (`req_<uuid>` <-> `oneshot::Sender`),
//! built-in read-only `thread_read` auto-approval, and deadlock-free cancellation / host shutdown
//! rejection (RFC 02 §5.1).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use pigcode_protocol::{
    ApprovalDecision, ErrorCode, HostEvent, PendingRequestKind, PendingRequestView, QuestionAnswer,
    RequestActionState, RequestId, RunId, RunStatus, ThreadEventPayload, ThreadId,
};
use serde_json::json;
use thiserror::Error;
use tokio::sync::{broadcast, oneshot};
use tracing::{debug, warn};

use crate::agents::adapter::{
    AgentError, AgentInteractionHandler, ApprovalRequest, ApprovalResolution, BoxFuture,
    CancelSignal, QuestionRequest, QuestionResolution,
};
use crate::agents::mcp_bridge::BUILTIN_TOOL_THREAD_READ;
use crate::storage::{
    ItemAttribution, NewPendingRequest, NewThreadEvent, RunStatusUpdate, StorageError,
    StorageHandle,
};

/// Built-in read-only tool names automatically approved without user interaction (RFC 02 §5.1).
pub const BUILTIN_AUTO_APPROVE_TOOLS: &[&str] = &[BUILTIN_TOOL_THREAD_READ];

/// Returns `true` if `tool_name` refers to a built-in read-only tool eligible for automatic
/// approval (exact `thread_read` or MCP-namespaced `*__thread_read`).
#[must_use]
pub fn is_auto_approved_tool(tool_name: &str) -> bool {
    let normalized = tool_name.trim().to_ascii_lowercase();
    BUILTIN_AUTO_APPROVE_TOOLS
        .iter()
        .any(|builtin| normalized == *builtin || normalized.ends_with(&format!("__{builtin}")))
}

/// Interactive wait state transitions reported to the scheduler so stall timers pause while
/// waiting for human approval or question answers and resume immediately upon resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionWaitState {
    WaitingApproval,
    WaitingInput,
    Resumed,
}

/// Callback invoked whenever a run enters or leaves an interactive human wait state.
pub type InteractionStateHook = Arc<dyn Fn(InteractionWaitState) + Send + Sync>;

/// Errors returned by [`ApprovalBridge`] operations.
#[derive(Debug, Error)]
pub enum ApprovalError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    #[error("pending request not found: {}", .0.0)]
    NotFound(RequestId),

    #[error(
        "pending request {} has kind {found:?}, expected {expected:?}",
        request_id.0
    )]
    KindMismatch {
        request_id: RequestId,
        expected: PendingRequestKind,
        found: PendingRequestKind,
    },

    #[error("approval bridge is shutting down")]
    ShuttingDown,
}

impl ApprovalError {
    /// Maps this error onto the canonical wire [`ErrorCode`].
    #[must_use]
    pub const fn to_error_code(&self) -> ErrorCode {
        match self {
            Self::Storage(err) => err.to_error_code(),
            Self::NotFound(_) => ErrorCode::NotFound,
            Self::KindMismatch { .. } => ErrorCode::InvalidParams,
            Self::ShuttingDown => ErrorCode::Conflict,
        }
    }
}

enum WaiterSender {
    Approval(oneshot::Sender<ApprovalResolution>),
    Question(oneshot::Sender<QuestionResolution>),
}

struct PendingWaiter {
    thread_id: ThreadId,
    run_id: RunId,
    permission_suggestions: Option<serde_json::Value>,
    sender: WaiterSender,
}

#[derive(Default)]
struct BridgeState {
    shutting_down: bool,
    waiters: HashMap<RequestId, PendingWaiter>,
}

/// Central bridge mapping persisted `pending_requests.id` (`req_<uuid>`) rows to in-flight
/// `tokio::sync::oneshot` channels for interactive tool approvals and `AskUserQuestion` flows.
#[derive(Clone)]
pub struct ApprovalBridge {
    storage: StorageHandle,
    events_tx: broadcast::Sender<HostEvent>,
    state: Arc<Mutex<BridgeState>>,
}

impl fmt::Debug for ApprovalBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (shutting_down, pending_count) = {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (guard.shutting_down, guard.waiters.len())
        };
        f.debug_struct("ApprovalBridge")
            .field("shutting_down", &shutting_down)
            .field("pending_waiters", &pending_count)
            .finish()
    }
}

impl ApprovalBridge {
    /// Creates a new [`ApprovalBridge`] backed by `storage` and broadcasting lifecycle updates
    /// onto `events_tx`.
    #[must_use]
    pub fn new(storage: StorageHandle, events_tx: broadcast::Sender<HostEvent>) -> Self {
        Self {
            storage,
            events_tx,
            state: Arc::new(Mutex::new(BridgeState::default())),
        }
    }

    /// Returns the number of currently blocked in-memory approval/question waiters.
    #[must_use]
    pub fn pending_waiter_count(&self) -> usize {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.waiters.len()
    }

    /// Returns `true` if [`Self::shutdown_reject_all`] has been called.
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.shutting_down
    }

    /// Looks up a persisted pending request and projects it into [`PendingRequestView`].
    pub async fn get_request_view(
        &self,
        request_id: &RequestId,
    ) -> Result<Option<PendingRequestView>, ApprovalError> {
        let record = self.storage.get_pending_request(request_id.clone()).await?;
        record
            .map(|rec| rec.to_view())
            .transpose()
            .map_err(Into::into)
    }

    /// Creates a per-run [`AgentInteractionHandler`] bound to `(thread_id, run_id)` that pauses
    /// stall tracking during interactive waits and automatically resolves cleanly on cancellation.
    #[must_use]
    pub fn for_run(
        &self,
        thread_id: ThreadId,
        run_id: RunId,
        attribution: ItemAttribution,
        cancel: CancelSignal,
        state_hook: Option<InteractionStateHook>,
    ) -> Arc<dyn AgentInteractionHandler> {
        Arc::new(RunInteractionHandle {
            bridge: self.clone(),
            thread_id,
            run_id,
            attribution,
            cancel,
            state_hook,
        })
    }

    /// Suspends an adapter turn until the user approves/denies the tool call, the tool is
    /// auto-approved (`thread_read`), the run is cancelled, or the host shuts down.
    pub async fn request_approval(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: ApprovalRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
    ) -> Result<ApprovalResolution, ApprovalError> {
        // Built-in read-only tools (`thread_read`) auto-approve unless this is a mode switch.
        if !request.is_mode_switch && is_auto_approved_tool(&request.payload.tool_name) {
            return Ok(ApprovalResolution::auto_allow());
        }

        if cancel.is_cancelled() {
            return Ok(ApprovalResolution::denied("run interrupted"));
        }
        if self.is_shutting_down() {
            return Ok(ApprovalResolution::denied("host shutting down"));
        }

        let new_req = NewPendingRequest::approval(
            thread_id.clone(),
            run_id.clone(),
            request.agent_request_id.clone(),
            &request.payload,
        )?;
        let record = self.storage.create_pending_request(new_req).await?;
        let request_id = record.id.clone();

        let (tx, rx) = oneshot::channel();
        let registered = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.shutting_down || cancel.is_cancelled() {
                false
            } else {
                guard.waiters.insert(
                    request_id.clone(),
                    PendingWaiter {
                        thread_id: thread_id.clone(),
                        run_id: run_id.clone(),
                        permission_suggestions: request.permission_suggestions.clone(),
                        sender: WaiterSender::Approval(tx),
                    },
                );
                true
            }
        };

        if !registered {
            let reason = if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            };
            self.expire_request_in_storage(
                &request_id,
                thread_id,
                run_id,
                json!({ "decision": ApprovalDecision::Deny, "reason": reason }),
            )
            .await;
            return Ok(ApprovalResolution::denied(reason));
        }

        // Pause stall timer and transition run status to `waiting-approval`.
        if let Some(hook) = state_hook {
            hook(InteractionWaitState::WaitingApproval);
        }
        self.update_run_status_best_effort(run_id, RunStatus::WaitingApproval)
            .await;

        let event = self
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::ApprovalRequested {
                        request_id: request_id.clone(),
                        approval: request.payload,
                    },
                )
                .with_attribution(attribution.clone()),
            )
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event });
        if let Ok(view) = record.to_view() {
            self.broadcast_event(HostEvent::RequestPending { request: view });
        }

        let resolution = tokio::select! {
            biased;
            res = rx => {
                match res {
                    Ok(decision) => decision,
                    Err(_) => ApprovalResolution::denied("approval channel closed"),
                }
            }
            () = cancel.cancelled() => {
                let removed = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.waiters.remove(&request_id).is_some()
                };
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "decision": ApprovalDecision::Deny, "reason": "run-interrupted" }),
                    )
                    .await;
                }
                ApprovalResolution::denied("run interrupted")
            }
        };

        // Resume stall timer and restore `running` status if run is still active.
        if !cancel.is_cancelled() && !self.is_shutting_down() {
            self.update_run_status_best_effort(run_id, RunStatus::Running)
                .await;
            if let Some(hook) = state_hook {
                hook(InteractionWaitState::Resumed);
            }
        }

        Ok(resolution)
    }

    /// Suspends an adapter turn until the user answers the interactive question prompt,
    /// the run is cancelled, or the host shuts down.
    pub async fn request_question(
        &self,
        thread_id: &ThreadId,
        run_id: &RunId,
        attribution: &ItemAttribution,
        request: QuestionRequest,
        cancel: &CancelSignal,
        state_hook: Option<&InteractionStateHook>,
    ) -> Result<QuestionResolution, ApprovalError> {
        if cancel.is_cancelled() {
            return Ok(QuestionResolution::cancelled("run interrupted"));
        }
        if self.is_shutting_down() {
            return Ok(QuestionResolution::cancelled("host shutting down"));
        }

        let new_req = NewPendingRequest::question(
            thread_id.clone(),
            run_id.clone(),
            request.agent_request_id.clone(),
            &request.questions,
        )?;
        let record = self.storage.create_pending_request(new_req).await?;
        let request_id = record.id.clone();

        let (tx, rx) = oneshot::channel();
        let registered = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if guard.shutting_down || cancel.is_cancelled() {
                false
            } else {
                guard.waiters.insert(
                    request_id.clone(),
                    PendingWaiter {
                        thread_id: thread_id.clone(),
                        run_id: run_id.clone(),
                        permission_suggestions: None,
                        sender: WaiterSender::Question(tx),
                    },
                );
                true
            }
        };

        if !registered {
            let reason = if self.is_shutting_down() {
                "host shutting down"
            } else {
                "run interrupted"
            };
            self.expire_request_in_storage(
                &request_id,
                thread_id,
                run_id,
                json!({ "answered": false, "reason": reason }),
            )
            .await;
            return Ok(QuestionResolution::cancelled(reason));
        }

        if let Some(hook) = state_hook {
            hook(InteractionWaitState::WaitingInput);
        }
        self.update_run_status_best_effort(run_id, RunStatus::WaitingInput)
            .await;

        let event = self
            .storage
            .append_event(
                NewThreadEvent::new(
                    thread_id.clone(),
                    Some(run_id.clone()),
                    ThreadEventPayload::QuestionRequested {
                        request_id: request_id.clone(),
                        questions: request.questions,
                    },
                )
                .with_attribution(attribution.clone()),
            )
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event });
        if let Ok(view) = record.to_view() {
            self.broadcast_event(HostEvent::RequestPending { request: view });
        }

        let resolution = tokio::select! {
            biased;
            res = rx => {
                match res {
                    Ok(answer) => answer,
                    Err(_) => QuestionResolution::cancelled("question channel closed"),
                }
            }
            () = cancel.cancelled() => {
                let removed = {
                    let mut guard = self
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.waiters.remove(&request_id).is_some()
                };
                if removed {
                    self.expire_request_in_storage(
                        &request_id,
                        thread_id,
                        run_id,
                        json!({ "answered": false, "reason": "run-interrupted" }),
                    )
                    .await;
                }
                QuestionResolution::cancelled("run interrupted")
            }
        };

        if !cancel.is_cancelled() && !self.is_shutting_down() {
            self.update_run_status_best_effort(run_id, RunStatus::Running)
                .await;
            if let Some(hook) = state_hook {
                hook(InteractionWaitState::Resumed);
            }
        }

        Ok(resolution)
    }

    /// Resolves a pending tool approval request (`allow-once`, `allow-for-session`, or `deny`)
    /// and delivers the resolution to the waiting Agent turn.
    pub async fn respond_approval(
        &self,
        request_id: &RequestId,
        decision: ApprovalDecision,
        reason: Option<String>,
    ) -> Result<RequestActionState, ApprovalError> {
        let existing = self
            .storage
            .get_pending_request(request_id.clone())
            .await?
            .ok_or_else(|| ApprovalError::NotFound(request_id.clone()))?;

        if existing.kind != PendingRequestKind::Approval {
            return Err(ApprovalError::KindMismatch {
                request_id: request_id.clone(),
                expected: PendingRequestKind::Approval,
                found: existing.kind,
            });
        }

        let outcome = self
            .storage
            .resolve_pending_request(
                request_id.clone(),
                json!({
                    "decision": decision,
                    "reason": reason,
                }),
            )
            .await?;

        if outcome.state != RequestActionState::Applied {
            return Ok(outcome.state);
        }

        let waiter = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.waiters.remove(request_id)
        };

        let event = self
            .storage
            .append_event(NewThreadEvent::new(
                outcome.record.thread_id.clone(),
                Some(outcome.record.run_id.clone()),
                ThreadEventPayload::ApprovalResolved {
                    request_id: request_id.clone(),
                    decision,
                },
            ))
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event });
        self.broadcast_event(HostEvent::RequestResolved {
            request_id: request_id.clone(),
            thread_id: outcome.record.thread_id.clone(),
            run_id: outcome.record.run_id.clone(),
            state: RequestActionState::Applied,
        });

        if let Some(waiter) = waiter {
            let updated_permissions = if decision == ApprovalDecision::AllowForSession {
                waiter.permission_suggestions
            } else {
                None
            };
            let resolution = ApprovalResolution {
                decision,
                reason,
                updated_permissions,
                updated_input: None,
                auto_approved: false,
            };
            if let WaiterSender::Approval(tx) = waiter.sender
                && tx.send(resolution).is_err()
            {
                debug!(
                    request_id = %request_id.0,
                    "approval waiter receiver already dropped before response delivery"
                );
            }
        }

        Ok(RequestActionState::Applied)
    }

    /// Resolves a pending interactive question request (`AskUserQuestion`) and delivers the
    /// user's structured answers to the waiting Agent turn.
    pub async fn answer_question(
        &self,
        request_id: &RequestId,
        answers: Vec<QuestionAnswer>,
    ) -> Result<RequestActionState, ApprovalError> {
        let existing = self
            .storage
            .get_pending_request(request_id.clone())
            .await?
            .ok_or_else(|| ApprovalError::NotFound(request_id.clone()))?;

        if existing.kind != PendingRequestKind::Question {
            return Err(ApprovalError::KindMismatch {
                request_id: request_id.clone(),
                expected: PendingRequestKind::Question,
                found: existing.kind,
            });
        }

        let outcome = self
            .storage
            .resolve_pending_request(
                request_id.clone(),
                json!({
                    "answered": true,
                    "answers": answers,
                }),
            )
            .await?;

        if outcome.state != RequestActionState::Applied {
            return Ok(outcome.state);
        }

        let waiter = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.waiters.remove(request_id)
        };

        let event = self
            .storage
            .append_event(NewThreadEvent::new(
                outcome.record.thread_id.clone(),
                Some(outcome.record.run_id.clone()),
                ThreadEventPayload::QuestionAnswered {
                    request_id: request_id.clone(),
                    answers: answers.clone(),
                },
            ))
            .await?;
        self.broadcast_event(HostEvent::ThreadEvent { event });
        self.broadcast_event(HostEvent::RequestResolved {
            request_id: request_id.clone(),
            thread_id: outcome.record.thread_id.clone(),
            run_id: outcome.record.run_id.clone(),
            state: RequestActionState::Applied,
        });

        if let Some(waiter) = waiter
            && let WaiterSender::Question(tx) = waiter.sender
            && tx.send(QuestionResolution::answered(answers)).is_err()
        {
            debug!(
                request_id = %request_id.0,
                "question waiter receiver already dropped before answer delivery"
            );
        }

        Ok(RequestActionState::Applied)
    }

    /// Safely rejects and unblocks all pending approval/question requests belonging to `run_id`.
    pub async fn cancel_run_requests(&self, run_id: &RunId, reason: &str) -> usize {
        let drained: Vec<(RequestId, PendingWaiter)> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let matching_ids: Vec<RequestId> = guard
                .waiters
                .iter()
                .filter(|(_, w)| w.run_id == *run_id)
                .map(|(id, _)| id.clone())
                .collect();
            let mut removed = Vec::with_capacity(matching_ids.len());
            for id in matching_ids {
                if let Some(waiter) = guard.waiters.remove(&id) {
                    removed.push((id, waiter));
                }
            }
            removed
        };

        let count = drained.len();
        self.reject_drained_waiters(drained, reason).await;
        count
    }

    /// Marks the bridge as shutting down and immediately rejects ALL pending approval/question
    /// requests across the entire host so no Agent turn can hang during shutdown (RFC 02 §6).
    pub async fn shutdown_reject_all(&self, reason: &str) -> usize {
        let drained: Vec<(RequestId, PendingWaiter)> = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.shutting_down = true;
            guard.waiters.drain().collect()
        };

        let count = drained.len();
        self.reject_drained_waiters(drained, reason).await;
        count
    }

    async fn reject_drained_waiters(&self, drained: Vec<(RequestId, PendingWaiter)>, reason: &str) {
        // Wake all blocked oneshot receivers BEFORE performing any async storage updates so
        // waiting Agent tasks unblock immediately with zero risk of stalling on DB I/O.
        let mut to_expire = Vec::with_capacity(drained.len());
        for (request_id, waiter) in drained {
            let resolution_json = match waiter.sender {
                WaiterSender::Approval(tx) => {
                    if tx.send(ApprovalResolution::denied(reason)).is_err() {
                        debug!(
                            request_id = %request_id.0,
                            "approval waiter already dropped during rejection"
                        );
                    }
                    json!({ "decision": ApprovalDecision::Deny, "reason": reason })
                }
                WaiterSender::Question(tx) => {
                    if tx.send(QuestionResolution::cancelled(reason)).is_err() {
                        debug!(
                            request_id = %request_id.0,
                            "question waiter already dropped during rejection"
                        );
                    }
                    json!({ "answered": false, "reason": reason })
                }
            };
            to_expire.push((request_id, waiter.thread_id, waiter.run_id, resolution_json));
        }

        for (request_id, thread_id, run_id, resolution_json) in to_expire {
            self.expire_request_in_storage(&request_id, &thread_id, &run_id, resolution_json)
                .await;
        }
    }

    async fn expire_request_in_storage(
        &self,
        request_id: &RequestId,
        thread_id: &ThreadId,
        run_id: &RunId,
        resolution_json: serde_json::Value,
    ) {
        if let Err(err) = self
            .storage
            .resolve_pending_request(request_id.clone(), resolution_json)
            .await
        {
            debug!(
                request_id = %request_id.0,
                error = %err,
                "best-effort pending_request cleanup failed"
            );
        }
        self.broadcast_event(HostEvent::RequestResolved {
            request_id: request_id.clone(),
            thread_id: thread_id.clone(),
            run_id: run_id.clone(),
            state: RequestActionState::Expired,
        });
    }

    async fn update_run_status_best_effort(&self, run_id: &RunId, status: RunStatus) {
        if let Err(err) = self
            .storage
            .update_run_status(
                run_id.clone(),
                RunStatusUpdate {
                    status,
                    completed_at: None,
                    error_code: None,
                    error_message: None,
                    checkpoint_id: None,
                },
            )
            .await
        {
            warn!(
                run_id = %run_id.0,
                status = ?status,
                error = %err,
                "failed to persist run status transition around pending request"
            );
        }
    }

    fn broadcast_event(&self, event: HostEvent) {
        if self.events_tx.send(event).is_err() {
            debug!("no active host event subscribers for approval bridge event");
        }
    }
}

struct RunInteractionHandle {
    bridge: ApprovalBridge,
    thread_id: ThreadId,
    run_id: RunId,
    attribution: ItemAttribution,
    cancel: CancelSignal,
    state_hook: Option<InteractionStateHook>,
}

impl AgentInteractionHandler for RunInteractionHandle {
    fn request_approval<'a>(
        &'a self,
        request: ApprovalRequest,
    ) -> BoxFuture<'a, Result<ApprovalResolution, AgentError>> {
        Box::pin(async move {
            self.bridge
                .request_approval(
                    &self.thread_id,
                    &self.run_id,
                    &self.attribution,
                    request,
                    &self.cancel,
                    self.state_hook.as_ref(),
                )
                .await
                .map_err(|err| AgentError::Internal {
                    message: err.to_string(),
                })
        })
    }

    fn request_question<'a>(
        &'a self,
        request: QuestionRequest,
    ) -> BoxFuture<'a, Result<QuestionResolution, AgentError>> {
        Box::pin(async move {
            self.bridge
                .request_question(
                    &self.thread_id,
                    &self.run_id,
                    &self.attribution,
                    request,
                    &self.cancel,
                    self.state_hook.as_ref(),
                )
                .await
                .map_err(|err| AgentError::Internal {
                    message: err.to_string(),
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_approved_tool_matcher_accepts_thread_read_variants_and_rejects_others() {
        assert!(is_auto_approved_tool("thread_read"));
        assert!(is_auto_approved_tool("THREAD_READ"));
        assert!(is_auto_approved_tool("mcp__pigcode__thread_read"));
        assert!(!is_auto_approved_tool("bash"));
        assert!(!is_auto_approved_tool("thread_read_write"));
        assert!(!is_auto_approved_tool("read_file"));
    }
}
